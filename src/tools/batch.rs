use crate::security::AccessMode;
use crate::state::AppState;
use crate::tools;
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_BATCH_STEPS: usize = 25;
const MAX_BATCH_STEP_DELAY_MS: u64 = 15_000;
const MAX_BATCH_TIMEOUT_MS: u64 = 48_000;
const MAX_BATCH_OUTPUT_CHARS: usize = 24_000;

#[derive(Debug, Clone, Deserialize)]
struct BatchStep {
    id: Option<String>,
    tool: String,
    #[serde(default = "default_args")]
    arguments: Value,
    /// Optional pause in ms AFTER this step completes (0..=15000, sequential/auto lanes).
    delay_ms: Option<u64>,
    on_error: Option<String>,
}

fn default_args() -> Value {
    json!({})
}

#[derive(Debug, Deserialize)]
struct BatchArgs {
    steps: Vec<BatchStep>,
    /// Execution lane strategy: "auto" (default: parallel consecutive read-only steps, sequential mutations),
    /// "parallel" (all steps concurrently), or "sequential" (strict in-order pipeline).
    mode: Option<String>,
    /// Optional working directory applied to the session before step 1.
    cwd: Option<String>,
    /// Stop executing remaining steps when a step errors (default true; overridable per step via `on_error`).
    stop_on_error: Option<bool>,
    /// Total wall-clock budget in ms (default 45000, max 48000 — stays safely below Gemini Web's 60s timeout).
    timeout_ms: Option<u64>,
}

struct StepOutcome {
    index: usize,
    label: String,
    tool: String,
    elapsed_ms: u64,
    ok: bool,
    output: String,
}

fn is_read_only_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Read" | "Glob" | "Grep" | "LSP" | "RepoMap" | "Skill" | "snip"
    )
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    execute_at_depth(state, session_id, raw_args, 0).await
}

pub async fn execute_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    depth: usize,
) -> Result<String> {
    execute_inner(state, session_id, raw_args, true, None, depth).await
}

/// Subagent-scoped Batch execution: restricts steps to `allowed_tools` and forwards bounded
/// nesting `depth` for `Agent` / `McpScript` calls.
pub async fn execute_scoped(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    allowed_tools: &[&str],
) -> Result<String> {
    execute_scoped_at_depth(state, session_id, raw_args, allowed_tools, usize::MAX).await
}

pub async fn execute_scoped_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    allowed_tools: &[&str],
    depth: usize,
) -> Result<String> {
    let allowed: Vec<String> = allowed_tools.iter().map(|s| (*s).to_string()).collect();
    let allow_agent = allowed.iter().any(|a| a == "Agent");
    execute_inner(
        state,
        session_id,
        raw_args,
        allow_agent,
        Some(allowed),
        depth,
    )
    .await
}

