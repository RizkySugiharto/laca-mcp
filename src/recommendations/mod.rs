pub mod computer_use;
pub mod deps;

use crate::config::{AppConfig, DownstreamServerSpec};
use anyhow::{Result, bail};
use console::style;
use deps::{
    DependencyCheckResult, DependencySpec, PlatformEnv, check_dependency,
    plan_install_command_for_host, prewarm_npm_package, run_install_command,
};
use dialoguer::{Confirm, MultiSelect};
use std::collections::{HashMap, HashSet};

/// Plug-and-play extension trait for recommended downstream MCP servers.
///
/// To add a new recommended MCP server:
/// 1. Create a module under `src/recommendations/<slug>.rs` implementing `RecommendedMcp`.
/// 2. Register `Box::new(<slug>::<PluginType>)` in `builtin_recommendations()`.
pub trait RecommendedMcp: Send + Sync {
    /// Stable slug used as the `[downstream_mcp.servers.<id>]` key in `config.toml` and CLI `--recommend` ID.
    fn id(&self) -> &'static str;

    /// Human-readable display title shown in the interactive menu and CLI list.
    fn display_name(&self) -> &'static str;

    /// Concise 1-line description of what this MCP server provides.
    fn summary(&self) -> &'static str;

    /// Upstream repository or documentation URL.
    fn repo_url(&self) -> &'static str;

    /// OS/session-aware prerequisites checked and optionally auto-installed before enabling.
    fn dependencies(&self, env: &PlatformEnv) -> Vec<DependencySpec>;

    /// Optional npm package to pre-cache into the local `_npx` cache for instant startup.
    fn npm_warmup_package(&self) -> Option<&'static str> {
        None
    }

    /// Downstream MCP server configuration written to `[downstream_mcp.servers.<id>]`.
    fn server_spec(&self) -> DownstreamServerSpec;

    /// Optional OS-specific post-install tips (e.g. macOS Accessibility / Screen Recording permissions).
    fn post_install_notes(&self, _env: &PlatformEnv) -> Vec<String> {
        Vec::new()
    }
}

/// Central plug-and-play registry of built-in recommended MCP servers.
pub fn builtin_recommendations() -> Vec<Box<dyn RecommendedMcp>> {
    vec![Box::new(computer_use::ComputerUseMcp)]
}

pub fn find_recommendation(id: &str) -> Option<Box<dyn RecommendedMcp>> {
    let target = id.trim().to_ascii_lowercase();
    builtin_recommendations()
        .into_iter()
        .find(|r| r.id().eq_ignore_ascii_case(&target))
}

