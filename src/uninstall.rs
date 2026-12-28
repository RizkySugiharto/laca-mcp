use crate::autostart;
use crate::config::AppConfig;
use crate::update::{InstallChannel, cleanup_old_binaries, detect_install_channel};
use anyhow::{Context, Result, bail};
use console::style;
use dialoguer::Confirm;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct UninstallOptions {
    pub dry_run: bool,
    pub yes: bool,
    pub purge: bool,
}

#[derive(Debug, Clone)]
pub struct UninstallPlan {
    pub exe_path: PathBuf,
    pub channel: InstallChannel,
    pub data_dir: PathBuf,
    pub data_dir_exists: bool,
    pub autostart_enabled: bool,
    pub autostart_path: Option<PathBuf>,
    pub npm_cache_dir: Option<PathBuf>,
    pub windows_path_entry: Option<PathBuf>,
    pub purge: bool,
}

/// Pure helper to remove `target_dir` from a semicolon-delimited Windows `Path` value.
/// Returns `Some(updated)` only if at least one entry was removed.
pub fn remove_dir_from_windows_path(current_path: &str, target_dir: &Path) -> Option<String> {
    let norm_target = normalize_win_path_entry(&target_dir.to_string_lossy());
    if norm_target.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    let mut removed_any = false;
    for part in current_path.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if normalize_win_path_entry(trimmed) == norm_target {
            removed_any = true;
        } else {
            kept.push(trimmed);
        }
    }
    if removed_any {
        Some(kept.join(";"))
    } else {
        None
    }
}

fn normalize_win_path_entry(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn default_npm_cache_root() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
            .map(|base| base.join("laca").join("bin"))
    } else {
        dirs::home_dir().map(|h| h.join(".cache").join("laca").join("bin"))
    }
}

fn windows_installer_bin_dir() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("laca").join("bin"))
}

pub fn build_uninstall_plan(exe_path: PathBuf, data_dir: PathBuf, purge: bool) -> UninstallPlan {
    let channel = detect_install_channel(&exe_path);
    let (autostart_enabled, autostart_path) = match autostart::autostart_status() {
        Ok((enabled, path)) => (enabled, Some(path)),
        Err(_) => (false, None),
    };
    let npm_cache_dir = default_npm_cache_root().filter(|p| p.exists());
    let windows_path_entry = if channel == InstallChannel::Standalone {
        windows_installer_bin_dir().filter(|dir| {
            exe_path
                .parent()
                .is_some_and(|parent| normalize_win_path_entry(&parent.to_string_lossy()) == normalize_win_path_entry(&dir.to_string_lossy()))
        })
    } else {
        None
    };

    UninstallPlan {
        exe_path,
        channel,
        data_dir_exists: data_dir.exists(),
        data_dir,
        autostart_enabled,
        autostart_path,
        npm_cache_dir,
        windows_path_entry,
        purge,
    }
}

fn print_plan(plan: &UninstallPlan) {
    println!("\n=== LACA Uninstall Plan ===");
    println!("Install channel: {}", plan.channel.label());
    println!("Executable:      {}", plan.exe_path.display());

    match plan.channel {
        InstallChannel::Standalone => {
            println!("Binary action:   remove {}", plan.exe_path.display());
        }
        InstallChannel::NpmCache => {
            println!("Binary action:   run `npm uninstall -g laca-mcp` (if globally installed)");
        }
        InstallChannel::CargoBin => {
            println!("Binary action:   run `cargo uninstall local-agentic-coding-assistant-mcp`");
        }
        InstallChannel::LocalBuild => {
            println!(
                "Binary action:   skip (local Cargo build in {})",
                plan.exe_path
                    .parent()
                    .unwrap_or(&plan.exe_path)
                    .display()
            );
        }
    }

    if plan.autostart_enabled {
        if let Some(ref p) = plan.autostart_path {
            println!("OS autostart:    remove {}", p.display());
        } else {
            println!("OS autostart:    disable");
        }
    } else {
        println!("OS autostart:    not enabled");
    }

    if let Some(ref win_dir) = plan.windows_path_entry {
        println!("User PATH:       remove {}", win_dir.display());
    }

    if plan.purge {
        if plan.data_dir_exists {
            println!(
                "User data dir:   DELETE {} (config.toml, OAuth tokens, spillovers, caches)",
                plan.data_dir.display()
            );
        } else {
            println!(
                "User data dir:   not present ({})",
                plan.data_dir.display()
            );
        }
        if let Some(ref cache_dir) = plan.npm_cache_dir {
            println!("Binary cache:    DELETE {}", cache_dir.display());
        }
    } else {
        println!(
            "User data dir:   KEEP {} (pass `--purge` to delete)",
            plan.data_dir.display()
        );
    }

    println!("System Tailscale: untouched (never uninstalled by laca)");
}

