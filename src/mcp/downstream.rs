use crate::config::{DownstreamMcpConfig, DownstreamServerSpec};
use crate::rag::Bm25Index;
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use futures_util::future::join_all;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

const TOOLS_CACHE_SCHEMA_VERSION: u32 = 1;
const STDERR_RING_MAX_LINES: usize = 40;
const STDERR_LINE_MAX_CHARS: usize = 400;
const PROBE_SEARCH_BUDGET_MS: u64 = 25_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownstreamToolInfo {
    /// Namespaced tool identifier: `mcp__<server>__<tool>`
    pub full_name: String,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownstreamServerStatus {
    pub name: String,
    pub transport: String,
    pub launch_mode: String,
    pub resolved_detail: Option<String>,
    /// "idle" | "warming" | "ready" | "error"
    pub state: String,
    pub cached_tools: usize,
    pub connected: bool,
    pub last_latency_ms: Option<u64>,
    pub last_error: Option<String>,
    pub stderr_tail: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ProgressEvent {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CallToolOptions {
    /// Inactivity/call deadline (resets on `notifications/progress` up to `max_total_timeout`).
    pub call_timeout: Duration,
    /// Hard total ceiling even when progress notifications keep arriving.
    pub max_total_timeout: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedServerTools {
    spec_fingerprint: String,
    updated_at: DateTime<Utc>,
    tools: Vec<DownstreamToolInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DiskToolsCache {
    schema_version: u32,
    servers: HashMap<String, CachedServerTools>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLaunch {
    pub command: String,
    pub args: Vec<String>,
    /// "node-cache" | "npx" | "direct" | "cmd-wrapper"
    pub launch_mode: String,
    pub detail: String,
}

#[derive(Debug)]
enum RpcFailure {
    TransportClosed(String),
    SessionExpired(String),
    Timeout(String),
    Protocol(String),
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcFailure::TransportClosed(s)
            | RpcFailure::SessionExpired(s)
            | RpcFailure::Timeout(s)
            | RpcFailure::Protocol(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for RpcFailure {}

/// Full-duplex multiplexed stdio MCP client:
/// - Writes JSON-RPC requests through a short-held stdin mutex.
/// - Dispatches incoming responses by JSON-RPC `id` on a dedicated stdout task so concurrent
///   calls to the same server never block each other.
/// - Routes `notifications/progress` events to reset caller inactivity deadlines & stream progress.
/// - Continuously drains stderr into a bounded 40-line ring buffer attached to errors.
/// - Terminates child process tree cleanly on shutdown or drop.
struct StdioTransport {
    server_name: String,
    stdin: Arc<Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Arc<parking_lot::Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    progress_watchers: Arc<parking_lot::Mutex<HashMap<String, mpsc::UnboundedSender<ProgressEvent>>>>,
    stderr_tail: Arc<RwLock<VecDeque<String>>>,
    alive: Arc<AtomicBool>,
    child_pid: Option<u32>,
    child: Arc<Mutex<Child>>,
    stdout_abort: tokio::task::AbortHandle,
    stderr_abort: Option<tokio::task::AbortHandle>,
}

impl StdioTransport {
    fn spawn(
        server_name: &str,
        spec: &DownstreamServerSpec,
        resolve_npx_cache: bool,
    ) -> Result<(Self, ResolvedLaunch)> {
        let resolved = resolve_stdio_launch(spec, resolve_npx_cache)?;

        let mut cmd = if resolved.launch_mode == "cmd-wrapper" && cfg!(windows) {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(&resolved.command).args(&resolved.args);
            c
        } else {
            let mut c = Command::new(&resolved.command);
            c.args(&resolved.args);
            c
        };

        // Inject non-intrusive defaults that avoid extra background npm update checks.
        let mut env = spec.env.clone();
        env.entry("npm_config_update_notifier".into())
            .or_insert_with(|| "false".into());
        if server_name.to_lowercase().contains("chrome-devtools")
            || resolved.detail.to_lowercase().contains("chrome-devtools")
        {
            env.entry("CHROME_DEVTOOLS_MCP_NO_UPDATE_CHECKS".into())
                .or_insert_with(|| "1".into());
        }

        cmd.envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed spawning downstream MCP '{server_name}' ({})",
                resolved.detail
            )
        })?;

        let child_pid = child.id();
        let stdin = child.stdin.take().context("missing child stdin")?;
        let stdout = child.stdout.take().context("missing child stdout")?;
        let stderr = child.stderr.take();

        let pending: Arc<parking_lot::Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let progress_watchers: Arc<
            parking_lot::Mutex<HashMap<String, mpsc::UnboundedSender<ProgressEvent>>>,
        > = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let stderr_tail = Arc::new(RwLock::new(VecDeque::with_capacity(STDERR_RING_MAX_LINES)));
        let alive = Arc::new(AtomicBool::new(true));

        let stderr_abort = stderr.map(|err_pipe| {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_pipe);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let cleaned = line.trim().chars().take(STDERR_LINE_MAX_CHARS).collect::<String>();
                            if cleaned.is_empty() {
                                continue;
                            }
                            let mut ring = tail.write();
                            if ring.len() >= STDERR_RING_MAX_LINES {
                                ring.pop_front();
                            }
                            ring.push_back(cleaned);
                        }
                    }
                }
            })
            .abort_handle()
        });

        let stdout_abort = {
            let pending = pending.clone();
            let watchers = progress_watchers.clone();
            let tail = stderr_tail.clone();
            let alive = alive.clone();
            let srv = server_name.to_string();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => {
                            alive.store(false, Ordering::SeqCst);
                            let hint = format_stderr_hint(&tail.read());
                            let msg = format!(
                                "downstream MCP '{srv}' closed stdout unexpectedly{hint}"
                            );
                            let drained: Vec<_> = pending.lock().drain().collect();
                            for (_, tx) in drained {
                                let _ = tx.send(Err(msg.clone()));
                            }
                            break;
                        }
                        Err(e) => {
                            alive.store(false, Ordering::SeqCst);
                            let hint = format_stderr_hint(&tail.read());
                            let msg = format!(
                                "downstream MCP '{srv}' stdout read error: {e}{hint}"
                            );
                            let drained: Vec<_> = pending.lock().drain().collect();
                            for (_, tx) in drained {
                                let _ = tx.send(Err(msg.clone()));
                            }
                            break;
                        }
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() || !trimmed.starts_with('{') {
                                continue;
                            }
                            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                                continue;
                            };

                            if val.get("method").and_then(|v| v.as_str())
                                == Some("notifications/progress")
                            {
                                if let Some((tok, ev)) = parse_progress_notification(&val)
                                    && let Some(tx) = watchers.lock().get(&tok)
                                {
                                    let _ = tx.send(ev);
                                }
                                continue;
                            }

                            if let Some(id) = val.get("id").and_then(json_id_to_u64)
                                && let Some(tx) = pending.lock().remove(&id)
                            {
                                let _ = tx.send(Ok(val));
                            }
                        }
                    }
                }
            })
            .abort_handle()
        };

        Ok((
            Self {
                server_name: server_name.to_string(),
                stdin: Arc::new(Mutex::new(stdin)),
                next_id: AtomicU64::new(1),
                pending,
                progress_watchers,
                stderr_tail,
                alive,
                child_pid,
                child: Arc::new(Mutex::new(child)),
                stdout_abort,
                stderr_abort,
            },
            resolved,
        ))
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn stderr_snapshot(&self) -> Vec<String> {
        self.stderr_tail.read().iter().cloned().collect()
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        if !self.is_alive() {
            bail!("downstream stdio MCP '{}' is not connected", self.server_name);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn send_rpc(
        &self,
        method: &str,
        mut params: Value,
        inactivity_timeout: Duration,
        max_total_timeout: Duration,
        attach_progress_token: bool,
        on_progress: Option<&(dyn Fn(ProgressEvent) + Send + Sync)>,
    ) -> std::result::Result<Value, RpcFailure> {
        if !self.is_alive() {
            let hint = format_stderr_hint(&self.stderr_tail.read());
            return Err(RpcFailure::TransportClosed(format!(
                "downstream stdio MCP '{}' is disconnected{hint}",
                self.server_name
            )));
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let progress_token = if attach_progress_token {
            let tok = format!("laca-{id}");
            attach_meta_progress_token(&mut params, &tok);
            Some(tok)
        } else {
            None
        };

        let (resp_tx, mut resp_rx) = oneshot::channel::<Result<Value, String>>();
        let mut prog_rx = progress_token.as_ref().map(|tok| {
            let (ptx, prx) = mpsc::unbounded_channel();
            self.progress_watchers.lock().insert(tok.clone(), ptx);
            prx
        });

        self.pending.lock().insert(id, resp_tx);

        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let serialized = match serde_json::to_string(&req) {
            Ok(mut s) => {
                s.push('\n');
                s
            }
            Err(e) => {
                self.cleanup_request(id, progress_token.as_deref());
                return Err(RpcFailure::Protocol(format!(
                    "failed serializing MCP request: {e}"
                )));
            }
        };

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(serialized.as_bytes()).await {
                drop(stdin);
                self.alive.store(false, Ordering::SeqCst);
                self.cleanup_request(id, progress_token.as_deref());
                let hint = format_stderr_hint(&self.stderr_tail.read());
                return Err(RpcFailure::TransportClosed(format!(
                    "failed writing to downstream MCP '{}': {e}{hint}",
                    self.server_name
                )));
            }
            if let Err(e) = stdin.flush().await {
                drop(stdin);
                self.alive.store(false, Ordering::SeqCst);
                self.cleanup_request(id, progress_token.as_deref());
                let hint = format_stderr_hint(&self.stderr_tail.read());
                return Err(RpcFailure::TransportClosed(format!(
                    "failed flushing stdin for downstream MCP '{}': {e}{hint}",
                    self.server_name
                )));
            }
        }

        let started = Instant::now();
        let effective_max = max_total_timeout.max(inactivity_timeout);
        let total_deadline = tokio::time::Instant::now() + effective_max;
        let mut current_deadline = (tokio::time::Instant::now() + inactivity_timeout).min(total_deadline);
        let mut progress_count = 0usize;

        let outcome = loop {
            let sleep_fut = tokio::time::sleep_until(current_deadline);
            tokio::pin!(sleep_fut);

            tokio::select! {
                res = &mut resp_rx => {
                    break match res {
                        Ok(Ok(val)) => Ok(val),
                        Ok(Err(msg)) => Err(RpcFailure::TransportClosed(msg)),
                        Err(_) => {
                            let hint = format_stderr_hint(&self.stderr_tail.read());
                            Err(RpcFailure::TransportClosed(format!(
                                "downstream MCP '{}' response channel dropped{hint}",
                                self.server_name
                            )))
                        }
                    };
                }
                maybe_ev = async {
                    match prog_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(ev) = maybe_ev {
                        progress_count += 1;
                        current_deadline = (tokio::time::Instant::now() + inactivity_timeout).min(total_deadline);
                        if let Some(cb) = on_progress {
                            cb(ev);
                        }
                    } else {
                        prog_rx = None;
                    }
                }
                _ = &mut sleep_fut => {
                    let elapsed_ms = started.elapsed().as_millis();
                    let hint = format_stderr_hint(&self.stderr_tail.read());
                    let prog_note = if progress_count > 0 {
                        format!(" (received {progress_count} progress update(s))")
                    } else {
                        String::new()
                    };
                    // Best-effort MCP cancellation so the server aborts stale work.
                    let _ = self.send_notification(
                        "notifications/cancelled",
                        json!({ "requestId": id, "reason": "laca downstream timeout" }),
                    ).await;
                    break Err(RpcFailure::Timeout(format!(
                        "downstream stdio MCP '{}' method '{}' timed out after {}ms (limit {}ms){prog_note}{hint}",
                        self.server_name,
                        method,
                        elapsed_ms,
                        inactivity_timeout.as_millis()
                    )));
                }
            }
        };

        self.cleanup_request(id, progress_token.as_deref());
        let val = outcome?;

        if let Some(err) = val.get("error") {
            return Err(RpcFailure::Protocol(format!(
                "downstream MCP '{}' error: {err}",
                self.server_name
            )));
        }
        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    }

    fn cleanup_request(&self, id: u64, progress_token: Option<&str>) {
        self.pending.lock().remove(&id);
        if let Some(tok) = progress_token {
            self.progress_watchers.lock().remove(tok);
        }
    }

    async fn shutdown(&self) {
        self.alive.store(false, Ordering::SeqCst);
        self.stdout_abort.abort();
        if let Some(ref h) = self.stderr_abort {
            h.abort();
        }
        if let Some(pid) = self.child_pid {
            terminate_process_tree(pid);
        }
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        self.stdout_abort.abort();
        if let Some(ref h) = self.stderr_abort {
            h.abort();
        }
        if let Some(pid) = self.child_pid {
            terminate_process_tree(pid);
        }
    }
}

struct HttpTransport {
    server_name: String,
    url: String,
    headers: HashMap<String, String>,
    session_id: RwLock<Option<String>>,
    next_id: AtomicU64,
    client: reqwest::Client,
}

impl HttpTransport {
    fn new(
        server_name: &str,
        url: String,
        headers: HashMap<String, String>,
        client: reqwest::Client,
    ) -> Self {
        Self {
            server_name: server_name.to_string(),
            url,
            headers,
            session_id: RwLock::new(None),
            next_id: AtomicU64::new(1),
            client,
        }
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut req = self
            .client
            .post(self.url.as_str())
            .header("Content-Type", "application/json")
            .json(&payload)
            .timeout(Duration::from_secs(10));
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.read().clone() {
            req = req.header("Mcp-Session-Id", sid);
        }
        let _ = req.send().await;
        Ok(())
    }

    async fn send_rpc(
        &self,
        method: &str,
        mut params: Value,
        inactivity_timeout: Duration,
        max_total_timeout: Duration,
        attach_progress_token: bool,
        on_progress: Option<&(dyn Fn(ProgressEvent) + Send + Sync)>,
    ) -> std::result::Result<Value, RpcFailure> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if attach_progress_token {
            attach_meta_progress_token(&mut params, &format!("laca-{id}"));
        }

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        let mut req = self
            .client
            .post(self.url.as_str())
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(&payload);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.read().clone() {
            req = req.header("Mcp-Session-Id", sid);
        }

        let started = Instant::now();
        let effective_max = max_total_timeout.max(inactivity_timeout);
        let total_deadline = tokio::time::Instant::now() + effective_max;

        let resp = match tokio::time::timeout(inactivity_timeout, req.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                return Err(RpcFailure::TransportClosed(format!(
                    "downstream HTTP MCP '{}' request failed: {e}",
                    self.server_name
                )));
            }
            Err(_) => {
                return Err(RpcFailure::Timeout(format!(
                    "downstream HTTP MCP '{}' method '{}' timed out waiting for headers after {}ms",
                    self.server_name,
                    method,
                    started.elapsed().as_millis()
                )));
            }
        };

        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(RpcFailure::SessionExpired(format!(
                "downstream HTTP MCP '{}' returned HTTP 404 (session expired)",
                self.server_name
            )));
        }
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.write() = Some(sid.to_string());
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        let parsed: Value = if content_type.contains("text/event-stream") {
            read_sse_rpc_response(
                resp,
                id,
                &self.server_name,
                method,
                inactivity_timeout,
                total_deadline,
                on_progress,
            )
            .await?
        } else {
            let rem = total_deadline.saturating_duration_since(tokio::time::Instant::now());
            let body_text = match tokio::time::timeout(rem.min(inactivity_timeout), resp.text()).await {
                Ok(Ok(t)) => t,
                Ok(Err(e)) => {
                    return Err(RpcFailure::TransportClosed(format!(
                        "downstream HTTP MCP '{}' body read failed: {e}",
                        self.server_name
                    )));
                }
                Err(_) => {
                    return Err(RpcFailure::Timeout(format!(
                        "downstream HTTP MCP '{}' method '{}' timed out reading body after {}ms",
                        self.server_name,
                        method,
                        started.elapsed().as_millis()
                    )));
                }
            };
            if !status.is_success() {
                if body_text.contains("-32001") {
                    return Err(RpcFailure::SessionExpired(format!(
                        "downstream HTTP MCP '{}' session expired ({status}): {body_text}",
                        self.server_name
                    )));
                }
                return Err(RpcFailure::Protocol(format!(
                    "downstream HTTP MCP '{}' returned HTTP {status}: {}",
                    self.server_name,
                    body_text.chars().take(400).collect::<String>()
                )));
            }
            serde_json::from_str(&body_text).map_err(|e| {
                RpcFailure::Protocol(format!(
                    "downstream HTTP MCP '{}' returned non-JSON body: {e}",
                    self.server_name
                ))
            })?
        };

        if let Some(err) = parsed.get("error") {
            if err.get("code").and_then(|v| v.as_i64()) == Some(-32001) {
                return Err(RpcFailure::SessionExpired(format!(
                    "downstream HTTP MCP '{}' session expired: {err}",
                    self.server_name
                )));
            }
            return Err(RpcFailure::Protocol(format!(
                "downstream HTTP MCP '{}' error: {err}",
                self.server_name
            )));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }
}

