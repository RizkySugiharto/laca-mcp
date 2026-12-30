use crate::config::AppConfig;
use crate::mcp::downstream::parse_downstream_tool_name;
use crate::recommendations::deps::find_in_path;
use crate::security::AccessMode;
use crate::state::{AppState, TaskKind, TaskStatus};
use crate::tools;
use crate::tools::tool_search::format_mcp_tool_result;
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

const MAX_VISION_IMAGES_PER_TURN: usize = 2;
const MAX_VISION_IMAGE_B64_CHARS: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct AgentArgs {
    action: Option<String>,
    description: Option<String>,
    prompt: Option<String>,
    /// Exact checkable success predicate (long-horizon brief contract).
    success_criteria: Option<String>,
    /// Explicit near-miss outcomes that do not count as completion.
    #[serde(default)]
    non_counting: Vec<String>,
    /// Domain failure-mode checklist audited before returning.
    #[serde(default)]
    verification_checklist: Vec<String>,
    cwd: Option<String>,
    subagent_type: Option<String>,
    backend: Option<String>,
    model: Option<String>,
    isolation: Option<String>,
    #[serde(default)]
    run_in_background: bool,
    agent_id: Option<String>,
    /// Maximum tool-calling iterations (default 40; set 0 for unlimited continuous loop).
    max_turns: Option<usize>,
    /// Optional CLI subagent timeout in seconds (default 0 = unlimited).
    timeout_secs: Option<u64>,
}

