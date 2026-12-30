use crate::mcp::downstream::{CallToolOptions, parse_downstream_tool_name};
use crate::recommendations::deps::{find_node_runtime, find_python_runtime};
use crate::security::AccessMode;
use crate::state::{AppState, AuditEventDetail, AuditEventPayload, TaskKind, TaskStatus};
use crate::tools;
use crate::tools::tool_search::{format_mcp_tool_result, invoke_deferred_builtin};
use anyhow::{Context, Result, bail};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::future::join_all;
use parking_lot::Mutex;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;

pub const DEFAULT_SYNC_WAIT_MS: u64 = 45_000;
pub const MAX_SYNC_WAIT_MS: u64 = 48_000;
const MIN_NODE_MAJOR: u32 = 20;
const MIN_PYTHON_MAJOR: u32 = 3;
const MIN_PYTHON_MINOR: u32 = 10;
const MAX_SCRIPT_OUTPUT_CHARS: usize = 24_000;
const MAX_CAPTURE_BUFFER_CHARS: usize = 256 * 1024;
const MAX_BRIDGE_BATCH_CALLS: usize = 100;
const MAX_BRIDGE_CONCURRENCY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptLanguage {
    Python,
    JavaScript,
}

impl ScriptLanguage {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScriptLanguage::Python => "python",
            ScriptLanguage::JavaScript => "javascript",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpScriptArgs {
    /// Script runtime language: "python" or "javascript" (inferred from `script_file` if omitted; defaults to "python").
    pub language: Option<String>,
    /// Inline Python or JavaScript code with pre-injected `mcp` / `laca` SDK and `ARGS`.
    pub code: Option<String>,
    /// Optional path to an existing local `.py` / `.js` / `.mjs` script file (validated by PathGuard).
    pub script_file: Option<String>,
    /// Optional JSON object exposed to the script as `ARGS` and `mcp.args`.
    #[serde(default)]
    pub args: Value,
    /// Optional working directory for the script process (validated by PathGuard; defaults to session CWD).
    pub cwd: Option<String>,
    /// Foreground wait cap in ms before auto-promoting to Monitor `script-<id>` (default 45000, max 48000).
    pub sync_wait_ms: Option<u64>,
    /// Launch immediately in background and return a `Monitor` `script-<id>` handle.
    pub run_in_background: Option<bool>,
    /// Total wall-clock ceiling in seconds (default 1800 = 30 min; 0 = unlimited until exit/idle/stop).
    pub timeout_secs: Option<u64>,
    /// Idle/no-activity watchdog in seconds (default 300 = 5 min; 0 = disabled).
    pub idle_timeout_secs: Option<u64>,
    /// Optional soft cap on bridged MCP tool calls (0 or omitted = unlimited).
    pub max_calls: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
struct BridgeImageBlock {
    mime_type: String,
    data: String,
}

#[derive(Debug, Clone, Serialize)]
struct BridgeCallResponse {
    ok: bool,
    tool: String,
    text: String,
    json: Option<Value>,
    images: Vec<BridgeImageBlock>,
    raw: Value,
    error: Option<String>,
    elapsed_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BridgeCallRequest {
    tool: String,
    server: Option<String>,
    #[serde(default)]
    arguments: Value,
    timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct BridgeBatchRequest {
    calls: Vec<BridgeCallRequest>,
    mode: Option<String>,
    max_concurrency: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct BridgeToolsRequest {
    query: Option<String>,
    max_results: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct BridgeLogRequest {
    message: String,
}

#[derive(Debug, Deserialize)]
struct BridgeResultRequest {
    value: Value,
}

#[derive(Debug, Deserialize)]
struct BridgeCheckpointRequest {
    action: String,
    key: Option<String>,
    value: Option<String>,
}

struct BridgeContext {
    state: Arc<AppState>,
    session_id: String,
    task_id: String,
    token: String,
    child_depth: usize,
    max_calls: usize,
    call_count: Arc<AtomicUsize>,
    error_count: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicU64>,
    explicit_result: Arc<Mutex<Option<Value>>>,
}

impl BridgeContext {
    fn touch_activity(&self) {
        self.last_activity_ms.store(now_epoch_ms(), Ordering::Relaxed);
    }

    fn check_auth(&self, headers: &HeaderMap) -> bool {
        let Some(raw) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let Some(provided) = raw.strip_prefix("Bearer ") else {
            return false;
        };
        constant_time_eq_str(provided, &self.token)
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    ab.ct_eq(bb).into()
}

pub fn resolve_language(
    explicit: Option<&str>,
    script_file: Option<&str>,
) -> Result<ScriptLanguage> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return match raw.to_ascii_lowercase().as_str() {
            "python" | "py" | "python3" => Ok(ScriptLanguage::Python),
            "javascript" | "js" | "node" | "nodejs" | "mjs" => Ok(ScriptLanguage::JavaScript),
            other => bail!(
                "unsupported McpScript language '{other}' (expected 'python' or 'javascript')"
            ),
        };
    }
    if let Some(path) = script_file {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        return match ext.as_str() {
            "py" => Ok(ScriptLanguage::Python),
            "js" | "mjs" | "cjs" => Ok(ScriptLanguage::JavaScript),
            _ => Ok(ScriptLanguage::Python),
        };
    }
    Ok(ScriptLanguage::Python)
}

pub fn resolve_bridge_tool_name(raw_tool: &str, server: Option<&str>) -> Result<String> {
    let trimmed = raw_tool.trim();
    if trimmed.is_empty() {
        bail!("bridge call 'tool' name must not be empty");
    }
    if trimmed.starts_with("mcp__") || trimmed.starts_with("builtin__") {
        return Ok(trimmed.to_string());
    }
    if let Some(srv) = server.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(format!("mcp__{srv}__{trimmed}"));
    }
    Ok(trimmed.to_string())
}

fn extract_mcp_images(raw_val: &Value) -> Vec<BridgeImageBlock> {
    let mut images = Vec::new();
    let Some(content) = raw_val.get("content").and_then(|v| v.as_array()) else {
        return images;
    };
    for block in content {
        if block.get("type").and_then(|t| t.as_str()) == Some("image")
            && let Some(data) = block.get("data").and_then(|d| d.as_str())
        {
            let mime = block
                .get("mimeType")
                .or_else(|| block.get("mime_type"))
                .and_then(|m| m.as_str())
                .unwrap_or("image/png")
                .to_string();
            images.push(BridgeImageBlock {
                mime_type: mime,
                data: data.to_string(),
            });
        }
    }
    images
}

fn parse_smart_json(raw_val: Option<&Value>, text: &str) -> Option<Value> {
    if let Some(structured) = raw_val.and_then(|v| v.get("structuredContent"))
        && !structured.is_null()
    {
        return Some(structured.clone());
    }
    let trimmed = text.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        serde_json::from_str::<Value>(trimmed).ok()
    } else {
        None
    }
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    execute_at_depth(state, session_id, raw_args, 0, None).await
}

pub async fn execute_with_sync_cap(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    execute_at_depth(state, session_id, raw_args, 0, sync_cap_override_ms).await
}

pub async fn execute_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    depth: usize,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    let script_cfg = state.config.read().script.clone();
    let max_depth = script_cfg.max_nesting_depth;
    if depth >= max_depth {
        bail!(
            "McpScript nesting depth limit reached (depth={depth}, max_nesting_depth={max_depth}). Increase `[script] max_nesting_depth` in config.toml if deeper nesting is required."
        );
    }

    let args: McpScriptArgs =
        serde_json::from_value(raw_args).context("invalid McpScript arguments")?;
    let has_code = args
        .code
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty());
    let has_file = args
        .script_file
        .as_deref()
        .is_some_and(|f| !f.trim().is_empty());
    if !has_code && !has_file {
        bail!("McpScript requires either `code` (inline Python/JavaScript) or `script_file`");
    }
    if has_code && has_file {
        bail!("McpScript accepts either `code` or `script_file`, not both at once");
    }

    let language = resolve_language(args.language.as_deref(), args.script_file.as_deref())?;
    let base_cwd = state.session_cwd(session_id);

    let work_cwd = match args.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => {
            let resolved = state.guard.read().resolve_path(p, &base_cwd, AccessMode::Read)?;
            if !resolved.is_dir() {
                bail!("McpScript cwd '{}' is not a directory", resolved.display());
            }
            resolved
        }
        None => base_cwd.clone(),
    };

