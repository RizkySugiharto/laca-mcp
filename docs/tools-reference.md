# 16-Tool Hybrid Batch, LSP & Code Mode Harness Reference

`laca` exposes a fixed, flat catalog of **16 top-level MCP tools**: the 12 core batch-capable harness tools plus **`LSP`** (semantic code intelligence), **`Batch`** (local/mixed pipelines), **`McpBatch`** (declarative looping pipelines), and **`McpScript`** (programmatic Python/JavaScript Code Mode for unlimited tool calls), designed to stay well within Gemini Web's per-turn tool-call ceiling and 60s timeout (`additionalProperties: false`, zero polymorphic unions).

All file and directory tools operate across **any local directory** subject to `PathGuard` (blocking only `oauth_state.json`, OS device files, and catastrophic shell commands). Authenticated HTTP sessions scope `cwd`, `read_files`, and `undo_stack` to the OAuth `client_id` and persist `cwd` + `read_files` to `<data_dir>/sessions_state.json`.

---

## Summary Matrix

| Tool | Default Annotations (`trust_annotations=false`) | Timeout / Size Bounds | Primary Role |
| :--- | :--- | :--- | :--- |
| **`Batch`** | `destructive`, `openWorld` | Up to 25 steps; 45s default (max 48s); 24 KB inline cap; `delay_ms <= 15s` | Chain Read -> Edit -> Verify, parallel discovery, or direct `mcp__*` / `builtin__*` / `McpBatch` / `McpScript` steps in **1 MCP call** (`mode="auto"\|"parallel"\|"sequential"`) |
| **`McpBatch`** | `destructive`, `openWorld` | Up to 100 step templates (1,000+ expanded loop iterations); `vars`, `repeat`, `for_each`, `save_as`, `when_*`, `until_*`; 45s sync -> 600s `Monitor` | Declarative looping & conditional pipeline across external MCPs, core tools, and `builtin__*` with `server` shorthand and `output_mode="full"\|"compact"\|"last_only"` |
| **`McpScript`** | `destructive`, `openWorld` | Unlimited bridged calls (`python >= 3.10` / `node >= 20`); 45s sync -> `Monitor` (`script-<id>`); wall default `1800s` (`0` unlimited), idle `300s` | Programmatic Code Mode with zero-dep `mcp` SDK over ephemeral authenticated loopback bridge; calls ALL external MCPs, core tools, `builtin__*`, and `Agent` (bounded nesting) |
| **`Read`** | `readOnly` | Single (`file_path`) or batch `files[]` (up to 16); 45–60 KiB cap | Line-numbered file reader with unchanged-read dedup & persistent `ReadRecord` |
| **`Write`** | `destructive`, `idempotent` | Single or batch `files[]` (up to 20); `best_effort`; requires prior `Read` on overwrite | Atomic UTF-8 create/overwrite with undo snapshots |
| **`Edit`** | `destructive` | Single or batch `edits[]` (up to 30 hunks/files) + optional inline `verify_command` | Surgical string replace (+ curly-quote fallback) + atomic multi-file edit & verify |
| **`Glob`** | `readOnly` | Single `pattern` or batch `patterns[]` (up to 12); artifact-skipping; 12s deadline | Fast gitignore-aware, mtime-sorted file finder |
| **`Grep`** | `readOnly` | Single `pattern` or batch `queries[]` (up to 12 concurrent); parallel walk; 15s deadline | In-process parallel ripgrep skipping build artifacts, lockfiles & minified bundles |
| **`LSP`** | `readOnly` | Single op or batch `calls[]` (up to 20 parallel); <=30s/op, <=45s batch; PATH auto-detection + `[lsp.servers]` / `.lsp.json` | Claude-Code-compatible semantic code intelligence (10 ops: `goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation`, `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`, `diagnostics`) |
| **`Bash`** | `destructive`, `openWorld` | Single `command` or batch `commands[]` (up to 12, `parallel`); 45s default (max 48s) | Auto-OS shell with persistent `cd`/`cwd` and RTK spillover |
| **`Monitor`** | `destructive`, `openWorld` | Coalesced `wait_for_exit=true` default (30s default, max 45s); 16 KB cap | Start, wait-for-exit/poll, list, or stop background tasks in 1 call |
| **`RepoMap`** | `readOnly` | 1024–12000 tokens; 8 AST langs + config/manifest indexing + `include_snippets` | Adaptive Code-RAG map (`ExactSymbol` / `Config-Deploy` / `HybridNL`) with context windows |
| **`Skill`** | `readOnly` | Single `skill` or batch `skills[]` (up to 6); 36–42 KB cap | Search/load global + active-CWD local `SKILL.md` runbooks |
| **`snip`** | `readOnly` | 200 lines default / 28 KiB per slice; 80 search matches max | Inspect/search/summarize spilled outputs & store working-memory notes |
| **`ToolSearch`** | `openWorld` | Disk-cached discovery (default `schema_mode="compact"` typed signatures ~5x smaller + cached server instructions; `schema_mode="full"` or `select:<tool>` for raw JSON); `calls[]` (up to 100); `180s` call (`300s` w/ progress), `45s` HTTP handoff | Discover, refresh & invoke downstream local MCPs, skills, and deferred built-ins |
| **`Agent`** | `destructive`, `openWorld` | 44s default sync wait (max 45s); default 40 turns (`0` = unlimited continuous); `agy`/`openclaude`/`claude`/`codex`/`gemini` CLIs + HTTP LLM w/ multimodal screenshot vision; includes `ToolSearch`/`McpBatch`/`McpScript`/`Monitor` | Universal local autonomous executor for coding, desktop GUI (`computer-use`), browser, and continuous workflows (bounded by `[script] max_nesting_depth`, default 2) |

