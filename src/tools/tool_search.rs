use crate::mcp::downstream::{CallToolOptions, parse_downstream_tool_name};
use crate::security::AccessMode;
use crate::state::{AppState, TaskKind, TaskStatus};
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;

const MAX_TOOL_SEARCH_BATCH_CALLS: usize = 8;

#[derive(Debug, Deserialize)]
struct ToolCallItem {
    id: Option<String>,
    tool: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize)]
struct ToolSearchArgs {
    query: Option<String>,
    max_results: Option<usize>,
    invoke_tool: Option<String>,
    #[serde(default)]
    invoke_args: Value,
    /// Batch invoke up to 8 downstream MCP or deferred built-in tools concurrently in 1 turn.
    calls: Option<Vec<ToolCallItem>>,
    /// Override call timeout in ms (1000..=300000; resets on MCP notifications/progress).
    timeout_ms: Option<u64>,
    /// Start downstream MCP invocation asynchronously and return an `mcp-<id>` handle immediately.
    run_in_background: Option<bool>,
    /// Force-reconnect and refresh cached tool schemas for one server name or `"all"`.
    refresh_server: Option<String>,
}

struct DeferredBuiltin {
    name: &'static str,
    description: &'static str,
    schema_hint: &'static str,
}

const DEFERRED_BUILTINS: &[DeferredBuiltin] = &[
    DeferredBuiltin {
        name: "builtin__git_status",
        description: "Show concise `git status --short --branch` and recent commits for the active directory (or optional `cwd`).",
        schema_hint: "{ \"cwd\"?: string }",
    },
    DeferredBuiltin {
        name: "builtin__git_diff",
        description: "Show `git diff` (staged or unstaged) with optional path/cwd filter, automatically compacted.",
        schema_hint: "{ \"cwd\"?: string, \"staged\"?: bool, \"path\"?: string, \"stat_only\"?: bool }",
    },
    DeferredBuiltin {
        name: "builtin__file_undo",
        description: "Revert the most recent Edit or Write performed in this session using its saved undo snapshot.",
        schema_hint: "{}",
    },
    DeferredBuiltin {
        name: "builtin__web_fetch",
        description: "Fetch a public HTTP(S) documentation or API URL and return a clean text excerpt.",
        schema_hint: "{ \"url\": string, \"max_chars\"?: integer }",
    },
];

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    execute_with_sync_cap(state, session_id, raw_args, None).await
}

