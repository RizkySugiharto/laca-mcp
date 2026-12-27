# MCP & OAuth 2.1 Protocol Reference

Wire-level contract for `laca`'s MCP Streamable HTTP server, local stdio transport, and embedded OAuth 2.1 + PKCE (`S256`) + Dynamic Client Registration (RFC 7591) server.

---

## 1. End-to-End Gemini Web Handshake

```mermaid
sequenceDiagram
    participant GW as Gemini Web (Google Backend)
    participant User as Local Owner (Browser)
    participant LACA as laca HTTP Server

    GW->>LACA: POST /mcp (no token)
    LACA-->>GW: 401 + WWW-Authenticate (RFC 9728 resource_metadata)
    GW->>LACA: GET /.well-known/oauth-protected-resource
    LACA-->>GW: 200 JSON (resource, authorization_servers)
    GW->>LACA: GET /.well-known/oauth-authorization-server
    LACA-->>GW: 200 JSON (authorize, token, register, S256)
    GW->>LACA: POST /oauth/register (RFC 7591 DCR)
    LACA-->>GW: 201 JSON (client_id, client_secret)
    GW->>User: Open popup GET /oauth/authorize?code_challenge=...
    User->>LACA: POST /oauth/authorize (6-digit Setup PIN + approve)
    LACA-->>User: 303 Redirect to oauth-redirect.googleusercontent.com?code=...
    GW->>LACA: POST /oauth/token (authorization_code + code_verifier)
    LACA-->>GW: 200 JSON (access_token 30d + non-rotating refresh_token 365d)
    GW->>LACA: POST /mcp initialize (Bearer token, protocol 2025-11-25)
    LACA-->>GW: 200 JSON + Mcp-Session-Id + instructions
    GW->>LACA: POST /mcp tools/list
    LACA-->>GW: 200 JSON (12 static tools + safety annotations)
```

---

## 2. Complete HTTP Route Table (`src/mcp/http.rs`)

| Method | Path | Auth / Access | Purpose |
| :--- | :--- | :--- | :--- |
| `GET` | `/health`, `/api/health` | Public | Readiness check for Tailscale Funnel, Cloudflared, and operators |
| `GET` | `/.well-known/oauth-protected-resource`, `.../mcp`, `.../mcp/v1` | Public | RFC 9728 Protected Resource Metadata (HTTP 200 JSON) |
| `GET` | `/.well-known/oauth-authorization-server`, `/.well-known/openid-configuration` | Public | RFC 8414 Authorization Server Metadata (HTTP 200 JSON) |
| `POST` | `/oauth/register` | Redirect allowlist | RFC 7591 Dynamic Client Registration (HTTP 201) |
| `GET` | `/oauth/authorize` | Registered client | Renders HTML consent page showing client info & full-access scope |
| `POST` | `/oauth/authorize` | 6-digit Setup PIN | Validates PIN + redirect URI, issues 5-minute auth code via `303 See Other` |
| `POST` | `/oauth/token` | PKCE + client auth | Exchanges `authorization_code` or `refresh_token` (`application/x-www-form-urlencoded` or `application/json`, `Basic` or body credentials) |
| `POST` | `/oauth/revoke` | Form `token=...` | Revokes an access or refresh token |
| `POST` | `/mcp`, `/mcp/v1` | OAuth 2.1 Bearer | MCP Streamable HTTP JSON-RPC endpoint |
| `GET` | `/mcp`, `/mcp/v1` | Public | Returns `405 Method Not Allowed` (`Allow: POST, DELETE`) per Google Connected Apps spec |
| `DELETE` | `/mcp`, `/mcp/v1` | OAuth 2.1 Bearer | Removes `Mcp-Session-Id` session state (`200 OK`) |
| `GET` | `/` | **Strict loopback only** | Embedded local status dashboard HTML (`403` over tunnels) |
| `GET` | `/api/local/status` | **Strict loopback only** | JSON snapshot of tunnel state, PIN metadata, active CWDs, skills, tasks, and lightweight event summaries (no payload bytes) |
| `GET` | `/api/local/events/{id}` | **Strict loopback only** | Lazy-loads bounded (64 KB/payload) request/response JSON details for a single buffered event |
| `POST` | `/api/local/downstream/refresh` | **Strict loopback only** | Reconnects enabled, non-stopped downstream MCP servers and refreshes tool caches |
| `POST` | `/api/local/downstream/action` | **Strict loopback only** | Controls a single downstream MCP server (`start`, `stop`, `restart`, `enable`, `disable`); `enable`/`disable` persists in `<data_dir>/downstream_state.json` |
| `POST` | `/api/local/refresh-skills` | **Strict loopback only** | Re-scans global local skill directories |
| `POST` | `/api/local/rotate-pin` | **Strict loopback only** | Immediately rotates the 6-digit Approval PIN in memory and resets the mandatory 30s auto-rotation timer |
| `POST` | `/api/local/oauth/revoke-client` | **Strict loopback only** | Revokes all active tokens and pending auth codes for a single `client_id` without rotating the Approval PIN |
| `POST` | `/api/local/revoke-all` | **Strict loopback only** | Wipes all active OAuth tokens/codes and rotates the Approval PIN |

---

## 3. OAuth 2.1 Compliance Details (`src/oauth.rs`)

