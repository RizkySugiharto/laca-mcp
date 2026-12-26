use crate::config::{AppConfig, normalize_tailscale_install_mode};
use crate::state::AppState;
use crate::tunnel::update_tunnel_status;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

const INSTALL_CMD_TIMEOUT: Duration = Duration::from_secs(180);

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

    // Step 1: Ensure logged into Tailscale
    let mut status = query_status_json(&bins).await.unwrap_or(Value::Null);
    if !is_tailscale_running(&status) {
        update_tunnel_status(&state, |s| {
            s.state = "needs_login".into();
            s.detail = Some("Starting Tailscale authentication...".into());
        });

        let auth_url = initiate_tailscale_login(&bins, &cfg.tunnel.tailscale_hostname).await?;
        if let Some(ref url) = auth_url {
            update_tunnel_status(&state, |s| {
                s.state = "needs_login".into();
                s.auth_url = Some(url.clone());
                s.detail = Some("Sign in to Tailscale in your browser.".into());
            });
            println!("\n[Tailscale] Sign in required (URL hidden; opened in browser or available in loopback dashboard).\n");
            if open_browser {
                let _ = open::that(url);
            }
        }

        // Poll up to 3 minutes for user to finish browser login
        let mut logged_in = false;
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            status = query_status_json(&bins).await.unwrap_or(Value::Null);
            if is_tailscale_running(&status) {
                logged_in = true;
                break;
            }
            if auth_url.is_none()
                && let Some(u) = status
                    .get("AuthURL")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            {
                let u_owned = u.to_string();
                update_tunnel_status(&state, |s| {
                    s.auth_url = Some(u_owned.clone());
                    s.detail = Some("Sign in to Tailscale in your browser.".into());
                });
                println!("\n[Tailscale] Sign in URL hidden (opened in browser or available in loopback dashboard).\n");
                if open_browser {
                    let _ = open::that(&u_owned);
                }
            }
        }
        if !logged_in {
            update_tunnel_status(&state, |s| {
                s.state = "needs_login".into();
                s.detail = Some("Waiting for Tailscale sign-in to complete.".into());
            });
            return Ok(());
        }
    }

    // Step 2: Enable Tailscale Funnel on local port
    enable_funnel_with_retry(&state, &bins, local_port, open_browser).await?;

    // Step 3: Read DNSName -> https://<dns>
    let fresh_status = query_status_json(&bins).await?;
    let dns_name = fresh_status
        .pointer("/Self/DNSName")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .context("Tailscale is online but Self.DNSName is empty; enable MagicDNS in Tailscale Admin")?;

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
    // 1. Reuse existing system Tailscale installation when allowed
    if reuse_system && let Some(sys_ts) = find_system_tailscale() {
        if is_system_daemon_ready(&sys_ts).await {
            reporter.log("INFO", "Reusing system Tailscale installation");
            return Ok(TailscaleBins {
                tailscale: sys_ts,
                tailscaled: None,
                using_system_daemon: true,
                socket_arg: None,
            });
        }
        reporter.status("bootstrapping", "Starting existing Tailscale service...");
        if try_start_system_daemon(reporter, &sys_ts).await {
            reporter.log("INFO", "Started and reusing system Tailscale service");
            return Ok(TailscaleBins {
                tailscale: sys_ts,
                tailscaled: None,
                using_system_daemon: true,
                socket_arg: None,
            });
        }
        reporter.log(
            "WARN",
            "Found system Tailscale CLI, but the system service did not respond yet",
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
    let probe = Command::new(sys_ts)
        .args(["status", "--json"])
        .output()
        .await;
    matches!(
        probe,
        Ok(out)
            if out.status.success()
                || String::from_utf8_lossy(&out.stdout).contains("BackendState")
    )
}

async fn try_start_system_daemon(reporter: &InstallReporter<'_>, sys_ts: &Path) -> bool {
    if is_system_daemon_ready(sys_ts).await {
        return true;
    }

    if cfg!(windows) {
        let mut cmd = Command::new("sc");
        cmd.args(["start", "Tailscale"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.status().await;
    } else if cfg!(target_os = "macos") {
        let ts_str = sys_ts.to_string_lossy();
        if ts_str.contains("Tailscale.app") {
            let _ = Command::new("open")
                .args(["-a", "Tailscale"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        } else if let Some(brew) = find_cli_tool("brew") {
            let _ = Command::new(brew)
                .args(["services", "start", "tailscale"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
    } else if cfg!(target_os = "linux") {
        let is_root = is_unix_root().await;
        let can_sudo = !is_root && (has_passwordless_sudo().await || reporter.interactive);
        if is_root {
            let _ = Command::new("systemctl")
                .args(["start", "tailscaled"])
                .status()
                .await;
        } else if can_sudo {
            let mut cmd = Command::new("sudo");
            if !reporter.interactive {
                cmd.arg("-n");
            }
            let _ = cmd.args(["systemctl", "start", "tailscaled"]).status().await;
        }
    }

    for _ in 0..20 {
        tokio::time::sleep(Duration::from_secs(1)).await;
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
    let mut cmd = Command::new(&bins.tailscale);
    if !bins.using_system_daemon
        && let Some(ref sock) = bins.socket_arg
    {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.args(args);
    let out = cmd.output().await?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

async fn query_status_json(bins: &TailscaleBins) -> Result<Value> {
    let (_ok, stdout, stderr) = run_tailscale_cmd(bins, &["status", "--json"]).await?;
    serde_json::from_str::<Value>(&stdout)
        .with_context(|| format!("tailscale status --json failed: {stderr}"))
}

fn is_tailscale_running(status: &Value) -> bool {
    let state = status
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let online = status
        .pointer("/Self/Online")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    state == "Running" && online
}

fn build_login_args(hostname: &str, using_system_daemon: bool) -> Vec<String> {
    let mut args = vec!["up".to_string()];
    // Preserve the user's real machine hostname when reusing a system Tailscale daemon.
    if !using_system_daemon && !hostname.trim().is_empty() {
        args.push(format!("--hostname={}", hostname.trim()));
    }
    args.push("--timeout=5s".to_string());
    args
}

fn should_reset_funnel_before_enable(using_system_daemon: bool) -> bool {
    // Never wipe other Funnel configs on an existing system Tailscale installation.
    !using_system_daemon
}

async fn initiate_tailscale_login(bins: &TailscaleBins, hostname: &str) -> Result<Option<String>> {
    // Spawn `tailscale up` briefly so it prints or registers an AuthURL in status --json
    let mut cmd = Command::new(&bins.tailscale);
    if !bins.using_system_daemon
        && let Some(ref sock) = bins.socket_arg
    {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.args(build_login_args(hostname, bins.using_system_daemon));
    let out = cmd.output().await?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if let Some(url) = extract_https_url(&combined) {
        return Ok(Some(url));
    }
    if let Ok(st) = query_status_json(bins).await
        && let Some(u) = st
            .get("AuthURL")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    {
        return Ok(Some(u.to_string()));
    }
    Ok(None)
}

async fn enable_funnel_with_retry(
    state: &AppState,
    bins: &TailscaleBins,
    local_port: u16,
    open_browser: bool,
) -> Result<()> {
    if should_reset_funnel_before_enable(bins.using_system_daemon) {
        let _ = run_tailscale_cmd(bins, &["funnel", "--bg", "reset"]).await;
    }
    let port_str = local_port.to_string();

    for attempt in 0..40 {
        let (ok, stdout, stderr) = run_tailscale_cmd(bins, &["funnel", "--bg", &port_str]).await?;
        let combined = format!("{stdout}\n{stderr}");
        if ok {
            state.log("INFO", "tunnel", "Tailscale Funnel enabled");
            return Ok(());
        }
        if !combined.trim().is_empty() {
            state.log(
                "WARN",
                "tunnel",
                format!(
                    "tailscale funnel attempt {}: {}",
                    attempt + 1,
                    combined.trim()
                ),
            );
        }
        if combined.to_lowercase().contains("funnel is not enabled")
            || combined.contains("login.tailscale.com/f/funnel")
        {
            if attempt == 0 {
                let enable_url = extract_https_url(&combined)
                    .unwrap_or_else(|| "https://login.tailscale.com/admin/dns".to_string());
                update_tunnel_status(state, |s| {
                    s.state = "needs_funnel_enable".into();
                    s.funnel_enable_url = Some(enable_url.clone());
                    s.detail = Some(
                        "Enable Tailscale Funnel on your tailnet (one-time click).".into(),
                    );
                });
                println!(
                    "\n[Tailscale] Funnel is not enabled yet (enable URL hidden; opened in browser or available in loopback dashboard).\n"
                );
                if open_browser {
                    let _ = open::that(&enable_url);
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        bail!("tailscale funnel --bg {local_port} failed: {combined}");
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
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = match (rest.find("http://"), rest.find("https://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    } {
        out.push_str(&rest[..start]);
        out.push_str("[hidden]");
        let after = &rest[start..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\''))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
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
        assert_eq!(
            build_login_args("laca-mcp", true),
            vec!["up", "--timeout=5s"]
        );
        assert_eq!(
            build_login_args("laca-mcp", false),
            vec!["up", "--hostname=laca-mcp", "--timeout=5s"]
        );
        assert_eq!(build_login_args("   ", false), vec!["up", "--timeout=5s"]);
    }

    #[test]
    fn funnel_reset_only_runs_for_userspace_daemon() {
        assert!(!should_reset_funnel_before_enable(true));
        assert!(should_reset_funnel_before_enable(false));
    }

    #[test]
    fn redact_for_terminal_strips_urls() {
        assert_eq!(
            redact_for_terminal("Visit https://login.tailscale.com/a/12345 now"),
            "Visit [hidden] now"
        );
        assert_eq!(
            redact_for_terminal("Plain status line without urls"),
            "Plain status line without urls"
        );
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
