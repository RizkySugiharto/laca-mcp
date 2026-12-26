# ADR-0003: Automated Tailscale Funnel, Cloudflared Fallback, and Loopback-Only Control Plane

- **Status**: Accepted *(bootstrap order refined by [ADR-0013](ADR-0013-package-manager-first-tailscale-bootstrap.md))*
- **Date**: 2026-12-21
- **Context**: Google's cloud backend calls custom MCP servers over public HTTPS (`localhost` fails with `case 1005`), yet asking users to manually install Tailscale, configure reverse proxies, or request OS admin privileges creates severe setup friction. Exposing the server over a local tunnel daemon also introduces a subtle risk: tunneled traffic arrives from `127.0.0.1`.

## Decision

1. Make **Tailscale Funnel** the primary tunnel provider (`src/tunnel/tailscale.rs`):
   - Reuse an active system Tailscale installation when `reuse_system_tailscale = true`.
   - Otherwise, auto-download official Tailscale binaries into `<data_dir>/bin/tailscale` (using rootless `msiexec /a` unpack on Windows — no UAC prompt, no VPN driver) and spawn app-scoped `tailscaled --tun=userspace-networking`.
   - Automate login (`AuthURL` scraping + browser open) and Funnel opt-in (`"Funnel is not enabled"` URL scraping + retry polling), save `https://<Self.DNSName>` as `public_base_url`, and run a 45-second `/health` sleep/wake watchdog.
2. Provide **Cloudflared** (`src/tunnel/cloudflared.rs`) as a zero-account fallback (`TUNNEL_TRANSPORT_PROTOCOL=http2`, executable magic-byte verification, auto-restart loop) plus `none` for local-only mode.
3. Enforce a **Loopback-Only Control Plane** (`src/security.rs::is_strict_local_request`) on `/` and `/api/local/*` that requires a loopback TCP peer, localhost `Host` header, **and** absence of all proxy forwarding headers (`X-Forwarded-*`, `CF-*`, `Tailscale-User-Login`, `X-Real-IP`).

## Alternatives Considered

1. **Manual Tailscale / ngrok setup**: Violates the user's requirement for automated tunnel setup.
2. **Cloudflare Quick Tunnel as primary**: Ephemeral `*.trycloudflare.com` URLs break Gemini Web's saved MCP registration on every restart.
3. **Loopback IP check alone for Admin UI**: Unsafe because local Tailscale/Cloudflared proxies originate TCP connections from `127.0.0.1`.

## Consequences

- **Positive**: Permanent `https://<node>.ts.net/mcp` URLs survive restarts without admin prompts; admin UI and Setup PIN cannot be reached from the public internet.
- **Negative / Trade-offs**: Userspace `tailscaled` on Windows depends on localhost control port `127.0.0.1:41112` and Tailscale's MSI layout; system Tailscale reuse and Cloudflared fallback provide clean escape hatches.
