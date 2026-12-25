# Getting Started

Install `laca` as a single standalone binary (no Rust toolchain required), complete the 3-step interactive setup wizard, and verify your local MCP endpoint.

---

## Prerequisites

- **OS**: Windows (x64 / ARM64), macOS (Apple Silicon / Intel), or Linux (x64 / ARM64).
- **For Gemini Web**: A free [Tailscale](https://tailscale.com) account (recommended for a stable `https://<node>.ts.net/mcp` URL) **or** no account at all using Cloudflare Quick Tunnel.
- **Optional for `Agent` subagents**: Local `9router` (`localhost:20128`), Ollama (`localhost:11434`), `GEMINI_API_KEY` / `OPENAI_API_KEY`, or `agy` / `openclaude` on `PATH`.

---

## 1. Install `laca` (No Rust Required)

Pick one method for your OS.

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.ps1 | iex
```

Installs `laca.exe` into `%LOCALAPPDATA%\laca\bin` and adds it to your user `PATH`.

### macOS / Linux

```sh
curl -fsSL https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.sh | sh
```

Installs `laca` into `~/.local/bin/laca` (override with `LACA_INSTALL_DIR`).

### Via `npx` (Node.js >= 18)

```sh
npx laca-mcp setup
```

Downloads the prebuilt platform binary into your user cache and executes it directly.

### Build from Source (Developers with Rust)

```sh
cargo build --release
# Standalone binary: target/release/laca (or target\release\laca.exe on Windows)
```

---

## 2. Run the Interactive Setup Wizard

```sh
laca setup
```

The wizard uses **arrow keys (`↑` / `↓`) + `Enter`** (or `Esc` to cancel) and asks **only three questions** — no workspace path configuration is required because `laca` can access any directory on your machine:

1. **Select tunnel provider**
   - `Tailscale Funnel` *(Recommended)* — stable `*.ts.net` HTTPS URL, auto-downloads rootless Tailscale if not installed.
   - `Cloudflare Tunnel` — ephemeral `*.trycloudflare.com` URL, zero account needed.
   - `None` — local-only HTTP on `127.0.0.1:3789` (for local testing or reverse proxies).
2. **Relax Gemini Web confirmation popups?**
   - `No` *(Recommended)* — Gemini Web shows confirmation cards before file edits and shell commands.
   - `Yes` — sets `security.trust_annotations = true` to reduce confirmation cards on trusted personal machines.
3. **Start server & tunnel now?**
   - `Yes` *(Recommended)* — starts the HTTP server, opens the loopback dashboard at `http://127.0.0.1:3789/`, and launches the selected tunnel.
   - `No` — saves `config.toml` and exits; run `laca start` later.

> **Non-interactive / scripted setup**:
> ```sh
> laca setup --non-interactive --tunnel tailscale --no-start
> ```
> Add `--trust-annotations` to relax Gemini Web confirmations in non-interactive mode.

---

## 3. Complete First-Time Tailscale Sign-In (If Selected)

When `Tailscale Funnel` starts for the first time:

1. If system Tailscale is already installed and online, `laca` reuses it automatically.
2. Otherwise, `laca` downloads the official Tailscale binaries into `<data_dir>/bin/tailscale` (using rootless `msiexec /a` unpack on Windows — no admin/UAC prompt required) and spawns userspace `tailscaled`.
3. A Tailscale login URL opens in your browser (and prints in the terminal). Sign in once.
4. If Funnel is not yet enabled on your tailnet, `laca` detects the exact Tailscale admin URL and opens it for a one-click enable.
5. Once online, your terminal prints:

```text
============================================================
  READY FOR GEMINI WEB!
  1. Open https://gemini.google.com/devmode (or Settings -> Connected Apps)
  2. Click 'Create new' and paste MCP Server URL:
       https://<your-node>.ts.net/mcp
  3. Leave Client ID/Secret blank (OAuth 2.1 DCR is automatic)
  4. When prompted, enter PIN: 123456
============================================================
```

---

## 4. Verify Health & Status

In a second terminal, verify the binary, discovered local skills, downstream MCP servers, and OAuth PIN:

```sh
laca status
```

Verify the local HTTP health endpoint:

```sh
curl http://127.0.0.1:3789/health
```

Expected response:

```json
{
  "status": "ok",
  "name": "laca-local-coding",
  "version": "0.1.0",
  "protocol": "2025-11-25",
  "tunnel_state": "running",
  "skills": 269
}
```

---

## 5. Optional: Run Automatically at OS Login

```sh
laca autostart enable
laca autostart status
```

---

## Next Steps

- Connect Gemini Web in 1 minute: [Gemini Web Setup Guide](gemini-web-setup.md)
- Connect Antigravity CLI / OpenClaude / Claude Code via stdio: [Configuration & CLI Reference](configuration.md#local-stdio-mode)
- Explore all 12 tools: [12-Tool Harness Reference](tools-reference.md)
