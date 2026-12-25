# `laca` — Local Agentic Coding Assistant MCP

A single-binary **Rust** MCP server that connects **Gemini Web** (`gemini.google.com`) — and local stdio MCP clients — directly to your computer with **zero manual Tailscale setup**, **zero Rust install required**, **any-directory access**, and a lean **12-tool coding harness**.

---

## Key Capabilities

- **Gemini Web Connected Apps Native**: Streamable HTTP (`2025-11-25`..`2025-03-26`, `GET /mcp -> 405`), embedded **OAuth 2.1 + PKCE (`S256`) + RFC 7591 DCR** with non-rotating persistent refresh tokens, 6-digit Setup PIN approval, and explicit confirmation annotations.
- **Minimal 12-Tool Harness Across Any Local Directory**: `Read`, `Write`, `Edit`, `Glob`, `Grep` (in-process ripgrep), `Bash` (auto-OS shell + persistent `cd`/`cwd` + `<45s` auto-background), `Monitor` (cursor-based long-poll), `RepoMap` (native 8-language Tree-sitter AST + IDF PageRank + Okapi BM25 / dense RRF), `Skill` (global + dynamic per-CWD `SKILL.md`), `snip` (RTK compaction + spillover slicer + working-memory notes), `ToolSearch` (downstream local MCP aggregator + deferred utilities), and `Agent` (local-first subagent loop + git worktree isolation).
- **Streamlined Arrow-Key Setup & Zero-Admin Tunneling**: `laca setup` uses `↑`/`↓` + `Enter` menus for **Tunnel provider** (`Tailscale Funnel` / `Cloudflare Tunnel` / `None`), **Relax Gemini Web confirmations**, and **Start now?** — automatically provisioning rootless Tailscale Funnel (with sleep/wake watchdog) or Cloudflared HTTP/2 fallback.

---

## Quick Start (No Rust Required)

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.ps1 | iex
laca setup
```

```sh
# macOS / Linux
curl -fsSL https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.sh | sh
laca setup
```

Or run via `npx` (Node.js >= 18):

```sh
npx laca-mcp setup
```

Then paste the printed `https://<your-node>.ts.net/mcp` URL into **https://gemini.google.com/devmode** (leave Client ID/Secret blank) and approve with the 6-digit PIN printed in your terminal or shown at `http://127.0.0.1:3789/`.

---

## Documentation

Browse the full documentation hub in **[docs/README.md](docs/README.md)**:

- **User & Operator Guides**:
  - [Getting Started](docs/getting-started.md) — installation, 3-step interactive setup, verification, OS autostart
  - [Gemini Web Setup Guide](docs/gemini-web-setup.md) — Developer Mode / Connected Apps OAuth 2.1 linking, `Sync schema`, confirmation modes
  - [Configuration & CLI Reference](docs/configuration.md) — all subcommands, `config.toml` defaults, env vars, local `stdio` config
  - [Troubleshooting](docs/troubleshooting.md) — `case 1005`/`1178`/`1280`, tunnels, OAuth PIN, broad-root & stale-read guardrails
- **Architecture & Engineering**:
  - [CONTEXT.md](CONTEXT.md) — canonical domain model, ubiquitous language, actors, invariants, and module seams
  - [Architecture Overview](docs/architecture.md) — topology diagram, crate layout, request lifecycles, concurrency model
  - [12-Tool Harness Reference](docs/tools-reference.md) — exact schemas, bounds, annotations, and deferred built-ins
  - [MCP & OAuth 2.1 Protocols](docs/protocols-oauth-mcp.md) — wire sequence, route table, RFC 9728/8414/7591 details
  - [Tunneling Engine](docs/tunneling.md) — Tailscale Funnel userspace state machine, watchdog, Cloudflared HTTP/2
  - [RepoMap, Hybrid RAG & Skills](docs/rag-repomap-skills.md) — Tree-sitter + PageRank + BM25/RRF, two-tier `SKILL.md`, RTK spillover
  - [Security Model](docs/security-model.md) — public-tunnel threat model, loopback control plane, `PathGuard`
  - [Reverse-Engineering Findings](docs/reverse-engineering.md) — empirical findings from Gemini Web, OpenClaude, Antigravity CLI, and 9Router
  - [Architecture Decision Records](docs/adr/README.md) — `ADR-0001` through `ADR-0009`

---

## Building & Testing from Source

```sh
cargo test
cargo build --release
# Single standalone binary: target/release/laca (or target\release\laca.exe)
```
