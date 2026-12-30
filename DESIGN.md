# Design System (`LACA` Control Plane)

Built visual system for all web surfaces served by `laca` (`src/ui/mod.rs` and OAuth error responses in `src/mcp/http.rs`).

## 1. Visual World & References

- **Primary lead**: `ND1 PROJECT` (Behance) — matte obsidian canvas, razor-sharp `0px` architectural frames, corner safety-orange square registration ticks, dot-matrix backdrop inside hero containers, monumental subtle watermark numerals, and industrial safety-orange accent blocks.
- **Secondary structure**: `LUMEN` (Behance) — crisp warm-bone/white inverted primary buttons (`Copy URL`, `Approve Access`) and hairline-divided tabular KPI strip.
- **Atmosphere**: `Dark Web: A Cyber Simulation` (Behance) — disciplined dark cyber-telemetry readability with single-accent restraint.

## 2. Color Tokens

| Token | Value | Role |
| :--- | :--- | :--- |
| `--bg` | `#0f0f0f` | Page canvas |
| `--bg-panel` | `#151515` | Architectural panel surface |
| `--bg-panel-hover` | `#1b1b1b` | Interactive row/button hover surface |
| `--bg-inset` | `#0a0a0a` | Recessed headers, table heads, inputs, PIN display, copy rows |
| `--line` | `#272727` | Primary 1px hairline dividers |
| `--line-strong` | `#404040` | Outer frame borders, interactive outlines |
| `--fg` | `#f3f2ed` | Primary bone/off-white ink |
| `--fg-muted` | `#a3a29c` | Secondary label and body ink |
| `--fg-dim` | `#7b7a74` | Micro index labels (`K.01`..`K.04`) and placeholders |
| `--accent` | `#ff7a1a` | Industrial safety-orange brand block, PIN, active tab underline, focus ring |
| `--accent-hover` | `#ff8f3d` | Safety-orange hover state |
| `--accent-ink` | `#0f0f0f` | Ink on safety-orange surfaces |
| `--ok` / `--ok-bg` / `--ok-line` | `#4ade80` / `#0d2114` / `#1f5c35` | Running / ready / standard status |
| `--warn` / `--warn-bg` / `--warn-line` | `#fbbf24` / `#241b09` / `#664911` | Needs action / relaxed mode / warming status |
| `--err` / `--err-bg` / `--err-line` | `#f87171` / `#261010` / `#6e2626` | Error / rejected / destructive action |

## 3. Typography

- **UI / Display**: `Space Grotesk` (Google Fonts) with system sans fallback.
- **Technical / Data / PIN / Monospace**: `JetBrains Mono` (Google Fonts) with system monospace fallback and `font-variant-numeric: tabular-nums`.
- Note: `Space Grotesk` and `JetBrains Mono` were explicitly chosen by the user for LACA's single-binary HTML/CSS/JS delivery.

## 4. Shape, Depth & Elevation

- **Corner radius**: `0px` everywhere across panels, buttons, inputs, badges, modals, and toasts.
- **Elevation**: Hairline borders only (`1px solid var(--line)` / `var(--line-strong)`), zero soft drop shadows, zero glassmorphism blurs.
- **Registration ticks**: `6px`/`7px` square safety-orange corner ticks on primary hero/consent/error frames.
- **Browser chrome**: Custom themed `::selection`, `caret-color`, scrollbars, and `2px` orange `:focus-visible` outline.

## 5. Surfaces

