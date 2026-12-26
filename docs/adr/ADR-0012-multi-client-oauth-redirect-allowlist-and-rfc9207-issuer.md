# ADR-0012: Multi-Client OAuth 2.1 Redirect Allowlist and RFC 9207 Issuer Parameter

- **Status**: Accepted
- **Date**: 2026-12-25
- **Primary Seams**: `src/oauth.rs`, `src/mcp/http.rs`, `src/config.rs`

---

## Context

When wiring `laca` to ChatGPT Web as a custom MCP server, discovery succeeded cleanly (`/.well-known/oauth-protected-resource` and `/.well-known/oauth-authorization-server`), but ChatGPT Web rejected saving the connector because `POST /oauth/register` failed with `400 invalid_client_metadata`. Live `laca` event logs showed DCR rejecting ChatGPT's callback URL (`https://chatgpt.com/connector/oauth/<callback_id>`) because `ALLOWED_REDIRECT_PREFIXES` only permitted Google Account Linking (`googleusercontent.com`) and loopback addresses.

Three related gaps were identified during inspection:

1. The fallback static client (`laca-static-client`) also listed only Google and loopback redirects, so manual Client ID/Secret entry failed the same check.
2. `laca` did not advertise `authorization_response_iss_parameter_supported: true` or return `iss` on `/oauth/authorize` redirects (RFC 9207), forcing ChatGPT Web to fall back to per-connector callback URLs instead of its stable redirect URI (`https://chatgpt.com/connector_platform_oauth_redirect`).
3. `POST /oauth/authorize` with `action != "approve"` redirected directly to `form.redirect_uri` without validating it against the allowlist, creating an open-redirect gap on denial, and the old prefix matcher used raw `starts_with` without URL-parsed path/traversal checks.

---

## Decision

1. **Multi-client redirect allowlist with strict URL-parsed matching (`src/oauth.rs`)**:
   - Keep Google Account Linking and explicit-port loopback prefixes.
   - Add exact matches for `https://chatgpt.com/connector_platform_oauth_redirect`, `https://platform.openai.com/apps-manage/oauth`, `https://claude.ai/api/mcp/auth_callback`, and `https://claude.com/api/mcp/auth_callback`.
   - Add path-prefix match for `https://chatgpt.com/connector/oauth/` (non-empty callback suffix required).
   - Validate all redirect URIs and `laca-static-client` rule matches by parsing with `url::Url` and rejecting credentials, query strings, fragments, backslashes, encoded slashes/dots (`%2e`, `%2f`, `%5c`), `@`, and `.`/`..` traversal segments.
2. **Optional `security.extra_oauth_redirect_prefixes` (`src/config.rs`)**:
   - Allow operators to extend the allowlist in `config.toml` without recompiling.
   - Reject wildcards (`*`), bare origins/root paths, credentials, queries, fragments, traversal tokens, and non-HTTPS non-loopback entries.
3. **Static client backfill without secret rotation (`src/oauth.rs`)**:
   - Backfill missing default Google, ChatGPT Web, and Claude Web redirect entries into `laca-static-client` inside `OAuthStore::load_or_init` while leaving existing `setup_pin`, `client_secret`, and `tokens` untouched.
4. **RFC 9207 issuer identification (`src/oauth.rs`, `src/mcp/http.rs`)**:
   - Advertise `"authorization_response_iss_parameter_supported": true` in `/.well-known/oauth-authorization-server`.
   - Validate `form.redirect_uri` before both approve and deny redirects on `POST /oauth/authorize`, and append `iss` equal to `request_origin(&state, &headers).trim_end_matches('/')` on both approval and denial responses.
5. **Preserve HTTP 200 on `/.well-known/openid-configuration`**:
   - Keep Invariant #6 intact and verify live in ChatGPT Web whether ChatGPT's displayed "OIDC enabled" toggle causes any issue during authorization or token exchange.
6. **Neutral DCR default client name**:
   - Change the omitted `client_name` fallback from `"Gemini Connected App"` to `"MCP OAuth Client"`.

---

## Consequences

- **Positive**: ChatGPT Web connects through both Dynamic Client Registration (using its stable RFC 9207 redirect URI or per-connector callback) and manual static credentials. Existing `oauth_state.json` installations upgrade automatically without re-linking Gemini Web. Open-redirect and path-traversal bypasses are blocked on both approve and deny flows.
- **Trade-off**: Strict URL-parsed matching rejects redirect URIs containing query parameters or fragments; custom clients requiring additional redirects must add them explicitly via `security.extra_oauth_redirect_prefixes`.

---

## Live Verification

Verified end-to-end against live ChatGPT Web on 2026-12-25 after rebuilding and restarting `laca` (`authorization_response_iss_parameter_supported: true` and `laca-static-client` backfill confirmed on the running server). The event log recorded clean `oauth.dcr`, `oauth.authorize`, `oauth.token`, `mcp.initialize` (`protocol=2025-11-25`), `mcp.tools/list` (`returned 13 tools`), and successful `Batch` and `snip` tool calls with zero errors. ChatGPT's displayed "OIDC enabled" toggle (driven by `/.well-known/openid-configuration` returning HTTP `200`) did not block registration, consent, token exchange, or tool execution.

On 2026-12-26, the same allowlist rejection was observed on Claude Web (`https://claude.ai/api/mcp/auth_callback`), and both exact Claude Web callback URIs (`claude.ai` and `claude.com`) were added to `ALLOWED_REDIRECT_EXACT` and `STATIC_CLIENT_DEFAULT_REDIRECTS`.

On 2026-12-26, live testing against Grok Web (`grok.com` -> Settings -> Connect Apps -> Add MCP Server) showed automatic discovery via `OAUTH_STRATEGY_DCR` and rejection of `https://grok.com/connectors-oauth-exchange-code/`. Both exact Grok Web callbacks (`https://grok.com/connectors-oauth-exchange-code/` and `https://grok.com/connectors-oauth-exchange-code`) were added to `ALLOWED_REDIRECT_EXACT` and `STATIC_CLIENT_DEFAULT_REDIRECTS`, and `matches_exact_redirect` was separated from prefix matching so exact entries ending with `/` match `uri == rule` rather than requiring extra path bytes. Verified live end-to-end against Grok Web on `v0.3.0` with zero errors (`oauth.dcr`, `oauth.authorize`, `oauth.token`, `mcp.initialize` `protocol=2025-11-25`, `mcp.tools/list` returning 13 tools, and `mcp.tools/call` `Skill` returning `269` local skills).