async fn read_sse_rpc_response(
    resp: reqwest::Response,
    target_id: u64,
    server_name: &str,
    method: &str,
    inactivity_timeout: Duration,
    total_deadline: tokio::time::Instant,
    on_progress: Option<&(dyn Fn(ProgressEvent) + Send + Sync)>,
) -> std::result::Result<Value, RpcFailure> {
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut current_deadline = (tokio::time::Instant::now() + inactivity_timeout).min(total_deadline);
    let mut first_json_fallback: Option<Value> = None;

    loop {
        let rem = current_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return Err(RpcFailure::Timeout(format!(
                "downstream HTTP SSE MCP '{server_name}' method '{method}' timed out"
            )));
        }
        let next_chunk = match tokio::time::timeout(rem, stream.next()).await {
            Ok(item) => item,
            Err(_) => {
                return Err(RpcFailure::Timeout(format!(
                    "downstream HTTP SSE MCP '{server_name}' method '{method}' timed out waiting for event"
                )));
            }
        };

        let Some(chunk_res) = next_chunk else {
            break;
        };
        let bytes = chunk_res.map_err(|e| {
            RpcFailure::TransportClosed(format!(
                "downstream HTTP SSE MCP '{server_name}' stream error: {e}"
            ))
        })?;
        buf.push_str(&String::from_utf8_lossy(&bytes));

        while let Some(nl) = buf.find('\n') {
            let line = buf[..nl].trim().to_string();
            buf.drain(..=nl);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let trimmed = data.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if val.get("method").and_then(|v| v.as_str()) == Some("notifications/progress") {
                if let Some((_, ev)) = parse_progress_notification(&val) {
                    current_deadline =
                        (tokio::time::Instant::now() + inactivity_timeout).min(total_deadline);
                    if let Some(cb) = on_progress {
                        cb(ev);
                    }
                }
                continue;
            }
            if val.get("id").and_then(json_id_to_u64) == Some(target_id) {
                return Ok(val);
            }
            if first_json_fallback.is_none() && (val.get("result").is_some() || val.get("error").is_some()) {
                first_json_fallback = Some(val);
            }
        }
    }

    if let Some(v) = first_json_fallback {
        return Ok(v);
    }
    Err(RpcFailure::Protocol(format!(
        "downstream HTTP SSE MCP '{server_name}' ended without a JSON-RPC response for id={target_id}"
    )))
}

