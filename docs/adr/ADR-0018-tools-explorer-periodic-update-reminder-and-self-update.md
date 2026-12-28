# ADR-0018: Tools Explorer, Periodic ETag Update Reminder, and Async Dashboard Self-Update

- **Status**: Accepted
- **Date**: 2026-12-28
- **Primary Seams**: `src/tools/mod.rs`, `src/tools/tool_search.rs`, `src/mcp/downstream.rs`, `src/update.rs`, `src/config.rs`, `src/state.rs`, `src/mcp/http.rs`, `src/ui/mod.rs`, `src/main.rs`

---

## Context

By `v0.5.0`, `laca` exposed a frozen 15-tool top-level surface (`Batch`, `McpBatch`, `McpScript`, `Agent`, etc.), 4 deferred `builtin__*` utilities behind `ToolSearch`, and cached disk schemas for downstream MCP servers (`DownstreamMcpHub`), yet operators had no single place in the web dashboard or CLI to inspect LACA's own server metadata, generated `initialize.instructions`, full tool descriptions, parameter schemas, and safety annotations.

Similarly, update checking in `src/update.rs` ran only once passively at `laca start` with a 24-hour cache TTL and no dashboard controls, no ETag quota protection, no release-note summary or shared reminder dismissal, and no way to trigger a SHA-256-verified self-update directly from the loopback control plane.

## Decision

1. **Unified Tools Catalog & Lazy Endpoint**:
   - Add `deferred_builtin_definitions(trust_annotations)` in `src/tools/tool_search.rs` and sorted `cached_server_tools()` / `all_cached_tools()` accessors on `DownstreamMcpHub`.
   - Build a shared `ToolsCatalog` via `build_tools_catalog(state, transport_label, server_filter)` in `src/tools/mod.rs`, combining LACA's own server metadata (`server_name`, `version`, `transport`, counts, `trust_annotations`, default shell, starting CWD, and `initialize.instructions`), all 15 top-level tools, 4 deferred built-ins, and all configured downstream MCP servers (including cached disk schemas when idle/stopped/disabled and explicit `"Not yet discovered"` rows when uncached).
   - Keep `/api/local/status` lightweight (counts only) and expose full schemas lazily from strict-loopback **`GET /api/local/tools`** (`?server=<name>`).
   - Add **`laca tools [--server <name>] [--json]`** CLI command reusing the same catalog helper.
   - Add a dedicated **`Tools`** tab, framed **`#tool-detail-modal`** (structured Parameters table, annotations, server instructions, syntax-tinted JSON `inputSchema`, copy buttons), a pinned **`LACA (This Server)`** card in **`OAuth & MCPs`**, and per-server **`Tools`** jump buttons.

2. **10-Minute ETag Update Reminder (Dashboard + CLI)**:
   - Add `[update] check_interval_minutes = 10` (clamped to minimum `5`) in `src/config.rs`, preserving `[update] check_on_startup = false` and `LACA_NO_UPDATE_CHECK=1` opt-outs.
   - Enrich `UpdateCheckCache` / `UpdateInfo` backwards-compatibly (`#[serde(default)]`) with `etag` (sent via `If-None-Match` so `304 Not Modified` preserves GitHub API quota), `published_at`, truncated `release_notes`, `install_channel`, `npm_global_installed` (cached with `OnceLock<bool>`), `upgrade_command`, `dismissed_version`, and `is_dismissed`.
   - Run `spawn_periodic_update_check(...)` while `laca start` stays alive, surface a clickable topbar version pill (`#meta-version`) and dismissible safety-orange `#update-banner` on `/`, and print compact non-blocking reminders on interactive CLI commands (`start`, `status`, `setup`, `recommend`, `tools`) while keeping `laca stdio` silent. Add `laca update --dismiss`.

3. **Async Channel-Aware Dashboard Self-Update**:
   - Add strict-loopback `GET /api/local/update/status`, `POST /api/local/update/check`, `POST /api/local/update/dismiss`, and `POST /api/local/update/apply`.
   - Execute self-updates asynchronously via `run_self_update_job(...)` tracked in `AppState.update_job` with a `409 Conflict` concurrency guard and live phase/log streaming inside `#update-apply-modal`.
   - Channel matrix: `Standalone` downloads GitHub Release archives, verifies `SHA256SUMS.txt`, smoke-checks `--version`, and swaps via `replace_executable()`; global `npm` runs `npm install -g laca-mcp@<ver>`; transient `npx` displays copyable guidance; `CargoBin` runs `cargo install --git ... --tag v<ver> --force`; `LocalBuild` shows `git pull; cargo build --release` with an explicit secondary prebuilt GitHub Release override.
   - Offer an **`Auto-restart after update`** toggle (default ON for `standalone`, OFF for other channels) that triggers graceful shutdown + child respawn via `shutdown_or_restart_signal`, polling `/api/local/status` until the new version answers.

## Consequences

- **Positive**: Operators can inspect every local/downstream schema, annotation, and instruction block without bloating `/api/local/status` or the frozen 15-tool MCP surface; updates surface within ~10 minutes without burning GitHub rate limits; standalone users can upgrade and restart directly from the loopback UI with full SHA-256 verification.
- **Trade-offs**: Self-update adds `update_job` / restart signaling fields to `AppState` and depends on write permissions in the binary directory (surfacing clear error logs and leaving the existing binary intact if verification or replacement fails).
