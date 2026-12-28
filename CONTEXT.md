# Domain Context & Ubiquitous Language (`laca`)

Canonical domain model, vocabulary, invariants, and module seams for `laca` (`local-agentic-coding-assistant-mcp`). Contributors, reviewers, and AI agents should use these exact terms consistently across code, tests, docs, and ADRs.

---

## 1. Purpose

`laca` is a single-binary **Rust** Model Context Protocol (MCP) server that turns **Gemini Web** (`gemini.google.com`) — and local MCP stdio clients — into a high-performance local agentic coding assistant. It bridges Google's cloud-hosted Gemini Web runtime to the user's local machine over an automatically provisioned public HTTPS tunnel, secured by an embedded OAuth 2.1 server, exposing a fixed **15-tool hybrid batch & Code Mode harness** across any local directory.

---

## 2. Actors

| Actor | Definition | Trust Boundary |
| :--- | :--- | :--- |
| **Local Owner** | The human running `laca` on their machine. Holds the 6-digit **Approval PIN**, configures `config.toml`, interacts with the **Loopback Control Plane**, and approves OAuth consent & Tailscale login. | Full local OS privileges. |
| **Remote MCP Client** | Cloud-hosted MCP host (such as **Gemini Web**, `User-Agent: Google`, **ChatGPT Web**, **Claude Web**, or **Grok Web**) calling `/mcp` over public HTTPS through the **Tunnel**. | Untrusted until authenticated with an OAuth 2.1 Bearer token; subject to `PathGuard`, shell blocklist, and MCP safety annotations. |
| **Local Stdio Client** | Local IDE or CLI (Antigravity CLI, OpenClaude, Claude Code, Codex) spawning `laca stdio` directly over stdin/stdout. | Local OS user; bypasses HTTP/OAuth, retains `PathGuard` and session tracking. |
| **Downstream MCP Server** | External local or HTTP MCP server imported from `~/.gemini/config/mcp_config.json`, `~/.claude.json`, `~/.openclaude/settings.json`, or `config.toml` and reached via `ToolSearch`. | Isolated child process or HTTP peer managed by `DownstreamMcpHub` (disk schema cache, parallel pre-warm, cached-`npx` direct Node fast-path, multiplexed stdio w/ progress reset & stderr ring buffer, auto-reconnect, `Monitor` handoff). |
| **Subagent Backend** | Local or remote OpenAI-compatible HTTP LLM endpoint (9Router, Ollama, Gemini/OpenAI API) or local CLI (`agy`, `openclaude`) executing `Agent` tasks. | Executes leaf harness tools under a child session (`subagent-<agent_id>`). |

---

## 3. Domain Glossary

### Core Runtime & Session Terms
- **MCP Session (`SessionState`)**: Stateful context keyed by `client:<oauth_client_id>` for authenticated HTTP clients (persisted to `<data_dir>/sessions_state.json` so `cwd` and `read_files` survive both Gemini Web stateless worker `Mcp-Session-Id` rotations and `laca` restarts), or an isolated in-memory `stdio-<uuid>` for local stdio clients. Owns the persistent **Session CWD**, **Read Registry** (`read_files`, capped at 500 recent files per client), and **Undo Stack** (capped at 50 snapshots).
- **Session CWD**: The active working directory of an **MCP Session**. Defaults at startup via `AppConfig::default_session_cwd()` (launch directory, or `$HOME` when started from OS system directories). Persists across `Bash` calls whenever `cwd` is supplied or a foreground shell command changes directory (`cd` / `Set-Location`).
- **Read Registry (`ReadRecord`)**: Session-scoped cache of `(mtime_secs, sha256, start_line, end_line, is_full_file)` per canonical path. Powers both **Unchanged-Read Dedup** (`FILE_UNCHANGED_STUB`) and **Read-Before-Edit Staleness Enforcement**.
- **Undo Snapshot (`UndoSnapshot`)**: Pre-mutation byte snapshot pushed onto the session's undo stack before every `Write` or `Edit`, restorable via `ToolSearch(invoke_tool="builtin__file_undo")`.

