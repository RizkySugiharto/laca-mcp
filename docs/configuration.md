# Configuration & CLI Reference

Complete reference for `laca` subcommands, flags, `config.toml` fields, environment variables, OS autostart, and local stdio integration.

---

## Data Directory & Files

| OS | Default `<data_dir>` | Override |
| :--- | :--- | :--- |
| Windows | `%APPDATA%\laca` | `--data-dir <PATH>` or `LACA_DATA_DIR` |
| macOS / Linux | `~/.laca` | `--data-dir <PATH>` or `LACA_DATA_DIR` |

Files stored under `<data_dir>`:

| Path | Purpose |
| :--- | :--- |
| `config.toml` | User configuration written by `laca setup` or edited manually |
| `oauth_state.json` | Registered OAuth 2.1 clients and active tokens (`0600` on Unix; **blocked by `PathGuard`**; the 6-digit Approval PIN auto-rotates every 30s in memory) |
| `downstream_state.json` | Persistent per-server Enable/Disable state for downstream MCP servers managed from the dashboard |
| `update_check.json` | Cached latest stable GitHub Release metadata for passive update notices (24h TTL) |
| `spillovers/` | Content-addressed oversized tool outputs (`<snip_id>.txt`), `_index.json`, and working-memory `_notes.json` |
| `cache/repomap/` | Per-root Tree-sitter AST tag caches (`<sha256-16>.json`) keyed by file `mtime` + byte size |
| `bin/tailscale/` | Fallback rootless Tailscale binaries (when OS package-manager install is unavailable or `tailscale_install_mode = "userspace"`) |
| `bin/cloudflared(.exe)` | Auto-downloaded `cloudflared` binary (when using Cloudflare Tunnel) |
| `tailscale/` | Userspace `tailscaled.state` and Unix control socket (`tailscaled.sock`) |
| `tmp/` | Ephemeral per-command CWD capture files (auto-deleted after each foreground `Bash` call) |
| `script_runs/` | Ephemeral per-run `McpScript` zero-dependency SDK helpers (auto-deleted when each script exits) |

---

## CLI Subcommands & Flags

Global flag (applies to every subcommand):
- `--data-dir <PATH>` (env: `LACA_DATA_DIR`) — override the default data directory.

### `laca setup`

Runs the interactive 5-step arrow-key (`↑`/`↓`, `Space`, `Enter`) setup wizard (tunnel provider, confirmation popups, minimal Node.js >= 20 & Python >= 3.10 runtime check/install, recommended MCP servers, start now).

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--non-interactive` | `false` | Skip interactive menus and apply CLI flags/defaults |
| `--tunnel <PROVIDER>` | `tailscale` | Tunnel provider (`tailscale`, `cloudflared`, `none`) used in non-interactive mode |
| `--trust-annotations` | `false` | Set `security.trust_annotations = true` in non-interactive mode |
| `--recommend <ID>` | *(none)* | Recommended MCP server ID(s) to install (repeatable or comma-separated; accepts `all`, e.g. `computer-use,chrome-devtools-mcp`) |
| `-y, --yes` | `false` | Auto-confirm missing dependency installation and npm package pre-caching |
| `--no-start` | `false` | Save `config.toml` and exit without starting the HTTP server or tunnel |

### `laca recommend`

Opens the interactive MultiSelect menu (`↑`/`↓` move, `Space` select, `Enter` submit) to add or remove curated downstream MCP servers, detect missing OS/session dependencies, run confirmed package-manager installs, and optionally pre-cache npm packages into the local `_npx` cache.

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--list` | `false` | List all registered recommended MCP servers and live prerequisite status without modifying `config.toml` |
| `--install <ID>` | *(none)* | Install specific recommended MCP ID(s) (alias `--recommend`; repeatable, comma-separated, or `all`) |
| `-y, --yes` | `false` | Auto-confirm dependency installation and npm pre-caching |
| `--non-interactive` | `false` | Skip interactive prompts (use with `--install` or `--list`) |

### `laca start` *(default subcommand when `laca` is invoked with no args)*

Starts the Streamable HTTP MCP server, built-in tunnel supervisor, and loopback dashboard.

| Flag | Default | Description |
| :--- | :--- | :--- |
| `-p, --port <PORT>` | `3789` | Localhost port to bind |
| `--tunnel <PROVIDER>` | *(from config)* | Override tunnel provider (`tailscale`, `cloudflared`, `none`) |
| `--no-tunnel` | `false` | Force `tunnel.provider = "none"` (local-only mode) |
| `--trust-annotations` | `false` | Override `security.trust_annotations = true` for this run |
| `--open-ui` | `false` | Automatically open `http://127.0.0.1:<port>/` in your browser |

