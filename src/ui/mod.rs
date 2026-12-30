use crate::mcp::http::AuthorizeQuery;
use crate::oauth::RegisteredClient;
use crate::security::is_strict_local_request;
use crate::state::AppState;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    pub since: Option<u64>,
    pub limit: Option<usize>,
}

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
    let token_counts = state.oauth.active_token_counts_by_client();
    let clients: Vec<Value> = state
        .oauth
        .list_clients()
        .into_iter()
        .map(|c| {
            let count = token_counts.get(&c.client_id).copied().unwrap_or(0);
            json!({
                "client_id": c.client_id,
                "client_name": c.client_name,
                "redirect_uris": c.redirect_uris,
                "token_endpoint_auth_method": c.token_endpoint_auth_method,
                "created_at": c.created_at,
                "active_tokens": count,
            })
        })
        .collect();
    let pin_snap = state.oauth.pin_snapshot();
    let static_creds = state.oauth.static_client_credentials();
    let events = state.recent_events();
    let tasks = state.bg_tasks.list();
    let update_interval = cfg.update.effective_check_interval_minutes();
    let update = crate::update::load_cached_update_info_with_interval(&state.data_dir, update_interval);
    let update_job = state.update_job.read().clone();
    let laca_tools_count = crate::tools::list_tool_definitions_for_config(
        cfg.security.trust_annotations,
        cfg.agent.enabled,
        cfg.agent.allow_cli_backends,
    )
    .len();
    let builtin_tools_count = crate::tools::tool_search::deferred_builtin_definitions(cfg.security.trust_annotations).len();
    let allowed_paths: Vec<Value> = state
        .guard
        .read()
        .allowed_paths()
        .iter()
        .map(|p| {
            let is_drive = p.parent().is_none();
            json!({
                "path": p.display().to_string(),
                "kind": if is_drive { "drive" } else { "directory" },
                "exists": p.is_dir(),
            })
        })
        .collect();
    let fs_access = if allowed_paths.is_empty() {
        "any_directory"
    } else {
        "restricted"
    };

    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "update": update,
        "update_job": update_job,
        "update_check_interval_minutes": update_interval,
        "install_channel": crate::update::current_install_channel().as_id(),
        "install_channel_label": crate::update::current_install_channel().label(),
        "laca_tools_count": laca_tools_count,
        "builtin_tools_count": builtin_tools_count,
        "server_name": cfg.server.server_name,
        "local_url": format!("http://{}:{}/mcp", cfg.server.host, cfg.server.port),
        "tunnel": tunnel,
        "setup_pin": pin_snap.pin,
        "pin_expires_at": pin_snap.expires_at.to_rfc3339(),
        "pin_remaining_ms": pin_snap.remaining_ms,
        "pin_interval_secs": pin_snap.interval_secs,
        "static_client": static_creds.map(|(id, secret)| json!({ "client_id": id, "client_secret": secret })),
        "active_tokens": state.oauth.active_token_count(),
        "oauth_clients": clients,
        "filesystem_access": fs_access,
        "allowed_paths": allowed_paths,
        "default_cwd": state.default_cwd.display().to_string(),
        "active_cwds": state.active_session_cwds(),
        "trust_annotations": cfg.security.trust_annotations,
        "agent_enabled": cfg.agent.enabled,
        "allow_cli_backends": cfg.agent.allow_cli_backends,
        "blocked_cli_binaries_count": crate::security::DEFAULT_BLOCKED_AGENT_CLIS.len() + cfg.agent.blocked_cli_binaries.len(),
        "shell": cfg.shell.default_shell,
        "skills_total": state.skills.read().all().len(),
        "skills": skills,
        "downstream_servers": state.downstream.configured_server_names(),
        "downstream_status": state.downstream.server_statuses(),
        "lsp": state.lsp.status_snapshot(&cfg.lsp),
        "tasks": tasks,
        "events": events,
    }))
    .into_response()
}


#[derive(Debug, Deserialize)]
pub struct ToolsQuery {
    pub server: Option<String>,
}

pub async fn api_local_tools(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ToolsQuery>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let catalog = crate::tools::build_tools_catalog(
        &state,
        "Streamable HTTP",
        q.server.as_deref(),
    );
    Json(catalog).into_response()
}

pub async fn api_update_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let cfg = state.config.read().clone();
    let interval = cfg.update.effective_check_interval_minutes();
    let info = crate::update::load_cached_update_info_with_interval(&state.data_dir, interval);
    let job = state.update_job.read().clone();
    Json(json!({
        "ok": true,
        "update": info,
        "update_job": job,
        "install_channel": crate::update::current_install_channel().as_id(),
        "install_channel_label": crate::update::current_install_channel().label(),
    }))
    .into_response()
}

pub async fn api_update_check(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let interval = state.config.read().update.effective_check_interval_minutes();
    let repo = crate::update::configured_repo();
    match crate::update::check_for_updates_now(&state.data_dir, &repo, interval, false).await {
        Ok(info) => {
            state.record_event(
                "update.check",
                format!(
                    "Checked GitHub Releases: current v{}, latest v{}{}",
                    info.current_version,
                    info.latest_version,
                    if info.update_available { " (update available)" } else { " (up to date)" }
                ),
                None,
                None,
                false,
            );
            Json(json!({ "ok": true, "update": info })).into_response()
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("{err:#}") })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateDismissRequest {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

pub async fn api_update_dismiss(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<UpdateDismissRequest>>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let interval = state.config.read().update.effective_check_interval_minutes();
    match crate::update::dismiss_update_version(
        &state.data_dir,
        req.version.as_deref(),
        req.clear,
        interval,
    ) {
        Ok(info) => Json(json!({ "ok": true, "update": info })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("{err:#}") })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateApplyRequest {
    #[serde(default)]
    pub auto_restart: Option<bool>,
    #[serde(default)]
    pub force_github: bool,
    #[serde(default)]
    pub target_version: Option<String>,
}

pub async fn api_update_apply(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<UpdateApplyRequest>>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let channel = crate::update::current_install_channel();
    let default_restart = req.force_github || channel == crate::update::InstallChannel::Standalone;
    let auto_restart = req.auto_restart.unwrap_or(default_restart);
    let source_label = if req.force_github { "github" } else { channel.as_id() };

    let initial_job = crate::update::UpdateJobStatus::new(
        channel,
        source_label,
        auto_restart,
        req.target_version.clone(),
    );
    {
        let mut slot = state.update_job.write();
        if let Some(ref cur) = *slot
            && cur.active
        {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "error": "An update job is already in progress.",
                    "update_job": cur,
                })),
            )
                .into_response();
        }
        *slot = Some(initial_job.clone());
    }

    state.record_event(
        "update.start",
        format!(
            "Self-update started (channel: {}, auto_restart: {})",
            source_label, auto_restart
        ),
        None,
        None,
        false,
    );

    let data_dir = state.data_dir.clone();
    let repo = crate::update::configured_repo();
    let job_slot = state.update_job.clone();
    let restart_requested = state.restart_requested.clone();
    let restart_notify = state.restart_notify.clone();
    let target_ver = req.target_version.clone();
    let force_gh = req.force_github;

    tokio::spawn(async move {
        crate::update::run_self_update_job(
            data_dir,
            repo,
            target_ver,
            force_gh,
            auto_restart,
            job_slot,
            restart_requested,
            restart_notify,
        )
        .await;
    });

    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "update_job": initial_job })),
    )
        .into_response()
}

pub async fn api_local_logs(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<LogsQuery>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let since = query.since.unwrap_or(0);
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let (entries, latest_seq) = state.logs.query(since, limit);
    Json(json!({
        "entries": entries,
        "latest_seq": latest_seq,
    }))
    .into_response()
}

pub async fn api_local_event_detail(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    match state.event_detail(id) {
        Some((event, detail)) => Json(json!({
            "ok": true,
            "event": event,
            "detail": detail,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": "Event not found or evicted from the 200-event buffer.",
            })),
        )
            .into_response(),
    }
}

pub async fn api_local_task_detail(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let Some(full) = state.bg_tasks.get_full_detail(&task_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": format!("Task '{task_id}' not found."),
            })),
        )
            .into_response();
    };

    let origin_event = full
        .summary
        .origin_event_id
        .and_then(|id| state.event_detail(id))
        .map(|(event, detail)| json!({ "event": event, "detail": detail }));

    let completion_event = full
        .summary
        .completion_event_id
        .and_then(|id| state.event_detail(id))
        .map(|(event, detail)| json!({ "event": event, "detail": detail }));

    let kind_str = format!("{:?}", full.summary.kind).to_ascii_lowercase();
    let status_str = format!("{:?}", full.summary.status).to_ascii_lowercase();
    let is_err = matches!(
        full.summary.status,
        crate::state::TaskStatus::Failed | crate::state::TaskStatus::Stopped
    );
    let latency_ms = full.summary.finished_at.map(|fin| {
        fin.signed_duration_since(full.summary.started_at)
            .num_milliseconds()
            .max(0) as u64
    });

    let req_payload = crate::state::AuditEventPayload::from_json(json!({
        "task_id": full.summary.task_id,
        "kind": kind_str,
        "description": full.summary.description,
        "status": status_str,
        "started_at": full.summary.started_at,
        "finished_at": full.summary.finished_at,
        "exit_code": full.summary.exit_code,
        "origin_event_id": full.summary.origin_event_id,
        "completion_event_id": full.summary.completion_event_id,
    }));
    let resp_payload = crate::state::AuditEventPayload::from_json(json!({
        "task_id": full.summary.task_id,
        "status": status_str,
        "exit_code": full.summary.exit_code,
        "total_lines": full.summary.total_lines,
        "output_truncated": full.output_truncated,
        "final_result": full.final_result,
        "output_lines": full.output_lines,
    }));

    let live_task = json!({
        "event": {
            "id": full.summary.completion_event_id.or(full.summary.origin_event_id).unwrap_or(0),
            "timestamp": full.summary.finished_at.unwrap_or(full.summary.started_at),
            "kind": format!("task.{kind_str}"),
            "summary": format!("{} ({}): {}", full.summary.task_id, status_str, full.summary.description),
            "client_ua": null,
            "latency_ms": latency_ms,
            "is_error": is_err,
            "has_detail": true,
        },
        "detail": {
            "method": format!("task.{kind_str}"),
            "tool_name": full.summary.task_id,
            "session_id": null,
            "request": req_payload,
            "response": resp_payload,
        }
    });

    Json(json!({
        "ok": true,
        "task": full.summary,
        "origin_event": origin_event,
        "completion_event": completion_event,
        "live_task": live_task,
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
        Ok(_) => {
            let snap = state.oauth.pin_snapshot();
            Json(json!({
                "ok": true,
                "setup_pin": snap.pin,
                "pin_expires_at": snap.expires_at.to_rfc3339(),
                "pin_remaining_ms": snap.remaining_ms,
                "pin_interval_secs": snap.interval_secs,
            }))
            .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct RevokeClientRequest {
    pub client_id: String,
}

pub async fn api_revoke_client(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RevokeClientRequest>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let client_id = req.client_id.trim();
    if client_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "client_id is required" })),
        )
            .into_response();
    }
    match state.oauth.revoke_client_tokens(client_id) {
        Ok(revoked) => {
            state.record_event(
                "oauth.admin",
                format!("revoked {revoked} token(s) for client {client_id}"),
                None,
                None,
                false,
            );
            Json(json!({
                "ok": true,
                "client_id": client_id,
                "revoked_tokens": revoked,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct DownstreamActionRequest {
    pub server: String,
    pub action: String,
}

pub async fn api_downstream_action(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<DownstreamActionRequest>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let server = req.server.trim();
    let action = req.action.trim().to_ascii_lowercase();
    if server.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "server is required" })),
        )
            .into_response();
    }

    let result: anyhow::Result<Option<usize>> = match action.as_str() {
        "start" => state.downstream.start_server(server).await.map(Some),
        "stop" => state.downstream.stop_server(server).await.map(|()| None),
        "restart" => state.downstream.restart_server(server).await.map(Some),
        "enable" => state.downstream.set_server_enabled(server, true).await,
        "disable" => state.downstream.set_server_enabled(server, false).await,
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("unsupported action '{other}'") })),
            )
                .into_response();
        }
    };

    match result {
        Ok(tools) => {
            let msg = match tools {
                Some(n) => format!("downstream MCP '{server}': {action} ok ({n} tools)"),
                None => format!("downstream MCP '{server}': {action} ok"),
            };
            state.record_event("downstream.admin", msg, None, None, false);
            Json(json!({
                "ok": true,
                "server": server,
                "action": action,
                "tools": tools,
                "downstream_status": state.downstream.server_statuses(),
            }))
            .into_response()
        }
        Err(e) => {
            let err_msg = format!("{e:#}");
            state.record_event(
                "downstream.admin",
                format!("downstream MCP '{server}': {action} failed: {err_msg}"),
                None,
                None,
                true,
            );
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "server": server,
                    "action": action,
                    "error": err_msg,
                    "downstream_status": state.downstream.server_statuses(),
                })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AgentPolicyRequest {
    pub enabled: Option<bool>,
    pub allow_cli_backends: Option<bool>,
}

pub async fn api_agent_policy(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<AgentPolicyRequest>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    if req.enabled.is_none() && req.allow_cli_backends.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Provide `enabled` and/or `allow_cli_backends`." })),
        )
            .into_response();
    }

    let updated = {
        let mut cfg = state.config.write();
        if let Some(en) = req.enabled {
            cfg.agent.enabled = en;
        }
        if let Some(allow_cli) = req.allow_cli_backends {
            cfg.agent.allow_cli_backends = allow_cli;
        }
        cfg.clone()
    };

    if let Err(e) = updated.save(&state.data_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Failed saving config.toml: {e:#}") })),
        )
            .into_response();
    }

    let msg = format!(
        "agent policy updated: enabled={}, allow_cli_backends={}",
        updated.agent.enabled, updated.agent.allow_cli_backends
    );
    state.record_event("agent.policy", msg, None, None, false);

    Json(json!({
        "ok": true,
        "agent_enabled": updated.agent.enabled,
        "allow_cli_backends": updated.agent.allow_cli_backends,
        "blocked_cli_binaries": updated.agent.blocked_cli_binaries,
        "blocked_cli_binaries_count": crate::security::DEFAULT_BLOCKED_AGENT_CLIS.len() + updated.agent.blocked_cli_binaries.len(),
    }))
    .into_response()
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
    let _ = state.oauth.rotate_pin();
    let snap = state.oauth.pin_snapshot();
    state.record_event(
        "oauth.admin",
        format!("revoked {revoked} token(s) and rotated setup PIN"),
        None,
        None,
        false,
    );
    Json(json!({
        "ok": true,
        "revoked_tokens": revoked,
        "setup_pin": snap.pin,
        "pin_expires_at": snap.expires_at.to_rfc3339(),
        "pin_remaining_ms": snap.remaining_ms,
        "pin_interval_secs": snap.interval_secs,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct ManageScopesRequest {
    pub action: String,
    pub path: Option<String>,
    pub paths: Option<Vec<String>>,
}

fn scope_paths_equal(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.trim()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(b.trim().replace('/', "\\").trim_end_matches('\\'))
    } else {
        a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
    }
}

pub async fn api_manage_scopes(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ManageScopesRequest>,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }

    let action = req.action.trim().to_ascii_lowercase();
    let mut updated_paths: Vec<String> = state.config.read().security.allowed_paths.clone();

    match action.as_str() {
        "add" => {
            let raw = req.path.as_deref().unwrap_or("").trim();
            if raw.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "Path must not be empty." })),
                )
                    .into_response();
            }
            let normalized = crate::security::normalize_scope_path(raw);
            if !normalized.is_dir() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": format!("Directory or drive '{}' does not exist.", normalized.display())
                    })),
                )
                    .into_response();
            }
            let norm_str = normalized.display().to_string();
            if !updated_paths
                .iter()
                .any(|existing| scope_paths_equal(existing, &norm_str))
            {
                updated_paths.push(norm_str.clone());
            }
            state.record_event(
                "security.scopes",
                format!("granted scope {norm_str}"),
                None,
                None,
                false,
            );
        }
        "remove" => {
            let raw = req.path.as_deref().unwrap_or("").trim();
            if raw.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "Path must not be empty." })),
                )
                    .into_response();
            }
            let normalized = crate::security::normalize_scope_path(raw)
                .display()
                .to_string();
            updated_paths.retain(|existing| {
                !scope_paths_equal(existing, raw) && !scope_paths_equal(existing, &normalized)
            });
            state.record_event(
                "security.scopes",
                format!("removed scope {normalized}"),
                None,
                None,
                false,
            );
        }
        "clear" => {
            updated_paths.clear();
            state.record_event(
                "security.scopes",
                "cleared all scopes (full local access granted)",
                None,
                None,
                false,
            );
        }
        "set" => {
            let incoming = req.paths.unwrap_or_default();
            let mut next = Vec::new();
            for raw in incoming {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let normalized = crate::security::normalize_scope_path(trimmed);
                if !normalized.is_dir() {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "ok": false,
                            "error": format!("Directory or drive '{}' does not exist.", normalized.display())
                        })),
                    )
                        .into_response();
                }
                let norm_str = normalized.display().to_string();
                if !next.iter().any(|e: &String| scope_paths_equal(e, &norm_str)) {
                    next.push(norm_str);
                }
            }
            updated_paths = next;
            state.record_event(
                "security.scopes",
                format!("updated granted scopes ({} item(s))", updated_paths.len()),
                None,
                None,
                false,
            );
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "Unsupported action (use add, remove, clear, or set)." })),
            )
                .into_response();
        }
    }

    {
        let mut cfg = state.config.write();
        cfg.security.allowed_paths = updated_paths.clone();
        if let Err(err) = cfg.save(&state.data_dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("Failed saving config.toml: {err}") })),
            )
                .into_response();
        }
    }
    state.guard.write().set_allowed_paths(&updated_paths);
    state.snap_all_sessions_to_allowed();

    Json(json!({
        "ok": true,
        "allowed_paths": updated_paths,
        "filesystem_access": if updated_paths.is_empty() { "any_directory" } else { "restricted" }
    }))
    .into_response()
}

fn detect_os_drives() -> Vec<(String, std::path::PathBuf)> {
    let mut drives = Vec::new();
    #[cfg(windows)]
    {
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            let p = std::path::PathBuf::from(&root);
            if p.is_dir() {
                drives.push((format!("Drive {}:", letter as char), p));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        drives.push(("Root /".to_string(), std::path::PathBuf::from("/")));
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && let Some(name) = p.file_name().and_then(|n| n.to_str())
                {
                    drives.push((format!("Volume {name}"), p));
                }
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        drives.push(("Root /".to_string(), std::path::PathBuf::from("/")));
        for base in ["/mnt", "/media"] {
            if let Ok(entries) = std::fs::read_dir(base) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir()
                        && let Some(name) = p.file_name().and_then(|n| n.to_str())
                    {
                        drives.push((format!("{base}/{name}"), p));
                    }
                }
            }
        }
    }
    drives
}

pub async fn api_fs_roots(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    let guard = state.guard.read();
    let granted_exact = |p: &std::path::Path| -> bool {
        let s = p.display().to_string();
        guard
            .allowed_paths()
            .iter()
            .any(|g| scope_paths_equal(&g.display().to_string(), &s))
    };

    let drives: Vec<Value> = detect_os_drives()
        .into_iter()
        .map(|(label, path)| {
            json!({
                "label": label,
                "path": path.display().to_string(),
                "kind": "drive",
                "granted": granted_exact(&path),
            })
        })
        .collect();

    let mut anchors = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let canon = dunce::canonicalize(&home).unwrap_or(home);
        anchors.push(json!({
            "label": "Home",
            "path": canon.display().to_string(),
            "kind": "anchor",
            "granted": granted_exact(&canon),
        }));
    }
    anchors.push(json!({
        "label": "Launch CWD",
        "path": state.default_cwd.display().to_string(),
        "kind": "anchor",
        "granted": granted_exact(&state.default_cwd),
    }));

    Json(json!({
        "drives": drives,
        "anchors": anchors,
    }))
    .into_response()
}

struct PickDialogGuard;

impl Drop for PickDialogGuard {
    fn drop(&mut self) {
        PICK_DIALOG_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
    }
}

static PICK_DIALOG_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

async fn run_native_folder_picker() -> Result<Option<String>, String> {
    let timeout = std::time::Duration::from_secs(120);

    #[cfg(windows)]
    {
        let script = concat!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; ",
            "Add-Type -AssemblyName System.Windows.Forms; ",
            "$owner = New-Object System.Windows.Forms.Form; ",
            "$owner.TopMost = $true; ",
            "$owner.StartPosition = 'CenterScreen'; ",
            "$owner.Width = 0; $owner.Height = 0; ",
            "$dlg = New-Object System.Windows.Forms.FolderBrowserDialog; ",
            "$dlg.Description = 'Select a folder or drive to grant to LACA'; ",
            "$dlg.RootFolder = [System.Environment+SpecialFolder]::MyComputer; ",
            "$dlg.ShowNewFolderButton = $false; ",
            "try { ",
            "if ($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) { ",
            "[Console]::Write($dlg.SelectedPath) ",
            "} ",
            "} finally { $dlg.Dispose(); $owner.Dispose() }"
        );
        let mut cmd = tokio::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .creation_flags(0x0800_0000);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| "Folder picker timed out after 120s.".to_string())?
            .map_err(|e| format!("Failed launching Windows folder picker: {e}"))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "Windows folder picker exited with an error.".to_string()
            } else {
                err
            });
        }
        let chosen = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Ok(if chosen.is_empty() { None } else { Some(chosen) });
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = tokio::process::Command::new("osascript");
        cmd.args([
            "-e",
            r#"POSIX path of (choose folder with prompt "Select a folder to grant to LACA")"#,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| "Folder picker timed out after 120s.".to_string())?
            .map_err(|e| format!("Failed launching macOS folder picker: {e}"))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            if err.contains("(-128)") || err.to_ascii_lowercase().contains("cancel") {
                return Ok(None);
            }
            return Err(err.trim().to_string());
        }
        let chosen = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Ok(if chosen.is_empty() { None } else { Some(chosen) });
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let candidates: &[(&str, &[&str])] = &[
            (
                "zenity",
                &[
                    "--file-selection",
                    "--directory",
                    "--title=Select a folder to grant to LACA",
                ],
            ),
            (
                "kdialog",
                &[
                    "--getexistingdirectory",
                    ".",
                    "--title",
                    "Select a folder to grant to LACA",
                ],
            ),
        ];
        let mut saw_tool = false;
        for (bin, args) in candidates {
            let mut cmd = tokio::process::Command::new(bin);
            cmd.args(*args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let out_res = match tokio::time::timeout(timeout, cmd.output()).await {
                Ok(Ok(o)) => o,
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(Err(e)) => return Err(format!("Failed launching {bin}: {e}")),
                Err(_) => return Err("Folder picker timed out after 120s.".to_string()),
            };
            saw_tool = true;
            if out_res.status.success() {
                let chosen = String::from_utf8_lossy(&out_res.stdout).trim().to_string();
                return Ok(if chosen.is_empty() { None } else { Some(chosen) });
            }
            if out_res.status.code() == Some(1) {
                return Ok(None);
            }
            let err = String::from_utf8_lossy(&out_res.stderr).trim().to_string();
            if !err.is_empty() {
                return Err(format!("{bin} failed: {err}"));
            }
        }
        if !saw_tool {
            return Err("No native Linux folder picker found (install `zenity` or `kdialog`, or enter the path manually).".to_string());
        }
        return Ok(None);
    }

    #[allow(unreachable_code)]
    Err("Native folder picker is not supported on this OS.".to_string())
}

