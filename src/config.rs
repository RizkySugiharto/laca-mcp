use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub security: SecurityConfig,
    pub tunnel: TunnelConfig,
    pub skills: SkillsConfig,
    pub agent: AgentConfig,
    pub rag: RagConfig,
    pub shell: ShellConfig,
    pub script: ScriptConfig,
    pub downstream_mcp: DownstreamMcpConfig,
    pub lsp: LspConfig,
    pub web_search: WebSearchConfig,
    pub update: UpdateConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Non-blocking passive update check against GitHub Releases on `laca start` and periodically while running
    pub check_on_startup: bool,
    /// Periodic update check interval in minutes (default 10, minimum clamped to 5)
    pub check_interval_minutes: u64,
}

impl UpdateConfig {
    /// Minimum safe polling interval (5 minutes) to stay well inside GitHub API limits.
    pub fn effective_check_interval_minutes(&self) -> u64 {
        self.check_interval_minutes.max(5)
    }
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            check_interval_minutes: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// Public HTTPS origin when tunneled (e.g. "https://my-pc.tailnet.ts.net")
    pub public_base_url: Option<String>,
    /// Display name reported in MCP ServerInfo
    pub server_name: String,
    /// Require OAuth 2.1 Bearer token on /mcp (strongly recommended when tunneled)
    pub require_oauth: bool,
    /// Estimated remote web client tool-call ceiling per prompt (default 10; 0 disables budget telemetry)
    pub estimated_web_call_limit: usize,
    /// Rolling HTTP call count at which laca appends a soft consolidation nudge (default 5)
    pub budget_warn_at: usize,
    /// Rolling HTTP call count at which Monitor tells web clients to stop polling and hand off task_id (default 8)
    pub budget_handoff_at: usize,
    /// Idle gap in seconds between web tool calls after which the rolling prompt counter resets (default 90)
    pub budget_idle_reset_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    /// When false (default), mutating tools advertise destructiveHint=true / openWorldHint=true
    /// so Gemini Web displays confirmation cards. Set true only on trusted personal machines.
    pub trust_annotations: bool,
    /// Block dangerous shell patterns (e.g. rm -rf /, Format-Volume) even when confirmed
    pub block_destructive_shell: bool,
    /// Require prior Read before Edit or overwriting an existing file with Write
    pub require_read_before_edit: bool,
    /// Optional extra OAuth 2.1 redirect URIs or prefixes (exact HTTPS URLs, HTTPS path prefixes ending with `/`, or loopback port prefixes).
    pub extra_oauth_redirect_prefixes: Vec<String>,
    /// Optional granted directories/drives. Empty list means whole machine is granted (except internal OAuth secrets & raw devices).
    pub allowed_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TunnelConfig {
    /// Primary provider: "tailscale", "cloudflared", or "none"
    pub provider: String,
    /// Tailscale machine hostname suffix when using userspace tailscaled
    pub tailscale_hostname: String,
    /// Prefer existing system Tailscale daemon if running & online
    pub reuse_system_tailscale: bool,
    /// Tailscale installation mode: "auto" (package-manager-first + userspace fallback),
    /// "cli" (package-manager-only), or "userspace" (app-scoped rootless download only)
    pub tailscale_install_mode: String,
    /// Optional Cloudflare named tunnel token (if omitted, uses Quick Tunnel)
    pub cloudflared_token: Option<String>,
    /// Enable background watchdog to re-establish tunnel after sleep/network changes
    pub watchdog_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsConfig {
    /// Auto-discover local skills across ~/.agents/skills, ~/.gemini/config/skills, ~/.claude/skills, ~/.openclaude/skills
    pub auto_discover_global: bool,
    /// Dynamically auto-discover project-local skills (.agents/skills, .agent/skills, .claude/skills, .openclaude/skills) from the active session CWD
    #[serde(alias = "auto_discover_workspace")]
    pub auto_discover_project: bool,
    /// Additional user-configured skill directories
    pub extra_dirs: Vec<PathBuf>,
    /// Character budget for skill listing summary inside MCP instructions
    pub instruction_char_budget: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// Enable the top-level `Agent` tool for `action="run"` across direct, Batch, McpBatch, and McpScript calls.
    /// When false, `status`, `stop`, and `list` remain usable for in-flight background jobs.
    pub enabled: bool,
    /// Allow invoking local agent CLI binaries (`agy`, `openclaude`, `claude`, `codex`, `gemini`,
    /// plus `blocked_cli_binaries`) in `Agent` backend resolution/fallback and shell commands
    /// (`Bash`, `Monitor`, `Edit.verify_command`). Default false so remote web agents cannot bypass
    /// LACA by shelling out to a local agent CLI.
    pub allow_cli_backends: bool,
    /// Extra CLI binary base names blocked when `allow_cli_backends = false` (in addition to the
    /// built-in list: `agy`, `openclaude`, `claude`, `codex`, `gemini`).
    pub blocked_cli_binaries: Vec<String>,
    /// "auto" (prefers 9router -> api_base_url -> ollama -> agy/openclaude CLI when allowed), "http", "9router", "agy", "openclaude"
    pub default_backend: String,
    /// Base URL for OpenAI-compatible HTTP API (auto-probes http://127.0.0.1:20128/v1 for 9Router when unset)
    pub api_base_url: Option<String>,
    /// API key or env var name (e.g. "$OPENAI_API_KEY" or literal key)
    pub api_key: Option<String>,
    /// Default model ID for general subagents
    pub default_model: String,
    /// Fast/cheap model ID for read-only Explore subagents (optional)
    pub fast_model: Option<String>,
    /// Default max turns per subagent loop (default 40; 0 = unlimited continuous loop)
    pub max_turns: usize,
    /// Foreground sync budget before returning async agent_id handle (beats Gemini Web 60s timeout)
    pub sync_wait_ms: u64,
    /// CLI subagent timeout in seconds (default 0 = unlimited; passed to agy `--print-timeout`)
    pub cli_timeout_secs: u64,
    /// Allow headless general-purpose CLI subagents to bypass interactive permission prompts
    /// (also enabled automatically when `security.trust_annotations = true`)
    pub cli_bypass_permissions: bool,
    /// Forward downstream MCP screenshot images as multimodal vision blocks in HTTP Agent loops
    /// (with automatic text-only fallback if the model rejects images)
    pub vision_enabled: bool,
    /// Send a native OS desktop notification when a background-promoted Agent or McpScript job finishes
    pub notify_on_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RagConfig {
    /// Optional OpenAI-compatible embeddings base URL (e.g. 9Router http://127.0.0.1:20128/v1 or Ollama http://127.0.0.1:11434/v1)
    pub embeddings_base_url: Option<String>,
    pub embeddings_api_key: Option<String>,
    pub embeddings_model: Option<String>,
    /// Max files indexed for RepoMap & BM25
    pub max_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// "auto", "powershell", "bash", "cmd"
    pub default_shell: String,
    /// Foreground command wait before auto-backgrounding (must stay below Gemini Web's 60s limit)
    pub foreground_timeout_ms: u64,
    /// Max inline characters returned before RTK compaction & spillover
    pub max_inline_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptConfig {
    /// Default wall-clock budget for McpScript runs in seconds (default 1800 = 30m; 0 = unlimited).
    pub default_timeout_secs: u64,
    /// Default idle/no-activity watchdog timeout in seconds (default 300 = 5m; 0 = disabled).
    pub default_idle_timeout_secs: u64,
    /// Foreground wait budget before auto-promoting to Monitor `script-<id>` (default 45000, max 48000).
    pub sync_wait_ms: u64,
    /// Maximum bounded nesting depth across McpScript and Agent invocations (default 2).
    pub max_nesting_depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownstreamMcpConfig {
    /// Auto-import MCP servers from ~/.gemini/config/mcp_config.json and ~/.claude.json
    pub auto_import_local_configs: bool,
    /// Timeout for process spawn + MCP initialize handshake (default 60s)
    pub init_timeout_ms: u64,
    /// Timeout for downstream tools/list metadata discovery (default 30s)
    pub list_timeout_ms: u64,
    /// Inactivity/call deadline for downstream tools/call (default 180s; resets on notifications/progress)
    pub call_timeout_ms: u64,
    /// Hard upper bound for a single downstream tools/call even with progress notifications (default 300s)
    pub max_total_timeout_ms: u64,
    /// Foreground wait budget for HTTP/Gemini Web before auto-promoting slow calls to Monitor (default 45s)
    pub sync_wait_ms: u64,
    /// Non-blocking parallel background pre-warm of configured downstream MCP servers at `laca start`
    pub prewarm_on_startup: bool,
    /// Resolve `npx [-y] <pkg>[@latest]` to the newest cached local node binary when present (~10-44x faster)
    pub resolve_npx_cache: bool,
    /// Explicitly configured downstream MCP servers
    pub servers: HashMap<String, DownstreamServerSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownstreamServerSpec {
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub init_timeout_ms: Option<u64>,
    #[serde(default)]
    pub call_timeout_ms: Option<u64>,
    #[serde(default)]
    pub prewarm: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    /// Enable the top-level LSP code intelligence tool (default true)
    pub enabled: bool,
    /// Auto-detect installed language servers on PATH (rust-analyzer, typescript-language-server, vtsls, pyright, gopls, clangd, dart, lua-language-server, zls)
    pub auto_detect: bool,
    /// Also read Claude-Code-compatible project `.lsp.json` overrides when present in workspace root
    pub load_project_lsp_json: bool,
    /// Startup / initialize handshake timeout per server in ms (default 30000)
    pub startup_timeout_ms: u64,
    /// Per-operation LSP request timeout in ms (default 30000, clamped <= 45000 to stay under 60s web limits)
    pub request_timeout_ms: u64,
    /// Automatically shut down idle LSP servers after this many seconds (default 600 = 10m; 0 = never)
    pub idle_timeout_secs: u64,
    /// Maximum automatic crash-recovery restarts per (server, workspaceRoot) instance (default 3)
    pub max_restarts: u32,
    /// Explicit or override language server configurations keyed by logical server name
    pub servers: HashMap<String, LspServerConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LspServerConfig {
    /// Executable name or path (e.g. "rust-analyzer", "gopls", "typescript-language-server")
    pub command: String,
    /// CLI arguments passed to the language server (e.g. ["--stdio"])
    #[serde(default)]
    pub args: Vec<String>,
    /// File extension -> LSP languageId map (e.g. { ".rs": "rust", ".ts": "typescript" })
    #[serde(default, alias = "extensionToLanguage")]
    pub extension_to_language: HashMap<String, String>,
    /// Optional environment variables merged over the inherited process env
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional LSP `initialize.initializationOptions` JSON payload
    #[serde(default, alias = "initializationOptions")]
    pub initialization_options: Option<serde_json::Value>,
    /// Optional LSP `workspace/didChangeConfiguration` settings JSON payload
    #[serde(default)]
    pub settings: Option<serde_json::Value>,
    /// Optional fixed workspace folder override
    #[serde(default, alias = "workspaceFolder")]
    pub workspace_folder: Option<String>,
    /// Optional per-server startup timeout override in ms
    #[serde(default, alias = "startupTimeout")]
    pub startup_timeout: Option<u64>,
    /// Optional per-server crash recovery restart cap
    #[serde(default, alias = "maxRestarts")]
    pub max_restarts: Option<u32>,
    /// Disable a built-in or configured server by name
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchConfig {
    /// Search provider: "auto" (uses configured API provider if set, else keyless DuckDuckGo),
    /// "duckduckgo", "searxng", "brave", "tavily", or "serper"
    pub provider: String,
    /// Optional API key or `$ENV_VAR` indirection for Brave / Tavily / Serper
    pub api_key: Option<String>,
    /// Optional self-hosted SearXNG base URL (e.g. "http://127.0.0.1:8080")
    pub searxng_url: Option<String>,
    /// Fall back to local Chrome / CDP when keyless HTTP search is rate-limited/blocked (stops cleanly on CAPTCHA)
    pub chrome_fallback: bool,
    /// Optional explicit Chrome DevTools Protocol HTTP endpoint (e.g. "http://127.0.0.1:9222")
    pub cdp_url: Option<String>,
    /// Request timeout in seconds (default 20, clamped <= 30)
    pub timeout_secs: u64,
    /// Default max results returned per search (default 8, max 20)
    pub max_results: usize,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_detect: true,
            load_project_lsp_json: true,
            startup_timeout_ms: 30_000,
            request_timeout_ms: 30_000,
            idle_timeout_secs: 600,
            max_restarts: 3,
            servers: HashMap::new(),
        }
    }
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            api_key: None,
            searxng_url: None,
            chrome_fallback: true,
            cdp_url: None,
            timeout_secs: 20,
            max_results: 8,
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            security: SecurityConfig::default(),
            tunnel: TunnelConfig::default(),
            skills: SkillsConfig::default(),
            agent: AgentConfig::default(),
            rag: RagConfig::default(),
            shell: ShellConfig::default(),
            script: ScriptConfig::default(),
            downstream_mcp: DownstreamMcpConfig::default(),
            lsp: LspConfig::default(),
            web_search: WebSearchConfig::default(),
            update: UpdateConfig::default(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3789,
            public_base_url: None,
            server_name: "laca-local-coding".to_string(),
            require_oauth: true,
            estimated_web_call_limit: 10,
            budget_warn_at: 5,
            budget_handoff_at: 8,
            budget_idle_reset_secs: 90,
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            trust_annotations: false,
            block_destructive_shell: true,
            require_read_before_edit: true,
            extra_oauth_redirect_prefixes: Vec::new(),
            allowed_paths: Vec::new(),
        }
    }
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            provider: "tailscale".to_string(),
            tailscale_hostname: "laca-mcp".to_string(),
            reuse_system_tailscale: true,
            tailscale_install_mode: "auto".to_string(),
            cloudflared_token: None,
            watchdog_enabled: true,
        }
    }
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            auto_discover_global: true,
            auto_discover_project: true,
            extra_dirs: Vec::new(),
            instruction_char_budget: 3500,
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_cli_backends: false,
            blocked_cli_binaries: Vec::new(),
            default_backend: "auto".to_string(),
            api_base_url: None,
            api_key: None,
            default_model: "auto".to_string(),
            fast_model: None,
            max_turns: 40,
            sync_wait_ms: 44_000,
            cli_timeout_secs: 0,
            cli_bypass_permissions: false,
            vision_enabled: true,
            notify_on_complete: true,
        }
    }
}

impl Default for RagConfig {
    fn default() -> Self {
        Self {
            embeddings_base_url: None,
            embeddings_api_key: None,
            embeddings_model: None,
            max_files: 4000,
        }
    }
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            default_shell: "auto".to_string(),
            foreground_timeout_ms: 45_000,
            max_inline_chars: 18_000,
        }
    }
}

