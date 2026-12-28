use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use clap::ValueEnum;
use console::style;
use dialoguer::Confirm;
use flate2::read::GzDecoder;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use tar::Archive;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as AsyncCommand;

pub const DEFAULT_REPO: &str = "RizkySugiharto/laca-mcp";
pub const UPDATE_CACHE_FILE: &str = "update_check.json";
pub const DEFAULT_CHECK_INTERVAL_MINUTES: u64 = 10;
pub const MIN_CHECK_INTERVAL_MINUTES: u64 = 5;
const MAX_RELEASE_NOTES_CHARS: usize = 1600;
const MAX_UPDATE_JOB_LOGS: usize = 150;

static NPM_GLOBAL_CACHE: OnceLock<bool> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateSource {
    Auto,
    Github,
    Npm,
    Cargo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChannel {
    Standalone,
    NpmCache,
    CargoBin,
    LocalBuild,
}

impl InstallChannel {
    pub fn as_id(self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::NpmCache => "npm",
            Self::CargoBin => "cargo",
            Self::LocalBuild => "local_build",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standalone => "standalone binary (GitHub Releases)",
            Self::NpmCache => "npm launcher (laca-mcp)",
            Self::CargoBin => "cargo install (~/.cargo/bin)",
            Self::LocalBuild => "local Cargo build (target/)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpdateCheckCache {
    pub last_checked_at: DateTime<Utc>,
    pub latest_version: String,
    pub release_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dismissed_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub last_checked_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    pub install_channel: String,
    pub install_channel_label: String,
    pub npm_global_installed: bool,
    pub upgrade_command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dismissed_version: Option<String>,
    pub is_dismissed: bool,
    pub check_interval_minutes: u64,
}

impl Default for UpdateInfo {
    fn default() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: env!("CARGO_PKG_VERSION").to_string(),
            update_available: false,
            release_url: format!("https://github.com/{DEFAULT_REPO}/releases/latest"),
            last_checked_at: Utc::now(),
            published_at: None,
            release_notes: None,
            install_channel: "standalone".to_string(),
            install_channel_label: InstallChannel::Standalone.label().to_string(),
            npm_global_installed: false,
            upgrade_command: "laca update".to_string(),
            dismissed_version: None,
            is_dismissed: false,
            check_interval_minutes: DEFAULT_CHECK_INTERVAL_MINUTES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateJobStatus {
    /// "checking" | "downloading" | "verifying" | "extracting" | "smoke_checking" | "replacing" | "running_command" | "restarting" | "done" | "error" | "guidance"
    pub phase: String,
    pub active: bool,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    pub channel: String,
    pub source: String,
    pub auto_restart: bool,
    pub restart_required: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    pub logs: Vec<String>,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl UpdateJobStatus {
    pub fn new(channel: InstallChannel, source: &str, auto_restart: bool, target_version: Option<String>) -> Self {
        let now = Utc::now();
        Self {
            phase: "checking".to_string(),
            active: true,
            current_version: normalize_version(env!("CARGO_PKG_VERSION")),
            target_version,
            channel: channel.as_id().to_string(),
            source: source.to_string(),
            auto_restart,
            restart_required: false,
            message: "Checking GitHub Releases...".to_string(),
            error: None,
            command_preview: None,
            logs: Vec::new(),
            started_at: now,
            updated_at: now,
        }
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        let clean = line.into();
        if clean.trim().is_empty() {
            return;
        }
        self.logs.push(clean);
        if self.logs.len() > MAX_UPDATE_JOB_LOGS {
            let drain = self.logs.len() - MAX_UPDATE_JOB_LOGS;
            self.logs.drain(0..drain);
        }
        self.updated_at = Utc::now();
    }
}

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub dismiss: bool,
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
    #[serde(default)]
    published_at: Option<String>,
}

enum ReleaseFetchResult {
    NotModified,
    Release { release: GithubRelease, etag: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
}

pub fn normalize_version(raw: &str) -> String {
    raw.trim()
        .strip_prefix('v')
        .or_else(|| raw.trim().strip_prefix('V'))
        .unwrap_or(raw.trim())
        .to_string()
}

fn parse_stable_semver(raw: &str) -> Option<SemVer> {
    let clean = normalize_version(raw);
    if clean.contains('-') || clean.contains('+') {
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

pub fn summarize_release_notes(body: Option<&str>) -> Option<String> {
    let raw = body?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    for line in raw.lines().take(28) {
        let trimmed = line.trim_end();
        let next_len = total + trimmed.len() + 1;
        if next_len > MAX_RELEASE_NOTES_CHARS {
            truncated = true;
            break;
        }
        kept.push(trimmed);
        total = next_len;
    }
    if raw.lines().count() > 28 {
        truncated = true;
    }
    let mut out = kept.join("\n").trim().to_string();
    if truncated && !out.is_empty() {
        out.push_str("\n...");
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn detect_install_channel(exe_path: &Path) -> InstallChannel {
    let normalized = exe_path.to_string_lossy().replace('\\', "/").to_lowercase();
    if normalized.contains("/laca-mcp/") || normalized.contains("/.cache/laca/") {
        return InstallChannel::NpmCache;
    }
    if normalized.contains("/target/release/") || normalized.contains("/target/debug/") {
        return InstallChannel::LocalBuild;
    }
    if normalized.contains("/.cargo/bin/") {
        return InstallChannel::CargoBin;
    }
    InstallChannel::Standalone
}

pub fn current_install_channel() -> InstallChannel {
    std::env::current_exe()
        .map(|p| dunce::canonicalize(&p).unwrap_or(p))
        .map(|p| detect_install_channel(&p))
        .unwrap_or(InstallChannel::Standalone)
}

pub fn configured_repo() -> String {
    std::env::var("LACA_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

pub fn update_check_opt_out(config_enabled: bool) -> bool {
    if !config_enabled {
        return true;
    }
    matches!(
        std::env::var("LACA_NO_UPDATE_CHECK")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("1") | Some("true") | Some("TRUE") | Some("yes") | Some("YES")
    )
}

pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_CACHE_FILE)
}

fn load_raw_cache(data_dir: &Path) -> Option<UpdateCheckCache> {
    let raw = std::fs::read_to_string(cache_path(data_dir)).ok()?;
    serde_json::from_str::<UpdateCheckCache>(&raw).ok()
}

fn save_cache(data_dir: &Path, cache: &UpdateCheckCache) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = cache_path(data_dir);
    let tmp = data_dir.join(format!("{UPDATE_CACHE_FILE}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(cache)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn build_upgrade_command(
    channel: InstallChannel,
    version: &str,
    repo: &str,
    npm_global: bool,
) -> String {
    let ver = normalize_version(version);
    match channel {
        InstallChannel::Standalone => "laca update".to_string(),
        InstallChannel::NpmCache => {
            if npm_global {
                format!("npm install -g laca-mcp@{ver}")
            } else {
                format!("npx --yes laca-mcp@{ver}")
            }
        }
        InstallChannel::CargoBin => {
            format!("cargo install --git https://github.com/{repo}.git --tag v{ver} --force")
        }
        InstallChannel::LocalBuild => "git pull; cargo build --release".to_string(),
    }
}

fn cached_npm_global_flag(channel: InstallChannel) -> bool {
    if channel != InstallChannel::NpmCache {
        return false;
    }
    *NPM_GLOBAL_CACHE.get_or_init(is_npm_global_installed)
}

fn cache_to_update_info(cache: UpdateCheckCache, check_interval_minutes: u64) -> UpdateInfo {
    let current = normalize_version(env!("CARGO_PKG_VERSION"));
    let latest = normalize_version(&cache.latest_version);
    let update_available = is_newer_version(&current, &latest);
    let channel = current_install_channel();
    let npm_global = cached_npm_global_flag(channel);
    let repo = configured_repo();
    let upgrade_command = build_upgrade_command(channel, &latest, &repo, npm_global);
    let dismissed_norm = cache
        .dismissed_version
        .as_deref()
        .map(normalize_version)
        .filter(|s| !s.is_empty());
    let is_dismissed = update_available
        && dismissed_norm
            .as_deref()
            .is_some_and(|d| d == latest.as_str());
    UpdateInfo {
        current_version: current,
        latest_version: latest,
        update_available,
        release_url: cache.release_url,
        last_checked_at: cache.last_checked_at,
        published_at: cache.published_at,
        release_notes: cache.release_notes,
        install_channel: channel.as_id().to_string(),
        install_channel_label: channel.label().to_string(),
        npm_global_installed: npm_global,
        upgrade_command,
        dismissed_version: dismissed_norm,
        is_dismissed,
        check_interval_minutes: check_interval_minutes.max(MIN_CHECK_INTERVAL_MINUTES),
    }
}

/// Read cached update info from `<data_dir>/update_check.json` without making network requests.
pub fn load_cached_update_info(data_dir: &Path) -> Option<UpdateInfo> {
    load_cached_update_info_with_interval(data_dir, DEFAULT_CHECK_INTERVAL_MINUTES)
}

pub fn load_cached_update_info_with_interval(
    data_dir: &Path,
    check_interval_minutes: u64,
) -> Option<UpdateInfo> {
    let cache = load_raw_cache(data_dir)?;
    Some(cache_to_update_info(cache, check_interval_minutes))
}

fn cache_is_fresh(data_dir: &Path, ttl: Duration) -> bool {
    let Some(cache) = load_raw_cache(data_dir) else {
        return false;
    };
    Utc::now().signed_duration_since(cache.last_checked_at) < ttl
}

/// Print a compact non-blocking update reminder on interactive CLI commands.
/// Never call this from `laca stdio`.
pub fn print_cli_update_reminder(data_dir: &Path, check_interval_minutes: u64) {
    let Some(upd) = load_cached_update_info_with_interval(data_dir, check_interval_minutes) else {
        return;
    };
    if !upd.update_available || upd.is_dismissed {
        return;
    }
    println!(
        "  {} Update available: v{} -> v{} - run `{}` (or `laca update --dismiss`)",
        style("!").yellow().bold(),
        upd.current_version,
        upd.latest_version,
        upd.upgrade_command
    );
}

/// Persist or clear `dismissed_version` inside `<data_dir>/update_check.json`.
pub fn dismiss_update_version(
    data_dir: &Path,
    version: Option<&str>,
    clear: bool,
    check_interval_minutes: u64,
) -> Result<Option<UpdateInfo>> {
    let mut cache = load_raw_cache(data_dir).unwrap_or_else(|| UpdateCheckCache {
        last_checked_at: Utc::now(),
        latest_version: normalize_version(env!("CARGO_PKG_VERSION")),
        release_url: format!("https://github.com/{}/releases/latest", configured_repo()),
        ..Default::default()
    });
    if clear {
        cache.dismissed_version = None;
    } else if let Some(v) = version.map(normalize_version).filter(|s| !s.is_empty()) {
        cache.dismissed_version = Some(v);
    } else if !cache.latest_version.trim().is_empty() {
        cache.dismissed_version = Some(normalize_version(&cache.latest_version));
    } else {
        return Ok(None);
    }
    save_cache(data_dir, &cache)?;
    Ok(Some(cache_to_update_info(cache, check_interval_minutes)))
}

/// Perform an immediate GitHub Releases check (optionally using `If-None-Match` ETag),
/// preserving any saved `dismissed_version`, and return enriched `UpdateInfo`.
pub async fn check_for_updates_now(
    data_dir: &Path,
    repo: &str,
    check_interval_minutes: u64,
    use_etag: bool,
) -> Result<UpdateInfo> {
    let existing = load_raw_cache(data_dir);
    let etag_opt = if use_etag {
        existing.as_ref().and_then(|c| c.etag.as_deref())
    } else {
        None
    };

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent(format!("laca/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed constructing HTTP client")?;

    let updated_cache = match fetch_github_release_with_etag(&client, repo, None, etag_opt).await? {
        ReleaseFetchResult::NotModified => {
            let mut cache = existing.unwrap_or_else(|| UpdateCheckCache {
                last_checked_at: Utc::now(),
                latest_version: normalize_version(env!("CARGO_PKG_VERSION")),
                release_url: format!("https://github.com/{repo}/releases/latest"),
                ..Default::default()
            });
            cache.last_checked_at = Utc::now();
            cache
        }
        ReleaseFetchResult::Release { release, etag } => {
            let latest = normalize_version(&release.tag_name);
            if parse_stable_semver(&latest).is_none() {
                bail!("latest GitHub release tag '{}' is not stable SemVer", release.tag_name);
            }
            UpdateCheckCache {
                last_checked_at: Utc::now(),
                latest_version: latest,
                release_url: release.html_url,
                etag: etag.or_else(|| existing.as_ref().and_then(|c| c.etag.clone())),
                published_at: release.published_at,
                release_notes: summarize_release_notes(release.body.as_deref()),
                dismissed_version: existing.and_then(|c| c.dismissed_version),
            }
        }
    };

    save_cache(data_dir, &updated_cache)?;
    Ok(cache_to_update_info(updated_cache, check_interval_minutes))
}

/// Spawn a non-blocking periodic update checker (default 10m, min 5m) with ETag support.
/// Respects `[update] check_on_startup`, `LACA_NO_UPDATE_CHECK=1`, and config interval.
pub fn spawn_periodic_update_check(
    data_dir: PathBuf,
    repo: String,
    config_enabled: bool,
    interval_minutes: u64,
) {
    if update_check_opt_out(config_enabled) {
        return;
    }
    let mins = interval_minutes.max(MIN_CHECK_INTERVAL_MINUTES);
    let interval_dur = std::time::Duration::from_secs(mins * 60);
    let ttl = Duration::minutes(mins as i64);

    tokio::spawn(async move {
        if !cache_is_fresh(&data_dir, ttl) {
            let _ = check_for_updates_now(&data_dir, &repo, mins, true).await;
        }
        let mut ticker = tokio::time::interval(interval_dur);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await; // consume immediate first tick
        loop {
            ticker.tick().await;
            let _ = check_for_updates_now(&data_dir, &repo, mins, true).await;
        }
    });
}

/// Best-effort cleanup of stale Windows rename-aside `.old` executables created by prior updates.
pub fn cleanup_old_binaries() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let canonical = dunce::canonicalize(&exe).unwrap_or(exe);
    let Some(dir) = canonical.parent() else {
        return;
    };
    let Some(file_name) = canonical.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let old_prefix = format!("{file_name}.old");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == old_prefix || name.starts_with(&format!("{old_prefix}.")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn platform_target() -> Result<(&'static str, &'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("x86_64-pc-windows-msvc", "zip", "laca.exe")),
        ("linux", "x86_64") => Ok(("x86_64-unknown-linux-gnu", "tar.gz", "laca")),
        ("linux", "aarch64") => Ok(("aarch64-unknown-linux-gnu", "tar.gz", "laca")),
        ("macos", "x86_64") => Ok(("x86_64-apple-darwin", "tar.gz", "laca")),
        ("macos", "aarch64") => Ok(("aarch64-apple-darwin", "tar.gz", "laca")),
        (os, arch) => bail!("no prebuilt release archive configured for platform {os}/{arch}"),
    }
}

async fn fetch_github_release(
    client: &Client,
    repo: &str,
    tag_opt: Option<&str>,
) -> Result<(GithubRelease, Option<String>)> {
    match fetch_github_release_with_etag(client, repo, tag_opt, None).await? {
        ReleaseFetchResult::Release { release, etag } => Ok((release, etag)),
        ReleaseFetchResult::NotModified => bail!("unexpected HTTP 304 without ETag"),
    }
}

async fn fetch_github_release_with_etag(
    client: &Client,
    repo: &str,
    tag_opt: Option<&str>,
    etag_opt: Option<&str>,
) -> Result<ReleaseFetchResult> {
    let url = match tag_opt {
        Some(tag) => {
            let normalized = format!("v{}", normalize_version(tag));
            format!("https://api.github.com/repos/{repo}/releases/tags/{normalized}")
        }
        None => format!("https://api.github.com/repos/{repo}/releases/latest"),
    };
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = etag_opt
        && !etag.trim().is_empty()
    {
        req = req.header("If-None-Match", etag.trim());
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("failed querying GitHub Releases API ({url})"))?;
    if resp.status() == StatusCode::NOT_MODIFIED {
        return Ok(ReleaseFetchResult::NotModified);
    }
    if !resp.status().is_success() {
        bail!(
            "GitHub Releases API returned HTTP {} for {}",
            resp.status(),
            url
        );
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let rel: GithubRelease = resp
        .json()
        .await
        .context("failed parsing GitHub Releases API response")?;
    if rel.draft || rel.prerelease {
        bail!("latest GitHub release ({}) is a draft or prerelease", rel.tag_name);
    }
    Ok(ReleaseFetchResult::Release { release: rel, etag })
}

pub fn verify_sha256_sums(data: &[u8], asset_name: &str, sums_text: &str) -> Result<()> {
    let expected = sums_text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == asset_name {
            Some(hash.to_lowercase())
        } else {
            None
        }
    });
    let Some(expected) = expected else {
        bail!("checksum entry for '{asset_name}' not found in SHA256SUMS.txt");
    };
    let mut hasher = Sha256::new();
    hasher.update(data);
    let actual = hex::encode(hasher.finalize());
    if actual != expected {
        bail!("SHA-256 verification failed for '{asset_name}' (expected {expected}, got {actual})");
    }
    Ok(())
}

fn confirm_action(prompt: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() {
        bail!("non-interactive terminal detected; re-run with --yes to confirm");
    }
    Confirm::with_theme(&crate::cli_prompt_theme())
        .with_prompt(prompt)
        .default(true)
        .interact()
        .map_err(Into::into)
}

fn extract_archive(archive_path: &Path, dest_dir: &Path, ext: &str) -> Result<()> {
    if ext == "tar.gz" {
        let file = std::fs::File::open(archive_path)?;
        let gz = GzDecoder::new(file);
        let mut ar = Archive::new(gz);
        ar.unpack(dest_dir)
            .with_context(|| format!("failed extracting {}", archive_path.display()))?;
        return Ok(());
    }
    if ext == "zip" {
        #[cfg(windows)]
        {
            let src = archive_path.to_string_lossy().replace('\'', "''");
            let dst = dest_dir.to_string_lossy().replace('\'', "''");
            let status = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!("Expand-Archive -LiteralPath '{src}' -DestinationPath '{dst}' -Force"),
                ])
                .status()
                .context("failed invoking PowerShell Expand-Archive")?;
            if !status.success() {
                bail!("Expand-Archive exited with status {status}");
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let status = Command::new("unzip")
                .args([
                    "-o",
                    &archive_path.to_string_lossy(),
                    "-d",
                    &dest_dir.to_string_lossy(),
                ])
                .status()
                .context("failed invoking unzip")?;
            if !status.success() {
                bail!("unzip exited with status {status}");
            }
            return Ok(());
        }
    }
    bail!("unsupported archive extension '{ext}'")
}

fn smoke_check_binary(bin_path: &Path, expected_version: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin_path, std::fs::Permissions::from_mode(0o755))?;
    }
    let out = Command::new(bin_path)
        .arg("--version")
        .output()
        .with_context(|| format!("failed smoke-checking {}", bin_path.display()))?;
    if !out.status.success() {
        bail!("staged binary failed `--version` (status {})", out.status);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected = normalize_version(expected_version);
    if !stdout.contains(&expected) {
        bail!(
            "staged binary reported unexpected version '{}' (expected '{expected}')",
            stdout.trim()
        );
    }
    Ok(())
}

/// Atomically swap the staged binary into `target`. On Windows, renames the running executable aside first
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
        style("[OK]").green().bold(),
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
        style("[OK]").green().bold(),
        style(tag).bold()
    );
    Ok(())
}

async fn download_verify_and_swap_github<F>(
    client: &Client,
    repo: &str,
    target_ver: &str,
    canonical_exe: &Path,
    mut on_phase: F,
) -> Result<()>
where
    F: FnMut(&str, &str),
{
    let tag = format!("v{}", normalize_version(target_ver));
    let (target_triple, ext, bin_name) = platform_target()?;
    let asset_name = format!("laca-{target_triple}.{ext}");
    let base_url = format!("https://github.com/{repo}/releases/download/{tag}");
    let asset_url = format!("{base_url}/{asset_name}");
    let sums_url = format!("{base_url}/SHA256SUMS.txt");

    let exe_dir = canonical_exe
        .parent()
        .context("executable has no parent directory")?;

    on_phase("downloading", &format!("Downloading {asset_name}..."));
    let asset_resp = client
        .get(&asset_url)
        .send()
        .await
        .with_context(|| format!("failed downloading {asset_url}"))?;
    if !asset_resp.status().is_success() {
        bail!("HTTP {} downloading {asset_url}", asset_resp.status());
    }
    let asset_bytes = asset_resp.bytes().await?;

    on_phase("verifying", "Verifying SHA-256 checksum against SHA256SUMS.txt...");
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
        on_phase("extracting", &format!("Extracting {asset_name}..."));
        let archive_path = stage_dir.join(&asset_name);
        std::fs::write(&archive_path, &asset_bytes)?;
        extract_archive(&archive_path, &stage_dir, ext)?;
        let staged_bin = stage_dir.join(bin_name);
        if !staged_bin.exists() {
            bail!("expected binary '{bin_name}' missing inside downloaded archive");
        }
        on_phase("smoke_checking", &format!("Smoke-checking staged binary (--version expects {target_ver})..."));
        smoke_check_binary(&staged_bin, target_ver)?;
        on_phase("replacing", &format!("Replacing executable in {}...", exe_dir.display()));
        replace_executable(&staged_bin, canonical_exe)?;
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&stage_dir);
    result
}

/// Execute an asynchronous dashboard self-update job, updating `job_slot` at every phase
/// and optionally triggering graceful restart via `restart_requested` + `restart_notify`.
#[allow(clippy::too_many_arguments)]
pub async fn run_self_update_job(
    data_dir: PathBuf,
    repo: String,
    target_version: Option<String>,
    force_github: bool,
    auto_restart: bool,
    job_slot: Arc<parking_lot::RwLock<Option<UpdateJobStatus>>>,
    restart_requested: Arc<AtomicBool>,
    restart_notify: Arc<tokio::sync::Notify>,
) {
    let set_phase = |phase: &str, msg: &str| {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.phase = phase.to_string();
            job.message = msg.to_string();
            job.push_log(msg.to_string());
        }
    };
    let set_error = |err_msg: String| {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.phase = "error".to_string();
            job.active = false;
            job.error = Some(err_msg.clone());
            job.message = format!("Update failed: {err_msg}");
            job.push_log(format!("ERROR: {err_msg}"));
        }
    };
    let set_guidance = |msg: String, cmd_preview: Option<String>| {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.phase = "guidance".to_string();
            job.active = false;
            job.restart_required = false;
            job.command_preview = cmd_preview;
            job.message = msg.clone();
            job.push_log(msg);
        }
    };
    let push_log = |line: String| {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.push_log(line);
        }
    };

    let current = normalize_version(env!("CARGO_PKG_VERSION"));
    let current_exe = match std::env::current_exe() {
        Ok(p) => dunce::canonicalize(&p).unwrap_or(p),
        Err(err) => {
            set_error(format!("failed determining current executable path: {err}"));
            return;
        }
    };
    let channel = detect_install_channel(&current_exe);

    let client = match Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .user_agent(format!("laca/{current}"))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            set_error(format!("failed constructing HTTP client: {err}"));
            return;
        }
    };

    let (release, etag) = match fetch_github_release(&client, &repo, target_version.as_deref()).await {
        Ok(res) => res,
        Err(err) => {
            set_error(format!("{err:#}"));
            return;
        }
    };
    let target_ver = normalize_version(&release.tag_name);
    let tag = format!("v{target_ver}");

    if target_version.is_none() {
        let existing = load_raw_cache(&data_dir);
        let cache = UpdateCheckCache {
            last_checked_at: Utc::now(),
            latest_version: target_ver.clone(),
            release_url: release.html_url.clone(),
            etag: etag.or_else(|| existing.as_ref().and_then(|c| c.etag.clone())),
            published_at: release.published_at.clone(),
            release_notes: summarize_release_notes(release.body.as_deref()),
            dismissed_version: existing.and_then(|c| c.dismissed_version),
        };
        let _ = save_cache(&data_dir, &cache);
    }

    {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.target_version = Some(target_ver.clone());
            job.updated_at = Utc::now();
        }
    }

    if !is_newer_version(&current, &target_ver) && target_version.is_none() {
        let mut guard = job_slot.write();
        if let Some(ref mut job) = *guard {
            job.phase = "done".to_string();
            job.active = false;
            job.restart_required = false;
            job.message = format!("Already on the latest stable version ({tag}).");
            job.push_log(job.message.clone());
        }
        return;
    }

    let effective_source = if force_github {
        UpdateSource::Github
    } else {
        match channel {
            InstallChannel::Standalone => UpdateSource::Github,
            InstallChannel::NpmCache => UpdateSource::Npm,
            InstallChannel::CargoBin => UpdateSource::Cargo,
            InstallChannel::LocalBuild => {
                set_guidance(
                    "Detected a local Cargo build in target/. Run `git pull; cargo build --release`, or confirm 'Replace with prebuilt GitHub Release' to overwrite it.".to_string(),
                    Some("git pull; cargo build --release".to_string()),
                );
                return;
            }
        }
    };

    let outcome: Result<bool> = match effective_source {
        UpdateSource::Github | UpdateSource::Auto => {
            match download_verify_and_swap_github(&client, &repo, &target_ver, &current_exe, |p, m| {
                set_phase(p, m);
            })
            .await
            {
                Ok(()) => Ok(true),
                Err(err) => Err(err),
            }
        }
        UpdateSource::Npm => {
            if !is_npm_global_installed() {
                let cmd = format!("npx --yes laca-mcp@{target_ver}");
                set_guidance(
                    format!("Detected transient `npx` / local npm cache launcher. Run `{cmd}` to launch the new version."),
                    Some(cmd),
                );
                return;
            }
            let pkg = format!("laca-mcp@{target_ver}");
            let preview = format!("npm install -g {pkg}");
            {
                let mut guard = job_slot.write();
                if let Some(ref mut job) = *guard {
                    job.command_preview = Some(preview.clone());
                }
            }
            set_phase("running_command", &format!("Running `{preview}`..."));
            let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
            run_streaming_command(npm, &["install", "-g", &pkg], &push_log)
                .await
                .map(|()| true)
        }
        UpdateSource::Cargo => {
            let git_url = format!("https://github.com/{repo}.git");
            let preview = format!("cargo install --git {git_url} --tag {tag} --force");
            {
                let mut guard = job_slot.write();
                if let Some(ref mut job) = *guard {
                    job.command_preview = Some(preview.clone());
                }
            }
            set_phase("running_command", &format!("Running `{preview}`..."));
            run_streaming_command(
                "cargo",
                &["install", "--git", &git_url, "--tag", &tag, "--force"],
                &push_log,
            )
            .await
            .map(|()| true)
        }
    };

    match outcome {
        Err(err) => set_error(format!("{err:#}")),
        Ok(swapped) => {
            if swapped && auto_restart {
                set_phase(
                    "restarting",
                    &format!("Updated v{current} -> {tag}. Restarting LACA server..."),
                );
                // Give active browser polls a brief window to read phase="restarting".
                tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                restart_requested.store(true, Ordering::SeqCst);
                restart_notify.notify_waiters();
            } else {
                let mut guard = job_slot.write();
                if let Some(ref mut job) = *guard {
                    job.phase = "done".to_string();
                    job.active = false;
                    job.restart_required = swapped;
                    job.message = format!(
                        "Updated v{current} -> {tag}. Restart required - stop and run `laca start` to activate."
                    );
                    job.push_log(job.message.clone());
                }
            }
        }
    }
}

