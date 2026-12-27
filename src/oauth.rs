use crate::security::ct_eq;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use parking_lot::RwLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Mandatory automatic rotation interval for the 6-digit Approval PIN (cannot be disabled).
pub const PIN_ROTATION_SECS: u64 = 30;

/// Built-in exact OAuth redirect URIs (ChatGPT Web, Claude Web, and Grok Web callbacks).
const ALLOWED_REDIRECT_EXACT: &[&str] = &[
    "https://chatgpt.com/connector_platform_oauth_redirect",
    "https://platform.openai.com/apps-manage/oauth",
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
    "https://grok.com/connectors-oauth-exchange-code/",
    "https://grok.com/connectors-oauth-exchange-code",
];

/// Built-in OAuth redirect URL prefixes (Google Account Linking, ChatGPT Web per-connector callbacks, and local loopback).
const ALLOWED_REDIRECT_PREFIXES: &[&str] = &[
    "https://oauth-redirect.googleusercontent.com/r/",
    "https://oauth-redirect-sandbox.googleusercontent.com/r/",
    "https://oauth-redirect-test.googleusercontent.com/r/",
    "https://oauth-redirect.googleusercontent.com/a/",
    "https://oauth-redirect-sandbox.googleusercontent.com/a/",
    "https://oauth-redirect-test.googleusercontent.com/a/",
    "https://chatgpt.com/connector/oauth/",
    "http://127.0.0.1:",
    "http://localhost:",
    "https://127.0.0.1:",
    "https://localhost:",
];

/// Default redirect URIs/prefixes assigned to `laca-static-client` (backfilled on load).
const STATIC_CLIENT_DEFAULT_REDIRECTS: &[&str] = &[
    "https://oauth-redirect.googleusercontent.com/r/",
    "https://chatgpt.com/connector/oauth/",
    "https://chatgpt.com/connector_platform_oauth_redirect",
    "https://platform.openai.com/apps-manage/oauth",
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
    "https://grok.com/connectors-oauth-exchange-code/",
    "https://grok.com/connectors-oauth-exchange-code",
    "http://127.0.0.1:",
];

