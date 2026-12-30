use crate::security::AccessMode;
use crate::state::{AppState, ReadRecord, UndoSnapshot};
use crate::tools::bash;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use similar::TextDiff;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_BATCH_EDITS: usize = 30;

#[derive(Debug, Deserialize)]
struct EditHunk {
    file_path: Option<String>,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Debug, Deserialize)]
struct EditArgs {
    file_path: Option<String>,
    old_string: Option<String>,
    new_string: Option<String>,
    #[serde(default)]
    replace_all: bool,
    /// Optional multi-hunk / multi-file edit batch executed in a single tool call.
    #[serde(default)]
    edits: Vec<EditHunk>,
    /// Continue applying other files' edits if one file fails (default false = atomic per-file check first).
    #[serde(default)]
    best_effort: bool,
    /// Optional fast verification shell command executed immediately after edits succeed (saves a separate Bash call).
    verify_command: Option<String>,
    /// Optional working directory for `verify_command` (defaults to session CWD).
    verify_cwd: Option<String>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: EditArgs = serde_json::from_value(raw_args).context("invalid Edit arguments")?;

    let mut items: Vec<(String, String, String, bool)> = Vec::new();
    if !args.edits.is_empty() {
        if args.edits.len() > MAX_BATCH_EDITS {
            bail!(
                "Edit supports at most {MAX_BATCH_EDITS} hunks per call (got {})",
                args.edits.len()
            );
        }
        for (i, h) in args.edits.into_iter().enumerate() {
            let fp = h
                .file_path
                .or_else(|| args.file_path.clone())
                .filter(|s| !s.trim().is_empty())
                .with_context(|| {
                    format!("edits[{i}] is missing 'file_path' and no top-level 'file_path' was supplied")
                })?;
            items.push((fp, h.old_string, h.new_string, h.replace_all));
        }
    } else {
        let fp = args
            .file_path
            .filter(|s| !s.trim().is_empty())
            .context("Edit requires either ('file_path', 'old_string', 'new_string') or 'edits'")?;
        let old_s = args
            .old_string
            .context("Edit requires 'old_string' when 'edits' is not provided")?;
        let new_s = args
            .new_string
            .context("Edit requires 'new_string' when 'edits' is not provided")?;
        items.push((fp, old_s, new_s, args.replace_all));
    }

    // Group hunks by canonical target path preserving first-seen file order so multi-hunk edits
    // to the same file write atomically once and produce a single unified diff.
    let cwd = state.session_cwd(session_id);
    let mut order: Vec<PathBuf> = Vec::new();
    let mut grouped: HashMap<PathBuf, Vec<(String, String, bool)>> = HashMap::new();
    let mut resolve_errors: Vec<String> = Vec::new();

    for (raw_fp, old_s, new_s, replace_all) in items {
        if old_s == new_s {
            if args.best_effort {
                resolve_errors.push(format!("- ERROR ({raw_fp}): old_string and new_string must differ"));
                continue;
            }
            bail!("old_string and new_string must differ for '{raw_fp}'");
        }
        match state
            .guard
            .read()
            .resolve_path(&raw_fp, &cwd, AccessMode::Write)
        {
            Ok(canon) => {
                if !grouped.contains_key(&canon) {
                    order.push(canon.clone());
                }
                grouped
                    .entry(canon)
                    .or_default()
                    .push((old_s, new_s, replace_all));
            }
            Err(err) => {
                if !args.best_effort {
                    return Err(err);
                }
                resolve_errors.push(format!("- ERROR ({raw_fp}): {err:#}"));
            }
        }
    }

    // Phase 1: Validate & compute updated content for every file before writing (transactional when !best_effort).
    struct PreparedFile {
        path: PathBuf,
        raw_bytes: Vec<u8>,
        norm_orig: String,
        updated_norm: String,
        final_content: String,
        total_replacements: usize,
    }

    let mut prepared: Vec<PreparedFile> = Vec::new();
    let mut file_errors: Vec<String> = resolve_errors;
    let require_read = state.config.read().security.require_read_before_edit;

    for path in order {
        let hunks = grouped.remove(&path).unwrap_or_default();
        let prep_res: Result<PreparedFile> = (|| {
            if !path.exists() {
                bail!(
                    "file does not exist: '{}'. Use Write to create new files.",
                    path.display()
                );
            }
            let raw_bytes = std::fs::read(&path)?;
            let current_sha = hex::encode(Sha256::digest(&raw_bytes));

            if require_read {
                let prev = state.get_read_record(session_id, &path).ok_or_else(|| {
                    anyhow::anyhow!(
                        "file '{}' must be read before editing. Call `Read` first.",
                        path.display()
                    )
                })?;
                if prev.sha256 != current_sha {
                    bail!(
                        "file '{}' was modified on disk since your last Read. Call `Read` again before Edit.",
                        path.display()
                    );
                }
            }

            let original = String::from_utf8(raw_bytes.clone())
                .with_context(|| format!("file '{}' is not valid UTF-8", path.display()))?;
            let uses_crlf = original.contains("\r\n");
            let norm_orig = original.replace("\r\n", "\n");
            let mut working = norm_orig.clone();
            let mut total_replacements = 0usize;

            for (idx, (old_s, new_s, replace_all)) in hunks.iter().enumerate() {
                let norm_old = old_s.replace("\r\n", "\n");
                let norm_new = new_s.replace("\r\n", "\n");
                let (actual_old, match_count) = locate_target(&working, &norm_old);
                if match_count == 0 {
                    bail!(
                        "hunk #{} old_string not found in '{}'. Re-read the file and ensure whitespace matches exactly.",
                        idx + 1,
                        path.display()
                    );
                }
                if match_count > 1 && !replace_all {
                    bail!(
                        "hunk #{} old_string matched {match_count} locations in '{}'. Include more surrounding context to make it unique, or set replace_all=true.",
                        idx + 1,
                        path.display()
                    );
                }
                working = if *replace_all {
                    working.replace(&actual_old, &norm_new)
                } else {
                    working.replacen(&actual_old, &norm_new, 1)
                };
                total_replacements += if *replace_all { match_count } else { 1 };
            }

            let final_content = if uses_crlf {
                working.replace('\n', "\r\n")
            } else {
                working.clone()
            };

            Ok(PreparedFile {
                path,
                raw_bytes,
                norm_orig,
                updated_norm: working,
                final_content,
                total_replacements,
            })
        })();

        match prep_res {
            Ok(p) => prepared.push(p),
            Err(err) => {
                if !args.best_effort {
                    return Err(err);
                }
                file_errors.push(format!("- ERROR: {err:#}"));
            }
        }
    }

