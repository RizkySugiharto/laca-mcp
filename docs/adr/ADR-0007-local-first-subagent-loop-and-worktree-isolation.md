# ADR-0007: Local-First Rust `Agent` Subagent Loop and Git Worktree Isolation

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: OpenClaude's `Agent` tool delegates parallel research and implementation sub-tasks to isolated subagents (`Explore`, `Plan`, `code-reviewer`, `general-purpose`, optional `worktree` isolation). Gemini Web does not expose MCP `sampling`, so `laca` cannot ask Gemini Web to run child model turns directly.

## Decision

1. Implement a **native Rust OpenAI-compatible multi-turn tool-calling loop** inside `src/tools/agent.rs` (`run_http_agent_loop`) paired with optional local CLI delegation (`agy -p`, `openclaude -p`).
2. Auto-detect available backends in local-first order (`backend = "auto"`): explicit `agent.api_base_url` -> local **9Router** (`http://127.0.0.1:20128/v1`) -> local **Ollama** (`http://127.0.0.1:11434/v1`) -> `GEMINI_API_KEY` -> `OPENAI_API_KEY` -> `agy` CLI -> `openclaude` CLI.
3. Enforce profile boundaries and prevent infinite recursion at compile/runtime:
   - Read-only profiles (`Explore`, `Plan`, `code-reviewer`) may call only `Read`, `Glob`, `Grep`, `RepoMap`, `Skill`, `snip` (and use `agent.fast_model` when configured).
   - `general-purpose` adds `Write`, `Edit`, `Bash` and dispatches directly to leaf tool handlers — **never** back into `Agent` (avoiding both recursive runaway loops and unboxed async `Send` recursion).
4. Support `isolation = "worktree"` via `git worktree add -b laca-agent-<id8> .worktrees/laca-agent-<id8>` and auto-background after `sync_wait_ms` (default 38s, max 44s).

## Alternatives Considered

1. **Wait for Gemini Web to support MCP `sampling`**: Blocks the `Agent` tool indefinitely.
2. **CLI-only delegation (`agy`/`openclaude` subprocesses)**: Fails when neither CLI is installed, cannot enforce per-profile leaf tool permissions, and adds heavier process overhead than direct HTTP tool-calling against local 9Router/Ollama.

## Consequences

- **Positive**: Zero-config subagents whenever 9Router or Ollama is running locally, clean fallback to API keys or local CLIs, safe worktree isolation, and sub-60s async handoff.
- **Negative / Trade-offs**: Subagent token usage runs against the configured local/API backend rather than Gemini Web's subscription quota.