pub async fn api_fs_pick(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_loopback(peer, &headers) {
        return r;
    }
    if PICK_DIALOG_ACTIVE
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": "A folder picker dialog is already open." })),
        )
            .into_response();
    }
    let _guard = PickDialogGuard;

    match run_native_folder_picker().await {
        Ok(Some(path)) => Json(json!({
            "ok": true,
            "cancelled": false,
            "path": path,
        }))
        .into_response(),
        Ok(None) => Json(json!({
            "ok": true,
            "cancelled": true,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

const BRAND_MARK_SVG: &str = r#"<svg width="24" height="24" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true"><path d="M4 4H10V14H20V20H4V4Z" fill="currentColor"/><rect x="14" y="4" width="6" height="6" fill="currentColor"/></svg>"#;

const SHARED_STYLES: &str = r#"
@font-face {
  font-family: 'Space Grotesk Fallback';
  src: local('Segoe UI'), local('Arial'), local('Helvetica Neue');
  size-adjust: 102%;
  ascent-override: 96%;
  descent-override: 24%;
  line-gap-override: 0%;
}
@font-face {
  font-family: 'JetBrains Mono Fallback';
  src: local('Consolas'), local('Menlo'), local('Courier New');
  size-adjust: 98%;
  ascent-override: 98%;
  descent-override: 26%;
  line-gap-override: 0%;
}

:root {
  color-scheme: dark;
  --bg: #0f0f0f;
  --bg-panel: #151515;
  --bg-panel-hover: #1b1b1b;
  --bg-inset: #0a0a0a;
  --line: #272727;
  --line-strong: #404040;
  --fg: #f3f2ed;
  --fg-muted: #a3a29c;
  --fg-dim: #7b7a74;
  --accent: #ff7a1a;
  --accent-hover: #ff8f3d;
  --accent-ink: #0f0f0f;
  --ok: #4ade80;
  --ok-bg: #0d2114;
  --ok-line: #1f5c35;
  --warn: #fbbf24;
  --warn-bg: #241b09;
  --warn-line: #664911;
  --err: #f87171;
  --err-bg: #261010;
  --err-line: #6e2626;
  --font-sans: 'Space Grotesk', 'Space Grotesk Fallback', ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif;
  --font-mono: 'JetBrains Mono', 'JetBrains Mono Fallback', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  --ease-out: cubic-bezier(0.23, 1, 0.32, 1);
}

*, *::before, *::after { box-sizing: border-box; }
::selection { background: var(--accent); color: var(--accent-ink); }

html {
  scrollbar-gutter: stable;
  -webkit-tap-highlight-color: transparent;
  -webkit-text-size-adjust: 100%;
}

html, body {
  margin: 0;
  padding: 0;
  background: var(--bg);
  color: var(--fg);
  font-family: var(--font-sans);
  font-size: 14px;
  line-height: 1.5;
  -webkit-font-smoothing: antialiased;
}

body {
  min-height: 100dvh;
  overflow-x: clip;
  scrollbar-color: var(--line-strong) var(--bg);
  scrollbar-width: thin;
}

::-webkit-scrollbar { width: 8px; height: 8px; }
::-webkit-scrollbar-track { background: var(--bg-inset); }
::-webkit-scrollbar-thumb { background: var(--line-strong); }
::-webkit-scrollbar-thumb:hover { background: #5a5a5a; }

:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

a {
  color: var(--accent);
  text-decoration: none;
  text-underline-offset: 3px;
  touch-action: manipulation;
}
@media (hover: hover) and (pointer: fine) {
  a:hover { text-decoration: underline; }
}

code, pre, .mono {
  font-family: var(--font-mono);
  font-variant-numeric: tabular-nums;
}

.tabular { font-variant-numeric: tabular-nums; }

.brand {
  display: inline-flex;
  align-items: center;
  gap: 12px;
  text-decoration: none;
  color: var(--fg);
}
.brand-tile {
  width: 40px;
  height: 40px;
  background: var(--accent);
  color: var(--accent-ink);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.brand-text {
  display: flex;
  flex-direction: column;
  line-height: 1.05;
}
.brand-name {
  font-weight: 700;
  font-size: 16px;
  letter-spacing: 0.08em;
}
.brand-sub {
  font-family: var(--font-mono);
  font-size: 10px;
  letter-spacing: 0.14em;
  color: var(--fg-muted);
  text-transform: uppercase;
  margin-top: 3px;
}

.btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  min-height: 38px;
  padding: 0 14px;
  background: var(--bg-panel);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  touch-action: manipulation;
  user-select: none;
  -webkit-user-select: none;
  -webkit-touch-callout: none;
  transition: background 140ms ease, border-color 140ms ease, color 140ms ease, transform 140ms var(--ease-out);
}
@media (hover: hover) and (pointer: fine) {
  .btn:hover { background: var(--bg-panel-hover); border-color: var(--fg-muted); }
}
.btn:active { transform: scale(0.97); }
.btn:disabled { opacity: 0.5; cursor: not-allowed; transform: none; }

.btn-primary {
  background: var(--fg);
  color: var(--bg);
  border-color: var(--fg);
}
@media (hover: hover) and (pointer: fine) {
  .btn-primary:hover {
    background: #ffffff;
    border-color: #ffffff;
  }
}

.btn-accent {
  background: var(--accent);
  color: var(--accent-ink);
  border-color: var(--accent);
}
@media (hover: hover) and (pointer: fine) {
  .btn-accent:hover {
    background: var(--accent-hover);
    border-color: var(--accent-hover);
  }
}

.btn-danger {
  background: var(--err-bg);
  color: var(--err);
  border-color: var(--err-line);
}
@media (hover: hover) and (pointer: fine) {
  .btn-danger:hover {
    background: #361414;
    border-color: var(--err);
  }
}

.tag {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border: 1px solid var(--line-strong);
  background: var(--bg-inset);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  white-space: nowrap;
}
.tag::before {
  content: '';
  width: 6px;
  height: 6px;
  background: currentColor;
  flex-shrink: 0;
}
.tag.ok { color: var(--ok); background: var(--ok-bg); border-color: var(--ok-line); }
.tag.warn { color: var(--warn); background: var(--warn-bg); border-color: var(--warn-line); }
.tag.err { color: var(--err); background: var(--err-bg); border-color: var(--err-line); }
.tag.accent { color: var(--accent); background: #211307; border-color: #6b330c; }
.tag.plain::before { display: none; }

.tick-frame {
  position: relative;
}
.tick-frame::before,
.tick-frame::after {
  content: '';
  position: absolute;
  width: 6px;
  height: 6px;
  background: var(--accent);
  pointer-events: none;
}
.tick-frame::before { top: -1px; left: -1px; }
.tick-frame::after { bottom: -1px; right: -1px; }

.sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}

@media (max-width: 768px) {
  .tunnel-note-row { flex-direction: column; }
  .btn-logs-trigger { width: 100%; min-height: 44px; }
  .modal.modal-logs { height: 92vh; }
  .modal.modal-event { height: 92vh; }
  .event-tab-btn { min-height: 44px; padding: 0 10px; }
  .event-json-chip { min-height: 32px; padding: 0 8px; }
  .logs-header, .logs-toolbar, .logs-footer { padding: 12px; }
  .logs-search { max-width: none; width: 100%; min-height: 44px; }
  .chip-btn { min-height: 44px; padding: 0 12px; }
  .log-row { grid-template-columns: 62px 50px 1fr; gap: 6px; padding: 6px 12px; }
  .log-seq, .log-src { display: none; }
  .log-msg { grid-column: 1 / -1; }
  .btn { min-height: 44px; padding: 0 16px; }
}
@media (prefers-reduced-motion: reduce) {
  .btn:active { transform: none !important; }
  .btn { transition-duration: 120ms !important; }
}
"#;

const FAVICON_LINK: &str = r#"<link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' fill='%23ff7a1a'/%3E%3Cpath d='M6 6H14V18H26V26H6V6Z' fill='%230f0f0f'/%3E%3Crect x='18' y='6' width='8' height='8' fill='%230f0f0f'/%3E%3C/svg%3E" />"#;

const GOOGLE_FONTS_LINK: &str = r#"<link rel="preconnect" href="https://fonts.googleapis.com" />
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin />
<link href="https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;500;600;700&family=Space+Grotesk:wght@400;500;600;700&display=swap" rel="stylesheet" />"#;

pub fn render_consent_page(
    state: &AppState,
    client: &RegisteredClient,
    q: &AuthorizeQuery,
    error: Option<&str>,
) -> String {
    let default_cwd = escape_html(&state.default_cwd.display().to_string());
    let allowed_list: Vec<String> = state
        .guard
        .read()
        .allowed_paths()
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    let (fs_spec_class, fs_spec_text) = if allowed_list.is_empty() {
        (
            "warn",
            "Full local machine access (any directory)".to_string(),
        )
    } else {
        (
            "ok",
            format!(
                "Restricted to {} granted scope(s): {}",
                allowed_list.len(),
                escape_html(&allowed_list.join(", "))
            ),
        )
    };
    let err_banner = error
        .map(|e| {
            format!(
                r#"<div class="alert-err" role="alert"><span class="alert-code">ERR.AUTH</span><span>{}</span></div>"#,
                escape_html(e)
            )
        })
        .unwrap_or_default();

    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover,interactive-widget=resizes-content" />
<meta name="theme-color" content="#0a0a0a" />
<meta name="color-scheme" content="dark" />
<title>Authorize Connection | LACA MCP</title>
{favicon}
{fonts}
<style>
{styles}
body {{
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 24px 16px;
  background-image: radial-gradient(rgba(255,255,255,0.06) 1px, transparent 1px);
  background-size: 28px 28px;
}}
.shell {{
  width: 100%;
  max-width: 580px;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
}}
.shell-head {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 12px;
  padding: 16px 20px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
}}
.shell-body {{
  padding: 20px 24px 20px;
}}
h1 {{
  font-size: clamp(22px, 3.6vw, 28px);
  font-weight: 700;
  letter-spacing: -0.025em;
  line-height: 1.1;
  margin: 0 0 8px;
}}
.lead {{
  color: var(--fg-muted);
  font-size: 13px;
  margin: 0 0 16px;
  max-width: 52ch;
}}
.lead strong {{ color: var(--fg); font-weight: 600; }}
.alert-err {{
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 12px 14px;
  background: var(--err-bg);
  border: 1px solid var(--err-line);
  color: #fecaca;
  font-size: 13px;
  margin-bottom: 18px;
}}
.alert-code {{
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.08em;
  color: var(--err);
  flex-shrink: 0;
  padding-top: 1px;
}}
.spec-grid {{
  border: 1px solid var(--line);
  background: var(--bg-inset);
  margin: 0 0 16px;
}}
.spec-row {{
  display: grid;
  grid-template-columns: 140px 1fr;
  gap: 12px;
  padding: 8px 14px;
  border-bottom: 1px solid var(--line);
  align-items: baseline;
}}
.spec-row:last-child {{ border-bottom: 0; }}
.spec-key {{
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-muted);
}}
.spec-val {{
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--fg);
  overflow-wrap: anywhere;
  min-width: 0;
}}
.spec-val.warn {{ color: var(--warn); }}
.spec-val.ok {{ color: var(--ok); }}
.field-label {{
  display: block;
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg);
  margin-bottom: 8px;
}}
.field-hint {{
  display: block;
  font-size: 12px;
  color: var(--fg-muted);
  margin-bottom: 10px;
}}
.pin-field {{
  position: relative;
  display: flex;
  align-items: stretch;
}}
.pin-input {{
  width: 100%;
  min-height: 56px;
  padding: 12px 52px;
  background: var(--bg-inset);
  color: var(--accent);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: clamp(22px, 6vw, 28px);
  font-weight: 700;
  letter-spacing: 0.3em;
  text-align: center;
  caret-color: var(--accent);
  transition: border-color 140ms ease;
}}
.pin-eye {{
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  width: 48px;
  background: transparent;
  color: var(--fg-muted);
  border: 0;
  border-left: 1px solid var(--line);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  touch-action: manipulation;
}}
@media (hover: hover) and (pointer: fine) {{
  .pin-eye:hover {{ color: var(--fg); background: var(--bg-panel-hover); }}
}}
.pin-eye[aria-pressed="true"] {{ color: var(--accent); }}
.pin-input::placeholder {{ color: #696861; letter-spacing: 0.3em; }}
.pin-input:focus {{ border-color: var(--accent); outline: none; }}
.actions {{
  display: grid;
  grid-template-columns: 1fr 1.4fr;
  gap: 12px;
  margin-top: 22px;
}}
.actions .btn {{ min-height: 46px; }}
.shell-foot {{
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 12px 20px;
  border-top: 1px solid var(--line);
  background: var(--bg-inset);
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}}
@media (max-width: 520px) {{
  .spec-row {{ grid-template-columns: 1fr; gap: 4px; }}
  .actions {{ grid-template-columns: 1fr; }}
  .shell-body {{ padding: 20px 16px; }}
}}
</style>
</head>
<body>
<main class="shell tick-frame">
  <div class="shell-head">
    <div class="brand">
      <span class="brand-tile">{brand_svg}</span>
      <span class="brand-text">
        <span class="brand-name">LACA</span>
        <span class="brand-sub">OAuth 2.1 Consent</span>
      </span>
    </div>
    <span class="tag accent">PKCE S256</span>
  </div>
  <div class="shell-body">
    <h1>Authorize local MCP access</h1>
    <p class="lead"><strong dir="auto">{client_name}</strong> requests permission to connect to your local LACA coding assistant server over OAuth 2.1.</p>
    {err_banner}
    <div class="spec-grid">
      <div class="spec-row">
        <span class="spec-key">Client ID</span>
        <span class="spec-val">{client_id}</span>
      </div>
      <div class="spec-row">
        <span class="spec-key">Redirect URI</span>
        <span class="spec-val">{redirect_uri}</span>
      </div>
      <div class="spec-row">
        <span class="spec-key">Scope</span>
        <span class="spec-val">{scope}</span>
      </div>
      <div class="spec-row">
        <span class="spec-key">Filesystem</span>
        <span class="spec-val {fs_spec_class}">{fs_spec_text}</span>
      </div>
      <div class="spec-row">
        <span class="spec-key">Starting CWD</span>
        <span class="spec-val">{default_cwd}</span>
      </div>
    </div>
    <form method="POST" action="/oauth/authorize">
      <input type="hidden" name="client_id" value="{client_id}" />
      <input type="hidden" name="redirect_uri" value="{redirect_uri}" />
      <input type="hidden" name="state" value="{state_val}" />
      <input type="hidden" name="scope" value="{scope}" />
      <input type="hidden" name="code_challenge" value="{challenge}" />
      <input type="hidden" name="code_challenge_method" value="{challenge_method}" />
      <label class="field-label" for="pin">6-Digit Approval PIN</label>
      <span class="field-hint">Copy this PIN from your terminal output or localhost control plane. PIN auto-rotates every 30s.</span>
      <div class="pin-field">
        <input class="pin-input" id="pin" name="pin" type="password" inputmode="numeric" maxlength="6" pattern="[0-9]{{6}}" autocomplete="one-time-code" autocapitalize="none" autocorrect="off" spellcheck="false" enterkeyhint="done" placeholder="••••••" required autofocus />
        <button class="pin-eye" type="button" id="btn-toggle-pin" aria-label="Show Approval PIN" aria-pressed="false" title="Show Approval PIN">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>
        </button>
      </div>
      <div class="actions">
        <button class="btn" type="submit" name="action" value="deny" formnovalidate>Deny Request</button>
        <button class="btn btn-primary" type="submit" name="action" value="approve">Approve Access</button>
      </div>
    </form>
  </div>
  <div class="shell-foot">
    <span>SEC.GATE // LOOPBACK PIN</span>
    <span>V{version}</span>
  </div>
</main>
<script>
(function() {{
  var pin = document.getElementById('pin');
  var tog = document.getElementById('btn-toggle-pin');
  var showSvg = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>';
  var hideSvg = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M17.94 17.94A10.94 10.94 0 0 1 12 19c-6.5 0-10-7-10-7a21.8 21.8 0 0 1 5.06-5.94"/><path d="M9.9 4.24A10.94 10.94 0 0 1 12 5c6.5 0 10 7 10 7a21.8 21.8 0 0 1-2.16 3.19"/><path d="M14.12 14.12a3 3 0 1 1-4.24-4.24"/><line x1="2" y1="2" x2="22" y2="22"/></svg>';
  if (pin && tog) {{
    tog.addEventListener('click', function() {{
      var showing = pin.type === 'text';
      pin.type = showing ? 'password' : 'text';
      tog.setAttribute('aria-pressed', showing ? 'false' : 'true');
      tog.setAttribute('aria-label', showing ? 'Show Approval PIN' : 'Hide Approval PIN');
      tog.title = showing ? 'Show Approval PIN' : 'Hide Approval PIN';
      tog.innerHTML = showing ? showSvg : hideSvg;
    }});
  }}
  if (!pin) return;
  pin.addEventListener('input', function() {{
    var cleaned = pin.value.replace(/\D/g, '').slice(0, 6);
    if (pin.value !== cleaned) pin.value = cleaned;
  }});
  pin.addEventListener('paste', function(e) {{
    var text = (e.clipboardData || window.clipboardData).getData('text') || '';
    var cleaned = text.replace(/\D/g, '').slice(0, 6);
    if (cleaned) {{
      e.preventDefault();
      pin.value = cleaned;
    }}
  }});
}})();

</script>
</body>
</html>"##,
        favicon = FAVICON_LINK,
        fonts = GOOGLE_FONTS_LINK,
        styles = SHARED_STYLES,
        brand_svg = BRAND_MARK_SVG,
        client_name = escape_html(&client.client_name),
        client_id = escape_html(&q.client_id),
        redirect_uri = escape_html(&q.redirect_uri),
        state_val = escape_html(q.state.as_deref().unwrap_or("")),
        scope = escape_html(q.scope.as_deref().unwrap_or("mcp")),
        challenge = escape_html(q.code_challenge.as_deref().unwrap_or("")),
        challenge_method = escape_html(q.code_challenge_method.as_deref().unwrap_or("")),
        version = env!("CARGO_PKG_VERSION"),
    )
}

pub fn render_error_page(code: &str, title: &str, message: &str) -> String {
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover,interactive-widget=resizes-content" />
<meta name="theme-color" content="#0a0a0a" />
<meta name="color-scheme" content="dark" />
<title>{title} | LACA MCP</title>
{favicon}
{fonts}
<style>
{styles}
body {{
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px 16px;
  background-image: radial-gradient(rgba(255,255,255,0.05) 1px, transparent 1px);
  background-size: 28px 28px;
}}
.err-card {{
  width: 100%;
  max-width: 520px;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
}}
.err-head {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 12px;
  padding: 16px 20px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
}}
.err-body {{
  padding: 28px 24px;
}}
.err-status {{
  font-family: var(--font-mono);
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.1em;
  color: var(--err);
  margin-bottom: 10px;
}}
h1 {{
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.02em;
  margin: 0 0 12px;
  line-height: 1.15;
}}
p {{
  color: var(--fg-muted);
  margin: 0 0 22px;
  font-size: 14px;
  overflow-wrap: anywhere;
}}
code {{
  color: var(--fg);
  background: var(--bg-inset);
  border: 1px solid var(--line);
  padding: 1px 5px;
}}
.err-foot {{
  padding: 12px 20px;
  border-top: 1px solid var(--line);
  background: var(--bg-inset);
  display: flex;
  justify-content: space-between;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}}
</style>
</head>
<body>
<main class="err-card tick-frame" role="alert">
  <div class="err-head">
    <div class="brand">
      <span class="brand-tile">{brand_svg}</span>
      <span class="brand-text">
        <span class="brand-name">LACA</span>
        <span class="brand-sub">OAuth Error</span>
      </span>
    </div>
    <span class="tag err">{code}</span>
  </div>
  <div class="err-body">
    <div class="err-status">HTTP 400 // REQUEST REJECTED</div>
    <h1>{title}</h1>
    <p>{message}</p>
    <a class="btn" href="/">Open Control Plane</a>
  </div>
  <div class="err-foot">
    <span>Check your client OAuth configuration and retry.</span>
    <span>V{version}</span>
  </div>
</main>
</body>
</html>"##,
        favicon = FAVICON_LINK,
        fonts = GOOGLE_FONTS_LINK,
        styles = SHARED_STYLES,
        brand_svg = BRAND_MARK_SVG,
        code = escape_html(code),
        title = escape_html(title),
        message = escape_html(message),
        version = env!("CARGO_PKG_VERSION"),
    )
}

pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover,interactive-widget=resizes-content" />
<meta name="theme-color" content="#0a0a0a" />
<meta name="color-scheme" content="dark" />
<title>LACA | Local Agentic Coding Assistant MCP</title>
<link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' fill='%23ff7a1a'/%3E%3Cpath d='M6 6H14V18H26V26H6V6Z' fill='%230f0f0f'/%3E%3Crect x='18' y='6' width='8' height='8' fill='%230f0f0f'/%3E%3C/svg%3E" />
<link rel="preconnect" href="https://fonts.googleapis.com" />
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin />
<link href="https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;500;600;700&family=Space+Grotesk:wght@400;500;600;700&display=swap" rel="stylesheet" />
<style>
@font-face {
  font-family: 'Space Grotesk Fallback';
  src: local('Segoe UI'), local('Arial'), local('Helvetica Neue');
  size-adjust: 102%;
  ascent-override: 96%;
  descent-override: 24%;
  line-gap-override: 0%;
}
@font-face {
  font-family: 'JetBrains Mono Fallback';
  src: local('Consolas'), local('Menlo'), local('Courier New');
  size-adjust: 98%;
  ascent-override: 98%;
  descent-override: 26%;
  line-gap-override: 0%;
}

:root {
  color-scheme: dark;
  --bg: #0f0f0f;
  --bg-panel: #151515;
  --bg-panel-hover: #1b1b1b;
  --bg-inset: #0a0a0a;
  --line: #272727;
  --line-strong: #404040;
  --fg: #f3f2ed;
  --fg-muted: #a3a29c;
  --fg-dim: #7b7a74;
  --accent: #ff7a1a;
  --accent-hover: #ff8f3d;
  --accent-ink: #0f0f0f;
  --ok: #4ade80;
  --ok-bg: #0d2114;
  --ok-line: #1f5c35;
  --warn: #fbbf24;
  --warn-bg: #241b09;
  --warn-line: #664911;
  --err: #f87171;
  --err-bg: #261010;
  --err-line: #6e2626;
  --font-sans: 'Space Grotesk', 'Space Grotesk Fallback', ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif;
  --font-mono: 'JetBrains Mono', 'JetBrains Mono Fallback', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  --ease-out: cubic-bezier(0.23, 1, 0.32, 1);
}

*, *::before, *::after { box-sizing: border-box; }
::selection { background: var(--accent); color: var(--accent-ink); }

html {
  scrollbar-gutter: stable;
  -webkit-tap-highlight-color: transparent;
  -webkit-text-size-adjust: 100%;
}

html, body {
  margin: 0;
  padding: 0;
  background: var(--bg);
  color: var(--fg);
  font-family: var(--font-sans);
  font-size: 14px;
  line-height: 1.5;
  -webkit-font-smoothing: antialiased;
}

body {
  min-height: 100dvh;
  overflow-x: clip;
  scrollbar-color: var(--line-strong) var(--bg);
  scrollbar-width: thin;
}

::-webkit-scrollbar { width: 8px; height: 8px; }
::-webkit-scrollbar-track { background: var(--bg-inset); }
::-webkit-scrollbar-thumb { background: var(--line-strong); }
::-webkit-scrollbar-thumb:hover { background: #5a5a5a; }

:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
a { color: var(--accent); text-decoration: none; text-underline-offset: 3px; touch-action: manipulation; }
@media (hover: hover) and (pointer: fine) {
  a:hover { text-decoration: underline; }
}
code, pre, .mono { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.tabular { font-variant-numeric: tabular-nums; }

.topbar {
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
  position: sticky;
  top: 0;
  z-index: 30;
}
.topbar-inner {
  max-width: 1320px;
  margin: 0 auto;
  padding: env(safe-area-inset-top, 0px) max(24px, env(safe-area-inset-right, 0px)) 0 max(24px, env(safe-area-inset-left, 0px));
  min-height: calc(68px + env(safe-area-inset-top, 0px));
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
}
.brand {
  display: inline-flex;
  align-items: center;
  gap: 12px;
  color: var(--fg);
  text-decoration: none;
  flex-shrink: 0;
}
.brand-tile {
  width: 40px;
  height: 40px;
  background: var(--accent);
  color: var(--accent-ink);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.brand-text { display: flex; flex-direction: column; line-height: 1.05; }
.brand-name { font-weight: 700; font-size: 16px; letter-spacing: 0.08em; }
.brand-sub {
  font-family: var(--font-mono);
  font-size: 10px;
  letter-spacing: 0.14em;
  color: var(--fg-muted);
  text-transform: uppercase;
  margin-top: 3px;
}
.topbar-right {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  flex-shrink: 1;
}
#tunnel-badge {
  min-width: 148px;
  justify-content: center;
  max-width: 48vw;
  overflow: hidden;
  text-overflow: ellipsis;
}
.top-meta {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
  letter-spacing: 0.06em;
  white-space: nowrap;
}

.wrap {
  max-width: 1320px;
  margin: 0 auto;
  padding: 24px 24px 56px;
}

.tag {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border: 1px solid var(--line-strong);
  background: var(--bg-panel);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  white-space: nowrap;
}
.tag::before {
  content: '';
  width: 6px;
  height: 6px;
  background: currentColor;
  flex-shrink: 0;
}
.tag.ok { color: var(--ok); background: var(--ok-bg); border-color: var(--ok-line); }
.tag.warn { color: var(--warn); background: var(--warn-bg); border-color: var(--warn-line); }
.tag.err { color: var(--err); background: var(--err-bg); border-color: var(--err-line); }
.tag.accent { color: var(--accent); background: #211307; border-color: #6b330c; }
.tag.plain::before { display: none; }

.btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  min-height: 38px;
  padding: 0 14px;
  background: var(--bg-panel);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.07em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  touch-action: manipulation;
  user-select: none;
  -webkit-user-select: none;
  -webkit-touch-callout: none;
  transition: background 140ms ease, border-color 140ms ease, color 140ms ease, transform 140ms var(--ease-out);
}
@media (hover: hover) and (pointer: fine) {
  .btn:hover { background: var(--bg-panel-hover); border-color: var(--fg-muted); }
  .btn-primary:hover { background: #ffffff; border-color: #ffffff; }
  .btn-accent:hover { background: var(--accent-hover); border-color: var(--accent-hover); }
  .btn-danger:hover { background: #361414; border-color: var(--err); }
}
.btn:active { transform: scale(0.97); }
.btn:disabled { opacity: 0.5; cursor: not-allowed; transform: none; }
.btn-primary { background: var(--fg); color: var(--bg); border-color: var(--fg); }
.btn-accent { background: var(--accent); color: var(--accent-ink); border-color: var(--accent); }
.btn-danger { background: var(--err-bg); color: var(--err); border-color: var(--err-line); }

/* Hero Connection Deck */
.hero-grid {
  display: grid;
  grid-template-columns: 1.55fr 1fr;
  border: 1px solid var(--line-strong);
  background: var(--bg-panel);
  position: relative;
  overflow: hidden;
}
.hero-grid::before,
.hero-grid::after {
  content: '';
  position: absolute;
  width: 7px;
  height: 7px;
  background: var(--accent);
  pointer-events: none;
  z-index: 2;
}
.hero-grid::before { top: 0; left: 0; }
.hero-grid::after { bottom: 0; right: 0; }

.hero-main {
  position: relative;
  padding: 28px 28px 26px;
  border-right: 1px solid var(--line);
  background-image: radial-gradient(rgba(255,255,255,0.06) 1px, transparent 1px);
  background-size: 24px 24px;
  overflow: hidden;
  min-width: 0;
}
.watermark {
  position: absolute;
  right: 14px;
  bottom: -24px;
  font-size: clamp(92px, 12vw, 156px);
  font-weight: 700;
  letter-spacing: -0.04em;
  line-height: 0.85;
  color: rgba(255, 255, 255, 0.035);
  pointer-events: none;
  user-select: none;
}
.hero-head-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px 12px;
  margin-bottom: 10px;
}
#server-name {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
}
.hero-main h1 {
  font-size: clamp(28px, 3.6vw, 40px);
  font-weight: 700;
  letter-spacing: -0.03em;
  line-height: 1.05;
  margin: 0;
}
.hero-desc {
  color: var(--fg-muted);
  font-size: 14px;
  margin: 0 0 22px;
  max-width: 58ch;
  position: relative;
  z-index: 1;
}
.field-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-muted);
  margin-bottom: 8px;
  position: relative;
  z-index: 1;
}
.copy-bar {
  display: flex;
  align-items: stretch;
  gap: 0;
  border: 1px solid var(--line-strong);
  background: var(--bg-inset);
  position: relative;
  z-index: 1;
  transition: border-color 140ms ease;
}
.copy-bar:focus-within {
  border-color: var(--accent);
}
.copy-bar code {
  flex: 1;
  min-width: 0;
  min-height: 44px;
  padding: 10px 14px;
  font-size: 13px;
  color: var(--fg);
  overflow-x: auto;
  white-space: nowrap;
  display: flex;
  align-items: center;
}
.copy-bar code.is-masked {
  color: var(--fg-muted);
  letter-spacing: 0.14em;
  user-select: none;
  -webkit-user-select: none;
}
.copy-bar-actions {
  display: flex;
  align-items: stretch;
  flex-shrink: 0;
}
.copy-bar .btn {
  border: 0;
  border-left: 1px solid var(--line-strong);
  min-height: 44px;
  min-width: 112px;
}
.icon-btn {
  width: 44px;
  min-width: 44px;
  min-height: 44px;
  padding: 0;
  background: var(--bg-panel);
  color: var(--fg-muted);
  border: 0;
  border-left: 1px solid var(--line-strong);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  touch-action: manipulation;
  user-select: none;
  -webkit-user-select: none;
  -webkit-touch-callout: none;
  transition: background 140ms ease, color 140ms ease, transform 140ms var(--ease-out);
}
@media (hover: hover) and (pointer: fine) {
  .icon-btn:hover { background: var(--bg-panel-hover); color: var(--fg); }
}
.icon-btn:active { transform: scale(0.95); }
.icon-btn[aria-pressed="true"] { color: var(--accent); }
.tunnel-note-row {
  margin-top: 12px;
  display: flex;
  align-items: stretch;
  gap: 8px;
  position: relative;
  z-index: 1;
}
.tunnel-note {
  flex: 1 1 auto;
  min-width: 0;
  padding: 8px 12px;
  border: 1px solid transparent;
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--fg-muted);
  position: relative;
  z-index: 1;
  min-height: 38px;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  overflow-wrap: anywhere;
  transition: border-color 140ms var(--ease-out), background 140ms var(--ease-out), color 140ms var(--ease-out);
}
.tunnel-note.is-processing {
  border-color: var(--warn-line);
  background: var(--warn-bg);
  color: var(--fg);
  cursor: pointer;
}
.tunnel-note.is-processing:hover {
  border-color: var(--accent);
}
.tunnel-note.is-processing:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.tunnel-note.action {
  border-color: var(--warn-line);
  background: var(--warn-bg);
  color: var(--warn);
}
.tunnel-note.action a {
  color: #fff;
  font-weight: 700;
  text-decoration: underline;
}
.tunnel-note-timer {
  color: var(--accent);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.btn-logs-trigger {
  flex: 0 0 auto;
  white-space: nowrap;
  padding: 0 12px;
  min-height: 38px;
  font-size: 11px;
  letter-spacing: 0.06em;
  text-transform: uppercase;
}
.laca-spinner {
  display: inline-block;
  width: 10px;
  height: 10px;
  flex: 0 0 auto;
  border: 2px solid var(--line-strong);
  border-top-color: var(--accent);
  animation: laca-spin 0.85s linear infinite;
}
.btn .laca-spinner {
  width: 9px;
  height: 9px;
  margin-right: 6px;
  vertical-align: middle;
}
.btn.is-busy {
  cursor: wait;
  opacity: 0.92;
  border-color: var(--accent);
}
.status-pulse {
  display: inline-block;
  width: 6px;
  height: 6px;
  background: currentColor;
  margin-right: 6px;
  vertical-align: middle;
  animation: laca-pulse 1.2s ease-in-out infinite;
}
@keyframes laca-spin {
  to { transform: rotate(360deg); }
}
@keyframes laca-pulse {
  0%, 100% { opacity: 1; transform: scale(1); }
  50% { opacity: 0.3; transform: scale(0.75); }
}

.hero-pin {
  padding: 28px 24px 24px;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 18px;
  background: var(--bg-panel);
  min-width: 0;
}
.pin-label {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-muted);
}
.pin-display {
  position: relative;
  margin: 12px 0 0;
  padding: 16px 52px;
  min-height: 82px;
  border: 1px solid var(--line-strong);
  border-bottom: 0;
  background: var(--bg-inset);
  display: flex;
  align-items: center;
  justify-content: center;
}
.pin-timer-track {
  position: relative;
  height: 3px;
  margin: 0 0 12px;
  background: var(--line);
  border-left: 1px solid var(--line-strong);
  border-right: 1px solid var(--line-strong);
  border-bottom: 1px solid var(--line-strong);
  overflow: hidden;
}
.pin-timer-fill {
  height: 100%;
  width: 100%;
  background: var(--accent);
  transform-origin: left center;
  transform: scaleX(1);
  transition: background-color 180ms ease;
  will-change: transform;
}
.pin-timer-fill.is-expiring {
  background: var(--warn);
}
.pin-label-right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.pin-countdown {
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 700;
  color: var(--accent);
  font-variant-numeric: tabular-nums;
  min-width: 28px;
  text-align: right;
}
.pin-countdown.is-expiring { color: var(--warn); }
.pin-value.is-rotating {
  filter: blur(2px);
  opacity: 0.6;
}
.pin-toggle {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  height: auto;
  border-left: 1px solid var(--line);
  background: transparent;
}
.pin-value.is-masked {
  letter-spacing: 0.28em;
  padding-left: 0.28em;
  user-select: none;
  -webkit-user-select: none;
}
.pin-value {
  font-family: var(--font-mono);
  font-size: clamp(24px, 7vw, 42px);
  font-weight: 700;
  letter-spacing: 0.22em;
  padding-left: 0.22em;
  color: var(--accent);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  transition: filter 180ms var(--ease-out), opacity 180ms var(--ease-out);
}
@media (prefers-reduced-motion: reduce) {
  .pin-value { transition: opacity 150ms ease; }
  .pin-value.is-rotating { filter: none; opacity: 0.7; }
}
.pin-actions {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}
.pin-meta {
  border-top: 1px solid var(--line);
  padding-top: 14px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.kv-inline {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  font-size: 12px;
}
.kv-inline .k {
  font-family: var(--font-mono);
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--fg-muted);
}

/* LUMEN-style Tabular KPI Strip */
.kpi-strip {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  border: 1px solid var(--line);
  border-top: 0;
  background: var(--bg-inset);
  margin-bottom: 24px;
}
.kpi-cell {
  padding: 18px 20px;
  border-right: 1px solid var(--line);
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 6px;
}
.kpi-cell:last-child { border-right: 0; }
.kpi-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-muted);
}
.kpi-idx { color: var(--fg-dim); }
.kpi-num {
  font-size: clamp(28px, 3vw, 38px);
  font-weight: 700;
  letter-spacing: -0.03em;
  line-height: 1;
  color: var(--fg);
  font-variant-numeric: tabular-nums;
}
.kpi-sub {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* Console Section */
.console-shell {
  border: 1px solid var(--line);
  background: var(--bg-panel);
}
.console-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 0 16px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
  flex-wrap: wrap;
}
.tabs {
  display: flex;
  align-items: stretch;
  gap: 0;
  overflow-x: auto;
  scrollbar-width: none;
  scroll-padding-inline: 16px;
  scroll-snap-type: x proximity;
  -webkit-overflow-scrolling: touch;
}
.tabs .tab-btn { scroll-snap-align: start; }
.tabs::-webkit-scrollbar { display: none; }
.tab-btn {
  position: relative;
  min-height: 48px;
  padding: 0 16px;
  background: transparent;
  color: var(--fg-muted);
  border: 0;
  border-bottom: 2px solid transparent;
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  touch-action: manipulation;
  user-select: none;
  -webkit-user-select: none;
  transition: color 120ms ease;
}
@media (hover: hover) and (pointer: fine) {
  .tab-btn:hover { color: var(--fg); }
}
.tab-btn[aria-selected="true"] {
  color: var(--fg);
  border-bottom-color: var(--accent);
}
.tab-count {
  font-size: 10px;
  padding: 1px 6px;
  min-width: 24px;
  text-align: center;
  background: var(--bg-panel);
  border: 1px solid var(--line);
  color: var(--fg-muted);
  font-variant-numeric: tabular-nums;
}
.tab-btn[aria-selected="true"] .tab-count {
  border-color: #6b330c;
  color: var(--accent);
  background: #211307;
}
.console-tools {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 0;
}
.search-input {
  width: 240px;
  min-height: 36px;
  padding: 0 12px;
  background: var(--bg-panel);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 12px;
  caret-color: var(--accent);
}
.search-input::placeholder { color: var(--fg-dim); }
.search-input:focus { border-color: var(--accent); outline: none; }

