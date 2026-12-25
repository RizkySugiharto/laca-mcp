# ADR-0001: Single Static Rust Binary (`laca`) with Zero-Rust-Install Distribution

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: `laca` must deliver maximum local performance for file search, AST parsing, output compaction, and concurrent background tasks while remaining effortless for end users who do **not** have Rust installed.

## Decision

Build `laca` (crate `local-agentic-coding-assistant-mcp`) as a **single compiled Rust binary** embedding every runtime capability in-process — Axum HTTP server, OAuth 2.1, `ignore` + `globset` + `grep-regex` + `grep-searcher` (in-process ripgrep), native `tree-sitter` C/C++ grammars (8 languages), Okapi BM25, and the embedded HTML/JS/CSS loopback dashboard. Distribute prebuilt platform binaries via GitHub Releases, OS installer scripts (`install/install.ps1`, `install/install.sh`), and a zero-build thin Node launcher (`npm/bin/laca.mjs` -> `npx laca-mcp`).

## Alternatives Considered

1. **Node.js / TypeScript server**: Faster to ship via `npm`, but requires external `rg` binary, slower WASM `web-tree-sitter`, higher idle RSS memory, and heavier runtime dependencies.
2. **Go binary**: Fast static compilation, but `tree-sitter` CGo cross-compilation across Windows/macOS/Linux is more fragile than Rust's `cc` + `tree-sitter-*` crate ecosystem.
3. **Require `cargo install`**: Breaks the zero-Rust-install requirement for end users.

## Consequences

- **Positive**: ~17 MB single executable (`target/release/laca.exe`) with instant startup, zero external `rg`/Python/Node runtime requirements, and native-speed AST + ripgrep execution.
- **Negative / Trade-offs**: Full release builds with thin LTO take several minutes; CI must maintain multi-OS build targets in `.github/workflows/release.yml` aligned with `install.sh` and `npm/bin/laca.mjs`.
