# Security Model

Threat model and defense-in-depth controls for exposing local filesystem and shell capabilities to Gemini Web over a public HTTPS tunnel.

---

## 1. Threat Model

Because Gemini Web connects from Google's cloud infrastructure (`User-Agent: Google`), `laca`'s HTTP server must be reachable via a public HTTPS URL (`https://<node>.ts.net/mcp` or `*.trycloudflare.com/mcp`). That creates four primary threats:

1. **Unauthenticated internet callers** discovering the tunnel hostname and invoking `Bash`, `Write`, or `Read`.
2. **Tunnel-to-admin privilege escalation** — remote callers attempting to read the 6-digit Setup PIN or rotate/revoke settings via the local web UI.
3. **OAuth token hijacking / phishing** — unauthorized OAuth clients registering arbitrary redirect URIs or bypassing consent.
4. **Prompt-injection / agent blast radius** — a malicious repo or model hallucination attempting to exfiltrate `laca`'s own OAuth secrets, run catastrophic disk-wiping shell commands, blindly overwrite modified files, or hang the machine scanning `C:\` / `$HOME`.

---

## 2. Layered Controls

### Layer 1: OAuth 2.1 + PKCE (`S256`) + Owner PIN Approval
- Every `POST /mcp` and `DELETE /mcp` call requires a valid `Authorization: Bearer <token>` verified with constant-time comparison (`subtle::ConstantTimeEq`).
- New clients registering via RFC 7591 (`POST /oauth/register`) or authorizing via `/oauth/authorize` (GET and POST, including deny redirects) are restricted by URL-parsed exact or path-prefix rules to Google Account Linking (`https://oauth-redirect{,-sandbox,-test}.googleusercontent.com/{r,a}/*`), ChatGPT Web (`https://chatgpt.com/connector/oauth/*`, exact `https://chatgpt.com/connector_platform_oauth_redirect`, exact `https://platform.openai.com/apps-manage/oauth`), Claude Web (exact `https://claude.ai/api/mcp/auth_callback`, exact `https://claude.com/api/mcp/auth_callback`), Grok Web (exact `https://grok.com/connectors-oauth-exchange-code/` and `https://grok.com/connectors-oauth-exchange-code`), explicit-port loopback URLs, and optional validated entries in `security.extra_oauth_redirect_prefixes`. Wildcards, bare origins, credentials, queries, fragments, and traversal segments are rejected.
- Authorization redirects include RFC 9207 `iss` matching the discovery `issuer` on both approval and denial to prevent authorization server mix-up attacks.
- Minting an authorization code requires the Local Owner's **6-digit Approval PIN** (derived in memory via HMAC-SHA256, auto-rotated strictly every 30 seconds with no disable switch and zero disk writes per tick) and verifies PKCE `SHA-256(code_verifier) == code_challenge` at `/oauth/token`.
- Individual client tokens can be revoked via `POST /api/local/oauth/revoke-client` (or the per-client **Revoke** button in the **OAuth & MCPs** tab) without rotating the Approval PIN. All tokens can be wiped instantly via `POST /api/local/revoke-all` (or the **Revoke All Tokens** button), which also forces immediate Approval PIN rotation.

### Layer 2: Strict Loopback-Only Control Plane (`is_strict_local_request`)
Both Tailscale Funnel and Cloudflared run locally and forward external requests over `127.0.0.1`, which means checking `peer.ip().is_loopback()` alone is **not** enough. `is_strict_local_request` (`src/security.rs`) enforces all three conditions before serving `/` or `/api/local/*`:
1. Direct TCP peer socket IP is loopback (`127.0.0.1` or `::1`).
2. **None** of the proxy/tunnel forwarding headers are present: `x-forwarded-for`, `x-forwarded-host`, `x-forwarded-proto`, `forwarded`, `cf-connecting-ip`, `cf-ray`, `tailscale-user-login`, `x-real-ip`.
3. `Host` header (when present) resolves strictly to `localhost`, `127.0.0.1`, `[::1]`, or `::1`.

Any request failing these checks receives `403 Forbidden`.

