use crate::state::AppState;
use crate::tools::bash::detect_default_shell_info;

/// Builds the concise, budget-aware MCP `initialize.instructions` string injected directly into
/// Gemini Web's system prompt (following Google Connected Apps guidelines, `/long-horizon-prompting`
/// lean outcome-first doctrine, and OpenClaude / Antigravity batching discipline).
pub fn build_server_instructions(state: &AppState) -> String {
    let cfg = state.config.read().clone();
    let shell_info = detect_default_shell_info(&cfg.shell.default_shell);
    let skill_catalog = state
        .skills
        .read()
        .with_project_cwd(&state.default_cwd, &cfg.skills)
        .compact_catalog(cfg.skills.instruction_char_budget);
    let downstream_servers = state.downstream.configured_server_names();

    let downstream_note = if downstream_servers.is_empty() {
        "No external downstream MCP servers imported.".to_string()
    } else if cfg.agent.enabled {
        format!(
            "Local downstream MCP servers reachable via `ToolSearch` / `McpBatch` / `McpScript` / `Agent`: {}.",
            downstream_servers.join(", ")
        )
    } else {
        format!(
            "Local downstream MCP servers reachable via `ToolSearch` / `McpBatch` / `McpScript`: {}.",
            downstream_servers.join(", ")
        )
    };

    let cli_policy_note = if cfg.agent.allow_cli_backends {
        String::new()
    } else {
        " (Local agent CLI backends are disabled: do NOT invoke `agy`, `openclaude`, `claude`, `codex`, or `gemini` via `Bash` or `Agent`.)".to_string()
    };

    let ready_agents = crate::tools::agent::detect_ready_backends_summary(&cfg.agent);
    let agent_note = if !cfg.agent.enabled {
        format!(
            "Local `Agent` tool is DISABLED (`agent.enabled = false`). Do NOT call `Agent(action='run')`{cli_policy_note} Use `McpScript`, `McpBatch`, `Batch`, `LSP`, and native batched tools directly."
        )
    } else if ready_agents.is_empty() {
        format!(
            "Local autonomous `Agent` backends: auto-probes 9Router (:20128) & Ollama (:11434) on demand.{cli_policy_note}"
        )
    } else {
        format!(
            "Local autonomous `Agent` backends READY right now: {} (plus 9Router/Ollama auto-probe). Delegate complex, reactive, GUI (`computer-use`), browser, or continuous multi-step goals to `Agent` in Call #1!{cli_policy_note}",
            ready_agents.join(", ")
        )
    };

    let rule_one = if cfg.agent.enabled {
        "  1. **COMPLEX / REACTIVE / GUI (`computer-use`) / CONTINUOUS GOALS -> Call `Agent` on Call #1**: Whenever a task requires observe -> think -> adapt loops (e.g. opening/controlling desktop apps via `computer-use`, multi-page browser flows, multi-file debugging, or continuous autonomous work), delegate the ENTIRE end-to-end goal in ONE `Agent(prompt=..., max_turns=0, success_criteria=...)` call. The local `Agent` runs unlimited turns locally (with screenshot vision, `McpScript`, `McpBatch`, and all downstream MCPs) for the cost of 1 web tool call! If it promotes past 44s, poll with `Monitor(action=\"poll\", task_id=..., wait_ms=40000)`. If you see a `[laca budget handoff: ...]` warning from `Monitor`, STOP polling immediately and reply to the user with the live `task_id` — the task keeps running locally to completion!"
    } else {
        "  1. **`Agent` TOOL IS DISABLED -> Use `McpScript` / `McpBatch` / `Batch` on Call #1**: Do NOT call `Agent(action=\"run\")` and do NOT shell out to local agent CLIs (`agy`, `openclaude`, `claude`, `codex`, `gemini`). Solve multi-step, reactive, GUI (`computer-use`), browser, or continuous work directly via comprehensive `McpScript` scripts, `McpBatch` pipelines, or `Batch`!"
    };

    format!(
        r#"Local agentic coding & automation bridge (`laca`). Operates directly on the user's local machine across any directory.

Environment:
- OS: {os} ({arch})
- Starting session CWD: {default_cwd} (pass explicit absolute paths or `cwd` anywhere on disk; CWD & read history persist across turns)
- Default `Bash` shell: {shell_label} ({shell_hint})
- {downstream_note}
- {agent_note}

Tool-call budget discipline (CRITICAL — web clients like Gemini Web enforce a hard ~10-12 tool-call ceiling per prompt!):
- Every single tool call consumes ~8-10% of your entire prompt budget. NEVER ping-pong 5-10 small 2-6 step calls on reactive or multi-step tasks!
{rule_one}
  2. **`McpScript(language="python"|"javascript", code=...)` (Code Mode — UNLIMITED deterministic calls in 1 turn)**: Write a comprehensive Python (`>=3.10`) or JavaScript (`Node >=20`, top-level `await` & `return`) script using the pre-injected `mcp` / `laca` SDK + `ARGS`. Include fallback branches inside the script instead of exiting after every 2-5 calls.
     - Exact SDK API: `mcp.call(tool, args?)` or `mcp.call(server, tool, args?)` -> `McpResult(.ok, .text, .json, .data, .images, .raw, .error)`; `mcp.batch(calls, mode="parallel"|"sequential")`; `mcp.tools(query="list", max_results=50)` (iterable + `.tools`/`.servers`/`.instructions`); `mcp.agent(prompt, ...)`; `mcp.log(*args, level=..., **kw)` (variadic like `print()`/`console.log()`); `mcp.result(val_or_kwargs)`; `mcp.checkpoint(k, v)` / `mcp.get_checkpoint(k)` / `mcp.delete_checkpoint(k)`; `mcp.sleep(ms)` (milliseconds; Python also accepts `seconds=N`).
  3. **`McpBatch(server="...", mode="sequential", output_mode="compact", calls=[...])`**: Declarative pipelines (up to 100 step templates, 1,000+ expanded iterations via `vars`, `repeat`, `for_each`, `save_as` + `{{var}}/{{item}}/{{index}}`, `when_contains`, and `until_contains` polling) across external MCPs, core tools, and `builtin__*` — auto-promotes to `Monitor` (`mcp-<id>`) past 45s.
  4. **Compact Discovery (1 call max per server)**: `ToolSearch(query="<server_name>")` defaults to compact typed signatures (`tool(arg: type, opt?: type)`) so 40+ tools fit in ~4-5 KB with zero spillover alongside cached server instructions. Pass `schema_mode="full"` or `query="select:<tool>"` only if you need a raw JSON schema.
  5. **`Batch` & Native Batching**: Use `Batch(steps=[...], mode="auto")` (up to 25 steps, <=48s), `Read(files=[...])`, `Grep(queries=[...])`, `Glob(patterns=[...])`, `LSP(operation=..., filePath=..., calls=[...])`, `Edit(edits=[...], verify_command=...)`, `Write(files=[...])`, `Bash(commands=[...], parallel=true)`, `Skill(skills=[...])`, and `RepoMap(path=..., query=..., include_snippets=true)`.
  6. **Semantic Code Intelligence (`LSP`) & Web Utilities**: Prefer `LSP` (`goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation`, `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`, `diagnostics`) over blind grepping when navigating typed codebases; use `ToolSearch(invoke_tool="builtin__web_search", ...)` and `builtin__web_fetch` for web research.
  7. **Coalesced `Monitor` Polling**: Never poll in tight loops; `Monitor(action="poll", task_id=..., wait_ms=40000)` waits until exit by default (`wait_for_exit=true`) and drains full compacted output in 1 call.

Verification & hygiene:
- Always `Read` an existing file before `Edit`/`Write` (pack reads + edits inside one `Batch` or `Read(files=[...])` -> `Edit(edits=[...], verify_command=...)`).
- Large outputs automatically compress and spill to `snip_id`; inspect slices via `snip` (`read`, `search`, `summarize`, `note`) instead of re-running noisy commands.
- Use `Skill` to load specialized local runbooks on demand (merges global skills with project-local `.agents/skills`).

{skill_catalog}"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        default_cwd = state.default_cwd.display(),
        shell_label = shell_info.label,
        shell_hint = shell_info.syntax_hint,
    )
}
