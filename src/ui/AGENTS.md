# `src/ui/` Agent Guide

Scoped rules for the inline single-binary web control plane (`src/ui/mod.rs`). Read root [AGENTS.md](../../AGENTS.md), [PRODUCT.md](../../PRODUCT.md), and [DESIGN.md](../../DESIGN.md) before editing.

## Rules

1. **Zero frontend build step**: Keep HTML, CSS, and JS inline in `src/ui/mod.rs`. Do not add Node, Vite, Tailwind, or external JS frameworks.
2. **Strict loopback-only surface**: Every `/` and `/api/local/*` handler must enforce `is_strict_local_request`. Never expose tokens, PINs, URLs, or local paths on tunneled routes.
3. **Secret masking defaults**: Public MCP Endpoint URL and 6-digit Approval PIN stay masked by default behind `44x44` eye-toggle buttons. Status notes and Processing Logs must redact Public MCP / tunnel URLs (`*.ts.net`, `*.trycloudflare.com`, `public_url`), the 6-digit Approval PIN, Static OAuth Client Secret, and `laca_at_`/`laca_rt_` tokens while hidden (preserving local `127.0.0.1` URLs, paths, and Tailscale `login.tailscale.com` sign-in/Funnel links). Copy buttons copy the underlying unmasked value.
4. **Real telemetry only**: Every number, badge, and table row must map directly to `/api/local/status`. No placeholder metrics or fabricated stats.
5. **Design tokens & layout (`DESIGN.md`)**:
   - Matte obsidian canvas (`#0f0f0f` / `#151515`), hairline borders (`#272727` / `#404040`), warm bone ink (`#f3f2ed`), single safety-orange accent (`#ff7a1a`).
   - `0px` border radius everywhere, no drop shadows, no glassmorphism blurs.
   - All tables use `table-layout: fixed; width: 100%;` with explicit `<colgroup>`, ellipsis truncation, tooltips, and click-to-inspect modal.
   - Keep `overflow-x: clip` on `body` (avoid `overflow-x: hidden` on `html, body`).
   - Destructive actions (`Revoke All`) must require explicit confirmation.
6. **Accessibility & mobile**: Maintain WCAG AA contrast, `:focus-visible` orange outlines, ARIA roles (`tablist`, `tab`, `tabpanel`, `dialog`, `alert`, `status`), Escape/backdrop modal close, and `min-height: 44px` tap targets on mobile (`<= 768px`, zero overflow at `390px`).
7. **Dynamic version display**: Never hardcode version strings in inline HTML, CSS, or JS. Always derive displayed versions from `env!("CARGO_PKG_VERSION")` or `/api/local/status`, and follow the **Version Bump Before Pushing to `main`** checklist in root [AGENTS.md](../../AGENTS.md).
