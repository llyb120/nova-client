use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;

fn make_jwt(payload: Value) -> String {
    format!(
        "eyJhbGciOiJSUzI1NiJ9.{}.sig",
        URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

fn make_chatgpt_auth(email: &str, account_id: &str, plan: &str, token_suffix: &str) -> Vec<u8> {
    let id_token = make_jwt(json!({
        "email": email,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id,
            "chatgpt_plan_type": plan,
        }
    }));
    let access_token = make_jwt(json!({
        "exp": 1999999999,
        "sub": token_suffix,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id,
            "chatgpt_plan_type": plan,
        }
    }));
    json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": id_token,
            "access_token": access_token,
            "account_id": account_id,
        }
    })
    .to_string()
    .into_bytes()
}

#[test]
fn tui_and_server_args_enable_alt_screen_bypass_trust_and_dotted_mcp() {
    let addr: std::net::SocketAddr = "127.0.0.1:43210".parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sid = "01a26afa-3f5b-7033-a9d6-136a407fc836";

    let args = tui_args(addr, dir.path(), true, "gpt-6.3-astra", Some(sid)).unwrap();
    assert!(args.contains(&"--remote".to_string()));
    assert!(args.contains(&"ws://127.0.0.1:43210".to_string()));
    assert!(args.contains(&"tui.alternate_screen=\"always\"".to_string()));
    assert!(!args.contains(&"--no-alt-screen".to_string()));
    assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
    assert!(args.contains(&"--model".to_string()));
    assert!(args.contains(&"gpt-6.3-astra".to_string()));
    assert!(args.windows(2).any(|w| w == ["resume", sid]));
    assert!(args.iter().any(|a| a.starts_with("projects.") && a.ends_with(".trust_level=\"trusted\"")));

    let no_bypass = tui_args(addr, dir.path(), false, "", None).unwrap();
    assert!(!no_bypass.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
    assert!(tui_args(addr, dir.path(), true, "--bad", None).is_err());

    let mcp_args = automation_mcp_config_args_for(
        Path::new("C:\\Program Files\\Nova\\nova.exe"),
        dir.path(),
        "tid-1",
        "pty-1",
    );
    // 绝不包含换行符（修复旧 commit 7705a300 多行 TOML 崩溃 bug）
    assert!(mcp_args.iter().all(|a| !a.contains('\n') && !a.contains('\r')));
    assert!(mcp_args
        .iter()
        .any(|a| a.starts_with("mcp_servers.nova-automation.command=")));
    assert!(mcp_args
        .iter()
        .any(|a| a.starts_with("mcp_servers.nova-automation.args=[")));

    let s_args = server_args(dir.path(), true, &mcp_args);
    assert_eq!(s_args[0], "app-server");
    assert!(s_args.contains(&"approval_policy=\"never\"".to_string()));
    assert!(s_args.contains(&"sandbox_mode=\"danger-full-access\"".to_string()));
}

#[test]
fn loopback_no_proxy_always_includes_localhost_and_127_0_0_1() {
    assert_eq!(merge_loopback_no_proxy(None), "127.0.0.1,localhost,::1");
    assert_eq!(
        merge_loopback_no_proxy(Some("*.internal.corp, localhost")),
        "*.internal.corp,localhost,127.0.0.1,::1"
    );
}

#[test]
fn rewrite_codex_init_command_only_touches_interactive_invocations() {
    let sid = "01a26afa-3f5b-7033-a9d6-136a407fc836";
    assert_eq!(
        rewrite_codex_init_command("codex", "codex", Some(sid)).as_deref(),
        Some("codex resume 01a26afa-3f5b-7033-a9d6-136a407fc836")
    );
    assert_eq!(
        rewrite_codex_init_command("codex --model gpt-5.4", "codex", Some(sid)).as_deref(),
        Some("codex --model gpt-5.4 resume 01a26afa-3f5b-7033-a9d6-136a407fc836")
    );
    // 已有 resume / fork 时不重复注入
    assert_eq!(
        rewrite_codex_init_command("codex resume --last", "codex", Some(sid)).as_deref(),
        Some("codex resume --last")
    );
    // 非交互子命令不重写
    assert_eq!(
        rewrite_codex_init_command("codex exec \"hi\"", "codex", Some(sid)),
        None
    );
    assert_eq!(
        rewrite_codex_init_command("codex login", "codex", Some(sid)),
        None
    );
    assert_eq!(
        rewrite_codex_init_command("codex --version", "codex", Some(sid)),
        None
    );
}

#[test]
fn remote_resume_checks_the_exact_session_in_the_pinned_home() {
    let dir = tempfile::tempdir().unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let index = dir.path().join("session_index.jsonl");
    let unrelated = json!({ "id": uuid::Uuid::new_v4().to_string(), "thread_name": sid });
    std::fs::write(&index, unrelated.to_string()).unwrap();
    assert!(!rollout::has_bound_session(dir.path(), &sid));
    std::fs::write(index, json!({ "id": sid }).to_string()).unwrap();
    assert!(rollout::has_bound_session(dir.path(), &sid));
    assert!(!rollout::has_bound_session(tempfile::tempdir().unwrap().path(), &sid));
}

#[test]
fn rollout_parser_reads_turns_images_models_and_asks_from_native_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let sid = "01a26da6-857e-7663-8a8a-16e7e98c4363";
    let day_dir = dir.path().join("sessions").join("2026").join("12").join("13");
    std::fs::create_dir_all(&day_dir).unwrap();
    let rollout_path = day_dir.join(format!("rollout-2026-12-13T12-36-29-{sid}.jsonl"));

    let lines = [
        json!({"timestamp":"2026-12-13T04:36:30.000Z","type":"turn_context","payload":{"model":"gpt-6.3-astra"}}),
        json!({
            "timestamp":"2026-12-13T04:36:31.000Z",
            "type":"event_msg",
            "payload":{
                "type":"item_completed",
                "thread_id":sid,
                "turn_id":"turn-1",
                "started_at_ms":1700000001000i64,
                "item":{
                    "type":"UserMessage",
                    "id":"u1",
                    "content":[
                        {"type":"text","text":"看看这张图"},
                        {"type":"local_image","path":"C:\\tmp\\shot.png"}
                    ]
                }
            }
        }),
        json!({
            "timestamp":"2026-12-13T04:36:32.000Z",
            "type":"response_item",
            "payload":{
                "type":"function_call",
                "name":"request_user_input",
                "call_id":"call-ask-1",
                "arguments": serde_json::to_string(&json!({
                    "questions":[{
                        "id":"q_scope",
                        "header":"Scope",
                        "question":"选择部署环境",
                        "options":[
                            {"label":"Staging","description":"预发布"},
                            {"label":"Prod","description":"生产"}
                        ]
                    }]
                })).unwrap()
            }
        }),
        json!({
            "timestamp":"2026-12-13T04:36:35.000Z",
            "type":"response_item",
            "payload":{
                "type":"function_call_output",
                "call_id":"call-ask-1",
                "output": serde_json::to_string(&json!({
                    "answers": { "q_scope": { "answers": ["Staging"] } }
                })).unwrap()
            }
        }),
        json!({
            "timestamp":"2026-12-13T04:36:40.000Z",
            "type":"event_msg",
            "payload":{
                "type":"item_completed",
                "thread_id":sid,
                "turn_id":"turn-1",
                "started_at_ms":1700000010000i64,
                "item":{
                    "type":"AgentMessage",
                    "id":"a1",
                    "content":[{"type":"Text","text":"已按 Staging 环境完成检查。"}],
                    "phase":"final_answer"
                }
            }
        }),
    ];
    let body = lines
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&rollout_path, body).unwrap();

    assert!(rollout::codex_session_exists(dir.path(), sid, None));
    assert!(rollout::has_bound_session(dir.path(), sid));
    let turns = rollout::read_codex_turns(dir.path(), sid, None);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, "看看这张图");
    assert_eq!(turns[0].images, vec!["C:\\tmp\\shot.png"]);
    assert_eq!(turns[0].model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(
        turns[0].response.as_deref(),
        Some("已按 Staging 环境完成检查。")
    );
    assert_eq!(turns[0].asks.len(), 1);
    assert_eq!(turns[0].asks[0].status, AgyAskStatus::Answered);
    assert_eq!(turns[0].asks[0].questions[0].answers, vec!["Staging"]);
}

