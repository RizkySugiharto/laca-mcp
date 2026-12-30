use crate::security::AccessMode;
use crate::state::{AppState, TaskKind, TaskStatus};
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

const MAX_FOREGROUND_TIMEOUT_MS: u64 = 48_000;
const MAX_BATCH_COMMANDS: usize = 12;

#[derive(Debug, Clone)]
pub struct ShellFlavor {
    pub program: String,
    pub label: String,
    pub syntax_hint: String,
    pub kind: ResolvedShell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedShell {
    PwshCore,
    WindowsPowerShell,
    Bash,
    Cmd,
}

/// Detect the active shell flavor based on OS and optional override ("auto"|"powershell"|"bash"|"cmd").
pub fn detect_default_shell_info(override_mode: &str) -> ShellFlavor {
    let mode = override_mode.trim().to_lowercase();

    if mode == "cmd" && cfg!(windows) {
        return ShellFlavor {
            program: "cmd.exe".into(),
            label: "cmd.exe".into(),
            syntax_hint: "Windows cmd.exe syntax".into(),
            kind: ResolvedShell::Cmd,
        };
    }

    if mode == "bash" {
        if let Some(bash) = find_bash_binary() {
            return ShellFlavor {
                program: bash,
                label: "bash".into(),
                syntax_hint: "POSIX bash syntax (&&, pipes, UTF-8)".into(),
                kind: ResolvedShell::Bash,
            };
        }
    }

    if mode == "powershell" || (cfg!(windows) && (mode.is_empty() || mode == "auto")) {
        if let Some(pwsh) = find_on_path(&["pwsh.exe", "pwsh"]) {
            return ShellFlavor {
                program: pwsh,
                label: "PowerShell 7 (pwsh)".into(),
                syntax_hint: "PowerShell 7 syntax (supports &&, ||, UTF-8)".into(),
                kind: ResolvedShell::PwshCore,
            };
        }
        if cfg!(windows) {
            return ShellFlavor {
                program: "powershell.exe".into(),
                label: "Windows PowerShell 5.1".into(),
                syntax_hint: "Windows PowerShell 5.1 (use `;` instead of `&&`/`||`, check `$LASTEXITCODE`)".into(),
                kind: ResolvedShell::WindowsPowerShell,
            };
        }
    }

    // POSIX default (macOS / Linux)
    if let Some(bash) = find_bash_binary() {
        return ShellFlavor {
            program: bash,
            label: "bash/zsh".into(),
            syntax_hint: "POSIX shell syntax (&&, pipes, UTF-8)".into(),
            kind: ResolvedShell::Bash,
        };
    }

    ShellFlavor {
        program: "/bin/sh".into(),
        label: "/bin/sh".into(),
        syntax_hint: "POSIX sh syntax".into(),
        kind: ResolvedShell::Bash,
    }
}

fn find_bash_binary() -> Option<String> {
    if cfg!(windows) {
        for candidate in [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files (x86)\Git\bin\bash.exe",
        ] {
            if Path::new(candidate).exists() {
                return Some(candidate.to_string());
            }
        }
        find_on_path(&["bash.exe"])
    } else {
        if let Ok(sh) = std::env::var("SHELL")
            && (sh.ends_with("/bash") || sh.ends_with("/zsh"))
            && Path::new(&sh).exists()
        {
            return Some(sh);
        }
        find_on_path(&["bash", "zsh", "sh"])
    }
}

fn find_on_path(names: &[&str]) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let full = dir.join(name);
            if full.is_file() {
                return Some(full.to_string_lossy().into_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone, Deserialize)]
struct BatchCommandItem {
    command: String,
    cwd: Option<String>,
    name: Option<String>,
    #[serde(default)]
    continue_on_error: bool,
}

#[derive(Debug, Deserialize)]
struct BashArgs {
    command: Option<String>,
    #[serde(default)]
    commands: Vec<BatchCommandItem>,
    #[serde(default)]
    parallel: bool,
    cwd: Option<String>,
    shell: Option<String>,
    timeout_ms: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
    description: Option<String>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: BashArgs = serde_json::from_value(raw_args).context("invalid Bash arguments")?;

