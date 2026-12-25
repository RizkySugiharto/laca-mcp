use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Metadata for a spilled oversized tool output addressable via `snip`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpillEntry {
    pub snip_id: String,
    pub source_tool: String,
    pub label: String,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub created_at: DateTime<Utc>,
    pub file_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryNote {
    pub key: String,
    pub value: String,
    pub updated_at: DateTime<Utc>,
}

/// Content-addressed spillover store + session working-memory store backing `snip` and RTK output budgeting.
pub struct SpilloverStore {
    dir: PathBuf,
    entries: RwLock<HashMap<String, SpillEntry>>,
    notes: RwLock<HashMap<String, MemoryNote>>,
}

impl SpilloverStore {
    pub fn new(data_dir: &Path) -> Result<Self> {
        let dir = data_dir.join("spillovers");
        std::fs::create_dir_all(&dir)?;
        let store = Self {
            dir,
            entries: RwLock::new(HashMap::new()),
            notes: RwLock::new(HashMap::new()),
        };
        store.load_index();
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("_index.json")
    }

    fn notes_path(&self) -> PathBuf {
        self.dir.join("_notes.json")
    }

    fn load_index(&self) {
        if let Ok(raw) = std::fs::read_to_string(self.index_path())
            && let Ok(map) = serde_json::from_str::<HashMap<String, SpillEntry>>(&raw)
        {
            *self.entries.write() = map;
        }
        if let Ok(raw) = std::fs::read_to_string(self.notes_path())
            && let Ok(map) = serde_json::from_str::<HashMap<String, MemoryNote>>(&raw)
        {
            *self.notes.write() = map;
        }
    }

    fn save_index(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&*self.entries.read()) {
            let _ = std::fs::write(self.index_path(), json);
        }
    }

    fn save_notes(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&*self.notes.read()) {
            let _ = std::fs::write(self.notes_path(), json);
        }
    }

    /// Apply RTK-style noise compression; if result still exceeds `max_inline_chars`, persist full
    /// output to disk and return a compact 60/40 head-tail preview with an addressable `snip_id`.
    pub fn compact_or_spill(
        &self,
        source_tool: &str,
        label: &str,
        raw: &str,
        max_inline_chars: usize,
    ) -> String {
        let compressed = rtk_compress(raw);
        if compressed.len() <= max_inline_chars {
            return compressed;
        }
        match self.save_spill(source_tool, label, raw) {
            Ok(entry) => {
                let preview = head_tail_preview(&compressed, max_inline_chars.min(4000));
                format!(
                    "{preview}\n\n<persisted-output snip_id=\"{}\" source=\"{}\" total_bytes=\"{}\" total_lines=\"{}\">\nFull output saved locally. Use `snip` tool with `snip_id: \"{}\"` (actions: `read`, `search`, `summarize`) to inspect slices or grep without filling context.\n</persisted-output>",
                    entry.snip_id,
                    entry.source_tool,
                    entry.total_bytes,
                    entry.total_lines,
                    entry.snip_id
                )
            }
            Err(_) => head_tail_preview(&compressed, max_inline_chars),
        }
    }

    pub fn save_spill(&self, source_tool: &str, label: &str, content: &str) -> Result<SpillEntry> {
        let mut hasher = Sha256::new();
        hasher.update(source_tool.as_bytes());
        hasher.update(b":");
        hasher.update(content.as_bytes());
        let digest = hex::encode(hasher.finalize());
        let snip_id = digest[..8].to_string();

        let file_path = self.dir.join(format!("{snip_id}.txt"));
        std::fs::write(&file_path, content)
            .with_context(|| format!("failed writing spillover {}", file_path.display()))?;

        let entry = SpillEntry {
            snip_id: snip_id.clone(),
            source_tool: source_tool.to_string(),
            label: label.to_string(),
            total_bytes: content.len(),
            total_lines: content.lines().count(),
            created_at: Utc::now(),
            file_path,
        };
        self.entries.write().insert(snip_id, entry.clone());
        self.save_index();
        Ok(entry)
    }

    pub fn get(&self, snip_id: &str) -> Option<SpillEntry> {
        self.entries.read().get(snip_id).cloned()
    }

    pub fn list(&self) -> Vec<SpillEntry> {
        let mut items: Vec<_> = self.entries.read().values().cloned().collect();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        items
    }

    pub fn read_slice(&self, snip_id: &str, start_line: usize, end_line: usize) -> Result<String> {
        let entry = self
            .get(snip_id)
            .with_context(|| format!("unknown snip_id '{snip_id}'"))?;
        let raw = std::fs::read_to_string(&entry.file_path)?;
        let lines: Vec<&str> = raw.lines().collect();
        let total = lines.len();
        let s = start_line.max(1).saturating_sub(1).min(total);
        let e = end_line.max(s).min(total);
        let mut out = format!(
            "[snip_id={} source={} lines {}-{} of {} ({} bytes)]\n",
            entry.snip_id,
            entry.source_tool,
            s + 1,
            e,
            total,
            entry.total_bytes
        );
        for (idx, line) in lines[s..e].iter().enumerate() {
            out.push_str(&format!("{}\u{2192}{}\n", s + idx + 1, line));
            if out.len() > 28_000 {
                out.push_str("... [slice capped at 28 KiB; request a narrower line range]\n");
                break;
            }
        }
        Ok(out)
    }

    pub fn search_spill(&self, snip_id: &str, pattern: &str, max_matches: usize) -> Result<String> {
        let entry = self
            .get(snip_id)
            .with_context(|| format!("unknown snip_id '{snip_id}'"))?;
        let raw = std::fs::read_to_string(&entry.file_path)?;
        let re = Regex::new(pattern).with_context(|| format!("invalid regex '{pattern}'"))?;
        let mut hits = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{}\u{2192}{}", idx + 1, truncate_line(line, 400)));
                if hits.len() >= max_matches {
                    break;
                }
            }
        }
        if hits.is_empty() {
            Ok(format!(
                "No matches for /{pattern}/ in snip_id={} ({} lines).",
                entry.snip_id, entry.total_lines
            ))
        } else {
            Ok(format!(
                "[snip_id={} matches={} (showing up to {})]\n{}",
                entry.snip_id,
                hits.len(),
                max_matches,
                hits.join("\n")
            ))
        }
    }

    pub fn summarize_spill(&self, snip_id: &str) -> Result<String> {
        let entry = self
            .get(snip_id)
            .with_context(|| format!("unknown snip_id '{snip_id}'"))?;
        let raw = std::fs::read_to_string(&entry.file_path)?;
        let compressed = rtk_compress(&raw);
        let mut error_lines = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            let low = line.to_lowercase();
            if low.contains("error")
                || low.contains("failed")
                || low.contains("panic")
                || low.contains("warning:")
                || low.contains("exception")
            {
                error_lines.push(format!("{}\u{2192}{}", idx + 1, truncate_line(line, 240)));
                if error_lines.len() >= 25 {
                    break;
                }
            }
        }
        let preview = head_tail_preview(&compressed, 2400);
        let mut out = format!(
            "[Summary snip_id={} source={} label=\"{}\" bytes={} lines={}]\n",
            entry.snip_id, entry.source_tool, entry.label, entry.total_bytes, entry.total_lines
        );
        if !error_lines.is_empty() {
            out.push_str("\n--- Signal lines (errors/warnings/failures) ---\n");
            out.push_str(&error_lines.join("\n"));
            out.push('\n');
        }
        out.push_str("\n--- Head/Tail Preview ---\n");
        out.push_str(&preview);
        Ok(out)
    }

    pub fn prune(&self, snip_id: Option<&str>) -> usize {
        let mut map = self.entries.write();
        let removed = if let Some(id) = snip_id {
            if let Some(entry) = map.remove(id) {
                let _ = std::fs::remove_file(&entry.file_path);
                1
            } else {
                0
            }
        } else {
            let count = map.len();
            for entry in map.values() {
                let _ = std::fs::remove_file(&entry.file_path);
            }
            map.clear();
            count
        };
        drop(map);
        self.save_index();
        removed
    }

    pub fn set_note(&self, key: &str, value: &str) {
        self.notes.write().insert(
            key.to_string(),
            MemoryNote {
                key: key.to_string(),
                value: value.to_string(),
                updated_at: Utc::now(),
            },
        );
        self.save_notes();
    }

    pub fn list_notes(&self) -> Vec<MemoryNote> {
        let mut list: Vec<_> = self.notes.read().values().cloned().collect();
        list.sort_by(|a, b| a.key.cmp(&b.key));
        list
    }

    pub fn delete_note(&self, key: &str) -> bool {
        let removed = self.notes.write().remove(key).is_some();
        if removed {
            self.save_notes();
        }
        removed
    }
}

