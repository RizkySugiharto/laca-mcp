use crate::config::DownstreamServerSpec;
use crate::recommendations::deps::{DependencySpec, LinuxSession, PlatformEnv, TargetOs};
use crate::recommendations::RecommendedMcp;

/// Built-in recommended MCP plugin for `@zavora-ai/computer-use-mcp`
/// (<https://github.com/zavora-ai/computer-use-mcp>).
pub struct ComputerUseMcp;

impl RecommendedMcp for ComputerUseMcp {
    fn id(&self) -> &'static str {
        "computer-use"
    }

    fn display_name(&self) -> &'static str {
        "Computer Use MCP (@zavora-ai/computer-use-mcp)"
    }

    fn summary(&self) -> &'static str {
        "Desktop GUI automation, screenshots, OCR, window & input control"
    }

    fn repo_url(&self) -> &'static str {
        "https://github.com/zavora-ai/computer-use-mcp"
    }

    fn dependencies(&self, env: &PlatformEnv) -> Vec<DependencySpec> {
        let mut deps = vec![DependencySpec::NodeRuntime { min_major: 20 }];

        if env.os == TargetOs::Linux {
            match env.linux_session {
                LinuxSession::Wayland => {
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "ydotool",
                        label: "Wayland input automation",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("ydotool"),
                        dnf_pkg: Some("ydotool"),
                        pacman_pkg: Some("ydotool"),
                        manual_hint: "Install `ydotool` via your Linux package manager.",
                    });
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "wl-copy",
                        label: "Wayland clipboard utility",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("wl-clipboard"),
                        dnf_pkg: Some("wl-clipboard"),
                        pacman_pkg: Some("wl-clipboard"),
                        manual_hint: "Install `wl-clipboard` via your Linux package manager.",
                    });
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "grim",
                        label: "Wayland screenshot utility",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("grim"),
                        dnf_pkg: Some("grim"),
                        pacman_pkg: Some("grim"),
                        manual_hint: "Install `grim` via your Linux package manager.",
                    });
                }
                LinuxSession::X11 | LinuxSession::Unknown => {
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "xdotool",
                        label: "X11 input automation",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("xdotool"),
                        dnf_pkg: Some("xdotool"),
                        pacman_pkg: Some("xdotool"),
                        manual_hint: "Install `xdotool` via your Linux package manager.",
                    });
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "wmctrl",
                        label: "X11 window manager control",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("wmctrl"),
                        dnf_pkg: Some("wmctrl"),
                        pacman_pkg: Some("wmctrl"),
                        manual_hint: "Install `wmctrl` via your Linux package manager.",
                    });
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "xclip",
                        label: "X11 clipboard utility",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("xclip"),
                        dnf_pkg: Some("xclip"),
                        pacman_pkg: Some("xclip"),
                        manual_hint: "Install `xclip` via your Linux package manager.",
                    });
                    deps.push(DependencySpec::SystemBinary {
                        bin_name: "scrot",
                        label: "X11 screenshot utility",
                        winget_id: None,
                        choco_pkg: None,
                        scoop_pkg: None,
                        brew_pkg: None,
                        apt_pkg: Some("scrot"),
                        dnf_pkg: Some("scrot"),
                        pacman_pkg: Some("scrot"),
                        manual_hint: "Install `scrot` via your Linux package manager.",
                    });
                }
            }
        }

        deps
    }

    fn npm_warmup_package(&self) -> Option<&'static str> {
        Some("@zavora-ai/computer-use-mcp")
    }

    fn server_spec(&self) -> DownstreamServerSpec {
        DownstreamServerSpec {
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@zavora-ai/computer-use-mcp".to_string()],
            // Cold first-run npx install pulls native NAPI + optional deps (~60-120s); cached node-cache boots in ~1.5s.
            init_timeout_ms: Some(180_000),
            prewarm: Some(true),
            ..Default::default()
        }
    }

    fn post_install_notes(
        &self,
        env: &PlatformEnv,
        _spec: &DownstreamServerSpec,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        match env.os {
            TargetOs::MacOs => {
                notes.push(
                    "macOS 14+ (Sonoma): grant Accessibility and Screen Recording permissions to your terminal / laca host in System Settings -> Privacy & Security.".to_string(),
                );
            }
            TargetOs::Linux => {
                if env.linux_session == LinuxSession::Wayland {
                    notes.push(
                        "Wayland detected: ensure the `ydotoold` daemon is running so input automation works.".to_string(),
                    );
                } else {
                    notes.push(
                        "X11 detected: run `laca` inside an active graphical desktop session with `DISPLAY` set.".to_string(),
                    );
                }
            }
            TargetOs::Windows => {
                notes.push(
                    "Windows native binary is installed automatically via npm optionalDependencies (avoid `--omit=optional` in npm config).".to_string(),
                );
            }
        }
        notes
    }
}
