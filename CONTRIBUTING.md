# Contributing to `laca`

Thank you for helping improve `laca` for the personal, educational, and community ecosystem.

## License Agreement for Contributions

`laca` is licensed under the **[PolyForm Noncommercial License 1.0.0](LICENSE)** (personal, educational, research, and noncommercial community use only; commercial use is prohibited without separate permission from Rizky Sugiharto). By submitting a pull request, you agree that your contribution may be distributed under the same license.

## Before You Start

1. Read [AGENTS.md](AGENTS.md) for non-negotiable invariants and commands.
2. Read [CONTEXT.md](CONTEXT.md) for canonical terminology (for example: `13-tool hybrid batch harness`, `PathGuard`, `Loopback Control Plane`).
3. Check relevant Architecture Decision Records under [docs/adr/](docs/adr/README.md).
4. For large feature ideas or changes to the 13-tool catalog, open an issue first to align on design.

## Local Development Setup

Prerequisites:
- Rust stable toolchain (edition 2024 support)
- Git
- Optional: Node.js >= 18 if touching `npm/`

```sh
git clone https://github.com/RizkySugiharto/laca-mcp.git
cd laca-mcp
cargo test
cargo build --release
```

## Making Changes

- Keep changes focused and minimal; avoid unrelated rewrites.
- Preserve cross-platform support (Windows PowerShell/paths + macOS/Linux POSIX).
- Never commit `oauth_state.json`, `sessions_state.json`, personal filesystem paths, real Tailscale URLs, or unmasked screenshots.
- Keep `tools/list` frozen at the 13 flat, `additionalProperties: false` tools unless approved via a new ADR.
- When changing behavior, schemas, or CLI flags, update `CONTEXT.md` and the corresponding guide in `docs/`.

## Verification Checklist

Before opening a pull request:

- [ ] `cargo check --all-targets` passes
- [ ] `cargo test` passes
- [ ] Security invariants in [AGENTS.md](AGENTS.md) remain intact (especially `is_strict_local_request`, `PathGuard`, and redacted CLI logs)
- [ ] Docs updated if user-facing behavior changed
- [ ] Screenshots or logs attached to the PR contain zero secrets or personal paths

## Reporting Bugs or Suggesting Features

Use the structured issue templates under `.github/ISSUE_TEMPLATE/`. For security vulnerabilities, see [SECURITY.md](SECURITY.md) instead of opening a public issue.
