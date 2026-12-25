use crate::config::AppConfig;
use crate::security::AccessMode;
use crate::state::{AppState, TaskKind, TaskStatus};
use crate::tools;
use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;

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
    max_turns: Option<usize>,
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

#[derive(Debug, Clone, Copy)]
enum CliKind {
    Agy,
    OpenClaude,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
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
        "run" => run_subagent(state, session_id, args).await,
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
) -> Result<String> {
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

    let cfg = state.config.read().agent.clone();
    let max_turns = args.max_turns.unwrap_or(cfg.max_turns).clamp(1, 30);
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

    tokio::spawn(async move {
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
                        format!("Starting native Rust subagent via {label} (model={model}, max_turns={max_turns})"),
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
                        format!("Delegating subagent to local CLI '{program}' (read_only={read_only})"),
                    );
                    run_cli_subagent(
                        &program,
                        kind,
                        model.as_deref(),
                        &work_cwd,
                        &prompt,
                        read_only,
                        max_turns,
                    )
                    .await
                }
            }
        };

        let result = tokio::select! {
            res = exec_fut => res,
            _ = cancel_rx => Err(anyhow::anyhow!("cancelled by Monitor/Agent stop")),
        };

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
                    .finish(&aid, TaskStatus::Completed, Some(0), Some(compacted));
            }
            Err(err) => {
                let msg = format!("Subagent failed: {err:#}");
                state_bg.bg_tasks.push_line(&aid, msg.clone());
                state_bg
                    .bg_tasks
                    .finish(&aid, TaskStatus::Failed, Some(1), Some(msg));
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
        "Read" | "Glob" | "Grep" | "RepoMap" | "Skill" | "snip"
    )
}

/// Native Rust OpenAI-compatible multi-turn tool-calling agent loop with parallel read-only lanes
/// and long-horizon outcome-first discipline (works with 9Router, Ollama, OpenAI, OpenRouter, Gemini).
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
) -> Result<String> {
    let allowed_tools: Vec<&str> = if read_only {
        vec!["Read", "Glob", "Grep", "RepoMap", "Skill", "snip"]
    } else {
        vec![
            "Read", "Write", "Edit", "Glob", "Grep", "Bash", "RepoMap", "Skill", "snip", "Batch",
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

    // Pseudo-formal outcome-first long-horizon system prompt
    let system_prompt = format!(
        "You are an autonomous local Rust coding subagent ({subagent_type}).\n\
         Working directory (CWD): {}\n\
         Allowed tools: {:?}\n\n\
         CONTRACT:\n\
         1. EVIDENCE-GROUNDED: Every reported file path, line number, symbol, edit, and command exit code MUST trace directly to tool output observed in this session. Never fabricate or assume unverified disk state.\n\
         2. BATCHING EFFICIENCY: Minimize iterations by using `RepoMap(include_snippets=true)`, `Read(files=[...])`, `Grep(queries=[...])`, `Edit(edits=[...], verify_command=...)`, and `Batch(steps=[...])`.\n\
         3. DOES NOT COUNT: Partial sketches, unapplied code blocks in prose, or unverified fixes do not count as done. If mutating files, run the relevant build/test/typecheck before returning.\n\
         4. AUDIT BEFORE RETURN: Verify your changes satisfy every requirement and left no syntax errors or unintended side effects. Return a concise, concrete deliverable listing verified changes and exact verification output.",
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

    for turn in 1..=max_turns {
        state
            .bg_tasks
            .push_line(agent_id, format!("turn {turn}/{max_turns}: calling {model}"));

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
                        let out =
                            dispatch_subagent_tool(st, &cs, &fname, pargs, &allowed, &stype).await;
                        (cid, out)
                    }
                });
                for (cid, tool_out) in join_all(futs).await {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": cid,
                        "content": tool_out
                    }));
                }
            } else {
                let (call_id, fn_name, parsed_args) = &parsed_calls[i];
                state
                    .bg_tasks
                    .push_line(agent_id, format!("  -> tool {fn_name}"));
                let tool_out = dispatch_subagent_tool(
                    state.clone(),
                    child_session,
                    fn_name,
                    parsed_args.clone(),
                    &allowed_tools,
                    subagent_type,
                )
                .await;
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": tool_out
                }));
                i += 1;
            }
        }
    }

    bail!("subagent reached max_turns={max_turns} without returning a final answer")
}

