# Getting Started

Install `laca` as a single standalone binary (no Rust toolchain required), complete the interactive setup wizard, and verify your local MCP endpoint.

---

## Prerequisites

- **OS**: Windows (x64 / ARM64), macOS (Apple Silicon / Intel), or Linux (x64 / ARM64).
- **For Gemini Web, ChatGPT Web, Claude Web, or Grok Web**: A free [Tailscale](https://tailscale.com) account (recommended for a stable `https://<node>.ts.net/mcp` URL) **or** no account at all using Cloudflare Quick Tunnel.
- **Optional for `Agent` subagents**: Local `9router` (`localhost:20128`), Ollama (`localhost:11434`), `GEMINI_API_KEY` / `OPENAI_API_KEY`, or `agy` / `openclaude` on `PATH`.

---

## 1. Install `laca` (No Rust Required)

Pick one method for your OS.

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/RizkySugiharto/laca-mcp/main/install/install.ps1 | iex
```

Installs `laca.exe` into `%LOCALAPPDATA%\laca\bin` and adds it to your user `PATH`.

### macOS / Linux

```sh
curl -fsSL https://raw.githubusercontent.com/RizkySugiharto/laca-mcp/main/install/install.sh | sh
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

The wizard uses **arrow keys (`↑` / `↓`), `Space`, and `Enter`** (or `Esc` to cancel) and walks through **five quick steps** with no workspace path configuration required because `laca` can access any directory on your machine:

1. **Select tunnel provider**
   - `Tailscale Funnel` *(Recommended)* — stable `*.ts.net` HTTPS URL, auto-installs Tailscale via your OS package manager (`winget`/`choco`/`scoop`, `brew`, or official Linux installer) with rootless fallback if needed.
   - `Cloudflare Tunnel` — ephemeral `*.trycloudflare.com` URL, zero account needed.
   - `None` — local-only HTTP on `127.0.0.1:3789` (for local testing or reverse proxies).
2. **Relax Gemini Web confirmation popups?**
   - `No` *(Recommended)* — Gemini Web shows confirmation cards before file edits and shell commands.
   - `Yes` — sets `security.trust_annotations = true` to reduce confirmation cards on trusted personal machines.
3. **Verify minimal script runtimes (`Node.js >= 20`, `Python >= 3.10`)**
   - Checks whether supported minimal versions of Node.js (`>= 20`) and Python (`>= 3.10`) exist on `PATH` for `McpScript` Code Mode and Node-based downstream MCPs.
   - If either runtime is missing, shows the exact OS package-manager command (`winget`/`choco`/`scoop`/`brew`/`apt-get`/`dnf`/`pacman`) and prompts for confirmation before installing (auto-approved with `-y`).
4. **Select recommended MCP servers** *(optional MultiSelect: `↑`/`↓` move, `Space` select, `Enter` submit, `Esc` skip)*
   - Offers curated downstream MCP plugins, including `computer-use` (`https://github.com/zavora-ai/computer-use-mcp` for desktop GUI automation, screenshots, OCR, and input control) and `chrome-devtools-mcp` (`https://github.com/ChromeDevTools/chrome-devtools-mcp` for controlling and inspecting Google Chrome tabs, DOM, console, network, and screenshots).
   - Checks OS and session prerequisites (Node.js >= 20, Google Chrome / Chromium for `chrome-devtools-mcp`, and Linux X11/Wayland tools for `computer-use`), confirms before installing missing browsers or packages, lets you choose Chrome connection mode (`--autoConnect`, managed window, or `--headless`), optionally pre-caches npm packages for fast startup, and saves selections under `[downstream_mcp.servers.<id>]` in `config.toml`.
   - Revisit recommendations anytime with `laca recommend` (or `laca recommend --list`).
5. **Start server & tunnel now?**
   - `Yes` *(Recommended)* — starts the HTTP server, opens the loopback dashboard at `http://127.0.0.1:3789/`, and launches the selected tunnel.
   - `No` — saves `config.toml` and exits; run `laca start` later.

> **Non-interactive / scripted setup**:
> ```sh
> laca setup --non-interactive --tunnel tailscale --recommend computer-use,chrome-devtools-mcp --yes --no-start
> ```
> Omit `--recommend` to skip optional MCP servers, or add `--trust-annotations` to relax Gemini Web confirmations.

---

## 3. Complete First-Time Tailscale Sign-In (If Selected)

When `Tailscale Funnel` is selected during interactive `laca setup`, `laca` prepares Tailscale immediately in the foreground (even if you pick **No** to start later; login and Funnel wait until `laca start`). When `laca start` runs:

1. If system Tailscale is already installed, `laca` starts its service if stopped and reuses it automatically (preserving your existing machine hostname and any existing Funnel services).
2. Otherwise, when `tunnel.tailscale_install_mode = "auto"` (default), `laca` installs Tailscale via your OS package manager first:
   - **Windows**: `winget` (`Tailscale.Tailscale`), then `choco`, then `scoop`.
   - **macOS**: `brew install --cask tailscale`, falling back to `brew install tailscale`.
   - **Linux**: official `tailscale.com/install.sh`. Run `sudo laca setup` or `sudo laca start` if you want non-interactive system installation without password prompts.
3. If the package manager is missing, fails, or UAC/`sudo` is unavailable, `laca` automatically falls back to rootless userspace binaries in `<data_dir>/bin/tailscale` (`msiexec /a` unpack on Windows, official tarball on Linux).
4. Once started, open the local loopback dashboard URL printed in your terminal (`http://127.0.0.1:3789/`). If Tailscale sign-in is required, `laca` prints the exact `https://login.tailscale.com/a/...` link, shows it in the dashboard, and opens it in your browser (only your Public MCP URL, Approval PIN, and OAuth secret stay hidden in terminal output).
5. If Funnel is not yet enabled on your tailnet, `laca` opens the Tailscale admin URL in your browser for a one-click enable.
6. Once online, reveal or copy your `https://<your-node>.ts.net/mcp` URL and 6-digit Approval PIN from `http://127.0.0.1:3789/` (masked behind eye-toggle buttons by default), then paste the URL into **https://gemini.google.com/devmode** and approve with your PIN.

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
  "version": "0.7.0",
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
- Connect ChatGPT Web in 1 minute: [ChatGPT Web Setup Guide](chatgpt-web-setup.md)
- Connect Claude Web in 1 minute: [Claude Web Setup Guide](claude-web-setup.md)
- Connect Grok Web in 1 minute: [Grok Web Setup Guide](grok-web-setup.md)
- Keep `laca` up to date: `laca update` (`--check`, `--version`, `--yes`, `--source`)
- Uninstall cleanly anytime: `laca uninstall` (`--dry-run`, `--yes`, `--purge`)
- Connect Antigravity CLI / OpenClaude / Claude Code via stdio: [Configuration & CLI Reference](configuration.md#local-stdio-mode)
- Explore all 13 tools: [13-Tool Hybrid Batch Harness Reference](tools-reference.md)
