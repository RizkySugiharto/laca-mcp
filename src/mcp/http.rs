use crate::mcp::{JsonRpcRequest, JsonRpcResponse, LATEST_PROTOCOL_VERSION, dispatch_rpc};
use crate::oauth::{DcrRequest, OAuthStore, TokenRequest};
use crate::security::is_strict_local_request;
use crate::state::{AppState, AuditEventDetail, AuditEventPayload};
use crate::ui;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

/// Build the complete Axum router hosting:
/// - MCP Streamable HTTP (`/mcp`, `/mcp/v1`)
/// - OAuth 2.1 + PKCE + DCR (`/.well-known/*`, `/oauth/*`)
/// - Health check (`/health`, `/api/health`)
/// - Loopback-only Admin Dashboard (`/`, `/api/local/*`)
pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        // Health checks (public, used by Tailscale Funnel / Cloudflared readiness verification)
        .route("/health", get(health_handler))
        .route("/api/health", get(health_handler))
        // OAuth 2.1 Discovery Metadata (RFC 9728 + RFC 8414 + OIDC fallback)
        .route(
            "/.well-known/oauth-protected-resource",
            get(well_known_protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(well_known_protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/v1",
            get(well_known_protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(well_known_auth_server),
        )
        .route(
            "/.well-known/openid-configuration",
            get(well_known_auth_server),
        )
        // OAuth 2.1 Endpoints
        .route("/oauth/register", post(oauth_register))
        .route("/oauth/authorize", get(oauth_authorize_get).post(oauth_authorize_post))
        .route("/oauth/token", post(oauth_token))
        .route("/oauth/revoke", post(oauth_revoke))
        // MCP Streamable HTTP (single endpoint + /v1 alias per Google Connected Apps versioning guide)
        .route(
            "/mcp",
            post(mcp_post).get(mcp_get_not_allowed).delete(mcp_delete),
        )
        .route(
            "/mcp/v1",
            post(mcp_post).get(mcp_get_not_allowed).delete(mcp_delete),
        )
        // Loopback-only Admin UI & Local Control API
        .route("/", get(ui::dashboard_page))
        .route("/api/local/status", get(ui::api_local_status))
        .route("/api/local/tools", get(ui::api_local_tools))
        .route("/api/local/update/check", post(ui::api_update_check))
        .route("/api/local/update/dismiss", post(ui::api_update_dismiss))
        .route("/api/local/update/apply", post(ui::api_update_apply))
        .route("/api/local/update/status", get(ui::api_update_status))
        .route("/api/local/events/{id}", get(ui::api_local_event_detail))
        .route("/api/local/tasks/{task_id}/detail", get(ui::api_local_task_detail))
        .route("/api/local/logs", get(ui::api_local_logs))
        .route("/api/local/refresh-skills", post(ui::api_refresh_skills))
        .route(
            "/api/local/downstream/refresh",
            post(ui::api_refresh_downstream),
        )
        .route(
            "/api/local/downstream/action",
            post(ui::api_downstream_action),
        )
        .route("/api/local/rotate-pin", post(ui::api_rotate_pin))
        .route("/api/local/oauth/revoke-client", post(ui::api_revoke_client))
        .route("/api/local/revoke-all", post(ui::api_revoke_all))
        .route("/api/local/agent-policy", post(ui::api_agent_policy))
        .route("/api/local/scopes", post(ui::api_manage_scopes))
        .route("/api/local/fs/roots", get(ui::api_fs_roots))
        .route("/api/local/fs/pick", post(ui::api_fs_pick))
        .layer(cors)
        .with_state(state)
}

async fn health_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    let tunnel = state.tunnel_status.read().clone();
    Json(json!({
        "status": "ok",
        "name": state.config.read().server.server_name,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": LATEST_PROTOCOL_VERSION,
        "tunnel_state": tunnel.state,
        "skills": state.skills.read().all().len()
    }))
}

fn request_origin(state: &AppState, headers: &HeaderMap) -> String {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok());
    state.effective_origin(host)
}

