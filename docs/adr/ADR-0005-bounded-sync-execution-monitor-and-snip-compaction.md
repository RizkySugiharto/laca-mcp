# ADR-0005: Sub-60s Bounded Sync Windows, `Monitor` Cursor Polling, and `snip` RTK Compaction

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: Reverse engineering revealed three hard constraints of bridging OpenClaude's harness to Gemini Web: (1) Gemini Web enforces a ~60s client timeout (`Timed out after 60000ms`), (2) Gemini Web is request/response over HTTP and cannot receive asynchronous push notifications from background shell processes, and (3) an MCP server cannot mutate Gemini Web's chat history (making OpenClaude's native `snip` message-deletion semantics impossible over remote MCP).

## Decision

1. **Bounded sync windows**: Every potentially slow tool caps its synchronous wait strictly below 60s (`Bash`: default 35s, max 45s; `Monitor`: default 5s, max 40s; `Agent`: default 38s, max 44s) and automatically transitions unfinished work to a background `ManagedTask` returning `task_id` / `agent_id`.
2. **Incremental `Monitor` cursor polling**: `BackgroundTaskManager` (`src/state.rs`) buffers up to 20,000 lines per task with a per-task `read_cursor` and `tokio::sync::Notify` wakeups so `Monitor(action="poll", wait_ms=...)` delivers real-time incremental stdout/stderr deltas without losing lines or timing out (improving on OpenClaude v0.38.0's non-streaming `MonitorTool`).
3. **RTK compaction + `snip` spillover & working memory**: `SpilloverStore` (`src/compress.rs`) runs deterministic `rtk_compress` (ANSI stripping, `\r` resolution, duplicate-line collapsing) on noisy tool outputs; anything still exceeding the inline cap spills to `<data_dir>/spillovers/<snip_id>.txt` with a 60/40 head-tail preview. `snip` slices, regex-searches, summarizes, and prunes spillovers, maintains persistent working-memory notes (`_notes.json`), and gracefully acknowledges `message_ids` for harness compatibility.

## Alternatives Considered

1. **Block HTTP requests until commands finish**: Causes hard `60000ms` failures in Gemini Web on builds, test suites, and subagent runs.
2. **Return truncated output with no recovery path**: Forces Gemini to re-run expensive commands to see omitted compiler errors.
3. **Make `snip` a no-op stub**: Wastes one of the 12 tool slots instead of solving remote context bloat.

## Consequences

- **Positive**: Zero client-timeout failures on long builds/subagents, dramatically lower token consumption on noisy logs, and durable server-side checkpoints across long tasks.
- **Negative / Trade-offs**: Long-running workflows require follow-up `Monitor(action="poll")` or `Agent(action="status")` turns from Gemini Web.
