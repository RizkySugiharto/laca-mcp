pub mod agent;
pub mod bash;
pub mod batch;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod monitor;
pub mod read;
pub mod repomap_tool;
pub mod skill_tool;
pub mod snip;
pub mod tool_search;
pub mod write;

use crate::state::AppState;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;

fn annotations(read_only: bool, destructive: bool, idempotent: bool, open_world: bool, trust: bool) -> Value {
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

/// Returns the static 13-tool MCP catalog (12 batch-capable harness tools + `Batch` pipeline)
/// with flat, strict Gemini-Web-compliant JSON schemas and explicit safety annotations.
pub fn list_tool_definitions(trust_annotations: bool) -> Vec<Value> {
    vec![
        json!({
            "name": "Batch",
            "description": "Execute up to 25 tool steps in ONE MCP call (conserving Gemini Web's per-turn tool-call budget). In mode='auto' (default), consecutive read-only steps (Read/Glob/Grep/RepoMap/Skill/snip) run in parallel while mutating steps (Edit/Write/Bash/Monitor/Agent) run sequentially. Ideal for Read->Edit->Verify pipelines or parallel discovery within a 48s budget.",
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
                                    "enum": ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "Monitor", "RepoMap", "Skill", "snip", "ToolSearch", "Agent"],
                                    "description": "Target tool name (nested Batch is forbidden)."
                                },
                                "arguments": { "type": "object", "description": "JSON arguments object for the step's tool." },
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
            "description": "Search local downstream MCP servers (disk-cached & pre-warmed, imported from mcp_config.json / Claude configs), local skills, and deferred built-in utilities (git_status, git_diff, web_fetch, file_undo), and invoke one or batched `calls[]` tools directly. Slow downstream MCP calls auto-promote to `Monitor` (`mcp-<id>`) before Gemini Web's 60s timeout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search keywords, 'list', or 'select:<name>' to find downstream MCP tools, skills, or built-in helpers." },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Maximum search matches to return (default 8)." },
                    "invoke_tool": { "type": "string", "description": "Exact tool name to execute directly (e.g. 'mcp__chrome-devtools-mcp__list_pages' or 'builtin__git_diff')." },
                    "invoke_args": { "type": "object", "description": "JSON arguments object passed to invoke_tool." },
                    "calls": {
                        "type": "array",
                        "description": "Batch mode: execute up to 8 downstream MCP or built-in tool calls concurrently in one turn.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Optional short label for this call." },
                                "tool": { "type": "string", "description": "Exact tool name (e.g. 'mcp__server__tool' or 'builtin__git_status')." },
                                "arguments": { "type": "object", "description": "JSON arguments object for this call." }
                            },
                            "required": ["tool"],
                            "additionalProperties": false
                        }
                    },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "description": "Optional downstream call timeout override in ms (default 180000; resets on MCP notifications/progress up to 300000)." },
                    "run_in_background": { "type": "boolean", "description": "Return an `mcp-<id>` Monitor task handle immediately without waiting synchronously (default false)." },
                    "refresh_server": { "type": "string", "description": "Force-reconnect and refresh cached tool schemas for one downstream server name or 'all'." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, false, false, true, trust_annotations)
        }),
        json!({
            "name": "Agent",
            "description": "Offload multi-step autonomous coding, debugging, or research loops (>5 tool calls) to a local subagent (9Router, Ollama, API keys, or local agy/openclaude CLI) for the cost of 1 Gemini Web tool call. Supports structured long-horizon briefs (`success_criteria`, `non_counting`, `verification_checklist`) and optional git worktree isolation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["run", "status", "stop", "list"], "description": "Operation (default 'run' when prompt provided, 'status' when agent_id provided, else 'list')." },
                    "description": { "type": "string", "description": "Short 3-6 word label for the subagent task." },
                    "prompt": { "type": "string", "description": "Detailed task brief with clear scope and concrete deliverable." },
                    "success_criteria": { "type": "string", "description": "Exact checkable success predicate that must hold before the subagent returns." },
                    "non_counting": { "type": "array", "items": { "type": "string" }, "description": "Near misses that do not count as completion (e.g. unapplied diffs, unverified builds)." },
                    "verification_checklist": { "type": "array", "items": { "type": "string" }, "description": "Domain failure modes the subagent must verify before returning." },
                    "cwd": { "type": "string", "description": "Optional working directory anywhere on disk for the subagent (defaults to session CWD)." },
                    "subagent_type": { "type": "string", "enum": ["general-purpose", "Explore", "Plan", "code-reviewer"], "description": "Subagent profile: Explore/Plan/code-reviewer are read-only; general-purpose can edit and run commands (default 'general-purpose')." },
                    "backend": { "type": "string", "enum": ["auto", "http", "9router", "agy", "openclaude"], "description": "Execution backend override (default 'auto')." },
                    "model": { "type": "string", "description": "Optional model override for HTTP/9Router/CLI backend." },
                    "isolation": { "type": "string", "enum": ["none", "worktree"], "description": "Run in an isolated git worktree branch (default 'none')." },
                    "run_in_background": { "type": "boolean", "description": "Return agent_id immediately without waiting (default false)." },
                    "agent_id": { "type": "string", "description": "Existing agent job ID for action='status' or 'stop'." },
                    "max_turns": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Max tool-calling iterations for built-in Rust loop (default 16)." }
                },
                "additionalProperties": false
            },
            "annotations": annotations(false, true, false, true, trust_annotations)
        }),
    ]
}

/// Dispatch an incoming MCP `tools/call` invocation across the 13 registered tools.
pub async fn call_tool(
    state: Arc<AppState>,
    session_id: &str,
    name: &str,
    args: Value,
) -> Result<String> {
    match name {
        "Batch" => batch::execute(state, session_id, args).await,
        "Read" => read::execute(state, session_id, args).await,
        "Write" => write::execute(state, session_id, args).await,
        "Edit" => edit::execute(state, session_id, args).await,
        "Glob" => glob::execute(state, session_id, args).await,
        "Grep" => grep::execute(state, session_id, args).await,
        "Bash" => bash::execute(state, session_id, args).await,
        "Monitor" => monitor::execute(state, session_id, args).await,
        "RepoMap" => repomap_tool::execute(state, session_id, args).await,
        "Skill" => skill_tool::execute(state, session_id, args).await,
        "snip" => snip::execute(state, session_id, args).await,
        "ToolSearch" => tool_search::execute(state, session_id, args).await,
        "Agent" => agent::execute(state, session_id, args).await,
        other => bail!(
            "unknown tool '{other}'. Available tools: Batch, Read, Write, Edit, Glob, Grep, Bash, Monitor, RepoMap, Skill, snip, ToolSearch, Agent"
        ),
    }
}
