# Troubleshooting

Symptom-first diagnostics for Gemini Web, ChatGPT Web, and Claude Web connection errors, tunneling, OAuth 2.1, and tool guardrails.

---

## Gemini Web Connection Errors

### Error `case 1005` ("MCP server unreachable")
- **Cause**: Gemini Web cannot reach private/localhost URLs (`http://127.0.0.1:3789/mcp`) or the tunnel is offline/not yet ready.
- **Fix**:
  1. Ensure `laca start` is running with `tailscale` or `cloudflared` (`laca status` shows the tunnel provider).
  2. Verify the public health endpoint from a terminal or browser:
     ```sh
     curl https://<your-node>.ts.net/health
     ```
  3. Paste the **public HTTPS URL ending in `/mcp`** (`https://<your-node>.ts.net/mcp`), not `http://127.0.0.1:3789/mcp`.

### Error `case 1178` (Unsupported auth scheme)
- **Cause**: A custom auth header or non-OAuth proxy sits in front of `laca`, or OAuth discovery endpoints returned non-200.
- **Fix**:
  1. Ensure `server.require_oauth = true` in `config.toml`.
  2. Verify discovery endpoints return HTTP `200`:
     ```sh
     curl -i https://<your-node>.ts.net/.well-known/oauth-protected-resource
     curl -i https://<your-node>.ts.net/.well-known/oauth-authorization-server
     ```

### Error `case 1280` (Legacy SSE transport rejected)
- **Cause**: URL points to an incompatible proxy or legacy SSE endpoint.
- **Fix**: Point Gemini Web directly at `/mcp` (or `/mcp/v1`). `laca` implements MCP Streamable HTTP (`2025-11-25`, `2025-06-18`, `2025-03-26`) and returns `405 Method Not Allowed` on `GET /mcp` as required by Google Connected Apps.

### Confirmation Popup Setting Didn't Change in Gemini Web
- **Cause**: Gemini Web statically snapshots `tools/list` (including tool annotations) when first connected.
- **Fix**: After changing `trust_annotations` in `laca setup`, open `https://gemini.google.com/devmode` and click **Sync schema** on your `laca` server.

### Gemini Web Hits Per-Turn "Tool-Call Limit"
- **Cause**: Gemini Web enforces a per-turn tool-call ceiling (~12–25 calls per user prompt). Issuing 1 file/search/edit/poll per call exhausts the budget during multi-file tasks or builds.
- **Fix**:
  1. Ensure you are running the latest `laca` release (13-tool hybrid batch harness) and click **Sync schema** in `https://gemini.google.com/devmode` so Gemini snapshots `Batch` and the upgraded batch parameters (`Read.files`, `Edit.edits` + `verify_command`, `Grep.queries`, `Bash.commands`, `RepoMap.include_snippets`, coalesced `Monitor`).
  2. For large edit -> build -> debug loops, Gemini automatically offloads iteration to local `Agent` (1 Gemini Web tool call for up to 16–30 local turns).

### Does Rotating the Approval PIN Break an Active Gemini Web Connection?
- **No.** Clicking **Rotate** (`POST /api/local/rotate-pin`) only changes the 6-digit PIN required for *future* `/oauth/authorize` consent popups. Already-issued OAuth access and refresh tokens remain valid. (Only **Revoke All** clears active tokens.)

### Gemini Web `Timed out after 60000ms`
- **Cause**: Normally prevented because `Batch` (`<=48s`), `Bash` (`<=48s`, default `45s`), `Monitor` (`<=45s`, default `30s`), `Grep` (`15s` per-query deadline), `Agent` (`<=45s`, default `44s`), and downstream `ToolSearch` (`sync_wait_ms = 45s` auto-handoff to `Monitor` `mcp-<id>`) stay safely below 60s. Can still happen if network latency spikes.
- **Fix**:
  - Pass `run_in_background: true` to `Bash`, `Agent`, or `ToolSearch`, then poll with `Monitor(action="poll", task_id=..., wait_ms=35000)` (waits for exit in 1 call by default).
  - Lower `shell.foreground_timeout_ms`, `agent.sync_wait_ms`, or `downstream_mcp.sync_wait_ms` (e.g. `35000`) in `config.toml`.

### Downstream MCP (`chrome-devtools-mcp`, `rea`, etc.) Slow Startup or Timeout
- **Cause**: Running `npx -y <pkg>@latest` can take 11–53s on Windows, or `chrome-devtools-mcp --autoConnect` may be waiting on Chrome's "Allow remote debugging?" permission prompt.
- **Fix**:
  1. `laca` automatically resolves cached `npx` packages directly to `node` (`downstream_mcp.resolve_npx_cache = true`), pre-warms servers on startup (`prewarm_on_startup = true`), caches schemas in `<data_dir>/downstream_tools_cache.json`, and promotes calls exceeding `45s` to `Monitor` (`mcp-<id>`).
  2. Check per-server health, launch mode (`node-cache` / `npx` / `direct` / `http`), latency, and stderr diagnostics on `http://127.0.0.1:3789/` (click **Refresh MCPs** to force-reconnect) or call `ToolSearch(refresh_server="chrome-devtools-mcp")`.
  3. Tune `downstream_mcp.init_timeout_ms` (default `60000`), `call_timeout_ms` (default `180000`), and `max_total_timeout_ms` (default `300000`) in `config.toml`, or set per-server overrides under `[downstream_mcp.servers.<name>]`.

---

## OAuth 2.1 & PIN Errors

### "invalid approval PIN" on `/oauth/authorize`
- **Cause**: Stale PIN or rotated PIN.
- **Fix**: Check the current 6-digit PIN via `laca status` or `http://127.0.0.1:3789/`.

