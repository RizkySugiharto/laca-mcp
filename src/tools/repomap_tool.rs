use crate::rag::repomap::{RepoMapRequest, build_repo_map};
use crate::security::AccessMode;
use crate::state::AppState;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct RepoMapArgs {
    query: Option<String>,
    path: Option<String>,
    #[serde(default)]
    focus_files: Vec<String>,
    #[serde(default)]
    focus_symbols: Vec<String>,
    max_tokens: Option<usize>,
    #[serde(default)]
    include_snippets: bool,
    context_lines: Option<usize>,
    max_snippets: Option<usize>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: RepoMapArgs =
        serde_json::from_value(raw_args).context("invalid RepoMap arguments")?;
    let cwd = state.session_cwd(session_id);
    let root = match args.path.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            state.guard.read().resolve_path(p, &cwd, AccessMode::Read)?
        }
        _ => {
            if state.guard.read().is_broad_unscoped_root(&cwd) {
                anyhow::bail!(
                    "Current session CWD '{}' is a broad root directory (no .git found). Pass an explicit repository `path` to RepoMap or switch directories first via `Bash(cwd=...)`.",
                    cwd.display()
                );
            }
            cwd
        }
    };

    let rag_cfg = state.config.read().rag.clone();
    let cache_dir = state.data_dir.join("cache");
    let default_tokens = if args.include_snippets { 2048 } else { 1024 };
    let max_tokens = args.max_tokens.unwrap_or(default_tokens);

    build_repo_map(RepoMapRequest {
        root: &root,
        cache_dir: &cache_dir,
        max_tokens,
        focus_files: &args.focus_files,
        focus_symbols: &args.focus_symbols,
        query: args.query.as_deref(),
        include_snippets: args.include_snippets,
        context_lines: args.context_lines.unwrap_or(3),
        max_snippets: args.max_snippets.unwrap_or(6),
        rag_cfg: &rag_cfg,
    })
    .await
}
