use crate::state::AppState;
use crate::tunnel::update_tunnel_status;
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// Optional Cloudflared tunnel provider (zero-account Quick Tunnel or named tunnel with token).
/// Auto-downloads the official platform binary into `<data_dir>/bin/` with magic-byte verification
/// and forces HTTP/2 transport (`TUNNEL_TRANSPORT_PROTOCOL=http2`) to avoid UDP firewall issues.
pub async fn start_cloudflared(state: Arc<AppState>) -> Result<()> {
    let cfg = state.config.read().clone();
    let local_port = cfg.server.port;

    update_tunnel_status(&state, |s| {
        s.provider = "cloudflared".into();
        s.state = "bootstrapping".into();
        s.detail = Some("Preparing cloudflared binary...".into());
    });

    let bin = ensure_cloudflared_binary(&state).await?;
    let token = cfg.tunnel.cloudflared_token.clone();

    let (url_tx, url_rx) = tokio::sync::oneshot::channel::<String>();
    let mut url_tx = Some(url_tx);

    let state_bg = state.clone();
    tokio::spawn(async move {
        let re = Regex::new(r"https://[a-zA-Z0-9-]+\.trycloudflare\.com").unwrap();
        loop {
            state_bg.log(
                "INFO",
                "tunnel",
                "Starting cloudflared tunnel process (HTTP/2 transport)",
            );
            let mut cmd = Command::new(&bin);
            cmd.env("TUNNEL_TRANSPORT_PROTOCOL", "http2")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            if let Some(ref tok) = token {
                cmd.args(["tunnel", "--no-autoupdate", "run", "--token", tok]);
            } else {
                cmd.args([
                    "tunnel",
                    "--no-autoupdate",
                    "--retries",
                    "99",
                    "--url",
                    &format!("http://127.0.0.1:{local_port}"),
                ]);
            }

            #[cfg(windows)]
            {
                cmd.creation_flags(0x0800_0000);
            }

            let Ok(mut child) = cmd.spawn() else {
                update_tunnel_status(&state_bg, |s| {
                    s.state = "error".into();
                    s.detail = Some("failed spawning cloudflared".into());
                });
                return;
            };

            if let Some(stderr) = child.stderr.take() {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let level = if line.contains(" ERR ") || line.contains("error") {
                        "ERROR"
                    } else if line.contains(" WRN ") || line.contains("warn") {
                        "WARN"
                    } else {
                        "INFO"
                    };
                    state_bg.log(level, "tunnel", format!("cloudflared: {line}"));
                    if let Some(m) = re.find(&line) {
                        let pub_url = m.as_str().to_string();
                        update_tunnel_status(&state_bg, |s| {
                            s.state = "running".into();
                            s.public_url = Some(pub_url.clone());
                            s.detail = Some(format!(
                                "Cloudflare Quick Tunnel active at {pub_url}/mcp (note: ephemeral URL changes on restart; use Tailscale Funnel or a named token for a permanent URL)"
                            ));
                        });
                        if let Some(tx) = url_tx.take() {
                            let _ = tx.send(pub_url);
                        }
                    }
                }
            }
            let status = child.wait().await;
            state_bg.log(
                "WARN",
                "tunnel",
                format!("cloudflared exited ({status:?}); retrying in 3s"),
            );
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
    });

    if cfg.tunnel.cloudflared_token.is_none() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(20), url_rx).await;
    } else {
        update_tunnel_status(&state, |s| {
            s.state = "running".into();
            s.detail = Some("Cloudflare Named Tunnel running".into());
        });
    }
    Ok(())
}

async fn ensure_cloudflared_binary(state: &AppState) -> Result<PathBuf> {
    let data_dir = &state.data_dir;
    if let Some(existing) = find_on_path() {
        state.log("INFO", "tunnel", "Using existing cloudflared binary from PATH");
        return Ok(existing);
    }
    let bin_dir = data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let bin_name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    let dst = bin_dir.join(bin_name);
    if dst.is_file() && dst.metadata().map(|m| m.len() > 1_000_000).unwrap_or(false) {
        state.log("INFO", "tunnel", "Using cached cloudflared binary");
        return Ok(dst);
    }

    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "cloudflared-windows-amd64.exe",
        ("windows", "aarch64") => "cloudflared-windows-amd64.exe",
        ("linux", "x86_64") => "cloudflared-linux-amd64",
        ("linux", "aarch64") => "cloudflared-linux-arm64",
        ("macos", "aarch64") => "cloudflared-darwin-arm64.tgz",
        ("macos", "x86_64") => "cloudflared-darwin-amd64.tgz",
        other => bail!("unsupported platform for auto-downloading cloudflared: {other:?}"),
    };

    let url = format!(
        "https://github.com/cloudflare/cloudflared/releases/latest/download/{asset}"
    );
    state.log(
        "INFO",
        "tunnel",
        format!("Downloading cloudflared asset {asset} from GitHub releases"),
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let bytes = client
        .get(&url)
        .send()
        .await
        .context("failed downloading cloudflared")?
        .bytes()
        .await?;

    state.log(
        "INFO",
        "tunnel",
        format!("Downloaded {asset} ({:.1} MB)", bytes.len() as f64 / 1_048_576.0),
    );

    if bytes.len() < 1_000_000 {
        bail!("downloaded cloudflared artifact too small ({} bytes)", bytes.len());
    }

    if asset.ends_with(".tgz") {
        state.log("INFO", "tunnel", "Extracting cloudflared archive");
        let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries()? {
            let mut e = entry?;
            if e.path()?
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == "cloudflared")
            {
                e.unpack(&dst)?;
                break;
            }
        }
    } else {
        // Basic PE/ELF magic verification (following 9Router pattern)
        let valid_magic = bytes.starts_with(b"MZ") || bytes.starts_with(b"\x7fELF");
        if !valid_magic {
            bail!("downloaded cloudflared failed executable magic-byte check");
        }
        state.log("INFO", "tunnel", "Verified cloudflared executable magic bytes");
        std::fs::write(&dst, &bytes)?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755));
    }

    state.log("INFO", "tunnel", "cloudflared binary is ready");
    Ok(dst)
}

fn find_on_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}
