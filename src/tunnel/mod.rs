pub mod cloudflared;
pub mod tailscale;

use crate::state::{AppState, TunnelStatus};
use anyhow::Result;
use chrono::Utc;
use regex::Regex;
use std::sync::{Arc, OnceLock};

/// Redact only sensitive public secrets from terminal/log text:
/// - Public tunnel/MCP URLs (`*.ts.net`, `*.trycloudflare.com`, and optional `extra_public_origin`)
/// - LACA OAuth bearer/refresh tokens (`laca_at_*`, `laca_rt_*`)
///
/// Preserves local URLs (`127.0.0.1`, `localhost`), Tailscale login/Funnel URLs (`login.tailscale.com`),
/// GitHub URLs, and local filesystem paths.
pub fn redact_public_secrets(input: &str, extra_public_origin: Option<&str>) -> String {
    static PUBLIC_TUNNEL_RE: OnceLock<Regex> = OnceLock::new();
    static TOKEN_RE: OnceLock<Regex> = OnceLock::new();

    let mut out = input.to_string();
    if let Some(origin) = extra_public_origin
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let origin_clean = origin.trim_end_matches('/');
        if !origin_clean.is_empty() {
            let escaped = regex::escape(origin_clean);
            if let Ok(re) = Regex::new(&format!(r"(?i){escaped}[^\s)\]\x22']*")) {
                out = re.replace_all(&out, "[hidden]").into_owned();
            }
        }
    }

    let tunnel_re = PUBLIC_TUNNEL_RE.get_or_init(|| {
        Regex::new(r"(?i)https?://[^\s/)\]\x22']*\.(?:ts\.net|trycloudflare\.com)[^\s)\]\x22']*")
            .expect("valid tunnel url regex")
    });
    out = tunnel_re.replace_all(&out, "[hidden]").into_owned();

    let token_re = TOKEN_RE.get_or_init(|| {
        Regex::new(r"\blaca_(?:at|rt)_[A-Za-z0-9_-]+").expect("valid token regex")
    });
    token_re.replace_all(&out, "[hidden]").into_owned()
}

pub fn update_tunnel_status<F>(state: &AppState, mutate: F)
where
    F: FnOnce(&mut TunnelStatus),
{
    let mut transition_log = None;
    {
        let mut guard = state.tunnel_status.write();
        let prev_state = guard.state.clone();
        let prev_detail = guard.detail.clone();
        mutate(&mut guard);
        let now = Utc::now();
        if guard.state != prev_state || guard.detail != prev_detail || guard.phase_started_at.is_none()
        {
            guard.phase_started_at = Some(now);
            if let Some(ref detail) = guard.detail {
                transition_log = Some((guard.state.clone(), detail.clone()));
            }
        }
        guard.updated_at = Some(now);
        if let Some(ref pub_url) = guard.public_url {
            guard.mcp_url = Some(format!("{}/mcp", pub_url.trim_end_matches('/')));
        }
    }
    if let Some((st, detail)) = transition_log {
        let level = if st == "error" { "ERROR" } else { "INFO" };
        state.log(level, "tunnel", format!("[{st}] {detail}"));
    }
}

/// Start the configured tunnel provider (`tailscale`, `cloudflared`, or `none`) in the background
/// and return once the initial URL or interactive auth prompt is ready.
pub async fn start_tunnel_supervisor(state: Arc<AppState>, open_browser: bool) -> Result<()> {
    let provider = state.config.read().tunnel.provider.to_lowercase();
    match provider.as_str() {
        "none" | "off" | "disabled" => {
            let port = state.config.read().server.port;
            let host = state.config.read().server.host.clone();
            update_tunnel_status(&state, |s| {
                s.provider = "none".into();
                s.state = "local_only".into();
                s.detail = Some(format!("Running locally on http://{host}:{port}/mcp (no tunnel)"));
            });
            Ok(())
        }
        "cloudflared" | "cloudflare" => cloudflared::start_cloudflared(state).await,
        _ => tailscale::start_tailscale_funnel(state, open_browser).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn update_tunnel_status_tracks_phase_started_at_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::build(dir.path().to_path_buf(), AppConfig::default()).unwrap();

        update_tunnel_status(&state, |s| {
            s.provider = "cloudflared".into();
            s.state = "bootstrapping".into();
            s.detail = Some("Preparing cloudflared binary...".into());
        });
        let first = state.tunnel_status.read().phase_started_at;
        assert!(first.is_some());

        // Same state & detail preserves phase_started_at.
        update_tunnel_status(&state, |s| {
            s.provider = "cloudflared".into();
        });
        assert_eq!(state.tunnel_status.read().phase_started_at, first);

        // Changing detail advances phase_started_at.
        std::thread::sleep(std::time::Duration::from_millis(5));
        update_tunnel_status(&state, |s| {
            s.detail = Some("Starting tunnel...".into());
        });
        let second = state.tunnel_status.read().phase_started_at;
        assert!(second > first);
    }

    #[test]
    fn redact_public_secrets_masks_only_public_tunnel_urls_and_tokens() {
        assert_eq!(
            redact_public_secrets(
                "Active at https://my-pc.tail1234.ts.net/mcp and https://abc.trycloudflare.com/mcp",
                None
            ),
            "Active at [hidden] and [hidden]"
        );
        assert_eq!(
            redact_public_secrets("Bearer laca_at_secret123 and laca_rt_refresh456", None),
            "Bearer [hidden] and [hidden]"
        );
        // Local dashboard, Tailscale login, Funnel enable URLs, and paths stay visible.
        let safe = "Open http://127.0.0.1:3789/ or https://login.tailscale.com/a/abc123 or https://login.tailscale.com/f/funnel?node=n123 at C:\\Users\\dev\\.laca";
        assert_eq!(redact_public_secrets(safe, None), safe);
        // Custom public_base_url is also redacted when provided.
        assert_eq!(
            redact_public_secrets(
                "Endpoint https://mcp.example.org/mcp ready",
                Some("https://mcp.example.org")
            ),
            "Endpoint [hidden] ready"
        );
    }
}
