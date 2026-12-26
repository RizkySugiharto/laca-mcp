use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use clap::ValueEnum;
use console::style;
use dialoguer::{Confirm, theme::ColorfulTheme};
use flate2::read::GzDecoder;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;
use tar::Archive;

pub const DEFAULT_REPO: &str = "RizkySugiharto/laca-mcp";
pub const UPDATE_CACHE_FILE: &str = "update_check.json";
pub const UPDATE_CACHE_TTL_HOURS: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateSource {
    Auto,
    Github,
    Npm,
    Cargo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallChannel {
    Standalone,
    NpmCache,
    CargoBin,
    LocalBuild,
}

impl InstallChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Standalone => "standalone binary (GitHub Releases)",
            Self::NpmCache => "npm launcher cache (laca-mcp)",
            Self::CargoBin => "cargo install (.cargo/bin)",
            Self::LocalBuild => "local Cargo build (target/)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckCache {
    pub last_checked_at: DateTime<Utc>,
    pub latest_version: String,
    pub release_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub last_checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub target_version: Option<String>,
    pub yes: bool,
    pub source: UpdateSource,
    pub repo: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
}

/// Normalize a version string by stripping an optional leading `v`/`V` and surrounding whitespace.
pub fn normalize_version(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
        .to_string()
}

fn parse_stable_semver(raw: &str) -> Option<SemVer> {
    let clean = normalize_version(raw);
    if clean.is_empty() || clean.contains('-') || clean.contains('+') {
        return None;
    }
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_stable_semver(current), parse_stable_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Detect how the currently running `laca` executable was installed.
pub fn detect_install_channel(exe_path: &Path) -> InstallChannel {
    let comps: Vec<String> = exe_path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();

    // npm launcher caches under:
    //   Windows: %LOCALAPPDATA%\laca\bin\<version>\laca.exe
    //   Unix:    ~/.cache/laca/bin/<version>/laca
    for win in comps.windows(4) {
        if win[0] == "laca" && win[1] == "bin" && parse_stable_semver(&win[2]).is_some() {
            return InstallChannel::NpmCache;
        }
    }

    // Cargo install lives in ~/.cargo/bin/laca(.exe)
    if comps.windows(2).any(|w| w[0] == ".cargo" && w[1] == "bin") {
        return InstallChannel::CargoBin;
    }

    // Local Cargo source build (target/release/laca(.exe) or target/debug/laca(.exe))
    if comps
        .windows(3)
        .any(|w| w[0] == "target" && (w[1] == "release" || w[1] == "debug"))
    {
        return InstallChannel::LocalBuild;
    }

    InstallChannel::Standalone
}

pub fn update_check_opt_out(config_enabled: bool) -> bool {
    if !config_enabled {
        return true;
    }
    matches!(
        std::env::var("LACA_NO_UPDATE_CHECK")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_CACHE_FILE)
}

/// Read cached update info from `<data_dir>/update_check.json` without making network requests.
pub fn load_cached_update_info(data_dir: &Path) -> Option<UpdateInfo> {
    let raw = std::fs::read_to_string(cache_path(data_dir)).ok()?;
    let cache: UpdateCheckCache = serde_json::from_str(&raw).ok()?;
    let current = env!("CARGO_PKG_VERSION").to_string();
    let latest = normalize_version(&cache.latest_version);
    let update_available = is_newer_version(&current, &latest);
    Some(UpdateInfo {
        current_version: current,
        latest_version: latest,
        update_available,
        release_url: cache.release_url,
        last_checked_at: cache.last_checked_at,
    })
}

fn save_cache(data_dir: &Path, cache: &UpdateCheckCache) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = cache_path(data_dir);
    let tmp = data_dir.join(format!("{UPDATE_CACHE_FILE}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(cache)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn cache_is_fresh(data_dir: &Path, ttl: Duration) -> bool {
    let Ok(raw) = std::fs::read_to_string(cache_path(data_dir)) else {
        return false;
    };
    let Ok(cache) = serde_json::from_str::<UpdateCheckCache>(&raw) else {
        return false;
    };
    Utc::now().signed_duration_since(cache.last_checked_at) < ttl
}

/// Spawn a non-blocking passive update check on `laca start`.
/// Respects `[update] check_on_startup`, `LACA_NO_UPDATE_CHECK=1`, and a 24h TTL cache.
pub fn spawn_passive_update_check(data_dir: PathBuf, repo: String, config_enabled: bool) {
    if update_check_opt_out(config_enabled) {
        return;
    }
    if cache_is_fresh(&data_dir, Duration::hours(UPDATE_CACHE_TTL_HOURS)) {
        return;
    }
    tokio::spawn(async move {
        let client = match Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .user_agent(format!("laca/{}", env!("CARGO_PKG_VERSION")))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        if let Ok(rel) = fetch_github_release(&client, &repo, None).await {
            let latest = normalize_version(&rel.tag_name);
            if parse_stable_semver(&latest).is_some() {
                let cache = UpdateCheckCache {
                    last_checked_at: Utc::now(),
                    latest_version: latest,
                    release_url: rel.html_url,
                };
                let _ = save_cache(&data_dir, &cache);
            }
        }
    });
}

/// Best-effort cleanup of stale Windows rename-aside `.old` executables created by prior updates.
pub fn cleanup_old_binaries() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Some(stem) = exe.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let prefix = format!("{stem}.old");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == prefix || name.starts_with(&format!("{stem}.old.")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

pub fn platform_target() -> Result<(&'static str, &'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("x86_64-pc-windows-msvc", "zip", "laca.exe")),
        ("windows", "aarch64") => Ok(("aarch64-pc-windows-msvc", "zip", "laca.exe")),
        ("macos", "aarch64") => Ok(("aarch64-apple-darwin", "tar.gz", "laca")),
        ("macos", "x86_64") => Ok(("x86_64-apple-darwin", "tar.gz", "laca")),
        ("linux", "x86_64") => Ok(("x86_64-unknown-linux-gnu", "tar.gz", "laca")),
        ("linux", "aarch64") => Ok(("aarch64-unknown-linux-gnu", "tar.gz", "laca")),
        (os, arch) => bail!("unsupported platform for prebuilt laca binary: {os}/{arch}"),
    }
}

async fn fetch_github_release(
    client: &Client,
    repo: &str,
    tag: Option<&str>,
) -> Result<GithubRelease> {
    let url = match tag {
        Some(t) => {
            let normalized = format!("v{}", normalize_version(t));
            format!("https://api.github.com/repos/{repo}/releases/tags/{normalized}")
        }
        None => format!("https://api.github.com/repos/{repo}/releases/latest"),
    };
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("failed querying GitHub Releases API ({url})"))?;
    if !resp.status().is_success() {
        bail!(
            "GitHub Releases API returned HTTP {} for {}",
            resp.status(),
            url
        );
    }
    let rel: GithubRelease = resp
        .json()
        .await
        .context("failed parsing GitHub Releases API response")?;
    if tag.is_none() && (rel.draft || rel.prerelease) {
        bail!("latest GitHub release ({}) is a draft or prerelease", rel.tag_name);
    }
    Ok(rel)
}