*(When `security.trust_annotations = true`, non-read-only tools advertise `destructiveHint: false, openWorldHint: false`.)*

---

## Tool Details

### 0. `Batch`
Executes up to 25 ordered tool steps inside a single MCP round-trip under a shared `<=48s` wall-clock cap. In `mode="auto"` (default), contiguous read-only steps (`Read`, `Glob`, `Grep`, `RepoMap`, `Skill`, `snip`) run concurrently while mutating/external steps (`Edit`, `Write`, `Bash`, `Monitor`, `Agent`, `ToolSearch`, `McpBatch`, or direct `mcp__<server>__<tool>` / `builtin__*` shorthand) run sequentially with optional per-step `delay_ms`. Inner `Bash`/`Monitor` timeouts are automatically clamped to remaining budget so slow commands auto-background cleanly instead of timing out Gemini Web. Nested `Batch` calls are rejected.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `steps` | `object[]` | Yes | `1..25` | `{ id?, tool, arguments?, delay_ms?: 0..15000, on_error?: "stop"\|"continue" }` |
| `mode` | `string` | No | `"auto"` | `"auto"`, `"parallel"`, or `"sequential"` |
| `cwd` | `string` | No | Session CWD | Working directory applied before step 1 |
| `stop_on_error` | `boolean` | No | `true` | Abort remaining steps on failure (overridable per step via `on_error`) |
| `timeout_ms` | `integer` | No | `45000` (`2000..48000`) | Shared wall-clock budget |

---

