pub mod downstream;
pub mod http;
pub mod instructions;
pub mod stdio;

use crate::mcp::instructions::build_server_instructions;
use crate::state::AppState;
use crate::tools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Instant;

/// Supported MCP protocol versions (highest <= 2025-11-25 per Google Connected Apps spec).
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn ok(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<Value>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Core transport-agnostic MCP JSON-RPC dispatcher shared by Streamable HTTP and stdio.
/// Returns `None` for JSON-RPC notifications (no `id` field) that expect no reply.
pub async fn dispatch_rpc(
    state: Arc<AppState>,
    session_id: &str,
    req: JsonRpcRequest,
    client_ua: Option<String>,
) -> Option<JsonRpcResponse> {
    let started = Instant::now();
    let is_notification = req.id.is_none();

    let result: Result<Value, (i64, String)> = match req.method.as_str() {
        "initialize" => {
            let requested = req
                .params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(LATEST_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL_VERSION
            };
            let server_name = state.config.read().server.server_name.clone();
            let instructions = build_server_instructions(&state);
            state.ensure_session(session_id);
            state.record_event(
                "mcp.initialize",
                format!("session={session_id} protocol={negotiated}"),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
            );
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false },
                    "prompts": { "listChanged": false }
                },
                "serverInfo": {
                    "name": server_name,
                    "title": "LACA Local Coding Assistant",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": instructions
            }))
        }
        "notifications/initialized" | "notifications/cancelled" => {
            return None;
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let trust = state.config.read().security.trust_annotations;
            let list = tools::list_tool_definitions(trust);
            state.record_event(
                "mcp.tools/list",
                format!("returned {} tools", list.len()),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
            );
            Ok(json!({ "tools": list }))
        }
        "tools/call" => {
            let name = match req.params.get("name").and_then(|v| v.as_str()) {
                Some(n) => n.to_string(),
                None => {
                    return Some(JsonRpcResponse::err(
                        req.id,
                        -32602,
                        "missing required 'name' parameter in tools/call",
                    ));
                }
            };
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let call_res = tools::call_tool(state.clone(), session_id, &name, args).await;
            let elapsed = started.elapsed().as_millis() as u64;
            match call_res {
                Ok(output_text) => {
                    state.record_event(
                        "mcp.tools/call",
                        format!("{name} ok ({} chars)", output_text.len()),
                        client_ua,
                        Some(elapsed),
                        false,
                    );
                    Ok(json!({
                        "content": [{ "type": "text", "text": output_text }],
                        "isError": false
                    }))
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    state.record_event(
                        "mcp.tools/call",
                        format!("{name} error: {}", msg.chars().take(160).collect::<String>()),
                        client_ua,
                        Some(elapsed),
                        true,
                    );
                    Ok(json!({
                        "content": [{ "type": "text", "text": format!("Error executing {name}: {msg}") }],
                        "isError": true
                    }))
                }
            }
        }
        "resources/list" => {
            let mut resources = Vec::new();
            for s in state.skills.read().all().iter().take(50) {
                resources.push(json!({
                    "uri": format!("skill://{}", s.name),
                    "name": s.name,
                    "description": s.description,
                    "mimeType": "text/markdown"
                }));
            }
            for sp in state.spillovers.list().into_iter().take(30) {
                resources.push(json!({
                    "uri": format!("snip://{}", sp.snip_id),
                    "name": format!("spillover:{}:{}", sp.source_tool, sp.snip_id),
                    "description": format!("{} ({} bytes, {} lines)", sp.label, sp.total_bytes, sp.total_lines),
                    "mimeType": "text/plain"
                }));
            }
            Ok(json!({ "resources": resources }))
        }
        "resources/read" => {
            let uri = req
                .params
                .get("uri")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(skill_name) = uri.strip_prefix("skill://") {
                match state.skills.read().render_skill(skill_name, None) {
                    Ok(text) => Ok(json!({
                        "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }]
                    })),
                    Err(e) => Err((-32602, e.to_string())),
                }
            } else if let Some(snip_id) = uri.strip_prefix("snip://") {
                match state.spillovers.read_slice(snip_id, 1, 400) {
                    Ok(text) => Ok(json!({
                        "contents": [{ "uri": uri, "mimeType": "text/plain", "text": text }]
                    })),
                    Err(e) => Err((-32602, e.to_string())),
                }
            } else {
                Err((-32602, format!("unsupported resource URI '{uri}'")))
            }
        }
        "prompts/list" => {
            let prompts: Vec<Value> = state
                .skills
                .read()
                .all()
                .iter()
                .take(50)
                .map(|s| {
                    json!({
                        "name": s.name,
                        "description": s.description,
                        "arguments": [
                            { "name": "args", "description": "Optional arguments passed to the local skill", "required": false }
                        ]
                    })
                })
                .collect();
            Ok(json!({ "prompts": prompts }))
        }
        "prompts/get" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .and_then(|a| a.get("args"))
                .and_then(|v| v.as_str());
            match state.skills.read().render_skill(name, args) {
                Ok(text) => Ok(json!({
                    "description": format!("Local skill: {name}"),
                    "messages": [{
                        "role": "user",
                        "content": { "type": "text", "text": text }
                    }]
                })),
                Err(e) => Err((-32602, e.to_string())),
            }
        }
        other => Err((-32601, format!("method not found: {other}"))),
    };

    if is_notification {
        return None;
    }

    match result {
        Ok(val) => Some(JsonRpcResponse::ok(req.id, val)),
        Err((code, msg)) => Some(JsonRpcResponse::err(req.id, code, msg)),
    }
}
