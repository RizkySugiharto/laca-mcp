use crate::mcp::downstream::{CallToolOptions, parse_downstream_tool_name};
use crate::state::{AppState, TaskKind, TaskStatus};
use crate::tools;
use crate::tools::tool_search::{format_mcp_tool_result, invoke_deferred_builtin};
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

pub const MAX_MCP_BATCH_CALLS: usize = 100;
pub const DEFAULT_MAX_ITERATIONS: usize = 1_000;
pub const MAX_STEP_DELAY_MS: u64 = 30_000;
pub const DEFAULT_UNTIL_ATTEMPTS: usize = 10;
pub const MAX_UNTIL_ATTEMPTS: usize = 1_000;
pub const DEFAULT_UNTIL_POLL_DELAY_MS: u64 = 500;
pub const DEFAULT_SYNC_WAIT_MS: u64 = 45_000;
pub const MAX_SYNC_WAIT_MS: u64 = 48_000;
pub const BACKGROUND_BATCH_MAX_SECS: u64 = 600;
const PARALLEL_CONCURRENCY_LIMIT: usize = 16;
const MAX_BATCH_OUTPUT_CHARS: usize = 24_000;

const SUPPORTED_CORE_TOOLS: &[&str] = &[
    "Read",
    "Write",
    "Edit",
    "Glob",
    "Grep",
    "LSP",
    "Bash",
    "Monitor",
    "RepoMap",
    "Skill",
    "snip",
    "ToolSearch",
    "Agent",
];

#[derive(Debug, Clone, Deserialize)]
pub struct McpBatchCallItem {
    pub id: Option<String>,
    pub tool: String,
    #[serde(default = "default_args")]
    pub arguments: Value,
    /// Optional pause in ms AFTER this call completes in sequential mode (0..=30000).
    pub delay_ms: Option<u64>,
    /// Override top-level `stop_on_error` for this step: "stop" | "continue".
    pub on_error: Option<String>,
    /// Save this step's output text (and parsed JSON when valid) into variable `save_as` for `{{var}}` templates.
    pub save_as: Option<String>,
    /// Repeat this step N times (binds `{{index}}` 0-based and `{{iter}}` 1-based).
    pub repeat: Option<usize>,
    /// Execute this step once per element in `for_each` (binds `{{item}}`, `{{index}}`, `{{iter}}`).
    pub for_each: Option<Vec<Value>>,
    /// Conditional guard: execute only if `when_var` (or previous step output) contains this substring.
    pub when_contains: Option<String>,
    /// Conditional guard: execute only if `when_var` (or previous step output) does NOT contain this substring.
    pub when_not_contains: Option<String>,
    /// Variable name evaluated by `when_contains` / `when_not_contains` (defaults to previous step output).
    pub when_var: Option<String>,
    /// Polling retry loop: re-run this step until output contains this substring (up to `max_attempts`).
    pub until_contains: Option<String>,
    /// Polling retry loop: re-run this step until output does NOT contain this substring (up to `max_attempts`).
    pub until_not_contains: Option<String>,
    /// Maximum polling attempts for `until_contains` / `until_not_contains` (default 10, max 1000).
    pub max_attempts: Option<usize>,
}