#[derive(Debug, Clone, Default)]
pub struct RecommendOptions {
    /// True when running in an interactive TTY (enables MultiSelect + Confirm prompts).
    pub interactive: bool,
    /// Auto-confirm dependency installations and npm package pre-caching without prompting.
    pub auto_yes: bool,
    /// Explicit recommendation IDs requested via CLI (`--recommend` / `--install`); `"all"` selects all.
    pub selected_ids: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RecommendOutcome {
    pub added_or_updated: Vec<String>,
    pub removed: Vec<String>,
    pub skipped: Vec<String>,
    pub changed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ScriptRuntimesOutcome {
    pub node_ok: bool,
    pub python_ok: bool,
    pub installed: Vec<String>,
}

/// Check minimal supported script runtimes (`Node.js >= 20` and `Python >= 3.10`) for `McpScript`
/// and Node-based downstream MCPs during `laca setup`. Prompts with exact package-manager install
/// commands when interactive (auto-approved when `auto_yes = true`).
pub async fn ensure_script_runtimes_for_setup(
    interactive: bool,
    auto_yes: bool,
) -> Result<ScriptRuntimesOutcome> {
    let env = PlatformEnv::detect();
    let specs = [
        DependencySpec::NodeRuntime { min_major: 20 },
        DependencySpec::PythonRuntime {
            min_major: 3,
            min_minor: 10,
        },
    ];
    let theme = crate::cli_prompt_theme();
    let mut outcome = ScriptRuntimesOutcome::default();

    println!(
        "  {} Checking script runtimes for `McpScript` (Node.js >= 20, Python >= 3.10)...",
        style("-").cyan().bold()
    );

    for spec in &specs {
        let label = spec.display_label();
        let satisfied = match check_dependency(spec) {
            DependencyCheckResult::Satisfied { detail } => {
                println!(
                    "  {} Runtime OK: {} ({})",
                    style("[OK]").green().bold(),
                    label,
                    style(detail).dim()
                );
                true
            }
            DependencyCheckResult::Missing { reason } => {
                println!(
                    "  {} Missing runtime: {} - {}",
                    style("!").yellow().bold(),
                    style(&label).bold(),
                    reason
                );
                if let Some(cmd) = plan_install_command_for_host(spec, env.os) {
                    println!(
                        "    Auto-install command ({}): {}",
                        cmd.package_manager,
                        style(cmd.display()).cyan()
                    );
                    let should_install = if auto_yes {
                        true
                    } else if interactive {
                        Confirm::with_theme(&theme)
                            .with_prompt(format!(
                                "Install {label} now via `{}`?",
                                cmd.display()
                            ))
                            .default(true)
                            .interact()?
                    } else {
                        false
                    };
                    if should_install {
                        println!("  {} Installing {label}...", style("-").cyan().bold());
                        match run_install_command(&cmd).await {
                            Ok(()) => {
                                outcome.installed.push(label.clone());
                                if check_dependency(spec).is_satisfied() {
                                    println!(
                                        "  {} Installed and verified {label}.",
                                        style("[OK]").green().bold()
                                    );
                                    true
                                } else {
                                    println!(
                                        "  {} Installed {label}, but restart your terminal for PATH updates.",
                                        style("!").yellow().bold()
                                    );
                                    false
                                }
                            }
                            Err(err) => {
                                println!(
                                    "  {} Auto-install failed: {err:#}",
                                    style("[ERR]").red().bold()
                                );
                                println!("    Manual install: {}", style(spec.manual_hint()).dim());
                                false
                            }
                        }
                    } else {
                        println!("    Manual install: {}", style(spec.manual_hint()).dim());
                        false
                    }
                } else {
                    println!("    No supported package manager detected for auto-install.");
                    println!("    Manual install: {}", style(spec.manual_hint()).dim());
                    false
                }
            }
        };

        match spec {
            DependencySpec::NodeRuntime { .. } => outcome.node_ok = satisfied,
            DependencySpec::PythonRuntime { .. } => outcome.python_ok = satisfied,
            DependencySpec::SystemBinary { .. } => {}
        }
    }

    Ok(outcome)
}

/// Print all registered built-in MCP recommendations and their current status against `cfg`.
pub fn print_recommendations_list(cfg: &AppConfig) {
    let catalog = builtin_recommendations();
    let env = PlatformEnv::detect();
    println!("Available recommended MCP servers ({}):", catalog.len());
    for rec in &catalog {
        let configured = is_configured_active(cfg, rec.id());
        let badge = if configured {
            style("[configured]").green().bold().to_string()
        } else {
            style("[available]").dim().to_string()
        };
        println!(
            "  - {:<16} {}  {}",
            style(rec.id()).cyan().bold(),
            badge,
            rec.display_name()
        );
        println!("    {}", style(rec.summary()).dim());
        println!("    Repo: {}", style(rec.repo_url()).dim());
        let deps = rec.dependencies(&env);
        if !deps.is_empty() {
            let dep_labels: Vec<String> = deps
                .iter()
                .map(|d| {
                    let st = check_dependency(d);
                    let mark = if st.is_satisfied() { "ok" } else { "missing" };
                    format!("{} [{}]", d.display_label(), mark)
                })
                .collect();
            println!("    Deps: {}", dep_labels.join(", "));
        }
    }
}

pub fn is_configured_active(cfg: &AppConfig, id: &str) -> bool {
    cfg.downstream_mcp
        .servers
        .get(id)
        .is_some_and(|s| !s.disabled)
}

/// Resolve CLI `--recommend` / `--install` tokens (supports repeated args, comma-separated lists, and `"all"`).
pub fn resolve_requested_ids(
    requested: &[String],
    catalog: &[Box<dyn RecommendedMcp>],
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in requested {
        for part in raw.split(',') {
            let token = part.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            if token == "all" {
                for rec in catalog {
                    if seen.insert(rec.id().to_string()) {
                        out.push(rec.id().to_string());
                    }
                }
                continue;
            }
            let Some(found) = catalog.iter().find(|r| r.id().eq_ignore_ascii_case(&token)) else {
                let valid: Vec<&str> = catalog.iter().map(|r| r.id()).collect();
                bail!(
                    "unknown recommended MCP '{}'. Available: {}",
                    token,
                    valid.join(", ")
                );
            };
            if seen.insert(found.id().to_string()) {
                out.push(found.id().to_string());
            }
        }
    }
    Ok(out)
}

/// Execute the interactive (`Up/Down` move, `Space` select, `Enter` submit) or non-interactive
/// MCP recommendation flow, handling prerequisite checks, confirmed auto-installation,
/// optional npm pre-caching, and `config.toml` reconciliation.
pub async fn run_recommendations_flow(
    cfg: &mut AppConfig,
    opts: RecommendOptions,
) -> Result<RecommendOutcome> {
    let catalog = builtin_recommendations();
    if catalog.is_empty() {
        return Ok(RecommendOutcome::default());
    }
    let env = PlatformEnv::detect();
    let mut outcome = RecommendOutcome::default();

    let previously_configured: HashSet<String> = catalog
        .iter()
        .filter(|r| is_configured_active(cfg, r.id()))
        .map(|r| r.id().to_string())
        .collect();

    let selected_ids: Vec<String> = if !opts.selected_ids.is_empty() {
        resolve_requested_ids(&opts.selected_ids, &catalog)?
    } else if opts.interactive {
        let theme = crate::cli_prompt_theme();
        let labels: Vec<String> = catalog
            .iter()
            .map(|r| {
                let tag = if previously_configured.contains(r.id()) {
                    " [configured]"
                } else {
                    ""
                };
                format!("{}{} - {}", r.display_name(), tag, r.summary())
            })
            .collect();
        let defaults: Vec<bool> = catalog
            .iter()
            .map(|r| previously_configured.contains(r.id()))
            .collect();

        let Some(chosen_indices) = MultiSelect::with_theme(&theme)
            .with_prompt("Select recommended MCP servers (Up/Down move, Space select, Enter submit)")
            .items(&labels)
            .defaults(&defaults)
            .interact_opt()?
        else {
            println!(
                "  {} Skipped MCP recommendations (Esc pressed).",
                style("-").dim()
            );
            return Ok(outcome);
        };

        chosen_indices
            .into_iter()
            .map(|idx| catalog[idx].id().to_string())
            .collect()
    } else {
        return Ok(outcome);
    };

    let selected_set: HashSet<String> = selected_ids.iter().cloned().collect();

    // 1. Reconcile unchecked previously configured built-in recommendations (interactive only).
    if opts.interactive && opts.selected_ids.is_empty() {
        let theme = crate::cli_prompt_theme();
        for rec in &catalog {
            let id = rec.id();
            if previously_configured.contains(id) && !selected_set.contains(id) {
                let confirm_remove = Confirm::with_theme(&theme)
                    .with_prompt(format!(
                        "Remove unchecked recommendation '{}' from config.toml?",
                        id
                    ))
                    .default(false)
                    .interact()?;
                if confirm_remove {
                    cfg.downstream_mcp.servers.remove(id);
                    outcome.removed.push(id.to_string());
                    outcome.changed = true;
                    println!(
                        "  {} Removed '{}' from downstream MCP config.",
                        style("-").yellow(),
                        id
                    );
                }
            }
        }
    }

    if selected_ids.is_empty() {
        return Ok(outcome);
    }

    let selected_recs: Vec<&Box<dyn RecommendedMcp>> = catalog
        .iter()
        .filter(|r| selected_set.contains(r.id()))
        .collect();

    // 2. Check and deduplicate prerequisites across all selected recommendations.
    // Preserve declaration order while merging NodeRuntime min_major requirements.
    let mut dep_order: Vec<String> = Vec::new();
    let mut dep_specs: HashMap<String, DependencySpec> = HashMap::new();
    let mut dep_requirers: HashMap<String, Vec<&'static str>> = HashMap::new();

    for rec in &selected_recs {
        for dep in rec.dependencies(&env) {
            let key = dep.dedup_key();
            if let Some(existing) = dep_specs.get_mut(&key) {
                if let (
                    DependencySpec::NodeRuntime { min_major: a },
                    DependencySpec::NodeRuntime { min_major: b },
                ) = (existing, &dep)
                {
                    *a = (*a).max(*b);
                }
            } else {
                dep_order.push(key.clone());
                dep_specs.insert(key.clone(), dep);
            }
            dep_requirers.entry(key).or_default().push(rec.id());
        }
    }

    let mut dep_satisfied: HashMap<String, bool> = HashMap::new();
    let theme = crate::cli_prompt_theme();

    for key in &dep_order {
        let spec = &dep_specs[key];
        let check = check_dependency(spec);
        match check {
            DependencyCheckResult::Satisfied { detail } => {
                println!(
                    "  {} Dependency OK: {} ({})",
                    style("[OK]").green().bold(),
                    spec.display_label(),
                    style(detail).dim()
                );
                dep_satisfied.insert(key.clone(), true);
            }
            DependencyCheckResult::Missing { reason } => {
                let req_by = dep_requirers
                    .get(key)
                    .map(|v| v.join(", "))
                    .unwrap_or_default();
                println!(
                    "\n  {} Missing prerequisite for [{}]: {} - {}",
                    style("!").yellow().bold(),
                    style(&req_by).cyan(),
                    style(spec.display_label()).bold(),
                    reason
                );

                if let Some(cmd) = plan_install_command_for_host(spec, env.os) {
                    println!(
                        "    Auto-install command ({}): {}",
                        cmd.package_manager,
                        style(cmd.display()).cyan()
                    );
                    let should_install = if opts.auto_yes {
                        true
                    } else if opts.interactive {
                        Confirm::with_theme(&theme)
                            .with_prompt(format!(
                                "Install {} now via `{}`?",
                                spec.display_label(),
                                cmd.display()
                            ))
                            .default(true)
                            .interact()?
                    } else {
                        false
                    };

                    if should_install {
                        println!(
                            "  {} Installing {}...",
                            style("-").cyan().bold(),
                            spec.display_label()
                        );
                        match run_install_command(&cmd).await {
                            Ok(()) => {
                                let recheck = check_dependency(spec);
                                if recheck.is_satisfied() {
                                    println!(
                                        "  {} Installed and verified {}.",
                                        style("[OK]").green().bold(),
                                        spec.display_label()
                                    );
                                    dep_satisfied.insert(key.clone(), true);
                                } else {
                                    println!(
                                        "  {} Installed {}, but it is not yet visible in the current shell PATH.",
                                        style("!").yellow().bold(),
                                        spec.display_label()
                                    );
                                    println!("    {}", style(spec.manual_hint()).dim());
                                    dep_satisfied.insert(key.clone(), false);
                                }
                            }
                            Err(err) => {
                                println!(
                                    "  {} Auto-install failed: {err:#}",
                                    style("[ERR]").red().bold()
                                );
                                println!("    Manual install: {}", style(spec.manual_hint()).dim());
                                dep_satisfied.insert(key.clone(), false);
                            }
                        }
                    } else {
                        println!("    Manual install: {}", style(spec.manual_hint()).dim());
                        dep_satisfied.insert(key.clone(), false);
                    }
                } else {
                    println!(
                        "    No supported package manager detected for automatic installation."
                    );
                    println!("    Manual install: {}", style(spec.manual_hint()).dim());
                    dep_satisfied.insert(key.clone(), false);
                }
            }
        }
    }

    // 3. Apply each selected recommendation to config.toml and optionally pre-cache npm packages.
    for rec in &selected_recs {
        let missing_for_rec: Vec<String> = rec
            .dependencies(&env)
            .iter()
            .filter(|d| !dep_satisfied.get(&d.dedup_key()).copied().unwrap_or(false))
            .map(|d| d.display_label())
            .collect();

        let all_deps_ok = missing_for_rec.is_empty();
        let should_save = if all_deps_ok {
            true
        } else if opts.interactive {
            println!(
                "\n  {} '{}' still has missing prerequisites: {}",
                style("!").yellow().bold(),
                rec.id(),
                missing_for_rec.join(", ")
            );
            Confirm::with_theme(&theme)
                .with_prompt(format!(
                    "Save '{}' to config.toml anyway (it will not start until dependencies are installed)?",
                    rec.id()
                ))
                .default(false)
                .interact()?
        } else {
            println!(
                "  {} Skipping '{}' (missing prerequisites: {}). Pass --yes to auto-install or install manually.",
                style("!").yellow().bold(),
                rec.id(),
                missing_for_rec.join(", ")
            );
            false
        };

        if !should_save {
            outcome.skipped.push(rec.id().to_string());
            continue;
        }

        cfg.downstream_mcp
            .servers
            .insert(rec.id().to_string(), rec.server_spec());
        outcome.added_or_updated.push(rec.id().to_string());
        outcome.changed = true;
        println!(
            "  {} Configured downstream MCP '{}' ({}).",
            style("[OK]").green().bold(),
            rec.id(),
            style(rec.repo_url()).dim()
        );

        // Optional npm package pre-caching into `_npx` cache when Node/npm are ready.
        if all_deps_ok
            && let Some(pkg) = rec.npm_warmup_package()
        {
            let should_prewarm = if opts.auto_yes {
                true
            } else if opts.interactive {
                Confirm::with_theme(&theme)
                    .with_prompt(format!(
                        "Pre-cache `{pkg}` now for faster startup?"
                    ))
                    .default(true)
                    .interact()?
            } else {
                false
            };

            if should_prewarm {
                println!(
                    "  {} Pre-caching `{pkg}` (with native optionalDependencies)...",
                    style("-").cyan().bold()
                );
                match prewarm_npm_package(pkg).await {
                    Ok(Some(detail)) => {
                        println!(
                            "  {} Pre-cached `{pkg}` (node-cache ready: {}).",
                            style("[OK]").green().bold(),
                            style(detail).dim()
                        );
                    }
                    Ok(None) => {
                        println!(
                            "  {} Pre-cached `{pkg}`.",
                            style("[OK]").green().bold()
                        );
                    }
                    Err(err) => {
                        println!(
                            "  {} Pre-cache warning (will download on first run instead): {err:#}",
                            style("!").yellow().bold()
                        );
                    }
                }
            }
        }

        for note in rec.post_install_notes(&env) {
            println!("    {} {}", style("Note:").cyan().bold(), note);
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deps::{LinuxSession, PackageManager, TargetOs, detect_linux_session, parse_node_major, plan_install_command};

    #[test]
    fn registry_contains_computer_use_mcp() {
        let all = builtin_recommendations();
        assert!(!all.is_empty());
        let rec = find_recommendation("computer-use").expect("computer-use should be registered");
        assert_eq!(rec.id(), "computer-use");
        assert_eq!(rec.repo_url(), "https://github.com/zavora-ai/computer-use-mcp");
        assert_eq!(rec.npm_warmup_package(), Some("@zavora-ai/computer-use-mcp"));
        let spec = rec.server_spec();
        assert_eq!(spec.command.as_deref(), Some("npx"));
        assert_eq!(spec.args, vec!["-y", "@zavora-ai/computer-use-mcp"]);
        assert_eq!(spec.init_timeout_ms, Some(180_000));
        assert_eq!(spec.prewarm, Some(true));
        assert!(!spec.disabled);
    }

    #[test]
    fn find_in_dirs_prefers_pathext_over_extensionless_posix_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let posix_shim = tmp.path().join("npm");
        let win_cmd = tmp.path().join("npm.cmd");
        std::fs::write(&posix_shim, "#!/bin/sh\necho posix").unwrap();
        std::fs::write(&win_cmd, "@echo off\r\necho win").unwrap();

        let exts = vec![".exe".to_string(), ".cmd".to_string(), ".bat".to_string()];
        let found = deps::find_in_dirs("npm", &[tmp.path().to_path_buf()], &exts)
            .expect("should find npm.cmd");
        assert_eq!(found, win_cmd, "PATHEXT .cmd must win over extensionless POSIX shim");

        let found_unix = deps::find_in_dirs("npm", &[tmp.path().to_path_buf()], &[])
            .expect("should find extensionless npm on Unix");
        assert_eq!(found_unix, posix_shim);
    }

    #[test]
    fn computer_use_dependencies_adapt_to_os_and_linux_session() {
        let rec = find_recommendation("computer-use").unwrap();

        let win_deps = rec.dependencies(&PlatformEnv {
            os: TargetOs::Windows,
            linux_session: LinuxSession::Unknown,
        });
        assert_eq!(win_deps.len(), 1);
        assert_eq!(win_deps[0], DependencySpec::NodeRuntime { min_major: 20 });

        let mac_deps = rec.dependencies(&PlatformEnv {
            os: TargetOs::MacOs,
            linux_session: LinuxSession::Unknown,
        });
        assert_eq!(mac_deps.len(), 1);
        assert!(!rec.post_install_notes(&PlatformEnv {
            os: TargetOs::MacOs,
            linux_session: LinuxSession::Unknown,
        }).is_empty());

        let x11_deps = rec.dependencies(&PlatformEnv {
            os: TargetOs::Linux,
            linux_session: LinuxSession::X11,
        });
        let x11_keys: Vec<String> = x11_deps.iter().map(|d| d.dedup_key()).collect();
        assert!(x11_keys.contains(&"node-runtime".to_string()));
        assert!(x11_keys.contains(&"bin:xdotool".to_string()));
        assert!(x11_keys.contains(&"bin:wmctrl".to_string()));
        assert!(x11_keys.contains(&"bin:xclip".to_string()));
        assert!(x11_keys.contains(&"bin:scrot".to_string()));

        let wayland_deps = rec.dependencies(&PlatformEnv {
            os: TargetOs::Linux,
            linux_session: LinuxSession::Wayland,
        });
        let wl_keys: Vec<String> = wayland_deps.iter().map(|d| d.dedup_key()).collect();
        assert!(wl_keys.contains(&"node-runtime".to_string()));
        assert!(wl_keys.contains(&"bin:ydotool".to_string()));
        assert!(wl_keys.contains(&"bin:wl-copy".to_string()));
        assert!(wl_keys.contains(&"bin:grim".to_string()));
    }

    #[test]
    fn node_version_and_linux_session_detection_parse_accurately() {
        assert_eq!(parse_node_major("v20.11.1\n"), Some(20));
        assert_eq!(parse_node_major("v22.0.0"), Some(22));
        assert_eq!(parse_node_major("18.19.0"), Some(18));
        assert_eq!(parse_node_major("invalid"), None);

        assert_eq!(
            detect_linux_session(Some("wayland"), None, Some(":0")),
            LinuxSession::Wayland
        );
        assert_eq!(
            detect_linux_session(Some("x11"), Some("wayland-0"), None),
            LinuxSession::X11
        );
        assert_eq!(
            detect_linux_session(None, Some("wayland-0"), None),
            LinuxSession::Wayland
        );
        assert_eq!(
            detect_linux_session(None, None, Some(":0")),
            LinuxSession::X11
        );
        assert_eq!(detect_linux_session(None, None, None), LinuxSession::Unknown);
    }

    #[test]
    fn install_planner_selects_expected_package_manager_commands() {
        let node = DependencySpec::NodeRuntime { min_major: 20 };
        let win_cmd = plan_install_command(&node, &[PackageManager::Winget, PackageManager::Choco], false)
            .expect("winget plan");
        assert_eq!(win_cmd.program, "winget");
        assert!(win_cmd.args.contains(&"OpenJS.NodeJS.LTS".to_string()));

        let mac_cmd = plan_install_command(&node, &[PackageManager::Brew], false).expect("brew plan");
        assert_eq!(mac_cmd.display(), "brew install node");

        let apt_cmd = plan_install_command(&node, &[PackageManager::Apt], false).expect("apt plan");
        assert_eq!(apt_cmd.program, "apt-get");
        assert!(apt_cmd.args.contains(&"nodejs".to_string()));

        assert!(plan_install_command(&node, &[], false).is_none());

        let py = DependencySpec::PythonRuntime {
            min_major: 3,
            min_minor: 10,
        };
        let py_win =
            plan_install_command(&py, &[PackageManager::Winget], false).expect("winget python");
        assert_eq!(py_win.program, "winget");
        assert!(py_win.args.contains(&"Python.Python.3.12".to_string()));
        let py_mac = plan_install_command(&py, &[PackageManager::Brew], false).expect("brew python");
        assert_eq!(py_mac.display(), "brew install python@3.12");
        let py_apt = plan_install_command(&py, &[PackageManager::Apt], false).expect("apt python");
        assert_eq!(py_apt.program, "apt-get");
        assert!(py_apt.args.contains(&"python3".to_string()));

        assert_eq!(deps::parse_python_version("Python 3.12.4\n"), Some((3, 12)));
        assert_eq!(deps::parse_python_version("Python 3.10.0"), Some((3, 10)));
        assert_eq!(deps::parse_python_version("3.11.8"), Some((3, 11)));
        assert_eq!(deps::parse_python_version("invalid"), None);
    }

    #[test]
    fn resolve_requested_ids_supports_all_csv_and_rejects_unknown() {
        let catalog = builtin_recommendations();
        let all = resolve_requested_ids(&["all".into()], &catalog).unwrap();
        assert_eq!(all, vec!["computer-use"]);

        let csv = resolve_requested_ids(&["computer-use,computer-use".into()], &catalog).unwrap();
        assert_eq!(csv, vec!["computer-use"]);

        let err = resolve_requested_ids(&["does-not-exist".into()], &catalog).unwrap_err();
        assert!(err.to_string().contains("computer-use"));
    }
}