/// Verify `data` SHA-256 checksum against the contents of `SHA256SUMS.txt`.
pub fn verify_sha256_sums(data: &[u8], asset_name: &str, sums_text: &str) -> Result<()> {
    let line = sums_text
        .lines()
        .map(str::trim)
        .find(|l| l.ends_with(&format!(" {asset_name}")) || l.ends_with(&format!("*{asset_name}")))
        .with_context(|| format!("checksum entry for {asset_name} not found in SHA256SUMS.txt"))?;
    let expected = line
        .split_whitespace()
        .next()
        .context("malformed SHA256SUMS.txt line")?
        .to_ascii_lowercase();
    let actual = hex::encode(Sha256::digest(data));
    if actual != expected {
        bail!("SHA-256 mismatch for {asset_name}: expected {expected}, got {actual}");
    }
    Ok(())
}

fn confirm_action(prompt: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        bail!("non-interactive terminal detected; re-run with `--yes` to proceed");
    }
    let ok = Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt(prompt)
        .default(true)
        .interact()?;
    Ok(ok)
}

fn extract_archive(archive_path: &Path, dest_dir: &Path, ext: &str) -> Result<()> {
    if ext == "tar.gz" {
        let file = std::fs::File::open(archive_path)?;
        let gz = GzDecoder::new(file);
        let mut archive = Archive::new(gz);
        archive
            .unpack(dest_dir)
            .context("failed extracting tar.gz release archive")?;
        Ok(())
    } else if ext == "zip" {
        let arch_esc = archive_path.to_string_lossy().replace('\'', "''");
        let dest_esc = dest_dir.to_string_lossy().replace('\'', "''");
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{arch_esc}' -DestinationPath '{dest_esc}' -Force"
                ),
            ])
            .status()
            .context("failed running powershell.exe Expand-Archive")?;
        if !status.success() {
            bail!("Expand-Archive failed with exit status {status}");
        }
        Ok(())
    } else {
        bail!("unsupported archive extension: {ext}");
    }
}

