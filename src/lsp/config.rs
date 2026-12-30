use crate::config::{LspConfig, LspServerConfig};
use crate::security::PathGuard;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Resolved configuration for a concrete language server capable of handling a file extension.
#[derive(Debug, Clone)]
pub struct ResolvedLspServer {
    pub name: String,
    pub source: String,
    pub command: String,
    pub resolved_executable: PathBuf,
    pub args: Vec<String>,
    pub extension_to_language: HashMap<String, String>,
    pub env: HashMap<String, String>,
    pub initialization_options: Option<serde_json::Value>,
    pub settings: Option<serde_json::Value>,
    pub workspace_folder_override: Option<String>,
    pub startup_timeout_ms: u64,
    pub max_restarts: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct AvailableLspServerInfo {
    pub name: String,
    pub source: String,
    pub command: String,
    pub extensions: Vec<String>,
}

struct BuiltinLspSpec {
    name: &'static str,
    commands: &'static [&'static str],
    args: &'static [&'static str],
    extensions: &'static [(&'static str, &'static str)],
    root_markers: &'static [&'static str],
}

const BUILTIN_LSP_SPECS: &[BuiltinLspSpec] = &[
    BuiltinLspSpec {
        name: "rust-analyzer",
        commands: &["rust-analyzer"],
        args: &[],
        extensions: &[(".rs", "rust")],
        root_markers: &["Cargo.toml", "rust-project.json"],
    },
    BuiltinLspSpec {
        name: "typescript-language-server",
        commands: &["typescript-language-server", "vtsls"],
        args: &["--stdio"],
        extensions: &[
            (".ts", "typescript"),
            (".tsx", "typescriptreact"),
            (".mts", "typescript"),
            (".cts", "typescript"),
            (".js", "javascript"),
            (".jsx", "javascriptreact"),
            (".mjs", "javascript"),
            (".cjs", "javascript"),
        ],
        root_markers: &["tsconfig.json", "jsconfig.json", "package.json"],
    },
    BuiltinLspSpec {
        name: "pyright",
        commands: &["basedpyright-langserver", "pyright-langserver", "pylsp"],
        args: &["--stdio"],
        extensions: &[(".py", "python"), (".pyi", "python")],
        root_markers: &[
            "pyrightconfig.json",
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
        ],
    },
    BuiltinLspSpec {
        name: "gopls",
        commands: &["gopls"],
        args: &[],
        extensions: &[(".go", "go"), (".gomod", "go.mod"), (".gowork", "go.work")],
        root_markers: &["go.work", "go.mod"],
    },
    BuiltinLspSpec {
        name: "clangd",
        commands: &["clangd"],
        args: &[],
        extensions: &[
            (".c", "c"),
            (".h", "c"),
            (".cpp", "cpp"),
            (".cc", "cpp"),
            (".cxx", "cpp"),
            (".hpp", "cpp"),
            (".hh", "cpp"),
            (".hxx", "cpp"),
            (".m", "objective-c"),
            (".mm", "objective-cpp"),
        ],
        root_markers: &["compile_commands.json", "CMakeLists.txt", "Makefile"],
    },
    BuiltinLspSpec {
        name: "dart",
        commands: &["dart"],
        args: &["language-server", "--protocol=lsp"],
        extensions: &[(".dart", "dart")],
        root_markers: &["pubspec.yaml"],
    },
    BuiltinLspSpec {
        name: "lua-language-server",
        commands: &["lua-language-server"],
        args: &[],
        extensions: &[(".lua", "lua")],
        root_markers: &[".luarc.json", ".luarc.jsonc", ".luacheckrc"],
    },
    BuiltinLspSpec {
        name: "zls",
        commands: &["zls"],
        args: &[],
        extensions: &[(".zig", "zig"), (".zon", "zig")],
        root_markers: &["build.zig", "build.zig.zon"],
    },
    BuiltinLspSpec {
        name: "jdtls",
        commands: &["jdtls"],
        args: &[],
        extensions: &[(".java", "java")],
        root_markers: &["pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle"],
    },
];

