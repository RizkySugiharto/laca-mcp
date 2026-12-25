# ADR-0002: Streamable HTTP (`/mcp`) and Embedded OAuth 2.1 + PKCE + DCR

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: Live reverse engineering of Gemini Web (`gemini.google.com/devmode` and Google Connected Apps docs) established four strict constraints: (1) legacy SSE (`2024-11-05`) is rejected (`case 1280`), (2) non-OAuth protected servers are rejected (`case 1178`), (3) Gemini stops on the first `/.well-known/*` response even on 404/500, and (4) persistent account linking requires **non-rotating refresh tokens**. Meanwhile, local CLI/IDE clients still expect `stdio`.

## Decision

1. Implement a transport-agnostic JSON-RPC dispatcher (`src/mcp/mod.rs::dispatch_rpc`) shared by **MCP Streamable HTTP** (`2025-11-25`, `2025-06-18`, `2025-03-26` on `/mcp` and `/mcp/v1`, with `GET /mcp -> 405 Method Not Allowed`) and **`laca stdio`**.
2. Embed a complete **OAuth 2.1 + PKCE (`S256`) + RFC 7591 Dynamic Client Registration** server (`src/oauth.rs`) directly inside `laca`:
   - HTTP `200` on `/.well-known/oauth-protected-resource` (plus `/mcp` and `/mcp/v1` path variants), `/.well-known/oauth-authorization-server`, and `/.well-known/openid-configuration`.
   - `401 Unauthorized` with RFC 9728 `WWW-Authenticate` discovery header on unauthenticated `/mcp` requests.
   - Strict redirect URI allowlist limited to Google Account Linking (`oauth-redirect{,-sandbox,-test}.googleusercontent.com/{r,a}/*`) and loopback dev URLs.
   - Owner authorization gated by a local 6-digit **Approval PIN** plus an auto-provisioned static fallback client (`laca-static-client`).
   - **Non-rotating refresh tokens** (365-day TTL, re-returned unchanged on refresh) alongside 30-day opaque Bearer access tokens.

## Alternatives Considered

1. **Unauthenticated public tunnel**: Unacceptable security risk — anyone discovering the `*.ts.net` URL could execute arbitrary `Bash` commands.
2. **External Identity Provider (Auth0 / Clerk / Google OAuth App)**: Forces end users through complex cloud console setup instead of zero-config one-URL linking.
3. **Rotating refresh tokens**: Breaks Gemini Web persistent linking per Google Connected Apps OAuth 2.1 documentation.

## Consequences

- **Positive**: Users paste a single URL in Gemini Web (leaving Client ID/Secret blank), enter their 6-digit PIN once, and stay persistently linked with zero external IdP setup.
- **Negative / Trade-offs**: `laca` must safeguard `oauth_state.json` (enforced via `PathGuard` and Unix `0600` permissions) and keep its public origin in sync with the active tunnel.
