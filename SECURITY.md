# Security Policy

Security is central to `laca` (`local-agentic-coding-assistant-mcp`) because it exposes local coding tools to cloud-hosted Gemini Web over a public HTTPS tunnel.

## Supported Versions

| Version | Supported |
| :--- | :--- |
| `0.1.x` (`main` branch) | Yes |

## Reporting a Vulnerability

Do **not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately using **GitHub Private Vulnerability Reporting**:

1. Go to **https://github.com/RizkySugiharto/laca-mcp/security/advisories/new** (or the **Security** tab -> **Report a vulnerability**).
2. Include a clear description, reproduction steps, affected version/commit, OS, and potential impact.
3. Please redact any real Tailscale hostnames, OAuth tokens, Approval PINs, or personal file paths from logs and screenshots.

We aim to acknowledge reports within 72 hours and share a remediation timeline once validated.

## Security Architecture Summary

For full threat modeling and defense-in-depth details, read [docs/security-model.md](docs/security-model.md).

Key protections enforced by `laca`:

- **OAuth 2.1 + PKCE (`S256`) + 6-digit Approval PIN**: Required on every `POST /mcp` and `DELETE /mcp` request (constant-time Bearer verification via `subtle::ConstantTimeEq`).
- **Loopback-only control plane**: `/` and `/api/local/*` reject any non-loopback peer, non-localhost `Host`, or reverse-proxy header (`x-forwarded-*`, `forwarded`, `cf-*`, `tailscale-user-login`, `x-real-ip`) with `403 Forbidden`.
- **Self-secret isolation**: `PathGuard` unconditionally blocks reading or writing `<data_dir>/oauth_state.json` and its temp siblings.
- **Redacted CLI output**: Terminal logs never print MCP URLs, dashboard URLs, Approval PINs, OAuth secrets, tunnel login URLs, or local paths.
- **Confirmation cards by default**: `security.trust_annotations = false` prompts Gemini Web for confirmation before mutating files or running shell commands.
- **Instant revocation**: Click **Revoke All** on the local dashboard (`http://127.0.0.1:3789/`) to clear all tokens and rotate your Approval PIN.

## Out-of-Scope / Known Residual Risk

- Running with `security.trust_annotations = true` intentionally relaxes confirmation cards on trusted personal machines.
- `Bash` executes commands with your OS user permissions; the destructive shell blocklist is a safeguard against accidents, not an OS container or kernel sandbox.
- Setting `LACA_ALLOW_LOOPBACK_NOAUTH=1` or `server.require_oauth = false` disables authentication and should never be used with a public tunnel.
