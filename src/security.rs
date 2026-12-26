use anyhow::{Result, bail};
use axum::http::HeaderMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

/// Access level passed to PathGuard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    Read,
    Write,
}

/// Machine-wide path & shell safety guard.
/// Allows accessing any directory on the user's machine while protecting:
/// - `laca`'s own OAuth/PIN secret state file (`oauth_state.json`)
/// - Special OS device paths (`/dev/*`, `/proc/*`, raw Windows device prefixes)
/// - Catastrophic shell commands (`rm -rf /`, `Format-Volume`, `diskpart`, etc.)
#[derive(Debug, Clone)]
pub struct PathGuard {
    protected_paths: Vec<PathBuf>,
    data_dir: PathBuf,
    block_destructive_shell: bool,
    allowed_paths: Vec<PathBuf>,
}

impl PathGuard {
    pub fn new(data_dir: &Path, block_destructive_shell: bool) -> Self {
        Self::with_allowed_paths(data_dir, block_destructive_shell, &[])
    }

    pub fn with_allowed_paths(
        data_dir: &Path,
        block_destructive_shell: bool,
        raw_allowed: &[String],
    ) -> Self {
        let canon_data = dunce::canonicalize(data_dir).unwrap_or_else(|_| lexical_clean(data_dir));
        let protected_paths = vec![canon_data.join("oauth_state.json")];
        let mut guard = Self {
            protected_paths,
            data_dir: canon_data,
            block_destructive_shell,
            allowed_paths: Vec::new(),
        };
        guard.set_allowed_paths(raw_allowed);
        guard
    }

    pub fn set_allowed_paths(&mut self, raw_allowed: &[String]) {
        let mut normalized = Vec::new();
        for raw in raw_allowed {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = normalize_scope_path(trimmed);
            if !normalized.iter().any(|existing: &PathBuf| paths_equal(existing, &p)) {
                normalized.push(p);
            }
        }
        self.allowed_paths = normalized;
    }

    pub fn allowed_paths(&self) -> &[PathBuf] {
        &self.allowed_paths
    }

    pub fn is_restricted(&self) -> bool {
        !self.allowed_paths.is_empty()
    }

    pub fn is_path_allowed(&self, resolved: &Path) -> bool {
        if self.allowed_paths.is_empty() {
            return true;
        }
        self.allowed_paths
            .iter()
            .any(|root| path_is_within(resolved, root))
    }

