# GitHub Copilot Instructions

Follow [AGENTS.md](../AGENTS.md) as the single source of truth for coding rules, commands, module boundaries, and non-negotiable security/protocol invariants in this repository.

Key checks before finalizing any edit:
- Preserve the static 13-tool surface (`src/tools/mod.rs`) and `additionalProperties: false` schemas.
- Enforce `is_strict_local_request` on `/` and `/api/local/*` and `PathGuard` on all filesystem/shell paths.
- Keep CLI stdout/stderr redacted (no MCP URLs, Approval PINs, OAuth secrets, tunnel login URLs, or personal local paths).
- Run `cargo test` and verify cross-platform compatibility (Windows + macOS + Linux).
