# `src/recommendations/` Agent Guide

Scoped rules for LACA's plug-and-play **Recommended MCP Catalog** (`src/recommendations/`). Read root [AGENTS.md](../../AGENTS.md), [CONTEXT.md](../../CONTEXT.md), and [ADR-0014](../../docs/adr/ADR-0014-plug-and-play-mcp-recommendations-and-dep-installer.md) before editing.

## Architecture Contract

1. **Two-step plug-and-play registration**:
   - Create `src/recommendations/<slug>.rs` with a struct implementing `RecommendedMcp`.
   - Add `Box::new(<slug>::<PluginType>)` to `builtin_recommendations()` in `src/recommendations/mod.rs`.
   - Do not duplicate CLI, prompt, dependency-check, or `config.toml` logic inside individual plugins.
2. **Explicit user confirmation before host mutations**:
   - Every OS package-manager install (`winget`, `choco`, `scoop`, `brew`, `apt-get`, `dnf`, `pacman`) and npm package pre-cache must require interactive confirmation via `dialoguer::Confirm` (or explicit `--yes` / `-y` CLI opt-in).
   - Never silently run package managers or overwrite `config.toml` without confirmation when unchecking a previously configured recommendation.
3. **Cross-platform, session-aware dependencies & script runtimes**:
   - Always derive prerequisites from the injected `PlatformEnv` (`TargetOs` + `LinuxSession`) rather than hardcoding `cfg!(...)` inside `dependencies()` so every OS and Linux X11/Wayland branch stays deterministically unit-testable on any host.
   - Deduplicate shared prerequisites (e.g. `NodeRuntime { min_major }` keeps the highest required major version; `PythonRuntime { min_major, min_minor }` filters broken Windows Store aliases; `ChromeBrowser` checks standard Windows/macOS/Linux Chrome/Chromium install paths plus `PATH`) across setup runtime checks (`ensure_script_runtimes_for_setup`) and selected MCPs so users are prompted at most once per dependency.
   - When `ChromeBrowser` is missing in interactive mode (without `--yes`), confirm the user still wants to install the dependent MCP server (`default: false`) BEFORE offering the Chrome package-manager install command.
   - Plugins that need per-server setup choices (such as `chrome-devtools-mcp`'s `--autoConnect` / managed / `--headless` selector) implement `configure_server_spec(existing, interactive)` and preserve custom user flags on re-runs.
4. **Safe npm pre-caching & Windows PATH hygiene**:
   - Always check `PATHEXT` extensions (`.exe`, `.cmd`, `.bat`) before extensionless files on Windows (`find_in_dirs`) so `npm` / `npx` never match extensionless POSIX shell shims (`C:\Program Files\nodejs\npm`).
   - Prefer running `npm-cli.js` directly via `node` for `npm exec --yes --package=<pkg> -- node -e "process.exit(0)"` (avoiding `cmd /C` quoting issues with spaces in `Program Files` and never starting an interactive stdio server that hangs on stdin). Verify `resolve_stdio_launch(..., true)` hits `node-cache` afterward.
   - Never pass `--omit=optional` when pre-caching packages that ship platform-specific native NAPI binaries.
   - Set generous `init_timeout_ms` (e.g. `180_000`) for heavy npm plugins, paired with `DownstreamMcpHub`'s automatic `180s` floor on cold uncached `npx`/`cmd-wrapper` launches.
5. **Graceful missing-dependency fallback**:
   - If a user declines an auto-install or the package manager fails, print the dependency's `manual_hint()`, and in interactive mode ask (`default: false`) whether to save the `[downstream_mcp.servers.<id>]` entry anyway.
