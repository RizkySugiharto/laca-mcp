# Architecture Overview

System design, module map, request lifecycles, concurrency model, and packaging architecture for `laca`.

See [CONTEXT.md](../CONTEXT.md) for canonical terminology and system invariants, and [docs/adr/](adr/README.md) for the rationale behind every architectural choice.

---

## 1. System Topology

```mermaid
flowchart LR
    GW["Gemini Web (Google Cloud MCP Client)"]
    STDIO["Local IDE / CLI (agy, OpenClaude, Claude Code)"]
    TF["Tailscale Funnel / Cloudflared (Public HTTPS :443)"]

    subgraph LocalPC["Local Machine (single laca Rust binary)"]
        HTTP["Axum HTTP Server (127.0.0.1:3789)"]
        OAUTH["OAuthStore (OAuth 2.1 + PKCE + DCR)"]
        UI["Loopback Control Plane (/ and /api/local/*)"]
        DISP["MCP JSON-RPC Dispatcher (dispatch_rpc)"]
        STD["Stdio Loop (laca stdio)"]
        TOOLS["12-Tool Harness"]
        GUARD["PathGuard + Broad-Root Guard"]
        STATE["AppState (Sessions, Read Registry, Undo, Tasks)"]
        RAG["RepoMap (Tree-sitter + PageRank + BM25/Dense RRF)"]
        SKILLS["SkillRegistry (Global + Dynamic Per-CWD)"]
        SPILL["SpilloverStore (RTK Compactor + snip_id + Notes)"]
        DOWN["DownstreamMcpHub (mcp_config.json / Claude)"]
        AGENT["Agent Runner (9Router / Ollama / API / CLI)"]
    end

    GW -- "HTTPS POST /mcp + Bearer" --> TF
    TF -- "Proxy to loopback" --> HTTP
    HTTP --> OAUTH
    HTTP -. "Strict loopback TCP peer only" .-> UI
    HTTP --> DISP
    STDIO -- "stdin/stdout JSON-RPC" --> STD
    STD --> DISP
    DISP --> TOOLS
    TOOLS --> GUARD
    TOOLS --> STATE
    TOOLS --> RAG
    TOOLS --> SKILLS
    TOOLS --> SPILL
    TOOLS --> DOWN
    TOOLS --> AGENT
```

---

## 2. Crate & Module Map

```text
src/
├── main.rs               # Clap CLI, 4-step arrow-key setup wizard, laca recommend, HTTP/stdio entrypoints
├── lib.rs                # Library module exports (reused by tests/e2e_mcp.rs)
├── config.rs             # AppConfig TOML schema, defaults, default_session_cwd(), secret resolution
├── state.rs              # AppState, SessionState, ReadRecord, UndoSnapshot, BackgroundTaskManager
├── security.rs           # PathGuard (any-dir + oauth_state.json/device/shell guards), is_strict_local_request()
├── oauth.rs              # OAuth 2.1 + PKCE S256 + RFC 7591 DCR + non-rotating refresh tokens
├── compress.rs           # rtk_compress(), 60/40 head_tail_preview(), SpilloverStore, MemoryNote
├── skills.rs             # Two-tier SkillRegistry (global cache + dynamic per-CWD project overlay)
├── autostart.rs          # Cross-OS login autostart (Windows VBS, macOS LaunchAgent, Linux .desktop)
├── mcp/
│   ├── mod.rs            # Transport-agnostic JSON-RPC dispatcher (initialize, tools/*, resources/*, prompts/*)
│   ├── http.rs           # Axum router: /mcp, /mcp/v1, /.well-known/*, /oauth/*, /health, /api/local/*
│   ├── stdio.rs          # Newline-delimited JSON-RPC stdio transport
│   ├── instructions.rs   # Builds initialize.instructions injected into Gemini Web's system prompt
│   └── downstream.rs     # DownstreamMcpHub: imports local MCP configs, lazy stdio/HTTP clients, BM25 search
├── recommendations/
│   ├── mod.rs            # Plug-and-play RecommendedMcp trait, registry, MultiSelect & reconciliation flow
│   ├── deps.rs           # OS/session detection, binary/Node probing, confirmed package-manager installer, npm pre-cache
│   └── computer_use.rs   # Curated plugin for @zavora-ai/computer-use-mcp (desktop GUI control)
├── rag/
│   ├── mod.rs            # Code-aware Okapi BM25, Reciprocal Rank Fusion (k=60), optional /v1/embeddings
│   └── repomap.rs        # 8-language Tree-sitter AST tagger, IDF PageRank, mtime+size disk cache
├── tools/
│   ├── mod.rs            # Static 14-tool JSON schemas, safety annotations, tools/call router
│   ├── batch.rs          # Up to 25-step local/direct-MCP pipeline (auto/parallel/sequential, delay_ms)
│   ├── mcp_batch.rs      # Up to 100-step external MCP sequential/parallel pipeline with Monitor auto-backgrounding
│   ├── read.rs           # Line-numbered reads, 45 KiB cap, unchanged-file dedup stub
│   ├── write.rs          # Atomic temp-rename write, read-before-overwrite check, undo snapshot, secret warn
│   ├── edit.rs           # Exact + curly-quote replace, LF/CRLF preservation, unified diff, undo snapshot
│   ├── glob.rs           # In-process ignore + globset mtime-sorted file finder + broad-root guard
│   ├── grep.rs           # In-process ripgrep (grep-regex + grep-searcher) + broad-root guard
│   ├── bash.rs           # Auto-OS shell, persistent cd/cwd capture, auto-background <45s, RTK spillover
│   ├── monitor.rs        # Start, cursor-based long-poll (<=40s), list, stop background tasks
│   ├── repomap_tool.rs   # RepoMap tool entrypoint + broad-root guard
│   ├── skill_tool.rs     # Dynamic per-session Skill search/list/render
│   ├── snip.rs           # Spillover slice/search/summarize/prune + working-memory notes
│   ├── tool_search.rs    # Downstream MCP + local Skill + deferred built-ins search & direct invoke
│   └── agent.rs          # Native Rust OpenAI-compat tool loop + CLI delegation + git worktree isolation
├── tunnel/
│   ├── mod.rs            # Tunnel provider dispatcher + live TunnelStatus updates
│   ├── tailscale.rs      # Tailscale detection, rootless download/MSI unpack, login/Funnel state machine, watchdog
│   └── cloudflared.rs    # Cloudflared auto-download (magic-byte check), HTTP/2 Quick/Named tunnel supervisor
└── ui/
    └── mod.rs            # Embedded dark-mode loopback dashboard HTML, OAuth consent HTML, /api/local/* handlers
```

