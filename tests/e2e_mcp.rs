use axum::Router;
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use laca::config::AppConfig;
use laca::mcp::http::build_router;
use laca::state::AppState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn spawn_test_server(
    cfg: AppConfig,
    data_dir: &std::path::Path,
    default_cwd: &std::path::Path,
) -> (String, Arc<AppState>) {
    let state =
        AppState::build_with_cwd(data_dir.to_path_buf(), cfg, default_cwd.to_path_buf()).unwrap();
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (format!("http://{}", addr), state)
}

async fn mcp_call(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    session_id: &str,
    method: &str,
    params: Value,
) -> Value {
    let resp = client
        .post(format!("{base}/mcp"))
        .bearer_auth(token)
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    resp.json::<Value>().await.unwrap()
}

#[tokio::test]
async fn full_gemini_web_oauth_and_12_tool_e2e_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let proj_a = tmp.path().join("project_a");
    let proj_b = tmp.path().join("project_b");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    // Create a project-local skill in proj_a and a different project-local skill in proj_b
    let skill_dir_a = proj_a.join(".agents/skills/rust-check");
    std::fs::create_dir_all(&skill_dir_a).unwrap();
    std::fs::write(
        skill_dir_a.join("SKILL.md"),
        "---\nname: rust-check\ndescription: Verify Rust crate health cleanly.\n---\n# Rust Check\nTarget: $ARGUMENTS\n",
    )
    .unwrap();

    let skill_dir_b = proj_b.join(".agents/skills/proj-b-only");
    std::fs::create_dir_all(&skill_dir_b).unwrap();
    std::fs::write(
        skill_dir_b.join("SKILL.md"),
        "---\nname: proj-b-only\ndescription: Dynamic skill in project B.\n---\n# Project B Skill\nArgs: $ARGUMENTS\n",
    )
    .unwrap();

    // Start a mock OpenAI-compatible HTTP LLM server to verify the native Rust `Agent` tool loop
    let mock_turns = Arc::new(AtomicUsize::new(0));
    let mock_turns_c = mock_turns.clone();
    let mock_llm = Router::new().route(
        "/v1/chat/completions",
        post(move |_body: axum::Json<Value>| {
            let step = mock_turns_c.fetch_add(1, Ordering::SeqCst);
            async move {
                if step == 0 {
                    axum::Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "tool_calls": [{
                                    "id": "call_read_1",
                                    "type": "function",
                                    "function": {
                                        "name": "Read",
                                        "arguments": "{\"file_path\":\"src/lib.rs\"}"
                                    }
                                }]
                            }
                        }]
                    }))
                } else {
                    axum::Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Verified src/lib.rs contains greet_world()."
                            }
                        }]
                    }))
                }
            }
        }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(llm_listener, mock_llm).await.unwrap();
    });

    let mut cfg = AppConfig::default();
    cfg.skills.auto_discover_global = false;
    cfg.skills.auto_discover_project = true;
    cfg.downstream_mcp.auto_import_local_configs = false;
    cfg.agent.default_backend = "http".into();
    cfg.agent.api_base_url = Some(format!("http://{llm_addr}/v1"));
    cfg.agent.default_model = "mock-coder".into();

    let (base, state) = spawn_test_server(cfg, &data_dir, &proj_a).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Unauthenticated /mcp must return 401 with RFC 9728 WWW-Authenticate header
    let unauth = client
        .post(format!("{base}/mcp"))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
    let www_auth = unauth
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(www_auth.contains("oauth-protected-resource"));

    // 2. OAuth discovery metadata endpoints return HTTP 200 JSON
    let prm: Value = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(prm["resource"].as_str().unwrap().ends_with("/mcp"));

    let asm: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(asm["registration_endpoint"].as_str().unwrap().ends_with("/oauth/register"));
    assert_eq!(asm["code_challenge_methods_supported"][0], "S256");

    // 3. Dynamic Client Registration (RFC 7591) with Google Account Linking redirect URI
    let redirect_uri = "https://oauth-redirect.googleusercontent.com/r/gemini-custom-mcp-test";
    let dcr: Value = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Gemini Web Test",
            "redirect_uris": [redirect_uri]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = dcr["client_id"].as_str().unwrap().to_string();
    let client_secret = dcr["client_secret"].as_str().unwrap().to_string();

    // 4. Authorize with PKCE S256 + Setup PIN
    let verifier = "test-pkce-code-verifier-1234567890-abcdefghijklmnopqrstuvwxyz";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let pin = state.oauth.setup_pin();

    let auth_resp = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "approve"),
            ("pin", &pin),
            ("client_id", &client_id),
            ("redirect_uri", redirect_uri),
            ("state", "xyz123"),
            ("scope", "mcp"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), reqwest::StatusCode::SEE_OTHER);
    let loc = auth_resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let parsed_loc = url::Url::parse(loc).unwrap();
    let code = parsed_loc
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    // 5. Exchange authorization code + PKCE verifier for access + refresh token
    let tok: Value = client
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect_uri),
            ("client_id", &client_id),
            ("client_secret", &client_secret),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = tok["access_token"].as_str().unwrap().to_string();
    assert!(tok["refresh_token"].as_str().is_some());

    // 6. GET /mcp returns 405 Method Not Allowed (Google Connected Apps spec)
    let get_mcp = client.get(format!("{base}/mcp")).send().await.unwrap();
    assert_eq!(get_mcp.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);

    // 7. Loopback admin UI blocks tunneled/forwarded traffic
    let blocked_ui = client
        .get(format!("{base}/api/local/status"))
        .header("X-Forwarded-For", "8.8.8.8")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_ui.status(), reqwest::StatusCode::FORBIDDEN);

    let ok_ui = client
        .get(format!("{base}/api/local/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_ui.status(), reqwest::StatusCode::OK);

    // 8. MCP initialize + tools/list verification
    let sid = "test-session-1";
    let init = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "initialize",
        json!({ "protocolVersion": "2025-11-25" }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("rust-check")
    );

    let list = mcp_call(&client, &base, &token, sid, "tools/list", json!({})).await;
    let tools_arr = list["result"]["tools"].as_array().unwrap();
    let names: HashSet<&str> = tools_arr
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let expected: HashSet<&str> = [
        "Agent",
        "Bash",
        "Batch",
        "Edit",
        "Glob",
        "Grep",
        "LSP",
        "McpBatch",
        "McpScript",
        "Monitor",
        "Read",
        "RepoMap",
        "Skill",
        "snip",
        "ToolSearch",
        "Write",
    ]
    .into_iter()
    .collect();
    assert_eq!(names, expected);

    // 9. Write -> Read (dedup stub) -> Edit -> Glob -> Grep -> RepoMap -> Skill -> Bash -> Monitor -> snip -> ToolSearch -> Agent
    let w = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "Write",
            "arguments": {
                "file_path": "src/lib.rs",
                "content": "pub fn greet_world() -> &'static str {\n    \"hello\"\n}\n"
            }
        }),
    )
    .await;
    assert_eq!(w["result"]["isError"], false);

    // Read second time without changes hits dedup stub
    let r_stub = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Read", "arguments": { "file_path": "src/lib.rs" } }),
    )
    .await;
    assert!(
        r_stub["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("FILE_UNCHANGED_STUB")
    );

    // Edit
    let ed = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "Edit",
            "arguments": {
                "file_path": "src/lib.rs",
                "old_string": "\"hello\"",
                "new_string": "\"hello gemini\""
            }
        }),
    )
    .await;
    assert!(
        ed["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("+    \"hello gemini\"")
    );

    // Glob & Grep
    let gl = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Glob", "arguments": { "pattern": "**/*.rs" } }),
    )
    .await;
    assert!(
        gl["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("src/lib.rs")
    );

    let gr = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "Grep",
            "arguments": { "pattern": "hello gemini", "output_mode": "content" }
        }),
    )
    .await;
    assert!(
        gr["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("src/lib.rs:2:")
    );

    // RepoMap
    let rm = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "RepoMap", "arguments": { "query": "greet_world" } }),
    )
    .await;
    assert!(
        rm["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("greet_world")
    );

    // Skill
    let sk = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Skill", "arguments": { "skill": "rust-check", "args": "--release" } }),
    )
    .await;
    assert!(
        sk["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Target: --release")
    );

    // Bash (cross-OS echo)
    let sh = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Bash", "arguments": { "command": "echo laca_bash_ok" } }),
    )
    .await;
    assert!(
        sh["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("laca_bash_ok")
    );

    // Monitor list
    let mon = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Monitor", "arguments": { "action": "list" } }),
    )
    .await;
    assert_eq!(mon["result"]["isError"], false);

    // snip note + notes
    let sn = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "snip",
            "arguments": { "action": "note", "note_key": "goal", "note_value": "ship v1" }
        }),
    )
    .await;
    assert_eq!(sn["result"]["isError"], false);

    // ToolSearch deferred built-in undo + search
    let ts = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "ToolSearch", "arguments": { "query": "undo" } }),
    )
    .await;
    assert!(
        ts["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("builtin__file_undo")
    );

    // 10. Any-directory access: write & read directly in a completely separate directory (`proj_b`)
    let proj_b_file = proj_b.join("hello_b.txt").display().to_string();
    let wb = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "Write",
            "arguments": {
                "file_path": proj_b_file,
                "content": "from project B\n"
            }
        }),
    )
    .await;
    assert_eq!(wb["result"]["isError"], false);

    // 11. Protected internal OAuth state file must remain blocked even with any-directory access
    let oauth_secret_path = data_dir.join("oauth_state.json").display().to_string();
    let blocked_secret = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Read", "arguments": { "file_path": oauth_secret_path } }),
    )
    .await;
    assert_eq!(blocked_secret["result"]["isError"], true);

    // 12. Bash `cd` persists session CWD -> Skill dynamically discovers project B's local skill
    let cd_cmd = if cfg!(windows) {
        format!("Set-Location '{}'", proj_b.display())
    } else {
        format!("cd '{}'", proj_b.display())
    };
    let cd_res = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Bash", "arguments": { "command": cd_cmd } }),
    )
    .await;
    assert_eq!(cd_res["result"]["isError"], false);

    let sk_b = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({ "name": "Skill", "arguments": { "skill": "proj-b-only", "args": "ok-b" } }),
    )
    .await;
    assert_eq!(sk_b["result"]["isError"], false);
    assert!(
        sk_b["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Args: ok-b")
    );

    // Agent multi-turn tool-calling loop against mock LLM (passing explicit cwd=proj_a + long-horizon brief fields)
    let ag = mcp_call(
        &client,
        &base,
        &token,
        sid,
        "tools/call",
        json!({
            "name": "Agent",
            "arguments": {
                "description": "Inspect lib.rs",
                "prompt": "Read src/lib.rs and tell me what function it defines.",
                "success_criteria": "Report the exact function name defined in src/lib.rs.",
                "non_counting": ["Guessing without reading the file"],
                "verification_checklist": ["Verify symbol matches src/lib.rs on disk"],
                "cwd": proj_a.display().to_string(),
                "subagent_type": "Explore"
            }
        }),
    )
    .await;
    assert_eq!(ag["result"]["isError"], false);
    assert!(
        ag["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("greet_world()")
    );

    // 13. Rotating Mcp-Session-Id continuity (simulating Gemini Web stateless cloud workers):
    // Read on worker-A, then Edit on worker-B (brand-new Mcp-Session-Id, same OAuth Bearer token) MUST succeed!
    let target_cfg = proj_a.join("netlify.toml");
    std::fs::write(
        &target_cfg,
        "[build]\n  command = \"pnpm run build\"\n  publish = \"dist/client\"\n",
    )
    .unwrap();

    let read_worker_a = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-A",
        "tools/call",
        json!({ "name": "Read", "arguments": { "file_path": target_cfg.display().to_string() } }),
    )
    .await;
    assert_eq!(read_worker_a["result"]["isError"], false);

    let edit_worker_b = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-B-rotated",
        "tools/call",
        json!({
            "name": "Edit",
            "arguments": {
                "file_path": target_cfg.display().to_string(),
                "old_string": "command = \"pnpm run build\"",
                "new_string": "command = \"pnpm run build:netlify\"",
                "verify_command": "echo edit_verified_ok"
            }
        }),
    )
    .await;
    assert_eq!(edit_worker_b["result"]["isError"], false);
    let edit_b_txt = edit_worker_b["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(edit_b_txt.contains("pnpm run build:netlify"));
    assert!(edit_b_txt.contains("edit_verified_ok"));

    // 14. Disk persistence across `laca` restart: new AppState on same data_dir retains CWD & read_files!
    {
        let mut restart_cfg = AppConfig::default();
        restart_cfg.skills.auto_discover_global = false;
        restart_cfg.downstream_mcp.auto_import_local_configs = false;
        let (base2, _state2) = spawn_test_server(restart_cfg, &data_dir, &proj_a).await;

        let edit_after_restart = mcp_call(
            &client,
            &base2,
            &token,
            "gemini-worker-C-post-restart",
            "tools/call",
            json!({
                "name": "Edit",
                "arguments": {
                    "file_path": target_cfg.display().to_string(),
                    "old_string": "publish = \"dist/client\"",
                    "new_string": "publish = \"dist/public\""
                }
            }),
        )
        .await;
        assert_eq!(edit_after_restart["result"]["isError"], false);
        assert!(
            edit_after_restart["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("dist/public")
        );
    }

    // 15. Hybrid 13th `Batch` tool + native batch params (Read/Write/Edit/Grep/Glob/Bash/Skill) + RepoMap snippets
    // Also plant noisy build artifacts to verify Grep skips dist/ and lockfiles automatically.
    std::fs::create_dir_all(proj_a.join("dist")).unwrap();
    std::fs::write(proj_a.join("dist/bundle.js"), "const sentinel_token = 'NOISE_IN_DIST';\n").unwrap();
    std::fs::write(proj_a.join("pnpm-lock.yaml"), "sentinel_token: NOISE_IN_LOCK\n").unwrap();

    let batch_res = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-D",
        "tools/call",
        json!({
            "name": "Batch",
            "arguments": {
                "cwd": proj_a.display().to_string(),
                "mode": "auto",
                "steps": [
                    {
                        "id": "write-two",
                        "tool": "Write",
                        "arguments": {
                            "files": [
                                { "file_path": "src/a.rs", "content": "pub fn alpha() -> i32 { 1 }\n" },
                                { "file_path": "src/b.rs", "content": "pub fn beta() -> i32 { 2 }\n" }
                            ]
                        }
                    },
                    {
                        "id": "read-two",
                        "tool": "Read",
                        "arguments": {
                            "files": [
                                { "file_path": "src/a.rs", "force": true },
                                { "file_path": "src/b.rs", "force": true }
                            ]
                        }
                    },
                    {
                        "id": "grep-batch",
                        "tool": "Grep",
                        "arguments": {
                            "queries": [
                                { "pattern": "alpha", "output_mode": "files_with_matches" },
                                { "pattern": "NOISE_IN_", "output_mode": "files_with_matches" }
                            ]
                        }
                    },
                    {
                        "id": "glob-batch",
                        "tool": "Glob",
                        "arguments": {
                            "patterns": ["src/*.rs", "*.toml"]
                        }
                    },
                    {
                        "id": "edit-multi",
                        "tool": "Edit",
                        "arguments": {
                            "edits": [
                                { "file_path": "src/a.rs", "old_string": "{ 1 }", "new_string": "{ 10 }" },
                                { "file_path": "src/b.rs", "old_string": "{ 2 }", "new_string": "{ 20 }" }
                            ]
                        }
                    },
                    {
                        "id": "bash-parallel",
                        "tool": "Bash",
                        "arguments": {
                            "parallel": true,
                            "commands": [
                                { "name": "c1", "command": "echo batch_cmd_1" },
                                { "name": "c2", "command": "echo batch_cmd_2" }
                            ]
                        }
                    },
                    {
                        "id": "repomap-rag",
                        "tool": "RepoMap",
                        "arguments": {
                            "query": "netlify publish",
                            "include_snippets": true
                        }
                    }
                ]
            }
        }),
    )
    .await;
    assert_eq!(batch_res["result"]["isError"], false);
    let btxt = batch_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        btxt.contains("completed=7/7, ok=7, errors=0"),
        "unexpected batch output:\n{btxt}"
    );
    assert!(btxt.contains("src/a.rs"));
    assert!(btxt.contains("No matches found for pattern 'NOISE_IN_'"));
    assert!(btxt.contains("batch_cmd_1"));
    assert!(btxt.contains("batch_cmd_2"));
    assert!(btxt.contains("Context-Enriched Snippets"));

    // Nested Batch must be rejected
    let nested_batch = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-D",
        "tools/call",
        json!({
            "name": "Batch",
            "arguments": {
                "steps": [{ "tool": "Batch", "arguments": { "steps": [] } }]
            }
        }),
    )
    .await;
    assert_eq!(nested_batch["result"]["isError"], true);

    // 16. Coalesced Monitor test: waits for process exit and drains all lines in 1 poll!
    let mon_cmd = if cfg!(windows) {
        "Write-Output 'line-one'; Start-Sleep -Milliseconds 150; Write-Output 'line-two'; Write-Output 'line-three'"
    } else {
        "echo line-one; sleep 0.15; echo line-two; echo line-three"
    };
    let mon_start = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-E",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": {
                "action": "start",
                "command": mon_cmd,
                "description": "coalesced multi-line test"
            }
        }),
    )
    .await;
    assert_eq!(mon_start["result"]["isError"], false);
    let mon_start_txt = mon_start["result"]["content"][0]["text"].as_str().unwrap();
    let tid = mon_start_txt
        .lines()
        .find_map(|l| l.strip_prefix("- task_id: "))
        .unwrap()
        .trim()
        .to_string();

    let mon_poll = mcp_call(
        &client,
        &base,
        &token,
        "gemini-worker-E",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": {
                "action": "poll",
                "task_id": tid,
                "wait_ms": 10000
            }
        }),
    )
    .await;
    assert_eq!(mon_poll["result"]["isError"], false);
    let poll_txt = mon_poll["result"]["content"][0]["text"].as_str().unwrap();
    assert!(poll_txt.contains("status=Completed"));
    assert!(poll_txt.contains("line-one"));
    assert!(poll_txt.contains("line-two"));
    assert!(poll_txt.contains("line-three"));
}

#[tokio::test]
async fn downstream_mcp_resilience_progress_background_cache_and_reconnect() {
    use laca::config::DownstreamServerSpec;

    // Requires `node` on PATH (standard dev host prerequisite)
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&work_dir).unwrap();

    let crash_marker = tmp.path().join("crashed_once.flag");
    let mock_script = tmp.path().join("mock_downstream_mcp.mjs");
    std::fs::write(
        &mock_script,
        format!(
            r#"import readline from 'node:readline';
import fs from 'node:fs';

const marker = {marker_json};
const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + '\n');
}}

rl.on('line', (line) => {{
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {{ req = JSON.parse(trimmed); }} catch {{ return; }}
  const {{ id, method, params }} = req;
  if (method === 'initialize') {{
    send({{ jsonrpc: '2.0', id, result: {{ protocolVersion: '2025-03-26', capabilities: {{ tools: {{}} }}, serverInfo: {{ name: 'mock-chrome', version: '1.0.0' }} }} }});
  }} else if (method === 'tools/list') {{
    send({{ jsonrpc: '2.0', id, result: {{ tools: [
      {{ name: 'fast_echo', description: 'Fast echo tool', inputSchema: {{ type: 'object', properties: {{ msg: {{ type: 'string' }} }} }} }},
      {{ name: 'progress_slow', description: 'Emits progress past inactivity timeout', inputSchema: {{ type: 'object', properties: {{}} }} }},
      {{ name: 'very_slow', description: 'Exceeds sync_wait_ms and completes in background', inputSchema: {{ type: 'object', properties: {{}} }} }},
      {{ name: 'crash_once', description: 'Exits on first call then succeeds after reconnect', inputSchema: {{ type: 'object', properties: {{}} }} }},
      {{ name: 'stderr_timeout', description: 'Writes stderr diagnostic then hangs', inputSchema: {{ type: 'object', properties: {{}} }} }}
    ] }} }});
  }} else if (method === 'tools/call') {{
    const name = params?.name;
    const args = params?.arguments || {{}};
    const token = params?._meta?.progressToken;
    if (name === 'fast_echo') {{
      setTimeout(() => {{
        send({{ jsonrpc: '2.0', id, result: {{ content: [{{ type: 'text', text: 'echo:' + (args.msg || '') }}] }} }});
      }}, 40);
    }} else if (name === 'progress_slow') {{
      let step = 0;
      const iv = setInterval(() => {{
        step++;
        if (token) {{
          send({{ jsonrpc: '2.0', method: 'notifications/progress', params: {{ progressToken: token, progress: step, total: 3, message: 'step-' + step }} }});
        }}
        if (step >= 3) {{
          clearInterval(iv);
          setTimeout(() => {{
            send({{ jsonrpc: '2.0', id, result: {{ content: [{{ type: 'text', text: 'progress-completed!' }}] }} }});
          }}, 150);
        }}
      }}, 500);
    }} else if (name === 'very_slow') {{
      let step = 0;
      const iv = setInterval(() => {{
        step++;
        if (token) {{
          send({{ jsonrpc: '2.0', method: 'notifications/progress', params: {{ progressToken: token, progress: step, total: 4, message: 'bg-step-' + step }} }});
        }}
        if (step >= 4) {{
          clearInterval(iv);
          setTimeout(() => {{
            send({{ jsonrpc: '2.0', id, result: {{ content: [{{ type: 'text', text: 'very-slow-done!' }}] }} }});
          }}, 250);
        }}
      }}, 800);
    }} else if (name === 'crash_once') {{
      if (!fs.existsSync(marker)) {{
        fs.writeFileSync(marker, '1');
        process.stderr.write('MOCK_CRASH_DIAG: first run died intentionally\n');
        process.exit(1);
      }}
      send({{ jsonrpc: '2.0', id, result: {{ content: [{{ type: 'text', text: 'recovered-after-crash' }}] }} }});
    }} else if (name === 'stderr_timeout') {{
      process.stderr.write('CHROME_APPROVAL_NEEDED: click Allow in Chrome\n');
      // Intentionally never reply to trigger timeout + stderr capture
    }}
  }}
}});
"#,
            marker_json = serde_json::to_string(&crash_marker.display().to_string()).unwrap()
        ),
    )
    .unwrap();

    let mut cfg = AppConfig::default();
    cfg.server.require_oauth = false;
    cfg.skills.auto_discover_global = false;
    cfg.downstream_mcp.auto_import_local_configs = false;
    cfg.downstream_mcp.init_timeout_ms = 15_000;
    cfg.downstream_mcp.list_timeout_ms = 10_000;
    cfg.downstream_mcp.call_timeout_ms = 1_200;
    cfg.downstream_mcp.max_total_timeout_ms = 12_000;
    cfg.downstream_mcp.sync_wait_ms = 2_800;
    cfg.downstream_mcp.prewarm_on_startup = false;
    cfg.downstream_mcp.servers.insert(
        "mock-chrome".to_string(),
        DownstreamServerSpec {
            command: Some("node".to_string()),
            args: vec![mock_script.display().to_string()],
            ..Default::default()
        },
    );

    let (base, state) = spawn_test_server(cfg.clone(), &data_dir, &work_dir).await;
    let client = reqwest::Client::new();

    // 1. Discovery caches schemas to disk
    let search_res = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({ "name": "ToolSearch", "arguments": { "query": "mock-chrome" } }),
    )
    .await;
    assert_eq!(search_res["result"]["isError"], false);
    let search_txt = search_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_txt.contains("mcp__mock-chrome__fast_echo"));
    assert!(data_dir.join("downstream_tools_cache.json").is_file());

    // 2. Concurrent multiplexed calls via ToolSearch `calls[]`
    let batch_calls = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "ToolSearch",
            "arguments": {
                "calls": [
                    { "id": "a", "tool": "mcp__mock-chrome__fast_echo", "arguments": { "msg": "one" } },
                    { "id": "b", "tool": "mcp__mock-chrome__fast_echo", "arguments": { "msg": "two" } }
                ]
            }
        }),
    )
    .await;
    assert_eq!(batch_calls["result"]["isError"], false);
    let batch_txt = batch_calls["result"]["content"][0]["text"].as_str().unwrap();
    assert!(batch_txt.contains("ok=2, errors=0"));
    assert!(batch_txt.contains("echo:one"));
    assert!(batch_txt.contains("echo:two"));

    // 3. Progress-resetting beats 1200ms inactivity deadline (takes ~1650ms, < 2800ms sync_wait_ms)
    let prog_res = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "ToolSearch",
            "arguments": { "invoke_tool": "mcp__mock-chrome__progress_slow", "invoke_args": {} }
        }),
    )
    .await;
    assert_eq!(prog_res["result"]["isError"], false);
    assert!(
        prog_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("progress-completed!")
    );

    // 4. Slow call exceeding sync_wait_ms (2800ms) auto-promotes to Monitor (`mcp-<id>`) instead of failing!
    let bg_promo = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "ToolSearch",
            "arguments": { "invoke_tool": "mcp__mock-chrome__very_slow", "invoke_args": {} }
        }),
    )
    .await;
    assert_eq!(bg_promo["result"]["isError"], false);
    let promo_txt = bg_promo["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        promo_txt.contains("auto-promoted to background"),
        "expected background handoff:\n{promo_txt}"
    );
    let mcp_tid = promo_txt
        .lines()
        .find_map(|l| l.strip_prefix("- task_id: "))
        .expect("missing task_id in background handoff")
        .trim()
        .to_string();
    assert!(mcp_tid.starts_with("mcp-"));

    let mon_done = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": { "action": "poll", "task_id": mcp_tid, "wait_ms": 8000 }
        }),
    )
    .await;
    assert_eq!(mon_done["result"]["isError"], false);
    let mon_txt = mon_done["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mon_txt.contains("status=Completed"));
    assert!(mon_txt.contains("very-slow-done!"));

    // 4b. Dedicated `McpBatch` tool with top-level `server` shorthand, sequential mode, compact output,
    //     step_delay_ms, and direct `mcp__*` shorthand inside `Batch`.
    let mcp_batch_res = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "McpBatch",
            "arguments": {
                "server": "mock-chrome",
                "mode": "sequential",
                "output_mode": "compact",
                "step_delay_ms": 20,
                "calls": [
                    { "id": "s1", "tool": "fast_echo", "arguments": { "msg": "alpha" } },
                    { "id": "s2", "tool": "fast_echo", "arguments": { "msg": "beta" } },
                    { "id": "s3", "tool": "fast_echo", "arguments": { "msg": "gamma" } }
                ]
            }
        }),
    )
    .await;
    assert_eq!(mcp_batch_res["result"]["isError"], false);
    let mb_txt = mcp_batch_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mb_txt.contains("mode=sequential, executed=3, ok=3, errors=0"));
    assert!(mb_txt.contains("echo:alpha"));
    assert!(mb_txt.contains("echo:gamma"));

    // 4c. `McpBatch` exceeding sync_wait_ms auto-promotes the whole sequential pipeline to Monitor (`mcp-<id>`)
    let mb_bg = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "McpBatch",
            "arguments": {
                "server": "mock-chrome",
                "mode": "sequential",
                "sync_wait_ms": 1200,
                "calls": [
                    { "id": "k1", "tool": "fast_echo", "arguments": { "msg": "before-slow" } },
                    { "id": "k2", "tool": "very_slow", "arguments": {} }
                ]
            }
        }),
    )
    .await;
    assert_eq!(mb_bg["result"]["isError"], false);
    let mb_bg_txt = mb_bg["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        mb_bg_txt.contains("auto-promoted to background"),
        "expected McpBatch background promotion:\n{mb_bg_txt}"
    );
    let mb_tid = mb_bg_txt
        .lines()
        .find_map(|l| l.strip_prefix("- task_id: "))
        .expect("missing task_id in McpBatch background handoff")
        .trim()
        .to_string();
    let mb_mon = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": { "action": "poll", "task_id": mb_tid, "wait_ms": 8000 }
        }),
    )
    .await;
    assert_eq!(mb_mon["result"]["isError"], false);
    let mb_mon_txt = mb_mon["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mb_mon_txt.contains("status=Completed"));
    assert!(mb_mon_txt.contains("before-slow"));
    assert!(mb_mon_txt.contains("very-slow-done!"));

    // 4d. `Batch` supports direct `mcp__<server>__<tool>` step shorthand + `delay_ms`
    let direct_batch = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "Batch",
            "arguments": {
                "mode": "sequential",
                "steps": [
                    { "id": "d1", "tool": "mcp__mock-chrome__fast_echo", "arguments": { "msg": "direct-1" }, "delay_ms": 15 },
                    { "id": "d2", "tool": "mcp__mock-chrome__fast_echo", "arguments": { "msg": "direct-2" } }
                ]
            }
        }),
    )
    .await;
    assert_eq!(direct_batch["result"]["isError"], false);
    let db_txt = direct_batch["result"]["content"][0]["text"].as_str().unwrap();
    assert!(db_txt.contains("ok=2, errors=0"));
    assert!(db_txt.contains("echo:direct-1"));
    assert!(db_txt.contains("echo:direct-2"));

    // 5. Crash & automatic one-shot reconnect recovery
    let rec_res = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "ToolSearch",
            "arguments": { "invoke_tool": "mcp__mock-chrome__crash_once", "invoke_args": {} }
        }),
    )
    .await;
    assert_eq!(rec_res["result"]["isError"], false);
    assert!(
        rec_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("recovered-after-crash")
    );

    // 6. Timeout attaches captured stderr ring buffer diagnostics
    let err_res = mcp_call(
        &client,
        &base,
        "",
        "http-client-1",
        "tools/call",
        json!({
            "name": "ToolSearch",
            "arguments": {
                "invoke_tool": "mcp__mock-chrome__stderr_timeout",
                "invoke_args": {},
                "timeout_ms": 1000
            }
        }),
    )
    .await;
    assert_eq!(err_res["result"]["isError"], true);
    let err_txt = err_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        err_txt.contains("CHROME_APPROVAL_NEEDED: click Allow in Chrome"),
        "expected stderr diagnostic in timeout error:\n{err_txt}"
    );

    // 7. Loopback refresh API works on localhost and is blocked over forwarded headers
    let fwd_refresh = client
        .post(format!("{base}/api/local/downstream/refresh"))
        .header("X-Forwarded-For", "203.0.113.5")
        .send()
        .await
        .unwrap();
    assert_eq!(fwd_refresh.status(), reqwest::StatusCode::FORBIDDEN);

    let local_refresh = client
        .post(format!("{base}/api/local/downstream/refresh"))
        .send()
        .await
        .unwrap();
    assert_eq!(local_refresh.status(), reqwest::StatusCode::OK);
    let ref_json = local_refresh.json::<Value>().await.unwrap();
    assert_eq!(ref_json["ok"], true);
    assert_eq!(ref_json["results"][0]["tools"], 5);

    // 8. Post-restart 0ms disk schema cache verification (fresh AppState serves tools without connecting)
    drop(state);
    let (base2, state2) = spawn_test_server(cfg, &data_dir, &work_dir).await;
    let cached_search = mcp_call(
        &client,
        &base2,
        "",
        "http-client-2",
        "tools/call",
        json!({ "name": "ToolSearch", "arguments": { "query": "mock-chrome" } }),
    )
    .await;
    assert_eq!(cached_search["result"]["isError"], false);
    assert!(
        cached_search["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("mcp__mock-chrome__fast_echo")
    );
    let statuses = state2.downstream.server_statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].cached_tools, 5);
    assert!(!statuses[0].connected, "disk cache should serve ToolSearch without spawning server");
}

#[tokio::test]
async fn chatgpt_web_oauth_dcr_rfc9207_iss_and_extra_redirect_allowlist() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&work_dir).unwrap();

    let mut cfg = AppConfig::default();
    cfg.skills.auto_discover_global = false;
    cfg.skills.auto_discover_project = false;
    cfg.downstream_mcp.auto_import_local_configs = false;
    cfg.server.public_base_url = Some("https://demo-node.example.ts.net".into());
    cfg.security.extra_oauth_redirect_prefixes =
        vec!["https://extra-client.example/oauth/callback".into()];

    let (base, state) = spawn_test_server(cfg, &data_dir, &work_dir).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Metadata advertises RFC 9207 issuer support
    let asm: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(asm["issuer"], "https://demo-node.example.ts.net");
    assert_eq!(asm["authorization_response_iss_parameter_supported"], true);

    // 2. DCR accepts ChatGPT stable redirect URI and defaults client_name neutrally
    let stable_redir = "https://chatgpt.com/connector_platform_oauth_redirect";
    let dcr_resp = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "redirect_uris": [stable_redir],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dcr_resp.status(), reqwest::StatusCode::CREATED);
    let dcr: Value = dcr_resp.json().await.unwrap();
    let client_id = dcr["client_id"].as_str().unwrap().to_string();
    assert_eq!(dcr["client_name"], "MCP OAuth Client");

    // 3. DCR accepts ChatGPT per-connector redirect URI and configured extra HTTPS redirect
    let dynamic_dcr = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "ChatGPT",
            "redirect_uris": [
                "https://chatgpt.com/connector/oauth/TestCallback123",
                "https://extra-client.example/oauth/callback"
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dynamic_dcr.status(), reqwest::StatusCode::CREATED);

    // 4. DCR rejects untrusted / traversal redirect URIs
    let bad_dcr = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "redirect_uris": ["https://chatgpt.com/connector/oauth/../../evil"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_dcr.status(), reqwest::StatusCode::BAD_REQUEST);

    // 5. Authorize POST approve appends exact RFC 9207 `iss`
    let verifier = "chatgpt-pkce-verifier-0123456789-abcdefghijklmnopqrstuvwxyz";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let pin = state.oauth.setup_pin();

    let approve_resp = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "approve"),
            ("pin", &pin),
            ("client_id", &client_id),
            ("redirect_uri", stable_redir),
            ("state", "st-approve"),
            ("scope", "mcp"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), reqwest::StatusCode::SEE_OTHER);
    let approve_loc = url::Url::parse(
        approve_resp
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let approve_q: std::collections::HashMap<_, _> =
        approve_loc.query_pairs().into_owned().collect();
    assert_eq!(approve_q.get("state").map(String::as_str), Some("st-approve"));
    assert_eq!(
        approve_q.get("iss").map(String::as_str),
        Some("https://demo-node.example.ts.net")
    );
    let code = approve_q.get("code").unwrap().clone();

    // 6. Authorize POST deny appends exact RFC 9207 `iss` too
    let deny_resp = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "deny"),
            ("client_id", &client_id),
            ("redirect_uri", stable_redir),
            ("state", "st-deny"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(deny_resp.status(), reqwest::StatusCode::SEE_OTHER);
    let deny_loc = url::Url::parse(
        deny_resp
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let deny_q: std::collections::HashMap<_, _> = deny_loc.query_pairs().into_owned().collect();
    assert_eq!(deny_q.get("error").map(String::as_str), Some("access_denied"));
    assert_eq!(deny_q.get("state").map(String::as_str), Some("st-deny"));
    assert_eq!(
        deny_q.get("iss").map(String::as_str),
        Some("https://demo-node.example.ts.net")
    );

    // 7. Authorize POST deny with an unregistered/evil redirect URI must fail with 400 (no open redirect)
    let evil_deny = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "deny"),
            ("client_id", &client_id),
            ("redirect_uri", "https://evil.example/phish"),
            ("state", "x"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(evil_deny.status(), reqwest::StatusCode::BAD_REQUEST);

    // 8. Token exchange for public PKCE client (`token_endpoint_auth_method: "none"`) works and reaches /mcp
    let tok: Value = client
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", stable_redir),
            ("client_id", &client_id),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = tok["access_token"].as_str().unwrap();
    let ping = mcp_call(&client, &base, token, "chatgpt-s1", "ping", json!({})).await;
    assert_eq!(ping["result"], json!({}));

    // 9. DCR + authorize (RFC 9207 iss) + token exchange for Claude Web callbacks
    let claude_redir = "https://claude.ai/api/mcp/auth_callback";
    let claude_dcr = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Claude",
            "redirect_uris": [claude_redir, "https://claude.com/api/mcp/auth_callback"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(claude_dcr.status(), reqwest::StatusCode::CREATED);
    let claude_json: Value = claude_dcr.json().await.unwrap();
    let claude_id = claude_json["client_id"].as_str().unwrap().to_string();

    let claude_auth = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "approve"),
            ("pin", &pin),
            ("client_id", &claude_id),
            ("redirect_uri", claude_redir),
            ("state", "st-claude"),
            ("scope", "mcp"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(claude_auth.status(), reqwest::StatusCode::SEE_OTHER);
    let claude_loc = url::Url::parse(
        claude_auth
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let claude_q: std::collections::HashMap<_, _> =
        claude_loc.query_pairs().into_owned().collect();
    assert_eq!(claude_q.get("state").map(String::as_str), Some("st-claude"));
    assert_eq!(
        claude_q.get("iss").map(String::as_str),
        Some("https://demo-node.example.ts.net")
    );
    let claude_code = claude_q.get("code").unwrap().clone();

    let claude_tok: Value = client
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &claude_code),
            ("redirect_uri", claude_redir),
            ("client_id", &claude_id),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_token = claude_tok["access_token"].as_str().unwrap();
    let claude_ping = mcp_call(&client, &base, claude_token, "claude-s1", "ping", json!({})).await;
    assert_eq!(claude_ping["result"], json!({}));

    // 10. DCR + authorize (RFC 9207 iss) + token exchange for Grok Web callback (trailing slash exact match)
    let grok_redir = "https://grok.com/connectors-oauth-exchange-code/";
    let grok_dcr = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Grok",
            "redirect_uris": [grok_redir, "https://grok.com/connectors-oauth-exchange-code"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(grok_dcr.status(), reqwest::StatusCode::CREATED);
    let grok_json: Value = grok_dcr.json().await.unwrap();
    let grok_id = grok_json["client_id"].as_str().unwrap().to_string();

    let bad_grok_dcr = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Grok Evil",
            "redirect_uris": ["https://grok.com/connectors-oauth-exchange-code/extra"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_grok_dcr.status(), reqwest::StatusCode::BAD_REQUEST);

    let grok_auth = client
        .post(format!("{base}/oauth/authorize"))
        .form(&[
            ("action", "approve"),
            ("pin", &pin),
            ("client_id", &grok_id),
            ("redirect_uri", grok_redir),
            ("state", "st-grok"),
            ("scope", "mcp"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(grok_auth.status(), reqwest::StatusCode::SEE_OTHER);
    let grok_loc = url::Url::parse(
        grok_auth
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let grok_q: std::collections::HashMap<_, _> = grok_loc.query_pairs().into_owned().collect();
    assert_eq!(grok_q.get("state").map(String::as_str), Some("st-grok"));
    assert_eq!(
        grok_q.get("iss").map(String::as_str),
        Some("https://demo-node.example.ts.net")
    );
    let grok_code = grok_q.get("code").unwrap().clone();

    let grok_tok: Value = client
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &grok_code),
            ("redirect_uri", grok_redir),
            ("client_id", &grok_id),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let grok_token = grok_tok["access_token"].as_str().unwrap();
    let grok_ping = mcp_call(&client, &base, grok_token, "grok-s1", "ping", json!({})).await;
    assert_eq!(grok_ping["result"], json!({}));
}

#[tokio::test]
async fn access_scopes_loopback_api_and_live_enforcement() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let allowed_dir = tmp.path().join("allowed_repo");
    let outside_dir = tmp.path().join("outside_repo");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(allowed_dir.join("ok.txt"), "inside-ok").unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "outside-secret").unwrap();

    let mut cfg = AppConfig::default();
    cfg.skills.auto_discover_global = false;
    cfg.skills.auto_discover_project = false;
    cfg.downstream_mcp.auto_import_local_configs = false;

    let (base, state) = spawn_test_server(cfg, &data_dir, &outside_dir).await;
    let client = reqwest::Client::new();
    let token = state.oauth.mint_local_token("scopes-test").unwrap();

    // 1. Tunnel forwarding headers must get 403 on all new loopback scope/fs endpoints
    for (method, path) in [
        ("POST", "/api/local/scopes"),
        ("GET", "/api/local/fs/roots"),
        ("POST", "/api/local/fs/pick"),
    ] {
        let req = if method == "POST" {
            client
                .post(format!("{base}{path}"))
                .header("x-forwarded-for", "8.8.8.8")
                .json(&json!({ "action": "clear" }))
        } else {
            client
                .get(format!("{base}{path}"))
                .header("x-forwarded-for", "8.8.8.8")
        };
        assert_eq!(req.send().await.unwrap().status(), reqwest::StatusCode::FORBIDDEN);
    }

    // 2. Empty allowed_paths => full access (outside_dir readable)
    let read_before = mcp_call(
        &client,
        &base,
        &token,
        "scope-s1",
        "tools/call",
        json!({
            "name": "Read",
            "arguments": { "file_path": outside_dir.join("secret.txt").display().to_string() }
        }),
    )
    .await;
    assert_eq!(read_before["result"]["isError"], json!(false));

    // 3. Grant allowed_dir via loopback API
    let add_resp = client
        .post(format!("{base}/api/local/scopes"))
        .json(&json!({
            "action": "add",
            "path": allowed_dir.display().to_string()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_resp.status(), reqwest::StatusCode::OK);
    let add_json: Value = add_resp.json().await.unwrap();
    assert_eq!(add_json["filesystem_access"], "restricted");

    // 4. Read inside allowed_dir succeeds; Read outside fails immediately
    let read_inside = mcp_call(
        &client,
        &base,
        &token,
        "scope-s1",
        "tools/call",
        json!({
            "name": "Read",
            "arguments": { "file_path": allowed_dir.join("ok.txt").display().to_string() }
        }),
    )
    .await;
    assert_eq!(read_inside["result"]["isError"], json!(false));

    let read_outside = mcp_call(
        &client,
        &base,
        &token,
        "scope-s1",
        "tools/call",
        json!({
            "name": "Read",
            "arguments": { "file_path": outside_dir.join("secret.txt").display().to_string() }
        }),
    )
    .await;
    assert_eq!(read_outside["result"]["isError"], json!(true));

    // 5. Loopback FS roots endpoint works locally
    let roots_resp = client.get(format!("{base}/api/local/fs/roots")).send().await.unwrap();
    assert_eq!(roots_resp.status(), reqwest::StatusCode::OK);

    // 6. Clear scopes restores full access
    let clear_resp = client
        .post(format!("{base}/api/local/scopes"))
        .json(&json!({ "action": "clear" }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), reqwest::StatusCode::OK);
    let read_after = mcp_call(
        &client,
        &base,
        &token,
        "scope-s1",
        "tools/call",
        json!({
            "name": "Read",
            "arguments": { "file_path": outside_dir.join("secret.txt").display().to_string() }
        }),
    )
    .await;
    assert_eq!(read_after["result"]["isError"], json!(false));
}

#[tokio::test]
async fn mcp_script_code_mode_and_mcp_batch_declarative_loops_e2e() {
    use laca::config::DownstreamServerSpec;
    use laca::recommendations::deps::{find_node_runtime, find_python_runtime};

    // Requires Node >= 20 to run both the mock downstream MCP server and JS McpScript tests.
    if find_node_runtime(20).is_none() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&work_dir).unwrap();

    let mock_script = tmp.path().join("mock_loop_mcp.mjs");
    std::fs::write(
        &mock_script,
        r#"import readline from 'node:readline';

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let callCounter = 0;
let pollCounter = 0;
function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\n');
}

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try { req = JSON.parse(trimmed); } catch { return; }
  const { id, method, params } = req;
  if (method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: {} },
        serverInfo: { name: 'mock-loop', version: '1.0.0' },
        instructions: 'Use add_point or screenshot for loop automation.'
      }
    });
  } else if (method === 'tools/list') {
    send({
      jsonrpc: '2.0',
      id,
      result: {
        tools: [
          { name: 'add_point', description: 'Add x+y and return JSON', inputSchema: { type: 'object', properties: { x: { type: 'integer' }, y: { type: 'integer' } } } },
          { name: 'screenshot', description: 'Return text + PNG image block', inputSchema: { type: 'object', properties: {} } },
          { name: 'counter_poll', description: 'Returns READY_DONE on 3rd call', inputSchema: { type: 'object', properties: {} } }
        ]
      }
    });
  } else if (method === 'tools/call') {
    const name = params?.name;
    const args = params?.arguments || {};
    if (name === 'add_point') {
      callCounter += 1;
      const sum = Number(args.x || 0) + Number(args.y || 0);
      send({
        jsonrpc: '2.0',
        id,
        result: {
          content: [{ type: 'text', text: JSON.stringify({ sum, count: callCounter }) }],
          isError: false
        }
      });
    } else if (name === 'screenshot') {
      // Tiny valid 1x1 PNG base64
      const tinyPng = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=';
      send({
        jsonrpc: '2.0',
        id,
        result: {
          content: [
            { type: 'text', text: 'captured 1x1 png' },
            { type: 'image', mimeType: 'image/png', data: tinyPng }
          ],
          isError: false
        }
      });
    } else if (name === 'counter_poll') {
      pollCounter += 1;
      const msg = pollCounter >= 3 ? `READY_DONE_AT_${pollCounter}` : `pending_${pollCounter}`;
      send({
        jsonrpc: '2.0',
        id,
        result: { content: [{ type: 'text', text: msg }], isError: false }
      });
    }
  }
});
"#,
    )
    .unwrap();

    let mut cfg = AppConfig::default();
    cfg.server.require_oauth = false;
    cfg.skills.auto_discover_global = false;
    cfg.skills.auto_discover_project = false;
    cfg.downstream_mcp.auto_import_local_configs = false;
    cfg.downstream_mcp.prewarm_on_startup = false;
    cfg.agent.notify_on_complete = false;
    cfg.script.max_nesting_depth = 2;
    cfg.downstream_mcp.servers.insert(
        "mock-loop".to_string(),
        DownstreamServerSpec {
            command: Some("node".to_string()),
            args: vec![mock_script.to_string_lossy().into_owned()],
            ..Default::default()
        },
    );

    let (base, _state) = spawn_test_server(cfg, &data_dir, &work_dir).await;
    let client = reqwest::Client::new();

    // 1. Declarative `McpBatch` loops, vars, save_as, when_contains, and until_contains polling
    let mb_loop = mcp_call(
        &client,
        &base,
        "",
        "script-e2e-1",
        "tools/call",
        json!({
            "name": "McpBatch",
            "arguments": {
                "server": "mock-loop",
                "mode": "sequential",
                "vars": { "base_y": 10 },
                "calls": [
                    {
                        "id": "sum-each",
                        "tool": "add_point",
                        "for_each": [1, 2, 3],
                        "arguments": { "x": "{{item}}", "y": "{{base_y}}" },
                        "save_as": "last_pt"
                    },
                    {
                        "id": "skip-me",
                        "tool": "add_point",
                        "when_var": "last_pt.sum",
                        "when_contains": "999",
                        "arguments": { "x": 1, "y": 1 }
                    },
                    {
                        "id": "use-saved",
                        "tool": "add_point",
                        "when_var": "last_pt.sum",
                        "when_contains": "13",
                        "arguments": { "x": "{{last_pt.sum}}", "y": 7 },
                        "save_as": "final_pt"
                    },
                    {
                        "id": "poll-ready",
                        "tool": "counter_poll",
                        "arguments": {},
                        "until_contains": "READY_DONE",
                        "max_attempts": 5,
                        "delay_ms": 15
                    }
                ]
            }
        }),
    )
    .await;
    assert_eq!(mb_loop["result"]["isError"], false);
    let mb_loop_txt = mb_loop["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        mb_loop_txt.contains("ok=5, errors=0, skipped=1"),
        "unexpected McpBatch declarative loop output:\n{mb_loop_txt}"
    );
    assert!(mb_loop_txt.contains("\"sum\":20"));
    assert!(mb_loop_txt.contains("READY_DONE_AT_3"));

    // 2. JavaScript `McpScript` executing 12 looped downstream calls + image extraction + core Write/Read + checkpoint
    let js_res = mcp_call(
        &client,
        &base,
        "",
        "script-e2e-1",
        "tools/call",
        json!({
            "name": "McpScript",
            "arguments": {
                "language": "javascript",
                "args": { "frames": 12 },
                "code": r#"
let total = 0;
for (let i = 1; i <= ARGS.frames; i++) {
  const r = await mcp.call('mock-loop', 'add_point', { x: i, y: 100 });
  if (!r.ok) throw new Error(r.error);
  total += r.json.sum;
}
const shot = await mcp.call('mock-loop', 'screenshot', {});
const imgBytes = shot.images[0].bytes().length;
const batchRes = await mcp.batch([
  ['mock-loop', 'add_point', { x: 2, y: 3 }],
  ['mock-loop', 'add_point', { x: 4, y: 5 }]
], { mode: 'parallel' });
await mcp.call('Write', { file_path: 'js_out.txt', content: `total=${total},img=${imgBytes}` });
const readBack = await mcp.call('Read', { file_path: 'js_out.txt', force: true });
await mcp.checkpoint('js_progress', { frames: ARGS.frames, total });
const cp = await mcp.getCheckpoint('js_progress');
return { total, imgBytes, batchSums: batchRes.map((b) => b.json.sum), readOk: readBack.text.includes(`total=${total}`), cp };
"#
            }
        }),
    )
    .await;
    assert_eq!(
        js_res["result"]["isError"],
        false,
        "JS McpScript failed: {js_res}"
    );
    let js_txt = js_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(js_txt.contains("calls=17"), "expected 17 bridged calls:\n{js_txt}");
    assert!(js_txt.contains("\"total\": 1278"), "expected sum 1278:\n{js_txt}");
    assert!(js_txt.contains("\"readOk\": true"), "expected readOk:\n{js_txt}");
    assert!(js_txt.contains("\"imgBytes\": 68"), "expected 68-byte PNG:\n{js_txt}");

    // 3. Verify every individual bridged call was logged to loopback dashboard Events with lazy JSON details
    let status_json: Value = client
        .get(format!("{base}/api/local/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = status_json["events"].as_array().unwrap();
    let script_calls: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "script.call")
        .collect();
    assert!(
        script_calls.len() >= 17,
        "expected >= 17 individual script.call dashboard events, got {}",
        script_calls.len()
    );
    let sample_id = script_calls[0]["id"].as_u64().unwrap();
    let detail_resp: Value = client
        .get(format!("{base}/api/local/events/{sample_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail_resp["ok"], true);
    assert_eq!(detail_resp["event"]["id"], sample_id);
    assert!(detail_resp["detail"]["request"].is_object());
    assert!(detail_resp["detail"]["response"].is_object());

    // 4. `McpScript` auto-promotion to `Monitor` (`script-<id>`) when exceeding `sync_wait_ms`
    let slow_js = mcp_call(
        &client,
        &base,
        "",
        "script-e2e-1",
        "tools/call",
        json!({
            "name": "McpScript",
            "arguments": {
                "language": "javascript",
                "sync_wait_ms": 1000,
                "code": "await mcp.log('halfway'); await mcp.sleep(1500); return { promoted: true };"
            }
        }),
    )
    .await;
    assert_eq!(slow_js["result"]["isError"], false);
    let slow_txt = slow_js["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        slow_txt.contains("auto-promoted to background"),
        "expected McpScript auto-promotion:\n{slow_txt}"
    );
    let script_tid = slow_txt
        .lines()
        .find_map(|l| l.strip_prefix("- task_id: "))
        .expect("missing script task_id")
        .trim()
        .to_string();
    assert!(script_tid.starts_with("script-"));

    let mon_script = mcp_call(
        &client,
        &base,
        "",
        "script-e2e-1",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": { "action": "poll", "task_id": script_tid, "wait_ms": 10000 }
        }),
    )
    .await;
    assert_eq!(mon_script["result"]["isError"], false);
    let mon_script_txt = mon_script["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mon_script_txt.contains("status=Completed"));
    assert!(mon_script_txt.contains("\"promoted\": true"));

    // 5. Python `McpScript` + bounded nesting depth check (depth 0 -> depth 1 OK -> depth 2 rejected)
    if find_python_runtime(3, 10).is_some() {
        let py_res = mcp_call(
            &client,
            &base,
            "",
            "script-e2e-1",
            "tools/call",
            json!({
                "name": "McpScript",
                "arguments": {
                    "language": "python",
                    "args": { "n": 5 },
                    "code": r#"
vals = []
for i in range(1, ARGS["n"] + 1):
    r = mcp.call("mock-loop", "add_point", {"x": i, "y": 50})
    assert r.ok
    vals.append(r.json["sum"])
shot = mcp.call("mock-loop", "screenshot", {})
assert len(shot.images) == 1 and len(shot.images[0].bytes()) == 68
# Nested depth-1 McpScript succeeds, while depth-2 inside it must fail cleanly:
inner = mcp.call("McpScript", {
    "language": "python",
    "code": "deep = mcp.call('McpScript', {'language': 'python', 'code': 'print(1)'}); mcp.result({'deep_ok': deep.ok, 'deep_err': deep.error})"
})
assert inner.ok, inner.error
mcp.result({"vals": vals, "inner_has_limit_err": "nesting depth limit reached" in inner.text})
"#
                }
            }),
        )
        .await;
        assert_eq!(
            py_res["result"]["isError"],
            false,
            "Python McpScript failed: {py_res}"
        );
        let py_txt = py_res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(py_txt.contains("\"inner_has_limit_err\": true"), "unexpected Python output:\n{py_txt}");
        assert!(py_txt.contains("55"), "unexpected Python vals:\n{py_txt}");
    }
}

#[tokio::test]
async fn anti_call_limit_compact_discovery_tools_array_vision_and_budget_handoff_e2e() {
    use laca::config::DownstreamServerSpec;
    use laca::recommendations::deps::{find_node_runtime, find_python_runtime};

    if find_node_runtime(20).is_none() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&work_dir).unwrap();

    let mock_script = tmp.path().join("mock_vis_mcp.mjs");
    std::fs::write(
        &mock_script,
        r#"import readline from 'node:readline';

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\n');
}

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try { req = JSON.parse(trimmed); } catch { return; }
  const { id, method, params } = req;
  if (method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: {} },
        serverInfo: { name: 'mock-vis', version: '1.0.0' },
        instructions: 'Visual mock server for testing.'
      }
    });
  } else if (method === 'tools/list') {
    send({
      jsonrpc: '2.0',
      id,
      result: {
        tools: [
          {
            name: 'take_shot',
            description: 'Capture screenshot image',
            inputSchema: {
              type: 'object',
              properties: { label: { type: 'string' }, scale: { type: 'number' } },
              required: ['label']
            }
          },
          {
            name: 'click_btn',
            description: 'Click UI button',
            inputSchema: {
              type: 'object',
              properties: { x: { type: 'integer' }, y: { type: 'integer' } },
              required: ['x', 'y']
            }
          },
          {
            name: 'open_app',
            description: 'Open desktop app',
            inputSchema: {
              type: 'object',
              properties: { name: { type: 'string' } },
              required: ['name']
            }
          }
        ]
      }
    });
  } else if (method === 'tools/call') {
    const name = params?.name;
    if (name === 'take_shot') {
      const tinyPng = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=';
      send({
        jsonrpc: '2.0',
        id,
        result: {
          content: [
            { type: 'text', text: 'screenshot captured ok' },
            { type: 'image', mimeType: 'image/png', data: tinyPng }
          ],
          isError: false
        }
      });
    } else {
      send({
        jsonrpc: '2.0',
        id,
        result: { content: [{ type: 'text', text: `ok:${name}` }], isError: false }
      });
    }
  }
});
"#,
    )
    .unwrap();

    // Mock OpenAI HTTP LLM server that verifies multimodal image_url arrival, returns 400 once
    // to exercise automatic text fallback, then finishes cleanly.
    let saw_image = Arc::new(AtomicUsize::new(0));
    let saw_image_c = saw_image.clone();
    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_c = llm_calls.clone();
    let mock_llm = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let step = llm_calls_c.fetch_add(1, Ordering::SeqCst);
            let saw_img = saw_image_c.clone();
            async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let has_img = msgs.iter().any(|m| {
                    m["content"]
                        .as_array()
                        .is_some_and(|arr| arr.iter().any(|p| p["type"] == "image_url"))
                });
                if has_img {
                    saw_img.fetch_add(1, Ordering::SeqCst);
                    return (
                        axum::http::StatusCode::BAD_REQUEST,
                        axum::Json(json!({ "error": { "message": "image_url not supported by this model" } })),
                    );
                }
                if step == 0 {
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": null,
                                    "tool_calls": [{
                                        "id": "call_shot_1",
                                        "type": "function",
                                        "function": {
                                            "name": "ToolSearch",
                                            "arguments": "{\"invoke_tool\":\"mcp__mock-vis__take_shot\",\"invoke_args\":{\"label\":\"home\"}}"
                                        }
                                    }]
                                }
                            }]
                        })),
                    )
                } else {
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "vision fallback succeeded after screenshot"
                                }
                            }]
                        })),
                    )
                }
            }
        }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(llm_listener, mock_llm).await.unwrap();
    });

    let mut cfg = AppConfig::default();
    cfg.server.require_oauth = false;
    cfg.server.estimated_web_call_limit = 5;
    cfg.server.budget_warn_at = 4;
    cfg.server.budget_handoff_at = 5;
    cfg.skills.auto_discover_global = false;
    cfg.skills.auto_discover_project = false;
    cfg.downstream_mcp.auto_import_local_configs = false;
    cfg.downstream_mcp.prewarm_on_startup = false;
    cfg.agent.default_backend = "http".into();
    cfg.agent.api_base_url = Some(format!("http://{llm_addr}/v1"));
    cfg.agent.default_model = "mock-vision-fallback".into();
    cfg.agent.vision_enabled = true;
    cfg.agent.notify_on_complete = false;
    cfg.downstream_mcp.servers.insert(
        "mock-vis".to_string(),
        DownstreamServerSpec {
            command: Some("node".to_string()),
            args: vec![mock_script.to_string_lossy().into_owned()],
            ..Default::default()
        },
    );

    let (base, _state) = spawn_test_server(cfg, &data_dir, &work_dir).await;
    let client = reqwest::Client::new();

    // 1. Compact ToolSearch signatures by default (no raw `inputSchema:`), full when requested
    let ts_compact = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-1",
        "tools/call",
        json!({ "name": "ToolSearch", "arguments": { "query": "mock-vis" } }),
    )
    .await;
    assert_eq!(ts_compact["result"]["isError"], false);
    let tsc_txt = ts_compact["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        tsc_txt.contains("`mcp__mock-vis__take_shot(label: string, scale?: num)`"),
        "expected compact typed signature:\n{tsc_txt}"
    );
    assert!(
        !tsc_txt.contains("inputSchema:"),
        "compact mode must omit raw JSON inputSchema:\n{tsc_txt}"
    );

    let ts_full = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-1",
        "tools/call",
        json!({ "name": "ToolSearch", "arguments": { "query": "mock-vis", "schema_mode": "full" } }),
    )
    .await;
    assert!(
        ts_full["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("inputSchema:")
    );

    // 2. McpScript `mcp.tools()` returns iterable Array/list with `.tools` and `.instructions` (fixes script-b88dadde crash)
    let js_tools = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-1",
        "tools/call",
        json!({
            "name": "McpScript",
            "arguments": {
                "language": "javascript",
                "code": r#"
const tools = await mcp.tools('mock-vis');
const filtered = tools.filter((t) => t.name === 'take_shot');
return { arrLen: tools.length, propLen: tools.tools.length, filteredLen: filtered.length, instr: tools.instructions };
"#
            }
        }),
    )
    .await;
    assert_eq!(js_tools["result"]["isError"], false, "JS mcp.tools failed: {js_tools}");
    let js_tools_txt = js_tools["result"]["content"][0]["text"].as_str().unwrap();
    assert!(js_tools_txt.contains("\"arrLen\": 3"));
    assert!(js_tools_txt.contains("\"propLen\": 3"));
    assert!(js_tools_txt.contains("\"filteredLen\": 1"));
    assert!(js_tools_txt.contains("Visual mock server"));

    if find_python_runtime(3, 10).is_some() {
        let py_tools = mcp_call(
            &client,
            &base,
            "",
            "anti-lim-py",
            "tools/call",
            json!({
                "name": "McpScript",
                "arguments": {
                    "language": "python",
                    "code": r#"
tools = mcp.tools("mock-vis")
names = [t["name"] for t in tools]
assert len(tools) == 3 and len(tools.tools) == 3 and len(tools["tools"]) == 3
mcp.result({"names": names, "instr": tools.instructions})
"#
                }
            }),
        )
        .await;
        assert_eq!(py_tools["result"]["isError"], false, "Python mcp.tools failed: {py_tools}");
    }

    // 3. Agent HTTP loop forwards screenshot image_url AND falls back to text cleanly on HTTP 400
    // (This is call #4 on `anti-lim-1`, which also triggers the soft budget nudge at warn_at=4!)
    let ag_vis = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-1",
        "tools/call",
        json!({
            "name": "Agent",
            "arguments": {
                "description": "Take screenshot and verify",
                "prompt": "Capture a screenshot with mock-vis and report back.",
                "max_turns": 0
            }
        }),
    )
    .await;
    assert_eq!(ag_vis["result"]["isError"], false, "Agent vision test failed: {ag_vis}");
    let ag_txt = ag_vis["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ag_txt.contains("vision fallback succeeded"), "unexpected Agent output:\n{ag_txt}");
    assert_eq!(saw_image.load(Ordering::SeqCst), 1, "expected 1 multimodal image_url request before fallback");
    assert!(
        ag_txt.contains("[laca budget: 4/~5 web tool calls used"),
        "expected call-budget telemetry nudge at call 4:\n{ag_txt}"
    );

    // 4. Budget-aware Monitor handoff (call #5 on `anti-lim-1` hits handoff_at=5 while task is still running)
    let bg_script = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-handoff",
        "tools/call",
        json!({
            "name": "McpScript",
            "arguments": {
                "language": "javascript",
                "run_in_background": true,
                "code": "await mcp.sleep(4000); return { done: true };"
            }
        }),
    )
    .await;
    let bg_txt = bg_script["result"]["content"][0]["text"].as_str().unwrap();
    let tid = bg_txt
        .lines()
        .find_map(|l| l.strip_prefix("- task_id: "))
        .expect("missing task_id")
        .trim()
        .to_string();

    // Poll from `anti-lim-1` (call #5 >= budget_handoff_at=5) while task is still running -> triggers STOP POLLING handoff!
    let mon_handoff = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-1",
        "tools/call",
        json!({
            "name": "Monitor",
            "arguments": { "action": "poll", "task_id": tid, "wait_ms": 500 }
        }),
    )
    .await;
    assert_eq!(mon_handoff["result"]["isError"], false);
    let mh_txt = mon_handoff["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        mh_txt.contains("[laca budget handoff: 5/~5 web calls used"),
        "expected graceful Monitor STOP POLLING handoff:\n{mh_txt}"
    );
    assert!(mh_txt.contains("STOP polling now"));

    // Stop background task cleanly
    let _ = mcp_call(
        &client,
        &base,
        "",
        "anti-lim-handoff",
        "tools/call",
        json!({ "name": "Monitor", "arguments": { "action": "stop", "task_id": tid } }),
    )
    .await;
}

#[tokio::test]
async fn tools_explorer_and_update_reminder_loopback_apis() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AppConfig::default();
    let (base, state) = spawn_test_server(cfg, dir.path(), dir.path()).await;
    let client = reqwest::Client::new();

    // 1. Strict loopback isolation: reject proxied requests with 403 Forbidden
    for (method, path) in [
        ("GET", "/api/local/tools"),
        ("GET", "/api/local/update/status"),
        ("POST", "/api/local/update/check"),
        ("POST", "/api/local/update/dismiss"),
        ("POST", "/api/local/update/apply"),
    ] {
        let req = if method == "GET" {
            client.get(format!("{base}{path}"))
        } else {
            client.post(format!("{base}{path}"))
        };
        let resp = req
            .header("x-forwarded-for", "203.0.113.10")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "{method} {path} must reject proxied requests"
        );
    }

    // 1b. Dashboard HTML wires `panel-tools` into `setTab(...)` so opening Tools unhides the panel
    let dash_html = client
        .get(format!("{base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dash_html.contains("id=\"panel-tools\""));
    assert!(
        dash_html.contains("['events', 'skills', 'tasks', 'tools', 'clients', 'scopes']"),
        "setTab must include 'tools' in the panel toggle list"
    );

    // 2. /api/local/status stays lightweight (counts & interval, no full tool schemas)
    let st: Value = client
        .get(format!("{base}/api/local/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["laca_tools_count"], 16);
    assert_eq!(st["builtin_tools_count"], 5);
    assert_eq!(st["update_check_interval_minutes"], 10);
    assert!(st.get("laca_tools").is_none());

    // 3. GET /api/local/tools returns LACA server info, 16 top-level tools, and 5 built-ins
    let cat: Value = client
        .get(format!("{base}/api/local/tools"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cat["laca_server"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(cat["laca_server"]["laca_tools_count"], 16);
    assert_eq!(cat["laca_server"]["builtin_tools_count"], 5);
    assert!(
        !cat["laca_server"]["instructions"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    );
    assert_eq!(cat["laca_tools"].as_array().unwrap().len(), 16);
    assert_eq!(cat["builtin_tools"].as_array().unwrap().len(), 5);
    let batch_tool = cat["laca_tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Batch")
        .unwrap();
    assert_eq!(batch_tool["input_schema"]["type"], "object");
    assert!(batch_tool["annotations"]["readOnlyHint"].is_boolean());

    // Filtering by ?server=laca and ?server=builtin
    let cat_laca: Value = client
        .get(format!("{base}/api/local/tools?server=laca"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cat_laca["laca_tools"].as_array().unwrap().len(), 16);
    assert_eq!(cat_laca["builtin_tools"].as_array().unwrap().len(), 0);
    assert_eq!(cat_laca["downstream_servers"].as_array().unwrap().len(), 0);

    let cat_builtin: Value = client
        .get(format!("{base}/api/local/tools?server=builtin"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cat_builtin["laca_tools"].as_array().unwrap().len(), 0);
    assert_eq!(cat_builtin["builtin_tools"].as_array().unwrap().len(), 5);

    // 4. Seed update_check.json and verify /api/local/update/status & dismiss/restore toggle
    let cache = json!({
        "last_checked_at": chrono::Utc::now().to_rfc3339(),
        "latest_version": "99.1.0",
        "release_url": "https://example.invalid/releases/tag/v99.1.0",
        "release_notes": "- New tools explorer\n- Periodic update checks"
    });
    std::fs::write(
        dir.path().join("update_check.json"),
        serde_json::to_string_pretty(&cache).unwrap(),
    )
    .unwrap();

    let upd_st: Value = client
        .get(format!("{base}/api/local/update/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_st["update"]["update_available"], true);
    assert_eq!(upd_st["update"]["is_dismissed"], false);
    assert_eq!(upd_st["update"]["latest_version"], "99.1.0");

    let dismissed: Value = client
        .post(format!("{base}/api/local/update/dismiss"))
        .json(&json!({ "version": "99.1.0", "clear": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dismissed["update"]["is_dismissed"], true);

    let restored: Value = client
        .post(format!("{base}/api/local/update/dismiss"))
        .json(&json!({ "clear": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["update"]["is_dismissed"], false);

    // 5. Concurrent self-update guard returns 409 Conflict when a job is already active
    {
        let mut slot = state.update_job.write();
        *slot = Some(laca::update::UpdateJobStatus::new(
            laca::update::InstallChannel::Standalone,
            "standalone",
            false,
            Some("99.1.0".into()),
        ));
    }
    let conflict = client
        .post(format!("{base}/api/local/update/apply"))
        .json(&json!({ "auto_restart": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), reqwest::StatusCode::CONFLICT);
    let body: Value = conflict.json().await.unwrap();
    assert_eq!(body["ok"], false);
}

#[tokio::test]
async fn e2e_lsp_tool_all_10_operations_batch_and_edit_sync() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();

    // Minimal compliant JSON-RPC 2.0 Content-Length mock LSP server in Node.js
    let mock_lsp_js = workspace.join("mock_lsp.cjs");
    std::fs::write(
        &mock_lsp_js,
        r##"
const fs = require('fs');
const logPath = process.env.MOCK_LSP_LOG;
let buf = Buffer.alloc(0);

function send(msg) {
  const body = Buffer.from(JSON.stringify(msg), 'utf8');
  const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, 'utf8');
  process.stdout.write(Buffer.concat([header, body]));
}

function logEvent(ev) {
  if (logPath) fs.appendFileSync(logPath, JSON.stringify(ev) + '\n');
}

process.stdin.on('data', (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  while (true) {
    const idx = buf.indexOf('\r\n\r\n');
    if (idx === -1) break;
    const hdr = buf.slice(0, idx).toString('utf8');
    const m = /content-length:\s*(\d+)/i.exec(hdr);
    if (!m) { buf = buf.slice(idx + 4); continue; }
    const len = parseInt(m[1], 10);
    if (buf.length < idx + 4 + len) break;
    const body = buf.slice(idx + 4, idx + 4 + len).toString('utf8');
    buf = buf.slice(idx + 4 + len);
    const msg = JSON.parse(body);
    handle(msg);
  }
});

let lastUri = '';
function handle(msg) {
  logEvent({ method: msg.method, id: msg.id });
  if (msg.method === 'initialize') {
    send({ jsonrpc: '2.0', id: msg.id, result: { capabilities: { textDocumentSync: 1, hoverProvider: true, definitionProvider: true, referencesProvider: true, documentSymbolProvider: true, workspaceSymbolProvider: true, implementationProvider: true, callHierarchyProvider: true } } });
  } else if (msg.method === 'textDocument/didOpen') {
    lastUri = msg.params.textDocument.uri;
    send({
      jsonrpc: '2.0',
      method: 'textDocument/publishDiagnostics',
      params: {
        uri: lastUri,
        diagnostics: [
          { severity: 2, range: { start: { line: 1, character: 0 }, end: { line: 1, character: 5 } }, source: 'mock-lsp', code: 'W01', message: 'mock warning' },
          { severity: 1, range: { start: { line: 0, character: 4 }, end: { line: 0, character: 10 } }, source: 'mock-lsp', code: 'E01', message: 'mock error' }
        ]
      }
    });
  } else if (msg.method === 'textDocument/definition') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ uri: msg.params.textDocument.uri, range: { start: { line: 0, character: 3 }, end: { line: 0, character: 9 } } }] });
  } else if (msg.method === 'textDocument/implementation') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ targetUri: msg.params.textDocument.uri, targetSelectionRange: { start: { line: 2, character: 0 }, end: { line: 2, character: 8 } }, targetRange: { start: { line: 2, character: 0 }, end: { line: 2, character: 8 } } }] });
  } else if (msg.method === 'textDocument/references') {
    send({ jsonrpc: '2.0', id: msg.id, result: [
      { uri: msg.params.textDocument.uri, range: { start: { line: 0, character: 3 }, end: { line: 0, character: 9 } } },
      { uri: msg.params.textDocument.uri, range: { start: { line: 4, character: 2 }, end: { line: 4, character: 8 } } }
    ] });
  } else if (msg.method === 'textDocument/hover') {
    send({ jsonrpc: '2.0', id: msg.id, result: { contents: { kind: 'markdown', value: '```mock\nfn greet(name: str) -> str\n```' }, range: { start: { line: 0, character: 3 }, end: { line: 0, character: 8 } } } });
  } else if (msg.method === 'textDocument/documentSymbol') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ name: 'greet', kind: 12, detail: 'fn(str) -> str', range: { start: { line: 0, character: 0 }, end: { line: 3, character: 1 } }, selectionRange: { start: { line: 0, character: 3 }, end: { line: 0, character: 8 } }, children: [{ name: 'inner', kind: 13, range: { start: { line: 1, character: 2 }, end: { line: 1, character: 7 } }, selectionRange: { start: { line: 1, character: 2 }, end: { line: 1, character: 7 } } }] }] });
  } else if (msg.method === 'workspace/symbol') {
    const q = (msg.params && msg.params.query) || '';
    send({ jsonrpc: '2.0', id: msg.id, result: [{ name: q ? `matched_${q}` : 'greet', kind: 12, containerName: 'sample', location: { uri: lastUri, range: { start: { line: 0, character: 3 }, end: { line: 0, character: 8 } } } }] });
  } else if (msg.method === 'textDocument/prepareCallHierarchy') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ name: 'greet', kind: 12, uri: msg.params.textDocument.uri, range: { start: { line: 0, character: 0 }, end: { line: 3, character: 1 } }, selectionRange: { start: { line: 0, character: 3 }, end: { line: 0, character: 8 } } }] });
  } else if (msg.method === 'callHierarchy/incomingCalls') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ from: { name: 'main', kind: 12, uri: lastUri, range: { start: { line: 4, character: 0 }, end: { line: 6, character: 1 } }, selectionRange: { start: { line: 4, character: 3 }, end: { line: 4, character: 7 } } }, fromRanges: [{ start: { line: 5, character: 2 }, end: { line: 5, character: 7 } }] }] });
  } else if (msg.method === 'callHierarchy/outgoingCalls') {
    send({ jsonrpc: '2.0', id: msg.id, result: [{ to: { name: 'helper', kind: 12, uri: lastUri, range: { start: { line: 8, character: 0 }, end: { line: 9, character: 1 } }, selectionRange: { start: { line: 8, character: 3 }, end: { line: 8, character: 9 } } }, fromRanges: [{ start: { line: 1, character: 2 }, end: { line: 1, character: 8 } }] }] });
  } else if (msg.method === 'shutdown') {
    send({ jsonrpc: '2.0', id: msg.id, result: null });
  } else if (msg.method === 'exit') {
    process.exit(0);
  }
}
"##,
    )
    .unwrap();

    let lsp_log = workspace.join("lsp_events.jsonl");
    let sample_file = workspace.join("demo.mocklang");
    std::fs::write(&sample_file, "fn greet() {\n  helper();\n}\n\nfn main() {\n  greet();\n}\n").unwrap();

    // Configure via Claude-Code-compatible project `.lsp.json`!
    std::fs::write(
        workspace.join(".lsp.json"),
        serde_json::to_string_pretty(&json!({
            "mock-lsp": {
                "command": "node",
                "args": [mock_lsp_js.to_string_lossy()],
                "extensionToLanguage": { ".mocklang": "mocklang" },
                "env": { "MOCK_LSP_LOG": lsp_log.to_string_lossy() }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = AppConfig::default();
    let state = AppState::build_with_cwd(dir.path().to_path_buf(), cfg, workspace.clone()).unwrap();
    let sid = "stdio-lsp-test";

    // Test all 10 operations (including batched calls[] and workspaceSymbol with query)
    let def_out = laca::tools::call_tool(
        state.clone(),
        sid,
        "LSP",
        json!({ "operation": "goToDefinition", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 }),
    )
    .await
    .unwrap();
    assert!(def_out.contains("Defined in demo.mocklang:1:4"), "got: {def_out}");

    let batch_out = laca::tools::call_tool(
        state.clone(),
        sid,
        "LSP",
        json!({
            "calls": [
                { "operation": "findReferences", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "hover", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "documentSymbol", "filePath": sample_file.to_string_lossy() },
                { "operation": "workspaceSymbol", "filePath": sample_file.to_string_lossy(), "query": "greet" },
                { "operation": "goToImplementation", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "prepareCallHierarchy", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "incomingCalls", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "outgoingCalls", "filePath": sample_file.to_string_lossy(), "line": 1, "character": 4 },
                { "operation": "diagnostics", "filePath": sample_file.to_string_lossy() }
            ]
        }),
    )
    .await
    .unwrap();

    assert!(batch_out.contains("Found 2 references"), "got: {batch_out}");
    assert!(batch_out.contains("fn greet(name: str) -> str"), "got: {batch_out}");
    assert!(batch_out.contains("greet (Function)"), "got: {batch_out}");
    assert!(batch_out.contains("matched_greet (Function)"), "got: {batch_out}");
    assert!(batch_out.contains("Implemented in demo.mocklang:3:1"), "got: {batch_out}");
    assert!(batch_out.contains("Call hierarchy item: greet"), "got: {batch_out}");
    assert!(batch_out.contains("main (Function) - Line 5 [calls at: 6:3]"), "got: {batch_out}");
    assert!(batch_out.contains("helper (Function) - Line 9 [called from: 2:3]"), "got: {batch_out}");
    assert!(batch_out.contains("[Error] Line 1:5 [mock-lsp E01]: mock error"), "got: {batch_out}");

    // Edit file via LACA Edit tool -> verify automatic textDocument/didChange + didSave sync!
    let _ = laca::tools::call_tool(
        state.clone(),
        sid,
        "Read",
        json!({ "file_path": sample_file.to_string_lossy() }),
    )
    .await
    .unwrap();
    let _ = laca::tools::call_tool(
        state.clone(),
        sid,
        "Edit",
        json!({
            "file_path": sample_file.to_string_lossy(),
            "old_string": "helper();",
            "new_string": "helper_v2();"
        }),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let log_text = std::fs::read_to_string(&lsp_log).unwrap();
    assert!(log_text.contains("\"textDocument/didOpen\""), "log: {log_text}");
    assert!(log_text.contains("\"textDocument/didChange\""), "log: {log_text}");
    assert!(log_text.contains("\"textDocument/didSave\""), "log: {log_text}");

    state.lsp.shutdown_all().await;
}

#[tokio::test]
async fn e2e_task_detail_event_linkage_and_field_terminal_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AppConfig::default();
    let state = AppState::build(dir.path().to_path_buf(), cfg).unwrap();

    // Register a background task, link an origin event, push lines, and record completion event
    let (cancel_tx, _cancel_rx) = tokio::sync::oneshot::channel();
    let (task_id, _notify) = state.bg_tasks.register(
        "sh",
        laca::state::TaskKind::Shell,
        "echo hello terminal".to_string(),
        cancel_tx,
    );
    let origin_id = state.record_event_with_detail(
        "mcp.tools/call",
        "Bash ok (backgrounded)",
        None,
        Some(12),
        false,
        Some(laca::state::AuditEventDetail {
            method: Some("tools/call".into()),
            tool_name: Some("Bash".into()),
            session_id: Some("client:test".into()),
            request: Some(laca::state::AuditEventPayload::from_json(json!({ "command": "echo hello terminal" }))),
            response: Some(laca::state::AuditEventPayload::from_json(json!({ "task_id": task_id }))),
        }),
    );
    state.bg_tasks.set_origin_event_id(&task_id, origin_id);
    state.bg_tasks.push_line(&task_id, "line one from task".into());
    state.bg_tasks.finish(
        &task_id,
        laca::state::TaskStatus::Completed,
        Some(0),
        Some("done output".into()),
    );
    state.notify_background_task_completion(&task_id, "Bash", "echo hello terminal", true, "done output");

    let app = laca::mcp::http::build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Dashboard HTML includes Field Terminal Viewer tab (no JS Console) & Tasks detail column
    let html = client.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("data-event-tab=\"terminal\""));
    assert!(html.contains("id=\"event-term-shell\""));
    assert!(html.contains("id=\"term-field-select\""));
    assert!(html.contains("data-open-task-id"));
    assert!(!html.contains("data-event-tab=\"js\""));

    // 2. /api/local/tasks/{task_id}/detail returns origin, completion, and live_task payloads
    let td: Value = client
        .get(format!("{base}/api/local/tasks/{task_id}/detail"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(td["ok"], true);
    assert_eq!(td["task"]["task_id"], task_id);
    assert_eq!(td["task"]["origin_event_id"], origin_id);
    assert!(td["task"]["completion_event_id"].as_u64().is_some());
    assert_eq!(td["origin_event"]["event"]["id"], origin_id);
    assert!(td["completion_event"]["event"]["id"].as_u64().is_some());
    assert_eq!(td["live_task"]["detail"]["response"]["data"]["output_lines"][0], "line one from task");

    // 3. Loopback isolation invariant: proxied requests to task detail MUST return 403 Forbidden
    let proxied = client
        .get(format!("{base}/api/local/tasks/{task_id}/detail"))
        .header("X-Forwarded-For", "203.0.113.10")
        .send()
        .await
        .unwrap();
    assert_eq!(proxied.status(), reqwest::StatusCode::FORBIDDEN);

    // 4. builtin__web_search validation through ToolSearch
    let err = laca::tools::call_tool(
        state.clone(),
        "stdio-web-test",
        "ToolSearch",
        json!({ "invoke_tool": "builtin__web_search", "invoke_args": { "query": "a" } }),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("at least 2 characters"));
}

#[tokio::test]
async fn e2e_mcp_script_variadic_log_and_hardened_sdk() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AppConfig::default();
    let state = AppState::build(dir.path().to_path_buf(), cfg).unwrap();

    // Python: variadic mcp.log(*args, level=..., **kwargs), positional mcp.tools, checkpoint read/write + camelCase alias, kwargs mcp.result
    let py_out = laca::tools::call_tool(
        state.clone(),
        "stdio-sdk-py",
        "McpScript",
        json!({
            "language": "python",
            "code": r#"
mcp.log("step", 1, {"items": [1, 2]}, status="ok", level="info")
mcp.log(message="kw-only-msg")
tools = mcp.tools("list", 10)
mcp.checkpoint("sdk_test_key", {"n": 42})
v1 = mcp.checkpoint("sdk_test_key")
v2 = mcp.getCheckpoint("sdk_test_key")
deleted = mcp.deleteCheckpoint("sdk_test_key")
mcp.sleep(1)
mcp.sleep(seconds=0.001)
help_txt = mcp.help()
mcp.result(v1=v1, v2=v2, deleted=deleted, has_help=("mcp.log" in help_txt), tools_ok=tools.ok)
"#
        }),
    )
    .await
    .unwrap();
    assert!(py_out.contains("status=Completed"), "py_out: {py_out}");
    assert!(py_out.contains("\"has_help\": true"), "py_out: {py_out}");
    assert!(py_out.contains("\"deleted\": true"), "py_out: {py_out}");
    assert!(py_out.contains("\"n\": 42"), "py_out: {py_out}");

    // JavaScript: variadic mcp.log(...args), checkpoint read/write + snake_case aliases
    let js_out = laca::tools::call_tool(
        state.clone(),
        "stdio-sdk-js",
        "McpScript",
        json!({
            "language": "javascript",
            "code": r#"
await mcp.log("js-step", 2, { nested: true });
await mcp.checkpoint("js_k", { ok: 1 });
const a = await mcp.checkpoint("js_k");
const b = await mcp.get_checkpoint("js_k");
const del = await mcp.delete_checkpoint("js_k");
return { a, b, del, hasHelp: mcp.help().includes("mcp.log") };
"#
        }),
    )
    .await
    .unwrap();
    assert!(js_out.contains("status=Completed"), "js_out: {js_out}");
    assert!(js_out.contains("\"hasHelp\": true"), "js_out: {js_out}");
    assert!(js_out.contains("\"del\": true"), "js_out: {js_out}");

    // Verify variadic mcp.log(...) lines reached BackgroundTaskManager output_lines for both runs
    let all_lines: String = state
        .bg_tasks
        .list()
        .iter()
        .filter_map(|t| state.bg_tasks.get_full_detail(&t.task_id))
        .flat_map(|d| d.output_lines)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_lines.contains("[INFO] step 1 {\"items\": [1, 2]} status=ok"),
        "all_lines: {all_lines}"
    );
    assert!(all_lines.contains("kw-only-msg"), "all_lines: {all_lines}");
    assert!(
        all_lines.contains("js-step 2 {\"nested\":true}"),
        "all_lines: {all_lines}"
    );
}

#[tokio::test]
async fn e2e_agent_toggle_and_local_cli_blocker() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.server.require_oauth = false;
    let (base, state) = spawn_test_server(cfg, dir.path(), dir.path()).await;
    let client = reqwest::Client::new();

    // 1. Proxied request to POST /api/local/agent-policy must return 403 Forbidden
    let proxied = client
        .post(format!("{base}/api/local/agent-policy"))
        .header("x-forwarded-for", "203.0.113.9")
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(proxied.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Default state: agent enabled, local CLI backends blocked
    let status: Value = client
        .get(format!("{base}/api/local/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["agent_enabled"], json!(true));
    assert_eq!(status["allow_cli_backends"], json!(false));

    // 3. With allow_cli_backends = false: Bash blocks local agent CLIs, allows harmless mentions
    let blocked_bash = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Bash",
        json!({ "command": "agy -p hello" }),
    )
    .await;
    assert!(blocked_bash.is_err());
    assert!(format!("{:#}", blocked_bash.unwrap_err()).contains("allow_cli_backends = false"));

    let blocked_mon = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Monitor",
        json!({ "action": "start", "command": "npx @anthropic-ai/claude-code -p test" }),
    )
    .await;
    assert!(blocked_mon.is_err());

    let allowed_bash = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Bash",
        json!({ "command": "echo claude agy gemini" }),
    )
    .await;
    assert!(allowed_bash.is_ok(), "harmless echo failed: {allowed_bash:?}");

    // 4. Explicit CLI backend request in Agent is rejected when allow_cli_backends = false
    let blocked_cli_agent = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Agent",
        json!({ "action": "run", "backend": "agy", "prompt": "hi" }),
    )
    .await;
    assert!(blocked_cli_agent.is_err());
    assert!(format!("{:#}", blocked_cli_agent.unwrap_err()).contains("allow_cli_backends = false"));

    // 5. Disable Agent tool live via POST /api/local/agent-policy (persists to config.toml)
    let toggled_off: Value = client
        .post(format!("{base}/api/local/agent-policy"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(toggled_off["ok"], json!(true));
    assert_eq!(toggled_off["agent_enabled"], json!(false));

    let reloaded = AppConfig::load_or_default(dir.path()).unwrap();
    assert!(!reloaded.agent.enabled);
    assert!(!reloaded.agent.allow_cli_backends);

    // 6. tools/list keeps static 16-tool surface and marks Agent as [DISABLED]
    let list_res = mcp_call(&client, &base, "", "cli-guard-sess", "tools/list", json!({})).await;
    let tools = list_res["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 16);
    let agent_def = tools
        .iter()
        .find(|t| t["name"] == "Agent")
        .expect("Agent tool stays in static 16-tool catalog");
    assert!(
        agent_def["description"]
            .as_str()
            .unwrap()
            .contains("[DISABLED")
    );

    // 7. initialize.instructions stops recommending Agent when disabled
    let instr = laca::mcp::instructions::build_server_instructions(&state);
    assert!(instr.contains("`Agent` TOOL IS DISABLED"));
    assert!(!instr.contains("Call `Agent` on Call #1"));

    // 8. /api/local/tools marks Agent tool state="disabled"
    let catalog: Value = client
        .get(format!("{base}/api/local/tools?server=laca"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(catalog["laca_server"]["agent_enabled"], json!(false));
    let agent_cat = catalog["laca_tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Agent")
        .unwrap();
    assert_eq!(agent_cat["state"], json!("disabled"));

    // 9. Agent(action="run") rejected directly AND inside Batch; Agent(action="list") still allowed
    let direct_run = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Agent",
        json!({ "action": "run", "prompt": "do something" }),
    )
    .await;
    assert!(direct_run.is_err());
    assert!(format!("{:#}", direct_run.unwrap_err()).contains("agent.enabled = false"));

    let batch_run = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Batch",
        json!({
            "steps": [{ "tool": "Agent", "arguments": { "action": "run", "prompt": "nested" } }]
        }),
    )
    .await
    .unwrap();
    assert!(
        batch_run.contains("agent.enabled = false"),
        "expected Batch Agent call rejection, got: {batch_run}"
    );

    let list_ok = laca::tools::call_tool(
        state.clone(),
        "cli-guard-sess",
        "Agent",
        json!({ "action": "list" }),
    )
    .await;
    assert!(list_ok.is_ok(), "Agent list should remain usable when disabled");

    // 10. Dashboard HTML contains the new Agent policy controls
    let html = client
        .get(format!("{base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("btn-toggle-agent-card"));
    assert!(html.contains("btn-toggle-cli-card"));
    assert!(html.contains("/api/local/agent-policy"));

    // 11. Re-enable both flags cleanly
    let toggled_on: Value = client
        .post(format!("{base}/api/local/agent-policy"))
        .json(&json!({ "enabled": true, "allow_cli_backends": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(toggled_on["agent_enabled"], json!(true));
    assert_eq!(toggled_on["allow_cli_backends"], json!(true));
}
