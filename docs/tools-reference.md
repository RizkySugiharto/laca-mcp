# 13-Tool Hybrid Batch Harness Reference

`laca` exposes a fixed, flat catalog of **13 top-level MCP tools**: the 12 OpenClaude-aligned harness tools (upgraded with native multi-item batching) plus a declarative **`Batch`** pipeline tool designed to stay well within Gemini Web's per-turn tool-call ceiling and 60s timeout (`additionalProperties: false`, zero polymorphic unions).

All file and directory tools operate across **any local directory** subject to `PathGuard` (blocking only `oauth_state.json`, OS device files, and catastrophic shell commands). Authenticated HTTP sessions scope `cwd`, `read_files`, and `undo_stack` to the OAuth `client_id` and persist `cwd` + `read_files` to `<data_dir>/sessions_state.json`.

---

## Summary Matrix

| Tool | Default Annotations (`trust_annotations=false`) | Timeout / Size Bounds | Primary Role |
| :--- | :--- | :--- | :--- |
| **`Batch`** | `destructive`, `openWorld` | Up to 25 steps; 45s default (max 48s); 24 KB inline cap | Chain Read -> Edit -> Verify or parallel discovery in **1 MCP call** (`mode="auto"\|"parallel"\|"sequential"`) |
| **`Read`** | `readOnly` | Single (`file_path`) or batch `files[]` (up to 16); 45–60 KiB cap | Line-numbered file reader with unchanged-read dedup & persistent `ReadRecord` |
| **`Write`** | `destructive`, `idempotent` | Single or batch `files[]` (up to 20); `best_effort`; requires prior `Read` on overwrite | Atomic UTF-8 create/overwrite with undo snapshots |
| **`Edit`** | `destructive` | Single or batch `edits[]` (up to 30 hunks/files) + optional inline `verify_command` | Surgical string replace (+ curly-quote fallback) + atomic multi-file edit & verify |
| **`Glob`** | `readOnly` | Single `pattern` or batch `patterns[]` (up to 12); artifact-skipping; 12s deadline | Fast gitignore-aware, mtime-sorted file finder |
| **`Grep`** | `readOnly` | Single `pattern` or batch `queries[]` (up to 12 concurrent); parallel walk; 15s deadline | In-process parallel ripgrep skipping build artifacts, lockfiles & minified bundles |
| **`Bash`** | `destructive`, `openWorld` | Single `command` or batch `commands[]` (up to 12, `parallel`); 45s default (max 48s) | Auto-OS shell with persistent `cd`/`cwd` and RTK spillover |
| **`Monitor`** | `destructive`, `openWorld` | Coalesced `wait_for_exit=true` default (30s default, max 45s); 16 KB cap | Start, wait-for-exit/poll, list, or stop background tasks in 1 call |
| **`RepoMap`** | `readOnly` | 1024–12000 tokens; 8 AST langs + config/manifest indexing + `include_snippets` | Adaptive Code-RAG map (`ExactSymbol` / `Config-Deploy` / `HybridNL`) with context windows |
| **`Skill`** | `readOnly` | Single `skill` or batch `skills[]` (up to 6); 36–42 KB cap | Search/load global + active-CWD local `SKILL.md` runbooks |
| **`snip`** | `readOnly` | 200 lines default / 28 KiB per slice; 80 search matches max | Inspect/search/summarize spilled outputs & store working-memory notes |
| **`ToolSearch`** | `openWorld` | Disk-cached `0ms` discovery; `calls[]` (up to 8); `180s` call (`300s` w/ progress), `45s` HTTP auto-handoff to `Monitor` | Discover, refresh & batch-invoke downstream local MCPs, skills, and deferred built-ins |
| **`Agent`** | `destructive`, `openWorld` | 44s default sync wait (max 45s); max 16 turns (1..30); parallel read lanes | Local autonomous subagent loop with long-horizon brief fields & fixed `agy`/`openclaude` CLI flags |

*(When `security.trust_annotations = true`, non-read-only tools advertise `destructiveHint: false, openWorldHint: false`.)*

---

## Tool Details

