use crate::config::{AppConfig, normalize_tailscale_install_mode};
use crate::state::AppState;
use crate::tunnel::{redact_public_secrets, update_tunnel_status};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

const INSTALL_CMD_TIMEOUT: Duration = Duration::from_secs(180);
const STATUS_CMD_TIMEOUT: Duration = Duration::from_secs(4);
const TAILSCALE_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const LOGIN_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
const FUNNEL_WAIT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
struct TailscaleBins {
    tailscale: PathBuf,
    tailscaled: Option<PathBuf>,
    using_system_daemon: bool,
    socket_arg: Option<String>,
}

/// Reports bootstrap progress to `AppState` (when running the HTTP server/tunnel supervisor)
/// and/or to the interactive CLI terminal (during `laca setup`).
struct InstallReporter<'a> {
    state: Option<&'a AppState>,
    logs: Option<Arc<crate::state::LogBuffer>>,
    interactive: bool,
}

impl<'a> InstallReporter<'a> {
    fn from_state(state: &'a AppState) -> Self {
        Self {
            state: Some(state),
            logs: Some(state.logs.clone()),
            interactive: false,
        }
    }

    fn interactive_cli() -> Self {
        Self {
            state: None,
            logs: None,
            interactive: true,
        }
    }

    fn status(&self, status_name: &str, detail: &str) {
        if let Some(state) = self.state {
            let st = status_name.to_string();
            let det = detail.to_string();
            update_tunnel_status(state, |s| {
                s.state = st;
                s.detail = Some(det);
            });
        } else if self.interactive {
            println!("  [Tailscale] {}", redact_for_terminal(detail));
        }
    }

    fn log(&self, level: &str, msg: impl AsRef<str>) {
        let text = msg.as_ref().trim();
        if text.is_empty() {
            return;
        }
        if let Some(state) = self.state {
            state.log(level, "tunnel", text);
        }
        if self.interactive && matches!(level, "INFO" | "WARN" | "ERROR") {
            println!("  [Tailscale] {}", redact_for_terminal(text));
        }
    }
}

/// Interactive setup entry point: ensures Tailscale is installed (package-manager-first,
/// optional fallback to rootless userspace binaries depending on `tailscale_install_mode`)
/// before login or Funnel activation.
pub async fn prepare_tailscale_for_setup(data_dir: &Path, cfg: &AppConfig) -> Result<()> {
    let reporter = InstallReporter::interactive_cli();
    let mode = cfg.tunnel.normalized_tailscale_install_mode();
    let bins = ensure_tailscale_binaries(
        &reporter,
        data_dir,
        cfg.tunnel.reuse_system_tailscale,
        mode,
    )
    .await?;
    if bins.using_system_daemon {
        println!("  [Tailscale] System Tailscale is installed and ready.");
    } else {
        println!("  [Tailscale] Rootless userspace Tailscale binaries are ready.");
    }
    Ok(())
}

/// Full automated Tailscale Funnel lifecycle:
/// 1. Reuse active system Tailscale if installed & running; otherwise install via OS package manager
///    (`winget`/`choco`/`scoop`, `brew`, or official `install.sh`) per `tailscale_install_mode`
///    and fall back to rootless userspace binaries under `"auto"`.
/// 2. If not authenticated, run `tailscale up` (preserving system hostname when reusing system daemon),
///    scrape `AuthURL`, open browser, and poll until online.
/// 3. Run `tailscale funnel --bg <port>` (skipping `funnel --bg reset` on system Tailscale so other
///    Funnel services stay intact). If Funnel is not enabled on the tailnet, scrape the exact admin
///    enable URL, prompt/open browser, and poll until active.
/// 4. Read `Self.DNSName`, save `server.public_base_url`, and run a sleep/wake watchdog.
pub async fn start_tailscale_funnel(state: Arc<AppState>, open_browser: bool) -> Result<()> {
    let cfg = state.config.read().clone();
    let local_port = cfg.server.port;
    let mode = normalize_tailscale_install_mode(&cfg.tunnel.tailscale_install_mode);

    update_tunnel_status(&state, |s| {
        s.provider = "tailscale".into();
        s.state = "bootstrapping".into();
        s.detail = Some("Checking for Tailscale installation...".into());
    });

    let reporter = InstallReporter::from_state(&state);
    let bins = ensure_tailscale_binaries(
        &reporter,
        &state.data_dir,
        cfg.tunnel.reuse_system_tailscale,
        mode,
    )
    .await?;

    // Start app-scoped userspace daemon when not using system Tailscale service
    if !bins.using_system_daemon {
        ensure_userspace_daemon(&state, &bins).await?;
    }

    // Step 1: Ensure logged into Tailscale (streaming `tailscale up` + live status polling)
    ensure_tailscale_authenticated(
        &state,
        &bins,
        &cfg.tunnel.tailscale_hostname,
        open_browser,
    )
    .await?;

    // Step 2: Enable Tailscale Funnel on local port (streaming output so enable URL is detected immediately)
    enable_funnel_with_retry(&state, &bins, local_port, open_browser).await?;

    // Step 3: Read DNSName -> https://<dns> (retry briefly if freshly authenticated)
    let mut dns_name = None;
    for _ in 0..5 {
        if let Ok(fresh_status) = query_status_json(&bins).await
            && let Some(name) = extract_dns_name(&fresh_status)
        {
            dns_name = Some(name);
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let dns_name = dns_name.context(
        "Tailscale is online but Self.DNSName is empty; enable MagicDNS in Tailscale Admin",
    )?;

    let public_url = format!("https://{dns_name}");
    update_tunnel_status(&state, |s| {
        s.state = "running".into();
        s.public_url = Some(public_url.clone());
        s.auth_url = None;
        s.funnel_enable_url = None;
        s.detail = Some(format!("Tailscale Funnel active at {public_url}/mcp"));
    });

    // Save discovered public URL into config for instant OAuth origin resolution
    {
        let mut c = state.config.write();
        c.server.public_base_url = Some(public_url.clone());
        let _ = c.save(&state.data_dir);
    }

    // Step 4: Spawn background health + sleep/wake watchdog
    if cfg.tunnel.watchdog_enabled {
        let state_wd = state.clone();
        let bins_wd = bins.clone();
        let health_url = format!("{public_url}/health");
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default();
            let mut consecutive_failures = 0u32;
            loop {
                tokio::time::sleep(Duration::from_secs(45)).await;
                let ok = client
                    .get(&health_url)
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success());
                if ok {
                    consecutive_failures = 0;
                    continue;
                }
                consecutive_failures += 1;
                if consecutive_failures >= 2 {
                    state_wd.record_event(
                        "tunnel.watchdog",
                        "Tailscale Funnel health check failed; re-applying funnel",
                        None,
                        None,
                        true,
                    );
                    if !bins_wd.using_system_daemon {
                        let _ = ensure_userspace_daemon(&state_wd, &bins_wd).await;
                    }
                    let _ = run_tailscale_cmd(
                        &bins_wd,
                        &["funnel", "--bg", &local_port.to_string()],
                    )
                    .await;
                    consecutive_failures = 0;
                }
            }
        });
    }

    Ok(())
}