async fn well_known_protected_resource(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<Value> {
    let origin = request_origin(&state, &headers);
    Json(OAuthStore::protected_resource_metadata(&origin))
}

async fn well_known_auth_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<Value> {
    let origin = request_origin(&state, &headers);
    Json(OAuthStore::authorization_server_metadata(&origin))
}

async fn oauth_register(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DcrRequest>,
) -> Response {
    let extras = state
        .config
        .read()
        .security
        .extra_oauth_redirect_prefixes
        .clone();
    match state.oauth.register_client_with_extras(req, &extras) {
        Ok(resp) => {
            state.record_event_with_detail(
                "oauth.dcr",
                format!("registered client {} ({})", resp.client_name, resp.client_id),
                None,
                None,
                false,
                Some(AuditEventDetail {
                    method: Some("POST /oauth/register".to_string()),
                    response: Some(AuditEventPayload::from_json(json!({
                        "client_id": resp.client_id,
                        "client_name": resp.client_name,
                        "redirect_uris": resp.redirect_uris,
                        "token_endpoint_auth_method": resp.token_endpoint_auth_method,
                    }))),
                    ..Default::default()
                }),
            );
            (StatusCode::CREATED, Json(resp)).into_response()
        }
        Err(err) => {
            state.record_event_with_detail(
                "oauth.dcr",
                format!("rejected: {err}"),
                None,
                None,
                true,
                Some(AuditEventDetail {
                    method: Some("POST /oauth/register".to_string()),
                    response: Some(AuditEventPayload::from_json(json!({
                        "error": "invalid_client_metadata",
                        "error_description": err.to_string(),
                    }))),
                    ..Default::default()
                }),
            );
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_client_metadata", "error_description": err.to_string() })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeQuery {
    pub response_type: Option<String>,
    pub client_id: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub scope: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
}

async fn oauth_authorize_get(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    if q.response_type.as_deref() != Some("code") {
        return (
            StatusCode::BAD_REQUEST,
            Html(ui::render_error_page(
                "UNSUPPORTED_RESPONSE_TYPE",
                "Unsupported response_type",
                "Only response_type=code is supported by this OAuth 2.1 server.",
            )),
        )
            .into_response();
    }
    let extras = state
        .config
        .read()
        .security
        .extra_oauth_redirect_prefixes
        .clone();
    match state
        .oauth
        .validate_authorize_request_with_extras(&q.client_id, &q.redirect_uri, &extras)
    {
        Ok(client) => {
            let html = ui::render_consent_page(&state, &client, &q, None);
            Html(html).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Html(ui::render_error_page(
                "INVALID_REQUEST",
                "Invalid OAuth Request",
                &err.to_string(),
            )),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeForm {
    pub action: String,
    pub pin: Option<String>,
    pub client_id: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub scope: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
}

async fn oauth_authorize_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<AuthorizeForm>,
) -> Response {
    let extras = state
        .config
        .read()
        .security
        .extra_oauth_redirect_prefixes
        .clone();
    if let Err(err) =
        state
            .oauth
            .validate_authorize_request_with_extras(&form.client_id, &form.redirect_uri, &extras)
    {
        return (
            StatusCode::BAD_REQUEST,
            Html(ui::render_error_page(
                "INVALID_REQUEST",
                "Invalid OAuth Request",
                &err.to_string(),
            )),
        )
            .into_response();
    }
    let mut redirect = match url::Url::parse(&form.redirect_uri) {
        Ok(u) => u,
        Err(_) => return (StatusCode::BAD_REQUEST, "invalid redirect_uri").into_response(),
    };
    let iss = request_origin(&state, &headers)
        .trim_end_matches('/')
        .to_string();

    if form.action != "approve" {
        {
            let mut pairs = redirect.query_pairs_mut();
            pairs.append_pair("error", "access_denied");
            if let Some(ref st) = form.state {
                pairs.append_pair("state", st);
            }
            pairs.append_pair("iss", &iss);
        }
        return Redirect::to(redirect.as_str()).into_response();
    }

    let pin = form.pin.as_deref().unwrap_or("");
    match state.oauth.approve_and_issue_code_with_extras(
        pin,
        &form.client_id,
        &form.redirect_uri,
        form.code_challenge.clone(),
        form.code_challenge_method.clone(),
        form.scope.clone(),
        &extras,
    ) {
        Ok(code) => {
            state.record_event(
                "oauth.authorize",
                format!("approved authorization for client {}", form.client_id),
                None,
                None,
                false,
            );
            {
                let mut pairs = redirect.query_pairs_mut();
                pairs.append_pair("code", &code);
                if let Some(ref st) = form.state {
                    pairs.append_pair("state", st);
                }
                pairs.append_pair("iss", &iss);
            }
            Redirect::to(redirect.as_str()).into_response()
        }
        Err(err) => {
            state.record_event(
                "oauth.authorize",
                format!("approval failed: {err}"),
                None,
                None,
                true,
            );
            let q = AuthorizeQuery {
                response_type: Some("code".into()),
                client_id: form.client_id.clone(),
                redirect_uri: form.redirect_uri.clone(),
                state: form.state.clone(),
                scope: form.scope.clone(),
                code_challenge: form.code_challenge.clone(),
                code_challenge_method: form.code_challenge_method.clone(),
            };
            match state.oauth.validate_authorize_request_with_extras(
                &form.client_id,
                &form.redirect_uri,
                &extras,
            ) {
                Ok(client) => Html(ui::render_consent_page(
                    &state,
                    &client,
                    &q,
                    Some(&err.to_string()),
                ))
                .into_response(),
                Err(e) => (
                    StatusCode::BAD_REQUEST,
                    Html(ui::render_error_page(
                        "INVALID_REQUEST",
                        "Invalid OAuth Request",
                        &e.to_string(),
                    )),
                )
                    .into_response(),
            }
        }
    }
}

async fn oauth_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let basic_auth = parse_basic_auth(&headers);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let parsed: Result<TokenRequest, String> = if content_type.contains("application/json") {
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    } else {
        parse_urlencoded_token_req(&body)
    };

    let req = match parsed {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_request", "error_description": e })),
            )
                .into_response();
        }
    };

    let grant_type_meta = req.grant_type.clone();
    let client_id_meta = req.client_id.clone();
    match state.oauth.exchange_token(req, basic_auth) {
        Ok(resp) => {
            state.record_event_with_detail(
                "oauth.token",
                "issued access token",
                None,
                None,
                false,
                Some(AuditEventDetail {
                    method: Some("POST /oauth/token".to_string()),
                    request: Some(AuditEventPayload::from_json(json!({
                        "grant_type": grant_type_meta,
                        "client_id": client_id_meta,
                    }))),
                    response: Some(AuditEventPayload::from_json(json!({
                        "token_type": resp.token_type,
                        "expires_in": resp.expires_in,
                        "scope": resp.scope,
                    }))),
                    ..Default::default()
                }),
            );
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store"), (header::PRAGMA, "no-cache")],
                Json(resp),
            )
                .into_response()
        }
        Err(err) => {
            state.record_event_with_detail(
                "oauth.token",
                format!("denied: {err}"),
                None,
                None,
                true,
                Some(AuditEventDetail {
                    method: Some("POST /oauth/token".to_string()),
                    request: Some(AuditEventPayload::from_json(json!({
                        "grant_type": grant_type_meta,
                        "client_id": client_id_meta,
                    }))),
                    response: Some(AuditEventPayload::from_json(json!({
                        "error": "invalid_grant",
                        "error_description": err.to_string(),
                    }))),
                    ..Default::default()
                }),
            );
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_grant", "error_description": err.to_string() })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct RevokeForm {
    token: String,
}

async fn oauth_revoke(
    State(state): State<Arc<AppState>>,
    Form(form): Form<RevokeForm>,
) -> StatusCode {
    let _ = state.oauth.revoke(&form.token);
    state.record_event("oauth.revoke", "revoked token", None, None, false);
    StatusCode::OK
}

/// Google Connected Apps docs explicitly accept 405 Method Not Allowed on GET /mcp.
async fn mcp_get_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST, DELETE")],
        "GET SSE stream not enabled; use POST for MCP Streamable HTTP",
    )
        .into_response()
}

async fn mcp_delete(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(unauth) = check_mcp_auth(&state, peer, &headers) {
        return unauth;
    }
    if let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
    {
        // Only drop ephemeral non-client sessions; OAuth client-scoped state (`client:*`)
        // intentionally persists across stateless cloud worker teardowns.
        if !sid.starts_with("client:") {
            state.sessions.write().remove(sid);
        }
    }
    StatusCode::OK.into_response()
}

async fn mcp_post(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let auth_client_id = match check_mcp_auth(&state, peer, &headers) {
        Ok(cid) => cid,
        Err(unauth) => return unauth,
    };

    let client_ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let wire_session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("mcp-{}", uuid::Uuid::new_v4().simple()));

    // Gemini Web's cloud fleet rotates Mcp-Session-Id across and even within turns.
    // Scope stateful session data (cwd, read_files, undo_stack) to the authenticated OAuth client_id
    // while echoing the wire Mcp-Session-Id header per Streamable HTTP spec.
    let state_session_id = match auth_client_id {
        Some(cid) => format!("client:{cid}"),
        None => wire_session_id.clone(),
    };

    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json");
    let wants_only_sse = accept.contains("text/event-stream") && !accept.contains("application/json");

    let req: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => {
            let err_resp = JsonRpcResponse::err(None, -32700, format!("invalid JSON-RPC: {err}"));
            return build_mcp_response(
                StatusCode::BAD_REQUEST,
                &wire_session_id,
                Some(err_resp),
                false,
            );
        }
    };

    let reply = dispatch_rpc(state, &state_session_id, req, client_ua).await;
    match reply {
        Some(r) => build_mcp_response(StatusCode::OK, &wire_session_id, Some(r), wants_only_sse),
        None => build_mcp_response(StatusCode::ACCEPTED, &wire_session_id, None, false),
    }
}