async fn execute_inner(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    allow_agent: bool,
    allowed_tools: Option<Vec<String>>,
    depth: usize,
) -> Result<String> {
    let args: BatchArgs = serde_json::from_value(raw_args).context("invalid Batch arguments")?;
    if args.steps.is_empty() {
        bail!("Batch requires at least 1 step in 'steps'");
    }
    if args.steps.len() > MAX_BATCH_STEPS {
        bail!(
            "Batch supports at most {MAX_BATCH_STEPS} steps per call (got {})",
            args.steps.len()
        );
    }

    // Reject nested Batch calls and disallowed tools upfront
    for (idx, step) in args.steps.iter().enumerate() {
        if step.tool.eq_ignore_ascii_case("Batch") {
            bail!(
                "step #{} invokes 'Batch': nested Batch pipelines are forbidden",
                idx + 1
            );
        }
        if !allow_agent && step.tool.eq_ignore_ascii_case("Agent") {
            bail!(
                "step #{} invokes 'Agent': recursive subagent spawning inside Batch is forbidden",
                idx + 1
            );
        }
        if let Some(ref allow) = allowed_tools {
            let is_direct_external =
                step.tool.starts_with("mcp__") || step.tool.starts_with("builtin__");
            let permitted = allow.iter().any(|a| a == &step.tool)
                || (is_direct_external && allow.iter().any(|a| a == "ToolSearch"));
            if !permitted {
                bail!(
                    "step #{} invokes '{}': not permitted in this subagent profile",
                    idx + 1,
                    step.tool
                );
            }
        }
    }

    // Apply optional top-level cwd before running steps
    if let Some(ref p) = args.cwd
        && !p.trim().is_empty()
    {
        let current_cwd = state.session_cwd(session_id);
        let resolved = state.guard.read().resolve_path(p, &current_cwd, AccessMode::Read)?;
        if !resolved.is_dir() {
            bail!("Batch cwd '{}' is not a directory", resolved.display());
        }
        state.set_session_cwd(session_id, resolved);
    }

    let mode = args
        .mode
        .as_deref()
        .unwrap_or("auto")
        .trim()
        .to_lowercase();
    if !matches!(mode.as_str(), "auto" | "parallel" | "sequential") {
        bail!("invalid Batch mode '{mode}' (expected auto|parallel|sequential)");
    }

    let stop_on_error = args.stop_on_error.unwrap_or(true);
    let budget_ms = args
        .timeout_ms
        .unwrap_or(45_000)
        .clamp(2_000, MAX_BATCH_TIMEOUT_MS);
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(budget_ms);
    let total = args.steps.len();

    let mut outcomes: Vec<StepOutcome> = Vec::with_capacity(total);
    let mut aborted_reason: Option<String> = None;

    if mode == "parallel" {
        let futs = args.steps.into_iter().enumerate().map(|(idx, step)| {
            let st = state.clone();
            let sid = session_id.to_string();
            async move { run_step(st, &sid, idx, step, deadline, allow_agent, depth).await }
        });
        outcomes = join_all(futs).await;
    } else {
        let mut i = 0usize;
        while i < total {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem < Duration::from_millis(400) {
                aborted_reason = Some(format!(
                    "wall-clock budget ({budget_ms}ms) reached before step {}/{total}",
                    i + 1
                ));
                break;
            }

            if mode == "auto" && is_read_only_tool(&args.steps[i].tool) {
                let start = i;
                while i < total && is_read_only_tool(&args.steps[i].tool) {
                    i += 1;
                }
                let futs = (start..i).map(|idx| {
                    let st = state.clone();
                    let sid = session_id.to_string();
                    let step = args.steps[idx].clone();
                    async move { run_step(st, &sid, idx, step, deadline, allow_agent, depth).await }
                });
                let batch_res = join_all(futs).await;
                let mut should_stop = false;
                for (offset, res) in batch_res.into_iter().enumerate() {
                    let step_policy = args.steps[start + offset]
                        .on_error
                        .as_deref()
                        .unwrap_or(if stop_on_error { "stop" } else { "continue" });
                    let failed = !res.ok;
                    let idx1 = res.index + 1;
                    let tname = res.tool.clone();
                    outcomes.push(res);
                    if failed && step_policy != "continue" {
                        should_stop = true;
                        aborted_reason = Some(format!(
                            "stopped after step {idx1}/{total} ({tname}) failed"
                        ));
                    }
                }
                if should_stop {
                    break;
                }
            } else {
                let step = args.steps[i].clone();
                let step_delay_ms = step.delay_ms.unwrap_or(0).min(MAX_BATCH_STEP_DELAY_MS);
                let step_policy = step
                    .on_error
                    .as_deref()
                    .unwrap_or(if stop_on_error { "stop" } else { "continue" })
                    .to_string();
                let res =
                    run_step(state.clone(), session_id, i, step, deadline, allow_agent, depth)
                        .await;
                let failed = !res.ok;
                let idx1 = res.index + 1;
                let tname = res.tool.clone();
                outcomes.push(res);
                i += 1;
                if failed && step_policy != "continue" {
                    aborted_reason = Some(format!(
                        "stopped after step {idx1}/{total} ({tname}) failed"
                    ));
                    break;
                }
                if step_delay_ms > 0 && i < total {
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    let pause = rem.min(Duration::from_millis(step_delay_ms));
                    if !pause.is_zero() {
                        tokio::time::sleep(pause).await;
                    }
                }
            }
        }
    }

    let ok_count = outcomes.iter().filter(|o| o.ok).count();
    let err_count = outcomes.len().saturating_sub(ok_count);
    let skipped = total.saturating_sub(outcomes.len());
    let total_elapsed = started.elapsed().as_millis();

    let mut rendered = format!(
        "=== Batch (mode={mode}, completed={}/{total}, ok={ok_count}, errors={err_count}, skipped={skipped}, {total_elapsed}ms) ===\n",
        outcomes.len()
    );
    if let Some(ref reason) = aborted_reason {
        rendered.push_str(&format!("Note: {reason}\n"));
    }

    for o in outcomes {
        let status = if o.ok { "ok" } else { "ERROR" };
        rendered.push_str(&format!(
            "\n--- Step {}/{total} [{} | {}] {status} ({}ms) ---\n{}\n",
            o.index + 1,
            o.label,
            o.tool,
            o.elapsed_ms,
            o.output
        ));
    }

    Ok(state.spillovers.compact_or_spill(
        "Batch",
        &format!("batch-{total}-steps"),
        &rendered,
        MAX_BATCH_OUTPUT_CHARS,
    ))
}