async fn ensure_tailscale_binaries(
    reporter: &InstallReporter<'_>,
    data_dir: &Path,
    reuse_system: bool,
    install_mode: &str,
) -> Result<TailscaleBins> {
    // 1. Reuse existing system Tailscale installation when allowed.
    // Never re-run package managers or silently download a separate userspace daemon
    // when system Tailscale is already installed (avoids redundant downloads and split-brain logins).
    if reuse_system && install_mode != "userspace" && let Some(sys_ts) = find_system_tailscale() {
        if is_system_daemon_ready(&sys_ts).await {
            reporter.log(
                "INFO",
                format!("Reusing system Tailscale installation ({})", sys_ts.display()),
            );
            return Ok(TailscaleBins {
                tailscale: sys_ts,
                tailscaled: None,
                using_system_daemon: true,
                socket_arg: None,
            });
        }
        reporter.status("bootstrapping", "Starting existing Tailscale service...");
        if try_start_system_daemon(reporter, &sys_ts).await {
            reporter.log(
                "INFO",
                format!("Started and reusing system Tailscale service ({})", sys_ts.display()),
            );
            return Ok(TailscaleBins {
                tailscale: sys_ts,
                tailscaled: None,
                using_system_daemon: true,
                socket_arg: None,
            });
        }
        bail!(
            "Found installed system Tailscale at {}, but its daemon is not responding. Open the Tailscale app (or start the Tailscale service) and retry, or set `tunnel.tailscale_install_mode = \"userspace\"` in config.toml.",
            sys_ts.display()
        );
    }

    // 2. Package-manager-first CLI installation (unless explicitly set to "userspace")
    if install_mode != "userspace" {
        reporter.status(
            "installing",
            "Installing Tailscale via system package manager...",
        );
        match install_tailscale_via_cli(reporter, data_dir).await {
            Ok(sys_ts) => {
                reporter.status("bootstrapping", "Starting Tailscale service...");
                if try_start_system_daemon(reporter, &sys_ts).await {
                    reporter.log("INFO", "System Tailscale installed and service is ready");
                    return Ok(TailscaleBins {
                        tailscale: sys_ts,
                        tailscaled: None,
                        using_system_daemon: true,
                        socket_arg: None,
                    });
                }
                if install_mode == "cli" {
                    bail!(
                        "Tailscale was installed via package manager, but its daemon did not respond. Start Tailscale once (or reboot) and retry, or set tunnel.tailscale_install_mode = \"auto\"."
                    );
                }
                reporter.log(
                    "WARN",
                    "Tailscale installed via CLI, but daemon did not respond; falling back to rootless userspace mode",
                );
            }
            Err(err) => {
                if install_mode == "cli" {
                    return Err(err).context(
                        "Tailscale CLI install failed with tailscale_install_mode = \"cli\". Switch to \"auto\" or use `--tunnel cloudflared`.",
                    );
                }
                reporter.log(
                    "WARN",
                    format!(
                        "Package-manager Tailscale install unavailable ({}); falling back to rootless userspace mode",
                        redact_for_terminal(&format!("{err:#}"))
                    ),
                );
            }
        }
    }

    // 3. App-scoped rootless userspace binaries in <data_dir>/bin/tailscale
    let bin_dir = data_dir.join("bin").join("tailscale");
    let ts_name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    let tsd_name = if cfg!(windows) {
        "tailscaled.exe"
    } else {
        "tailscaled"
    };
    let ts_path = bin_dir.join(ts_name);
    let tsd_path = bin_dir.join(tsd_name);

    if !ts_path.is_file() || !tsd_path.is_file() {
        reporter.status(
            "installing",
            "Downloading official Tailscale binaries (zero-admin userspace mode)...",
        );
        download_tailscale_binaries(reporter, &bin_dir).await?;
        reporter.log("INFO", "Tailscale userspace binaries ready");
    } else {
        reporter.log("INFO", "Using cached Tailscale userspace binaries");
    }

    let socket_arg = if cfg!(windows) {
        // On Windows, userspace tailscaled listens on an app-scoped localhost control port
        Some("127.0.0.1:41112".to_string())
    } else {
        Some(
            data_dir
                .join("tailscale")
                .join("tailscaled.sock")
                .to_string_lossy()
                .into_owned(),
        )
    };

    Ok(TailscaleBins {
        tailscale: ts_path,
        tailscaled: Some(tsd_path),
        using_system_daemon: false,
        socket_arg,
    })
}

