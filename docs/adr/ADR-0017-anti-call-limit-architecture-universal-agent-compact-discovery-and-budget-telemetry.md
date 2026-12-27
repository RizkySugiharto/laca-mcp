# ADR-0017: Anti-Call-Limit Architecture — Universal Unlimited `Agent`, Compact Discovery, Ergonomic `McpScript`, and Call-Budget Telemetry

- **Status**: Accepted
- **Date**: 2026-12-27
- **Primary Seams**: `src/tools/agent.rs`, `src/tools/tool_search.rs`, `src/tools/mcp_script.rs`, `src/tools/monitor.rs`, `src/mcp/mod.rs`, `src/mcp/instructions.rs`, `src/state.rs`, `src/config.rs`, `src/tools/mod.rs`

---

## Context

Forensic analysis of a live Gemini Web (`Helium High`) dashboard event log (`"use computer-use mcp to open roblox through voidstrap app"`) exposed why remote web clients still hit tool-call limits even with `McpBatch` and `McpScript`:

1. **Hard external ceiling**: Gemini Web terminates a prompt after **~10–12 `mcp.tools/call` invocations** (12 calls / 11 rounds in the captured trace). No MCP server can directly raise a cloud client's internal turn counter.
2. **Schema discovery waste (33% of budget)**: `ToolSearch("computer-use")` emitted 29,895 chars of raw JSON schemas (41 tools × ~700 chars), triggering truncation/spillover and 3–4 repeat discovery calls.
3. **JS SDK array footgun**: `await mcp.tools("computer-use")` returned `{ tools: [...] }` rather than an iterable array, causing a wasted failing `McpScript` call when the model invoked `tools.filter(...)`.
4. **Observe -> Think -> Act ping-pong**: Plain scripts lack an LLM brain to recover from unexpected GUI/app launch errors (`would_run_code`, `activation_failed`), bouncing control back to Gemini Web every 2–6 steps.
5. **Unused local autonomous `Agent`**: Local CLIs (`agy`, `openclaude`) were installed and ready, yet Gemini Web made zero `Agent` calls because `Agent` read as coding-only, `initialize.instructions` did not advertise ready backends or warn about the ~10–12 call wall, CLI timeouts were hardcoded to `300s`, `max_turns` was capped at `30`, and `Agent`'s HTTP loop lacked multimodal vision forwarding for `computer-use` screenshots.

---

## Decision

Keep the static MCP catalog frozen at **15 tools** and deploy a 4-pillar defense against web client tool-call ceilings:

1. **Universal Unlimited Local `Agent` Executor (`src/tools/agent.rs`, `src/mcp/instructions.rs`, `src/tools/mod.rs`)**:
   - Reframe `Agent` as the universal autonomous executor for coding, desktop GUI (`computer-use`), browser (`chrome-devtools-mcp`), research, and continuous workflows.
   - Synchronously detect and advertise live local backends (`HTTP API`, `Gemini API`, `OpenAI API`, `agy`, `openclaude`, `claude`, `codex`, `gemini` CLIs, plus 9Router/Ollama auto-probe) directly inside `initialize.instructions` alongside an explicit Call #1 delegation rule for reactive/continuous tasks.
   - Raise default `max_turns` from `16` to `40` and allow `max_turns = 0` (**unlimited** continuous iterations) and `cli_timeout_secs = 0` (**unlimited** CLI execution, e.g. `agy --print-timeout 0s`).
   - Support safe-by-default CLI permissions (`--mode auto` / `--permission-mode acceptEdits`, upgrading to bypass-permissions only when `security.trust_annotations = true` or `agent.cli_bypass_permissions = true`), auto-inject active `config.toml` downstream MCP servers via ephemeral `--mcp-config` for `openclaude`/`claude`, and stream CLI stdout/stderr live line-by-line into `Monitor`.
   - Forward base64 screenshot blocks returned by downstream MCPs in `Agent`'s native Rust HTTP loop as OpenAI-compatible `image_url` vision messages (`agent.vision_enabled = true`), with automatic strip-and-retry fallback to text/accessibility/OCR if a model rejects images (HTTP 400/415/422).
2. **Compact Typed-Signature `ToolSearch` (`src/tools/tool_search.rs`, `src/tools/mod.rs`)**:
   - Default `schema_mode = "compact"` emits concise typed signatures (`tool(req: string, opt?: int) — summary`), shrinking 41-tool servers from ~30 KB to ~4–5 KB with zero spillover. Raw JSON schemas remain available via `schema_mode = "full"` or `query = "select:<tool>"`.
   - Summarize `image` blocks cleanly in `format_mcp_tool_result` (`[image: image/png, N base64 chars]`) instead of dumping raw base64 blobs into text outputs.
3. **Zero-Crash `McpScript` `mcp.tools()` Ergonomics (`src/tools/mcp_script.rs`)**:
   - Return `McpToolsList` (an `Array` subclass with `[Symbol.species] = Array` in JavaScript; a `list` subclass with string key lookup in Python) exposing `.tools`, `.servers`, `.instructions`, `.warnings`, and `.ok`, so both `tools.filter(...)` and `tools.tools.filter(...)` work without crashing.
4. **Rolling Call-Budget Telemetry, Graceful `Monitor` Handoff & Completion Notifications (`src/state.rs`, `src/mcp/mod.rs`, `src/tools/monitor.rs`)**:
   - Track per-client rolling HTTP tool-call bursts (resets after `budget_idle_reset_secs = 90s`, disabled on local `stdio-*` and when `estimated_web_call_limit = 0`): append a soft consolidation nudge at `budget_warn_at = 5` and a `STOP POLLING` + `task_id` + dashboard URL handoff inside `Monitor(action="poll")` at `budget_handoff_at = 8` so long continuous tasks keep running locally instead of ending in an abrupt `"ran out of tool calls"` error.
   - Log `task.completed` / `task.failed` events to the loopback dashboard and optionally trigger a non-blocking native OS desktop notification (`agent.notify_on_complete = true`) when background-promoted `Agent` or `McpScript` jobs finish.
   - **Windows console isolation invariant**: All headless/piped background child processes (`spawn_os_desktop_notification`, `McpScript`, `Agent` CLI subagents, `DownstreamMcpHub` stdio transports and `taskkill`, and `ToolSearch` git helpers) MUST spawn with `CREATE_NO_WINDOW` (`0x0800_0000`) on Windows and MUST NEVER pass PowerShell `-WindowStyle Hidden` (which calls `ShowWindow(GetConsoleWindow(), SW_HIDE)` on any inherited parent `cmd.exe` window).

---

## Consequences

- **Positive**: Complex reactive prompts (including desktop GUI automation via `computer-use`) shift their observe-think-act loop onto the local `Agent` in Call #1, eliminating cloud tool-call exhaustion; pure web-driven sessions save ~33% of their call budget via compact discovery and avoid silent `Monitor` polling exhaustion via budget-aware handoff.
- **Tradeoff**: Existing Gemini Web connectors should click **Sync schema** once to pick up the new optional parameters (`ToolSearch.schema_mode`, `Agent.timeout_secs`, updated `Agent.backend` enum and `max_turns` minimum `0`).
