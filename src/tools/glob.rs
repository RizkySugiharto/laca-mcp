use crate::security::AccessMode;
use crate::state::AppState;
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

const MAX_BATCH_PATTERNS: usize = 12;
const GLOB_DEADLINE: Duration = Duration::from_secs(12);

#[derive(Debug, Deserialize)]
struct GlobArgs {
    pattern: Option<String>,
    #[serde(default)]
    patterns: Vec<String>,
    path: Option<String>,
    max_results: Option<usize>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: GlobArgs = serde_json::from_value(raw_args).context("invalid Glob arguments")?;

    let mut pattern_list: Vec<String> = Vec::new();
    if !args.patterns.is_empty() {
        for p in args.patterns.into_iter().take(MAX_BATCH_PATTERNS) {
            if !p.trim().is_empty() {
                pattern_list.push(p);
            }
        }
    } else if let Some(p) = args.pattern.filter(|s| !s.trim().is_empty()) {
        pattern_list.push(p);
    }

    if pattern_list.is_empty() {
        anyhow::bail!("Glob requires either 'pattern' or a non-empty 'patterns' array");
    }

    let cwd = state.session_cwd(session_id);
    let root = match args.path.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            state.guard.read().resolve_path(p, &cwd, AccessMode::Read)?
        }
        _ => {
            if state.guard.read().is_broad_unscoped_root(&cwd) {
                anyhow::bail!(
                    "Current session CWD '{}' is a broad root directory (no .git found). Pass an explicit project `path` to Glob or switch directories first via `Bash(cwd=...)`.",
                    cwd.display()
                );
            }
            cwd
        }
    };

    if !root.is_dir() {
        anyhow::bail!("Glob path '{}' is not an existing directory", root.display());
    }

    let max_results = args.max_results.unwrap_or(100).clamp(1, 500);
    let is_batch = pattern_list.len() > 1;

    tokio::task::spawn_blocking(move || -> Result<String> {
        let mut matchers: Vec<(String, GlobMatcher)> = Vec::with_capacity(pattern_list.len());
        for raw_pat in &pattern_list {
            let norm = raw_pat.replace('\\', "/");
            let m = GlobBuilder::new(&norm)
                .literal_separator(false)
                .build()
                .with_context(|| format!("invalid glob pattern '{raw_pat}'"))?
                .compile_matcher();
            matchers.push((norm, m));
        }

        let explicit_hints = format!(
            "{} {}",
            root.to_string_lossy().to_lowercase(),
            pattern_list.join(" ").to_lowercase()
        );

        let mut per_pattern: Vec<Vec<(u64, String)>> = vec![Vec::new(); matchers.len()];
        let deadline = Instant::now() + GLOB_DEADLINE;
        let mut timed_out = false;

        let walker = WalkBuilder::new(&root)
            .hidden(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .filter_entry(move |e| {
                if e.depth() == 0 {
                    return true;
                }
                let name = e.file_name().to_string_lossy();
                if e.file_type().is_some_and(|ft| ft.is_dir())
                    && is_artifact_dir(&name)
                    && !explicit_hints.contains(&name.to_lowercase())
                {
                    return false;
                }
                true
            })
            .build();

        for entry in walker.flatten() {
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            let mut mtime_cached: Option<u64> = None;
            for (idx, (norm, matcher)) in matchers.iter().enumerate() {
                if matcher.is_match(&rel) || (!norm.contains('/') && matcher.is_match(&file_name)) {
                    let mtime = *mtime_cached.get_or_insert_with(|| {
                        entry
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0)
                    });
                    per_pattern[idx].push((mtime, rel.clone()));
                }
            }
        }

        if !is_batch {
            let mut matches = per_pattern.into_iter().next().unwrap_or_default();
            matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let total = matches.len();
            if total == 0 {
                return Ok("No files found".to_string());
            }
            let truncated = total > max_results;
            let shown: Vec<String> = matches
                .into_iter()
                .take(max_results)
                .map(|(_, p)| p)
                .collect();
            let mut out = shown.join("\n");
            if truncated {
                out.push_str(&format!(
                    "\n\n[Truncated: showing {max_results} of {total} matching files; narrow pattern or path]"
                ));
            }
            if timed_out {
                out.push_str("\n[Walk stopped at 12s deadline]");
            }
            return Ok(out);
        }

        let per_cap = (max_results / pattern_list.len().max(1)).clamp(15, max_results);
        let mut sections = Vec::with_capacity(pattern_list.len());
        for (idx, pat) in pattern_list.iter().enumerate() {
            let mut matches = std::mem::take(&mut per_pattern[idx]);
            matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let total = matches.len();
            if total == 0 {
                sections.push(format!("### Pattern `{pat}` (0 matches)"));
            } else {
                let shown: Vec<String> = matches
                    .into_iter()
                    .take(per_cap)
                    .map(|(_, p)| p)
                    .collect();
                let suffix = if total > per_cap {
                    format!("\n... (+{} more)", total - per_cap)
                } else {
                    String::new()
                };
                sections.push(format!(
                    "### Pattern `{pat}` ({total} match(es))\n{}{suffix}",
                    shown.join("\n")
                ));
            }
        }
        let mut out = format!(
            "=== Batch Glob ({} patterns) ===\n\n{}",
            pattern_list.len(),
            sections.join("\n\n")
        );
        if timed_out {
            out.push_str("\n\n[Walk stopped at 12s deadline]");
        }
        Ok(out)
    })
    .await
    .context("glob worker panicked")?
}

fn is_artifact_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".jj"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".output"
            | ".netlify"
            | ".vercel"
            | ".vite"
            | ".tanstack"
            | "coverage"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".worktrees"
            | ".cache"
            | ".turbo"
    )
}