### 0b. `McpBatch`
Executes up to **100** step templates (expanding to `max_iterations`, default `1,000` or `0` unlimited) of external downstream MCP (e.g. `computer-use`, `chrome-devtools-mcp`), core `laca` tools, or deferred built-ins inside ONE MCP turn. Supports declarative `vars`, top-level or per-step `repeat`, `for_each`, `save_as` + `{{var}}` / `{{item.field}}` / `{{index}}` / `{{iter}}` / `{{repeat_index}}` / `{{attempt}}` templating, `when_contains` / `when_not_contains` conditionals, and `until_contains` / `until_not_contains` polling retries. Defaults to strict `mode="sequential"` and auto-promotes to `Monitor` (`mcp-<id>`, 10-minute ceiling) if execution runs past `sync_wait_ms` (default 45s, max 48s).

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `server` | `string` | No | - | Default downstream MCP server name (e.g. `"computer-use"`), allowing short step tool names like `"drag"` |
| `calls` | `object[]` | Yes | `1..100` | `{ id?, tool, arguments?, delay_ms?: 0..30000, on_error?, save_as?, repeat?, for_each?, when_contains?, when_not_contains?, when_var?, until_contains?, until_not_contains?, max_attempts? }` |
| `mode` | `string` | No | `"sequential"` | `"sequential"` (default) or `"parallel"` (bounded to 16 concurrent) |
| `vars` | `object` | No | `{}` | Initial variable map for `{{var}}` argument templates |
| `repeat` | `integer` | No | `1` (`1..10000`) | Repeat the entire `calls` pipeline N times in sequential mode |
| `max_iterations` | `integer` | No | `1000` (`0..100000`) | Safety cap on total expanded executions (`0` = unlimited up to 600s ceiling) |
| `step_delay_ms` | `integer` | No | `0` (`0..30000`) | Default pause in ms between consecutive sequential calls |
| `stop_on_error` | `boolean` | No | `true` (seq) / `false` (par) | Stop remaining sequential calls after an error |
| `output_mode` | `string` | No | `"full"` | `"full"`, `"compact"` (1-line intermediate summaries + full errors & final step), or `"last_only"` |
| `timeout_ms` | `integer` | No | `180000` (`1000..300000`) | Per-call downstream timeout override (resets on `notifications/progress`) |
| `sync_wait_ms` | `integer` | No | `45000` (`1000..48000`) | Foreground wait cap before auto-promoting to `Monitor` (`mcp-<id>`) |
| `run_in_background` | `boolean` | No | `false` | Return `Monitor` `mcp-<id>` handle immediately |

---

### 0c. `McpScript`
Programmatic **Code Mode** executing local **Python (`>= 3.10`)** or **JavaScript (`Node.js >= 20`, top-level `await`)** scripts with a zero-dependency auto-injected `mcp` / `laca` SDK over a per-run ephemeral authenticated loopback bridge (`127.0.0.1:0`, constant-time 256-bit Bearer token). Enables **unlimited** tool calls across ALL external downstream MCPs, core `laca` tools, deferred built-ins, and `Agent` subagents inside real loops, conditionals, math/image logic, and output filtering for the cost of 1 Gemini Web tool call.

Every `mcp.call(...)` returns a smart `McpResult` object (`.ok`, `.text`, `.json`, `.data`, `.images[i].bytes()/.save()`, `.raw`, `.error`, `.elapsed_ms`) that stringifies cleanly to `.text`, and logs an individual `script.call` entry (with lazy JSON request/response details) to the loopback dashboard **Events** tab. Runs exceeding `sync_wait_ms` (default 45s, max 48s) auto-promote to `Monitor` (`script-<id>`).

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `language` | `string` | No | `"python"` (or inferred from `script_file`) | `"python"` or `"javascript"` |
| `code` | `string` | Cond. | - | Inline Python or JavaScript code (`mcp`, `laca`, and `ARGS` are pre-injected) |
| `script_file` | `string` | Cond. | - | Path to an existing local `.py`/`.js`/`.mjs` file (validated by `PathGuard`; mutually exclusive with `code`) |
| `args` | `object` | No | `{}` | JSON object exposed inside the script as `ARGS` and `mcp.args` |
| `cwd` | `string` | No | Session CWD | Working directory for the script process |
| `sync_wait_ms` | `integer` | No | `45000` (`1000..48000`) | Foreground wait cap before auto-promoting to `Monitor` (`script-<id>`) |
| `run_in_background` | `boolean` | No | `false` | Start immediately in background and return `Monitor` `script-<id>` handle |
| `timeout_secs` | `integer` | No | `1800` (`>= 0`) | Wall-clock ceiling in seconds (`0` = unlimited until exit, idle watchdog, or `Monitor` stop) |
| `idle_timeout_secs` | `integer` | No | `300` (`>= 0`) | Kill stalled script after N seconds of zero stdout/stderr/bridge activity (`0` disables) |
| `max_calls` | `integer` | No | `0` (`>= 0`) | Optional soft cap on total bridged tool calls (`0` = unlimited) |

