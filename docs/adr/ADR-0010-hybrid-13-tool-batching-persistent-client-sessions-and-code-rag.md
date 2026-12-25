# ADR-0010: Hybrid 13-Tool Batch Harness, Persistent OAuth Client Sessions, and Code-RAG Upgrade

- **Status**: Accepted
- **Date**: 2026-12-23
- **Supersedes / Extends**: Extends ADR-0004 (12-tool surface -> 13-tool hybrid batch surface), ADR-0005 (`Monitor` coalesced polling), ADR-0006 (Code-RAG `RepoMap` snippets + config indexing), and ADR-0007 (parallel read lanes + long-horizon `Agent` briefs).
- **Context**: Live Gemini Web field telemetry (`http://127.0.0.1:3789/` event logs, Gemini Web `boq-gemini-web-uiserver` bundle analysis, and multi-turn coding sessions) revealed five compounding bottlenecks causing Gemini Web to exhaust its per-turn tool-call ceiling (~12–25 calls/turn):
  1. **Stateless/sharded `Mcp-Session-Id` churn**: Google's cloud backend issues multiple `mcp.initialize` sessions even mid-turn, breaking `Mcp-Session-Id`-keyed `read_files` and `cwd` (triggering spurious *"must be read before editing"* errors).
  2. **`Monitor(poll)` 0ms-return storms**: `poll_delta` broke out of `wait_ms` on the first buffered line and capped output at 150 lines, burning 4–8 tool calls draining a single build.
  3. **Single-op atomicity**: All 12 tools accepted only one file/pattern/edit/command per call.
  4. **Slow artifact-crawling `Grep`**: Single-threaded `Grep` statted all files upfront and scanned `dist/`, `.netlify/`, `.output/`, and lockfiles (hitting 52s latency).
  5. **Signature-only `RepoMap` & serial `Agent` calls**: `RepoMap` omitted config manifests (`package.json`, `*.toml`, `*.yaml`) and symbol bodies, forcing many follow-up `Read` calls; `Agent` lacked structured long-horizon brief fields, parallel read-only execution lanes, and non-interactive `agy`/`openclaude` CLI mode flags.

## Decision

1. **Hybrid 13-Tool Surface**:
   - Upgrade existing tools in-place with backward-compatible native batch parameters (`Read.files`, `Write.files`, `Edit.edits` + `verify_command`, `Glob.patterns`, `Grep.queries`, `Bash.commands` + `parallel`, `Skill.skills`).
   - Add a 13th declarative JSON **`Batch`** tool (`src/tools/batch.rs`) supporting up to 25 steps, `mode: "auto" | "parallel" | "sequential"` (concurrent read-only lane + sequential mutating lane), `stop_on_error` / per-step `on_error`, and a `<=48s` wall-clock cap that clamps inner `Bash`/`Monitor` waits so slow steps auto-background cleanly.
   - Expose `batch::execute_scoped` to `Agent` with zero static/runtime path to `Agent` (enforcing Invariant #8 at the Rust type level).
2. **OAuth `client_id`-Scoped Persistent Sessions**:
   - `OAuthStore::verify_bearer_client` resolves the authenticated OAuth `client_id`; HTTP `/mcp` maps stateful `SessionState` (`cwd`, `read_files`, `undo_stack`) to `client:<client_id>` while still echoing the wire `Mcp-Session-Id` header.
   - Persist `client:*` sessions (`cwd` + bounded 500-entry `read_files`) atomically to `<data_dir>/sessions_state.json`, surviving both Gemini Web worker rotations and `laca` restarts.
3. **Coalesced `Monitor` + 45s `Bash` Default**:
   - `Monitor(action="poll")` defaults to `wait_for_exit = true` (default `wait_ms = 30000`, max `45000`) and drains all completed lines through RTK compaction/spillover in 1 call.
   - Raise `Bash` default foreground timeout to `45000ms` (max `48000ms`).
4. **Parallel Artifact-Aware `Grep` + Full Code-RAG `RepoMap`**:
   - Rewrite `Grep` with `WalkBuilder::build_parallel()`, default build-artifact/lockfile/minified exclusions (unless explicitly targeted), early stop at `offset + head_limit`, and a `15s` per-query safety deadline.
   - Upgrade `RepoMap` (`cache_version = 2`) with AST `end_line` spans, config/manifest indexing (`*.toml`, `*.json`, `*.yaml`, `*.md`), adaptive query routing (`ExactSymbol` / `ConfigOrDeploy` / `HybridNaturalLanguage`), and `include_snippets` + `context_lines` context-enrichment windows.
5. **Dual-Mode `Agent` + Budget-Aware `instructions`**:
   - Add structured `/long-horizon-prompting` fields (`success_criteria`, `non_counting`, `verification_checklist`), parallel read-only tool lanes inside `run_http_agent_loop`, and proper non-interactive CLI flags (`agy --mode plan|accept-edits --print-timeout 300s`, `openclaude --permission-mode plan|acceptEdits --max-turns N --no-session-persistence`).
   - Update `initialize.instructions` with concise Gemini Web tool-call budget rules.

## Consequences

- **Positive**: Multi-file coding/debugging turns drop from ~15–25 tool calls to ~2–5 tool calls; rotating Gemini Web backend workers no longer break `Read`-before-`Edit`; `Grep` drops from multi-second artifact crawls to sub-second parallel search; `Monitor` drains builds in 1 call.
- **Trade-offs**: Existing Gemini Web users must click **Sync schema** once in `https://gemini.google.com/devmode` to snapshot the 13th `Batch` tool and updated optional batch parameters.
