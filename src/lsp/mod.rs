pub mod client;
pub mod config;
pub mod format;

use crate::config::LspConfig;
use crate::lsp::client::LspClient;
use crate::lsp::config::{
    AvailableLspServerInfo, ResolvedLspServer, detect_workspace_root, file_extension,
    install_hint_for_extension, list_available_servers, resolve_server_for_file,
};
use crate::lsp::format::{
    format_call_hierarchy_prepare, format_definition_result, format_diagnostics,
    format_document_symbol_result, format_hover_result, format_incoming_calls,
    format_outgoing_calls, format_references_result, format_workspace_symbol_result,
    normalized_path_key,
};
use crate::security::PathGuard;
use anyhow::{Context, Result, bail};
use parking_lot::RwLock;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspOperation {
    GoToDefinition,
    FindReferences,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    GoToImplementation,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
    Diagnostics,
}

impl LspOperation {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "goToDefinition" => Ok(Self::GoToDefinition),
            "findReferences" => Ok(Self::FindReferences),
            "hover" => Ok(Self::Hover),
            "documentSymbol" => Ok(Self::DocumentSymbol),
            "workspaceSymbol" => Ok(Self::WorkspaceSymbol),
            "goToImplementation" => Ok(Self::GoToImplementation),
            "prepareCallHierarchy" => Ok(Self::PrepareCallHierarchy),
            "incomingCalls" => Ok(Self::IncomingCalls),
            "outgoingCalls" => Ok(Self::OutgoingCalls),
            "diagnostics" => Ok(Self::Diagnostics),
            other => bail!(
                "unsupported LSP operation '{other}'. Expected one of: goToDefinition, findReferences, hover, documentSymbol, workspaceSymbol, goToImplementation, prepareCallHierarchy, incomingCalls, outgoingCalls, diagnostics"
            ),
        }
    }

    pub fn requires_position(self) -> bool {
        matches!(
            self,
            Self::GoToDefinition
                | Self::FindReferences
                | Self::Hover
                | Self::GoToImplementation
                | Self::PrepareCallHierarchy
                | Self::IncomingCalls
                | Self::OutgoingCalls
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveLspInstanceStatus {
    pub server: String,
    pub source: String,
    pub workspace_root: String,
    pub state: String,
    pub opened_docs: usize,
    pub restart_count: u32,
    pub idle_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LspStatusSnapshot {
    pub enabled: bool,
    pub available_servers: Vec<AvailableLspServerInfo>,
    pub active_instances: Vec<ActiveLspInstanceStatus>,
}

struct ManagedLspInstance {
    spec: ResolvedLspServer,
    workspace_root: PathBuf,
    client: Option<Arc<LspClient>>,
    restart_count: u32,
    last_error: Option<String>,
}

pub struct LspManager {
    instances: RwLock<HashMap<String, ManagedLspInstance>>,
    start_locks: RwLock<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            instances: RwLock::new(HashMap::new()),
            start_locks: RwLock::new(HashMap::new()),
        }
    }

    fn instance_key(server_name: &str, workspace_root: &Path) -> String {
        format!("{}::{}", server_name, normalized_path_key(workspace_root))
    }

    fn start_lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        if let Some(lock) = self.start_locks.read().get(key) {
            return lock.clone();
        }
        let mut map = self.start_locks.write();
        map.entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn get_or_spawn_client(
        &self,
        spec: ResolvedLspServer,
        workspace_root: PathBuf,
    ) -> Result<Arc<LspClient>> {
        let key = Self::instance_key(&spec.name, &workspace_root);
        if let Some(inst) = self.instances.read().get(&key)
            && let Some(ref c) = inst.client
            && c.is_alive()
        {
            c.touch();
            return Ok(c.clone());
        }

        let lock = self.start_lock_for(&key);
        let _guard = lock.lock().await;

        let prev_restarts = {
            let map = self.instances.read();
            if let Some(inst) = map.get(&key) {
                if let Some(ref c) = inst.client
                    && c.is_alive()
                {
                    c.touch();
                    return Ok(c.clone());
                }
                if inst.client.is_some() && inst.restart_count >= spec.max_restarts {
                    bail!(
                        "LSP server '{}' crashed and reached max restarts ({}). Last error: {}",
                        spec.name,
                        spec.max_restarts,
                        inst.last_error.as_deref().unwrap_or("unknown")
                    );
                }
                if inst.client.is_some() {
                    inst.restart_count + 1
                } else {
                    inst.restart_count
                }
            } else {
                0
            }
        };

        match LspClient::spawn_and_initialize(&spec, workspace_root.clone()).await {
            Ok(client) => {
                self.instances.write().insert(
                    key,
                    ManagedLspInstance {
                        spec,
                        workspace_root,
                        client: Some(client.clone()),
                        restart_count: prev_restarts,
                        last_error: None,
                    },
                );
                Ok(client)
            }
            Err(err) => {
                let err_msg = format!("{err:#}");
                self.instances.write().insert(
                    key,
                    ManagedLspInstance {
                        spec,
                        workspace_root,
                        client: None,
                        restart_count: prev_restarts.saturating_add(1),
                        last_error: Some(err_msg),
                    },
                );
                Err(err)
            }
        }
    }

    /// Execute a single LSP operation on `file_path` (1-based `line` and `character`).
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_operation(
        &self,
        cfg: &LspConfig,
        guard: &PathGuard,
        session_cwd: &Path,
        operation: LspOperation,
        file_path: &Path,
        line_1based: u32,
        character_1based: u32,
        query: Option<&str>,
    ) -> Result<String> {
        if !cfg.enabled {
            bail!("LSP tool is disabled in config.toml ([lsp] enabled = false).");
        }
        if !file_path.exists() {
            bail!("File does not exist: {}", file_path.display());
        }
        if !file_path.is_file() {
            bail!("Path is not a file: {}", file_path.display());
        }

        let workspace_root = detect_workspace_root(file_path, session_cwd, guard);
        let Some(spec) = resolve_server_for_file(cfg, file_path, &workspace_root) else {
            let ext = file_extension(file_path).unwrap_or_else(|| "<no extension>".to_string());
            let hint = install_hint_for_extension(&ext)
                .map(|h| format!(" {h}"))
                .unwrap_or_default();
            bail!(
                "No LSP server available for file type: {ext}.{hint} You can also configure custom servers in `config.toml` under `[lsp.servers]` or a project `.lsp.json`."
            );
        };

        let effective_root = spec
            .workspace_folder_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() && (!guard.is_restricted() || guard.is_path_allowed(p)))
            .unwrap_or(workspace_root);

        let client = self
            .get_or_spawn_client(spec, effective_root.clone())
            .await?;

        let uri = client.ensure_file_synced(file_path).await?;
        let pos = json!({
            "line": line_1based.saturating_sub(1),
            "character": character_1based.saturating_sub(1)
        });
        let timeout = Duration::from_millis(cfg.request_timeout_ms.clamp(2_000, 45_000));

        let output = match operation {
            LspOperation::GoToDefinition => {
                let res = client
                    .send_request(
                        "textDocument/definition",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing goToDefinition")?;
                format_definition_result(&res, session_cwd, false).await
            }
            LspOperation::GoToImplementation => {
                let res = client
                    .send_request(
                        "textDocument/implementation",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing goToImplementation")?;
                format_definition_result(&res, session_cwd, true).await
            }
            LspOperation::FindReferences => {
                let res = client
                    .send_request(
                        "textDocument/references",
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                            "context": { "includeDeclaration": true }
                        }),
                        timeout,
                    )
                    .await
                    .context("Error performing findReferences")?;
                format_references_result(&res, session_cwd).await
            }
            LspOperation::Hover => {
                let res = client
                    .send_request(
                        "textDocument/hover",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing hover")?;
                format_hover_result(&res)
            }
            LspOperation::DocumentSymbol => {
                let res = client
                    .send_request(
                        "textDocument/documentSymbol",
                        json!({ "textDocument": { "uri": uri } }),
                        timeout,
                    )
                    .await
                    .context("Error performing documentSymbol")?;
                format_document_symbol_result(&res, session_cwd).await
            }
            LspOperation::WorkspaceSymbol => {
                let q = query.unwrap_or("");
                let res = client
                    .send_request("workspace/symbol", json!({ "query": q }), timeout)
                    .await
                    .context("Error performing workspaceSymbol")?;
                format_workspace_symbol_result(&res, session_cwd).await
            }
            LspOperation::PrepareCallHierarchy => {
                let res = client
                    .send_request(
                        "textDocument/prepareCallHierarchy",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing prepareCallHierarchy")?;
                format_call_hierarchy_prepare(&res, session_cwd)
            }
            LspOperation::IncomingCalls => {
                let prep = client
                    .send_request(
                        "textDocument/prepareCallHierarchy",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing incomingCalls (prepareCallHierarchy)")?;
                let Some(first_item) = prep.as_array().and_then(|a| a.first()).cloned() else {
                    return Ok("No call hierarchy item found at this position".to_string());
                };
                let res = client
                    .send_request(
                        "callHierarchy/incomingCalls",
                        json!({ "item": first_item }),
                        timeout,
                    )
                    .await
                    .context("Error performing incomingCalls")?;
                format_incoming_calls(&res, session_cwd)
            }
            LspOperation::OutgoingCalls => {
                let prep = client
                    .send_request(
                        "textDocument/prepareCallHierarchy",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                        timeout,
                    )
                    .await
                    .context("Error performing outgoingCalls (prepareCallHierarchy)")?;
                let Some(first_item) = prep.as_array().and_then(|a| a.first()).cloned() else {
                    return Ok("No call hierarchy item found at this position".to_string());
                };
                let res = client
                    .send_request(
                        "callHierarchy/outgoingCalls",
                        json!({ "item": first_item }),
                        timeout,
                    )
                    .await
                    .context("Error performing outgoingCalls")?;
                format_outgoing_calls(&res, session_cwd)
            }
            LspOperation::Diagnostics => {
                // Try LSP 3.17 pull diagnostics if advertised by the server; otherwise wait briefly
                // for push `publishDiagnostics` after `didOpen`/`didChange`.
                let mut diags = if client.supports_pull_diagnostic() {
                    match client
                        .send_request(
                            "textDocument/diagnostic",
                            json!({ "textDocument": { "uri": uri } }),
                            timeout.min(Duration::from_secs(10)),
                        )
                        .await
                    {
                        Ok(val) => val
                            .get("items")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default(),
                        Err(_) => client.get_diagnostics_for_path(file_path),
                    }
                } else {
                    let cached = client.get_diagnostics_for_path(file_path);
                    if cached.is_empty() {
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        client.get_diagnostics_for_path(file_path)
                    } else {
                        cached
                    }
                };
                if diags.is_empty() {
                    diags = client.get_diagnostics_for_path(file_path);
                }
                format_diagnostics(&uri, &diags, session_cwd)
            }
        };

        Ok(output)
    }

    /// Notify any already-running LSP servers whose workspace & extension match `file_path`
    /// that LACA `Edit` or `Write` updated the file on disk. Never cold-spawns new servers.
    pub async fn notify_file_saved(&self, file_path: &Path, content: &str) {
        let Some(ext) = file_extension(file_path) else {
            return;
        };
        let file_key = normalized_path_key(file_path);
        let targets: Vec<Arc<LspClient>> = {
            let map = self.instances.read();
            map.values()
                .filter_map(|inst| {
                    let client = inst.client.as_ref()?;
                    if !client.is_alive() {
                        return None;
                    }
                    if !inst.spec.extension_to_language.contains_key(&ext) {
                        return None;
                    }
                    let root_key = normalized_path_key(&inst.workspace_root);
                    if file_key.starts_with(&root_key) {
                        Some(client.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };

        for client in targets {
            let _ = client.notify_file_saved(file_path, content).await;
        }
    }

    /// Reap idle LSP servers exceeding `idle_timeout_secs` (no-op if `idle_timeout_secs == 0`).
    pub async fn reap_idle(&self, idle_timeout_secs: u64) {
        if idle_timeout_secs == 0 {
            return;
        }
        let max_idle = Duration::from_secs(idle_timeout_secs);
        let expired: Vec<(String, Arc<LspClient>)> = {
            let map = self.instances.read();
            map.iter()
                .filter_map(|(k, inst)| {
                    let c = inst.client.as_ref()?;
                    if !c.is_alive() || c.idle_duration() >= max_idle {
                        Some((k.clone(), c.clone()))
                    } else {
                        None
                    }
                })
                .collect()
        };
        for (k, client) in expired {
            tracing::info!(
                "shutting down idle LSP server '{}' ({})",
                client.server_name,
                client.workspace_root.display()
            );
            client.shutdown().await;
            self.instances.write().remove(&k);
        }
    }

    pub fn status_snapshot(&self, cfg: &LspConfig) -> LspStatusSnapshot {
        let available_servers = list_available_servers(cfg);
        let mut active_instances: Vec<ActiveLspInstanceStatus> = self
            .instances
            .read()
            .values()
            .map(|inst| {
                let (state, opened_docs, idle_secs) = match &inst.client {
                    Some(c) if c.is_alive() => {
                        ("ready".to_string(), c.opened_doc_count(), c.idle_duration().as_secs())
                    }
                    Some(_) => ("stopped".to_string(), 0, 0),
                    None => ("error".to_string(), 0, 0),
                };
                ActiveLspInstanceStatus {
                    server: inst.spec.name.clone(),
                    source: inst.spec.source.clone(),
                    workspace_root: inst.workspace_root.to_string_lossy().to_string(),
                    state,
                    opened_docs,
                    restart_count: inst.restart_count,
                    idle_secs,
                    last_error: inst.last_error.clone(),
                }
            })
            .collect();
        active_instances.sort_by(|a, b| a.server.cmp(&b.server));
        LspStatusSnapshot {
            enabled: cfg.enabled,
            available_servers,
            active_instances,
        }
    }

    pub async fn shutdown_all(&self) {
        let clients: Vec<Arc<LspClient>> = {
            let mut map = self.instances.write();
            map.drain().filter_map(|(_, inst)| inst.client).collect()
        };
        for c in clients {
            c.shutdown().await;
        }
    }
}
