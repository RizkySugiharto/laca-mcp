use crate::compress::truncate_line;
use crate::security::AccessMode;
use crate::state::AppState;
use anyhow::{Context, Result};
use futures_util::future::join_all;
use globset::GlobBuilder;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_GREP_INLINE_CHARS: usize = 20_000;
const MAX_BATCH_QUERIES: usize = 12;
const PER_QUERY_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Deserialize)]
struct GrepQuery {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    output_mode: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    multiline: bool,
    context: Option<usize>,
    head_limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct GrepArgs {
    pattern: Option<String>,
    path: Option<String>,
    glob: Option<String>,
    output_mode: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    multiline: bool,
    context: Option<usize>,
    head_limit: Option<usize>,
    offset: Option<usize>,
    /// Optional batch of up to 12 regex searches executed concurrently in one tool call.
    #[serde(default)]
    queries: Vec<GrepQuery>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: GrepArgs = serde_json::from_value(raw_args).context("invalid Grep arguments")?;

    if !args.queries.is_empty() {
        let count = args.queries.len().min(MAX_BATCH_QUERIES);
        let default_path = args.path.clone();
        let default_glob = args.glob.clone();
        let futs = args
            .queries
            .into_iter()
            .take(MAX_BATCH_QUERIES)
            .enumerate()
            .map(|(idx, mut q)| {
                if q.path.is_none() {
                    q.path = default_path.clone();
                }
                if q.glob.is_none() {
                    q.glob = default_glob.clone();
                }
                let st = state.clone();
                let sid = session_id.to_string();
                async move {
                    let header = format!(
                        "### Query {}/{}: /{}/{}",
                        idx + 1,
                        count,
                        q.pattern,
                        q.glob
                            .as_deref()
                            .map(|g| format!(" (glob={g})"))
                            .unwrap_or_default()
                    );
                    match run_single_grep(st, &sid, q, 6_000).await {
                        Ok(body) => format!("{header}\n{body}"),
                        Err(err) => format!("{header}\nError: {err:#}"),
                    }
                }
            });

        let sections = join_all(futs).await;
        let combined = format!(
            "=== Batch Grep ({count} queries) ===\n\n{}",
            sections.join("\n\n")
        );
        return Ok(state.spillovers.compact_or_spill(
            "Grep:batch",
            "batch grep",
            &combined,
            MAX_GREP_INLINE_CHARS,
        ));
    }

    let pattern = args
        .pattern
        .filter(|s| !s.is_empty())
        .context("Grep requires either 'pattern' or a non-empty 'queries' array")?;

    run_single_grep(
        state,
        session_id,
        GrepQuery {
            pattern,
            path: args.path,
            glob: args.glob,
            output_mode: args.output_mode,
            case_insensitive: args.case_insensitive,
            multiline: args.multiline,
            context: args.context,
            head_limit: args.head_limit,
            offset: args.offset,
        },
        MAX_GREP_INLINE_CHARS,
    )
    .await
}

async fn run_single_grep(
    state: Arc<AppState>,
    session_id: &str,
    q: GrepQuery,
    max_inline_chars: usize,
) -> Result<String> {
    let cwd = state.session_cwd(session_id);
    let target = match q.path.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            state.guard.read().resolve_path(p, &cwd, AccessMode::Read)?
        }
        _ => {
            if state.guard.read().is_broad_unscoped_root(&cwd) {
                anyhow::bail!(
                    "Current session CWD '{}' is a broad root directory (no .git found). Pass an explicit project `path` to Grep or switch directories first via `Bash(cwd=...)`.",
                    cwd.display()
                );
            }
            cwd.clone()
        }
    };

    if !target.exists() {
        anyhow::bail!("Grep path does not exist: {}", target.display());
    }

    let mode = q
        .output_mode
        .clone()
        .unwrap_or_else(|| "files_with_matches".to_string());
    let head_limit = q.head_limit.unwrap_or(250).clamp(1, 1000);
    let offset = q.offset.unwrap_or(0);
    let ctx_lines = q.context.unwrap_or(0).min(10);
    let pattern = q.pattern.clone();
    let glob_str = q.glob.clone();
    let case_insensitive = q.case_insensitive;
    let multiline = q.multiline;

    let raw_out = tokio::task::spawn_blocking(move || -> Result<String> {
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(case_insensitive)
            .multi_line(multiline)
            .dot_matches_new_line(multiline)
            .build(&pattern)
            .with_context(|| format!("invalid regex '{pattern}'"))?;

        let glob_matcher = match glob_str.as_deref() {
            Some(g) if !g.trim().is_empty() => Some(
                GlobBuilder::new(&g.replace('\\', "/"))
                    .literal_separator(false)
                    .build()
                    .with_context(|| format!("invalid glob filter '{g}'"))?
                    .compile_matcher(),
            ),
            _ => None,
        };

        let explicit_glob = glob_str.is_some();
        let base_root = if target.is_file() {
            target.parent().unwrap_or(&target).to_path_buf()
        } else {
            target.clone()
        };

        let rows: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let total_occurrences = Arc::new(AtomicUsize::new(0));
        let timed_out = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + PER_QUERY_DEADLINE;
        let stop_cap = offset.saturating_add(head_limit).saturating_add(1);

        if target.is_file() {
            let rel = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| target.display().to_string());
            let mut searcher = build_searcher(multiline, &mode, ctx_lines);
            search_one_file(
                &mut searcher,
                &matcher,
                &target,
                &rel,
                &mode,
                stop_cap,
                &rows,
                &total_occurrences,
            );
        } else {
            let mut wb = WalkBuilder::new(&target);
            wb.hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .threads(num_walk_threads());

            let explicit_target_lc = target.to_string_lossy().to_lowercase();
            wb.filter_entry(move |e| {
                // Never filter out the explicitly supplied search root itself.
                if e.depth() == 0 {
                    return true;
                }
                let name = e.file_name().to_string_lossy();
                if e.file_type().is_some_and(|ft| ft.is_dir()) {
                    if is_noisy_dir(&name) && !explicit_target_lc.contains(&name.to_lowercase()) {
                        return false;
                    }
                    return true;
                }
                if !explicit_glob && is_noisy_file(&name) {
                    return false;
                }
                true
            });

            let walker = wb.build_parallel();
            walker.run(|| {
                let matcher = matcher.clone();
                let glob_matcher = glob_matcher.clone();
                let base_root = base_root.clone();
                let mode = mode.clone();
                let rows = rows.clone();
                let total_occurrences = total_occurrences.clone();
                let timed_out = timed_out.clone();
                let mut searcher = build_searcher(multiline, &mode, ctx_lines);

                Box::new(move |entry_res| {
                    if Instant::now() >= deadline {
                        timed_out.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    if mode != "count" && rows.lock().len() >= stop_cap {
                        return WalkState::Quit;
                    }
                    let Ok(entry) = entry_res else {
                        return WalkState::Continue;
                    };
                    if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                        return WalkState::Continue;
                    }
                    let path = entry.path();
                    // Skip very large generated text files (>4 MiB) unless explicitly single-file targeted
                    if entry.metadata().is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
                        return WalkState::Continue;
                    }
                    let rel = path
                        .strip_prefix(&base_root)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    if let Some(ref gm) = glob_matcher {
                        let fname = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        if !gm.is_match(&rel) && !gm.is_match(&fname) {
                            return WalkState::Continue;
                        }
                    }

                    search_one_file(
                        &mut searcher,
                        &matcher,
                        path,
                        &rel,
                        &mode,
                        stop_cap,
                        &rows,
                        &total_occurrences,
                    );

                    if mode != "count" && rows.lock().len() >= stop_cap {
                        WalkState::Quit
                    } else {
                        WalkState::Continue
                    }
                })
            });
        }

        let mut collected = rows.lock().clone();
        if collected.is_empty() {
            if timed_out.load(Ordering::Relaxed) {
                return Ok(format!(
                    "No matches found for pattern '{pattern}' before 15s search deadline. Pass a narrower `path` or `glob`."
                ));
            }
            return Ok(format!("No matches found for pattern '{pattern}'."));
        }

        // Deterministic ordering after parallel walk
        collected.sort();
        let total_rows = collected.len();
        let page: Vec<String> = collected.into_iter().skip(offset).take(head_limit).collect();

        let occ = total_occurrences.load(Ordering::Relaxed);
        let header = match mode.as_str() {
            "files_with_matches" => format!("Found {} matching file(s):\n", total_rows),
            "count" => format!(
                "Found {} total occurrence(s) across {} file(s):\n",
                occ, total_rows
            ),
            _ => format!("Showing {} line(s) (offset={offset}):\n", page.len()),
        };

        let mut out = format!("{header}{}", page.join("\n"));
        if total_rows > offset + page.len() {
            out.push_str(&format!(
                "\n\n[More matches exist; pass offset={} or narrow path/glob]",
                offset + page.len()
            ));
        }
        if timed_out.load(Ordering::Relaxed) {
            out.push_str(
                "\n\n[Search stopped at 15s safety budget; pass a narrower `path` or `glob` for exhaustive results]",
            );
        }
        Ok(out)
    })
    .await
    .context("grep worker panicked")??;

    Ok(state
        .spillovers
        .compact_or_spill("Grep", &q.pattern, &raw_out, max_inline_chars))
}

