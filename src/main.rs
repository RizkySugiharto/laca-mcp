use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use console::style;
use dialoguer::{Select, theme::ColorfulTheme};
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
    about = "Local Agentic Coding Assistant MCP — turn Gemini Web into a local Rust-powered coding agent with built-in OAuth 2.1 & Tailscale Funnel"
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
    /// Interactive setup wizard (select tunnel provider & Gemini Web confirmation mode)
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
        /// Save configuration and exit without starting the server
        #[arg(long)]
        no_start: bool,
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
        #[arg(long)]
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
    /// Manage OS login autostart
    Autostart {
        /// Action: enable | disable | status
        action: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Stdio mode MUST keep stdout clean for JSON-RPC — send all logs to stderr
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
            no_start,
        } => run_setup_wizard(data_dir, non_interactive, tunnel, trust_annotations, no_start).await,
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
            println!("Data dir:           [hidden]");
            println!("Config file:        [hidden]");
            println!("Local MCP URL:      [hidden]");
            println!("Dashboard URL:      [hidden - open with `laca start --open`]");
            if cfg.server.public_base_url.is_some() {
                println!("Last Public MCP:    [hidden]");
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
            println!("Default CWD:        [hidden]");
            println!("OAuth Approval PIN: [hidden - view in loopback dashboard]");
            if state.oauth.static_client_credentials().is_some() {
                println!("Static OAuth ID:    [hidden]");
                println!("Static OAuth Sec:   [hidden]");
            }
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
        Commands::Autostart { action } => match action.to_lowercase().as_str() {
            "enable" | "on" => {
                let _p = autostart::enable_autostart()?;
                println!("Enabled autostart. (path hidden)");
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
                let (enabled, _p) = autostart::autostart_status()?;
                println!(
                    "Autostart: {} (path hidden)",
                    if enabled { "enabled" } else { "disabled" }
                );
                Ok(())
            }
        },
    }
}

async fn run_setup_wizard(
    data_dir: PathBuf,
    non_interactive: bool,
    cli_tunnel: String,
    cli_trust_annotations: bool,
    no_start: bool,
) -> Result<()> {
    let mut cfg = AppConfig::load_or_default(&data_dir)?;
    let prev_trust = cfg.security.trust_annotations;
    let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();

    println!(
        "\n{}",
        style("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━").dim()
    );
    println!(
        "  {} {}",
        style("LACA").bold().cyan(),
        style("— Local Agentic Coding Assistant MCP Setup").bold()
    );
    println!(
        "  {}",
        style("Filesystem access: any local directory  |  Use ↑/↓ + Enter to choose").dim()
    );
    println!(
        "{}\n",
        style("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━").dim()
    );

    let start_now = if non_interactive || !is_tty {
        cfg.tunnel.provider = normalize_tunnel_provider(&cli_tunnel);
        cfg.security.trust_annotations = cli_trust_annotations;
        !no_start
    } else {
        let theme = ColorfulTheme::default();

        // 1. Tunnel provider selection
        let tunnel_options = [
            "Tailscale Funnel  — stable *.ts.net HTTPS URL, auto-setup (Recommended)",
            "Cloudflare Tunnel — ephemeral trycloudflare.com URL, no account needed",
            "None              — local-only HTTP server (no public tunnel)",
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
                style("•").cyan().bold()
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
                    style("•").dim()
                );
            } else {
                println!();
            }
        }

        // 2. Relax Gemini Web confirmation popups selection
        let confirm_options = [
            "No  — Ask confirmation in Gemini Web for edits & shell commands (Recommended)",
            "Yes — Relax confirmation popups (auto-run mode for personal machine)",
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

        // 3. Start server & tunnel now? selection
        if no_start {
            false
        } else {
            let start_options = [
                "Yes — Start server & tunnel now (Recommended)",
                "No  — Save config and exit (run `laca start` later)",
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
        }
    };

    cfg.save(&data_dir)?;

    println!();
    println!(
        "  {} Saved config (path hidden)",
        style("✔").green().bold()
    );
    println!(
        "  {} Tunnel provider:   {}",
        style("•").dim(),
        style(&cfg.tunnel.provider).bold()
    );
    println!(
        "  {} Gemini confirms:   {}",
        style("•").dim(),
        if cfg.security.trust_annotations {
            style("relaxed (auto-run)").yellow().bold()
        } else {
            style("standard (prompt on edits/shell)").green().bold()
        }
    );
    println!(
        "  {} Filesystem access: {}",
        style("•").dim(),
        style("any directory (full local access)").bold()
    );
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
    let state = AppState::build(data_dir, cfg)?;

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .with_context(|| format!("invalid bind address {host}:{port}"))?;

    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed binding {addr} (is another instance running?)"))?;

    let local_dashboard = format!("http://{host}:{port}/");
    println!("\nLACA MCP server started (dashboard URL hidden - open with --open).");
    println!("  Filesystem access:       Any directory (starting CWD hidden)");
    println!(
        "  Local skills discovered: {}",
        state.skills_for_session("default").all().len()
    );
    println!(
        "  Downstream MCP servers:  {}",
        state.downstream.configured_server_names().len()
    );
    println!("  OAuth 2.1 Approval PIN:  [hidden - view in loopback dashboard]\n");

    // Pre-warm configured downstream MCP servers asynchronously in parallel so first ToolSearch / invoke is instant.
    state.downstream.clone().spawn_prewarm();

    // Spawn tunnel supervisor in background so HTTP server is immediately ready for Funnel healthchecks
    let state_tunnel = state.clone();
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
                println!("  READY FOR GEMINI WEB!");
                println!("  1. Open Gemini Web Developer Mode (Settings -> Connected Apps)");
                println!("  2. Click 'Create new' and paste MCP Server URL");
                println!("       [hidden - copy from loopback dashboard]");
                println!("  3. Leave Client ID/Secret blank (OAuth 2.1 DCR is automatic)");
                println!("  4. When prompted, enter your Approval PIN");
                println!("       [hidden - copy from loopback dashboard]");
                println!("============================================================\n");
            }
        }
    });

    if open_ui {
        let _ = open::that(&local_dashboard);
    }

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nShutting down LACA MCP server...");
}

fn redact_sensitive_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("https://").or_else(|| rest.find("http://")) {
        let http_idx = rest.find("http://");
        let https_idx = rest.find("https://");
        let start = match (http_idx, https_idx) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => idx,
        };
        out.push_str(&rest[..start]);
        out.push_str("[hidden]");
        let after = &rest[start..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\''))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}
