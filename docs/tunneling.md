# Tunneling Engine

How `laca` automatically exposes `http://127.0.0.1:<port>` over public HTTPS without requiring manual reverse proxies, router port-forwarding, or admin privileges.

---

## 1. Provider Comparison

| Provider | Public URL Stability | Account Needed | Admin/UAC Needed | Auto-Recovery |
| :--- | :--- | :--- | :--- | :--- |
| **`tailscale`** *(Default / Recommended)* | Permanent `https://<node>.<tailnet>.ts.net/mcp` | Free Tailscale account | Package-manager-first (UAC/`sudo` for native install; zero-admin userspace fallback under `auto`) | 45s health + sleep/wake watchdog |
| **`cloudflared`** *(Fallback)* | Ephemeral `*.trycloudflare.com` (or permanent with `cloudflared_token`) | None (Quick Tunnel) | No (downloads standalone binary) | Process restart loop (3s backoff) |
| **`none`** | Local only (`http://127.0.0.1:3789/mcp`) | None | No | N/A |

---

## 2. Tailscale Funnel State Machine (`src/tunnel/tailscale.rs`)

```mermaid
stateDiagram-v2
    [*] --> bootstrapping
    bootstrapping --> installing: No system Tailscale & no cached binary
    bootstrapping --> connecting: Binary ready, BackendState == Stopped
    bootstrapping --> needs_login: Binary ready, NeedsLogin / NoState
    bootstrapping --> configuring_funnel: Already Running (Online or DNSName)
    installing --> needs_login: Installed & daemon ready
    connecting --> configuring_funnel: Reconnected via streaming tailscale up
    connecting --> needs_login: AuthURL emitted
    needs_login --> configuring_funnel: User signs in via AuthURL (<=5m stream + 1.5s poll)
    configuring_funnel --> needs_funnel_enable: Streaming funnel detects enable URL
    needs_funnel_enable --> running: User clicks admin enable link (<=5m stream)
    configuring_funnel --> running: tailscale funnel --bg --yes <port> succeeds
    running --> running: 45s /health watchdog (re-applies funnel after 2 failures)
    bootstrapping --> error: Fatal setup error (server stays up locally)
```

