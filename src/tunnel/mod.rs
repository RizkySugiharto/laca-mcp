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
    let mut guard = state.tunnel_status.write();
    mutate(&mut guard);
    guard.updated_at = Some(Utc::now());
    if let Some(ref pub_url) = guard.public_url {
        guard.mcp_url = Some(format!("{}/mcp", pub_url.trim_end_matches('/')));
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
