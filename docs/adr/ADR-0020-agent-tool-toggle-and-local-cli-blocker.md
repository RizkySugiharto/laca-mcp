# ADR-0020: `Agent` Tool Enable/Disable Toggle and Local Agent CLI Blocker

- **Status**: Accepted
- **Date**: 2026-12-30
- **Primary Seams**: `src/config.rs`, `src/security.rs`, `src/tools/{agent,bash,monitor,mod}.rs`, `src/mcp/{mod,http,instructions}.rs`, `src/ui/mod.rs`, `src/main.rs`

## Context

When cloud web agents (Gemini Web, ChatGPT Web, Claude Web, Grok Web) connect to `laca`, two behaviors can defeat the purpose of using `laca` directly:

1. `Agent` can spawn local subagents (via HTTP backends or local CLI agents such as `agy`, `openclaude`, `claude`, `codex`, `gemini`).
2. Even if `Agent` is turned off, a web agent with `Bash` access can shell out directly to local agent CLIs (`agy -p ...`, `claude -p ...`, `npx @anthropic-ai/claude-code`, etc.).

Users want explicit control to disable `Agent` and guarantee that remote web agents never fall back to or invoke local agent CLIs.

## Decision

1. **Separate `[agent]` policy flags in `src/config.rs`**:
   - `enabled: bool` (default `true`, opt-out): gates `Agent` `action="run"` across every entry point (direct `tools/call`, `Batch`, `McpBatch`, `McpScript`, and nested `Agent`). `status`, `stop`, and `list` remain usable so in-flight background `agent-*` tasks can be inspected or cancelled cleanly.
   - `allow_cli_backends: bool` (default `false`, opt-in): blocks local agent CLIs (`agy`, `openclaude`, `claude`, `codex`, `gemini`, plus configurable `blocked_cli_binaries`) in both `Agent` backend resolution/auto-fallback and shell command-position checks.
   - `blocked_cli_binaries: Vec<String>` (default `[]`): user-configurable extra binary base names appended to the built-in 5.
2. **Command-position shell guardrail (`src/security.rs`)**:
   - Add `PathGuard::check_agent_cli_command(cmd, blocked_extra)` invoked by `Bash` (`src/tools/bash.rs`, which also covers `Edit.verify_command`) and `Monitor(action="start")` (`src/tools/monitor.rs`) when `!agent.allow_cli_backends`.
   - Parses shell segments respecting quotes, `;`, `|`, `||`, `&&`, `&`, newlines, subshells, wrapper launchers (`sudo`, `env`, `timeout`, `Start-Process`, `cmd /c`, `powershell -Command`, `bash -c`), full paths, Windows extensions (`.exe`/`.cmd`/`.bat`/`.ps1`), and package runners (`npx`, `bunx`, `pnpx`, `npm exec`, `pnpm dlx`, `yarn dlx`).
   - Harmless argument mentions (e.g., `git commit -m "fix claude bug"`, `rg agy src/`) are never blocked.
3. **Preserve the static 16-tool `tools/list` surface (Invariant #5)**:
   - Keep `capabilities.tools.listChanged = false` and all 16 tool definitions in `tools/list`.
   - Add `list_tool_definitions_for_config(trust, agent_enabled, allow_cli_backends)` so disabled state marks `Agent`'s description `[DISABLED ...]` and `allow_cli_backends = false` notes HTTP-only backends.
   - `build_server_instructions` stops recommending `Agent` when disabled (steering web clients directly to `McpScript`, `McpBatch`, `Batch`, `LSP`, and native batched tools) and never advertises CLI backends when blocked.
4. **Live control surfaces (no restart required)**:
   - Strict-loopback `POST /api/local/agent-policy` (`{ enabled?, allow_cli_backends? }`) persists `config.toml` atomically and records an `agent.policy` audit event.
   - `/api/local/status` and `/api/local/tools` expose live `agent_enabled`, `allow_cli_backends`, and `blocked_cli_binaries*` fields (`Agent` tool row reports `state: "disabled"` when off).
   - Dashboard UI (`src/ui/mod.rs`) exposes toggles inside the `LACA (This Server)` card, the `Tools` tab policy strip, and an inline `Enable`/`Disable` button on the `Agent` row.
   - CLI subcommand `laca agent status | enable | disable | allow-cli | block-cli` (`src/main.rs`).
   - Toggling `agent.enabled = false` leaves already-running background `agent-*` tasks running to completion or manual stop.

## Consequences

- **Positive**: By default, remote web clients can never secretly delegate work to local agent CLIs (`agy`, `openclaude`, `claude`, `codex`, `gemini`), while HTTP backends (9Router, Ollama, API keys) continue working unless `agent.enabled` is turned off. Existing web client tool schemas remain stable without breaking Invariant #5.
- **Trade-off**: Users who intentionally want `Agent` to call local `agy` or `openclaude` CLIs must explicitly opt in once via the dashboard toggle, `laca agent allow-cli`, or `[agent] allow_cli_backends = true`.