/// RTK-style deterministic output compression:
/// 1. Strips ANSI escape sequences and carriage-return progress spinner frames.
/// 2. Collapses consecutive identical lines and repetitive progress/compile noise.
/// 3. Trims trailing whitespace & excessive blank runs.
pub fn rtk_compress(input: &str) -> String {
    let stripped = strip_ansi(input);
    let mut out_lines: Vec<String> = Vec::new();
    let mut prev_line: Option<String> = None;
    let mut repeat_count: usize = 0;
    let mut blank_run: usize = 0;

    for raw_line in stripped.lines() {
        // Resolve terminal \r overwrites (keep final carriage-return segment).
        let line = raw_line
            .rsplit('\r')
            .next()
            .unwrap_or(raw_line)
            .trim_end();

        if line.is_empty() {
            blank_run += 1;
            if blank_run > 2 {
                continue;
            }
        } else {
            blank_run = 0;
        }

        if let Some(ref prev) = prev_line
            && prev == line
            && !line.is_empty()
        {
            repeat_count += 1;
            continue;
        }

        if repeat_count > 0 {
            out_lines.push(format!("  ... (repeated {repeat_count} more times)"));
            repeat_count = 0;
        }

        let bounded = truncate_line(line, 1200);
        prev_line = Some(bounded.clone());
        out_lines.push(bounded);
    }

    if repeat_count > 0 {
        out_lines.push(format!("  ... (repeated {repeat_count} more times)"));
    }

    out_lines.join("\n")
}

