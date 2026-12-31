# AGENTS.md

Canonical instructions for AI coding agents working in `local-agentic-coding-assistant-mcp` (`laca`).
Read [CONTEXT.md](CONTEXT.md) for domain vocabulary and invariants, [DESIGN.md](DESIGN.md) for UI tokens, and [docs/adr/README.md](docs/adr/README.md) before modifying cross-cutting seams.

---

## Project Overview

- **Binary & crate**: `local-agentic-coding-assistant-mcp` (Rust 2024 edition), binary `laca`, thin npm wrapper `npm/` (`laca-mcp`).
- **Purpose**: Single-binary Rust MCP server bridging **Gemini Web** (`gemini.google.com`), **ChatGPT Web** (`chatgpt.com`), **Claude Web** (`claude.ai`), and **Grok Web** (`grok.com`) over Streamable HTTP + embedded OAuth 2.1 + automated Tailscale Funnel (or Cloudflared HTTP/2 fallback), and local MCP clients over `stdio`.
- **License**: `PolyForm-Noncommercial-1.0.0` (personal, educational, research, and community use only; commercial use is prohibited without permission from Rizky Sugiharto). Do not change license headers or revert `Cargo.toml` / `npm/package.json` back to MIT.

---

## Commands (Windows PowerShell 5.1 & POSIX)

- Run tests: `cargo test` (targeted e.g. `cargo test --test e2e_mcp`)
- Type-check / lint: `cargo check --all-targets` and `cargo clippy --all-targets`
- Release build: `cargo build --release` (outputs `target/release/laca.exe` on Windows, `target/release/laca` on Unix)
- Note on Windows PowerShell 5.1: avoid bash-only chaining (`&&`, `||`) and GNU flags; use `;` and check `$LASTEXITCODE`.
- Verify before finishing any code edit: run `cargo test` (or targeted test + `cargo check --all-targets` if only touching one module, then full suite before commit).

---

## Non-Negotiable Architecture Invariants

Every change must preserve these invariants (canonical list in [CONTEXT.md](CONTEXT.md)):