async fn install_tailscale_via_cli(
    reporter: &InstallReporter<'_>,
    data_dir: &Path,
) -> Result<PathBuf> {
    if cfg!(windows) {
        return install_tailscale_windows_cli(reporter).await;
    }
    if cfg!(target_os = "macos") {
        return install_tailscale_macos_cli(reporter).await;
    }
    if cfg!(target_os = "linux") {
        return install_tailscale_linux_cli(reporter, data_dir).await;
    }
    bail!("unsupported OS for CLI Tailscale installation")
}

async fn install_tailscale_windows_cli(reporter: &InstallReporter<'_>) -> Result<PathBuf> {
    let candidates: &[(&str, &str, &[&str])] = &[
        (
            "winget",
            "winget",
            &[
                "install",
                "--id",
                "Tailscale.Tailscale",
                "--exact",
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--silent",
            ],
        ),
        ("choco", "choco", &["install", "tailscale", "-y"]),
        ("scoop", "scoop", &["install", "tailscale"]),
    ];

    let mut tried = Vec::new();
    let mut last_err = None;

    for (label, bin_name, args) in candidates {
        let Some(mgr_path) = find_cli_tool(bin_name) else {
            continue;
        };
        tried.push(*label);
        reporter.status(
            "installing",
            &format!("Installing Tailscale via {label}..."),
        );
        let mut cmd = Command::new(&mgr_path);
        cmd.args(*args);
        match run_installer_command(reporter, label, cmd, false).await {
            Ok(()) => {
                if let Some(ts) = find_system_tailscale() {
                    return Ok(ts);
                }
                last_err = Some(anyhow::anyhow!(
                    "{label} succeeded, but tailscale.exe was not found in standard paths or PATH"
                ));
            }
            Err(err) => {
                reporter.log(
                    "WARN",
                    format!("{label} install failed: {}", redact_for_terminal(&format!("{err:#}"))),
                );
                last_err = Some(err);
            }
        }
    }

    if tried.is_empty() {
        bail!("no supported Windows package manager found (winget, choco, scoop)");
    }
    Err(last_err.unwrap_or_else(|| {
        anyhow::anyhow!("failed installing Tailscale using {}", tried.join(", "))
    }))
}

async fn install_tailscale_macos_cli(reporter: &InstallReporter<'_>) -> Result<PathBuf> {
    let Some(brew) = find_cli_tool("brew") else {
        bail!("Homebrew (brew) not found on PATH");
    };

    reporter.status(
        "installing",
        "Installing Tailscale via Homebrew cask...",
    );
    let mut cask_cmd = Command::new(&brew);
    cask_cmd.args(["install", "--cask", "tailscale"]);
    if let Err(cask_err) = run_installer_command(reporter, "brew --cask", cask_cmd, false).await {
        reporter.log(
            "WARN",
            format!(
                "Homebrew cask failed ({}); trying brew install tailscale",
                redact_for_terminal(&format!("{cask_err:#}"))
            ),
        );
        reporter.status(
            "installing",
            "Installing Tailscale via Homebrew formula...",
        );
        let mut formula_cmd = Command::new(&brew);
        formula_cmd.args(["install", "tailscale"]);
        run_installer_command(reporter, "brew", formula_cmd, false).await?;
    }

    find_system_tailscale()
        .context("Homebrew completed, but Tailscale binary was not found in standard paths or PATH")
}