1. **`/` — Loopback Control Plane (`DASHBOARD_HTML`)**:
   - Sticky single-line topbar (`68px` min-height) with safety-orange LACA monogram tile, version readout, and live tunnel status badge.
   - Two-column hero grid: active MCP endpoint URL + inverted bone `Copy URL` button on the left; 6-digit orange Approval PIN with mandatory `AUTO · 30S` countdown + flush `3px` safety-orange timer track + `Copy PIN` / `Rotate` + filesystem/confirmations/shell metadata on the right.
   - Four-column hairline-divided tabular KPI strip (`Active Tokens`, `Local Skills`, `Downstream MCPs`, `Background Tasks`) mapped directly to `/api/local/status`.
   - Tabbed telemetry console (`Events`, `Skills`, `Tasks & Sessions`, `Tools`, `OAuth & MCPs`, `Access Scopes`), with a clickable topbar version/update pill (`#meta-version`), dismissible `#update-banner` (copyable channel command, collapsible release notes, `Update Now`), pinned `LACA (This Server)` card & per-MCP `Tools` jump buttons in `OAuth & MCPs`, framed `#tool-detail-modal` (structured Parameters table, annotations, server instructions, syntax-tinted JSON schema), `#update-info-modal`, and `#update-apply-modal` (confirm screen, auto-restart toggle, live phase/log output) with working live filter input, `Rescan Skills`, `Refresh MCPs`, per-MCP lifecycle controls (`Start`/`Stop`, `Restart`, persistent `Enable`/`Disable`), per-client OAuth token count + `Revoke` action button, `Refresh Now`, live granted directory/drive management (manual input, quick-grant detected drives/anchors, native OS folder picker dialog, and `Clear All`), shared custom confirmation dialog for single-client `Revoke` and `Revoke All Tokens`, and live toast feedback.
   - All five tables use `table-layout: fixed; width: 100%;` with explicit `<colgroup>` proportions, single-line ellipsis truncation (middle-truncation on long IDs), full hover tooltips, and click-to-inspect modal (`#inspect-modal`) with **Copy Value** so `<thead>` and `<tbody>` always stay aligned without horizontal overflow on desktop. Events with captured JSON payloads also show a crisp `JSON` chip opening the framed lazy-loading **Event Detail** modal (`#event-detail-modal`) with metadata strip, `Response` / `Request` / `Raw JSON` / `Terminal` (object selector `Response` | `Request` | `Raw JSON`, auto-discovered nested field dropdown with smart multiline auto-selection, line numbers, wrap & `\n` unescape toggles, and `Copy Terminal`) tabs, syntax-tinted JSON, truncation/cache badges, and default-masked `Show Secrets` toggle. Every row in `Tasks & Sessions` also exposes a `JSON · #id` / `Inspect` action chip opening `#event-detail-modal` with header source-switcher pills (`Completion Event`, `Origin Event`, `Live Task Output`) so task telemetry and logs can be read cleanly in the Field Terminal Viewer.
   - MCP Endpoint URL and 6-digit Approval PIN are hidden by default with `44x44` eye/eye-off toggle icon buttons; status notes redact `http(s)://...` URLs while hidden, and copy actions always copy the underlying unmasked values.
   - Scrolling uses `overflow-x: clip` on `body` (no `overflow-x: hidden` or `overscroll-behavior: none` on `html, body`) so viewport wheel scrolling and sticky headers stay smooth.
2. **`/oauth/authorize` — OAuth 2.1 Consent (`render_consent_page`)**:
   - Centered framed consent card with `PKCE S256` badge, client spec grid (highlighting full local machine filesystem access), high-contrast 6-digit PIN input, and `Deny Request` / `Approve Access` actions.
3. **OAuth Error Pages (`render_error_page`)**:
   - Shared error template used by `src/mcp/http.rs` for HTTP `400` OAuth errors with recovery action linking back to `/`.

## 6. Accessibility & Responsive Rules

- Mobile breakpoints at `960px`, `768px`, and `480px`.
- Zero horizontal overflow verified across desktop and mobile (`390px`).
- Interactive controls enforce `min-height: 44px` on mobile viewports.
- Screen-reader-only labels (`.sr-only`) on search inputs; `role="tablist"`, `role="tab"`, `role="tabpanel"`, `role="dialog"`, `role="alert"`, `role="status"` semantics throughout.
- Escape key and backdrop click close the confirmation modal.