async fn warn_if_server_running(data_dir: &Path) {
    let cfg = AppConfig::load_or_default(data_dir).unwrap_or_default();
    let health_url = format!("http://{}:{}/health", cfg.server.host, cfg.server.port);
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(300))
        .build()
    else {
        return;
    };
    if let Ok(resp) = client.get(&health_url).send().await
        && resp.status().is_success()
    {
        println!(
            "\n{} A running `laca` server was detected at http://{}:{}/.",
            style("Warning:").yellow().bold(),
            cfg.server.host,
            cfg.server.port
        );
        println!("  `laca uninstall` will not force-kill it; stop the running server before or after uninstalling.");
    }
}

fn is_npm_global_installed() -> bool {
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    Command::new(npm)
        .args(["list", "-g", "laca-mcp", "--depth=0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn remove_windows_user_path_entry(target_dir: &Path) -> Result<bool> {
    let current_out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "[Environment]::GetEnvironmentVariable('Path', 'User')",
        ])
        .output()
        .context("failed reading Windows User PATH")?;
    if !current_out.status.success() {
        bail!("PowerShell failed reading User PATH");
    }
    let current = String::from_utf8_lossy(&current_out.stdout);
    let Some(updated) = remove_dir_from_windows_path(&current, target_dir) else {
        return Ok(false);
    };
    let escaped = updated.replace('\'', "''");
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("[Environment]::SetEnvironmentVariable('Path', '{escaped}', 'User')"),
        ])
        .status()
        .context("failed updating Windows User PATH")?;
    if !status.success() {
        bail!("PowerShell failed updating User PATH");
    }
    Ok(true)
}