enum ServerHandle {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

impl ServerHandle {
    fn is_alive(&self) -> bool {
        match self {
            ServerHandle::Stdio(s) => s.is_alive(),
            ServerHandle::Http(_) => true,
        }
    }

    fn stderr_snapshot(&self) -> Vec<String> {
        match self {
            ServerHandle::Stdio(s) => s.stderr_snapshot(),
            ServerHandle::Http(_) => Vec::new(),
        }
    }

    async fn send_rpc(
        &self,
        method: &str,
        params: Value,
        inactivity_timeout: Duration,
        max_total_timeout: Duration,
        attach_progress_token: bool,
        on_progress: Option<&(dyn Fn(ProgressEvent) + Send + Sync)>,
    ) -> std::result::Result<Value, RpcFailure> {
        match self {
            ServerHandle::Stdio(s) => {
                s.send_rpc(
                    method,
                    params,
                    inactivity_timeout,
                    max_total_timeout,
                    attach_progress_token,
                    on_progress,
                )
                .await
            }
            ServerHandle::Http(h) => {
                h.send_rpc(
                    method,
                    params,
                    inactivity_timeout,
                    max_total_timeout,
                    attach_progress_token,
                    on_progress,
                )
                .await
            }
        }
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        match self {
            ServerHandle::Stdio(s) => s.send_notification(method, params).await,
            ServerHandle::Http(h) => h.send_notification(method, params).await,
        }
    }