### Layer 3: `PathGuard`, Optional Granted Scopes & Invariant Protections
By default (`security.allowed_paths = []`), all local directories and drives are accessible once authenticated. When you add one or more granted directories or drives via `config.toml` or the loopback dashboard **Access Scopes** tab, `PathGuard` restricts every file, search, `RepoMap`, `Agent`, and `Bash` working directory call to those canonicalized scopes (blocking `..` traversal, symlink escapes, and `cd` persistence outside granted scopes; note that `Bash` still runs as the local OS user and is not an OS container sandbox). `PathGuard` (`src/security.rs`) always enforces hard invariants on every path resolution:
- **Self-secret isolation**: Unconditionally blocks reading or writing `<data_dir>/oauth_state.json` and any `oauth_state.json*` temp sibling inside `<data_dir>`.
- **Special OS device blocking**: Blocks `/dev/zero`, `/dev/random`, `/dev/urandom`, `/dev/full`, `/dev/stdin`, `/dev/tty`, `/dev/console`, `/dev/fd/*`, `/proc/*` (checked both pre-join and post-join for Windows compatibility), and raw Windows device namespaces (`\\.\*`, `\\?\GLOBALROOT*`).
- **Canonicalization**: Canonicalizes existing paths (or the deepest existing ancestor for new files) via `dunce::canonicalize` before checking protected targets.

### Layer 4: Broad-Root, Shell, Staleness & Confirmation Guardrails
- **Broad-Root Guard**: Unscoped `RepoMap`, `Glob`, and `Grep` calls (omitted `path`) fail fast with guidance if the active CWD is a filesystem root (`/`, `C:\`, `D:\`), `$HOME`, or OS directory lacking a `.git` marker.
- **Destructive Shell Blocklist** (`security.block_destructive_shell = true`): Rejects catastrophic command patterns (`rm -rf /`, `rm -rf /*`, `rm -fr /`, `rm -rf ~`, `format-volume`, `clear-disk`, `diskpart`, `mkfs.`, `dd if=/dev/zero of=/dev/`, fork bomb, `remove-item -recurse -force c:\`, `rd /s /q c:\`, `del /f /s /q c:\`).
- **Read-Before-Edit & Undo Stack** (`security.require_read_before_edit = true`): Rejects `Edit` or overwriting `Write` unless the file was read in the current session and its on-disk SHA-256 still matches. Pushes a pre-mutation `UndoSnapshot` (last 50 edits) restorable via `builtin__file_undo`.
- **Secret Write Warning**: `Write` warns if written content contains PEM private key headers or AWS `AKIA...` access key IDs.
- **Gemini Web Confirmation Cards**: By default (`security.trust_annotations = false`), mutating and shell tools advertise `destructiveHint: true` / `openWorldHint: true` so Gemini Web requires explicit human approval in the UI before executing them.
- **Ephemeral `McpScript` Loopback Bridge & Bounded Nesting**: Each `McpScript` execution binds a temporary `127.0.0.1:0` loopback bridge protected by a per-run cryptographically random 256-bit Bearer token verified with `subtle::ConstantTimeEq` (never written to disk and unreachable via Tailscale/Cloudflared), shuts down immediately on script exit/stop, routes every bridged call through `PathGuard` and `script.call` dashboard event logging, and enforces `[script] max_nesting_depth` (default `2`) across nested `McpScript` and `Agent` calls.

---

## 3. Residual Risk & Operator Guidance

- Enabling `security.trust_annotations = true` reduces confirmation friction on personal machines, meaning Gemini Web can invoke `Bash`, `Write`, and `Edit` across any directory without per-call confirmation prompts. Keep `trust_annotations = false` when working with untrusted repositories or third-party prompts.
- Because `Bash` executes OS shell commands with your user account's permissions, the shell pattern blocklist is a safety net against accidents, not a kernel sandbox. Use OS-level isolation (VM/container) if you require hard sandboxing against adversarial prompts.
- Keep `server.require_oauth = true` whenever any tunnel is enabled, and never set `LACA_ALLOW_LOOPBACK_NOAUTH=1` unless debugging locally without a tunnel.