impl Default for ScriptConfig {
    fn default() -> Self {
        Self {
            default_timeout_secs: 1800,
            default_idle_timeout_secs: 300,
            sync_wait_ms: 45_000,
            max_nesting_depth: 2,
        }
    }
}

impl Default for DownstreamMcpConfig {
    fn default() -> Self {
        Self {
            auto_import_local_configs: true,
            init_timeout_ms: 60_000,
            list_timeout_ms: 30_000,
            call_timeout_ms: 180_000,
            max_total_timeout_ms: 300_000,
            sync_wait_ms: 45_000,
            prewarm_on_startup: true,
            resolve_npx_cache: true,
            servers: HashMap::new(),
        }
    }
}

/// Platform-appropriate data directory for laca state, OAuth keys, caches, and downloaded tunnel binaries.
pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("LACA_DATA_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    if cfg!(windows) {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("laca")
    } else {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".laca")
    }
}

pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.toml")
}

impl AppConfig {
    pub fn load_or_default(data_dir: &Path) -> Result<Self> {
        let path = config_path(data_dir);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed reading config at {}", path.display()))?;
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("failed parsing TOML config at {}", path.display()))?;
        Ok(cfg)
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let path = config_path(data_dir);
        let serialized = toml::to_string_pretty(self)?;
        let tmp = data_dir.join(format!("config.toml.tmp.{}", std::process::id()));
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Default starting directory for new MCP sessions when no explicit directory is provided.
    /// Uses the current launch directory unless it sits inside an OS system directory, in which
    /// case it falls back to the user's home directory.
    pub fn default_session_cwd() -> PathBuf {
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| dunce::canonicalize(&p).unwrap_or(p));
        if let Some(ref p) = cwd {
            let low = p.to_string_lossy().to_lowercase();
            let is_system_dir = low.starts_with(r"c:\windows\system32")
                || low.starts_with(r"c:\windows\syswow64")
                || low == "/";
            if !is_system_dir {
                return p.clone();
            }
        }
        dirs::home_dir()
            .map(|h| dunce::canonicalize(&h).unwrap_or(h))
            .or(cwd)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Resolve `$ENV_VAR` indirection or literal secret value.
    pub fn resolve_secret(value: Option<&str>) -> Option<String> {
        let raw = value?.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some(var) = raw.strip_prefix('$') {
            std::env::var(var).ok().filter(|v| !v.is_empty())
        } else {
            Some(raw.to_string())
        }
    }
}