    async fn shutdown(&self) {
        if let ServerHandle::Stdio(s) = self {
            s.shutdown().await;
        }
    }
}

/// Downstream local MCP aggregator:
/// - Imports configured local MCP servers (`~/.gemini/config/mcp_config.json`, `~/.claude.json`,
///   `~/.openclaude/settings.json`, plus `config.toml`).
/// - Persists discovered tool schemas to `<data_dir>/downstream_tools_cache.json` for 0ms `ToolSearch`.
/// - Pre-warms configured servers asynchronously in parallel on startup (non-blocking).
/// - Accelerates `npx [-y] <pkg>[@latest]` via local npm/npx cache fast-path (~10-44x faster).
/// - Multiplexes stdio RPCs with `notifications/progress` timeout-resetting, stderr capture, and
///   automatic dead-handle eviction + reconnect.
pub struct DownstreamMcpHub {
    cfg: DownstreamMcpConfig,
    cache_path: PathBuf,
    specs: HashMap<String, DownstreamServerSpec>,
    fingerprints: HashMap<String, String>,
    connect_locks: HashMap<String, Arc<Mutex<()>>>,
    connections: RwLock<HashMap<String, Arc<ServerHandle>>>,
    cached_tools: RwLock<HashMap<String, Vec<DownstreamToolInfo>>>,
    statuses: RwLock<HashMap<String, DownstreamServerStatus>>,
    http_client: reqwest::Client,
}

impl DownstreamMcpHub {
    pub fn from_config(cfg: &DownstreamMcpConfig, data_dir: &Path) -> Self {
        let mut specs = HashMap::new();

        if cfg.auto_import_local_configs {
            for (name, spec) in load_external_mcp_configs() {
                if name.to_lowercase().contains("laca") {
                    continue;
                }
                specs.entry(name).or_insert(spec);
            }
        }
        for (name, spec) in &cfg.servers {
            if !spec.disabled {
                specs.insert(name.clone(), spec.clone());
            } else {
                specs.remove(name);
            }
        }

        let cache_path = data_dir.join("downstream_tools_cache.json");
        let disk_cache = load_disk_cache(&cache_path);

        let mut fingerprints = HashMap::new();
        let mut connect_locks = HashMap::new();
        let mut cached_tools = HashMap::new();
        let mut statuses = HashMap::new();

        for (name, spec) in &specs {
            let fp = spec_fingerprint(spec);
            fingerprints.insert(name.clone(), fp.clone());
            connect_locks.insert(name.clone(), Arc::new(Mutex::new(())));

            let mut cached_count = 0usize;
            if let Some(entry) = disk_cache.servers.get(name)
                && entry.spec_fingerprint == fp
            {
                cached_count = entry.tools.len();
                cached_tools.insert(name.clone(), entry.tools.clone());
            }

            let (transport, launch_mode, resolved_detail) = if let Some(ref url) = spec.url {
                ("http".to_string(), "http".to_string(), Some(url.clone()))
            } else {
                match resolve_stdio_launch(spec, cfg.resolve_npx_cache) {
                    Ok(r) => ("stdio".to_string(), r.launch_mode, Some(r.detail)),
                    Err(_) => ("stdio".to_string(), "direct".to_string(), spec.command.clone()),
                }
            };

            statuses.insert(
                name.clone(),
                DownstreamServerStatus {
                    name: name.clone(),
                    transport,
                    launch_mode,
                    resolved_detail,
                    state: "idle".to_string(),
                    cached_tools: cached_count,
                    connected: false,
                    last_latency_ms: None,
                    last_error: None,
                    stderr_tail: Vec::new(),
                    updated_at: Utc::now(),
                },
            );
        }

        // No hard client-wide timeout; per-request layered deadlines govern init/list/call.
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();

        Self {
            cfg: cfg.clone(),
            cache_path,
            specs,
            fingerprints,
            connect_locks,
            connections: RwLock::new(HashMap::new()),
            cached_tools: RwLock::new(cached_tools),
            statuses: RwLock::new(statuses),
            http_client,
        }
    }

    pub fn config(&self) -> &DownstreamMcpConfig {
        &self.cfg
    }

