use anyhow::{Context, Result};
use std::path::PathBuf;

/// Configure OS login autostart for `laca start` (Windows Startup VBS / macOS LaunchAgent / Linux XDG .desktop).
pub fn enable_autostart() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot determine laca executable path")?;
    if cfg!(windows) {
        let startup = dirs::data_dir()
            .context("cannot locate AppData\\Roaming")?
            .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup\\laca-mcp.vbs");
        if let Some(p) = startup.parent() {
            std::fs::create_dir_all(p)?;
        }
        let script = format!(
            "Set WshShell = CreateObject(\"WScript.Shell\")\r\nWshShell.Run \"\"\"{}\"\" start\", 0, False\r\n",
            exe.display()
        );
        std::fs::write(&startup, script)?;
        Ok(startup)
    } else if cfg!(target_os = "macos") {
        let plist = dirs::home_dir()
            .context("cannot locate home dir")?
            .join("Library/LaunchAgents/dev.laca.mcp.plist");
        if let Some(p) = plist.parent() {
            std::fs::create_dir_all(p)?;
        }
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.laca.mcp</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>start</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
"#,
            exe.display()
        );
        std::fs::write(&plist, xml)?;
        Ok(plist)
    } else {
        let desktop = dirs::config_dir()
            .context("cannot locate XDG config dir")?
            .join("autostart/laca-mcp.desktop");
        if let Some(p) = desktop.parent() {
            std::fs::create_dir_all(p)?;
        }
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=LACA MCP Server\nExec=\"{}\" start\nHidden=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        std::fs::write(&desktop, content)?;
        Ok(desktop)
    }
}

pub fn disable_autostart() -> Result<bool> {
    let path = autostart_file_path()?;
    if path.exists() {
        std::fs::remove_file(&path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn autostart_status() -> Result<(bool, PathBuf)> {
    let path = autostart_file_path()?;
    Ok((path.exists(), path))
}

fn autostart_file_path() -> Result<PathBuf> {
    if cfg!(windows) {
        Ok(dirs::data_dir()
            .context("cannot locate AppData\\Roaming")?
            .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup\\laca-mcp.vbs"))
    } else if cfg!(target_os = "macos") {
        Ok(dirs::home_dir()
            .context("cannot locate home dir")?
            .join("Library/LaunchAgents/dev.laca.mcp.plist"))
    } else {
        Ok(dirs::config_dir()
            .context("cannot locate XDG config dir")?
            .join("autostart/laca-mcp.desktop"))
    }
}
