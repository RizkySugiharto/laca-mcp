pub mod autostart;
pub mod compress;
pub mod config;
pub mod lsp;
pub mod mcp;
pub mod oauth;
pub mod rag;
pub mod recommendations;
pub mod security;
pub mod skills;
pub mod state;
pub mod tools;
pub mod tunnel;
pub mod ui;
pub mod uninstall;
pub mod update;

/// Universal ASCII-safe `dialoguer` theme that renders cleanly across Windows `cmd.exe`,
/// PowerShell, Linux/macOS terminals, SSH sessions, CI logs, and AI coding agents.
pub fn cli_prompt_theme() -> dialoguer::theme::ColorfulTheme {
    use console::style;
    dialoguer::theme::ColorfulTheme {
        prompt_prefix: style("?".to_string()).for_stderr().yellow().bold(),
        prompt_suffix: style(">".to_string()).for_stderr().dim(),
        success_prefix: style("[OK]".to_string()).for_stderr().green().bold(),
        success_suffix: style(":".to_string()).for_stderr().dim(),
        error_prefix: style("[ERR]".to_string()).for_stderr().red().bold(),
        active_item_prefix: style(">".to_string()).for_stderr().green().bold(),
        inactive_item_prefix: style(" ".to_string()).for_stderr(),
        checked_item_prefix: style("[x]".to_string()).for_stderr().green().bold(),
        unchecked_item_prefix: style("[ ]".to_string()).for_stderr().dim(),
        picked_item_prefix: style(">".to_string()).for_stderr().green().bold(),
        unpicked_item_prefix: style(" ".to_string()).for_stderr(),
        ..dialoguer::theme::ColorfulTheme::default()
    }
}

#[cfg(test)]
mod cli_theme_tests {
    use super::cli_prompt_theme;
    use console::strip_ansi_codes;

    #[test]
    fn cli_prompt_theme_uses_universal_ascii_symbols() {
        let t = cli_prompt_theme();
        let fields = [
            t.prompt_prefix.to_string(),
            t.prompt_suffix.to_string(),
            t.success_prefix.to_string(),
            t.success_suffix.to_string(),
            t.error_prefix.to_string(),
            t.active_item_prefix.to_string(),
            t.inactive_item_prefix.to_string(),
            t.checked_item_prefix.to_string(),
            t.unchecked_item_prefix.to_string(),
            t.picked_item_prefix.to_string(),
            t.unpicked_item_prefix.to_string(),
        ];
        for raw in fields {
            let plain = strip_ansi_codes(&raw);
            assert!(
                plain.is_ascii(),
                "expected ASCII-only CLI prompt symbol, got: {plain:?}"
            );
        }
    }
}