    pub fn configured_server_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.specs.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn server_statuses(&self) -> Vec<DownstreamServerStatus> {
        let conns = self.connections.read();
        let mut list: Vec<DownstreamServerStatus> = self
            .statuses
            .read()
            .values()
            .cloned()
            .map(|mut st| {
                if let Some(h) = conns.get(&st.name) {
                    st.connected = h.is_alive();
                    let live_err = h.stderr_snapshot();
                    if !live_err.is_empty() {
                        st.stderr_tail = live_err;
                    }
                } else {
                    st.connected = false;
                }
                st
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn effective_call_options(
        &self,
        server_name: &str,
        override_timeout_ms: Option<u64>,
    ) -> CallToolOptions {
        let default_call_ms = self
            .specs
            .get(server_name)
            .and_then(|s| s.call_timeout_ms)
            .unwrap_or(self.cfg.call_timeout_ms);
        let call_ms = override_timeout_ms
            .unwrap_or(default_call_ms)
            .clamp(1_000, 600_000);
        let max_total_ms = self.cfg.max_total_timeout_ms.max(call_ms).clamp(call_ms, 600_000);
        CallToolOptions {
            call_timeout: Duration::from_millis(call_ms),
            max_total_timeout: Duration::from_millis(max_total_ms),
        }
    }

    /// Launch non-blocking parallel background pre-warming of all configured servers that have
    /// prewarm enabled. Safe to call right after binding the HTTP port.
    pub fn spawn_prewarm(self: Arc<Self>) {
        if !self.cfg.prewarm_on_startup || self.specs.is_empty() {
            return;
        }
        let targets: Vec<String> = self
            .specs
            .iter()
            .filter(|(_, spec)| spec.prewarm.unwrap_or(true))
            .map(|(name, _)| name.clone())
            .collect();
        if targets.is_empty() {
            return;
        }

        for name in targets {
            let hub = self.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                match hub.discover_server_tools_inner(&name, true).await {
                    Ok(tools) => {
                        tracing::info!(
                            "pre-warmed downstream MCP '{}' ({} tools in {}ms)",
                            name,
                            tools.len(),
                            started.elapsed().as_millis()
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "downstream MCP '{}' pre-warm warning ({}ms): {e:#}",
                            name,
                            started.elapsed().as_millis()
                        );
                    }
                }
            });
        }
    }

    /// Force-disconnect and reconnect one server (or `"all"`), refreshing live connections and disk cache.
    pub async fn refresh_servers(&self, target: &str) -> Vec<(String, Result<usize>)> {
        let names: Vec<String> = if target.eq_ignore_ascii_case("all") || target.trim().is_empty() {
            self.configured_server_names()
        } else {
            vec![target.trim().to_string()]
        };

        let futs = names.into_iter().map(|name| async move {
            self.evict_connection(&name).await;
            self.cached_tools.write().remove(&name);
            let res = self
                .discover_server_tools_inner(&name, true)
                .await
                .map(|list| list.len());
            (name, res)
        });
        join_all(futs).await
    }

    /// Connect to a specific downstream server (or return cached tools if already discovered).
    pub async fn discover_server_tools(&self, server_name: &str) -> Result<Vec<DownstreamToolInfo>> {
        self.discover_server_tools_inner(server_name, false).await
    }

    async fn discover_server_tools_inner(
        &self,
        server_name: &str,
        force_live: bool,
    ) -> Result<Vec<DownstreamToolInfo>> {
        if !force_live
            && let Some(list) = self.cached_tools.read().get(server_name).cloned()
        {
            return Ok(list);
        }

        let started = Instant::now();
        let handle = self.get_or_connect(server_name).await?;
        let list_timeout = Duration::from_millis(self.cfg.list_timeout_ms.clamp(2_000, 120_000));
        let resp = handle
            .send_rpc("tools/list", json!({}), list_timeout, list_timeout, false, None)
            .await
            .map_err(|e| anyhow!("tools/list failed on downstream MCP '{server_name}': {e}"))?;

        let raw_tools = resp
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut list = Vec::with_capacity(raw_tools.len());
        for t in raw_tools {
            let Some(tool_name) = t.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let input_schema = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            list.push(DownstreamToolInfo {
                full_name: format!("mcp__{server_name}__{tool_name}"),
                server_name: server_name.to_string(),
                tool_name: tool_name.to_string(),
                description,
                input_schema,
            });
        }

        self.cached_tools
            .write()
            .insert(server_name.to_string(), list.clone());
        self.persist_disk_cache();

        if let Some(st) = self.statuses.write().get_mut(server_name) {
            st.state = "ready".to_string();
            st.cached_tools = list.len();
            st.connected = handle.is_alive();
            st.last_latency_ms = Some(started.elapsed().as_millis() as u64);
            st.last_error = None;
            st.stderr_tail = handle.stderr_snapshot();
            st.updated_at = Utc::now();
        }
        Ok(list)
    }

    /// Search across cached tools and concurrently probe uncached matching servers within a bounded
    /// budget (`<=25s`) so `ToolSearch` stays fast even if one downstream server is slow or warming.
    pub async fn search_tools(
        &self,
        query: &str,
        max_results: usize,
        probe_matching_servers: bool,
    ) -> (Vec<DownstreamToolInfo>, Vec<String>) {
        let q_low = query.to_lowercase();
        let mut errors = Vec::new();

        if probe_matching_servers {
            let to_probe: Vec<String> = {
                let cached = self.cached_tools.read();
                self.specs
                    .keys()
                    .filter(|name| !cached.contains_key(*name))
                    .filter(|name| {
                        let nl = name.to_lowercase();
                        q_low.is_empty()
                            || q_low == "list"
                            || q_low.contains(&nl)
                            || nl.contains(&q_low)
                            || q_low.starts_with(&format!("select:mcp__{nl}__"))
                            || q_low.starts_with(&format!("mcp__{nl}"))
                    })
                    .cloned()
                    .collect()
            };

            if !to_probe.is_empty() {
                let budget = Duration::from_millis(PROBE_SEARCH_BUDGET_MS);
                let futs = to_probe.into_iter().map(|srv| async move {
                    match tokio::time::timeout(budget, self.discover_server_tools_inner(&srv, true)).await {
                        Ok(Ok(_)) => None,
                        Ok(Err(e)) => Some(format!("{srv}: {e:#}")),
                        Err(_) => Some(format!(
                            "{srv}: still warming up (exceeded {}s search probe budget; retry or call ToolSearch(refresh_server=\"{srv}\"))",
                            budget.as_secs()
                        )),
                    }
                });
                for err in join_all(futs).await.into_iter().flatten() {
                    errors.push(err);
                }
            }
        }

        let all_tools: Vec<DownstreamToolInfo> = self
            .cached_tools
            .read()
            .values()
            .flatten()
            .cloned()
            .collect();

        if all_tools.is_empty() {
            return (Vec::new(), errors);
        }

        if let Some(sel) = query.strip_prefix("select:") {
            let wanted: Vec<&str> = sel.split(',').map(|s| s.trim()).collect();
            let matched = all_tools
                .into_iter()
                .filter(|t| {
                    wanted.iter().any(|w| {
                        t.full_name.eq_ignore_ascii_case(w) || t.tool_name.eq_ignore_ascii_case(w)
                    })
                })
                .take(max_results)
                .collect();
            return (matched, errors);
        }

        if query.trim().is_empty() || q_low == "list" {
            return (all_tools.into_iter().take(max_results).collect(), errors);
        }

        let docs: Vec<String> = all_tools
            .iter()
            .map(|t| {
                format!(
                    "{} {} {} {}",
                    t.full_name, t.server_name, t.tool_name, t.description
                )
            })
            .collect();
        let bm25 = Bm25Index::build(&docs);
        let hits: Vec<DownstreamToolInfo> = bm25
            .search(query, max_results)
            .into_iter()
            .map(|(i, _)| all_tools[i].clone())
            .collect();
        (hits, errors)
    }

    /// Invoke a downstream MCP tool (`mcp__<server>__<tool>`) using default configured deadlines.
    pub async fn call_tool(&self, full_name: &str, args: Value) -> Result<Value> {
        let (server_name, _) = parse_downstream_tool_name(full_name)?;
        let opts = self.effective_call_options(server_name, None);
        self.call_tool_with_options(full_name, args, opts, None)
            .await
    }

    /// Invoke a downstream MCP tool with layered deadlines, `notifications/progress` timeout
    /// resetting, stderr diagnostics, and automatic one-shot reconnect on broken/expired transport.
    pub async fn call_tool_with_options(
        &self,
        full_name: &str,
        args: Value,
        opts: CallToolOptions,
        on_progress: Option<&(dyn Fn(ProgressEvent) + Send + Sync)>,
    ) -> Result<Value> {
        let (server_name, tool_name) = parse_downstream_tool_name(full_name)?;
        let started = Instant::now();

        for attempt in 0..2 {
            let handle = self.get_or_connect(server_name).await?;
            let rpc_res = handle
                .send_rpc(
                    "tools/call",
                    json!({
                        "name": tool_name,
                        "arguments": args.clone()
                    }),
                    opts.call_timeout,
                    opts.max_total_timeout,
                    true,
                    on_progress,
                )
                .await;

            match rpc_res {
                Ok(val) => {
                    if let Some(st) = self.statuses.write().get_mut(server_name) {
                        st.state = "ready".to_string();
                        st.connected = handle.is_alive();
                        st.last_latency_ms = Some(started.elapsed().as_millis() as u64);
                        st.last_error = None;
                        st.stderr_tail = handle.stderr_snapshot();
                        st.updated_at = Utc::now();
                    }
                    return Ok(val);
                }
                Err(RpcFailure::TransportClosed(msg)) | Err(RpcFailure::SessionExpired(msg))
                    if attempt == 0 =>
                {
                    tracing::warn!(
                        "downstream MCP '{}' transport/session lost during '{}'; reconnecting once: {}",
                        server_name,
                        tool_name,
                        msg
                    );
                    self.evict_connection(server_name).await;
                    continue;
                }
                Err(err) => {
                    let err_str = err.to_string();
                    if matches!(err, RpcFailure::TransportClosed(_) | RpcFailure::SessionExpired(_)) {
                        self.evict_connection(server_name).await;
                    }
                    if let Some(st) = self.statuses.write().get_mut(server_name) {
                        st.state = "error".to_string();
                        st.connected = self
                            .connections
                            .read()
                            .get(server_name)
                            .map(|h| h.is_alive())
                            .unwrap_or(false);
                        st.last_latency_ms = Some(started.elapsed().as_millis() as u64);
                        st.last_error = Some(err_str.clone());
                        st.stderr_tail = handle.stderr_snapshot();
                        st.updated_at = Utc::now();
                    }
                    bail!("{err_str}");
                }
            }
        }

        bail!("downstream MCP '{server_name}' tool '{tool_name}' failed after reconnect attempt")
    }

    async fn evict_connection(&self, server_name: &str) {
        let old = self.connections.write().remove(server_name);
        if let Some(handle) = old {
            handle.shutdown().await;
        }
        if let Some(st) = self.statuses.write().get_mut(server_name) {
            st.connected = false;
            st.updated_at = Utc::now();
        }
    }

    /// Single-flight connect: concurrent callers for the same server share one connect lock so we
    /// never spawn duplicate child processes. Dead handles are automatically evicted & respawned.
    async fn get_or_connect(&self, server_name: &str) -> Result<Arc<ServerHandle>> {
        // Fast path: live existing connection (bind before `if` so RwLockReadGuard drops before `.await`)
        let existing_fast = self.connections.read().get(server_name).cloned();
        if let Some(existing) = existing_fast {
            if existing.is_alive() {
                return Ok(existing);
            }
            self.evict_connection(server_name).await;
        }

        let lock = self
            .connect_locks
            .get(server_name)
            .cloned()
            .with_context(|| format!("unknown downstream MCP server '{server_name}'"))?;
        let _connect_guard = lock.lock().await;

        // Re-check after acquiring per-server single-flight lock
        let existing_locked = self.connections.read().get(server_name).cloned();
        if let Some(existing) = existing_locked {
            if existing.is_alive() {
                return Ok(existing);
            }
            self.evict_connection(server_name).await;
        }

        let spec = self
            .specs
            .get(server_name)
            .cloned()
            .with_context(|| format!("unknown downstream MCP server '{server_name}'"))?;

        let init_timeout_ms = spec
            .init_timeout_ms
            .unwrap_or(self.cfg.init_timeout_ms)
            .clamp(2_000, 300_000);
        let init_timeout = Duration::from_millis(init_timeout_ms);
        let started = Instant::now();

        if let Some(st) = self.statuses.write().get_mut(server_name) {
            st.state = "warming".to_string();
            st.last_error = None;
            st.updated_at = Utc::now();
        }

        let (handle, launch_mode, resolved_detail) = if let Some(ref url) = spec.url {
            let h = Arc::new(ServerHandle::Http(HttpTransport::new(
                server_name,
                url.clone(),
                spec.headers.clone(),
                self.http_client.clone(),
            )));
            (h, "http".to_string(), Some(url.clone()))
        } else if spec.command.is_some() {
            match StdioTransport::spawn(server_name, &spec, self.cfg.resolve_npx_cache) {
                Ok((stdio, resolved)) => (
                    Arc::new(ServerHandle::Stdio(stdio)),
                    resolved.launch_mode,
                    Some(resolved.detail),
                ),
                Err(e) => {
                    if let Some(st) = self.statuses.write().get_mut(server_name) {
                        st.state = "error".to_string();
                        st.connected = false;
                        st.last_error = Some(format!("{e:#}"));
                        st.updated_at = Utc::now();
                    }
                    return Err(e);
                }
            }
        } else {
            bail!("downstream MCP '{server_name}' has neither 'command' nor 'url'");
        };

        // MCP initialize + notifications/initialized handshake under init_timeout
        let init_res = handle
            .send_rpc(
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "laca-hub", "version": env!("CARGO_PKG_VERSION") }
                }),
                init_timeout,
                init_timeout,
                false,
                None,
            )
            .await;

