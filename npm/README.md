# `laca-mcp` — Zero-Rust-Install Launcher for LACA

Thin Node.js launcher for **[LACA (Local Agentic Coding Assistant MCP)](https://github.com/RizkySugiharto/laca-mcp)** — a single-binary Rust MCP server that connects **Gemini Web** (`gemini.google.com`), **ChatGPT Web** (`chatgpt.com`), **Claude Web** (`claude.ai`), **Grok Web** (`grok.com`), and local stdio MCP clients directly to your computer with embedded OAuth 2.1 + 6-digit PIN security, automated Tailscale Funnel or Cloudflare Tunnel, Tree-sitter RepoMap, local `SKILL.md` workflows, and a 15-tool hybrid batch & Code Mode harness.

## Quick Start

Requires **Node.js >= 18** (no Rust toolchain needed):

```sh
npx laca-mcp setup
```

On first run, `laca-mcp`:
1. Downloads the matching prebuilt Rust binary for your OS and CPU from [GitHub Releases](https://github.com/RizkySugiharto/laca-mcp/releases) (`win32`/`darwin`/`linux`, `x64`/`arm64`).
2. Verifies its **SHA-256 checksum** against `SHA256SUMS.txt` from the release before executing.
3. Caches the binary locally (`%LOCALAPPDATA%\laca\bin\<version>` on Windows, `~/.cache/laca/bin/<version>` on macOS/Linux).
4. Launches the 5-step arrow-key setup wizard (`laca setup`).

## Common Commands

```sh
# Start the MCP server, tunnel, and loopback control plane dashboard
npx laca-mcp start

# Run as a local stdio MCP server (Antigravity CLI, Claude Code, OpenClaude, Codex)
npx laca-mcp stdio

# Check status and loaded skills count
npx laca-mcp status

# Check for or install the latest stable release
npx laca-mcp update --check

# Preview or run clean uninstall (add --purge to remove user data and caches)
npx laca-mcp uninstall --dry-run
```

## Full Guide & Troubleshooting

Read the complete beginner setup guide (starting from installing Tailscale and enabling HTTPS/Funnel) at **[github.com/RizkySugiharto/laca-mcp](https://github.com/RizkySugiharto/laca-mcp#complete-beginner-setup-guide)**.

## Environment Variables

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `LACA_VERSION` | `0.5.0` | Release version to download (without leading `v`) |
| `LACA_REPO` | `RizkySugiharto/laca-mcp` | GitHub `owner/repo` hosting release binaries |
| `LACA_SKIP_CHECKSUM` | unset | Set to `1` only for custom mirrors without `SHA256SUMS.txt` |

## License

**[PolyForm Noncommercial License 1.0.0](https://github.com/RizkySugiharto/laca-mcp/blob/main/LICENSE)** (personal, educational, research, and noncommercial community use only; commercial use is prohibited without permission from Rizky Sugiharto).