.panel-body {
  padding: 0;
}
.panel-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 20px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-panel);
  flex-wrap: wrap;
}
.panel-toolbar-note {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}
.panel-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.table-scroll {
  overflow-x: auto;
  max-height: 460px;
  min-height: 180px;
  overflow-y: auto;
  scrollbar-gutter: stable;
}
table {
  width: 100%;
  min-width: 600px;
  table-layout: fixed;
  border-collapse: collapse;
  text-align: left;
  font-size: 13px;
}
table.tbl-downstream { min-width: 780px; }
table.tbl-clients { min-width: 780px; }
tbody tr.is-disabled td:not(:last-child) { opacity: 0.55; }
.row-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: nowrap;
  white-space: nowrap;
}
.btn-compact {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  min-height: 30px;
  padding: 0 9px;
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  white-space: nowrap;
}
.btn-compact svg {
  flex-shrink: 0;
}
.btn-compact.btn-enable {
  border-color: var(--ok-line);
  background: var(--ok-bg);
  color: var(--ok);
}
.btn-compact.btn-stop {
  border-color: var(--warn-line);
  background: var(--warn-bg);
  color: var(--warn);
}
.btn-compact.btn-start {
  border-color: var(--ok-line);
  background: var(--ok-bg);
  color: var(--ok);
}
.btn-compact.btn-muted {
  color: var(--fg-muted);
}
@media (hover: hover) and (pointer: fine) {
  .btn-compact.btn-enable:hover:not(:disabled),
  .btn-compact.btn-start:hover:not(:disabled) {
    border-color: var(--ok);
  }
  .btn-compact.btn-stop:hover:not(:disabled) {
    border-color: var(--warn);
  }
  .btn-compact.btn-muted:hover:not(:disabled) {
    color: var(--fg);
    border-color: var(--line-strong);
  }
  .btn-compact.btn-danger:hover:not(:disabled) {
    border-color: var(--err);
  }
}
.token-count {
  font-family: var(--font-mono);
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.token-count.has-tokens {
  color: var(--ok);
  font-weight: 700;
}
.token-count.is-zero {
  color: var(--fg-muted);
}
thead th {
  position: sticky;
  top: 0;
  z-index: 2;
  background: var(--bg-inset);
  border-bottom: 1px solid var(--line);
  padding: 10px 16px;
  font-family: var(--font-mono);
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.1em;
  text-transform: uppercase;
  color: var(--fg-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
tbody tr {
  border-bottom: 1px solid var(--line);
}
tbody tr:last-child { border-bottom: 0; }
@media (hover: hover) and (pointer: fine) {
  tbody tr:hover { background: var(--bg-panel-hover); }
}
tbody tr.is-error { background: rgba(248, 113, 113, 0.05); }
tbody td {
  padding: 11px 16px;
  vertical-align: middle;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.td-mono {
  font-family: var(--font-mono);
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.td-muted { color: var(--fg-muted); }
.cell-btn {
  display: block;
  width: 100%;
  max-width: 100%;
  padding: 2px 4px;
  margin: -2px -4px;
  background: transparent;
  border: 0;
  color: inherit;
  font: inherit;
  text-align: left;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  cursor: pointer;
  touch-action: manipulation;
  transition: color 120ms ease, background 120ms ease;
}
@media (hover: hover) and (pointer: fine) {
  .cell-btn:hover {
    color: var(--fg);
    background: rgba(255, 122, 26, 0.1);
  }
}
.cell-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 0;
}
.inspect-pre {
  margin: 0 0 18px;
  padding: 12px 14px;
  max-height: 260px;
  overflow: auto;
  border: 1px solid var(--line-strong);
  background: var(--bg-inset);
  color: var(--fg);
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  user-select: text;
}

.status-banner {
  position: fixed;
  left: max(20px, env(safe-area-inset-left, 0px));
  bottom: max(20px, env(safe-area-inset-bottom, 0px));
  z-index: 65;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 12px 16px;
  max-width: min(520px, calc(100vw - 40px));
  background: var(--err-bg);
  border: 1px solid var(--err-line);
  border-top: 2px solid var(--err);
  color: #fecaca;
  font-family: var(--font-mono);
  font-size: 12px;
}

.split-info {
  display: grid;
  grid-template-columns: 1fr 1fr;
  border-bottom: 1px solid var(--line);
}
.split-cell {
  padding: 16px 20px;
  border-right: 1px solid var(--line);
}
.split-cell:last-child { border-right: 0; }
.split-cell h3 {
  margin: 0 0 10px;
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-muted);
}
.cwd-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.cwd-item {
  font-family: var(--font-mono);
  font-size: 12px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  background: var(--bg-inset);
  overflow-wrap: anywhere;
}

.empty-state {
  padding: 44px 24px;
  text-align: center;
  color: var(--fg-muted);
}
.empty-state strong {
  display: block;
  color: var(--fg);
  font-size: 14px;
  margin-bottom: 6px;
}
.empty-state span {
  font-family: var(--font-mono);
  font-size: 12px;
}

/* Modal */
.modal-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.76);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  z-index: 60;
  opacity: 0;
  visibility: hidden;
  pointer-events: none;
  transition: opacity 140ms var(--ease-out), visibility 140ms var(--ease-out);
}
.modal-backdrop.open {
  opacity: 1;
  visibility: visible;
  pointer-events: auto;
  transition: opacity 200ms var(--ease-out), visibility 200ms var(--ease-out);
}
.modal {
  width: 100%;
  max-width: 440px;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
  padding: 24px;
  transform: scale(0.96);
  transition: transform 140ms var(--ease-out);
}
.modal-backdrop.open .modal {
  transform: scale(1);
  transition: transform 220ms var(--ease-out);
}
.modal h2 {
  margin: 0 0 8px;
  font-size: 18px;
  font-weight: 700;
  letter-spacing: -0.02em;
}
.modal p {
  margin: 0 0 20px;
  color: var(--fg-muted);
  font-size: 13px;
}
.modal-actions {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}

/* Large Processing Logs Modal */
.modal.modal-logs {
  max-width: 1040px;
  width: 100%;
  height: min(82vh, 720px);
  padding: 0;
  display: flex;
  flex-direction: column;
  position: relative;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
}
.modal-logs::before,
.modal-logs::after {
  content: "";
  position: absolute;
  width: 7px;
  height: 7px;
  background: var(--accent);
  pointer-events: none;
  z-index: 2;
}
.modal-logs::before { top: -1px; left: -1px; }
.modal-logs::after { bottom: -1px; right: -1px; }
.logs-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 14px 18px;
  background: var(--bg-inset);
  border-bottom: 1px solid var(--line);
  flex-wrap: wrap;
}
.logs-title-group {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
  flex-wrap: wrap;
}
.logs-title-group h2 {
  margin: 0;
  font-size: 14px;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  font-family: var(--font-mono);
}
.logs-header-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.logs-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 18px;
  background: var(--bg-panel);
  border-bottom: 1px solid var(--line);
  flex-wrap: wrap;
}
.logs-filter-group {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.logs-search {
  min-width: 190px;
  max-width: 280px;
  flex: 1 1 190px;
  height: 32px;
  padding: 0 10px;
  background: var(--bg-inset);
  border: 1px solid var(--line);
  color: var(--fg);
  font-family: var(--font-mono);
  font-size: 12px;
}
.logs-search:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -1px;
}
.chip-btn {
  height: 28px;
  padding: 0 9px;
  background: var(--bg-inset);
  border: 1px solid var(--line);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  cursor: pointer;
}
.chip-btn:hover { color: var(--fg); border-color: var(--line-strong); }
.chip-btn[aria-pressed="true"] {
  background: var(--accent);
  border-color: var(--accent);
  color: var(--accent-ink);
}
.logs-body {
  flex: 1 1 auto;
  overflow-y: auto;
  overflow-x: auto;
  background: var(--bg-inset);
  padding: 6px 0;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.5;
}
.log-row {
  display: grid;
  grid-template-columns: 46px 76px 56px 64px 1fr;
  gap: 10px;
  padding: 3px 18px;
  border-bottom: 1px solid rgba(39, 39, 39, 0.35);
  align-items: start;
}
.log-row:hover {
  background: rgba(255, 122, 26, 0.05);
}
.log-seq {
  color: var(--fg-dim);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  text-align: right;
  user-select: none;
}
.log-ts {
  color: var(--fg-muted);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.log-lvl {
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
}
.log-lvl.INFO { color: var(--ok); }
.log-lvl.WARN { color: var(--warn); }
.log-lvl.ERROR { color: var(--err); }
.log-lvl.DEBUG, .log-lvl.TRACE { color: var(--fg-dim); }
.log-src {
  font-size: 10px;
  color: var(--fg-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.log-src.tunnel { color: var(--accent); }
.log-msg {
  color: var(--fg);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  min-width: 0;
}
.logs-empty {
  padding: 40px 18px;
  text-align: center;
  color: var(--fg-dim);
  font-family: var(--font-mono);
  font-size: 12px;
}
.logs-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 18px;
  background: var(--bg-panel);
  border-top: 1px solid var(--line);
  flex-wrap: wrap;
}
.logs-status-meta {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
  font-variant-numeric: tabular-nums;
}
.logs-footer-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

/* Toast */
.toast {
  position: fixed;
  right: max(20px, env(safe-area-inset-right, 0px));
  bottom: max(20px, env(safe-area-inset-bottom, 0px));
  z-index: 70;
  padding: 12px 16px;
  background: var(--bg-inset);
  border: 1px solid var(--line-strong);
  border-top: 2px solid var(--accent);
  color: var(--fg);
  font-family: var(--font-mono);
  font-size: 12px;
  opacity: 0;
  transform: translateY(10px) scale(0.98);
  pointer-events: none;
  transition: opacity 160ms var(--ease-out), transform 160ms var(--ease-out);
  max-width: calc(100vw - 40px);
}
.toast.show {
  opacity: 1;
  transform: translateY(0) scale(1);
  pointer-events: auto;
  transition: opacity 220ms var(--ease-out), transform 260ms var(--ease-out);
}
.toast.err { border-top-color: var(--err); color: #fecaca; }

.foot {
  max-width: 1320px;
  margin: 0 auto;
  padding: 16px max(24px, env(safe-area-inset-right, 0px)) max(28px, env(safe-area-inset-bottom, 0px)) max(24px, env(safe-area-inset-left, 0px));
  border-top: 1px solid var(--line);
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}

@media (pointer: coarse) {
  input, textarea, select { font-size: 16px; }
}

@media (prefers-reduced-motion: reduce) {
  .btn:active, .scope-chip:active, .modal, .toast { transform: none !important; }
  .btn, .scope-chip, .modal, .modal-backdrop, .toast, .tab-btn, .tunnel-note { transition-duration: 120ms !important; }
  .laca-spinner, .status-pulse { animation: none !important; }
}

.scope-policy-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 12px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
}
.scope-policy-copy {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--fg);
}
.scope-add-bar {
  display: grid;
  grid-template-columns: 1fr auto auto;
  gap: 8px;
  padding: 14px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-panel);
}
.scope-input {
  width: 100%;
  min-width: 0;
  min-height: 38px;
  padding: 0 12px;
  background: var(--bg-inset);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 12px;
}
.scope-input::placeholder { color: var(--fg-dim); }
.scope-roots {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 10px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-panel);
}
.scope-roots-label {
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-dim);
  margin-right: 4px;
}
.scope-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-height: 30px;
  padding: 0 10px;
  background: var(--bg-inset);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 11px;
  cursor: pointer;
  transition: background 140ms ease, border-color 140ms ease, color 140ms ease, transform 160ms var(--ease-out);
}
.scope-chip:active { transform: scale(0.97); }
.scope-chip.is-granted {
  border-color: var(--ok-line);
  background: var(--ok-bg);
  color: var(--ok);
}
@media (hover: hover) and (pointer: fine) {
  .scope-chip:hover { border-color: var(--accent); color: var(--fg); }
  .scope-chip.is-granted:hover { border-color: var(--ok); }
}
.hero-fs-btn {
  cursor: pointer;
  background: transparent;
  transition: border-color 140ms ease, transform 160ms var(--ease-out);
}
.hero-fs-btn:active { transform: scale(0.97); }
@media (max-width: 768px) {
  .scope-add-bar { grid-template-columns: 1fr; }
  .scope-input, .scope-chip { min-height: 44px; }
}