async fn install_tailscale_linux_cli(
    reporter: &InstallReporter<'_>,
    data_dir: &Path,
) -> Result<PathBuf> {
    let is_root = is_unix_root().await;
    let passwordless_sudo = !is_root && has_passwordless_sudo().await;

    if !is_root && !passwordless_sudo && !reporter.interactive {
        let msg = "Non-interactive Tailscale installation requires root or passwordless sudo. On Linux/Unix, run `sudo laca setup` or `sudo laca start` to install system Tailscale without a password prompt.";
        reporter.log("WARN", msg);
        bail!("{msg}");
    }

    reporter.status(
        "installing",
        "Downloading official Tailscale installer script...",
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let script = client
        .get("https://tailscale.com/install.sh")
        .send()
        .await
        .context("failed fetching Tailscale installer script")?
        .error_for_status()
        .context("Tailscale installer script returned error status")?
        .text()
        .await?;

    let tmp_dir = data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let script_path = tmp_dir.join(format!("tailscale-install-{}.sh", std::process::id()));
    std::fs::write(&script_path, script)?;

    reporter.status(
        "installing",
        "Installing Tailscale via official Linux installer...",
    );

    let (cmd, needs_tty_stdin) = if is_root {
        let mut c = Command::new("sh");
        c.arg(&script_path);
        (c, false)
    } else {
        let mut c = Command::new("sudo");
        if !reporter.interactive {
            c.arg("-n");
        }
        c.arg("sh").arg(&script_path);
        (c, reporter.interactive && !passwordless_sudo)
    };

    let run_res = run_installer_command(reporter, "tailscale-install.sh", cmd, needs_tty_stdin).await;
    let _ = std::fs::remove_file(&script_path);
    run_res?;

    find_system_tailscale()
        .context("Tailscale installer finished, but tailscale binary was not found on PATH")
}

async fn run_installer_command(
    reporter: &InstallReporter<'_>,
    label: &str,
    mut cmd: Command,
    needs_tty_stdin: bool,
) -> Result<()> {
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    if needs_tty_stdin {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed launching {label}"))?;
        let status = tokio::time::timeout(INSTALL_CMD_TIMEOUT, child.wait())
            .await
            .map_err(|_| {
                let _ = child.start_kill();
                anyhow::anyhow!("{label} timed out after {}s", INSTALL_CMD_TIMEOUT.as_secs())
            })??;
        if !status.success() {
            bail!("{label} exited with code {:?}", status.code());
        }
        return Ok(());
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed launching {label}"))?;

    let stdout_task = child.stdout.take().map(|stdout| {
        let mut reader = BufReader::new(stdout).lines();
        let logs = reporter.logs.clone();
        let interactive = reporter.interactive;
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(ref buf) = logs {
                    buf.push(infer_installer_log_level(trimmed), "tunnel", trimmed);
                }
                if interactive {
                    let safe = redact_for_terminal(trimmed);
                    if !safe.is_empty() {
                        println!("    {safe}");
                    }
                }
            }
        })
    });
    let stderr_task = child.stderr.take().map(|stderr| {
        let mut reader = BufReader::new(stderr).lines();
        let logs = reporter.logs.clone();
        let interactive = reporter.interactive;
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(ref buf) = logs {
                    buf.push(infer_installer_log_level(trimmed), "tunnel", trimmed);
                }
                if interactive {
                    let safe = redact_for_terminal(trimmed);
                    if !safe.is_empty() {
                        println!("    {safe}");
                    }
                }
            }
        })
    });

    let wait_res = tokio::time::timeout(INSTALL_CMD_TIMEOUT, child.wait()).await;
    let status = match wait_res {
        Ok(res) => res?,
        Err(_) => {
            let _ = child.kill().await;
            bail!("{label} timed out after {}s", INSTALL_CMD_TIMEOUT.as_secs());
        }
    };

    if let Some(t) = stdout_task {
        let _ = t.await;
    }
    if let Some(t) = stderr_task {
        let _ = t.await;
    }

    if !status.success() {
        bail!("{label} exited with code {:?}", status.code());
    }
    Ok(())
}

async fn is_system_daemon_ready(sys_ts: &Path) -> bool {
    let mut cmd = Command::new(sys_ts);
    cmd.args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let probe = tokio::time::timeout(STATUS_CMD_TIMEOUT, cmd.output()).await;
    matches!(
        probe,
        Ok(Ok(out))
            if out.status.success()
                || String::from_utf8_lossy(&out.stdout).contains("BackendState")
    )
}