    /// Resolve a user/model-supplied path relative to `base_cwd` across any local directory,
    /// blocking only special OS devices and `laca`'s own OAuth secret state.
    pub fn resolve_path(
        &self,
        raw_path: &str,
        base_cwd: &Path,
        _mode: AccessMode,
    ) -> Result<PathBuf> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            bail!("path must not be empty");
        }

        // Block raw Windows device namespaces (`\\.\PhysicalDrive0`, `\\?\GLOBALROOT\...`)
        if trimmed.starts_with(r"\\.\") || trimmed.to_lowercase().starts_with(r"\\?\globalroot") {
            bail!("access to raw system device path '{}' is forbidden", raw_path);
        }

        let expanded = expand_tilde(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            base_cwd.join(expanded)
        };

        // Block dangerous POSIX special device files (check raw input before Windows drive joining too).
        let raw_lower = trimmed.replace('\\', "/").to_lowercase();
        let cand_lower = candidate.to_string_lossy().replace('\\', "/").to_lowercase();
        for lower in [&raw_lower, &cand_lower] {
            if matches!(
                lower.as_str(),
                "/dev/zero"
                    | "/dev/random"
                    | "/dev/urandom"
                    | "/dev/full"
                    | "/dev/stdin"
                    | "/dev/tty"
                    | "/dev/console"
            ) || lower.starts_with("/dev/fd/")
                || lower.starts_with("/proc/")
            {
                bail!("access to special device path '{}' is forbidden", raw_path);
            }
        }

        // Canonicalize existing path, or canonicalize deepest existing ancestor for new files.
        let resolved = resolve_existing_or_parent(&candidate)?;

        // Protect laca's own OAuth secret & PIN state file (and atomic temp siblings)
        if self.is_protected_internal_secret(&resolved) {
            bail!(
                "access to laca's internal OAuth secret state '{}' is forbidden",
                resolved.display()
            );
        }

        // Enforce optional granted scopes (empty allowed_paths = whole machine granted)
        if !self.is_path_allowed(&resolved) {
            let scopes = self
                .allowed_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "access denied: '{}' is outside the granted scopes [{}]. Manage allowed directories/drives in the loopback dashboard under Access Scopes.",
                resolved.display(),
                scopes
            );
        }

        Ok(resolved)
    }

    fn is_protected_internal_secret(&self, resolved: &Path) -> bool {
        if self
            .protected_paths
            .iter()
            .any(|p| paths_equal(resolved, p))
        {
            return true;
        }
        // Also guard atomic temp files like `oauth_state.json.tmp.<pid>` inside laca's data_dir
        if path_is_within(resolved, &self.data_dir)
            && let Some(fname) = resolved.file_name().and_then(|n| n.to_str())
            && fname.to_lowercase().starts_with("oauth_state.json")
        {
            return true;
        }
        false
    }

    /// Returns `true` when `dir` is an overly broad non-project root (drive root, `/`, `$HOME`,
    /// or OS system directory without `.git`) so unscoped `RepoMap`/`Glob`/`Grep` calls can warn
    /// instead of crawling hundreds of thousands of unrelated files.
    pub fn is_broad_unscoped_root(&self, dir: &Path) -> bool {
        let canon = dunce::canonicalize(dir).unwrap_or_else(|_| lexical_clean(dir));
        // If the user genuinely initialized a git repo directly there, allow scanning it.
        if canon.join(".git").exists() {
            return false;
        }
        // Filesystem / drive root (e.g. `/`, `C:\`, `D:\`)
        if canon.parent().is_none() {
            return true;
        }
        // User's home directory without `.git`
        if let Some(home) = dirs::home_dir() {
            let canon_home = dunce::canonicalize(&home).unwrap_or_else(|_| lexical_clean(&home));
            if paths_equal(&canon, &canon_home) {
                return true;
            }
        }
        let low = canon.to_string_lossy().to_lowercase();
        let trimmed = low.trim_end_matches(['\\', '/']);
        matches!(
            trimmed,
            "" | "/" | "/usr" | "/etc" | "/var" | "/home" | "/users" | "c:\\windows" | "c:\\users" | "c:\\program files" | "c:\\program files (x86)"
        )
    }

    /// Guard against catastrophically destructive shell commands even when user confirmed.
    pub fn check_shell_command(&self, cmd: &str) -> Result<()> {
        if !self.block_destructive_shell {
            return Ok(());
        }
        let normalized = cmd.to_lowercase();
        let blocked_patterns = [
            "rm -rf /",
            "rm -rf /*",
            "rm -fr /",
            "rm -rf ~",
            "format-volume",
            "clear-disk",
            "diskpart",
            "mkfs.",
            "dd if=/dev/zero of=/dev/",
            ":(){ :|:& };:",
            "remove-item -recurse -force c:\\",
            "rd /s /q c:\\",
            "del /f /s /q c:\\",
        ];
        for pat in blocked_patterns {
            if normalized.contains(pat) {
                bail!(
                    "command blocked by local safety guardrail (matched '{}'). Disable `security.block_destructive_shell` only if intentional.",
                    pat
                );
            }
        }
        Ok(())
    }
}

/// True only if the direct TCP socket peer is loopback AND no reverse-proxy forwarding headers
/// indicate a tunneled/remote caller (prevents Tailscale Funnel / Cloudflared visitors from reaching local admin UI).
pub fn is_strict_local_request(peer: SocketAddr, headers: &HeaderMap) -> bool {
    if !peer.ip().is_loopback() {
        return false;
    }
    const PROXY_HEADERS: &[&str] = &[
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "forwarded",
        "cf-connecting-ip",
        "cf-ray",
        "tailscale-user-login",
        "x-real-ip",
    ];
    for h in PROXY_HEADERS {
        if headers.contains_key(*h) {
            return false;
        }
    }
    if let Some(host_val) = headers.get("host").and_then(|v| v.to_str().ok()) {
        let host = host_val
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "::1") {
            return false;
        }
    }
    true
}

/// Constant-time string comparison for bearer tokens and PINs.
pub fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    if a.len() != b.len() {
        return false;
    }
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Redact obvious high-risk secret patterns before returning file/command output if needed.
pub fn has_likely_secret(content: &str) -> Option<&'static str> {
    if content.contains("-----BEGIN PRIVATE KEY-----")
        || content.contains("-----BEGIN RSA PRIVATE KEY-----")
        || content.contains("-----BEGIN OPENSSH PRIVATE KEY-----")
    {
        return Some("private key material");
    }
    if content.contains("AKIA") && content.len() > 20 {
        for word in content.split_whitespace() {
            if word.starts_with("AKIA")
                && word.len() == 20
                && word.chars().all(|c| c.is_ascii_alphanumeric())
            {
                return Some("AWS access key ID");
            }
        }
    }
    None
}

pub fn normalize_scope_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    // Handle Windows bare drive letters like `D:` -> `D:\`
    let adjusted = if cfg!(windows)
        && trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    };
    let expanded = expand_tilde(&adjusted);
    if expanded.exists() {
        dunce::canonicalize(&expanded).unwrap_or_else(|_| lexical_clean(&expanded))
    } else {
        lexical_clean(&expanded)
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if raw == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    PathBuf::from(raw)
}