/* Event Detail Modal (lazy JSON viewer) */
.event-summary-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.event-summary-wrap .cell-btn {
  flex: 1 1 auto;
  min-width: 0;
}
.event-json-chip {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: 22px;
  padding: 0 6px;
  background: var(--bg-inset);
  border: 1px solid var(--line-strong);
  color: var(--accent);
  font-family: var(--font-mono);
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  cursor: pointer;
  touch-action: manipulation;
  transition: background-color 140ms ease, border-color 140ms ease, color 140ms ease, transform 140ms var(--ease-out);
}
.event-json-chip:active { transform: scale(0.96); }
@media (hover: hover) and (pointer: fine) {
  .event-json-chip:hover {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
}
.event-json-chip:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.modal.modal-event {
  max-width: min(980px, 100%);
  width: 100%;
  min-width: 0;
  height: min(82vh, 720px);
  max-height: 92vh;
  padding: 0;
  display: flex;
  flex-direction: column;
  position: relative;
  overflow: hidden;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
}
.modal-event::before,
.modal-event::after {
  content: "";
  position: absolute;
  width: 7px;
  height: 7px;
  background: var(--accent);
  pointer-events: none;
  z-index: 2;
}
.modal-event::before { top: -1px; left: -1px; }
.modal-event::after { bottom: -1px; right: -1px; }
.event-meta-strip {
  display: flex;
  align-items: center;
  gap: 10px 16px;
  flex-wrap: wrap;
  padding: 9px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-panel);
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}
.event-meta-item strong {
  color: var(--fg);
  font-weight: 600;
}
.event-tabs-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 0 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
  flex-wrap: wrap;
}
.event-tabs {
  display: flex;
  align-items: stretch;
  gap: 2px;
  max-width: 100%;
  overflow-x: auto;
  scrollbar-width: none;
}
.event-tabs::-webkit-scrollbar { display: none; }
.event-tab-btn {
  position: relative;
  min-height: 38px;
  padding: 0 12px;
  background: transparent;
  border: 0;
  border-bottom: 2px solid transparent;
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  transition: color 140ms ease, border-color 140ms ease, background-color 140ms ease;
}
@media (hover: hover) and (pointer: fine) {
  .event-tab-btn:hover { color: var(--fg); }
}
.event-tab-btn[aria-selected="true"] {
  color: var(--fg);
  border-bottom-color: var(--accent);
}
.event-tab-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.event-tab-meta {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
  padding: 6px 0;
}
.event-detail-body {
  flex: 1 1 auto;
  min-height: 0;
  overflow: auto;
  background: var(--bg-inset);
  padding: 16px 18px;
}
.json-view {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.55;
  color: var(--fg);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  tab-size: 2;
  user-select: text;
}
.j-key { color: #f3f2ed; font-weight: 600; }
.j-str { color: #86efac; }
.j-num { color: #fdba74; }
.j-bool { color: #c4b5fd; }
.j-null { color: #a3a29c; font-style: italic; }
.j-punct { color: #7b7a74; }
.event-state-box {
  height: 100%;
  min-height: 180px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  text-align: center;
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 12px;
}
.event-state-box strong {
  color: var(--fg);
  font-family: var(--font-sans);
  font-size: 14px;
}

/* Task source switcher strip inside Event Detail Modal */
.event-source-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 8px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
}
.event-source-label {
  font-family: var(--font-mono);
  font-size: 10px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-dim);
  margin-right: 4px;
}
.event-source-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-height: 26px;
  padding: 0 10px;
  background: var(--bg-panel);
  border: 1px solid var(--line-strong);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 11px;
  cursor: pointer;
  transition: color 140ms ease, border-color 140ms ease, background-color 140ms ease;
}
@media (hover: hover) and (pointer: fine) {
  .event-source-pill:hover { color: var(--fg); border-color: var(--fg-muted); }
}
.event-source-pill[aria-pressed="true"] {
  background: var(--accent);
  border-color: var(--accent);
  color: var(--accent-ink);
  font-weight: 700;
}
.event-source-pill:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

/* Event Detail Field Terminal Viewer Tab */
.event-term-shell {
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: var(--bg-inset);
}
.event-term-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 9px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-panel);
}
.event-term-group {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}
.event-term-field-wrap {
  flex: 1 1 240px;
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.event-term-label {
  font-family: var(--font-mono);
  font-size: 10px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-dim);
  white-space: nowrap;
}
.term-obj-seg {
  display: inline-flex;
  align-items: stretch;
  border: 1px solid var(--line-strong);
  background: var(--bg-inset);
}
.term-obj-btn {
  min-height: 30px;
  padding: 0 10px;
  background: transparent;
  border: 0;
  border-right: 1px solid var(--line);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  transition: color 120ms ease, background-color 120ms ease;
}
.term-obj-btn:last-child { border-right: 0; }
@media (hover: hover) and (pointer: fine) {
  .term-obj-btn:hover:not(:disabled) { color: var(--fg); background: var(--bg-panel-hover); }
}
.term-obj-btn[aria-pressed="true"] {
  background: var(--accent);
  color: var(--accent-ink);
}
.term-obj-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
.term-obj-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.event-term-select {
  flex: 1 1 auto;
  min-width: 160px;
  max-width: 100%;
  min-height: 30px;
  padding: 0 10px;
  background: var(--bg-inset);
  color: var(--fg);
  border: 1px solid var(--line-strong);
  font-family: var(--font-mono);
  font-size: 11.5px;
  cursor: pointer;
}
.event-term-select:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.term-toggle-btn {
  min-height: 30px;
  padding: 0 9px;
  background: var(--bg-inset);
  border: 1px solid var(--line-strong);
  color: var(--fg-muted);
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  cursor: pointer;
  white-space: nowrap;
  transition: color 120ms ease, border-color 120ms ease, background-color 120ms ease;
}
.term-toggle-btn[aria-pressed="true"] {
  border-color: var(--accent);
  color: var(--fg);
  background: rgba(255, 122, 26, 0.14);
}
.term-toggle-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.event-term-info {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 6px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--bg-inset);
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--fg-muted);
}
.event-term-path {
  color: var(--accent);
  font-weight: 600;
  overflow-wrap: anywhere;
}
.event-term-output {
  flex: 1 1 auto;
  min-height: 0;
  overflow: auto;
  padding: 12px 16px;
  background: #080808;
  font-family: var(--font-mono);
  font-size: 12.5px;
  line-height: 1.6;
  color: var(--fg);
  user-select: text;
}
.event-term-output.is-nowrap .ft-text {
  white-space: pre;
  overflow-wrap: normal;
}
.ft-row {
  display: grid;
  grid-template-columns: 44px 1fr;
  gap: 12px;
  align-items: start;
  padding: 1px 0;
}
.event-term-output.hide-lineno .ft-row {
  grid-template-columns: 1fr;
}
.event-term-output.hide-lineno .ft-ln {
  display: none;
}
.ft-ln {
  color: var(--fg-dim);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  text-align: right;
  user-select: none;
  padding-right: 6px;
  border-right: 1px solid rgba(39, 39, 39, 0.7);
}
.ft-text {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 12.5px;
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  min-width: 0;
  color: var(--fg);
}
.ft-row.is-err .ft-text { color: #fecaca; }
.ft-row.is-warn .ft-text { color: #fde68a; }
.ft-row.is-hdr .ft-text { color: #ff9b4f; font-weight: 600; }
.ft-empty {
  color: var(--fg-dim);
  padding: 24px 8px;
  text-align: center;
  line-height: 1.6;
}
@media (max-width: 768px) {
  .modal-backdrop { padding: 8px; }
  .modal.modal-event { height: min(94vh, 840px); max-height: 94vh; }
  .event-tabs-bar, .event-source-bar, .event-term-toolbar, .event-term-info { padding-left: 12px; padding-right: 12px; }
  .event-tab-btn { padding: 0 9px; font-size: 10.5px; }
  .term-obj-btn, .event-term-select, .term-toggle-btn, .event-source-pill, .event-json-chip { min-height: 44px; padding: 0 10px; }
  .event-term-group, .event-term-field-wrap { max-width: 100%; }
}

.hidden { display: none !important; }
.sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}

@media (max-width: 960px) {
  .hero-grid { grid-template-columns: 1fr; }
  .hero-main { border-right: 0; border-bottom: 1px solid var(--line); }
  .kpi-strip { grid-template-columns: repeat(2, 1fr); }
  .kpi-cell:nth-child(2) { border-right: 0; }
  .kpi-cell:nth-child(1), .kpi-cell:nth-child(2) { border-bottom: 1px solid var(--line); }
  .split-info { grid-template-columns: 1fr; }
  .split-cell { border-right: 0; border-bottom: 1px solid var(--line); }
  .split-cell:last-child { border-bottom: 0; }
}

@media (max-width: 768px) {
  .tunnel-note-row { flex-direction: column; }
  .btn-logs-trigger { width: 100%; min-height: 44px; }
  .modal.modal-logs { height: 92vh; }
  .modal.modal-event { height: 92vh; }
  .event-tab-btn { min-height: 44px; padding: 0 10px; }
  .event-json-chip { min-height: 32px; padding: 0 8px; }
  .logs-header, .logs-toolbar, .logs-footer { padding: 12px; }
  .logs-search { max-width: none; width: 100%; min-height: 44px; }
  .chip-btn { min-height: 44px; padding: 0 12px; }
  .log-row { grid-template-columns: 62px 50px 1fr; gap: 6px; padding: 6px 12px; }
  .log-seq, .log-src { display: none; }
  .log-msg { grid-column: 1 / -1; }
  .topbar-inner { padding: 0 16px; min-height: 62px; }
  .top-meta { display: none; }
  .wrap { padding: 16px 16px 40px; }
  .hero-main, .hero-pin { padding: 20px 16px; }
  .btn, .btn-compact, .tab-btn, .search-input { min-height: 44px; }
  .console-tools { width: 100%; padding: 0 0 10px; }
  .search-input { width: 100%; }
  .copy-bar { flex-direction: column; }
  .copy-bar-actions { border-top: 1px solid var(--line-strong); }
  .copy-bar-actions .icon-btn { border-left: 0; border-right: 1px solid var(--line-strong); }
  .copy-bar-actions .btn { flex: 1; border-left: 0; }
  thead th, tbody td { padding: 10px 14px; }
}

@media (max-width: 480px) {
  .kpi-strip { grid-template-columns: 1fr; }
  .kpi-cell { border-right: 0; border-bottom: 1px solid var(--line); }
  .kpi-cell:last-child { border-bottom: 0; }
  .pin-actions { grid-template-columns: 1fr; }
  .pin-value { letter-spacing: 0.14em; padding-left: 0.14em; }
  .brand-sub { display: none; }
  .modal-actions { grid-template-columns: 1fr; }
}

/* ---- v0.6.0: Version pill, rich update banner, LACA self card, Tools Explorer & Modals ---- */
.modal-card-wide { max-width: 960px; width: min(960px, 95vw); padding: 0; overflow: hidden; display: flex; flex-direction: column; max-height: 90vh; }
.modal-upd-info { max-width: 600px; width: min(600px, 94vw); padding: 0; overflow: hidden; display: flex; flex-direction: column; max-height: 88vh; }
.modal-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 14px 18px; background: var(--bg-inset); border-bottom: 1px solid var(--line-strong); }
.modal-body { padding: 16px 18px; background: var(--bg-panel); overflow-y: auto; }
.version-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 5px 10px;
  min-height: 30px;
  font-family: var(--mono);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  border: 1px solid var(--line-strong);
  background: var(--bg-inset);
  color: var(--fg-muted);
  cursor: pointer;
  white-space: nowrap;
}
.version-pill:hover { border-color: var(--fg); color: var(--fg); }
.version-pill.has-update { border-color: var(--accent); background: #231409; color: var(--accent); }
.version-pill.has-update:hover { background: var(--accent); color: var(--accent-ink); }
.version-pill-dot { width: 6px; height: 6px; background: currentColor; flex-shrink: 0; }
.update-banner-v2 {
  display: flex; flex-direction: column; gap: 10px;
  padding: 14px 18px; margin-bottom: 16px;
  background: #1d120a; border: 1px solid var(--accent); border-left: 4px solid var(--accent);
}
.update-banner-top { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
.update-banner-info { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; min-width: 0; }
.update-banner-title { font-weight: 600; font-size: 14px; color: var(--fg); }
.update-cmd-chip {
  font-family: var(--mono); font-size: 11.5px; padding: 4px 8px;
  background: var(--bg-inset); border: 1px solid var(--line-strong); color: var(--accent);
  max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.update-notes-details { border-top: 1px solid #3a2414; padding-top: 8px; }
.update-notes-details summary { cursor: pointer; font-family: var(--mono); font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; color: var(--fg-muted); }
.update-notes-pre {
  margin: 8px 0 0; padding: 10px 12px; background: var(--bg-inset); border: 1px solid var(--line);
  color: var(--fg-muted); font-family: var(--mono); font-size: 11.5px; line-height: 1.5;
  white-space: pre-wrap; word-break: break-word; max-height: 220px; overflow-y: auto;
}
.laca-self-card { border-bottom: 1px solid var(--line); padding: 16px 18px; background: var(--bg-inset); }
.laca-self-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 14px; flex-wrap: wrap; margin-bottom: 12px; }
.laca-self-title { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.laca-self-title strong { font-size: 14px; letter-spacing: 0.02em; }
.laca-self-grid { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 8px; }
@media (max-width: 960px) { .laca-self-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 480px) { .laca-self-grid { grid-template-columns: 1fr; } }
.laca-meta-cell { border: 1px solid var(--line); background: var(--bg-panel); padding: 8px 10px; min-width: 0; }
.laca-meta-k { font-family: var(--mono); font-size: 10px; text-transform: uppercase; letter-spacing: 0.08em; color: var(--fg-dim); margin-bottom: 4px; }
.laca-meta-v { font-family: var(--mono); font-size: 12px; color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.laca-meta-v-row { display: flex; align-items: center; justify-content: space-between; gap: 8px; min-width: 0; }
.policy-inline-group { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.policy-inline-item { display: inline-flex; align-items: center; gap: 6px; padding: 3px 6px 3px 8px; border: 1px solid var(--line-strong); background: var(--bg-inset); }
.policy-inline-label { font-family: var(--mono); font-size: 10.5px; text-transform: uppercase; letter-spacing: 0.05em; color: var(--fg-dim); }
.btn-xs { padding: 2px 7px; font-size: 10.5px; min-height: 22px; line-height: 1.2; }
@media (max-width: 768px) {
  .topbar-inner { flex-wrap: wrap; gap: 8px; }
  .topbar-right { flex-wrap: wrap; max-width: 100%; }
  .version-pill, #tunnel-badge { font-size: 10px; padding: 0 8px; }
  .btn-xs { min-height: 44px; padding: 4px 10px; font-size: 11px; }
  .policy-inline-group { width: 100%; min-width: 0; }
  .policy-inline-item { width: 100%; justify-content: space-between; min-width: 0; }
}
.instructions-box {
  margin-top: 10px; border: 1px solid var(--line); background: #070707; padding: 10px 12px;
  font-family: var(--mono); font-size: 11.5px; line-height: 1.5; color: var(--fg-muted);
  white-space: pre-wrap; word-break: break-word; max-height: 260px; overflow-y: auto;
}
.filter-chips { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; padding: 10px 18px; border-bottom: 1px solid var(--line); background: var(--bg-panel); }
.chip-btn {
  display: inline-flex; align-items: center; gap: 6px; padding: 5px 10px; min-height: 30px;
  background: var(--bg-inset); border: 1px solid var(--line-strong); color: var(--fg-muted);
  font-family: var(--mono); font-size: 11px; cursor: pointer;
}
.chip-btn:hover { border-color: var(--fg); color: var(--fg); }
.chip-btn.is-active { background: var(--accent); border-color: var(--accent); color: var(--accent-ink); font-weight: 700; }
.tools-meta-strip { padding: 10px 18px; border-bottom: 1px solid var(--line); background: #111111; display: flex; flex-direction: column; gap: 8px; }
.tools-meta-row { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; font-family: var(--mono); font-size: 11.5px; color: var(--fg-muted); }
.tbl-tools { table-layout: fixed; width: 100%; }
.tbl-params { table-layout: fixed; width: 100%; margin-top: 8px; }
.tool-subname { display: block; font-family: var(--mono); font-size: 10.5px; color: var(--fg-dim); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.badge-row { display: flex; align-items: center; gap: 4px; flex-wrap: wrap; }
.mini-tag {
  display: inline-flex; align-items: center; padding: 1px 5px; border: 1px solid var(--line-strong);
  font-family: var(--mono); font-size: 10px; text-transform: uppercase; letter-spacing: 0.04em;
  color: var(--fg-muted); background: var(--bg-inset);
}
.mini-tag.ok { border-color: var(--ok-line); background: var(--ok-bg); color: var(--ok); }
.mini-tag.warn { border-color: var(--warn-line); background: var(--warn-bg); color: var(--warn); }
.mini-tag.err { border-color: var(--err-line); background: var(--err-bg); color: var(--err); }
.mini-tag.accent { border-color: var(--accent); background: #231409; color: var(--accent); }
.update-log-box {
  margin-top: 10px; padding: 10px 12px; background: #070707; border: 1px solid var(--line);
  font-family: var(--mono); font-size: 11.5px; line-height: 1.5; color: var(--fg-muted);
  max-height: 220px; overflow-y: auto; white-space: pre-wrap; word-break: break-word;
}
.checkbox-row { display: flex; align-items: center; gap: 8px; margin-top: 10px; font-size: 13px; color: var(--fg); cursor: pointer; }
.checkbox-row input[type="checkbox"] { accent-color: var(--accent); width: 16px; height: 16px; }
@media (max-width: 768px) { .version-pill, .chip-btn { min-height: 44px; } .update-banner-v2 { padding: 12px 14px; } }

</style>
</head>
<body>
<header class="topbar">
  <div class="topbar-inner">
    <a class="brand" href="/">
      <span class="brand-tile">
        <svg width="24" height="24" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
          <path d="M4 4H10V14H20V20H4V4Z" fill="currentColor"/>
          <rect x="14" y="4" width="6" height="6" fill="currentColor"/>
        </svg>
      </span>
      <span class="brand-text">
        <span class="brand-name">LACA</span>
        <span class="brand-sub">Loopback Control Plane</span>
      </span>
    </a>
    <div class="topbar-right">
      <button id="meta-version" class="version-pill" type="button" aria-haspopup="dialog" aria-label="Version and update status">V--</button>
      <span id="tunnel-badge" class="tag">loading</span>
    </div>
  </div>
</header>

<main class="wrap">
  <div id="sync-error" class="status-banner hidden" role="alert">
    <span id="sync-error-msg">Unable to reach /api/local/status.</span>
    <button class="btn" type="button" id="btn-retry-sync">Retry</button>
  </div>
  <div id="update-banner" class="update-banner-v2 hidden" role="status" aria-live="polite">
    <div class="update-banner-top">
      <div class="update-banner-info">
        <span class="tag warn" id="update-banner-tag">Update</span>
        <span class="update-banner-title" id="update-banner-msg">A newer stable version of laca is available.</span>
        <code class="update-cmd-chip" id="update-banner-cmd" title="Upgrade command">laca update</code>
      </div>
      <div class="copy-bar-actions">
        <button class="btn btn-primary" type="button" id="btn-open-update-apply">Update Now</button>
        <button class="btn" type="button" id="btn-copy-update-cmd">Copy Cmd</button>
        <a id="update-release-link" class="btn" href="https://github.com/RizkySugiharto/laca-mcp/releases/latest" target="_blank" rel="noreferrer">Releases</a>
        <button class="btn btn-muted" type="button" id="btn-dismiss-update">Dismiss</button>
      </div>
    </div>
    <details id="update-banner-notes-wrap" class="update-notes-details hidden">
      <summary>Release notes summary</summary>
      <pre id="update-banner-notes" class="update-notes-pre"></pre>
    </details>
  </div>
  <section class="hero-grid" aria-label="Connection and Approval PIN">
    <div class="hero-main">
      <div class="watermark" aria-hidden="true">01</div>
      <div class="hero-head-row">
        <h1>Control Plane</h1>
        <span class="tag plain" id="server-name">laca</span>
      </div>
      <p class="hero-desc">Paste the active MCP endpoint into Gemini Web, ChatGPT Web, Claude Web, or Grok Web connectors. Public tunnel requests are blocked from this interface.</p>
      <div class="field-head">
        <span>MCP Endpoint URL</span>
        <span id="endpoint-kind">LOCAL</span>
      </div>
      <div class="copy-bar">
        <code id="mcp-url" class="is-masked">••••••••••••••••••••••••••••••</code>
        <div class="copy-bar-actions">
          <button class="icon-btn" type="button" id="btn-toggle-url" aria-label="Show MCP URL" aria-pressed="false" title="Show MCP URL">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true">
              <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/>
              <circle cx="12" cy="12" r="3"/>
            </svg>
          </button>
          <button class="btn btn-primary" type="button" id="btn-copy-url">Copy URL</button>
        </div>
      </div>
      <div class="tunnel-note-row">
        <div id="tunnel-action" class="tunnel-note">
          <span id="tunnel-note-text">Waiting for tunnel status...</span>
          <span id="tunnel-note-timer" class="tunnel-note-timer"></span>
        </div>
        <button class="btn btn-logs-trigger" type="button" id="btn-view-logs-hero">View Logs</button>
      </div>
    </div>

    <div class="hero-pin">
      <div>
        <div class="pin-label">
          <span>OAuth 2.1 Approval PIN</span>
          <span class="pin-label-right">
            <span class="mono">AUTO &middot; 30S</span>
            <span id="pin-countdown" class="pin-countdown" aria-live="off">--s</span>
          </span>
        </div>
        <div class="pin-display">
          <code id="setup-pin" class="pin-value is-masked">••••••</code>
          <button class="icon-btn pin-toggle" type="button" id="btn-toggle-pin" aria-label="Show Approval PIN" aria-pressed="false" title="Show Approval PIN">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true">
              <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/>
              <circle cx="12" cy="12" r="3"/>
            </svg>
          </button>
        </div>
        <div class="pin-timer-track" aria-hidden="true">
          <div id="pin-timer-fill" class="pin-timer-fill"></div>
        </div>
        <div class="pin-actions">
          <button class="btn btn-accent" type="button" id="btn-copy-pin">Copy PIN</button>
          <button class="btn" type="button" id="btn-rotate-pin">Rotate</button>
        </div>
      </div>

      <div class="pin-meta">
        <div class="kv-inline">
          <span class="k">Filesystem</span>
          <button type="button" id="hero-fs-btn" class="tag ok plain hero-fs-btn" title="Manage granted directories and drives">Any directory</button>
        </div>
        <div class="kv-inline">
          <span class="k">Confirmations</span>
          <span id="confirm-mode" class="tag plain">standard</span>
        </div>
        <div class="kv-inline">
          <span class="k">Default Shell</span>
          <span id="shell-name" class="mono td-muted">--</span>
        </div>
      </div>
    </div>
  </section>

  <section class="kpi-strip" aria-label="Live Runtime Counters">
    <div class="kpi-cell">
      <div class="kpi-top"><span>Active Tokens</span><span class="kpi-idx">K.01</span></div>
      <div class="kpi-num" id="kpi-tokens">--</div>
      <div class="kpi-sub" id="kpi-clients-sub">Loading...</div>
    </div>
    <div class="kpi-cell">
      <div class="kpi-top"><span>Local Skills</span><span class="kpi-idx">K.02</span></div>
      <div class="kpi-num" id="kpi-skills">--</div>
      <div class="kpi-sub">Global + project SKILL.md</div>
    </div>
    <div class="kpi-cell">
      <div class="kpi-top"><span>Downstream MCPs</span><span class="kpi-idx">K.03</span></div>
      <div class="kpi-num" id="kpi-downstream">--</div>
      <div class="kpi-sub" id="kpi-downstream-sub">Loading...</div>
    </div>
    <div class="kpi-cell">
      <div class="kpi-top"><span>Background Tasks</span><span class="kpi-idx">K.04</span></div>
      <div class="kpi-num" id="kpi-tasks">--</div>
      <div class="kpi-sub" id="kpi-tasks-sub">Loading...</div>
    </div>
  </section>

  <section class="console-shell" aria-label="Live Telemetry Console">
    <div class="console-bar">
      <div class="tabs" role="tablist" aria-label="Telemetry views">
        <button class="tab-btn" role="tab" type="button" id="tab-events" aria-selected="true" data-tab="events">
          Events <span class="tab-count" id="count-events">0</span>
        </button>
        <button class="tab-btn" role="tab" type="button" id="tab-skills" aria-selected="false" data-tab="skills">
          Skills <span class="tab-count" id="count-skills">0</span>
        </button>
        <button class="tab-btn" role="tab" type="button" id="tab-tasks" aria-selected="false" data-tab="tasks">
          Tasks &amp; Sessions <span class="tab-count" id="count-tasks">0</span>
        </button>
        <button class="tab-btn" role="tab" type="button" id="tab-tools" aria-selected="false" data-tab="tools">
          Tools <span class="tab-count" id="count-tools">0</span>
        </button>
        <button class="tab-btn" role="tab" type="button" id="tab-clients" aria-selected="false" data-tab="clients">
          OAuth &amp; MCPs <span class="tab-count" id="count-clients">0</span>
        </button>
        <button class="tab-btn" role="tab" type="button" id="tab-scopes" aria-selected="false" data-tab="scopes">
          Access Scopes <span class="tab-count" id="count-scopes">ALL</span>
        </button>
      </div>
      <div class="console-tools">
        <label for="search-box" class="sr-only">Filter active tab</label>
        <input id="search-box" class="search-input" type="search" placeholder="Filter records..." autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck="false" enterkeyhint="search" />
      </div>
    </div>

    <!-- EVENTS TAB -->
    <div id="panel-events" class="panel-body" role="tabpanel" aria-labelledby="tab-events">
      <div class="panel-toolbar">
        <span class="panel-toolbar-note" id="events-note">Polling /api/local/status every 3s</span>
        <div class="panel-actions">
          <button class="btn" type="button" id="btn-view-logs-events">View Logs</button>
          <button class="btn" type="button" id="btn-refresh-now">Refresh Now</button>
        </div>
      </div>
      <div class="table-scroll">
        <table>
          <colgroup>
            <col style="width:12%;" />
            <col style="width:18%;" />
            <col style="width:58%;" />
            <col style="width:12%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Time</th>
              <th>Kind</th>
              <th>Summary</th>
              <th>Latency</th>
            </tr>
          </thead>
          <tbody id="events-body"></tbody>
        </table>
      </div>
      <div id="events-empty" class="empty-state hidden">
        <strong>No matching events</strong>
        <span>Connect a remote MCP client or clear your filter to view live MCP and OAuth traffic.</span>
      </div>
    </div>

    <!-- SKILLS TAB -->
    <div id="panel-skills" class="panel-body hidden" role="tabpanel" aria-labelledby="tab-skills">
      <div class="panel-toolbar">
        <span class="panel-toolbar-note">Showing up to 100 discovered SKILL.md definitions (project skills override global).</span>
        <div class="panel-actions">
          <button class="btn" type="button" id="btn-rescan-skills">Rescan Skills</button>
        </div>
      </div>
      <div class="table-scroll">
        <table>
          <colgroup>
            <col style="width:28%;" />
            <col style="width:14%;" />
            <col style="width:58%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Skill</th>
              <th>Source</th>
              <th>Description</th>
            </tr>
          </thead>
          <tbody id="skills-body"></tbody>
        </table>
      </div>
      <div id="skills-empty" class="empty-state hidden">
        <strong>No skills found</strong>
        <span>Add SKILL.md files to a configured skills directory and click Rescan Skills.</span>
      </div>
    </div>

    <!-- TASKS & SESSIONS TAB -->
    <div id="panel-tasks" class="panel-body hidden" role="tabpanel" aria-labelledby="tab-tasks">
      <div class="split-info">
        <div class="split-cell">
          <h3>Active Session Directories</h3>
          <div id="active-cwds" class="cwd-list"></div>
        </div>
        <div class="split-cell">
          <h3>Default Working Directory</h3>
          <div id="default-cwd" class="cwd-item">--</div>
        </div>
      </div>
      <div class="table-scroll">
        <table>
          <colgroup>
            <col style="width:17%;" />
            <col style="width:10%;" />
            <col style="width:11%;" />
            <col style="width:38%;" />
            <col style="width:8%;" />
            <col style="width:16%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Task ID</th>
              <th>Kind</th>
              <th>Status</th>
              <th>Description</th>
              <th>Lines</th>
              <th>Event Detail</th>
            </tr>
          </thead>
          <tbody id="tasks-body"></tbody>
        </table>
      </div>
      <div id="tasks-empty" class="empty-state hidden">
        <strong>No background tasks</strong>
        <span>Background shell commands, monitors, and async agents appear here while running.</span>
      </div>
    </div>

    <!-- TOOLS EXPLORER TAB -->
    <div id="panel-tools" class="panel-body hidden" role="tabpanel" aria-labelledby="tab-tools">
      <div class="panel-toolbar">
        <span class="panel-toolbar-note" id="tools-note">LACA tools, deferred built-ins, and cached/live downstream MCP tool schemas.</span>
        <div class="panel-actions">
          <button class="btn" type="button" id="btn-refresh-tools">Refresh Tools</button>
        </div>
      </div>
      <div class="filter-chips" id="tools-filter-chips" role="group" aria-label="Filter tools by server"></div>
      <div id="tools-meta-strip" class="tools-meta-strip hidden"></div>
      <div class="table-scroll">
        <table class="tbl-tools">
          <colgroup>
            <col style="width:24%;" />
            <col style="width:13%;" />
            <col style="width:33%;" />
            <col style="width:8%;" />
            <col style="width:22%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Tool</th>
              <th>Source</th>
              <th>Description</th>
              <th>Params</th>
              <th>Flags / State</th>
            </tr>
          </thead>
          <tbody id="tools-body"></tbody>
        </table>
      </div>
      <div id="tools-empty" class="empty-state hidden">
        <strong>No tools match the current filter</strong>
        <span>Try clearing your search, choosing another server chip, or refreshing downstream MCP schemas.</span>
      </div>
    </div>

    <!-- OAUTH & DOWNSTREAM MCPS TAB -->
    <div id="panel-clients" class="panel-body hidden" role="tabpanel" aria-labelledby="tab-clients">
      <div class="laca-self-card" id="laca-self-card">
        <div class="laca-self-head">
          <div class="laca-self-title">
            <strong>LACA (This Server)</strong>
            <span class="tag ok" id="laca-self-version">v--</span>
            <span class="tag plain" id="laca-self-transport">Streamable HTTP</span>
          </div>
          <div class="panel-actions">
            <button class="btn btn-compact" type="button" id="btn-toggle-laca-instr">Show Instructions</button>
            <button class="btn btn-compact btn-primary" type="button" id="btn-view-laca-tools">View Tools</button>
          </div>
        </div>
        <div class="laca-self-grid" id="laca-self-grid">
          <div class="laca-meta-cell"><div class="laca-meta-k">Server Name</div><div class="laca-meta-v" id="laca-meta-name">--</div></div>
          <div class="laca-meta-cell"><div class="laca-meta-k">Tool Surface</div><div class="laca-meta-v" id="laca-meta-counts">--</div></div>
          <div class="laca-meta-cell"><div class="laca-meta-k">Confirmations</div><div class="laca-meta-v" id="laca-meta-trust">--</div></div>
          <div class="laca-meta-cell"><div class="laca-meta-k">Default Shell</div><div class="laca-meta-v" id="laca-meta-shell">--</div></div>
          <div class="laca-meta-cell"><div class="laca-meta-k">LSP Servers</div><div class="laca-meta-v" id="laca-meta-lsp">--</div></div>
          <div class="laca-meta-cell">
            <div class="laca-meta-k">Agent Tool</div>
            <div class="laca-meta-v-row">
              <span class="mini-tag ok" id="laca-meta-agent-state">--</span>
              <button class="btn btn-xs" type="button" id="btn-toggle-agent-card" aria-pressed="true">Disable</button>
            </div>
          </div>
          <div class="laca-meta-cell">
            <div class="laca-meta-k">Local Agent CLIs</div>
            <div class="laca-meta-v-row">
              <span class="mini-tag err" id="laca-meta-cli-state">--</span>
              <button class="btn btn-xs" type="button" id="btn-toggle-cli-card" aria-pressed="false">Allow</button>
            </div>
          </div>
          <div class="laca-meta-cell"><div class="laca-meta-k">Starting CWD</div><div class="laca-meta-v" id="laca-meta-cwd">--</div></div>
        </div>
        <pre class="instructions-box hidden" id="laca-self-instructions"></pre>
      </div>
      <div class="panel-toolbar">
        <span class="panel-toolbar-note">Downstream MCP servers managed by DownstreamMcpHub.</span>
        <div class="panel-actions">
          <button class="btn" type="button" id="btn-refresh-mcps">Refresh MCPs</button>
        </div>
      </div>
      <div class="table-scroll">
        <table class="tbl-downstream">
          <colgroup>
            <col style="width:22%;" />
            <col style="width:11%;" />
            <col style="width:8%;" />
            <col style="width:10%;" />
            <col style="width:13%;" />
            <col style="width:36%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Server</th>
              <th>Mode</th>
              <th>Tools</th>
              <th>Latency</th>
              <th>State</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody id="downstream-body"></tbody>
        </table>
      </div>
      <div id="downstream-empty" class="empty-state hidden">
        <strong>No downstream MCP servers configured</strong>
        <span>Configure external MCP servers in config.toml or your local MCP config files.</span>
      </div>

      <div class="panel-toolbar" style="border-top: 1px solid var(--line);">
        <span class="panel-toolbar-note">Registered OAuth 2.1 clients with persistent account access.</span>
        <div class="panel-actions">
          <button class="btn btn-danger" type="button" id="btn-revoke-open">Revoke All Tokens</button>
        </div>
      </div>
      <div class="table-scroll">
        <table class="tbl-clients">
          <colgroup>
            <col style="width:18%;" />
            <col style="width:20%;" />
            <col style="width:13%;" />
            <col style="width:8%;" />
            <col style="width:27%;" />
            <col style="width:14%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Client</th>
              <th>Client ID</th>
              <th>Auth Method</th>
              <th>Tokens</th>
              <th>Redirect URIs</th>
              <th>Action</th>
            </tr>
          </thead>
          <tbody id="clients-body"></tbody>
        </table>
      </div>
      <div id="clients-empty" class="empty-state hidden">
        <strong>No registered OAuth clients</strong>
        <span>Clients registered via RFC 7591 DCR appear here after connecting.</span>
      </div>
    </div>

    <!-- ACCESS SCOPES TAB -->
    <div id="panel-scopes" class="panel-body hidden" role="tabpanel" aria-labelledby="tab-scopes">
      <div class="scope-policy-bar">
        <div class="scope-policy-copy">
          <span id="scope-policy-tag" class="tag ok plain">UNRESTRICTED</span>
          <span id="scope-policy-desc">No scopes configured — whole local machine is granted (OAuth secrets &amp; raw devices remain blocked).</span>
        </div>
        <div class="panel-actions">
          <button class="btn btn-danger hidden" type="button" id="btn-scopes-clear">Clear All (Full Access)</button>
        </div>
      </div>

      <form class="scope-add-bar" id="scope-add-form">
        <label for="scope-input" class="sr-only">Directory or drive path to grant</label>
        <input id="scope-input" class="scope-input" type="text" placeholder="Add directory or drive (e.g. D:\Projects, E:\, /Users/me/code)..." autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck="false" />
        <button class="btn btn-primary" type="submit" id="btn-scope-add">Grant Scope</button>
        <button class="btn" type="button" id="btn-browse-folder">Browse…</button>
      </form>

      <div class="scope-roots" id="scope-roots-strip" aria-label="Detected drives and quick folders">
        <span class="scope-roots-label">Quick Grant</span>
        <span class="td-muted mono" style="font-size:11px;">Loading drives...</span>
      </div>

      <div class="table-scroll">
        <table class="tbl-scopes">
          <colgroup>
            <col style="width:62%;" />
            <col style="width:14%;" />
            <col style="width:12%;" />
            <col style="width:12%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Granted Scope Path</th>
              <th>Type</th>
              <th>Status</th>
              <th>Action</th>
            </tr>
          </thead>
          <tbody id="scopes-body"></tbody>
        </table>
      </div>
      <div id="scopes-empty" class="empty-state hidden">
        <strong>Whole machine granted</strong>
        <span>Add a directory or drive above to restrict MCP tools and Bash working directories to those scopes only.</span>
      </div>
    </div>
  </section>
</main>

<footer class="foot">
  <span>Loopback-only control plane. Blocked on public tunnel ingress.</span>
  <span id="last-sync">Syncing...</span>
</footer>

<div id="revoke-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="revoke-title">
  <div class="modal">
    <h2 id="revoke-title">Revoke all OAuth tokens?</h2>
    <p id="revoke-desc">This immediately invalidates all active tokens and rotates your 6-digit Approval PIN. Connected clients must re-authorize.</p>
    <div class="modal-actions">
      <button class="btn" type="button" id="btn-revoke-cancel">Cancel</button>
      <button class="btn btn-danger" type="button" id="btn-revoke-confirm">Revoke &amp; Rotate</button>
    </div>
  </div>
</div>

<div id="inspect-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="inspect-title">
  <div class="modal" style="max-width:600px;">
    <h2 id="inspect-title">Details</h2>
    <pre id="inspect-value" class="inspect-pre"></pre>
    <div class="modal-actions">
      <button class="btn" type="button" id="btn-inspect-close">Close</button>
      <button class="btn btn-primary" type="button" id="btn-inspect-copy">Copy Value</button>
    </div>
  </div>
</div>

<div id="logs-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="logs-title">
  <div class="modal modal-logs">
    <div class="logs-header">
      <div class="logs-title-group">
        <h2 id="logs-title">Processing Logs</h2>
        <span id="logs-modal-badge" class="tag">idle</span>
        <span id="logs-modal-timer" class="tunnel-note-timer"></span>
      </div>
      <div class="logs-header-actions">
        <button class="btn" type="button" id="btn-logs-reveal" aria-pressed="false" title="Show URLs and secrets in logs">Show Secrets</button>
        <button class="btn" type="button" id="btn-logs-close">Close</button>
      </div>
    </div>
    <div class="logs-toolbar">
      <div class="logs-filter-group" role="group" aria-label="Filter logs by level">
        <button class="chip-btn" type="button" data-log-level="ALL" aria-pressed="true">All</button>
        <button class="chip-btn" type="button" data-log-level="INFO" aria-pressed="false">Info</button>
        <button class="chip-btn" type="button" data-log-level="WARN" aria-pressed="false">Warn</button>
        <button class="chip-btn" type="button" data-log-level="ERROR" aria-pressed="false">Error</button>
      </div>
      <div class="logs-filter-group" role="group" aria-label="Filter logs by source">
        <button class="chip-btn" type="button" data-log-source="ALL" aria-pressed="true">All Src</button>
        <button class="chip-btn" type="button" data-log-source="tunnel" aria-pressed="false">Tunnel</button>
        <button class="chip-btn" type="button" data-log-source="server" aria-pressed="false">Server</button>
      </div>
      <label for="logs-search" class="sr-only">Filter log messages</label>
      <input id="logs-search" class="logs-search" type="search" placeholder="Filter log output..." autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck="false" enterkeyhint="search" />
    </div>
    <div id="logs-body" class="logs-body" role="log" aria-live="polite" aria-relevant="additions">
      <div class="logs-empty">Waiting for log entries...</div>
    </div>
    <div class="logs-footer">
      <span id="logs-status-meta" class="logs-status-meta">0 lines</span>
      <div class="logs-footer-actions">
        <button class="chip-btn" type="button" id="btn-logs-autoscroll" aria-pressed="true">Auto-scroll: On</button>
        <button class="btn" type="button" id="btn-logs-clear">Clear View</button>
        <button class="btn btn-primary" type="button" id="btn-logs-copy">Copy Logs</button>
      </div>
    </div>
  </div>
</div>


<!-- TOOL DETAIL MODAL -->
<div id="tool-detail-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="tool-detail-title">
  <div class="modal modal-card-wide">
    <div class="modal-head">
      <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap;min-width:0;">
        <h2 id="tool-detail-title" class="td-mono" style="margin:0;font-size:15px;">Tool</h2>
        <span class="tag plain" id="tool-detail-source">--</span>
        <span class="tag plain" id="tool-detail-state">--</span>
      </div>
      <button class="btn btn-compact" type="button" id="btn-close-tool-detail">Close</button>
    </div>
    <div class="modal-body" style="max-height:72vh;overflow-y:auto;">
      <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;margin-bottom:10px;">
        <code id="tool-detail-fullname" class="td-mono" style="color:var(--accent);font-size:12px;">--</code>
        <div class="copy-bar-actions">
          <button class="btn btn-compact" type="button" id="btn-copy-tool-name">Copy Name</button>
          <button class="btn btn-compact hidden" type="button" id="btn-copy-tool-fullname">Copy Full Name</button>
          <button class="btn btn-compact btn-primary" type="button" id="btn-copy-tool-schema">Copy Schema</button>
        </div>
      </div>
      <p id="tool-detail-desc" style="margin:0 0 12px;line-height:1.55;color:var(--fg);font-size:13px;white-space:pre-wrap;"></p>
      <div id="tool-detail-annotations" class="badge-row" style="margin-bottom:12px;"></div>
      <div style="font-family:var(--mono);font-size:11px;text-transform:uppercase;letter-spacing:0.08em;color:var(--fg-dim);margin-bottom:6px;">Parameters</div>
      <div class="table-scroll" id="tool-detail-params-wrap">
        <table class="tbl-params">
          <colgroup>
            <col style="width:18%;" />
            <col style="width:13%;" />
            <col style="width:8%;" />
            <col style="width:13%;" />
            <col style="width:16%;" />
            <col style="width:32%;" />
          </colgroup>
          <thead>
            <tr>
              <th>Name</th>
              <th>Type</th>
              <th>Req</th>
              <th>Default</th>
              <th>Constraints</th>
              <th>Description</th>
            </tr>
          </thead>
          <tbody id="tool-detail-params-body"></tbody>
        </table>
      </div>
      <div id="tool-detail-no-params" class="hidden" style="font-family:var(--mono);font-size:12px;color:var(--fg-dim);padding:8px 0;">No parameters required or declared.</div>
      <div id="tool-detail-instr-wrap" class="hidden" style="margin-top:14px;">
        <details>
          <summary style="cursor:pointer;font-family:var(--mono);font-size:11px;text-transform:uppercase;letter-spacing:0.08em;color:var(--fg-dim);">Server Instructions</summary>
          <pre id="tool-detail-instr" class="instructions-box"></pre>
        </details>
      </div>
      <div style="font-family:var(--mono);font-size:11px;text-transform:uppercase;letter-spacing:0.08em;color:var(--fg-dim);margin:14px 0 6px;">JSON inputSchema</div>
      <pre id="tool-detail-schema" class="instructions-box" style="max-height:280px;"></pre>
    </div>
  </div>
</div>

<!-- UPDATE INFO MODAL -->
<div id="update-info-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="update-info-title">
  <div class="modal modal-upd-info">
    <div class="modal-head">
      <h2 id="update-info-title" style="margin:0;font-size:15px;">Version &amp; Updates</h2>
      <button class="btn btn-compact" type="button" id="btn-close-update-info">Close</button>
    </div>
    <div class="modal-body">
      <div class="laca-self-grid" style="margin-bottom:12px;">
        <div class="laca-meta-cell"><div class="laca-meta-k">Current</div><div class="laca-meta-v" id="upd-info-current">--</div></div>
        <div class="laca-meta-cell"><div class="laca-meta-k">Latest Stable</div><div class="laca-meta-v" id="upd-info-latest">--</div></div>
        <div class="laca-meta-cell"><div class="laca-meta-k">Channel</div><div class="laca-meta-v" id="upd-info-channel">--</div></div>
        <div class="laca-meta-cell"><div class="laca-meta-k">Last Checked</div><div class="laca-meta-v" id="upd-info-checked">--</div></div>
        <div class="laca-meta-cell"><div class="laca-meta-k">Check Interval</div><div class="laca-meta-v" id="upd-info-interval">--</div></div>
      </div>
      <div id="upd-info-notes-wrap" class="hidden" style="margin-bottom:12px;">
        <div style="font-family:var(--mono);font-size:11px;text-transform:uppercase;letter-spacing:0.08em;color:var(--fg-dim);margin-bottom:4px;">Release Notes</div>
        <pre id="upd-info-notes" class="update-notes-pre"></pre>
      </div>
      <div class="copy-bar-actions" style="flex-wrap:wrap;">
        <button class="btn" type="button" id="btn-update-check-now">Check Now</button>
        <button class="btn btn-primary hidden" type="button" id="btn-update-info-apply">Update Now</button>
        <button class="btn btn-muted hidden" type="button" id="btn-update-info-dismiss">Dismiss Reminder</button>
        <a id="upd-info-link" class="btn" href="https://github.com/RizkySugiharto/laca-mcp/releases/latest" target="_blank" rel="noreferrer">GitHub Releases</a>
      </div>
    </div>
  </div>
</div>

<!-- SELF-UPDATE CONFIRM / PROGRESS MODAL -->
<div id="update-apply-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="update-apply-title">
  <div class="modal modal-card-wide">
    <div class="modal-head">
      <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap;">
        <h2 id="update-apply-title" style="margin:0;font-size:15px;">Self-Update LACA</h2>
        <span class="tag plain" id="upd-apply-phase-tag">confirm</span>
      </div>
      <button class="btn btn-compact" type="button" id="btn-close-update-apply">Close</button>
    </div>
    <div class="modal-body">
      <div id="upd-apply-confirm-view">
        <p id="upd-apply-summary" style="margin:0 0 10px;line-height:1.5;font-size:13.5px;"></p>
        <div class="laca-meta-cell" style="margin-bottom:10px;">
          <div class="laca-meta-k">Source / Command</div>
          <div class="laca-meta-v" id="upd-apply-cmd-preview">--</div>
        </div>
        <div style="font-size:12px;color:var(--fg-muted);line-height:1.5;margin-bottom:8px;">
          GitHub Release binaries are verified against <code>SHA256SUMS.txt</code> and smoke-checked with <code>--version</code> before replacing the executable. Existing binary stays untouched if verification fails.
        </div>
        <label class="checkbox-row">
          <input type="checkbox" id="chk-auto-restart" />
          <span>Auto-restart LACA server after update completes</span>
        </label>
        <div class="copy-bar-actions" style="margin-top:16px;flex-wrap:wrap;">
          <button class="btn btn-primary" type="button" id="btn-confirm-self-update">Start Update</button>
          <button class="btn hidden" type="button" id="btn-force-github-update">Replace with prebuilt GitHub Release</button>
          <button class="btn btn-muted" type="button" id="btn-cancel-self-update">Cancel</button>
        </div>
      </div>
      <div id="upd-apply-progress-view" class="hidden">
        <div style="display:flex;align-items:center;gap:10px;margin-bottom:8px;">
          <span class="laca-spinner" id="upd-apply-spinner" aria-hidden="true"></span>
          <strong id="upd-apply-status-msg" style="font-size:13.5px;">Starting update...</strong>
        </div>
        <div id="upd-apply-guidance-cmd-wrap" class="hidden" style="display:flex;align-items:center;gap:8px;margin-bottom:8px;flex-wrap:wrap;">
          <code id="upd-apply-guidance-cmd" class="update-cmd-chip"></code>
          <button class="btn btn-compact" type="button" id="btn-copy-guidance-cmd">Copy Command</button>
        </div>
        <pre id="upd-apply-logs" class="update-log-box"></pre>
      </div>
    </div>
  </div>
</div>

<div id="event-detail-modal" class="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="event-detail-title">
  <div class="modal modal-event">
    <div class="logs-header">
      <div class="logs-title-group">
        <span id="event-detail-kind" class="tag plain">event</span>
        <h2 id="event-detail-title">Event Detail</h2>
        <span id="event-detail-id" class="mono td-muted" style="font-size:11px;">#--</span>
        <span id="event-detail-status" class="tag err hidden">error</span>
      </div>
      <div class="logs-header-actions">
        <button class="btn" type="button" id="btn-event-reveal" aria-pressed="false" title="Show URLs and secrets in event JSON">Show Secrets</button>
        <button class="btn" type="button" id="btn-event-close">Close</button>
      </div>
    </div>
    <div id="event-detail-meta" class="event-meta-strip"></div>
    <div id="event-source-bar" class="event-source-bar hidden" role="group" aria-label="Task event sources"></div>
    <div class="event-tabs-bar">
      <div class="event-tabs" role="tablist" aria-label="Event payload views">
        <button class="event-tab-btn" role="tab" type="button" data-event-tab="response" aria-selected="true">Response</button>
        <button class="event-tab-btn" role="tab" type="button" data-event-tab="request" aria-selected="false">Request</button>
        <button class="event-tab-btn" role="tab" type="button" data-event-tab="raw" aria-selected="false">Raw JSON</button>
        <button class="event-tab-btn" role="tab" type="button" data-event-tab="terminal" aria-selected="false">Terminal</button>
      </div>
      <div class="event-tab-meta">
        <span id="event-tab-bytes">--</span>
        <span id="event-tab-truncated" class="tag warn hidden">TRUNCATED</span>
        <span id="event-tab-cached" class="tag ok hidden">CACHED</span>
      </div>
    </div>
    <div id="event-detail-body" class="event-detail-body" role="tabpanel">
      <div class="event-state-box">Select an event to load JSON details.</div>
    </div>
    <div id="event-term-shell" class="event-term-shell hidden" role="tabpanel" aria-label="Formatted Field Terminal Viewer">
      <div class="event-term-toolbar">
        <div class="event-term-group">
          <span class="event-term-label">Object</span>
          <div class="term-obj-seg" role="group" aria-label="Select payload object">
            <button class="term-obj-btn" type="button" data-term-obj="response" aria-pressed="true">Response</button>
            <button class="term-obj-btn" type="button" data-term-obj="request" aria-pressed="false">Request</button>
            <button class="term-obj-btn" type="button" data-term-obj="raw" aria-pressed="false">Raw JSON</button>
          </div>
        </div>
        <div class="event-term-field-wrap">
          <label class="event-term-label" for="term-field-select">Field</label>
          <select id="term-field-select" class="event-term-select" aria-label="Select field to print in terminal"></select>
        </div>
        <div class="event-term-group">
          <button class="term-toggle-btn" type="button" id="btn-term-lineno" aria-pressed="true" title="Toggle line numbers">Line #</button>
          <button class="term-toggle-btn" type="button" id="btn-term-wrap" aria-pressed="true" title="Toggle line wrapping">Wrap</button>
          <button class="term-toggle-btn" type="button" id="btn-term-unescape" aria-pressed="true" title="Decode escaped \\n and \\t sequences inside strings">Unescape \n</button>
        </div>
      </div>
      <div class="event-term-info">
        <span>Path: <span id="term-active-path" class="event-term-path">--</span></span>
        <span id="term-active-stats">--</span>
      </div>
      <div id="event-term-output" class="event-term-output" role="region" aria-label="Formatted terminal output">
        <div class="ft-empty">Select an object and field above to render readable multiline output.</div>
      </div>
    </div>
    <div class="logs-footer">
      <span id="event-detail-foot-meta" class="logs-status-meta">Lazy-loaded on demand</span>
      <div class="logs-footer-actions">
        <button class="btn" type="button" id="btn-event-copy-tab">Copy Tab</button>
        <button class="btn btn-primary" type="button" id="btn-event-copy-full">Copy Full JSON</button>
      </div>
    </div>
  </div>
</div>

<div id="toast" class="toast" role="status" aria-live="polite"></div>

<script>
let lastData = null;
let lastRenderKey = '';
let activeTab = 'events';
let toastTimer = null;
let toastRemaining = 0;
let toastStartedAt = 0;
let toastPaused = false;
let lastFocusBeforeModal = null;
let currentMcpUrl = '';
let currentPublicBaseUrl = '';
let currentPin = '';
let lastSeenPin = '';
let pinExpiresLocalMs = 0;
let pinIntervalMs = 30000;
let pinAutoFetching = false;
let lastPinAutoFetchMs = 0;
let pinRafId = null;
let pinBlurTimer = null;
let currentStaticSecret = '';
let revokeModalMode = 'all';
let revokeTargetClientId = '';
let revokeTargetClientName = '';
const mcpBusyServers = new Map();
let urlRevealed = false;
let pinRevealed = false;
let lastTunnelDetail = '';
let lastTunnelState = '';
let lastTunnelProvider = 'none';
let tunnelPhaseStartedMs = 0;
let lastTunnelPhaseKey = '';
const activeBtnTimers = new Map();
const copyTimers = new WeakMap();
const numFmt = new Intl.NumberFormat();

const PROCESSING_STATES = new Set(['bootstrapping', 'installing', 'connecting', 'needs_login', 'configuring_funnel', 'needs_funnel_enable', 'starting', 'reconnecting']);
function isTunnelProcessing(st) {
  return PROCESSING_STATES.has(String(st || '').toLowerCase());
}
function fmtElapsed(ms) {
  const total = Math.max(0, Math.floor(ms / 1000));
  if (total < 60) return total + 's';
  const mins = Math.floor(total / 60);
  const secs = total % 60;
  if (mins < 60) return mins + 'm ' + String(secs).padStart(2, '0') + 's';
  const hrs = Math.floor(mins / 60);
  return hrs + 'h ' + String(mins % 60).padStart(2, '0') + 'm';
}
function redactLogText(text, reveal) {
  let out = String(text == null ? '' : text);
  if (reveal) return out;
  if (currentPublicBaseUrl) {
    const escaped = currentPublicBaseUrl.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    out = out.replace(new RegExp(escaped + '[^\\s)\\]"\']*', 'gi'), '[hidden]');
  }
  out = out.replace(/https?:\/\/[^\s/)\]"']*\.(?:ts\.net|trycloudflare\.com)[^\s)\]"']*/gi, '[hidden]');
  if (currentPin && currentPin.length >= 4) {
    out = out.split(currentPin).join('••••••');
  }
  if (currentStaticSecret && currentStaticSecret.length >= 8) {
    out = out.split(currentStaticSecret).join('[hidden]');
  }
  out = out.replace(/\blaca_(?:at|rt)_[A-Za-z0-9_-]+/g, '[hidden]');
  return out;
}
function renderTunnelNote() {
  const act = document.getElementById('tunnel-action');
  const textEl = document.getElementById('tunnel-note-text');
  const timerEl = document.getElementById('tunnel-note-timer');
  const badge = document.getElementById('tunnel-badge');
  const modalBadge = document.getElementById('logs-modal-badge');
  const modalTimer = document.getElementById('logs-modal-timer');
  const processing = isTunnelProcessing(lastTunnelState);
  const elapsedStr = (processing && tunnelPhaseStartedMs > 0) ? '(' + fmtElapsed(Date.now() - tunnelPhaseStartedMs) + ')' : '';

  const badgeTxt = `${lastTunnelProvider}: ${lastTunnelState || 'unknown'}`;
  const badgeCls = 'tag ' + (lastTunnelState === 'running' ? 'ok' : (String(lastTunnelState).startsWith('needs_') || processing ? 'warn' : (lastTunnelState === 'error' ? 'err' : '')));
  if (badge) {
    badge.className = badgeCls;
    badge.title = badgeTxt;
    badge.innerHTML = (processing ? '<span class="status-pulse" aria-hidden="true"></span>' : '') + esc(badgeTxt);
  }
  if (modalBadge) {
    modalBadge.className = badgeCls;
    modalBadge.innerHTML = (processing ? '<span class="status-pulse" aria-hidden="true"></span>' : '') + esc(badgeTxt);
  }
  if (modalTimer) {
    modalTimer.textContent = elapsedStr;
  }

  if (!act || act.classList.contains('action')) {
    if (timerEl) timerEl.textContent = elapsedStr;
    return;
  }
  const safeText = redactLogText(lastTunnelDetail || 'Waiting for tunnel status...', urlRevealed);
  if (processing) {
    act.className = 'tunnel-note is-processing';
    act.setAttribute('role', 'button');
    act.setAttribute('tabindex', '0');
    act.setAttribute('title', 'Click to view live processing logs');
    const existingSpin = act.querySelector('.laca-spinner');
    if (!existingSpin) {
      const sp = document.createElement('span');
      sp.className = 'laca-spinner';
      sp.setAttribute('aria-hidden', 'true');
      act.prepend(sp);
    }
  } else {
    act.className = 'tunnel-note';
    act.removeAttribute('role');
    act.removeAttribute('tabindex');
    act.removeAttribute('title');
    const existingSpin = act.querySelector('.laca-spinner');
    if (existingSpin) existingSpin.remove();
  }
  if (textEl) textEl.textContent = safeText;
  if (timerEl) timerEl.textContent = elapsedStr;
}

const EYE_SHOW_SVG = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>';
const EYE_HIDE_SVG = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M17.94 17.94A10.94 10.94 0 0 1 12 19c-6.5 0-10-7-10-7a21.8 21.8 0 0 1 5.06-5.94"/><path d="M9.9 4.24A10.94 10.94 0 0 1 12 5c6.5 0 10 7 10 7a21.8 21.8 0 0 1-2.16 3.19"/><path d="M14.12 14.12a3 3 0 1 1-4.24-4.24"/><line x1="2" y1="2" x2="22" y2="22"/></svg>';
const ICON_PLAY = '<svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><polygon points="6,4 20,12 6,20"/></svg>';
const ICON_STOP = '<svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="5" y="5" width="14" height="14"/></svg>';
const ICON_RESTART = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10"/></svg>';
const ICON_DISABLE = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><circle cx="12" cy="12" r="9"/><line x1="5.6" y1="5.6" x2="18.4" y2="18.4"/></svg>';
const ICON_ENABLE = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><path d="M12 2v10"/><path d="M18.36 6.64a9 9 0 1 1-12.73 0"/></svg>';
const ICON_REVOKE = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14H6L5 6"/><path d="M9 6V4h6v2"/></svg>';

function triggerPinRotateEffect(el) {
  if (!el) return;
  el.classList.add('is-rotating');
  clearTimeout(pinBlurTimer);
  pinBlurTimer = setTimeout(() => el.classList.remove('is-rotating'), 180);
}

function updatePinCountdownFrame() {
  const fill = document.getElementById('pin-timer-fill');
  const label = document.getElementById('pin-countdown');
  if (!pinExpiresLocalMs) {
    if (fill) fill.style.transform = 'scaleX(0)';
    if (label) label.textContent = '--s';
    pinRafId = null;
    return;
  }
  const rem = Math.max(0, pinExpiresLocalMs - Date.now());
  const ratio = Math.max(0, Math.min(1, rem / pinIntervalMs));
  const secs = Math.ceil(rem / 1000);
  const expiring = secs <= 5;
  if (fill) {
    fill.style.transform = 'scaleX(' + ratio.toFixed(4) + ')';
    fill.classList.toggle('is-expiring', expiring);
  }
  if (label) {
    label.textContent = secs + 's';
    label.classList.toggle('is-expiring', expiring);
  }
  if (rem <= 0 && !pinAutoFetching && (Date.now() - lastPinAutoFetchMs > 500)) {
    pinAutoFetching = true;
    lastPinAutoFetchMs = Date.now();
    loadStatus().finally(() => { pinAutoFetching = false; });
  }
  if (!document.hidden) {
    pinRafId = requestAnimationFrame(updatePinCountdownFrame);
  } else {
    pinRafId = null;
  }
}

function startPinCountdown() {
  if (pinRafId !== null || document.hidden || !pinExpiresLocalMs) return;
  pinRafId = requestAnimationFrame(updatePinCountdownFrame);
}

function syncPinTimerFromPayload(d) {
  if (typeof d.pin_interval_secs === 'number' && d.pin_interval_secs > 0) {
    pinIntervalMs = d.pin_interval_secs * 1000;
  }
  if (typeof d.pin_remaining_ms === 'number' && d.pin_remaining_ms >= 0) {
    pinExpiresLocalMs = Date.now() + d.pin_remaining_ms;
  } else if (d.pin_expires_at) {
    const parsed = Date.parse(d.pin_expires_at);
    if (!Number.isNaN(parsed)) pinExpiresLocalMs = parsed;
  }
  startPinCountdown();
}

function renderSecrets() {
  const urlEl = document.getElementById('mcp-url');
  const urlBtn = document.getElementById('btn-toggle-url');
  if (urlRevealed) {
    urlEl.textContent = currentMcpUrl || 'Waiting for status...';
    urlEl.classList.remove('is-masked');
    urlBtn.setAttribute('aria-pressed', 'true');
    urlBtn.setAttribute('aria-label', 'Hide MCP URL');
    urlBtn.title = 'Hide MCP URL';
    urlBtn.innerHTML = EYE_HIDE_SVG;
  } else {
    urlEl.textContent = currentMcpUrl ? '••••••••••••••••••••••••••••••' : '••••••••••••••••••••••••••••••';
    urlEl.classList.add('is-masked');
    urlBtn.setAttribute('aria-pressed', 'false');
    urlBtn.setAttribute('aria-label', 'Show MCP URL');
    urlBtn.title = 'Show MCP URL';
    urlBtn.innerHTML = EYE_SHOW_SVG;
  }

  const pinEl = document.getElementById('setup-pin');
  const pinBtn = document.getElementById('btn-toggle-pin');
  const pinChanged = Boolean(lastSeenPin && currentPin && lastSeenPin !== currentPin);
  lastSeenPin = currentPin || lastSeenPin;
  if (pinRevealed) {
    if (pinChanged) triggerPinRotateEffect(pinEl);
    pinEl.textContent = currentPin || '------';
    pinEl.classList.remove('is-masked');
    pinBtn.setAttribute('aria-pressed', 'true');
    pinBtn.setAttribute('aria-label', 'Hide Approval PIN');
    pinBtn.title = 'Hide Approval PIN';
    pinBtn.innerHTML = EYE_HIDE_SVG;
  } else {
    pinEl.textContent = '••••••';
    pinEl.classList.add('is-masked');
    pinBtn.setAttribute('aria-pressed', 'false');
    pinBtn.setAttribute('aria-label', 'Show Approval PIN');
    pinBtn.title = 'Show Approval PIN';
    pinBtn.innerHTML = EYE_SHOW_SVG;
  }

  renderTunnelNote();
}

function fmtNum(v) {
  const n = Number(v);
  return Number.isFinite(n) ? numFmt.format(n) : '0';
}

function fmtTime(ts) {
  if (!ts) return '--';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime()) || d.getUTCFullYear() < 2000) return '--';
  return d.toLocaleTimeString();
}

function safeHref(url) {
  try {
    const u = new URL(String(url), window.location.origin);
    return (u.protocol === 'https:' || u.protocol === 'http:') ? u.href : '';
  } catch (_) {
    return '';
  }
}

function esc(v) {
  return String(v == null ? '' : v)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function scheduleToastHide(ms) {
  clearTimeout(toastTimer);
  toastRemaining = ms;
  toastStartedAt = Date.now();
  if (document.hidden || toastPaused) return;
  toastTimer = setTimeout(() => {
    document.getElementById('toast').className = 'toast';
    toastRemaining = 0;
  }, ms);
}

function showToast(msg, isErr) {
  const el = document.getElementById('toast');
  el.textContent = msg;
  el.className = 'toast show' + (isErr ? ' err' : '');
  scheduleToastHide(2800);
}

const toastEl = document.getElementById('toast');
toastEl.addEventListener('mouseenter', () => {
  if (!toastRemaining) return;
  toastPaused = true;
  clearTimeout(toastTimer);
  toastRemaining = Math.max(400, toastRemaining - (Date.now() - toastStartedAt));
});
toastEl.addEventListener('mouseleave', () => {
  if (!toastPaused) return;
  toastPaused = false;
  if (toastRemaining > 0) scheduleToastHide(toastRemaining);
});
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    if (pinRafId !== null) {
      cancelAnimationFrame(pinRafId);
      pinRafId = null;
    }
    if (toastRemaining > 0) {
      clearTimeout(toastTimer);
      toastRemaining = Math.max(600, toastRemaining - (Date.now() - toastStartedAt));
    }
  } else {
    startPinCountdown();
    if (pinExpiresLocalMs && Date.now() >= pinExpiresLocalMs && !pinAutoFetching) {
      pinAutoFetching = true;
      loadStatus().finally(() => { pinAutoFetching = false; });
    }
    if (toastRemaining > 0 && !toastPaused) {
      scheduleToastHide(toastRemaining);
    }
  }
});

function flashBtnCopied(btn) {
  if (!btn) return;
  if (!btn.dataset.label) btn.dataset.label = btn.textContent;
  btn.textContent = 'Copied';
  clearTimeout(copyTimers.get(btn));
  copyTimers.set(btn, setTimeout(() => { btn.textContent = btn.dataset.label; }, 1600));
}

async function copyRaw(val, label, btn) {
  const txt = String(val || '').trim();
  if (!txt || txt === '------' || txt === 'Waiting for status...' || txt === '--') return;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(txt);
    } else {
      throw new Error('fallback');
    }
    flashBtnCopied(btn);
    showToast(label + ' copied to clipboard.');
  } catch (_) {
    try {
      const ta = document.createElement('textarea');
      ta.value = txt;
      ta.setAttribute('readonly', '');
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand('copy');
      document.body.removeChild(ta);
      if (ok) {
        flashBtnCopied(btn);
        showToast(label + ' copied to clipboard.');
      } else {
        showToast('Clipboard blocked by browser.', true);
      }
    } catch (__) {
      showToast('Clipboard blocked by browser.', true);
    }
  }
}

async function postAction(url, okMsg, btn) {
  let origHtml = '';
  let startedAt = Date.now();
  if (btn) {
    origHtml = btn.innerHTML;
    if (!btn.dataset.busyLabel) {
      const base = (btn.textContent || 'Working').trim();
      btn.dataset.busyLabel = base;
    }
    btn.disabled = true;
    btn.classList.add('is-busy');
    const updateBtn = () => {
      const secs = Math.max(0, Math.floor((Date.now() - startedAt) / 1000));
      btn.innerHTML = '<span class="laca-spinner" aria-hidden="true"></span>' + esc(btn.dataset.busyLabel) + '... (' + secs + 's)';
    };
    updateBtn();
    activeBtnTimers.set(btn, updateBtn);
  }
  try {
    const r = await fetch(url, { method: 'POST' });
    if (!r.ok) throw new Error('HTTP ' + r.status);
    showToast(okMsg);
    await loadStatus();
  } catch (err) {
    showToast('Action failed: ' + err.message, true);
  } finally {
    if (btn) {
      activeBtnTimers.delete(btn);
      btn.classList.remove('is-busy');
      btn.disabled = false;
      btn.innerHTML = origHtml;
    }
  }
}

function setTab(tab) {
  activeTab = tab;
  document.querySelectorAll('.tab-btn').forEach(btn => {
    const selected = btn.dataset.tab === tab;
    btn.setAttribute('aria-selected', selected ? 'true' : 'false');
    btn.setAttribute('tabindex', selected ? '0' : '-1');
  });
  ['events', 'skills', 'tasks', 'tools', 'clients', 'scopes'].forEach(id => {
    document.getElementById('panel-' + id).classList.toggle('hidden', id !== tab);
  });
  if (tab === 'scopes') loadScopeRoots();
  if (lastData) renderTables(lastData, true);
}

function filterQuery() {
  return (document.getElementById('search-box').value || '').trim().toLowerCase();
}

function setEmptyState(id, show, hasFilter, defaultTitle, defaultMsg) {
  const el = document.getElementById(id);
  el.classList.toggle('hidden', !show);
  if (!show) return;
  if (hasFilter) {
    el.innerHTML = '<strong>No matching records</strong><span>Clear the filter to show all items.</span><div style="margin-top:14px"><button class="btn" type="button" data-clear-filter="1">Clear Filter</button></div>';
    const btn = el.querySelector('[data-clear-filter]');
    if (btn) btn.addEventListener('click', () => {
      const box = document.getElementById('search-box');
      box.value = '';
      box.focus();
      if (lastData) renderTables(lastData, true);
      if (activeTab === 'tools' && typeof renderToolsExplorer === 'function') renderToolsExplorer();
    });
  } else {
    el.innerHTML = '<strong>' + esc(defaultTitle) + '</strong><span>' + esc(defaultMsg) + '</span>';
  }
}

function midTrunc(v, maxLen) {
  const s = String(v == null ? '' : v);
  if (s.length <= maxLen) return s;
  const keep = Math.max(4, Math.floor((maxLen - 3) / 2));
  return s.slice(0, keep) + '...' + s.slice(s.length - keep);
}

function cellBtn(label, fullVal, displayVal, extraClass) {
  const full = String(fullVal == null || fullVal === '' ? '--' : fullVal);
  const shown = String(displayVal == null || displayVal === '' ? full : displayVal);
  const cls = 'cell-btn' + (extraClass ? ' ' + extraClass : '');
  return `<button class="${cls}" type="button" data-inspect-label="${esc(label)}" data-inspect-value="${esc(full)}" title="${esc(full)}" dir="auto">${esc(shown)}</button>`;
}

function renderTables(d, force) {
  const q = filterQuery();
  const dsSig = (d.downstream_status || []).map(s => `${s.name}:${s.state}:${s.enabled !== false ? 1 : 0}:${s.connected ? 1 : 0}:${s.cached_tools}:${s.last_latency_ms || ''}:${s.last_error || ''}`).join('|');
  const clSig = (d.oauth_clients || []).map(c => `${c.client_id}:${c.active_tokens || 0}`).join('|');
  const busySig = Array.from(mcpBusyServers.entries()).map(([k, v]) => `${k}=${v}`).join(',');
  const evHead = d.events && d.events[0] ? `${d.events[0].id || ''}:${d.events[0].timestamp || ''}` : '';
  const key = JSON.stringify([activeTab, q, (d.events || []).length, evHead, d.skills_total, (d.tasks || []).length, dsSig, clSig, busySig]);
  if (!force && key === lastRenderKey) return;
  lastRenderKey = key;

  // Events
  const allEvents = d.events || [];
  const events = allEvents.filter(e =>
    !q ||
    String(e.kind || '').toLowerCase().includes(q) ||
    String(e.summary || '').toLowerCase().includes(q)
  );
  const shownEvents = events.slice(0, 100);
  document.getElementById('count-events').textContent = fmtNum(allEvents.length);
  document.getElementById('events-note').textContent = q
    ? `Showing ${fmtNum(shownEvents.length)} of ${fmtNum(allEvents.length)} matching events`
    : (allEvents.length > 100 ? `Showing latest 100 of ${fmtNum(allEvents.length)} events (polling every 3s)` : 'Polling /api/local/status every 3s');
  const evBody = document.getElementById('events-body');
  evBody.innerHTML = shownEvents.map(e => {
    const time = fmtTime(e.timestamp);
    const lat = e.latency_ms != null ? fmtNum(e.latency_ms) + 'ms' : '--';
    const cls = e.is_error ? ' class="is-error"' : '';
    const tagCls = e.is_error ? 'err' : 'plain';
    const summaryText = e.summary || '--';
    const hasDetail = Boolean(e.has_detail && e.id != null);
    const summaryCell = hasDetail
      ? `<div class="event-summary-wrap"><button class="cell-btn" type="button" data-open-event-id="${esc(e.id)}" title="${esc(summaryText)}" dir="auto">${esc(summaryText)}</button><button class="event-json-chip" type="button" data-open-event-id="${esc(e.id)}" aria-label="View JSON details for ${esc(summaryText)}" title="Inspect request & response JSON">JSON</button></div>`
      : cellBtn('Event Summary', summaryText);
    return `<tr${cls}>
      <td class="td-mono td-muted">${esc(time)}</td>
      <td><span class="tag ${tagCls}" title="${esc(e.kind || 'event')}">${esc(e.kind || 'event')}</span></td>
      <td>${summaryCell}</td>
      <td class="td-mono td-muted">${esc(lat)}</td>
    </tr>`;
  }).join('');
  setEmptyState('events-empty', events.length === 0, Boolean(q && allEvents.length > 0), 'No events recorded yet', 'Connect Gemini, ChatGPT, Claude, or Grok Web to see live MCP and OAuth requests.');

  // Skills
  const allSkills = d.skills || [];
  const skills = allSkills.filter(s =>
    !q ||
    String(s.name || '').toLowerCase().includes(q) ||
    String(s.source || '').toLowerCase().includes(q) ||
    String(s.description || '').toLowerCase().includes(q)
  );
  document.getElementById('count-skills').textContent = fmtNum(d.skills_total || 0);
  document.getElementById('skills-body').innerHTML = skills.slice(0, 100).map(s =>
    `<tr>
      <td class="td-mono">${cellBtn('Skill Name', s.name || '--')}</td>
      <td><span class="tag plain">${esc(s.source || 'unknown')}</span></td>
      <td class="td-muted">${cellBtn('Skill Description', s.description || '--')}</td>
    </tr>`
  ).join('');
  setEmptyState('skills-empty', skills.length === 0, Boolean(q && allSkills.length > 0), 'No skills found', 'Add SKILL.md files to a configured skills directory and click Rescan Skills.');

  // Tasks & Sessions
  const allTasks = d.tasks || [];
  const tasks = allTasks.filter(t =>
    !q ||
    String(t.task_id || '').toLowerCase().includes(q) ||
    String(t.kind || '').toLowerCase().includes(q) ||
    String(t.status || '').toLowerCase().includes(q) ||
    String(t.description || '').toLowerCase().includes(q)
  );
  document.getElementById('count-tasks').textContent = fmtNum(allTasks.length);
  document.getElementById('default-cwd').textContent = d.default_cwd || '--';
  const cwds = (d.active_cwds && d.active_cwds.length) ? d.active_cwds : [d.default_cwd || '--'];
  document.getElementById('active-cwds').innerHTML = cwds.map(w => `<div class="cwd-item" dir="auto">${esc(w)}</div>`).join('');
  document.getElementById('tasks-body').innerHTML = tasks.slice(0, 100).map(t => {
    const st = String(t.status || '').toLowerCase();
    const stCls = st === 'completed' || st === 'done' ? 'ok' : (st === 'failed' || st === 'cancelled' || st === 'stopped' ? 'err' : 'accent');
    const tid = t.task_id || '';
    const linkedEv = t.completion_event_id || t.origin_event_id;
    const chipText = linkedEv ? `JSON · #${linkedEv}` : 'Inspect';
    const chipTitle = linkedEv
      ? `Open related Event Detail (#${linkedEv}) & Terminal Field Viewer for ${tid}`
      : `Open Live Task Detail & Terminal Field Viewer for ${tid}`;
    return `<tr>
      <td class="td-mono">${cellBtn('Task ID', tid || '--', midTrunc(tid || '--', 20))}</td>
      <td><span class="tag plain">${esc(t.kind || 'task')}</span></td>
      <td><span class="tag ${stCls}">${esc(t.status || 'unknown')}</span></td>
      <td>${cellBtn('Task Description', t.description || '--')}</td>
      <td class="td-mono td-muted">${esc(fmtNum(t.total_lines))}</td>
      <td><button class="event-json-chip" type="button" data-open-task-id="${esc(tid)}" title="${esc(chipTitle)}" aria-label="${esc(chipTitle)}">${esc(chipText)}</button></td>
    </tr>`;
  }).join('');
  setEmptyState('tasks-empty', tasks.length === 0, Boolean(q && allTasks.length > 0), 'No background tasks', 'Background shell commands, monitors, and async agents appear here while running.');

  // Downstream MCPs + OAuth Clients
  const allDs = d.downstream_status || [];
  const ds = allDs.filter(s =>
    !q ||
    String(s.name || '').toLowerCase().includes(q) ||
    String(s.state || '').toLowerCase().includes(q) ||
    String(s.launch_mode || '').toLowerCase().includes(q)
  );
  document.getElementById('downstream-body').innerHTML = ds.map(s => {
    const enabled = s.enabled !== false;
    const state = String(s.state || (enabled ? 'idle' : 'disabled')).toLowerCase();
    const cls = state === 'ready' ? 'ok' : (state === 'error' ? 'err' : (state === 'warming' ? 'warn' : 'plain'));
    const lat = s.last_latency_ms != null ? fmtNum(s.last_latency_ms) + 'ms' : '--';
    const detail = s.last_error ? `${s.name}\nState: ${state}\nError: ${s.last_error}` : s.name;
    const busyAction = mcpBusyServers.get(s.name) || '';
    const busy = Boolean(busyAction);
    const disAttr = busy ? ' disabled' : '';
    const srvAttr = esc(s.name || '');
    const btnLbl = (act, icon, label) => busyAction === act
      ? `<span class="laca-spinner" aria-hidden="true"></span>${label}...`
      : `${icon}${label}`;
    let actionsHtml = '';
    if (!enabled) {
      actionsHtml = `<button class="btn btn-compact" type="button" data-view-tools-server="${srvAttr}" aria-label="View tools for ${srvAttr}" title="Inspect cached tools for ${srvAttr}">Tools</button><button class="btn btn-compact btn-enable${busyAction === 'enable' ? ' is-busy' : ''}" type="button" data-mcp-action="enable" data-mcp-server="${srvAttr}" aria-label="Enable ${srvAttr}" title="Enable ${srvAttr} (persists across restarts)"${disAttr}>${btnLbl('enable', ICON_ENABLE, 'Enable')}</button>`;
    } else {
      const isStoppedOrIdle = state === 'stopped' || state === 'idle';
      const toggleBtn = isStoppedOrIdle
        ? `<button class="btn btn-compact btn-start${busyAction === 'start' ? ' is-busy' : ''}" type="button" data-mcp-action="start" data-mcp-server="${srvAttr}" aria-label="Start ${srvAttr}" title="Start ${srvAttr}"${disAttr}>${btnLbl('start', ICON_PLAY, 'Start')}</button>`
        : `<button class="btn btn-compact btn-stop${busyAction === 'stop' ? ' is-busy' : ''}" type="button" data-mcp-action="stop" data-mcp-server="${srvAttr}" aria-label="Stop ${srvAttr}" title="Stop ${srvAttr} (in-memory until Start or restart)"${disAttr}>${btnLbl('stop', ICON_STOP, 'Stop')}</button>`;
      actionsHtml = `<button class="btn btn-compact" type="button" data-view-tools-server="${srvAttr}" aria-label="View tools for ${srvAttr}" title="Inspect tools for ${srvAttr}">Tools</button>${toggleBtn}<button class="btn btn-compact${busyAction === 'restart' ? ' is-busy' : ''}" type="button" data-mcp-action="restart" data-mcp-server="${srvAttr}" aria-label="Restart ${srvAttr}" title="Reconnect and refresh tools for ${srvAttr}"${disAttr}>${btnLbl('restart', ICON_RESTART, 'Restart')}</button><button class="btn btn-compact btn-muted${busyAction === 'disable' ? ' is-busy' : ''}" type="button" data-mcp-action="disable" data-mcp-server="${srvAttr}" aria-label="Disable ${srvAttr}" title="Disable ${srvAttr} (persists across restarts)"${disAttr}>${btnLbl('disable', ICON_DISABLE, 'Disable')}</button>`;
    }
    const rowCls = enabled ? '' : ' class="is-disabled"';
    return `<tr${rowCls}>
      <td class="td-mono">${cellBtn('Downstream MCP', detail, s.name || '--')}</td>
      <td class="td-mono td-muted">${esc(s.launch_mode || '--')}</td>
      <td class="td-mono">${esc(fmtNum(s.cached_tools))}</td>
      <td class="td-mono td-muted">${esc(lat)}</td>
      <td><span class="tag ${cls}">${esc(state)}</span></td>
      <td><div class="row-actions">${actionsHtml}</div></td>
    </tr>`;
  }).join('');
  setEmptyState('downstream-empty', ds.length === 0, Boolean(q && allDs.length > 0), 'No downstream MCP servers configured', 'Configure external MCP servers in config.toml or your local MCP config files.');

  const allClients = d.oauth_clients || [];
  const clients = allClients.filter(c => {
    if (!q) return true;
    const uris = Array.isArray(c.redirect_uris) ? c.redirect_uris.join(' ') : '';
    return String(c.client_name || '').toLowerCase().includes(q) ||
      String(c.client_id || '').toLowerCase().includes(q) ||
      String(c.token_endpoint_auth_method || '').toLowerCase().includes(q) ||
      uris.toLowerCase().includes(q);
  });
  document.getElementById('count-clients').textContent = fmtNum(allClients.length);
  document.getElementById('clients-body').innerHTML = clients.map(c => {
    const uriList = Array.isArray(c.redirect_uris) ? c.redirect_uris : [];
    const urisFull = uriList.join('\n') || '--';
    const urisPreview = uriList.length ? (uriList.length > 1 ? `${uriList[0]} (+${uriList.length - 1})` : uriList[0]) : '--';
    const cid = c.client_id || '--';
    const cname = c.client_name || 'Unnamed client';
    const tokCount = Number(c.active_tokens || 0);
    const tokCls = tokCount > 0 ? 'has-tokens' : 'is-zero';
    const revokeDisabled = tokCount <= 0 ? ' disabled' : '';
    const revokeTitle = tokCount > 0
      ? `Revoke ${tokCount} active token(s) for ${cname}`
      : 'No active tokens';
    return `<tr>
      <td>${cellBtn('Client Name', cname)}</td>
      <td class="td-mono td-muted">${cellBtn('Client ID', cid, midTrunc(cid, 22))}</td>
      <td class="td-mono td-muted" title="${esc(c.token_endpoint_auth_method || '--')}">${esc(c.token_endpoint_auth_method || '--')}</td>
      <td><span class="token-count ${tokCls}">${esc(fmtNum(tokCount))}</span></td>
      <td class="td-mono td-muted">${cellBtn('Redirect URIs', urisFull, urisPreview)}</td>
      <td><button class="btn btn-compact btn-danger" type="button" data-revoke-client-id="${esc(cid)}" data-revoke-client-name="${esc(cname)}" data-revoke-client-count="${esc(tokCount)}" aria-label="Revoke tokens for ${esc(cname)}" title="${esc(revokeTitle)}"${revokeDisabled}>${ICON_REVOKE}Revoke</button></td>
    </tr>`;
  }).join('');
  setEmptyState('clients-empty', clients.length === 0, Boolean(q && allClients.length > 0), 'No registered OAuth clients', 'Clients registered via RFC 7591 DCR appear here after connecting.');

  // Access Scopes
  const allScopes = d.allowed_paths || [];
  const scopes = allScopes.filter(sc =>
    !q ||
    String(sc.path || '').toLowerCase().includes(q) ||
    String(sc.kind || '').toLowerCase().includes(q)
  );
  const restricted = allScopes.length > 0;
  document.getElementById('count-scopes').textContent = restricted ? fmtNum(allScopes.length) : 'ALL';
  const heroFs = document.getElementById('hero-fs-btn');
  if (heroFs) {
    heroFs.textContent = restricted ? `${fmtNum(allScopes.length)} ${allScopes.length === 1 ? 'scope' : 'scopes'}` : 'Any directory';
    heroFs.className = 'tag plain hero-fs-btn ' + (restricted ? 'warn' : 'ok');
  }
  const policyTag = document.getElementById('scope-policy-tag');
  const policyDesc = document.getElementById('scope-policy-desc');
  const clearBtn = document.getElementById('btn-scopes-clear');
  if (policyTag && policyDesc && clearBtn) {
    if (restricted) {
      policyTag.textContent = 'RESTRICTED';
      policyTag.className = 'tag warn plain';
      policyDesc.textContent = `Only ${fmtNum(allScopes.length)} granted ${allScopes.length === 1 ? 'scope is' : 'scopes are'} accessible (symlinks and Bash CWD enforced).`;
      clearBtn.classList.remove('hidden');
    } else {
      policyTag.textContent = 'UNRESTRICTED';
      policyTag.className = 'tag ok plain';
      policyDesc.textContent = 'No scopes configured — whole local machine is granted (OAuth secrets & raw devices remain blocked).';
      clearBtn.classList.add('hidden');
    }
  }
  document.getElementById('scopes-body').innerHTML = scopes.map(sc => {
    const p = sc.path || '';
    const statusCls = sc.exists ? 'ok' : 'err';
    const statusTxt = sc.exists ? 'Active' : 'Missing';
    return `<tr>
      <td class="td-mono">${cellBtn('Granted Scope', p)}</td>
      <td><span class="tag plain">${esc(sc.kind || 'directory')}</span></td>
      <td><span class="tag ${statusCls}">${statusTxt}</span></td>
      <td><button class="btn" type="button" data-remove-scope="${esc(p)}">Remove</button></td>
    </tr>`;
  }).join('');
  setEmptyState('scopes-empty', scopes.length === 0, Boolean(q && allScopes.length > 0), 'Whole machine granted', 'Add a directory or drive above to restrict MCP tools and Bash working directories to those scopes only.');
}

async function loadStatus() {
  try {
    const r = await fetch('/api/local/status');
    if (!r.ok) throw new Error('HTTP ' + r.status);
    const d = await r.json();
    lastData = d;

    document.getElementById('sync-error').classList.add('hidden');
    if (typeof syncV06FromStatus === 'function') syncV06FromStatus(d);
    const srv = document.getElementById('server-name');
    srv.textContent = d.server_name || 'laca';
    srv.title = d.server_name || 'laca';

    const t = d.tunnel || { provider: 'none', state: 'unknown' };
    lastTunnelProvider = t.provider || 'none';
    lastTunnelState = t.state || 'unknown';
    lastTunnelDetail = t.detail || '';
    const phaseKey = lastTunnelProvider + '|' + lastTunnelState + '|' + lastTunnelDetail;
    if (t.phase_started_at) {
      const parsed = Date.parse(t.phase_started_at);
      if (!Number.isNaN(parsed)) tunnelPhaseStartedMs = parsed;
    } else if (phaseKey !== lastTunnelPhaseKey) {
      tunnelPhaseStartedMs = Date.now();
    }
    lastTunnelPhaseKey = phaseKey;

    const isPublic = Boolean(t.mcp_url && t.state === 'running');
    document.getElementById('endpoint-kind').textContent = isPublic ? 'PUBLIC HTTPS TUNNEL' : 'LOCAL ONLY';
    currentMcpUrl = isPublic ? t.mcp_url : (d.local_url || t.mcp_url || '');
    currentPublicBaseUrl = t.public_url ? String(t.public_url).replace(/\/+$/, '') : '';
    currentPin = d.setup_pin || '';
    syncPinTimerFromPayload(d);
    currentStaticSecret = (d.static_client && d.static_client.client_secret) ? String(d.static_client.client_secret) : '';
    renderSecrets();
    document.getElementById('shell-name').textContent = d.shell || '--';

    const cm = document.getElementById('confirm-mode');
    cm.textContent = d.trust_annotations ? 'relaxed' : 'standard';
    cm.className = 'tag plain ' + (d.trust_annotations ? 'warn' : 'ok');

    const act = document.getElementById('tunnel-action');
    const authHref = t.auth_url ? safeHref(t.auth_url) : '';
    const funnelHref = t.funnel_enable_url ? safeHref(t.funnel_enable_url) : '';
    if (authHref) {
      act.className = 'tunnel-note action';
      act.removeAttribute('role');
      act.removeAttribute('tabindex');
      act.innerHTML = `<span class="laca-spinner" aria-hidden="true"></span><span id="tunnel-note-text">Action required: <a href="${esc(authHref)}" target="_blank" rel="noreferrer">Sign in to Tailscale</a></span><span id="tunnel-note-timer" class="tunnel-note-timer"></span>`;
    } else if (funnelHref) {
      act.className = 'tunnel-note action';
      act.removeAttribute('role');
      act.removeAttribute('tabindex');
      act.innerHTML = `<span class="laca-spinner" aria-hidden="true"></span><span id="tunnel-note-text">Action required: <a href="${esc(funnelHref)}" target="_blank" rel="noreferrer">Enable Tailscale Funnel</a></span><span id="tunnel-note-timer" class="tunnel-note-timer"></span>`;
    } else {
      if (act.classList.contains('action')) {
        act.className = 'tunnel-note';
        act.innerHTML = '<span id="tunnel-note-text"></span><span id="tunnel-note-timer" class="tunnel-note-timer"></span>';
      }
      renderTunnelNote();
    }

    // KPI strip
    const clientsCount = (d.oauth_clients || []).length;
    const dsList = d.downstream_status || [];
    const dsReady = dsList.filter(s => s.state === 'ready').length;
    const taskList = d.tasks || [];
    const taskRunning = taskList.filter(x => String(x.status).toLowerCase() === 'running').length;

    document.getElementById('kpi-tokens').textContent = fmtNum(d.active_tokens);
    document.getElementById('kpi-clients-sub').textContent = fmtNum(clientsCount) + (clientsCount === 1 ? ' registered client' : ' registered clients');
    document.getElementById('kpi-skills').textContent = fmtNum(d.skills_total);
    document.getElementById('kpi-downstream').textContent = fmtNum((d.downstream_servers || []).length);
    document.getElementById('kpi-downstream-sub').textContent = fmtNum(dsReady) + ' ready';
    document.getElementById('kpi-tasks').textContent = fmtNum(taskList.length);
    document.getElementById('kpi-tasks-sub').textContent = fmtNum(taskRunning) + ' running';

    document.getElementById('last-sync').textContent = 'Synced ' + new Date().toLocaleTimeString();
    renderTables(d, false);
  } catch (err) {
    document.getElementById('last-sync').textContent = 'Sync error';
    const banner = document.getElementById('sync-error');
    document.getElementById('sync-error-msg').textContent = 'Unable to reach /api/local/status (' + err.message + ').';
    banner.classList.remove('hidden');
  }
}

document.getElementById('btn-toggle-url').addEventListener('click', () => { urlRevealed = !urlRevealed; renderSecrets(); });
document.getElementById('btn-toggle-pin').addEventListener('click', () => { pinRevealed = !pinRevealed; renderSecrets(); });
document.getElementById('btn-copy-url').addEventListener('click', (e) => copyRaw(currentMcpUrl, 'MCP URL', e.currentTarget));
document.getElementById('btn-copy-pin').addEventListener('click', (e) => copyRaw(currentPin, 'Approval PIN', e.currentTarget));
document.getElementById('btn-rotate-pin').addEventListener('click', (e) => postAction('/api/local/rotate-pin', 'Approval PIN rotated.', e.currentTarget));
document.getElementById('btn-rescan-skills').addEventListener('click', (e) => postAction('/api/local/refresh-skills', 'Skills rescanned.', e.currentTarget));
document.getElementById('btn-refresh-mcps').addEventListener('click', (e) => postAction('/api/local/downstream/refresh', 'Downstream MCPs refreshed.', e.currentTarget));
document.getElementById('btn-refresh-now').addEventListener('click', () => loadStatus());
document.getElementById('btn-retry-sync').addEventListener('click', () => loadStatus());
document.getElementById('search-box').addEventListener('input', () => { if (lastData) renderTables(lastData, true); });

const tabButtons = Array.from(document.querySelectorAll('.tab-btn'));
tabButtons.forEach((btn, idx) => {
  btn.setAttribute('tabindex', btn.getAttribute('aria-selected') === 'true' ? '0' : '-1');
  btn.addEventListener('click', () => setTab(btn.dataset.tab));
  btn.addEventListener('keydown', (e) => {
    let next = -1;
    if (e.key === 'ArrowRight') next = (idx + 1) % tabButtons.length;
    else if (e.key === 'ArrowLeft') next = (idx - 1 + tabButtons.length) % tabButtons.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = tabButtons.length - 1;
    if (next >= 0) {
      e.preventDefault();
      setTab(tabButtons[next].dataset.tab);
      tabButtons[next].focus();
    }
  });
});

const modal = document.getElementById('revoke-modal');
function openRevokeModal(mode, clientId, clientName, tokenCount) {
  revokeModalMode = mode || 'all';
  revokeTargetClientId = clientId || '';
  revokeTargetClientName = clientName || '';
  const titleEl = document.getElementById('revoke-title');
  const descEl = document.getElementById('revoke-desc');
  const confirmEl = document.getElementById('btn-revoke-confirm');
  if (revokeModalMode === 'client') {
    const n = Number(tokenCount || 0);
    titleEl.textContent = `Revoke tokens for "${revokeTargetClientName || revokeTargetClientId}"?`;
    descEl.textContent = `This immediately invalidates ${fmtNum(n)} active ${n === 1 ? 'token' : 'tokens'} for this client. Your Approval PIN stays unchanged.`;
    confirmEl.textContent = 'Revoke Tokens';
  } else {
    titleEl.textContent = 'Revoke all OAuth tokens?';
    descEl.textContent = 'This immediately invalidates all active tokens and rotates your 6-digit Approval PIN. Connected clients must re-authorize.';
    confirmEl.textContent = 'Revoke & Rotate';
  }
  lastFocusBeforeModal = document.activeElement;
  document.body.style.overflow = 'hidden';
  modal.classList.add('open');
  document.getElementById('btn-revoke-cancel').focus();
}
function closeModal() {
  modal.classList.remove('open');
  document.body.style.overflow = '';
  if (lastFocusBeforeModal && typeof lastFocusBeforeModal.focus === 'function') {
    lastFocusBeforeModal.focus();
  }
}
document.getElementById('btn-revoke-open').addEventListener('click', () => openRevokeModal('all'));
document.getElementById('btn-revoke-cancel').addEventListener('click', closeModal);
modal.addEventListener('click', (e) => { if (e.target === modal) closeModal(); });

async function runDownstreamAction(server, action) {
  if (!server || !action || mcpBusyServers.has(server)) return;
  mcpBusyServers.set(server, action);
  if (lastData) renderTables(lastData, true);
  try {
    const r = await fetch('/api/local/downstream/action', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ server, action }),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok || body.ok === false) {
      throw new Error(body.error || ('HTTP ' + r.status));
    }
    const labels = {
      start: `Started "${server}"`,
      stop: `Stopped "${server}"`,
      restart: `Restarted "${server}"`,
      enable: `Enabled "${server}"`,
      disable: `Disabled "${server}"`,
    };
    const suffix = typeof body.tools === 'number' ? ` (${fmtNum(body.tools)} tools)` : '';
    showToast((labels[action] || `${action} "${server}"`) + suffix + '.');
  } catch (err) {
    showToast(`MCP ${action} failed for "${server}": ${err.message}`, true);
  } finally {
    mcpBusyServers.delete(server);
    await loadStatus();
  }
}

document.addEventListener('click', (e) => {
  const revBtn = e.target.closest('[data-revoke-client-id]');
  if (revBtn && !revBtn.disabled) {
    openRevokeModal(
      'client',
      revBtn.dataset.revokeClientId,
      revBtn.dataset.revokeClientName,
      revBtn.dataset.revokeClientCount
    );
    return;
  }
  const mcpBtn = e.target.closest('[data-mcp-action]');
  if (mcpBtn && !mcpBtn.disabled) {
    runDownstreamAction(mcpBtn.dataset.mcpServer, mcpBtn.dataset.mcpAction);
  }
});
const inspectModal = document.getElementById('inspect-modal');
let inspectValue = '';
function openInspect(label, value) {
  lastFocusBeforeModal = document.activeElement;
  inspectValue = String(value == null ? '' : value);
  document.getElementById('inspect-title').textContent = label || 'Details';
  document.getElementById('inspect-value').textContent = inspectValue;
  document.body.style.overflow = 'hidden';
  inspectModal.classList.add('open');
  document.getElementById('btn-inspect-copy').focus();
}
function closeInspect() {
  inspectModal.classList.remove('open');
  document.body.style.overflow = '';
  if (lastFocusBeforeModal && typeof lastFocusBeforeModal.focus === 'function') {
    lastFocusBeforeModal.focus();
  }
}
document.addEventListener('click', (e) => {
  const btn = e.target.closest('[data-inspect-value]');
  if (!btn) return;
  openInspect(btn.dataset.inspectLabel || 'Details', btn.dataset.inspectValue || '');
});
document.getElementById('btn-inspect-close').addEventListener('click', closeInspect);
document.getElementById('btn-inspect-copy').addEventListener('click', (e) => copyRaw(inspectValue, 'Value', e.currentTarget));
inspectModal.addEventListener('click', (e) => { if (e.target === inspectModal) closeInspect(); });

// Access Scopes management + native OS folder picker
async function postScopeAction(payload, okMsg) {
  try {
    const r = await fetch('/api/local/scopes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok || body.ok === false) {
      throw new Error(body.error || ('HTTP ' + r.status));
    }
    showToast(okMsg);
    await loadStatus();
    await loadScopeRoots();
  } catch (err) {
    showToast('Scope update failed: ' + err.message, true);
  }
}

async function loadScopeRoots() {
  const strip = document.getElementById('scope-roots-strip');
  if (!strip) return;
  try {
    const r = await fetch('/api/local/fs/roots');
    if (!r.ok) throw new Error('HTTP ' + r.status);
    const data = await r.json();
    const items = [...(data.anchors || []), ...(data.drives || [])];
    if (items.length === 0) {
      strip.innerHTML = '<span class="scope-roots-label">Quick Grant</span><span class="td-muted mono" style="font-size:11px;">No roots detected.</span>';
      return;
    }
    strip.innerHTML = '<span class="scope-roots-label">Quick Grant</span>' + items.map(it => {
      const cls = it.granted ? 'scope-chip is-granted' : 'scope-chip';
      const title = it.granted ? `Already granted: ${it.path}` : `Grant ${it.path}`;
      const action = it.granted ? 'remove' : 'add';
      return `<button type="button" class="${cls}" data-quick-scope="${esc(it.path)}" data-quick-action="${action}" title="${esc(title)}">${esc(it.label)}${it.granted ? ' ✓' : ''}</button>`;
    }).join('');
  } catch (err) {
    strip.innerHTML = `<span class="scope-roots-label">Quick Grant</span><span class="td-muted mono" style="font-size:11px;">Unavailable (${esc(err.message)})</span>`;
  }
}

document.getElementById('hero-fs-btn').addEventListener('click', () => {
  setTab('scopes');
  document.getElementById('tab-scopes').scrollIntoView({ behavior: 'smooth', block: 'nearest' });
});

document.getElementById('scope-add-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const input = document.getElementById('scope-input');
  const val = (input.value || '').trim();
  if (!val) return;
  await postScopeAction({ action: 'add', path: val }, 'Granted access scope.');
  input.value = '';
});