async fn try_start_system_daemon(reporter: &InstallReporter<'_>, sys_ts: &Path) -> bool {
    if is_system_daemon_ready(sys_ts).await {
        return true;
    }

    let mut launched_any = false;
    if cfg!(windows) {
        // Launch the Tailscale desktop/tray app if present (works without admin UAC).
        if let Some(ipn) = sys_ts.parent().map(|p| p.join("tailscale-ipn.exe"))
            && ipn.is_file()
        {
            let mut gui = Command::new(&ipn);
            gui.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            gui.creation_flags(0x0800_0000);
            if gui.spawn().is_ok() {
                launched_any = true;
            }
        }
        let mut cmd = Command::new("sc");
        cmd.args(["start", "Tailscale"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        if let Ok(Ok(st)) = tokio::time::timeout(STATUS_CMD_TIMEOUT, cmd.status()).await
            && st.success()
        {
            launched_any = true;
        }
    } else if cfg!(target_os = "macos") {
        let ts_str = sys_ts.to_string_lossy();
        if ts_str.contains("Tailscale.app") {
            let ok = Command::new("open")
                .args(["-a", "Tailscale"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success());
            launched_any |= ok;
        } else if let Some(brew) = find_cli_tool("brew") {
            let ok = Command::new(brew)
                .args(["services", "start", "tailscale"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success());
            launched_any |= ok;
        }
    } else if cfg!(target_os = "linux") {
        let is_root = is_unix_root().await;
        let can_sudo = !is_root && (has_passwordless_sudo().await || reporter.interactive);
        if is_root {
            let ok = Command::new("systemctl")
                .args(["start", "tailscaled"])
                .status()
                .await
                .is_ok_and(|s| s.success());
            launched_any |= ok;
        } else if can_sudo {
            let mut cmd = Command::new("sudo");
            if !reporter.interactive {
                cmd.arg("-n");
            }
            let ok = cmd
                .args(["systemctl", "start", "tailscaled"])
                .status()
                .await
                .is_ok_and(|s| s.success());
            launched_any |= ok;
        }
    }

    // Poll fast (500ms increments up to 6s) when we started something, or 2s max if nothing launched.
    let max_polls = if launched_any { 12 } else { 4 };
    for _ in 0..max_polls {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if is_system_daemon_ready(sys_ts).await {
            return true;
        }
    }
    false
}

async fn is_unix_root() -> bool {
    if !cfg!(unix) {
        return false;
    }
    Command::new("id")
        .arg("-u")
        .output()
        .await
        .ok()
        .is_some_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "0"
        })
}

async fn has_passwordless_sudo() -> bool {
    if !cfg!(unix) {
        return false;
    }
    Command::new("sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

fn find_cli_tool(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
    } else {
        vec![name.to_string()]
    };
    for dir in std::env::split_paths(&path_var) {
        for cand in &candidates {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn system_tailscale_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        out.push(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"));
        out.push(PathBuf::from(
            r"C:\Program Files (x86)\Tailscale\tailscale.exe",
        ));
        if let Ok(choco) = std::env::var("CHOCOLATEYINSTALL") {
            out.push(PathBuf::from(choco).join("bin").join("tailscale.exe"));
        }
        out.push(PathBuf::from(
            r"C:\ProgramData\chocolatey\bin\tailscale.exe",
        ));
        if let Ok(scoop) = std::env::var("SCOOP") {
            let root = PathBuf::from(scoop);
            out.push(root.join("shims").join("tailscale.exe"));
            out.push(
                root.join("apps")
                    .join("tailscale")
                    .join("current")
                    .join("tailscale.exe"),
            );
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let root = PathBuf::from(profile).join("scoop");
            out.push(root.join("shims").join("tailscale.exe"));
            out.push(
                root.join("apps")
                    .join("tailscale")
                    .join("current")
                    .join("tailscale.exe"),
            );
        }
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ));
        out.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        out.push(PathBuf::from("/usr/local/bin/tailscale"));
    } else {
        out.push(PathBuf::from("/usr/bin/tailscale"));
        out.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    out
}

fn find_system_tailscale() -> Option<PathBuf> {
    for pb in system_tailscale_candidates() {
        if pb.is_file() {
            return Some(pb);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    let bin = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

async fn download_tailscale_binaries(reporter: &InstallReporter<'_>, bin_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(bin_dir)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let manifest: Value = client
        .get("https://pkgs.tailscale.com/stable/?mode=json")
        .send()
        .await
        .context("failed fetching Tailscale stable manifest")?
        .json()
        .await?;

    if cfg!(target_os = "linux") {
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "amd64",
        };
        let filename = manifest
            .pointer(&format!("/Tarballs/{arch}"))
            .and_then(|v| v.as_str())
            .context("missing Linux tarball in Tailscale manifest")?;
        let url = format!("https://pkgs.tailscale.com/stable/{filename}");
        reporter.log("INFO", "Downloading Linux Tailscale userspace tarball...");
        let bytes = client.get(&url).send().await?.bytes().await?;
        let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries()? {
            let mut e = entry?;
            let path = e.path()?.to_path_buf();
            if let Some(fname) = path.file_name().and_then(|n| n.to_str())
                && matches!(fname, "tailscale" | "tailscaled")
            {
                let dst = bin_dir.join(fname);
                e.unpack(&dst)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755));
                }
            }
        }
        return Ok(());
    }

    if cfg!(windows) {
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "amd64",
        };
        let msi_name = manifest
            .pointer(&format!("/MSIs/{arch}"))
            .and_then(|v| v.as_str())
            .context("missing Windows MSI in Tailscale manifest")?;
        let url = format!("https://pkgs.tailscale.com/stable/{msi_name}");
        let msi_path = bin_dir.join(msi_name);
        reporter.log("INFO", "Downloading Windows Tailscale MSI for rootless unpack...");
        let bytes = client.get(&url).send().await?.bytes().await?;
        std::fs::write(&msi_path, &bytes)?;

        // Administrative unpack (`msiexec /a`) extracts standalone tailscale.exe & tailscaled.exe
        // WITHOUT UAC elevation and WITHOUT installing a system VPN service/driver.
        let extract_dir = bin_dir.join("_msi_unpack");
        std::fs::create_dir_all(&extract_dir)?;
        let status = Command::new("msiexec")
            .args([
                "/a",
                &msi_path.to_string_lossy(),
                "/qn",
                &format!("TARGETDIR={}", extract_dir.display()),
            ])
            .status()
            .await
            .context("failed running msiexec /a to unpack Tailscale")?;
        let _ = std::fs::remove_file(&msi_path);
        if !status.success() {
            bail!(
                "msiexec /a unpack failed (exit {:?}). Install Tailscale via winget or switch tunnel provider to cloudflared.",
                status.code()
            );
        }

        // Locate extracted tailscale.exe and tailscaled.exe recursively
        for target_name in ["tailscale.exe", "tailscaled.exe"] {
            if let Some(found) = find_file_recursive(&extract_dir, target_name) {
                std::fs::copy(&found, bin_dir.join(target_name))?;
            }
        }
        let _ = std::fs::remove_dir_all(&extract_dir);
        if !bin_dir.join("tailscale.exe").is_file() || !bin_dir.join("tailscaled.exe").is_file() {
            bail!(
                "could not locate tailscale.exe/tailscaled.exe after MSI unpack. Install Tailscale via winget or use `--tunnel cloudflared`."
            );
        }
        return Ok(());
    }

    if cfg!(target_os = "macos") {
        // Fallback: copy brew-installed binaries if present after Homebrew formula install
        if let Some(sys) = find_system_tailscale()
            && let Some(tsd) = sys.parent().map(|p| p.join("tailscaled"))
            && tsd.is_file()
        {
            let _ = std::fs::copy(&sys, bin_dir.join("tailscale"));
            let _ = std::fs::copy(tsd, bin_dir.join("tailscaled"));
            return Ok(());
        }
        bail!(
            "automatic macOS Tailscale bootstrap requires Homebrew (`brew install --cask tailscale` or `brew install tailscale`) or Tailscale.app installed"
        );
    }

    bail!("unsupported OS for automated Tailscale download")
}

fn find_file_recursive(root: &Path, filename: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_file()
            && p.file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(filename))
        {
            return Some(p);
        }
        if p.is_dir()
            && let Some(hit) = find_file_recursive(&p, filename)
        {
            return Some(hit);
        }
    }
    None
}