    let resolved_script_file: Option<PathBuf> = match args.script_file.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            let resolved = state.guard.read().resolve_path(p, &work_cwd, AccessMode::Read)?;
            if !resolved.is_file() {
                bail!("McpScript script_file '{}' does not exist", resolved.display());
            }
            Some(resolved)
        }
        _ => None,
    };

    // Probe required host runtime upfront so errors are immediate and actionable.
    let (runtime_prog, runtime_prefix_args, runtime_label) = match language {
        ScriptLanguage::Python => {
            let Some(info) = find_python_runtime(MIN_PYTHON_MAJOR, MIN_PYTHON_MINOR) else {
                bail!(
                    "Python >= {MIN_PYTHON_MAJOR}.{MIN_PYTHON_MINOR} is required for McpScript(language=\"python\") but was not found on PATH. Run `laca setup` to auto-install Python or install from https://www.python.org/downloads/."
                );
            };
            (info.program, info.prefix_args, info.version)
        }
        ScriptLanguage::JavaScript => {
            let Some((node_path, ver)) = find_node_runtime(MIN_NODE_MAJOR) else {
                bail!(
                    "Node.js >= {MIN_NODE_MAJOR} is required for McpScript(language=\"javascript\") but was not found on PATH. Run `laca setup` to auto-install Node.js LTS or install from https://nodejs.org/."
                );
            };
            (node_path, Vec::new(), format!("Node.js {ver}"))
        }
    };

    let timeout_secs = args.timeout_secs.unwrap_or(script_cfg.default_timeout_secs);
    let idle_timeout_secs = args
        .idle_timeout_secs
        .unwrap_or(script_cfg.default_idle_timeout_secs);
    let max_calls = args.max_calls.unwrap_or(0);
    let run_bg = args.run_in_background.unwrap_or(false);

    let is_stdio = session_id.starts_with("stdio-");
    let cfg_sync = script_cfg.sync_wait_ms.clamp(2_000, MAX_SYNC_WAIT_MS);
    let requested_sync = args
        .sync_wait_ms
        .unwrap_or(cfg_sync.min(DEFAULT_SYNC_WAIT_MS))
        .clamp(1_000, MAX_SYNC_WAIT_MS);
    let mut effective_sync_ms = if run_bg {
        0
    } else if is_stdio {
        if timeout_secs == 0 {
            u64::MAX / 2
        } else {
            timeout_secs.saturating_mul(1000)
        }
    } else {
        requested_sync
    };
    if let Some(cap) = sync_cap_override_ms {
        effective_sync_ms = effective_sync_ms.min(cap);
    }

    let source_label = match (&resolved_script_file, &args.code) {
        (Some(path), _) => path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("script")
            .to_string(),
        (None, Some(code)) => {
            let first = code
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//"))
                .unwrap_or("inline");
            let short: String = first.chars().take(48).collect();
            short
        }
        _ => "inline".to_string(),
    };
    let desc = format!("McpScript({}: {source_label})", language.as_str());

    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (task_id, notify) = state
        .bg_tasks
        .register("script", TaskKind::Script, desc, cancel_tx);

    // Prepare isolated per-run temporary SDK directory under `<data_dir>/script_runs/<task_id>`.
    let run_dir = state.data_dir.join("script_runs").join(&task_id);
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed creating script runtime dir {}", run_dir.display()))?;

    let args_value = if args.args.is_null() {
        json!({})
    } else {
        args.args.clone()
    };
    let args_json = serde_json::to_string(&args_value).unwrap_or_else(|_| "{}".to_string());

    // Write zero-dependency SDK helpers and runner entrypoint.
    let (entrypoint_args, extra_env) = prepare_script_files(
        &run_dir,
        language,
        args.code.as_deref(),
        resolved_script_file.as_deref(),
    )?;

    // Start ephemeral per-run loopback RPC bridge on 127.0.0.1:0 with random 256-bit Bearer token.
    let mut token_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut token_bytes);
    let token = hex::encode(token_bytes);

    let call_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicU64::new(now_epoch_ms()));
    let explicit_result: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

    let bridge_ctx = Arc::new(BridgeContext {
        state: state.clone(),
        session_id: session_id.to_string(),
        task_id: task_id.clone(),
        token: token.clone(),
        child_depth: depth + 1,
        max_calls,
        call_count: call_count.clone(),
        error_count: error_count.clone(),
        last_activity_ms: last_activity_ms.clone(),
        explicit_result: explicit_result.clone(),
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("failed binding ephemeral loopback bridge for McpScript")?;
    let bridge_addr = listener.local_addr()?;
    let bridge_url = format!("http://{bridge_addr}");

    let bridge_router = Router::new()
        .route("/call", post(bridge_call_handler))
        .route("/batch", post(bridge_batch_handler))
        .route("/tools", post(bridge_tools_handler))
        .route("/log", post(bridge_log_handler))
        .route("/result", post(bridge_result_handler))
        .route("/checkpoint", post(bridge_checkpoint_handler))
        .with_state(bridge_ctx);

    let (bridge_shutdown_tx, bridge_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, bridge_router)
            .with_graceful_shutdown(async move {
                let _ = bridge_shutdown_rx.await;
            })
            .await;
    });

    // Spawn the host Python or Node.js script child process (isolated from parent console on Windows).
    let mut cmd = Command::new(&runtime_prog);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(&runtime_prefix_args)
        .args(&entrypoint_args)
        .current_dir(&work_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("LACA_BRIDGE_URL", &bridge_url)
        .env("LACA_BRIDGE_TOKEN", &token)
        .env("LACA_ARGS_JSON", &args_json)
        .env("LACA_SCRIPT_TASK_ID", &task_id);
    if language == ScriptLanguage::Python {
        cmd.env("PYTHONUNBUFFERED", "1")
            .env("PYTHONIOENCODING", "utf-8");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = bridge_shutdown_tx.send(());
            let _ = std::fs::remove_dir_all(&run_dir);
            state
                .bg_tasks
                .finish(&task_id, TaskStatus::Failed, None, Some(format!("{err}")));
            bail!(
                "failed launching {} ({}): {err}",
                runtime_label,
                runtime_prog.display()
            );
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    state.bg_tasks.push_line(
        &task_id,
        format!(
            "Started {} ({runtime_label}) in {} (depth={}/{max_depth}, timeout={}s, idle={}s, max_calls={})",
            language.as_str(),
            work_cwd.display(),
            depth + 1,
            if timeout_secs == 0 {
                "unlimited".to_string()
            } else {
                timeout_secs.to_string()
            },
            if idle_timeout_secs == 0 {
                "off".to_string()
            } else {
                idle_timeout_secs.to_string()
            },
            if max_calls == 0 {
                "unlimited".to_string()
            } else {
                max_calls.to_string()
            }
        ),
    );

    let started = Instant::now();
    let bg_state = state.clone();
    let bg_task_id = task_id.clone();
    let bg_lang = language.as_str().to_string();
    let bg_call_count = call_count.clone();
    let bg_error_count = error_count.clone();
    let bg_activity = last_activity_ms.clone();
    let bg_explicit_result = explicit_result.clone();
    let bg_run_dir = run_dir.clone();

    tokio::spawn(async move {
        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));

        let out_handle = stdout_pipe.map(|pipe| {
            let st = bg_state.clone();
            let tid = bg_task_id.clone();
            let buf = stdout_buf.clone();
            let act = bg_activity.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    act.store(now_epoch_ms(), Ordering::Relaxed);
                    st.bg_tasks.push_line(&tid, line.clone());
                    let mut guard = buf.lock();
                    if guard.len() < MAX_CAPTURE_BUFFER_CHARS {
                        guard.push_str(&line);
                        guard.push('\n');
                    }
                }
            })
        });

        let err_handle = stderr_pipe.map(|pipe| {
            let st = bg_state.clone();
            let tid = bg_task_id.clone();
            let buf = stderr_buf.clone();
            let act = bg_activity.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    act.store(now_epoch_ms(), Ordering::Relaxed);
                    st.bg_tasks.push_line(&tid, format!("[stderr] {line}"));
                    let mut guard = buf.lock();
                    if guard.len() < MAX_CAPTURE_BUFFER_CHARS {
                        guard.push_str(&line);
                        guard.push('\n');
                    }
                }
            })
        });

        let wall_deadline = if timeout_secs > 0 {
            Some(tokio::time::Instant::now() + Duration::from_secs(timeout_secs))
        } else {
            None
        };
        let mut watchdog = tokio::time::interval(Duration::from_secs(2));
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut exit_code: Option<i32> = None;
        let mut abort_reason: Option<String> = None;
        let mut final_status = TaskStatus::Completed;

        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.kill().await;
                    final_status = TaskStatus::Stopped;
                    abort_reason = Some("Stopped by Monitor(action=\"stop\").".to_string());
                    break;
                }
                status_res = child.wait() => {
                    match status_res {
                        Ok(status) => {
                            exit_code = status.code();
                            if !status.success() {
                                final_status = TaskStatus::Failed;
                            }
                        }
                        Err(err) => {
                            final_status = TaskStatus::Failed;
                            abort_reason = Some(format!("failed waiting on script process: {err}"));
                        }
                    }
                    break;
                }
                _ = watchdog.tick() => {
                    if let Some(deadline) = wall_deadline
                        && tokio::time::Instant::now() >= deadline
                    {
                        let _ = child.kill().await;
                        final_status = TaskStatus::Failed;
                        abort_reason = Some(format!(
                            "wall-clock timeout_secs={timeout_secs}s reached (script killed cleanly; increase `timeout_secs` or set `timeout_secs: 0` for unlimited autonomous runs)"
                        ));
                        break;
                    }
                    if idle_timeout_secs > 0 {
                        let last = bg_activity.load(Ordering::Relaxed);
                        let idle_ms = now_epoch_ms().saturating_sub(last);
                        if idle_ms >= idle_timeout_secs.saturating_mul(1000) {
                            let _ = child.kill().await;
                            final_status = TaskStatus::Failed;
                            abort_reason = Some(format!(
                                "idle watchdog fired after {}s with zero stdout/stderr/bridge activity (limit idle_timeout_secs={idle_timeout_secs}s; emit `mcp.log(...)` periodically or set `idle_timeout_secs: 0`)",
                                idle_ms / 1000
                            ));
                            break;
                        }
                    }
                }
            }
        }

        // Wait briefly for stdout/stderr readers to flush trailing output before finishing.
        if let Some(h) = out_handle {
            let _ = tokio::time::timeout(Duration::from_secs(2), h).await;
        }
        if let Some(h) = err_handle {
            let _ = tokio::time::timeout(Duration::from_secs(2), h).await;
        }

        // Tear down ephemeral loopback bridge and clean up per-run temp directory.
        let _ = bridge_shutdown_tx.send(());
        let _ = std::fs::remove_dir_all(&bg_run_dir);

        let total_calls = bg_call_count.load(Ordering::Relaxed);
        let total_errors = bg_error_count.load(Ordering::Relaxed);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let stdout_text = stdout_buf.lock().clone();
        let stderr_text = stderr_buf.lock().clone();
        let result_val = bg_explicit_result.lock().clone();

        let rendered = render_script_report(
            &bg_lang,
            &final_status,
            exit_code,
            elapsed_ms,
            total_calls,
            total_errors,
            abort_reason.as_deref(),
            result_val.as_ref(),
            &stdout_text,
            &stderr_text,
        );
        let compacted = bg_state.spillovers.compact_or_spill(
            "McpScript",
            &format!("script-{bg_lang}-{total_calls}calls"),
            &rendered,
            MAX_SCRIPT_OUTPUT_CHARS,
        );
        // Keep background notification quiet for quick sync runs, notify when promoted to Monitor.
        let promoted_to_bg = {
            let elapsed_s = started.elapsed().as_secs();
            elapsed_s >= 5 || run_bg
        };
        bg_state
            .bg_tasks
            .finish(&bg_task_id, final_status.clone(), exit_code, Some(compacted.clone()));
        if promoted_to_bg && final_status != TaskStatus::Stopped {
            bg_state.notify_background_task_completion(
                &bg_task_id,
                "McpScript",
                &format!("{bg_lang} ({total_calls} calls)"),
                final_status == TaskStatus::Completed,
                &compacted,
            );
        }
    });

    if effective_sync_ms > 0 {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(effective_sync_ms);
        loop {
            if let Some((summary, final_res)) = state.bg_tasks.get_summary(&task_id) {
                match summary.status {
                    TaskStatus::Completed => return Ok(final_res.unwrap_or_default()),
                    TaskStatus::Failed => {
                        bail!(
                            "{}",
                            final_res.unwrap_or_else(|| "McpScript execution failed".into())
                        );
                    }
                    TaskStatus::Stopped => {
                        return Ok(final_res
                            .unwrap_or_else(|| "McpScript execution was stopped.".into()));
                    }
                    TaskStatus::Running => {}
                }
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(rem, notify.notified()).await;
        }
    }

    // Still running past foreground wait (or run_in_background=true): hand off to Monitor cleanly.
    let (summary, progress_lines, _) = state
        .bg_tasks
        .poll_delta_with_options(&task_id, 0, 20, false)
        .await?;
    if summary.status == TaskStatus::Completed
        && let Some((_, Some(res))) = state.bg_tasks.get_summary(&task_id)
    {
        return Ok(res);
    }

    let calls_so_far = call_count.load(Ordering::Relaxed);
    let errs_so_far = error_count.load(Ordering::Relaxed);
    let progress_note = if progress_lines.is_empty() {
        String::new()
    } else {
        format!("\n- recent output:\n  {}", progress_lines.join("\n  "))
    };
    let reason = if run_bg {
        "started in background (run_in_background=true)"
    } else {
        "still running — auto-promoted to background before Gemini Web's 60s timeout (script continues executing locally with unlimited bridged MCP calls)"
    };
    Ok(format!(
        "McpScript ({}) {reason}.\n- task_id: {task_id}\n- elapsed: {}ms | bridged_calls: {calls_so_far} (errors: {errs_so_far})\n- wall_timeout: {} | idle_watchdog: {}{progress_note}\nCall `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=35000)` to wait for completion and retrieve the full report in ONE call, or `Monitor(action=\"stop\", task_id=\"{task_id}\")` to terminate immediately.",
        language.as_str(),
        started.elapsed().as_millis(),
        if timeout_secs == 0 {
            "unlimited".to_string()
        } else {
            format!("{timeout_secs}s")
        },
        if idle_timeout_secs == 0 {
            "off".to_string()
        } else {
            format!("{idle_timeout_secs}s")
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn render_script_report(
    lang: &str,
    status: &TaskStatus,
    exit_code: Option<i32>,
    elapsed_ms: u64,
    total_calls: usize,
    total_errors: usize,
    abort_reason: Option<&str>,
    explicit_result: Option<&Value>,
    stdout: &str,
    stderr: &str,
) -> String {
    let mut out = format!(
        "=== McpScript (lang={lang}, status={status:?}, exit_code={}, calls={total_calls}, call_errors={total_errors}, {elapsed_ms}ms) ===\n",
        exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "none".to_string())
    );
    if let Some(reason) = abort_reason {
        out.push_str(&format!("Note: {reason}\n"));
    }
    if let Some(res) = explicit_result {
        let pretty = serde_json::to_string_pretty(res).unwrap_or_else(|_| res.to_string());
        out.push_str(&format!("\n--- Result (`mcp.result`) ---\n{pretty}\n"));
    }
    if !stdout.trim().is_empty() {
        out.push_str(&format!("\n--- stdout ---\n{}\n", stdout.trim_end()));
    }
    if !stderr.trim().is_empty() {
        out.push_str(&format!("\n--- stderr ---\n{}\n", stderr.trim_end()));
    }
    if explicit_result.is_none() && stdout.trim().is_empty() && stderr.trim().is_empty() {
        out.push_str("\n(script produced no stdout/stderr or explicit mcp.result)\n");
    }
    out
}

async fn bridge_call_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeCallRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    let resp = execute_bridge_call(&ctx, req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({ "ok": false }))),
    )
}

