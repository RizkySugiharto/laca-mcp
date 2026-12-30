use crate::compress::rtk_compress;
use crate::lsp::LspOperation;
use crate::security::AccessMode;
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

const MAX_BATCH_LSP_CALLS: usize = 20;
const BATCH_WALL_CAP_MS: u64 = 45_000;

#[derive(Debug, Deserialize)]
struct LspCallItem {
    operation: String,
    #[serde(rename = "filePath", alias = "file_path")]
    file_path: String,
    line: Option<u32>,
    character: Option<u32>,
    query: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LspArgs {
    operation: Option<String>,
    #[serde(rename = "filePath", alias = "file_path")]
    file_path: Option<String>,
    line: Option<u32>,
    character: Option<u32>,
    query: Option<String>,
    #[serde(default)]
    calls: Vec<LspCallItem>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: LspArgs = serde_json::from_value(raw_args).context("invalid LSP arguments")?;

    if !args.calls.is_empty() {
        if args.calls.len() > MAX_BATCH_LSP_CALLS {
            bail!(
                "LSP supports at most {MAX_BATCH_LSP_CALLS} batched calls per invocation (got {})",
                args.calls.len()
            );
        }
        let total = args.calls.len();
        let futs = args.calls.into_iter().enumerate().map(|(idx, item)| {
            let st = state.clone();
            let sid = session_id.to_string();
            async move {
                let label = format!(
                    "{} {}:{}",
                    item.operation,
                    item.file_path,
                    item.line.unwrap_or(1)
                );
                let res = run_single_call(
                    st,
                    &sid,
                    &item.operation,
                    &item.file_path,
                    item.line,
                    item.character,
                    item.query.as_deref(),
                )
                .await;
                (idx + 1, label, res)
            }
        });

        let results = tokio::time::timeout(Duration::from_millis(BATCH_WALL_CAP_MS), join_all(futs))
            .await
            .map_err(|_| {
                anyhow::anyhow!("batched LSP call exceeded {}ms wall-clock cap", BATCH_WALL_CAP_MS)
            })?;

        let mut sections = Vec::with_capacity(total);
        for (idx, label, res) in results {
            match res {
                Ok(text) => sections.push(format!("### [{idx}/{total}] {label}\n{text}")),
                Err(err) => sections.push(format!("### [{idx}/{total}] {label} — ERROR\n{err:#}")),
            }
        }
        let joined = sections.join("\n\n");
        let max_inline = state.config.read().shell.max_inline_chars.max(18_000);
        let compact = rtk_compress(&joined);
        return Ok(state
            .spillovers
            .compact_or_spill("LSP", "batch", &compact, max_inline));
    }

    let operation = args
        .operation
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context("LSP requires either ('operation' + 'filePath') or a non-empty 'calls' array")?;
    let file_path = args
        .file_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context("LSP requires 'filePath'")?;

    let raw_out = run_single_call(
        state.clone(),
        session_id,
        operation,
        file_path,
        args.line,
        args.character,
        args.query.as_deref(),
    )
    .await?;

    let max_inline = state.config.read().shell.max_inline_chars.max(18_000);
    let compact = rtk_compress(&raw_out);
    Ok(state
        .spillovers
        .compact_or_spill("LSP", operation, &compact, max_inline))
}

async fn run_single_call(
    state: Arc<AppState>,
    session_id: &str,
    operation_raw: &str,
    raw_file_path: &str,
    line_opt: Option<u32>,
    char_opt: Option<u32>,
    query: Option<&str>,
) -> Result<String> {
    let op = LspOperation::parse(operation_raw)?;

    let line = match line_opt {
        Some(0) => bail!("LSP 'line' is 1-based and must be >= 1"),
        Some(n) => n,
        None if op.requires_position() => {
            bail!("LSP operation '{operation_raw}' requires 1-based 'line' (>= 1)")
        }
        None => 1,
    };
    let character = match char_opt {
        Some(0) => bail!("LSP 'character' is 1-based and must be >= 1"),
        Some(n) => n,
        None if op.requires_position() => {
            bail!("LSP operation '{operation_raw}' requires 1-based 'character' (>= 1)")
        }
        None => 1,
    };

    let cwd = state.session_cwd(session_id);
    let resolved_path = state
        .guard
        .read()
        .resolve_path(raw_file_path, &cwd, AccessMode::Read)?;

    let lsp_cfg = state.config.read().lsp.clone();
    let guard = state.guard.read().clone();

    state
        .lsp
        .execute_operation(
            &lsp_cfg,
            &guard,
            &cwd,
            op,
            &resolved_path,
            line,
            character,
            query,
        )
        .await
}