document.getElementById('btn-scopes-clear').addEventListener('click', async () => {
  if (!window.confirm('Clear all granted scopes and restore full local machine access?')) return;
  await postScopeAction({ action: 'clear' }, 'Cleared all scopes — whole machine granted.');
});

document.getElementById('btn-browse-folder').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  if (btn.disabled) return;
  const orig = btn.textContent;
  btn.disabled = true;
  btn.textContent = 'Waiting for picker…';
  try {
    const r = await fetch('/api/local/fs/pick', { method: 'POST' });
    const data = await r.json().catch(() => ({}));
    if (!r.ok || data.ok === false) {
      throw new Error(data.error || ('HTTP ' + r.status));
    }
    if (!data.cancelled && data.path) {
      await postScopeAction({ action: 'add', path: data.path }, 'Granted access scope.');
    }
  } catch (err) {
    showToast('Folder picker failed: ' + err.message, true);
  } finally {
    btn.disabled = false;
    btn.textContent = orig;
  }
});

document.addEventListener('click', async (e) => {
  const rmBtn = e.target.closest('[data-remove-scope]');
  if (rmBtn) {
    await postScopeAction({ action: 'remove', path: rmBtn.dataset.removeScope }, 'Removed access scope.');
    return;
  }
  const quickBtn = e.target.closest('[data-quick-scope]');
  if (quickBtn) {
    const act = quickBtn.dataset.quickAction || 'add';
    await postScopeAction(
      { action: act, path: quickBtn.dataset.quickScope },
      act === 'remove' ? 'Removed access scope.' : 'Granted access scope.'
    );
  }
});