async fn bridge_batch_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeBatchRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    if req.calls.is_empty() {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "results": [] })),
        );
    }
    if req.calls.len() > MAX_BRIDGE_BATCH_CALLS {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("mcp.batch supports at most {MAX_BRIDGE_BATCH_CALLS} calls per batch (loop in code to call more)")
            })),
        );
    }

    let mode = req
        .mode
        .as_deref()
        .unwrap_or("parallel")
        .trim()
        .to_ascii_lowercase();
    let results: Vec<BridgeCallResponse> = if mode == "sequential" {
        let mut out = Vec::with_capacity(req.calls.len());
        for c in req.calls {
            out.push(execute_bridge_call(&ctx, c).await);
        }
        out
    } else {
        let conc = req
            .max_concurrency
            .unwrap_or(MAX_BRIDGE_CONCURRENCY)
            .clamp(1, MAX_BRIDGE_CONCURRENCY);
        let sem = Arc::new(Semaphore::new(conc));
        let futs = req.calls.into_iter().map(|c| {
            let ctx_c = ctx.clone();
            let sem_c = sem.clone();
            async move {
                let _permit = sem_c.acquire().await.ok();
                execute_bridge_call(&ctx_c, c).await
            }
        });
        join_all(futs).await
    };

    let all_ok = results.iter().all(|r| r.ok);
    (
        StatusCode::OK,
        Json(json!({ "ok": all_ok, "results": results })),
    )
}