async fn run_streaming_command<F>(program: &str, args: &[&str], on_line: &F) -> Result<()>
where
    F: Fn(String),
{
    let mut child = AsyncCommand::new(program)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("failed spawning `{program}`"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(128);
    if let Some(out) = stdout {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_out.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = stderr {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_err.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);

    while let Some(line) = rx.recv().await {
        on_line(line);
    }

    let status = child.wait().await?;
    if !status.success() {
        bail!("command `{program} {}` exited with status {status}", args.join(" "));
    }
    Ok(())
}

pub async fn run_update_command(data_dir: &Path, opts: UpdateOptions) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");

    if opts.dismiss {
        let target = opts.target_version.as_deref();
        match dismiss_update_version(data_dir, target, false, DEFAULT_CHECK_INTERVAL_MINUTES)? {
            Some(upd) => {
                println!(
                    "{} Dismissed update reminder for v{}.",
                    style("[OK]").green().bold(),
                    upd.dismissed_version.as_deref().unwrap_or(&upd.latest_version)
                );
            }
            None => {
                println!("No cached update version to dismiss yet. Run `laca update --check` first.");
            }
        }
        return Ok(());
    }

    let current_exe =
        std::env::current_exe().context("failed determining current executable path")?;
    let canonical_exe = dunce::canonicalize(&current_exe).unwrap_or(current_exe);
    let channel = detect_install_channel(&canonical_exe);

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent(format!("laca/{current}"))
        .build()
        .context("failed constructing HTTP client")?;

    let (release, etag) = fetch_github_release(&client, &opts.repo, opts.target_version.as_deref()).await?;
    let target_ver = normalize_version(&release.tag_name);
    let tag = format!("v{target_ver}");

    // Refresh passive update cache when checking latest stable.
    if opts.target_version.is_none() {
        let existing = load_raw_cache(data_dir);
        let cache = UpdateCheckCache {
            last_checked_at: Utc::now(),
            latest_version: target_ver.clone(),
            release_url: release.html_url.clone(),
            etag: etag.or_else(|| existing.as_ref().and_then(|c| c.etag.clone())),
            published_at: release.published_at.clone(),
            release_notes: summarize_release_notes(release.body.as_deref()),
            dismissed_version: existing.and_then(|c| c.dismissed_version),
        };
        let _ = save_cache(data_dir, &cache);
    }

    let newer = is_newer_version(current, &target_ver);
    let same = normalize_version(current) == target_ver;

    println!("Current version: v{}", normalize_version(current));
    println!("Target release:  {tag} ({})", release.html_url);
    println!("Install channel: {}", channel.label());

    if opts.check_only {
        if newer {
            let npm_global = cached_npm_global_flag(channel);
            let cmd = build_upgrade_command(channel, &target_ver, &opts.repo, npm_global);
            println!(
                "\n{} Update available: v{} -> {tag}",
                style("!").yellow().bold(),
                normalize_version(current)
            );
            println!("  Run `{cmd}` to upgrade.");
            if let Some(ref notes) = summarize_release_notes(release.body.as_deref()) {
                println!("\nRelease summary:");
                for line in notes.lines().take(10) {
                    println!("  {line}");
                }
            }
        } else if same {
            println!("\n{} Already up to date.", style("[OK]").green().bold());
        } else {
            println!(
                "\n{} Installed version v{} is newer than target {tag}.",
                style("-").yellow().bold(),
                normalize_version(current)
            );
        }
        return Ok(());
    }

    if same && opts.target_version.is_none() {
        println!("\n{} Already on the latest stable version ({tag}).", style("[OK]").green().bold());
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

            download_verify_and_swap_github(&client, &opts.repo, &target_ver, &canonical_exe, |_phase, msg| {
                println!("{msg}");
            })
            .await?;

            // Explicit Invariant #9 carve-out: print updated binary directory path.
            println!(
                "\n{} Updated laca v{} -> {tag} in {}",
                style("[OK]").green().bold(),
                normalize_version(current),
                exe_dir.display()
            );
            println!("  Restart any running `laca start` server and click Sync schema in Gemini Web Developer Mode.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.2.1", "0.3.0"));
        assert!(is_newer_version("v0.2.1", "v0.10.0"));
        assert!(!is_newer_version("0.3.0", "0.3.0"));
        assert!(!is_newer_version("0.3.1", "0.3.0"));
        assert!(!is_newer_version("0.3.0", "0.4.0-beta.1"));
        assert_eq!(normalize_version("v0.3.0"), "0.3.0");
    }

    #[test]
    fn sha256_verification_accepts_match_and_rejects_mismatch() {
        let data = b"laca-test-archive";
        let mut h = Sha256::new();
        h.update(data);
        let good = hex::encode(h.finalize());
        let sums = format!("{good}  laca-x86_64-unknown-linux-gnu.tar.gz\n");
        assert!(verify_sha256_sums(data, "laca-x86_64-unknown-linux-gnu.tar.gz", &sums).is_ok());

        let bad_sums = "0000000000000000000000000000000000000000000000000000000000000000  laca-x86_64-unknown-linux-gnu.tar.gz\n";
        assert!(verify_sha256_sums(data, "laca-x86_64-unknown-linux-gnu.tar.gz", bad_sums).is_err());
        assert!(verify_sha256_sums(data, "missing.zip", &sums).is_err());
    }

    #[test]
    fn channel_detection_matches_layout() {
        assert_eq!(
            detect_install_channel(Path::new("/home/u/.local/bin/laca")),
            InstallChannel::Standalone
        );
        assert_eq!(
            detect_install_channel(Path::new("/home/u/.cache/laca/v0.2.1/laca")),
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
    fn cache_ttl_dismiss_and_backwards_compat() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_cached_update_info(tmp.path()).is_none());
        assert!(!cache_is_fresh(tmp.path(), Duration::minutes(10)));

        // Simulate legacy v0.5.0 JSON cache without etag/notes/dismissed_version
        let legacy = serde_json::json!({
            "last_checked_at": Utc::now().to_rfc3339(),
            "latest_version": "99.0.0",
            "release_url": "https://github.com/RizkySugiharto/laca-mcp/releases/tag/v99.0.0"
        });
        std::fs::write(cache_path(tmp.path()), serde_json::to_string(&legacy).unwrap()).unwrap();
        assert!(cache_is_fresh(tmp.path(), Duration::minutes(10)));

        let info = load_cached_update_info_with_interval(tmp.path(), 10).unwrap();
        assert!(info.update_available);
        assert!(!info.is_dismissed);
        assert_eq!(info.latest_version, "99.0.0");
        assert_eq!(info.check_interval_minutes, 10);

        let dismissed = dismiss_update_version(tmp.path(), None, false, 10)
            .unwrap()
            .unwrap();
        assert!(dismissed.is_dismissed);
        assert_eq!(dismissed.dismissed_version.as_deref(), Some("99.0.0"));

        let cleared = dismiss_update_version(tmp.path(), None, true, 10)
            .unwrap()
            .unwrap();
        assert!(!cleared.is_dismissed);
        assert!(cleared.dismissed_version.is_none());

        let stale = UpdateCheckCache {
            last_checked_at: Utc::now() - Duration::minutes(11),
            latest_version: "99.0.0".into(),
            release_url: "https://github.com/RizkySugiharto/laca-mcp/releases/tag/v99.0.0".into(),
            ..Default::default()
        };
        save_cache(tmp.path(), &stale).unwrap();
        assert!(!cache_is_fresh(tmp.path(), Duration::minutes(10)));
    }

    #[test]
    fn summarize_release_notes_and_upgrade_commands() {
        let long_body = (0..40)
            .map(|i| format!("- Line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let summary = summarize_release_notes(Some(&long_body)).unwrap();
        assert!(summary.contains("Line 0"));
        assert!(summary.ends_with("..."));
        assert!(summarize_release_notes(Some("   ")).is_none());

        assert_eq!(
            build_upgrade_command(InstallChannel::Standalone, "0.6.0", DEFAULT_REPO, false),
            "laca update"
        );
        assert_eq!(
            build_upgrade_command(InstallChannel::NpmCache, "0.6.0", DEFAULT_REPO, true),
            "npm install -g laca-mcp@0.6.0"
        );
        assert_eq!(
            build_upgrade_command(InstallChannel::NpmCache, "0.6.0", DEFAULT_REPO, false),
            "npx --yes laca-mcp@0.6.0"
        );
        assert_eq!(
            build_upgrade_command(InstallChannel::CargoBin, "0.6.0", DEFAULT_REPO, false),
            "cargo install --git https://github.com/RizkySugiharto/laca-mcp.git --tag v0.6.0 --force"
        );
        assert_eq!(
            build_upgrade_command(InstallChannel::LocalBuild, "0.6.0", DEFAULT_REPO, false),
            "git pull; cargo build --release"
        );
    }
}
