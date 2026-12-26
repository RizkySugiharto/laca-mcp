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
    bootstrapping --> needs_login: Binary ready, BackendState != Running
    bootstrapping --> funnel_enable: Already Running & Online
    installing --> needs_login: Downloaded & userspace tailscaled up
    needs_login --> funnel_enable: User signs in via AuthURL (<=3m poll)
    funnel_enable --> needs_funnel_enable: "Funnel is not enabled" detected
    needs_funnel_enable --> running: User clicks admin enable link (<=2m poll)
    funnel_enable --> running: tailscale funnel --bg <port> succeeds
    running --> running: 45s /health watchdog (re-applies funnel after 2 failures)
    bootstrapping --> error: Fatal setup error (server stays up locally)
```

### Package-Manager-First Bootstrap (`tailscale_install_mode = "auto"`)
1. **System Reuse First (`reuse_system_tailscale = true`)**: Probes standard install paths (`C:\Program Files\Tailscale\tailscale.exe`, Chocolatey/Scoop paths, `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, `/opt/homebrew/bin/tailscale`, `/usr/local/bin/tailscale`, `/usr/bin/tailscale`, and `PATH`) with `tailscale status --json`. If a system daemon responds (or starts via `sc start Tailscale` / `open -a Tailscale` / `brew services start tailscale` / `systemctl start tailscaled`), `laca` reuses it directly.
2. **OS Package-Manager Install** (skipped only when `tailscale_install_mode = "userspace"`):
   - **Windows**: `winget install --id Tailscale.Tailscale --exact --accept-source-agreements --accept-package-agreements --silent`, then `choco install tailscale -y`, then `scoop install tailscale`.
   - **macOS**: `brew install --cask tailscale`, falling back to `brew install tailscale`.
   - **Linux**: official `https://tailscale.com/install.sh` via `sh`. Interactive `laca setup` allows normal `sudo` prompts; non-interactive `laca start` checks root or `sudo -n true` so background startup never hangs, and prints an instruction to run `sudo laca setup` or `sudo laca start` when passwordless `sudo` is unavailable.
   - All installer commands have a 180-second timeout, stream output into the loopback dashboard logs modal (`source = "tunnel"`), and redact URLs in CLI stdout/stderr.
3. **App-Scoped Rootless Fallback** (used automatically under `"auto"` if CLI install is missing, fails, or UAC/`sudo` is unavailable; used directly under `"userspace"`): Fetches `https://pkgs.tailscale.com/stable/?mode=json` and installs binaries under `<data_dir>/bin/tailscale/`:
   - **Windows**: Downloads the official `.msi` for x64/ARM64 and runs `msiexec /a <msi> /qn TARGETDIR=<dir>` (administrative file unpack — **no UAC prompt**, **no kernel VPN driver**), then extracts `tailscale.exe` and `tailscaled.exe`.
   - **Linux**: Downloads the official `.tgz` tarball for `amd64`/`arm64` and unpacks `tailscale` + `tailscaled` (`0755`).
   - **macOS**: Reuses Homebrew-installed binaries when present, or prompts for `Tailscale.app`.
4. **Userspace Daemon** *(fallback/userspace mode only)*: Spawns `tailscaled --tun=userspace-networking --state=<data_dir>/tailscale/tailscaled.state --statedir=<data_dir>/tailscale` bound to an app-scoped control socket (`127.0.0.1:41112` on Windows; `<data_dir>/tailscale/tailscaled.sock` on Unix) and waits up to 15 seconds for readiness.

### Guided Auth, Funnel Enable & Watchdog
- **Login**: Runs `tailscale up --timeout=5s` (adding `--hostname=<tailscale_hostname>` only for app-scoped userspace `tailscaled`, preserving the existing machine hostname on system Tailscale), extracts `AuthURL` from stdout/stderr or `tailscale status --json`, opens the browser, updates `TunnelStatus.auth_url` (visible on the loopback dashboard), and polls every 3s for up to 3 minutes until `BackendState == "Running"` and `Self.Online == true`.
- **Funnel Activation**: Runs `tailscale funnel --bg reset` only on `laca`'s app-scoped userspace daemon (skipped on system Tailscale so other Funnel routes stay intact), then runs `tailscale funnel --bg <port>`. If stderr reports `"Funnel is not enabled"` (or a `login.tailscale.com/f/funnel` URL), `laca` extracts the exact one-click enable URL, opens it in the browser, and retries every 3s (up to 40 attempts).
- **Origin Persistence**: Reads `Self.DNSName`, sets `https://<dns_name>` as `TunnelStatus.public_url`, and persists `server.public_base_url` to `config.toml` so OAuth metadata resolves the public origin immediately on future starts.
- **Sleep/Wake Watchdog (`watchdog_enabled = true`)**: Every 45 seconds, checks `GET https://<dns_name>/health` (10s timeout). After 2 consecutive failures, ensures userspace `tailscaled` is alive and re-applies `tailscale funnel --bg <port>`.

---

## 3. Cloudflared Fallback (`src/tunnel/cloudflared.rs`)

- Looks for `cloudflared` on `PATH` or `<data_dir>/bin/cloudflared(.exe)`.
- If missing, downloads the official GitHub release asset (`cloudflared-windows-amd64.exe`, `cloudflared-linux-{amd64,arm64}`, `cloudflared-darwin-{arm64,amd64}.tgz`) and verifies minimum size (`> 1 MB`) plus PE (`MZ`) / ELF (`\x7fELF`) magic bytes before writing.
- Forces `TUNNEL_TRANSPORT_PROTOCOL=http2` to avoid corporate/ISP UDP QUIC blocks.
- Runs either Quick Tunnel (`tunnel --no-autoupdate --retries 99 --url http://127.0.0.1:<port>`, scraping `https://<id>.trycloudflare.com` from stderr) or Named Tunnel (`tunnel --no-autoupdate run --token <token>`).
- Automatically restarts the child process after 3 seconds if it exits unexpectedly.