async fn run_step(
    state: Arc<AppState>,
    session_id: &str,
    index: usize,
    step: BatchStep,
    deadline: tokio::time::Instant,
    allow_agent: bool,
    depth: usize,
) -> StepOutcome {
    let label = step
        .id
        .clone()
        .unwrap_or_else(|| format!("s{}", index + 1));
    let tool_name = step.tool.clone();
    let step_start = Instant::now();

    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
    let rem_ms = (rem.as_millis() as u64).max(1_000);

    // Clamp shell/monitor wait parameters so slow steps auto-background cleanly within the Batch deadline
    let mut args = step.arguments;
    let inner_cap = rem_ms.saturating_sub(500).clamp(1_000, 45_000);
    if let Some(obj) = args.as_object_mut() {
        if tool_name == "Bash" {
            let cur = obj
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(inner_cap);
            obj.insert("timeout_ms".into(), json!(cur.min(inner_cap)));
        } else if tool_name == "Monitor" {
            let cur = obj
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(inner_cap.min(30_000));
            obj.insert("wait_ms".into(), json!(cur.min(inner_cap)));
        }
    }

    let outcome = if tool_name == "ToolSearch" {
        let exec_fut = tools::tool_search::execute_with_sync_cap(
            state,
            session_id,
            args,
            Some(inner_cap),
        );
        match tokio::time::timeout(rem, exec_fut).await {
            Ok(Ok(out)) => (true, out),
            Ok(Err(err)) => (false, format!("{err:#}")),
            Err(_) => (
                false,
                format!("step timed out after {rem_ms}ms remaining Batch budget"),
            ),
        }
    } else if tool_name == "McpBatch" {
        let exec_fut = tools::mcp_batch::execute_at_depth(
            state,
            session_id,
            args,
            depth,
            Some(inner_cap),
        );
        match tokio::time::timeout(rem, exec_fut).await {
            Ok(Ok(out)) => (true, out),
            Ok(Err(err)) => (false, format!("{err:#}")),
            Err(_) => (
                false,
                format!("step timed out after {rem_ms}ms remaining Batch budget"),
            ),
        }
    } else if tool_name == "McpScript" {
        let exec_fut = Box::pin(tools::mcp_script::execute_at_depth(
            state,
            session_id,
            args,
            depth,
            Some(inner_cap),
        ));
        match tokio::time::timeout(rem, exec_fut).await {
            Ok(Ok(out)) => (true, out),
            Ok(Err(err)) => (false, format!("{err:#}")),
            Err(_) => (
                false,
                format!("step timed out after {rem_ms}ms remaining Batch budget"),
            ),
        }
    } else if tool_name.starts_with("mcp__") || tool_name.starts_with("builtin__") {
        let wrapped = json!({
            "invoke_tool": tool_name,
            "invoke_args": args,
        });
        let exec_fut = tools::tool_search::execute_with_sync_cap(
            state,
            session_id,
            wrapped,
            Some(inner_cap),
        );
        match tokio::time::timeout(rem, exec_fut).await {
            Ok(Ok(out)) => (true, out),
            Ok(Err(err)) => (false, format!("{err:#}")),
            Err(_) => (
                false,
                format!("step timed out after {rem_ms}ms remaining Batch budget"),
            ),
        }
    } else {
        let exec_fut = dispatch_leaf(state, session_id, &tool_name, args, allow_agent, depth);
        match tokio::time::timeout(rem, exec_fut).await {
            Ok(Ok(out)) => (true, out),
            Ok(Err(err)) => (false, format!("{err:#}")),
            Err(_) => (
                false,
                format!("step timed out after {rem_ms}ms remaining Batch budget"),
            ),
        }
    };

    StepOutcome {
        index,
        label,
        tool: tool_name,
        elapsed_ms: step_start.elapsed().as_millis() as u64,
        ok: outcome.0,
        output: outcome.1,
    }
}

async fn dispatch_leaf(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    args: Value,
    allow_agent: bool,
    depth: usize,
) -> Result<String> {
    match name {
        "Read" => tools::read::execute(state, session_id, args).await,
        "Write" => tools::write::execute(state, session_id, args).await,
        "Edit" => tools::edit::execute(state, session_id, args).await,
        "Glob" => tools::glob::execute(state, session_id, args).await,
        "Grep" => tools::grep::execute(state, session_id, args).await,
        "LSP" => tools::lsp_tool::execute(state, session_id, args).await,
        "Bash" => tools::bash::execute(state, session_id, args).await,
        "Monitor" => tools::monitor::execute(state, session_id, args).await,
        "RepoMap" => tools::repomap_tool::execute(state, session_id, args).await,
        "Skill" => tools::skill_tool::execute(state, session_id, args).await,
        "snip" => tools::snip::execute(state, session_id, args).await,
        "ToolSearch" => tools::tool_search::execute(state, session_id, args).await,
        "McpBatch" => {
            tools::call_tool_boxed(state, session_id.to_string(), "McpBatch".to_string(), args, depth)
                .await
        }
        "McpScript" => {
            tools::call_tool_boxed(state, session_id.to_string(), "McpScript".to_string(), args, depth)
                .await
        }
        "Agent" if allow_agent => {
            tools::call_tool_boxed(state, session_id.to_string(), "Agent".to_string(), args, depth)
                .await
        }
        other => bail!(
            "unsupported Batch step tool '{other}'. Allowed: Read, Write, Edit, Glob, Grep, LSP, Bash, Monitor, RepoMap, Skill, snip, ToolSearch, McpBatch, McpScript, mcp__<server>__<tool>, builtin__*"
        ),
    }
}