fn default_args() -> Value {
    json!({})
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpBatchArgs {
    /// Optional default downstream MCP server name (e.g. "computer-use").
    /// When set, short tool names like "drag" or "click" expand to "mcp__<server>__<tool>".
    pub server: Option<String>,
    /// Ordered list of external MCP, core laca, or deferred built-in calls (1..=100 template steps).
    pub calls: Vec<McpBatchCallItem>,
    /// Execution strategy: "sequential" (default, safe for stateful GUI/browser MCPs) or "parallel".
    pub mode: Option<String>,
    /// Optional initial variable map for `{{var}}` / `{{var.path}}` argument templating.
    pub vars: Option<Map<String, Value>>,
    /// Repeat the entire `calls` pipeline N times in sequential mode (default 1; binds `{{repeat_index}}`, `{{repeat_num}}`).
    pub repeat: Option<usize>,
    /// Cap on total expanded call executions across loops & polling retries (default 1000; 0 = unlimited up to 600s ceiling).
    pub max_iterations: Option<usize>,
    /// Default pause in ms between consecutive sequential calls (0..=30000, default 0).
    pub step_delay_ms: Option<u64>,
    /// Stop executing remaining sequential calls after an error (default true).
    pub stop_on_error: Option<bool>,
    /// Result formatting: "full" (default), "compact" (1-line intermediate summaries + full errors & final step),
    /// or "last_only" (errors + full final step only).
    pub output_mode: Option<String>,
    /// Optional per-call downstream timeout override in ms (1000..=300000).
    pub timeout_ms: Option<u64>,
    /// Foreground wait cap in ms before auto-promoting the running pipeline to Monitor (default 45000, max 48000).
    pub sync_wait_ms: Option<u64>,
    /// Immediately run the entire pipeline in background and return a Monitor `mcp-<id>` handle.
    pub run_in_background: Option<bool>,
}

#[derive(Debug, Clone)]
struct BatchCallOutcome {
    exec_num: usize,
    label: String,
    tool: String,
    elapsed_ms: u64,
    ok: bool,
    skipped: bool,
    output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Full,
    Compact,
    LastOnly,
}

#[derive(Debug, Clone)]
struct ValidatedStep {
    label: String,
    full_tool: String,
    arguments: Value,
    delay_ms: Option<u64>,
    policy: String,
    save_as: Option<String>,
    repeat: usize,
    for_each: Option<Vec<Value>>,
    when_contains: Option<String>,
    when_not_contains: Option<String>,
    when_var: Option<String>,
    until_contains: Option<String>,
    until_not_contains: Option<String>,
    max_attempts: usize,
}

pub fn resolve_call_tool_name(raw_tool: &str, default_server: Option<&str>) -> Result<String> {
    let trimmed = raw_tool.trim();
    if trimmed.is_empty() {
        bail!("call 'tool' name must not be empty");
    }
    if trimmed.starts_with("mcp__") || trimmed.starts_with("builtin__") {
        return Ok(trimmed.to_string());
    }
    if let Some(srv) = default_server.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(format!("mcp__{srv}__{trimmed}"));
    }
    if SUPPORTED_CORE_TOOLS.contains(&trimmed) {
        return Ok(trimmed.to_string());
    }
    bail!(
        "unsupported tool '{trimmed}'. Pass 'mcp__<server>__<tool>', 'builtin__<name>', a core tool ({}), or set top-level `server` (e.g. server=\"computer-use\", tool=\"{trimmed}\").",
        SUPPORTED_CORE_TOOLS.join(", ")
    );
}

