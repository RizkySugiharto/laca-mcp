use crate::state::AppState;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct SnipArgs {
    action: Option<String>,
    snip_id: Option<String>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    pattern: Option<String>,
    note_key: Option<String>,
    note_value: Option<String>,
    #[serde(default)]
    message_ids: Vec<String>,
}

pub async fn execute(state: Arc<AppState>, _session_id: &str, raw_args: Value) -> Result<String> {
    let args: SnipArgs = serde_json::from_value(raw_args).context("invalid snip arguments")?;

    // OpenClaude-compatible message_ids acknowledgment
    if !args.message_ids.is_empty() && args.action.is_none() && args.snip_id.is_none() {
        return Ok(format!(
            "Acknowledged {} message_id(s) ({:?}). Note: over remote MCP (Gemini Web), the client owns chat history; use `snip` with `snip_id` (read/search/summarize/prune) or `action=\"note\"` to keep tool outputs and working memory compact.",
            args.message_ids.len(),
            args.message_ids
        ));
    }

    let action = args.action.as_deref().unwrap_or_else(|| {
        if args.note_key.is_some() && args.note_value.is_some() {
            "note"
        } else if args.snip_id.is_some() {
            if args.pattern.is_some() {
                "search"
            } else {
                "read"
            }
        } else {
            "list"
        }
    });

    match action {
        "read" => {
            let id = args
                .snip_id
                .as_deref()
                .context("snip action='read' requires 'snip_id'")?;
            let start = args.start_line.unwrap_or(1).max(1);
            let end = args.end_line.unwrap_or(start + 199);
            state.spillovers.read_slice(id, start, end)
        }
        "search" => {
            let id = args
                .snip_id
                .as_deref()
                .context("snip action='search' requires 'snip_id'")?;
            let pat = args
                .pattern
                .as_deref()
                .context("snip action='search' requires 'pattern'")?;
            state.spillovers.search_spill(id, pat, 80)
        }
        "summarize" => {
            let id = args
                .snip_id
                .as_deref()
                .context("snip action='summarize' requires 'snip_id'")?;
            state.spillovers.summarize_spill(id)
        }
        "list" => {
            let items = state.spillovers.list();
            let notes = state.spillovers.list_notes();
            let mut out = format!(
                "Spilled outputs ({}) & working-memory notes ({}):\n",
                items.len(),
                notes.len()
            );
            for sp in items.iter().take(25) {
                out.push_str(&format!(
                    "- snip_id={} [{}] {} lines, {} bytes — {}\n",
                    sp.snip_id, sp.source_tool, sp.total_lines, sp.total_bytes, sp.label
                ));
            }
            if !notes.is_empty() {
                out.push_str("\nWorking-memory notes:\n");
                for n in notes {
                    out.push_str(&format!(
                        "- {}: {}\n",
                        n.key,
                        n.value.chars().take(160).collect::<String>()
                    ));
                }
            }
            Ok(out)
        }
        "note" => {
            let key = args
                .note_key
                .as_deref()
                .context("snip action='note' requires 'note_key'")?;
            let val = args
                .note_value
                .as_deref()
                .context("snip action='note' requires 'note_value'")?;
            state.spillovers.set_note(key, val);
            Ok(format!("Saved working-memory note '{key}' ({} chars).", val.len()))
        }
        "notes" => {
            let notes = state.spillovers.list_notes();
            if notes.is_empty() {
                return Ok("No working-memory notes stored.".into());
            }
            let mut out = String::new();
            for n in notes {
                out.push_str(&format!("## {}\n{}\n\n", n.key, n.value));
            }
            Ok(out)
        }
        "prune" => {
            if let Some(ref key) = args.note_key {
                let removed = state.spillovers.delete_note(key);
                return Ok(format!(
                    "Working-memory note '{key}' {}.",
                    if removed { "deleted" } else { "not found" }
                ));
            }
            let count = state.spillovers.prune(args.snip_id.as_deref());
            Ok(format!("Pruned {count} spillover record(s)."))
        }
        other => bail!(
            "unknown snip action '{other}' (expected read|search|summarize|list|note|notes|prune)"
        ),
    }
}