impl TunnelConfig {
    /// Normalized Tailscale install mode: `"auto"`, `"cli"`, or `"userspace"`.
    pub fn normalized_tailscale_install_mode(&self) -> &'static str {
        normalize_tailscale_install_mode(&self.tailscale_install_mode)
    }
}

pub fn normalize_tailscale_install_mode(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "cli" | "package" | "pkg" | "system" => "cli",
        "userspace" | "rootless" | "portable" => "userspace",
        _ => "auto",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_config_defaults_to_auto_tailscale_install_mode() {
        let cfg = TunnelConfig::default();
        assert_eq!(cfg.tailscale_install_mode, "auto");
        assert_eq!(cfg.normalized_tailscale_install_mode(), "auto");
    }

    #[test]
    fn normalize_tailscale_install_mode_handles_aliases_and_unknowns() {
        assert_eq!(normalize_tailscale_install_mode("CLI"), "cli");
        assert_eq!(normalize_tailscale_install_mode(" package "), "cli");
        assert_eq!(normalize_tailscale_install_mode("userspace"), "userspace");
        assert_eq!(normalize_tailscale_install_mode("rootless"), "userspace");
        assert_eq!(normalize_tailscale_install_mode("auto"), "auto");
        assert_eq!(normalize_tailscale_install_mode("unexpected"), "auto");
    }
}
