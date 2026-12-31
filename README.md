<div align="center">

<a href="https://github.com/RizkySugiharto/laca-mcp">
  <img src="assets/banner.svg" alt="LACA: Local Agentic Coding Assistant MCP connecting Gemini Web to your computer" width="100%" />
</a>

<br /><br />

# LACA: Local Agentic Coding Assistant MCP

**Connect Gemini Web (`gemini.google.com`), ChatGPT Web (`chatgpt.com`), Claude Web (`claude.ai`), and Grok Web (`grok.com`) directly to files, folders, and tools on your own computer.**
Single Rust binary. Built-in OAuth 2.1 security. Automated Tailscale Funnel or Cloudflare Tunnel.

<p>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-PolyForm%20Noncommercial%201.0.0-ff7a1a?style=flat-square" alt="License: PolyForm Noncommercial 1.0.0" /></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Built%20with-Rust%202024-0f0f0f?style=flat-square&logo=rust&logoColor=ff7a1a" alt="Built with Rust" /></a>
  <a href="docs/protocols-oauth-mcp.md"><img src="https://img.shields.io/badge/MCP-Streamable%20HTTP%20%2B%20Stdio-151515?style=flat-square" alt="MCP Streamable HTTP and Stdio" /></a>
  <a href="docs/tools-reference.md"><img src="https://img.shields.io/badge/Tools-16%20Hybrid%20%2B%20LSP%20%2B%20Code%20Mode-4ade80?style=flat-square&labelColor=0f0f0f" alt="16 Hybrid Batch, LSP, and Code Mode Tools" /></a>
  <a href="docs/security-model.md"><img src="https://img.shields.io/badge/Auth-OAuth%202.1%20%2B%20PKCE%20%2B%20PIN-ff7a1a?style=flat-square&labelColor=0f0f0f" alt="OAuth 2.1 PKCE and 6-Digit PIN" /></a>
  <img src="https://img.shields.io/badge/OS-Windows%20%7C%20macOS%20%7C%20Linux-a3a29c?style=flat-square&labelColor=0f0f0f" alt="Supports Windows, macOS, and Linux" />
  <a href="https://github.com/RizkySugiharto/laca-mcp/actions"><img src="https://img.shields.io/badge/CI-Release%20Matrix-151515?style=flat-square&logo=githubactions&logoColor=f3f2ed" alt="Release Matrix" /></a>
</p>

<p>
  <a href="#complete-beginner-setup-guide">Beginner Setup</a> ·
  <a href="#how-it-works">How It Works</a> ·
  <a href="#what-laca-can-do">What It Does</a> ·
  <a href="#security-at-a-glance">Security</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="docs/README.md">Full Docs</a> ·
  <a href="llms.txt">llms.txt</a>
</p>

</div>

---

> **TL;DR (What is LACA?)**: **LACA** (`laca-mcp`, short for *Local Agentic Coding Assistant MCP*) is a free-for-personal-use program you run on Windows, macOS, or Linux. It lets **Gemini Web** (`gemini.google.com`), **ChatGPT Web** (`chatgpt.com`), **Claude Web** (`claude.ai`), and **Grok Web** (`grok.com`) safely read files, search folders, edit code, run terminal commands, and use your local AI skills on your own computer. It includes its own secure login system (OAuth 2.1 with PKCE `S256`, RFC 9207 issuer checks, and a 6-digit PIN), sets up a safe HTTPS connection (Tailscale Funnel or Cloudflare Tunnel), updates itself with `laca update`, and works with local MCP apps like Antigravity CLI, Claude Code, and Codex.

---

## Non-Commercial License Notice

**LACA is free to read, use, modify, and share for personal, educational, research, and community purposes only.**
Commercial use is not allowed under the **[PolyForm Noncommercial License 1.0.0](LICENSE)**. See [LICENSE](LICENSE) for full terms and commercial inquiry instructions.

---

## Who This Guide Is For