        if let Err(err) = init_res {
            let stderr_tail = handle.stderr_snapshot();
            handle.shutdown().await;
            let err_msg = err.to_string();
            if let Some(st) = self.statuses.write().get_mut(server_name) {
                st.state = "error".to_string();
                st.launch_mode = launch_mode;
                st.resolved_detail = resolved_detail;
                st.connected = false;
                st.last_latency_ms = Some(started.elapsed().as_millis() as u64);
                st.last_error = Some(err_msg.clone());
                st.stderr_tail = stderr_tail;
                st.updated_at = Utc::now();
            }
            bail!("{err_msg}");
        }

        let _ = handle
            .send_notification("notifications/initialized", json!({}))
            .await;

        self.connections
            .write()
            .insert(server_name.to_string(), handle.clone());

        if let Some(st) = self.statuses.write().get_mut(server_name) {
            st.state = "ready".to_string();
            st.launch_mode = launch_mode;
            st.resolved_detail = resolved_detail;
            st.connected = true;
            st.last_latency_ms = Some(started.elapsed().as_millis() as u64);
            st.last_error = None;
            st.stderr_tail = handle.stderr_snapshot();
            st.updated_at = Utc::now();
        }
        Ok(handle)
    }

    fn persist_disk_cache(&self) {
        let mut out = DiskToolsCache {
            schema_version: TOOLS_CACHE_SCHEMA_VERSION,
            servers: HashMap::new(),
        };
        let cached = self.cached_tools.read();
        for (name, tools) in cached.iter() {
            if let Some(fp) = self.fingerprints.get(name) {
                out.servers.insert(
                    name.clone(),
                    CachedServerTools {
                        spec_fingerprint: fp.clone(),
                        updated_at: Utc::now(),
                        tools: tools.clone(),
                    },
                );
            }
        }
        if let Some(parent) = self.cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&out) {
            let tmp = self.cache_path.with_extension(format!(
                "tmp.{}",
                uuid::Uuid::new_v4().simple()
            ));
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.cache_path);
            }
        }
    }
}

pub fn parse_downstream_tool_name(full_name: &str) -> Result<(&str, &str)> {
    let rest = full_name
        .strip_prefix("mcp__")
        .context("downstream tool name must be formatted as 'mcp__<server>__<tool>'")?;
    rest.split_once("__")
        .context("downstream tool name must be formatted as 'mcp__<server>__<tool>'")
}

fn load_disk_cache(path: &Path) -> DiskToolsCache {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DiskToolsCache::default();
    };
    let Ok(parsed) = serde_json::from_str::<DiskToolsCache>(&raw) else {
        return DiskToolsCache::default();
    };
    if parsed.schema_version != TOOLS_CACHE_SCHEMA_VERSION {
        return DiskToolsCache::default();
    }
    parsed
}

fn spec_fingerprint(spec: &DownstreamServerSpec) -> String {
    let mut h = Sha256::new();
    if let Some(ref c) = spec.command {
        h.update(b"cmd:");
        h.update(c.as_bytes());
    }
    for a in &spec.args {
        h.update(b"|arg:");
        h.update(a.as_bytes());
    }
    if let Some(ref u) = spec.url {
        h.update(b"|url:");
        h.update(u.as_bytes());
    }
    hex::encode(h.finalize())[..16].to_string()
}

