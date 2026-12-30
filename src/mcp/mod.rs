pub mod downstream;
pub mod http;
pub mod instructions;
pub mod stdio;

use crate::mcp::instructions::build_server_instructions;
use crate::state::{AppState, AuditEventDetail, AuditEventPayload};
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
            let response_val = json!({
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
            });
            state.record_event_with_detail(
                "mcp.initialize",
                format!("session={session_id} protocol={negotiated}"),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
                Some(AuditEventDetail {
                    method: Some("initialize".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(response_val.clone())),
                }),
            );
            Ok(response_val)
        }
        "notifications/initialized" | "notifications/cancelled" => {
            return None;
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let (trust, agent_enabled, allow_cli_backends) = {
                let cfg = state.config.read();
                (
                    cfg.security.trust_annotations,
                    cfg.agent.enabled,
                    cfg.agent.allow_cli_backends,
                )
            };
            let list =
                tools::list_tool_definitions_for_config(trust, agent_enabled, allow_cli_backends);
            let response_val = json!({ "tools": list });
            state.record_event_with_detail(
                "mcp.tools/list",
                format!("returned {} tools", list.len()),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
                Some(AuditEventDetail {
                    method: Some("tools/list".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(response_val.clone())),
                }),
            );
            Ok(response_val)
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

            let req_payload = AuditEventPayload::from_json(json!({
                "name": name.clone(),
                "arguments": args.clone(),
            }));

            let call_started_utc = chrono::Utc::now();
            let web_call_count = state.record_web_tool_call(session_id);
            let call_res = tools::call_tool(state.clone(), session_id, &name, args).await;
            let elapsed = started.elapsed().as_millis() as u64;
            let budget_footer = web_call_count.and_then(|count| {
                let cfg = state.config.read();
                let limit = cfg.server.estimated_web_call_limit;
                let warn_at = cfg.server.budget_warn_at;
                let handoff_at = cfg.server.budget_handoff_at;
                if limit == 0 || warn_at == 0 || count < warn_at {
                    return None;
                }
                if handoff_at > 0 && count >= handoff_at {
                    Some(format!(
                        "\n\n[laca budget: {count}/~{limit} web tool calls used in this prompt — NEAR HARD WEB LIMIT! Consolidate remaining work into 1 Agent(...) / McpScript(...) call or reply with your active task_id so work continues locally.]"
                    ))
                } else {
                    Some(format!(
                        "\n\n[laca budget: {count}/~{limit} web tool calls used in this prompt — avoid small follow-up calls; delegate remaining multi-step/reactive work to Agent(...) or 1 comprehensive McpScript(...) call.]"
                    ))
                }
            });
            match call_res {
                Ok(mut output_text) => {
                    if let Some(ref footer) = budget_footer
                        && !output_text.contains("[laca budget handoff:")
                    {
                        output_text.push_str(footer);
                    }
                    let response_val = json!({
                        "content": [{ "type": "text", "text": output_text }],
                        "isError": false
                    });
                    let ev_id = state.record_event_with_detail(
                        "mcp.tools/call",
                        format!("{name} ok ({} chars)", output_text.len()),
                        client_ua,
                        Some(elapsed),
                        false,
                        Some(AuditEventDetail {
                            method: Some("tools/call".to_string()),
                            tool_name: Some(name),
                            session_id: Some(session_id.to_string()),
                            request: Some(req_payload),
                            response: Some(AuditEventPayload::from_json(response_val.clone())),
                        }),
                    );
                    state
                        .bg_tasks
                        .link_origin_event(call_started_utc, ev_id, &output_text);
                    Ok(response_val)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let mut err_text = format!("Error executing {name}: {msg}");
                    if let Some(ref footer) = budget_footer {
                        err_text.push_str(footer);
                    }
                    let response_val = json!({
                        "content": [{ "type": "text", "text": err_text }],
                        "isError": true
                    });
                    let ev_id = state.record_event_with_detail(
                        "mcp.tools/call",
                        format!("{name} error: {}", msg.chars().take(160).collect::<String>()),
                        client_ua,
                        Some(elapsed),
                        true,
                        Some(AuditEventDetail {
                            method: Some("tools/call".to_string()),
                            tool_name: Some(name),
                            session_id: Some(session_id.to_string()),
                            request: Some(req_payload),
                            response: Some(AuditEventPayload::from_json(response_val.clone())),
                        }),
                    );
                    state
                        .bg_tasks
                        .link_origin_event(call_started_utc, ev_id, &err_text);
                    Ok(response_val)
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
            let response_val = json!({ "resources": resources });
            state.record_event_with_detail(
                "mcp.resources/list",
                format!("returned {} resources", resources.len()),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
                Some(AuditEventDetail {
                    method: Some("resources/list".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(response_val.clone())),
                }),
            );
            Ok(response_val)
        }
        "resources/read" => {
            let uri = req
                .params
                .get("uri")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let res = if let Some(skill_name) = uri.strip_prefix("skill://") {
                state
                    .skills
                    .read()
                    .render_skill(skill_name, None)
                    .map(|text| {
                        json!({
                            "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }]
                        })
                    })
                    .map_err(|e| (-32602, e.to_string()))
            } else if let Some(snip_id) = uri.strip_prefix("snip://") {
                state
                    .spillovers
                    .read_slice(snip_id, 1, 400)
                    .map(|text| {
                        json!({
                            "contents": [{ "uri": uri, "mimeType": "text/plain", "text": text }]
                        })
                    })
                    .map_err(|e| (-32602, e.to_string()))
            } else {
                Err((-32602, format!("unsupported resource URI '{uri}'")))
            };
            let is_err = res.is_err();
            let resp_for_event = match &res {
                Ok(v) => v.clone(),
                Err((code, msg)) => json!({ "error": { "code": code, "message": msg } }),
            };
            state.record_event_with_detail(
                "mcp.resources/read",
                if is_err {
                    format!("{uri} error")
                } else {
                    format!("{uri} ok")
                },
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                is_err,
                Some(AuditEventDetail {
                    method: Some("resources/read".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(resp_for_event)),
                }),
            );
            res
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
            let response_val = json!({ "prompts": prompts });
            state.record_event_with_detail(
                "mcp.prompts/list",
                format!("returned {} prompts", prompts.len()),
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                false,
                Some(AuditEventDetail {
                    method: Some("prompts/list".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(response_val.clone())),
                }),
            );
            Ok(response_val)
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
            let res = state
                .skills
                .read()
                .render_skill(name, args)
                .map(|text| {
                    json!({
                        "description": format!("Local skill: {name}"),
                        "messages": [{
                            "role": "user",
                            "content": { "type": "text", "text": text }
                        }]
                    })
                })
                .map_err(|e| (-32602, e.to_string()));
            let is_err = res.is_err();
            let resp_for_event = match &res {
                Ok(v) => v.clone(),
                Err((code, msg)) => json!({ "error": { "code": code, "message": msg } }),
            };
            state.record_event_with_detail(
                "mcp.prompts/get",
                if is_err {
                    format!("{name} error")
                } else {
                    format!("{name} ok")
                },
                client_ua,
                Some(started.elapsed().as_millis() as u64),
                is_err,
                Some(AuditEventDetail {
                    method: Some("prompts/get".to_string()),
                    tool_name: None,
                    session_id: Some(session_id.to_string()),
                    request: Some(AuditEventPayload::from_json(req.params.clone())),
                    response: Some(AuditEventPayload::from_json(resp_for_event)),
                }),
            );
            res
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
