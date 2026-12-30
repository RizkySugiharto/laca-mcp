# ADR-0019: Top-Level `LSP` Code Intelligence Tool, `builtin__web_search`, Task-Event Linkage, and Event Field Terminal Viewer

- **Status**: Accepted
- **Date**: 2026-12-29
- **Supersedes / Extends**: `ADR-0004`, `ADR-0010`, `ADR-0015`, `ADR-0016`, `ADR-0018`
- **Primary Seams**: `src/lsp/`, `src/tools/{lsp_tool,web_search,tool_search,mcp_script,mod,edit,write,batch,mcp_batch,agent}.rs`, `src/config.rs`, `src/state.rs`, `src/mcp/{mod,http,instructions}.rs`, `src/ui/mod.rs`

---

## Context

1. **Semantic Code Intelligence (`LSP`)**: Tree-sitter `RepoMap` and `Grep` excel at fast structural maps and lexical matching, but cannot resolve cross-file type definitions, trait/interface implementations, call hierarchies, or compiler diagnostics. Reverse-engineering Claude Code CLI (`@anthropic-ai/claude-code`) revealed its 9-operation `LSP` tool (`goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation`, `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`) with 1-based line/character coordinates, `git check-ignore` filtering, `ContentModified` (`-32801`) retries, and automatic `didChange`/`didSave` document sync on file writes/edits.
2. **Built-in Web Search (`builtin__web_search`)**: Previously `ToolSearch` only exposed `builtin__web_fetch` for known URLs, requiring external downstream MCPs for web discovery.
3. **Interactive Event & Task Inspection**: Debugging complex MCP JSON payloads and background task outputs (`Bash`, `Monitor`, `Agent`, `McpBatch`, `McpScript`) required copying raw JSON out of the dashboard into external scripts. Additionally, background tasks in `Tasks & Sessions` had no direct bridge into the Event Detail modal.

---

## Decisions

### 1. Promote `LSP` to the 16th Top-Level Tool (Static 16-Tool Catalog)
- Expand LACA's static top-level `tools/list` catalog from **15** to **16** flat, `additionalProperties: false` Gemini-Web-safe tools by adding `LSP` (`capabilities.tools.listChanged = false` remains unchanged).
- Implement full Claude Code 9-operation parity plus additive LACA upgrades:
  - 10th `diagnostics` operation (pull `textDocument/diagnostic` when advertised, or passive `textDocument/publishDiagnostics` cache).
  - Optional `query` string on `workspaceSymbol` (defaults to `""` for Claude Code parity).
  - Optional `line`/`character` (default `1`) on file/workspace-level operations (`documentSymbol`, `workspaceSymbol`, `diagnostics`).
  - Native `calls[]` batching (up to 20 parallel read-only operations capped at `<= 45s`).
- Zero-config `PATH` auto-detection (`rust-analyzer` with Windows rustup stub check, `typescript-language-server`/`vtsls`, `basedpyright-langserver`/`pyright-langserver`/`pylsp`, `gopls`, `clangd`, `dart`, `lua-language-server`, `zls`, `jdtls`), overridden by project `.lsp.json` (Claude-Code-compatible) and `config.toml` `[lsp.servers]`.
- Smart workspace root detection bounded by `PathGuard`, lazy spawn per `(server, workspaceRoot)`, automatic `didChange`/`didSave` hooks in `Edit`/`Write`, crash recovery (`maxRestarts = 3`), configurable idle reaper (`idle_timeout_secs = 600`), and live status exposure in `/api/local/status` and the dashboard.

### 2. Add `builtin__web_search` Behind `ToolSearch` (5th Deferred Built-in)
- Keep web search deferred as `builtin__web_search` under `ToolSearch` (directly callable via `ToolSearch`, `Batch`, `McpBatch`, `McpScript`), avoiding further top-level schema growth.
- Schema matches Claude Code's `WebSearch` ergonomics (`query`, `max_results`, `allowed_domains`, `blocked_domains`, `time_range`) with host-suffix domain filtering, URL deduplication, and structured `[Title](URL)` sources.
- Keyless DuckDuckGo HTML/Lite primary, optional `[web_search]` provider overrides (`searxng`, `brave`, `tavily`, `serper`), and optional local Chrome/Chromium headless fallback only when keyless HTTP search is rate-limited/blocked. Explicit CAPTCHA/anti-bot pages stop cleanly without attempting bypasses.

### 3. Bidirectional Task-Event Linkage & Live Task Detail Endpoint
- Record `origin_event_id` and `completion_event_id` on `ManagedTask` / `TaskSummary`.
- Expose loopback-only `GET /api/local/tasks/{task_id}/detail` returning linked `origin_event`, `completion_event`, and a synthesized `live_task` payload so every row in `Tasks & Sessions` (running, completed, failed, stopped, or evicted from the event ring buffer) opens seamlessly inside `#event-detail-modal` with header source-switcher pills.

### 4. Human-Readable Field Terminal Viewer in Event Detail Modal
- Add a **`Terminal`** tab inside `#event-detail-modal` alongside `Response`, `Request`, and `Raw JSON` so humans can read escaped multiline strings (such as Python tracebacks, `McpScript` stderr/stdout, `preview`, `content[0].text`, `output_lines`, or `arguments.code`) without deciphering single-line `\n`-escaped JSON strings.
- Provides a segmented **Object** selector (`Response` | `Request` | `Raw JSON`), an auto-discovered nested **Field** dropdown sorted to prioritize multiline text and string arrays (smart auto-selection on open), optional **Line #**, **Wrap**, and **Unescape `\n`** toggles, subtle error/section-header tinting, `Copy Terminal`, and strict adherence to the modal's `Show Secrets` toggle (Invariant #9).

### 5. Hardened `McpScript` `LacaClient` SDK & Agent Documentation
- Make Python & JS `mcp.log(*args, sep=" ", level=None, **kwargs)` / `mcp.log(...args)` variadic like `print()`/`console.log()`, relax keyword-only traps on `mcp.tools` and `mcp.batch`, support `**kwargs` on `mcp.call`/`mcp.result`, add cross-language snake_case/camelCase checkpoint aliases, and document exact SDK signatures and examples in `McpScript`'s tool description, `initialize.instructions`, Python `TypeError` stderr hints, and `docs/tools-reference.md`.

---

## Consequences

- Top-level `tools/list` now advertises **16** static tools and `ToolSearch` advertises **5** deferred built-ins (`builtin__git_status`, `builtin__git_diff`, `builtin__file_undo`, `builtin__web_fetch`, `builtin__web_search`).
- Single-binary distribution (`ADR-0001`), strict loopback isolation (`ADR-0003`), sub-60s responsiveness (`ADR-0005`), and redacted secret defaults remain intact with zero added frontend runtime binaries.
