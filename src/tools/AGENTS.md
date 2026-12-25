# `src/tools/` Agent Guide

Scoped rules for modifying the **13-tool hybrid batch harness**. Read root [AGENTS.md](../../AGENTS.md) and [docs/tools-reference.md](../../docs/tools-reference.md) first.

## Rules

1. **Frozen 13-tool catalog**: Do not add or remove top-level tools without an ADR updating `ADR-0004`/`ADR-0010` and `CONTEXT.md`. Put new utility operations behind `ToolSearch` (`builtin__*` in `tool_search.rs`).
2. **Strict Gemini-Web-safe schemas**: Every tool `inputSchema` must stay flat with `additionalProperties: false` and no polymorphic `oneOf`/`anyOf`/`allOf` unions. Respect `trust_annotations` via the shared `annotations(...)` helper in `src/tools/mod.rs`.
3. **Sub-60s timeout budget**:
   - `Batch`: max `48000ms` (default `45000ms`), max `25` steps, forbid nested `Batch`.
   - `Bash`: max `48000ms` (default `45000ms`), auto-background on timeout, reject blocking foreground sleeps `>= 2s`.
   - `Monitor`: max `45000ms` coalesced wait (default `30000ms`, `wait_for_exit = true`).
   - `Grep`: `15s` safety deadline; `Glob`: `12s` safety deadline.
   - `Agent`: max `45000ms` sync wait (default `44000ms`), no recursive `Agent` spawning (`Batch::execute_scoped` only).
   - `ToolSearch`: `180s` downstream inactivity (`300s` w/ progress), auto-handoff to `Monitor` (`mcp-*`) after `45s` on HTTP/Gemini Web.
4. **Session & safety guards**:
   - Route every file path through `PathGuard` before reading/writing.
   - Enforce `is_broad_unscoped_root` when `path` is omitted on `RepoMap`, `Glob`, and `Grep`.
   - Preserve `ReadRecord` tracking on `Read`, staleness checks (`require_read_before_edit`) on `Write`/`Edit`, and `UndoSnapshot` pushes before mutations.
   - Compress large outputs via `rtk_compress` + `SpilloverStore` (`snip_id`) rather than dumping megabytes inline.
5. **Tests**: Update or add integration coverage in `tests/e2e_mcp.rs` when changing schemas, bounds, batching semantics, or error messages.