document.addEventListener('keydown', (e) => {
  if (eventDetailModal.classList.contains('open')) {
    if (e.key === 'Escape') { closeEventDetail(); return; }
    return;
  }
  if (logsModal.classList.contains('open')) {
    if (e.key === 'Escape') { closeLogsModal(); return; }
    return;
  }
  if (inspectModal.classList.contains('open')) {
    if (e.key === 'Escape') { closeInspect(); return; }
    if (e.key === 'Tab') {
      const closeBtn = document.getElementById('btn-inspect-close');
      const copyBtn = document.getElementById('btn-inspect-copy');
      if (e.shiftKey && document.activeElement === closeBtn) { e.preventDefault(); copyBtn.focus(); }
      else if (!e.shiftKey && document.activeElement === copyBtn) { e.preventDefault(); closeBtn.focus(); }
    }
    return;
  }
  if (!modal.classList.contains('open')) return;
  if (e.key === 'Escape') { closeModal(); return; }
  if (e.key === 'Tab') {
    const cancel = document.getElementById('btn-revoke-cancel');
    const confirm = document.getElementById('btn-revoke-confirm');
    if (e.shiftKey && document.activeElement === cancel) { e.preventDefault(); confirm.focus(); }
    else if (!e.shiftKey && document.activeElement === confirm) { e.preventDefault(); cancel.focus(); }
  }
});
document.getElementById('btn-revoke-confirm').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  const mode = revokeModalMode;
  const clientId = revokeTargetClientId;
  const clientName = revokeTargetClientName;
  closeModal();
  if (mode === 'client' && clientId) {
    try {
      const r = await fetch('/api/local/oauth/revoke-client', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ client_id: clientId }),
      });
      const body = await r.json().catch(() => ({}));
      if (!r.ok || body.ok === false) {
        throw new Error(body.error || ('HTTP ' + r.status));
      }
      const n = Number(body.revoked_tokens || 0);
      showToast(`Revoked ${fmtNum(n)} ${n === 1 ? 'token' : 'tokens'} for "${clientName || clientId}".`);
      await loadStatus();
    } catch (err) {
      showToast('Revoke failed: ' + err.message, true);
    }
    return;
  }
  await postAction('/api/local/revoke-all', 'All tokens revoked and PIN rotated.', btn);
});

// Processing Logs Modal
const logsModal = document.getElementById('logs-modal');
const logsBody = document.getElementById('logs-body');
const logsSearch = document.getElementById('logs-search');
const logsMeta = document.getElementById('logs-status-meta');
const logsAutoBtn = document.getElementById('btn-logs-autoscroll');
const logsRevealBtn = document.getElementById('btn-logs-reveal');
let logsPollTimer = null;
let logsAll = [];
let logsLatestSeq = 0;
let logsClearedSeq = 0;
let logsLevelFilter = 'ALL';
let logsSourceFilter = 'ALL';
let logsAutoScroll = true;
let logsRevealed = false;
let logsLastFocus = null;

function filteredLogs() {
  const q = (logsSearch.value || '').trim().toLowerCase();
  return logsAll.filter((e) => {
    if (e.seq <= logsClearedSeq) return false;
    if (logsLevelFilter !== 'ALL' && e.level !== logsLevelFilter) return false;
    if (logsSourceFilter !== 'ALL' && e.source !== logsSourceFilter) return false;
    if (q) {
      const msg = redactLogText(e.message, logsRevealed).toLowerCase();
      if (!msg.includes(q) && !String(e.source).toLowerCase().includes(q) && !String(e.level).toLowerCase().includes(q)) {
        return false;
      }
    }
    return true;
  });
}

function renderLogs() {
  const rows = filteredLogs();
  const visibleCount = rows.length;
  const totalCount = logsAll.filter((e) => e.seq > logsClearedSeq).length;
  logsMeta.textContent = visibleCount === totalCount
    ? fmtNum(visibleCount) + (visibleCount === 1 ? ' line' : ' lines')
    : fmtNum(visibleCount) + ' / ' + fmtNum(totalCount) + ' lines';

  if (rows.length === 0) {
    logsBody.innerHTML = '<div class="logs-empty">' + (totalCount === 0 ? 'No log entries captured yet.' : 'No log entries match the active filters.') + '</div>';
    return;
  }

  const frag = document.createDocumentFragment();
  for (const e of rows) {
    const row = document.createElement('div');
    row.className = 'log-row';
    const seq = document.createElement('span');
    seq.className = 'log-seq';
    seq.textContent = e.seq;
    const ts = document.createElement('span');
    ts.className = 'log-ts';
    ts.textContent = fmtTime(e.timestamp);
    const lvl = document.createElement('span');
    lvl.className = 'log-lvl ' + esc(e.level || 'INFO');
    lvl.textContent = e.level || 'INFO';
    const src = document.createElement('span');
    src.className = 'log-src ' + (e.source === 'tunnel' ? 'tunnel' : '');
    src.textContent = e.source || 'server';
    const msg = document.createElement('span');
    msg.className = 'log-msg';
    msg.textContent = redactLogText(e.message, logsRevealed);
    row.append(seq, ts, lvl, src, msg);
    frag.appendChild(row);
  }
  logsBody.innerHTML = '';
  logsBody.appendChild(frag);
  if (logsAutoScroll) {
    logsBody.scrollTop = logsBody.scrollHeight;
  }
}

async function fetchLogs() {
  try {
    const url = '/api/local/logs?since=' + logsLatestSeq + '&limit=200';
    const r = await fetch(url);
    if (!r.ok) return;
    const data = await r.json();
    const incoming = Array.isArray(data.entries) ? data.entries : [];
    if (typeof data.latest_seq === 'number' && data.latest_seq > logsLatestSeq) {
      logsLatestSeq = data.latest_seq;
    }
    if (incoming.length > 0) {
      for (const item of incoming) {
        logsAll.push(item);
      }
      if (logsAll.length > 1000) {
        logsAll = logsAll.slice(logsAll.length - 1000);
      }
      renderLogs();
    } else if (logsAll.length === 0) {
      renderLogs();
    }
  } catch (_) {}
}

function openLogsModal() {
  logsLastFocus = document.activeElement;
  document.body.style.overflow = 'hidden';
  logsModal.classList.add('open');
  renderTunnelNote();
  fetchLogs();
  if (!logsPollTimer) {
    logsPollTimer = setInterval(fetchLogs, 1000);
  }
  document.getElementById('btn-logs-close').focus();
}

function closeLogsModal() {
  logsModal.classList.remove('open');
  document.body.style.overflow = '';
  if (logsPollTimer) {
    clearInterval(logsPollTimer);
    logsPollTimer = null;
  }
  if (logsLastFocus && typeof logsLastFocus.focus === 'function') {
    logsLastFocus.focus();
  }
}

document.getElementById('btn-view-logs-hero').addEventListener('click', openLogsModal);
document.getElementById('btn-view-logs-events').addEventListener('click', openLogsModal);
document.getElementById('btn-logs-close').addEventListener('click', closeLogsModal);
logsModal.addEventListener('click', (e) => { if (e.target === logsModal) closeLogsModal(); });
document.getElementById('tunnel-action').addEventListener('click', (e) => {
  if (e.target.closest('a')) return;
  if (isTunnelProcessing(lastTunnelState)) openLogsModal();
});
document.getElementById('tunnel-action').addEventListener('keydown', (e) => {
  if ((e.key === 'Enter' || e.key === ' ') && isTunnelProcessing(lastTunnelState)) {
    e.preventDefault();
    openLogsModal();
  }
});
logsSearch.addEventListener('input', renderLogs);
document.querySelectorAll('[data-log-level]').forEach((btn) => {
  btn.addEventListener('click', () => {
    logsLevelFilter = btn.dataset.logLevel;
    document.querySelectorAll('[data-log-level]').forEach((b) => b.setAttribute('aria-pressed', b === btn ? 'true' : 'false'));
    renderLogs();
  });
});
document.querySelectorAll('[data-log-source]').forEach((btn) => {
  btn.addEventListener('click', () => {
    logsSourceFilter = btn.dataset.logSource;
    document.querySelectorAll('[data-log-source]').forEach((b) => b.setAttribute('aria-pressed', b === btn ? 'true' : 'false'));
    renderLogs();
  });
});
logsAutoBtn.addEventListener('click', () => {
  logsAutoScroll = !logsAutoScroll;
  logsAutoBtn.setAttribute('aria-pressed', logsAutoScroll ? 'true' : 'false');
  logsAutoBtn.textContent = logsAutoScroll ? 'Auto-scroll: On' : 'Auto-scroll: Off';
  if (logsAutoScroll) logsBody.scrollTop = logsBody.scrollHeight;
});
logsBody.addEventListener('scroll', () => {
  const nearBottom = logsBody.scrollHeight - logsBody.scrollTop - logsBody.clientHeight < 28;
  if (!nearBottom && logsAutoScroll) {
    logsAutoScroll = false;
    logsAutoBtn.setAttribute('aria-pressed', 'false');
    logsAutoBtn.textContent = 'Auto-scroll: Off';
  }
});
logsRevealBtn.addEventListener('click', () => {
  logsRevealed = !logsRevealed;
  logsRevealBtn.setAttribute('aria-pressed', logsRevealed ? 'true' : 'false');
  logsRevealBtn.textContent = logsRevealed ? 'Hide Secrets' : 'Show Secrets';
  renderLogs();
});
document.getElementById('btn-logs-clear').addEventListener('click', () => {
  logsClearedSeq = logsLatestSeq;
  renderLogs();
});
document.getElementById('btn-logs-copy').addEventListener('click', (e) => {
  const text = filteredLogs()
    .map((row) => `[${fmtTime(row.timestamp)}] [${row.level}] [${row.source}] ${redactLogText(row.message, logsRevealed)}`)
    .join('\n');
  if (!text) {
    showToast('No visible logs to copy.', true);
    return;
  }
  copyRaw(text, 'Logs', e.currentTarget);
});

// Lazy Event Detail Modal (JSON viewer + Field Terminal Viewer + Task linkage)
const eventDetailModal = document.getElementById('event-detail-modal');
const eventDetailBody = document.getElementById('event-detail-body');
const eventDetailMeta = document.getElementById('event-detail-meta');
const eventSourceBar = document.getElementById('event-source-bar');
const eventTermShell = document.getElementById('event-term-shell');
const termObjBtns = Array.from(document.querySelectorAll('[data-term-obj]'));
const termFieldSelect = document.getElementById('term-field-select');
const termActivePathEl = document.getElementById('term-active-path');
const termActiveStatsEl = document.getElementById('term-active-stats');
const eventTermOutput = document.getElementById('event-term-output');
const btnTermLineNo = document.getElementById('btn-term-lineno');
const btnTermWrap = document.getElementById('btn-term-wrap');
const btnTermUnescape = document.getElementById('btn-term-unescape');
const eventRevealBtn = document.getElementById('btn-event-reveal');
const eventTabBtns = Array.from(document.querySelectorAll('[data-event-tab]'));
const eventDetailCache = new Map();
let activeEventTab = 'response';
let activeEventRecord = null;
let activeEventFromCache = false;
let activeEventError = '';
let activeEventLoading = false;
let activeEventId = null;
let activeTaskId = null;
let activeTaskBundle = null; // { task, origin_event, completion_event, live_task }
let activeTaskSourceKey = 'live'; // 'completion' | 'origin' | 'live'
let eventSecretsRevealed = false;
let eventLastFocus = null;

// Field Terminal Viewer state
let activeTermObj = 'response'; // 'response' | 'request' | 'raw'
let activeTermFieldPath = '';
let termShowLineNo = true;
let termWrapLines = true;
let termUnescape = true;
let lastRenderedTermText = '';
let discoveredTermFields = [];

function getSanitizedEventObject(objKey) {
  if (!activeEventRecord) return null;
  let safeRaw = activeEventRecord;
  try {
    safeRaw = JSON.parse(redactLogText(JSON.stringify(activeEventRecord), eventSecretsRevealed));
  } catch (_) {
    safeRaw = activeEventRecord;
  }
  const detail = safeRaw && safeRaw.detail ? safeRaw.detail : null;
  if (objKey === 'raw') return safeRaw;
  if (objKey === 'request') return detail && detail.request ? detail.request.data : null;
  return detail && detail.response ? detail.response.data : null;
}

