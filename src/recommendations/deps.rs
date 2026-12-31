use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    Windows,
    MacOs,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSession {
    X11,
    Wayland,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformEnv {
    pub os: TargetOs,
    pub linux_session: LinuxSession,
}

impl PlatformEnv {
    pub fn detect() -> Self {
        let os = if cfg!(target_os = "windows") {
            TargetOs::Windows
        } else if cfg!(target_os = "macos") {
            TargetOs::MacOs
        } else {
            TargetOs::Linux
        };
        let linux_session = if os == TargetOs::Linux {
            detect_linux_session(
                std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
                std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
                std::env::var("DISPLAY").ok().as_deref(),
            )
        } else {
            LinuxSession::Unknown
        };
        Self { os, linux_session }
    }
}

pub fn detect_linux_session(
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    display: Option<&str>,
) -> LinuxSession {
    if let Some(st) = xdg_session_type {
        let low = st.trim().to_ascii_lowercase();
        if low == "wayland" {
            return LinuxSession::Wayland;
        }
        if low == "x11" {
            return LinuxSession::X11;
        }
    }
    if wayland_display.is_some_and(|v| !v.trim().is_empty()) {
        return LinuxSession::Wayland;
    }
    if display.is_some_and(|v| !v.trim().is_empty()) {
        return LinuxSession::X11;
    }
    LinuxSession::Unknown
}

/// Declarative prerequisite for a recommended downstream MCP server or script runtime.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DependencySpec {
    /// Requires `node` (at least `min_major.0.0`) and `npx` on `PATH`.
    NodeRuntime { min_major: u32 },
    /// Requires `python3`/`python` (at least `min_major.min_minor`) on `PATH`.
    PythonRuntime { min_major: u32, min_minor: u32 },
    /// Requires a local Google Chrome / Chromium installation (GUI install path or `PATH`).
    ChromeBrowser,
    /// Requires a native OS binary on `PATH`, with package names per supported OS package manager.
    SystemBinary {
        bin_name: &'static str,
        label: &'static str,
        winget_id: Option<&'static str>,
        choco_pkg: Option<&'static str>,
        scoop_pkg: Option<&'static str>,
        brew_pkg: Option<&'static str>,
        apt_pkg: Option<&'static str>,
        dnf_pkg: Option<&'static str>,
        pacman_pkg: Option<&'static str>,
        manual_hint: &'static str,
    },
}

impl DependencySpec {
    /// Stable deduplication key across multiple selected recommended MCPs.
    pub fn dedup_key(&self) -> String {
        match self {
            DependencySpec::NodeRuntime { .. } => "node-runtime".to_string(),
            DependencySpec::PythonRuntime { .. } => "python-runtime".to_string(),
            DependencySpec::ChromeBrowser => "chrome-browser".to_string(),
            DependencySpec::SystemBinary { bin_name, .. } => format!("bin:{bin_name}"),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            DependencySpec::NodeRuntime { min_major } => format!("Node.js >= {min_major} (+ npx)"),
            DependencySpec::PythonRuntime {
                min_major,
                min_minor,
            } => format!("Python >= {min_major}.{min_minor}"),
            DependencySpec::ChromeBrowser => "Google Chrome / Chromium browser".to_string(),
            DependencySpec::SystemBinary {
                bin_name, label, ..
            } => format!("{bin_name} ({label})"),
        }
    }