### Security & Control Plane Terms
- **PathGuard**: Machine-wide filesystem and shell guardrail (`src/security.rs`). Permits reading and writing any directory on the host when `security.allowed_paths` is empty, or restricts all file/search/RepoMap/Agent tools and `Bash` working directories to configured granted directories/drives (managed live from the loopback dashboard **Access Scopes** tab) while unconditionally blocking: (1) `laca`'s own `oauth_state.json` (and its temp siblings), (2) special OS devices (`/dev/zero`, `/dev/random`, `/proc/*`, raw `\\.\` Windows device prefixes), and (3) catastrophic shell patterns.
- **Broad-Root Guard (`is_broad_unscoped_root`)**: Safety check preventing unscoped `RepoMap`, `Glob`, or `Grep` calls (when `path` is omitted) from crawling `$HOME`, drive roots (`C:\`, `/`), or OS directories that lack a `.git` marker.
- **Loopback Control Plane**: Admin dashboard (`/`) and local management API (`/api/local/*`). Enforces `is_strict_local_request`: direct TCP peer must be loopback (`127.0.0.1`/`::1`), `Host` must be localhost, and all reverse-proxy/tunnel forwarding headers (`X-Forwarded-*`, `CF-*`, `Tailscale-User-Login`, `X-Real-IP`) must be absent.
- **Approval PIN**: 6-digit random numeric code derived in memory via HMAC-SHA256 on a mandatory, non-disableable **30-second auto-rotation** interval (zero disk writes per rotation; manual `Rotate` resets the 30s timer immediately with strict cutoff), hidden in terminal/cmd logs and masked by default behind a reveal toggle on the **Loopback Control Plane**, required on the `/oauth/authorize` consent form to approve new OAuth 2.1 clients.
- **Confirmation Annotations (`trust_annotations`)**: MCP tool safety hints (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`). When `trust_annotations = false` (default), mutating tools advertise `destructiveHint: true` / `openWorldHint: true` so Gemini Web shows confirmation cards; when `true`, hints are relaxed to reduce popups on personal machines.
- **Non-Rotating Refresh Token**: Persistent OAuth 2.1 refresh token re-issued verbatim with an extended expiry on `grant_type=refresh_token`, required by Google Connected Apps persistent account linking.

### Harness, Context & Retrieval Terms
- **15-Tool Hybrid Batch & Code Mode Harness**: The static, flat top-level MCP tool catalog (`Batch`, `McpBatch`, `McpScript`, `Agent`, `Bash`, `Edit`, `Glob`, `Grep`, `Monitor`, `Read`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Write`). Combines native multi-item batching across core tools, the declarative `Batch` pipeline (`mode="auto"`, direct `mcp__*` shorthand, `delay_ms`, `<=48s` cap), declarative looping `McpBatch` (`vars`, `repeat`, `for_each`, `save_as`, `when_*`, `until_*`, `<=100` step templates, default `1,000` expanded iterations, `600s` `Monitor` `mcp-<id>` promotion), and programmatic `McpScript` (Python `>= 3.10` / JavaScript `Node >= 20` scripts with zero-dep `mcp` SDK over an ephemeral authenticated loopback bridge for unlimited calls across all tools & `Agent`, `Monitor` `script-<id>` handoff, and configurable wall/idle watchdogs).
- **Managed Task (`ManagedTask`)**: Background `Shell`, `Monitor`, `Agent`, promoted downstream `Mcp` (`mcp-<id>`), or promoted `Script` (`script-<id>`) execution tracked by `BackgroundTaskManager` with an incremental line buffer (capped at 20,000 lines), per-task **Read Cursor**, cancellation channel, `Notify` wakeups, and coalesced completion polling (`wait_for_exit = true` default in `Monitor`).
- **Spillover (`SpillEntry` / `snip_id`)**: Content-addressed (8-hex SHA-256) full tool output saved under `<data_dir>/spillovers/<snip_id>.txt` when RTK-compressed output exceeds the inline character budget. Returned to the model as a 60/40 head-tail preview with `<persisted-output snip_id="...">`, inspectable via `snip`.
- **RTK Compaction (`rtk_compress`)**: Deterministic output noise reducer that strips ANSI escape sequences, resolves `\r` progress overwrites, collapses consecutive duplicate lines, and bounds line length.
- **Working-Memory Note (`MemoryNote`)**: Server-side key/value note stored under `<data_dir>/spillovers/_notes.json` and manipulated through `snip(action="note"|"notes"|"prune")` so long-horizon tasks preserve verified checkpoints across context compactions.
- **RepoMap**: Token-budgeted Code-RAG outline generated by native Rust `tree-sitter` across 8 languages (with full AST start/end line spans) plus project config/manifest indexing (`package.json`, `*.toml`, `*.yaml`, `*.md`), adaptive query routing (`ExactSymbol` / `Config-Deploy` / `HybridNL`), IDF-weighted personalized PageRank (`alpha=0.85`, 100x focus boost, 10x neighbor boost), BM25 + optional dense RRF (`k=60`), and optional AST-boundary context-enrichment snippets (`include_snippets=true`).
- **Skill Registry (`SkillRegistry`)**: Two-tier `SKILL.md` loader combining startup-cached **Global Skills** (`~/.agents/skills`, `~/.gemini/config/skills`, `~/.claude/skills`, `~/.openclaude/skills`, plus `skills.extra_dirs`) with on-the-fly **Project Skills** discovered by walking up from the active **Session CWD** to `.git` (stopping before `$HOME`), where project skills take precedence.
- **Deferred Built-in**: Utility exposed through `ToolSearch` (`builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`) rather than inflating the 15-tool top-level schema.
- **Tools Explorer (`ToolsCatalog`)**: Unified catalog (`build_tools_catalog`) exposing LACA's own server metadata & generated `initialize.instructions`, all 15 top-level tools, 4 deferred built-ins, and cached/live downstream MCP tool schemas via lazy loopback `GET /api/local/tools` and `laca tools [--server <name>] [--json]`.
- **Update Reminder & Self-Update Job (`UpdateInfo` / `UpdateJobStatus`)**: Periodic GitHub Releases checker (`[update] check_interval_minutes = 10`, minimum `5`, conditional `If-None-Match` ETag) with shared `dismissed_version` across interactive CLI commands and the loopback dashboard, plus async channel-aware self-update (`POST /api/local/update/apply`, `409` concurrency guard, SHA-256 + `--version` smoke check, optional auto-restart).
- **Recommended MCP Catalog (`RecommendedMcp`)**: Plug-and-play trait and registry (`src/recommendations/`) of curated downstream MCP servers (starting with `computer-use` for `@zavora-ai/computer-use-mcp`) offered via interactive `MultiSelect` (`↑`/`↓`, `Space`, `Enter`) in `laca setup` and `laca recommend`. Each plugin declares OS/session-aware `DependencySpec` prerequisites, confirmed OS package-manager installation plans, safe `_npx` pre-caching, `DownstreamServerSpec` config entries, and post-install platform notes.
- **Tunnel Supervisor**: Background lifecycle manager (`src/tunnel/`) provisioning public HTTPS ingress via **Tailscale Funnel** (fast system daemon reuse without redundant re-installs or silent userspace split-brain, package-manager-first CLI install when absent via `winget`/`choco`/`scoop`/`brew`/`install.sh`, optional rootless userspace `tailscaled` fallback per `tailscale_install_mode`, streaming `tailscale up` + `tailscale funnel --bg --yes <port>` browser prompts, and health watchdog) or **Cloudflared** (HTTP/2 Quick Tunnel or named tunnel).

---

## 4. Non-Negotiable System Invariants

1. **Public HTTPS Boundary**: Every `/mcp` request requires a valid OAuth 2.1 Bearer token unless `server.require_oauth = false` (or `LACA_ALLOW_LOOPBACK_NOAUTH=1` on a strict loopback socket).
2. **Loopback Isolation**: Tunneled traffic must never reach `/` or `/api/local/*` (`403 Forbidden` whenever any proxy forwarding header or non-loopback peer is present).
3. **Self-Secret Protection**: `PathGuard` unconditionally denies reading or writing `<data_dir>/oauth_state.json` and its atomic temp files, even under unrestricted any-directory access.
4. **Sub-60s Tool Responsiveness**: Gemini Web enforces a ~60s client tool timeout. `Batch` wall-clock cap is `<= 48s`, `McpBatch` foreground sync wait is `<= 48s` (default `45s`, auto-promoting pipelines & loops to a single `600s` `Monitor` `mcp-<id>` task), `McpScript` foreground sync wait is `<= 48s` (default `45s`, auto-promoting to a `Monitor` `script-<id>` task with default `1800s` wall timeout / `0` unlimited and `300s` idle watchdog), `Bash` foreground wait is clamped to `<= 48s` (default `45s`), `Monitor` coalesced wait to `<= 45s` (default `30s`), `Grep` per-query safety deadline to `15s`, `Agent` sync wait to `<= 45s` (default `44s`), and downstream `ToolSearch` HTTP foreground wait to `<= 48s` (default `45s`), auto-returning a `task_id` / `agent_id` / `mcp-*` / `script-*` handle before timeout while letting downstream MCP tools run up to `180s` (`300s` with `notifications/progress`).
5. **Static 15-Tool Surface**: `tools/list` always returns the exact 15 flat, `additionalProperties: false` tool definitions (`capabilities.tools.listChanged = false`). Additional tools live behind `ToolSearch`.
6. **Non-Rotating Refresh Tokens & HTTP 200 Well-Knowns**: All `/.well-known/*` OAuth endpoints must return HTTP `200`, `GET /mcp` returns `405 Method Not Allowed`, and `grant_type=refresh_token` returns the same `refresh_token` string.
7. **Clean Stdout in Stdio Mode**: All `tracing` logs write exclusively to `stderr` so `laca stdio` never corrupts newline-delimited JSON-RPC frames on `stdout`.
8. **Bounded Nesting Depth**: `McpScript` and `Agent` share `[script] max_nesting_depth` (default `2`) enforced across depth-aware tool dispatch (`call_tool_at_depth` / `call_tool_boxed`), enabling autonomous `McpScript <-> Agent` loops while preventing unbounded recursion.
9. **Redacted Secret Output**: CLI stdout/stderr and default dashboard logs must never print Public MCP / tunnel URLs (`*.ts.net`, `*.trycloudflare.com`, `public_base_url`), 6-digit Approval PINs, Static OAuth client secrets, or OAuth bearer/refresh tokens. Those secrets remain masked behind the loopback-only dashboard eye-toggle. Local dashboard/MCP URLs (`127.0.0.1`), local filesystem paths/CWD, Static OAuth Client ID, and Tailscale login/Funnel enable URLs (`login.tailscale.com`) are displayed normally.

---

## 5. Module Seams

| Seam | Primary Files | Responsibility |
| :--- | :--- | :--- |
| **CLI & Setup UX** | `src/main.rs`, `src/config.rs`, `src/autostart.rs`, `src/update.rs`, `src/uninstall.rs` | Command parsing, 5-step arrow-key setup wizard (including minimal Node.js >= 20 & Python >= 3.10 checks), `laca recommend`, TOML config persistence, OS autostart, self-update, passive update cache, and channel-aware uninstall. |
| **Recommended MCPs** | `src/recommendations/{mod,deps,computer_use}.rs` | Plug-and-play `RecommendedMcp` extension trait & registry, OS/session prerequisite probing, confirmed package-manager installation, and safe `_npx` pre-caching. |
| **Transport & Protocol** | `src/mcp/{mod,http,stdio,instructions}.rs` | Transport-agnostic JSON-RPC dispatcher, Streamable HTTP + OAuth HTTP routes, stdio loop, system instructions builder. |
| **Identity & Auth** | `src/oauth.rs` | OAuth 2.1 + PKCE (`S256`) + RFC 7591 DCR + PIN consent + token lifecycle + persistence. |
| **Ingress Tunneling** | `src/tunnel/{mod,tailscale,cloudflared}.rs` | Zero-admin Tailscale/Cloudflared binary bootstrap, auth/Funnel flows, public origin discovery, health watchdog. |
| **Control Plane UI** | `src/ui/mod.rs` | Loopback-only HTML dashboard (6 tabs incl. `Tools`), OAuth consent page, local status/tools/update/admin JSON APIs. |
| **Security & State** | `src/security.rs`, `src/state.rs`, `src/compress.rs` | `PathGuard`, `is_strict_local_request`, `AppState`, `BackgroundTaskManager`, `SpilloverStore` + RTK compaction. |
| **Retrieval & Knowledge** | `src/rag/{mod,repomap}.rs`, `src/skills.rs`, `src/mcp/downstream.rs` | Tree-sitter RepoMap, PageRank, Okapi BM25, RRF, optional dense embeddings, two-tier `SKILL.md` registry, downstream MCP client hub. |
| **15-Tool Harness** | `src/tools/{mod,batch,mcp_batch,mcp_script,read,write,edit,glob,grep,bash,monitor,repomap_tool,skill_tool,snip,tool_search,agent}.rs` | Schema definitions, safety annotations, native batching, `McpBatch` declarative loop engine, `McpScript` Code Mode bridge & Python/JS SDKs, and execution handlers for all 15 tools. |