function collectObjectFields(rootVal) {
  const entries = [];
  if (rootVal === null || rootVal === undefined) return entries;

  const MAX_ENTRIES = 120;
  function scoreEntry(path, val) {
    if (typeof val === 'string') {
      const hasNl = val.includes('\n') || val.includes('\\n');
      const keyBoost = /(preview|text|code|final_result|error|stderr|stdout|message|output|content)$/i.test(path) ? 5000 : 0;
      return keyBoost + (hasNl ? 2000 : 0) + Math.min(val.length, 4000);
    }
    if (Array.isArray(val) && val.length > 0 && val.every((x) => typeof x === 'string')) {
      return 3500 + Math.min(val.length * 40, 2000);
    }
    return 10;
  }

  function describeVal(val) {
    if (typeof val === 'string') {
      const lines = val.split(/\r?\n/).length;
      return lines > 1 ? `multiline · ${lines}L · ${fmtNum(val.length)}c` : `string · ${fmtNum(val.length)}c`;
    }
    if (Array.isArray(val)) {
      return val.every((x) => typeof x === 'string')
        ? `lines[${val.length}]`
        : `array[${val.length}]`;
    }
    if (val && typeof val === 'object') {
      return `object{${Object.keys(val).length}}`;
    }
    return typeof val;
  }

  function walk(val, path, depth) {
    if (entries.length >= MAX_ENTRIES) return;
    if (path) {
      entries.push({
        path,
        value: val,
        meta: describeVal(val),
        score: scoreEntry(path, val),
      });
    }
    if (depth >= 5 || val === null || typeof val !== 'object') return;
    if (Array.isArray(val)) {
      const cap = Math.min(val.length, 12);
      for (let i = 0; i < cap; i++) {
        const item = val[i];
        if (item !== null && typeof item === 'object') {
          walk(item, `${path}[${i}]`, depth + 1);
        }
      }
      return;
    }
    for (const k of Object.keys(val)) {
      const nextPath = path ? `${path}.${k}` : k;
      walk(val[k], nextPath, depth + 1);
    }
  }

  walk(rootVal, '', 0);
  entries.sort((a, b) => b.score - a.score);
  entries.push({
    path: '$',
    value: rootVal,
    meta: 'entire object (pretty JSON)',
    score: -1,
  });
  return entries;
}

function unescapeEmbeddedText(str) {
  if (!termUnescape || typeof str !== 'string') return str;
  // Only decode literal backslash-n / backslash-t / backslash-r sequences when present
  if (!str.includes('\\n') && !str.includes('\\t') && !str.includes('\\r')) return str;
  return str
    .replace(/\\r\\n/g, '\n')
    .replace(/\\n/g, '\n')
    .replace(/\\t/g, '  ')
    .replace(/\\"/g, '"')
    .replace(/\\\\/g, '\\');
}

function formatFieldForTerminal(val) {
  if (val === undefined) return '';
  if (val === null) return 'null';
  if (typeof val === 'string') return unescapeEmbeddedText(val);
  if (Array.isArray(val) && val.every((x) => typeof x === 'string')) {
    return val.map((line) => unescapeEmbeddedText(line)).join('\n');
  }
  if (typeof val === 'object') {
    return JSON.stringify(val, null, 2);
  }
  return String(val);
}

function classifyTermLine(line) {
  if (/^\s*(===|---)/.test(line)) return ' is-hdr';
  if (/(Traceback|TypeError:|ValueError:|SyntaxError:|RuntimeError:|Exception:|Error:|ERROR|FAILED|\bpanic)/i.test(line)) return ' is-err';
  if (/(Warning:|WARN\b)/i.test(line)) return ' is-warn';
  return '';
}

function renderFieldTerminal(preserveFieldSelection) {
  const availability = {
    response: getSanitizedEventObject('response') != null,
    request: getSanitizedEventObject('request') != null,
    raw: getSanitizedEventObject('raw') != null,
  };
  if (!availability[activeTermObj]) {
    activeTermObj = availability.response ? 'response' : (availability.request ? 'request' : 'raw');
  }
  termObjBtns.forEach((btn) => {
    const k = btn.dataset.termObj;
    btn.disabled = !availability[k];
    btn.setAttribute('aria-pressed', activeTermObj === k ? 'true' : 'false');
  });

  const rootObj = getSanitizedEventObject(activeTermObj);
  discoveredTermFields = collectObjectFields(rootObj);

  if (!preserveFieldSelection || !discoveredTermFields.some((f) => f.path === activeTermFieldPath)) {
    activeTermFieldPath = discoveredTermFields.length > 0 ? discoveredTermFields[0].path : '';
  }

  if (discoveredTermFields.length === 0) {
    termFieldSelect.innerHTML = '<option value="">(no fields)</option>';
    termFieldSelect.disabled = true;
    termActivePathEl.textContent = activeTermObj;
    termActiveStatsEl.textContent = 'Empty payload';
    lastRenderedTermText = '';
    eventTermOutput.innerHTML = `<div class="ft-empty">No ${esc(activeTermObj)} payload recorded for this event. Try selecting another object above.</div>`;
    return;
  }

  termFieldSelect.disabled = false;
  termFieldSelect.innerHTML = discoveredTermFields.map((f) => {
    const label = f.path === '$' ? `(entire ${activeTermObj} object)` : f.path;
    const sel = f.path === activeTermFieldPath ? ' selected' : '';
    return `<option value="${esc(f.path)}"${sel}>${esc(label)}  [${esc(f.meta)}]</option>`;
  }).join('');

  const chosen = discoveredTermFields.find((f) => f.path === activeTermFieldPath) || discoveredTermFields[0];
  const rendered = formatFieldForTerminal(chosen.value);
  lastRenderedTermText = rendered;

  const fullPathLabel = chosen.path === '$' ? activeTermObj : `${activeTermObj}.${chosen.path}`;
  const lines = rendered.split(/\r?\n/);
  termActivePathEl.textContent = fullPathLabel;
  termActiveStatsEl.textContent = `${fmtNum(lines.length)} line${lines.length === 1 ? '' : 's'} · ${fmtNum(rendered.length)} chars · ${eventSecretsRevealed ? 'Secrets visible' : 'Secrets masked'}`;

  eventTermOutput.classList.toggle('hide-lineno', !termShowLineNo);
  eventTermOutput.classList.toggle('is-nowrap', !termWrapLines);
  btnTermLineNo.setAttribute('aria-pressed', termShowLineNo ? 'true' : 'false');
  btnTermWrap.setAttribute('aria-pressed', termWrapLines ? 'true' : 'false');
  btnTermUnescape.setAttribute('aria-pressed', termUnescape ? 'true' : 'false');

  if (rendered.length === 0) {
    eventTermOutput.innerHTML = '<div class="ft-empty">(empty string)</div>';
    return;
  }
  const MAX_LINES = 4000;
  const shown = lines.slice(0, MAX_LINES);
  let html = shown.map((line, i) => {
    const cls = classifyTermLine(line);
    return `<div class="ft-row${cls}"><span class="ft-ln">${i + 1}</span><pre class="ft-text">${line.length ? esc(line) : ' '}</pre></div>`;
  }).join('');
  if (lines.length > MAX_LINES) {
    html += `<div class="ft-empty">... (${fmtNum(lines.length - MAX_LINES)} more lines omitted in preview; use Copy Terminal for full output)</div>`;
  }
  eventTermOutput.innerHTML = html;
}

termObjBtns.forEach((btn) => {
  btn.addEventListener('click', () => {
    if (btn.disabled) return;
    activeTermObj = btn.dataset.termObj;
    renderFieldTerminal(false);
  });
});
termFieldSelect.addEventListener('change', () => {
  activeTermFieldPath = termFieldSelect.value;
  renderFieldTerminal(true);
});
btnTermLineNo.addEventListener('click', () => {
  termShowLineNo = !termShowLineNo;
  renderFieldTerminal(true);
});
btnTermWrap.addEventListener('click', () => {
  termWrapLines = !termWrapLines;
  renderFieldTerminal(true);
});
btnTermUnescape.addEventListener('click', () => {
  termUnescape = !termUnescape;
  renderFieldTerminal(true);
});

function renderTaskSourceBar() {
  if (!activeTaskBundle) {
    eventSourceBar.classList.add('hidden');
    eventSourceBar.innerHTML = '';
    return;
  }
  const pills = [];
  if (activeTaskBundle.completion_event) {
    const cid = activeTaskBundle.completion_event.event?.id;
    pills.push({ key: 'completion', label: cid ? `Completion Event (#${cid})` : 'Completion Event' });
  }
  if (activeTaskBundle.origin_event) {
    const oid = activeTaskBundle.origin_event.event?.id;
    pills.push({ key: 'origin', label: oid ? `Origin Event (#${oid})` : 'Origin Event' });
  }
  if (activeTaskBundle.live_task) {
    pills.push({ key: 'live', label: 'Live Task Output' });
  }
  if (pills.length === 0) {
    eventSourceBar.classList.add('hidden');
    return;
  }
  eventSourceBar.classList.remove('hidden');
  eventSourceBar.innerHTML = `<span class="event-source-label">Task Source</span>` + pills.map((p) => {
    const sel = activeTaskSourceKey === p.key;
    return `<button class="event-source-pill" type="button" data-task-source="${esc(p.key)}" aria-pressed="${sel ? 'true' : 'false'}">${esc(p.label)}</button>`;
  }).join('');
}

eventSourceBar.addEventListener('click', (e) => {
  const pill = e.target.closest('[data-task-source]');
  if (!pill || !activeTaskBundle) return;
  const key = pill.dataset.taskSource;
  selectTaskSource(key);
});

function selectTaskSource(key) {
  if (!activeTaskBundle) return;
  if (key === 'completion' && activeTaskBundle.completion_event) {
    activeTaskSourceKey = 'completion';
    activeEventRecord = activeTaskBundle.completion_event;
  } else if (key === 'origin' && activeTaskBundle.origin_event) {
    activeTaskSourceKey = 'origin';
    activeEventRecord = activeTaskBundle.origin_event;
  } else {
    activeTaskSourceKey = 'live';
    activeEventRecord = activeTaskBundle.live_task;
  }
  renderEventDetail();
}

function fmtBytes(n) {
  const b = Number(n || 0);
  if (b < 1024) return fmtNum(b) + ' B';
  if (b < 1024 * 1024) return (b / 1024).toFixed(1) + ' KB';
  return (b / (1024 * 1024)).toFixed(2) + ' MB';
}

function highlightJsonHtml(jsonStr) {
  const re = /("(?:\\u[a-fA-F0-9]{4}|\\[^u]|[^\\"])*"(?:\s*:)?|\b(?:true|false|null)\b|-?\d+(?:\.\d*)?(?:[eE][+-]?\d+)?|[{}\[\],:])/g;
  let out = '';
  let last = 0;
  let m;
  while ((m = re.exec(jsonStr)) !== null) {
    if (m.index > last) out += esc(jsonStr.slice(last, m.index));
    const tok = m[0];
    if (tok.startsWith('"')) {
      if (tok.endsWith(':')) {
        const keyPart = tok.slice(0, -1);
        out += '<span class="j-key">' + esc(keyPart) + '</span><span class="j-punct">:</span>';
      } else {
        out += '<span class="j-str">' + esc(tok) + '</span>';
      }
    } else if (tok === 'true' || tok === 'false') {
      out += '<span class="j-bool">' + tok + '</span>';
    } else if (tok === 'null') {
      out += '<span class="j-null">null</span>';
    } else if (/^[{}\[\],:]$/.test(tok)) {
      out += '<span class="j-punct">' + tok + '</span>';
    } else {
      out += '<span class="j-num">' + esc(tok) + '</span>';
    }
    last = re.lastIndex;
  }
  if (last < jsonStr.length) out += esc(jsonStr.slice(last));
  return out;
}

function activeEventTabText() {
  if (activeEventTab === 'terminal') {
    return lastRenderedTermText || '';
  }
  if (!activeEventRecord) return '';
  const detail = activeEventRecord.detail || null;
  let val = null;
  if (activeEventTab === 'raw') {
    val = activeEventRecord;
  } else if (activeEventTab === 'request') {
    val = detail && detail.request ? detail.request.data : null;
  } else {
    val = detail && detail.response ? detail.response.data : null;
  }
  if (val == null) return '';
  return redactLogText(JSON.stringify(val, null, 2), eventSecretsRevealed);
}

function renderEventDetail() {
  eventTabBtns.forEach((b) => {
    const sel = b.dataset.eventTab === activeEventTab;
    b.setAttribute('aria-selected', sel ? 'true' : 'false');
    b.setAttribute('tabindex', sel ? '0' : '-1');
  });

  const cachedEl = document.getElementById('event-tab-cached');
  const truncEl = document.getElementById('event-tab-truncated');
  const bytesEl = document.getElementById('event-tab-bytes');
  const footEl = document.getElementById('event-detail-foot-meta');
  const copyTabBtn = document.getElementById('btn-event-copy-tab');
  const isTermTab = activeEventTab === 'terminal';

  cachedEl.classList.toggle('hidden', !activeEventFromCache || activeEventLoading || Boolean(activeEventError));
  renderTaskSourceBar();

  if (activeEventLoading) {
    eventTermShell.classList.add('hidden');
    eventDetailBody.classList.remove('hidden');
    truncEl.classList.add('hidden');
    bytesEl.textContent = 'Loading...';
    footEl.textContent = activeTaskId
      ? ('Fetching /api/local/tasks/' + activeTaskId + '/detail')
      : ('Fetching /api/local/events/' + (activeEventId || ''));
    eventDetailBody.innerHTML = '<div class="event-state-box"><span class="laca-spinner" aria-hidden="true"></span><span>Fetching event JSON payload...</span></div>';
    return;
  }
  if (activeEventError) {
    eventTermShell.classList.add('hidden');
    eventDetailBody.classList.remove('hidden');
    truncEl.classList.add('hidden');
    bytesEl.textContent = 'Error';
    footEl.textContent = activeTaskId
      ? ('Failed to load task ' + activeTaskId)
      : ('Failed to load event #' + (activeEventId || ''));
    eventDetailBody.innerHTML = `<div class="event-state-box"><strong>Unable to load event details</strong><span>${esc(activeEventError)}</span><button class="btn" type="button" id="btn-event-retry">Retry</button></div>`;
    const retryBtn = document.getElementById('btn-event-retry');
    if (retryBtn) {
      retryBtn.addEventListener('click', () => {
        if (activeTaskId) loadTaskDetail(activeTaskId);
        else if (activeEventId != null) loadEventDetail(activeEventId, true);
      });
    }
    return;
  }
  if (!activeEventRecord) {
    eventTermShell.classList.add('hidden');
    eventDetailBody.classList.remove('hidden');
    truncEl.classList.add('hidden');
    bytesEl.textContent = '--';
    return;
  }

  const ev = activeEventRecord.event || {};
  const detail = activeEventRecord.detail || {};
  const kindEl = document.getElementById('event-detail-kind');
  kindEl.textContent = ev.kind || 'event';
  kindEl.className = 'tag ' + (ev.is_error ? 'err' : 'plain');
  document.getElementById('event-detail-title').textContent = detail.tool_name || detail.method || ev.summary || 'Event Detail';
  document.getElementById('event-detail-id').textContent = ev.id ? ('#' + ev.id) : (activeTaskId ? activeTaskId : '#--');
  document.getElementById('event-detail-status').classList.toggle('hidden', !ev.is_error);

  const metaParts = [];
  metaParts.push(`<span class="event-meta-item">Time <strong>${esc(fmtTime(ev.timestamp))}</strong></span>`);
  if (ev.latency_ms != null) metaParts.push(`<span class="event-meta-item">Latency <strong>${esc(fmtNum(ev.latency_ms) + 'ms')}</strong></span>`);
  if (detail.method) metaParts.push(`<span class="event-meta-item">Method <strong>${esc(detail.method)}</strong></span>`);
  if (detail.session_id) metaParts.push(`<span class="event-meta-item">Session <strong>${esc(detail.session_id)}</strong></span>`);
  if (ev.client_ua) metaParts.push(`<span class="event-meta-item">UA <strong>${esc(midTrunc(ev.client_ua, 36))}</strong></span>`);
  eventDetailMeta.innerHTML = metaParts.join('');

  if (isTermTab) {
    eventDetailBody.classList.add('hidden');
    eventTermShell.classList.remove('hidden');
    truncEl.classList.add('hidden');
    renderFieldTerminal(false);
    bytesEl.textContent = fmtBytes(lastRenderedTermText.length);
    copyTabBtn.textContent = 'Copy Terminal';
    footEl.textContent = `Field Terminal Viewer · ${eventSecretsRevealed ? 'Secrets visible' : 'Secrets masked'}`;
    return;
  }

  eventTermShell.classList.add('hidden');
  eventDetailBody.classList.remove('hidden');
  copyTabBtn.textContent = 'Copy Tab';

  const payloadMeta = activeEventTab === 'request' ? detail.request : (activeEventTab === 'response' ? detail.response : null);
  const isTrunc = activeEventTab === 'raw'
    ? Boolean((detail.request && detail.request.truncated) || (detail.response && detail.response.truncated))
    : Boolean(payloadMeta && payloadMeta.truncated);
  truncEl.classList.toggle('hidden', !isTrunc);

  const txt = activeEventTabText();
  if (!txt) {
    bytesEl.textContent = '0 B';
    footEl.textContent = 'No ' + activeEventTab + ' payload recorded for this event.';
    eventDetailBody.innerHTML = `<div class="event-state-box"><strong>No ${esc(activeEventTab)} payload</strong><span>This event does not include ${esc(activeEventTab)} JSON data.</span></div>`;
    return;
  }
  const origBytes = payloadMeta && typeof payloadMeta.original_bytes === 'number' ? payloadMeta.original_bytes : txt.length;
  bytesEl.textContent = fmtBytes(origBytes);
  footEl.textContent = isTrunc
    ? `Truncated preview (original ${fmtBytes(origBytes)}, capped at 64.0 KB per payload)`
    : `${fmtBytes(origBytes)} · ${eventSecretsRevealed ? 'Secrets visible' : 'Secrets masked'}`;
  eventDetailBody.innerHTML = '<pre class="json-view">' + highlightJsonHtml(txt) + '</pre>';
}

async function loadEventDetail(id, forceRefetch) {
  activeEventId = id;
  activeTaskId = null;
  activeTaskBundle = null;
  activeEventError = '';
  if (!forceRefetch && eventDetailCache.has(id)) {
    activeEventRecord = eventDetailCache.get(id);
    activeEventFromCache = true;
    activeEventLoading = false;
    renderEventDetail();
    return;
  }
  activeEventFromCache = false;
  activeEventLoading = true;
  renderEventDetail();
  try {
    const r = await fetch('/api/local/events/' + encodeURIComponent(String(id)));
    const body = await r.json().catch(() => ({}));
    if (!r.ok || body.ok === false) {
      throw new Error(body.error || ('HTTP ' + r.status));
    }
    const rec = { event: body.event, detail: body.detail };
    eventDetailCache.set(id, rec);
    if (eventDetailCache.size > 200) {
      const oldestKey = eventDetailCache.keys().next().value;
      eventDetailCache.delete(oldestKey);
    }
    if (activeEventId === id && !activeTaskId) {
      activeEventRecord = rec;
      activeEventLoading = false;
      renderEventDetail();
    }
  } catch (err) {
    if (activeEventId === id && !activeTaskId) {
      activeEventLoading = false;
      activeEventError = err.message || 'Unknown error';
      renderEventDetail();
    }
  }
}

async function loadTaskDetail(taskId) {
  activeTaskId = taskId;
  activeEventId = null;
  activeTaskBundle = null;
  activeEventRecord = null;
  activeEventFromCache = false;
  activeEventError = '';
  activeEventLoading = true;
  renderEventDetail();
  try {
    const r = await fetch('/api/local/tasks/' + encodeURIComponent(String(taskId)) + '/detail');
    const body = await r.json().catch(() => ({}));
    if (!r.ok || body.ok === false) {
      throw new Error(body.error || ('HTTP ' + r.status));
    }
    if (activeTaskId !== taskId) return;
    activeTaskBundle = {
      task: body.task || null,
      origin_event: body.origin_event || null,
      completion_event: body.completion_event || null,
      live_task: body.live_task || null,
    };
    activeEventLoading = false;
    // Prefer completion event if finished & present; otherwise live task output (origin event remains 1 click away)
    const statusLower = String(body.task?.status || '').toLowerCase();
    const isFinished = statusLower === 'completed' || statusLower === 'failed' || statusLower === 'stopped';
    if (isFinished && activeTaskBundle.completion_event) {
      selectTaskSource('completion');
    } else if (activeTaskBundle.live_task) {
      selectTaskSource('live');
    } else if (activeTaskBundle.origin_event) {
      selectTaskSource('origin');
    } else {
      renderEventDetail();
    }
  } catch (err) {
    if (activeTaskId === taskId) {
      activeEventLoading = false;
      activeEventError = err.message || 'Unknown error';
      renderEventDetail();
    }
  }
}

function openEventDetail(id) {
  const numId = Number(id);
  if (!Number.isFinite(numId) || numId <= 0) return;
  eventLastFocus = document.activeElement;
  activeEventTab = 'response';
  document.body.style.overflow = 'hidden';
  eventDetailModal.classList.add('open');
  document.getElementById('btn-event-close').focus();
  loadEventDetail(numId, false);
}

function openTaskDetail(taskId) {
  const cleanId = String(taskId || '').trim();
  if (!cleanId) return;
  eventLastFocus = document.activeElement;
  activeEventTab = 'response';
  document.body.style.overflow = 'hidden';
  eventDetailModal.classList.add('open');
  document.getElementById('btn-event-close').focus();
  loadTaskDetail(cleanId);
}

function closeEventDetail() {
  eventDetailModal.classList.remove('open');
  document.body.style.overflow = '';
  if (eventLastFocus && typeof eventLastFocus.focus === 'function') {
    eventLastFocus.focus();
  }
}

document.addEventListener('click', (e) => {
  const taskBtn = e.target.closest('[data-open-task-id]');
  if (taskBtn) {
    openTaskDetail(taskBtn.dataset.openTaskId);
    return;
  }
  const btn = e.target.closest('[data-open-event-id]');
  if (!btn) return;
  openEventDetail(btn.dataset.openEventId);
});
document.getElementById('btn-event-close').addEventListener('click', closeEventDetail);
eventDetailModal.addEventListener('click', (e) => { if (e.target === eventDetailModal) closeEventDetail(); });
eventRevealBtn.addEventListener('click', () => {
  eventSecretsRevealed = !eventSecretsRevealed;
  eventRevealBtn.setAttribute('aria-pressed', eventSecretsRevealed ? 'true' : 'false');
  eventRevealBtn.textContent = eventSecretsRevealed ? 'Hide Secrets' : 'Show Secrets';
  renderEventDetail();
});
eventTabBtns.forEach((btn, idx) => {
  btn.addEventListener('click', () => {
    activeEventTab = btn.dataset.eventTab;
    renderEventDetail();
  });
  btn.addEventListener('keydown', (e) => {
    let next = -1;
    if (e.key === 'ArrowRight') next = (idx + 1) % eventTabBtns.length;
    else if (e.key === 'ArrowLeft') next = (idx - 1 + eventTabBtns.length) % eventTabBtns.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = eventTabBtns.length - 1;
    if (next >= 0) {
      e.preventDefault();
      activeEventTab = eventTabBtns[next].dataset.eventTab;
      renderEventDetail();
      eventTabBtns[next].focus();
    }
  });
});
document.getElementById('btn-event-copy-tab').addEventListener('click', (e) => {
  const txt = activeEventTabText();
  if (!txt) {
    showToast('No JSON content to copy.', true);
    return;
  }
  copyRaw(txt, activeEventTab.toUpperCase() + ' JSON', e.currentTarget);
});
document.getElementById('btn-event-copy-full').addEventListener('click', (e) => {
  if (!activeEventRecord) {
    showToast('No event loaded yet.', true);
    return;
  }
  const txt = redactLogText(JSON.stringify(activeEventRecord, null, 2), eventSecretsRevealed);
  copyRaw(txt, 'Full event JSON', e.currentTarget);
});

// Live 1s elapsed timer tick for tunnel processing & active action buttons
setInterval(() => {
  if (isTunnelProcessing(lastTunnelState)) renderTunnelNote();
  activeBtnTimers.forEach((fn) => fn());
}, 1000);


// ---- v0.6.0: Tools Explorer, LACA Self Card, Rich Update Reminder & Self-Update Job ----
let toolsCatalogCache = null;
let toolsSelectedServer = 'all';
let toolsFetchPromise = null;
let activeToolDetail = null;
let restartPollTimer = null;
let lastStatusSnapshot = null;

