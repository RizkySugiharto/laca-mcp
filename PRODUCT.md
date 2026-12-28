# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

Local machine owners running `laca` (`local-agentic-coding-assistant-mcp`) to bridge cloud-hosted Gemini Web (and local MCP stdio clients) to their local filesystem, shell, and coding tools.

## Product Purpose

Provide a loopback-only operational control plane (`/`), an OAuth 2.1 PIN consent screen (`/oauth/authorize`), and clear OAuth error pages directly from the single-binary Rust MCP server. Success means the local owner can immediately copy the active tunnel MCP URL, verify and rotate the 6-digit Approval PIN, monitor live MCP/OAuth requests, inspect loaded skills, LACA's own MCP metadata and tool schemas alongside downstream MCP tools, background tasks, session CWDs, update status with one-click self-update, and revoke tokens with zero friction and zero external backend complexity.

## Positioning

Single-binary Rust MCP server with a built-in loopback-only control plane and OAuth 2.1 PIN-approval gate enforcing strict tunnel isolation (`403 Forbidden` on non-loopback or proxied requests).

## Operating Context

- Desktop and mobile local browser access at `http://127.0.0.1:<port>/` and `/oauth/authorize`.
- Real-time polling against `/api/local/status` every 3 seconds.
- Inline single-binary HTML/CSS/JS served directly from `src/ui/mod.rs`.

## Capabilities and Constraints

- All three web surfaces are served from Rust (`src/ui/mod.rs` + error routes in `src/mcp/http.rs`).
- Uses Google Fonts (`Space Grotesk` + `JetBrains Mono`) with clean system fallbacks.
- Loopback isolation invariant: `/` and `/api/local/*` must remain strictly loopback-only.
- No fake statistics, no fabricated testimonials, no placebo controls. Every number, list, and status comes from `/api/local/status`.
- All destructive actions (`Revoke All`) require explicit confirmation.

## Brand Commitments

- Name: `LACA` (Local Agentic Coding Assistant MCP).
- Brand mark: minimal geometric monogram mark in white inside a safety-orange (`#FF7A1A`) architectural block, paired with bold `LACA` wordmark.
- Primary visual references:
  - `ND1 PROJECT` (Behance): matte obsidian `#0F0F0F`/`#151515`, razor-sharp `0px` architectural grid panels, hairline registration ticks, safety-orange `#FF7A1A` accent.
  - `LUMEN` (Behance): crisp bone/white contrast CTAs and hairline-divided tabular KPI strip.
  - `Dark Web: A Cyber Simulation` (Behance): dark cyber-telemetry readability and disciplined single-accent restraint.

## Evidence on Hand

- Live domain vocabulary and invariants in [CONTEXT.md](CONTEXT.md).
- Live control-plane API fields in `src/ui/mod.rs`, `src/oauth.rs`, and `src/state.rs`.
- No customer testimonials, marketing pricing, or external analytics exist; none may be fabricated.

## Product Principles

1. **Operational clarity first**: Tunnel state, MCP URL, and 6-digit Approval PIN are visible immediately above the fold without scrolling.
2. **Real telemetry only**: Every counter, badge, and table row maps directly to live Rust state.
3. **Strict single-binary simplicity**: Zero build step, zero npm frontend pipeline, zero runtime framework bloat.
4. **Accessible & resilient**: WCAG AA contrast, keyboard navigation, visible focus states, empty/loading/error states, and mobile tap targets `>=44px`.