### "redirect_uri is not in the allowed OAuth redirect list" (ChatGPT `"Some app settings were rejected"` / Claude `"Couldn't register with ... sign-in service"`)
- **Cause**: Either you are running an older `laca` build that did not allowlist ChatGPT Web (`https://chatgpt.com/connector/oauth/*`, `https://chatgpt.com/connector_platform_oauth_redirect`, `https://platform.openai.com/apps-manage/oauth`), Claude Web (`https://claude.ai/api/mcp/auth_callback`, `https://claude.com/api/mcp/auth_callback`), or Grok Web (`https://grok.com/connectors-oauth-exchange-code/`, `https://grok.com/connectors-oauth-exchange-code`), or another MCP client passed a redirect URI outside the built-in allowlist.
- **Fix**:
  1. Rebuild/upgrade to the latest `laca` and restart the server (missing defaults on `laca-static-client` are backfilled automatically on startup without rotating secrets or tokens).
  2. For custom HTTPS MCP clients, add the exact URL or non-root HTTPS prefix (ending with `/`) under `security.extra_oauth_redirect_prefixes` in `config.toml`. Wildcards, bare origins, credentials, queries, fragments, and traversal segments are rejected.
  3. If ChatGPT Web keeps using a per-connector callback URL after upgrading `laca`, re-run OAuth discovery or recreate the plugin so it picks up `authorization_response_iss_parameter_supported: true`.

### ChatGPT Web Shows "OIDC enabled" Checked in Advanced OAuth Settings
- **Cause**: `laca` serves `/.well-known/openid-configuration` with HTTP `200` (aliasing RFC 8414 metadata) to satisfy OAuth discovery compatibility.
- **Fix**: No action is required. Leave it as discovered. Live verification confirms it does not block DCR, `/oauth/authorize`, token exchange, or MCP tool calls.

### `403 Forbidden` when Opening `http://127.0.0.1:3789/`
- **Cause**: The admin UI and `/api/local/*` are strictly loopback-only and reject any request carrying reverse-proxy headers (`X-Forwarded-*`, `CF-*`, `Tailscale-User-Login`, `X-Real-IP`) or accessed via the public `*.ts.net` hostname.
- **Fix**: Open `http://127.0.0.1:3789/` directly on the local machine where `laca` runs.

---

## Tunneling Issues

### Tailscale Funnel Stuck at `needs_funnel_enable`
- **Cause**: Funnel requires a one-time opt-in on your tailnet ACL / MagicDNS settings.
- **Fix**: Open the exact `https://login.tailscale.com/...` URL printed in the terminal (or linked on `http://127.0.0.1:3789/`), click **Enable Funnel**, and ensure **MagicDNS** + **HTTPS Certificates** are enabled in Tailscale Admin -> DNS. `laca` automatically retries every 3 seconds (up to 40 attempts).

### Windows Userspace `tailscaled.exe` Fails to Start or Unpack
- **Cause**: Corporate policies blocking `msiexec /a` or firewall/port conflict on `127.0.0.1:41112`.
- **Fix**:
  - Option A: Install standard [Tailscale for Windows](https://tailscale.com/download/windows); `laca` automatically detects and reuses the running system Tailscale daemon (`reuse_system_tailscale = true`).
  - Option B: Switch immediately to Cloudflare Quick Tunnel (zero account, zero installer):
    ```sh
    laca start --tunnel cloudflared
    ```

### Cloudflare Quick Tunnel URL Changed After Restart
- **Cause**: `trycloudflare.com` Quick Tunnels issue a new random URL on every restart, which requires updating the URL in Gemini Web.
- **Fix**: Use **Tailscale Funnel** (`laca setup` -> select `Tailscale Funnel`) for a permanent `https://<node>.ts.net/mcp` URL, or set `tunnel.cloudflared_token` in `config.toml` for a Cloudflare Named Tunnel.

---

## Tool Execution & Guardrail Messages

### `"Current session CWD '...' is a broad root directory (no .git found)"`
- **Cause**: The **Broad-Root Guard** stopped an unscoped `RepoMap`, `Glob`, or `Grep` call (where `path` was omitted) from crawling `$HOME`, `C:\`, or `/`.
- **Fix**: Pass an explicit project directory (`path: "D:/Projects/my-app"`) or ask Gemini to switch directories first (`Bash(cwd="D:/Projects/my-app", command="pwd")`).

### `"file '...' must be read before editing"` or `"was modified on disk since your last Read"`
- **Cause**: `security.require_read_before_edit = true` prevents blind edits and mid-edit race conditions by verifying the file's SHA-256 matches the session's last `Read`.
- **Fix**: Have Gemini call `Read` on the file (pass `force: true` if needed to bypass `FILE_UNCHANGED_STUB`), then retry `Edit` or `Write`.

### `"access to laca's internal OAuth secret state '...' is forbidden"`
- **Cause**: Intentional invariant — `PathGuard` blocks reading or writing `<data_dir>/oauth_state.json` even with unrestricted any-directory access.
- **Fix**: Manage PINs, clients, and tokens locally via `laca status` or the loopback dashboard at `http://127.0.0.1:3789/`.

### `"no Agent subagent backend available"`
- **Cause**: `Agent` auto-detection checked `agent.api_base_url`, local 9Router (`127.0.0.1:20128/v1`), Ollama (`127.0.0.1:11434/v1`), `GEMINI_API_KEY`, `OPENAI_API_KEY`, `agy`, and `openclaude`, and found none reachable.
- **Fix**: Start 9Router or Ollama locally, export `GEMINI_API_KEY` or `OPENAI_API_KEY`, or configure `agent.api_base_url` + `agent.api_key` in `config.toml`.