### Discovery Metadata
- `/.well-known/oauth-protected-resource` returns:
  ```json
  {
    "resource": "https://<origin>/mcp",
    "authorization_servers": ["https://<origin>"],
    "bearer_methods_supported": ["header"],
    "scopes_supported": ["mcp"]
  }
  ```
- `/.well-known/oauth-authorization-server` advertises:
  - `response_types_supported`: `["code"]`
  - `grant_types_supported`: `["authorization_code", "refresh_token"]`
  - `code_challenge_methods_supported`: `["S256"]`
  - `token_endpoint_auth_methods_supported`: `["none", "client_secret_post", "client_secret_basic"]`
  - `authorization_response_iss_parameter_supported`: `true` (RFC 9207)
  - `registration_endpoint`: `<origin>/oauth/register`

### Redirect URI Allowlist & RFC 9207 Issuer
DCR and `/oauth/authorize` (both GET and POST, including deny redirects) enforce URL-parsed exact or path-prefix validation that rejects wildcards, credentials, query strings, fragments, backslashes, encoded slashes/dots, and `.`/`..` traversal segments:
- **Exact matches**: `https://chatgpt.com/connector_platform_oauth_redirect`, `https://platform.openai.com/apps-manage/oauth`, `https://claude.ai/api/mcp/auth_callback`, `https://claude.com/api/mcp/auth_callback`, `https://grok.com/connectors-oauth-exchange-code/`, `https://grok.com/connectors-oauth-exchange-code`
- **Path-prefix matches** (non-empty suffix required): `https://chatgpt.com/connector/oauth/`, `https://oauth-redirect.googleusercontent.com/r/` and `/a/`, `https://oauth-redirect-sandbox.googleusercontent.com/r/` and `/a/`, `https://oauth-redirect-test.googleusercontent.com/r/` and `/a/`
- **Loopback port-prefix matches** (explicit port required): `http://127.0.0.1:`, `http://localhost:`, `https://127.0.0.1:`, `https://localhost:`
- **Optional user extensions**: `security.extra_oauth_redirect_prefixes` in `config.toml` (accepts valid exact HTTPS URLs, HTTPS non-root prefixes ending in `/`, or explicit loopback port prefixes; ignores invalid entries such as wildcards, bare origins, or non-HTTPS non-loopback URLs).

On `POST /oauth/authorize`, `laca` appends `iss=<origin>` (trimmed to match `issuer` in `/.well-known/oauth-authorization-server` byte-for-byte) to both approval (`code`) and denial (`error=access_denied`) redirect responses per RFC 9207. This allows ChatGPT Web to use its stable callback URL (`https://chatgpt.com/connector_platform_oauth_redirect`) instead of per-connector callback IDs.

DCR falls back to the neutral default `client_name` `"MCP OAuth Client"` when omitted by the caller.

### Token Lifetimes & Non-Rotating Refresh Tokens
- **Authorization code**: 5-minute TTL, single-use, bound to `client_id`, `redirect_uri`, and PKCE `S256` `code_challenge`.
- **Access token**: `laca_at_<32-byte-base64url>`, 30-day TTL, verified in constant time (`subtle::ConstantTimeEq`).
- **Refresh token**: `laca_rt_<32-byte-base64url>`, 365-day TTL. On `grant_type=refresh_token`, `laca` issues a new `access_token` while returning the **exact same `refresh_token`** with an extended 365-day expiry (required by Google Connected Apps persistent account linking).
- **Static fallback client**: `laca-static-client` (auto-initialized in `oauth_state.json` and backfilled with missing default Google, ChatGPT Web, and Claude Web redirect entries on startup without rotating secrets or tokens) supports manual Client ID/Secret entry.

---

## 4. MCP Streamable HTTP & Stdio (`src/mcp/`)

### Supported Protocol Versions
`2025-11-25` (latest), `2025-06-18`, `2025-03-26`. During `initialize`, `laca` echoes the client's requested version if supported, otherwise negotiates `2025-11-25`.

### Supported JSON-RPC Methods (`dispatch_rpc`)
- `initialize` — Returns `protocolVersion`, static `capabilities` (`listChanged: false`), `serverInfo`, and dynamic `instructions` (OS/arch, starting CWD, native shell syntax hint, downstream MCP server names, and compact local skill catalog).
- `notifications/initialized`, `notifications/cancelled` — Handled as notifications (`202 Accepted` on HTTP, no output on stdio).
- `ping` — Returns `{}`.
- `tools/list` — Returns the exact 12 tool definitions with annotations computed from `security.trust_annotations`.
- `tools/call` — Executes the tool and returns `{ "content": [{ "type": "text", "text": "..." }], "isError": bool }`.
- `resources/list` / `resources/read` — Exposes `skill://<name>` (first 50 global skills) and `snip://<snip_id>` (first 30 spillovers, lines 1–400).
- `prompts/list` / `prompts/get` — Exposes first 50 global skills as MCP slash prompts accepting optional `args`.

### Response Encoding & Stdio Parity
- On HTTP `POST /mcp`, responses default to `application/json`; if `Accept` contains `text/event-stream` without `application/json`, the JSON-RPC object is wrapped in a single SSE frame (`event: message\ndata: ...\n\n`).
- `laca stdio` feeds newline-delimited JSON-RPC frames from `stdin` into the exact same `dispatch_rpc` function and writes replies to `stdout` while keeping all logs on `stderr`.