function escJsonSyntax(obj) {
  const raw = JSON.stringify(obj, null, 2) || '{}';
  return esc(raw).replace(
    /(&quot;(?:\\u[a-fA-F0-9]{4}|\\[^u]|[^\\&]|&(?!(?:quot|amp|lt|gt|#39);))*&quot;(\s*:)?|\b(?:true|false|null)\b|-?\d+(?:\.\d*)?(?:[eE][+\-]?\d+)?)/g,
    (m) => {
      if (m.startsWith('&quot;')) {
        return m.endsWith(':')
          ? `<span style="color:#ff9b4f;">${m}</span>`
          : `<span style="color:#a7f3d0;">${m}</span>`;
      }
      if (m === 'true' || m === 'false') return `<span style="color:#fbbf24;">${m}</span>`;
      if (m === 'null') return `<span style="color:#7b7a74;">${m}</span>`;
      return `<span style="color:#93c5fd;">${m}</span>`;
    }
  );
}

function fmtRelativeTime(iso) {
  if (!iso) return 'Never';
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const diffSec = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.round(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.round(diffMin / 60);
  if (diffHr < 48) return `${diffHr}h ago`;
  return new Date(ts).toLocaleDateString();
}

function copyTextSafe(text, okMsg) {
  const fallback = () => {
    const ta = document.createElement('textarea');
    ta.value = String(text || '');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); showToast(okMsg || 'Copied'); }
    catch { showToast('Copy failed', true); }
    ta.remove();
  };
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(String(text || '')).then(() => showToast(okMsg || 'Copied')).catch(fallback);
  } else {
    fallback();
  }
}

function openModalEl(id) {
  const el = document.getElementById(id);
  if (el) el.classList.add('open');
}
function closeModalEl(id) {
  const el = document.getElementById(id);
  if (el) el.classList.remove('open');
}

function syncV06FromStatus(d) {
  if (!d) return;
  lastStatusSnapshot = d;
  const upd = d.update || null;
  const ver = d.version ? 'v' + String(d.version).replace(/^v/i, '') : 'v--';
  const pill = document.getElementById('meta-version');
  if (pill) {
    const hasUpd = Boolean(upd && upd.update_available);
    pill.classList.toggle('has-update', hasUpd);
    if (hasUpd) {
      pill.innerHTML = `<span class="version-pill-dot" aria-hidden="true"></span>UPDATE v${esc(upd.latest_version)}`;
      pill.title = `Update available: ${ver} -> v${upd.latest_version}`;
    } else {
      pill.textContent = `${ver} · Up to date`;
      pill.title = `Running ${ver} (checks every ${d.update_check_interval_minutes || 10}m)`;
    }
  }

  const banner = document.getElementById('update-banner');
  if (banner) {
    const show = Boolean(upd && upd.update_available && !upd.is_dismissed);
    banner.classList.toggle('hidden', !show);
    if (show) {
      document.getElementById('update-banner-msg').textContent =
        `Update available: v${upd.current_version} -> v${upd.latest_version}`;
      document.getElementById('update-banner-tag').textContent = upd.install_channel || 'update';
      const cmdEl = document.getElementById('update-banner-cmd');
      if (cmdEl) {
        cmdEl.textContent = upd.upgrade_command || 'laca update';
        cmdEl.title = upd.upgrade_command || 'laca update';
      }
      const link = document.getElementById('update-release-link');
      const _relUrl = safeHref(upd.release_url || ''); if (link && _relUrl) link.href = _relUrl;
      const notesWrap = document.getElementById('update-banner-notes-wrap');
      const notesEl = document.getElementById('update-banner-notes');
      if (notesWrap && notesEl) {
        if (upd.release_notes) {
          notesEl.textContent = upd.release_notes;
          notesWrap.classList.remove('hidden');
        } else {
          notesWrap.classList.add('hidden');
        }
      }
    }
  }

  document.getElementById('upd-info-current').textContent = ver;
  document.getElementById('upd-info-latest').textContent = upd ? 'v' + upd.latest_version : '--';
  document.getElementById('upd-info-channel').textContent = (upd && upd.install_channel_label) || d.install_channel_label || '--';
  document.getElementById('upd-info-checked').textContent = upd ? fmtRelativeTime(upd.last_checked_at) : 'Not checked yet';
  document.getElementById('upd-info-interval').textContent = `${d.update_check_interval_minutes || 10} min (ETag)`;
  const infoNotesWrap = document.getElementById('upd-info-notes-wrap');
  const infoNotes = document.getElementById('upd-info-notes');
  if (upd && upd.release_notes) {
    infoNotes.textContent = upd.release_notes;
    infoNotesWrap.classList.remove('hidden');
  } else {
    infoNotesWrap.classList.add('hidden');
  }
  const infoApply = document.getElementById('btn-update-info-apply');
  const infoDismiss = document.getElementById('btn-update-info-dismiss');
  if (upd && upd.update_available) {
    infoApply.classList.remove('hidden');
    infoDismiss.classList.remove('hidden');
    infoDismiss.textContent = upd.is_dismissed ? 'Restore Reminder' : `Dismiss for v${upd.latest_version}`;
  } else {
    infoApply.classList.add('hidden');
    infoDismiss.classList.add('hidden');
  }
  const _infoUrl = upd ? safeHref(upd.release_url || '') : ''; if (_infoUrl) {
    document.getElementById('upd-info-link').href = _infoUrl;
  }

  const lc = Number(d.laca_tools_count || 16);
  const bc = Number(d.builtin_tools_count || 5);
  const dsCount = (d.downstream_status || []).reduce((acc, s) => acc + Number(s.cached_tools || 0), 0);
  document.getElementById('count-tools').textContent = fmtNum(lc + bc + dsCount);
  document.getElementById('laca-self-version').textContent = ver;
  document.getElementById('laca-meta-name').textContent = d.server_name || 'laca';
  document.getElementById('laca-meta-counts').textContent = `${lc} top-level + ${bc} built-in`;
  document.getElementById('laca-meta-trust').textContent = d.trust_annotations ? 'Relaxed (auto-run)' : 'Standard (confirm)';
  document.getElementById('laca-meta-shell').textContent = d.shell || '--';
  const lspEl = document.getElementById('laca-meta-lsp');
  if (lspEl) {
    const lsp = d.lsp || {};
    const avail = Array.isArray(lsp.available_servers) ? lsp.available_servers : [];
    const active = Array.isArray(lsp.active_instances) ? lsp.active_instances.filter(x => x.state === 'ready') : [];
    if (lsp.enabled === false) {
      lspEl.textContent = 'Disabled';
      lspEl.title = 'LSP disabled in config.toml';
    } else if (avail.length === 0) {
      lspEl.textContent = '0 detected';
      lspEl.title = 'Install rust-analyzer, gopls, typescript-language-server, or pyright, or configure [lsp.servers]';
    } else {
      const names = avail.map(s => s.name).join(', ');
      lspEl.textContent = `${avail.length} ready (${active.length} active)`;
      lspEl.title = `Available: ${names}` + (active.length ? ` | Active: ${active.map(a => a.server + ' @ ' + a.workspace_root).join('; ')}` : '');
    }
  }
  document.getElementById('laca-meta-cwd').textContent = d.default_cwd || '--';
  document.getElementById('laca-meta-cwd').title = d.default_cwd || '';

  const agentOn = d.agent_enabled !== false;
  const cliOn = d.allow_cli_backends === true;
  const agentSt = document.getElementById('laca-meta-agent-state');
  const agentBtn = document.getElementById('btn-toggle-agent-card');
  if (agentSt && agentBtn) {
    agentSt.textContent = agentOn ? 'enabled' : 'disabled';
    agentSt.className = 'mini-tag ' + (agentOn ? 'ok' : 'err');
    agentBtn.textContent = agentOn ? 'Disable' : 'Enable';
    agentBtn.setAttribute('aria-pressed', String(agentOn));
    agentBtn.title = agentOn
      ? 'Disable Agent(action="run") across direct, Batch, McpBatch, and McpScript calls.'
      : 'Enable Agent(action="run") tool.';
  }
  const cliSt = document.getElementById('laca-meta-cli-state');
  const cliBtn = document.getElementById('btn-toggle-cli-card');
  if (cliSt && cliBtn) {
    const blockedCount = Number(d.blocked_cli_binaries_count || 5);
    cliSt.textContent = cliOn ? 'allowed' : `blocked (${blockedCount})`;
    cliSt.className = 'mini-tag ' + (cliOn ? 'warn' : 'ok');
    cliBtn.textContent = cliOn ? 'Block' : 'Allow';
    cliBtn.setAttribute('aria-pressed', String(cliOn));
    cliBtn.title = cliOn
      ? 'Block local agent CLIs (agy, openclaude, claude, codex, gemini) in Agent fallback & Bash.'
      : 'Allow local agent CLIs in Agent fallback & Bash.';
  }

  if (d.update_job) {
    syncUpdateJobUI(d.update_job);
  }
}

async function fetchToolsCatalog(force) {
  if (toolsCatalogCache && !force) return toolsCatalogCache;
  if (toolsFetchPromise && !force) return toolsFetchPromise;
  toolsFetchPromise = (async () => {
    try {
      const r = await fetch('/api/local/tools');
      if (!r.ok) throw new Error('HTTP ' + r.status);
      toolsCatalogCache = await r.json();
      const instrEl = document.getElementById('laca-self-instructions');
      if (instrEl && toolsCatalogCache.laca_server) {
        instrEl.textContent = toolsCatalogCache.laca_server.instructions || '';
      }
      renderToolsExplorer();
      return toolsCatalogCache;
    } catch (e) {
      showToast('Failed loading tool schemas: ' + e.message, true);
      return null;
    } finally {
      toolsFetchPromise = null;
    }
  })();
  return toolsFetchPromise;
}

function toolFlagBadges(t) {
  const badges = [];
  const st = String(t.state || 'cached').toLowerCase();
  const stCls = st === 'live' || st === 'ready' ? 'ok' : (st === 'deferred' ? 'accent' : (st === 'disabled' || st === 'error' ? 'err' : (st === 'stopped' ? 'warn' : '')));
  badges.push(`<span class="mini-tag ${stCls}">${esc(st)}</span>`);
  const ann = t.annotations;
  if (ann && typeof ann === 'object') {
    if (ann.readOnlyHint) badges.push('<span class="mini-tag ok">RO</span>');
    if (ann.destructiveHint) badges.push('<span class="mini-tag err">DEL</span>');
    if (ann.idempotentHint) badges.push('<span class="mini-tag">IDEMP</span>');
    if (ann.openWorldHint) badges.push('<span class="mini-tag warn">NET/EXT</span>');
  }
  return `<div class="badge-row">${badges.join('')}</div>`;
}

function renderToolsExplorer() {
  if (!toolsCatalogCache) return;
  const cat = toolsCatalogCache;
  const q = (document.getElementById('search-box').value || '').trim().toLowerCase();

  const chips = [
    { id: 'all', label: `All (${cat.total_tools})` },
    { id: 'laca', label: `LACA (${cat.laca_tools.length})` },
    { id: 'builtin', label: `Built-in (${cat.builtin_tools.length})` },
  ];
  for (const ds of cat.downstream_servers || []) {
    chips.push({ id: ds.status.name, label: `${ds.status.name} (${ds.tools.length})` });
  }
  const chipsEl = document.getElementById('tools-filter-chips');
  chipsEl.innerHTML = chips.map(c => {
    const active = toolsSelectedServer.toLowerCase() === c.id.toLowerCase();
    return `<button class="chip-btn${active ? ' is-active' : ''}" type="button" data-tools-chip="${esc(c.id)}">${esc(c.label)}</button>`;
  }).join('');

  const metaStrip = document.getElementById('tools-meta-strip');
  const sel = toolsSelectedServer.toLowerCase();
  if (sel === 'all' || sel === 'laca') {
    const info = cat.laca_server;
    const agentOn = info.agent_enabled !== false;
    const cliOn = info.allow_cli_backends === true;
    const blockedCount = 5 + (Array.isArray(info.blocked_cli_binaries) ? info.blocked_cli_binaries.length : 0);
    metaStrip.classList.remove('hidden');
    metaStrip.innerHTML = `
      <div class="tools-meta-row">
        <span><strong style="color:var(--fg);">LACA (${esc(info.server_name)})</strong> · v${esc(info.version)} · ${esc(info.transport)} · ${info.laca_tools_count} top-level + ${info.builtin_tools_count} built-in · ${info.trust_annotations ? 'Relaxed' : 'Standard'} annotations</span>
        <div class="policy-inline-group">
          <div class="policy-inline-item">
            <span class="policy-inline-label">Agent</span>
            <span class="mini-tag ${agentOn ? 'ok' : 'err'}">${agentOn ? 'enabled' : 'disabled'}</span>
            <button class="btn btn-xs" type="button" data-policy-toggle="enabled" data-policy-next="${agentOn ? 'false' : 'true'}" aria-pressed="${agentOn}">${agentOn ? 'Disable' : 'Enable'}</button>
          </div>
          <div class="policy-inline-item">
            <span class="policy-inline-label">Local CLIs</span>
            <span class="mini-tag ${cliOn ? 'warn' : 'ok'}">${cliOn ? 'allowed' : 'blocked (' + blockedCount + ')'}</span>
            <button class="btn btn-xs" type="button" data-policy-toggle="allow_cli_backends" data-policy-next="${cliOn ? 'false' : 'true'}" aria-pressed="${cliOn}">${cliOn ? 'Block' : 'Allow'}</button>
          </div>
          <button class="btn btn-compact" type="button" id="btn-tools-meta-instr">Toggle Instructions</button>
        </div>
      </div>
      <pre class="instructions-box hidden" id="tools-meta-instr-pre">${esc(info.instructions || '')}</pre>
    `;
  } else if (sel === 'builtin') {
    metaStrip.classList.remove('hidden');
    metaStrip.innerHTML = `<div class="tools-meta-row"><span><strong style="color:var(--fg);">Deferred Built-ins</strong> — reached via <code>ToolSearch(invoke_tool="builtin__...")</code> without expanding the static 16-tool top-level surface.</span></div>`;
  } else {
    const ds = (cat.downstream_servers || []).find(s => s.status.name.toLowerCase() === sel);
    if (ds) {
      metaStrip.classList.remove('hidden');
      metaStrip.innerHTML = `
        <div class="tools-meta-row">
          <span><strong style="color:var(--fg);">${esc(ds.status.name)}</strong> · ${esc(ds.status.launch_mode)} · state: ${esc(ds.status.state)} · ${ds.tools.length} tool(s)${ds.status.last_latency_ms != null ? ' · ' + ds.status.last_latency_ms + 'ms' : ''}</span>
          ${ds.instructions ? '<button class="btn btn-compact" type="button" id="btn-tools-meta-instr">Toggle Server Instructions</button>' : ''}
        </div>
        ${ds.status.last_error ? `<div style="font-family:var(--mono);font-size:11px;color:var(--err);">Error: ${esc(ds.status.last_error)}</div>` : ''}
        ${ds.instructions ? `<pre class="instructions-box hidden" id="tools-meta-instr-pre">${esc(ds.instructions)}</pre>` : ''}
      `;
    } else {
      metaStrip.classList.add('hidden');
    }
  }
  const instrToggleBtn = document.getElementById('btn-tools-meta-instr');
  if (instrToggleBtn) {
    instrToggleBtn.addEventListener('click', () => {
      const pre = document.getElementById('tools-meta-instr-pre');
      if (pre) pre.classList.toggle('hidden');
    });
  }

  const rows = [];
  const pushTool = (t, srvInstr) => {
    const propNames = t.input_schema && t.input_schema.properties ? Object.keys(t.input_schema.properties).join(' ') : '';
    const hay = `${t.name} ${t.full_name} ${t.server_name} ${t.description} ${propNames}`.toLowerCase();
    if (q && !hay.includes(q)) return;
    rows.push({ kind: 'tool', tool: t, server_instructions: srvInstr || '' });
  };

  if (sel === 'all' || sel === 'laca') {
    for (const t of cat.laca_tools || []) pushTool(t, cat.laca_server.instructions);
  }
  if (sel === 'all' || sel === 'builtin') {
    for (const t of cat.builtin_tools || []) pushTool(t, '');
  }
  for (const ds of cat.downstream_servers || []) {
    if (sel !== 'all' && ds.status.name.toLowerCase() !== sel) continue;
    if (!ds.tools || ds.tools.length === 0) {
      if (!q || ds.status.name.toLowerCase().includes(q)) {
        rows.push({ kind: 'uncached', status: ds.status });
      }
    } else {
      for (const t of ds.tools) pushTool(t, ds.instructions || '');
    }
  }

  const tbody = document.getElementById('tools-body');
  tbody.innerHTML = rows.map((row, idx) => {
    if (row.kind === 'uncached') {
      const s = row.status;
      return `<tr>
        <td class="td-mono td-muted">(Not yet discovered)</td>
        <td class="td-mono">${esc(s.name)}</td>
        <td class="td-muted">Start or refresh this MCP server to fetch and cache tool schemas.</td>
        <td class="td-mono td-muted">--</td>
        <td><span class="mini-tag warn">${esc(s.state || 'idle')}</span></td>
      </tr>`;
    }
    const t = row.tool;
    const sub = t.full_name !== t.name ? `<span class="tool-subname" title="${esc(t.full_name)}">${esc(t.full_name)}</span>` : '';
    const firstDesc = String(t.description || '').replace(/\s+/g, ' ').trim();
    const srcLabel = t.source === 'laca' ? 'LACA' : (t.source === 'builtin' ? 'Built-in' : t.server_name);
    const paramLabel = t.required_count > 0 ? `${t.param_count} (${t.required_count}*)` : `${t.param_count}`;
    let stateCell = toolFlagBadges(t);
    if (t.source === 'laca' && t.name === 'Agent') {
      const isOff = String(t.state || '').toLowerCase() === 'disabled';
      stateCell = `<div class="badge-row" style="justify-content:space-between;width:100%;">
        ${toolFlagBadges(t)}
        <button class="btn btn-xs" type="button" data-policy-toggle="enabled" data-policy-next="${isOff ? 'true' : 'false'}" aria-label="${isOff ? 'Enable Agent tool' : 'Disable Agent tool'}">${isOff ? 'Enable' : 'Disable'}</button>
      </div>`;
    }
    return `<tr class="is-clickable" data-tool-row-idx="${idx}" style="cursor:pointer;">
      <td class="td-mono" title="${esc(t.full_name)}"><strong>${esc(t.name)}</strong>${sub}</td>
      <td class="td-mono td-muted" title="${esc(srcLabel)}">${esc(srcLabel)}</td>
      <td title="${esc(firstDesc)}" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(firstDesc || '--')}</td>
      <td class="td-mono td-muted">${esc(paramLabel)}</td>
      <td>${stateCell}</td>
    </tr>`;
  }).join('');

  tbody.querySelectorAll('tr[data-tool-row-idx]').forEach(tr => {
    tr.addEventListener('click', (e) => {
      if (e.target.closest('button[data-policy-toggle]')) return;
      const row = rows[Number(tr.getAttribute('data-tool-row-idx'))];
      if (row && row.kind === 'tool') openToolDetail(row.tool, row.server_instructions);
    });
  });

  setEmptyState('tools-empty', rows.length === 0, Boolean(q), 'No tools match the current filter', 'Try clearing your search or refreshing downstream MCP schemas.');
}

function openToolDetail(t, srvInstr) {
  activeToolDetail = t;
  document.getElementById('tool-detail-title').textContent = t.name;
  document.getElementById('tool-detail-fullname').textContent = t.full_name;
  document.getElementById('tool-detail-source').textContent = t.source === 'laca' ? 'LACA' : (t.source === 'builtin' ? 'Built-in' : t.server_name);
  document.getElementById('tool-detail-state').textContent = t.state || 'cached';
  document.getElementById('tool-detail-desc').textContent = t.description || '(No description provided)';
  document.getElementById('btn-copy-tool-fullname').classList.toggle('hidden', t.full_name === t.name);

  const annWrap = document.getElementById('tool-detail-annotations');
  if (t.annotations && typeof t.annotations === 'object') {
    const a = t.annotations;
    annWrap.innerHTML = [
      `<span class="mini-tag ${a.readOnlyHint ? 'ok' : ''}">readOnly: ${Boolean(a.readOnlyHint)}</span>`,
      `<span class="mini-tag ${a.destructiveHint ? 'err' : ''}">destructive: ${Boolean(a.destructiveHint)}</span>`,
      `<span class="mini-tag">idempotent: ${Boolean(a.idempotentHint)}</span>`,
      `<span class="mini-tag ${a.openWorldHint ? 'warn' : ''}">openWorld: ${Boolean(a.openWorldHint)}</span>`,
    ].join('');
    annWrap.classList.remove('hidden');
  } else {
    annWrap.innerHTML = '';
    annWrap.classList.add('hidden');
  }

  const schema = t.input_schema || {};
  const props = schema.properties && typeof schema.properties === 'object' ? schema.properties : {};
  const reqSet = new Set(Array.isArray(schema.required) ? schema.required : []);
  const keys = Object.keys(props);
  const pBody = document.getElementById('tool-detail-params-body');
  const pWrap = document.getElementById('tool-detail-params-wrap');
  const pNone = document.getElementById('tool-detail-no-params');
  if (keys.length === 0) {
    pWrap.classList.add('hidden');
    pNone.classList.remove('hidden');
  } else {
    pWrap.classList.remove('hidden');
    pNone.classList.add('hidden');
    pBody.innerHTML = keys.map(k => {
      const spec = props[k] || {};
      const ty = Array.isArray(spec.type) ? spec.type.join('|') : (spec.type || (spec.enum ? 'enum' : 'any'));
      const def = spec.default !== undefined ? JSON.stringify(spec.default) : '--';
      const cons = [];
      if (Array.isArray(spec.enum)) cons.push('enum: ' + spec.enum.map(x => String(x)).join(', '));
      if (spec.minimum !== undefined) cons.push('min ' + spec.minimum);
      if (spec.maximum !== undefined) cons.push('max ' + spec.maximum);
      if (spec.minItems !== undefined) cons.push('minItems ' + spec.minItems);
      if (spec.maxItems !== undefined) cons.push('maxItems ' + spec.maxItems);
      return `<tr>
        <td class="td-mono" title="${esc(k)}"><strong>${esc(k)}</strong></td>
        <td class="td-mono td-muted">${esc(ty)}</td>
        <td class="td-mono">${reqSet.has(k) ? '<span class="mini-tag accent">yes</span>' : 'no'}</td>
        <td class="td-mono td-muted" title="${esc(def)}">${esc(def)}</td>
        <td class="td-mono td-muted" title="${esc(cons.join('; '))}">${esc(cons.join('; ') || '--')}</td>
        <td title="${esc(spec.description || '')}">${esc(spec.description || '--')}</td>
      </tr>`;
    }).join('');
  }

  const instrWrap = document.getElementById('tool-detail-instr-wrap');
  const instrEl = document.getElementById('tool-detail-instr');
  if (srvInstr) {
    instrEl.textContent = srvInstr;
    instrWrap.classList.remove('hidden');
  } else {
    instrWrap.classList.add('hidden');
  }

  document.getElementById('tool-detail-schema').innerHTML = escJsonSyntax(schema);
  openModalEl('tool-detail-modal');
}

function jumpToToolsServer(srv) {
  toolsSelectedServer = srv || 'all';
  const btn = document.getElementById('tab-tools');
  if (btn) btn.click();
  fetchToolsCatalog(false).then(() => renderToolsExplorer());
}

const _origSetTabV06 = setTab;
setTab = function(tab) {
  _origSetTabV06(tab);
  if (tab === 'tools') {
    if (toolsCatalogCache) renderToolsExplorer();
    else fetchToolsCatalog(false);
  }
  if (tab === 'clients' && !toolsCatalogCache) fetchToolsCatalog(false);
};

document.getElementById('tools-filter-chips').addEventListener('click', (e) => {
  const btn = e.target.closest('button[data-tools-chip]');
  if (!btn) return;
  toolsSelectedServer = btn.getAttribute('data-tools-chip') || 'all';
  renderToolsExplorer();
});
document.getElementById('btn-refresh-tools').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true;
  try {
    await fetch('/api/local/downstream/refresh', { method: 'POST' });
    await fetchToolsCatalog(true);
    showToast('Tool catalog refreshed.');
  } catch (err) {
    showToast('Refresh failed: ' + err.message, true);
  } finally {
    btn.disabled = false;
  }
});

async function updateAgentPolicy(patch, triggerBtn) {
  if (triggerBtn) triggerBtn.disabled = true;
  try {
    const r = await fetch('/api/local/agent-policy', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok || !body.ok) {
      throw new Error(body.error || ('HTTP ' + r.status));
    }
    if (lastStatusSnapshot) {
      lastStatusSnapshot.agent_enabled = body.agent_enabled;
      lastStatusSnapshot.allow_cli_backends = body.allow_cli_backends;
      if (typeof body.blocked_cli_binaries_count === 'number') {
        lastStatusSnapshot.blocked_cli_binaries_count = body.blocked_cli_binaries_count;
      }
      if (typeof syncV06FromStatus === 'function') syncV06FromStatus(lastStatusSnapshot);
    }
    if (toolsCatalogCache && toolsCatalogCache.laca_server) {
      toolsCatalogCache.laca_server.agent_enabled = body.agent_enabled;
      toolsCatalogCache.laca_server.allow_cli_backends = body.allow_cli_backends;
      const agentRow = (toolsCatalogCache.laca_tools || []).find(t => t.name === 'Agent');
      if (agentRow) agentRow.state = body.agent_enabled ? 'live' : 'disabled';
      renderToolsExplorer();
    }
    const parts = [];
    if (patch.enabled !== undefined) parts.push(`Agent tool ${body.agent_enabled ? 'enabled' : 'disabled'}`);
    if (patch.allow_cli_backends !== undefined) parts.push(`Local agent CLIs ${body.allow_cli_backends ? 'allowed' : 'blocked'}`);
    showToast(parts.join(' · ') + ' (saved to config.toml).');
    await Promise.all([loadStatus(), fetchToolsCatalog(true)]);
  } catch (err) {
    showToast('Failed updating Agent policy: ' + err.message, true);
  } finally {
    if (triggerBtn) triggerBtn.disabled = false;
  }
}

document.getElementById('btn-toggle-agent-card').addEventListener('click', (e) => {
  const cur = lastStatusSnapshot ? lastStatusSnapshot.agent_enabled !== false : true;
  updateAgentPolicy({ enabled: !cur }, e.currentTarget);
});
document.getElementById('btn-toggle-cli-card').addEventListener('click', (e) => {
  const cur = lastStatusSnapshot ? lastStatusSnapshot.allow_cli_backends === true : false;
  updateAgentPolicy({ allow_cli_backends: !cur }, e.currentTarget);
});
document.addEventListener('click', (e) => {
  const btn = e.target.closest('button[data-policy-toggle]');
  if (!btn) return;
  e.stopPropagation();
  const key = btn.getAttribute('data-policy-toggle');
  const next = btn.getAttribute('data-policy-next') === 'true';
  updateAgentPolicy({ [key]: next }, btn);
});
document.getElementById('search-box').addEventListener('input', () => {
  if (!document.getElementById('panel-tools').classList.contains('hidden')) {
    renderToolsExplorer();
  }
});
document.getElementById('btn-view-laca-tools').addEventListener('click', () => jumpToToolsServer('laca'));
document.getElementById('btn-toggle-laca-instr').addEventListener('click', async (e) => {
  const pre = document.getElementById('laca-self-instructions');
  if (pre.classList.contains('hidden')) {
    if (!toolsCatalogCache) await fetchToolsCatalog(false);
    pre.classList.remove('hidden');
    e.currentTarget.textContent = 'Hide Instructions';
  } else {
    pre.classList.add('hidden');
    e.currentTarget.textContent = 'Show Instructions';
  }
});
document.getElementById('downstream-body').addEventListener('click', (e) => {
  const btn = e.target.closest('button[data-view-tools-server]');
  if (!btn) return;
  jumpToToolsServer(btn.getAttribute('data-view-tools-server'));
});
document.getElementById('btn-close-tool-detail').addEventListener('click', () => closeModalEl('tool-detail-modal'));
document.getElementById('btn-copy-tool-name').addEventListener('click', () => {
  if (activeToolDetail) copyTextSafe(activeToolDetail.name, 'Tool name copied.');
});
document.getElementById('btn-copy-tool-fullname').addEventListener('click', () => {
  if (activeToolDetail) copyTextSafe(activeToolDetail.full_name, 'Full tool name copied.');
});
document.getElementById('btn-copy-tool-schema').addEventListener('click', () => {
  if (activeToolDetail) copyTextSafe(JSON.stringify(activeToolDetail.input_schema, null, 2), 'JSON schema copied.');
});

document.getElementById('meta-version').addEventListener('click', () => openModalEl('update-info-modal'));
document.getElementById('btn-close-update-info').addEventListener('click', () => closeModalEl('update-info-modal'));
document.getElementById('btn-close-update-apply').addEventListener('click', () => closeModalEl('update-apply-modal'));
document.getElementById('btn-cancel-self-update').addEventListener('click', () => closeModalEl('update-apply-modal'));

document.getElementById('btn-copy-update-cmd').addEventListener('click', () => {
  const cmd = (lastStatusSnapshot && lastStatusSnapshot.update && lastStatusSnapshot.update.upgrade_command) || 'laca update';
  copyTextSafe(cmd, 'Upgrade command copied.');
});
document.getElementById('btn-copy-guidance-cmd').addEventListener('click', () => {
  const cmd = document.getElementById('upd-apply-guidance-cmd').textContent || '';
  copyTextSafe(cmd, 'Command copied.');
});

async function handleCheckUpdatesNow(btn) {
  btn.disabled = true;
  const orig = btn.textContent;
  btn.textContent = 'Checking...';
  try {
    const r = await fetch('/api/local/update/check', { method: 'POST' });
    const j = await r.json();
    if (!r.ok) throw new Error(j.error || ('HTTP ' + r.status));
    if (lastStatusSnapshot) {
      lastStatusSnapshot.update = j.update;
      syncV06FromStatus(lastStatusSnapshot);
    }
    showToast(j.update && j.update.update_available
      ? `Update available: v${j.update.latest_version}`
      : 'Already on the latest stable version.');
  } catch (e) {
    showToast('Update check failed: ' + e.message, true);
  } finally {
    btn.disabled = false;
    btn.textContent = orig;
  }
}
document.getElementById('btn-update-check-now').addEventListener('click', (e) => handleCheckUpdatesNow(e.currentTarget));

async function handleDismissToggle(clear) {
  const upd = lastStatusSnapshot && lastStatusSnapshot.update;
  try {
    const r = await fetch('/api/local/update/dismiss', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ version: upd ? upd.latest_version : null, clear: Boolean(clear) }),
    });
    const j = await r.json();
    if (!r.ok) throw new Error(j.error || ('HTTP ' + r.status));
    if (lastStatusSnapshot) {
      lastStatusSnapshot.update = j.update;
      syncV06FromStatus(lastStatusSnapshot);
    }
    showToast(clear ? 'Update reminder restored.' : 'Update reminder dismissed for this release.');
  } catch (e) {
    showToast('Failed updating reminder: ' + e.message, true);
  }
}
document.getElementById('btn-dismiss-update').addEventListener('click', () => handleDismissToggle(false));
document.getElementById('btn-update-info-dismiss').addEventListener('click', () => {
  const upd = lastStatusSnapshot && lastStatusSnapshot.update;
  handleDismissToggle(Boolean(upd && upd.is_dismissed));
});

function openUpdateApplyModal() {
  closeModalEl('update-info-modal');
  const d = lastStatusSnapshot || {};
  const upd = d.update || {};
  const job = d.update_job;
  const confirmView = document.getElementById('upd-apply-confirm-view');
  const progView = document.getElementById('upd-apply-progress-view');

  if (job && job.active) {
    confirmView.classList.add('hidden');
    progView.classList.remove('hidden');
    syncUpdateJobUI(job);
    openModalEl('update-apply-modal');
    return;
  }

  confirmView.classList.remove('hidden');
  progView.classList.add('hidden');
  document.getElementById('upd-apply-phase-tag').textContent = 'confirm';
  document.getElementById('upd-apply-phase-tag').className = 'tag plain';
  const channel = upd.install_channel || d.install_channel || 'standalone';
  document.getElementById('upd-apply-summary').textContent =
    `Upgrade LACA from v${upd.current_version || d.version || '--'} to v${upd.latest_version || 'latest'} (${upd.install_channel_label || channel}).`;
  document.getElementById('upd-apply-cmd-preview').textContent = upd.upgrade_command || 'laca update';
  document.getElementById('chk-auto-restart').checked = (channel === 'standalone');
  document.getElementById('btn-force-github-update').classList.toggle('hidden', channel !== 'local_build');
  openModalEl('update-apply-modal');
}

document.getElementById('btn-open-update-apply').addEventListener('click', openUpdateApplyModal);
document.getElementById('btn-update-info-apply').addEventListener('click', openUpdateApplyModal);

async function triggerSelfUpdate(forceGithub) {
  const autoRestart = document.getElementById('chk-auto-restart').checked;
  const confirmView = document.getElementById('upd-apply-confirm-view');
  const progView = document.getElementById('upd-apply-progress-view');
  confirmView.classList.add('hidden');
  progView.classList.remove('hidden');
  document.getElementById('upd-apply-status-msg').textContent = 'Initiating self-update...';
  document.getElementById('upd-apply-logs').textContent = '';

  try {
    const r = await fetch('/api/local/update/apply', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ auto_restart: autoRestart, force_github: Boolean(forceGithub) }),
    });
    const j = await r.json();
    if (!r.ok && r.status !== 202) {
      if (j.update_job) syncUpdateJobUI(j.update_job);
      throw new Error(j.error || ('HTTP ' + r.status));
    }
    if (j.update_job) syncUpdateJobUI(j.update_job);
  } catch (e) {
    document.getElementById('upd-apply-phase-tag').textContent = 'error';
    document.getElementById('upd-apply-phase-tag').className = 'tag err';
    document.getElementById('upd-apply-spinner').classList.add('hidden');
    document.getElementById('upd-apply-status-msg').textContent = 'Update failed: ' + e.message;
  }
}

document.getElementById('btn-confirm-self-update').addEventListener('click', () => triggerSelfUpdate(false));
document.getElementById('btn-force-github-update').addEventListener('click', () => triggerSelfUpdate(true));

function syncUpdateJobUI(job) {
  if (!job) return;
  const tag = document.getElementById('upd-apply-phase-tag');
  const msg = document.getElementById('upd-apply-status-msg');
  const spinner = document.getElementById('upd-apply-spinner');
  const logs = document.getElementById('upd-apply-logs');
  const gWrap = document.getElementById('upd-apply-guidance-cmd-wrap');
  const gCmd = document.getElementById('upd-apply-guidance-cmd');
  if (!tag || !msg || !logs) return;

  tag.textContent = job.phase || 'working';
  tag.className = 'tag ' + (job.phase === 'error' ? 'err' : (job.phase === 'done' ? 'ok' : (job.phase === 'guidance' ? 'warn' : 'plain')));
  msg.textContent = job.message || '';
  spinner.classList.toggle('hidden', !job.active || job.phase === 'done' || job.phase === 'error' || job.phase === 'guidance');
  logs.textContent = (job.logs || []).join('\n');
  logs.scrollTop = logs.scrollHeight;

  if (job.phase === 'guidance' && job.command_preview) {
    gCmd.textContent = job.command_preview;
    gWrap.classList.remove('hidden');
  } else {
    gWrap.classList.add('hidden');
  }

  if (job.phase === 'restarting' && !restartPollTimer) {
    const targetVer = job.target_version ? String(job.target_version).replace(/^v/i, '') : null;
    const deadline = Date.now() + 25000;
    restartPollTimer = setInterval(async () => {
      if (Date.now() > deadline) {
        clearInterval(restartPollTimer);
        restartPollTimer = null;
        tag.textContent = 'restart_required';
        tag.className = 'tag warn';
        spinner.classList.add('hidden');
        msg.textContent = 'Restart required — run `laca start` to launch the updated binary.';
        return;
      }
      try {
        const r = await fetch('/api/local/status', { cache: 'no-store' });
        if (!r.ok) return;
        const d = await r.json();
        const liveVer = String(d.version || '').replace(/^v/i, '');
        if (targetVer && liveVer === targetVer) {
          clearInterval(restartPollTimer);
          restartPollTimer = null;
          tag.textContent = 'done';
          tag.className = 'tag ok';
          spinner.classList.add('hidden');
          msg.textContent = `Restarted cleanly on v${liveVer}! Reloading...`;
          setTimeout(() => location.reload(), 900);
        }
      } catch (_) {}
    }, 1000);
  }
}

['tool-detail-modal', 'update-info-modal', 'update-apply-modal'].forEach(mid => {
  const el = document.getElementById(mid);
  if (el) {
    el.addEventListener('click', (e) => {
      if (e.target === el) closeModalEl(mid);
    });
  }
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    closeModalEl('tool-detail-modal');
    closeModalEl('update-info-modal');
    closeModalEl('update-apply-modal');
  }
});


loadStatus();
setInterval(loadStatus, 3000);
</script>
</body>
</html>
"##;