#[derive(Debug, Clone)]
enum ResolvedBackend {
    OpenAiHttp {
        base_url: String,
        api_key: Option<String>,
        model: String,
        label: String,
    },
    Cli {
        program: String,
        kind: CliKind,
        model: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliKind {
    Agy,
    OpenClaude,
    Claude,
    Codex,
    Gemini,
}

/// Fast synchronous probe of locally configured/installed Agent backends so `initialize.instructions`
/// can advertise live readiness to Gemini Web / remote clients without blocking startup.
pub fn detect_ready_backends_summary(cfg: &crate::config::AgentConfig) -> Vec<String> {
    if !cfg.enabled {
        return Vec::new();
    }
    let mut found = Vec::new();
    if let Some(ref base) = cfg.api_base_url
        && !base.trim().is_empty()
    {
        found.push(format!("HTTP API ({})", base.trim()));
    }
    if std::env::var("GEMINI_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        found.push("Gemini API".to_string());
    }
    if std::env::var("OPENAI_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        found.push("OpenAI API".to_string());
    }
    if cfg.allow_cli_backends {
        for (bin, label) in [
            ("agy", "agy CLI"),
            ("openclaude", "openclaude CLI"),
            ("claude", "claude CLI"),
            ("codex", "codex CLI"),
            ("gemini", "gemini CLI"),
        ] {
            if find_in_path(bin).is_some() {
                found.push(label.to_string());
            }
        }
    }
    found
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    execute_at_depth(state, session_id, raw_args, 0).await
}

pub async fn execute_at_depth(
    state: Arc<AppState>,
    session_id: &str,
    raw_args: Value,
    depth: usize,
) -> Result<String> {
    let args: AgentArgs = serde_json::from_value(raw_args).context("invalid Agent arguments")?;

    let action = args.action.as_deref().unwrap_or_else(|| {
        if args.prompt.is_some() {
            "run"
        } else if args.agent_id.is_some() {
            "status"
        } else {
            "list"
        }
    });

    match action {
        "list" => {
            let tasks: Vec<_> = state
                .bg_tasks
                .list()
                .into_iter()
                .filter(|t| t.kind == TaskKind::Agent)
                .collect();
            if tasks.is_empty() {
                return Ok("No subagent jobs recorded in this session.".into());
            }
            let mut out = format!("Subagent jobs ({}):\n", tasks.len());
            for t in tasks.iter().take(25) {
                out.push_str(&format!(
                    "- {} status={:?} lines={} — {}\n",
                    t.task_id, t.status, t.total_lines, t.description
                ));
            }
            Ok(out)
        }
        "stop" => {
            let id = args
                .agent_id
                .as_deref()
                .context("Agent action='stop' requires 'agent_id'")?;
            state.bg_tasks.stop(id)
        }
        "status" => {
            let id = args
                .agent_id
                .as_deref()
                .context("Agent action='status' requires 'agent_id'")?;
            // Coalesce wait up to 30s until completion so status checks don't burn multiple tool calls
            let (summary, lines, final_res) = state
                .bg_tasks
                .poll_delta_with_options(id, 30_000, 200, true)
                .await?;
            let mut out = format!(
                "[Agent id={} status={:?} — {}]\n",
                summary.task_id, summary.status, summary.description
            );
            if !lines.is_empty() {
                out.push_str(&format!("\n--- Progress ---\n{}\n", lines.join("\n")));
            }
            if let Some(res) = final_res {
                out.push_str(&format!("\n--- Result ---\n{res}\n"));
            }
            Ok(out)
        }
        "run" => run_subagent(state, session_id, args, depth).await,
        other => bail!("unknown Agent action '{other}' (expected run|status|stop|list)"),
    }
}

fn compose_long_horizon_prompt(
    raw_prompt: &str,
    success_criteria: Option<&str>,
    non_counting: &[String],
    verification_checklist: &[String],
) -> String {
    let mut out = String::from(raw_prompt);
    if let Some(sc) = success_criteria.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\n\nSUCCESS PREDICATE (must hold at return):\n{sc}"));
    }
    if !non_counting.is_empty() {
        out.push_str("\n\nDOES NOT COUNT (rejected near misses):");
        for item in non_counting {
            out.push_str(&format!("\n- {item}"));
        }
    }
    if !verification_checklist.is_empty() {
        out.push_str("\n\nVERIFICATION AUDIT CHECKLIST (verify every item before returning):");
        for item in verification_checklist {
            out.push_str(&format!("\n- {item}"));
        }
    }
    out
}

async fn run_subagent(
    state: Arc<AppState>,
    parent_session_id: &str,
    args: AgentArgs,
    depth: usize,
) -> Result<String> {
    let cfg = state.config.read().agent.clone();
    if !cfg.enabled {
        bail!(
            "Agent tool is disabled (`agent.enabled = false`). Do NOT retry `Agent(action=\"run\")` or invoke local agent CLIs; \
             solve this directly with `McpScript` (unlimited code-mode calls), `McpBatch` (declarative loops), `Batch`, `LSP`, `Read`, `Edit`, `Write`, `Grep`, `Glob`, or `Bash`. \
             (`status`, `stop`, and `list` remain available for already-running background agent jobs. The local owner can re-enable it from the loopback dashboard Tools tab or `laca agent enable`.)"
        );
    }
    let max_depth = state.config.read().script.max_nesting_depth;
    if depth >= max_depth {
        bail!(
            "Agent nesting depth limit reached (depth={depth}, max_nesting_depth={max_depth}). Increase `[script] max_nesting_depth` in config.toml if deeper nesting is required."
        );
    }
    let raw_prompt = args
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Agent action='run' requires 'prompt'")?
        .to_string();
    let prompt = compose_long_horizon_prompt(
        &raw_prompt,
        args.success_criteria.as_deref(),
        &args.non_counting,
        &args.verification_checklist,
    );
    let description = args
        .description
        .unwrap_or_else(|| raw_prompt.chars().take(50).collect());
    let subagent_type = args
        .subagent_type
        .unwrap_or_else(|| "general-purpose".to_string());
    let read_only = matches!(subagent_type.as_str(), "Explore" | "Plan" | "code-reviewer");

    let max_turns = match args.max_turns.unwrap_or(cfg.max_turns) {
        0 => 0,
        n => n.min(500),
    };
    let cli_timeout_secs = args.timeout_secs.unwrap_or(cfg.cli_timeout_secs);
    let bypass_perms =
        state.config.read().security.trust_annotations || cfg.cli_bypass_permissions;
    let vision_enabled = cfg.vision_enabled;
    let backend_pref = args
        .backend
        .as_deref()
        .unwrap_or(&cfg.default_backend)
        .to_string();
    let model_override = args.model.clone().or_else(|| {
        if read_only {
            cfg.fast_model.clone()
        } else {
            None
        }
    });

    let backend = resolve_backend(&cfg, &backend_pref, model_override.as_deref()).await?;

    // Optional working directory & git worktree isolation
    let base_cwd = state.session_cwd(parent_session_id);
    let parent_cwd = match args.cwd.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            let resolved = state.guard.read().resolve_path(p, &base_cwd, AccessMode::Read)?;
            if !resolved.is_dir() {
                bail!("Agent cwd '{}' is not a directory", resolved.display());
            }
            resolved
        }
        _ => base_cwd,
    };
    let use_worktree = args.isolation.as_deref() == Some("worktree");
    let (work_cwd, worktree_note) = if use_worktree {
        match create_git_worktree(&parent_cwd).await {
            Ok((wt_path, branch)) => (
                wt_path.clone(),
                Some(format!("worktree={} branch={branch}", wt_path.display())),
            ),
            Err(err) => (
                parent_cwd.clone(),
                Some(format!("worktree fallback to cwd ({err})")),
            ),
        }
    } else {
        (parent_cwd.clone(), None)
    };

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (agent_id, notify) = state.bg_tasks.register(
        "agent",
        TaskKind::Agent,
        format!("[{subagent_type}] {description}"),
        cancel_tx,
    );

    // Ensure child session exists with its isolated CWD
    let child_session = format!("subagent-{agent_id}");
    state.set_session_cwd(&child_session, work_cwd.clone());

    let state_bg = state.clone();
    let aid = agent_id.clone();
    let wt_note_bg = worktree_note.clone();
    let backend_bg = backend.clone();
    let subagent_type_bg = subagent_type.clone();
    let run_bg_flag = args.run_in_background;
    let agent_started = Instant::now();

    tokio::spawn(async move {
        let turns_label = if max_turns == 0 {
            "unlimited".to_string()
        } else {
            max_turns.to_string()
        };
        let exec_fut = async {
            match backend_bg {
                ResolvedBackend::OpenAiHttp {
                    base_url,
                    api_key,
                    model,
                    label,
                } => {
                    state_bg.bg_tasks.push_line(
                        &aid,
                        format!(
                            "Starting native Rust autonomous agent via {label} (model={model}, max_turns={turns_label}, vision={vision_enabled})"
                        ),
                    );
                    run_http_agent_loop(
                        state_bg.clone(),
                        &aid,
                        &child_session,
                        &base_url,
                        api_key.as_deref(),
                        &model,
                        &subagent_type_bg,
                        read_only,
                        &prompt,
                        max_turns,
                        depth + 1,
                        vision_enabled,
                    )
                    .await
                }
                ResolvedBackend::Cli {
                    program,
                    kind,
                    model,
                } => {
                    state_bg.bg_tasks.push_line(
                        &aid,
                        format!(
                            "Delegating autonomous task to local CLI '{program}' (read_only={read_only}, bypass_perms={bypass_perms}, timeout={}s)",
                            if cli_timeout_secs == 0 {
                                "unlimited".to_string()
                            } else {
                                cli_timeout_secs.to_string()
                            }
                        ),
                    );
                    run_cli_subagent(
                        state_bg.clone(),
                        &aid,
                        &program,
                        kind,
                        model.as_deref(),
                        &work_cwd,
                        &prompt,
                        read_only,
                        bypass_perms,
                        max_turns,
                        cli_timeout_secs,
                    )
                    .await
                }
            }
        };

        let result = tokio::select! {
            res = exec_fut => res,
            _ = cancel_rx => Err(anyhow::anyhow!("cancelled by Monitor/Agent stop")),
        };

        let promoted_to_bg = run_bg_flag || agent_started.elapsed().as_secs() >= 5;
        match result {
            Ok(mut text) => {
                if let Some(note) = wt_note_bg {
                    text.push_str(&format!("\n\n[isolation: {note}]"));
                }
                let compacted = state_bg.spillovers.compact_or_spill(
                    "Agent",
                    &description,
                    &text,
                    18_000,
                );
                state_bg
                    .bg_tasks
                    .finish(&aid, TaskStatus::Completed, Some(0), Some(compacted.clone()));
                if promoted_to_bg {
                    state_bg.notify_background_task_completion(
                        &aid,
                        "Agent",
                        &description,
                        true,
                        &compacted,
                    );
                }
            }
            Err(err) => {
                let msg = format!("Subagent failed: {err:#}");
                state_bg.bg_tasks.push_line(&aid, msg.clone());
                state_bg
                    .bg_tasks
                    .finish(&aid, TaskStatus::Failed, Some(1), Some(msg.clone()));
                if promoted_to_bg && !msg.contains("cancelled by Monitor") {
                    state_bg.notify_background_task_completion(
                        &aid,
                        "Agent",
                        &description,
                        false,
                        &msg,
                    );
                }
            }
        }
    });

    if args.run_in_background {
        return Ok(format!(
            "Subagent launched in background.\n- agent_id: {agent_id}\n- profile: {subagent_type}\n- isolation: {}\nUse `Agent(action=\"status\", agent_id=\"{agent_id}\")` or `Monitor(action=\"poll\", task_id=\"{agent_id}\", wait_ms=40000)` to wait for completion and collect the final result in 1 call.",
            worktree_note.as_deref().unwrap_or("none")
        ));
    }

    // Wait up to sync_wait_ms (default 44s) to beat Gemini Web's 60s timeout cleanly
    let wait_ms = cfg.sync_wait_ms.clamp(2_000, 45_000);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
    loop {
        if let Some((summary, final_res)) = state.bg_tasks.get_summary(&agent_id)
            && summary.status != TaskStatus::Running
        {
            return Ok(format!(
                "[Agent {agent_id} ({subagent_type}) status={:?}]\n\n{}",
                summary.status,
                final_res.unwrap_or_else(|| "(no output)".into())
            ));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(format!(
                "Subagent still running after {wait_ms}ms — continuing asynchronously in background.\n- agent_id: {agent_id}\n- Use `Agent(action=\"status\", agent_id=\"{agent_id}\")` or `Monitor(action=\"poll\", task_id=\"{agent_id}\", wait_ms=40000)` to wait for exit and fetch the final result."
            ));
        }
        let rem = deadline.saturating_duration_since(now);
        let _ = tokio::time::timeout(rem, notify.notified()).await;
    }
}

