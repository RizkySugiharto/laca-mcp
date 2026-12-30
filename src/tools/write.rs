use crate::security::{AccessMode, has_likely_secret};
use crate::state::{AppState, ReadRecord, UndoSnapshot};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_BATCH_WRITES: usize = 20;

#[derive(Debug, Deserialize)]
struct WriteItem {
    file_path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct WriteArgs {
    file_path: Option<String>,
    content: Option<String>,
    #[serde(default)]
    files: Vec<WriteItem>,
    #[serde(default)]
    best_effort: bool,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: WriteArgs = serde_json::from_value(raw_args).context("invalid Write arguments")?;

    if !args.files.is_empty() {
        if args.files.len() > MAX_BATCH_WRITES {
            bail!(
                "Write supports at most {MAX_BATCH_WRITES} files per call (got {})",
                args.files.len()
            );
        }
        let mut results = Vec::with_capacity(args.files.len());
        let mut ok_count = 0usize;
        let mut err_count = 0usize;

        for item in &args.files {
            match write_single_file(&state, session_id, &item.file_path, &item.content).await {
                Ok(msg) => {
                    ok_count += 1;
                    results.push(format!("- OK: {msg}"));
                }
                Err(err) => {
                    if !args.best_effort {
                        bail!("batch Write aborted on '{}': {err:#}", item.file_path);
                    }
                    err_count += 1;
                    results.push(format!("- ERROR ({}): {err:#}", item.file_path));
                }
            }
        }
        return Ok(format!(
            "=== Batch Write ({ok_count} succeeded, {err_count} failed) ===\n{}",
            results.join("\n")
        ));
    }

    let file_path = args
        .file_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context("Write requires either ('file_path' + 'content') or a non-empty 'files' array")?;
    let content = args
        .content
        .as_deref()
        .context("Write requires 'content' when 'file_path' is used")?;

    write_single_file(&state, session_id, file_path, content).await
}

async fn write_single_file(
    state: &AppState,
    session_id: &str,
    raw_file_path: &str,
    content: &str,
) -> Result<String> {
    let cwd = state.session_cwd(session_id);
    let path = state
        .guard
        .read()
        .resolve_path(raw_file_path, &cwd, AccessMode::Write)?;

    let existed = path.exists();
    let require_read = state.config.read().security.require_read_before_edit;

    let previous_bytes = if existed {
        let bytes = std::fs::read(&path)?;
        if require_read {
            let prev_rec = state.get_read_record(session_id, &path).ok_or_else(|| {
                anyhow::anyhow!(
                    "refusing to overwrite existing file '{}' before reading it in this session. Call `Read` first.",
                    path.display()
                )
            })?;
            let current_sha = hex::encode(Sha256::digest(&bytes));
            if prev_rec.sha256 != current_sha {
                bail!(
                    "file '{}' changed on disk since your last Read. Call `Read` again before overwriting.",
                    path.display()
                );
            }
        }
        Some(bytes)
    } else {
        None
    };

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Save undo snapshot
    state.push_undo(
        session_id,
        UndoSnapshot {
            path: path.clone(),
            previous_content: previous_bytes,
            saved_at: Utc::now(),
        },
    );

    // Atomic write via sibling temp file
    let tmp_name = format!(
        ".{}.laca.tmp.{}",
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into()),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, content.as_bytes())?;
    std::fs::rename(&tmp_path, &path)?;
    state.lsp.notify_file_saved(&path, content).await;

    let lines = content.lines().count();
    let sha256 = hex::encode(Sha256::digest(content.as_bytes()));
    let mtime_secs = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    state.record_read(
        session_id,
        path.clone(),
        ReadRecord {
            mtime_secs,
            sha256,
            start_line: 1,
            end_line: lines,
            is_full_file: true,
            recorded_at: Utc::now(),
        },
    );

    let secret_warn = has_likely_secret(content)
        .map(|k| format!("\nWarning: written content appears to contain {k}. Verify before committing."))
        .unwrap_or_default();

    if existed {
        Ok(format!(
            "The file {} has been updated successfully ({} lines, {} bytes).{secret_warn}",
            path.display(),
            lines,
            content.len()
        ))
    } else {
        Ok(format!(
            "File created successfully at: {} ({} lines, {} bytes).{secret_warn}",
            path.display(),
            lines,
            content.len()
        ))
    }
}