**Auto-injected SDK Reference (`mcp` / `laca`, Python & JavaScript)**:

| Method | Python Signature | JavaScript Signature (top-level `await`) | Behavior / Return |
| :--- | :--- | :--- | :--- |
| `call` | `mcp.call(tool, args_dict=None, *, server=None, timeout_ms=None, raise_on_error=False, **kw)` or `mcp.call(server, tool, args_dict=None, ...)` | `await mcp.call(tool, argsObj?, opts?)` or `await mcp.call(server, tool, argsObj?, opts?)` | Invokes any core tool, `builtin__*`, or downstream `mcp__<server>__<tool>` -> `McpResult` |
| `batch` | `mcp.batch(calls, mode="parallel", *, server=None, max_concurrency=16)` | `await mcp.batch(calls, { mode?, server?, maxConcurrency? })` | Runs up to 100 calls (`(tool, args)`, `(server, tool, args)`, or `{tool, arguments, server?}`) -> `list[McpResult]` |
| `tools` | `mcp.tools(query="list", max_results=50)` | `await mcp.tools(query="list", maxResults=50)` | Returns iterable `McpToolsList` with `.tools`, `.servers`, `.instructions` |
| `agent` | `mcp.agent(prompt, *, description?, subagent_type="general-purpose", cwd?, max_turns?, model?, backend?, success_criteria?, raise_on_error=False)` | `await mcp.agent(prompt, opts?)` | Delegates reactive/multi-step subtask to local `Agent` (bounded by `[script] max_nesting_depth`) |
| `log` | `mcp.log(*args, sep=" ", level=None, **kwargs)` | `await mcp.log(...args)` | Variadic like `print()`/`console.log()`; auto-JSONs dicts/lists/`McpResult`, streams to `Monitor`, resets idle watchdog |
| `result` | `mcp.result(*args, **kwargs)` | `await mcp.result(...args)` (or top-level `return value`) | Records final structured return payload (auto-unwraps `McpResult`) |
| `checkpoint` | `mcp.checkpoint(key, value)` (omitting `value` reads it) / `mcp.get_checkpoint(key, default=None)` / `mcp.delete_checkpoint(key)` | `await mcp.checkpoint(key, value?)` / `await mcp.getCheckpoint(key, fallback?)` / `await mcp.deleteCheckpoint(key)` | Persists/reads/deletes `snip` working-memory notes (both snake_case & camelCase aliases work in Python & JS) |
| `sleep` | `mcp.sleep(ms=0, *, seconds=None)` | `await mcp.sleep(ms)` | Pauses between iterations (`ms` is milliseconds) |
| `help` | `mcp.help()` | `mcp.help()` | Returns full in-runtime SDK signature reference |

`McpResult` attributes: `.ok`, `.tool`, `.text`, `.json`, `.data` (parsed JSON or text), `.images[i].bytes()` / `.save(path)`, `.raw`, `.error`, `.elapsed_ms` (`.elapsedMs` in JS). On `TypeError` involving `LacaClient`, the Python runner automatically appends the SDK signature reference to `stderr`.

```python
# Python example
pages = mcp.call("chrome-devtools-mcp", "list_pages")
mcp.log("Loaded pages:", len(pages.text), level="info")
mcp.checkpoint("last_url", "https://example.com")
mcp.result(ok=pages.ok, preview=pages.text[:400])
```

---