async fn ensure_userspace_daemon(state: &AppState, bins: &TailscaleBins) -> Result<()> {
    if query_status_json(bins).await.is_ok() {
        return Ok(());
    }
    let tsd = bins
        .tailscaled
        .as_ref()
        .context("missing tailscaled binary")?;
    let state_dir = state.data_dir.join("tailscale");
    std::fs::create_dir_all(&state_dir)?;
    let state_file = state_dir.join("tailscaled.state");

    let mut cmd = Command::new(tsd);
    cmd.arg("--tun=userspace-networking")
        .arg(format!("--state={}", state_file.display()))
        .arg(format!("--statedir={}", state_dir.display()));
    if let Some(ref sock) = bins.socket_arg {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let _child = cmd
        .spawn()
        .with_context(|| format!("failed spawning userspace tailscaled ({})", tsd.display()))?;

    // Wait up to 15s for tailscaled control socket to respond
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if query_status_json(bins).await.is_ok() {
            return Ok(());
        }
    }
    bail!("userspace tailscaled started but did not respond within 15s")
}

async fn run_tailscale_cmd(bins: &TailscaleBins, args: &[&str]) -> Result<(bool, String, String)> {
    run_tailscale_cmd_timeout(bins, args, TAILSCALE_CMD_TIMEOUT).await
}

async fn run_tailscale_cmd_timeout(
    bins: &TailscaleBins,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String, String)> {
    let mut cmd = Command::new(&bins.tailscale);
    if !bins.using_system_daemon
        && let Some(ref sock) = bins.socket_arg
    {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("tailscale {} timed out after {}s", args.join(" "), timeout.as_secs()))??;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

async fn query_status_json(bins: &TailscaleBins) -> Result<Value> {
    let (_ok, stdout, stderr) =
        run_tailscale_cmd_timeout(bins, &["status", "--json"], STATUS_CMD_TIMEOUT).await?;
    serde_json::from_str::<Value>(&stdout)
        .with_context(|| format!("tailscale status --json failed: {stderr}"))
}

fn extract_dns_name(status: &Value) -> Option<String> {
    status
        .pointer("/Self/DNSName")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty())
}

fn is_tailscale_authenticated(status: &Value) -> bool {
    let state = status
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if state != "Running" {
        return false;
    }
    let online = status
        .pointer("/Self/Online")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    online || extract_dns_name(status).is_some()
}

fn build_login_args(hostname: &str, using_system_daemon: bool) -> Vec<String> {
    let mut args = vec!["up".to_string()];
    // Preserve the user's real machine hostname when reusing a system Tailscale daemon.
    if !using_system_daemon && !hostname.trim().is_empty() {
        args.push(format!("--hostname={}", hostname.trim()));
    }
    args
}

fn should_reset_funnel_before_enable(using_system_daemon: bool) -> bool {
    // Never wipe other Funnel configs on an existing system Tailscale installation.
    !using_system_daemon
}

fn spawn_streaming_tailscale(
    bins: &TailscaleBins,
    args: &[String],
) -> Result<(tokio::process::Child, mpsc::UnboundedReceiver<String>)> {
    let mut cmd = Command::new(&bins.tailscale);
    if !bins.using_system_daemon
        && let Some(ref sock) = bins.socket_arg
    {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed spawning tailscale {}", args.join(" ")))?;
    let (tx, rx) = mpsc::unbounded_channel();
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_out.send(line).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    Ok((child, rx))
}

async fn ensure_tailscale_authenticated(
    state: &AppState,
    bins: &TailscaleBins,
    hostname: &str,
    open_browser: bool,
) -> Result<()> {
    let status = query_status_json(bins).await.unwrap_or(Value::Null);
    if is_tailscale_authenticated(&status) {
        state.log("INFO", "tunnel", "Tailscale is already signed in and online");
        return Ok(());
    }

    let backend_state = status
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if backend_state == "Stopped" {
        update_tunnel_status(state, |s| {
            s.state = "connecting".into();
            s.detail = Some("Connecting existing Tailscale session...".into());
        });
    } else {
        update_tunnel_status(state, |s| {
            s.state = "needs_login".into();
            s.detail = Some("Starting Tailscale authentication...".into());
        });
    }

    let mut surfaced_url: Option<String> = None;
    let mut surface_auth_url = |url: String| {
        if surfaced_url.as_deref() == Some(url.as_str()) {
            return;
        }
        surfaced_url = Some(url.clone());
        update_tunnel_status(state, |s| {
            s.state = "needs_login".into();
            s.auth_url = Some(url.clone());
            s.detail = Some(format!("Sign in to Tailscale: {url}"));
        });
        println!("\n[Tailscale] Sign in required:\n  {url}\n  (Opened in browser and clickable in loopback dashboard.)\n");
        if open_browser {
            let _ = open::that(&url);
        }
    };

    if backend_state != "Running"
        && let Some(u) = status
            .get("AuthURL")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    {
        surface_auth_url(u.to_string());
    }

    let login_args = build_login_args(hostname, bins.using_system_daemon);
    let (mut child, mut line_rx) = spawn_streaming_tailscale(bins, &login_args)?;
    let mut child_done = false;
    let deadline = Instant::now() + LOGIN_WAIT_TIMEOUT;
    let mut poll = tokio::time::interval(Duration::from_millis(1500));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    while Instant::now() < deadline {
        tokio::select! {
            maybe_line = line_rx.recv(), if !child_done => {
                if let Some(line) = maybe_line {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        state.log("INFO", "tunnel", redact_for_terminal(trimmed));
                        if let Some(url) = extract_https_url(trimmed) {
                            surface_auth_url(url);
                        }
                    }
                } else {
                    child_done = true;
                }
            }
            wait_res = child.wait(), if !child_done => {
                child_done = true;
                if let Ok(exit) = wait_res {
                    state.log("INFO", "tunnel", format!("tailscale up exited ({exit})"));
                }
                if let Ok(st) = query_status_json(bins).await
                    && is_tailscale_authenticated(&st)
                {
                    update_tunnel_status(state, |s| {
                        s.auth_url = None;
                    });
                    state.log("INFO", "tunnel", "Tailscale signed in and online");
                    return Ok(());
                }
            }
            _ = poll.tick() => {
                if let Ok(st) = query_status_json(bins).await {
                    if is_tailscale_authenticated(&st) {
                        if !child_done {
                            let _ = child.kill().await;
                        }
                        update_tunnel_status(state, |s| {
                            s.auth_url = None;
                        });
                        state.log("INFO", "tunnel", "Tailscale signed in and online");
                        return Ok(());
                    }
                    let bs = st.get("BackendState").and_then(|v| v.as_str()).unwrap_or("");
                    if bs != "Running"
                        && let Some(u) = st
                            .get("AuthURL")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                    {
                        surface_auth_url(u.to_string());
                    }
                }
            }
        }
    }

    if !child_done {
        let _ = child.kill().await;
    }
    bail!("timed out waiting for Tailscale sign-in to complete")
}