fn json_id_to_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
}

fn attach_meta_progress_token(params: &mut Value, token: &str) {
    if let Some(obj) = params.as_object_mut() {
        let meta = obj.entry("_meta").or_insert_with(|| json!({}));
        if let Some(meta_obj) = meta.as_object_mut() {
            meta_obj.insert("progressToken".into(), json!(token));
        }
    }
}

fn parse_progress_notification(val: &Value) -> Option<(String, ProgressEvent)> {
    let params = val.get("params")?;
    let tok_val = params.get("progressToken")?;
    let tok = if let Some(s) = tok_val.as_str() {
        s.to_string()
    } else if let Some(n) = tok_val.as_u64() {
        n.to_string()
    } else {
        return None;
    };
    let progress = params
        .get("progress")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let total = params.get("total").and_then(|v| v.as_f64());
    let message = params
        .get("message")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some((
        tok,
        ProgressEvent {
            progress,
            total,
            message,
        },
    ))
}

fn format_stderr_hint(tail: &VecDeque<String>) -> String {
    if tail.is_empty() {
        return String::new();
    }
    let last_n: Vec<String> = tail.iter().rev().take(8).rev().cloned().collect();
    format!("\n--- recent stderr ---\n{}", last_n.join("\n"))
}

fn terminate_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Resolve a stdio MCP server spec, applying the cached-`npx` fast-path when enabled so
/// `npx -y <pkg>[@latest] [args...]` launches directly via `node <cached_entry>` (~1.2s vs 11-53s).
pub fn resolve_stdio_launch(
    spec: &DownstreamServerSpec,
    resolve_npx_cache: bool,
) -> Result<ResolvedLaunch> {
    let cmd_str = spec
        .command
        .as_deref()
        .context("stdio MCP server spec missing 'command'")?
        .trim();

    if resolve_npx_cache && is_npx_command(cmd_str) {
        let search_roots = default_npx_and_global_roots();
        if let Some(fast) = resolve_npx_from_roots(&spec.args, &search_roots) {
            return Ok(fast);
        }
        return Ok(ResolvedLaunch {
            command: cmd_str.to_string(),
            args: spec.args.clone(),
            launch_mode: if cfg!(windows) {
                "cmd-wrapper".to_string()
            } else {
                "npx".to_string()
            },
            detail: format!("{cmd_str} {}", spec.args.join(" ")),
        });
    }

    // On Windows, avoid `cmd /C` whenever the target resolves directly to an `.exe` so we never
    // orphan child processes behind an intermediate shell.
    if cfg!(windows) {
        if let Some(direct_exe) = find_windows_direct_exe(cmd_str) {
            return Ok(ResolvedLaunch {
                command: direct_exe.display().to_string(),
                args: spec.args.clone(),
                launch_mode: "direct".to_string(),
                detail: format!("{} {}", direct_exe.display(), spec.args.join(" ")),
            });
        }
        let low = cmd_str.to_lowercase();
        let needs_cmd = low.ends_with(".cmd")
            || low.ends_with(".bat")
            || (!low.ends_with(".exe") && !Path::new(cmd_str).is_absolute());
        return Ok(ResolvedLaunch {
            command: cmd_str.to_string(),
            args: spec.args.clone(),
            launch_mode: if needs_cmd {
                "cmd-wrapper".to_string()
            } else {
                "direct".to_string()
            },
            detail: format!("{cmd_str} {}", spec.args.join(" ")),
        });
    }

    Ok(ResolvedLaunch {
        command: cmd_str.to_string(),
        args: spec.args.clone(),
        launch_mode: "direct".to_string(),
        detail: format!("{cmd_str} {}", spec.args.join(" ")),
    })
}

fn is_npx_command(cmd_str: &str) -> bool {
    let name = Path::new(cmd_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd_str)
        .to_lowercase();
    matches!(name.as_str(), "npx" | "npx.cmd" | "npx.exe")
}

fn find_windows_direct_exe(cmd_str: &str) -> Option<PathBuf> {
    let p = Path::new(cmd_str);
    if p.is_absolute() {
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            && p.is_file()
        {
            return Some(p.to_path_buf());
        }
        return None;
    }
    let candidate_name = if cmd_str.to_lowercase().ends_with(".exe") {
        cmd_str.to_string()
    } else {
        format!("{cmd_str}.exe")
    };
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let full = dir.join(&candidate_name);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

fn default_npx_and_global_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(&local).join("npm-cache").join("_npx"));
        }
        if let Ok(roaming) = std::env::var("APPDATA") {
            roots.push(PathBuf::from(&roaming).join("npm").join("node_modules"));
            roots.push(PathBuf::from(&roaming).join("npm-cache").join("_npx"));
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".npm").join("_npx"));
            roots.push(home.join(".npm-global").join("lib").join("node_modules"));
        }
        roots.push(PathBuf::from("/usr/local/lib/node_modules"));
    }
    roots
}