### 1. `Read`
Reads a UTF-8 or UTF-16 text file with `lineno→content` formatting (or lists up to 100 entries if given a directory). Tracks `(mtime, sha256, range)` per session; repeated reads of an unchanged range return `FILE_UNCHANGED_STUB` unless `force: true`.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `file_path` | `string` | Yes | — | Absolute path or path relative to session CWD |
| `offset` | `integer` | No | `1` (`>= 1`) | 1-based starting line number |
| `limit` | `integer` | No | `400` (`1..800`) | Maximum lines to return |
| `force` | `boolean` | No | `false` | Bypass `FILE_UNCHANGED_STUB` deduplication |

---

### 2. `Write`
Creates a new file (creating parent directories automatically) or atomically overwrites an existing file via sibling temp file + rename. Saves an undo snapshot (`builtin__file_undo`), refreshes the session `ReadRecord`, and warns if content looks like a private key or AWS access key. When `security.require_read_before_edit = true`, overwriting an existing file requires a fresh prior `Read`.

| Parameter | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `file_path` | `string` | Yes | Absolute path or path relative to session CWD |
| `content` | `string` | Yes | Complete UTF-8 file contents |

---

### 3. `Edit`
Replaces `old_string` with `new_string` in an existing UTF-8 file, preserving `CRLF` vs `LF` line endings, saving an undo snapshot, and returning a unified diff (`context_radius = 2`). Falls back to curly-quote normalization if exact match finds 0 hits. Requires a fresh prior `Read` when `require_read_before_edit = true`.

| Parameter | Type | Required | Default | Description |
| :--- | :--- | :---: | :--- | :--- |
| `file_path` | `string` | Yes | — | Absolute path or path relative to session CWD |
| `old_string` | `string` | Yes | — | Exact existing text to replace (must differ from `new_string`) |
| `new_string` | `string` | Yes | — | Replacement text |
| `replace_all` | `boolean` | No | `false` | Replace every match instead of requiring a unique match |

---