fn is_funnel_not_enabled_text(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("funnel is not enabled") || low.contains("login.tailscale.com/f/funnel")
}

fn is_unknown_yes_flag_error(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("flag provided but not defined: -yes")
        || low.contains("unknown flag: --yes")
        || low.contains("unknown shorthand flag")
}

async fn enable_funnel_with_retry(
    state: &AppState,
    bins: &TailscaleBins,
    local_port: u16,
    open_browser: bool,
) -> Result<()> {
    update_tunnel_status(state, |s| {
        s.state = "configuring_funnel".into();
        s.auth_url = None;
        s.detail = Some(format!("Enabling Tailscale Funnel on local port {local_port}..."));
    });

    if should_reset_funnel_before_enable(bins.using_system_daemon) {
        let _ = run_tailscale_cmd(bins, &["funnel", "--bg", "reset"]).await;
    }

    let port_str = local_port.to_string();
    let deadline = Instant::now() + FUNNEL_WAIT_TIMEOUT;
    let mut use_yes_flag = true;
    let mut prompted_url: Option<String> = None;

    while Instant::now() < deadline {
        let mut args = vec!["funnel".to_string(), "--bg".to_string()];
        if use_yes_flag {
            args.push("--yes".to_string());
        }
        args.push(port_str.clone());

        let (mut child, mut line_rx) = spawn_streaming_tailscale(bins, &args)?;
        let mut collected = String::new();
        let mut saw_funnel_disabled = false;
        let mut child_exit: Option<std::process::ExitStatus> = None;

        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::select! {
                maybe_line = line_rx.recv() => {
                    match maybe_line {
                        Some(line) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            collected.push_str(trimmed);
                            collected.push('\n');
                            state.log("INFO", "tunnel", redact_for_terminal(trimmed));

                            if is_funnel_not_enabled_text(trimmed) {
                                saw_funnel_disabled = true;
                            }
                            if saw_funnel_disabled
                                && let Some(url) = extract_https_url(trimmed)
                                && prompted_url.as_deref() != Some(url.as_str())
                            {
                                prompted_url = Some(url.clone());
                                update_tunnel_status(state, |s| {
                                    s.state = "needs_funnel_enable".into();
                                    s.funnel_enable_url = Some(url.clone());
                                    s.detail = Some(format!(
                                        "Enable Tailscale Funnel on your tailnet: {url}"
                                    ));
                                });
                                println!(
                                    "\n[Tailscale] Funnel is not enabled on your tailnet. Enable it here:\n  {url}\n  (Opened in browser and clickable in loopback dashboard. Manual fallback: tailscale funnel --bg {local_port})\n"
                                );
                                if open_browser {
                                    let _ = open::that(&url);
                                }
                            } else if saw_funnel_disabled && prompted_url.is_none() {
                                update_tunnel_status(state, |s| {
                                    s.state = "needs_funnel_enable".into();
                                    s.detail = Some(
                                        "Funnel is not enabled on your tailnet; waiting for enable URL..."
                                            .into(),
                                    );
                                });
                            }
                        }
                        None => {
                            // Streams closed; wait briefly for process exit status.
                            if let Ok(Ok(st)) = tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                                child_exit = Some(st);
                            }
                            break;
                        }
                    }
                }
                wait_res = child.wait() => {
                    if let Ok(st) = wait_res {
                        child_exit = Some(st);
                    }
                    // Drain any remaining buffered output lines before inspecting exit status.
                    while let Ok(line) = line_rx.try_recv() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            collected.push_str(trimmed);
                            collected.push('\n');
                            state.log("INFO", "tunnel", redact_for_terminal(trimmed));
                            if is_funnel_not_enabled_text(trimmed) {
                                saw_funnel_disabled = true;
                            }
                        }
                    }
                    break;
                }
                _ = tokio::time::sleep(remaining) => {
                    let _ = child.kill().await;
                    bail!("timed out waiting for Tailscale Funnel to be enabled on your tailnet");
                }
            }
        }

        if let Some(status) = child_exit
            && status.success()
        {
            update_tunnel_status(state, |s| {
                s.funnel_enable_url = None;
            });
            state.log("INFO", "tunnel", "Tailscale Funnel enabled");
            return Ok(());
        }

        if use_yes_flag && is_unknown_yes_flag_error(&collected) {
            state.log(
                "INFO",
                "tunnel",
                "Tailscale CLI does not accept --yes on funnel; retrying without --yes",
            );
            use_yes_flag = false;
            continue;
        }

        if saw_funnel_disabled {
            if prompted_url.is_none() {
                let fallback_url = extract_https_url(&collected)
                    .unwrap_or_else(|| "https://login.tailscale.com/admin/dns".to_string());
                prompted_url = Some(fallback_url.clone());
                update_tunnel_status(state, |s| {
                    s.state = "needs_funnel_enable".into();
                    s.funnel_enable_url = Some(fallback_url.clone());
                    s.detail = Some(format!(
                        "Enable Tailscale Funnel on your tailnet: {fallback_url}"
                    ));
                });
                println!(
                    "\n[Tailscale] Funnel is not enabled on your tailnet. Enable it here:\n  {fallback_url}\n  (Opened in browser and clickable in loopback dashboard. Manual fallback: tailscale funnel --bg {local_port})\n"
                );
                if open_browser {
                    let _ = open::that(&fallback_url);
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }

        let safe_err = redact_for_terminal(collected.trim());
        bail!("tailscale funnel --bg {local_port} failed: {safe_err}");
    }

    bail!("timed out waiting for Tailscale Funnel to be enabled on your tailnet")
}

