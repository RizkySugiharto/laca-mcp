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
    } else {
        format!(
            "Local downstream MCP servers reachable via `ToolSearch`: {}.",
            downstream_servers.join(", ")
        )
    };

    format!(
        r#"Local agentic coding bridge (`laca`). Operates directly on the user's local machine across any directory.

Environment:
- OS: {os} ({arch})
- Starting session CWD: {default_cwd} (pass explicit absolute paths or `cwd` anywhere on disk; CWD & read history persist across turns)
- Default `Bash` shell: {shell_label} ({shell_hint})
- {downstream_note}

Tool-call budget discipline (CRITICAL for Gemini Web's per-turn tool limit):
- Never spend 1 call per file/search/edit when multiple operations are needed. Pack work into 1-3 calls per turn:
  1. `Batch(steps=[...], mode="auto", cwd=...)`: chain Read -> Edit -> Verify or run parallel reads/searches in ONE MCP call (up to 25 steps, <=48s cap).
  2. Native batch params: `Read(files=[...])`, `Grep(queries=[...])`, `Glob(patterns=[...])`, `Edit(edits=[...], verify_command=...)`, `Write(files=[...])`, `Bash(commands=[...], parallel=true)`, `Skill(skills=[...])`.
  3. Code-RAG discovery: start unfamiliar tasks with `RepoMap(path=..., query=..., include_snippets=true)` to inspect AST outlines, config manifests (`package.json`, `*.toml`, `*.yaml`), and context-enriched code windows in ONE call.
  4. Never poll `Monitor` in tight loops: `Monitor(action="poll", task_id=..., wait_ms=35000)` waits until process exit by default (`wait_for_exit=true`) and drains full compacted output in 1 call.
  5. Offload heavy multi-step edit -> build -> debug -> retry loops (>5 tool calls) to `Agent` (local subagent loop) with explicit `success_criteria`, `non_counting`, and `verification_checklist` so multi-turn iteration costs only 1 Gemini Web tool call.

Verification & hygiene:
- Always `Read` an existing file before `Edit`/`Write` (pack reads + edits inside one `Batch` or `Read(files=[...])` -> `Edit(edits=[...], verify_command=...)`).
- Large outputs automatically compress and spill to `snip_id`; inspect slices via `snip` (`read`, `search`, `summarize`, `note`) instead of re-running noisy commands.
- Use `ToolSearch` for downstream local MCP servers (disk-cached & pre-warmed; supports concurrent `calls=[...]`, `refresh_server`, and auto-promotes slow calls >45s such as `chrome-devtools-mcp` to `Monitor` `mcp-<id>` instead of timing out) or deferred built-ins (`builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`).
- Use `Skill` to load specialized local runbooks on demand (merges global skills with project-local `.agents/skills`).

{skill_catalog}"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        default_cwd = state.default_cwd.display(),
        shell_label = shell_info.label,
        shell_hint = shell_info.syntax_hint,
    )
}