fn resolve_existing_or_parent(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(dunce::canonicalize(path)?);
    }
    let cleaned = lexical_clean(path);
    let mut existing = cleaned.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
        }
        match existing.parent() {
            Some(p) if !p.as_os_str().is_empty() => existing = p,
            _ => break,
        }
    }
    let mut base = if existing.exists() {
        dunce::canonicalize(existing)?
    } else {
        existing.to_path_buf()
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches(['\\', '/']))
    } else {
        a == b
    }
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    if cfg!(windows) {
        let p = path.to_string_lossy().replace('/', "\\").to_lowercase();
        let r_trimmed = root
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase()
            .trim_end_matches('\\')
            .to_string();
        if r_trimmed.is_empty() {
            return true;
        }
        p.trim_end_matches('\\') == r_trimmed
            || p.strip_prefix(&r_trimmed)
                .is_some_and(|rest| rest.starts_with('\\'))
    } else {
        path.starts_with(root)
    }
}

pub fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_any_directory_but_protects_oauth_state_and_devices() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("laca_data");
        let dir_a = tmp.path().join("project_a");
        let dir_b = tmp.path().join("project_b");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(data_dir.join("oauth_state.json"), "{}").unwrap();

        let guard = PathGuard::new(&data_dir, true);

        // Any relative or absolute directory works freely
        let ok_rel = guard.resolve_path("src/main.rs", &dir_a, AccessMode::Write);
        assert!(ok_rel.is_ok());

        let ok_other_dir = guard.resolve_path(
            &dir_b.join("notes.md").display().to_string(),
            &dir_a,
            AccessMode::Write,
        );
        assert!(ok_other_dir.is_ok());

        let ok_parent = guard.resolve_path("../project_b/file.txt", &dir_a, AccessMode::Read);
        assert!(ok_parent.is_ok());

        // laca's own OAuth state file is protected
        let oauth_file = data_dir.join("oauth_state.json").display().to_string();
        assert!(guard.resolve_path(&oauth_file, &dir_a, AccessMode::Read).is_err());
        assert!(guard.resolve_path(&oauth_file, &dir_a, AccessMode::Write).is_err());

        // Special POSIX device is blocked
        assert!(guard.resolve_path("/dev/zero", &dir_a, AccessMode::Read).is_err());
    }

    #[test]
    fn detects_broad_unscoped_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let proj = tmp.path().join("my-repo");
        std::fs::create_dir_all(&proj).unwrap();
        let guard = PathGuard::new(&data_dir, true);

        assert!(!guard.is_broad_unscoped_root(&proj));
        if let Some(home) = dirs::home_dir() {
            if !home.join(".git").exists() {
                assert!(guard.is_broad_unscoped_root(&home));
            }
        }
    }

    #[test]
    fn strict_local_rejects_forwarded_headers() {
        let loopback: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:3789".parse().unwrap());
        assert!(is_strict_local_request(loopback, &headers));

        headers.insert("x-forwarded-for", "1.2.3.4".parse().unwrap());
        assert!(!is_strict_local_request(loopback, &headers));
    }

    #[test]
    fn allowed_paths_restricts_access_and_empty_grants_all() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let allowed_dir = tmp.path().join("allowed");
        let sibling_dir = tmp.path().join("allowed_evil");
        let outside_dir = tmp.path().join("secret_outside");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(data_dir.join("oauth_state.json"), "{}").unwrap();

        let mut guard = PathGuard::with_allowed_paths(
            &data_dir,
            true,
            &[allowed_dir.display().to_string()],
        );
        assert!(guard.is_restricted());

        // Inside allowed scope works (existing and new nested file)
        assert!(guard.resolve_path("src/lib.rs", &allowed_dir, AccessMode::Write).is_ok());

        // Outside scope, sibling prefix trick, and `..` traversal are rejected
        assert!(guard.resolve_path("../secret_outside/a.txt", &allowed_dir, AccessMode::Read).is_err());
        assert!(guard.resolve_path(&sibling_dir.join("a.txt").display().to_string(), &allowed_dir, AccessMode::Read).is_err());
        assert!(guard.resolve_path(&outside_dir.join("a.txt").display().to_string(), &allowed_dir, AccessMode::Write).is_err());

        // Clearing allowed_paths restores full access (while keeping oauth_state.json protected)
        guard.set_allowed_paths(&[]);
        assert!(!guard.is_restricted());
        assert!(guard.resolve_path(&outside_dir.join("a.txt").display().to_string(), &allowed_dir, AccessMode::Read).is_ok());
        assert!(guard.resolve_path(&data_dir.join("oauth_state.json").display().to_string(), &allowed_dir, AccessMode::Read).is_err());
    }
}