async fn dispatch_subagent_tool(
    state: Arc<AppState>,
    child_session: &str,
    fn_name: &str,
    parsed_args: Value,
    allowed_tools: &[&str],
    subagent_type: &str,
) -> String {
    if !allowed_tools.contains(&fn_name) {
        return format!("Error: tool '{fn_name}' is not permitted for {subagent_type} subagent.");
    }
    let res = match fn_name {
        "Read" => tools::read::execute(state, child_session, parsed_args).await,
        "Write" => tools::write::execute(state, child_session, parsed_args).await,
        "Edit" => tools::edit::execute(state, child_session, parsed_args).await,
        "Glob" => tools::glob::execute(state, child_session, parsed_args).await,
        "Grep" => tools::grep::execute(state, child_session, parsed_args).await,
        "Bash" => tools::bash::execute(state, child_session, parsed_args).await,
        "RepoMap" => tools::repomap_tool::execute(state, child_session, parsed_args).await,
        "Skill" => tools::skill_tool::execute(state, child_session, parsed_args).await,
        "snip" => tools::snip::execute(state, child_session, parsed_args).await,
        "Batch" => {
            tools::batch::execute_scoped(state, child_session, parsed_args, allowed_tools).await
        }
        _ => Err(anyhow::anyhow!("tool '{fn_name}' not permitted in subagent")),
    };
    match res {
        Ok(ok) => ok,
        Err(e) => format!("Error: {e:#}"),
    }
}

async fn run_cli_subagent(
    program: &str,
    kind: CliKind,
    model: Option<&str>,
    cwd: &Path,
    prompt: &str,
    read_only: bool,
    max_turns: usize,
) -> Result<String> {
    let mut cmd = if cfg!(windows) && !program.to_lowercase().ends_with(".exe") {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(program);
        c
    } else {
        Command::new(program)
    };
    cmd.current_dir(cwd);
    match kind {
        CliKind::Agy => {
            let mode = if read_only { "plan" } else { "accept-edits" };
            cmd.args([
                "-p",
                prompt,
                "--output-format",
                "text",
                "--mode",
                mode,
                "--print-timeout",
                "300s",
            ]);
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
        CliKind::OpenClaude => {
            let perm_mode = if read_only { "plan" } else { "acceptEdits" };
            let turns_str = max_turns.to_string();
            cmd.args([
                "-p",
                prompt,
                "--output-format",
                "text",
                "--permission-mode",
                perm_mode,
                "--max-turns",
                &turns_str,
                "--no-session-persistence",
            ]);
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
    }
    let out = cmd
        .output()
        .await
        .with_context(|| format!("failed launching local CLI subagent '{program}'"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() && stdout.trim().is_empty() {
        bail!("CLI subagent exited with {:?}: {stderr}", out.status.code());
    }
    Ok(stdout)
}

async fn resolve_backend(
    cfg: &crate::config::AgentConfig,
    pref: &str,
    model_override: Option<&str>,
) -> Result<ResolvedBackend> {
    let pref = pref.trim().to_lowercase();

    if pref == "agy" {
        let bin = find_binary(&["agy.exe", "agy"]).context("`agy` CLI not found on PATH")?;
        return Ok(ResolvedBackend::Cli {
            program: bin,
            kind: CliKind::Agy,
            model: model_override.map(|s| s.to_string()),
        });
    }
    if pref == "openclaude" {
        let bin = find_binary(&["openclaude.cmd", "openclaude"])
            .context("`openclaude` CLI not found on PATH")?;
        return Ok(ResolvedBackend::Cli {
            program: bin,
            kind: CliKind::OpenClaude,
            model: model_override.map(|s| s.to_string()),
        });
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
        if let Some(bin) = find_binary(&["agy.exe", "agy"]) {
            return Ok(ResolvedBackend::Cli {
                program: bin,
                kind: CliKind::Agy,
                model: model_override.map(|s| s.to_string()),
            });
        }
        if let Some(bin) = find_binary(&["openclaude.cmd", "openclaude"]) {
            return Ok(ResolvedBackend::Cli {
                program: bin,
                kind: CliKind::OpenClaude,
                model: model_override.map(|s| s.to_string()),
            });
        }
    }

    bail!(
        "no Agent subagent backend available. Start 9Router (localhost:20128) or Ollama, set `agent.api_base_url` + `agent.api_key` in config.toml, or export GEMINI_API_KEY / OPENAI_API_KEY."
    )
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

fn find_binary(names: &[&str]) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for n in names {
            let p = dir.join(n);
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

async fn create_git_worktree(repo_cwd: &Path) -> Result<(PathBuf, String)> {
    let top_out = Command::new("git")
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

    let add = Command::new("git")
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
