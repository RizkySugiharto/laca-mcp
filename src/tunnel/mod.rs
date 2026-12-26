pub mod cloudflared;
pub mod tailscale;

use crate::state::{AppState, TunnelStatus};
use anyhow::Result;
use chrono::Utc;
use std::sync::Arc;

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
}
