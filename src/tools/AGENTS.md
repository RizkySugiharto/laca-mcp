# `src/tools/` Agent Guide

Scoped rules for modifying the **16-tool hybrid batch, LSP & Code Mode harness**. Read root [AGENTS.md](../../AGENTS.md) and [docs/tools-reference.md](../../docs/tools-reference.md) first.

## Rules

1. **Frozen 16-tool catalog**: Do not add or remove top-level tools without an ADR updating `ADR-0004`/`ADR-0010`/`ADR-0015`/`ADR-0016`/`ADR-0019` and `CONTEXT.md`. Put new utility operations behind `ToolSearch` (`builtin__*` in `tool_search.rs`, including `builtin__web_search`).
2. **Strict Gemini-Web-safe schemas**: Every tool `inputSchema` must stay flat with `additionalProperties: false` and no polymorphic `oneOf`/`anyOf`/`allOf` unions. Respect `trust_annotations` via the shared `annotations(...)` helper in `src/tools/mod.rs`.
3. **Sub-60s timeout budget**:
   - `Batch`: max `48000ms` (default `45000ms`), max `25` steps (supports direct `mcp__*` / `builtin__*` / `McpBatch` / `McpScript` and per-step `delay_ms <= 15s`), forbid nested `Batch`.
   - `McpBatch`: max `100` step templates per turn (up to `max_iterations` expanded calls, default `1000`, `0` unlimited), declarative `vars`, `repeat`, `for_each`, `save_as` + `{{var}}/{{item}}/{{index}}`, `when_contains`/`when_not_contains`, `until_contains`/`until_not_contains`, `server` shorthand, `step_delay_ms`/`delay_ms <= 30s`, `output_mode: full|compact|last_only`, foreground sync wait `<= 48000ms` (default `45000ms`) auto-promoting to a `Monitor` (`mcp-<id>`) task (`600s` ceiling).
   - `McpScript`: programmatic Python (`>= 3.10`) & JavaScript (`Node >= 20`) Code Mode over a per-run ephemeral authenticated loopback bridge (`127.0.0.1:0`, constant-time 256-bit Bearer token). Unlimited bridged MCP calls across ALL downstream MCPs, core tools, `builtin__*`, and `Agent` (bounded by `[script] max_nesting_depth`, default `2`), smart `McpResult` (`.ok`/`.text`/`.json`/`.images`/`.raw`), individual `script.call` dashboard events, foreground sync wait `<= 48000ms` (default `45000ms`) auto-promoting to `Monitor` (`script-<id>`) with `timeout_secs` (default `1800s`; `0` unlimited) and `idle_timeout_secs` (default `300s`).
   - `Bash`: max `48000ms` (default `45000ms`), auto-background on timeout, reject blocking foreground sleeps `>= 2s`.
   - `Monitor`: max `45000ms` coalesced wait (default `30000ms`, `wait_for_exit = true`).
   - `Grep`: `15s` safety deadline; `Glob`: `12s` safety deadline.
   - `Agent`: max `45000ms` sync wait (default `44000ms`), default `40` turns (`0` = unlimited), CLI timeout `0` = unlimited, supports `agy`/`openclaude`/`claude`/`codex`/`gemini` CLIs + HTTP LLM with multimodal screenshot vision & automatic text fallback, bounded nesting via `[script] max_nesting_depth` (default `2`); `general-purpose` profile includes `ToolSearch`, `McpBatch`, `McpScript`, `Monitor`, and depth-bounded `Agent`.
   - `ToolSearch`: defaults to compact typed signatures (`schema_mode="compact"`, ~5x smaller) + cached downstream `instructions` (`schema_mode="full"` or `select:<tool>` for raw JSON); `180s` downstream inactivity (`300s` w/ progress), auto-handoff to `Monitor` (`mcp-*`) after `45s` on HTTP/Gemini Web; `calls[]` delegates to the shared `McpBatch` engine.
   - **Web Call-Budget Telemetry**: HTTP `tools/call` tracks rolling bursts per client (`budget_warn_at = 5`, `budget_handoff_at = 8`, resets after `90s` idle; disabled on `stdio-*`), emitting soft consolidation nudges and graceful `Monitor` `STOP POLLING` handoffs; background `Agent`/`McpScript` completions log `task.completed`/`task.failed` events + optional native OS desktop notifications.
4. **Session & safety guards**:
   - Route every file path through `PathGuard` before reading/writing.
   - Enforce `is_broad_unscoped_root` when `path` is omitted on `RepoMap`, `Glob`, and `Grep`.
   - Preserve `ReadRecord` tracking on `Read`, staleness checks (`require_read_before_edit`) on `Write`/`Edit`, and `UndoSnapshot` pushes before mutations.
   - Compress large outputs via `rtk_compress` + `SpilloverStore` (`snip_id`) rather than dumping megabytes inline.
5. **Tests**: Update or add integration coverage in `tests/e2e_mcp.rs` when changing schemas, bounds, batching semantics, or error messages.
