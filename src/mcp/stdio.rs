use crate::mcp::{JsonRpcRequest, JsonRpcResponse, dispatch_rpc};
use crate::state::AppState;
use anyhow::Result;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Local MCP stdio server (`laca stdio`) for direct use in Antigravity, OpenClaude, Claude Code, or Codex.
pub async fn run_stdio_server(state: Arc<AppState>) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();
    let session_id = format!("stdio-{}", uuid::Uuid::new_v4().simple());

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => dispatch_rpc(state.clone(), &session_id, req, Some("stdio".into())).await,
            Err(err) => Some(JsonRpcResponse::err(
                None,
                -32700,
                format!("parse error: {err}"),
            )),
        };
        if let Some(reply) = resp {
            let mut out = serde_json::to_string(&reply)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}