    if !args.commands.is_empty() {
        return execute_batch_commands(state, session_id, args).await;
    }

    let cmd_str = args
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Bash requires either 'command' or a non-empty 'commands' array")?;

    run_single_command(
        state,
        session_id,
        cmd_str,
        args.cwd.as_deref(),
        args.shell.as_deref(),
        args.timeout_ms,
        args.run_in_background,
        args.description.as_deref(),
    )
    .await
    .map(|(text, _)| text)
}

async fn execute_batch_commands(
    state: Arc<AppState>,
    session_id: &str,
    args: BashArgs,
) -> Result<String> {
    let items: Vec<BatchCommandItem> = args
        .commands
        .into_iter()
        .take(MAX_BATCH_COMMANDS)
        .collect();
    let total = items.len();
    let shell_cfg = state.config.read().shell.clone();
    let total_budget_ms = args
        .timeout_ms
        .unwrap_or(shell_cfg.foreground_timeout_ms)
        .clamp(2_000, MAX_FOREGROUND_TIMEOUT_MS);

    // Apply top-level cwd once if specified
    if let Some(ref p) = args.cwd
        && !p.trim().is_empty()
    {
        let current_cwd = state.session_cwd(session_id);
        let resolved = state.guard.read().resolve_path(p, &current_cwd, AccessMode::Read)?;
        if !resolved.is_dir() {
            bail!("cwd '{}' is not a directory", resolved.display());
        }
        state.set_session_cwd(session_id, resolved);
    }

    if args.parallel {
        let futs = items.into_iter().enumerate().map(|(idx, item)| {
            let st = state.clone();
            let sid = session_id.to_string();
            let sh = args.shell.clone();
            async move {
                let label = item
                    .name
                    .clone()
                    .unwrap_or_else(|| item.command.chars().take(48).collect());
                match run_single_command(
                    st,
                    &sid,
                    item.command.trim(),
                    item.cwd.as_deref(),
                    sh.as_deref(),
                    Some(total_budget_ms),
                    false,
                    Some(&label),
                )
                .await
                {
                    Ok((out, _)) => format!("### [{}/{}] {label}\n{out}", idx + 1, total),
                    Err(err) => format!("### [{}/{}] {label} (ERROR)\n{err:#}", idx + 1, total),
                }
            }
        });
        let sections = join_all(futs).await;
        let combined = format!(
            "=== Batch Bash ({total} parallel command(s)) ===\n\n{}",
            sections.join("\n\n")
        );
        return Ok(state.spillovers.compact_or_spill(
            "Bash:batch",
            "batch parallel commands",
            &combined,
            shell_cfg.max_inline_chars,
        ));
    }

    // Sequential mode with shared wall-clock budget
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(total_budget_ms);
    let mut sections = Vec::with_capacity(total);
    for (idx, item) in items.into_iter().enumerate() {
        let rem_ms = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis() as u64;
        if rem_ms < 1_000 {
            sections.push(format!(
                "### [{}/{}] {} (SKIPPED — batch timeout budget reached)",
                idx + 1,
                total,
                item.name
                    .as_deref()
                    .unwrap_or(&item.command[..item.command.len().min(48)])
            ));
            break;
        }
        let label = item
            .name
            .clone()
            .unwrap_or_else(|| item.command.chars().take(48).collect());
        match run_single_command(
            state.clone(),
            session_id,
            item.command.trim(),
            item.cwd.as_deref(),
            args.shell.as_deref(),
            Some(rem_ms.min(MAX_FOREGROUND_TIMEOUT_MS)),
            false,
            Some(&label),
        )
        .await
        {
            Ok((out, exit_code)) => {
                sections.push(format!("### [{}/{}] {label}\n{out}", idx + 1, total));
                if exit_code.is_some_and(|c| c != 0) && !item.continue_on_error {
                    sections.push(format!(
                        "[Stopped batch after command #{} exited with code {:?}; set continue_on_error=true to proceed on failure]",
                        idx + 1,
                        exit_code
                    ));
                    break;
                }
            }
            Err(err) => {
                sections.push(format!("### [{}/{}] {label} (ERROR)\n{err:#}", idx + 1, total));
                if !item.continue_on_error {
                    break;
                }
            }
        }
    }

    let combined = format!(
        "=== Batch Bash ({total} sequential command(s)) ===\n\n{}",
        sections.join("\n\n")
    );
    Ok(state.spillovers.compact_or_spill(
        "Bash:batch",
        "batch sequential commands",
        &combined,
        shell_cfg.max_inline_chars,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn run_single_command(
    state: Arc<AppState>,
    session_id: &str,
    cmd_str: &str,
    cwd_override: Option<&str>,
    shell_override: Option<&str>,
    timeout_ms: Option<u64>,
    run_in_background: bool,
    description: Option<&str>,
) -> Result<(String, Option<i32>)> {
    if cmd_str.is_empty() {
        bail!("command must not be empty");
    }

    // Security check
    {
        let agent_cfg = state.config.read().agent.clone();
        let guard = state.guard.read();
        guard.check_shell_command(cmd_str)?;
        if !agent_cfg.allow_cli_backends {
            guard.check_agent_cli_command(cmd_str, &agent_cfg.blocked_cli_binaries)?;
        }
    }

    // Blocking sleep guard (matching OpenClaude BashTool)
    if !run_in_background && is_blocking_sleep(cmd_str) {
        bail!(
            "blocking sleep command rejected in foreground. Use `run_in_background: true` or `Monitor` instead."
        );
    }

    let current_cwd = state.session_cwd(session_id);
    let exec_cwd = match cwd_override {
        Some(p) if !p.trim().is_empty() => {
            let resolved = state.guard.read().resolve_path(p, &current_cwd, AccessMode::Read)?;
            if !resolved.is_dir() {
                bail!("cwd '{}' is not a directory", resolved.display());
            }
            state.set_session_cwd(session_id, resolved.clone());
            resolved
        }
        _ => {
            state
                .guard
                .read()
                .resolve_path(&current_cwd.to_string_lossy(), &current_cwd, AccessMode::Read)?
        }
    };

    let shell_cfg = state.config.read().shell.clone();
    let flavor = detect_default_shell_info(shell_override.unwrap_or(&shell_cfg.default_shell));
    let desc = description
        .map(|s| s.to_string())
        .unwrap_or_else(|| cmd_str.chars().take(60).collect());

    // For foreground commands on PowerShell or POSIX shells, capture resulting CWD cleanly
    // so `cd <dir>` persists across tool calls (matching OpenClaude's persistent shell CWD).
    let (effective_cmd, cwd_capture_file) = if !run_in_background {
        prepare_cwd_capture(&state.data_dir, &flavor, cmd_str)
    } else {
        (cmd_str.to_string(), None)
    };

    let (task_id, notify) = spawn_shell_task(
        state.clone(),
        TaskKind::Shell,
        desc.clone(),
        effective_cmd,
        exec_cwd.clone(),
        flavor.clone(),
    )?;

    if run_in_background {
        return Ok((
            format!(
                "Command started in background.\n- task_id: {task_id}\n- shell: {}\n- cwd: {}\nUse `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=35000)` to wait for completion and collect output in one call, or `Monitor(action=\"stop\", task_id=\"{task_id}\")` to terminate.",
                flavor.label,
                exec_cwd.display()
            ),
            None,
        ));
    }

    // Wait up to foreground budget (<= 48s so Gemini Web never hits its 60s tool timeout!)
    let wait_ms = timeout_ms
        .unwrap_or(shell_cfg.foreground_timeout_ms)
        .clamp(1_000, MAX_FOREGROUND_TIMEOUT_MS);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);

    loop {
        if let Some((summary, _)) = state.bg_tasks.get_summary(&task_id)
            && summary.status != TaskStatus::Running
        {
            break;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            // Auto-background cleanly before Gemini Web times out!
            if let Some(ref f) = cwd_capture_file {
                let _ = std::fs::remove_file(f);
            }
            let (_, partial_lines, _) = state.bg_tasks.poll_delta(&task_id, 0, 120).await?;
            let partial = state.spillovers.compact_or_spill(
                "Bash",
                &desc,
                &partial_lines.join("\n"),
                shell_cfg.max_inline_chars.min(6_000),
            );
            return Ok((
                format!(
                    "Command still running after {wait_ms}ms — auto-moved to background (to stay within client timeout).\n- task_id: {task_id}\n- Use `Monitor(action=\"poll\", task_id=\"{task_id}\", wait_ms=40000)` (waits for exit in 1 call) to collect final output.\n\n--- Output so far ---\n{partial}"
                ),
                None,
            ));
        }
        let rem = deadline.saturating_duration_since(now);
        let _ = tokio::time::timeout(rem, notify.notified()).await;
    }

    // Persist updated CWD if the command changed directories via `cd` / `Set-Location`.
    let mut updated_cwd_note = String::new();
    if let Some(ref capture_path) = cwd_capture_file {
        if let Ok(raw) = std::fs::read_to_string(capture_path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let cand = PathBuf::from(trimmed);
                if cand.is_dir() {
                    let canon = dunce::canonicalize(&cand).unwrap_or(cand);
                    if canon != exec_cwd {
                        if state.guard.read().is_path_allowed(&canon) {
                            state.set_session_cwd(session_id, canon.clone());
                            updated_cwd_note = format!(" cwd={}", canon.display());
                        } else {
                            updated_cwd_note =
                                " [cd outside granted scopes ignored]".to_string();
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(capture_path);
    }

    let (summary, lines, _) = state.bg_tasks.poll_delta(&task_id, 0, 20_000).await?;
    let raw_output = lines.join("\n");
    let compressed = state.spillovers.compact_or_spill(
        "Bash",
        &desc,
        &raw_output,
        shell_cfg.max_inline_chars,
    );
    let exit_str = summary
        .exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".into());

    let text = if compressed.trim().is_empty() {
        format!(
            "[shell={} exit_code={exit_str}{updated_cwd_note}] (completed with no output)",
            flavor.label
        )
    } else {
        format!(
            "[shell={} exit_code={exit_str}{updated_cwd_note}]\n{compressed}",
            flavor.label
        )
    };
    Ok((text, summary.exit_code))
}

pub fn spawn_shell_task(
    state: Arc<AppState>,
    kind: TaskKind,
    description: String,
    command_text: String,
    cwd: PathBuf,
    flavor: ShellFlavor,
) -> Result<(String, Arc<tokio::sync::Notify>)> {
    let mut cmd = build_command(&flavor, &command_text, &cwd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "failed spawning shell '{}' in '{}'",
            flavor.program,
            cwd.display()
        )
    })?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let prefix = match kind {
        TaskKind::Monitor => "mon",
        TaskKind::Shell => "sh",
        TaskKind::Agent => "ag",
        TaskKind::Mcp => "mcp",
        TaskKind::Script => "script",
    };
    let (task_id, notify) = state
        .bg_tasks
        .register(prefix, kind, description, cancel_tx);

    let bg = state.bg_tasks.clone();
    let tid = task_id.clone();

    tokio::spawn(async move {
        let out_handle = stdout.map(|s| {
            let bg_c = bg.clone();
            let tid_c = tid.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(s).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    bg_c.push_line(&tid_c, line);
                }
            })
        });

        let err_handle = stderr.map(|s| {
            let bg_c = bg.clone();
            let tid_c = tid.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(s).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    bg_c.push_line(&tid_c, format!("[stderr] {line}"));
                }
            })
        });

        let max_runtime = std::time::Duration::from_secs(30 * 60);
        let outcome = tokio::select! {
            res = child.wait() => {
                match res {
                    Ok(status) => {
                        let code = status.code();
                        let st = if status.success() { TaskStatus::Completed } else { TaskStatus::Failed };
                        (st, code)
                    }
                    Err(e) => {
                        bg.push_line(&tid, format!("[error] wait failed: {e}"));
                        (TaskStatus::Failed, None)
                    }
                }
            }
            _ = &mut cancel_rx => {
                let _ = child.kill().await;
                bg.push_line(&tid, "[stopped by user/Monitor]".into());
                (TaskStatus::Stopped, None)
            }
            _ = tokio::time::sleep(max_runtime) => {
                let _ = child.kill().await;
                bg.push_line(&tid, "[killed: exceeded 30-minute safety timeout]".into());
                (TaskStatus::Failed, None)
            }
        };

        if let Some(h) = out_handle {
            let _ = h.await;
        }
        if let Some(h) = err_handle {
            let _ = h.await;
        }

        bg.finish(&tid, outcome.0, outcome.1, None);
    });

    Ok((task_id, notify))
}