fn is_read_only_leaf(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "Read" | "Glob" | "Grep" | "LSP" | "RepoMap" | "Skill" | "snip"
    )
}

/// Native Rust OpenAI-compatible multi-turn tool-calling agent loop with parallel read-only lanes,
/// multimodal vision image forwarding (with automatic text fallback), and unlimited continuous runs
/// when `max_turns == 0` (works with 9Router, Ollama, OpenAI, OpenRouter, Gemini).
#[allow(clippy::too_many_arguments)]
async fn run_http_agent_loop(
    state: Arc<AppState>,
    agent_id: &str,
    child_session: &str,
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    subagent_type: &str,
    read_only: bool,
    prompt: &str,
    max_turns: usize,
    child_depth: usize,
    vision_enabled: bool,
) -> Result<String> {
    let max_depth = state.config.read().script.max_nesting_depth;
    let can_nest = child_depth < max_depth && state.config.read().agent.enabled;
    let allowed_tools: Vec<&str> = if read_only {
        vec!["Read", "Glob", "Grep", "LSP", "RepoMap", "Skill", "snip"]
    } else if can_nest {
        vec![
            "Read",
            "Write",
            "Edit",
            "Glob",
            "Grep",
            "LSP",
            "Bash",
            "Monitor",
            "RepoMap",
            "Skill",
            "snip",
            "ToolSearch",
            "McpBatch",
            "McpScript",
            "Batch",
            "Agent",
        ]
    } else {
        vec![
            "Read",
            "Write",
            "Edit",
            "Glob",
            "Grep",
            "LSP",
            "Bash",
            "Monitor",
            "RepoMap",
            "Skill",
            "snip",
            "ToolSearch",
            "McpBatch",
            "Batch",
        ]
    };

    let openai_tools: Vec<Value> = tools::list_tool_definitions(true)
        .into_iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| allowed_tools.contains(&n))
        })
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["inputSchema"]
                }
            })
        })
        .collect();

    // Universal autonomous agent system prompt (coding, desktop GUI via computer-use, browser, continuous ops)
    let system_prompt = format!(
        "You are an autonomous local executor agent ({subagent_type}) running directly on the user's machine.\n\
         Working directory (CWD): {}\n\
         Allowed tools: {:?}\n\n\
         CONTRACT:\n\
         1. UNIVERSAL EXECUTION: Handle coding, debugging, research, desktop GUI automation (`computer-use` MCP), browser flows (`chrome-devtools-mcp`), and multi-step recovery loops end-to-end without handing incomplete work back early.\n\
         2. EVIDENCE-GROUNDED: Every reported file path, line number, window/app state, edit, and exit code MUST trace directly to tool output observed in this session. Never fabricate or assume unverified state.\n\
         3. BATCHING & CODE MODE EFFICIENCY: Use `ToolSearch(query=\"<server>\")` (compact signatures by default), `McpBatch(server=..., calls=[...])`, and `McpScript(language=\"python\"|\"javascript\", code=...)` for multi-step/looping external MCP workflows; use `RepoMap(include_snippets=true)`, `Read(files=[...])`, `Grep(queries=[...])`, `Edit(edits=[...], verify_command=...)`, and `Batch(steps=[...])` for codebase work.\n\
         4. ADAPT ON FAILURE: If one strategy fails (e.g. GUI app launch blocked, selector missing, build error), inspect the actual output/screen and try alternative approaches until the goal is verifiably achieved.\n\
         5. AUDIT BEFORE RETURN: Verify your outcome satisfies every requirement. Return a concise, concrete summary of verified actions and results.",
        state.session_cwd(child_session).display(),
        allowed_tools
    );

    let mut messages: Vec<Value> = vec![
        json!({ "role": "system", "content": system_prompt }),
        json!({ "role": "user", "content": prompt }),
    ];

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let mut vision_active = vision_enabled;
    let mut turn = 0usize;

    loop {
        turn += 1;
        if max_turns > 0 && turn > max_turns {
            bail!("subagent reached max_turns={max_turns} without returning a final answer");
        }
        let turn_label = if max_turns == 0 {
            format!("turn {turn}/∞")
        } else {
            format!("turn {turn}/{max_turns}")
        };
        state
            .bg_tasks
            .push_line(agent_id, format!("{turn_label}: calling {model}"));

        let (status, text) = loop {
            let body = json!({
                "model": model,
                "messages": messages,
                "tools": openai_tools,
                "tool_choice": "auto"
            });

            let mut req = client.post(&endpoint).json(&body);
            if let Some(k) = api_key {
                req = req.bearer_auth(k);
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("subagent HTTP request failed ({endpoint})"))?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success()
                && vision_active
                && has_vision_messages(&messages)
                && matches!(status.as_u16(), 400 | 415 | 422)
            {
                // Automatic text/OCR fallback when the active HTTP model rejects multimodal image blocks.
                vision_active = false;
                strip_vision_messages(&mut messages);
                state.bg_tasks.push_line(
                    agent_id,
                    "[vision] model rejected image_url blocks — falling back to text/accessibility/OCR"
                        .to_string(),
                );
                continue;
            }
            break (status, text);
        };
        if !status.is_success() {
            bail!(
                "subagent API returned HTTP {status}: {}",
                text.chars().take(400).collect::<String>()
            );
        }

        let parsed: Value = serde_json::from_str(&text).with_context(|| {
            format!(
                "invalid JSON from subagent API: {}",
                &text[..text.len().min(300)]
            )
        })?;
        let msg = parsed
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .cloned()
            .context("missing choices[0].message in API response")?;

        let tool_calls = msg
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        messages.push(msg.clone());

        if tool_calls.is_empty() {
            let final_text = msg
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("(empty subagent response)")
                .to_string();
            return Ok(final_text);
        }

        // Partition tool calls into contiguous read-only parallel lanes and sequential mutating calls
        let parsed_calls: Vec<(String, String, Value)> = tool_calls
            .into_iter()
            .map(|tc| {
                let call_id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("call_0")
                    .to_string();
                let fn_name = tc
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_args = tc
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let parsed_args: Value =
                    serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                (call_id, fn_name, parsed_args)
            })
            .collect();

        let mut turn_images: Vec<(String, String)> = Vec::new();
        let mut i = 0usize;
        while i < parsed_calls.len() {
            if is_read_only_leaf(&parsed_calls[i].1) {
                let start = i;
                while i < parsed_calls.len() && is_read_only_leaf(&parsed_calls[i].1) {
                    i += 1;
                }
                let batch = &parsed_calls[start..i];
                let futs = batch.iter().map(|(call_id, fn_name, parsed_args)| {
                    let st = state.clone();
                    let aid_s = agent_id.to_string();
                    let cs = child_session.to_string();
                    let allowed = allowed_tools.clone();
                    let stype = subagent_type.to_string();
                    let cid = call_id.clone();
                    let fname = fn_name.clone();
                    let pargs = parsed_args.clone();
                    async move {
                        st.bg_tasks
                            .push_line(&aid_s, format!("  -> [parallel] tool {fname}"));
                        let (out, imgs) = dispatch_subagent_tool(
                            st,
                            &cs,
                            &fname,
                            pargs,
                            &allowed,
                            &stype,
                            child_depth,
                            vision_active,
                        )
                        .await;
                        (cid, out, imgs)
                    }
                });
                for (cid, tool_out, imgs) in join_all(futs).await {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": cid,
                        "content": tool_out
                    }));
                    for img in imgs {
                        if turn_images.len() < MAX_VISION_IMAGES_PER_TURN {
                            turn_images.push(img);
                        }
                    }
                }
            } else {
                let (call_id, fn_name, parsed_args) = &parsed_calls[i];
                state
                    .bg_tasks
                    .push_line(agent_id, format!("  -> tool {fn_name}"));
                let (tool_out, imgs) = dispatch_subagent_tool(
                    state.clone(),
                    child_session,
                    fn_name,
                    parsed_args.clone(),
                    &allowed_tools,
                    subagent_type,
                    child_depth,
                    vision_active,
                )
                .await;
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": tool_out
                }));
                for img in imgs {
                    if turn_images.len() < MAX_VISION_IMAGES_PER_TURN {
                        turn_images.push(img);
                    }
                }
                i += 1;
            }
        }

        if vision_active && !turn_images.is_empty() {
            // Keep only the latest screenshot turn in history to avoid ballooning vision token usage.
            strip_vision_messages(&mut messages);
            let mut parts = vec![json!({
                "type": "text",
                "text": "[Attached screenshot(s) returned by the tool call above — inspect visually and decide the next action.]"
            })];
            for (mime, b64) in turn_images {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime};base64,{b64}") }
                }));
            }
            messages.push(json!({
                "role": "user",
                "content": parts
            }));
        }
    }
}