---

## 3. Request & Execution Lifecycles

### Inbound MCP Tool Call (`POST /mcp`)
1. **Authentication (`check_mcp_auth`)**: Validates `Authorization: Bearer <token>` against `OAuthStore` using constant-time comparison (`subtle::ConstantTimeEq`). Missing/invalid tokens receive `401 Unauthorized` with RFC 9728 `WWW-Authenticate` pointing to `/.well-known/oauth-protected-resource`.
2. **Session Binding**: Extracts `Mcp-Session-Id` header (or mints `mcp-<uuid>`) and echoes it in the response header.
3. **JSON-RPC Dispatch (`dispatch_rpc`)**: Routes `initialize`, `ping`, `tools/list`, `tools/call`, `resources/list`, `resources/read`, `prompts/list`, `prompts/get`. Records latency and error status into the 200-entry ring buffer (`AppState::events`).
4. **Tool Execution**: Resolves paths via `PathGuard` relative to `SessionState::cwd`, applies `SpilloverStore::compact_or_spill` on large payloads, and returns MCP `content: [{ type: "text", text }]`.
5. **Response Framing**: Returns `application/json` by default, or `text/event-stream` (`event: message\ndata: ...\n\n`) when the client `Accept` header requests only SSE.

### Long-Running Task Auto-Backgrounding (`Bash` / `Monitor` / `Agent`)
- Every shell execution and subagent run registers a `ManagedTask` in `BackgroundTaskManager` backed by a `tokio::sync::Notify` signal and a `oneshot` cancellation channel.
- Foreground `Bash` waits up to `min(timeout_ms, 45_000)` ms (default `35_000`); `Agent` waits up to `min(sync_wait_ms, 44_000)` ms (default `38_000`).
- If the task finishes in time, output returns inline (with RTK compression and spillover if oversized).
- If still running at the deadline, the tool returns a `task_id` / `agent_id` immediately — keeping every HTTP round-trip safely under Gemini Web's 60-second client timeout — while the background Tokio task continues collecting output lines up to a 30-minute safety cap.

---

## 4. Concurrency & Locking Model

- Shared `AppState` is wrapped in `Arc<AppState>` across Axum handlers, stdio loops, tunnel watchdogs, and background Tokio tasks.
- Short-lived synchronous state (`config`, `guard`, `skills`, `sessions`, `bg_tasks`, `tunnel_status`, `events`, `OAuthStore`, `SpilloverStore`) uses `parking_lot::RwLock` (never held across `.await` points).
- Async I/O resources inside `DownstreamMcpHub` (child `stdin`/`stdout` pipes and HTTP session handles) use `tokio::sync::Mutex` scoped per downstream server so slow downstream servers never block unrelated tool calls.

---

## 5. Build, Release & Distribution

- **Release profile** (`Cargo.toml`): `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"` — produces a single ~17 MB static binary (`laca.exe` on Windows).
- **CI Release Matrix** (`.github/workflows/release.yml`): Builds `x86_64-pc-windows-msvc` (`.zip`), `aarch64-apple-darwin`, `x86_64-apple-darwin`, and `x86_64-unknown-linux-gnu` (`.tar.gz`) with `SHA256SUMS.txt`.
  - *Note for maintainers*: `install/install.ps1`, `install/install.sh`, and `npm/bin/laca.mjs` default to `RizkySugiharto/laca-mcp`; confirm `aarch64` Linux/Windows release matrix targets before publishing public GitHub Releases.