/// Normalize a file extension to lowercase with a leading dot (e.g. `".rs"`).
pub fn file_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    let trimmed = ext.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!(".{}", trimmed.to_ascii_lowercase()))
}

/// Find the best workspace root for `file_path` by walking up ancestors looking for
/// language-specific root markers, then `.git`, bounded by `PathGuard` and never escaping
/// above `$HOME` or a drive/filesystem root.
pub fn detect_workspace_root(file_path: &Path, fallback_cwd: &Path, guard: &PathGuard) -> PathBuf {
    let start_dir = if file_path.is_dir() {
        file_path.to_path_buf()
    } else {
        file_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| fallback_cwd.to_path_buf())
    };

    let ext = file_extension(file_path);
    let mut lang_markers: Vec<&str> = Vec::new();
    if let Some(ref e) = ext {
        for spec in BUILTIN_LSP_SPECS {
            if spec.extensions.iter().any(|(se, _)| se == e) {
                lang_markers.extend_from_slice(spec.root_markers);
            }
        }
    }

    let home_dir = dirs::home_dir().map(|h| dunce::canonicalize(&h).unwrap_or(h));
    let mut git_candidate: Option<PathBuf> = None;

    for ancestor in start_dir.ancestors() {
        // Never walk up to filesystem root `/` or `C:\`
        if ancestor.parent().is_none() {
            break;
        }
        let canon = dunce::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf());
        if guard.is_restricted() && !guard.is_path_allowed(&canon) {
            break;
        }
        if let Some(ref home) = home_dir
            && canon == *home
        {
            break;
        }
        // Check language-specific project markers first (nearest wins)
        for marker in &lang_markers {
            if canon.join(marker).exists() {
                return canon;
            }
        }
        // Track nearest `.lsp.json` or `.git` as fallback
        if canon.join(".lsp.json").is_file() {
            return canon;
        }
        if git_candidate.is_none() && canon.join(".git").exists() {
            git_candidate = Some(canon);
        }
    }

    if let Some(git_root) = git_candidate {
        return git_root;
    }

    let fallback = dunce::canonicalize(fallback_cwd).unwrap_or_else(|_| fallback_cwd.to_path_buf());
    if !guard.is_restricted() || guard.is_path_allowed(&fallback) {
        fallback
    } else {
        dunce::canonicalize(&start_dir).unwrap_or(start_dir)
    }
}

/// Load Claude-Code-compatible `.lsp.json` from `workspace_root` (if present and enabled).
pub fn load_project_lsp_json(workspace_root: &Path) -> HashMap<String, LspServerConfig> {
    let path = workspace_root.join(".lsp.json");
    if !path.is_file() {
        return HashMap::new();
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<HashMap<String, LspServerConfig>>(&raw) else {
        tracing::warn!("ignoring malformed .lsp.json at {}", path.display());
        return HashMap::new();
    };
    parsed
}

/// Resolve an executable command name or path across PATH (with Windows `.exe`/`.cmd`/`.bat` support).
/// Also verifies that a Windows `rustup` proxy stub for `rust-analyzer` actually has the toolchain
/// component installed rather than reporting a broken stub as available.
pub fn find_executable(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate_path = Path::new(trimmed);
    if candidate_path.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        if candidate_path.is_file() {
            return Some(candidate_path.to_path_buf());
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = candidate_path.with_extension(ext);
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
        return None;
    }

    let path_var = std::env::var_os("PATH")?;
    let mut exts: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        if candidate_path.extension().is_some() {
            exts.push(String::new());
        } else {
            exts.push(".exe".to_string());
            exts.push(".cmd".to_string());
            exts.push(".bat".to_string());
            exts.push(String::new());
        }
    }
    #[cfg(not(windows))]
    {
        exts.push(String::new());
    }

    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let full = if ext.is_empty() {
                dir.join(trimmed)
            } else {
                dir.join(format!("{trimmed}{ext}"))
            };
            if full.is_file() {
                if trimmed == "rust-analyzer" && is_uninstalled_rustup_stub(&full) {
                    continue;
                }
                return Some(full);
            }
        }
    }
    None
}