fn build_command(flavor: &ShellFlavor, script: &str, cwd: &Path) -> Command {
    let mut cmd = Command::new(&flavor.program);
    cmd.current_dir(cwd).env("GIT_EDITOR", "true").env("PAGER", "cat");
    match flavor.kind {
        ResolvedShell::PwshCore | ResolvedShell::WindowsPowerShell => {
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ]);
        }
        ResolvedShell::Bash => {
            cmd.args(["-c", script]);
        }
        ResolvedShell::Cmd => {
            cmd.args(["/C", script]);
        }
    }
    cmd
}

fn prepare_cwd_capture(
    data_dir: &Path,
    flavor: &ShellFlavor,
    user_script: &str,
) -> (String, Option<PathBuf>) {
    let tmp_dir = data_dir.join("tmp");
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return (user_script.to_string(), None);
    }
    let capture_file = tmp_dir.join(format!("cwd-{}.txt", uuid::Uuid::new_v4().simple()));
    match flavor.kind {
        ResolvedShell::PwshCore | ResolvedShell::WindowsPowerShell => {
            let escaped = capture_file.to_string_lossy().replace('\'', "''");
            let wrapped = format!(
                "$__laca_ec = 0\n\
                 try {{\n\
                 {user_script}\n\
                 if ($LASTEXITCODE) {{ $__laca_ec = $LASTEXITCODE }} elseif (-not $?) {{ $__laca_ec = 1 }}\n\
                 }} finally {{\n\
                 [System.IO.File]::WriteAllText('{escaped}', (Get-Location).Path)\n\
                 }}\n\
                 exit $__laca_ec"
            );
            (wrapped, Some(capture_file))
        }
        ResolvedShell::Bash => {
            let escaped = capture_file
                .to_string_lossy()
                .replace('\\', "/")
                .replace('"', "\\\"");
            let wrapped = format!("trap 'pwd > \"{escaped}\"' EXIT\n{user_script}");
            (wrapped, Some(capture_file))
        }
        ResolvedShell::Cmd => (user_script.to_string(), None),
    }
}

fn is_blocking_sleep(cmd: &str) -> bool {
    let low = cmd.trim().to_lowercase();
    for prefix in ["sleep ", "start-sleep ", "timeout /t "] {
        if let Some(rest) = low.strip_prefix(prefix) {
            let num: u64 = rest
                .split_whitespace()
                .find_map(|tok| tok.trim_start_matches('-').parse::<u64>().ok())
                .unwrap_or(0);
            if num >= 2 {
                return true;
            }
        }
    }
    false
}