/// UTF-8-safe 60% head / 40% tail preview matching OpenClaude's preview budget design.
pub fn head_tail_preview(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let head_budget = (max_bytes * 60) / 100;
    let tail_budget = max_bytes.saturating_sub(head_budget);

    let mut head_end = head_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }

    let mut tail_start = text.len().saturating_sub(tail_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    if tail_start <= head_end {
        return text.to_string();
    }

    let omitted = tail_start - head_end;
    format!(
        "{}\n\n... [{} bytes omitted] ...\n\n{}",
        &text[..head_end],
        omitted,
        &text[tail_start..]
    )
}

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for nc in chars.by_ref() {
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn truncate_line(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let prefix: String = line.chars().take(max_chars).collect();
    format!("{prefix}... [truncated]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtk_compress_dedups_and_strips_ansi() {
        let input = "\x1b[32mCompiling foo\x1b[0m\nCompiling foo\nCompiling foo\nDone\n";
        let got = rtk_compress(input);
        assert!(got.contains("Compiling foo"));
        assert!(got.contains("repeated 2 more times"));
        assert!(!got.contains("\x1b["));
    }

    #[test]
    fn spillover_roundtrip_slice_and_search() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SpilloverStore::new(tmp.path()).unwrap();
        let big = (1..=300)
            .map(|i| format!("line {i}: value_{i} {}", if i == 150 { "ERROR_BOOM" } else { "ok" }))
            .collect::<Vec<_>>()
            .join("\n");
        let out = store.compact_or_spill("Bash", "cargo test", &big, 500);
        assert!(out.contains("<persisted-output snip_id="));
        let entries = store.list();
        assert_eq!(entries.len(), 1);
        let id = &entries[0].snip_id;
        let slice = store.read_slice(id, 148, 152).unwrap();
        assert!(slice.contains("150→line 150: value_150 ERROR_BOOM"));
        let hits = store.search_spill(id, "ERROR_BOOM", 10).unwrap();
        assert!(hits.contains("150→"));
    }
}