fn has_vision_messages(messages: &[Value]) -> bool {
    messages.iter().any(|m| {
        m.get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|arr| {
                arr.iter()
                    .any(|p| p.get("type").and_then(|t| t.as_str()) == Some("image_url"))
            })
    })
}

fn strip_vision_messages(messages: &mut Vec<Value>) {
    messages.retain(|m| {
        !m.get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|arr| {
                arr.iter()
                    .any(|p| p.get("type").and_then(|t| t.as_str()) == Some("image_url"))
            })
    });
}

fn extract_vision_images(val: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(arr) = val.get("content").and_then(|v| v.as_array()) else {
        return out;
    };
    for block in arr {
        if out.len() >= MAX_VISION_IMAGES_PER_TURN {
            break;
        }
        if block.get("type").and_then(|t| t.as_str()) == Some("image")
            && let Some(data) = block.get("data").and_then(|d| d.as_str())
            && !data.is_empty()
            && data.len() <= MAX_VISION_IMAGE_B64_CHARS
        {
            let mime = block
                .get("mimeType")
                .or_else(|| block.get("mime_type"))
                .and_then(|m| m.as_str())
                .unwrap_or("image/png")
                .to_string();
            out.push((mime, data.to_string()));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_subagent_tool(
    state: Arc<AppState>,
    child_session: &str,
    fn_name: &str,
    parsed_args: Value,
    allowed_tools: &[&str],
    subagent_type: &str,
    child_depth: usize,
    capture_vision: bool,
) -> (String, Vec<(String, String)>) {
    if !allowed_tools.contains(&fn_name) {
        return (
            format!("Error: tool '{fn_name}' is not permitted for {subagent_type} subagent."),
            Vec::new(),
        );
    }

    // Intercept direct downstream MCP invocations via ToolSearch when vision forwarding is active
    // so we capture raw base64 screenshot blocks cleanly alongside formatted text.
    if capture_vision
        && fn_name == "ToolSearch"
        && let Some(invoke_tool) = parsed_args
            .get("invoke_tool")
            .and_then(|v| v.as_str())
            .map(str::trim)
        && invoke_tool.starts_with("mcp__")
        && let Ok((server_name, _)) = parse_downstream_tool_name(invoke_tool)
    {
        let invoke_args = parsed_args
            .get("invoke_args")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let timeout_ms = parsed_args.get("timeout_ms").and_then(|v| v.as_u64());
        let opts = state
            .downstream
            .effective_call_options(server_name, timeout_ms);
        return match state
            .downstream
            .call_tool_with_options(invoke_tool, invoke_args, opts, None)
            .await
        {
            Ok(raw_val) => {
                let imgs = extract_vision_images(&raw_val);
                let formatted = format_mcp_tool_result(&raw_val);
                let compacted =
                    state
                        .spillovers
                        .compact_or_spill("ToolSearch", invoke_tool, &formatted, 18_000);
                (compacted, imgs)
            }
            Err(e) => (format!("Error: {e:#}"), Vec::new()),
        };
    }

    let res = match fn_name {
        "Read" => tools::read::execute(state, child_session, parsed_args).await,
        "Write" => tools::write::execute(state, child_session, parsed_args).await,
        "Edit" => tools::edit::execute(state, child_session, parsed_args).await,
        "Glob" => tools::glob::execute(state, child_session, parsed_args).await,
        "Grep" => tools::grep::execute(state, child_session, parsed_args).await,
        "LSP" => tools::lsp_tool::execute(state, child_session, parsed_args).await,
        "Bash" => tools::bash::execute(state, child_session, parsed_args).await,
        "Monitor" => tools::monitor::execute(state, child_session, parsed_args).await,
        "RepoMap" => tools::repomap_tool::execute(state, child_session, parsed_args).await,
        "Skill" => tools::skill_tool::execute(state, child_session, parsed_args).await,
        "snip" => tools::snip::execute(state, child_session, parsed_args).await,
        "ToolSearch" => tools::tool_search::execute(state, child_session, parsed_args).await,
        "McpBatch" => {
            tools::call_tool_boxed(
                state,
                child_session.to_string(),
                "McpBatch".to_string(),
                parsed_args,
                child_depth,
            )
            .await
        }
        "McpScript" => {
            tools::call_tool_boxed(
                state,
                child_session.to_string(),
                "McpScript".to_string(),
                parsed_args,
                child_depth,
            )
            .await
        }
        "Agent" => {
            tools::call_tool_boxed(
                state,
                child_session.to_string(),
                "Agent".to_string(),
                parsed_args,
                child_depth,
            )
            .await
        }
        "Batch" => {
            tools::batch::execute_scoped_at_depth(
                state,
                child_session,
                parsed_args,
                allowed_tools,
                child_depth,
            )
            .await
        }
        _ => Err(anyhow::anyhow!("tool '{fn_name}' not permitted in subagent")),
    };
    let text = match res {
        Ok(ok) => ok,
        Err(e) => format!("Error: {e:#}"),
    };
    (text, Vec::new())
}

fn write_ephemeral_cli_mcp_config(state: &AppState, agent_id: &str) -> Option<PathBuf> {
    let servers = state.config.read().downstream_mcp.servers.clone();
    let mut mcp_servers = serde_json::Map::new();
    for (name, spec) in servers {
        if spec.disabled {
            continue;
        }
        if let Some(cmd) = spec.command {
            let mut obj = serde_json::Map::new();
            obj.insert("command".into(), json!(cmd));
            if !spec.args.is_empty() {
                obj.insert("args".into(), json!(spec.args));
            }
            if !spec.env.is_empty() {
                obj.insert("env".into(), json!(spec.env));
            }
            mcp_servers.insert(name, Value::Object(obj));
        } else if let Some(url) = spec.url {
            let mut obj = serde_json::Map::new();
            obj.insert("url".into(), json!(url));
            if !spec.headers.is_empty() {
                obj.insert("headers".into(), json!(spec.headers));
            }
            mcp_servers.insert(name, Value::Object(obj));
        }
    }
    if mcp_servers.is_empty() {
        return None;
    }
    let dir = state.data_dir.join("script_runs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("agent-mcp-{agent_id}.json"));
    let payload = json!({ "mcpServers": mcp_servers });
    if serde_json::to_string_pretty(&payload)
        .ok()
        .and_then(|s| std::fs::write(&path, s).ok())
        .is_some()
    {
        Some(path)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_cli_subagent(
    state: Arc<AppState>,
    agent_id: &str,
    program: &str,
    kind: CliKind,
    model: Option<&str>,
    cwd: &Path,
    prompt: &str,
    read_only: bool,
    bypass_perms: bool,
    max_turns: usize,
    cli_timeout_secs: u64,
) -> Result<String> {
    let mcp_cfg_path = if matches!(kind, CliKind::OpenClaude | CliKind::Claude) {
        write_ephemeral_cli_mcp_config(&state, agent_id)
    } else {
        None
    };

    let mut cmd = if cfg!(windows) && !program.to_lowercase().ends_with(".exe") {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(program);
        c
    } else {
        Command::new(program)
    };
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match kind {
        CliKind::Agy => {
            let mode = if read_only { "plan" } else { "auto" };
            let timeout_str = format!("{cli_timeout_secs}s");
            cmd.args([
                "-p",
                prompt,
                "--output-format",
                "text",
                "--mode",
                mode,
                "--print-timeout",
                &timeout_str,
            ]);
            if bypass_perms && !read_only {
                cmd.arg("--dangerously-skip-permissions");
            }
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
        CliKind::OpenClaude | CliKind::Claude => {
            let perm_mode = if read_only {
                "plan"
            } else if bypass_perms {
                "bypassPermissions"
            } else {
                "acceptEdits"
            };
            cmd.args([
                "-p",
                prompt,
                "--output-format",
                "text",
                "--permission-mode",
                perm_mode,
                "--no-session-persistence",
            ]);
            if max_turns > 0 {
                let turns_str = max_turns.to_string();
                cmd.args(["--max-turns", &turns_str]);
            }
            if let Some(ref cfg_path) = mcp_cfg_path {
                cmd.arg("--mcp-config").arg(cfg_path);
            }
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
        CliKind::Codex => {
            cmd.arg("exec");
            if read_only {
                cmd.args(["--sandbox", "read-only"]);
            } else if bypass_perms {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            } else {
                cmd.arg("--full-auto");
            }
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
            cmd.arg(prompt);
        }
        CliKind::Gemini => {
            cmd.args(["-p", prompt]);
            if bypass_perms && !read_only {
                cmd.arg("--yolo");
            }
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            if let Some(ref p) = mcp_cfg_path {
                let _ = std::fs::remove_file(p);
            }
            return Err(err).with_context(|| format!("failed launching local CLI subagent '{program}'"));
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_buf = Arc::new(parking_lot::Mutex::new(String::new()));
    let stderr_buf = Arc::new(parking_lot::Mutex::new(String::new()));

    let out_task = stdout_pipe.map(|pipe| {
        let st = state.clone();
        let tid = agent_id.to_string();
        let buf = stdout_buf.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                st.bg_tasks.push_line(&tid, line.clone());
                let mut g = buf.lock();
                if g.len() < 256 * 1024 {
                    g.push_str(&line);
                    g.push('\n');
                }
            }
        })
    });
    let err_task = stderr_pipe.map(|pipe| {
        let st = state.clone();
        let tid = agent_id.to_string();
        let buf = stderr_buf.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                st.bg_tasks.push_line(&tid, format!("[stderr] {line}"));
                let mut g = buf.lock();
                if g.len() < 128 * 1024 {
                    g.push_str(&line);
                    g.push('\n');
                }
            }
        })
    });

    let wait_res = if cli_timeout_secs > 0 {
        match tokio::time::timeout(
            std::time::Duration::from_secs(cli_timeout_secs),
            child.wait(),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => {
                let _ = child.kill().await;
                if let Some(ref p) = mcp_cfg_path {
                    let _ = std::fs::remove_file(p);
                }
                bail!("CLI subagent '{program}' timed out after {cli_timeout_secs}s");
            }
        }
    } else {
        child.wait().await
    };

    if let Some(h) = out_task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), h).await;
    }
    if let Some(h) = err_task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), h).await;
    }
    if let Some(ref p) = mcp_cfg_path {
        let _ = std::fs::remove_file(p);
    }

    let status = wait_res.with_context(|| format!("failed waiting on CLI subagent '{program}'"))?;
    let stdout = stdout_buf.lock().clone();
    let stderr = stderr_buf.lock().clone();
    if !status.success() && stdout.trim().is_empty() {
        bail!("CLI subagent exited with {:?}: {stderr}", status.code());
    }
    Ok(stdout)
}

