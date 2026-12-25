# Reverse-Engineering Findings (Public-Safe Synthesis)

Empirical findings gathered during the design phase from live inspection of **Gemini Web** (`gemini.google.com`) and local installations of **OpenClaude** (`v0.38.0`), **Antigravity CLI** (`agy`), and **9Router** (`v0.5.128`). Personal machine paths, account identifiers, and secrets have been redacted for public repository hygiene.

---

## 1. Gemini Web (`gemini.google.com`) Custom MCP Specification

**Sources**: Live browser inspection of `gemini.google.com/devmode`, `gemini.google.com/customize/skills`, frontend JS bundles (`boq-gemini-web-uiserver`), and Google's Connected Apps MCP documentation (`developers.google.com/connected-apps/mcp/*`).

| Observed Requirement / Behavior | Implication in `laca` |
| :--- | :--- |
| **Cloud-to-server public HTTPS only**: Google's backend calls the MCP URL with `User-Agent: Google`; localhost/private URLs fail with `case 1005`. | Built-in automated Tailscale Funnel (and Cloudflared fallback) is first-class. |
| **Streamable HTTP only**: Accepts MCP `2025-03-26` through `2025-11-25` on a single `POST` endpoint; rejects legacy HTTP+SSE (`2024-11-05`) with `case 1280`. Explicitly accepts `405 Method Not Allowed` on `GET /mcp`. | Implemented Streamable HTTP (`2025-11-25`..`2025-03-26`) on `/mcp` and `/mcp/v1` with `GET -> 405`. |
| **OAuth 2.1 + PKCE (`S256`) mandatory for protected servers**: Non-OAuth auth schemes fail with `case 1178`. Supports RFC 7591 DCR via `registration_endpoint` (blank Client ID/Secret) or static Client ID/Secret under "Additional settings". | Embedded full OAuth 2.1 + PKCE + DCR server + static fallback client (`laca-static-client`). |
| **Strict OAuth metadata & persistent linking**: Gemini stops on the first `/.well-known/*` response even if 404/500. Persistent account linking requires **non-rotating refresh tokens**. Redirect allowlist is `https://oauth-redirect{,-sandbox,-test}.googleusercontent.com/{r,a}/*`. | All `/.well-known/*` aliases return HTTP `200`; `grant_type=refresh_token` returns the exact same refresh token string. |
| **Static schema & instructions snapshot**: Gemini snapshots `tools/list` and `initialize.instructions` at registration (refreshed only via manual `Sync schema` in Developer Mode). `instructions` are injected directly into Gemini's system prompt. | Fixed, flat 12-tool schema (`listChanged: false`) with high-leverage `instructions`; extra tools routed through `ToolSearch`. |
| **Annotation-driven confirmation cards**: `readOnlyHint: true` auto-runs; `destructiveHint: true`, `openWorldHint: true`, or omitted annotations trigger confirmation UI cards. | Explicit annotations on all 12 tools plus opt-in `security.trust_annotations` toggle. |
| **~60s client tool timeout**: Long-running calls hit `Timed out after 60000ms`; oversized dumps degrade response quality. | Bounded sync windows (`Bash <= 45s`, `Monitor <= 40s`, `Agent <= 44s`) + RTK compaction + `snip_id` disk spillover. |

---

## 2. `@twigpine/openclaude` v0.38.0 (The 12-Tool Harness Blueprint)

**Sources**: Static inspection of installed package (`<npm-global>/@twigpine/openclaude/dist/{sdk,cli}.mjs`, `sdk.d.ts`, `coreTypes.generated.ts`).

