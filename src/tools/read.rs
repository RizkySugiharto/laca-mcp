use crate::security::AccessMode;
use crate::state::{AppState, ReadRecord};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_INLINE_BYTES: usize = 45 * 1024;
const MAX_BATCH_BYTES: usize = 60 * 1024;
const MAX_LINES_PER_READ: usize = 800;
const MAX_BATCH_FILES: usize = 16;

#[derive(Debug, Deserialize)]
struct ReadItem {
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
struct ReadArgs {
    file_path: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    files: Vec<ReadItem>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: ReadArgs = serde_json::from_value(raw_args).context("invalid Read arguments")?;

    if !args.files.is_empty() {
        let count = args.files.len().min(MAX_BATCH_FILES);
        let per_file_cap = (MAX_BATCH_BYTES / count.max(1)).clamp(3_072, MAX_INLINE_BYTES);
        let mut sections = Vec::with_capacity(count);
        let mut total_len = 0usize;

        for (idx, item) in args.files.iter().take(MAX_BATCH_FILES).enumerate() {
            let remaining = MAX_BATCH_BYTES.saturating_sub(total_len);
            if remaining < 512 {
                sections.push(format!(
                    "[Batch Read {}/{}: {}] skipped — batch byte budget reached; read remaining files in a follow-up call.",
                    idx + 1,
                    count,
                    item.file_path
                ));
                continue;
            }
            let cap = per_file_cap.min(remaining);
            match read_single_file(
                &state,
                session_id,
                &item.file_path,
                item.offset,
                item.limit,
                item.force,
                cap,
            ) {
                Ok(text) => {
                    total_len += text.len();
                    sections.push(text);
                }
                Err(err) => {
                    let msg = format!("[File Error: {}] {err:#}", item.file_path);
                    total_len += msg.len();
                    sections.push(msg);
                }
            }
        }

        let mut out = format!("=== Batch Read ({count} file(s)) ===\n\n{}", sections.join("\n\n"));
        if args.files.len() > MAX_BATCH_FILES {
            out.push_str(&format!(
                "\n\n[Note: capped at {MAX_BATCH_FILES} files per Read call; {} omitted]",
                args.files.len() - MAX_BATCH_FILES
            ));
        }
        return Ok(out);
    }

    let file_path = args
        .file_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context("Read requires either 'file_path' or a non-empty 'files' array")?;

    read_single_file(
        &state,
        session_id,
        file_path,
        args.offset,
        args.limit,
        args.force,
        MAX_INLINE_BYTES,
    )
}

fn read_single_file(
    state: &AppState,
    session_id: &str,
    raw_file_path: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    force: bool,
    max_bytes: usize,
) -> Result<String> {
    let cwd = state.session_cwd(session_id);
    let path = state
        .guard
        .read()
        .resolve_path(raw_file_path, &cwd, AccessMode::Read)?;

    if !path.exists() {
        bail!("file does not exist: {}", path.display());
    }
    if path.is_dir() {
        let mut entries = Vec::new();
        for e in std::fs::read_dir(&path)?.flatten().take(100) {
            let suffix = if e.path().is_dir() { "/" } else { "" };
            entries.push(format!("{}{suffix}", e.file_name().to_string_lossy()));
        }
        entries.sort();
        return Ok(format!(
            "'{}' is a directory ({} entries shown):\n{}",
            path.display(),
            entries.len(),
            entries.join("\n")
        ));
    }

    let meta = std::fs::metadata(&path)?;
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if meta.len() > 20 * 1024 * 1024 {
        bail!(
            "file '{}' is {} bytes (>20 MiB); inspect via Grep or Bash slices instead",
            path.display(),
            meta.len()
        );
    }

    let raw_bytes = std::fs::read(&path)?;
    if looks_binary(&raw_bytes) {
        bail!(
            "file '{}' appears to be binary ({} bytes); Read supports UTF-8 text files",
            path.display(),
            raw_bytes.len()
        );
    }

    let sha256 = hex::encode(Sha256::digest(&raw_bytes));
    let content = decode_text(&raw_bytes);
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    let start_line = offset.unwrap_or(1).max(1);
    let limit = limit.unwrap_or(400).clamp(1, MAX_LINES_PER_READ);
    let start_idx = start_line.saturating_sub(1).min(total_lines);
    let end_idx = (start_idx + limit).min(total_lines);
    let is_full_file = start_idx == 0 && end_idx == total_lines;

    // OpenClaude-style unchanged-file dedup to protect Gemini Web's context window
    if !force
        && let Some(prev) = state.get_read_record(session_id, &path)
        && prev.sha256 == sha256
        && (prev.is_full_file || (prev.start_line <= start_line && prev.end_line >= end_idx))
    {
        return Ok(format!(
            "FILE_UNCHANGED_STUB: '{}' (lines {}-{} of {}, sha256={}...) has not changed since your earlier Read in this session. Pass force=true if you need the text again.",
            path.display(),
            start_line,
            end_idx,
            total_lines,
            &sha256[..10]
        ));
    }

    let mut out = format!(
        "[File: {} | lines {}-{} of {} | {} bytes]\n",
        path.display(),
        if total_lines == 0 { 0 } else { start_idx + 1 },
        end_idx,
        total_lines,
        raw_bytes.len()
    );

    let mut actual_end = start_idx;
    let mut byte_truncated = false;
    for (i, line) in lines[start_idx..end_idx].iter().enumerate() {
        let lineno = start_idx + i + 1;
        let formatted = format!("{lineno}\u{2192}{line}\n");
        if out.len() + formatted.len() > max_bytes {
            byte_truncated = true;
            break;
        }
        out.push_str(&formatted);
        actual_end = lineno;
    }

    if byte_truncated {
        out.push_str(&format!(
            "\n... [output capped at {} KiB at line {actual_end} of {total_lines}; call Read with offset={} to continue]",
            max_bytes / 1024,
            actual_end + 1
        ));
    } else if end_idx < total_lines {
        out.push_str(&format!(
            "\n... [{} more lines remaining; call Read with offset={} to continue]",
            total_lines - end_idx,
            end_idx + 1
        ));
    }

    state.record_read(
        session_id,
        path,
        ReadRecord {
            mtime_secs,
            sha256,
            start_line,
            end_line: actual_end,
            is_full_file: is_full_file && !byte_truncated,
            recorded_at: Utc::now(),
        },
    );

    Ok(out)
}

fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.starts_with(&[0xFF, 0xFE]) || sample.starts_with(&[0xFE, 0xFF]) {
        return false; // UTF-16 BOM text
    }
    sample.contains(&0)
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}