async fn resolve_backend(
    cfg: &crate::config::AgentConfig,
    pref: &str,
    model_override: Option<&str>,
) -> Result<ResolvedBackend> {
    let pref = pref.trim().to_lowercase();

    for (name, bin, kind) in [
        ("agy", "agy", CliKind::Agy),
        ("openclaude", "openclaude", CliKind::OpenClaude),
        ("claude", "claude", CliKind::Claude),
        ("codex", "codex", CliKind::Codex),
        ("gemini", "gemini", CliKind::Gemini),
    ] {
        if pref == name {
            if !cfg.allow_cli_backends {
                bail!(
                    "local CLI subagent backend '{name}' is disabled (`agent.allow_cli_backends = false`). \
                     Use an HTTP backend (9Router, Ollama, `agent.api_base_url`, GEMINI_API_KEY, OPENAI_API_KEY), \
                     or run `McpScript`/`McpBatch`/`Batch` directly. The local owner can opt in via the loopback dashboard Tools tab or `laca agent allow-cli`."
                );
            }
            let p = find_in_path(bin)
                .with_context(|| format!("`{bin}` CLI not found on PATH"))?;
            return Ok(ResolvedBackend::Cli {
                program: p.to_string_lossy().into_owned(),
                kind,
                model: model_override.map(|s| s.to_string()),
            });
        }
    }

    // Explicit configured API base URL
    if (pref == "http" || pref == "auto")
        && let Some(ref base) = cfg.api_base_url
    {
        let api_key = AppConfig::resolve_secret(cfg.api_key.as_deref());
        let model =
            resolve_model_id(base, api_key.as_deref(), model_override, &cfg.default_model).await;
        return Ok(ResolvedBackend::OpenAiHttp {
            base_url: base.clone(),
            api_key,
            model,
            label: format!("configured HTTP API ({base})"),
        });
    }

    // Auto-detect local 9Router at http://127.0.0.1:20128/v1
    if pref == "9router" || pref == "auto" {
        let router_base = "http://127.0.0.1:20128/v1";
        let api_key = AppConfig::resolve_secret(cfg.api_key.as_deref())
            .or_else(|| std::env::var("NINEROUTER_API_KEY").ok());
        if let Some(first_model) = probe_models_endpoint(router_base, api_key.as_deref()).await {
            let model = pick_model(model_override, &cfg.default_model, &first_model);
            return Ok(ResolvedBackend::OpenAiHttp {
                base_url: router_base.into(),
                api_key,
                model,
                label: "9Router (localhost:20128)".into(),
            });
        } else if pref == "9router" {
            bail!("9Router was requested but http://127.0.0.1:20128/v1/models is not reachable");
        }
    }

    // Auto-detect local Ollama OpenAI-compat endpoint at http://127.0.0.1:11434/v1
    if pref == "auto" {
        let ollama_base = "http://127.0.0.1:11434/v1";
        if let Some(first_model) = probe_models_endpoint(ollama_base, None).await {
            let model = pick_model(model_override, &cfg.default_model, &first_model);
            return Ok(ResolvedBackend::OpenAiHttp {
                base_url: ollama_base.into(),
                api_key: None,
                model,
                label: "Ollama (localhost:11434)".into(),
            });
        }
    }

    // Auto-detect direct env API keys
    if pref == "auto" {
        if let Some(key) = std::env::var("GEMINI_API_KEY").ok().filter(|k| !k.is_empty()) {
            let model = pick_model(model_override, &cfg.default_model, "gemini-2.5-flash");
            return Ok(ResolvedBackend::OpenAiHttp {
                base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
                api_key: Some(key),
                model,
                label: "Gemini OpenAI-compatible API".into(),
            });
        }
        if let Some(key) = std::env::var("OPENAI_API_KEY").ok().filter(|k| !k.is_empty()) {
            let model = pick_model(model_override, &cfg.default_model, "gpt-4.1-mini");
            return Ok(ResolvedBackend::OpenAiHttp {
                base_url: "https://api.openai.com/v1".into(),
                api_key: Some(key),
                model,
                label: "OpenAI API".into(),
            });
        }
        if cfg.allow_cli_backends {
            for (bin, kind) in [
                ("agy", CliKind::Agy),
                ("openclaude", CliKind::OpenClaude),
                ("claude", CliKind::Claude),
                ("codex", CliKind::Codex),
                ("gemini", CliKind::Gemini),
            ] {
                if let Some(p) = find_in_path(bin) {
                    return Ok(ResolvedBackend::Cli {
                        program: p.to_string_lossy().into_owned(),
                        kind,
                        model: model_override.map(|s| s.to_string()),
                    });
                }
            }
        }
    }

    if cfg.allow_cli_backends {
        bail!(
            "no Agent subagent backend available. Start 9Router (localhost:20128) or Ollama, set `agent.api_base_url` + `agent.api_key` in config.toml, export GEMINI_API_KEY / OPENAI_API_KEY, or install `agy` / `openclaude` / `claude` / `codex` / `gemini` CLI."
        )
    } else {
        bail!(
            "no HTTP Agent subagent backend available (local CLI backends are disabled: `agent.allow_cli_backends = false`). Start 9Router (localhost:20128) or Ollama, set `agent.api_base_url` + `agent.api_key` in config.toml, export GEMINI_API_KEY / OPENAI_API_KEY, or use `McpScript`/`McpBatch`/`Batch` directly."
        )
    }
}

