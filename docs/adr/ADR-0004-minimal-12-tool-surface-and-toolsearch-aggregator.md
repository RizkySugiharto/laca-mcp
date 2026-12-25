# ADR-0004: Fixed 12-Tool Harness Surface and `ToolSearch` Downstream MCP Aggregator

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: Gemini Web statically snapshots `tools/list` at connection time (no dynamic mid-session `tools/list_changed`), degrades when overloaded with dozens of verbose tool schemas, and requires flat schemas without polymorphic unions. Meanwhile, users often have additional local MCP servers (`chrome-devtools-mcp`, `context7`, `lean-ctx`, `rea`, etc.) and utility operations (`git`, `undo`, `web_fetch`) they want reachable.

## Decision

1. Freeze the top-level MCP `tools/list` catalog to the exact **12 OpenClaude eager harness tools**: `Agent`, `Bash`, `Edit`, `Glob`, `Grep`, `Monitor`, `Read`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Write` (`capabilities.tools.listChanged = false`, `additionalProperties: false` on every schema).
2. Implement `ToolSearch` + `DownstreamMcpHub` (`src/mcp/downstream.rs`, `src/tools/tool_search.rs`) as a **lazy local MCP aggregator and direct dispatcher**:
   - Auto-imports server configs from `~/.gemini/config/mcp_config.json`, `~/.claude.json`, `~/.openclaude/settings.json`, and `config.toml` (filtering self-referential `laca` entries to prevent recursion).
   - Connects lazily on demand over stdio or HTTP/SSE, caches `tools/list` under `mcp__<server>__<tool>`, indexes them with BM25, and executes them directly via `ToolSearch(invoke_tool=..., invoke_args=...)`.
   - Hosts secondary built-in helpers (`builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`) without expanding the 12-tool surface.

## Alternatives Considered

1. **Re-export every downstream MCP tool at top level**: Explodes tool count (100+ tools), bloats Gemini Web's system prompt, breaks static schema snapshots when local MCPs change, and triggers strict schema-validation failures from third-party servers.
2. **Expose only the 12 tools with no downstream bridge**: Forces users to manually tunnel and OAuth-wrap every other local MCP server separately for Gemini Web.

## Consequences

- **Positive**: Constant, lean 12-tool token footprint in Gemini Web while unlocking the entire local MCP ecosystem behind a single authenticated tunnel.
- **Negative / Trade-offs**: Invoking a downstream tool takes one discovery call plus one `ToolSearch(invoke_tool=...)` call, and downstream tool confirmation cards follow `ToolSearch`'s annotation rather than per-downstream-tool hints.
