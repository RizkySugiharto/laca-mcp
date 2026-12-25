use crate::mcp::http::AuthorizeQuery;
use crate::oauth::RegisteredClient;
use crate::security::is_strict_local_request;
use crate::state::AppState;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

fn require_loopback(peer: SocketAddr, headers: &HeaderMap) -> Result<(), Response> {
    if is_strict_local_request(peer, headers) {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "Admin UI and local control API are strictly loopback-only and blocked over public tunnels.",
        )
            .into_response())
    }
}

pub async fn dashboard_page(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    Html(DASHBOARD_HTML).into_response()
}

pub async fn api_local_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let cfg = state.config.read().clone();
    let tunnel = state.tunnel_status.read().clone();
    let skills: Vec<Value> = state
        .skills
        .read()
        .all()
        .iter()
        .take(100)
        .map(|s| json!({ "name": s.name, "source": s.source, "description": s.description }))
        .collect();
    let clients = state.oauth.list_clients();
    let static_creds = state.oauth.static_client_credentials();
    let events = state.recent_events();
    let tasks = state.bg_tasks.list();

    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "server_name": cfg.server.server_name,
        "local_url": format!("http://{}:{}/mcp", cfg.server.host, cfg.server.port),
        "tunnel": tunnel,
        "setup_pin": state.oauth.setup_pin(),
        "static_client": static_creds.map(|(id, secret)| json!({ "client_id": id, "client_secret": secret })),
        "active_tokens": state.oauth.active_token_count(),
        "oauth_clients": clients,
        "filesystem_access": "any_directory",
        "default_cwd": state.default_cwd.display().to_string(),
        "active_cwds": state.active_session_cwds(),
        "trust_annotations": cfg.security.trust_annotations,
        "shell": cfg.shell.default_shell,
        "skills_total": state.skills.read().all().len(),
        "skills": skills,
        "downstream_servers": state.downstream.configured_server_names(),
        "downstream_status": state.downstream.server_statuses(),
        "tasks": tasks,
        "events": events,
    }))
    .into_response()
}

pub async fn api_refresh_downstream(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let results = state.downstream.refresh_servers("all").await;
    let summary: Vec<Value> = results
        .into_iter()
        .map(|(name, res)| match res {
            Ok(tools) => json!({ "name": name, "ok": true, "tools": tools }),
            Err(e) => json!({ "name": name, "ok": false, "error": format!("{e:#}") }),
        })
        .collect();
    Json(json!({
        "ok": true,
        "results": summary,
        "downstream_status": state.downstream.server_statuses(),
    }))
    .into_response()
}

pub async fn api_refresh_skills(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    state.refresh_skills_and_guard();
    let total = state.skills.read().all().len();
    Json(json!({ "ok": true, "skills_total": total })).into_response()
}