const LOOPBACK_PORT_PREFIXES: &[&str] = &[
    "http://127.0.0.1:",
    "http://localhost:",
    "https://127.0.0.1:",
    "https://localhost:",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredClient {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthCodeRecord {
    pub code: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub scope: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRecord {
    pub access_token: String,
    pub refresh_token: String,
    pub client_id: String,
    pub scope: String,
    pub access_expires_at: DateTime<Utc>,
    pub refresh_expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PinSnapshot {
    pub pin: String,
    pub expires_at: DateTime<Utc>,
    pub remaining_ms: u64,
    pub interval_secs: u64,
}

#[derive(Debug, Clone)]
struct PinRotationState {
    secret: [u8; 32],
    anchor_instant: Instant,
    anchor_utc: DateTime<Utc>,
    manual_nonce: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct OAuthDiskState {
    #[serde(default)]
    setup_pin: String,
    clients: HashMap<String, RegisteredClient>,
    tokens: HashMap<String, TokenRecord>,
}

/// Built-in OAuth 2.1 + PKCE (S256) + Dynamic Client Registration (RFC 7591) server
/// supporting remote MCP clients (Gemini Web, ChatGPT Web, Claude Web, Grok Web) with non-rotating persistent refresh tokens.
pub struct OAuthStore {
    path: PathBuf,
    state: RwLock<OAuthDiskState>,
    pin_state: RwLock<PinRotationState>,
    codes: RwLock<HashMap<String, AuthCodeRecord>>,
}

impl OAuthStore {
    pub fn load_or_init(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("oauth_state.json");
        let mut disk = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<OAuthDiskState>(&raw).unwrap_or_default()
        } else {
            OAuthDiskState::default()
        };

        // Ensure a default static client exists for users who prefer manual Client ID/Secret entry,
        // and backfill new default redirect URIs for existing oauth_state.json files without rotating tokens.
        let static_client = disk
            .clients
            .entry("laca-static-client".to_string())
            .or_insert_with(|| RegisteredClient {
                client_id: "laca-static-client".to_string(),
                client_secret: Some(random_token(24)),
                client_name: "LACA Static OAuth Client".to_string(),
                redirect_uris: Vec::new(),
                token_endpoint_auth_method: "client_secret_post".to_string(),
                created_at: Utc::now(),
            });
        for default_uri in STATIC_CLIENT_DEFAULT_REDIRECTS {
            if !static_client.redirect_uris.iter().any(|u| u == default_uri) {
                static_client.redirect_uris.push((*default_uri).to_string());
            }
        }

        let mut secret = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut secret);
        let pin_state = PinRotationState {
            secret,
            anchor_instant: Instant::now(),
            anchor_utc: Utc::now(),
            manual_nonce: 0,
        };

        let store = Self {
            path,
            state: RwLock::new(disk),
            pin_state: RwLock::new(pin_state),
            codes: RwLock::new(HashMap::new()),
        };
        store.persist()?;
        Ok(store)
    }

    pub fn pin_snapshot(&self) -> PinSnapshot {
        let ps = self.pin_state.read();
        let elapsed = ps.anchor_instant.elapsed();
        Self::pin_snapshot_at(&ps, elapsed)
    }

    fn pin_snapshot_at(ps: &PinRotationState, elapsed: std::time::Duration) -> PinSnapshot {
        let interval = std::time::Duration::from_secs(PIN_ROTATION_SECS);
        let step = elapsed.as_secs() / PIN_ROTATION_SECS;
        let window_end_elapsed = interval * (step as u32 + 1);
        let remaining = window_end_elapsed.saturating_sub(elapsed);
        let expires_at = ps.anchor_utc + Duration::milliseconds(window_end_elapsed.as_millis() as i64);
        let pin = derive_rotating_pin(&ps.secret, step, ps.manual_nonce);
        PinSnapshot {
            pin,
            expires_at,
            remaining_ms: remaining.as_millis() as u64,
            interval_secs: PIN_ROTATION_SECS,
        }
    }

    pub fn setup_pin(&self) -> String {
        self.pin_snapshot().pin
    }

    pub fn rotate_pin(&self) -> Result<String> {
        let mut ps = self.pin_state.write();
        ps.manual_nonce = ps.manual_nonce.wrapping_add(1);
        ps.anchor_instant = Instant::now();
        ps.anchor_utc = Utc::now();
        Ok(Self::pin_snapshot_at(&ps, std::time::Duration::ZERO).pin)
    }

    pub fn static_client_credentials(&self) -> Option<(String, String)> {
        let st = self.state.read();
        let c = st.clients.get("laca-static-client")?;
        Some((c.client_id.clone(), c.client_secret.clone()?))
    }

    pub fn list_clients(&self) -> Vec<RegisteredClient> {
        self.state.read().clients.values().cloned().collect()
    }

    pub fn active_token_count(&self) -> usize {
        let now = Utc::now();
        self.state
            .read()
            .tokens
            .values()
            .filter(|t| t.refresh_expires_at > now)
            .count()
    }

    pub fn active_token_counts_by_client(&self) -> HashMap<String, usize> {
        let now = Utc::now();
        let mut counts = HashMap::new();
        for tok in self.state.read().tokens.values() {
            if tok.refresh_expires_at > now {
                *counts.entry(tok.client_id.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// RFC 9728 Protected Resource Metadata (`/.well-known/oauth-protected-resource`).
    pub fn protected_resource_metadata(origin: &str) -> serde_json::Value {
        let origin = origin.trim_end_matches('/');
        serde_json::json!({
            "resource": format!("{origin}/mcp"),
            "authorization_servers": [origin],
            "bearer_methods_supported": ["header"],
            "scopes_supported": ["mcp"]
        })
    }

    /// RFC 8414 Authorization Server Metadata (`/.well-known/oauth-authorization-server`).
    pub fn authorization_server_metadata(origin: &str) -> serde_json::Value {
        let origin = origin.trim_end_matches('/');
        serde_json::json!({
            "issuer": origin,
            "authorization_endpoint": format!("{origin}/oauth/authorize"),
            "token_endpoint": format!("{origin}/oauth/token"),
            "registration_endpoint": format!("{origin}/oauth/register"),
            "revocation_endpoint": format!("{origin}/oauth/revoke"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
            "authorization_response_iss_parameter_supported": true,
            "scopes_supported": ["mcp"]
        })
    }

    /// RFC 7591 Dynamic Client Registration (`POST /oauth/register`).
    pub fn register_client(&self, req: DcrRequest) -> Result<DcrResponse> {
        self.register_client_with_extras(req, &[])
    }

    /// RFC 7591 Dynamic Client Registration with optional user-configured extra redirect rules.
    pub fn register_client_with_extras(
        &self,
        req: DcrRequest,
        extra_redirect_prefixes: &[String],
    ) -> Result<DcrResponse> {
        if req.redirect_uris.is_empty() {
            bail!("redirect_uris must contain at least one allowed redirect URI");
        }
        for uri in &req.redirect_uris {
            if !is_allowed_redirect_uri_with_extras(uri, extra_redirect_prefixes) {
                bail!("redirect_uri '{}' is not in the allowed OAuth redirect list", uri);
            }
        }
        let auth_method = req
            .token_endpoint_auth_method
            .unwrap_or_else(|| "client_secret_post".to_string());
        let client_id = format!("laca_{}", random_token(16));
        let client_secret = if auth_method == "none" {
            None
        } else {
            Some(random_token(24))
        };
        let client_name = req
            .client_name
            .unwrap_or_else(|| "MCP OAuth Client".to_string());
        let record = RegisteredClient {
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
            client_name: client_name.clone(),
            redirect_uris: req.redirect_uris.clone(),
            token_endpoint_auth_method: auth_method.clone(),
            created_at: Utc::now(),
        };
        self.state.write().clients.insert(client_id.clone(), record);
        self.persist()?;
        Ok(DcrResponse {
            client_id,
            client_secret,
            client_name,
            redirect_uris: req.redirect_uris,
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            response_types: vec!["code".into()],
            token_endpoint_auth_method: auth_method,
            client_id_issued_at: Utc::now().timestamp(),
        })
    }

    pub fn validate_authorize_request(
        &self,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<RegisteredClient> {
        self.validate_authorize_request_with_extras(client_id, redirect_uri, &[])
    }

    pub fn validate_authorize_request_with_extras(
        &self,
        client_id: &str,
        redirect_uri: &str,
        extra_redirect_prefixes: &[String],
    ) -> Result<RegisteredClient> {
        let st = self.state.read();
        let client = st
            .clients
            .get(client_id)
            .cloned()
            .with_context(|| format!("unknown client_id '{client_id}'"))?;
        if !is_allowed_redirect_uri_with_extras(redirect_uri, extra_redirect_prefixes) {
            bail!("redirect_uri '{}' is not allowed", redirect_uri);
        }
        let matches_registered = client.redirect_uris.iter().any(|reg| {
            reg == redirect_uri
                || (client.client_id == "laca-static-client"
                    && ((ALLOWED_REDIRECT_EXACT.contains(&reg.as_str())
                        && matches_exact_redirect(redirect_uri, reg))
                        || matches_redirect_rule(redirect_uri, reg)))
        });
        if !matches_registered {
            bail!(
                "redirect_uri '{}' does not match registered URIs for client",
                redirect_uri
            );
        }
        Ok(client)
    }

    /// Approve authorization using the owner's setup PIN and mint a short-lived authorization code.
    pub fn approve_and_issue_code(
        &self,
        pin: &str,
        client_id: &str,
        redirect_uri: &str,
        code_challenge: Option<String>,
        code_challenge_method: Option<String>,
        scope: Option<String>,
    ) -> Result<String> {
        self.approve_and_issue_code_with_extras(
            pin,
            client_id,
            redirect_uri,
            code_challenge,
            code_challenge_method,
            scope,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn approve_and_issue_code_with_extras(
        &self,
        pin: &str,
        client_id: &str,
        redirect_uri: &str,
        code_challenge: Option<String>,
        code_challenge_method: Option<String>,
        scope: Option<String>,
        extra_redirect_prefixes: &[String],
    ) -> Result<String> {
        let expected = self.setup_pin();
        if !ct_eq(pin.trim(), &expected) {
            bail!("invalid approval PIN");
        }
        self.validate_authorize_request_with_extras(
            client_id,
            redirect_uri,
            extra_redirect_prefixes,
        )?;

        if let Some(ref method) = code_challenge_method
            && method != "S256"
        {
            bail!("only S256 PKCE code_challenge_method is supported");
        }

        let code = random_token(24);
        let rec = AuthCodeRecord {
            code: code.clone(),
            client_id: client_id.to_string(),
            redirect_uri: redirect_uri.to_string(),
            code_challenge,
            code_challenge_method,
            scope: scope.unwrap_or_else(|| "mcp".to_string()),
            expires_at: Utc::now() + Duration::minutes(5),
        };
        self.codes.write().insert(code.clone(), rec);
        Ok(code)
    }

    /// Exchange `authorization_code` (with mandatory PKCE S256 check when challenge present) or `refresh_token`.
    pub fn exchange_token(&self, req: TokenRequest, basic_auth: Option<(String, String)>) -> Result<TokenResponse> {
        let (client_id, client_secret) = match basic_auth {
            Some((id, sec)) => (id, Some(sec)),
            None => (req.client_id.clone().unwrap_or_default(), req.client_secret.clone()),
        };

        match req.grant_type.as_str() {
            "authorization_code" => {
                let code = req.code.as_deref().context("missing code")?;
                let rec = self
                    .codes
                    .write()
                    .remove(code)
                    .context("invalid or expired authorization code")?;
                if rec.expires_at < Utc::now() {
                    bail!("authorization code expired");
                }
                let effective_client_id = if client_id.is_empty() {
                    rec.client_id.clone()
                } else {
                    client_id
                };
                if effective_client_id != rec.client_id {
                    bail!("client_id mismatch");
                }
                self.verify_client_secret(&effective_client_id, client_secret.as_deref())?;

                if let Some(ref req_redir) = req.redirect_uri
                    && req_redir != &rec.redirect_uri
                {
                    bail!("redirect_uri mismatch");
                }

                // Verify PKCE S256
                if let Some(ref challenge) = rec.code_challenge {
                    let verifier = req
                        .code_verifier
                        .as_deref()
                        .context("missing PKCE code_verifier")?;
                    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                    if !ct_eq(&computed, challenge) {
                        bail!("PKCE code_verifier verification failed");
                    }
                }

                let access_token = format!("laca_at_{}", random_token(32));
                let refresh_token = format!("laca_rt_{}", random_token(32));
                let now = Utc::now();
                let ttl_secs: i64 = 30 * 24 * 3600; // 30 days
                let token_rec = TokenRecord {
                    access_token: access_token.clone(),
                    refresh_token: refresh_token.clone(),
                    client_id: effective_client_id,
                    scope: rec.scope.clone(),
                    access_expires_at: now + Duration::seconds(ttl_secs),
                    refresh_expires_at: now + Duration::days(365),
                    created_at: now,
                };
                self.state
                    .write()
                    .tokens
                    .insert(access_token.clone(), token_rec);
                self.persist()?;

                Ok(TokenResponse {
                    access_token,
                    token_type: "Bearer".to_string(),
                    expires_in: ttl_secs,
                    refresh_token: Some(refresh_token),
                    scope: Some(rec.scope),
                })
            }
            "refresh_token" => {
                // Google Connected Apps Persistent Linking requires returning the EXACT SAME
                // refresh_token (non-rotating) with an extended expiry!
                let rt = req.refresh_token.as_deref().context("missing refresh_token")?;
                let mut st = self.state.write();
                let existing_key = st
                    .tokens
                    .iter()
                    .find(|(_, v)| ct_eq(&v.refresh_token, rt))
                    .map(|(k, _)| k.clone())
                    .context("invalid refresh_token")?;
                let existing = st.tokens.get(&existing_key).cloned().unwrap();
                if existing.refresh_expires_at < Utc::now() {
                    st.tokens.remove(&existing_key);
                    drop(st);
                    let _ = self.persist();
                    bail!("refresh_token expired");
                }
                drop(st);
                if !client_id.is_empty() {
                    if client_id != existing.client_id {
                        bail!("client_id mismatch");
                    }
                    self.verify_client_secret(&client_id, client_secret.as_deref())?;
                }

                let new_access = format!("laca_at_{}", random_token(32));
                let now = Utc::now();
                let ttl_secs: i64 = 30 * 24 * 3600;
                let updated = TokenRecord {
                    access_token: new_access.clone(),
                    refresh_token: existing.refresh_token.clone(), // non-rotating!
                    client_id: existing.client_id,
                    scope: existing.scope.clone(),
                    access_expires_at: now + Duration::seconds(ttl_secs),
                    refresh_expires_at: now + Duration::days(365),
                    created_at: existing.created_at,
                };
                {
                    let mut st = self.state.write();
                    st.tokens.remove(&existing_key);
                    st.tokens.insert(new_access.clone(), updated);
                }
                self.persist()?;

                Ok(TokenResponse {
                    access_token: new_access,
                    token_type: "Bearer".to_string(),
                    expires_in: ttl_secs,
                    refresh_token: Some(existing.refresh_token),
                    scope: Some(existing.scope),
                })
            }
            other => bail!("unsupported grant_type '{other}'"),
        }
    }

    pub fn verify_bearer(&self, token: &str) -> bool {
        self.verify_bearer_client(token).is_some()
    }

    /// Validate a Bearer token and return its owning `client_id` for stable cross-worker session scoping.
    pub fn verify_bearer_client(&self, token: &str) -> Option<String> {
        let now = Utc::now();
        let st = self.state.read();
        st.tokens
            .values()
            .find(|rec| ct_eq(&rec.access_token, token) && rec.access_expires_at > now)
            .map(|rec| rec.client_id.clone())
    }

    pub fn revoke(&self, token: &str) -> Result<bool> {
        let mut st = self.state.write();
        let before = st.tokens.len();
        st.tokens
            .retain(|_, v| !ct_eq(&v.access_token, token) && !ct_eq(&v.refresh_token, token));
        let changed = st.tokens.len() != before;
        drop(st);
        if changed {
            self.persist()?;
        }
        Ok(changed)
    }

    pub fn revoke_client_tokens(&self, client_id: &str) -> Result<usize> {
        let removed = {
            let mut st = self.state.write();
            let before = st.tokens.len();
            st.tokens.retain(|_, v| v.client_id != client_id);
            before - st.tokens.len()
        };
        self.codes.write().retain(|_, c| c.client_id != client_id);
        if removed > 0 {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn revoke_all_tokens(&self) -> Result<usize> {
        let mut st = self.state.write();
        let count = st.tokens.len();
        st.tokens.clear();
        drop(st);
        self.codes.write().clear();
        self.persist()?;
        Ok(count)
    }

    /// Mint a local convenience bearer token (used by CLI tests / local inspector).
    pub fn mint_local_token(&self, label: &str) -> Result<String> {
        let access_token = format!("laca_at_{}", random_token(32));
        let refresh_token = format!("laca_rt_{}", random_token(32));
        let now = Utc::now();
        let rec = TokenRecord {
            access_token: access_token.clone(),
            refresh_token,
            client_id: label.to_string(),
            scope: "mcp".to_string(),
            access_expires_at: now + Duration::days(30),
            refresh_expires_at: now + Duration::days(365),
            created_at: now,
        };
        self.state.write().tokens.insert(access_token.clone(), rec);
        self.persist()?;
        Ok(access_token)
    }

    fn verify_client_secret(&self, client_id: &str, provided: Option<&str>) -> Result<()> {
        let st = self.state.read();
        let client = st
            .clients
            .get(client_id)
            .with_context(|| format!("unknown client_id '{client_id}'"))?;
        if let Some(ref expected) = client.client_secret {
            let got = provided.context("missing client_secret")?;
            if !ct_eq(got, expected) {
                bail!("invalid client_secret");
            }
        }
        Ok(())
    }

    fn persist(&self) -> Result<()> {
        let json = serde_json::to_string_pretty(&*self.state.read())?;
        let tmp = self.path.with_extension(format!("tmp.{}", std::process::id()));
        std::fs::write(&tmp, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

pub fn is_allowed_redirect_uri(uri: &str) -> bool {
    is_allowed_redirect_uri_with_extras(uri, &[])
}

pub fn is_allowed_redirect_uri_with_extras(uri: &str, extras: &[String]) -> bool {
    if ALLOWED_REDIRECT_EXACT
        .iter()
        .any(|rule| matches_exact_redirect(uri, rule))
        || ALLOWED_REDIRECT_PREFIXES
            .iter()
            .any(|rule| matches_redirect_rule(uri, rule))
    {
        return true;
    }
    extras
        .iter()
        .filter(|entry| is_valid_extra_redirect_entry(entry))
        .any(|entry| matches_redirect_rule(uri, entry.trim()))
}

/// Validates a user-configured `security.extra_oauth_redirect_prefixes` entry.
/// Rejects wildcards, credentials, bare origins/schemes, query/fragment, dot traversal,
/// and non-HTTPS non-loopback entries.
pub fn is_valid_extra_redirect_entry(raw: &str) -> bool {
    let entry = raw.trim();
    if entry.is_empty()
        || entry.chars().any(char::is_whitespace)
        || entry.contains('*')
        || has_unsafe_path_tokens(entry)
    {
        return false;
    }
    if LOOPBACK_PORT_PREFIXES.contains(&entry) {
        return true;
    }
    let Ok(url) = url::Url::parse(entry) else {
        return false;
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    let is_loopback = host == "127.0.0.1" || host == "localhost";
    match url.scheme() {
        "https" => {}
        "http" if is_loopback => {}
        _ => return false,
    }
    url.path().len() > 1 && url.path() != "/"
}

fn has_unsafe_path_tokens(raw: &str) -> bool {
    let before_query = raw.split(['?', '#']).next().unwrap_or(raw);
    let lower = before_query.to_ascii_lowercase();
    if before_query.contains('\\')
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains('@')
    {
        return true;
    }
    let path = match before_query.find("://").and_then(|i| {
        let rest = &before_query[i + 3..];
        rest.find('/').map(|j| &rest[j..])
    }) {
        Some(p) => p,
        None => return false,
    };
    path.split('/').any(|seg| seg == "." || seg == "..")
}

fn matches_exact_redirect(uri: &str, rule: &str) -> bool {
    if uri.is_empty() || uri.chars().any(char::is_whitespace) || has_unsafe_path_tokens(uri) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    uri == rule
}

fn matches_redirect_rule(uri: &str, rule: &str) -> bool {
    if uri.is_empty() || uri.chars().any(char::is_whitespace) || has_unsafe_path_tokens(uri) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    if LOOPBACK_PORT_PREFIXES.contains(&rule) {
        if !uri.starts_with(rule) || parsed.port().is_none() {
            return false;
        }
        let expected_scheme = if rule.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let expected_host = if rule.contains("127.0.0.1") {
            "127.0.0.1"
        } else {
            "localhost"
        };
        return parsed.scheme() == expected_scheme && parsed.host_str() == Some(expected_host);
    }
    let Ok(rule_url) = url::Url::parse(rule) else {
        return false;
    };
    if parsed.scheme() != rule_url.scheme()
        || parsed.host_str() != rule_url.host_str()
        || parsed.port_or_known_default() != rule_url.port_or_known_default()
    {
        return false;
    }
    if rule.ends_with('/') {
        let prefix = rule_url.path();
        let path = parsed.path();
        path.starts_with(prefix) && path.len() > prefix.len()
    } else {
        uri == rule
    }
}

fn random_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn derive_rotating_pin(secret: &[u8; 32], step: u64, manual_nonce: u64) -> String {
    let mut msg = [0u8; 16];
    msg[..8].copy_from_slice(&step.to_be_bytes());
    msg[8..].copy_from_slice(&manual_nonce.to_be_bytes());
    let mac = hmac_sha256(secret, &msg);
    let n = u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]) % 1_000_000;
    format!("{n:06}")
}

#[derive(Debug, Clone, Deserialize)]
pub struct DcrRequest {
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DcrResponse {
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub grant_types: Vec<String>,
    pub response_types: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub client_id_issued_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenRequest {
    pub grant_type: String,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub code_verifier: Option<String>,
    pub refresh_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth21_dcr_pkce_and_non_rotating_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let store = OAuthStore::load_or_init(tmp.path()).unwrap();

        let redirect = "https://oauth-redirect.googleusercontent.com/r/test-project";
        let dcr = store
            .register_client(DcrRequest {
                client_name: Some("Gemini".into()),
                redirect_uris: vec![redirect.into()],
                token_endpoint_auth_method: Some("client_secret_post".into()),
            })
            .unwrap();

        // PKCE S256
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        let pin = store.setup_pin();
        let code = store
            .approve_and_issue_code(
                &pin,
                &dcr.client_id,
                redirect,
                Some(challenge),
                Some("S256".into()),
                Some("mcp".into()),
            )
            .unwrap();

        let tok = store
            .exchange_token(
                TokenRequest {
                    grant_type: "authorization_code".into(),
                    code: Some(code),
                    redirect_uri: Some(redirect.into()),
                    client_id: Some(dcr.client_id.clone()),
                    client_secret: dcr.client_secret.clone(),
                    code_verifier: Some(verifier.into()),
                    refresh_token: None,
                },
                None,
            )
            .unwrap();

        assert!(store.verify_bearer(&tok.access_token));
        let rt1 = tok.refresh_token.clone().unwrap();

        // Refresh must keep refresh_token non-rotating per Google Connected Apps spec.
        let tok2 = store
            .exchange_token(
                TokenRequest {
                    grant_type: "refresh_token".into(),
                    code: None,
                    redirect_uri: None,
                    client_id: Some(dcr.client_id),
                    client_secret: dcr.client_secret,
                    code_verifier: None,
                    refresh_token: Some(rt1.clone()),
                },
                None,
            )
            .unwrap();

        assert_eq!(tok2.refresh_token.as_deref(), Some(rt1.as_str()));
        assert!(store.verify_bearer(&tok2.access_token));
        assert!(!store.verify_bearer(&tok.access_token));
    }

    #[test]
    fn redirect_allowlist_chatgpt_google_loopback_and_strict_rejections() {
        // Allowed built-ins
        assert!(is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/OL36hdm0vMC7"));
        assert!(is_allowed_redirect_uri("https://chatgpt.com/connector_platform_oauth_redirect"));
        assert!(is_allowed_redirect_uri("https://platform.openai.com/apps-manage/oauth"));
        assert!(is_allowed_redirect_uri("https://claude.ai/api/mcp/auth_callback"));
        assert!(is_allowed_redirect_uri("https://claude.com/api/mcp/auth_callback"));
        assert!(is_allowed_redirect_uri("https://oauth-redirect.googleusercontent.com/r/my-proj"));
        assert!(is_allowed_redirect_uri("http://127.0.0.1:4321/callback"));
        assert!(is_allowed_redirect_uri("https://localhost:8443/cb"));

        // Rejected unsafe/non-matching URIs
        assert!(!is_allowed_redirect_uri("https://claude.ai/api/mcp/auth_callback/extra"));
        assert!(!is_allowed_redirect_uri("https://claude.ai/api/mcp/auth_callback?next=evil"));
        assert!(!is_allowed_redirect_uri("https://claude.ai.evil.com/api/mcp/auth_callback"));
        assert!(!is_allowed_redirect_uri("http://claude.ai/api/mcp/auth_callback"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector_platform_oauth_redirect.evil"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector_platform_oauth_redirect/extra"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/../../evil"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/%2e%2e/evil"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/abc?next=evil"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com/connector/oauth/abc#frag"));
        assert!(!is_allowed_redirect_uri("https://user@chatgpt.com/connector/oauth/abc"));
        assert!(!is_allowed_redirect_uri("https://chatgpt.com.evil.com/connector/oauth/abc"));
        assert!(!is_allowed_redirect_uri("http://chatgpt.com/connector/oauth/abc"));
        assert!(!is_allowed_redirect_uri("http://127.0.0.1/callback"));
        assert!(!is_allowed_redirect_uri("https://evil.example/oauth/callback"));
    }

    #[test]
    fn extra_oauth_redirect_entries_validation_and_matching() {
        let extras = vec![
            "https://custom.example/oauth/callback".to_string(),
            "https://custom.example/oauth/dynamic/".to_string(),
            // Invalid entries that must be ignored
            "*".to_string(),
            "https://*/oauth/cb".to_string(),
            "https://bare.example".to_string(),
            "https://bare.example/".to_string(),
            "http://insecure.example/oauth/cb".to_string(),
            "https://user:pass@custom.example/cb".to_string(),
            "https://custom.example/oauth/../cb".to_string(),
            "https://custom.example/oauth/cb?foo=1".to_string(),
        ];
        assert!(is_valid_extra_redirect_entry(&extras[0]));
        assert!(is_valid_extra_redirect_entry(&extras[1]));
        for bad in &extras[2..] {
            assert!(!is_valid_extra_redirect_entry(bad), "expected invalid: {bad}");
        }

        assert!(is_allowed_redirect_uri_with_extras("https://custom.example/oauth/callback", &extras));
        assert!(is_allowed_redirect_uri_with_extras("https://custom.example/oauth/dynamic/abc", &extras));
        assert!(!is_allowed_redirect_uri_with_extras("https://custom.example/oauth/callback2", &extras));
        assert!(!is_allowed_redirect_uri_with_extras("https://custom.example/oauth/dynamic/", &extras));
        assert!(!is_allowed_redirect_uri_with_extras("http://insecure.example/oauth/cb", &extras));
        assert!(!is_allowed_redirect_uri_with_extras("https://bare.example/anything", &extras));
    }

    #[test]
    fn static_client_backfills_chatgpt_redirects_without_rotating_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy_json = serde_json::json!({
            "setup_pin": "654321",
            "clients": {
                "laca-static-client": {
                    "client_id": "laca-static-client",
                    "client_secret": "existing-secret-123",
                    "client_name": "LACA Static OAuth Client",
                    "redirect_uris": [
                        "https://oauth-redirect.googleusercontent.com/r/",
                        "http://127.0.0.1:"
                    ],
                    "token_endpoint_auth_method": "client_secret_post",
                    "created_at": "2026-01-01T00:00:00Z"
                }
            },
            "tokens": {}
        });
        std::fs::write(
            tmp.path().join("oauth_state.json"),
            serde_json::to_string_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let store = OAuthStore::load_or_init(tmp.path()).unwrap();
        let pin = store.setup_pin();
        assert_eq!(pin.len(), 6);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(
            store.static_client_credentials(),
            Some(("laca-static-client".into(), "existing-secret-123".into()))
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://chatgpt.com/connector/oauth/OL36hdm0vMC7",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://chatgpt.com/connector_platform_oauth_redirect",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://claude.ai/api/mcp/auth_callback",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://claude.com/api/mcp/auth_callback",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://claude.ai/api/mcp/auth_callback.evil",
                )
                .is_err()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://chatgpt.com/connector_platform_oauth_redirect.evil",
                )
                .is_err()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://grok.com/connectors-oauth-exchange-code/",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://grok.com/connectors-oauth-exchange-code",
                )
                .is_ok()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://grok.com/connectors-oauth-exchange-code/extra",
                )
                .is_err()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://grok.com/connectors-oauth-exchange-code/?x=1",
                )
                .is_err()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://grok.com/connectors-oauth-exchange-code.evil",
                )
                .is_err()
        );
        assert!(
            store
                .validate_authorize_request(
                    "laca-static-client",
                    "https://user@grok.com/connectors-oauth-exchange-code/",
                )
                .is_err()
        );
    }

    #[test]
    fn grok_oauth_redirect_exact_match_handles_trailing_slash() {
        assert!(is_allowed_redirect_uri(
            "https://grok.com/connectors-oauth-exchange-code/"
        ));
        assert!(is_allowed_redirect_uri(
            "https://grok.com/connectors-oauth-exchange-code"
        ));
        assert!(!is_allowed_redirect_uri(
            "https://grok.com/connectors-oauth-exchange-code/evil"
        ));
        assert!(!is_allowed_redirect_uri(
            "https://grok.com/connectors-oauth-exchange-code/../evil"
        ));
        assert!(!is_allowed_redirect_uri(
            "http://grok.com/connectors-oauth-exchange-code/"
        ));
        assert!(!is_allowed_redirect_uri(
            "https://grok.com.evil.com/connectors-oauth-exchange-code/"
        ));
    }

    #[test]
    fn authorization_server_metadata_advertises_rfc9207_iss() {
        let meta = OAuthStore::authorization_server_metadata("https://example.ts.net/");
        assert_eq!(meta["issuer"], "https://example.ts.net");
        assert_eq!(meta["authorization_response_iss_parameter_supported"], true);
    }

    #[test]
    fn pin_auto_rotates_on_30s_boundary_and_manual_rotate_resets() {
        let tmp = tempfile::tempdir().unwrap();
        let store = OAuthStore::load_or_init(tmp.path()).unwrap();

        let (p0, p1) = {
            let ps = store.pin_state.read();
            let s0 = OAuthStore::pin_snapshot_at(&ps, std::time::Duration::from_secs(0));
            let s0_mid = OAuthStore::pin_snapshot_at(&ps, std::time::Duration::from_secs(29));
            let s1 = OAuthStore::pin_snapshot_at(&ps, std::time::Duration::from_secs(30));
            assert_eq!(s0.pin, s0_mid.pin);
            assert_eq!(s0.interval_secs, PIN_ROTATION_SECS);
            assert_eq!(s0_mid.remaining_ms, 1000);
            assert_eq!(s1.remaining_ms, PIN_ROTATION_SECS * 1000);
            assert_eq!(s1.pin.len(), 6);
            assert!(s1.pin.chars().all(|c| c.is_ascii_digit()));
            (s0.pin, s1.pin)
        };
        assert_ne!(p0, p1, "PIN should rotate across 30s boundary");

        // Manual rotate bumps nonce and resets the 30s countdown without writing to disk.
        let disk_before = std::fs::read_to_string(tmp.path().join("oauth_state.json")).unwrap();
        let rotated = store.rotate_pin().unwrap();
        let disk_after = std::fs::read_to_string(tmp.path().join("oauth_state.json")).unwrap();
        assert_eq!(disk_before, disk_after, "PIN rotation must not write to disk");
        assert_ne!(rotated, p0);
        let snap = store.pin_snapshot();
        assert_eq!(snap.pin, rotated);
        assert!(snap.remaining_ms > (PIN_ROTATION_SECS - 2) * 1000);
        assert!(snap.remaining_ms <= PIN_ROTATION_SECS * 1000);

        // Strict cutoff: previous PIN must be rejected immediately after rotation.
        let err = store.approve_and_issue_code(
            &p0,
            "laca-static-client",
            "https://oauth-redirect.googleusercontent.com/r/test-proj",
            None,
            None,
            Some("mcp".into()),
        );
        assert!(err.is_err());
    }

    #[test]
    fn revoke_client_tokens_and_counts_are_scoped_per_client() {
        let tmp = tempfile::tempdir().unwrap();
        let store = OAuthStore::load_or_init(tmp.path()).unwrap();

        let t1 = store.mint_local_token("client-a").unwrap();
        let t2 = store.mint_local_token("client-a").unwrap();
        let t3 = store.mint_local_token("client-b").unwrap();

        let counts = store.active_token_counts_by_client();
        assert_eq!(counts.get("client-a").copied(), Some(2));
        assert_eq!(counts.get("client-b").copied(), Some(1));

        let removed = store.revoke_client_tokens("client-a").unwrap();
        assert_eq!(removed, 2);
        assert!(!store.verify_bearer(&t1));
        assert!(!store.verify_bearer(&t2));
        assert!(store.verify_bearer(&t3));

        let counts_after = store.active_token_counts_by_client();
        assert_eq!(counts_after.get("client-a").copied().unwrap_or(0), 0);
        assert_eq!(counts_after.get("client-b").copied(), Some(1));

        assert_eq!(store.revoke_client_tokens("client-a").unwrap(), 0);
    }
}