async fn probe_models_endpoint(base_url: &str, api_key: Option<&str>) -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(800))
        .build()
        .ok()?;
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(k) = api_key {
        req = req.bearer_auth(k);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    v.get("data")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("id"))
        .and_then(|id| id.as_str())
        .map(|s| s.to_string())
        .or_else(|| Some("default".to_string()))
}

async fn resolve_model_id(
    base_url: &str,
    api_key: Option<&str>,
    override_m: Option<&str>,
    cfg_default: &str,
) -> String {
    if let Some(m) = override_m.filter(|s| !s.is_empty() && *s != "auto") {
        return m.to_string();
    }
    if !cfg_default.is_empty() && cfg_default != "auto" {
        return cfg_default.to_string();
    }
    probe_models_endpoint(base_url, api_key)
        .await
        .unwrap_or_else(|| "gpt-4.1-mini".to_string())
}

fn pick_model(override_m: Option<&str>, cfg_default: &str, detected: &str) -> String {
    if let Some(m) = override_m.filter(|s| !s.is_empty() && *s != "auto") {
        return m.to_string();
    }
    if !cfg_default.is_empty() && cfg_default != "auto" {
        return cfg_default.to_string();
    }
    detected.to_string()
}

async fn create_git_worktree(repo_cwd: &Path) -> Result<(PathBuf, String)> {
    let mut top_cmd = Command::new("git");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        top_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let top_out = top_cmd
        .current_dir(repo_cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .await?;
    if !top_out.status.success() {
        bail!("not a git repository");
    }
    let top = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
    let id8 = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let branch = format!("laca-agent-{id8}");
    let wt_dir = top.join(".worktrees").join(&branch);
    std::fs::create_dir_all(wt_dir.parent().unwrap_or(&top))?;

    let mut add_cmd = Command::new("git");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        add_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let add = add_cmd
        .current_dir(&top)
        .args([
            "worktree",
            "add",
            "-b",
            &branch,
            &wt_dir.to_string_lossy(),
        ])
        .output()
        .await?;
    if !add.status.success() {
        bail!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );
    }
    Ok((dunce::canonicalize(&wt_dir).unwrap_or(wt_dir), branch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_helpers_extract_detect_and_strip_image_messages() {
        let raw = json!({
            "content": [
                { "type": "text", "text": "screen captured" },
                { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" }
            ]
        });
        let imgs = extract_vision_images(&raw);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].0, "image/png");
        assert_eq!(imgs[0].1, "iVBORw0KGgo=");

        let mut msgs = vec![
            json!({ "role": "system", "content": "sys" }),
            json!({
                "role": "user",
                "content": [
                    { "type": "text", "text": "screenshot" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } }
                ]
            }),
        ];
        assert!(has_vision_messages(&msgs));
        strip_vision_messages(&mut msgs);
        assert!(!has_vision_messages(&msgs));
        assert_eq!(msgs.len(), 1);
    }

    #[tokio::test]
    async fn resolve_backend_and_summary_respect_enabled_and_allow_cli_flags() {
        let mut cfg = crate::config::AgentConfig::default();
        assert!(cfg.enabled);
        assert!(!cfg.allow_cli_backends);

        // Explicit CLI backend rejected when allow_cli_backends = false
        let err = resolve_backend(&cfg, "agy", None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("allow_cli_backends = false"),
            "unexpected err: {err:#}"
        );

        // Summary must not advertise local CLI binaries when allow_cli_backends = false
        let summary = detect_ready_backends_summary(&cfg);
        assert!(
            !summary.iter().any(|s| s.ends_with(" CLI")),
            "summary leaked CLI backend: {summary:?}"
        );

        // Summary returns empty when enabled = false even if api_base_url is set
        cfg.enabled = false;
        cfg.api_base_url = Some("http://127.0.0.1:9999/v1".to_string());
        assert!(detect_ready_backends_summary(&cfg).is_empty());
    }
}