### Package-Manager-First Bootstrap (`tailscale_install_mode = "auto"`)
1. **System Reuse First (`reuse_system_tailscale = true`)**: Probes standard install paths (`C:\Program Files\Tailscale\tailscale.exe`, Chocolatey/Scoop paths, `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, `/opt/homebrew/bin/tailscale`, `/usr/local/bin/tailscale`, `/usr/bin/tailscale`, and `PATH`) with a 4-second `tailscale status --json` timeout. If the daemon is stopped, `laca` attempts a fast start (on Windows: launches `tailscale-ipn.exe` if present + `sc start Tailscale`; on macOS: `open -a Tailscale` / `brew services start tailscale`; on Linux: `systemctl start tailscaled`) and polls every 500ms up to 6 seconds. When system Tailscale is already installed on disk, `laca` **never** re-runs package managers or silently switches to a separate userspace `tailscaled` (preventing redundant downloads and split-brain logins); if its daemon remains unreachable, `laca` returns an actionable error instructing the user to start Tailscale or explicitly set `tunnel.tailscale_install_mode = "userspace"`.
2. **OS Package-Manager Install** (runs only when system Tailscale is not installed and `tailscale_install_mode != "userspace"`):
   - **Windows**: `winget install --id Tailscale.Tailscale --exact --accept-source-agreements --accept-package-agreements --silent`, then `choco install tailscale -y`, then `scoop install tailscale`.
   - **macOS**: `brew install --cask tailscale`, falling back to `brew install tailscale`.
   - **Linux**: official `https://tailscale.com/install.sh` via `sh`. Interactive `laca setup` allows normal `sudo` prompts; non-interactive `laca start` checks root or `sudo -n true` so background startup never hangs, and prints an instruction to run `sudo laca setup` or `sudo laca start` when passwordless `sudo` is unavailable.
   - All installer commands have a 180-second timeout, stream output into the loopback dashboard logs modal (`source = "tunnel"`), and redact Public MCP URLs (`*.ts.net`, `*.trycloudflare.com`) and OAuth tokens in CLI stdout/stderr while keeping Tailscale login and Funnel links visible.
3. **App-Scoped Rootless Fallback** (used automatically under `"auto"` if CLI install is missing, fails, or UAC/`sudo` is unavailable; used directly under `"userspace"`): Fetches `https://pkgs.tailscale.com/stable/?mode=json` and installs binaries under `<data_dir>/bin/tailscale/`:
   - **Windows**: Downloads the official `.msi` for x64/ARM64 and runs `msiexec /a <msi> /qn TARGETDIR=<dir>` (administrative file unpack — **no UAC prompt**, **no kernel VPN driver**), then extracts `tailscale.exe` and `tailscaled.exe`.
   - **Linux**: Downloads the official `.tgz` tarball for `amd64`/`arm64` and unpacks `tailscale` + `tailscaled` (`0755`).
   - **macOS**: Reuses Homebrew-installed binaries when present, or prompts for `Tailscale.app`.
4. **Userspace Daemon** *(fallback/userspace mode only)*: Spawns `tailscaled --tun=userspace-networking --state=<data_dir>/tailscale/tailscaled.state --statedir=<data_dir>/tailscale` bound to an app-scoped control socket (`127.0.0.1:41112` on Windows; `<data_dir>/tailscale/tailscaled.sock` on Unix) and waits up to 15 seconds for readiness.

### Guided Auth, Streaming Funnel Enable & Watchdog
- **Login**: Treats `BackendState == "Running"` with (`Self.Online == true` or non-empty `Self.DNSName`) as authenticated immediately. For `Stopped` sessions, enters `connecting` and reconnects cleanly without flashing `Sign in required` unless an `AuthURL` is emitted. For `NeedsLogin` / `NoState`, streams `tailscale up` (omitting `--timeout=5s` so auth is never cancelled prematurely, and omitting `--hostname` on system Tailscale) alongside a 1.5-second `tailscale status --json` poller (up to 5 minutes), printing the exact `https://login.tailscale.com/a/...` URL in the terminal, showing it in the dashboard, and opening the browser automatically.
- **Funnel Activation**: Transitions status immediately to `configuring_funnel`, skips `tailscale funnel --bg reset` on system Tailscale, and streams `tailscale funnel --bg --yes <port>` line-by-line (automatically falling back to `tailscale funnel --bg <port>` on older Tailscale CLIs that do not accept `--yes`). Because `tailscale funnel` blocks while waiting for tailnet Funnel enablement, streaming detects `"Funnel is not enabled"` and the exact `https://login.tailscale.com/f/funnel?node=...` URL immediately without hanging, prints it in CLI, shows a clickable link in the dashboard (`needs_funnel_enable`), opens the browser, and completes automatically as soon as the user clicks Enable.
- **Origin Persistence**: Reads `Self.DNSName`, sets `https://<dns_name>` as `TunnelStatus.public_url`, and persists `server.public_base_url` to `config.toml` so OAuth metadata resolves the public origin immediately on future starts.
- **Sleep/Wake Watchdog (`watchdog_enabled = true`)**: Every 45 seconds, checks `GET https://<dns_name>/health` (10s timeout). After 2 consecutive failures, ensures userspace `tailscaled` is alive and re-applies `tailscale funnel --bg <port>`.

---

## 3. Cloudflared Fallback (`src/tunnel/cloudflared.rs`)

- Looks for `cloudflared` on `PATH` or `<data_dir>/bin/cloudflared(.exe)`.
- If missing, downloads the official GitHub release asset (`cloudflared-windows-amd64.exe`, `cloudflared-linux-{amd64,arm64}`, `cloudflared-darwin-{arm64,amd64}.tgz`) and verifies minimum size (`> 1 MB`) plus PE (`MZ`) / ELF (`\x7fELF`) magic bytes before writing.
- Forces `TUNNEL_TRANSPORT_PROTOCOL=http2` to avoid corporate/ISP UDP QUIC blocks.
- Runs either Quick Tunnel (`tunnel --no-autoupdate --retries 99 --url http://127.0.0.1:<port>`, scraping `https://<id>.trycloudflare.com` from stderr) or Named Tunnel (`tunnel --no-autoupdate run --token <token>`).
- Automatically restarts the child process after 3 seconds if it exits unexpectedly.
