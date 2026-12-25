# ADR-0011: Downstream MCP Resilience — Layered Deadlines, Cached-`npx` Fast-Path, Disk Schema Cache, Startup Pre-Warm, and Auto-Background Handoff

- **Status**: Accepted
- **Date**: 2026-12-25
- **Primary Seams**: `src/mcp/downstream.rs`, `src/tools/tool_search.rs`, `src/tools/mod.rs`, `src/tools/batch.rs`, `src/config.rs`, `src/state.rs`, `src/main.rs`, `src/mcp/http.rs`, `src/ui/mod.rs`

---

## Context

Live field telemetry from `laca` on 2026-12-24 revealed recurring `ToolSearch` timeouts (`20,010 ms — downstream stdio MCP timed out: deadline has elapsed`) and `13–20s` stalls when invoking `chrome-devtools-mcp` (configured in `~/.gemini/config/mcp_config.json` as `npx -y chrome-devtools-mcp@latest --categoryExtensions --autoConnect`).

Reverse-engineering `laca`, `@twigpine/openclaude` `v0.38.0`, Antigravity CLI `v1.6.3` (`agy.EXE`), Gemini Web (`boq-gemini-web-uiserver` `m=h4lope`), and `chrome-devtools-mcp` `v1.17.0` identified why simply tripling `laca`'s downstream timeout (`20s -> 60s`) would fail:

1. **Gemini Web hard 60s client ceiling**: `boq-gemini-web-uiserver` (`m=h4lope`) aborts any MCP `tools/call` at `60,000 ms` (`6E4` / `CLIENT_TIMEOUT`) with no progress-based extension on HTTP JSON responses. Raising a blocking downstream timeout to `60s–90s` still dies in Gemini Web.
2. **`npx -y @latest` cold-start tax on Windows**: Live benchmarks measured `npx -y chrome-devtools-mcp@latest --version` at **`52,986 ms` cold** and **`11,524 ms` warm**, compared to **`1,189 ms`** when launching the cached `node` entrypoint directly (**10–44x faster**).
3. **Serial discovery & no disk schema cache**: `DownstreamMcpHub::search_tools` probed up to 4 downstream servers sequentially (`4 × 20s = 80s`), and `cached_tools` was wiped on every restart.
4. **Blocking single-Mutex stdio client**: Holding one `Mutex<ServerHandle>` per server across synchronous `read_line` serialized concurrent calls, ignored MCP `notifications/progress`, dropped `stderr` (`Stdio::null()`), leaked Windows `cmd /C` child trees, and never evicted dead or timed-out connections.

---

## Decision

Upgrade `DownstreamMcpHub` and `ToolSearch` with five coordinated architectural improvements while keeping the static 13-tool surface (**Invariant #5**) and sub-60s Gemini Web responsiveness (**Invariant #4**):

1. **Layered Deadlines + `notifications/progress` Timeout Resetting + Auto-Background Handoff**:
   - Split flat 20s/30s timeouts into `init_timeout_ms = 60_000`, `list_timeout_ms = 30_000`, `call_timeout_ms = 180_000`, and `max_total_timeout_ms = 300_000` (with per-server overrides in `config.toml`).
   - Inject `_meta.progressToken` on downstream `tools/call` requests; incoming `notifications/progress` frames (stdio or SSE) reset the inactivity timer up to `max_total_timeout_ms` and stream progress lines into `BackgroundTaskManager`.
   - Cap synchronous foreground wait on HTTP/Gemini Web sessions at `sync_wait_ms = 45_000` (local `stdio-*` sessions wait up to `call_timeout_ms`). Any downstream call still running at `sync_wait_ms` (or started with `run_in_background=true`) promotes cleanly to `TaskKind::Mcp` (`mcp-<id>`) so Gemini Web retrieves the completed result via `Monitor(action="poll", task_id="mcp-<id>", wait_ms=35000)` instead of hitting 60s.
   - Inside `Batch`, `ToolSearch` steps automatically clamp their foreground wait to the remaining `Batch` budget via `execute_with_sync_cap`.
2. **Persistent Disk Schema Cache + Non-Blocking Startup Pre-Warm + Single-Flight Connect**:
   - Persist discovered `tools/list` metadata keyed by spec SHA-256 fingerprint to `<data_dir>/downstream_tools_cache.json` for `0ms` `ToolSearch` across restarts (mirroring Antigravity's `<appDataDir>/mcp/` cache).
   - Spawn parallel non-blocking pre-warm tasks at `laca start` / `laca stdio` (`prewarm_on_startup = true`), deduplicated by per-server single-flight locks (`connect_locks`).
   - Run on-demand cache-miss probing concurrently under a `25s` search probe cap.
3. **Automatic Cached-`npx` Fast-Path (Config-Preserving)**:
   - When `resolve_npx_cache = true` (default) and a stdio spec runs `npx [-y] <pkg>[@latest|@ver] ...`, resolve the newest matching cached package across `%LOCALAPPDATA%\npm-cache\_npx` / `~/.npm/_npx` and global `node_modules`, and execute `node <bin_entry>` directly (~1.2s) with `CHROME_DEVTOOLS_MCP_NO_UPDATE_CHECKS=1` and `npm_config_update_notifier=false`, falling back transparently to `npx` on cache miss without modifying `~/.gemini/config/mcp_config.json`.
   - Prefer direct `.exe` launch on Windows instead of wrapping in `cmd /C`.
4. **Full-Duplex Multiplexed Stdio & Resilient Streamable HTTP**:
   - Dedicated stdout reader task dispatching responses by JSON-RPC `id` and routing `notifications/progress`, plus a continuous stderr reader capturing a 40-line ring buffer surfaced on all timeout/crash errors.
   - `kill_on_drop(true)` + OS process-tree termination on eviction/shutdown, `notifications/cancelled` on timeout, and automatic one-shot reconnect on broken stdio pipes or HTTP `404` / JSON-RPC `-32001` session expiration.
5. **Extended `ToolSearch` Controls & Loopback Dashboard Health**:
   - Add optional `calls[]` (up to 8 concurrent calls), `timeout_ms`, `run_in_background`, and `refresh_server` to `ToolSearch` (keeping `additionalProperties: false`).
   - Expose per-server `downstream_status` (`state`, `launch_mode`, `cached_tools`, `last_latency_ms`, `last_error`, `stderr_tail`) in `GET /api/local/status` and add loopback-only `POST /api/local/downstream/refresh` + a **Refresh MCPs** control in the Dashboard UI.

---

## Consequences

- **Positive**: `chrome-devtools-mcp` startup drops from `11.5–53s` to `~1.2s`, cold `ToolSearch` drops to `0ms` from disk cache, slow browser/analysis calls never crash against Gemini Web's 60s timeout, concurrent calls to the same downstream server no longer serialize, and stderr diagnostics immediately explain failures (e.g. Chrome remote-debugging approval prompts).
- **Trade-off**: Changing `ToolSearch`'s input schema requires clicking **Sync schema** once in Gemini Web Developer Mode (`https://gemini.google.com/devmode`) so Gemini learns about `calls[]`, `timeout_ms`, `run_in_background`, and `refresh_server`. Pre-warming spawns configured stdio MCP servers in the background at startup (disable globally with `downstream_mcp.prewarm_on_startup = false` or per server with `prewarm = false`).