async fn bridge_tools_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeToolsRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    let query = req.query.unwrap_or_else(|| "list".to_string());
    let limit = req.max_results.unwrap_or(50).clamp(1, 100);
    let servers = ctx.state.downstream.configured_server_names();
    let (hits, errors) = ctx
        .state
        .downstream
        .search_tools(&query, limit, !servers.is_empty())
        .await;
    let tools_json: Vec<Value> = hits
        .into_iter()
        .map(|t| {
            json!({
                "server": t.server_name,
                "name": t.tool_name,
                "full_name": t.full_name,
                "description": t.description,
                "input_schema": t.input_schema,
            })
        })
        .collect();
    let instructions = servers
        .iter()
        .find(|s| s.eq_ignore_ascii_case(query.trim()))
        .and_then(|s| ctx.state.downstream.server_instructions(s));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "servers": servers,
            "instructions": instructions,
            "tools": tools_json,
            "warnings": errors,
        })),
    )
}

async fn bridge_log_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeLogRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    ctx.state
        .bg_tasks
        .push_line(&ctx.task_id, format!("[script] {}", req.message));
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn bridge_result_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeResultRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    *ctx.explicit_result.lock() = Some(req.value);
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn bridge_checkpoint_handler(
    State(ctx): State<Arc<BridgeContext>>,
    headers: HeaderMap,
    Json(req): Json<BridgeCheckpointRequest>,
) -> (StatusCode, Json<Value>) {
    if !ctx.check_auth(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid bridge token" })),
        );
    }
    ctx.touch_activity();
    match req.action.trim().to_ascii_lowercase().as_str() {
        "set" => {
            let Some(key) = req.key.as_deref().filter(|k| !k.trim().is_empty()) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "checkpoint set requires 'key'" })),
                );
            };
            let val = req.value.unwrap_or_default();
            ctx.state.spillovers.set_note(key, &val);
            (StatusCode::OK, Json(json!({ "ok": true, "key": key })))
        }
        "get" => {
            let Some(key) = req.key.as_deref().filter(|k| !k.trim().is_empty()) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "checkpoint get requires 'key'" })),
                );
            };
            let found = ctx
                .state
                .spillovers
                .list_notes()
                .into_iter()
                .find(|n| n.key == key)
                .map(|n| n.value);
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "key": key, "value": found })),
            )
        }
        "delete" => {
            let Some(key) = req.key.as_deref().filter(|k| !k.trim().is_empty()) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "checkpoint delete requires 'key'" })),
                );
            };
            let removed = ctx.state.spillovers.delete_note(key);
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "key": key, "deleted": removed })),
            )
        }
        "list" => {
            let notes: Vec<Value> = ctx
                .state
                .spillovers
                .list_notes()
                .into_iter()
                .map(|n| json!({ "key": n.key, "value": n.value }))
                .collect();
            (StatusCode::OK, Json(json!({ "ok": true, "notes": notes })))
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("unknown checkpoint action '{other}'") })),
        ),
    }
}