/// Lookup a dotted path like `var` or `item.coords.x` or `resp.items.0` in the variable scope.
fn lookup_var_path<'a>(vars: &'a HashMap<String, Value>, path: &str) -> Option<&'a Value> {
    let mut parts = path.trim().split('.');
    let root = parts.next()?;
    let mut cur = vars.get(root)?;
    for part in parts {
        match cur {
            Value::Object(map) => {
                cur = map.get(part)?;
            }
            Value::Array(arr) => {
                let idx: usize = part.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn value_to_interp_string(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Recursively expand `{{var}}` / `{{item.field}}` placeholders in a JSON value.
/// When an entire string equals `"{{expr}}"`, preserves the typed JSON value (number/bool/object/array);
/// otherwise performs inline string interpolation.
pub fn render_template_value(template: &Value, vars: &HashMap<String, Value>) -> Value {
    match template {
        Value::String(s) => {
            if let Some(inner) = s
                .strip_prefix("{{")
                .and_then(|rest| rest.strip_suffix("}}"))
                && !inner.contains("{{")
                && !inner.contains("}}")
                && let Some(val) = lookup_var_path(vars, inner)
            {
                return val.clone();
            }
            Value::String(render_template_str(s, vars))
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| render_template_value(v, vars))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), render_template_value(v, vars));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn render_template_str(input: &str, vars: &HashMap<String, Value>) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            let expr = after_open[..end].trim();
            if let Some(val) = lookup_var_path(vars, expr) {
                out.push_str(&value_to_interp_string(val));
            } else {
                // Keep unresolved placeholder literal so typos are immediately visible.
                out.push_str("{{");
                out.push_str(&after_open[..end]);
                out.push_str("}}");
            }
            rest = &after_open[end + 2..];
        } else {
            out.push_str("{{");
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

fn parse_saved_value(text: &str) -> Value {
    let trimmed = text.trim();
    let looks_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    if looks_json && let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return v;
    }
    Value::String(text.to_string())
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    execute_with_sync_cap(state, session_id, raw_args, None).await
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
    let args: McpBatchArgs =
        serde_json::from_value(raw_args).context("invalid McpBatch arguments")?;
    execute_parsed_at_depth(state, session_id, args, depth, sync_cap_override_ms).await
}

pub async fn execute_parsed(
    state: Arc<AppState>,
    session_id: &str,
    args: McpBatchArgs,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    execute_parsed_at_depth(state, session_id, args, 0, sync_cap_override_ms).await
}

pub async fn execute_parsed_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    args: McpBatchArgs,
    depth: usize,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    if args.calls.is_empty() {
        bail!("McpBatch 'calls' array must contain at least 1 call");
    }
    if args.calls.len() > MAX_MCP_BATCH_CALLS {
        bail!(
            "McpBatch supports at most {MAX_MCP_BATCH_CALLS} template calls per turn (got {}). Use `repeat`, `for_each`, or `McpScript` for larger dynamic loops.",
            args.calls.len()
        );
    }

    let mode = args
        .mode
        .as_deref()
        .unwrap_or("sequential")
        .trim()
        .to_ascii_lowercase();
    if !matches!(mode.as_str(), "sequential" | "parallel") {
        bail!("invalid McpBatch mode '{mode}' (expected sequential|parallel)");
    }

    let output_mode = match args
        .output_mode
        .as_deref()
        .unwrap_or("full")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "full" => OutputMode::Full,
        "compact" => OutputMode::Compact,
        "last_only" => OutputMode::LastOnly,
        other => bail!("invalid output_mode '{other}' (expected full|compact|last_only)"),
    };

    let default_server = args
        .server
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let stop_on_error = args.stop_on_error.unwrap_or(mode == "sequential");
    let step_delay_ms = args.step_delay_ms.unwrap_or(0).min(MAX_STEP_DELAY_MS);
    let per_call_timeout_ms = args.timeout_ms;
    let run_bg = args.run_in_background.unwrap_or(false);
    let top_repeat = args.repeat.unwrap_or(1);
    if top_repeat == 0 {
        bail!("McpBatch `repeat` must be >= 1");
    }
    let max_iterations = args.max_iterations.unwrap_or(DEFAULT_MAX_ITERATIONS);

    let initial_vars: HashMap<String, Value> = args
        .vars
        .unwrap_or_default()
        .into_iter()
        .collect();

    // Pre-validate every step upfront before mutating any state.
    let mut validated_steps: Vec<ValidatedStep> = Vec::with_capacity(args.calls.len());
    for (idx, item) in args.calls.into_iter().enumerate() {
        let label = item
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("c{}", idx + 1));
        let full_tool = resolve_call_tool_name(&item.tool, default_server.as_deref())
            .with_context(|| format!("invalid call #{} ({label})", idx + 1))?;
        if full_tool.starts_with("mcp__") {
            parse_downstream_tool_name(&full_tool)
                .with_context(|| format!("invalid call #{} ({label})", idx + 1))?;
        }
        let policy = match item.on_error.as_deref().map(str::trim) {
            Some("stop") => "stop".to_string(),
            Some("continue") => "continue".to_string(),
            Some(other) => bail!(
                "invalid on_error '{other}' on call #{} (expected stop|continue)",
                idx + 1
            ),
            None => if stop_on_error { "stop" } else { "continue" }.to_string(),
        };
        let step_repeat = item.repeat.unwrap_or(1);
        if step_repeat == 0 {
            bail!("call #{} ({label}) `repeat` must be >= 1", idx + 1);
        }
        if item.repeat.is_some() && item.for_each.is_some() {
            bail!(
                "call #{} ({label}) cannot set both `repeat` and `for_each` on the same step",
                idx + 1
            );
        }
        if mode == "parallel"
            && (item.save_as.is_some()
                || item.when_contains.is_some()
                || item.when_not_contains.is_some()
                || item.until_contains.is_some()
                || item.until_not_contains.is_some())
        {
            bail!(
                "call #{} ({label}) uses sequential control flow (save_as/when_*/until_*), which requires mode='sequential'",
                idx + 1
            );
        }
        let max_attempts = item
            .max_attempts
            .unwrap_or(DEFAULT_UNTIL_ATTEMPTS)
            .clamp(1, MAX_UNTIL_ATTEMPTS);
        validated_steps.push(ValidatedStep {
            label,
            full_tool,
            arguments: item.arguments,
            delay_ms: item.delay_ms.map(|d| d.min(MAX_STEP_DELAY_MS)),
            policy,
            save_as: item
                .save_as
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            repeat: step_repeat,
            for_each: item.for_each,
            when_contains: item.when_contains,
            when_not_contains: item.when_not_contains,
            when_var: item
                .when_var
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            until_contains: item.until_contains,
            until_not_contains: item.until_not_contains,
            max_attempts,
        });
    }

    if mode == "parallel" && top_repeat > 1 {
        bail!("top-level `repeat` > 1 requires mode='sequential'");
    }

    let template_count = validated_steps.len();
    let is_stdio = session_id.starts_with("stdio-");
    let cfg_sync = state
        .downstream
        .config()
        .sync_wait_ms
        .clamp(2_000, MAX_SYNC_WAIT_MS);
    let requested_sync = args
        .sync_wait_ms
        .unwrap_or(cfg_sync.min(DEFAULT_SYNC_WAIT_MS))
        .clamp(1_000, MAX_SYNC_WAIT_MS);

    let mut effective_sync_ms = if run_bg {
        0
    } else if is_stdio {
        BACKGROUND_BATCH_MAX_SECS * 1000
    } else {
        requested_sync
    };
    if let Some(cap) = sync_cap_override_ms {
        effective_sync_ms = effective_sync_ms.min(cap);
    }

    let desc = match default_server.as_deref() {
        Some(srv) => format!("McpBatch({srv}: {template_count} step(s), repeat={top_repeat}, {mode})"),
        None => format!("McpBatch({template_count} step(s), repeat={top_repeat}, {mode})"),
    };
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (task_id, notify) = state.bg_tasks.register("mcp", TaskKind::Mcp, desc, cancel_tx);

    let bg_state = state.clone();
    let bg_session = session_id.to_string();
    let bg_task_id = task_id.clone();
    let bg_mode = mode.clone();
    let started = Instant::now();

    tokio::spawn(async move {
        let pipeline_started = Instant::now();
        let hard_deadline =
            tokio::time::Instant::now() + Duration::from_secs(BACKGROUND_BATCH_MAX_SECS);
        let mut outcomes: Vec<BatchCallOutcome> = Vec::new();
        let mut aborted_reason: Option<String> = None;
        let mut cancelled = false;

        if bg_mode == "parallel" {
            // Expand any per-step `repeat` or `for_each` into flat concurrent invocations.
            let mut expanded: Vec<(usize, String, String, Value)> = Vec::new();
            for step in validated_steps {
                if let Some(items) = step.for_each {
                    for (item_idx, item_val) in items.into_iter().enumerate() {
                        if max_iterations > 0 && expanded.len() >= max_iterations {
                            aborted_reason = Some(format!(
                                "max_iterations={max_iterations} reached while expanding parallel for_each"
                            ));
                            break;
                        }
                        let mut scope = initial_vars.clone();
                        scope.insert("item".into(), item_val);
                        scope.insert("index".into(), json!(item_idx));
                        scope.insert("iter".into(), json!(item_idx + 1));
                        let args_rendered = render_template_value(&step.arguments, &scope);
                        let exec_num = expanded.len() + 1;
                        expanded.push((
                            exec_num,
                            format!("{}[{}]", step.label, item_idx),
                            step.full_tool.clone(),
                            args_rendered,
                        ));
                    }
                } else {
                    for r_idx in 0..step.repeat {
                        if max_iterations > 0 && expanded.len() >= max_iterations {
                            aborted_reason = Some(format!(
                                "max_iterations={max_iterations} reached while expanding parallel repeat"
                            ));
                            break;
                        }
                        let mut scope = initial_vars.clone();
                        scope.insert("index".into(), json!(r_idx));
                        scope.insert("iter".into(), json!(r_idx + 1));
                        let args_rendered = render_template_value(&step.arguments, &scope);
                        let label = if step.repeat > 1 {
                            format!("{}#{}", step.label, r_idx + 1)
                        } else {
                            step.label.clone()
                        };
                        let exec_num = expanded.len() + 1;
                        expanded.push((exec_num, label, step.full_tool.clone(), args_rendered));
                    }
                }
            }

            let total_expanded = expanded.len();
            let sem = Arc::new(Semaphore::new(PARALLEL_CONCURRENCY_LIMIT));
            let futs = expanded
                .into_iter()
                .map(|(exec_num, label, full_tool, call_args)| {
                    let st = bg_state.clone();
                    let sid = bg_session.clone();
                    let tid = bg_task_id.clone();
                    let sem_c = sem.clone();
                    async move {
                        let _permit = sem_c.acquire().await.ok();
                        let step_start = Instant::now();
                        st.bg_tasks.push_line(
                            &tid,
                            format!("[{exec_num}/{total_expanded}] start {label} ({full_tool})"),
                        );
                        let res = execute_one_call(
                            st.clone(),
                            &sid,
                            &full_tool,
                            call_args,
                            per_call_timeout_ms,
                            &tid,
                            depth,
                        )
                        .await;
                        let elapsed_ms = step_start.elapsed().as_millis() as u64;
                        let (ok, output) = match res {
                            Ok(body) => (true, body),
                            Err(e) => (false, format!("{e:#}")),
                        };
                        st.bg_tasks.push_line(
                            &tid,
                            format!(
                                "[{exec_num}/{total_expanded}] {} {label} ({full_tool}, {elapsed_ms}ms)",
                                if ok { "ok" } else { "ERROR" }
                            ),
                        );
                        BatchCallOutcome {
                            exec_num,
                            label,
                            tool: full_tool,
                            elapsed_ms,
                            ok,
                            skipped: false,
                            output,
                        }
                    }
                });
            let parallel_fut = join_all(futs);
            tokio::pin!(parallel_fut);
            let rem = hard_deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::select! {
                _ = &mut cancel_rx => {
                    cancelled = true;
                    aborted_reason = Some("Cancelled by Monitor(action=\"stop\").".to_string());
                }
                res = tokio::time::timeout(rem, &mut parallel_fut) => {
                    match res {
                        Ok(list) => outcomes = list,
                        Err(_) => {
                            aborted_reason = Some(format!(
                                "background pipeline ceiling ({BACKGROUND_BATCH_MAX_SECS}s) reached"
                            ));
                        }
                    }
                }
            }
        } else {
            let mut vars = initial_vars;
            let mut last_output = String::new();
            let mut executed_calls: usize = 0;

            'outer: for rep_idx in 0..top_repeat {
                vars.insert("repeat_index".into(), json!(rep_idx));
                vars.insert("repeat_num".into(), json!(rep_idx + 1));

                for (step_idx, step) in validated_steps.iter().enumerate() {
                    // Build iteration items for this step (for_each items OR repeat count).
                    let iterations: Vec<(usize, Option<Value>)> = if let Some(ref items) = step.for_each
                    {
                        items
                            .iter()
                            .enumerate()
                            .map(|(i, v)| (i, Some(v.clone())))
                            .collect()
                    } else {
                        (0..step.repeat).map(|i| (i, None)).collect()
                    };

                    let total_iters = iterations.len();
                    for (iter_idx, item_opt) in iterations {
                        if tokio::time::Instant::now() >= hard_deadline {
                            aborted_reason = Some(format!(
                                "background pipeline ceiling ({BACKGROUND_BATCH_MAX_SECS}s) reached after {executed_calls} call(s)"
                            ));
                            break 'outer;
                        }
                        if cancel_rx.try_recv().is_ok() {
                            cancelled = true;
                            aborted_reason = Some(format!(
                                "Cancelled by Monitor(action=\"stop\") after {executed_calls} call(s)."
                            ));
                            break 'outer;
                        }

                        vars.insert("index".into(), json!(iter_idx));
                        vars.insert("iter".into(), json!(iter_idx + 1));
                        if let Some(item_val) = item_opt {
                            vars.insert("item".into(), item_val);
                        } else {
                            vars.remove("item");
                        }

                        let iter_label = build_iter_label(
                            &step.label,
                            rep_idx,
                            top_repeat,
                            iter_idx,
                            total_iters,
                        );

                        // Evaluate optional `when_contains` / `when_not_contains` guard.
                        if step.when_contains.is_some() || step.when_not_contains.is_some() {
                            let subject = match step.when_var.as_deref() {
                                Some(var_name) => lookup_var_path(&vars, var_name)
                                    .map(value_to_interp_string)
                                    .unwrap_or_default(),
                                None => last_output.clone(),
                            };
                            let mut allow = true;
                            if let Some(ref needle) = step.when_contains {
                                let resolved_needle = render_template_str(needle, &vars);
                                if !subject.contains(&resolved_needle) {
                                    allow = false;
                                }
                            }
                            if allow
                                && let Some(ref needle) = step.when_not_contains
                            {
                                let resolved_needle = render_template_str(needle, &vars);
                                if subject.contains(&resolved_needle) {
                                    allow = false;
                                }
                            }
                            if !allow {
                                bg_state.bg_tasks.push_line(
                                    &bg_task_id,
                                    format!("[skip] {iter_label} ({}) — when condition not met", step.full_tool),
                                );
                                outcomes.push(BatchCallOutcome {
                                    exec_num: executed_calls,
                                    label: iter_label,
                                    tool: step.full_tool.clone(),
                                    elapsed_ms: 0,
                                    ok: true,
                                    skipped: true,
                                    output: "skipped (when condition not met)".to_string(),
                                });
                                continue;
                            }
                        }

                        let has_until =
                            step.until_contains.is_some() || step.until_not_contains.is_some();
                        let attempts_limit = if has_until { step.max_attempts } else { 1 };
                        let mut final_ok = false;
                        let mut final_output = String::new();
                        let mut final_elapsed_ms = 0u64;
                        let mut condition_satisfied = !has_until;

                        for attempt in 1..=attempts_limit {
                            if max_iterations > 0 && executed_calls >= max_iterations {
                                aborted_reason = Some(format!(
                                    "max_iterations={max_iterations} reached before {iter_label} (pass higher `max_iterations` or `0` for unlimited, or use `McpScript`)"
                                ));
                                break 'outer;
                            }
                            if tokio::time::Instant::now() >= hard_deadline {
                                aborted_reason = Some(format!(
                                    "background pipeline ceiling ({BACKGROUND_BATCH_MAX_SECS}s) reached after {executed_calls} call(s)"
                                ));
                                break 'outer;
                            }
                            if cancel_rx.try_recv().is_ok() {
                                cancelled = true;
                                aborted_reason = Some(format!(
                                    "Cancelled by Monitor(action=\"stop\") before {iter_label}."
                                ));
                                break 'outer;
                            }

                            executed_calls += 1;
                            vars.insert("attempt".into(), json!(attempt));
                            let rendered_args = render_template_value(&step.arguments, &vars);
                            let step_start = Instant::now();
                            let attempt_tag = if attempts_limit > 1 {
                                format!(" (attempt {attempt}/{attempts_limit})")
                            } else {
                                String::new()
                            };
                            bg_state.bg_tasks.push_line(
                                &bg_task_id,
                                format!("[#{executed_calls}] {iter_label}{attempt_tag} -> {}", step.full_tool),
                            );

                            let call_fut = execute_one_call(
                                bg_state.clone(),
                                &bg_session,
                                &step.full_tool,
                                rendered_args,
                                per_call_timeout_ms,
                                &bg_task_id,
                                depth,
                            );
                            tokio::pin!(call_fut);
                            let rem =
                                hard_deadline.saturating_duration_since(tokio::time::Instant::now());
                            let step_result = tokio::select! {
                                _ = &mut cancel_rx => {
                                    cancelled = true;
                                    aborted_reason = Some(format!(
                                        "Cancelled by Monitor(action=\"stop\") during {iter_label} ({}).",
                                        step.full_tool
                                    ));
                                    break 'outer;
                                }
                                res = tokio::time::timeout(rem, &mut call_fut) => {
                                    match res {
                                        Ok(r) => r,
                                        Err(_) => {
                                            aborted_reason = Some(format!(
                                                "background pipeline ceiling ({BACKGROUND_BATCH_MAX_SECS}s) reached during {iter_label}"
                                            ));
                                            break 'outer;
                                        }
                                    }
                                }
                            };

                            let elapsed_ms = step_start.elapsed().as_millis() as u64;
                            let (ok, output) = match step_result {
                                Ok(body) => (true, body),
                                Err(e) => (false, format!("{e:#}")),
                            };
                            bg_state.bg_tasks.push_line(
                                &bg_task_id,
                                format!(
                                    "[#{executed_calls}] {} {iter_label}{attempt_tag} ({}, {elapsed_ms}ms)",
                                    if ok { "ok" } else { "ERROR" },
                                    step.full_tool
                                ),
                            );

                            final_ok = ok;
                            final_output = output;
                            final_elapsed_ms = elapsed_ms;

                            if !has_until {
                                break;
                            }

                            let mut matched = ok;
                            if matched
                                && let Some(ref needle) = step.until_contains
                            {
                                let resolved = render_template_str(needle, &vars);
                                if !final_output.contains(&resolved) {
                                    matched = false;
                                }
                            }
                            if matched
                                && let Some(ref needle) = step.until_not_contains
                            {
                                let resolved = render_template_str(needle, &vars);
                                if final_output.contains(&resolved) {
                                    matched = false;
                                }
                            }
                            if matched {
                                condition_satisfied = true;
                                break;
                            }

                            if attempt < attempts_limit {
                                let poll_wait = step
                                    .delay_ms
                                    .or_else(|| (step_delay_ms > 0).then_some(step_delay_ms))
                                    .unwrap_or(DEFAULT_UNTIL_POLL_DELAY_MS)
                                    .min(MAX_STEP_DELAY_MS);
                                if poll_wait > 0 {
                                    let sleep_rem = hard_deadline
                                        .saturating_duration_since(tokio::time::Instant::now())
                                        .min(Duration::from_millis(poll_wait));
                                    if !sleep_rem.is_zero() {
                                        tokio::select! {
                                            _ = &mut cancel_rx => {
                                                cancelled = true;
                                                aborted_reason = Some(format!(
                                                    "Cancelled by Monitor(action=\"stop\") while polling {iter_label}."
                                                ));
                                                break 'outer;
                                            }
                                            _ = tokio::time::sleep(sleep_rem) => {}
                                        }
                                    }
                                }
                            }
                        }

                        if has_until && !condition_satisfied {
                            final_ok = false;
                            final_output = format!(
                                "until condition not satisfied after {attempts_limit} attempt(s). Last output:\n{final_output}"
                            );
                        }

                        last_output = final_output.clone();
                        if let Some(ref var_name) = step.save_as {
                            vars.insert(var_name.clone(), parse_saved_value(&final_output));
                        }

                        outcomes.push(BatchCallOutcome {
                            exec_num: executed_calls,
                            label: iter_label.clone(),
                            tool: step.full_tool.clone(),
                            elapsed_ms: final_elapsed_ms,
                            ok: final_ok,
                            skipped: false,
                            output: final_output,
                        });

                        if !final_ok && step.policy != "continue" {
                            aborted_reason = Some(format!(
                                "stopped after {iter_label} ({}) failed",
                                step.full_tool
                            ));
                            break 'outer;
                        }

                        let is_very_last = rep_idx + 1 >= top_repeat
                            && step_idx + 1 >= template_count
                            && iter_idx + 1 >= total_iters;
                        let pause_ms =
                            step.delay_ms
                                .unwrap_or(if is_very_last { 0 } else { step_delay_ms });
                        if pause_ms > 0 && !is_very_last {
                            let sleep_rem = hard_deadline
                                .saturating_duration_since(tokio::time::Instant::now())
                                .min(Duration::from_millis(pause_ms));
                            if !sleep_rem.is_zero() {
                                tokio::select! {
                                    _ = &mut cancel_rx => {
                                        cancelled = true;
                                        aborted_reason = Some(format!(
                                            "Cancelled by Monitor(action=\"stop\") during delay after {iter_label}."
                                        ));
                                        break 'outer;
                                    }
                                    _ = tokio::time::sleep(sleep_rem) => {}
                                }
                            }
                        }
                    }
                }
            }
        }

        let rendered = render_batch_report(
            &bg_mode,
            output_mode,
            &outcomes,
            aborted_reason.as_deref(),
            pipeline_started.elapsed().as_millis() as u64,
        );
        let compacted = bg_state.spillovers.compact_or_spill(
            "McpBatch",
            &format!("mcp-batch-{}", outcomes.len()),
            &rendered,
            MAX_BATCH_OUTPUT_CHARS,
        );

        let final_status = if cancelled {
            TaskStatus::Stopped
        } else {
            TaskStatus::Completed
        };
        bg_state.bg_tasks.finish(
            &bg_task_id,
            final_status,
            Some(if cancelled { 1 } else { 0 }),
            Some(compacted),
        );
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
                            final_res.unwrap_or_else(|| "McpBatch pipeline failed".into())
                        );
                    }
                    TaskStatus::Stopped => {
                        return Ok(final_res
                            .unwrap_or_else(|| "McpBatch pipeline was stopped.".into()));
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

    // Still running past foreground wait (or explicit run_in_background=true): return a Monitor handle!
    let (summary, progress_lines, _) = state
        .bg_tasks
        .poll_delta_with_options(&task_id, 0, 16, false)
        .await?;
    if summary.status == TaskStatus::Completed
        && let Some((_, Some(res))) = state.bg_tasks.get_summary(&task_id)
    {
        return Ok(res);
    }

    let progress_note = if progress_lines.is_empty() {
        String::new()
    } else {
        format!("\n- recent progress:\n  {}", progress_lines.join("\n  "))
    };
    let reason = if run_bg {
        "started in background (run_in_background=true)"
    } else {
        "still running — auto-promoted to background before Gemini Web's 60s timeout (all remaining calls/loops continue executing locally)"
    };
    Ok(format!(
        "McpBatch pipeline ({template_count} step template(s), repeat={top_repeat}, mode={mode}) {reason}.\n- task_id: {task_id}\n- elapsed: {}ms (background ceiling: {BACKGROUND_BATCH_MAX_SECS}s){progress_note}\nCall `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=35000)` to wait for completion and retrieve the full batch report in ONE call, or `Monitor(action=\"stop\", task_id=\"{task_id}\")` to cancel.",
        started.elapsed().as_millis()
    ))
}

