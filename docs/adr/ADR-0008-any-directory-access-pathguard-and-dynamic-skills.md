# ADR-0008: Unrestricted Any-Directory Access, `PathGuard` Invariants, Dynamic Per-CWD Skills, and Broad-Root Guard

- **Status**: Accepted *(supersedes initial workspace-scoped design from v0.1 prototype)*
- **Date**: 2026-12-22
- **Context**: The initial v0.1 prototype confined file operations to a configured `workspaces` allowlist and prompted for a workspace directory during `laca setup`. In real personal use — connecting Gemini Web to a developer's machine across multiple projects, drives (`C:\`, `D:\`), and folders — a fixed workspace list forces users to restart/reconfigure `laca` every time they switch repositories and adds an unnecessary prompt to `laca setup`.

## Decision

1. **Remove the workspace restriction feature completely**: Delete `workspaces` and `extra_readonly_roots` from `AppConfig` (`src/config.rs`) and remove `--workspace` / `-w` from every CLI subcommand (`src/main.rs`). Legacy `config.toml` files containing `workspaces` remain parseable via serde's default unknown-field tolerance.
2. **Replace `WorkspaceGuard` with `PathGuard` (`src/security.rs`)**: Allow reading and writing any directory on the host while enforcing three non-negotiable guardrails:
   - Unconditionally block `<data_dir>/oauth_state.json` and any `oauth_state.json*` temp sibling inside `<data_dir>`.
   - Block special OS devices (`/dev/zero`, `/dev/random`, `/dev/urandom`, `/dev/full`, `/dev/stdin`, `/dev/tty`, `/dev/console`, `/dev/fd/*`, `/proc/*`, raw `\\.\*` and `\\?\GLOBALROOT*`).
   - Keep `security.block_destructive_shell` and `security.require_read_before_edit` active.
3. **Track dynamic Session CWD**: Start sessions at `AppConfig::default_session_cwd()` (launch dir, or `$HOME` if launched from OS system dirs); persist `cwd` whenever `Bash` receives `cwd` **or** a foreground PowerShell/POSIX command executes `cd` / `Set-Location` (via an ephemeral per-command CWD capture file in `<data_dir>/tmp/`). Also accept explicit `cwd` on `Monitor`, `Agent`, and deferred git built-ins.
4. **Dynamic two-tier `SkillRegistry` (`src/skills.rs`)**: Cache global skills (`~/.agents/skills`, `~/.gemini/config/skills`, `~/.claude/skills`, `~/.openclaude/skills`) at startup and merge project-local `.agents/skills` / `.claude/skills` / `.openclaude/skills` on the fly from the session's active CWD (walking up to `.git`, stopping before `$HOME`).
5. **Broad-Root Guard (`is_broad_unscoped_root`)**: Prevent unscoped `RepoMap`, `Glob`, and `Grep` calls (omitted `path`) from accidentally crawling `$HOME`, drive roots (`C:\`, `/`), or OS dirs without `.git`, returning a clear hint to pass `path` or switch CWD first.

## Alternatives Considered

1. **Keep workspace allowlist as a setup prompt**: Adds friction during onboarding and every time the user switches projects.
2. **Keep a hidden `security.allowed_roots` config flag**: Adds dead-weight branching and dual mental models when the owner explicitly wants full machine-wide access behind OAuth 2.1 + PIN.
3. **Allow unscoped `RepoMap`/`Glob` on `$HOME` / `C:\`**: Risk of hanging scans over hundreds of thousands of unrelated files (`AppData`, `Downloads`, system dirs).

## Consequences

- **Positive**: Zero-friction multi-project workflow matching local `openclaude` / `agy`, project-local skills work automatically when changing directories, and `laca`'s own OAuth secrets remain untouchable.
- **Negative / Trade-offs**: Increases the value of strong OAuth 2.1 + PIN authentication and transparent full-access disclosure on `/oauth/authorize` and the loopback dashboard.
