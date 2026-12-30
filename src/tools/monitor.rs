use crate::security::AccessMode;
use crate::state::{AppState, TaskKind};
use crate::tools::bash::{detect_default_shell_info, spawn_shell_task};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct MonitorArgs {
    action: Option<String>,
    command: Option<String>,
    cwd: Option<String>,
    description: Option<String>,
    shell: Option<String>,
    task_id: Option<String>,
    wait_ms: Option<u64>,
    max_lines: Option<usize>,
    /// Wait until the task completes or `wait_ms` expires before draining output (default true).
    /// Prevents 0ms partial-line polling storms that burn Gemini Web's per-turn tool-call budget.
    wait_for_exit: Option<bool>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: MonitorArgs =
        serde_json::from_value(raw_args).context("invalid Monitor arguments")?;

    let action = args.action.as_deref().unwrap_or_else(|| {
        if args.command.is_some() {
            "start"
        } else if args.task_id.is_some() {
            "poll"
        } else {
            "list"
        }
    });

    match action {
        "start" => {
            let cmd = args
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("Monitor action='start' requires 'command'")?;
            {
                let agent_cfg = state.config.read().agent.clone();
                let guard = state.guard.read();
                guard.check_shell_command(cmd)?;
                if !agent_cfg.allow_cli_backends {
                    guard.check_agent_cli_command(cmd, &agent_cfg.blocked_cli_binaries)?;
                }
            }
            let base_cwd = state.session_cwd(session_id);
            let cwd = match args.cwd.as_deref() {
                Some(p) if !p.trim().is_empty() => {
                    let resolved = state.guard.read().resolve_path(p, &base_cwd, AccessMode::Read)?;
                    if !resolved.is_dir() {
                        bail!("Monitor cwd '{}' is not a directory", resolved.display());
                    }
                    resolved
                }
                _ => base_cwd,
            };
            let default_sh = state.config.read().shell.default_shell.clone();
            let flavor = detect_default_shell_info(args.shell.as_deref().unwrap_or(&default_sh));
            let desc = args
                .description
                .unwrap_or_else(|| cmd.chars().take(60).collect());

            let (task_id, _) = spawn_shell_task(
                state.clone(),
                TaskKind::Monitor,
                desc.clone(),
                cmd.to_string(),
                cwd,
                flavor.clone(),
            )?;

            Ok(format!(
                "Monitor started.\n- task_id: {task_id}\n- description: {desc}\n- shell: {}\nCall `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=35000)` to wait for completion and collect compacted output in a single call, or `Monitor(action=\"stop\", task_id=\"{task_id}\")` to stop.",
                flavor.label
            ))
        }
        "poll" => {
            let task_id = args
                .task_id
                .as_deref()
                .context("Monitor action='poll' requires 'task_id'")?;
            let wait_ms = args.wait_ms.unwrap_or(30_000).min(45_000);
            let max_lines = args.max_lines.unwrap_or(500).clamp(1, 2_000);
            let wait_for_exit = args.wait_for_exit.unwrap_or(wait_ms > 0);
            let (summary, lines, final_result) = state
                .bg_tasks
                .poll_delta_with_options(task_id, wait_ms, max_lines, wait_for_exit)
                .await?;

            let mut out = format!(
                "[Monitor task_id={} kind={:?} status={:?} exit_code={:?} total_lines={}]\n",
                summary.task_id,
                summary.kind,
                summary.status,
                summary.exit_code,
                summary.total_lines
            );
            if !lines.is_empty() {
                let joined = lines.join("\n");
                let compact = state.spillovers.compact_or_spill(
                    "Monitor",
                    &summary.description,
                    &joined,
                    16_000,
                );
                out.push_str(&format!(
                    "\n--- Output ({} lines drained) ---\n{compact}\n",
                    lines.len()
                ));
            } else {
                out.push_str("\n(no new output lines since last poll)\n");
            }
            if let Some(res) = final_result {
                out.push_str(&format!("\n--- Final Result ---\n{res}\n"));
            } else if summary.status == crate::state::TaskStatus::Running {
                let (limit, handoff_at, host, port) = {
                    let cfg = state.config.read();
                    (
                        cfg.server.estimated_web_call_limit,
                        cfg.server.budget_handoff_at,
                        cfg.server.host.clone(),
                        cfg.server.port,
                    )
                };
                let used = state.current_web_tool_call_count(session_id);
                if limit > 0 && handoff_at > 0 && used >= handoff_at {
                    out.push_str(&format!(
                        "\n[laca budget handoff: {used}/~{limit} web calls used in this prompt — task `{}` is still running autonomously on the local machine. STOP polling now and reply to the user with task_id=\"{}\" and local dashboard http://{host}:{port}/. The task will continue running locally to completion, and the user can ask to check status anytime.]\n",
                        summary.task_id, summary.task_id
                    ));
                }
            }
            Ok(out)
        }
        "stop" => {
            let task_id = args
                .task_id
                .as_deref()
                .context("Monitor action='stop' requires 'task_id'")?;
            state.bg_tasks.stop(task_id)
        }
        "list" => {
            let list = state.bg_tasks.list();
            if list.is_empty() {
                return Ok("No background shell, monitor, or agent tasks recorded in this session.".into());
            }
            let mut out = format!("Active & recent tasks ({}):\n", list.len());
            for t in list.iter().take(30) {
                out.push_str(&format!(
                    "- {} [{:?}] status={:?} exit={:?} lines={} — {}\n",
                    t.task_id, t.kind, t.status, t.exit_code, t.total_lines, t.description
                ));
            }
            Ok(out)
        }
        other => bail!("unknown Monitor action '{other}' (expected start|poll|stop|list)"),
    }
}