/// Public helper (also unit-tested) that resolves `npx [-y] <pkg>[@latest|@ver] [server_args...]`
/// against candidate `_npx` cache dirs or global `node_modules` dirs into a direct `node` launch.
pub fn resolve_npx_from_roots(
    npx_args: &[String],
    search_roots: &[PathBuf],
) -> Option<ResolvedLaunch> {
    let mut idx = 0usize;
    while idx < npx_args.len() {
        let a = npx_args[idx].as_str();
        if matches!(
            a,
            "-y" | "--yes"
                | "-q"
                | "--quiet"
                | "--no-install"
                | "--prefer-offline"
                | "--offline"
                | "--ignore-existing"
        ) {
            idx += 1;
        } else if a.starts_with('-') {
            // Complex npx options (e.g. -p / --package / -c): fall back safely to npx
            return None;
        } else {
            break;
        }
    }
    if idx >= npx_args.len() {
        return None;
    }

    let pkg_spec = npx_args[idx].as_str();
    let rest_args = &npx_args[idx + 1..];
    let (pkg_name, req_ver) = split_npm_pkg_spec(pkg_spec)?;
    let bin_key = pkg_name.rsplit('/').next().unwrap_or(pkg_name);

    let mut best: Option<((u64, u64, u64), SystemTime, String, PathBuf)> = None;

    for root in search_roots {
        if !root.is_dir() {
            continue;
        }
        let mut candidate_pkg_dirs = Vec::new();
        // Direct global node_modules layout: <root>/<pkg_name>/package.json
        let direct = join_pkg_path(root, pkg_name);
        if direct.join("package.json").is_file() {
            candidate_pkg_dirs.push(direct);
        }
        // `_npx` hash-dir layout: <root>/<hash>/node_modules/<pkg_name>/package.json
        if let Ok(entries) = std::fs::read_dir(root) {
            for ent in entries.flatten() {
                let p = join_pkg_path(&ent.path().join("node_modules"), pkg_name);
                if p.join("package.json").is_file() {
                    candidate_pkg_dirs.push(p);
                }
            }
        }

        for pkg_dir in candidate_pkg_dirs {
            let pkg_json_path = pkg_dir.join("package.json");
            let Ok(raw) = std::fs::read_to_string(&pkg_json_path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let version_str = val
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("0.0.0")
                .to_string();

            if let Some(wanted) = req_ver
                && !wanted.eq_ignore_ascii_case("latest")
                && version_str != wanted
            {
                continue;
            }

            let Some(bin_rel) = extract_package_bin(&val, bin_key) else {
                continue;
            };
            let bin_abs = pkg_dir.join(bin_rel);
            if !bin_abs.is_file() {
                continue;
            }
            let bin_abs = dunce::canonicalize(&bin_abs).unwrap_or(bin_abs);
            let mtime = std::fs::metadata(&pkg_json_path)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let semver_key = parse_semver_tuple(&version_str);

            let is_better = match &best {
                None => true,
                Some((best_ver, best_mtime, _, _)) => {
                    semver_key > *best_ver || (semver_key == *best_ver && mtime > *best_mtime)
                }
            };
            if is_better {
                best = Some((semver_key, mtime, version_str, bin_abs));
            }
        }
    }

    let (_, _, version_str, entry_path) = best?;
    let node_bin = resolve_node_executable();
    let mut final_args = Vec::with_capacity(1 + rest_args.len());
    final_args.push(entry_path.display().to_string());
    final_args.extend(rest_args.iter().cloned());

    Some(ResolvedLaunch {
        command: node_bin,
        args: final_args,
        launch_mode: "node-cache".to_string(),
        detail: format!("node {} ({pkg_name}@{version_str})", entry_path.display()),
    })
}

fn resolve_node_executable() -> String {
    #[cfg(windows)]
    {
        if let Some(p) = find_windows_direct_exe("node") {
            return p.display().to_string();
        }
        let std_path = Path::new(r"C:\Program Files\nodejs\node.exe");
        if std_path.is_file() {
            return std_path.display().to_string();
        }
    }
    "node".to_string()
}

fn split_npm_pkg_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    if spec.is_empty() {
        return None;
    }
    if let Some(rest) = spec.strip_prefix('@') {
        // Scoped package: @scope/pkg[@ver]
        let slash = rest.find('/')?;
        let after_slash = &rest[slash + 1..];
        if let Some(at) = after_slash.find('@') {
            let pkg_end = 1 + slash + 1 + at;
            Some((&spec[..pkg_end], Some(&spec[pkg_end + 1..])))
        } else {
            Some((spec, None))
        }
    } else if let Some(at) = spec.find('@') {
        if at == 0 {
            return None;
        }
        Some((&spec[..at], Some(&spec[at + 1..])))
    } else {
        Some((spec, None))
    }
}

fn join_pkg_path(base: &Path, pkg_name: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for seg in pkg_name.split('/') {
        p.push(seg);
    }
    p
}

fn extract_package_bin(pkg_json: &Value, bin_key: &str) -> Option<String> {
    match pkg_json.get("bin")? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(map) => {
            if let Some(v) = map.get(bin_key).and_then(|v| v.as_str()) {
                return Some(v.trim().to_string());
            }
            map.values()
                .find_map(|v| v.as_str().map(|s| s.trim().to_string()))
        }
        _ => None,
    }
}

fn parse_semver_tuple(v: &str) -> (u64, u64, u64) {
    let core = v.split('-').next().unwrap_or(v);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

/// Auto-discover local MCP configs from `~/.gemini/config/mcp_config.json`, `~/.claude.json`,
/// and `~/.openclaude/settings.json`.
fn load_external_mcp_configs() -> HashMap<String, DownstreamServerSpec> {
    let mut out = HashMap::new();
    let Some(home) = dirs::home_dir() else {
        return out;
    };
    let candidates: Vec<PathBuf> = vec![
        home.join(".gemini/config/mcp_config.json"),
        home.join(".claude.json"),
        home.join(".openclaude/settings.json"),
    ];
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(servers) = val.get("mcpServers").and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, entry) in servers {
            if entry
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                continue;
            }
            let command = entry
                .get("command")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let args = entry
                .get("args")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let env = entry
                .get("env")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let url = entry
                .get("url")
                .or_else(|| entry.get("serverUrl"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let headers = entry
                .get("headers")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            if command.is_some() || url.is_some() {
                out.entry(name.clone()).or_insert(DownstreamServerSpec {
                    command,
                    args,
                    env,
                    url,
                    headers,
                    disabled: false,
                    init_timeout_ms: None,
                    call_timeout_ms: None,
                    prewarm: None,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_newest_npx_cached_package_over_older_version() {
        let tmp = tempfile::tempdir().unwrap();
        let old_dir = tmp.path().join("hash_old/node_modules/chrome-devtools-mcp");
        let new_dir = tmp.path().join("hash_new/node_modules/chrome-devtools-mcp");
        std::fs::create_dir_all(old_dir.join("build/src/bin")).unwrap();
        std::fs::create_dir_all(new_dir.join("out/Default/gen/src/bin")).unwrap();
        std::fs::write(
            old_dir.join("package.json"),
            r#"{"name":"chrome-devtools-mcp","version":"0.20.3","bin":{"chrome-devtools-mcp":"./build/src/bin/chrome-devtools-mcp.js"}}"#,
        )
        .unwrap();
        std::fs::write(old_dir.join("build/src/bin/chrome-devtools-mcp.js"), "// old").unwrap();
        std::fs::write(
            new_dir.join("package.json"),
            r#"{"name":"chrome-devtools-mcp","version":"1.17.0","bin":{"chrome-devtools-mcp":"./out/Default/gen/src/bin/chrome-devtools-mcp.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            new_dir.join("out/Default/gen/src/bin/chrome-devtools-mcp.js"),
            "// new",
        )
        .unwrap();

        let args = vec![
            "-y".into(),
            "chrome-devtools-mcp@latest".into(),
            "--categoryExtensions".into(),
            "--autoConnect".into(),
        ];
        let resolved =
            resolve_npx_from_roots(&args, &[tmp.path().to_path_buf()]).expect("should resolve");
        assert_eq!(resolved.launch_mode, "node-cache");
        assert!(resolved.detail.contains("1.17.0"));
        assert_eq!(resolved.args.len(), 3);
        assert!(resolved.args[0].contains("chrome-devtools-mcp.js"));
        assert_eq!(resolved.args[1], "--categoryExtensions");
        assert_eq!(resolved.args[2], "--autoConnect");
    }

    #[test]
    fn respects_pinned_version_when_resolving_npx_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg_dir = tmp.path().join("h1/node_modules/@scope/my-mcp");
        std::fs::create_dir_all(pkg_dir.join("dist")).unwrap();
        std::fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"@scope/my-mcp","version":"2.3.4","bin":"./dist/cli.js"}"#,
        )
        .unwrap();
        std::fs::write(pkg_dir.join("dist/cli.js"), "// cli").unwrap();

        let exact = resolve_npx_from_roots(
            &["-y".into(), "@scope/my-mcp@2.3.4".into()],
            &[tmp.path().to_path_buf()],
        );
        assert!(exact.is_some());

        let mismatch = resolve_npx_from_roots(
            &["-y".into(), "@scope/my-mcp@9.9.9".into()],
            &[tmp.path().to_path_buf()],
        );
        assert!(mismatch.is_none());
    }
}
