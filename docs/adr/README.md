# Architecture Decision Records (`docs/adr/`)

Numbered log of load-bearing architectural decisions made while designing and building `laca`. Future contributors and AI agents should read relevant ADRs before proposing refactors that cross these seams.

| ID | Title | Status | Primary Seams |
| :--- | :--- | :--- | :--- |
| [ADR-0001](ADR-0001-single-static-rust-binary.md) | Single Static Rust Binary (`laca`) with Zero-Rust-Install Distribution | Accepted | `Cargo.toml`, `install/`, `npm/`, `.github/workflows/release.yml` |
| [ADR-0002](ADR-0002-streamable-http-and-embedded-oauth21.md) | Streamable HTTP (`/mcp`) and Embedded OAuth 2.1 + PKCE + DCR | Accepted | `src/mcp/http.rs`, `src/oauth.rs`, `src/mcp/mod.rs` |
| [ADR-0003](ADR-0003-automated-tailscale-funnel-and-loopback-control-plane.md) | Automated Tailscale Funnel, Cloudflared Fallback, and Loopback-Only Control Plane | Accepted | `src/tunnel/`, `src/security.rs`, `src/ui/mod.rs` |
| [ADR-0004](ADR-0004-minimal-12-tool-surface-and-toolsearch-aggregator.md) | Fixed 12-Tool Harness Surface and `ToolSearch` Downstream MCP Aggregator | Accepted | `src/tools/mod.rs`, `src/tools/tool_search.rs`, `src/mcp/downstream.rs` |
| [ADR-0005](ADR-0005-bounded-sync-execution-monitor-and-snip-compaction.md) | Sub-60s Bounded Sync Windows, `Monitor` Cursor Polling, and `snip` RTK Compaction | Accepted | `src/state.rs`, `src/compress.rs`, `src/tools/{bash,monitor,snip}.rs` |
| [ADR-0006](ADR-0006-native-treesitter-repomap-and-hybrid-rag.md) | Native Rust Tree-sitter `RepoMap`, IDF PageRank, and BM25/Dense RRF Hybrid RAG | Accepted | `src/rag/{mod,repomap}.rs`, `src/tools/repomap_tool.rs` |
| [ADR-0007](ADR-0007-local-first-subagent-loop-and-worktree-isolation.md) | Local-First Rust `Agent` Subagent Loop and Git Worktree Isolation | Accepted | `src/tools/agent.rs` |
| [ADR-0008](ADR-0008-any-directory-access-pathguard-and-dynamic-skills.md) | Unrestricted Any-Directory Access, `PathGuard` Invariants, Dynamic Per-CWD Skills, and Broad-Root Guard | Accepted | `src/config.rs`, `src/security.rs`, `src/skills.rs`, `src/tools/` |
| [ADR-0009](ADR-0009-arrow-key-three-step-setup-and-confirmation-annotations.md) | Interactive Arrow-Key 3-Step Setup Wizard and Opt-In Gemini Confirmation Relaxation | Accepted | `src/main.rs`, `src/tools/mod.rs`, `src/ui/mod.rs` |
| [ADR-0010](ADR-0010-hybrid-13-tool-batching-persistent-client-sessions-and-code-rag.md) | Hybrid 13-Tool Batch Harness, Persistent OAuth Client Sessions, and Code-RAG Upgrade | Accepted | `src/tools/batch.rs`, `src/state.rs`, `src/mcp/http.rs`, `src/rag/repomap.rs`, `src/tools/` |
| [ADR-0011](ADR-0011-downstream-mcp-resilience-prewarm-npx-fastpath-and-async-handoff.md) | Downstream MCP Resilience: Layered Deadlines, Cached-`npx` Fast-Path, Disk Schema Cache, Pre-Warm & Async Handoff | Accepted | `src/mcp/downstream.rs`, `src/tools/tool_search.rs`, `src/config.rs`, `src/state.rs`, `src/ui/mod.rs` |
| [ADR-0012](ADR-0012-multi-client-oauth-redirect-allowlist-and-rfc9207-issuer.md) | Multi-Client OAuth 2.1 Redirect Allowlist and RFC 9207 Issuer Parameter | Accepted | `src/oauth.rs`, `src/mcp/http.rs`, `src/config.rs` |
| [ADR-0013](ADR-0013-package-manager-first-tailscale-bootstrap.md) | Package-Manager-First Tailscale Bootstrap and System-Safe Funnel Activation | Accepted | `src/tunnel/tailscale.rs`, `src/config.rs`, `src/main.rs` |
| [ADR-0014](ADR-0014-plug-and-play-mcp-recommendations-and-dep-installer.md) | Plug-and-Play MCP Recommendations Catalog and Confirmed Dependency Installer | Accepted | `src/recommendations/`, `src/main.rs`, `src/config.rs` |
| [ADR-0015](ADR-0015-mcp-batch-external-tool-pipelines-and-discovery.md) | `McpBatch` 14th Tool for High-Capacity External MCP Pipelines and Richer Discovery | Accepted | `src/tools/mcp_batch.rs`, `src/tools/{mod,batch,tool_search,agent}.rs`, `src/mcp/{downstream,instructions}.rs` |
| [ADR-0016](ADR-0016-mcp-script-code-mode-and-declarative-loops.md) | `McpScript` Programmatic Code Mode, Declarative `McpBatch` Loops, and Setup Runtime Bootstrap | Accepted | `src/tools/mcp_script.rs`, `src/tools/mcp_batch.rs`, `src/tools/{mod,batch,agent,tool_search}.rs`, `src/config.rs`, `src/recommendations/` |
| [ADR-0017](ADR-0017-anti-call-limit-architecture-universal-agent-compact-discovery-and-budget-telemetry.md) | Anti-Call-Limit Architecture: Universal Unlimited `Agent`, Compact Discovery, Ergonomic `McpScript`, and Call-Budget Telemetry | Accepted | `src/tools/{agent,tool_search,mcp_script,monitor,mod}.rs`, `src/mcp/{mod,instructions}.rs`, `src/state.rs`, `src/config.rs` |