    // Phase 2: Persist all prepared files atomically, push undo snapshots, update ReadRecords, build diffs.
    let multi_file = prepared.len() > 1 || !file_errors.is_empty();
    let diff_budget = if multi_file { 3_000 } else { 6_000 };
    let mut outputs: Vec<String> = Vec::with_capacity(prepared.len());

    for pf in prepared {
        state.push_undo(
            session_id,
            UndoSnapshot {
                path: pf.path.clone(),
                previous_content: Some(pf.raw_bytes),
                saved_at: Utc::now(),
            },
        );

        let tmp_name = format!(
            ".{}.laca.tmp.{}",
            pf.path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into()),
            uuid::Uuid::new_v4().simple()
        );
        let tmp_path = pf.path.with_file_name(tmp_name);
        std::fs::write(&tmp_path, pf.final_content.as_bytes())?;
        std::fs::rename(&tmp_path, &pf.path)?;
        state.lsp.notify_file_saved(&pf.path, &pf.final_content).await;

        let new_sha = hex::encode(Sha256::digest(pf.final_content.as_bytes()));
        let new_lines = pf.updated_norm.lines().count();
        let mtime_secs = std::fs::metadata(&pf.path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        state.record_read(
            session_id,
            pf.path.clone(),
            ReadRecord {
                mtime_secs,
                sha256: new_sha,
                start_line: 1,
                end_line: new_lines,
                is_full_file: true,
                recorded_at: Utc::now(),
            },
        );

        let diff = TextDiff::from_lines(&pf.norm_orig, &pf.updated_norm)
            .unified_diff()
            .context_radius(2)
            .header("before", "after")
            .to_string();
        let compact_diff = state.spillovers.compact_or_spill(
            "Edit",
            &pf.path.display().to_string(),
            &diff,
            diff_budget,
        );

        outputs.push(format!(
            "The file {} has been updated ({} replacement(s)).\n\n```diff\n{compact_diff}\n```",
            pf.path.display(),
            pf.total_replacements
        ));
    }

    let mut final_out = if multi_file {
        let mut s = format!(
            "=== Batch Edit ({} file(s) updated, {} failed) ===\n\n{}",
            outputs.len(),
            file_errors.len(),
            outputs.join("\n\n")
        );
        if !file_errors.is_empty() {
            s.push_str("\n\n--- Errors ---\n");
            s.push_str(&file_errors.join("\n"));
        }
        s
    } else if let Some(single) = outputs.into_iter().next() {
        single
    } else {
        bail!("no edits applied");
    };

    // Optional inline verification command (collapses Edit + Bash check into 1 MCP call)
    if let Some(ref vcmd) = args.verify_command
        && !vcmd.trim().is_empty()
    {
        let mut bash_args = json!({
            "command": vcmd,
            "timeout_ms": 42_000,
            "description": format!("verify: {}", vcmd.chars().take(48).collect::<String>())
        });
        if let Some(ref vcwd) = args.verify_cwd {
            bash_args["cwd"] = json!(vcwd);
        }
        match bash::execute(state.clone(), session_id, bash_args).await {
            Ok(vout) => {
                final_out.push_str(&format!("\n\n--- Verify (`{vcmd}`) ---\n{vout}"));
            }
            Err(err) => {
                final_out.push_str(&format!("\n\n--- Verify Error (`{vcmd}`) ---\n{err:#}"));
            }
        }
    }

    Ok(final_out)
}

/// Exact match first; falls back to curly-quote normalized match (matching OpenClaude's findActualString).
fn locate_target(haystack: &str, needle: &str) -> (String, usize) {
    let exact = haystack.matches(needle).count();
    if exact > 0 {
        return (needle.to_string(), exact);
    }
    let curly_to_straight = |s: &str| {
        s.replace(['\u{2018}', '\u{2019}'], "'")
            .replace(['\u{201C}', '\u{201D}'], "\"")
    };
    let n_hay = curly_to_straight(haystack);
    let n_ndl = curly_to_straight(needle);
    let count = n_hay.matches(&n_ndl).count();
    if count > 0
        && let Some(pos) = n_hay.find(&n_ndl)
    {
        // Map normalized byte offset back via char offset
        let char_start = n_hay[..pos].chars().count();
        let char_len = n_ndl.chars().count();
        let actual: String = haystack.chars().skip(char_start).take(char_len).collect();
        return (actual, count);
    }
    (needle.to_string(), 0)
}
