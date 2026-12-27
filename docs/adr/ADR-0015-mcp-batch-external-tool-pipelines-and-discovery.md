# ADR-0015: `McpBatch` 14th Tool for High-Capacity External MCP Pipelines and Richer Discovery

- **Status**: Accepted
- **Date**: 2026-12-27
- **Supersedes (tool count only)**: `ADR-0004` (12 tools), `ADR-0010` (13 tools)
- **Context**: Real-world Gemini Web sessions driving stateful external MCP servers (such as `@zavora-ai/computer-use-mcp` animating stickman keyframes in Pivot Animator) repeatedly hit Gemini Web's per-turn tool-call ceiling for four compounding reasons:
  1. `ToolSearch.calls[]` was capped at 8 calls and executed exclusively in parallel (`join_all`), which corrupts ordered GUI/browser/stateful sequences (`click` -> `drag` -> `key` -> `screenshot`).
  2. `Batch` was capped at 25 steps, required verbose nested `ToolSearch` wrappers to call `mcp__*` tools, lacked inter-step `delay_ms`, and aborted at 48s without background promotion.
  3. `ToolSearch` discovery defaulted to 8 results with 260-character truncated schemas and omitted the downstream server's own `initialize` `instructions` (e.g. `computer-use`'s guidance on `run_steps` and `observe`), forcing extra discovery turns.
  4. `Agent` (local subagent loop) excluded `ToolSearch` and `Monitor`, preventing delegation of open-ended observe -> act -> verify external MCP workflows.

## Decision

1. **Expand static top-level tool surface to 14 tools by adding `McpBatch`** (`src/tools/mcp_batch.rs`):
   - Accepts up to **100** external MCP or deferred built-in calls in one turn (`calls[]`), defaulting to strict **`mode: "sequential"`** (with opt-in `"parallel"`, bounded to 16 concurrent).
   - Supports top-level `server` shorthand (e.g. `server: "computer-use"`, so steps write `"tool": "drag"` instead of repeating `"mcp__computer-use__drag"`), top-level `step_delay_ms` and per-call `delay_ms` (`0..=30_000ms`), `stop_on_error` / per-call `on_error`, and `output_mode: "full" | "compact" | "last_only"` to keep context lean across long action chains.
   - Enforces the sub-60s foreground sync budget (`<=48s`, default `45s`) by running the pipeline inside a single `Monitor` (`mcp-<id>`) background task with a **10-minute (`600s`) ceiling**, streaming per-step progress lines and auto-promoting cleanly if execution passes `sync_wait_ms`.
   - Share the exact same engine with `ToolSearch(calls=[...])`.
2. **Upgrade `Batch` (`src/tools/batch.rs`)**:
   - Allow direct `mcp__<server>__<tool>`, `builtin__*`, and `McpBatch` step tool names without nested `ToolSearch` wrappers, plus optional per-step `delay_ms` (`0..=15_000ms`).
3. **Enable external MCP delegation in `Agent` (`src/tools/agent.rs`)**:
   - Add `ToolSearch`, `McpBatch`, and `Monitor` to `general-purpose` subagent `allowed_tools` (keeping read-only profiles unchanged and preserving no-recursive-`Agent` enforcement).
4. **Upgrade `ToolSearch` discovery and downstream `instructions` caching (`src/mcp/downstream.rs`, `src/tools/tool_search.rs`, `src/mcp/instructions.rs`)**:
   - Capture and persist each downstream server's `initialize` `instructions` in `<data_dir>/downstream_tools_cache.json`.
   - When querying an exact downstream server name (e.g. `query: "computer-use"`), return up to **50 tools** (max `60`), **800-character** `inputSchema` summaries, and the server's cached `instructions` header in a single call.
   - Update `laca`'s `initialize.instructions` to instruct remote models to use `McpBatch` for multi-step external MCP sequences and `Agent` for iterative observe -> act -> verify external loops.

## Alternatives Considered

1. **Keep 13 tools and bury 100-step pipelines only inside `ToolSearch`**: Lower discoverability — models frequently overlook nested batch options inside a search tool when executing GUI or browser actions, whereas a dedicated top-level `McpBatch` tool mirrors `Batch` directly in `tools/list`.
2. **Keep `McpBatch` synchronous within 48s without background promotion**: Insufficient for 50–100 step GUI animation or browser suites that legitimately take 1–3 minutes locally.

## Consequences

- **Positive**: External MCP workflows (like 50-keyframe desktop animations or multi-page browser tests) collapse from dozens of Gemini Web turns into 1–2 tool calls; long runs finish reliably locally via `Monitor` without hitting Gemini Web's 60s timeout; discovery requires 1 call instead of 3–5.
- **Negative / Trade-offs**: Updates Invariant #5 from 13 to 14 top-level tools; already-linked Gemini Web connectors must click **Sync schema** once to see `McpBatch` and the expanded schemas.