#[test]
fn tracker_handles_live_turns_asks_subagents_and_rate_limits() {
    let sid = "01a26afa-3f5b-7033-a9d6-136a407fc836";
    let mut tracker = Tracker::default();

    // 1. thread/start
    tracker.observe_client_message(&json!({
        "id": 1, "method": "thread/start", "params": { "cwd": "D:/repo" }
    }).to_string());
    let u = tracker.receive(&json!({
        "id": 1,
        "result": {
            "model": "gpt-6.3-astra",
            "thread": {
                "id": sid,
                "path": "C:/Users/demo/.codex/sessions/rollout.jsonl",
                "status": { "type": "idle" },
                "turns": []
            }
        }
    })).unwrap();
    assert!(u.state_changed);
    assert_eq!(tracker.current, sid);
    assert_eq!(tracker.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(tracker.phase, Some(AgyAgentPhase::Idle));

    // 2. turn/started + userMessage + requestUserInput
    tracker.receive(&json!({
        "method": "turn/started",
        "params": { "threadId": sid, "turnId": "t1" }
    }));
    assert_eq!(tracker.phase, Some(AgyAgentPhase::Working));

    let u2 = tracker.receive(&json!({
        "method": "item/started",
        "params": {
            "threadId": sid,
            "turnId": "t1",
            "item": {
                "type": "userMessage",
                "id": "u1",
                "content": [{ "type": "text", "text": "重构模块" }]
            }
        }
    })).unwrap();
    assert!(u2.turns_changed);
    assert_eq!(tracker.turns.len(), 1);

    // 3. subagent started
    tracker.receive(&json!({
        "method": "item/started",
        "params": {
            "threadId": sid,
            "turnId": "t1",
            "item": { "type": "collabAgentToolCall", "id": "sub1" }
        }
    }));
    assert_eq!(tracker.active_subagents.len(), 1);
    assert_eq!(tracker.phase, Some(AgyAgentPhase::ToolUse));

    // 4. interactive ask request from server
    let ask_u = tracker.receive(&json!({
        "id": 99,
        "method": "item/tool/requestUserInput",
        "params": {
            "threadId": sid,
            "turnId": "t1",
            "itemId": "ask-1",
            "isBlocking": true,
            "questions": [{
                "id": "q1",
                "header": "Mode",
                "question": "选择方案",
                "options": [
                    { "label": "A", "description": "方案A" },
                    { "label": "B", "description": "方案B" }
                ]
            }]
        }
    })).unwrap();
    assert!(ask_u.asks_changed);
    assert_eq!(tracker.phase, Some(AgyAgentPhase::Reviewing));
    assert_eq!(tracker.turns[0].asks.len(), 1);
    assert_eq!(tracker.turns[0].asks[0].status, AgyAskStatus::Pending);

    // 5. client/bridge answers the ask
    let resp = build_codex_ask_rpc_response(
        &json!(99),
        &["q1".to_string()],
        &tracker.turns[0].asks[0].questions,
        &[CodexAskSubmissionItem {
            selected_indices: vec![1],
            custom_text: String::new(),
            skipped: false,
        }],
    );
    let answered_u = tracker.observe_client_message(&resp.to_string()).unwrap();
    assert!(answered_u.turns_changed);
    assert_eq!(tracker.turns[0].asks[0].status, AgyAskStatus::Answered);
    assert_eq!(tracker.turns[0].asks[0].questions[0].answers, vec!["B"]);

    // 6. serverRequest/resolved restores Working
    tracker.receive(&json!({
        "method": "serverRequest/resolved",
        "params": { "threadId": sid, "requestId": 99 }
    }));
    assert_eq!(tracker.phase, Some(AgyAgentPhase::Working));

    // 7. rateLimits update
    let rl_u = tracker.receive(&json!({
        "method": "account/rateLimits/updated",
        "params": {
            "rateLimits": {
                "limitId": "codex",
                "planType": "plus",
                "primary": { "usedPercent": 20, "windowDurationMins": 300, "resetsAt": 1800000000 },
                "secondary": { "usedPercent": 35, "windowDurationMins": 10080, "resetsAt": 1800500000 }
            }
        }
    })).unwrap();
    let parsed_rl = quota::parse_codex_rate_limits(
        rl_u.rate_limits.as_ref().unwrap(),
        Some("acc-1".into()),
        1799999000000,
    )
    .unwrap();
    assert_eq!(parsed_rl.plan_type.as_deref(), Some("Plus"));
    assert_eq!(parsed_rl.groups[0].buckets[0].window, "5h");
    assert_eq!(parsed_rl.groups[0].buckets[0].remaining_percent, 80);
    assert_eq!(parsed_rl.groups[0].buckets[1].window, "weekly");
    assert_eq!(parsed_rl.groups[0].buckets[1].remaining_percent, 65);
}

#[test]
fn codex_accounts_sync_switch_rename_export_import_and_isolate_profiles() {
    let nova_dir = tempfile::tempdir().unwrap();
    let base_codex = tempfile::tempdir().unwrap();
    std::fs::write(
        base_codex.path().join("config.toml"),
        "model = \"gpt-6.3-astra\"\ncli_auth_credentials_store = \"keyring\"\n",
    )
    .unwrap();

    let alice_auth = make_chatgpt_auth("alice@example.com", "acc-alice", "plus", "tok-a1");
    std::fs::write(base_codex.path().join("auth.json"), &alice_auth).unwrap();

    let mgr = accounts::CodexAccountManager::new_with_base(
        nova_dir.path().to_path_buf(),
        base_codex.path().to_path_buf(),
    );

    // Sync Alice
    let out1 = mgr.sync_active_account(None).unwrap();
    assert_eq!(out1.snapshot.accounts.len(), 1);
    let alice_id = out1.snapshot.accounts[0].id.clone();
    assert_eq!(out1.snapshot.accounts[0].email, "alice@example.com");
    assert_eq!(out1.snapshot.accounts[0].plan_type.as_deref(), Some("Plus"));
    assert_eq!(out1.snapshot.active_account_id.as_deref(), Some(alice_id.as_str()));

    // Verify isolated profile has config.toml forced to "file" credential store
    let alice_home = mgr.prepare_terminal_account_home(&alice_id).unwrap();
    let alice_cfg = std::fs::read_to_string(alice_home.join("config.toml")).unwrap();
    assert!(alice_cfg.contains("cli_auth_credentials_store = \"file\""));

    // Simulate Bob logged in externally & synced
    let bob_auth = make_chatgpt_auth("bob@example.com", "acc-bob", "pro", "tok-b1");
    std::fs::write(base_codex.path().join("auth.json"), &bob_auth).unwrap();
    let out2 = mgr.sync_active_account(None).unwrap();
    assert_eq!(out2.snapshot.accounts.len(), 2);
    let bob_id = out2.snapshot.active_account_id.clone().unwrap();
    assert_ne!(bob_id, alice_id);

    // Refresh Bob's token in ~/.codex/auth.json, then switch back to Alice -> Bob's refreshed token is preserved
    let bob_refreshed = make_chatgpt_auth("bob@example.com", "acc-bob", "pro", "tok-b2-refreshed");
    std::fs::write(base_codex.path().join("auth.json"), &bob_refreshed).unwrap();
    let switched = mgr.switch_account(&alice_id, None).unwrap();
    assert_eq!(switched.snapshot.active_account_id.as_deref(), Some(alice_id.as_str()));
    let active_bytes = std::fs::read(base_codex.path().join("auth.json")).unwrap();
    assert_eq!(active_bytes, alice_auth);
    let bob_profile_bytes = std::fs::read(
        accounts::terminal_account_home(nova_dir.path(), &bob_id)
            .unwrap()
            .join("auth.json"),
    )
    .unwrap();
    assert_eq!(bob_profile_bytes, bob_refreshed);

    // Rename & Export & Import into fresh Nova dir
    let renamed = mgr.rename_account(&alice_id, "工作主号", None).unwrap();
    assert_eq!(
        renamed
            .accounts
            .iter()
            .find(|a| a.id == alice_id)
            .unwrap()
            .label,
        "工作主号"
    );
    let (exp_res, exp_json) = mgr.export_accounts_content(&[alice_id.clone(), bob_id.clone()]).unwrap();
    assert_eq!(exp_res.exported_count, 2);

    let nova_dir2 = tempfile::tempdir().unwrap();
    let base_codex2 = tempfile::tempdir().unwrap();
    let mgr2 = accounts::CodexAccountManager::new_with_base(
        nova_dir2.path().to_path_buf(),
        base_codex2.path().to_path_buf(),
    );
    let imp = mgr2.import_accounts_content(&exp_json, None).unwrap();
    assert_eq!(imp.imported_count, 2);
    assert_eq!(imp.snapshot.accounts.len(), 2);
    assert!(imp.snapshot.accounts.iter().any(|a| a.label == "工作主号"));

    // Metadata file never leaks access_token or raw tokens
    let meta_raw = std::fs::read_to_string(nova_dir.path().join("codex-accounts.json")).unwrap();
    assert!(!meta_raw.contains("tok-a1"));
    assert!(!meta_raw.contains("tok-b2-refreshed"));
}

#[test]
fn models_cache_formats_visible_models_in_priority_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models_cache.json"),
        json!({
            "models": [
                { "slug": "hidden-model", "display_name": "Hidden", "visibility": "hide", "priority": 0 },
                { "slug": "gpt-6-sol", "display_name": "GPT-6-Sol", "visibility": "list", "priority": 5 },
                { "slug": "gpt-6.3-astra", "display_name": "GPT-6.3-Astra", "visibility": "list", "priority": 1 }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let opts = quota::read_codex_models_from_cache(dir.path()).unwrap();
    let list = opts["configOptions"][0]["options"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["value"], "gpt-6.3-astra");
    assert_eq!(list[1]["value"], "gpt-6-sol");
}