You do **not** need to be a programmer or know Rust to follow the setup below. Every word of jargon is explained in plain English, and you can jump straight to the [Glossary for Beginners](#glossary-for-beginners) anytime.

---

## How It Works

<p align="center">
  <img src="assets/how-it-works.svg" alt="Four beginner steps: create a free Tailscale account, install LACA, open the local dashboard to copy the URL and PIN, and paste them into Gemini Web" width="100%" />
</p>

Normally, web AI assistants like Gemini Web, ChatGPT Web, Claude Web, and Grok Web only see what you paste into the chat box. **LACA** acts like a locked bridge between those cloud websites and your computer:

1. A free tunnel (**Tailscale Funnel** or **Cloudflare Tunnel**) gives your computer a temporary or permanent `https://...` address without changing your home Wi-Fi router settings.
2. **LACA** sits behind that address and blocks everyone who does not have your **OAuth 2.1 login token** (approved with a **6-digit PIN** that only you can see on your own screen).
3. Once connected, Gemini Web, ChatGPT Web, Claude Web, or Grok Web can call **16 built-in tools** (grouped and batched so requests stay fast and avoid timeouts) to help you inspect projects, query semantic code intelligence (`LSP`), search the web (`builtin__web_search`), write or fix files, and run commands.

<p align="center">
  <img src="assets/architecture.svg" alt="LACA architecture showing Gemini Web connecting through Tailscale Funnel or Cloudflared HTTP/2 into the OAuth 2.1 gate, isolated loopback control plane, and 15-tool batch harness" width="100%" />
</p>

---

## Complete Beginner Setup Guide

Plan for about **5 to 10 minutes** the first time. After setup, you only need to run `laca start` (or turn on autostart so it launches when your computer turns on).

### What You Need Before Starting

- A computer running **Windows 10/11**, **macOS**, or **Linux**.
- A **Google account** that can open **[gemini.google.com](https://gemini.google.com)** (with Connected Apps / Developer Mode available), an **OpenAI account** that can add custom MCP servers at **[chatgpt.com/plugins](https://chatgpt.com/plugins)**, a **Claude account** that can add custom connectors at **[claude.ai/plugins](https://claude.ai/plugins)**, **OR** a **Grok account** that can open **Settings -> Connect Apps** at **[grok.com](https://grok.com)**.
- Either:
  - A free **[Tailscale](https://tailscale.com)** account *(recommended: keeps the same web address every time)*, **OR**
  - **No extra account at all** using **Cloudflare Tunnel** *(gives a temporary web address that changes each time you restart)*.

---

### Step 1: Set Up Tailscale (Skip This Step If Using Cloudflare Tunnel)

**What is Tailscale?** It is a free networking app that lets your computer create a secure `https://...ts.net` web address so Gemini Web can reach LACA safely, without opening ports on your home router.

1. **Create a free Tailscale account.**
   Go to [tailscale.com](https://tailscale.com) and click **Get started** (you can sign in with Google, GitHub, Microsoft, or email).
2. **Install Tailscale on your computer** *(optional, recommended for beginners)*.
   Download the installer for Windows, macOS, or Linux from [tailscale.com/download](https://tailscale.com/download), open it, and sign in.
   - *Tip:* Even if you skip installing the desktop app, `laca setup` can automatically download a portable Tailscale copy into your user folder without asking for administrator rights.
3. **Turn on HTTPS Certificates (one-time switch).**
   - Open the [Tailscale DNS Admin page](https://login.tailscale.com/admin/dns).
   - Scroll to **HTTPS Certificates** and click **Enable HTTPS**.
   - Make sure **MagicDNS** is turned on (it is enabled by default for new accounts).
4. **Allow Tailscale Funnel when prompted.**
   - When LACA starts Tailscale Funnel for the first time, if Funnel is not yet allowed on your account, LACA opens the exact Tailscale admin page in your browser so you can click **Enable** once.
   - *Not sure if it worked?* You can always double-check on the [Tailscale Access Controls page](https://login.tailscale.com/admin/acls).

---

### Step 2: Install LACA on Your Computer

Open your terminal app:
- **Windows:** Press the **Start** key, type `PowerShell`, and press **Enter**.
- **macOS:** Press `Command + Space`, type `Terminal`, and press **Enter**.
- **Linux:** Open your **Terminal** application.

Then copy and paste **one** of the options below.

#### Option A: One-Line Installer (Easiest, No Rust Required)

> **Note:** Prebuilt installers download the latest tagged GitHub Release. If a release binary has not been published yet on the [Releases page](https://github.com/RizkySugiharto/laca-mcp/releases), use **Option B (Build from Source)** right below.

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/RizkySugiharto/laca-mcp/main/install/install.ps1 | iex
```

**macOS / Linux:**
```sh
curl -fsSL https://raw.githubusercontent.com/RizkySugiharto/laca-mcp/main/install/install.sh | sh
```

**Or with Node.js >= 18 (`npx`):**
```sh
npx laca-mcp setup
```

#### Option B: Build from Source (Works Anytime)

If you want to compile LACA directly from this repository:

1. Install Rust from [rustup.rs](https://rustup.rs) (one-time installer).
2. Install [Git](https://git-scm.com/downloads) if you do not have it yet.
3. Run:
   ```sh
   git clone https://github.com/RizkySugiharto/laca-mcp.git
   cd laca-mcp
   cargo build --release
   ```
4. Your ready-to-run program is at:
   - Windows: `target\release\laca.exe`
   - macOS / Linux: `target/release/laca`

---

### Step 3: Run the 5-Step Setup Wizard

In the same terminal window, run:

```sh
laca setup
```

*(If you built from source without copying `laca` onto your `PATH`, run `.\target\release\laca.exe setup` on Windows or `./target/release/laca setup` on macOS/Linux.)*

Use your **Up / Down arrow keys** (`Space` to toggle multi-select items) and press **Enter**:

| Step | Recommended Choice | What It Means |
| :--- | :--- | :--- |
| **1. Select tunnel provider** | **Tailscale Funnel** | Gives you a permanent `https://<name>.ts.net/mcp` address. Choose **Cloudflare Tunnel** for zero accounts (temporary address), or **None** for local-only testing. |
| **2. Relax confirmation popups?** | **No** *(Safer)* | Cloud clients ask before editing files or running shell commands. Choose **Yes** only if you trust every prompt on your personal PC. |
| **3. Optional script runtimes** | Install if needed | Probes **Node.js >= 20** and **Python >= 3.10** (powering `McpScript` Code Mode and recommended MCP servers) with confirmed OS package-manager install. |
| **4. Recommended MCP servers** | Optional (`computer-use`, `chrome-devtools-mcp`) | Interactive catalog (`laca recommend`) with prerequisite checks (Node.js, Chrome/Chromium, OS tools), confirmed install, mode selection, and `_npx` pre-caching. |
| **5. Start server & tunnel now?** | **Yes** | Starts LACA right away and opens your private local dashboard in your browser. |

---

### Step 4: Open Your Local Dashboard (Copy Your URL and 6-Digit PIN)

For your safety, **LACA hides your web address, 6-digit PIN, and file paths inside the terminal window.**

Instead, your browser opens your private **Loopback Control Plane** (only visible on your own computer, usually `http://127.0.0.1:3789/`):

<p align="center">
  <img src="assets/dashboard-preview.svg" alt="Preview of the LACA loopback-only control plane dashboard showing masked MCP URL, masked 6-digit Approval PIN, status KPI strip, and event log" width="100%" />
</p>

On that page:
1. Wait until the top-right badge turns green (**`TAILSCALE: RUNNING`** or **`CLOUDFLARED: RUNNING`**).
2. Under **MCP Endpoint URL**, click **Copy** (the eye icon reveals it if you want to check it).
3. Under **OAuth 2.1 Approval PIN**, keep the tab open or click **Copy** so you have the 6 digits ready.

> **Privacy check:** Anyone outside your computer who visits your tunnel's main page `/` or `/api/local/*` gets blocked with `403 Forbidden`. Only your own computer can open the dashboard.

---

### Step 5: Connect LACA to Gemini Web, ChatGPT Web, or Claude Web

Choose the AI client you use below. Both connect through OAuth 2.1 with Dynamic Client Registration (DCR) and share the same 15-tool harness.

#### Option A: Gemini Web (`gemini.google.com`)

1. Open **[gemini.google.com/devmode](https://gemini.google.com/devmode)** (or **Settings -> Connected Apps -> Custom** in Gemini Web).
2. Click **Create new** (or **Connect to an MCP server**).
3. Type a friendly name such as `My Computer (LACA)`.
4. Paste your **MCP Endpoint URL** (make sure it ends with `/mcp`, like `https://your-device.ts.net/mcp`).
5. **Leave Client ID and Client Secret blank.** LACA configures OAuth 2.1 automatically.
6. Click **Connect**.
7. A secure approval popup appears: enter your **6-digit LACA Approval PIN** and click **Approve Access**.
8. Open the **Tool Schemas** tab in Developer Mode to verify all **15 tools** appear.

Full guide: [docs/gemini-web-setup.md](docs/gemini-web-setup.md).

#### Option B: ChatGPT Web (`chatgpt.com`)

1. Open **[chatgpt.com/plugins](https://chatgpt.com/plugins)**.
2. Click **Add** and select the option to add a **custom MCP server**.
3. Type a friendly name such as `LACA Local Agentic Coding Assistant`.
4. Under **Connection**, choose **Server URL** and paste your **MCP Endpoint URL** (make sure it ends with `/mcp`).
5. Under **Authentication**, choose **OAuth** (leave **Registration method** as **Dynamic Client Registration (DCR)**).
6. Check **I understand and want to continue** and click **Create as a plugin**.
7. Click **Continue to <your server name>** to open the approval screen, enter your **6-digit LACA Approval PIN**, and click **APPROVE ACCESS**.
8. Open the local dashboard at `http://127.0.0.1:3789/` to verify `oauth.dcr`, `oauth.authorize`, `oauth.token`, `mcp.initialize`, and `mcp.tools/list` (`returned 13 tools`) appear cleanly.

Full guide: [docs/chatgpt-web-setup.md](docs/chatgpt-web-setup.md).

#### Option C: Claude Web (`claude.ai`)

1. Open **[claude.ai/plugins](https://claude.ai/plugins)** (or **Settings -> Connectors -> Add custom connector**).
2. Type a friendly name such as `LACA MCP` and paste your **MCP Endpoint URL** (make sure it ends with `/mcp`).
3. Leave **OAuth Client ID** and **OAuth Client Secret** blank so Claude Web uses Dynamic Client Registration (DCR).
4. Save the connector and click **Connect**.
5. Enter your **6-digit LACA Approval PIN** on the approval screen and click **APPROVE ACCESS**.
6. Open the local dashboard at `http://127.0.0.1:3789/` to verify `oauth.dcr`, `oauth.authorize`, `oauth.token`, `mcp.initialize`, and `mcp.tools/list` (`returned 13 tools`) appear cleanly.

Full guide: [docs/claude-web-setup.md](docs/claude-web-setup.md).

#### Option D: Grok Web (`grok.com`)

1. Open **[grok.com](https://grok.com)** and go to **Settings -> Connect Apps -> Add MCP Server**.
2. Type a friendly name such as `LACA MCP` and paste your **MCP Endpoint URL** (make sure it ends with `/mcp`).
3. Leave **Headers** empty. Grok discovers OAuth 2.1 Dynamic Client Registration (DCR) automatically.
4. Click **Add MCP**, enter your **6-digit LACA Approval PIN** on the approval screen, and click **APPROVE ACCESS**.
5. Open the local dashboard at `http://127.0.0.1:3789/` to verify `oauth.dcr`, `oauth.authorize`, `oauth.token`, `mcp.initialize`, and `mcp.tools/list` (`returned 13 tools`) appear cleanly.

Full guide: [docs/grok-web-setup.md](docs/grok-web-setup.md).

---

### Step 6: Try Your First Prompt

Start a new chat on Gemini Web with your LACA connector enabled and try a safe read-only prompt:

> "Use `RepoMap` on `C:/Users/me/projects/my-app` (replace with your folder path) and explain what this project does in plain English."

Or ask it to list your local skills:

> "Use `Skill` to search my local skills for documentation or testing guides."

---

### Optional: Start LACA Automatically When You Log In

```sh
laca autostart enable
laca autostart status
```

To turn it off later:

```sh
laca autostart disable
```

---

## Using LACA with Local Coding Apps (No Tunnel Needed)

LACA also works directly with local tools such as **Antigravity CLI**, **Claude Code**, **OpenClaude**, and **Codex** over standard input/output (`stdio`). No Tailscale account or internet tunnel is needed:

```json
{
  "mcpServers": {
    "laca": {
      "command": "laca",
      "args": ["stdio"]
    }
  }
}
```

See [docs/configuration.md](docs/configuration.md) for all CLI flags, `config.toml` settings, and environment variables.

---

## What LACA Can Do

### The 16-Tool Hybrid Batch, LSP & Code Mode Harness

Gemini Web limits how many tool calls it can make per turn and enforces a ~60-second timeout. LACA keeps its surface frozen at **16 flat, batched tools** so complex, reactive, or multi-step jobs run locally in fewer web round trips:

| Tool | Plain-English Role | Safety Mode (Default) |
| :--- | :--- | :--- |
| **`Batch`** | Run up to 25 steps (reads in parallel, edits sequentially, direct `mcp__*` / `builtin__*` support) in **1 call** | Asks confirmation |
| **`McpBatch`** | Run declarative external/local pipelines (up to 100 templates, `vars`, `repeat`, `for_each`, `save_as`, `when_*`, `until_*`) with `600s` `Monitor` promotion | Asks confirmation |
| **`McpScript`** | Run **Python >= 3.10** or **JavaScript (Node >= 20)** Code Mode scripts with unlimited bridged MCP/tool/`Agent` calls over an authenticated loopback bridge | Asks confirmation |
| **`Read`** | Read 1 file or up to 16 files at once with line numbers and dedup | Read-only (auto-runs) |
| **`Write`** | Create or overwrite 1 to 20 files with automatic undo backups | Asks confirmation |
| **`Edit`** | Make targeted text replacements (up to 30 edits) with diff output | Asks confirmation |
| **`Glob`** | Find files quickly by name pattern (respects `.gitignore`) | Read-only (auto-runs) |
| **`Grep`** | Search text inside files using built-in parallel ripgrep | Read-only (auto-runs) |
| **`LSP`** | Semantic code intelligence (`goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation`, `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`, `diagnostics`) with PATH auto-detection & parallel `calls[]` batching | Read-only (auto-runs) |
| **`Bash`** | Run terminal commands (auto-backgrounds long jobs before timeout; blocks local agent CLIs by default) | Asks confirmation |
| **`Monitor`** | Start, poll, list, or stop background jobs, promoted `mcp-*`/`script-*` tasks, and async agents | Asks confirmation |
| **`RepoMap`** | Build a smart code outline using Tree-sitter (8 languages) + RAG | Read-only (auto-runs) |
| **`Skill`** | Search and load local `SKILL.md` instruction guides | Read-only (auto-runs) |
| **`snip`** | Inspect long truncated outputs and save working-memory notes | Read-only (auto-runs) |
| **`ToolSearch`** | Compact-schema discovery (~5x smaller), 5 deferred built-ins (`git_status`, `git_diff`, `file_undo`, `web_fetch`, `web_search`), and downstream MCP servers | External / ask |
| **`Agent`** | Run a focused local autonomous subagent (toggleable on/off; HTTP backends by default, local CLI backends blocked unless explicitly enabled; optional git worktree isolation) | Asks confirmation |

### Key Updates & Optimizations

- **`Agent` Tool Toggle & Local Agent CLI Blocker**: Ensure web agents actually use LACA instead of shelling out to local coding CLIs (`agy`, `openclaude`, `claude`, `codex`, `gemini`). By default, `[agent] allow_cli_backends = false` blocks local agent CLIs in both `Agent` backend fallback and command-position shell checks (`Bash`, `Monitor`, `Edit.verify_command`) — including full paths, Windows extensions, `cmd /c`, `powershell -Command`, and `npx` package runners — while keeping harmless mentions like `git commit -m "claude"` or `rg agy src/` allowed. You can also disable `Agent(action="run")` completely (preserving `status`/`stop`/`list` for in-flight jobs and keeping the static 16-tool surface) live without restarting from the dashboard (**`Tools`** tab policy strip, `Agent` row button, or **`LACA (This Server)`** card), `config.toml` (`[agent] enabled`, `allow_cli_backends`, `blocked_cli_binaries`), or CLI (`laca agent status | enable | disable | allow-cli | block-cli`).
- **Tools Explorer (`Tools` tab + `laca tools`)**: Browse LACA's own server metadata (`server_name`, version, transport, counts, `trust_annotations`, shell, CWD, and generated `initialize.instructions`), all 16 top-level tools, 5 deferred built-ins (`builtin__web_search` included), and cached/live downstream MCP tool schemas. Served lazily via strict-loopback `GET /api/local/tools` (so `/api/local/status` stays lightweight). Click any row to open the **Tool Detail** modal with parsed parameters, safety annotations, server instructions, syntax-tinted JSON `inputSchema`, and copy buttons. Also available from the CLI via `laca tools [--server <name>] [--json]`.
- **Event Field Terminal Viewer & Task-Event Linkage**: Click any event or task row (`JSON · #id` / `Inspect` in **Tasks & Sessions**) to open the **Event Detail** modal with a human-readable **`Terminal`** tab (object switcher `Response` | `Request` | `Raw JSON`, auto-discovered nested field dropdown, line numbers, wrap & `\n` unescape toggles, `Show Secrets` masking parity, and `Copy Terminal`).
- **10-Minute ETag Update Reminder & Dashboard Self-Update**: While `laca start` runs, LACA checks GitHub Releases every **10 minutes** (configurable via `[update] check_interval_minutes`, minimum `5`) using `If-None-Match` ETags so unchanged checks preserve API quota. The topbar version pill and dismissible update banner display upgrade commands, collapsible release notes, **`Check Now`**, **`Dismiss`**, and an async **`Update Now`** button with channel-aware handling (`standalone` SHA-256 + `--version` smoke check + optional auto-restart, global `npm`, transient `npx` guidance, `cargo install`, and guarded `local_build`), live phase/log output, and shared `dismissed_version` with interactive CLI reminders (`laca update --dismiss`; `laca stdio` stays silent).
- **Anti-Call-Limit & Discovery Optimizations**: Compact typed signatures in `ToolSearch` (~5x smaller than raw JSON schemas, reducing truncation and repeat calls), iterable JS `mcp.tools("<server>")` array ergonomics, rolling per-client HTTP call-budget telemetry (`budget_warn_at = 5`, `budget_handoff_at = 8`, `90s` idle reset) with graceful `Monitor` handoffs, and desktop notifications on background `Agent`/`McpScript` completion.
- **Dashboard & Control-Plane Upgrades**: Per-server downstream MCP lifecycle controls (`Start`/`Stop`, `Restart`, persistent `Enable`/`Disable`, **`Tools`** jump button), pinned **`LACA (This Server)`** card inside **`OAuth & MCPs`**, per-client OAuth token count & **`Revoke`** button, framed lazy-loading **Event Detail** JSON modal with masked `Show Secrets` toggle, **Access Scopes** tab with native OS folder picker, and clean Windows console/output handling.
- **Plug-and-Play MCP Recommendations**: `laca recommend` (`--list`, `--install computer-use`, `--install chrome-devtools-mcp`) probes OS prerequisites (Node.js, Google Chrome/Chromium, Linux X11/Wayland utilities), installs missing runtimes with confirmation, supports interactive Chrome connection modes (`--autoConnect`, managed window, `--headless`), and pre-caches `_npx` packages.

Full parameter documentation lives in [docs/tools-reference.md](docs/tools-reference.md).

### Why Compare LACA to Manual Copy-Paste or Generic MCP Bridges?

| Feature | Manual Copy-Paste | Basic Local MCP Server | LACA (`laca-mcp`) |
| :--- | :--- | :--- | :--- |
| Works with Gemini Web, ChatGPT Web & Claude Web | Manual only | Usually fails (`localhost` blocked) | Built-in HTTPS tunnel + OAuth 2.1 DCR + RFC 9207 `iss` |
| Setup difficulty | High (lots of pasting) | Often requires manual ngrok/reverse proxy | 5-step arrow-key `laca setup` |
| Rust / Node / Python runtime required | None | Often requires Node or Python | Single static Rust binary |
| Handles Gemini Web ~60s timeout | N/A | Often times out on long builds | `<=48s` cap + auto-backgrounding to `Monitor` |
| Security boundary | Manual | Often lacks PIN consent or proxy header checks | OAuth 2.1 + PKCE S256 + 6-digit PIN + `403` tunnel isolation |
| Codebase awareness | Paste whole files | Basic file read only | 8-language Tree-sitter RepoMap + PageRank + BM25 |
| Output compaction | Manual trimming | Context floods quickly | Built-in RTK compaction + `snip` spillover notes |

---

## Security at a Glance

Because LACA links a cloud website to your computer, defense-in-depth is built into every layer:

- **OAuth 2.1 + PKCE (`S256`) + 6-Digit Approval PIN**: Every remote `/mcp` request requires a valid Bearer token verified in constant time. New clients must pass your 6-digit PIN.
- **Strict Loopback Control Plane**: Your dashboard (`/`) and admin APIs (`/api/local/*`) return `403 Forbidden` to any request coming through a tunnel, proxy header, or non-localhost address.
- **Optional Access Scopes**: By default LACA grants full local access (0 configured scopes), or you can restrict access to specific directories or drives anytime from the loopback dashboard's **Access Scopes** tab (changes apply immediately and save to `config.toml`).
- **Redacted Secret Output**: CLI commands and default logs never print your Public MCP URL, 6-digit Approval PIN, or Static OAuth client secret (local dashboard URLs, file paths, and Tailscale login/Funnel links stay visible for easy troubleshooting).
- **PathGuard Protection**: Blocks access to `oauth_state.json`, its temp files, and special OS devices (`/dev/*`, `/proc/*`, raw Windows device paths).
- **Read-Before-Edit + Undo Stack**: Prevents blind overwrites of changed files and keeps the last 50 snapshots for rollback via `ToolSearch(invoke_tool="builtin__file_undo")`.
- **Confirmation Cards by Default**: Mutating tools ask for your approval in Gemini Web unless you intentionally enable relaxed mode.
- **Local Agent CLI Blocker (Default On)**: Blocks command-position invocations of `agy`, `openclaude`, `claude`, `codex`, `gemini` (plus configurable `agent.blocked_cli_binaries`) in `Bash`, `Monitor`, `Edit.verify_command`, and `Agent` fallback unless you explicitly opt in via the dashboard or `laca agent allow-cli`.
- **One-Click Revoke All**: Open your local dashboard and click **Revoke All** to disconnect every client and rotate your PIN instantly.

Read the full threat model in [docs/security-model.md](docs/security-model.md) and report vulnerabilities privately via [SECURITY.md](SECURITY.md).

---

## Troubleshooting Quick Fixes

| Problem / Error | Likely Cause | Fix |
| :--- | :--- | :--- |
| Gemini Web shows **`case 1005`** | Used `http://127.0.0.1` or `localhost` instead of public HTTPS | Run `laca setup` with **Tailscale Funnel** or **Cloudflare Tunnel**, and paste the `https://.../mcp` URL |
| `laca` command not found | Binary folder is not on your `PATH` yet | Close and reopen your terminal, or run `target\release\laca.exe` / `./target/release/laca` directly |
| Tailscale Funnel link will not start | HTTPS Certificates or Funnel not enabled on your tailnet | Visit [login.tailscale.com/admin/dns](https://login.tailscale.com/admin/dns) to turn on **HTTPS Certificates**, then retry `laca start` |
| Changed confirmation mode or updated `laca`, but Gemini Web behaves the old way | Gemini Web caches tool schemas | Open [gemini.google.com/devmode](https://gemini.google.com/devmode) and click **Sync schema** |
| Grok Web shows **`Sorry, there was a problem connecting to this MCP server.`** | Running an older `laca` build without Grok Web redirect URIs in the OAuth allowlist | Update with `laca update` (or rebuild), restart the server, and retry ([docs/grok-web-setup.md](docs/grok-web-setup.md)) |
| Claude Web shows **`Couldn't register with ... sign-in service`** | Running an older `laca` build without Claude Web redirect URIs in the OAuth allowlist | Rebuild/update to the latest `laca`, restart the server, and click **Connect** again ([docs/claude-web-setup.md](docs/claude-web-setup.md)) |
| ChatGPT Web shows **`Some app settings were rejected`** | Running an older `laca` build without ChatGPT redirect URIs in the OAuth allowlist | Rebuild/update to the latest `laca`, restart the server, and retry ([docs/chatgpt-web-setup.md](docs/chatgpt-web-setup.md)) |
| Lost track of your PIN or Public MCP URL | Public MCP URL, Approval PIN, and OAuth secret are redacted in terminal output for security | Open your local dashboard at `http://127.0.0.1:3789/` and click the eye icon or **Copy** |
| Installer returns HTTP 404 | No GitHub Release binary published yet | Build from source using [Option B](#option-b-build-from-source-works-anytime) |

More fixes (including `case 1178` and `case 1280`): [docs/troubleshooting.md](docs/troubleshooting.md).

---

## FAQ

### Is LACA free to use?
Yes, for **personal, educational, research, and noncommercial community use** under the [PolyForm Noncommercial License 1.0.0](LICENSE). Commercial use is not permitted without written permission from the author.

### Does LACA work with ChatGPT Web, Claude Web, and Grok Web as well as Gemini Web?
Yes. LACA supports **Gemini Web** (`gemini.google.com`), **ChatGPT Web** (`chatgpt.com/plugins`), **Claude Web** (`claude.ai/plugins`), and **Grok Web** (`grok.com`) over Streamable HTTP and OAuth 2.1 DCR (with RFC 9207 `iss` support and built-in redirect allowlisting for all four clients). See [docs/gemini-web-setup.md](docs/gemini-web-setup.md), [docs/chatgpt-web-setup.md](docs/chatgpt-web-setup.md), [docs/claude-web-setup.md](docs/claude-web-setup.md), and [docs/grok-web-setup.md](docs/grok-web-setup.md).

### Does LACA work on Gemini Web free and paid plans?
LACA works wherever **Gemini Web Developer Mode / Connected Apps** lets you add a custom remote MCP server over HTTPS with OAuth 2.1. Check [gemini.google.com/devmode](https://gemini.google.com/devmode) on your Google account.

### Do I have to use Tailscale?
No. **Tailscale Funnel** is recommended because it gives you a stable `https://<your-node>.ts.net/mcp` URL. If you prefer not to create any account, choose **Cloudflare Tunnel** during `laca setup` (note that Quick Tunnel URLs change when restarted). For local apps like Claude Code or Antigravity CLI, choose **None** or use `laca stdio`.

### Can Gemini Web delete everything on my computer?
By default, Gemini Web shows a **confirmation card** before LACA edits files, writes files, or runs shell commands (`security.trust_annotations = false`). LACA also includes a destructive shell blocklist, read-before-edit checks, and a 50-snapshot undo stack. Because shell commands still run with your normal user permissions, review confirmation cards carefully and avoid connecting untrusted prompts.

### Does LACA send my files to anyone other than Gemini Web when I ask?
No. LACA runs locally on your computer with zero telemetry or third-party analytics servers. Files are only read and returned to the MCP client you explicitly authorized (such as Gemini Web) when you ask a question or approve a tool call.

### Why does the dashboard hide my URL and PIN behind dots?
To prevent accidental leaks when you share screenshots, stream your screen, or copy logs into a bug report. Click the eye icon to view them or click **Copy** to copy the real value directly.

### Can I update or uninstall LACA cleanly?
Yes. LACA checks GitHub Releases every 10 minutes (with `If-None-Match` ETags) and reminds you in the loopback dashboard and interactive CLI commands (`laca stdio` stays quiet). Click **Update Now** in the dashboard (with live progress logs and optional auto-restart for standalone installs) or run `laca update` (`--check` to preview, `--dismiss` to mute that release) with mandatory SHA-256 verification against `SHA256SUMS.txt`. Your OAuth tokens, active sessions, and `config.toml` live in `%APPDATA%\laca` (Windows) or `~/.laca` (macOS/Linux) and survive upgrades. To remove LACA later, run `laca uninstall` (use `--dry-run` to preview, or `--purge` to also delete your data directory); it never uninstalls system Tailscale. After upgrading, restart any running `laca start` server and click **Sync schema** in Gemini Web Developer Mode so it picks up any updated tool descriptions.

---

## Glossary for Beginners

- **MCP (Model Context Protocol):** An open standard that lets AI apps like Gemini Web, ChatGPT Web, Claude Web, and Grok Web safely talk to external tools and local files.
- **Tailscale Funnel:** A free Tailscale feature that gives your computer a secure `https://...ts.net` address so cloud AI backends can reach LACA without router setup.
- **Cloudflare Tunnel:** An alternative free HTTPS tunnel (`*.trycloudflare.com`) that requires no account for quick testing.
- **OAuth 2.1:** The standard login protocol that lets you grant Gemini Web, ChatGPT Web, Claude Web, or Grok Web access without sharing passwords.
- **Loopback / `127.0.0.1`:** A private network address that only works on your own computer; outsiders on the internet cannot open it.
- **Stdio Mode:** Connecting two programs on the same computer directly (no internet tunnel needed).
- **Skill (`SKILL.md`):** A plain-text instruction file teaching an AI agent how to handle a specific task or project workflow.

---

## Documentation Hub

| Guide | What You Will Find |
| :--- | :--- |
| [docs/README.md](docs/README.md) | Complete documentation index |
| [docs/getting-started.md](docs/getting-started.md) | Quick install, setup wizard, verification, OS autostart |
| [docs/gemini-web-setup.md](docs/gemini-web-setup.md) | Gemini Web Connected Apps / Developer Mode OAuth 2.1 guide |
| [docs/chatgpt-web-setup.md](docs/chatgpt-web-setup.md) | ChatGPT Web custom MCP server OAuth 2.1 DCR guide |
| [docs/claude-web-setup.md](docs/claude-web-setup.md) | Claude Web custom connector OAuth 2.1 DCR guide |
| [docs/grok-web-setup.md](docs/grok-web-setup.md) | Grok Web custom MCP connector OAuth 2.1 DCR guide |
| [docs/tools-reference.md](docs/tools-reference.md) | Full reference for all 16 tools and 5 deferred built-ins |
| [docs/configuration.md](docs/configuration.md) | CLI commands, `config.toml`, env vars, stdio config |
| [docs/troubleshooting.md](docs/troubleshooting.md) | Error codes (`1005`, `1178`, `1280`), tunnels, OAuth fixes |
| [docs/architecture.md](docs/architecture.md) | System topology, crate layout, concurrency, release matrix |
| [docs/protocols-oauth-mcp.md](docs/protocols-oauth-mcp.md) | Streamable HTTP, RFC 9728/8414/7591, PKCE, refresh tokens |
| [docs/tunneling.md](docs/tunneling.md) | Tailscale Funnel state machine, watchdog, Cloudflared |
| [docs/rag-repomap-skills.md](docs/rag-repomap-skills.md) | Tree-sitter RepoMap, PageRank, BM25/RRF, RTK spillover |
| [docs/security-model.md](docs/security-model.md) | Threat model, `is_strict_local_request`, `PathGuard` |
| [docs/adr/README.md](docs/adr/README.md) | Architecture Decision Records (`ADR-0001` to `ADR-0020`) |
| [CONTEXT.md](CONTEXT.md) | Canonical domain model and invariants |
| [AGENTS.md](AGENTS.md) | Rules and workflows for AI coding agents |
| [llms.txt](llms.txt) | Machine-readable index for AI search engines and LLMs |

---

## Contributing & Community

Contributions that align with personal, educational, and community use are welcome. Please read:

- [CONTRIBUTING.md](CONTRIBUTING.md)
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- [SECURITY.md](SECURITY.md)

## License & Citation

- **License:** [PolyForm Noncommercial License 1.0.0](LICENSE). Copyright (c) 2026 Rizky Sugiharto. Commercial use is prohibited without separate permission.
- **Citation:** See [CITATION.cff](CITATION.cff) if you reference LACA in articles, guides, or research.