/// Detects when `~/.cargo/bin/rust-analyzer(.exe)` is a rustup proxy without the actual
/// `rust-analyzer` component installed in the active toolchain.
fn is_uninstalled_rustup_stub(exe: &Path) -> bool {
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    if !lower.contains(".cargo") {
        return false;
    }
    // Ask rustup quickly if the component is actually present; if rustup fails or says missing, skip stub.
    let mut cmd = std::process::Command::new("rustup");
    cmd.args(["which", "rust-analyzer"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.output() {
        Ok(out) => !out.status.success(),
        Err(_) => false,
    }
}

fn normalize_ext_map(raw: &HashMap<String, String>) -> HashMap<String, String> {
    raw.iter()
        .map(|(k, v)| {
            let k_clean = k.trim().to_ascii_lowercase();
            let k_norm = if k_clean.starts_with('.') {
                k_clean
            } else {
                format!(".{k_clean}")
            };
            (k_norm, v.trim().to_string())
        })
        .collect()
}

/// Resolve the matching LSP server for `file_path` (priority: project `.lsp.json` ->
/// `config.toml` `[lsp.servers]` -> built-in PATH auto-detection).
pub fn resolve_server_for_file(
    cfg: &LspConfig,
    file_path: &Path,
    workspace_root: &Path,
) -> Option<ResolvedLspServer> {
    if !cfg.enabled {
        return None;
    }
    let ext = file_extension(file_path)?;

    // 1. Project `.lsp.json` (Claude Code compatible)
    if cfg.load_project_lsp_json {
        let project_servers = load_project_lsp_json(workspace_root);
        let mut names: Vec<_> = project_servers.keys().cloned().collect();
        names.sort();
        for name in names {
            let spec = &project_servers[&name];
            if spec.disabled {
                continue;
            }
            let ext_map = normalize_ext_map(&spec.extension_to_language);
            if ext_map.contains_key(&ext)
                && let Some(exe) = find_executable(&spec.command)
            {
                return Some(ResolvedLspServer {
                    name,
                    source: "project:.lsp.json".to_string(),
                    command: spec.command.clone(),
                    resolved_executable: exe,
                    args: spec.args.clone(),
                    extension_to_language: ext_map,
                    env: spec.env.clone(),
                    initialization_options: spec.initialization_options.clone(),
                    settings: spec.settings.clone(),
                    workspace_folder_override: spec.workspace_folder.clone(),
                    startup_timeout_ms: spec.startup_timeout.unwrap_or(cfg.startup_timeout_ms),
                    max_restarts: spec.max_restarts.unwrap_or(cfg.max_restarts),
                });
            }
        }
    }

    // 2. Explicit `config.toml` `[lsp.servers]`
    let mut cfg_names: Vec<_> = cfg.servers.keys().cloned().collect();
    cfg_names.sort();
    for name in cfg_names {
        let spec = &cfg.servers[&name];
        if spec.disabled {
            continue;
        }
        let ext_map = normalize_ext_map(&spec.extension_to_language);
        if ext_map.contains_key(&ext)
            && let Some(exe) = find_executable(&spec.command)
        {
            return Some(ResolvedLspServer {
                name,
                source: "config.toml".to_string(),
                command: spec.command.clone(),
                resolved_executable: exe,
                args: spec.args.clone(),
                extension_to_language: ext_map,
                env: spec.env.clone(),
                initialization_options: spec.initialization_options.clone(),
                settings: spec.settings.clone(),
                workspace_folder_override: spec.workspace_folder.clone(),
                startup_timeout_ms: spec.startup_timeout.unwrap_or(cfg.startup_timeout_ms),
                max_restarts: spec.max_restarts.unwrap_or(cfg.max_restarts),
            });
        }
    }

    // 3. Zero-config PATH auto-detection
    if cfg.auto_detect {
        for spec in BUILTIN_LSP_SPECS {
            // Respect explicit disable in config.toml `[lsp.servers.<name>] disabled = true`
            if let Some(override_spec) = cfg.servers.get(spec.name)
                && override_spec.disabled
            {
                continue;
            }
            if !spec.extensions.iter().any(|(se, _)| *se == ext) {
                continue;
            }
            for cmd in spec.commands {
                if let Some(exe) = find_executable(cmd) {
                    // pylsp doesn't take `--stdio` flag; pyright/basedpyright do.
                    let args: Vec<String> = if *cmd == "pylsp" {
                        Vec::new()
                    } else {
                        spec.args.iter().map(|s| (*s).to_string()).collect()
                    };
                    let ext_map: HashMap<String, String> = spec
                        .extensions
                        .iter()
                        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                        .collect();
                    return Some(ResolvedLspServer {
                        name: (*cmd).to_string(),
                        source: "auto-detect".to_string(),
                        command: (*cmd).to_string(),
                        resolved_executable: exe,
                        args,
                        extension_to_language: ext_map,
                        env: HashMap::new(),
                        initialization_options: None,
                        settings: None,
                        workspace_folder_override: None,
                        startup_timeout_ms: cfg.startup_timeout_ms,
                        max_restarts: cfg.max_restarts,
                    });
                }
            }
        }
    }

    None
}

/// Enumerate all configured + auto-detected available LSP servers on this machine for diagnostics/UI.
pub fn list_available_servers(cfg: &LspConfig) -> Vec<AvailableLspServerInfo> {
    if !cfg.enabled {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut cfg_names: Vec<_> = cfg.servers.keys().cloned().collect();
    cfg_names.sort();
    for name in cfg_names {
        let spec = &cfg.servers[&name];
        if spec.disabled {
            continue;
        }
        if find_executable(&spec.command).is_some() {
            let mut exts: Vec<String> = normalize_ext_map(&spec.extension_to_language)
                .into_keys()
                .collect();
            exts.sort();
            seen.insert(name.clone());
            out.push(AvailableLspServerInfo {
                name,
                source: "config.toml".to_string(),
                command: spec.command.clone(),
                extensions: exts,
            });
        }
    }

    if cfg.auto_detect {
        for spec in BUILTIN_LSP_SPECS {
            if let Some(override_spec) = cfg.servers.get(spec.name)
                && override_spec.disabled
            {
                continue;
            }
            for cmd in spec.commands {
                if seen.contains(*cmd) {
                    continue;
                }
                if find_executable(cmd).is_some() {
                    let exts: Vec<String> = spec
                        .extensions
                        .iter()
                        .map(|(k, _)| (*k).to_string())
                        .collect();
                    seen.insert((*cmd).to_string());
                    out.push(AvailableLspServerInfo {
                        name: (*cmd).to_string(),
                        source: "auto-detect".to_string(),
                        command: (*cmd).to_string(),
                        extensions: exts,
                    });
                    break;
                }
            }
        }
    }

    out
}

/// Recommend install hint for an unsupported file extension.
pub fn install_hint_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        ".rs" => Some("Install with: `rustup component add rust-analyzer`"),
        ".ts" | ".tsx" | ".mts" | ".cts" | ".js" | ".jsx" | ".mjs" | ".cjs" => Some(
            "Install with: `npm install -g typescript-language-server typescript` (or `@vtsls/language-server`)",
        ),
        ".py" | ".pyi" => Some("Install with: `uv tool install basedpyright` or `npm install -g pyright`"),
        ".go" => Some("Install with: `go install golang.org/x/tools/gopls@latest`"),
        ".c" | ".h" | ".cpp" | ".cc" | ".cxx" | ".hpp" => {
            Some("Install `clangd` via LLVM / winget / brew / apt")
        }
        ".dart" => Some("Install the Dart or Flutter SDK (includes `dart language-server`)"),
        ".lua" => Some("Install `lua-language-server` via winget / brew / package manager"),
        ".zig" => Some("Install `zls` matching your Zig version"),
        ".java" => Some("Install Eclipse `jdtls` via brew / package manager"),
        _ => None,
    }
}
