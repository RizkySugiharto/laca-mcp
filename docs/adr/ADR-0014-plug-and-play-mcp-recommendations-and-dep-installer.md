# ADR-0014: Plug-and-Play MCP Recommendations Catalog and Confirmed Dependency Installer

- **Status**: Accepted
- **Date**: 2026-12-27
- **Context**: Users setting up `laca` often want curated companion MCP servers (starting with `@zavora-ai/computer-use-mcp` for cross-platform desktop GUI control) without hand-editing `config.toml` or hunting down OS-specific prerequisites (Node.js 20+, Linux X11/Wayland utilities). Hardcoding individual servers into `src/main.rs` would bloat the CLI and make adding future recommendations brittle.

## Decision

1. **Plug-and-play `RecommendedMcp` extension module (`src/recommendations/`)**:
   - Define the `RecommendedMcp` trait (`id`, `display_name`, `summary`, `repo_url`, `dependencies(&PlatformEnv)`, `npm_warmup_package`, `server_spec`, `configure_server_spec`, `post_install_notes`) and a central `builtin_recommendations()` registry in `src/recommendations/mod.rs`.
   - Keep each recommended MCP self-contained in its own file (`src/recommendations/computer_use.rs` for `@zavora-ai/computer-use-mcp` and `src/recommendations/chrome_devtools.rs` for `chrome-devtools-mcp`). Adding future recommendations requires creating one plugin file and appending one entry to `builtin_recommendations()`.
2. **Interactive MultiSelect menu + standalone CLI**:
   - Add a `dialoguer::MultiSelect` step (`↑`/`↓` move, `Space` select, `Enter` submit, `Esc` skip) inside `laca setup` (now 4 interactive steps, plus `--recommend <id>` and `-y`/`--yes` for scripted runs).
   - Add a standalone `laca recommend` subcommand (`--list`, `--install <id>`, `-y`/`--yes`, `--non-interactive`) so users can browse or update recommended MCPs anytime without re-running tunnel setup.
   - Persist selections under `[downstream_mcp.servers.<id>]` in `config.toml`. Pre-check already-configured entries on re-runs and ask explicit confirmation before removing unchecked recommendations.
3. **Cross-platform prerequisite detection and confirmed auto-install (`src/recommendations/deps.rs`)**:
   - Probe `DependencySpec::NodeRuntime { min_major }` (`node --version` + `npx`), `DependencySpec::ChromeBrowser` (Windows/macOS/Linux Chrome/Chromium install paths + `PATH`), and `DependencySpec::SystemBinary` across `PATH` using an injectable `PlatformEnv` (`Windows`, `MacOs`, `Linux` with `X11`/`Wayland` session detection).
   - When `ChromeBrowser` is missing in interactive mode (without `--yes`), confirm the user still wants to install the dependent MCP server before offering to install Chrome.
   - Deduplicate missing prerequisites across multiple selected MCPs, display the exact OS package-manager command (`winget`/`choco`/`scoop`, `brew`, `apt-get`/`dnf`/`pacman`), and request confirmation per missing dependency before executing with inherited stdio.
   - If a dependency is declined or fails to install, print manual instructions and ask whether to save the MCP config anyway (default: No).
   - Offer confirmed npm pre-caching via `node <npm-cli.js> exec --yes --package=<pkg> -- node -e "process.exit(0)"` (falling back to `PATHEXT`-prioritized `npm.cmd`/`npm`) so platform `optionalDependencies` populate the local `_npx` cache consumed by `DownstreamMcpHub::resolve_npx_cache` without Windows POSIX-shim/quoting errors or stdio hangs, and verify `node-cache` resolution immediately afterward.
   - Pair `ComputerUseMcp`'s `init_timeout_ms = Some(180_000)` with a global `180s` minimum `init_timeout` floor in `DownstreamMcpHub` whenever an `npx` server launches cold (`npx` / `cmd-wrapper` mode), while keeping the fast 60s default for cached `node-cache` launches.

## Alternatives Considered

1. **Inline server definitions in `src/main.rs`**: Harder to test per-OS logic and couples CLI flow to individual MCP details.
2. **Running `npx -y <pkg> --help` to pre-cache**: Unsafe because MCP stdio servers often ignore `--help` and block indefinitely waiting on stdin.
3. **Silent automatic package-manager installation**: Violates user consent on host system package changes.

## Consequences

- **Positive**: Adding new curated MCP servers takes two lines of wiring plus one plugin module; interactive setup stays fast and safe; all OS/session dependency branches are unit-tested deterministically.
- **Negative / Trade-offs**: Package managers vary across Linux distributions (unsupported distros fall back cleanly to printed manual hints), and newly installed Windows Node.js binaries may require opening a new shell if not yet in the parent process `PATH` (mitigated by probing `%ProgramFiles%\nodejs`).
