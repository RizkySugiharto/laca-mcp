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

/// Official Google Account Linking & local dev OAuth redirect allowlist (from Connected Apps OAuth 2.1 guide).
const ALLOWED_REDIRECT_PREFIXES: &[&str] = &[
    "https://oauth-redirect.googleusercontent.com/r/",
    "https://oauth-redirect-sandbox.googleusercontent.com/r/",
    "https://oauth-redirect-test.googleusercontent.com/r/",
    "https://oauth-redirect.googleusercontent.com/a/",
    "https://oauth-redirect-sandbox.googleusercontent.com/a/",
    "https://oauth-redirect-test.googleusercontent.com/a/",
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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct OAuthDiskState {
    setup_pin: String,
    clients: HashMap<String, RegisteredClient>,
    tokens: HashMap<String, TokenRecord>,
}

/// Built-in OAuth 2.1 + PKCE (S256) + Dynamic Client Registration (RFC 7591) server
/// tailored for Gemini Web Connected Apps (non-rotating persistent refresh tokens).
pub struct OAuthStore {
    path: PathBuf,
    state: RwLock<OAuthDiskState>,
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

        if disk.setup_pin.is_empty() {
            disk.setup_pin = generate_pin();
        }
        // Ensure a default static client exists for users who prefer Additional Settings -> Client ID/Secret.
        if !disk.clients.contains_key("laca-static-client") {
            let secret = random_token(24);
            disk.clients.insert(
                "laca-static-client".to_string(),
                RegisteredClient {
                    client_id: "laca-static-client".to_string(),
                    client_secret: Some(secret),
                    client_name: "LACA Static OAuth Client".to_string(),
                    redirect_uris: vec![
                        "https://oauth-redirect.googleusercontent.com/r/".to_string(),
                        "http://127.0.0.1:".to_string(),
                    ],
                    token_endpoint_auth_method: "client_secret_post".to_string(),
                    created_at: Utc::now(),
                },
            );
        }

        let store = Self {
            path,
            state: RwLock::new(disk),
            codes: RwLock::new(HashMap::new()),
        };
        store.persist()?;
        Ok(store)
    }

    pub fn setup_pin(&self) -> String {
        self.state.read().setup_pin.clone()
    }

    pub fn rotate_pin(&self) -> Result<String> {
        let new_pin = generate_pin();
        self.state.write().setup_pin = new_pin.clone();
        self.persist()?;
        Ok(new_pin)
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
            "scopes_supported": ["mcp"]
        })
    }

    /// RFC 7591 Dynamic Client Registration (`POST /oauth/register`).
    pub fn register_client(&self, req: DcrRequest) -> Result<DcrResponse> {
        if req.redirect_uris.is_empty() {
            bail!("redirect_uris must contain at least one allowed redirect URI");
        }
        for uri in &req.redirect_uris {
            if !is_allowed_redirect_uri(uri) {
                bail!(
                    "redirect_uri '{}' is not in the Google Account Linking or loopback allowlist",
                    uri
                );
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
            .unwrap_or_else(|| "Gemini Connected App".to_string());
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

    pub fn validate_authorize_request(&self, client_id: &str, redirect_uri: &str) -> Result<RegisteredClient> {
        let st = self.state.read();
        let client = st
            .clients
            .get(client_id)
            .cloned()
            .with_context(|| format!("unknown client_id '{client_id}'"))?;
        if !is_allowed_redirect_uri(redirect_uri) {
            bail!("redirect_uri '{}' is not allowed", redirect_uri);
        }
        let matches_registered = client.redirect_uris.iter().any(|reg| {
            reg == redirect_uri
                || (client.client_id == "laca-static-client" && redirect_uri.starts_with(reg))
        });
        if !matches_registered {
            bail!("redirect_uri '{}' does not match registered URIs for client", redirect_uri);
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
        let expected = self.setup_pin();
        if !ct_eq(pin.trim(), &expected) {
            bail!("invalid approval PIN");
        }
        self.validate_authorize_request(client_id, redirect_uri)?;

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
    ALLOWED_REDIRECT_PREFIXES.iter().any(|p| uri.starts_with(p))
}

fn random_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn generate_pin() -> String {
    let mut bytes = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut bytes);
    let n = u32::from_be_bytes(bytes) % 1_000_000;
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
}
