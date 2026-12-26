# Connecting Grok Web to `laca`

This guide walks you through connecting your local `laca` MCP server to **Grok Web** (`grok.com`) as a custom remote MCP connector using OAuth 2.1 and Dynamic Client Registration (DCR).

---

## Prerequisites

- `laca` is running (`laca setup` or `laca start`) with an active **public HTTPS tunnel** (`https://<your-node>.ts.net/mcp` or `https://<random>.trycloudflare.com/mcp`).
- You have your **6-digit LACA Approval PIN** from the loopback dashboard at `http://127.0.0.1:3789/`. Click the eye icon to reveal the PIN, or click **Copy** to copy it directly.
- Your Grok account can open **Settings -> Connect Apps** on **[grok.com](https://grok.com)**.

> **Why public HTTPS is required:** xAI's cloud backend validates and connects to your MCP URL over the public internet. Private `http://127.0.0.1` or `localhost` URLs are not reachable from Grok Web.

---

## 1. Add `laca` as a Custom MCP Server

1. Open **[grok.com](https://grok.com)** and go to **Settings -> Connect Apps**.
2. Click **Add MCP Server** (or **New Connector -> Custom**).
3. Enter a display name, such as `LACA MCP`.
4. Paste your active MCP endpoint URL (it must end with `/mcp`):
   ```text
   https://<your-node>.ts.net/mcp
   ```
5. Leave **Headers** empty. Grok automatically discovers `/.well-known/oauth-protected-resource` and `/.well-known/oauth-authorization-server` (`OAUTH_STRATEGY_DCR`).
6. Click **Add MCP**.

> **OAuth Client ID/Secret:** Grok's web dialog does not require manual client ID or secret entry. `laca` also backfills both Grok redirect URIs (`https://grok.com/connectors-oauth-exchange-code/` and `https://grok.com/connectors-oauth-exchange-code`) into `laca-static-client` for compatibility without rotating existing secrets or tokens.

---

## 2. Approve the OAuth 2.1 Consent Page

1. Grok validates the URL, registers itself dynamically via `POST /oauth/register`, and redirects to your consent screen at `https://<your-node>.ts.net/oauth/authorize`.
2. Confirm the client name shows **Grok**, the scope is **`mcp`**, and the redirect URI is `https://grok.com/connectors-oauth-exchange-code/` (or without trailing slash).
3. Enter your **6-digit LACA Approval PIN** and click **APPROVE ACCESS**.
4. Grok exchanges the authorization code (using PKCE `S256`) for a 30-day access token and a non-rotating 365-day refresh token, then calls `initialize` and `tools/list` (returning all 13 tools).

---

## 3. Verify the Connection

1. Open your loopback dashboard at `http://127.0.0.1:3789/`.
2. Check the **Live MCP & OAuth Event Log** for these events with no errors:
   - `oauth.dcr` (`registered client ...`)
   - `oauth.authorize` (`approved authorization`)
   - `oauth.token` (`issued access token`)
   - `mcp.initialize`
   - `mcp.tools/list` (`returned 13 tools`)

---

## 4. Test Your First Prompt

Start a new Grok conversation with your `laca` connector enabled and run a safe read-only prompt:

> "Use `RepoMap` on `D:/Projects/my-app` (replace with your folder path) to summarize the project structure, and check any matching local skills with `Skill`."

Because `laca` permits access to any directory on your computer, specify a folder path in your prompt so Grok targets the right project immediately.

---

## 5. Revoking Access

To disconnect Grok Web immediately and invalidate all issued tokens:

- Open `http://127.0.0.1:3789/` and click **Revoke All** (wipes all OAuth access and refresh tokens and rotates your 6-digit Approval PIN), **or**
- Send `POST http://127.0.0.1:3789/api/local/revoke-all` from localhost.
