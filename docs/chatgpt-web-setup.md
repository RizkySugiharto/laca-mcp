# Connecting ChatGPT Web to `laca`

This guide walks you through connecting your local `laca` MCP server to **ChatGPT Web** (`chatgpt.com`) using OAuth 2.1 and Dynamic Client Registration (DCR).

---

## Prerequisites

- `laca` is running (`laca setup` or `laca start`) with an active **public HTTPS tunnel** (`https://<your-node>.ts.net/mcp` or `https://<random>.trycloudflare.com/mcp`).
- You have your **6-digit LACA Approval PIN** from the loopback dashboard at `http://127.0.0.1:3789/`. Click the eye icon to reveal the PIN, or click **Copy** to copy it directly.
- Your ChatGPT account can add custom MCP servers under **Plugins** (`https://chatgpt.com/plugins`).

> **Why public HTTPS is required:** OpenAI's cloud backend connects to your MCP URL over the public internet. Private `http://127.0.0.1` or `localhost` URLs are not reachable from ChatGPT Web.

---

## 1. Add `laca` as a Custom MCP Server

1. Open **[chatgpt.com/plugins](https://chatgpt.com/plugins)**.
2. Click **Add** and select the option to add a **custom MCP server**.
3. Enter a display name, such as `LACA Local Agentic Coding Assistant`.
4. Under **Connection**, choose **Server URL** and paste your active MCP endpoint URL (it must end with `/mcp`):
   ```text
   https://<your-node>.ts.net/mcp
   ```
5. Under **Authentication**, select **OAuth**.
6. Leave **Registration method** set to **Dynamic Client Registration (DCR)**. ChatGPT discovers `/.well-known/oauth-protected-resource` and `/.well-known/oauth-authorization-server` automatically.
7. Check **I understand and want to continue**.
8. Click **Create as a plugin**.

> **Note on "OIDC enabled":** If you open **Advanced OAuth settings**, ChatGPT may display **OIDC enabled** as checked because `laca` serves `/.well-known/openid-configuration` with HTTP `200` for OAuth compatibility. Leave it as discovered. It does not block DCR, authorization, or tool execution.

### Alternative: User-Defined OAuth Client

If you prefer manual credentials instead of DCR:

1. Run `laca status` or check the loopback dashboard for `laca-static-client` and its secret.
2. Open **Advanced OAuth settings** in the ChatGPT dialog.
3. Switch **Registration method** to **User-Defined OAuth Client** and enter the static client ID and secret.

`laca` automatically includes ChatGPT Web's redirect URIs on `laca-static-client` and backfills missing defaults on startup without rotating existing secrets or tokens.

---

## 2. Approve the OAuth 2.1 Consent Page

1. After creating the plugin, click **Continue to <your server name>**.
2. ChatGPT opens your server's consent screen at `https://<your-node>.ts.net/oauth/authorize`.
3. Confirm the client name shows **ChatGPT**, the scope is **`mcp`**, and the redirect URI starts with `https://chatgpt.com/`.
4. Enter your **6-digit LACA Approval PIN** and click **APPROVE ACCESS**.
5. ChatGPT exchanges the authorization code (using PKCE `S256`) for a 30-day access token and a non-rotating 365-day refresh token, then calls `initialize` and `tools/list` (returning all 13 tools).

> **Redirect URI details (RFC 9207):** `laca` accepts both ChatGPT's stable redirect URI (`https://chatgpt.com/connector_platform_oauth_redirect`), its apps-manage callback (`https://platform.openai.com/apps-manage/oauth`), and per-connector callbacks (`https://chatgpt.com/connector/oauth/<callback_id>`). Because `laca` advertises `authorization_response_iss_parameter_supported: true` and returns `iss` on authorization redirects, new connectors can use the stable redirect URI. If you created the plugin before upgrading `laca`, ChatGPT may keep using the per-connector callback URL until you re-run discovery or recreate the plugin.

---

## 3. Verify the Connection

1. Open your loopback dashboard at `http://127.0.0.1:3789/`.
2. Check the **Live MCP & OAuth Event Log** for these events with no errors:
   - `oauth.dcr` (`registered client ChatGPT`)
   - `oauth.authorize` (`approved authorization`)
   - `oauth.token` (`issued access token`)
   - `mcp.initialize` (`protocol=2025-11-25`)
   - `mcp.tools/list` (`returned 13 tools`)

---

## 4. Test Your First Prompt

Start a new ChatGPT conversation with your `laca` plugin enabled and run a safe read-only prompt:

> "Use `RepoMap` on `D:/Projects/my-app` (replace with your folder path) to summarize the project structure, and check any matching local skills with `Skill`."

Because `laca` permits access to any directory on your computer, specify a folder path in your prompt so ChatGPT targets the right project immediately.

---

## 5. Custom OAuth Redirect Extensions

If you connect another HTTPS MCP client whose redirect URI is not in the built-in allowlist, add it under `[security]` in `config.toml`:

```toml
[security]
extra_oauth_redirect_prefixes = [
  "https://example.com/oauth/callback",
  "https://example.com/oauth/dynamic/"
]
```

Entries must be exact HTTPS URLs, non-root HTTPS prefixes ending with `/`, or explicit-port loopback prefixes. Wildcards (`*`), bare origins, credentials, queries, fragments, and traversal segments are rejected. See [Configuration & CLI Reference](configuration.md) for all config options.

---

## 6. Revoking Access

To disconnect ChatGPT Web immediately and invalidate all issued tokens:

- Open `http://127.0.0.1:3789/` and click **Revoke All** (wipes all OAuth access and refresh tokens and rotates your 6-digit Approval PIN), **or**
- Send `POST http://127.0.0.1:3789/api/local/revoke-all` from localhost.