The 12 requested tools (`Agent`, `Bash`, `Edit`, `Glob`, `Grep`, `Monitor`, `Read`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Write`) are OpenClaude's exact default eagerly-loaded built-in toolset.

| Tool | Observed in OpenClaude v0.38.0 | Adaptation in `laca` |
| :--- | :--- | :--- |
| **`Read`** | Line-numbered slices, mtime/hash `FILE_UNCHANGED_STUB`, blocked `/dev/*` paths. | Reimplemented in Rust with 45 KiB cap + per-session `ReadRecord`. |
| **`Write` / `Edit`** | Prior `Read` + mtime verification, exact + curly-quote fallback, preserves `LF`/`CRLF`. | Reimplemented in Rust with SHA-256 staleness check, atomic rename, undo stack, and unified diff. |
| **`Glob` / `Grep`** | Spawns external `rg`, mtime-sorted, `files_with_matches` default, 500-char line cap, 20k char cap. | Embedded native Rust `ignore` + `globset` + `grep-regex` + `grep-searcher` (zero external `rg` binary). |
| **`Bash`** | Persistent session `cwd` (`setCwd` when `cd` changes directory), blocks `sleep >= 2`, 60/40 head-tail disk spill, auto-backgrounds on timeout. | Auto-native OS shell (`pwsh`/PS 5.1 on Windows, `bash`/`zsh` on POSIX) + explicit `shell` override + foreground CWD capture + `<45s` auto-background. |
| **`RepoMap`** | JS `web-tree-sitter` (7 languages) + IDF PageRank (`alpha=0.85`, 100x focus, 10x neighbor) + disk cache. | Native Rust `tree-sitter` (8 languages incl. C/C++) + sparse PageRank + Okapi BM25 + optional dense RRF. |
| **`Skill`** | Discovers `SKILL.md` across `.openclaude/skills`, `~/.openclaude/skills`, `~/.agents/skills`, `~/.claude/skills`; expands `$ARGUMENTS` and `${CLAUDE_SKILL_DIR}`. | Two-tier global + dynamic per-CWD project overlay (`~/.agents/skills`, `~/.gemini/config/skills`, `~/.claude/skills`, `~/.openclaude/skills`, `.agents/skills`). |
| **`Monitor`** | Registers background task (30m timeout); v0.38.0 runtime lacked live line streaming despite prompt text. | Implemented true incremental cursor-based long-polling (`<=40s`) over `BackgroundTaskManager`. |
| **`ToolSearch`** | Searches deferred tools (`select:`, keywords) to dynamically inject tool references into LLM calls. | Reimagined as a lazy **Downstream Local MCP Aggregator** + local skill/deferred-utility finder with direct `invoke_tool` dispatch. |
| **`snip`** | Strips earlier messages from the local LLM harness conversation buffer. | MCP servers cannot mutate Gemini Web's chat history; reimagined as a spillover slicer/searcher/summarizer (`snip_id`) + working-memory note store while acknowledging `message_ids`. |
| **`Agent`** | Spawns sync/async subagents (`Explore`, `Plan`, `general-purpose`, `code-reviewer`) with optional `worktree` isolation. | Gemini Web lacks MCP `sampling`; implemented a native Rust OpenAI-compatible tool-calling loop (auto-detecting 9Router, Ollama, API keys, or local `agy`/`openclaude` CLI) + git worktree isolation. |

---

## 3. Antigravity CLI (`agy`) Architecture Patterns

**Sources**: Static binary metadata inspection (`agy` Go binary, `google3/third_party/jetski/cmd/cli/cli`) and CLI flag/customization docs (`agy --help`, `~/.gemini/config/`).

- **Hierarchical discovery & precedence**: Walks up from active directory to `.git` root (`.agents/`, `.agent/`, `GEMINI.md`, `AGENTS.md`), then user global `~/.gemini/config/` (skills, rules, `mcp_config.json`), deduplicating by canonical path. Adopted for `laca`'s dynamic per-CWD skill registry and downstream MCP auto-import.
- **Context budgeting & spillover**: Progressive disclosure for skills (catalog summary first, full body on demand) and spillover notices (`truncated X of Y bytes`) for large outputs.
- **Remote control comparison**: `agy` uses a proprietary Go `reversetunnel` + WebChannel mesh tied to Google's relay; `laca` uses user-owned Tailscale Funnel / Cloudflared so any standard MCP client can connect directly.

---

## 4. `9router` (`v0.5.128`) Tunneling & Local Inference Blueprint

**Sources**: Read-only code inspection of installed `<npm-global>/9router` (no user credentials or databases accessed).

- **Automated Tailscale Funnel**: Auto-installs Tailscale when missing, supports rootless `--tun=userspace-networking`, scrapes `AuthURL` from `tailscale status --json`, detects `"Funnel is not enabled"` to surface the exact admin link, verifies `https://<dns>/health`, and runs a sleep/wake watchdog.
- **Cloudflared HTTP/2 Fallback**: Auto-downloads platform binary with executable magic-byte verification and enforces `TUNNEL_TRANSPORT_PROTOCOL=http2`.
- **Loopback vs. Tunnel Isolation**: Verifies TCP peer socket + rejects reverse-proxy forwarding headers before serving local admin routes.
- **Local Multi-Provider Inference Hub**: Exposes OpenAI-compatible `/v1/chat/completions` and `/v1/models` on `http://127.0.0.1:20128/v1`, which `laca`'s `Agent` tool auto-probes as its zero-config local subagent backend.

---

## 5. Verification Status & Open Unknowns

- **Verified by automated tests** (`cargo test`: 10/10 passing): OAuth 2.1 + PKCE `S256` + RFC 7591 DCR + non-rotating refresh, `401` RFC 9728 discovery, `GET /mcp -> 405`, loopback `403` on `X-Forwarded-For`, MCP `2025-11-25` handshake, exact 12 tool definitions, any-directory cross-folder access, `oauth_state.json` & `/dev/zero` protection, broad-root detection, `Bash` `Set-Location` CWD persistence, dynamic per-CWD skill discovery, and native Rust `Agent` loop against a mock OpenAI HTTP server.
- **Known platform edge cases to watch in live field runs**:
  - Windows unprivileged userspace `tailscaled.exe --socket=127.0.0.1:41112` behavior may vary across future Tailscale releases (mitigated by reusing system Tailscale when installed and offering one-command `--tunnel cloudflared` fallback).
---

## 6. Live Field Reverse-Engineering: Gemini Web Tool-Call Limits & Client Architecture (2026-12-23)

**Sources**: Live Chrome DevTools inspection of `gemini.google.com` (`boq-gemini-web-uiserver` bundles `m=h4lope`, `m=xqG9Nd`, `m=SKNlK`), live LACA loopback dashboard event logs, OpenClaude `v0.38.0` (`dist/cli.mjs`), and Antigravity CLI `v1.6.3` (`agy.EXE` + `agy-fast` plugin).

| Observed Live Behavior | Root Mechanism | Implemented Fix (`ADR-0010`) |
| :--- | :--- | :--- |
| **Per-turn tool-call ceiling (~12–25 calls)** | Single-op tools forced 20+ calls per coding turn (e.g., 6 `Read` + 5 `Grep` + 6 `Bash` + 4–8 `Monitor`). | Hybrid **13-tool batch harness**: native multi-item params on core tools + declarative `Batch` pipeline (`mode="auto"`, up to 25 steps, `<=48s`). |
| **Mid-turn `Mcp-Session-Id` rotation** | Google's stateless cloud backend issued 3 distinct `mcp.initialize` sessions across & within turns, breaking session-keyed `read_files` (`Edit` failed with *"must be read before editing"*). | Key HTTP `SessionState` by authenticated OAuth `client_id` (`client:<id>`) and persist `cwd` + `read_files` to `<data_dir>/sessions_state.json`. |
| **Confirmation card formula (`m=h4lope`)** | Exact production check: `isReadOnly = readOnlyHint===true && destructiveHint!==true; needsConfirm = typeof destructiveHint==='boolean' ? destructiveHint : !isReadOnly`; cached until **Sync schema** or `STATE_ALWAYS_ALLOW`. | Verified `trust_annotations` mapping; documented that rotating the Approval PIN (`POST /api/local/rotate-pin`) does **not** revoke existing tokens. |
| **`Monitor` 0ms poll storms** | `poll_delta` broke on the first buffered line & capped at 150 lines, burning 4–8 tool calls per build. | `Monitor(poll)` defaults to coalesced `wait_for_exit=true` (`30s` default, `45s` max) and drains full completed output via RTK compaction in 1 call. |
| **52s single-threaded `Grep` stall** | Walking & statting every file upfront while scanning `dist/`, `.netlify/`, `.output/`, and lockfiles nearly hit Gemini Web's 60s timeout. | Parallel `WalkBuilder::build_parallel()`, default artifact/lockfile exclusions, early stop, and `15s` per-query safety deadline. |
| **OpenClaude `REPL` & Antigravity `run_workflow` / `agy-fast`** | Both frontier CLIs collapse `N` tool turns into 1 call via orchestration scripts or structured batch primitives + parallel read-only lanes (`isConcurrencySafe()`). | Adopted `Batch` pipeline + `Edit(edits[], verify_command)` + parallel read-only lanes in `Batch` & `Agent` + fixed non-interactive `agy`/`openclaude` CLI flags. |

---

## 7. Downstream MCP Timeout & Cold-Start Reverse-Engineering (`chrome-devtools-mcp`, 2026-12-25)

**Sources**: Live LACA event telemetry, local benchmarks of `chrome-devtools-mcp` `v1.17.0`, OpenClaude `v0.38.0` (`dist/cli.mjs`), Antigravity CLI `v1.6.3` (`agy.EXE` `McpManager`), and Gemini Web (`boq-gemini-web-uiserver` `m=h4lope`).

| Observed Live Behavior | Root Mechanism | Implemented Fix (`ADR-0011`) |
| :--- | :--- | :--- |
| **`ToolSearch` failed at `20,010 ms` (`downstream stdio MCP timed out`)** | Hardcoded `20s` stdio timeout shared by `initialize`, `tools/list`, and `tools/call`; serial 4-server probing; `stderr(Stdio::null())`; no dead-handle eviction. | Layered deadlines (`init=60s`, `list=30s`, `call=180s`, `max_total=300s`), multiplexed stdio reader + 40-line stderr ring buffer, `notifications/progress` timeout resetting, and auto-reconnect. |
| **`npx -y chrome-devtools-mcp@latest` took `52,986 ms` cold / `11,524 ms` warm** | `npx @latest` queries npm registry & resolves packages on every spawn; direct cached `node` launch measured `1,189 ms` (**10–44x faster**). | Automatic cached-`npx` fast-path (`resolve_npx_cache = true`) resolving newest cached `node` entrypoint directly without altering `~/.gemini/config/mcp_config.json`. |
| **Simple 3x timeout (`20s -> 60s`) still breaks on Gemini Web** | Gemini Web `m=h4lope` enforces a hard `60,000 ms` (`6E4`) `CLIENT_TIMEOUT` per `tools/call`. | Foreground HTTP sync cap (`sync_wait_ms = 45s`) auto-promotes slow downstream calls to `Monitor` (`mcp-<id>`) while local `stdio` sessions wait up to `call_timeout_ms`. |
| **Restart wiped all discovered downstream tools** | OpenClaude uses non-blocking 5s startup grace windows + `300s` tool timeouts; Antigravity persists lazy schemas under `<appDataDir>/mcp/` and pre-warms in parallel. | Persistent `<data_dir>/downstream_tools_cache.json` + non-blocking parallel startup pre-warm + Loopback Dashboard server health panel & `POST /api/local/downstream/refresh`. |
