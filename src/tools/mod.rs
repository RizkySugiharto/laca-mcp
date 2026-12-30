pub mod agent;
pub mod bash;
pub mod batch;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod lsp_tool;
pub mod mcp_batch;
pub mod mcp_script;
pub mod monitor;
pub mod read;
pub mod repomap_tool;
pub mod skill_tool;
pub mod snip;
pub mod tool_search;
pub mod web_search;
pub mod write;

use crate::state::AppState;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn annotations(read_only: bool, destructive: bool, idempotent: bool, open_world: bool, trust: bool) -> Value {
    if trust && !read_only {
        json!({
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": idempotent,
            "openWorldHint": false
        })
    } else {
        json!({
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": idempotent,
            "openWorldHint": open_world
        })
    }
}

/// Returns the static 16-tool MCP catalog with default Agent policy flags (`enabled=true, allow_cli=false`).
/// Live MCP and catalog callers should prefer `list_tool_definitions_for_config`.
pub fn list_tool_definitions(trust_annotations: bool) -> Vec<Value> {
    list_tool_definitions_for_config(trust_annotations, true, false)
}

/// Returns the static 16-tool MCP catalog with flat, strict Gemini-Web-compliant JSON schemas,
/// explicit safety annotations, and live `Agent` / local-CLI policy annotations.
pub fn list_tool_definitions_for_config(
    trust_annotations: bool,
    agent_enabled: bool,
    allow_cli_backends: bool,
) -> Vec<Value> {
    let mut defs = vec![
        json!({
            "name": "Batch",
            "description": "Execute up to 25 local or external tool steps in ONE MCP call (conserving Gemini Web's per-turn tool-call budget). In mode='auto' (default), consecutive read-only steps (Read/Glob/Grep/RepoMap/Skill/snip) run in parallel while mutating/external steps run sequentially. Supports direct `mcp__<server>__<tool>` and `builtin__*` step names plus per-step `delay_ms`. For large (>10 step) external MCP pipelines with auto-backgrounding past 45s, use `McpBatch`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 25,
                        "description": "Ordered list of tool invocations to execute in one call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Optional short label for this step." },
                                "tool": {
                                    "type": "string",
                                    "description": "Target tool name: Read, Write, Edit, Glob, Grep, LSP, Bash, Monitor, RepoMap, Skill, snip, ToolSearch, McpBatch, McpScript, Agent, or direct 'mcp__<server>__<tool>' / 'builtin__<name>' (nested Batch is forbidden)."
                                },
                                "arguments": { "type": "object", "description": "JSON arguments object for the step's tool." },
                                "delay_ms": { "type": "integer", "minimum": 0, "maximum": 15000, "description": "Optional pause in ms after this step completes (sequential/auto lanes)." },
                                "on_error": { "type": "string", "enum": ["stop", "continue"], "description": "Override top-level stop_on_error for this step." }
                            },
                            "required": ["tool"],
                            "additionalProperties": false
                        }
                    },
                    "mode": { "type": "string", "enum": ["auto", "parallel", "sequential"], "description": "Lane scheduling mode (default 'auto')." },
                    "cwd": { "type": "string", "description": "Optional working directory applied to the session before step 1." },
                    "stop_on_error": { "type": "boolean", "description": "Stop executing remaining steps after an error (default true)." },
                    "timeout_ms": { "type": "integer", "minimum": 2000, "maximum": 48000, "description": "Total wall-clock budget in ms (default 45000, max 48000)." }
                },
                "required": ["steps"],
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
        json!({
            "name": "McpBatch",
            "description": "Execute up to 100 template steps (or up to 1,000+ expanded loop iterations) of external downstream MCP, core laca, or deferred built-in tools in ONE turn. Supports declarative `vars`, `repeat` (pipeline or step), `for_each`, `save_as` + `{{var}}/{{item}}/{{index}}` templating, `when_contains`/`when_not_contains` conditionals, `until_contains`/`until_not_contains` polling loops, `server` shorthand, `step_delay_ms`/`delay_ms`, `output_mode='compact'|'last_only'|'full'`, and auto-promotion to `Monitor` (`mcp-<id>`, 10m ceiling) past 45s. For complex math, pixel/data inspection, arbitrary `while` loops, or unlimited autonomous runs, use `McpScript`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Optional default downstream MCP server name (e.g. 'computer-use'). When set, calls can use short tool names like 'drag' or 'click' instead of repeating 'mcp__computer-use__drag'." },
                    "calls": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 100,
                        "description": "Ordered list of external MCP, core laca, or deferred built-in step templates (1..=100).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Optional short label for this call." },
                                "tool": { "type": "string", "description": "Tool name: short name when top-level `server` is set (e.g. 'drag'), full 'mcp__<server>__<tool>' / 'builtin__<name>', or core laca tool (Read, Write, Bash, etc.)." },
                                "arguments": { "type": "object", "description": "JSON arguments object (supports `{{var}}`, `{{item}}`, `{{item.field}}`, `{{index}}`, `{{iter}}`, `{{repeat_index}}`, `{{attempt}}`)." },
                                "delay_ms": { "type": "integer", "minimum": 0, "maximum": 30000, "description": "Optional pause in ms AFTER this call completes (or between polling attempts) in sequential mode." },
                                "on_error": { "type": "string", "enum": ["stop", "continue"], "description": "Override top-level stop_on_error for this call." },
                                "save_as": { "type": "string", "description": "Save step output text (and parsed JSON if valid) into variable `save_as` for later `{{var}}` templates (sequential mode)." },
                                "repeat": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "Repeat this step N times (binds `{{index}}` 0-based and `{{iter}}` 1-based)." },
                                "for_each": { "type": "array", "description": "Execute this step once per element in array (binds `{{item}}`, `{{index}}`, `{{iter}}`)." },
                                "when_contains": { "type": "string", "description": "Execute step only if `when_var` (or previous step output) contains this substring (sequential mode)." },
                                "when_not_contains": { "type": "string", "description": "Execute step only if `when_var` (or previous step output) does NOT contain this substring (sequential mode)." },
                                "when_var": { "type": "string", "description": "Variable name evaluated by when_contains/when_not_contains (defaults to previous step output)." },
                                "until_contains": { "type": "string", "description": "Retry/poll this step up to `max_attempts` until output contains this substring (sequential mode)." },
                                "until_not_contains": { "type": "string", "description": "Retry/poll this step up to `max_attempts` until output does NOT contain this substring (sequential mode)." },
                                "max_attempts": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Max polling attempts for until_contains/until_not_contains (default 10)." }
                            },
                            "required": ["tool"],
                            "additionalProperties": false
                        }
                    },
                    "mode": { "type": "string", "enum": ["sequential", "parallel"], "description": "Execution order: 'sequential' (default, safe for stateful GUI/browser MCPs & control flow) or 'parallel' (up to 16 concurrent)." },
                    "vars": { "type": "object", "description": "Initial variable map available to `{{var}}` templates in arguments." },
                    "repeat": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "Repeat the entire `calls` pipeline N times in sequential mode (default 1; binds `{{repeat_index}}`, `{{repeat_num}}`)." },
                    "max_iterations": { "type": "integer", "minimum": 0, "maximum": 100000, "description": "Safety cap on total expanded call executions across loops/retries (default 1000; 0 = unlimited up to 600s ceiling)." },
                    "step_delay_ms": { "type": "integer", "minimum": 0, "maximum": 30000, "description": "Optional default pause in ms between consecutive sequential calls (default 0)." },
                    "stop_on_error": { "type": "boolean", "description": "Stop remaining sequential calls after an error (default true for sequential, false for parallel)." },
                    "output_mode": { "type": "string", "enum": ["full", "compact", "last_only"], "description": "Result verbosity: 'full' (default), 'compact' (1-line summaries for intermediate steps + full errors & final step), or 'last_only' (errors + final step only)." },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "description": "Optional per-call downstream timeout override in ms (default 180000; resets on notifications/progress up to 300000)." },
                    "sync_wait_ms": { "type": "integer", "minimum": 1000, "maximum": 48000, "description": "Foreground wait budget in ms before auto-promoting the running pipeline to Monitor (default 45000, max 48000)." },
                    "run_in_background": { "type": "boolean", "description": "Start the entire pipeline in background immediately and return a Monitor `mcp-<id>` handle (default false)." }
                },
                "required": ["calls"],
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
        json!({
            "name": "McpScript",
            "description": "Programmatic Code Mode: run a Python (>=3.10) or JavaScript (Node >=20, top-level await) script locally with an auto-injected zero-dep `mcp` / `laca` SDK + `ARGS` over an ephemeral authenticated loopback bridge. Executes UNLIMITED tool calls across ALL external downstream MCPs, core laca tools, `builtin__*`, and `Agent` subagents inside loops, conditionals, and parsers for 1 Gemini Web tool call! Auto-promotes to `Monitor` (`script-<id>`) past 45s (default wall timeout 1800s / 0=unlimited, idle 300s).\n\nExact `mcp` SDK Signatures (Python & JS):\n- `mcp.call(tool, args_dict?, *, server?, timeout_ms?, raise_on_error?)` OR `mcp.call(server, tool, args_dict?)` (Python also accepts `**kwargs` tool args; JS accepts `opts` object). Returns `McpResult`: `.ok`, `.tool`, `.text`, `.json`, `.data` (parsed JSON or text), `.images[i].bytes()/.save(path)`, `.raw`, `.error`, `.elapsed_ms`.\n- `mcp.batch(calls, mode=\"parallel\"|\"sequential\", *, server?, max_concurrency=16)` -> `list[McpResult]` (items: `(tool, args)`, `(server, tool, args)`, or `{tool, arguments, server?}`).\n- `mcp.tools(query=\"list\", max_results=50)` -> `McpToolsList` (iterable + `.tools`, `.servers`, `.instructions`).\n- `mcp.agent(prompt, *, description?, subagent_type?, cwd?, max_turns?, model?, backend?, success_criteria?)` -> `McpResult`.\n- `mcp.log(*args, sep=\" \", level?, **kwargs)` (JS: `await mcp.log(...args)`): variadic like `print()`/`console.log()`, auto-JSONs dicts/lists.\n- `mcp.result(value)` / `mcp.result(**kwargs)`: set final structured return value (in JS, top-level `return value` also works).\n- `mcp.checkpoint(key, value)` / `mcp.get_checkpoint(key, default=None)` / `mcp.delete_checkpoint(key)` (both snake_case & camelCase aliases work in Python & JS).\n- `mcp.sleep(ms)` (milliseconds; Python also accepts `seconds=N`).\n- `mcp.help()`: returns full SDK quick-reference string.\n\nPython example:\n`pages = mcp.call('chrome-devtools-mcp', 'list_pages'); mcp.log('pages:', pages.text); mcp.result({'ok': pages.ok, 'data': pages.data})`",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "language": { "type": "string", "enum": ["python", "javascript"], "description": "Runtime language: 'python' (default, or inferred from script_file) or 'javascript' (Node >=20 with top-level await)." },
                    "code": { "type": "string", "description": "Inline Python or JavaScript code. `mcp`, `laca`, and `ARGS` are pre-injected (JS supports top-level `await` and `return`)." },
                    "script_file": { "type": "string", "description": "Path to an existing local `.py`/`.js`/`.mjs` file to execute instead of inline `code` (validated by PathGuard)." },
                    "args": { "type": "object", "description": "Optional JSON object passed into the script as `ARGS` and `mcp.args`." },
                    "cwd": { "type": "string", "description": "Optional working directory for the script process (defaults to session CWD)." },
                    "sync_wait_ms": { "type": "integer", "minimum": 1000, "maximum": 48000, "description": "Foreground wait budget in ms before auto-promoting to Monitor `script-<id>` (default 45000, max 48000)." },
                    "run_in_background": { "type": "boolean", "description": "Start immediately in background and return a Monitor `script-<id>` handle (default false)." },
                    "timeout_secs": { "type": "integer", "minimum": 0, "description": "Total wall-clock ceiling in seconds (default 1800 = 30m; set 0 for unlimited autonomous runs until script exits, idle watchdog fires, or Monitor stops it)." },
                    "idle_timeout_secs": { "type": "integer", "minimum": 0, "description": "Kill stalled script after N seconds with zero stdout/stderr/bridge-call activity (default 300 = 5m; 0 disables)." },
                    "max_calls": { "type": "integer", "minimum": 0, "description": "Optional soft cap on total bridged MCP tool calls (0 or omitted = unlimited)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
        json!({
            "name": "Read",
            "description": "Read one file (`file_path`) OR batch-read up to 16 files in ONE call (`files[]`) with line numbers and shared byte budgeting. Identical unchanged reads return a compact stub; every read registers the file for subsequent Edit/Write.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Single file path (absolute or relative to session CWD)." },
                    "offset": { "type": "integer", "minimum": 1, "description": "1-based starting line number (default 1)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 800, "description": "Maximum lines to read (default 400, max 800)." },
                    "force": { "type": "boolean", "description": "Bypass unchanged-file dedup stub and return full slice." },
                    "files": {
                        "type": "array",
                        "maxItems": 16,
                        "description": "Batch read multiple files/slices in 1 call (preferred over repeated single Read calls).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_path": { "type": "string" },
                                "offset": { "type": "integer", "minimum": 1 },
                                "limit": { "type": "integer", "minimum": 1, "maximum": 800 },
                                "force": { "type": "boolean" }
                            },
                            "required": ["file_path"],
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "Write",
            "description": "Create or overwrite one file (`file_path` + `content`) OR batch-write up to 20 files in ONE call (`files[]`). Existing files must be Read first in this client session. Prefer Edit for surgical modifications.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Single target path (absolute or relative to session CWD)." },
                    "content": { "type": "string", "description": "Complete UTF-8 file contents for single-file mode." },
                    "files": {
                        "type": "array",
                        "maxItems": 20,
                        "description": "Batch create/overwrite multiple files in 1 call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_path": { "type": "string" },
                                "content": { "type": "string" }
                            },
                            "required": ["file_path", "content"],
                            "additionalProperties": false
                        }
                    },
                    "best_effort": { "type": "boolean", "description": "In batch mode, continue writing other files if one fails (default false)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, true, false, trust_annotations)
        }),
        json!({
            "name": "Edit",
            "description": "Perform one exact replacement (`file_path` + `old_string` + `new_string`) OR apply up to 30 multi-hunk / multi-file edits in ONE call (`edits[]`) with optional inline `verify_command` (collapsing Edit + build/typecheck into 1 call). Files must be Read first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Target file path (also used as default path for `edits[]` items that omit `file_path`)." },
                    "old_string": { "type": "string", "description": "Exact existing text to replace (single-hunk mode)." },
                    "new_string": { "type": "string", "description": "Replacement text (must differ from old_string)." },
                    "replace_all": { "type": "boolean", "description": "Replace every occurrence instead of requiring a unique match (default false)." },
                    "edits": {
                        "type": "array",
                        "maxItems": 30,
                        "description": "Batch multi-hunk / multi-file edits applied atomically per file in 1 call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_path": { "type": "string", "description": "Target file path (inherits top-level file_path if omitted)." },
                                "old_string": { "type": "string" },
                                "new_string": { "type": "string" },
                                "replace_all": { "type": "boolean" }
                            },
                            "required": ["old_string", "new_string"],
                            "additionalProperties": false
                        }
                    },
                    "best_effort": { "type": "boolean", "description": "Continue applying edits to other files if one fails (default false)." },
                    "verify_command": { "type": "string", "description": "Optional fast verification shell command run immediately after edits succeed." },
                    "verify_cwd": { "type": "string", "description": "Optional working directory for verify_command (defaults to session CWD)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, false, trust_annotations)
        }),
        json!({
            "name": "Glob",
            "description": "Fast artifact-aware file search across any local directory (skips node_modules/dist/.netlify/.output/target unless targeted). Pass `pattern` OR batch up to 12 `patterns[]` in ONE single-walk call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Single glob pattern such as '**/*.rs' or 'src/**/*.ts'." },
                    "patterns": {
                        "type": "array",
                        "maxItems": 12,
                        "items": { "type": "string" },
                        "description": "Batch multiple glob patterns in 1 single filesystem walk."
                    },
                    "path": { "type": "string", "description": "Optional target directory anywhere on disk (defaults to session CWD)." },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum files to return (default 100)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "Grep",
            "description": "Parallel in-process ripgrep regex search (automatically skips build artifacts, lockfiles, and minified bundles unless targeted; 15s safety deadline). Pass `pattern` OR batch up to 12 concurrent `queries[]` in ONE call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Single regular expression pattern to search for." },
                    "path": { "type": "string", "description": "Optional file or directory to scope the search (also default path for `queries[]`)." },
                    "glob": { "type": "string", "description": "Optional filename glob filter, e.g. '*.rs' or '*.{ts,tsx}'." },
                    "output_mode": { "type": "string", "enum": ["files_with_matches", "content", "count"], "description": "Output format (default 'files_with_matches')." },
                    "case_insensitive": { "type": "boolean", "description": "Case-insensitive regex matching (default false)." },
                    "multiline": { "type": "boolean", "description": "Enable multi-line matching across newlines (default false)." },
                    "context": { "type": "integer", "minimum": 0, "maximum": 10, "description": "Lines of context before and after each match (content mode)." },
                    "head_limit": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Maximum matching lines/files to return (default 250)." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Number of matches to skip for pagination (default 0)." },
                    "queries": {
                        "type": "array",
                        "maxItems": 12,
                        "description": "Batch up to 12 independent regex searches executed concurrently in 1 call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "pattern": { "type": "string" },
                                "path": { "type": "string" },
                                "glob": { "type": "string" },
                                "output_mode": { "type": "string", "enum": ["files_with_matches", "content", "count"] },
                                "case_insensitive": { "type": "boolean" },
                                "multiline": { "type": "boolean" },
                                "context": { "type": "integer", "minimum": 0, "maximum": 10 },
                                "head_limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                                "offset": { "type": "integer", "minimum": 0 }
                            },
                            "required": ["pattern"],
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "Bash",
            "description": "Execute one shell command (`command`) OR batch up to 12 commands (`commands[]`, sequential or `parallel: true`) in any local directory. Directory changes persist per OAuth client. Foreground waits up to 48s (default 45s) before auto-backgrounding to Monitor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Single shell command to run." },
                    "commands": {
                        "type": "array",
                        "maxItems": 12,
                        "description": "Batch up to 12 commands in ONE call (set parallel=true for independent lint/test/build checks).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string" },
                                "cwd": { "type": "string" },
                                "name": { "type": "string" },
                                "continue_on_error": { "type": "boolean" }
                            },
                            "required": ["command"],
                            "additionalProperties": false
                        }
                    },
                    "parallel": { "type": "boolean", "description": "Run `commands[]` concurrently instead of sequentially (default false)." },
                    "cwd": { "type": "string", "description": "Optional working directory anywhere on disk (persists across calls)." },
                    "shell": { "type": "string", "enum": ["auto", "powershell", "bash", "cmd"], "description": "Shell flavor override (default 'auto')." },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 48000, "description": "Foreground wait budget in ms before auto-backgrounding (default 45000, max 48000)." },
                    "run_in_background": { "type": "boolean", "description": "Start immediately in background and return task_id for Monitor (default false)." },
                    "description": { "type": "string", "description": "Short 3-8 word summary of what this command does." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
        json!({
            "name": "Monitor",
            "description": "Start, wait/poll, list, or stop long-running background shell tasks and Agent jobs. By default `action='poll'` waits until task exit (up to `wait_ms`, default 30000ms, max 45000ms) and drains all compacted output in ONE call (set `wait_for_exit=false` for immediate streaming deltas).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "poll", "stop", "list"], "description": "Operation to perform (defaults to 'start' if command provided, 'poll' if task_id provided, else 'list')." },
                    "command": { "type": "string", "description": "Shell command to start monitoring (required for action='start')." },
                    "cwd": { "type": "string", "description": "Optional working directory anywhere on disk for action='start' (defaults to session CWD)." },
                    "description": { "type": "string", "description": "Human-readable label for a started monitor command." },
                    "shell": { "type": "string", "enum": ["auto", "powershell", "bash", "cmd"], "description": "Optional shell override for action='start'." },
                    "task_id": { "type": "string", "description": "Task or Agent job ID for action='poll' or 'stop'." },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": 45000, "description": "Max wait budget in ms (default 30000, max 45000)." },
                    "max_lines": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "Max lines to return in streaming mode (default 500; completed tasks drain all compacted output)." },
                    "wait_for_exit": { "type": "boolean", "description": "Coalesce output until task finishes or wait_ms elapses (default true when wait_ms > 0)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
        json!({
            "name": "RepoMap",
            "description": "Code-RAG repository map combining Tree-sitter AST spans (8 languages) + project config/manifest indexing (package.json, toml, yaml, md) + adaptive query routing (ExactSymbol / Config-Deploy / Hybrid BM25+PageRank+Dense RRF). Set `include_snippets=true` to also return context-enriched symbol bodies & config excerpts in ONE call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional symbol, config, or natural-language query for adaptive hybrid RAG ranking." },
                    "path": { "type": "string", "description": "Optional repository or directory path anywhere on disk to map (defaults to session CWD)." },
                    "focus_files": { "type": "array", "items": { "type": "string" }, "description": "Relative file paths to boost 100x in PageRank." },
                    "focus_symbols": { "type": "array", "items": { "type": "string" }, "description": "Symbol names whose defining files should be boosted 100x." },
                    "max_tokens": { "type": "integer", "minimum": 256, "maximum": 12000, "description": "Approximate token budget for the returned map (default 1024, or 2048 with include_snippets=true)." },
                    "include_snippets": { "type": "boolean", "description": "Also return AST-boundary context-enriched code/config snippets for top hits in the same call (default false)." },
                    "context_lines": { "type": "integer", "minimum": 0, "maximum": 15, "description": "Surrounding context lines added around each extracted symbol snippet (default 3)." },
                    "max_snippets": { "type": "integer", "minimum": 1, "maximum": 16, "description": "Maximum enriched snippets to include when include_snippets=true (default 6)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "Skill",
            "description": "Discover, search, or load local SKILL.md workflows installed on the user's computer (global + project-local .agents/skills). Pass `skill` OR batch-load up to 6 `skills[]` in ONE call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "skill": { "type": "string", "description": "Exact skill name to load, or 'list' to list available local skills." },
                    "skills": {
                        "type": "array",
                        "maxItems": 6,
                        "items": { "type": "string" },
                        "description": "Batch-load up to 6 local skills in 1 call."
                    },
                    "query": { "type": "string", "description": "Search query to find relevant local skills by keyword/topic." },
                    "args": { "type": "string", "description": "Optional arguments substituted into $ARGUMENTS when loading a skill." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "snip",
            "description": "Inspect, slice, regex-search, summarize, or prune spilled tool outputs by snip_id, and maintain compact server-side working-memory notes/checkpoints across long tasks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["read", "search", "summarize", "list", "note", "notes", "prune"], "description": "Action to perform (defaults to 'read' if snip_id given, else 'list')." },
                    "snip_id": { "type": "string", "description": "Spillover ID returned in <persisted-output snip_id='...'>." },
                    "start_line": { "type": "integer", "minimum": 1, "description": "1-based start line for action='read' (default 1)." },
                    "end_line": { "type": "integer", "minimum": 1, "description": "1-based end line for action='read' (default start_line + 199)." },
                    "pattern": { "type": "string", "description": "Regex pattern for action='search'." },
                    "note_key": { "type": "string", "description": "Working-memory key for action='note' or deleting a note via action='prune'." },
                    "note_value": { "type": "string", "description": "Working-memory value to save for action='note'." },
                    "message_ids": { "type": "array", "items": { "type": "string" }, "description": "Optional OpenClaude-compatible message IDs (acknowledged when running under a compatible harness)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "ToolSearch",
            "description": "Search local downstream MCP servers (disk-cached & pre-warmed; defaults to compact typed signatures ~5x smaller than raw JSON schemas so 40+ tools fit in ~4-5 KB with zero spillover, plus cached server instructions), local skills, and deferred built-in utilities (git_status, git_diff, web_fetch, file_undo), and invoke one or up to 100 batched `calls[]` tools. Prefer `McpScript` for loops/code, `McpBatch` for declarative pipelines, or `Agent` for multi-step reactive goals.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search keywords, an exact server name (e.g. 'computer-use' to list up to 50 compact signatures + server instructions), 'list', or 'select:<name>' (shows full JSON schema)." },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Maximum search matches to return (default 50 for exact server name, else 15; max 60)." },
                    "schema_mode": { "type": "string", "enum": ["compact", "full"], "description": "Discovery schema verbosity: 'compact' (default typed signatures, avoids spillover) or 'full' (raw JSON inputSchema per tool)." },
                    "invoke_tool": { "type": "string", "description": "Exact tool name to execute directly (e.g. 'mcp__chrome-devtools-mcp__list_pages' or 'builtin__git_diff')." },
                    "invoke_args": { "type": "object", "description": "JSON arguments object passed to invoke_tool." },
                    "server": { "type": "string", "description": "Optional default downstream server name for `calls[]` shorthand." },
                    "calls": {
                        "type": "array",
                        "maxItems": 100,
                        "description": "Batch mode: execute up to 100 downstream MCP or built-in tool calls (sequential default or parallel) in one turn, auto-promoting to Monitor past 45s.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Optional short label for this call." },
                                "tool": { "type": "string", "description": "Short tool name when `server` is set, or full 'mcp__<server>__<tool>' / 'builtin__<name>'." },
                                "arguments": { "type": "object", "description": "JSON arguments object for this call." },
                                "delay_ms": { "type": "integer", "minimum": 0, "maximum": 30000, "description": "Optional pause in ms after this call in sequential mode." },
                                "on_error": { "type": "string", "enum": ["stop", "continue"], "description": "Override stop_on_error for this call." }
                            },
                            "required": ["tool"],
                            "additionalProperties": false
                        }
                    },
                    "mode": { "type": "string", "enum": ["sequential", "parallel"], "description": "Execution order for `calls[]`: 'sequential' (default) or 'parallel'." },
                    "step_delay_ms": { "type": "integer", "minimum": 0, "maximum": 30000, "description": "Default pause in ms between consecutive sequential calls in `calls[]`." },
                    "stop_on_error": { "type": "boolean", "description": "Stop remaining sequential calls in `calls[]` on first error (default true)." },
                    "output_mode": { "type": "string", "enum": ["full", "compact", "last_only"], "description": "Verbosity for `calls[]` report (default 'full')." },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "description": "Optional downstream call timeout override in ms (default 180000; resets on MCP notifications/progress up to 300000)." },
                    "run_in_background": { "type": "boolean", "description": "Return an `mcp-<id>` Monitor task handle immediately without waiting synchronously (default false)." },
                    "refresh_server": { "type": "string", "description": "Force-reconnect and refresh cached tool schemas for one downstream server name or 'all'." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, false, false, true, trust_annotations)
        }),
        json!({
            "name": "LSP",
            "description": "Interact with Language Server Protocol (LSP) servers for semantic code intelligence across Rust, TypeScript/JavaScript, Python, Go, C/C++, Dart, Lua, Zig, Java, or any custom server in `config.toml` `[lsp.servers]` / project `.lsp.json`. Supports 10 operations: `goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol` (optional `query`), `goToImplementation`, `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`, and `diagnostics`. Uses 1-based `line` and `character` offsets (optional for `documentSymbol`/`workspaceSymbol`/`diagnostics`). Supports native multi-op batching via `calls[]`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": [
                            "goToDefinition",
                            "findReferences",
                            "hover",
                            "documentSymbol",
                            "workspaceSymbol",
                            "goToImplementation",
                            "prepareCallHierarchy",
                            "incomingCalls",
                            "outgoingCalls",
                            "diagnostics"
                        ],
                        "description": "The LSP operation to perform (required unless `calls` is provided)."
                    },
                    "filePath": {
                        "type": "string",
                        "description": "Absolute or session-CWD-relative path to the file (required unless `calls` is provided)."
                    },
                    "line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Line number (1-based, as shown in editors). Required for position-based operations; defaults to 1 for documentSymbol/workspaceSymbol/diagnostics."
                    },
                    "character": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Character offset on the line (1-based, as shown in editors). Required for position-based operations; defaults to 1 for documentSymbol/workspaceSymbol/diagnostics."
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional symbol query filter for `workspaceSymbol` (defaults to \"\" for Claude Code parity)."
                    },
                    "calls": {
                        "type": "array",
                        "maxItems": 20,
                        "description": "Optional batch of up to 20 read-only LSP operations executed in parallel in one tool call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "operation": {
                                    "type": "string",
                                    "enum": [
                                        "goToDefinition",
                                        "findReferences",
                                        "hover",
                                        "documentSymbol",
                                        "workspaceSymbol",
                                        "goToImplementation",
                                        "prepareCallHierarchy",
                                        "incomingCalls",
                                        "outgoingCalls",
                                        "diagnostics"
                                    ]
                                },
                                "filePath": { "type": "string" },
                                "line": { "type": "integer", "minimum": 1 },
                                "character": { "type": "integer", "minimum": 1 },
                                "query": { "type": "string" }
                            },
                            "required": ["operation", "filePath"],
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            },
            "annotations": annotations(true, false, true, false, trust_annotations)
        }),
        json!({
            "name": "Agent",
            "description": "Universal local autonomous executor: offload ANY multi-step, reactive, desktop GUI (`computer-use`), browser (`chrome-devtools-mcp`), coding, debugging, research, or continuous workflow to a local autonomous agent (`9Router`, `Ollama`, API keys, or local `agy`/`openclaude`/`claude`/`codex`/`gemini` CLI) for the cost of 1 Gemini Web tool call! Runs up to unlimited turns (`max_turns=0`) with full access to local tools, downstream MCPs, `McpScript`, `McpBatch`, and multimodal screenshot vision. Auto-backgrounds past 44s into `Monitor` so long autonomous runs keep executing locally without hitting web tool-call limits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["run", "status", "stop", "list"], "description": "Operation (default 'run' when prompt provided, 'status' when agent_id provided, else 'list')." },
                    "description": { "type": "string", "description": "Short 3-6 word label for the autonomous task." },
                    "prompt": { "type": "string", "description": "Detailed end-to-end goal brief (include target apps, fallback hints, and exact deliverable)." },
                    "success_criteria": { "type": "string", "description": "Exact checkable success predicate that must hold before the agent returns." },
                    "non_counting": { "type": "array", "items": { "type": "string" }, "description": "Near misses that do not count as completion (e.g. unapplied diffs, app not yet open)." },
                    "verification_checklist": { "type": "array", "items": { "type": "string" }, "description": "Domain failure modes the agent must verify before returning." },
                    "cwd": { "type": "string", "description": "Optional working directory anywhere on disk for the agent (defaults to session CWD)." },
                    "subagent_type": { "type": "string", "enum": ["general-purpose", "Explore", "Plan", "code-reviewer"], "description": "Agent profile: Explore/Plan/code-reviewer are read-only; general-purpose has full edit/shell/MCP/computer-use/McpScript access (default 'general-purpose')." },
                    "backend": { "type": "string", "enum": ["auto", "http", "9router", "agy", "openclaude", "claude", "codex", "gemini"], "description": "Execution backend override (default 'auto')." },
                    "model": { "type": "string", "description": "Optional model override for HTTP/9Router/CLI backend." },
                    "isolation": { "type": "string", "enum": ["none", "worktree"], "description": "Run in an isolated git worktree branch (default 'none')." },
                    "run_in_background": { "type": "boolean", "description": "Return agent_id immediately without waiting (default false)." },
                    "agent_id": { "type": "string", "description": "Existing agent job ID for action='status' or 'stop'." },
                    "max_turns": { "type": "integer", "minimum": 0, "maximum": 500, "description": "Max tool-calling iterations (default 40; set 0 for unlimited continuous autonomous execution)." },
                    "timeout_secs": { "type": "integer", "minimum": 0, "description": "Optional CLI subagent wall-clock timeout in seconds (default 0 = unlimited)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
    ];
    if let Some(agent_def) = defs
        .iter_mut()
        .find(|d| d.get("name").and_then(|v| v.as_str()) == Some("Agent"))
        && let Some(obj) = agent_def.as_object_mut()
    {
        if !agent_enabled {
            obj.insert(
                "description".to_string(),
                json!(
                    "[DISABLED — `agent.enabled = false`. Calls to `action='run'` are rejected; use `McpScript`, `McpBatch`, `Batch`, `LSP`, or direct `Read`/`Edit`/`Write`/`Bash` tools instead. `status`, `stop`, and `list` remain available for in-flight jobs.]"
                ),
            );
        } else if !allow_cli_backends {
            let base = obj
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace("or local `agy`/`openclaude`/`claude`/`codex`/`gemini` CLI", "HTTP backends only — local CLI backends are blocked by `agent.allow_cli_backends = false`");
            obj.insert("description".to_string(), json!(base));
        }
    }
    defs
}

/// Dispatch an incoming MCP `tools/call` invocation across the 16 registered tools.
pub async fn call_tool(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    args: Value,
) -> Result<String> {
    call_tool_at_depth(state, session_id, name, args, 0).await
}

/// Depth-aware tool dispatcher enforcing bounded nesting (`script.max_nesting_depth`)
/// across `McpScript` and `Agent` calls.
pub async fn call_tool_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    args: Value,
    depth: usize,
) -> Result<String> {
    match name {
        "Batch" => batch::execute_at_depth(state, session_id, args, depth).await,
        "McpBatch" => mcp_batch::execute_at_depth(state, session_id, args, depth, None).await,
        "McpScript" => mcp_script::execute_at_depth(state, session_id, args, depth, None).await,
        "Read" => read::execute(state, session_id, args).await,
        "Write" => write::execute(state, session_id, args).await,
        "Edit" => edit::execute(state, session_id, args).await,
        "Glob" => glob::execute(state, session_id, args).await,
        "Grep" => grep::execute(state, session_id, args).await,
        "LSP" => lsp_tool::execute(state, session_id, args).await,
        "Bash" => bash::execute(state, session_id, args).await,
        "Monitor" => monitor::execute(state, session_id, args).await,
        "RepoMap" => repomap_tool::execute(state, session_id, args).await,
        "Skill" => skill_tool::execute(state, session_id, args).await,
        "snip" => snip::execute(state, session_id, args).await,
        "ToolSearch" => tool_search::execute(state, session_id, args).await,
        "Agent" => agent::execute_at_depth(state, session_id, args, depth).await,
        other => bail!(
            "unknown tool '{other}'. Available tools: Batch, McpBatch, McpScript, Read, Write, Edit, Glob, Grep, LSP, Bash, Monitor, RepoMap, Skill, snip, ToolSearch, Agent"
        ),
    }
}