fn infer_installer_log_level(line: &str) -> &'static str {
    let low = line.to_lowercase();
    if low.contains("error") || low.contains("failed") || low.contains("fatal") {
        "ERROR"
    } else if low.contains("warn") {
        "WARN"
    } else {
        "INFO"
    }
}

fn redact_for_terminal(input: &str) -> String {
    redact_public_secrets(input, None)
}

fn extract_https_url(text: &str) -> Option<String> {
    let re = Regex::new(r"https://[A-Za-z0-9._~:/?#\[\]@!$&'()*+,;=%-]+").ok()?;
    re.find(text)
        .map(|m| m.as_str().trim_end_matches('.').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_args_preserve_system_hostname() {
        assert_eq!(build_login_args("laca-mcp", true), vec!["up"]);
        assert_eq!(
            build_login_args("laca-mcp", false),
            vec!["up", "--hostname=laca-mcp"]
        );
        assert_eq!(build_login_args("   ", false), vec!["up"]);
    }

    #[test]
    fn funnel_reset_only_runs_for_userspace_daemon() {
        assert!(!should_reset_funnel_before_enable(true));
        assert!(should_reset_funnel_before_enable(false));
    }

    #[test]
    fn redact_for_terminal_only_masks_public_tunnel_urls_and_tokens() {
        assert_eq!(
            redact_for_terminal("Visit https://login.tailscale.com/a/12345 now"),
            "Visit https://login.tailscale.com/a/12345 now"
        );
        assert_eq!(
            redact_for_terminal("Enable at https://login.tailscale.com/f/funnel?node=n123"),
            "Enable at https://login.tailscale.com/f/funnel?node=n123"
        );
        assert_eq!(
            redact_for_terminal("Funnel live at https://my-pc.tail99.ts.net/mcp"),
            "Funnel live at [hidden]"
        );
        assert_eq!(
            redact_for_terminal("Plain status line without urls"),
            "Plain status line without urls"
        );
    }

    #[test]
    fn is_tailscale_authenticated_accepts_running_online_or_dnsname() {
        assert!(is_tailscale_authenticated(&serde_json::json!({
            "BackendState": "Running",
            "Self": { "Online": true, "DNSName": "" }
        })));
        assert!(is_tailscale_authenticated(&serde_json::json!({
            "BackendState": "Running",
            "Self": { "Online": false, "DNSName": "host.tail123.ts.net." }
        })));
        assert!(!is_tailscale_authenticated(&serde_json::json!({
            "BackendState": "NeedsLogin",
            "Self": { "Online": true, "DNSName": "host.tail123.ts.net." }
        })));
        assert!(!is_tailscale_authenticated(&serde_json::json!({
            "BackendState": "Stopped",
            "Self": { "Online": false, "DNSName": "host.tail123.ts.net." }
        })));
    }

    #[test]
    fn funnel_prompt_and_yes_flag_helpers_detect_expected_output() {
        assert!(is_funnel_not_enabled_text("Funnel is not enabled on your tailnet."));
        assert!(is_funnel_not_enabled_text("https://login.tailscale.com/f/funnel?node=nQczAVMfvC21CNTRL"));
        assert!(!is_funnel_not_enabled_text("Available on the internet:"));
        assert!(is_unknown_yes_flag_error("flag provided but not defined: -yes"));
        assert!(!is_unknown_yes_flag_error("Funnel is not enabled"));
    }

    #[test]
    fn system_tailscale_candidates_non_empty() {
        let cands = system_tailscale_candidates();
        assert!(!cands.is_empty());
        assert!(cands.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("tailscale"))
        }));
    }

    #[test]
    fn infer_installer_log_level_detects_severity() {
        assert_eq!(infer_installer_log_level("Fatal: winget failed"), "ERROR");
        assert_eq!(infer_installer_log_level("Warning: reboot recommended"), "WARN");
        assert_eq!(infer_installer_log_level("Successfully installed"), "INFO");
    }
}