### `laca stdio`

Runs the identical 15-tool MCP JSON-RPC dispatcher over newline-delimited stdin/stdout (logs sent to `stderr`).

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--cwd <PATH>` | Launch dir (or `$HOME`) | Initial starting directory for the stdio session (any directory on disk remains accessible) |

### `laca status`

Prints version, data/config paths, local and last public MCP URLs, tunnel provider, Gemini confirmation mode, filesystem access mode, default CWD, OAuth Approval PIN, static OAuth client credentials, discovered local skills count, and imported downstream MCP servers.

### `laca skills`

Lists or searches discovered local `SKILL.md` packages (global + active launch directory).

| Flag | Description |
| :--- | :--- |
| `-q, --query <TEXT>` | Hybrid BM25 + name-boost search query (returns top 50) |

### `laca tools`

Inspect LACA's own MCP metadata, all 16 top-level tools, the 5 deferred `builtin__*` utilities, and cached/live downstream MCP tool schemas. Reuses the same `ToolsCatalog` helper as `GET /api/local/tools` on the loopback dashboard.

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--server <NAME>` | *(all)* | Filter to `laca`, `builtin`, or a specific downstream MCP server name |
| `--json` | `false` | Emit full JSON catalog including `input_schema`, annotations, and server `instructions` |

### `laca agent <ACTION>`

Enable or disable the `Agent` tool (`action="run"`) and control whether local agent CLI binaries (`agy`, `openclaude`, `claude`, `codex`, `gemini`, plus `agent.blocked_cli_binaries`) are allowed in `Agent` fallback and shell commands (`Bash`, `Monitor`, `Edit.verify_command`). Changes persist immediately to `config.toml`.

| Action | Behavior |
| :--- | :--- |
| `status` | Prints current `agent.enabled`, `agent.allow_cli_backends`, and the full blocked CLI binary list |
| `enable` / `on` | Sets `agent.enabled = true` |
| `disable` / `off` | Sets `agent.enabled = false` (`status`/`stop`/`list` remain available for in-flight jobs) |
| `allow-cli` | Sets `agent.allow_cli_backends = true` |
| `block-cli` | Sets `agent.allow_cli_backends = false` (default) |

### `laca autostart <ACTION>`

Manages OS login autostart for `laca start`.

| Action | Behavior |
| :--- | :--- |
| `enable` / `on` | Installs autostart hook: Windows `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\laca-mcp.vbs`, macOS `~/Library/LaunchAgents/dev.laca.mcp.plist`, Linux `~/.config/autostart/laca-mcp.desktop` |
| `disable` / `off` | Removes the OS autostart file |
| `status` | Reports whether autostart is enabled and prints the file path |

### `laca update`

Checks for or installs the latest stable release of `laca`. Auto-detects standalone binaries (GitHub Releases with mandatory SHA-256 verification and pre-swap `--version` smoke check), `npm` cache launchers (`npm install -g laca-mcp@<version>` or `npx` hint), `.cargo/bin` installs (`cargo install --git ... --tag v<version> --force`), and local `target/` source builds.

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--check` | `false` | Check current vs latest stable version without modifying binaries |
| `--dismiss` | `false` | Dismiss CLI and dashboard update reminders for the cached latest (or `--version`) release |
| `--version <TAG>` | *(latest stable)* | Pin or downgrade to a specific release tag (e.g. `0.3.0` or `v0.3.0`) |
| `-y, --yes` | `false` | Skip interactive confirmation prompt |
| `--source <SRC>` | `auto` | Force update channel: `auto`, `github`, `npm`, or `cargo` |
| `--repo <OWNER/REPO>` | `RizkySugiharto/laca-mcp` | Override GitHub repository (env: `LACA_REPO`) |

### `laca uninstall`

Removes `laca` cleanly according to its detected install channel (standalone binary + Windows User `PATH` entry, global `npm uninstall -g laca-mcp`, `cargo uninstall local-agentic-coding-assistant-mcp`, or skips binary deletion for local `target/` builds) and disables OS login autostart. Preserves `<data_dir>` by default unless `--purge` is passed or confirmed interactively. Never uninstalls system Tailscale or wipes system Funnel routes.

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--dry-run` | `false` | Preview every file, PATH entry, and command without modifying disk |
| `-y, --yes` | `false` | Skip interactive confirmation prompts (preserves `<data_dir>` unless `--purge` is set) |
| `--purge` | `false` | Also delete `<data_dir>` (`config.toml`, OAuth tokens, spillovers, caches) and binary cache |