pub async fn api_rotate_pin(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    match state.oauth.rotate_pin() {
        Ok(pin) => Json(json!({ "ok": true, "setup_pin": pin })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub async fn api_revoke_all(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let revoked = state.oauth.revoke_all_tokens().unwrap_or(0);
    let new_pin = state.oauth.rotate_pin().unwrap_or_else(|_| state.oauth.setup_pin());
    state.record_event(
        "oauth.admin",
        format!("revoked {revoked} token(s) and rotated setup PIN"),
        None,
        None,
        false,
    );
    Json(json!({ "ok": true, "revoked_tokens": revoked, "setup_pin": new_pin })).into_response()
}

pub fn render_consent_page(
    state: &AppState,
    client: &RegisteredClient,
    q: &AuthorizeQuery,
    error: Option<&str>,
) -> String {
    let default_cwd = escape_html(&state.default_cwd.display().to_string());
    let err_banner = error
        .map(|e| format!("<div class='err'>{}</div>", escape_html(e)))
        .unwrap_or_default();

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Approve LACA MCP Connection</title>
<style>
  body {{ font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; background:#0d1117; color:#e6edf3; margin:0; padding:32px 16px; display:flex; justify-content:center; }}
  .card {{ max-width:520px; width:100%; background:#161b22; border:1px solid #30363d; border-radius:12px; padding:24px; }}
  h1 {{ font-size:20px; margin:0 0 8px; }}
  p {{ color:#8b949e; font-size:14px; line-height:1.5; }}
  .meta {{ background:#0d1117; border:1px solid #30363d; border-radius:8px; padding:12px; font-size:13px; margin:16px 0; }}
  code {{ font-family: ui-monospace, SFMono-Regular, monospace; color:#79c0ff; word-break:break-all; }}
  label {{ display:block; font-size:13px; font-weight:600; margin:16px 0 6px; }}
  input[type=text] {{ width:100%; box-sizing:border-box; padding:10px 12px; font-size:18px; letter-spacing:4px; font-family:ui-monospace,monospace; background:#0d1117; color:#e6edf3; border:1px solid #30363d; border-radius:8px; }}
  .actions {{ display:flex; gap:12px; margin-top:20px; }}
  button {{ flex:1; padding:10px 16px; border-radius:8px; font-weight:600; font-size:14px; cursor:pointer; border:1px solid transparent; }}
  .approve {{ background:#238636; color:#fff; }}
  .deny {{ background:#21262d; color:#f85149; border-color:#30363d; }}
  .err {{ background:#3d191e; border:1px solid #f85149; color:#ffa198; padding:10px 12px; border-radius:8px; font-size:13px; margin-bottom:14px; }}
</style>
</head>
<body>
<div class="card">
  <h1>Authorize Local Coding Assistant</h1>
  <p><strong>{client_name}</strong> is requesting OAuth 2.1 access to your local <code>laca</code> MCP server.</p>
  {err_banner}
  <div class="meta">
    <div><strong>Client ID:</strong> <code>{client_id}</code></div>
    <div><strong>Redirect:</strong> <code>{redirect_uri}</code></div>
    <div><strong>Scope:</strong> <code>{scope}</code></div>
    <div style="margin-top:8px"><strong>Filesystem Access:</strong> <code>Full local machine access (any directory)</code></div>
    <div style="margin-top:4px"><strong>Starting CWD:</strong> <code>{default_cwd}</code></div>
  </div>
  <form method="POST" action="/oauth/authorize">
    <input type="hidden" name="client_id" value="{client_id}" />
    <input type="hidden" name="redirect_uri" value="{redirect_uri}" />
    <input type="hidden" name="state" value="{state_val}" />
    <input type="hidden" name="scope" value="{scope}" />
    <input type="hidden" name="code_challenge" value="{challenge}" />
    <input type="hidden" name="code_challenge_method" value="{challenge_method}" />
    <label for="pin">Enter your 6-digit LACA Setup PIN (shown in terminal / localhost dashboard):</label>
    <input id="pin" name="pin" type="text" inputmode="numeric" autocomplete="one-time-code" placeholder="000000" required autofocus />
    <div class="actions">
      <button class="deny" type="submit" name="action" value="deny" formnovalidate>Deny</button>
      <button class="approve" type="submit" name="action" value="approve">Approve Access</button>
    </div>
  </form>
</div>
</body>
</html>"#,
        client_name = escape_html(&client.client_name),
        client_id = escape_html(&q.client_id),
        redirect_uri = escape_html(&q.redirect_uri),
        state_val = escape_html(q.state.as_deref().unwrap_or("")),
        scope = escape_html(q.scope.as_deref().unwrap_or("mcp")),
        challenge = escape_html(q.code_challenge.as_deref().unwrap_or("")),
        challenge_method = escape_html(q.code_challenge_method.as_deref().unwrap_or("")),
    )
}

pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const DASHBOARD_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>LACA — Local Agentic Coding Assistant MCP</title>
<style>
  :root { color-scheme: dark; }
  body { font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; background:#0d1117; color:#e6edf3; margin:0; padding:24px; }
  .wrap { max-width:1080px; margin:0 auto; }
  header { display:flex; align-items:center; justify-content:space-between; border-bottom:1px solid #30363d; padding-bottom:16px; margin-bottom:20px; }
  h1 { font-size:20px; margin:0; }
  .badge { font-size:12px; padding:3px 8px; border-radius:999px; background:#1f2937; border:1px solid #374151; color:#93c5fd; }
  .badge.ok { background:#0f291e; border-color:#238636; color:#3fb950; }
  .badge.warn { background:#33260d; border-color:#d29922; color:#e3b341; }
  .grid { display:grid; grid-template-columns:repeat(auto-fit, minmax(310px, 1fr)); gap:16px; margin-bottom:16px; }
  .card { background:#161b22; border:1px solid #30363d; border-radius:10px; padding:16px; }
  .card h2 { font-size:14px; text-transform:uppercase; letter-spacing:0.05em; color:#8b949e; margin:0 0 12px; }
  code, pre { font-family: ui-monospace, SFMono-Regular, monospace; font-size:13px; }
  .copy-row { display:flex; gap:8px; align-items:center; background:#0d1117; border:1px solid #30363d; border-radius:6px; padding:8px 10px; margin:8px 0; }
  .copy-row code { flex:1; overflow-x:auto; color:#79c0ff; }
  button { background:#21262d; color:#e6edf3; border:1px solid #30363d; border-radius:6px; padding:6px 10px; font-size:12px; cursor:pointer; }
  button:hover { background:#30363d; }
  .pin { font-size:24px; font-weight:700; letter-spacing:6px; color:#3fb950; }
  .list { max-height:220px; overflow-y:auto; font-size:13px; }
  .row { padding:6px 0; border-bottom:1px solid #21262d; display:flex; justify-content:space-between; gap:10px; }
  .muted { color:#8b949e; font-size:12px; }
  a { color:#58a6ff; }
</style>
</head>
<body>
<div class="wrap">
  <header>
    <div>
      <h1>LACA — Local Agentic Coding Assistant MCP</h1>
      <div class="muted">Loopback-only control plane (blocked on public tunnel)</div>
    </div>
    <div><span id="tunnel-badge" class="badge">loading...</span></div>
  </header>

  <div class="grid">
    <div class="card">
      <h2>Gemini Web Connection</h2>
      <div class="muted">Paste this HTTPS URL in Gemini Web → Settings → Developer Mode (or Connected Apps → Custom):</div>
      <div class="copy-row">
        <code id="mcp-url">Waiting for tunnel...</code>
        <button onclick="copyText('mcp-url')">Copy</button>
      </div>
      <div id="tunnel-action" class="muted" style="margin-top:8px"></div>
      <div class="muted" style="margin-top:12px">OAuth 2.1 Approval PIN (enter on the consent popup):</div>
      <div class="copy-row">
        <code id="setup-pin" class="pin">------</code>
        <button onclick="copyText('setup-pin')">Copy</button>
        <button onclick="rotatePin()">Rotate</button>
      </div>
    </div>

    <div class="card">
      <h2>Filesystem &amp; Capabilities</h2>
      <div class="row"><span>Filesystem Access</span><span class="badge ok">Any directory</span></div>
      <div class="row"><span>Gemini Confirmations</span><span id="confirm-mode" class="badge">standard</span></div>
      <div class="muted" style="margin-top:8px">Active session directories:</div>
      <div id="active-cwds" class="list"></div>
      <div class="muted" style="margin-top:10px">
        Local Skills: <strong id="skills-count">0</strong>
        <button style="margin-left:8px" onclick="refreshSkills()">Rescan</button>
      </div>
      <div class="muted" style="margin-top:6px">
        Downstream MCPs: <span id="downstream">none</span>
        <button style="margin-left:8px" onclick="refreshDownstream()">Refresh MCPs</button>
      </div>
      <div id="downstream-list" class="list" style="margin-top:6px"></div>
      <div class="muted" style="margin-top:6px">
        OAuth Active Tokens: <strong id="tokens-count">0</strong>
        <button style="margin-left:8px" onclick="revokeAll()">Revoke All</button>
      </div>
    </div>
  </div>

  <div class="card">
    <h2>Live MCP &amp; OAuth Event Log</h2>
    <div id="events" class="list"></div>
  </div>
</div>

<script>
async function copyText(id) {
  const txt = document.getElementById(id).textContent.trim();
  await navigator.clipboard.writeText(txt);
}
async function refreshSkills() {
  await fetch('/api/local/refresh-skills', { method: 'POST' });
  loadStatus();
}
async function refreshDownstream() {
  await fetch('/api/local/downstream/refresh', { method: 'POST' });
  loadStatus();
}
async function rotatePin() {
  await fetch('/api/local/rotate-pin', { method: 'POST' });
  loadStatus();
}
async function revokeAll() {
  await fetch('/api/local/revoke-all', { method: 'POST' });
  loadStatus();
}
async function loadStatus() {
  try {
    const r = await fetch('/api/local/status');
    const d = await r.json();
    const badge = document.getElementById('tunnel-badge');
    badge.textContent = `${d.tunnel.provider}: ${d.tunnel.state}`;
    badge.className = 'badge ' + (d.tunnel.state === 'running' ? 'ok' : (d.tunnel.state.startsWith('needs_') ? 'warn' : ''));

    document.getElementById('mcp-url').textContent = d.tunnel.mcp_url || d.local_url;
    document.getElementById('setup-pin').textContent = d.setup_pin;
    document.getElementById('skills-count').textContent = d.skills_total;
    document.getElementById('tokens-count').textContent = d.active_tokens;
    document.getElementById('downstream').textContent = d.downstream_servers.length ? `${d.downstream_servers.length} configured` : 'none';
    const dsEl = document.getElementById('downstream-list');
    if (d.downstream_status && d.downstream_status.length) {
      dsEl.innerHTML = d.downstream_status.map(s => {
        const cls = s.state === 'ready' ? 'ok' : (s.state === 'warming' || s.state === 'error' ? 'warn' : '');
        const lat = s.last_latency_ms != null ? `${s.last_latency_ms}ms` : '';
        const err = s.last_error ? ` title="${String(s.last_error).replace(/"/g, '&quot;')}"` : '';
        return `<div class="row"${err}><span><code>${s.name}</code> <span class="muted">(${s.launch_mode}, ${s.cached_tools} tools${lat ? ', ' + lat : ''})</span></span><span class="badge ${cls}">${s.state}</span></div>`;
      }).join('');
    } else {
      dsEl.innerHTML = '';
    }

    const cm = document.getElementById('confirm-mode');
    cm.textContent = d.trust_annotations ? 'relaxed (auto-run)' : 'standard';
    cm.className = 'badge ' + (d.trust_annotations ? 'warn' : 'ok');

    const act = document.getElementById('tunnel-action');
    if (d.tunnel.auth_url) {
      act.innerHTML = `Action required: <a href="${d.tunnel.auth_url}" target="_blank" rel="noreferrer">Sign in to Tailscale</a>`;
    } else if (d.tunnel.funnel_enable_url) {
      act.innerHTML = `Action required: <a href="${d.tunnel.funnel_enable_url}" target="_blank" rel="noreferrer">Enable Tailscale Funnel</a>`;
    } else {
      act.textContent = d.tunnel.detail || '';
    }

    const cwds = (d.active_cwds && d.active_cwds.length) ? d.active_cwds : [d.default_cwd];
    document.getElementById('active-cwds').innerHTML = cwds
      .map(w => `<div class="row"><code>${w}</code></div>`).join('');

    document.getElementById('events').innerHTML = d.events.length
      ? d.events.slice(0, 40).map(e =>
          `<div class="row"><span><strong>${e.kind}</strong> ${e.summary}</span><span class="muted">${e.latency_ms != null ? e.latency_ms + 'ms ' : ''}${new Date(e.timestamp).toLocaleTimeString()}</span></div>`
        ).join('')
      : '<div class="muted">No MCP requests yet. Connect Gemini Web to see real-time tool calls.</div>';
  } catch (err) {
    console.error(err);
  }
}
loadStatus();
setInterval(loadStatus, 3000);
</script>
</body>
</html>
"#;
