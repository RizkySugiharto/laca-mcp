use crate::config::DownstreamServerSpec;
use crate::recommendations::RecommendedMcp;
use crate::recommendations::deps::{DependencySpec, PlatformEnv};
use anyhow::Result;
use dialoguer::Select;

/// Browser connection mode for `chrome-devtools-mcp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeConnectionMode {
    /// Attach to the user's running Chrome (v144+ with `chrome://inspect/#remote-debugging` enabled).
    AutoConnect,
    /// Launch a separate managed Chrome window with its own persistent profile.
    Managed,
    /// Launch a headless Chrome instance with no visible window.
    Headless,
}

impl ChromeConnectionMode {
    pub fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::AutoConnect,
            1 => Self::Managed,
            _ => Self::Headless,
        }
    }

    pub fn to_index(self) -> usize {
        match self {
            Self::AutoConnect => 0,
            Self::Managed => 1,
            Self::Headless => 2,
        }
    }
}

/// Detect the previously configured `ChromeConnectionMode` from an existing server spec.
/// Defaults to `AutoConnect` when no existing config is present.
pub fn detect_existing_mode(existing: Option<&DownstreamServerSpec>) -> ChromeConnectionMode {
    let Some(spec) = existing else {
        return ChromeConnectionMode::AutoConnect;
    };
    if spec
        .args
        .iter()
        .any(|a| a == "--autoConnect" || a == "--auto-connect")
    {
        ChromeConnectionMode::AutoConnect
    } else if spec.args.iter().any(|a| a == "--headless") {
        ChromeConnectionMode::Headless
    } else {
        ChromeConnectionMode::Managed
    }
}

fn is_managed_base_arg(arg: &str) -> bool {
    arg == "-y"
        || arg == "--yes"
        || arg == "chrome-devtools-mcp"
        || arg.starts_with("chrome-devtools-mcp@")
        || arg == "--autoConnect"
        || arg == "--auto-connect"
        || arg == "--headless"
        || arg == "--no-usage-statistics"
}

/// Build the `DownstreamServerSpec` for `chrome-devtools-mcp`, applying the selected
/// connection mode while preserving any custom user-added flags and environment variables.
pub fn build_chrome_devtools_spec(
    mode: ChromeConnectionMode,
    existing: Option<&DownstreamServerSpec>,
) -> DownstreamServerSpec {
    let mut args = vec!["-y".to_string(), "chrome-devtools-mcp@latest".to_string()];

    match mode {
        ChromeConnectionMode::AutoConnect => args.push("--autoConnect".to_string()),
        ChromeConnectionMode::Managed => {}
        ChromeConnectionMode::Headless => args.push("--headless".to_string()),
    }

    let extra_args: Vec<String> = existing
        .map(|spec| {
            spec.args
                .iter()
                .filter(|a| !is_managed_base_arg(a))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let user_explicitly_enabled_stats = extra_args
        .iter()
        .any(|a| a == "--usage-statistics" || a == "--usageStatistics");
    if !user_explicitly_enabled_stats {
        args.push("--no-usage-statistics".to_string());
    }

    args.extend(extra_args);

    let mut spec = DownstreamServerSpec {
        command: Some("npx".to_string()),
        args,
        // Cold first-run npx install downloads chrome-devtools-mcp + dependencies; cached node-cache boots in ~1s.
        // chrome-devtools-mcp connects to Chrome lazily on the first tool call, so prewarm=true will not launch Chrome at boot.
        init_timeout_ms: Some(180_000),
        prewarm: Some(true),
        ..Default::default()
    };

    if let Some(prev) = existing {
        spec.env = prev.env.clone();
    }

    spec
}

/// Built-in recommended MCP plugin for `chrome-devtools-mcp`
/// (<https://github.com/ChromeDevTools/chrome-devtools-mcp>).
pub struct ChromeDevToolsMcp;

impl RecommendedMcp for ChromeDevToolsMcp {
    fn id(&self) -> &'static str {
        "chrome-devtools-mcp"
    }

    fn display_name(&self) -> &'static str {
        "Chrome DevTools MCP (chrome-devtools-mcp)"
    }

    fn summary(&self) -> &'static str {
        "Control and inspect Google Chrome tabs, DOM, console, network & screenshots"
    }

    fn repo_url(&self) -> &'static str {
        "https://github.com/ChromeDevTools/chrome-devtools-mcp"
    }

    fn dependencies(&self, _env: &PlatformEnv) -> Vec<DependencySpec> {
        vec![
            DependencySpec::NodeRuntime { min_major: 20 },
            DependencySpec::ChromeBrowser,
        ]
    }

    fn npm_warmup_package(&self) -> Option<&'static str> {
        Some("chrome-devtools-mcp@latest")
    }

    fn server_spec(&self) -> DownstreamServerSpec {
        build_chrome_devtools_spec(ChromeConnectionMode::AutoConnect, None)
    }

    fn configure_server_spec(
        &self,
        existing: Option<&DownstreamServerSpec>,
        interactive: bool,
    ) -> Result<DownstreamServerSpec> {
        let default_mode = detect_existing_mode(existing);
        if !interactive {
            return Ok(build_chrome_devtools_spec(default_mode, existing));
        }

        let theme = crate::cli_prompt_theme();
        let items = [
            "Auto-connect to your running Chrome (--autoConnect, Chrome 144+, shares logins/tabs) [Recommended]",
            "Managed separate Chrome window (dedicated profile, works out of the box)",
            "Headless Chrome (--headless, background browser without visible window)",
        ];

        let chosen = Select::with_theme(&theme)
            .with_prompt("Select Chrome connection mode for 'chrome-devtools-mcp'")
            .items(&items)
            .default(default_mode.to_index())
            .interact()?;

        Ok(build_chrome_devtools_spec(
            ChromeConnectionMode::from_index(chosen),
            existing,
        ))
    }

    fn post_install_notes(
        &self,
        _env: &PlatformEnv,
        spec: &DownstreamServerSpec,
    ) -> Vec<String> {
        let mode = detect_existing_mode(Some(spec));
        match mode {
            ChromeConnectionMode::AutoConnect => vec![
                "Auto-connect mode requires Google Chrome 144+. Open `chrome://inspect/#remote-debugging` in Chrome and enable remote debugging, then click 'Allow' on the Chrome prompt on the first browser tool call.".to_string(),
                "Tip: re-run `laca recommend` anytime to switch between --autoConnect, managed window, or --headless mode.".to_string(),
            ],
            ChromeConnectionMode::Managed => vec![
                "Managed mode launches a separate Chrome window with its own profile on the first browser tool call.".to_string(),
                "Tip: re-run `laca recommend` anytime to switch to --autoConnect or --headless mode.".to_string(),
            ],
            ChromeConnectionMode::Headless => vec![
                "Headless mode runs Chrome in the background with no visible UI on the first browser tool call.".to_string(),
                "Tip: re-run `laca recommend` anytime to switch to --autoConnect or a visible managed window.".to_string(),
            ],
        }
    }
}