fn build_mcp_response(
    status: StatusCode,
    session_id: &str,
    payload: Option<JsonRpcResponse>,
    as_sse: bool,
) -> Response {
    let mut resp = match payload {
        None => status.into_response(),
        Some(p) if as_sse => {
            let json_str = serde_json::to_string(&p).unwrap_or_else(|_| "{}".into());
            let sse = format!("event: message\ndata: {json_str}\n\n");
            (
                status,
                [(header::CONTENT_TYPE, "text/event-stream")],
                sse,
            )
                .into_response()
        }
        Some(p) => (status, Json(p)).into_response(),
    };
    if let Ok(val) = HeaderValue::from_str(session_id) {
        resp.headers_mut().insert("mcp-session-id", val);
    }
    resp
}

fn check_mcp_auth(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<Option<String>, Response> {
    let require_oauth = state.config.read().server.require_oauth;
    if !require_oauth {
        return Ok(None);
    }
    // Check Bearer token first (always honored even over loopback)
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
        && let Some(client_id) = state.oauth.verify_bearer_client(token.trim())
    {
        return Ok(Some(client_id));
    }

    // Also allow explicit unauthenticated local-only bypass ONLY when LACA_ALLOW_LOOPBACK_NOAUTH=1
    if std::env::var("LACA_ALLOW_LOOPBACK_NOAUTH").as_deref() == Ok("1")
        && is_strict_local_request(peer, headers)
    {
        return Ok(None);
    }

    let origin = request_origin(state, headers);
    let www_auth = format!(
        "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource\", scope=\"mcp\""
    );
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "unauthorized",
            "error_description": "OAuth 2.1 Bearer token required"
        })),
    )
        .into_response();
    if let Ok(hv) = HeaderValue::from_str(&www_auth) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, hv);
    }
    Err(resp)
}

fn parse_basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?;
    let decoded = STANDARD.decode(raw.trim()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (id, secret) = text.split_once(':')?;
    Some((
        urlencoding::decode(id).ok()?.into_owned(),
        urlencoding::decode(secret).ok()?.into_owned(),
    ))
}

fn parse_urlencoded_token_req(body: &[u8]) -> Result<TokenRequest, String> {
    let mut map = std::collections::HashMap::<String, String>::new();
    for (k, v) in url::form_urlencoded::parse(body) {
        map.insert(k.into_owned(), v.into_owned());
    }
    let grant_type = map
        .remove("grant_type")
        .ok_or_else(|| "missing grant_type".to_string())?;
    Ok(TokenRequest {
        grant_type,
        code: map.remove("code"),
        redirect_uri: map.remove("redirect_uri"),
        client_id: map.remove("client_id"),
        client_secret: map.remove("client_secret"),
        code_verifier: map.remove("code_verifier"),
        refresh_token: map.remove("refresh_token"),
    })
}
