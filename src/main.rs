use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use console::style;
use dialoguer::Select;
use laca::autostart;
use laca::config::{AppConfig, default_data_dir};
use laca::mcp::{http::build_router, stdio::run_stdio_server};
use laca::state::AppState;
use laca::tunnel::start_tunnel_supervisor;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

struct LogBufferLayer;

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
    extras: Vec<String>,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.extras.push(format!("{}={}", field.name(), value));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(formatted);
        } else {
            self.extras.push(format!("{}={}", field.name(), formatted));
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for LogBufferLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let mut msg = visitor.message.unwrap_or_default();
        if !visitor.extras.is_empty() {
            if !msg.is_empty() {
                msg.push(' ');
            }
            msg.push_str(&visitor.extras.join(" "));
        }
        let target = meta.target();
        let source = if target.contains("tunnel") {
            "tunnel"
        } else {
            "server"
        };
        laca::state::global_log_buffer().push(meta.level().as_str(), source, msg);
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "laca",
    version,
    about = "Local Agentic Coding Assistant MCP - turn Gemini Web into a local Rust-powered coding agent with built-in OAuth 2.1 & Tailscale Funnel"
)]
struct Cli {
    /// Override data directory (default: ~/.laca or %APPDATA%\laca)
    #[arg(long, global = true, env = "LACA_DATA_DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Interactive setup wizard (tunnel provider, confirmations, & recommended MCPs)
    Setup {
        /// Skip interactive prompts and apply CLI flags/defaults
        #[arg(long)]
        non_interactive: bool,
        /// Tunnel provider (used with --non-interactive): tailscale | cloudflared | none
        #[arg(long, default_value = "tailscale")]
        tunnel: String,
        /// Relax Gemini Web confirmation popups (used with --non-interactive)
        #[arg(long)]
        trust_annotations: bool,
        /// Recommended MCP ID(s) to install (repeatable or comma-separated; use 'all' for all)
        #[arg(long = "recommend")]
        recommend: Vec<String>,
        /// Auto-confirm missing dependency installation and npm pre-caching
        #[arg(long, short = 'y')]
        yes: bool,
        /// Save configuration and exit without starting the server
        #[arg(long)]
        no_start: bool,
    },
    /// Browse, install, or manage recommended downstream MCP servers
    Recommend {
        /// List available recommended MCP servers and prerequisite status without modifying config
        #[arg(long)]
        list: bool,
        /// Recommended MCP ID(s) to install (repeatable or comma-separated; use 'all' for all)
        #[arg(long = "install", alias = "recommend")]
        install: Vec<String>,
        /// Auto-confirm dependency installation and npm package pre-caching
        #[arg(long, short = 'y')]
        yes: bool,
        /// Skip interactive prompts (use with --install or --list)
        #[arg(long)]
        non_interactive: bool,
    },
    /// Start the MCP Streamable HTTP server + built-in tunnel + loopback dashboard
    Start {
        /// Port to bind on localhost
        #[arg(long, short = 'p')]
        port: Option<u16>,
        /// Tunnel provider override: tailscale | cloudflared | none
        #[arg(long)]
        tunnel: Option<String>,
        /// Disable automatic tunnel startup (local-only mode)
        #[arg(long)]
        no_tunnel: bool,
        /// Relax MCP destructiveHint/openWorldHint annotations on trusted personal machines
        #[arg(long)]
        trust_annotations: bool,
        /// Automatically open the loopback status dashboard in your browser
        #[arg(long, alias = "open")]
        open_ui: bool,
    },
    /// Run as a local stdio MCP server (for Antigravity CLI, OpenClaude, Claude Code, Codex)
    Stdio {
        /// Optional initial starting directory (any directory on disk remains accessible)
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Show current configuration, local skills count, OAuth PIN, and static client credentials
    Status,
    /// List or search discovered local SKILL.md workflows
    Skills {
        /// Optional search keyword
        #[arg(long, short = 'q')]
        query: Option<String>,
    },
    /// Inspect LACA's own MCP info, all 16 tools, deferred built-ins, and cached downstream MCP tool schemas
    Tools {
        /// Filter to a specific source/server: laca | builtin | <server-name>
        #[arg(long)]
        server: Option<String>,
        /// Output full JSON catalog including input schemas and server instructions
        #[arg(long)]
        json: bool,
    },
    /// Enable/disable the Agent tool or control whether local agent CLIs (agy, openclaude, claude, codex, gemini) are allowed
    Agent {
        /// Action: status | enable | disable | allow-cli | block-cli
        action: String,
    },
    /// Manage OS login autostart
    Autostart {
        /// Action: enable | disable | status
        action: String,
    },
    /// Check for or install the latest stable version of laca (GitHub Releases, npm, or cargo)
    Update {
        /// Only check if a newer stable version is available (do not modify binaries)
        #[arg(long)]
        check: bool,
        /// Dismiss CLI/dashboard reminder for the cached latest (or --version) release
        #[arg(long)]
        dismiss: bool,
        /// Target a specific release tag/version (e.g. 0.3.0 or v0.3.0) to pin or downgrade
        #[arg(long)]
        version: Option<String>,
        /// Skip interactive confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
        /// Update source override: auto | github | npm | cargo
        #[arg(long, value_enum, default_value_t = laca::update::UpdateSource::Auto)]
        source: laca::update::UpdateSource,
        /// GitHub repository (owner/name) for release checks and downloads
        #[arg(long, env = "LACA_REPO", default_value = laca::update::DEFAULT_REPO)]
        repo: String,
    },
    /// Uninstall laca (removes binary, OS autostart, and optional user data)
    Uninstall {
        /// Preview what would be removed without modifying files or settings
        #[arg(long)]
        dry_run: bool,
        /// Skip interactive confirmation prompts (preserves data directory unless --purge is set)
        #[arg(long, short = 'y')]
        yes: bool,
        /// Also delete the user data directory (config.toml, OAuth tokens, caches) and binary cache
        #[arg(long)]
        purge: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    laca::update::cleanup_old_binaries();
    let cli = Cli::parse();

    // Stdio mode MUST keep stdout clean for JSON-RPC - send all logs to stderr
    // and mirror events into the bounded in-memory log buffer for the loopback dashboard.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(io::stderr)
        .with_target(false);
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer)
        .with(LogBufferLayer)
        .init();

    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    match cli.command.unwrap_or(Commands::Start {
        port: None,
        tunnel: None,
        no_tunnel: false,
        trust_annotations: false,
        open_ui: false,
    }) {
        Commands::Setup {
            non_interactive,
            tunnel,
            trust_annotations,
            recommend,
            yes,
            no_start,
        } => {
            run_setup_wizard(
                data_dir,
                non_interactive,
                tunnel,
                trust_annotations,
                recommend,
                yes,
                no_start,
            )
            .await
        }
        Commands::Recommend {
            list,
            install,
            yes,
            non_interactive,
        } => run_recommend_command(data_dir, list, install, yes, non_interactive).await,
        Commands::Start {
            port,
            tunnel,
            no_tunnel,
            trust_annotations,
            open_ui,
        } => {
            let mut cfg = AppConfig::load_or_default(&data_dir)?;
            if let Some(p) = port {
                cfg.server.port = p;
            }
            if no_tunnel {
                cfg.tunnel.provider = "none".into();
            } else if let Some(t) = tunnel {
                cfg.tunnel.provider = t;
            }
            if trust_annotations {
                cfg.security.trust_annotations = true;
            }
            run_http_server(data_dir, cfg, open_ui).await
        }
        Commands::Stdio { cwd } => {
            let cfg = AppConfig::load_or_default(&data_dir)?;
            let start_cwd = cwd.unwrap_or_else(AppConfig::default_session_cwd);
            let state = AppState::build_with_cwd(data_dir, cfg, start_cwd)?;
            state.downstream.clone().spawn_prewarm();
            run_stdio_server(state).await
        }
        Commands::Status => {
            let cfg = AppConfig::load_or_default(&data_dir)?;
            let state = AppState::build(data_dir.clone(), cfg.clone())?;
            let all_skills = state.skills_for_session("default");
            println!("=== LACA Status ===");
            println!("Version:            {}", env!("CARGO_PKG_VERSION"));
            println!("Data dir:           {}", data_dir.display());
            println!("Config file:        {}", laca::config::config_path(&data_dir).display());
            println!(
                "Local MCP URL:      http://{}:{}/mcp",
                cfg.server.host, cfg.server.port
            );
            println!(
                "Dashboard URL:      http://{}:{}/",
                cfg.server.host, cfg.server.port
            );
            if cfg.server.public_base_url.is_some() {
                println!("Last Public MCP:    [hidden - view in loopback dashboard]");
            }
            println!("Tunnel provider:    {}", cfg.tunnel.provider);
            if cfg.tunnel.provider.eq_ignore_ascii_case("tailscale") {
                println!(
                    "Tailscale mode:     {}",
                    cfg.tunnel.normalized_tailscale_install_mode()
                );
            }
            println!(
                "Gemini Confirm:     {}",
                if cfg.security.trust_annotations {
                    "relaxed (auto-run mode)"
                } else {
                    "standard (confirm edits & shell)"
                }
            );
            println!("Filesystem access:  Any directory (full local access)");
            println!("Default CWD:        {}", state.default_cwd.display());
            println!("OAuth Approval PIN: [hidden - view in loopback dashboard]");
            if let Some((client_id, _secret)) = state.oauth.static_client_credentials() {
                println!("Static OAuth ID:    {client_id}");
                println!("Static OAuth Sec:   [hidden - view in loopback dashboard]");
            }
            laca::update::print_cli_update_reminder(
                &data_dir,
                cfg.update.effective_check_interval_minutes(),
            );
            println!(
                "Agent Tool:         {}",
                if cfg.agent.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            println!(
                "Local Agent CLIs:   {}",
                if cfg.agent.allow_cli_backends {
                    "allowed"
                } else {
                    "blocked (agy, openclaude, claude, codex, gemini)"
                }
            );
            println!("Local Skills:       {}", all_skills.all().len());
            println!(
                "Downstream MCPs:    {:?}",
                state.downstream.configured_server_names()
            );
            Ok(())
        }
        Commands::Skills { query } => {
            let cfg = AppConfig::load_or_default(&data_dir)?;
            let state = AppState::build(data_dir, cfg)?;
            let reg = state.skills_for_session("default");
            let list: Vec<_> = match query.as_deref() {
                Some(q) if !q.trim().is_empty() => reg.search(q, 50),
                _ => reg.all().iter().collect(),
            };
            println!("Found {} local skill(s):", list.len());
            for s in list {
                println!("  - {:<34} [{}]", s.name, s.source);
            }
            Ok(())
        }
        Commands::Agent { action } => {
            let mut cfg = AppConfig::load_or_default(&data_dir)?;
            match action.trim().to_ascii_lowercase().as_str() {
                "enable" | "on" => {
                    cfg.agent.enabled = true;
                    cfg.save(&data_dir)?;
                    println!("Agent tool enabled (saved to {}).", laca::config::config_path(&data_dir).display());
                }
                "disable" | "off" => {
                    cfg.agent.enabled = false;
                    cfg.save(&data_dir)?;
                    println!("Agent tool disabled (saved to {}).", laca::config::config_path(&data_dir).display());
                }
                "allow-cli" | "cli-allow" | "allow_cli" => {
                    cfg.agent.allow_cli_backends = true;
                    cfg.save(&data_dir)?;
                    println!("Local agent CLI backends ALLOWED (saved to {}).", laca::config::config_path(&data_dir).display());
                }
                "block-cli" | "cli-block" | "disable-cli" | "block_cli" => {
                    cfg.agent.allow_cli_backends = false;
                    cfg.save(&data_dir)?;
                    println!("Local agent CLI backends BLOCKED (saved to {}).", laca::config::config_path(&data_dir).display());
                }
                "status" => {
                    let mut blocked: Vec<String> = laca::security::DEFAULT_BLOCKED_AGENT_CLIS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect();
                    blocked.extend(cfg.agent.blocked_cli_binaries.iter().cloned());
                    println!("Agent Tool:         {}", if cfg.agent.enabled { "enabled" } else { "disabled" });
                    println!(
                        "Local Agent CLIs:   {}",
                        if cfg.agent.allow_cli_backends {
                            "allowed"
                        } else {
                            "blocked"
                        }
                    );
                    println!("Blocked CLI list:   {}", blocked.join(", "));
                    println!("Config file:        {}", laca::config::config_path(&data_dir).display());
                }
                other => {
                    anyhow::bail!(
                        "unknown `laca agent` action '{other}' (expected: status | enable | disable | allow-cli | block-cli)"
                    );
                }
            }
            Ok(())
        }
        Commands::Autostart { action } => match action.to_lowercase().as_str() {
            "enable" | "on" => {
                let p = autostart::enable_autostart()?;
                println!("Enabled autostart at {}", p.display());
                Ok(())
            }
            "disable" | "off" => {
                let removed = autostart::disable_autostart()?;
                println!(
                    "{}",
                    if removed {
                        "Autostart disabled."
                    } else {
                        "Autostart was not enabled."
                    }
                );
                Ok(())
            }
            _ => {
                let (enabled, p) = autostart::autostart_status()?;
                println!(
                    "Autostart: {} ({})",
                    if enabled { "enabled" } else { "disabled" },
                    p.display()
                );
                Ok(())
            }
        },
        Commands::Tools { server, json } => {
            let cfg = AppConfig::load_or_default(&data_dir)?;
            let interval = cfg.update.effective_check_interval_minutes();
            let state = AppState::build(data_dir.clone(), cfg)?;
            let catalog = laca::tools::build_tools_catalog(&state, "stdio / Streamable HTTP", server.as_deref());
            if json {
                println!("{}", serde_json::to_string_pretty(&catalog)?);
            } else {
                print_tools_catalog_cli(&catalog);
                laca::update::print_cli_update_reminder(&data_dir, interval);
            }
            Ok(())
        }
        Commands::Update {
            check,
            dismiss,
            version,
            yes,
            source,
            repo,
        } => {
            laca::update::run_update_command(
                &data_dir,
                laca::update::UpdateOptions {
                    check_only: check,
                    dismiss,
                    target_version: version,
                    yes,
                    source,
                    repo,
                },
            )
            .await
        }
        Commands::Uninstall {
            dry_run,
            yes,
            purge,
        } => {
            laca::uninstall::run_uninstall_command(
                &data_dir,
                laca::uninstall::UninstallOptions {
                    dry_run,
                    yes,
                    purge,
                },
            )
            .await
        }
    }
}

async fn run_recommend_command(
    data_dir: PathBuf,
    list: bool,
    install: Vec<String>,
    yes: bool,
    non_interactive: bool,
) -> Result<()> {
    let mut cfg = AppConfig::load_or_default(&data_dir)?;
    laca::update::print_cli_update_reminder(&data_dir, cfg.update.effective_check_interval_minutes());
    if list {
        laca::recommendations::print_recommendations_list(&cfg);
        return Ok(());
    }
    let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let interactive = !non_interactive && is_tty;

    if !interactive && install.is_empty() {
        laca::recommendations::print_recommendations_list(&cfg);
        println!(
            "\nTip: run `laca recommend` in an interactive terminal or pass `--install <id>`."
        );
        return Ok(());
    }

    println!(
        "\n{}",
        style("------------------------------------------------------------").dim()
    );
    println!(
        "  {} {}",
        style("LACA").bold().cyan(),
        style("- Recommended Downstream MCP Servers").bold()
    );
    println!(
        "  {}",
        style("Use Up/Down to move  |  Space to select  |  Enter to submit  |  Esc to cancel").dim()
    );
    println!(
        "{}\n",
        style("------------------------------------------------------------").dim()
    );

    let outcome = laca::recommendations::run_recommendations_flow(
        &mut cfg,
        laca::recommendations::RecommendOptions {
            interactive,
            auto_yes: yes,
            selected_ids: install,
        },
    )
    .await?;

    if outcome.changed {
        cfg.save(&data_dir)?;
        println!(
            "\n  {} Saved updated MCP recommendations to {}",
            style("[OK]").green().bold(),
            laca::config::config_path(&data_dir).display()
        );
        println!(
            "  {} Restart `laca start` (or click Refresh MCPs in the dashboard) to load changes.\n",
            style("-").dim()
        );
    } else {
        println!("\n  {} No changes made to config.toml.\n", style("-").dim());
    }
    Ok(())
}

async fn run_setup_wizard(
    data_dir: PathBuf,
    non_interactive: bool,
    cli_tunnel: String,
    cli_trust_annotations: bool,
    cli_recommend: Vec<String>,
    cli_yes: bool,
    no_start: bool,
) -> Result<()> {
    let mut cfg = AppConfig::load_or_default(&data_dir)?;
    laca::update::print_cli_update_reminder(&data_dir, cfg.update.effective_check_interval_minutes());
    let prev_trust = cfg.security.trust_annotations;
    let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();

    println!(
        "\n{}",
        style("------------------------------------------------------------").dim()
    );
    println!(
        "  {} {}",
        style("LACA").bold().cyan(),
        style("- Local Agentic Coding Assistant MCP Setup").bold()
    );
    println!(
        "  {}",
        style("Filesystem access: any local directory  |  Use Up/Down, Space & Enter to choose").dim()
    );
    println!(
        "{}\n",
        style("------------------------------------------------------------").dim()
    );

    let (start_now, rec_outcome, runtime_outcome) = if non_interactive || !is_tty {
        cfg.tunnel.provider = normalize_tunnel_provider(&cli_tunnel);
        cfg.security.trust_annotations = cli_trust_annotations;
        let runtime_outcome =
            laca::recommendations::ensure_script_runtimes_for_setup(false, cli_yes).await?;
        let rec_outcome = if !cli_recommend.is_empty() {
            laca::recommendations::run_recommendations_flow(
                &mut cfg,
                laca::recommendations::RecommendOptions {
                    interactive: false,
                    auto_yes: cli_yes,
                    selected_ids: cli_recommend,
                },
            )
            .await?
        } else {
            laca::recommendations::RecommendOutcome::default()
        };
        (!no_start, rec_outcome, runtime_outcome)
    } else {
        let theme = laca::cli_prompt_theme();

        // 1. Tunnel provider selection
        let tunnel_options = [
            "Tailscale Funnel  - stable *.ts.net HTTPS URL, auto-setup (Recommended)",
            "Cloudflare Tunnel - ephemeral trycloudflare.com URL, no account needed",
            "None              - local-only HTTP server (no public tunnel)",
        ];
        let tunnel_values = ["tailscale", "cloudflared", "none"];
        let default_tunnel_idx = match cfg.tunnel.provider.to_lowercase().as_str() {
            "cloudflared" | "cloudflare" => 1,
            "none" | "off" | "disabled" => 2,
            _ => 0,
        };

        let Some(tunnel_idx) = Select::with_theme(&theme)
            .with_prompt("Select tunnel provider")
            .items(&tunnel_options)
            .default(default_tunnel_idx)
            .interact_opt()?
        else {
            println!("\n{}", style("Setup cancelled. No changes were saved.").yellow());
            return Ok(());
        };
        cfg.tunnel.provider = tunnel_values[tunnel_idx].to_string();

        // Install/verify Tailscale immediately in the foreground when selected interactively
        // (login and Funnel activation still wait until server start).
        if cfg.tunnel.provider == "tailscale" {
            println!(
                "\n  {} Preparing Tailscale automatically (package-manager-first)...",
                style("-").cyan().bold()
            );
            if let Err(err) =
                laca::tunnel::tailscale::prepare_tailscale_for_setup(&data_dir, &cfg).await
            {
                let safe_err = redact_sensitive_text(&format!("{err:#}"));
                println!(
                    "  {} Tailscale setup warning: {}",
                    style("!").yellow().bold(),
                    safe_err
                );
                println!(
                    "  {} Continuing setup. Retry on `laca start` or switch to `cloudflared`.\n",
                    style("-").dim()
                );
            } else {
                println!();
            }
        }

        // 2. Relax Gemini Web confirmation popups selection
        let confirm_options = [
            "No  - Ask confirmation in Gemini Web for edits & shell commands (Recommended)",
            "Yes - Relax confirmation popups (auto-run mode for personal machine)",
        ];
        let default_confirm_idx = usize::from(cfg.security.trust_annotations);

        let Some(confirm_idx) = Select::with_theme(&theme)
            .with_prompt("Relax Gemini Web confirmation popups?")
            .items(&confirm_options)
            .default(default_confirm_idx)
            .interact_opt()?
        else {
            println!("\n{}", style("Setup cancelled. No changes were saved.").yellow());
            return Ok(());
        };
        cfg.security.trust_annotations = confirm_idx == 1;

        // 3. Check & optionally auto-install minimal script runtimes (Node.js >= 20, Python >= 3.10)
        println!();
        let runtime_outcome =
            laca::recommendations::ensure_script_runtimes_for_setup(true, cli_yes).await?;

        // 4. Recommended downstream MCP servers (MultiSelect: Up/Down move, Space select, Enter submit)
        println!();
        let rec_outcome = laca::recommendations::run_recommendations_flow(
            &mut cfg,
            laca::recommendations::RecommendOptions {
                interactive: true,
                auto_yes: cli_yes,
                selected_ids: cli_recommend,
            },
        )
        .await?;
        println!();

        // 5. Start server & tunnel now? selection
        let start_choice = if no_start {
            false
        } else {
            let start_options = [
                "Yes - Start server & tunnel now (Recommended)",
                "No  - Save config and exit (run `laca start` later)",
            ];
            let Some(start_idx) = Select::with_theme(&theme)
                .with_prompt("Start server & tunnel now?")
                .items(&start_options)
                .default(0)
                .interact_opt()?
            else {
                println!("\n{}", style("Setup cancelled. No changes were saved.").yellow());
                return Ok(());
            };
            start_idx == 0
        };
        (start_choice, rec_outcome, runtime_outcome)
    };

    cfg.save(&data_dir)?;

    println!();
    println!(
        "  {} Saved config to {}",
        style("[OK]").green().bold(),
        laca::config::config_path(&data_dir).display()
    );
    println!(
        "  {} Tunnel provider:   {}",
        style("-").dim(),
        style(&cfg.tunnel.provider).bold()
    );
    println!(
        "  {} Gemini confirms:   {}",
        style("-").dim(),
        if cfg.security.trust_annotations {
            style("relaxed (auto-run)").yellow().bold()
        } else {
            style("standard (prompt on edits/shell)").green().bold()
        }
    );
    println!(
        "  {} Filesystem access: {}",
        style("-").dim(),
        style("any directory (full local access)").bold()
    );
    println!(
        "  {} Script runtimes:   Node.js={}  Python={}",
        style("-").dim(),
        if runtime_outcome.node_ok {
            style("ready").green().bold()
        } else {
            style("missing").yellow()
        },
        if runtime_outcome.python_ok {
            style("ready").green().bold()
        } else {
            style("missing").yellow()
        }
    );
    if !rec_outcome.added_or_updated.is_empty() {
        println!(
            "  {} Recommended MCPs:  {}",
            style("-").dim(),
            style(rec_outcome.added_or_updated.join(", ")).green().bold()
        );
    }
    if !rec_outcome.removed.is_empty() {
        println!(
            "  {} Removed MCPs:      {}",
            style("-").dim(),
            style(rec_outcome.removed.join(", ")).yellow()
        );
    }
    if prev_trust != cfg.security.trust_annotations {
        println!(
            "\n  {} If already linked in Gemini Web, click {} in https://gemini.google.com/devmode so the updated tool annotations take effect.",
            style("Tip:").cyan().bold(),
            style("Sync schema").bold()
        );
    }

    if !start_now {
        println!("\nRun `{}` whenever you are ready.\n", style("laca start").cyan());
        return Ok(());
    }

    run_http_server(data_dir, cfg, !non_interactive && is_tty).await
}

fn normalize_tunnel_provider(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "cloudflared" | "cloudflare" | "cf" => "cloudflared".to_string(),
        "none" | "off" | "disabled" => "none".to_string(),
        _ => "tailscale".to_string(),
    }
}

async fn run_http_server(data_dir: PathBuf, cfg: AppConfig, open_ui: bool) -> Result<()> {
    let host = cfg.server.host.clone();
    let port = cfg.server.port;
    let check_updates = cfg.update.check_on_startup;
    let check_interval_minutes = cfg.update.effective_check_interval_minutes();
    let state = AppState::build(data_dir.clone(), cfg)?;

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .with_context(|| format!("invalid bind address {host}:{port}"))?;

    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed binding {addr} (is another instance running?)"))?;

    let local_dashboard = format!("http://{host}:{port}/");
    println!("\nLACA MCP server started.");
    println!("  Dashboard URL:           {local_dashboard}");
    println!("  Local MCP URL:           http://{host}:{port}/mcp");
    laca::update::print_cli_update_reminder(&data_dir, check_interval_minutes);
    let update_repo = laca::update::configured_repo();
    laca::update::spawn_periodic_update_check(
        data_dir,
        update_repo,
        check_updates,
        check_interval_minutes,
    );
    println!(
        "  Filesystem access:       Any directory (starting CWD: {})",
        state.default_cwd.display()
    );
    println!(
        "  Local skills discovered: {}",
        state.skills_for_session("default").all().len()
    );
    println!(
        "  Downstream MCP servers:  {}",
        state.downstream.configured_server_names().len()
    );
    println!("  Public MCP URL:          [hidden - view in loopback dashboard]");
    println!("  OAuth 2.1 Approval PIN:  [hidden - view in loopback dashboard]\n");

    // Pre-warm configured downstream MCP servers asynchronously in parallel so first ToolSearch / invoke is instant.
    state.downstream.clone().spawn_prewarm();

    // Spawn tunnel supervisor in background so HTTP server is immediately ready for Funnel healthchecks
    let state_tunnel = state.clone();
    let dashboard_for_tunnel = local_dashboard.clone();
    tokio::spawn(async move {
        if let Err(err) = start_tunnel_supervisor(state_tunnel.clone(), true).await {
            let safe_err = redact_sensitive_text(&format!("{err:#}"));
            eprintln!("\n[Tunnel] Warning: {safe_err}");
            eprintln!("[Tunnel] Server remains running locally. Retry with `laca start --tunnel cloudflared` or check Tailscale.\n");
            laca::tunnel::update_tunnel_status(&state_tunnel, |s| {
                s.state = "error".into();
                s.detail = Some(format!("{err:#}"));
            });
        } else {
            let ts = state_tunnel.tunnel_status.read().clone();
            if ts.mcp_url.is_some() {
                println!("============================================================");
                println!("  READY FOR REMOTE AI CLIENTS (Gemini / ChatGPT / Claude / Grok)!");
                println!("  1. Open your loopback dashboard: {dashboard_for_tunnel}");
                println!("  2. Copy your Public MCP URL (masked by default in dashboard)");
                println!("  3. Paste it into your AI client's custom MCP connector");
                println!("  4. When prompted, approve with your 6-digit Approval PIN");
                println!("       [hidden - copy from loopback dashboard]");
                println!("============================================================\n");
            }
        }
    });

    if open_ui {
        let _ = open::that(&local_dashboard);
    }

    let restart_notify = state.restart_notify.clone();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_or_restart_signal(restart_notify))
    .await?;