fn smoke_check_binary(bin_path: &Path, expected_version: &str) -> Result<()> {
    let out = Command::new(bin_path)
        .arg("--version")
        .output()
        .with_context(|| format!("failed running smoke check on {}", bin_path.display()))?;
    if !out.status.success() {
        bail!("staged binary `--version` failed with status {}", out.status);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let clean_expected = normalize_version(expected_version);
    if !stdout.contains("laca") && !stdout.contains(&clean_expected) {
        bail!(
            "staged binary `--version` returned unexpected output: {}",
            stdout.trim()
        );
    }
    Ok(())
}

/// Atomically swap `staged` into `target`. On Windows, renames the active executable aside to `.old`
/// so self-update succeeds even when the binary is running.
pub fn replace_executable(staged: &Path, target: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(staged, target).with_context(|| {
            format!(
                "failed replacing executable at {} (check permissions)",
                target.display()
            )
        })?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let backup_primary = target.with_file_name(format!(
            "{}.old",
            target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "laca.exe".into())
        ));
        let backup = if backup_primary.exists() {
            if std::fs::remove_file(&backup_primary).is_ok() {
                backup_primary
            } else {
                target.with_file_name(format!(
                    "{}.old.{}",
                    target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "laca.exe".into()),
                    std::process::id()
                ))
            }
        } else {
            backup_primary
        };

        std::fs::rename(target, &backup).with_context(|| {
            format!(
                "failed moving current executable aside in {} (check permissions)",
                target.parent().unwrap_or(target).display()
            )
        })?;
        if let Err(err) = std::fs::rename(staged, target) {
            let _ = std::fs::rename(&backup, target);
            return Err(err).with_context(|| {
                format!(
                    "failed moving new executable into {} (rolled back previous binary)",
                    target.parent().unwrap_or(target).display()
                )
            });
        }
        let _ = std::fs::remove_file(&backup);
        Ok(())
    }
}