1. **Public HTTPS OAuth boundary**: Every `POST /mcp` and `DELETE /mcp` request requires a valid OAuth 2.1 Bearer token unless `server.require_oauth = false` (or `LACA_ALLOW_LOOPBACK_NOAUTH=1` on a strict loopback socket). Never weaken constant-time comparison (`subtle::ConstantTimeEq`).
2. **Strict loopback isolation**: `/` and `/api/local/*` must call `is_strict_local_request` (`src/security.rs`). Reject non-loopback peers, non-localhost `Host` headers, or any proxy forwarding header (`x-forwarded-*`, `forwarded`, `cf-*`, `tailscale-user-login`, `x-real-ip`) with `403 Forbidden`.
3. **Self-secret isolation**: `PathGuard` unconditionally blocks reading or writing `<data_dir>/oauth_state.json` and any `oauth_state.json*` temp sibling inside `<data_dir>`, even though `laca` allows access to any directory on the host.
4. **Sub-60s tool responsiveness**: Gemini Web enforces a ~60s client timeout. Keep `Batch <= 48s`, `McpBatch` foreground wait `<= 48s` (default `45s`, auto-promoting pipelines & loops to a `600s` `Monitor` `mcp-<id>` task), `McpScript` foreground wait `<= 48s` (default `45s`, auto-promoting long-running scripts to a `Monitor` `script-<id>` task with configurable wall timeout default `1800s` / `0` unlimited and idle watchdog `300s`), `Bash` foreground wait `<= 48s` (default `45s`), `Monitor` coalesced wait `<= 45s` (default `30s`), `Grep` deadline `15s`, `Agent` sync wait `<= 45s` (default `44s`), and downstream `ToolSearch` HTTP foreground wait `<= 48s` (default `45s`). Auto-background into a `task_id` / `agent_id` / `mcp-*` / `script-*` handle instead of timing out.
5. **Static 16-tool surface**: `tools/list` always returns the exact 16 flat, `additionalProperties: false` definitions (`Batch`, `McpBatch`, `McpScript`, `Agent`, `Bash`, `Edit`, `Glob`, `Grep`, `LSP`, `Monitor`, `Read`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Write`) with `capabilities.tools.listChanged = false`. Add extra utilities behind `ToolSearch` (`builtin__*`, including `builtin__web_search`).
6. **OAuth wire compatibility**: All `/.well-known/*` OAuth endpoints return HTTP `200`, `GET /mcp` returns `405 Method Not Allowed`, and `grant_type=refresh_token` returns the same non-rotating `refresh_token`.
7. **Clean stdio stdout**: `tracing` writes exclusively to `stderr` so `laca stdio` never corrupts JSON-RPC frames on `stdout`.
8. **Bounded nesting depth**: `McpScript` and `Agent` share a configurable `[script] max_nesting_depth` ceiling (default `2`) enforced by depth-aware tool dispatch (`call_tool_at_depth` / `call_tool_boxed`), allowing `McpScript <-> Agent` autonomous loops while preventing runaway recursion.
9. **Redacted secret output**: Never print Public MCP / tunnel URLs (`*.ts.net`, `*.trycloudflare.com`, `public_base_url`), 6-digit Approval PINs, Static OAuth client secrets, or OAuth bearer/refresh tokens in CLI stdout/stderr or unrevealed dashboard logs (`src/main.rs`, `src/tunnel/`, `src/ui/mod.rs`). Keep those secrets behind the loopback dashboard eye-toggle. Local dashboard/MCP URLs (`127.0.0.1`), local filesystem paths/CWD, Static OAuth Client ID, and Tailscale sign-in/Funnel enable URLs (`login.tailscale.com`) may be displayed openly.

---

## Module Map & Scoped Rules

| Path | Responsibility | Scoped Guide |
| :--- | :--- | :--- |
| `src/main.rs`, `src/config.rs`, `src/autostart.rs`, `src/update.rs`, `src/uninstall.rs` | CLI parsing, 5-step arrow-key `laca setup` (including Node >= 20 & Python >= 3.10 check/install), `laca recommend`, `laca agent`, TOML config, OS autostart, `laca update` self-updater, `laca uninstall` | Root `AGENTS.md` |
| `src/recommendations/` | Plug-and-play `RecommendedMcp` catalog (`computer-use`, `chrome-devtools-mcp`), OS/session prerequisite probe (`NodeRuntime`, `PythonRuntime`, `ChromeBrowser`, `SystemBinary`), confirmed package-manager auto-installer, interactive per-plugin configuration, npm `_npx` pre-cacher | [src/recommendations/AGENTS.md](src/recommendations/AGENTS.md) |
| `src/mcp/` | Streamable HTTP, stdio loop, instructions builder, `DownstreamMcpHub` | [docs/protocols-oauth-mcp.md](docs/protocols-oauth-mcp.md) |
| `src/oauth.rs` | OAuth 2.1 + PKCE (`S256`) + RFC 7591 DCR + PIN consent + persistence | [docs/protocols-oauth-mcp.md](docs/protocols-oauth-mcp.md) |
| `src/tunnel/` | Tailscale Funnel state machine + sleep/wake watchdog + Cloudflared HTTP/2 | [docs/tunneling.md](docs/tunneling.md) |
| `src/security.rs`, `src/state.rs`, `src/compress.rs` | `PathGuard`, `is_strict_local_request`, `AppState`, `BackgroundTaskManager`, RTK spillover | [docs/security-model.md](docs/security-model.md) |
| `src/rag/`, `src/skills.rs` | 8-language Tree-sitter RepoMap, PageRank, BM25/dense RRF, two-tier `SKILL.md` | [docs/rag-repomap-skills.md](docs/rag-repomap-skills.md) |
| `src/lsp/` | Multi-language stdio LSP client manager, PATH auto-detection, `.lsp.json` / `[lsp.servers]` config, Claude-Code-compatible formatters | `docs/adr/ADR-0019-lsp-tool-web-search-and-quickjs-wasm-event-console.md` |
| `src/tools/` | 16-tool hybrid batch, LSP & Code Mode harness (`Batch`, `McpBatch`, `McpScript`, `LSP`, `builtin__web_search`, etc.) definitions, annotations, handlers | [src/tools/AGENTS.md](src/tools/AGENTS.md) |
| `src/ui/mod.rs` | Inline single-binary HTML/CSS/JS control plane, Event Detail Field Terminal Viewer, Tasks-to-Event detail linkage, OAuth consent UI | [src/ui/AGENTS.md](src/ui/AGENTS.md) |

---

## Version Bump Before Pushing to `main`

Every push to `main` (the primary branch) must include a coordinated version bump before committing and pushing:

1. **Choose the SemVer bump** (`X.Y.Z`):
   - `patch` (`Z`): bug fixes, docs-only updates, small tweaks, or refactors.
   - `minor` (`Y`): new features, new supported web clients, new tools/flags, or backwards-compatible enhancements.
   - `major` (`X`): breaking changes (always confirm with the user before bumping `major`).
2. **Update every version source in lockstep**:
   - `Cargo.toml` (`[package] version`) and regenerate `Cargo.lock` via `cargo check` / `cargo test`.
   - `npm/package.json` (`"version"`). (`npm/bin/laca.mjs` reads this dynamically.)
   - `npm/README.md` (`LACA_VERSION` default in the environment variables table).
   - `CITATION.cff` (`version:`).
   - `docs/getting-started.md` (example `/health` JSON `"version"` field).
   - `assets/dashboard-preview.svg` (preview badge `VX.Y.Z`).
3. **UI/UX and runtime surfaces auto-sync**:
   - `src/ui/mod.rs` (dashboard top bar, consent footer, error footer), `src/mcp/mod.rs`, `src/mcp/http.rs`, `src/mcp/downstream.rs`, and `src/main.rs` (`laca status`) all read `env!("CARGO_PKG_VERSION")` / `/api/local/status`. Never hardcode version strings in UI HTML/JS or Rust source; rebuild so running binaries reflect the new version.
4. **Release tags**:
   - `.github/workflows/release.yml` publishes release binaries only on `v*` tags. Always ask the user before creating or pushing a `vX.Y.Z` tag.

---

## Coding Conventions

- Keep dependencies lean; prefer existing crates in `Cargo.toml`. No Node/npm build pipeline for the web UI.
- Preserve cross-platform behavior (Windows PowerShell/paths + macOS/Linux POSIX). Use `dunce::canonicalize` instead of `std::fs::canonicalize` to avoid Windows `\\?\` prefixes.
- Never silently swallow errors on security boundaries, file writes, or OAuth state persistence.
- Do not commit secrets, `oauth_state.json`, `sessions_state.json`, local filesystem paths containing personal usernames, or screenshots with unmasked URLs/PINs.
- Keep docs synchronized with code: when changing tool schemas, timeouts, CLI flags, or security rules, update `CONTEXT.md`, the relevant doc under `docs/`, and add an ADR in `docs/adr/` for architectural changes.
- Writing style for user-facing docs: clear, direct, beginner-accessible, active voice, no fabricated numbers or claims, no em dashes.