### 0. `Batch`
Executes up to 25 ordered tool steps inside a single MCP round-trip under a shared `<=48s` wall-clock cap. In `mode="auto"` (default), contiguous read-only steps (`Read`, `Glob`, `Grep`, `RepoMap`, `Skill`, `snip`) run concurrently while mutating steps (`Edit`, `Write`, `Bash`, `Monitor`, `Agent`, `ToolSearch`) run sequentially. Inner `Bash`/`Monitor` timeouts are automatically clamped to remaining budget so slow commands auto-background cleanly instead of timing out Gemini Web. Nested `Batch` calls are rejected.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `steps` | `object[]` | Yes | `1..25` | `{ id?, tool, arguments?, on_error?: "stop"\|"continue" }` |
| `mode` | `string` | No | `"auto"` | `"auto"`, `"parallel"`, or `"sequential"` |
| `cwd` | `string` | No | Session CWD | Working directory applied before step 1 |
| `stop_on_error` | `boolean` | No | `true` | Abort remaining steps on failure (overridable per step via `on_error`) |
| `timeout_ms` | `integer` | No | `45000` (`2000..48000`) | Shared wall-clock budget |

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
Keeps the top-level schema frozen at 13 tools while giving Gemini Web resilient access to:
1. **Deferred built-ins**: `builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`.
2. **Downstream local MCP servers** (auto-imported from `~/.gemini/config/mcp_config.json`, `~/.claude.json`, `~/.openclaude/settings.json`, and `config.toml`) via `mcp__<server>__<tool>`. Tools are persisted to `<data_dir>/downstream_tools_cache.json`, pre-warmed asynchronously on startup, accelerated via cached-`npx` direct Node launch (`~1.2s` vs `11–53s`), multiplexed over stdio/HTTP with `notifications/progress` timeout-resetting (`180s` inactivity / `300s` total), and automatically promoted to `Monitor` (`mcp-<id>`) if an HTTP/Gemini Web call exceeds `45s`.
3. **Matching local skills** for the current session CWD.

| Parameter | Type | Required | Default / Range | Description |
| :--- | :--- | :---: | :--- | :--- |
| `query` | `string` | No | `"list"` | Search keywords, `"list"`, or `"select:<name>"` |
| `max_results` | `integer` | No | `8` (`1..30`) | Max downstream MCP matches |
| `invoke_tool` | `string` | No | — | Direct execution target: `mcp__<server>__<tool>` or `builtin__<name>` |
| `invoke_args` | `object` | No | `{}` | JSON arguments passed to `invoke_tool` |
| `calls` | `object[]` | No | `1..8` | Batch mode: execute up to 8 `{ id?, tool, arguments? }` calls concurrently |
| `timeout_ms` | `integer` | No | `180000` (`1000..300000`) | Downstream call inactivity timeout override (resets on `notifications/progress`) |
| `run_in_background` | `boolean` | No | `false` | Immediately return an `mcp-<id>` `Monitor` task handle without waiting |
| `refresh_server` | `string` | No | — | Force-reconnect and refresh cached tool schemas for one server name or `"all"` |

#### Deferred Built-in Schemas (`invoke_tool`)
- `builtin__git_status` — `{ "cwd"?: string }`
- `builtin__git_diff` — `{ "cwd"?: string, "staged"?: bool, "path"?: string, "stat_only"?: bool }`
- `builtin__file_undo` — `{}` (reverts the most recent `Edit` or `Write` in the session)
- `builtin__web_fetch` — `{ "url": "https://...", "max_chars"?: integer }` (20s timeout, max 20 KB inline)

---

### 12. `Agent`
Runs a local autonomous subagent in Rust (or delegates to local `agy` / `openclaude` CLI), with optional git worktree isolation (`.worktrees/laca-agent-<id8>`).

- **Read-only profiles** (`Explore`, `Plan`, `code-reviewer`): Permitted tools restricted to `Read`, `Glob`, `Grep`, `RepoMap`, `Skill`, `snip` (and uses `agent.fast_model` when configured).
- **Mutating profile** (`general-purpose`): Adds `Write`, `Edit`, `Bash` (no recursive `Agent` spawning).
- **Backend auto-resolution order** (`backend="auto"`): `agent.api_base_url` -> local 9Router (`127.0.0.1:20128/v1`) -> Ollama (`127.0.0.1:11434/v1`) -> `GEMINI_API_KEY` -> `OPENAI_API_KEY` -> `agy` CLI -> `openclaude` CLI.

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
