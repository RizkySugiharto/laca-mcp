# Connecting Claude Web to `laca`

This guide walks you through connecting your local `laca` MCP server to **Claude Web** (`claude.ai`) using OAuth 2.1 and Dynamic Client Registration (DCR).

---

## Prerequisites

- `laca` is running (`laca setup` or `laca start`) with an active **public HTTPS tunnel** (`https://<your-node>.ts.net/mcp` or `https://<random>.trycloudflare.com/mcp`).
- You have your **6-digit LACA Approval PIN** from the loopback dashboard at `http://127.0.0.1:3789/`. Click the eye icon to reveal the PIN, or click **Copy** to copy it directly.
- Your Claude account can add custom remote MCP connectors under **Plugins** (`https://claude.ai/plugins`) or **Settings -> Connectors**.

> **Why public HTTPS is required:** Anthropic's cloud backend connects to your MCP URL over the public internet. Private `http://127.0.0.1` or `localhost` URLs are not reachable from Claude Web.

---

## 1. Add `laca` as a Custom Connector

1. Open **[claude.ai/plugins](https://claude.ai/plugins)** (or **Settings -> Connectors -> Add custom connector**).
2. Enter a display name, such as `LACA MCP`.
3. Paste your active MCP endpoint URL (it must end with `/mcp`):
   ```text
   https://<your-node>.ts.net/mcp
   ```
4. Leave **OAuth Client ID** and **OAuth Client Secret** blank so Claude Web uses Dynamic Client Registration (DCR).
5. Save or add the connector, then click **Connect**.

### Alternative: Manual OAuth Client Credentials

If you prefer pre-provisioned credentials instead of DCR:

1. Run `laca status` or check the loopback dashboard for `laca-static-client` and its secret.
2. When adding the custom connector in Claude Web, expand the advanced OAuth settings and enter the static client ID and secret.

`laca` automatically includes both official Claude Web redirect URIs (`https://claude.ai/api/mcp/auth_callback` and `https://claude.com/api/mcp/auth_callback`) on `laca-static-client` and backfills missing defaults on startup without rotating existing secrets or tokens.

---

## 2. Approve the OAuth 2.1 Consent Page

1. Clicking **Connect** opens your server's consent screen at `https://<your-node>.ts.net/oauth/authorize`.
2. Confirm the client name shows **Claude**, the scope is **`mcp`**, and the redirect URI matches `https://claude.ai/api/mcp/auth_callback` (or `https://claude.com/api/mcp/auth_callback`).
3. Enter your **6-digit LACA Approval PIN** and click **APPROVE ACCESS**.
4. Claude Web exchanges the authorization code (using PKCE `S256`) for a 30-day access token and a non-rotating 365-day refresh token, then calls `initialize` and `tools/list` (returning all 13 tools).

---

## 3. Verify the Connection

1. Open your loopback dashboard at `http://127.0.0.1:3789/`.
2. Check the **Live MCP & OAuth Event Log** for these events with no errors:
   - `oauth.dcr` (`registered client Claude`)
   - `oauth.authorize` (`approved authorization`)
   - `oauth.token` (`issued access token`)
   - `mcp.initialize` (`protocol=2025-11-25`)
   - `mcp.tools/list` (`returned 13 tools`)

---

## 4. Test Your First Prompt

Start a new Claude conversation with your `laca` connector enabled and run a safe read-only prompt:

> "Use `RepoMap` on `D:/Projects/my-app` (replace with your folder path) to summarize the project structure, and check any matching local skills with `Skill`."

Because `laca` permits access to any directory on your computer, specify a folder path in your prompt so Claude targets the right project immediately.

---

## 5. Revoking Access

To disconnect Claude Web immediately and invalidate all issued tokens:

- Open `http://127.0.0.1:3789/` and click **Revoke All** (wipes all OAuth access and refresh tokens and rotates your 6-digit Approval PIN), **or**
- Send `POST http://127.0.0.1:3789/api/local/revoke-all` from localhost.