async fn execute_bridge_call(
    ctx: &Arc<BridgeContext>,
    req: BridgeCallRequest,
) -> BridgeCallResponse {
    let started = Instant::now();
    let resolved = match resolve_bridge_tool_name(&req.tool, req.server.as_deref()) {
        Ok(name) => name,
        Err(err) => {
            ctx.error_count.fetch_add(1, Ordering::Relaxed);
            return BridgeCallResponse {
                ok: false,
                tool: req.tool,
                text: String::new(),
                json: None,
                images: Vec::new(),
                raw: Value::Null,
                error: Some(format!("{err:#}")),
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let current_num = ctx.call_count.fetch_add(1, Ordering::Relaxed) + 1;
    if ctx.max_calls > 0 && current_num > ctx.max_calls {
        ctx.error_count.fetch_add(1, Ordering::Relaxed);
        let msg = format!(
            "McpScript max_calls={} limit reached before calling '{resolved}'",
            ctx.max_calls
        );
        return BridgeCallResponse {
            ok: false,
            tool: resolved,
            text: String::new(),
            json: None,
            images: Vec::new(),
            raw: Value::Null,
            error: Some(msg),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }

    let args_val = if req.arguments.is_null() {
        json!({})
    } else {
        req.arguments
    };
    let args_for_audit = args_val.clone();

    let (ok, text, parsed_json, images, raw_val, error_msg) = if resolved.starts_with("mcp__") {
        match parse_downstream_tool_name(&resolved) {
            Ok((server_name, _)) => {
                let opts: CallToolOptions = ctx
                    .state
                    .downstream
                    .effective_call_options(server_name, req.timeout_ms);
                let act = ctx.last_activity_ms.clone();
                let st_p = ctx.state.clone();
                let tid_p = ctx.task_id.clone();
                let on_progress = move |ev: crate::mcp::downstream::ProgressEvent| {
                    act.store(now_epoch_ms(), Ordering::Relaxed);
                    let line = match (ev.total, ev.message.as_deref()) {
                        (Some(t), Some(m)) => format!("  [progress {:.0}/{:.0}] {m}", ev.progress, t),
                        (Some(t), None) => format!("  [progress {:.0}/{:.0}]", ev.progress, t),
                        (None, Some(m)) => format!("  [progress {:.0}] {m}", ev.progress),
                        (None, None) => format!("  [progress {:.0}]", ev.progress),
                    };
                    st_p.bg_tasks.push_line(&tid_p, line);
                };
                match ctx
                    .state
                    .downstream
                    .call_tool_with_options(&resolved, args_val, opts, Some(&on_progress))
                    .await
                {
                    Ok(val) => {
                        let is_err = val
                            .get("isError")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let text = format_mcp_tool_result(&val);
                        let images = extract_mcp_images(&val);
                        let parsed_json = parse_smart_json(Some(&val), &text);
                        let err = if is_err { Some(text.clone()) } else { None };
                        (!is_err, text, parsed_json, images, val, err)
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        (false, String::new(), None, Vec::new(), Value::Null, Some(msg))
                    }
                }
            }
            Err(err) => {
                let msg = format!("{err:#}");
                (false, String::new(), None, Vec::new(), Value::Null, Some(msg))
            }
        }
    } else if resolved.starts_with("builtin__") {
        match invoke_deferred_builtin(ctx.state.clone(), &ctx.session_id, &resolved, args_val).await
        {
            Ok(text) => {
                let parsed_json = parse_smart_json(None, &text);
                (true, text, parsed_json, Vec::new(), Value::Null, None)
            }
            Err(err) => {
                let msg = format!("{err:#}");
                (false, String::new(), None, Vec::new(), Value::Null, Some(msg))
            }
        }
    } else {
        match tools::call_tool_boxed(
            ctx.state.clone(),
            ctx.session_id.clone(),
            resolved.clone(),
            args_val,
            ctx.child_depth,
        )
        .await
        {
            Ok(text) => {
                let parsed_json = parse_smart_json(None, &text);
                (true, text, parsed_json, Vec::new(), Value::Null, None)
            }
            Err(err) => {
                let msg = format!("{err:#}");
                (false, String::new(), None, Vec::new(), Value::Null, Some(msg))
            }
        }
    };

    ctx.touch_activity();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    if !ok {
        ctx.error_count.fetch_add(1, Ordering::Relaxed);
    }

    // Stream compact live trace line to Monitor.
    ctx.state.bg_tasks.push_line(
        &ctx.task_id,
        format!(
            "[call #{current_num}] {} {resolved} ({elapsed_ms}ms)",
            if ok { "ok" } else { "ERROR" }
        ),
    );

    // Log every individual bridged tool call to the dashboard Events tab with lazy JSON details.
    let audit_resp = if ok {
        AuditEventPayload::from_json(json!({
            "ok": true,
            "text": text,
            "images": images.len(),
        }))
    } else {
        AuditEventPayload::from_json(json!({
            "ok": false,
            "error": error_msg.as_deref().unwrap_or("bridge call error"),
        }))
    };
    ctx.state.record_event_with_detail(
        "script.call",
        format!(
            "{resolved} ({elapsed_ms}ms) [{} #{current_num}]",
            ctx.task_id
        ),
        Some(ctx.session_id.clone()),
        Some(elapsed_ms),
        !ok,
        Some(AuditEventDetail {
            method: Some(format!("McpScript -> {resolved}")),
            tool_name: Some(resolved.clone()),
            session_id: Some(ctx.session_id.clone()),
            request: Some(AuditEventPayload::from_json(args_for_audit)),
            response: Some(audit_resp),
        }),
    );

    BridgeCallResponse {
        ok,
        tool: resolved,
        text,
        json: parsed_json,
        images,
        raw: raw_val,
        error: error_msg,
        elapsed_ms,
    }
}

fn prepare_script_files(
    run_dir: &Path,
    language: ScriptLanguage,
    inline_code: Option<&str>,
    script_file: Option<&Path>,
) -> Result<(Vec<String>, Vec<(String, String)>)> {
    match language {
        ScriptLanguage::Python => {
            std::fs::write(run_dir.join("laca_sdk.py"), PYTHON_SDK_SOURCE)?;
            std::fs::write(
                run_dir.join("laca.py"),
                "from laca_sdk import *\n",
            )?;
            std::fs::write(
                run_dir.join("mcp.py"),
                "from laca_sdk import *\n",
            )?;

            let mut env = Vec::new();
            let sep = if cfg!(windows) { ";" } else { ":" };
            let new_pypath = match std::env::var("PYTHONPATH") {
                Ok(existing) if !existing.trim().is_empty() => {
                    format!("{}{sep}{existing}", run_dir.display())
                }
                _ => run_dir.display().to_string(),
            };
            env.push(("PYTHONPATH".to_string(), new_pypath));

            if let Some(code) = inline_code {
                let user_path = run_dir.join("_user_script.py");
                std::fs::write(&user_path, code)?;
                let runner_path = run_dir.join("_runner.py");
                std::fs::write(&runner_path, PYTHON_INLINE_RUNNER)?;
                Ok((
                    vec![
                        runner_path.to_string_lossy().into_owned(),
                        user_path.to_string_lossy().into_owned(),
                    ],
                    env,
                ))
            } else {
                let sf = script_file.context("missing script_file")?;
                Ok((vec![sf.to_string_lossy().into_owned()], env))
            }
        }
        ScriptLanguage::JavaScript => {
            let sdk_path = run_dir.join("laca_sdk.mjs");
            std::fs::write(&sdk_path, JS_SDK_SOURCE)?;
            let preload_path = run_dir.join("laca_preload.mjs");
            std::fs::write(&preload_path, JS_PRELOAD_SOURCE)?;

            if let Some(code) = inline_code {
                let user_path = run_dir.join("_user_script.mjs");
                // Wrap inline user code in an async function so top-level `await` AND `return` work seamlessly.
                let wrapped = format!(
                    "import {{ mcp, laca, ARGS }} from './laca_sdk.mjs';\n\
                     globalThis.mcp = mcp;\n\
                     globalThis.laca = laca;\n\
                     globalThis.ARGS = ARGS;\n\
                     const __ret = await (async () => {{\n{code}\n}})();\n\
                     if (__ret !== undefined) {{ await mcp.result(__ret); }}\n"
                );
                std::fs::write(&user_path, wrapped)?;
                Ok((vec![user_path.to_string_lossy().into_owned()], Vec::new()))
            } else {
                let sf = script_file.context("missing script_file")?;
                let preload_url = path_to_file_url(&preload_path);
                Ok((
                    vec![
                        "--import".to_string(),
                        preload_url,
                        sf.to_string_lossy().into_owned(),
                    ],
                    Vec::new(),
                ))
            }
        }
    }
}

fn path_to_file_url(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file:///{}", path.to_string_lossy().replace('\\', "/")))
}

const PYTHON_SDK_SOURCE: &str = r#"import base64
import json
import os
import time
import urllib.error
import urllib.request

_BRIDGE_URL = os.environ["LACA_BRIDGE_URL"].rstrip("/")
_BRIDGE_TOKEN = os.environ["LACA_BRIDGE_TOKEN"]
ARGS = json.loads(os.environ.get("LACA_ARGS_JSON", "{}") or "{}")


class McpCallError(RuntimeError):
    def __init__(self, message, result=None):
        super().__init__(message)
        self.result = result


class McpImage:
    def __init__(self, mime_type: str, data: str):
        self.mime_type = mime_type
        self.data = data

    def bytes(self) -> bytes:
        return base64.b64decode(self.data)

    def save(self, path: str) -> str:
        with open(path, "wb") as f:
            f.write(self.bytes())
        return path

    def __repr__(self) -> str:
        return f"McpImage(mime_type={self.mime_type!r}, b64_len={len(self.data)})"


class McpResult:
    def __init__(self, payload: dict):
        self.ok = bool(payload.get("ok", False))
        self.tool = payload.get("tool", "")
        self.text = payload.get("text", "") or ""
        self.json = payload.get("json", None)
        self.data = self.json if self.json is not None else self.text
        self.images = [
            McpImage(img.get("mime_type", "image/png"), img.get("data", ""))
            for img in (payload.get("images") or [])
        ]
        self.raw = payload.get("raw", None)
        self.error = payload.get("error", None)
        self.elapsed_ms = int(payload.get("elapsed_ms", 0) or 0)
        self._payload = payload

    def __str__(self) -> str:
        return self.text if self.ok else (self.error or self.text)

    def __bool__(self) -> bool:
        return self.ok

    def __getitem__(self, key):
        if hasattr(self, key):
            return getattr(self, key)
        return self._payload[key]

    def get(self, key, default=None):
        if hasattr(self, key):
            return getattr(self, key)
        return self._payload.get(key, default)

    def __repr__(self) -> str:
        preview = self.text[:80].replace("\n", "\\n")
        return f"McpResult(ok={self.ok}, tool={self.tool!r}, elapsed_ms={self.elapsed_ms}, images={len(self.images)}, text={preview!r})"


class McpToolsList(list):
    """Iterable list of discovered tools that also exposes .tools, .servers, .instructions, and dict access."""
    def __init__(self, payload: dict):
        tools = list(payload.get("tools") or [])
        super().__init__(tools)
        self.ok = bool(payload.get("ok", True))
        self.tools = tools
        self.servers = payload.get("servers") or []
        self.instructions = payload.get("instructions")
        self.warnings = payload.get("warnings") or []
        self._payload = payload

    def __getitem__(self, key):
        if isinstance(key, str):
            return self._payload[key]
        return super().__getitem__(key)

    def get(self, key, default=None):
        return self._payload.get(key, default)


def _post(path: str, body: dict, timeout: float = 600.0) -> dict:
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        f"{_BRIDGE_URL}{path}",
        data=data,
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {_BRIDGE_TOKEN}",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return json.loads(raw)
        except Exception:
            return {"ok": False, "error": f"HTTP {e.code}: {raw}"}


_MISSING = object()


def _format_log_value(val) -> str:
    if isinstance(val, str):
        return val
    if isinstance(val, McpResult):
        return val.text if val.ok else f"ERROR({val.tool}): {val.error or val.text}"
    if isinstance(val, (dict, list, tuple)):
        try:
            return json.dumps(val, ensure_ascii=False, default=str)
        except Exception:
            return repr(val)
    return str(val)


def _unwrap_result_value(val):
    if isinstance(val, McpResult):
        return val.data if val.ok else {"ok": False, "tool": val.tool, "error": val.error, "text": val.text}
    return val


_SDK_HELP_TEXT = """LACA McpScript Python SDK (`mcp` / `laca`):
  mcp.call(tool, args_dict=None, *, server=None, timeout_ms=None, raise_on_error=False, **kw) -> McpResult
  mcp.call(server, tool, args_dict=None, *, timeout_ms=None, raise_on_error=False, **kw) -> McpResult
  mcp.batch(calls, mode="parallel", *, server=None, max_concurrency=16) -> list[McpResult]
  mcp.tools(query="list", max_results=50) -> McpToolsList (iterable + .tools/.servers/.instructions)
  mcp.agent(prompt, *, description=None, subagent_type="general-purpose", cwd=None, max_turns=None, model=None, backend=None, success_criteria=None, raise_on_error=False) -> McpResult
  mcp.log(*args, sep=" ", level=None, **kwargs) -> None   # variadic like print(), auto-JSONs dicts/lists
  mcp.result(*args, **kwargs) -> None                     # sets structured script return payload
  mcp.checkpoint(key, value=_MISSING) -> None | Any       # sets checkpoint (or reads if value omitted)
  mcp.get_checkpoint(key, default=None) -> Any            # alias: mcp.getCheckpoint(...)
  mcp.delete_checkpoint(key) -> bool                      # alias: mcp.deleteCheckpoint(...)
  mcp.sleep(ms=0, *, seconds=None) -> None                # ms in milliseconds (or seconds=N)
  McpResult fields: .ok, .tool, .text, .json, .data, .images[i].bytes()/.save(path), .raw, .error, .elapsed_ms
"""


class LacaClient:
    """Zero-dependency LACA Code Mode bridge client pre-injected as `mcp` and `laca`."""

    args = ARGS

    def help(self) -> str:
        """Return a concise reference of all LacaClient SDK signatures and McpResult fields."""
        return _SDK_HELP_TEXT

    def call(
        self,
        tool_or_server: str,
        args_or_tool=None,
        arguments=None,
        *,
        server=None,
        timeout_ms=None,
        raise_on_error: bool = False,
        **extra_args,
    ) -> McpResult:
        """Invoke any core laca tool, `builtin__*`, or downstream `mcp__<server>__<tool>`.

        Forms:
          mcp.call("Read", {"file_path": "src/main.rs"})
          mcp.call("Read", file_path="src/main.rs")
          mcp.call("chrome-devtools-mcp", "list_pages", {})
          mcp.call("mcp__chrome-devtools-mcp__list_pages")
        """
        if isinstance(args_or_tool, str):
            srv = tool_or_server
            tool_name = args_or_tool
            call_args = dict(arguments) if isinstance(arguments, dict) else {}
        else:
            srv = server
            tool_name = tool_or_server
            call_args = dict(args_or_tool) if isinstance(args_or_tool, dict) else {}

        if extra_args:
            call_args.update(extra_args)

        payload = {"tool": tool_name, "arguments": call_args}
        if srv:
            payload["server"] = srv
        if timeout_ms is not None:
            payload["timeout_ms"] = int(timeout_ms)

        raw = _post("/call", payload)
        res = McpResult(raw)
        if raise_on_error and not res.ok:
            raise McpCallError(res.error or f"call to {res.tool} failed", res)
        return res

    def batch(
        self,
        calls: list,
        mode: str = "parallel",
        *,
        server=None,
        max_concurrency: int = 16,
    ) -> list:
        """Execute a batch of tool calls (`[(tool, args), (server, tool, args), or {tool, arguments, server?}]`)."""
        normalized = []
        for item in calls:
            if isinstance(item, (tuple, list)):
                if len(item) == 2:
                    t, a = item
                    normalized.append({"tool": t, "server": server, "arguments": a or {}})
                elif len(item) == 3:
                    s, t, a = item
                    normalized.append({"server": s, "tool": t, "arguments": a or {}})
                else:
                    raise ValueError(f"Unsupported tuple call shape: {item!r}")
            elif isinstance(item, dict):
                entry = dict(item)
                if server and "server" not in entry:
                    entry["server"] = server
                normalized.append(entry)
            else:
                raise ValueError(f"Unsupported batch item: {item!r}")

        raw = _post(
            "/batch",
            {
                "calls": normalized,
                "mode": mode,
                "max_concurrency": int(max_concurrency),
            },
        )
        if not raw.get("ok") and "results" not in raw:
            raise McpCallError(raw.get("error") or "batch failed", raw)
        return [McpResult(r) for r in raw.get("results", [])]

    def tools(self, query: str = "list", max_results: int = 50) -> McpToolsList:
        """Discover downstream MCP tools and cached instructions (`McpToolsList` is iterable + `.tools`/`.servers`/`.instructions`)."""
        return McpToolsList(_post("/tools", {"query": query, "max_results": int(max_results)}))

    def agent(
        self,
        prompt: str,
        *,
        description=None,
        subagent_type: str = "general-purpose",
        cwd=None,
        max_turns=None,
        model=None,
        backend=None,
        success_criteria=None,
        raise_on_error: bool = False,
    ) -> McpResult:
        """Delegate a reactive or multi-step subtask to a local autonomous `Agent` (bounded by max_nesting_depth)."""
        a = {"action": "run", "prompt": prompt, "subagent_type": subagent_type}
        if description is not None:
            a["description"] = description
        if cwd is not None:
            a["cwd"] = cwd
        if max_turns is not None:
            a["max_turns"] = int(max_turns)
        if model is not None:
            a["model"] = model
        if backend is not None:
            a["backend"] = backend
        if success_criteria is not None:
            a["success_criteria"] = success_criteria
        return self.call("Agent", a, raise_on_error=raise_on_error)

    def log(self, *args, sep: str = " ", level=None, **kwargs) -> None:
        """Emit a progress log line to the script output / Monitor stream.

        Accepts variadic positional args like `print(*args)` plus optional `level=` and `**kwargs`:
          mcp.log("Found pages:", len(pages))
          mcp.log("step 2", status="ok", count=3)
          mcp.log("Retrying", level="warn")
        """
        parts = [_format_log_value(a) for a in args]
        if kwargs:
            if not parts and "message" in kwargs:
                parts.append(_format_log_value(kwargs.pop("message")))
            for k, v in kwargs.items():
                parts.append(f"{k}={_format_log_value(v)}")
        msg = str(sep).join(parts)
        if level is not None and str(level).strip():
            msg = f"[{str(level).strip().upper()}] {msg}" if msg else f"[{str(level).strip().upper()}]"
        _post("/log", {"message": msg})

    def result(self, *args, **kwargs) -> None:
        """Record the final structured return value of the script.

        Forms:
          mcp.result({"ok": True, "count": 3})
          mcp.result(ok=True, count=3)
          mcp.result("summary text")
        """
        if not args and kwargs:
            value = {k: _unwrap_result_value(v) for k, v in kwargs.items()}
        elif len(args) == 1 and not kwargs:
            value = _unwrap_result_value(args[0])
        elif kwargs:
            value = {
                "values": [_unwrap_result_value(a) for a in args],
                **{k: _unwrap_result_value(v) for k, v in kwargs.items()},
            }
        elif len(args) > 1:
            value = [_unwrap_result_value(a) for a in args]
        else:
            value = None
        _post("/result", {"value": value})

    def checkpoint(self, key: str, value=_MISSING):
        """Save a persistent working-memory checkpoint (`mcp.checkpoint(key, value)`), or read it if `value` is omitted."""
        if value is _MISSING:
            return self.get_checkpoint(key)
        unwrapped = _unwrap_result_value(value)
        text = unwrapped if isinstance(unwrapped, str) else json.dumps(unwrapped, ensure_ascii=False, default=str)
        _post("/checkpoint", {"action": "set", "key": key, "value": text})
        return None

    def get_checkpoint(self, key: str, default=None):
        """Read a saved checkpoint value (JSON-decoded when valid) or `default` if absent."""
        resp = _post("/checkpoint", {"action": "get", "key": key})
        val = resp.get("value")
        if val is None:
            return default
        try:
            return json.loads(val)
        except Exception:
            return val

    def delete_checkpoint(self, key: str) -> bool:
        """Delete a saved checkpoint key and return whether it existed."""
        resp = _post("/checkpoint", {"action": "delete", "key": key})
        return bool(resp.get("deleted", False))

    # CamelCase compatibility aliases matching the JavaScript SDK
    getCheckpoint = get_checkpoint
    deleteCheckpoint = delete_checkpoint

    def sleep(self, ms: float = 0, *, seconds=None) -> None:
        """Pause execution for `ms` milliseconds (or `seconds=N`)."""
        total_secs = float(seconds) if seconds is not None else (float(ms) / 1000.0)
        time.sleep(max(0.0, total_secs))


mcp = LacaClient()
laca = mcp

__all__ = ["ARGS", "LacaClient", "McpCallError", "McpImage", "McpResult", "McpToolsList", "laca", "mcp"]
"#;

const PYTHON_INLINE_RUNNER: &str = r#"import json
import math
import os
import pathlib
import re
import sys
import time
import traceback
import laca_sdk

user_script_path = sys.argv[1]
with open(user_script_path, "r", encoding="utf-8") as _f:
    _source = _f.read()

_ns = {
    "__name__": "__main__",
    "__file__": user_script_path,
    "mcp": laca_sdk.mcp,
    "laca": laca_sdk.laca,
    "ARGS": laca_sdk.ARGS,
    "McpResult": laca_sdk.McpResult,
    "McpImage": laca_sdk.McpImage,
    "McpCallError": laca_sdk.McpCallError,
    "json": json,
    "math": math,
    "os": os,
    "pathlib": pathlib,
    "re": re,
    "time": time,
}
try:
    exec(compile(_source, "<McpScript>", "exec"), _ns)
except TypeError as _exc:
    traceback.print_exc()
    if "LacaClient" in str(_exc) or "McpResult" in str(_exc):
        sys.stderr.write("\n--- LACA SDK Reference ---\n" + laca_sdk.mcp.help() + "\n")
    sys.exit(1)
"#;

const JS_SDK_SOURCE: &str = r#"import fs from 'node:fs';

const BRIDGE_URL = (process.env.LACA_BRIDGE_URL || '').replace(/\/+$/, '');
const BRIDGE_TOKEN = process.env.LACA_BRIDGE_TOKEN || '';
export const ARGS = JSON.parse(process.env.LACA_ARGS_JSON || '{}');

export class McpImage {
  constructor(mimeType, data) {
    this.mimeType = mimeType || 'image/png';
    this.mime_type = this.mimeType;
    this.data = data || '';
  }
  bytes() {
    return Buffer.from(this.data, 'base64');
  }
  save(filePath) {
    fs.writeFileSync(filePath, this.bytes());
    return filePath;
  }
}

export class McpResult {
  constructor(payload) {
    const p = payload || {};
    this.ok = Boolean(p.ok);
    this.tool = p.tool || '';
    this.text = p.text || '';
    this.json = p.json !== undefined ? p.json : null;
    this.data = this.json !== null ? this.json : this.text;
    this.images = (p.images || []).map((img) => new McpImage(img.mime_type, img.data));
    this.raw = p.raw !== undefined ? p.raw : null;
    this.error = p.error || null;
    this.elapsedMs = Number(p.elapsed_ms || 0);
    this.elapsed_ms = this.elapsedMs;
  }
  toString() {
    return this.ok ? this.text : (this.error || this.text);
  }
  [Symbol.toPrimitive](hint) {
    if (hint === 'string') return this.toString();
    return this.ok;
  }
}

export class McpToolsList extends Array {
  static get [Symbol.species]() {
    return Array;
  }
  constructor(payload) {
    const list = Array.isArray(payload?.tools) ? payload.tools : [];
    super(...list);
    this.ok = Boolean(payload?.ok ?? true);
    this.tools = list;
    this.servers = payload?.servers || [];
    this.instructions = payload?.instructions ?? null;
    this.warnings = payload?.warnings || [];
  }
}

async function post(path, body) {
  const resp = await fetch(`${BRIDGE_URL}${path}`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${BRIDGE_TOKEN}`,
    },
    body: JSON.stringify(body),
  });
  const text = await resp.text();
  try {
    return JSON.parse(text);
  } catch {
    return { ok: false, error: `HTTP ${resp.status}: ${text}` };
  }
}

export const mcp = {
  args: ARGS,

  async call(toolOrServer, argsOrTool, maybeArgs, opts) {
    let server;
    let tool;
    let argsObj;
    let options = opts || {};

    if (typeof argsOrTool === 'string') {
      server = toolOrServer;
      tool = argsOrTool;
      argsObj = (maybeArgs && typeof maybeArgs === 'object') ? maybeArgs : {};
    } else {
      tool = toolOrServer;
      argsObj = (argsOrTool && typeof argsOrTool === 'object') ? argsOrTool : {};
      if (maybeArgs && typeof maybeArgs === 'object') {
        options = maybeArgs;
        if (options.server) server = options.server;
      }
    }

    const payload = { tool, arguments: argsObj };
    if (server) payload.server = server;
    if (options.timeoutMs || options.timeout_ms) {
      payload.timeout_ms = Number(options.timeoutMs || options.timeout_ms);
    }

    const raw = await post('/call', payload);
    const res = new McpResult(raw);
    if ((options.raiseOnError || options.raise_on_error) && !res.ok) {
      const err = new Error(res.error || `call to ${res.tool} failed`);
      err.result = res;
      throw err;
    }
    return res;
  },

  async batch(calls, opts = {}) {
    const normalized = (calls || []).map((item) => {
      if (Array.isArray(item)) {
        if (item.length === 2) {
          return { tool: item[0], server: opts.server, arguments: item[1] || {} };
        }
        if (item.length === 3) {
          return { server: item[0], tool: item[1], arguments: item[2] || {} };
        }
      }
      return {
        ...item,
        server: item.server || opts.server,
        arguments: item.arguments || {},
      };
    });
    const raw = await post('/batch', {
      calls: normalized,
      mode: opts.mode || 'parallel',
      max_concurrency: opts.maxConcurrency || opts.max_concurrency || 16,
    });
    if (!raw.ok && !Array.isArray(raw.results)) {
      throw new Error(raw.error || 'mcp.batch failed');
    }
    return (raw.results || []).map((r) => new McpResult(r));
  },

  async tools(query = 'list', maxResults = 50) {
    const raw = await post('/tools', { query, max_results: Number(maxResults) });
    return new McpToolsList(raw);
  },

  async agent(prompt, opts = {}) {
    const a = { action: 'run', prompt, subagent_type: opts.subagentType || opts.subagent_type || 'general-purpose' };
    if (opts.description) a.description = opts.description;
    if (opts.cwd) a.cwd = opts.cwd;
    if (opts.maxTurns || opts.max_turns) a.max_turns = Number(opts.maxTurns || opts.max_turns);
    if (opts.model) a.model = opts.model;
    if (opts.backend) a.backend = opts.backend;
    if (opts.successCriteria || opts.success_criteria) a.success_criteria = opts.successCriteria || opts.success_criteria;
    return this.call('Agent', a, opts);
  },

  help() {
    return [
      'LACA McpScript JS SDK (`mcp` / `laca`, top-level await supported):',
      '  await mcp.call(tool, argsObj?, opts?) | await mcp.call(server, tool, argsObj?, opts?) -> McpResult',
      '  await mcp.batch(calls, opts?) -> McpResult[]   // opts: { mode?: "parallel"|"sequential", server?, maxConcurrency? }',
      '  await mcp.tools(query="list", maxResults=50) -> McpToolsList (iterable + .tools/.servers/.instructions)',
      '  await mcp.agent(prompt, opts?) -> McpResult',
      '  await mcp.log(...args)                         // variadic like console.log(), auto-JSONs objects',
      '  await mcp.result(...args)                      // sets structured script return value',
      '  await mcp.checkpoint(key, value?)              // sets checkpoint, or reads if value omitted',
      '  await mcp.getCheckpoint(key, fallback=null)    // alias: mcp.get_checkpoint(...)',
      '  await mcp.deleteCheckpoint(key)                // alias: mcp.delete_checkpoint(...)',
      '  await mcp.sleep(ms)                            // milliseconds',
      '  McpResult fields: .ok, .tool, .text, .json, .data, .images[i].bytes()/.save(path), .raw, .error, .elapsedMs',
    ].join('\n');
  },

  async log(...args) {
    const formatted = args.map((v) => {
      if (typeof v === 'string') return v;
      if (v instanceof McpResult) return v.toString();
      if (v !== null && typeof v === 'object') {
        try { return JSON.stringify(v); } catch { return String(v); }
      }
      return String(v);
    }).join(' ');
    await post('/log', { message: formatted });
  },

  async result(...args) {
    const unwrap = (v) => (v instanceof McpResult ? (v.ok ? v.data : { ok: false, tool: v.tool, error: v.error, text: v.text }) : v);
    const value = args.length === 0 ? null : (args.length === 1 ? unwrap(args[0]) : args.map(unwrap));
    await post('/result', { value });
  },

  async checkpoint(key, value) {
    if (value === undefined) {
      return this.getCheckpoint(key);
    }
    const unwrapped = value instanceof McpResult ? value.data : value;
    const text = typeof unwrapped === 'string' ? unwrapped : JSON.stringify(unwrapped);
    await post('/checkpoint', { action: 'set', key, value: text });
  },

  async getCheckpoint(key, fallback = null) {
    const resp = await post('/checkpoint', { action: 'get', key });
    if (resp.value === null || resp.value === undefined) return fallback;
    try {
      return JSON.parse(resp.value);
    } catch {
      return resp.value;
    }
  },

  async deleteCheckpoint(key) {
    const resp = await post('/checkpoint', { action: 'delete', key });
    return Boolean(resp.deleted);
  },

  // Snake_case compatibility aliases matching the Python SDK
  async get_checkpoint(key, fallback = null) {
    return this.getCheckpoint(key, fallback);
  },

  async delete_checkpoint(key) {
    return this.deleteCheckpoint(key);
  },

  async sleep(ms) {
    await new Promise((r) => setTimeout(r, Math.max(0, Number(ms) || 0)));
  },
};

export const laca = mcp;
"#;

const JS_PRELOAD_SOURCE: &str = r#"import { mcp, laca, ARGS } from './laca_sdk.mjs';
globalThis.mcp = mcp;
globalThis.laca = laca;
globalThis.ARGS = ARGS;
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_script_language_from_explicit_or_extension() {
        assert_eq!(
            resolve_language(Some("python"), None).unwrap(),
            ScriptLanguage::Python
        );
        assert_eq!(
            resolve_language(Some("py"), None).unwrap(),
            ScriptLanguage::Python
        );
        assert_eq!(
            resolve_language(Some("javascript"), None).unwrap(),
            ScriptLanguage::JavaScript
        );
        assert_eq!(
            resolve_language(Some("node"), None).unwrap(),
            ScriptLanguage::JavaScript
        );
        assert_eq!(
            resolve_language(None, Some("scripts/loop.mjs")).unwrap(),
            ScriptLanguage::JavaScript
        );
        assert_eq!(
            resolve_language(None, Some("scripts/loop.py")).unwrap(),
            ScriptLanguage::Python
        );
        assert_eq!(resolve_language(None, None).unwrap(), ScriptLanguage::Python);
        assert!(resolve_language(Some("ruby"), None).is_err());
    }

    #[test]
    fn resolves_bridge_tool_names_with_or_without_server() {
        assert_eq!(resolve_bridge_tool_name("Read", None).unwrap(), "Read");
        assert_eq!(
            resolve_bridge_tool_name("click", Some("computer-use")).unwrap(),
            "mcp__computer-use__click"
        );
        assert_eq!(
            resolve_bridge_tool_name("mcp__other__ping", Some("computer-use")).unwrap(),
            "mcp__other__ping"
        );
        assert_eq!(
            resolve_bridge_tool_name("builtin__git_status", Some("computer-use")).unwrap(),
            "builtin__git_status"
        );
        assert!(resolve_bridge_tool_name("  ", None).is_err());
    }

    #[test]
    fn extracts_images_and_parses_smart_json() {
        let raw = json!({
            "content": [
                { "type": "text", "text": "{\"status\":\"ok\",\"x\":42}" },
                { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" }
            ]
        });
        let imgs = extract_mcp_images(&raw);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].mime_type, "image/png");
        assert_eq!(imgs[0].data, "iVBORw0KGgo=");

        let parsed = parse_smart_json(Some(&raw), "{\"status\":\"ok\",\"x\":42}").unwrap();
        assert_eq!(parsed["x"], 42);
        assert!(parse_smart_json(None, "plain text line").is_none());
    }

    #[test]
    fn constant_time_token_comparison_matches_exact_only() {
        assert!(constant_time_eq_str("secret-token", "secret-token"));
        assert!(!constant_time_eq_str("secret-token", "secret-tokeN"));
        assert!(!constant_time_eq_str("short", "longer"));
    }
}