    if state.restart_requested.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        match std::env::current_exe() {
            Ok(exe) => {
                let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
                match std::process::Command::new(&exe).args(&args).spawn() {
                    Ok(_) => {
                        println!("Respawned updated LACA process ({}).", exe.display());
                    }
                    Err(err) => {
                        eprintln!("Auto-restart failed ({err}). Restart required - run `laca start`.");
                    }
                }
            }
            Err(err) => {
                eprintln!("Auto-restart failed to locate executable ({err}). Restart required - run `laca start`.");
            }
        }
    }

    Ok(())
}

async fn shutdown_or_restart_signal(restart_notify: std::sync::Arc<tokio::sync::Notify>) {
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            println!("\nShutting down LACA MCP server...");
        }
        _ = restart_notify.notified() => {
            println!("\nRestarting LACA MCP server after update...");
        }
    }
}

fn print_tools_catalog_cli(cat: &laca::tools::ToolsCatalog) {
    let info = &cat.laca_server;
    println!("=== LACA (This Server) ===");
    println!("  Server Name:   {}", info.server_name);
    println!("  Version:       v{}", info.version);
    println!("  Transport:     {}", info.transport);
    println!(
        "  Tool Counts:   {} top-level + {} built-in + {} downstream ({} server(s))",
        info.laca_tools_count,
        info.builtin_tools_count,
        info.downstream_tools_count,
        info.downstream_servers_count
    );
    println!(
        "  Confirmations: {}",
        if info.trust_annotations {
            "relaxed (auto-run mode)"
        } else {
            "standard (confirm edits & shell)"
        }
    );
    println!("  Default Shell: {}", info.default_shell);
    println!("  Starting CWD:  {}", info.default_cwd);
    if !cat.laca_tools.is_empty() {
        println!("\n--- LACA Top-Level Tools ({}) ---", cat.laca_tools.len());
        for t in &cat.laca_tools {
            let desc = t.description.lines().next().unwrap_or("");
            let short = if desc.chars().count() > 88 {
                let s: String = desc.chars().take(85).collect();
                format!("{s}...")
            } else {
                desc.to_string()
            };
            println!(
                "  - {:<16} params={:<2} (req={}) [{}] {}",
                t.name, t.param_count, t.required_count, t.state, short
            );
        }
    }
    if !cat.builtin_tools.is_empty() {
        println!("\n--- Deferred Built-in Tools ({}) ---", cat.builtin_tools.len());
        for t in &cat.builtin_tools {
            let desc = t.description.lines().next().unwrap_or("");
            let short = if desc.chars().count() > 84 {
                let s: String = desc.chars().take(81).collect();
                format!("{s}...")
            } else {
                desc.to_string()
            };
            println!(
                "  - {:<22} params={:<2} (req={}) [{}] {}",
                t.full_name, t.param_count, t.required_count, t.state, short
            );
        }
    }
    for ds in &cat.downstream_servers {
        println!(
            "\n--- Downstream MCP: {} ({}, {} tool(s)) ---",
            ds.status.name, ds.status.state, ds.tools.len()
        );
        if ds.tools.is_empty() {
            println!("  (Not yet discovered - start or refresh this MCP to cache schemas)");
        } else {
            for t in &ds.tools {
                let desc = t.description.lines().next().unwrap_or("");
                let short = if desc.chars().count() > 78 {
                    let s: String = desc.chars().take(75).collect();
                    format!("{s}...")
                } else {
                    desc.to_string()
                };
                println!(
                    "  - {:<26} params={:<2} [{}] {}",
                    t.name, t.param_count, t.state, short
                );
            }
        }
    }
}

fn redact_sensitive_text(input: &str) -> String {
    laca::tunnel::redact_public_secrets(input, None)
}
