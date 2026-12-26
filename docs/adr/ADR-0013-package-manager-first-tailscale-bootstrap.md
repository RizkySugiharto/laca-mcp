# ADR-0013: Package-Manager-First Tailscale Bootstrap and System-Safe Funnel Activation

- **Status**: Accepted
- **Date**: 2026-12-26
- **Context**: `ADR-0003` introduced automated Tailscale Funnel using rootless binary downloads (`msiexec /a` unpack on Windows and `.tgz` extraction on Linux) as the first fallback when system Tailscale was missing. While zero-admin, userspace `tailscaled` runs as a separate process bound to `127.0.0.1:41112` on Windows, stops when `laca` exits, and is less familiar than a standard OS-managed Tailscale installation. Additionally, passing `--hostname` or running `tailscale funnel --bg reset` against an existing system Tailscale installation risks renaming the host node or wiping unrelated Funnel routes.

## Decision

1. **Add `tunnel.tailscale_install_mode`** (`src/config.rs`):
   - `"auto"` *(default)*: try OS package managers first; automatically fall back to rootless userspace binary download (`<data_dir>/bin/tailscale`) if package managers are missing, fail, time out, or UAC/`sudo` is unavailable.
   - `"cli"`: package-manager-only; return an actionable error instead of downloading raw binaries.
   - `"userspace"`: skip OS package managers and system-daemon reuse; use rootless userspace binaries directly.
2. **Package-manager-first CLI bootstrap & no split-brain reuse** (`src/tunnel/tailscale.rs`):
   - **Existing system install**: If system Tailscale is already installed on disk (`reuse_system_tailscale = true`, `tailscale_install_mode != "userspace"`), probe with a 4s timeout and attempt a fast start (Windows `tailscale-ipn.exe` + `sc start Tailscale`, macOS `open -a Tailscale` / `brew services`, Linux `systemctl start tailscaled`, max 6s). Never re-run package managers or silently fall back to a separate userspace `tailscaled` (which causes redundant downloads and split-brain login state); fail fast with actionable instructions if the daemon cannot be reached.
   - **Windows**: `winget install --id Tailscale.Tailscale --exact --accept-source-agreements --accept-package-agreements --silent`, then `choco install tailscale -y`, then `scoop install tailscale`. Re-probes standard, Chocolatey, Scoop, and `PATH` locations without requiring a shell restart, and starts the `Tailscale` service if stopped.
   - **macOS**: `brew install --cask tailscale`, falling back to `brew install tailscale`; launches `Tailscale.app` (`open -a Tailscale`) or `brew services start tailscale` if the daemon is not yet responding.
   - **Linux**: official `https://tailscale.com/install.sh` via `sh`. Interactive `laca setup` allows normal `sudo` prompts; non-interactive `laca start` checks root or `sudo -n true` so background startup never hangs on a hidden password prompt. If passwordless `sudo` is unavailable, `laca` emits an explicit instruction telling Linux/Unix users to run `sudo laca setup` or `sudo laca start` (and falls back to userspace mode under `"auto"`).
   - Bound every installer invocation to 180 seconds, stream lines into `AppState.logs` (`source = "tunnel"`) for the loopback dashboard logs modal, and redact Public MCP URLs (`*.ts.net`, `*.trycloudflare.com`) and OAuth tokens in CLI stdout/stderr while keeping Tailscale login and Funnel links visible.
3. **Foreground install in `laca setup` and automatic bootstrap in `laca start`**:
   - Interactive `laca setup` runs `prepare_tailscale_for_setup` immediately after the user selects `Tailscale Funnel` (even if the user later chooses "Save config and exit"), deferring login and Funnel activation until server start.
   - `--non-interactive --no-start` skips installation until `laca start`.
4. **System Tailscale safety & streaming invariants**:
   - Omit `--hostname=<tailscale_hostname>` when running `tailscale up` against a system Tailscale daemon so existing machine names are preserved.
   - Stream `tailscale up` (without premature `--timeout=5s` cancellation) alongside a 1.5s `status --json` poller, accepting `BackendState == "Running"` with `Self.Online` or non-empty `Self.DNSName`.
   - Run `tailscale funnel --bg reset` only on `laca`'s app-scoped userspace daemon so existing Funnel services on system Tailscale are never wiped.
   - Stream `tailscale funnel --bg --yes <port>` (with automatic retry without `--yes` on older Tailscale CLIs) so `"Funnel is not enabled"` and the exact `https://login.tailscale.com/f/funnel?node=...` URL are surfaced immediately without deadlocking on `cmd.output()`.

## Alternatives Considered

1. **Always unpack raw binaries via `msiexec /a` / `.tgz` first** (`ADR-0003` default): Leaves users with an app-scoped daemon instead of the native OS service managed by `winget`/`brew`/distro packages.
2. **Package-manager-only with no userspace fallback**: Breaks zero-admin laptops, locked-down corporate Windows machines, and non-root Linux containers where UAC/`sudo` is unavailable.
3. **Run `install.sh` blindly in background `laca start`**: Risks hanging indefinitely on a hidden `sudo` password prompt.

## Consequences

- **Positive**: Most users get a clean native system Tailscale install automatically via `winget`, Chocolatey, Scoop, Homebrew, or Tailscale's official Linux script; existing hostnames and Funnel routes remain untouched; zero-admin userspace fallback still works seamlessly under `"auto"`.
- **Negative / Trade-offs**: System installs on Windows trigger a standard UAC prompt, and Linux system installs require root or `sudo`. Users who want zero elevation can set `tailscale_install_mode = "userspace"` or choose `cloudflared`.
- **Supersedes**: Refines the Tailscale bootstrap order and system-daemon behavior originally described in [ADR-0003](ADR-0003-automated-tailscale-funnel-and-loopback-control-plane.md).