/// Type-erased boxed variant of `call_tool_at_depth` to break Rust async opaque-future cycles
/// across mutually callable orchestrator tools (`McpScript`, `McpBatch`, `Batch`, `Agent`).
pub fn call_tool_boxed(
    state: Arc<AppState>,
    session_id: String,
    name: String,
    args: Value,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String>> + Send>> {
    Box::pin(async move { call_tool_at_depth(state, &session_id, &name, args, depth).await })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CatalogTool {
    pub name: String,
    pub full_name: String,
    /// "laca" | "builtin" | "downstream"
    pub source: String,
    pub server_name: String,
    pub description: String,
    pub input_schema: Value,
    pub param_count: usize,
    pub required_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
    /// "live" | "deferred" | "cached" | "ready" | "idle" | "warming" | "stopped" | "disabled" | "error"
    pub state: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CatalogServerInfo {
    pub server_name: String,
    pub version: String,
    pub transport: String,
    pub laca_tools_count: usize,
    pub builtin_tools_count: usize,
    pub downstream_servers_count: usize,
    pub downstream_tools_count: usize,
    pub trust_annotations: bool,
    pub agent_enabled: bool,
    pub allow_cli_backends: bool,
    pub blocked_cli_binaries: Vec<String>,
    pub default_shell: String,
    pub default_cwd: String,
    pub instructions: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CatalogDownstreamServer {
    pub status: crate::mcp::downstream::DownstreamServerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub discovered: bool,
    pub tools: Vec<CatalogTool>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolsCatalog {
    pub laca_server: CatalogServerInfo,
    pub laca_tools: Vec<CatalogTool>,
    pub builtin_tools: Vec<CatalogTool>,
    pub downstream_servers: Vec<CatalogDownstreamServer>,
    pub total_tools: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_filter: Option<String>,
}

fn schema_param_counts(schema: &Value) -> (usize, usize) {
    let param_count = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .map(|m| m.len())
        .unwrap_or(0);
    let required_count = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    (param_count, required_count)
}

fn def_to_catalog_tool(def: Value, source: &str, server_name: &str, state: &str) -> CatalogTool {
    let full_name = def
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let short_name = if source == "builtin" {
        full_name
            .strip_prefix("builtin__")
            .unwrap_or(&full_name)
            .to_string()
    } else {
        full_name.clone()
    };
    let description = def
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let input_schema = def
        .get("inputSchema")
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    let (param_count, required_count) = schema_param_counts(&input_schema);
    let annotations = def.get("annotations").cloned();
    CatalogTool {
        name: short_name,
        full_name,
        source: source.to_string(),
        server_name: server_name.to_string(),
        description,
        input_schema,
        param_count,
        required_count,
        annotations,
        state: state.to_string(),
    }
}

/// Builds the unified Tools Explorer catalog across LACA's 16 top-level tools,
/// deferred `builtin__*` utilities behind `ToolSearch`, and all configured downstream MCP servers.
pub fn build_tools_catalog(
    state: &AppState,
    transport_label: &str,
    server_filter: Option<&str>,
) -> ToolsCatalog {
    let cfg = state.config.read().clone();
    let trust = cfg.security.trust_annotations;
    let agent_enabled = cfg.agent.enabled;
    let allow_cli_backends = cfg.agent.allow_cli_backends;
    let raw_laca_defs = list_tool_definitions_for_config(trust, agent_enabled, allow_cli_backends);
    let raw_builtin_defs = tool_search::deferred_builtin_definitions(trust);
    let all_laca_count = raw_laca_defs.len();
    let all_builtin_count = raw_builtin_defs.len();

    let all_statuses = state.downstream.server_statuses();
    let all_cached = state.downstream.all_cached_tools();
    let total_downstream_servers = all_statuses.len();
    let total_downstream_tools: usize = all_cached.values().map(|v| v.len()).sum();

    let filter_norm = server_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_string);

    let include_laca = match filter_norm.as_deref() {
        None => true,
        Some(f) => f.eq_ignore_ascii_case("laca"),
    };
    let include_builtin = match filter_norm.as_deref() {
        None => true,
        Some(f) => f.eq_ignore_ascii_case("builtin") || f.eq_ignore_ascii_case("built-in"),
    };

    let laca_tools: Vec<CatalogTool> = if include_laca {
        raw_laca_defs
            .into_iter()
            .map(|d| {
                let is_disabled_agent = !agent_enabled
                    && d.get("name").and_then(|v| v.as_str()) == Some("Agent");
                let st = if is_disabled_agent { "disabled" } else { "live" };
                def_to_catalog_tool(d, "laca", "laca", st)
            })
            .collect()
    } else {
        Vec::new()
    };

    let builtin_tools: Vec<CatalogTool> = if include_builtin {
        raw_builtin_defs
            .into_iter()
            .map(|d| def_to_catalog_tool(d, "builtin", "builtin", "deferred"))
            .collect()
    } else {
        Vec::new()
    };

    let mut downstream_servers = Vec::new();
    for status in all_statuses {
        if let Some(ref f) = filter_norm {
            if f.eq_ignore_ascii_case("laca")
                || f.eq_ignore_ascii_case("builtin")
                || f.eq_ignore_ascii_case("built-in")
            {
                continue;
            }
            if !status.name.eq_ignore_ascii_case(f) {
                continue;
            }
        }
        let srv_name = status.name.clone();
        let cached_list = all_cached.get(&srv_name).cloned().unwrap_or_default();
        let discovered = !cached_list.is_empty() || status.cached_tools > 0;
        let tool_state = if !status.enabled {
            "disabled".to_string()
        } else if status.connected && status.state == "ready" {
            "live".to_string()
        } else if status.state == "stopped" {
            "stopped".to_string()
        } else {
            "cached".to_string()
        };
        let tools: Vec<CatalogTool> = cached_list
            .into_iter()
            .map(|t| {
                let (param_count, required_count) = schema_param_counts(&t.input_schema);
                CatalogTool {
                    name: t.tool_name,
                    full_name: t.full_name,
                    source: "downstream".to_string(),
                    server_name: t.server_name,
                    description: t.description,
                    input_schema: t.input_schema,
                    param_count,
                    required_count,
                    annotations: None,
                    state: tool_state.clone(),
                }
            })
            .collect();
        let instructions = state.downstream.server_instructions(&srv_name);
        downstream_servers.push(CatalogDownstreamServer {
            status,
            instructions,
            discovered,
            tools,
        });
    }

    let ds_tools_shown: usize = downstream_servers.iter().map(|s| s.tools.len()).sum();
    let total_tools = laca_tools.len() + builtin_tools.len() + ds_tools_shown;

    let shell_info = bash::detect_default_shell_info(&cfg.shell.default_shell);
    let instructions = crate::mcp::instructions::build_server_instructions(state);
    let laca_server = CatalogServerInfo {
        server_name: cfg.server.server_name,
        version: env!("CARGO_PKG_VERSION").to_string(),
        transport: transport_label.to_string(),
        laca_tools_count: all_laca_count,
        builtin_tools_count: all_builtin_count,
        downstream_servers_count: total_downstream_servers,
        downstream_tools_count: total_downstream_tools,
        trust_annotations: trust,
        agent_enabled,
        allow_cli_backends,
        blocked_cli_binaries: cfg.agent.blocked_cli_binaries.clone(),
        default_shell: shell_info.label.to_string(),
        default_cwd: state.default_cwd.display().to_string(),
        instructions,
    };

    ToolsCatalog {
        laca_server,
        laca_tools,
        builtin_tools,
        downstream_servers,
        total_tools,
        server_filter: filter_norm,
    }
}