    pub fn manual_hint(&self) -> String {
        match self {
            DependencySpec::NodeRuntime { min_major } => format!(
                "Install Node.js {min_major}+ LTS from https://nodejs.org/ and restart your terminal."
            ),
            DependencySpec::PythonRuntime {
                min_major,
                min_minor,
            } => format!(
                "Install Python {min_major}.{min_minor}+ from https://www.python.org/downloads/ and restart your terminal."
            ),
            DependencySpec::ChromeBrowser => {
                "Install Google Chrome from https://www.google.com/chrome/ (Chrome 144+ recommended for --autoConnect)."
                    .to_string()
            }
            DependencySpec::SystemBinary { manual_hint, .. } => (*manual_hint).to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyCheckResult {
    Satisfied { detail: String },
    Missing { reason: String },
}

impl DependencyCheckResult {
    pub fn is_satisfied(&self) -> bool {
        matches!(self, DependencyCheckResult::Satisfied { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallCommand {
    pub program: String,
    pub args: Vec<String>,
    pub package_manager: &'static str,
}

impl InstallCommand {
    pub fn display(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Winget,
    Choco,
    Scoop,
    Brew,
    Apt,
    Dnf,
    Pacman,
}

impl PackageManager {
    pub fn name(&self) -> &'static str {
        match self {
            PackageManager::Winget => "winget",
            PackageManager::Choco => "choco",
            PackageManager::Scoop => "scoop",
            PackageManager::Brew => "brew",
            PackageManager::Apt => "apt-get",
            PackageManager::Dnf => "dnf",
            PackageManager::Pacman => "pacman",
        }
    }
}

pub fn detect_available_package_managers(os: TargetOs) -> Vec<PackageManager> {
    let candidates: &[(&str, PackageManager)] = match os {
        TargetOs::Windows => &[
            ("winget", PackageManager::Winget),
            ("choco", PackageManager::Choco),
            ("scoop", PackageManager::Scoop),
        ],
        TargetOs::MacOs => &[("brew", PackageManager::Brew)],
        TargetOs::Linux => &[
            ("apt-get", PackageManager::Apt),
            ("dnf", PackageManager::Dnf),
            ("pacman", PackageManager::Pacman),
        ],
    };
    candidates
        .iter()
        .filter(|(bin, _)| find_in_path(bin).is_some())
        .map(|(_, pm)| *pm)
        .collect()
}

pub fn parse_node_major(version_output: &str) -> Option<u32> {
    let trimmed = version_output.trim().trim_start_matches(['v', 'V']);
    let major_str = trimmed.split('.').next()?;
    major_str.parse::<u32>().ok()
}

pub fn parse_python_version(version_output: &str) -> Option<(u32, u32)> {
    // Handles "Python 3.12.4", "Python 3.10.11\r\n", or bare "3.11.8".
    let trimmed = version_output.trim();
    let token = trimmed
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts
        .next()?
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse::<u32>()
        .ok()?;
    Some((major, minor))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonRuntimeInfo {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
    pub version: String,
    pub major: u32,
    pub minor: u32,
}

/// Locate a working Node.js runtime meeting `>= min_major`.
pub fn find_node_runtime(min_major: u32) -> Option<(PathBuf, String)> {
    let node_path = find_in_path("node")?;
    let out = Command::new(&node_path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ver_raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let major = parse_node_major(&ver_raw)?;
    if major < min_major {
        return None;
    }
    Some((node_path, ver_raw))
}

/// Locate a working Python runtime meeting `>= min_major.min_minor`.
/// Safely skips broken Windows Store `WindowsApps` aliases that return non-zero or empty output.
pub fn find_python_runtime(min_major: u32, min_minor: u32) -> Option<PythonRuntimeInfo> {
    let mut candidates: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for bin in ["python3", "python"] {
        if let Some(p) = find_in_path(bin) {
            candidates.push((p, Vec::new()));
        }
    }
    #[cfg(windows)]
    {
        if let Some(py_launcher) = find_in_path("py") {
            candidates.push((py_launcher, vec!["-3".to_string()]));
        }
        // Check standard per-user & machine install paths in case winget installed Python before PATH reload.
        let mut roots = Vec::new();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Programs").join("Python"));
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            roots.push(PathBuf::from(pf));
        }
        for root in roots {
            if let Ok(entries) = std::fs::read_dir(&root) {
                let mut py_dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_dir()
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.to_ascii_lowercase().starts_with("python3"))
                    })
                    .collect();
                py_dirs.sort();
                py_dirs.reverse();
                for dir in py_dirs {
                    let exe = dir.join("python.exe");
                    if exe.is_file() && !candidates.iter().any(|(c, _)| c == &exe) {
                        candidates.push((exe, Vec::new()));
                    }
                }
            }
        }
    }

    for (prog, prefix_args) in candidates {
        let mut cmd = Command::new(&prog);
        cmd.args(&prefix_args).arg("--version").stdin(Stdio::null());
        let Ok(out) = cmd.output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let combined = format!(
            "{} {}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        let ver_str = combined.trim().to_string();
        if let Some((maj, min)) = parse_python_version(&ver_str)
            && (maj > min_major || (maj == min_major && min >= min_minor))
        {
            return Some(PythonRuntimeInfo {
                program: prog,
                prefix_args,
                version: ver_str,
                major: maj,
                minor: min,
            });
        }
    }
    None
}

pub fn find_in_dirs(bin: &str, dirs: &[PathBuf], pathext_exts: &[String]) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.is_absolute() && p.is_file() {
        return Some(p.to_path_buf());
    }
    let has_ext = p.extension().is_some();

    for dir in dirs {
        // When PATHEXT extensions are provided (Windows), check executable extensions (.exe/.cmd/.bat)
        // BEFORE extensionless files so we pick `npm.cmd` / `npx.cmd` instead of POSIX shell shims
        // (`C:\Program Files\nodejs\npm`) that fail with Win32 os error 193.
        if !has_ext && !pathext_exts.is_empty() {
            for ext in pathext_exts {
                let candidate = dir.join(format!("{bin}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        let direct = dir.join(bin);
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.is_absolute() && p.is_file() {
        return Some(p.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path_env).collect();

    // After installing Node.js on Windows via winget/choco, %ProgramFiles%\nodejs may exist before PATH reloads.
    #[cfg(windows)]
    {
        if let Ok(pf) = std::env::var("ProgramFiles") {
            let node_dir = PathBuf::from(pf).join("nodejs");
            if node_dir.is_dir() && !dirs.iter().any(|d| d == &node_dir) {
                dirs.push(node_dir);
            }
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let scoop_shims = PathBuf::from(local).join("scoop").join("shims");
            if scoop_shims.is_dir() && !dirs.iter().any(|d| d == &scoop_shims) {
                dirs.push(scoop_shims);
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let scoop_shims = PathBuf::from(profile).join("scoop").join("shims");
            if scoop_shims.is_dir() && !dirs.iter().any(|d| d == &scoop_shims) {
                dirs.push(scoop_shims);
            }
        }
    }

    #[cfg(windows)]
    let exts: Vec<String> = {
        let pathext = std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        let mut list: Vec<String> = pathext
            .split(';')
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        if list.is_empty() {
            list = vec![".exe".into(), ".cmd".into(), ".bat".into()];
        }
        list
    };
    #[cfg(not(windows))]
    let exts: Vec<String> = Vec::new();

    find_in_dirs(bin, &dirs, &exts)
}

/// Pure, testable Chrome/Chromium locator checking explicit install paths first, then `PATH` directories.
pub fn find_chrome_browser_in(
    os: TargetOs,
    path_dirs: &[PathBuf],
    pathext_exts: &[String],
    candidate_files: &[PathBuf],
) -> Option<PathBuf> {
    for cand in candidate_files {
        if cand.is_file() {
            return Some(cand.clone());
        }
    }
    let path_bins: &[&str] = match os {
        TargetOs::Windows => &["chrome", "google-chrome"],
        TargetOs::MacOs => &["google-chrome", "chromium"],
        TargetOs::Linux => &[
            "google-chrome",
            "google-chrome-stable",
            "google-chrome-beta",
            "google-chrome-unstable",
            "chromium",
            "chromium-browser",
        ],
    };
    for bin in path_bins {
        if let Some(found) = find_in_dirs(bin, path_dirs, pathext_exts) {
            return Some(found);
        }
    }
    None
}

/// Locate an installed Google Chrome (Stable/Beta/Dev/Canary) or Chromium binary on this host.
pub fn find_chrome_browser(os: TargetOs) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    match os {
        TargetOs::Windows => {
            let mut roots: Vec<PathBuf> = Vec::new();
            for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
                if let Some(val) = std::env::var_os(var)
                    && !val.is_empty()
                {
                    let p = PathBuf::from(val);
                    if !roots.iter().any(|r| r == &p) {
                        roots.push(p);
                    }
                }
            }
            for fallback in [r"C:\Program Files", r"C:\Program Files (x86)"] {
                let p = PathBuf::from(fallback);
                if !roots.iter().any(|r| r == &p) {
                    roots.push(p);
                }
            }
            let rels = [
                r"Google\Chrome\Application\chrome.exe",
                r"Google\Chrome Beta\Application\chrome.exe",
                r"Google\Chrome Dev\Application\chrome.exe",
                r"Google\Chrome SxS\Application\chrome.exe",
            ];
            for root in roots {
                for rel in rels {
                    candidates.push(root.join(rel));
                }
            }
        }
        TargetOs::MacOs => {
            let mut app_roots = vec![PathBuf::from("/Applications")];
            if let Some(home) = std::env::var_os("HOME") {
                app_roots.push(PathBuf::from(home).join("Applications"));
            }
            let rels = [
                "Google Chrome.app/Contents/MacOS/Google Chrome",
                "Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta",
                "Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev",
                "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            ];
            for root in app_roots {
                for rel in rels {
                    candidates.push(root.join(rel));
                }
            }
        }
        TargetOs::Linux => {
            for p in [
                "/usr/bin/google-chrome",
                "/usr/bin/google-chrome-stable",
                "/usr/bin/google-chrome-beta",
                "/usr/bin/google-chrome-unstable",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
                "/snap/bin/chromium",
            ] {
                candidates.push(PathBuf::from(p));
            }
        }
    }

    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let pathext_exts: Vec<String> = if os == TargetOs::Windows {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|e| !e.trim().is_empty())
            .map(|e| e.trim().to_ascii_lowercase())
            .collect()
    } else {
        Vec::new()
    };

    find_chrome_browser_in(os, &path_dirs, &pathext_exts, &candidates)
}

pub fn check_dependency(spec: &DependencySpec) -> DependencyCheckResult {
    match spec {
        DependencySpec::NodeRuntime { min_major } => {
            let Some(node_path) = find_in_path("node") else {
                return DependencyCheckResult::Missing {
                    reason: format!("`node` not found on PATH (requires Node.js >= {min_major})"),
                };
            };
            let output = Command::new(&node_path)
                .arg("--version")
                .stdin(Stdio::null())
                .output();
            let Ok(out) = output else {
                return DependencyCheckResult::Missing {
                    reason: "failed to execute `node --version`".to_string(),
                };
            };
            if !out.status.success() {
                return DependencyCheckResult::Missing {
                    reason: "`node --version` exited with error".to_string(),
                };
            }
            let ver_raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let Some(major) = parse_node_major(&ver_raw) else {
                return DependencyCheckResult::Missing {
                    reason: format!("could not parse Node.js version '{ver_raw}'"),
                };
            };
            if major < *min_major {
                return DependencyCheckResult::Missing {
                    reason: format!("found Node.js {ver_raw}, but >= v{min_major} is required"),
                };
            }
            if find_in_path("npx").is_none() {
                return DependencyCheckResult::Missing {
                    reason: format!(
                        "found Node.js {ver_raw}, but `npx` was not found on PATH"
                    ),
                };
            }
            DependencyCheckResult::Satisfied {
                detail: format!("Node.js {ver_raw} + npx"),
            }
        }
        DependencySpec::PythonRuntime {
            min_major,
            min_minor,
        } => match find_python_runtime(*min_major, *min_minor) {
            Some(info) => DependencyCheckResult::Satisfied {
                detail: format!("{} ({})", info.version, info.program.display()),
            },
            None => DependencyCheckResult::Missing {
                reason: format!(
                    "working `python3`/`python` >= {min_major}.{min_minor} not found on PATH"
                ),
            },
        },
        DependencySpec::ChromeBrowser => match find_chrome_browser(PlatformEnv::detect().os) {
            Some(path) => DependencyCheckResult::Satisfied {
                detail: path.display().to_string(),
            },
            None => DependencyCheckResult::Missing {
                reason: "Google Chrome / Chromium was not found on this machine".to_string(),
            },
        },
        DependencySpec::SystemBinary { bin_name, .. } => match find_in_path(bin_name) {
            Some(path) => DependencyCheckResult::Satisfied {
                detail: path.display().to_string(),
            },
            None => DependencyCheckResult::Missing {
                reason: format!("`{bin_name}` not found on PATH"),
            },
        },
    }
}

fn needs_sudo_on_unix() -> bool {
    #[cfg(unix)]
    {
        std::env::var("EUID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .map(|id| id != 0)
            .unwrap_or_else(|| {
                Command::new("id")
                    .arg("-u")
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok())
                    .map(|id| id != 0)
                    .unwrap_or(true)
            })
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Build an OS package-manager install command for `spec` using the first compatible detected manager.
pub fn plan_install_command(
    spec: &DependencySpec,
    available_pms: &[PackageManager],
    use_sudo: bool,
) -> Option<InstallCommand> {
    match spec {
        DependencySpec::NodeRuntime { .. } => {
            let pm = available_pms.first()?;
            match pm {
                PackageManager::Winget => Some(InstallCommand {
                    program: "winget".to_string(),
                    args: vec![
                        "install".into(),
                        "--id".into(),
                        "OpenJS.NodeJS.LTS".into(),
                        "-e".into(),
                        "--accept-package-agreements".into(),
                        "--accept-source-agreements".into(),
                    ],
                    package_manager: pm.name(),
                }),
                PackageManager::Choco => Some(InstallCommand {
                    program: "choco".to_string(),
                    args: vec!["install".into(), "nodejs-lts".into(), "-y".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Scoop => Some(InstallCommand {
                    program: "scoop".to_string(),
                    args: vec!["install".into(), "nodejs-lts".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Brew => Some(InstallCommand {
                    program: "brew".to_string(),
                    args: vec!["install".into(), "node".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Apt => Some(wrap_sudo(
                    use_sudo,
                    "apt-get",
                    vec!["install".into(), "-y".into(), "nodejs".into(), "npm".into()],
                    pm.name(),
                )),
                PackageManager::Dnf => Some(wrap_sudo(
                    use_sudo,
                    "dnf",
                    vec!["install".into(), "-y".into(), "nodejs".into(), "npm".into()],
                    pm.name(),
                )),
                PackageManager::Pacman => Some(wrap_sudo(
                    use_sudo,
                    "pacman",
                    vec![
                        "-S".into(),
                        "--noconfirm".into(),
                        "--needed".into(),
                        "nodejs".into(),
                        "npm".into(),
                    ],
                    pm.name(),
                )),
            }
        }
        DependencySpec::PythonRuntime { .. } => {
            let pm = available_pms.first()?;
            match pm {
                PackageManager::Winget => Some(InstallCommand {
                    program: "winget".to_string(),
                    args: vec![
                        "install".into(),
                        "--id".into(),
                        "Python.Python.3.12".into(),
                        "-e".into(),
                        "--accept-package-agreements".into(),
                        "--accept-source-agreements".into(),
                    ],
                    package_manager: pm.name(),
                }),
                PackageManager::Choco => Some(InstallCommand {
                    program: "choco".to_string(),
                    args: vec!["install".into(), "python312".into(), "-y".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Scoop => Some(InstallCommand {
                    program: "scoop".to_string(),
                    args: vec!["install".into(), "python".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Brew => Some(InstallCommand {
                    program: "brew".to_string(),
                    args: vec!["install".into(), "python@3.12".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Apt => Some(wrap_sudo(
                    use_sudo,
                    "apt-get",
                    vec!["install".into(), "-y".into(), "python3".into()],
                    pm.name(),
                )),
                PackageManager::Dnf => Some(wrap_sudo(
                    use_sudo,
                    "dnf",
                    vec!["install".into(), "-y".into(), "python3".into()],
                    pm.name(),
                )),
                PackageManager::Pacman => Some(wrap_sudo(
                    use_sudo,
                    "pacman",
                    vec![
                        "-S".into(),
                        "--noconfirm".into(),
                        "--needed".into(),
                        "python".into(),
                    ],
                    pm.name(),
                )),
            }
        }
        DependencySpec::ChromeBrowser => {
            let pm = available_pms.first()?;
            match pm {
                PackageManager::Winget => Some(InstallCommand {
                    program: "winget".to_string(),
                    args: vec![
                        "install".into(),
                        "--id".into(),
                        "Google.Chrome".into(),
                        "-e".into(),
                        "--accept-package-agreements".into(),
                        "--accept-source-agreements".into(),
                    ],
                    package_manager: pm.name(),
                }),
                PackageManager::Choco => Some(InstallCommand {
                    program: "choco".to_string(),
                    args: vec!["install".into(), "googlechrome".into(), "-y".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Scoop => Some(InstallCommand {
                    program: "scoop".to_string(),
                    args: vec!["install".into(), "googlechrome".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Brew => Some(InstallCommand {
                    program: "brew".to_string(),
                    args: vec!["install".into(), "--cask".into(), "google-chrome".into()],
                    package_manager: pm.name(),
                }),
                PackageManager::Apt => Some(wrap_sudo(
                    use_sudo,
                    "apt-get",
                    vec!["install".into(), "-y".into(), "chromium".into()],
                    pm.name(),
                )),
                PackageManager::Dnf => Some(wrap_sudo(
                    use_sudo,
                    "dnf",
                    vec!["install".into(), "-y".into(), "chromium".into()],
                    pm.name(),
                )),
                PackageManager::Pacman => Some(wrap_sudo(
                    use_sudo,
                    "pacman",
                    vec![
                        "-S".into(),
                        "--noconfirm".into(),
                        "--needed".into(),
                        "chromium".into(),
                    ],
                    pm.name(),
                )),
            }
        }
        DependencySpec::SystemBinary {
            winget_id,
            choco_pkg,
            scoop_pkg,
            brew_pkg,
            apt_pkg,
            dnf_pkg,
            pacman_pkg,
            ..
        } => {
            for pm in available_pms {
                match pm {
                    PackageManager::Winget if winget_id.is_some() => {
                        return Some(InstallCommand {
                            program: "winget".to_string(),
                            args: vec![
                                "install".into(),
                                "--id".into(),
                                winget_id.unwrap().into(),
                                "-e".into(),
                                "--accept-package-agreements".into(),
                                "--accept-source-agreements".into(),
                            ],
                            package_manager: pm.name(),
                        });
                    }
                    PackageManager::Choco if choco_pkg.is_some() => {
                        return Some(InstallCommand {
                            program: "choco".to_string(),
                            args: vec!["install".into(), choco_pkg.unwrap().into(), "-y".into()],
                            package_manager: pm.name(),
                        });
                    }
                    PackageManager::Scoop if scoop_pkg.is_some() => {
                        return Some(InstallCommand {
                            program: "scoop".to_string(),
                            args: vec!["install".into(), scoop_pkg.unwrap().into()],
                            package_manager: pm.name(),
                        });
                    }
                    PackageManager::Brew if brew_pkg.is_some() => {
                        return Some(InstallCommand {
                            program: "brew".to_string(),
                            args: vec!["install".into(), brew_pkg.unwrap().into()],
                            package_manager: pm.name(),
                        });
                    }
                    PackageManager::Apt if apt_pkg.is_some() => {
                        return Some(wrap_sudo(
                            use_sudo,
                            "apt-get",
                            vec!["install".into(), "-y".into(), apt_pkg.unwrap().into()],
                            pm.name(),
                        ));
                    }
                    PackageManager::Dnf if dnf_pkg.is_some() => {
                        return Some(wrap_sudo(
                            use_sudo,
                            "dnf",
                            vec!["install".into(), "-y".into(), dnf_pkg.unwrap().into()],
                            pm.name(),
                        ));
                    }
                    PackageManager::Pacman if pacman_pkg.is_some() => {
                        return Some(wrap_sudo(
                            use_sudo,
                            "pacman",
                            vec![
                                "-S".into(),
                                "--noconfirm".into(),
                                "--needed".into(),
                                pacman_pkg.unwrap().into(),
                            ],
                            pm.name(),
                        ));
                    }
                    _ => {}
                }
            }
            None
        }
    }
}

fn wrap_sudo(
    use_sudo: bool,
    program: &str,
    mut args: Vec<String>,
    pm_name: &'static str,
) -> InstallCommand {
    if use_sudo && find_in_path("sudo").is_some() {
        let mut sudo_args = vec![program.to_string()];
        sudo_args.append(&mut args);
        InstallCommand {
            program: "sudo".to_string(),
            args: sudo_args,
            package_manager: pm_name,
        }
    } else {
        InstallCommand {
            program: program.to_string(),
            args,
            package_manager: pm_name,
        }
    }
}

pub fn plan_install_command_for_host(
    spec: &DependencySpec,
    os: TargetOs,
) -> Option<InstallCommand> {
    let pms = detect_available_package_managers(os);
    let use_sudo = os == TargetOs::Linux && needs_sudo_on_unix();
    plan_install_command(spec, &pms, use_sudo)
}

pub async fn run_install_command(cmd: &InstallCommand) -> Result<()> {
    let program = cmd.program.clone();
    let args = cmd.args.clone();
    let display = cmd.display();
    let status = tokio::task::spawn_blocking(move || {
        let mut c = build_shell_aware_command(&program, &args);
        c.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
    })
    .await
    .context("install command task panicked")?
    .with_context(|| format!("failed to launch `{display}`"))?;

    if !status.success() {
        bail!("command `{display}` exited with status {status}");
    }
    Ok(())
}

/// Locate `npm-cli.js` next to `node` or `npm` so we can execute npm directly via `node`
/// without going through `cmd.exe /C` on Windows (avoids `Program Files` quoting pitfalls).
fn find_npm_cli_js(node_bin: &Path, npm_bin: Option<&Path>) -> Option<PathBuf> {
    let mut candidate_dirs = Vec::new();
    if let Some(dir) = node_bin.parent() {
        candidate_dirs.push(dir.to_path_buf());
    }
    if let Some(dir) = npm_bin.and_then(|p| p.parent())
        && !candidate_dirs.iter().any(|d| d == dir)
    {
        candidate_dirs.push(dir.to_path_buf());
    }
    for dir in candidate_dirs {
        let rels = [
            dir.join("node_modules").join("npm").join("bin").join("npm-cli.js"),
            dir.join("..").join("lib").join("node_modules").join("npm").join("bin").join("npm-cli.js"),
        ];
        for cand in rels {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Pre-cache an npm package (including its native `optionalDependencies`) into the local `_npx` cache
/// without launching the MCP stdio server (runs `node -e "process.exit(0)"` under `npm exec`).
/// Returns the verified `node-cache` resolution detail when `DownstreamMcpHub` can launch it directly.
pub async fn prewarm_npm_package(package: &str) -> Result<Option<String>> {
    let node_bin = find_in_path("node");
    let npm_bin = find_in_path("npm");
    if node_bin.is_none() && npm_bin.is_none() {
        bail!("`npm` / `node` not found on PATH; restart your terminal if Node.js was just installed");
    }

    let npm_args = vec![
        "exec".to_string(),
        "--yes".to_string(),
        format!("--package={package}"),
        "--".to_string(),
        "node".to_string(),
        "-e".to_string(),
        "process.exit(0)".to_string(),
    ];
    let pkg = package.to_string();

    let status = tokio::task::spawn_blocking(move || {
        let mut c = if let Some(ref node) = node_bin
            && let Some(npm_cli) = find_npm_cli_js(node, npm_bin.as_deref())
        {
            let mut cmd = Command::new(node);
            cmd.arg(npm_cli).args(&npm_args);
            cmd
        } else {
            let npm = npm_bin
                .as_ref()
                .context("`npm` not found on PATH")?;
            build_shell_aware_command(&npm.display().to_string(), &npm_args)
        };
        c.stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .with_context(|| format!("failed to launch npm pre-cache for '{pkg}'"))
    })
    .await
    .context("npm pre-cache task panicked")??;

    if !status.success() {
        bail!("npm pre-cache for '{package}' exited with status {status}");
    }

    // Verify the cached package resolves directly via `DownstreamMcpHub`'s `node-cache` fast-path.
    let probe_spec = crate::config::DownstreamServerSpec {
        command: Some("npx".to_string()),
        args: vec!["-y".to_string(), package.to_string()],
        ..Default::default()
    };
    if let Ok(resolved) = crate::mcp::downstream::resolve_stdio_launch(&probe_spec, true)
        && resolved.launch_mode == "node-cache"
    {
        return Ok(Some(resolved.detail));
    }
    Ok(None)
}

fn build_shell_aware_command(program: &str, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        let low = program.to_ascii_lowercase();
        if low.ends_with(".cmd") || low.ends_with(".bat") {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(program).args(args);
            return c;
        }
    }
    let mut c = Command::new(program);
    c.args(args);
    c
}
