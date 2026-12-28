# `laca` Documentation

Complete user, operator, and maintainer documentation for **LACA** (`local-agentic-coding-assistant-mcp`), a single-binary Rust MCP server connecting **Gemini Web**, **ChatGPT Web**, **Claude Web**, and **Grok Web** (plus local MCP clients) to your machine with automated Tailscale Funnel tunneling, built-in OAuth 2.1, Tree-sitter RepoMap + hybrid RAG, local Skills, and a 15-tool hybrid batch & Code Mode harness.

---

## Start Here by Goal

| If you want to… | Read |
| :--- | :--- |
| Install `laca` (without installing Rust) and finish your first setup in 2 minutes | [Getting Started](getting-started.md) |
| Link `laca` to **Gemini Web** (`gemini.google.com/devmode` or Connected Apps) | [Gemini Web Setup Guide](gemini-web-setup.md) |
| Link `laca` to **ChatGPT Web** (`chatgpt.com/plugins`) | [ChatGPT Web Setup Guide](chatgpt-web-setup.md) |
| Link `laca` to **Claude Web** (`claude.ai/plugins`) | [Claude Web Setup Guide](claude-web-setup.md) |
| Link `laca` to **Grok Web** (`grok.com` -> Settings -> Connect Apps) | [Grok Web Setup Guide](grok-web-setup.md) |
| Look up every parameter, limit, and safety annotation for all 15 tools | [15-Tool Harness Reference](tools-reference.md) |
| Configure `config.toml`, CLI flags, environment variables, or OS autostart | [Configuration & CLI Reference](configuration.md) |
| Fix connection errors (`1005`, `1178`, `1280`), tunnel issues, or tool errors | [Troubleshooting](troubleshooting.md) |

---

## Engineering & Architecture Documentation

| Document | Type | Covers |
| :--- | :--- | :--- |
| [CONTEXT.md](../CONTEXT.md) | Domain Model | Ubiquitous language, actors, system invariants, and module seams |
| [Architecture Overview](architecture.md) | Explanation | System topology, module map, request lifecycles, state & persistence, release matrix |
| [MCP & OAuth 2.1 Protocols](protocols-oauth-mcp.md) | Reference | Streamable HTTP (`2025-11-25`..`2025-03-26`), stdio parity, RFC 9728/8414/7591, PKCE, non-rotating refresh tokens |
| [Tunneling Engine](tunneling.md) | Explanation | Tailscale Funnel zero-admin userspace bootstrap, auth/Funnel-enable flows, wake watchdog, Cloudflared HTTP/2 fallback |
| [RepoMap, Hybrid RAG & Skills](rag-repomap-skills.md) | Explanation | Native Tree-sitter AST, IDF PageRank, Okapi BM25 + dense RRF, global + dynamic per-CWD `SKILL.md`, RTK compaction |
| [Security Model](security-model.md) | Explanation | Threat model over public HTTPS, OAuth + PIN + redirect allowlist, loopback isolation, `PathGuard`, broad-root guard |
| [Reverse-Engineering Findings](reverse-engineering.md) | Evidence Record | Empirical findings from Gemini Web, OpenClaude v0.38.0, Antigravity CLI, and 9Router v0.5.128 that shaped `laca` |
| [Architecture Decision Records](adr/README.md) | ADR Log | 18 numbered ADRs (`ADR-0001` through `ADR-0018`) recording every major architectural decision and trade-off |
