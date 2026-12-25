# ADR-0009: Interactive Arrow-Key 3-Step Setup Wizard and Opt-In Gemini Confirmation Relaxation

- **Status**: Accepted
- **Date**: 2026-12-22
- **Context**: The initial `laca setup` wizard used manual `stdin` line prompts (`tailscale / cloudflared / none`, `y/N`, `Y/n`) plus a workspace path prompt. Typing provider names and yes/no answers is typo-prone and feels dated compared to modern CLIs; once workspaces were removed (`ADR-0008`), setup reduces cleanly to three discrete choices. Additionally, Gemini Web's confirmation cards are driven by snapshotted MCP tool annotations (`destructiveHint` / `openWorldHint`), so users need an explicit choice between safe confirmation prompts and relaxed personal-machine flow.

## Decision

1. Replace manual `prompt_line` prompts in `laca setup` (`src/main.rs`) with native terminal **arrow-key select menus (`↑`/`↓` + `Enter`, `Esc` to cancel)** powered by `dialoguer::Select` (`ColorfulTheme`) + `console`, with automatic non-TTY / `--non-interactive` fallback.
2. Limit interactive `laca setup` strictly to **three select prompts**, pre-selecting the user's current `config.toml` values on re-runs:
   1. **Select tunnel provider** (`Tailscale Funnel`, `Cloudflare Tunnel`, `None`).
   2. **Relax Gemini Web confirmation popups?** (`No` — standard confirmations [Recommended] / `Yes` — `trust_annotations = true`).
   3. **Start server & tunnel now?** (`Yes` / `No`).
3. Keep standard MCP safety annotations (`trust_annotations = false`) as the default, and print a reminder to click **Sync schema** in `https://gemini.google.com/devmode` whenever `trust_annotations` changes (since Gemini Web statically caches `tools/list`).

## Alternatives Considered

1. **Keep text-based `read_line` prompts**: Higher typo rate, poor discoverability of option trade-offs.
2. **Full-screen `ratatui` TUI**: Overkill for a 3-question setup flow; adds binary size and loses scrollback output of the printed MCP URL and Setup PIN.
3. **Default `trust_annotations = true`**: Unsafe default for remote cloud-to-local execution across any directory.

## Consequences

- **Positive**: Fast, zero-typo setup in under 10 seconds across Windows PowerShell 5.1, Windows Terminal, macOS, and Linux, while remaining fully scriptable via `--non-interactive --tunnel ... --trust-annotations --no-start`.
- **Negative / Trade-offs**: Adds two lightweight crates (`dialoguer`, `console`).