---

## Complete `config.toml` Reference

All sections and fields are optional; omitted keys fall back to the defaults below. Legacy `workspaces` keys from older configs are safely ignored.

```toml
[server]
host = "127.0.0.1"
port = 3789
# Automatically saved once Tailscale Funnel resolves your *.ts.net origin
# public_base_url = "https://your-node.tailnet.ts.net"
server_name = "laca-local-coding"
require_oauth = true
# Rolling web client call-budget telemetry (resets after 90s idle; disabled on local stdio or when 0)
estimated_web_call_limit = 10
budget_warn_at = 5
budget_handoff_at = 8
budget_idle_reset_secs = 90

[security]
# false = Gemini Web shows confirmation cards on mutating/shell tools (default)
# true  = relaxes destructiveHint/openWorldHint on personal machines
trust_annotations = false
# Blocks catastrophic shell patterns (e.g. rm -rf /, Format-Volume, diskpart)
block_destructive_shell = true
# Requires reading an existing file before Edit or Write overwrite (checks SHA-256)
require_read_before_edit = true
# Optional extra OAuth 2.1 redirect URIs (exact HTTPS URLs or HTTPS non-root prefixes ending in `/`)
# Rejects wildcards, bare origins, credentials, queries, fragments, and non-HTTPS non-loopback entries
extra_oauth_redirect_prefixes = []
# Optional granted directories/drives (empty = whole machine granted). Manage live from the dashboard Access Scopes tab.
allowed_paths = []

[tunnel]
# "tailscale" | "cloudflared" | "none"
provider = "tailscale"
tailscale_hostname = "laca-mcp"
reuse_system_tailscale = true
# "auto" (package-manager-first + userspace fallback) | "cli" (package-manager-only) | "userspace" (rootless download only)
tailscale_install_mode = "auto"
# Optional Cloudflare Named Tunnel token (omit for zero-account Quick Tunnel)
# cloudflared_token = "..."
watchdog_enabled = true

[skills]
auto_discover_global = true
# Also accepts legacy alias `auto_discover_workspace`
auto_discover_project = true
extra_dirs = []
instruction_char_budget = 3500

[agent]
# Enable Agent(action="run") across direct, Batch, McpBatch, and McpScript calls (default true)
# When false, status/stop/list remain available for in-flight jobs and tools/list keeps 16 tools
enabled = true
# Allow local agent CLIs (agy, openclaude, claude, codex, gemini) in Agent fallback & Bash (default false)
allow_cli_backends = false
# Optional extra CLI binary base names blocked when allow_cli_backends = false
blocked_cli_binaries = []
# "auto" | "http" | "9router" | "agy" | "openclaude" | "claude" | "codex" | "gemini"
default_backend = "auto"
# Optional explicit OpenAI-compatible base URL (auto-probes 9Router :20128 & Ollama :11434 when unset)
# api_base_url = "http://127.0.0.1:20128/v1"
# Literal key or "$ENV_VAR" indirection
# api_key = "$OPENAI_API_KEY"
default_model = "auto"
# Optional cheaper/faster model used for Explore / Plan / code-reviewer read-only subagents
# fast_model = "gemini-2.5-flash"
# Max tool-calling turns (default 40; set 0 for unlimited continuous autonomous execution)
max_turns = 40
# Foreground sync wait budget before auto-returning async agent_id (clamped 2000..45000 ms)
sync_wait_ms = 44000
# CLI subagent wall-clock timeout in seconds (0 = unlimited)
cli_timeout_secs = 0
# Allow headless general-purpose CLI subagents to bypass interactive permission prompts
# (also enabled when security.trust_annotations = true)
cli_bypass_permissions = false
# Forward downstream MCP screenshot images as vision blocks in HTTP Agent loops (auto text fallback)
vision_enabled = true
# Send a native OS desktop notification when a background-promoted Agent or McpScript job finishes
notify_on_complete = true

[rag]
# Optional OpenAI-compatible /v1/embeddings endpoint for dense RRF reranking in RepoMap
# embeddings_base_url = "http://127.0.0.1:11434/v1"
# embeddings_api_key = "$OPENAI_API_KEY"
# embeddings_model = "nomic-embed-text"
max_files = 4000

[shell]
# "auto" | "powershell" | "bash" | "cmd"
default_shell = "auto"
# Foreground command wait before auto-backgrounding (clamped 1000..45000 ms)
foreground_timeout_ms = 45000
# Inline character cap before RTK compaction + spillover to snip_id
max_inline_chars = 18000

[script]
# Default wall-clock ceiling for McpScript runs in seconds (1800 = 30m; 0 = unlimited)
default_timeout_secs = 1800
# Idle/no-activity watchdog in seconds (300 = 5m; 0 = disabled)
default_idle_timeout_secs = 300
# Foreground wait budget before auto-promoting to Monitor `script-<id>` (clamped 2000..48000 ms)
sync_wait_ms = 45000
# Bounded nesting depth shared across McpScript and Agent invocations
max_nesting_depth = 2

[downstream_mcp]
# Auto-imports mcpServers from ~/.gemini/config/mcp_config.json, ~/.claude.json, ~/.openclaude/settings.json
auto_import_local_configs = true

# Optional explicit downstream servers (or disable an imported server with `disabled = true`)
# [downstream_mcp.servers.my_server]
# command = "npx"
# args = ["-y", "some-mcp-server"]
# env = { API_KEY = "..." }
# disabled = false

[lsp]
# Enable the top-level LSP semantic code intelligence tool
enabled = true
# Auto-detect installed language servers on PATH (rust-analyzer, typescript-language-server/vtsls, basedpyright/pyright/pylsp, gopls, clangd, dart, lua-language-server, zls, jdtls)
auto_detect = true
# Load Claude-Code-compatible project `.lsp.json` overrides when present
load_project_lsp_json = true
# Initialize handshake timeout per language server in ms (default 30000)
startup_timeout_ms = 30000
# Per-operation request timeout in ms (default 30000, max 45000)
request_timeout_ms = 30000
# Shut down idle LSP servers after this many seconds (default 600 = 10m; 0 = never)
idle_timeout_secs = 600
# Maximum automatic crash-recovery restarts per (server, workspaceRoot)
max_restarts = 3

# Optional explicit/override LSP server entry:
# [lsp.servers.my-ts]
# command = "typescript-language-server"
# args = ["--stdio"]
# extension_to_language = { ".ts" = "typescript", ".tsx" = "typescriptreact" }

[web_search]
# Provider: "auto" (uses configured API/SearXNG if set, else keyless DuckDuckGo), "duckduckgo", "searxng", "brave", "tavily", or "serper"
provider = "auto"
# Optional API key or $ENV_VAR indirection for brave/tavily/serper
# api_key = "$BRAVE_API_KEY"
# Optional self-hosted SearXNG base URL
# searxng_url = "http://127.0.0.1:8080"
# Fall back to local headless Chrome when keyless HTTP search is rate-limited (stops cleanly on CAPTCHA)
chrome_fallback = true
timeout_secs = 20
max_results = 8

[update]
# Non-blocking periodic update check against GitHub Releases while `laca start` runs (uses If-None-Match ETag)
check_on_startup = true
# Polling interval in minutes (default 10, minimum clamped to 5)
check_interval_minutes = 10
```