fn build_iter_label(
    base: &str,
    rep_idx: usize,
    top_repeat: usize,
    iter_idx: usize,
    total_iters: usize,
) -> String {
    let mut s = base.to_string();
    if top_repeat > 1 {
        s.push_str(&format!("[r{}]", rep_idx + 1));
    }
    if total_iters > 1 {
        s.push_str(&format!("#{}", iter_idx + 1));
    }
    s
}

async fn execute_one_call(
    state: Arc<AppState>,
    session_id: &str,
    full_name: &str,
    args: Value,
    timeout_ms: Option<u64>,
    parent_task_id: &str,
    depth: usize,
) -> Result<String> {
    if full_name.starts_with("builtin__") {
        return invoke_deferred_builtin(state, session_id, full_name, args).await;
    }
    if full_name.starts_with("mcp__") {
        let (server_name, _) = parse_downstream_tool_name(full_name)?;
        let opts: CallToolOptions = state
            .downstream
            .effective_call_options(server_name, timeout_ms);
        let progress_state = state.clone();
        let tid = parent_task_id.to_string();
        let on_progress = move |ev: crate::mcp::downstream::ProgressEvent| {
            let line = match (ev.total, ev.message.as_deref()) {
                (Some(t), Some(m)) => format!("  [progress {:.0}/{:.0}] {m}", ev.progress, t),
                (Some(t), None) => format!("  [progress {:.0}/{:.0}]", ev.progress, t),
                (None, Some(m)) => format!("  [progress {:.0}] {m}", ev.progress),
                (None, None) => format!("  [progress {:.0}]", ev.progress),
            };
            progress_state.bg_tasks.push_line(&tid, line);
        };
        let val = state
            .downstream
            .call_tool_with_options(full_name, args, opts, Some(&on_progress))
            .await?;
        return Ok(format_mcp_tool_result(&val));
    }
    tools::call_tool_boxed(
        state,
        session_id.to_string(),
        full_name.to_string(),
        args,
        depth,
    )
    .await
}