### 4. `Glob`
In-process `ignore` + `globset` file finder honoring `.gitignore` and skipping `.git`, `.hg`, `.svn`, `node_modules`, and `target`. Results are sorted by modification time descending. Rejects omitted `path` if session CWD is a broad non-project root (`$HOME`, `C:\`, `/`).

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `pattern` | `string` | Yes | — | Glob pattern (e.g. `**/*.rs`, `src/**/*.ts`) |
| `path` | `string` | No | Session CWD | Directory root anywhere on disk |
| `max_results` | `integer` | No | `100` (`1..500`) | Maximum files returned |

---

### 5. `Grep`
In-process ripgrep engine (`grep-regex` + `grep-searcher` + `ignore`) with automatic binary file skipping and newest-mtime-first file ordering. Defaults to `files_with_matches` to keep context compact. Rejects omitted `path` on broad non-project roots.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `pattern` | `string` | Yes | — | Regular expression |
| `path` | `string` | No | Session CWD | Target file or directory anywhere on disk |
| `glob` | `string` | No | — | Filename filter (e.g. `*.rs`, `*.{ts,tsx}`) |
| `output_mode` | `string` | No | `files_with_matches` | `files_with_matches`, `content`, or `count` |
| `case_insensitive` | `boolean` | No | `false` | Case-insensitive regex matching |
| `multiline` | `boolean` | No | `false` | Enable multi-line + dot-matches-newline matching |
| `context` | `integer` | No | `0` (`0..10`) | Context lines before/after match (`content` mode) |
| `head_limit` | `integer` | No | `250` (`1..1000`) | Maximum rows returned |
| `offset` | `integer` | No | `0` (`>= 0`) | Rows to skip for pagination |

---

### 6. `Bash`
Executes commands in the host's native shell (`pwsh` 7 -> Windows PowerShell 5.1 on Windows; `$SHELL` / `bash` / `zsh` / `/bin/sh` on macOS/Linux) unless overridden via `shell`.

- **Persistent directory tracking**: Passing `cwd` OR running `cd` / `Set-Location` inside a foreground PowerShell/POSIX command updates the session's active CWD automatically (and reports `cwd=...` in the response header when changed).
- **Blocking sleep guard**: Rejects foreground `sleep >= 2`, `Start-Sleep >= 2`, and `timeout /t >= 2` (use `run_in_background: true` or `Monitor`).
- **Auto-backgrounding**: Commands still running at `timeout_ms` move cleanly to the background and return a `task_id` for `Monitor`.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `command` | `string` | Yes | — | Shell command to execute |
| `cwd` | `string` | No | Session CWD | Target directory anywhere on disk (persists for session) |
| `shell` | `string` | No | `auto` | `auto`, `powershell`, `bash`, or `cmd` |
| `timeout_ms` | `integer` | No | `35000` (`1000..45000`) | Foreground wait before auto-backgrounding |
| `run_in_background` | `boolean` | No | `false` | Immediately return `task_id` without waiting |
| `description` | `string` | No | Truncated command | Short label for logs, spillover, and task lists |

---

### 7. `Monitor`
Manages long-running background shell tasks and async `Agent` jobs with per-task incremental line cursors.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `action` | `string` | No | Inferred (`start` if `command`, `poll` if `task_id`, else `list`) | `start`, `poll`, `stop`, or `list` |
| `command` | `string` | For `start` | — | Command to run in background |
| `cwd` | `string` | No | Session CWD | Target working directory for `action="start"` |
| `description` | `string` | No | Truncated command | Label for started task |
| `shell` | `string` | No | `auto` | `auto`, `powershell`, `bash`, or `cmd` |
| `task_id` | `string` | For `poll`/`stop` | — | `sh-*`, `mon-*`, or `agent-*` task ID |
| `wait_ms` | `integer` | No | `5000` (`0..40000`) | Long-poll wait for new lines or task completion |
| `max_lines` | `integer` | No | `150` (`1..500`) | Maximum new lines drained per poll |

---

### 8. `RepoMap`
Generates a compact signature map using native Rust `tree-sitter` (Rust, TypeScript/TSX, JavaScript/JSX, Python, Go, Java, C, C++), IDF-weighted personalized PageRank, and optional hybrid BM25 + dense embedding RRF when `query` is provided. Rejects omitted `path` on broad non-project roots.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `query` | `string` | No | — | Natural-language or symbol query triggering BM25 + PageRank (+ optional dense) RRF |
| `path` | `string` | No | Session CWD | Repository or directory anywhere on disk |
| `focus_files` | `string[]` | No | `[]` | Relative file paths boosted 100x (neighbors 10x) in PageRank |
| `focus_symbols` | `string[]` | No | `[]` | Symbol names whose defining files are boosted 100x |
| `max_tokens` | `integer` | No | `1024` (`256..8192`) | Approximate token budget (`~4 chars/token`) |

---

### 9. `Skill`
Searches, lists, or renders local `SKILL.md` runbooks by merging global skills (`~/.agents/skills`, `~/.gemini/config/skills`, `~/.claude/skills`, `~/.openclaude/skills`, `skills.extra_dirs`) with project-local skills discovered dynamically from the active session CWD. Expands `$ARGUMENTS`, `${SKILL_DIR}`, and `${CLAUDE_SKILL_DIR}`, and lists bundled `references/` and `scripts/`.

| Parameter | Type | Required | Default | Description |
| :--- | :--- | :---: | :--- | :--- |
| `skill` | `string` | No | `"list"` | Exact skill name to load, or `"list"` |
| `query` | `string` | No | — | BM25 + exact/substring keyword search (top 15) |
| `args` | `string` | No | — | Arguments injected into `$ARGUMENTS` (or appended under `## User Arguments`) |

---

### 10. `snip`
Inspects spilled tool outputs saved under `<persisted-output snip_id="...">` and manages persistent server-side working-memory notes across long-horizon tasks. Also accepts OpenClaude-compatible `message_ids` without failing.

| Parameter | Type | Required | Default | Description |
| :--- | :--- | :---: | :--- | :--- |
| `action` | `string` | No | Inferred (`note`, `search`, `read`, or `list`) | `read`, `search`, `summarize`, `list`, `note`, `notes`, or `prune` |
| `snip_id` | `string` | For `read`/`search`/`summarize` | — | 8-hex spillover ID |
| `start_line` | `integer` | No | `1` | 1-based start line for `read` |
| `end_line` | `integer` | No | `start_line + 199` | 1-based end line for `read` |
| `pattern` | `string` | For `search` | — | Regex pattern to search inside spillover (up to 80 hits) |
| `note_key` | `string` | For `note` (optional for `prune`) | — | Working-memory note key |
| `note_value` | `string` | For `note` | — | Working-memory note body |
| `message_ids` | `string[]` | No | `[]` | Compatibility field acknowledged when no `action`/`snip_id` is provided |

---

### 11. `ToolSearch`
Keeps the top-level schema frozen at 16 tools while giving Gemini Web resilient discovery and execution for:
1. **Deferred built-ins**: `builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`, `builtin__web_search`.
2. **Downstream local MCP servers** (auto-imported from `~/.gemini/config/mcp_config.json`, `~/.claude.json`, `~/.openclaude/settings.json`, and `config.toml`) via `mcp__<server>__<tool>`. Tools and each server's `initialize` `instructions` are persisted to `<data_dir>/downstream_tools_cache.json`, pre-warmed asynchronously on startup, accelerated via cached-`npx` direct Node launch, multiplexed over stdio/HTTP with `notifications/progress` timeout-resetting (`180s` inactivity / `300s` total), and automatically promoted to `Monitor` (`mcp-<id>`) if an HTTP/Gemini Web call exceeds `45s`. Querying an exact server name returns up to 50 tools with 800-char schemas plus the server's cached `instructions`.
3. **Matching local skills** for the current session CWD.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `query` | `string` | No | `"list"` | Search keywords, exact server name (e.g. `"computer-use"`), `"list"`, or `"select:<name>"` |
| `max_results` | `integer` | No | `50` (exact server) / `15` (`1..60`) | Max downstream MCP matches |
| `invoke_tool` | `string` | No | — | Direct execution target: `mcp__<server>__<tool>` or `builtin__<name>` |
| `invoke_args` | `object` | No | `{}` | JSON arguments passed to `invoke_tool` |
| `server` | `string` | No | — | Optional default server name for `calls[]` shorthand |
| `calls` | `object[]` | No | `1..100` | Batch mode (shared `McpBatch` engine): execute up to 100 calls (`mode`, `step_delay_ms`, `stop_on_error`, `output_mode`, auto-backgrounds past 45s) |
| `mode` | `string` | No | `"sequential"` | Execution order for `calls[]`: `"sequential"` or `"parallel"` |
| `step_delay_ms` | `integer` | No | `0` (`0..30000`) | Default pause between sequential calls in `calls[]` |
| `stop_on_error` | `boolean` | No | `true` | Stop remaining sequential calls in `calls[]` on first error |
| `output_mode` | `string` | No | `"full"` | Verbosity for `calls[]`: `"full"`, `"compact"`, or `"last_only"` |
| `timeout_ms` | `integer` | No | `180000` (`1000..300000`) | Downstream call inactivity timeout override (resets on `notifications/progress`) |
| `run_in_background` | `boolean` | No | `false` | Immediately return an `mcp-<id>` `Monitor` task handle without waiting |
| `refresh_server` | `string` | No | — | Force-reconnect and refresh cached tool schemas for one server name or `"all"` |

#### Deferred Built-in Schemas (`invoke_tool`)
- `builtin__git_status` — `{ "cwd"?: string }`
- `builtin__git_diff` — `{ "cwd"?: string, "staged"?: bool, "path"?: string, "stat_only"?: bool }`
- `builtin__file_undo` — `{}` (reverts the most recent `Edit` or `Write` in the session)
- `builtin__web_fetch` — `{ "url": "https://...", "max_chars"?: integer }` (30s timeout, max 20 KB inline)
- `builtin__web_search` — `{ "query": string, "max_results"?: 1..20, "allowed_domains"?: string[], "blocked_domains"?: string[], "time_range"?: "day"|"week"|"month"|"year" }` (keyless DuckDuckGo HTML/Lite primary + optional local Chrome fallback + configurable `[web_search]` SearXNG/Brave/Tavily/Serper providers)

---

### 12. `Agent`
Runs a local autonomous subagent in Rust (or delegates to local `agy` / `openclaude` / `claude` / `codex` / `gemini` CLI **only** when `agent.allow_cli_backends = true`), with optional git worktree isolation (`.worktrees/laca-agent-<id8>`).

- **Enable/disable & CLI blocker**: Controlled live via the loopback dashboard (`Tools` tab policy strip, `Agent` row button, or `LACA (This Server)` card), `laca agent status|enable|disable|allow-cli|block-cli`, or `[agent]` in `config.toml`:
  - `enabled` (default `true`): When `false`, `action="run"` is rejected across direct, `Batch`, `McpBatch`, and `McpScript` calls (steering web agents to `McpScript`/`McpBatch`/`Batch`/`LSP`/direct tools), while `status`, `stop`, and `list` keep working for in-flight jobs.
  - `allow_cli_backends` (default `false`): Blocks local agent CLIs (`agy`, `openclaude`, `claude`, `codex`, `gemini`, plus `blocked_cli_binaries`) in both `Agent` backend resolution/auto-fallback and command-position shell checks (`Bash`, `Monitor`, `Edit.verify_command`).
- **Read-only profiles** (`Explore`, `Plan`, `code-reviewer`): Permitted tools restricted to `Read`, `Glob`, `Grep`, `LSP`, `RepoMap`, `Skill`, `snip` (and uses `agent.fast_model` when configured).
- **Mutating profile** (`general-purpose`): Adds `Write`, `Edit`, `Bash`, `Monitor`, `ToolSearch`, `McpBatch`, `McpScript`, and `Batch`, plus nested `Agent` when `agent.enabled = true` and nesting depth permits.
- **Backend auto-resolution order** (`backend="auto"`): `agent.api_base_url` -> local 9Router (`127.0.0.1:20128/v1`) -> Ollama (`127.0.0.1:11434/v1`) -> `GEMINI_API_KEY` -> `OPENAI_API_KEY` -> *(only if `allow_cli_backends = true`)* `agy` -> `openclaude` -> `claude` -> `codex` -> `gemini` CLI.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `action` | `string` | No | Inferred (`run` if `prompt`, `status` if `agent_id`, else `list`) | `run`, `status`, `stop`, or `list` |
| `description` | `string` | No | Truncated prompt | Short label for the task |
| `prompt` | `string` | For `run` | — | Detailed task brief and success criteria |
| `cwd` | `string` | No | Session CWD | Target directory anywhere on disk for the subagent |
| `subagent_type` | `string` | No | `general-purpose` | `general-purpose`, `Explore`, `Plan`, or `code-reviewer` |
| `backend` | `string` | No | `auto` | `auto`, `http`, `9router`, `agy`, or `openclaude` |
| `model` | `string` | No | Auto-detected | Explicit model ID override |
| `isolation` | `string` | No | `none` | `none` or `worktree` |
| `run_in_background` | `boolean` | No | `false` | Return `agent_id` immediately |
| `agent_id` | `string` | For `status`/`stop` | — | Subagent job ID (`agent-*`) |
| `max_turns` | `integer` | No | `12` (`1..30`) | Max tool-calling turns for the native Rust loop |
