use crate::lsp::config::ResolvedLspServer;
use crate::lsp::format::{normalized_path_key, path_to_file_uri};
use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

const MAX_LSP_FILE_BYTES: u64 = 10 * 1024 * 1024; // 10 MB safety cap (matches OpenClaude/Claude Code)
const MAX_DIAGNOSTICS_PER_FILE: usize = 100;
const MAX_DIAGNOSTIC_FILES: usize = 256;
const MAX_STDERR_LINES: usize = 60;
const MAX_TRANSIENT_RETRIES: u32 = 3;

#[derive(Debug)]
pub struct LspRpcError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for LspRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LSP error ({}): {}", self.code, self.message)
    }
}

impl std::error::Error for LspRpcError {}

#[derive(Debug, Clone)]
struct OpenedDoc {
    uri: String,
    version: i64,
    sha256: String,
}

type PendingRequests = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, LspRpcError>>>>>;

pub struct LspClient {
    pub server_name: String,
    pub workspace_root: PathBuf,
    extension_to_language: HashMap<String, String>,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    child: Arc<tokio::sync::Mutex<Child>>,
    pending: PendingRequests,
    diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    opened_docs: Arc<tokio::sync::Mutex<HashMap<String, OpenedDoc>>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    next_id: AtomicI64,
    alive: Arc<AtomicBool>,
    last_used_epoch_ms: AtomicU64,
    capabilities: Mutex<Value>,
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl LspClient {
    pub async fn spawn_and_initialize(
        spec: &ResolvedLspServer,
        workspace_root: PathBuf,
    ) -> Result<Arc<Self>> {
        let mut cmd = Command::new(&spec.resolved_executable);
        cmd.args(&spec.args)
            .current_dir(&workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn LSP server '{}' ({})",
                spec.name,
                spec.resolved_executable.display()
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .context("LSP server stdin pipe unavailable")?;
        let stdout = child
            .stdout
            .take()
            .context("LSP server stdout pipe unavailable")?;
        let stderr = child.stderr.take();

        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stderr_tail: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        let alive = Arc::new(AtomicBool::new(true));
        let stdin_arc = Arc::new(tokio::sync::Mutex::new(stdin));

        // Background stderr collector
        if let Some(err_stream) = stderr {
            let tail = stderr_tail.clone();
            let srv_name = spec.name.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        tracing::debug!(target: "laca::lsp::stderr", server = %srv_name, "{trimmed}");
                        let mut guard = tail.lock();
                        if guard.len() >= MAX_STDERR_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(trimmed.to_string());
                    }
                }
            });
        }

        // Background LSP Content-Length JSON-RPC reader
        {
            let pending_map = pending.clone();
            let diags_map = diagnostics.clone();
            let alive_flag = alive.clone();
            let stdin_for_reply = stdin_arc.clone();
            let srv_name = spec.name.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_lsp_frame(&mut reader).await {
                        Ok(Some(msg)) => {
                            let has_method = msg.get("method").and_then(|v| v.as_str()).is_some();
                            let has_id = msg.get("id").is_some() && !msg.get("id").unwrap().is_null();

                            if has_method && has_id {
                                // Server-to-client request
                                let method = msg["method"].as_str().unwrap_or("");
                                let id = msg["id"].clone();
                                let reply_result = match method {
                                    "workspace/configuration" => {
                                        let count = msg
                                            .pointer("/params/items")
                                            .and_then(|v| v.as_array())
                                            .map(|a| a.len())
                                            .unwrap_or(0);
                                        Value::Array(vec![Value::Null; count])
                                    }
                                    "workspace/applyEdit" => json!({ "applied": false }),
                                    _ => Value::Null,
                                };
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": reply_result
                                });
                                let _ = write_lsp_frame(&stdin_for_reply, &reply).await;
                            } else if has_method {
                                // Server-to-client notification
                                let method = msg["method"].as_str().unwrap_or("");
                                if method == "textDocument/publishDiagnostics"
                                    && let Some(params) = msg.get("params")
                                    && let Some(uri) = params.get("uri").and_then(|v| v.as_str())
                                {
                                    let items = params
                                        .get("diagnostics")
                                        .and_then(|v| v.as_array())
                                        .cloned()
                                        .unwrap_or_default();
                                    let key = normalize_uri_key(uri);
                                    let mut guard = diags_map.lock();
                                    if items.is_empty() {
                                        guard.remove(&key);
                                    } else {
                                        if guard.len() >= MAX_DIAGNOSTIC_FILES
                                            && !guard.contains_key(&key)
                                            && let Some(first_key) = guard.keys().next().cloned()
                                        {
                                            guard.remove(&first_key);
                                        }
                                        let capped: Vec<Value> = items
                                            .into_iter()
                                            .take(MAX_DIAGNOSTICS_PER_FILE)
                                            .collect();
                                        guard.insert(key, capped);
                                    }
                                }
                            } else if has_id {
                                // Response to our request
                                if let Some(id) = msg.get("id").and_then(|v| v.as_i64())
                                    && let Some(tx) = pending_map.lock().remove(&id)
                                {
                                    if let Some(err) = msg.get("error") {
                                        let code = err
                                            .get("code")
                                            .and_then(|v| v.as_i64())
                                            .unwrap_or(-32603);
                                        let message = err
                                            .get("message")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("unknown LSP error")
                                            .to_string();
                                        let _ = tx.send(Err(LspRpcError { code, message }));
                                    } else {
                                        let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = tx.send(Ok(result));
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            tracing::debug!(target: "laca::lsp", server = %srv_name, "LSP stdout closed");
                            break;
                        }
                        Err(err) => {
                            tracing::debug!(target: "laca::lsp", server = %srv_name, "LSP frame read error: {err:#}");
                            break;
                        }
                    }
                }
                alive_flag.store(false, Ordering::SeqCst);
                let drained: Vec<_> = pending_map.lock().drain().collect();
                for (_, tx) in drained {
                    let _ = tx.send(Err(LspRpcError {
                        code: -32099,
                        message: format!("LSP server '{srv_name}' disconnected unexpectedly"),
                    }));
                }
            });
        }

        let client = Arc::new(Self {
            server_name: spec.name.clone(),
            workspace_root: workspace_root.clone(),
            extension_to_language: spec.extension_to_language.clone(),
            stdin: stdin_arc,
            child: Arc::new(tokio::sync::Mutex::new(child)),
            pending,
            diagnostics,
            opened_docs: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            stderr_tail,
            next_id: AtomicI64::new(1),
            alive,
            last_used_epoch_ms: AtomicU64::new(now_epoch_ms()),
            capabilities: Mutex::new(Value::Null),
        });

        let root_uri = path_to_file_uri(&workspace_root);
        let root_name = workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "workspace".to_string());

        let init_params = json!({
            "processId": std::process::id(),
            "clientInfo": {
                "name": "laca",
                "version": env!("CARGO_PKG_VERSION")
            },
            "rootPath": workspace_root.to_string_lossy(),
            "rootUri": root_uri,
            "workspaceFolders": [{
                "uri": root_uri,
                "name": root_name
            }],
            "initializationOptions": spec.initialization_options.clone().unwrap_or_else(|| json!({})),
            "capabilities": {
                "workspace": {
                    "configuration": false,
                    "workspaceFolders": false,
                    "symbol": { "dynamicRegistration": false }
                },
                "textDocument": {
                    "synchronization": {
                        "dynamicRegistration": false,
                        "willSave": false,
                        "willSaveWaitUntil": false,
                        "didSave": true
                    },
                    "publishDiagnostics": {
                        "relatedInformation": true,
                        "tagSupport": { "valueSet": [1, 2] },
                        "versionSupport": false,
                        "codeDescriptionSupport": true,
                        "dataSupport": false
                    },
                    "hover": {
                        "dynamicRegistration": false,
                        "contentFormat": ["markdown", "plaintext"]
                    },
                    "definition": {
                        "dynamicRegistration": false,
                        "linkSupport": true
                    },
                    "implementation": {
                        "dynamicRegistration": false,
                        "linkSupport": true
                    },
                    "references": {
                        "dynamicRegistration": false
                    },
                    "documentSymbol": {
                        "dynamicRegistration": false,
                        "hierarchicalDocumentSymbolSupport": true
                    },
                    "callHierarchy": {
                        "dynamicRegistration": false
                    }
                },
                "general": {
                    "positionEncodings": ["utf-16"]
                }
            }
        });

        let startup_timeout = Duration::from_millis(spec.startup_timeout_ms.clamp(2_000, 60_000));
        let init_res = client
            .send_request_once("initialize", init_params, startup_timeout)
            .await
            .with_context(|| {
                let tail = client.recent_stderr();
                if tail.is_empty() {
                    format!("LSP server '{}' failed to initialize", spec.name)
                } else {
                    format!(
                        "LSP server '{}' failed to initialize. Recent stderr:\n{tail}",
                        spec.name
                    )
                }
            })?;

        if let Some(caps) = init_res.get("capabilities") {
            *client.capabilities.lock() = caps.clone();
        }
        client.send_notification("initialized", json!({})).await?;

        if let Some(ref settings) = spec.settings {
            let _ = client
                .send_notification("workspace/didChangeConfiguration", json!({ "settings": settings }))
                .await;
        }

        client.touch();
        Ok(client)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn touch(&self) {
        self.last_used_epoch_ms
            .store(now_epoch_ms(), Ordering::Relaxed);
    }

    pub fn idle_duration(&self) -> Duration {
        let last = self.last_used_epoch_ms.load(Ordering::Relaxed);
        let now = now_epoch_ms();
        Duration::from_millis(now.saturating_sub(last))
    }

    pub fn opened_doc_count(&self) -> usize {
        self.opened_docs
            .try_lock()
            .map(|g| g.len())
            .unwrap_or(0)
    }

    pub fn recent_stderr(&self) -> String {
        let guard = self.stderr_tail.lock();
        guard
            .iter()
            .rev()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn get_diagnostics_for_path(&self, path: &Path) -> Vec<Value> {
        let uri = path_to_file_uri(path);
        let key = normalize_uri_key(&uri);
        self.diagnostics.lock().get(&key).cloned().unwrap_or_default()
    }

    /// Ensure the file is opened in this LSP server and up to date with disk content.
    pub async fn ensure_file_synced(&self, path: &Path) -> Result<String> {
        self.touch();
        let meta = std::fs::metadata(path)
            .with_context(|| format!("Cannot access file: {}", path.display()))?;
        if !meta.is_file() {
            bail!("Path is not a file: {}", path.display());
        }
        if meta.len() > MAX_LSP_FILE_BYTES {
            let mb = meta.len() as f64 / (1024.0 * 1024.0);
            bail!("File too large for LSP analysis ({mb:.1}MB exceeds 10MB limit)");
        }
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("File is not valid UTF-8: {}", path.display()))?;
        self.sync_file_content(path, &content, false).await
    }

    /// Notify the LSP server after LACA `Edit` or `Write` mutates a file on disk.
    pub async fn notify_file_saved(&self, path: &Path, content: &str) -> Result<()> {
        if !self.is_alive() {
            return Ok(());
        }
        if content.len() as u64 > MAX_LSP_FILE_BYTES {
            return Ok(());
        }
        let _ = self.sync_file_content(path, content, true).await?;
        Ok(())
    }

    async fn sync_file_content(&self, path: &Path, content: &str, emit_save: bool) -> Result<String> {
        self.touch();
        let key = normalized_path_key(path);
        let uri = path_to_file_uri(path);
        let sha256 = hex::encode(Sha256::digest(content.as_bytes()));
        let ext = crate::lsp::config::file_extension(path).unwrap_or_default();
        let language_id = self
            .extension_to_language
            .get(&ext)
            .cloned()
            .unwrap_or_else(|| "plaintext".to_string());

        let mut docs = self.opened_docs.lock().await;
        if let Some(doc) = docs.get_mut(&key) {
            if doc.sha256 != sha256 {
                doc.version += 1;
                doc.sha256 = sha256;
                let ver = doc.version;
                let doc_uri = doc.uri.clone();
                drop(docs);
                self.send_notification(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": doc_uri, "version": ver },
                        "contentChanges": [{ "text": content }]
                    }),
                )
                .await?;
                if emit_save {
                    self.send_notification(
                        "textDocument/didSave",
                        json!({
                            "textDocument": { "uri": doc_uri },
                            "text": content
                        }),
                    )
                    .await?;
                }
                return Ok(doc_uri);
            }
            let doc_uri = doc.uri.clone();
            drop(docs);
            if emit_save {
                self.send_notification(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": doc_uri },
                        "text": content
                    }),
                )
                .await?;
            }
            return Ok(doc_uri);
        }

        docs.insert(
            key,
            OpenedDoc {
                uri: uri.clone(),
                version: 1,
                sha256,
            },
        );
        drop(docs);

        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": content
                }
            }),
        )
        .await?;

        if emit_save {
            self.send_notification(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": uri },
                    "text": content
                }),
            )
            .await?;
        }
        Ok(uri)
    }

    /// Send an LSP JSON-RPC request with Claude-Code-style exponential backoff retries on
    /// transient `ContentModified` (-32801) and `ServerCancelled` (-32802) errors.
    pub async fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0u32;
        loop {
            self.touch();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("LSP request '{method}' timed out after {}ms", timeout.as_millis());
            }
            match self
                .send_request_once(method, params.clone(), remaining)
                .await
            {
                Ok(v) => return Ok(v),
                Err(err) => {
                    let is_transient = err
                        .downcast_ref::<LspRpcError>()
                        .is_some_and(|e| e.code == -32801 || e.code == -32802);
                    if is_transient && attempt < MAX_TRANSIENT_RETRIES {
                        let backoff_ms = 500u64 << attempt;
                        attempt += 1;
                        let sleep_dur = Duration::from_millis(backoff_ms)
                            .min(deadline.saturating_duration_since(Instant::now()));
                        if !sleep_dur.is_zero() {
                            tokio::time::sleep(sleep_dur).await;
                        }
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    async fn send_request_once(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        if !self.is_alive() {
            bail!("LSP server '{}' is no longer running", self.server_name);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        if let Err(err) = write_lsp_frame(&self.stdin, &payload).await {
            self.pending.lock().remove(&id);
            self.alive.store(false, Ordering::SeqCst);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(rpc_err))) => Err(anyhow!(rpc_err)),
            Ok(Err(_)) => {
                self.alive.store(false, Ordering::SeqCst);
                bail!(
                    "LSP server '{}' closed before responding to '{method}'",
                    self.server_name
                )
            }
            Err(_) => {
                self.pending.lock().remove(&id);
                bail!(
                    "LSP request '{method}' to '{}' timed out after {}ms",
                    self.server_name,
                    timeout.as_millis()
                )
            }
        }
    }

    pub async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        if !self.is_alive() {
            bail!("LSP server '{}' is no longer running", self.server_name);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        write_lsp_frame(&self.stdin, &payload).await
    }

    pub async fn shutdown(&self) {
        if self.is_alive() {
            let _ = self
                .send_request_once("shutdown", Value::Null, Duration::from_secs(2))
                .await;
            let _ = self.send_notification("exit", Value::Null).await;
            self.alive.store(false, Ordering::SeqCst);
        }
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }

    pub fn supports_pull_diagnostic(&self) -> bool {
        let caps = self.capabilities.lock();
        caps.get("diagnosticProvider")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
    }
}

fn normalize_uri_key(uri: &str) -> String {
    if let Some(p) = crate::lsp::format::file_uri_to_path(uri) {
        return normalized_path_key(&p);
    }
    #[cfg(windows)]
    {
        uri.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        uri.to_string()
    }
}

async fn write_lsp_frame(stdin: &Arc<tokio::sync::Mutex<ChildStdin>>, payload: &Value) -> Result<()> {
    let body = serde_json::to_vec(payload)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut guard = stdin.lock().await;
    guard.write_all(header.as_bytes()).await?;
    guard.write_all(&body).await?;
    guard.flush().await?;
    Ok(())
}

async fn read_lsp_frame<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = v.trim().parse::<usize>()
        {
            content_length = Some(len);
        }
    }

    let len = content_length.context("missing Content-Length header in LSP frame")?;
    if len > 64 * 1024 * 1024 {
        bail!("LSP frame exceeds 64MB safety limit ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let val: Value = serde_json::from_slice(&buf).context("invalid JSON in LSP frame body")?;
    Ok(Some(val))
}