fn render_batch_report(
    mode: &str,
    output_mode: OutputMode,
    outcomes: &[BatchCallOutcome],
    aborted_reason: Option<&str>,
    total_elapsed_ms: u64,
) -> String {
    let executed: Vec<&BatchCallOutcome> = outcomes.iter().filter(|o| !o.skipped).collect();
    let ok_count = executed.iter().filter(|o| o.ok).count();
    let err_count = executed.len().saturating_sub(ok_count);
    let skipped = outcomes.len().saturating_sub(executed.len());

    let mut out = format!(
        "=== McpBatch (mode={mode}, executed={}, ok={ok_count}, errors={err_count}, skipped={skipped}, {total_elapsed_ms}ms) ===\n",
        executed.len()
    );
    if let Some(reason) = aborted_reason {
        out.push_str(&format!("Note: {reason}\n"));
    }

    let last_executed_pos = outcomes.iter().rposition(|o| !o.skipped);
    for (pos, o) in outcomes.iter().enumerate() {
        let status = if o.skipped {
            "SKIP"
        } else if o.ok {
            "ok"
        } else {
            "ERROR"
        };
        let is_last = Some(pos) == last_executed_pos;
        match output_mode {
            OutputMode::Full => {
                out.push_str(&format!(
                    "\n--- Call #{} [{} | {}] {status} ({}ms) ---\n{}\n",
                    o.exec_num, o.label, o.tool, o.elapsed_ms, o.output
                ));
            }
            OutputMode::Compact => {
                if (!o.ok && !o.skipped) || is_last {
                    out.push_str(&format!(
                        "\n--- Call #{} [{} | {}] {status} ({}ms) ---\n{}\n",
                        o.exec_num, o.label, o.tool, o.elapsed_ms, o.output
                    ));
                } else {
                    let preview: String = o
                        .output
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect();
                    out.push_str(&format!(
                        "- Call #{} [{} | {}] {status} ({}ms, {} chars): {preview}\n",
                        o.exec_num,
                        o.label,
                        o.tool,
                        o.elapsed_ms,
                        o.output.len()
                    ));
                }
            }
            OutputMode::LastOnly => {
                if (!o.ok && !o.skipped) || is_last {
                    out.push_str(&format!(
                        "\n--- Call #{} [{} | {}] {status} ({}ms) ---\n{}\n",
                        o.exec_num, o.label, o.tool, o.elapsed_ms, o.output
                    ));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_server_shorthand_core_and_full_names() {
        assert_eq!(
            resolve_call_tool_name("drag", Some("computer-use")).unwrap(),
            "mcp__computer-use__drag"
        );
        assert_eq!(
            resolve_call_tool_name("mcp__other__click", Some("computer-use")).unwrap(),
            "mcp__other__click"
        );
        assert_eq!(
            resolve_call_tool_name("builtin__git_status", Some("computer-use")).unwrap(),
            "builtin__git_status"
        );
        assert_eq!(resolve_call_tool_name("Read", None).unwrap(), "Read");
        assert!(resolve_call_tool_name("drag", None).is_err());
        assert!(resolve_call_tool_name("   ", Some("computer-use")).is_err());
    }

    #[test]
    fn renders_typed_and_interpolated_templates() {
        let mut vars = HashMap::new();
        vars.insert("x".into(), json!(420));
        vars.insert("item".into(), json!({ "name": "hero", "coords": { "y": 150 } }));
        vars.insert("arr".into(), json!(["first", "second"]));

        let tpl = json!({
            "exact_num": "{{x}}",
            "nested": "{{item.coords.y}}",
            "arr_idx": "{{arr.1}}",
            "msg": "Move {{item.name}} to ({{x}}, {{item.coords.y}})",
            "missing": "{{unknown_key}}"
        });
        let rendered = render_template_value(&tpl, &vars);
        assert_eq!(rendered["exact_num"], json!(420));
        assert_eq!(rendered["nested"], json!(150));
        assert_eq!(rendered["arr_idx"], json!("second"));
        assert_eq!(rendered["msg"], json!("Move hero to (420, 150)"));
        assert_eq!(rendered["missing"], json!("{{unknown_key}}"));
    }

    #[test]
    fn compact_and_last_only_output_modes_preserve_errors_and_final_step() {
        let outcomes = vec![
            BatchCallOutcome {
                exec_num: 1,
                label: "c1".into(),
                tool: "mcp__computer-use__click".into(),
                elapsed_ms: 40,
                ok: true,
                skipped: false,
                output: "clicked ok\nsecond line".into(),
            },
            BatchCallOutcome {
                exec_num: 2,
                label: "c2".into(),
                tool: "mcp__computer-use__drag".into(),
                elapsed_ms: 55,
                ok: false,
                skipped: false,
                output: "target missing".into(),
            },
            BatchCallOutcome {
                exec_num: 3,
                label: "c3".into(),
                tool: "mcp__computer-use__screenshot".into(),
                elapsed_ms: 90,
                ok: true,
                skipped: false,
                output: "final screenshot payload".into(),
            },
        ];

        let compact = render_batch_report("sequential", OutputMode::Compact, &outcomes, None, 185);
        assert!(compact.contains("- Call #1 [c1 | mcp__computer-use__click] ok"));
        assert!(!compact.contains("second line"));
        assert!(compact.contains("target missing"));
        assert!(compact.contains("final screenshot payload"));

        let last_only =
            render_batch_report("sequential", OutputMode::LastOnly, &outcomes, None, 185);
        assert!(!last_only.contains("clicked ok"));
        assert!(last_only.contains("target missing"));
        assert!(last_only.contains("final screenshot payload"));
    }
}