fn is_npm_global_installed() -> bool {
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    Command::new(npm)
        .args(["list", "-g", "laca-mcp", "--depth=0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_npm_update(version: &str, yes: bool) -> Result<()> {
    let pkg = format!("laca-mcp@{version}");
    if !is_npm_global_installed() {
        println!(
            "Detected transient `npx` / local npm cache launcher. Run:\n  {}",
            style(format!("npx --yes {pkg}")).cyan().bold()
        );
        return Ok(());
    }
    if !confirm_action(&format!("Run `npm install -g {pkg}`?"), yes)? {
        println!("Update cancelled.");
        return Ok(());
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let status = Command::new(npm)
        .args(["install", "-g", &pkg])
        .status()
        .context("failed executing npm")?;
    if !status.success() {
        bail!("`npm install -g {pkg}` failed with status {status}");
    }
    println!(
        "{} Updated global npm package to {}.",
        style("✔").green().bold(),
        style(&pkg).bold()
    );
    Ok(())
}

fn run_cargo_update(repo: &str, tag: &str, yes: bool) -> Result<()> {
    let git_url = format!("https://github.com/{repo}.git");
    let cmd_preview = format!("cargo install --git {git_url} --tag {tag} --force");
    if !confirm_action(&format!("Run `{cmd_preview}`?"), yes)? {
        println!("Update cancelled.");
        return Ok(());
    }
    let status = Command::new("cargo")
        .args(["install", "--git", &git_url, "--tag", tag, "--force"])
        .status()
        .context("failed executing cargo")?;
    if !status.success() {
        bail!("`{cmd_preview}` failed with status {status}");
    }
    println!(
        "{} Updated laca via Cargo to {}.",
        style("✔").green().bold(),
        style(tag).bold()
    );
    Ok(())
}

pub async fn run_update_command(data_dir: &Path, opts: UpdateOptions) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let current_exe =
        std::env::current_exe().context("failed determining current executable path")?;
    let canonical_exe = dunce::canonicalize(&current_exe).unwrap_or(current_exe);
    let channel = detect_install_channel(&canonical_exe);

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent(format!("laca/{current}"))
        .build()
        .context("failed constructing HTTP client")?;

    let release = fetch_github_release(&client, &opts.repo, opts.target_version.as_deref()).await?;
    let target_ver = normalize_version(&release.tag_name);
    let tag = format!("v{target_ver}");

    // Refresh passive update cache when checking latest stable.
    if opts.target_version.is_none() && parse_stable_semver(&target_ver).is_some() {
        let _ = save_cache(
            data_dir,
            &UpdateCheckCache {
                last_checked_at: Utc::now(),
                latest_version: target_ver.clone(),
                release_url: release.html_url.clone(),
            },
        );
    }

    let newer = is_newer_version(current, &target_ver);
    let same = normalize_version(current) == target_ver;

    println!("Current version: v{}", normalize_version(current));
    println!(
        "Target version:  {tag}{}",
        if opts.target_version.is_none() {
            " (latest stable)"
        } else {
            ""
        }
    );
    println!("Install channel: {}", channel.label());
    println!("Release notes:   {}", release.html_url);

    if opts.check_only {
        if newer {
            println!(
                "\n{} Update available: v{} -> {tag}. Run `laca update` to install.",
                style("•").cyan().bold(),
                normalize_version(current)
            );
        } else if same {
            println!("\n{} Already up to date.", style("✔").green().bold());
        } else {
            println!(
                "\n{} Installed version (v{}) is ahead of {tag}.",
                style("•").yellow().bold(),
                normalize_version(current)
            );
        }
        return Ok(());
    }

    if same && opts.target_version.is_none() {
        println!("\n{} Already on the latest stable version ({tag}).", style("✔").green().bold());
        return Ok(());
    }

    if let Some(ref body) = release.body {
        let preview: Vec<&str> = body.lines().take(6).collect();
        if !preview.is_empty() {
            println!("\nRelease summary:");
            for line in preview {
                println!("  {line}");
            }
        }
    }

    let effective_source = match opts.source {
        UpdateSource::Auto => match channel {
            InstallChannel::Standalone => UpdateSource::Github,
            InstallChannel::NpmCache => UpdateSource::Npm,
            InstallChannel::CargoBin => UpdateSource::Cargo,
            InstallChannel::LocalBuild => {
                println!(
                    "\n{} Detected a local Cargo build ({}).",
                    style("!").yellow().bold(),
                    canonical_exe.parent().unwrap_or(&canonical_exe).display()
                );
                println!("  Update from source with: git pull; cargo build --release");
                println!("  Or force a prebuilt GitHub Release with: laca update --source github");
                return Ok(());
            }
        },
        other => other,
    };

    match effective_source {
        UpdateSource::Npm => run_npm_update(&target_ver, opts.yes),
        UpdateSource::Cargo => run_cargo_update(&opts.repo, &tag, opts.yes),
        UpdateSource::Github | UpdateSource::Auto => {
            let (target_triple, ext, bin_name) = platform_target()?;
            let asset_name = format!("laca-{target_triple}.{ext}");
            let base_url = format!("https://github.com/{}/releases/download/{tag}", opts.repo);
            let asset_url = format!("{base_url}/{asset_name}");
            let sums_url = format!("{base_url}/SHA256SUMS.txt");

            let exe_dir = canonical_exe
                .parent()
                .context("executable has no parent directory")?;
            if !confirm_action(
                &format!(
                    "Update laca v{} -> {tag} in {}?",
                    normalize_version(current),
                    exe_dir.display()
                ),
                opts.yes,
            )? {
                println!("Update cancelled.");
                return Ok(());
            }

            println!("\nDownloading {asset_name}...");
            let asset_resp = client
                .get(&asset_url)
                .send()
                .await
                .with_context(|| format!("failed downloading {asset_url}"))?;
            if !asset_resp.status().is_success() {
                bail!("HTTP {} downloading {asset_url}", asset_resp.status());
            }
            let asset_bytes = asset_resp.bytes().await?;

            println!("Verifying SHA-256 checksum...");
            let sums_resp = client
                .get(&sums_url)
                .send()
                .await
                .with_context(|| format!("failed downloading {sums_url}"))?;
            if !sums_resp.status().is_success() {
                bail!("HTTP {} downloading {sums_url}", sums_resp.status());
            }
            let sums_text = sums_resp.text().await?;
            verify_sha256_sums(&asset_bytes, &asset_name, &sums_text)?;

            // Stage in a temporary sibling directory inside the executable directory so final rename is atomic.
            let stage_dir = exe_dir.join(format!(".laca-update-{}", std::process::id()));
            if stage_dir.exists() {
                let _ = std::fs::remove_dir_all(&stage_dir);
            }
            std::fs::create_dir_all(&stage_dir).with_context(|| {
                format!(
                    "cannot create staging directory inside {} (check write permissions)",
                    exe_dir.display()
                )
            })?;

            let result = (|| -> Result<()> {
                let archive_path = stage_dir.join(&asset_name);
                std::fs::write(&archive_path, &asset_bytes)?;
                extract_archive(&archive_path, &stage_dir, ext)?;
                let staged_bin = stage_dir.join(bin_name);
                if !staged_bin.exists() {
                    bail!("expected binary '{bin_name}' missing inside downloaded archive");
                }
                smoke_check_binary(&staged_bin, &target_ver)?;
                replace_executable(&staged_bin, &canonical_exe)?;
                Ok(())
            })();

            let _ = std::fs::remove_dir_all(&stage_dir);
            result?;

            // Explicit Invariant #9 carve-out: print updated binary directory path.
            println!(
                "\n{} Updated laca v{} -> {tag} in {}",
                style("✔").green().bold(),
                normalize_version(current),
                exe_dir.display()
            );
            println!(
                "  {} If a `laca start` server is currently running, restart it to load the new version.",
                style("Note:").cyan().bold()
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_and_prerelease_rejection() {
        assert!(is_newer_version("0.3.0", "0.3.1"));
        assert!(is_newer_version("v0.3.0", "0.4.0"));
        assert!(is_newer_version("0.3.0", "v1.0.0"));
        assert!(!is_newer_version("0.3.0", "0.3.0"));
        assert!(!is_newer_version("0.4.0", "0.3.9"));
        assert!(!is_newer_version("0.3.0", "0.4.0-rc.1"));
        assert!(!is_newer_version("0.3.0", "0.4.0-beta.1+build.1"));
        assert_eq!(normalize_version("v0.3.0"), "0.3.0");
    }

    #[test]
    fn verify_sha256_sums_accepts_valid_and_rejects_bad() {
        let data = b"hello-laca-binary";
        let digest = hex::encode(Sha256::digest(data));
        let sums = format!(
            "{digest}  laca-x86_64-pc-windows-msvc.zip\n\
             0000000000000000000000000000000000000000000000000000000000000000 *other.tar.gz\n"
        );
        assert!(verify_sha256_sums(data, "laca-x86_64-pc-windows-msvc.zip", &sums).is_ok());
        assert!(verify_sha256_sums(b"tampered", "laca-x86_64-pc-windows-msvc.zip", &sums).is_err());
        assert!(verify_sha256_sums(data, "missing.zip", &sums).is_err());
    }

    #[test]
    fn detect_install_channel_identifies_all_channels() {
        assert_eq!(
            detect_install_channel(Path::new(r"C:\Users\u\AppData\Local\laca\bin\laca.exe")),
            InstallChannel::Standalone
        );
        assert_eq!(
            detect_install_channel(Path::new(
                r"C:\Users\u\AppData\Local\laca\bin\0.3.0\laca.exe"
            )),
            InstallChannel::NpmCache
        );
        assert_eq!(
            detect_install_channel(Path::new("/home/u/.cache/laca/bin/0.3.0/laca")),
            InstallChannel::NpmCache
        );
        assert_eq!(
            detect_install_channel(Path::new("/home/u/.cargo/bin/laca")),
            InstallChannel::CargoBin
        );
        assert_eq!(
            detect_install_channel(Path::new("/repo/target/release/laca")),
            InstallChannel::LocalBuild
        );
        assert_eq!(
            detect_install_channel(Path::new(r"D:\src\laca\target\debug\laca.exe")),
            InstallChannel::LocalBuild
        );
    }

    #[test]
    fn cache_ttl_and_load_cached_update_info() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_cached_update_info(tmp.path()).is_none());
        assert!(!cache_is_fresh(tmp.path(), Duration::hours(24)));

        let fresh = UpdateCheckCache {
            last_checked_at: Utc::now(),
            latest_version: "99.0.0".into(),
            release_url: "https://github.com/RizkySugiharto/laca-mcp/releases/tag/v99.0.0".into(),
        };
        save_cache(tmp.path(), &fresh).unwrap();
        assert!(cache_is_fresh(tmp.path(), Duration::hours(24)));

        let info = load_cached_update_info(tmp.path()).unwrap();
        assert!(info.update_available);
        assert_eq!(info.latest_version, "99.0.0");

        let stale = UpdateCheckCache {
            last_checked_at: Utc::now() - Duration::hours(25),
            ..fresh
        };
        save_cache(tmp.path(), &stale).unwrap();
        assert!(!cache_is_fresh(tmp.path(), Duration::hours(24)));
    }
}