#[cfg(not(windows))]
fn remove_windows_user_path_entry(_target_dir: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(windows)]
fn schedule_windows_self_delete(exe_path: &Path, remove_parent_if_empty: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let exe_str = exe_path.to_string_lossy().replace('"', "");
    let mut script = format!(r#"ping 127.0.0.1 -n 2 >NUL & del /F /Q "{exe_str}""#);
    if remove_parent_if_empty
        && let Some(parent) = exe_path.parent()
    {
        let parent_str = parent.to_string_lossy().replace('"', "");
        script.push_str(&format!(r#" & rmdir "{parent_str}" 2>NUL"#));
    }
    Command::new("cmd.exe")
        .args(["/C", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .context("failed scheduling post-exit Windows binary cleanup")?;
    Ok(())
}

fn is_laca_owned_bin_dir(dir: &Path) -> bool {
    let comps: Vec<String> = dir
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    comps.windows(2).any(|w| w[0] == "laca" && w[1] == "bin")
}

pub async fn run_uninstall_command(data_dir: &Path, opts: UninstallOptions) -> Result<()> {
    let current_exe =
        std::env::current_exe().context("failed determining current executable path")?;
    let canonical_exe = dunce::canonicalize(&current_exe).unwrap_or(current_exe);

    let mut plan = build_uninstall_plan(canonical_exe, data_dir.to_path_buf(), opts.purge);
    print_plan(&plan);
    warn_if_server_running(data_dir).await;

    if opts.dry_run {
        println!(
            "\n{} Dry run complete. No files or settings were modified.",
            style("-").cyan().bold()
        );
        return Ok(());
    }

    if !opts.yes {
        if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
            bail!("non-interactive terminal detected; re-run with `--yes` (or `--dry-run`)");
        }
        let theme = crate::cli_prompt_theme();
        let confirmed = Confirm::with_theme(&theme)
            .with_prompt("Proceed with uninstalling laca?")
            .default(false)
            .interact()?;
        if !confirmed {
            println!("Uninstall cancelled.");
            return Ok(());
        }

        if !plan.purge && plan.data_dir_exists {
            let purge_now = Confirm::with_theme(&theme)
                .with_prompt(format!(
                    "Also delete user data directory ({}) including config.toml and OAuth tokens?",
                    plan.data_dir.display()
                ))
                .default(false)
                .interact()?;
            plan.purge = purge_now;
        }
    }

    // 1. Disable OS autostart
    match autostart::disable_autostart() {
        Ok(true) => println!("{} Removed OS login autostart entry.", style("[OK]").green().bold()),
        Ok(false) => {}
        Err(err) => eprintln!("{} Could not disable autostart: {err:#}", style("!").yellow().bold()),
    }

    // 2. Clean up stale `.old` update artifacts
    cleanup_old_binaries();

    // 3. Remove Windows User PATH entry if installed by install.ps1
    if let Some(ref win_dir) = plan.windows_path_entry {
        match remove_windows_user_path_entry(win_dir) {
            Ok(true) => println!(
                "{} Removed {} from Windows User PATH.",
                style("[OK]").green().bold(),
                win_dir.display()
            ),
            Ok(false) => {}
            Err(err) => eprintln!(
                "{} Could not update Windows User PATH: {err:#}",
                style("!").yellow().bold()
            ),
        }
    }

    // 4. Optional purge of user data directory and binary caches
    if plan.purge {
        if plan.data_dir.exists() {
            std::fs::remove_dir_all(&plan.data_dir).with_context(|| {
                format!("failed removing data directory {}", plan.data_dir.display())
            })?;
            println!(
                "{} Deleted user data directory {}.",
                style("[OK]").green().bold(),
                plan.data_dir.display()
            );
        }
        if let Some(ref cache_dir) = plan.npm_cache_dir
            && cache_dir.exists()
            && !plan.exe_path.starts_with(cache_dir)
        {
            if let Err(err) = std::fs::remove_dir_all(cache_dir) {
                eprintln!(
                    "{} Could not fully remove binary cache {}: {err}",
                    style("!").yellow().bold(),
                    cache_dir.display()
                );
            } else {
                println!(
                    "{} Deleted binary cache {}.",
                    style("[OK]").green().bold(),
                    cache_dir.display()
                );
            }
        }
    }

    // 5. Channel-specific binary removal
    match plan.channel {
        InstallChannel::Standalone => {
            let remove_parent = plan
                .exe_path
                .parent()
                .is_some_and(is_laca_owned_bin_dir);
            #[cfg(windows)]
            {
                schedule_windows_self_delete(&plan.exe_path, remove_parent)?;
                println!(
                    "{} Scheduled removal of {} immediately after exit.",
                    style("[OK]").green().bold(),
                    plan.exe_path.display()
                );
            }
            #[cfg(not(windows))]
            {
                std::fs::remove_file(&plan.exe_path).with_context(|| {
                    format!("failed removing executable {}", plan.exe_path.display())
                })?;
                if remove_parent
                    && let Some(parent) = plan.exe_path.parent()
                {
                    let _ = std::fs::remove_dir(parent);
                }
                println!(
                    "{} Removed executable {}.",
                    style("[OK]").green().bold(),
                    plan.exe_path.display()
                );
            }
        }
        InstallChannel::NpmCache => {
            if is_npm_global_installed() {
                let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
                let status = Command::new(npm)
                    .args(["uninstall", "-g", "laca-mcp"])
                    .status()
                    .context("failed executing npm uninstall -g laca-mcp")?;
                if !status.success() {
                    bail!("`npm uninstall -g laca-mcp` exited with status {status}");
                }
                println!(
                    "{} Uninstalled global npm package `laca-mcp`.",
                    style("[OK]").green().bold()
                );
            } else {
                println!(
                    "{} Detected transient `npx` cache launcher (no global `laca-mcp` package installed).",
                    style("-").cyan().bold()
                );
            }
            if plan.purge {
                #[cfg(windows)]
                {
                    let _ = schedule_windows_self_delete(&plan.exe_path, true);
                    println!(
                        "{} Scheduled cached binary removal for {} after exit.",
                        style("[OK]").green().bold(),
                        plan.exe_path.display()
                    );
                }
                #[cfg(not(windows))]
                {
                    if let Some(ref cache_dir) = plan.npm_cache_dir
                        && cache_dir.exists()
                    {
                        let _ = std::fs::remove_dir_all(cache_dir);
                        println!(
                            "{} Deleted npm binary cache {}.",
                            style("[OK]").green().bold(),
                            cache_dir.display()
                        );
                    }
                }
            }
        }
        InstallChannel::CargoBin => {
            let status = Command::new("cargo")
                .args(["uninstall", "local-agentic-coding-assistant-mcp"])
                .status()
                .context("failed executing cargo uninstall")?;
            if !status.success() {
                bail!("`cargo uninstall local-agentic-coding-assistant-mcp` failed with status {status}");
            }
            println!(
                "{} Uninstalled `local-agentic-coding-assistant-mcp` via Cargo.",
                style("[OK]").green().bold()
            );
        }
        InstallChannel::LocalBuild => {
            println!(
                "{} Detected local Cargo build ({}); skipped deleting build output.",
                style("-").cyan().bold(),
                plan.exe_path.display()
            );
        }
    }

    println!("\n{} LACA uninstall finished.", style("[OK]").green().bold());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_dir_from_windows_path_handles_case_slashes_and_quotes() {
        let target = Path::new(r"C:\Users\dev\AppData\Local\laca\bin");
        let cur = r#"C:\Windows\System32;"C:/Users/DEV/AppData/Local/laca/bin\";C:\Tools"#;
        let updated = remove_dir_from_windows_path(cur, target).unwrap();
        assert_eq!(updated, r"C:\Windows\System32;C:\Tools");

        // No-op when entry is absent
        assert!(remove_dir_from_windows_path(r"C:\Windows\System32;C:\Tools", target).is_none());
    }

    #[test]
    fn build_uninstall_plan_detects_channels_and_purge_flag() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let local_plan = build_uninstall_plan(
            PathBuf::from(r"D:\repo\target\release\laca.exe"),
            data_dir.clone(),
            false,
        );
        assert_eq!(local_plan.channel, InstallChannel::LocalBuild);
        assert!(local_plan.data_dir_exists);
        assert!(!local_plan.purge);
        assert!(local_plan.windows_path_entry.is_none());

        let cargo_plan = build_uninstall_plan(
            PathBuf::from("/home/u/.cargo/bin/laca"),
            data_dir.clone(),
            true,
        );
        assert_eq!(cargo_plan.channel, InstallChannel::CargoBin);
        assert!(cargo_plan.purge);

        let npm_plan = build_uninstall_plan(
            PathBuf::from("/home/u/.cache/laca/bin/0.3.0/laca"),
            data_dir,
            false,
        );
        assert_eq!(npm_plan.channel, InstallChannel::NpmCache);
    }

    #[test]
    fn is_laca_owned_bin_dir_matches_only_laca_bin() {
        assert!(is_laca_owned_bin_dir(Path::new(r"C:\Users\u\AppData\Local\laca\bin")));
        assert!(is_laca_owned_bin_dir(Path::new("/home/u/.cache/laca/bin/0.3.0")));
        assert!(!is_laca_owned_bin_dir(Path::new("/home/u/.local/bin")));
        assert!(!is_laca_owned_bin_dir(Path::new("/usr/local/bin")));
    }

    #[tokio::test]
    async fn dry_run_does_not_delete_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let marker = data_dir.join("config.toml");
        std::fs::write(&marker, "# keep").unwrap();

        run_uninstall_command(
            &data_dir,
            UninstallOptions {
                dry_run: true,
                yes: true,
                purge: true,
            },
        )
        .await
        .unwrap();

        assert!(marker.exists());
    }
}