---

## Environment Variables

| Variable | Effect |
| :--- | :--- |
| `LACA_DATA_DIR` | Overrides default `<data_dir>` |
| `LACA_ALLOW_LOOPBACK_NOAUTH` | Set to `1` to allow unauthenticated `/mcp` requests **strictly on local loopback** (never honored over tunnels) |
| `NINEROUTER_API_KEY` | Optional Bearer key when `Agent` auto-connects to local 9Router (`http://127.0.0.1:20128/v1`) |
| `GEMINI_API_KEY` | Auto-detected fallback for `Agent` (`https://generativelanguage.googleapis.com/v1beta/openai`, `gemini-2.5-flash`) |
| `OPENAI_API_KEY` | Auto-detected fallback for `Agent` (`https://api.openai.com/v1`, `gpt-4.1-mini`) |
| `RUST_LOG` | Configures `tracing` log level on `stderr` (default `info`, e.g. `RUST_LOG=debug`) |
| `LACA_REPO` / `LACA_VERSION` / `LACA_INSTALL_DIR` | Used by `laca update`, `install.ps1`, `install.sh`, and `npx laca-mcp` |
| `LACA_NO_UPDATE_CHECK` | Set to `1` to disable passive background update checks on `laca start` |

---

## Local Stdio Mode

To connect `laca` directly to Antigravity CLI (`~/.gemini/config/mcp_config.json`), Claude Code (`~/.claude.json`), or OpenClaude without running an HTTP server or tunnel:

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

Optionally pass `["stdio", "--cwd", "/path/to/default/project"]` to set the initial starting directory (all other directories remain accessible).
