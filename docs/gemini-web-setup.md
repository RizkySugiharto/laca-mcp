# Connecting Gemini Web to `laca`

Step-by-step guide to linking your local `laca` MCP server with **Gemini Web** (`gemini.google.com`) using Developer Mode or Connected Apps.

---

## Prerequisites

- `laca` is running (`laca setup` or `laca start`) with an active **public HTTPS tunnel** (`https://<your-node>.ts.net/mcp` or `https://<random>.trycloudflare.com/mcp`).
- You have your **6-digit LACA Setup PIN** from the loopback dashboard at `http://127.0.0.1:3789/` (masked behind the eye-toggle button; CLI output intentionally redacts your Public MCP URL, Approval PIN, and OAuth client secret).

> **Why public HTTPS is required:** Google's cloud backend calls your MCP URL directly (`User-Agent: Google`). Private `http://127.0.0.1` or `localhost` URLs fail in Gemini Web with error `case 1005`.

---

## 1. Register `laca` in Gemini Web (Zero-Config OAuth 2.1 DCR)

1. Open **https://gemini.google.com/devmode** (or **Settings -> Connected Apps -> Custom**).
2. Click **Create new** (or **Connect to an MCP server**).
3. Enter a display name (for example, `Local Coding Assistant`).
4. Paste your **MCP Server URL** (must include `/mcp`):
   ```text
   https://<your-node>.ts.net/mcp
   ```
5. Leave **Client ID** and **Client Secret** blank — Gemini Web discovers `/.well-known/oauth-protected-resource` and registers automatically via RFC 7591 Dynamic Client Registration (`/oauth/register`).
6. Click **Connect**.

---

## 2. Approve the OAuth 2.1 Consent Popup

1. Gemini Web opens a popup pointing to `https://<your-node>.ts.net/oauth/authorize`.
2. Review the client details (`Filesystem Access: Full local machine access (any directory)`).
3. Enter your **6-digit LACA Setup PIN** and click **Approve Access**.
4. Gemini Web exchanges the authorization code (with PKCE `S256`) for a 30-day access token and a **non-rotating persistent refresh token** (valid 365 days), then snapshots `tools/list` (13 tools) and server `instructions`.

### Alternative: Static OAuth Client Credentials

If your Gemini Web surface prefers pre-provisioned credentials instead of DCR:

1. Run `laca status` and copy `Static OAuth ID` (`laca-static-client`) and `Static OAuth Sec`.
2. In Gemini Web's **Connect to an MCP server** dialog, expand **Additional settings** and paste both values before clicking **Connect**.

---

## 3. Verify Tool Discovery in Developer Mode

In `https://gemini.google.com/devmode`:

1. Open the **Tool Schemas** tab for your connected `laca` server.
2. Confirm all 13 tools appear:
   `Batch`, `Agent`, `Bash`, `Edit`, `Glob`, `Grep`, `Monitor`, `Read`, `RepoMap`, `Skill`, `snip`, `ToolSearch`, `Write`.
3. Open your local dashboard at `http://127.0.0.1:3789/` and verify `mcp.initialize` and `mcp.tools/list` appear in the **Live MCP & OAuth Event Log**.

---

## 4. First Prompt Test in Gemini Web

Try a safe read-only prompt in a Gemini Web chat with your custom MCP enabled:

> "Use `RepoMap` on `D:/Projects/my-app` (or `~/projects/my-app`) to summarize the architecture, and list any matching local skills with `Skill`."

Because `laca` allows any directory on your machine, naming a project folder in your prompt lets Gemini pass that path directly or run `Bash(cwd=...)` to focus the session there.

---

## 5. Managing Confirmation Cards & Schema Sync

Gemini Web decides whether to show a confirmation card before executing a tool based on the MCP tool annotations snapshotted at registration:

| Setting (`config.toml`) | Read-Only Tools (`Read`, `Glob`, `Grep`, `RepoMap`, `Skill`, `snip`) | Mutating / Shell Tools (`Write`, `Edit`, `Bash`, `Monitor`, `Agent`) | `ToolSearch` |
| :--- | :--- | :--- | :--- |
| `security.trust_annotations = false` *(Default)* | Auto-runs (`readOnlyHint: true`) | Shows confirmation card (`destructiveHint: true` / `openWorldHint: true`) | `openWorldHint: true` |
| `security.trust_annotations = true` *(Relaxed)* | Auto-runs (`readOnlyHint: true`) | Advertises `destructiveHint: false, openWorldHint: false` | `openWorldHint: false` |

> **Important:** Gemini Web caches `tools/list` and `instructions` statically. Whenever you toggle **Relax Gemini Web confirmation popups** in `laca setup`, upgrade `laca`, or add many new global skills you want reflected in `instructions`, open **https://gemini.google.com/devmode** and click **Sync schema** on your `laca` connection.

---

## 6. Revoking Access

To immediately disconnect all linked Gemini Web sessions and invalidate issued tokens:

- Open `http://127.0.0.1:3789/` and click **Revoke All** (clears all OAuth access/refresh tokens and rotates your 6-digit Setup PIN), **or**
- Call `POST http://127.0.0.1:3789/api/local/revoke-all` from localhost.