fn build_searcher(multiline: bool, mode: &str, ctx_lines: usize) -> grep_searcher::Searcher {
    SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .multi_line(multiline)
        .before_context(if mode == "content" { ctx_lines } else { 0 })
        .after_context(if mode == "content" { ctx_lines } else { 0 })
        .build()
}

#[allow(clippy::too_many_arguments)]
fn search_one_file(
    searcher: &mut grep_searcher::Searcher,
    matcher: &grep_regex::RegexMatcher,
    file_path: &std::path::Path,
    rel: &str,
    mode: &str,
    stop_cap: usize,
    rows: &Mutex<Vec<String>>,
    total_occurrences: &AtomicUsize,
) {
    match mode {
        "files_with_matches" => {
            let mut matched = false;
            let _ = searcher.search_path(
                matcher,
                file_path,
                UTF8(|_, _| {
                    matched = true;
                    Ok(false)
                }),
            );
            if matched {
                let mut guard = rows.lock();
                if guard.len() < stop_cap {
                    guard.push(rel.to_string());
                }
            }
        }
        "count" => {
            let mut count = 0usize;
            let _ = searcher.search_path(
                matcher,
                file_path,
                UTF8(|_, _| {
                    count += 1;
                    Ok(true)
                }),
            );
            if count > 0 {
                total_occurrences.fetch_add(count, Ordering::Relaxed);
                rows.lock().push(format!("{rel}:{count}"));
            }
        }
        _ => {
            let mut local_hits = Vec::new();
            let _ = searcher.search_path(
                matcher,
                file_path,
                UTF8(|lnum, line| {
                    let cleaned = truncate_line(line.trim_end_matches(['\r', '\n']), 500);
                    local_hits.push(format!("{rel}:{lnum}:{cleaned}"));
                    Ok(local_hits.len() < 200)
                }),
            );
            if !local_hits.is_empty() {
                total_occurrences.fetch_add(local_hits.len(), Ordering::Relaxed);
                let mut guard = rows.lock();
                for h in local_hits {
                    if guard.len() >= stop_cap {
                        break;
                    }
                    guard.push(h);
                }
            }
        }
    }
}

fn is_noisy_dir(name: &str) -> bool {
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
            | "vendor"
            | ".worktrees"
            | ".cache"
            | ".turbo"
            | ".parcel-cache"
            | ".pnpm-store"
    )
}

fn is_noisy_file(name: &str) -> bool {
    let low = name.to_lowercase();
    matches!(
        low.as_str(),
        "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "cargo.lock" | "bun.lock" | "composer.lock"
    ) || low.ends_with(".min.js")
        || low.ends_with(".min.css")
        || low.ends_with(".min.mjs")
        || low.ends_with(".min.cjs")
        || low.ends_with(".map")
        || low.ends_with(".bundle.js")
}

fn num_walk_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4)
}
