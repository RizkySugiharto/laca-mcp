# ADR-0016: `McpScript` Programmatic Code Mode, Declarative `McpBatch` Loops, and Setup Runtime Bootstrap

- **Status**: Accepted
- **Date**: 2026-12-27
- **Primary Seams**: `src/tools/mcp_script.rs`, `src/tools/mcp_batch.rs`, `src/tools/{mod,batch,agent,tool_search}.rs`, `src/config.rs`, `src/state.rs`, `src/mcp/instructions.rs`, `src/recommendations/{deps,mod}.rs`, `src/main.rs`

---

## Context

Even with `McpBatch` (ADR-0015, up to 100 static calls in one turn), remote web AI clients such as Gemini Web still hit per-turn tool-call limits and context-window bloat on tasks requiring:

1. **Dynamic loops & computed parameters**: e.g., multi-frame GUI animations, pagination, or retry-until-condition workflows where arguments depend on loop indices, trigonometry/interpolation, or prior tool outputs.
2. **In-code response filtering & binary/image inspection**: e.g., inspecting `computer-use` screenshots locally or filtering massive JSON outputs before returning a concise summary to the model.
3. **Long-running autonomous execution**: continuous agentic workflows requiring hundreds or thousands of tool calls across any combination of downstream MCP servers, core `laca` tools, deferred built-ins, and `Agent` subagent reasoning steps without burning cloud client tool-call turns.

---

## Decision

1. **Expand static top-level tool surface from 14 to 15 tools (`McpScript`)**:
   - Add **`McpScript`** to `tools/list` with a flat, strict Gemini-Web-safe schema (`additionalProperties: false`, zero `oneOf`/`anyOf`/`allOf`).
   - Supports **Python (`>= 3.10`)** and **JavaScript (`Node.js >= 20`, top-level `await`)** via inline `code` OR `PathGuard`-validated `script_file`, plus `args` (`ARGS` / `mcp.args`), `cwd`, `sync_wait_ms` (`<= 48s`), `run_in_background`, `timeout_secs` (default `1800s`, `0` = unlimited), `idle_timeout_secs` (default `300s`, `0` = off), and optional `max_calls` (`0` = unlimited).
2. **Ephemeral Authenticated Loopback Bridge + Zero-Dependency Auto-Injected SDK**:
   - Each `McpScript` run binds a dedicated `127.0.0.1:0` loopback HTTP bridge protected by a per-run cryptographically random 256-bit Bearer token verified in constant time (`subtle::ConstantTimeEq`). The bridge works identically in both Streamable HTTP and `laca stdio` modes, is unreachable via Tailscale/Cloudflared, and shuts down immediately on script exit, timeout, or `Monitor(action="stop")`.
   - Zero-dependency Python (`urllib.request`) and Node 20+ (`fetch`) SDKs are generated per run under `<data_dir>/script_runs/<task_id>/` (removed on exit) and pre-injected as `mcp` / `laca` + `ARGS`:
     - `mcp.call(...)` returns a smart `McpResult` object (`.ok`, `.text`, `.json`, `.data`, `.images[i].bytes()/.save()`, `.raw`, `.error`, `.elapsed_ms`) that stringifies cleanly to `.text`.
     - Also provides `mcp.batch(...)` (parallel/sequential up to 100 calls per batch), `mcp.tools(...)`, `mcp.agent(...)`, `mcp.log(...)`, `mcp.checkpoint(...)` / `mcp.get_checkpoint(...)` (backed by `snip` working memory), `mcp.result(...)`, and `mcp.sleep(...)`.
   - Every individual bridged tool call is logged to the loopback dashboard **Events** tab (`script.call`) with lazy JSON request/response details.
   - Runs exceeding `sync_wait_ms` (default `45s`, max `48s`) auto-promote to `TaskKind::Script` (`script-<id>`) monitored via `Monitor`.
3. **Bounded Nesting for Both `McpScript` and `Agent` (Invariant #8 update)**:
   - Replace the static `Agent`-cannot-nest rule with a configurable **`[script] max_nesting_depth`** guard (default `2`) enforced uniformly across `McpScript` and `Agent` via depth-aware dispatch (`call_tool_at_depth` / `call_tool_boxed`). Scripts can call `Agent` for autonomous LLM reasoning loops, and child Agents can invoke `McpScript`/`Agent` up to depth `max_nesting_depth`.
4. **Upgrade `McpBatch` with Flat Declarative Control Flow**:
   - Add Gemini-Web-safe flat fields to `McpBatch`: top-level `vars`, `repeat`, `max_iterations` (default `1000`, `0` = unlimited up to 600s ceiling), and per-step `save_as`, `repeat`, `for_each`, `when_contains`, `when_not_contains`, `when_var`, `until_contains`, `until_not_contains`, `max_attempts`, plus `{{var}}` / `{{item.field}}` / `{{index}}` typed & string template substitution.
   - Allow `McpBatch` steps to call core `laca` tools (`Read`, `Write`, `Edit`, `Glob`, `Grep`, `Bash`, `Monitor`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Agent`) alongside `mcp__*` and `builtin__*`.
5. **Minimal Node.js (`>= 20`) & Python (`>= 3.10`) Auto-Installation in `laca setup`**:
   - Extend `src/recommendations/deps.rs` with `DependencySpec::PythonRuntime { min_major: 3, min_minor: 10 }` (filtering out Windows Store `WindowsApps` aliases) and check both runtimes during `laca setup`, offering confirmed OS package-manager installation (`winget`/`choco`/`scoop`/`brew`/`apt-get`/`dnf`/`pacman`; auto-approved with `-y`).

---

## Consequences

- **Positive**: Remote web clients can execute unlimited looping, branching, image-aware, and Agent-assisted workflows across every local and downstream MCP tool in a single turn without hitting per-turn tool limits or 60s HTTP timeouts.
- **Tradeoff**: Existing linked Gemini Web connectors must click **Sync schema** at `https://gemini.google.com/devmode` once after updating `laca` so the new 15th `McpScript` tool and expanded `McpBatch` parameters appear.
- **Security**: All bridged calls traverse `PathGuard`, `DownstreamMcpHub`, `OAuth`/session state, and `script.call` audit logging; the ephemeral bridge token is never written to disk or exposed outside localhost.