/// Internal entry point allowing `Batch` to pass its remaining wall-clock budget so slow
/// downstream MCP calls promote cleanly to `Monitor` (`mcp-<id>`) before `Batch` times out.
pub async fn execute_with_sync_cap(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    let args: ToolSearchArgs =
        serde_json::from_value(raw_args).context("invalid ToolSearch arguments")?;

    // 1. Explicit server refresh / reconnect mode
    if let Some(ref target) = args.refresh_server {
        let target_clean = target.trim();
        let results = state.downstream.refresh_servers(target_clean).await;
        if results.is_empty() {
            return Ok("No downstream MCP servers configured to refresh.".into());
        }
        let mut out = format!(
            "Refreshed {} downstream MCP server(s):\n",
            results.len()
        );
        for (srv, res) in results {
            match res {
                Ok(n) => out.push_str(&format!("- `{srv}`: ready ({n} tools cached)\n")),
                Err(e) => out.push_str(&format!("- `{srv}`: ERROR — {e:#}\n")),
            }
        }
        return Ok(out);
    }

    // 2. Concurrent multi-call batch mode (`calls[]`)
    if let Some(calls) = args.calls {
        if calls.is_empty() {
            bail!("ToolSearch 'calls' array must contain at least 1 call");
        }
        if calls.len() > MAX_TOOL_SEARCH_BATCH_CALLS {
            bail!(
                "ToolSearch 'calls' supports at most {MAX_TOOL_SEARCH_BATCH_CALLS} calls per turn (got {})",
                calls.len()
            );
        }
        let run_bg = args.run_in_background.unwrap_or(false);
        let timeout_ms = args.timeout_ms;
        let started = Instant::now();
        let futs = calls.into_iter().enumerate().map(|(idx, item)| {
            let st = state.clone();
            let sid = session_id.to_string();
            async move {
                let label = item
                    .id
                    .unwrap_or_else(|| format!("c{}", idx + 1));
                let tool = item.tool.trim().to_string();
                let res = invoke_single_tool(
                    st,
                    &sid,
                    &tool,
                    item.arguments,
                    timeout_ms,
                    run_bg,
                    sync_cap_override_ms,
                )
                .await;
                (idx + 1, label, tool, res)
            }
        });
        let outcomes = join_all(futs).await;
        let ok_count = outcomes.iter().filter(|(_, _, _, r)| r.is_ok()).count();
        let err_count = outcomes.len().saturating_sub(ok_count);
        let mut out = format!(
            "=== ToolSearch Batch ({} calls, ok={ok_count}, errors={err_count}, {}ms) ===\n",
            outcomes.len(),
            started.elapsed().as_millis()
        );
        for (i, label, tool, res) in outcomes {
            match res {
                Ok(body) => out.push_str(&format!("\n--- Call {i} [{label} | {tool}] ok ---\n{body}\n")),
                Err(e) => out.push_str(&format!("\n--- Call {i} [{label} | {tool}] ERROR ---\n{e:#}\n")),
            }
        }
        return Ok(state
            .spillovers
            .compact_or_spill("ToolSearch", "batch-calls", &out, 22_000));
    }

    // 3. Direct invoke mode (`invoke_tool`)
    if let Some(ref tool_name) = args.invoke_tool {
        let name = tool_name.trim();
        return invoke_single_tool(
            state,
            session_id,
            name,
            args.invoke_args,
            args.timeout_ms,
            args.run_in_background.unwrap_or(false),
            sync_cap_override_ms,
        )
        .await;
    }

    // 4. Discovery & search mode
    let query = args.query.as_deref().unwrap_or("list").trim();
    let max_results = args.max_results.unwrap_or(8).clamp(1, 30);
    let q_low = query.to_lowercase();

    let mut out = String::new();

    // Deferred built-ins
    let matched_builtins: Vec<&DeferredBuiltin> = DEFERRED_BUILTINS
        .iter()
        .filter(|b| {
            q_low.is_empty()
                || q_low == "list"
                || b.name.to_lowercase().contains(&q_low)
                || b.description.to_lowercase().contains(&q_low)
                || q_low.split_whitespace().any(|w| {
                    let clean = w.trim_start_matches('+');
                    b.name.to_lowercase().contains(clean)
                        || b.description.to_lowercase().contains(clean)
                })
        })
        .collect();

    if !matched_builtins.is_empty() {
        out.push_str("## Deferred Built-in Utilities (invoke via ToolSearch `invoke_tool`)\n");
        for b in matched_builtins {
            out.push_str(&format!(
                "- `{}` — {} | args: `{}`\n",
                b.name, b.description, b.schema_hint
            ));
        }
        out.push('\n');
    }

    // Downstream local MCP servers (disk-cached + parallel non-blocking probe on cache miss)
    let configured_servers = state.downstream.configured_server_names();
    let (mcp_hits, mcp_errors) = state
        .downstream
        .search_tools(query, max_results, !configured_servers.is_empty())
        .await;

    let statuses = state.downstream.server_statuses();
    let status_summary = if statuses.is_empty() {
        "none".to_string()
    } else {
        statuses
            .iter()
            .map(|s| {
                format!(
                    "{} [{}:{}, {} tools]",
                    s.name, s.state, s.launch_mode, s.cached_tools
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    out.push_str(&format!(
        "## Downstream Local MCP Servers ({} configured: {status_summary})\n",
        configured_servers.len()
    ));
    if !mcp_hits.is_empty() {
        for t in &mcp_hits {
            let schema_compact = serde_json::to_string(&t.input_schema).unwrap_or_default();
            let schema_short: String = schema_compact.chars().take(260).collect();
            out.push_str(&format!(
                "- `{}` — {}\n  inputSchema: `{}`\n",
                t.full_name,
                t.description.chars().take(180).collect::<String>(),
                schema_short
            ));
        }
    } else if !configured_servers.is_empty() {
        out.push_str(
            "Tip: mention a configured server name in `query` (e.g. `query: \"chrome-devtools\"`) or pass `refresh_server` to force-reconnect and refresh cached tool schemas.\n",
        );
    }
    if !mcp_errors.is_empty() {
        out.push_str(&format!("Connection warnings: {}\n", mcp_errors.join("; ")));
    }
    out.push('\n');

    // Matching local skills (global + active project CWD)
    let skill_reg = state.skills_for_session(session_id);
    let skill_hits = skill_reg
        .search(query, 5)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    if !skill_hits.is_empty() {
        out.push_str("## Matching Local Skills (load via `Skill(skill=\"<name>\")`)\n");
        for s in skill_hits {
            out.push_str(&format!(
                "- `{}` [{}]: {}\n",
                s.name,
                s.source,
                s.description.chars().take(140).collect::<String>()
            ));
        }
    }

    Ok(out)
}

async fn invoke_single_tool(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    invoke_args: Value,
    timeout_ms: Option<u64>,
    run_in_background: bool,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    if name.starts_with("builtin__") {
        return invoke_deferred_builtin(state, session_id, name, invoke_args).await;
    }
    if name.starts_with("mcp__") {
        return invoke_downstream_mcp_tool(
            state,
            session_id,
            name,
            invoke_args,
            timeout_ms,
            run_in_background,
            sync_cap_override_ms,
        )
        .await;
    }
    bail!(
        "unsupported invoke_tool '{name}'. Use 'mcp__<server>__<tool>' or 'builtin__<name>' returned by ToolSearch."
    );
}

/// Execute a downstream MCP tool under full layered deadlines (e.g. 180s call / 300s with
/// `notifications/progress` resets), while capping the HTTP/Gemini Web foreground wait to
/// `sync_wait_ms` (default 45s) so slow calls automatically hand off to `Monitor` (`mcp-<id>`)
/// before Gemini Web's hard 60s timeout.
async fn invoke_downstream_mcp_tool(
    state: Arc<AppState>,
    session_id: &str,
    full_name: &str,
    args: Value,
    timeout_ms: Option<u64>,
    run_in_background: bool,
    sync_cap_override_ms: Option<u64>,
) -> Result<String> {
    let (server_name, _) = parse_downstream_tool_name(full_name)?;
    let opts: CallToolOptions = state
        .downstream
        .effective_call_options(server_name, timeout_ms);
    let cfg_sync_ms = state.downstream.config().sync_wait_ms.clamp(2_000, 48_000);
    let is_stdio = session_id.starts_with("stdio-");

    let mut sync_wait_ms = if run_in_background {
        0
    } else if is_stdio {
        opts.max_total_timeout.as_millis() as u64
    } else {
        cfg_sync_ms.min(opts.max_total_timeout.as_millis() as u64)
    };
    if let Some(cap) = sync_cap_override_ms {
        sync_wait_ms = sync_wait_ms.min(cap);
    }

    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (task_id, notify) = state.bg_tasks.register(
        "mcp",
        TaskKind::Mcp,
        full_name.to_string(),
        cancel_tx,
    );

    let bg_state = state.clone();
    let bg_task_id = task_id.clone();
    let bg_full_name = full_name.to_string();
    let bg_opts = opts.clone();
    let started = Instant::now();

    tokio::spawn(async move {
        let progress_state = bg_state.clone();
        let progress_tid = bg_task_id.clone();
        let on_progress = move |ev: crate::mcp::downstream::ProgressEvent| {
            let line = match (ev.total, ev.message.as_deref()) {
                (Some(t), Some(m)) => format!("[progress {:.0}/{:.0}] {m}", ev.progress, t),
                (Some(t), None) => format!("[progress {:.0}/{:.0}]", ev.progress, t),
                (None, Some(m)) => format!("[progress {:.0}] {m}", ev.progress),
                (None, None) => format!("[progress {:.0}]", ev.progress),
            };
            progress_state.bg_tasks.push_line(&progress_tid, line);
        };

        let call_fut = bg_state.downstream.call_tool_with_options(
            &bg_full_name,
            args,
            bg_opts,
            Some(&on_progress),
        );
        tokio::pin!(call_fut);

        tokio::select! {
            _ = &mut cancel_rx => {
                bg_state.bg_tasks.finish(
                    &bg_task_id,
                    TaskStatus::Stopped,
                    None,
                    Some("Cancelled by Monitor(action=\"stop\").".into()),
                );
            }
            res = &mut call_fut => {
                match res {
                    Ok(val) => {
                        let rendered = format_mcp_tool_result(&val);
                        let compacted = bg_state.spillovers.compact_or_spill(
                            "ToolSearch",
                            &bg_full_name,
                            &rendered,
                            18_000,
                        );
                        bg_state.bg_tasks.finish(
                            &bg_task_id,
                            TaskStatus::Completed,
                            Some(0),
                            Some(compacted),
                        );
                    }
                    Err(e) => {
                        bg_state.bg_tasks.finish(
                            &bg_task_id,
                            TaskStatus::Failed,
                            Some(1),
                            Some(format!("{e:#}")),
                        );
                    }
                }
            }
        }
    });

    if sync_wait_ms > 0 {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(sync_wait_ms);
        loop {
            if let Some((summary, final_res)) = state.bg_tasks.get_summary(&task_id) {
                match summary.status {
                    TaskStatus::Completed => {
                        return Ok(final_res.unwrap_or_default());
                    }
                    TaskStatus::Failed => {
                        bail!(
                            "{}",
                            final_res.unwrap_or_else(|| "downstream MCP tool failed".into())
                        );
                    }
                    TaskStatus::Stopped => {
                        bail!("downstream MCP tool '{full_name}' was stopped");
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

    // Still running past sync_wait_ms (or explicit run_in_background=true): return a clean Monitor handle!
    let (summary, progress_lines, _) = state
        .bg_tasks
        .poll_delta_with_options(&task_id, 0, 12, false)
        .await?;
    if summary.status == TaskStatus::Completed {
        if let Some((_, Some(res))) = state.bg_tasks.get_summary(&task_id) {
            return Ok(res);
        }
    } else if summary.status == TaskStatus::Failed {
        if let Some((_, Some(err))) = state.bg_tasks.get_summary(&task_id) {
            bail!("{err}");
        }
    }

    let progress_note = if progress_lines.is_empty() {
        String::new()
    } else {
        format!("\n- recent progress:\n  {}", progress_lines.join("\n  "))
    };
    let reason = if run_in_background {
        "started in background (run_in_background=true)"
    } else {
        "still running — auto-promoted to background before Gemini Web's 60s timeout"
    };

    Ok(format!(
        "Downstream MCP tool {reason}.\n- task_id: {task_id}\n- tool: {full_name}\n- elapsed: {}ms (inactivity deadline: {}ms, max with progress: {}ms){progress_note}\nCall `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=35000)` to wait for completion and retrieve the full result in one call, or `Monitor(action=\"stop\", task_id=\"{task_id}\")` to cancel.",
        started.elapsed().as_millis(),
        opts.call_timeout.as_millis(),
        opts.max_total_timeout.as_millis()
    ))
}

async fn invoke_deferred_builtin(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    args: Value,
) -> Result<String> {
    let base_cwd = state.session_cwd(session_id);
    let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
        Some(p) if !p.trim().is_empty() => {
            state.guard.read().resolve_path(p, &base_cwd, AccessMode::Read)?
        }
        _ => base_cwd,
    };
    match name {
        "builtin__git_status" => {
            let status = run_git(&cwd, &["status", "--short", "--branch"]).await?;
            let log = run_git(&cwd, &["log", "-n", "5", "--oneline"])
                .await
                .unwrap_or_default();
            Ok(format!(
                "### git status\n{status}\n\n### recent commits\n{log}"
            ))
        }
        "builtin__git_diff" => {
            let staged = args
                .get("staged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let stat_only = args
                .get("stat_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let path_filter = args.get("path").and_then(|v| v.as_str());
            let mut git_args = vec!["diff"];
            if staged {
                git_args.push("--cached");
            }
            if stat_only {
                git_args.push("--stat");
            }
            if let Some(p) = path_filter {
                git_args.push("--");
                git_args.push(p);
            }
            let diff = run_git(&cwd, &git_args).await?;
            if diff.trim().is_empty() {
                return Ok("(no diff)".into());
            }
            Ok(state
                .spillovers
                .compact_or_spill("ToolSearch:git_diff", "git diff", &diff, 16_000))
        }
        "builtin__file_undo" => {
            let snap = state
                .pop_undo(session_id)
                .context("no Edit/Write undo snapshots recorded in this session")?;
            match snap.previous_content {
                Some(bytes) => {
                    std::fs::write(&snap.path, bytes)?;
                    Ok(format!(
                        "Restored '{}' to its previous state (saved at {}).",
                        snap.path.display(),
                        snap.saved_at
                    ))
                }
                None => {
                    if snap.path.exists() {
                        std::fs::remove_file(&snap.path)?;
                    }
                    Ok(format!(
                        "Removed newly created file '{}' (undo of Write).",
                        snap.path.display()
                    ))
                }
            }
        }
        "builtin__web_fetch" => {
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .context("builtin__web_fetch requires 'url'")?;
            if !url.starts_with("https://") && !url.starts_with("http://") {
                bail!("url must start with http:// or https://");
            }
            let max_chars = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(14_000) as usize;
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .user_agent("laca-mcp/0.1")
                .build()?;
            let resp = client.get(url).send().await?;
            let status = resp.status();
            let text = resp.text().await?;
            let body = format!("[HTTP {status} {url}]\n{text}");
            Ok(state.spillovers.compact_or_spill(
                "ToolSearch:web_fetch",
                url,
                &body,
                max_chars.min(20_000),
            ))
        }
        other => bail!("unknown deferred built-in '{other}'"),
    }
}

async fn run_git(cwd: &std::path::Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .await
        .context("failed spawning git")?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    Ok(text)
}

fn format_mcp_tool_result(val: &Value) -> String {
    if let Some(arr) = val.get("content").and_then(|v| v.as_array()) {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(txt) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(txt.to_string());
            } else {
                parts.push(item.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    serde_json::to_string_pretty(val).unwrap_or_else(|_| json!(val).to_string())
}
