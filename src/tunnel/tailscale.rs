use crate::state::AppState;
use crate::tunnel::update_tunnel_status;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;

#[derive(Debug, Clone)]
struct TailscaleBins {
    tailscale: PathBuf,
    tailscaled: Option<PathBuf>,
    using_system_daemon: bool,
    socket_arg: Option<String>,
}

/// Full automated Tailscale Funnel lifecycle (inspired by 9Router's proven state machine, upgraded
/// for zero-admin userspace-networking bootstrap):
/// 1. Reuse active system Tailscale if installed & running; otherwise auto-download official Tailscale
///    binaries into `<data_dir>/bin/tailscale` and spawn rootless `tailscaled --tun=userspace-networking`.
/// 2. If not authenticated, run `tailscale up`, scrape `AuthURL`, open browser, and poll until online.
/// 3. Run `tailscale funnel --bg <port>`. If Funnel is not enabled on the tailnet, scrape the exact
///    Tailscale admin enable URL, prompt/open browser, and poll until active.
/// 4. Read `Self.DNSName`, verify `https://<dns>/health`, and run a sleep/wake watchdog.
pub async fn start_tailscale_funnel(state: Arc<AppState>, open_browser: bool) -> Result<()> {
    let cfg = state.config.read().clone();
    let local_port = cfg.server.port;

    update_tunnel_status(&state, |s| {
        s.provider = "tailscale".into();
        s.state = "bootstrapping".into();
        s.detail = Some("Checking for Tailscale installation...".into());
    });

    let bins = ensure_tailscale_binaries(&state, cfg.tunnel.reuse_system_tailscale).await?;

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
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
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
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_default();
            let mut consecutive_failures = 0u32;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(45)).await;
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
    state: &AppState,
    reuse_system: bool,
) -> Result<TailscaleBins> {
    // 1. Check existing system Tailscale installation first
    if reuse_system && let Some(sys_ts) = find_system_tailscale() {
        let probe = Command::new(&sys_ts)
            .args(["status", "--json"])
            .output()
            .await;
        if let Ok(out) = probe
            && (out.status.success()
                || String::from_utf8_lossy(&out.stdout).contains("BackendState"))
        {
            state.log("INFO", "tunnel", "Reusing system Tailscale installation");
            return Ok(TailscaleBins {
                tailscale: sys_ts,
                tailscaled: None,
                using_system_daemon: true,
                socket_arg: None,
            });
        }
    }

    // 2. Check our app-scoped downloaded binaries in <data_dir>/bin/tailscale
    let bin_dir = state.data_dir.join("bin").join("tailscale");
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
        update_tunnel_status(state, |s| {
            s.state = "installing".into();
            s.detail = Some("Downloading official Tailscale binaries (zero-admin userspace mode)...".into());
        });
        download_tailscale_binaries(&bin_dir).await?;
        state.log("INFO", "tunnel", "Tailscale userspace binaries ready");
    } else {
        state.log("INFO", "tunnel", "Using cached Tailscale userspace binaries");
    }

    let socket_arg = if cfg!(windows) {
        // On Windows, userspace tailscaled listens on an app-scoped localhost control port
        Some("127.0.0.1:41112".to_string())
    } else {
        Some(
            state
                .data_dir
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

fn find_system_tailscale() -> Option<PathBuf> {
    if cfg!(windows) {
        for p in [
            r"C:\Program Files\Tailscale\tailscale.exe",
            r"C:\Program Files (x86)\Tailscale\tailscale.exe",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    } else if cfg!(target_os = "macos") {
        for p in [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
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

async fn download_tailscale_binaries(bin_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(bin_dir)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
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
        let bytes = client.get(&url).send().await?.bytes().await?;
        std::fs::write(&msi_path, &bytes)?;

        // Administrative unpack (`msiexec /a`) extracts standalone tailscale.exe & tailscaled.exe
        // WITHOUT UAC elevation and WITHOUT installing a system VPN service/driver!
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
                "msiexec /a unpack failed (exit {:?}). Install Tailscale from https://tailscale.com/download or switch tunnel provider to cloudflared.",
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
                "could not locate tailscale.exe/tailscaled.exe after MSI unpack. Install Tailscale or use `--tunnel cloudflared`."
            );
        }
        return Ok(());
    }

    if cfg!(target_os = "macos") {
        // Prefer Homebrew on macOS (provides standalone rootless tailscale + tailscaled cleanly)
        let brew = Command::new("brew")
            .args(["install", "tailscale"])
            .status()
            .await;
        if let Ok(st) = brew
            && st.success()
            && let Some(sys) = find_system_tailscale()
        {
            let _ = std::fs::copy(&sys, bin_dir.join("tailscale"));
            if let Some(tsd) = sys.parent().map(|p| p.join("tailscaled"))
                && tsd.is_file()
            {
                let _ = std::fs::copy(tsd, bin_dir.join("tailscaled"));
                return Ok(());
            }
        }
        bail!(
            "automatic macOS Tailscale bootstrap requires Homebrew (`brew install tailscale`) or Tailscale.app installed"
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
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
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

async fn initiate_tailscale_login(bins: &TailscaleBins, hostname: &str) -> Result<Option<String>> {
    // Spawn `tailscale up` briefly so it prints or registers an AuthURL in status --json
    let mut cmd = Command::new(&bins.tailscale);
    if !bins.using_system_daemon
        && let Some(ref sock) = bins.socket_arg
    {
        cmd.arg(format!("--socket={sock}"));
    }
    cmd.args(["up", &format!("--hostname={hostname}"), "--timeout=5s"]);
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
    let _ = run_tailscale_cmd(bins, &["funnel", "--bg", "reset"]).await;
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
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            continue;
        }
        bail!("tailscale funnel --bg {local_port} failed: {combined}");
    }
    bail!("timed out waiting for Tailscale Funnel to be enabled on your tailnet")
}

fn extract_https_url(text: &str) -> Option<String> {
    let re = Regex::new(r"https://[A-Za-z0-9._~:/?#\[\]@!$&'()*+,;=%-]+").ok()?;
    re.find(text).map(|m| m.as_str().trim_end_matches('.').to_string())
}
