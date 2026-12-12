use super::*;
use serde_json::json;

const SESSION: &str = "01a26afa-3f5b-7033-a9d6-136a407fc836";

fn opened() -> Tracker {
    let mut t = Tracker::default();
    t.request(r#"{"id":"open","method":"thread/start","params":{}}"#);
    assert!(
        t.receive(&json!({"id":"open","result":{"model":"my-model","thread":{
            "id":SESSION,"ephemeral":false,"status":{"type":"idle"},"turns":[]
        }}}))
        .unwrap()
        .state_changed
    );
    assert_eq!(t.phase, Some(AgyAgentPhase::Idle));
    t
}

#[test]
fn codex_menu_and_launch_keep_native_permissions_and_resume_exact_uuid() {
    let item: crate::settings::TerminalMenuItem = serde_json::from_value(json!({
        "id":"c","mode":"codex","name":"Codex","model":"local/custom","bypassPermissions":false
    }))
    .unwrap();
    assert_eq!(item.mode, crate::settings::TerminalMenuMode::Codex);
    assert_eq!(serde_json::to_value(&item).unwrap()["mode"], "codex");
    let addr = "127.0.0.1:2381".parse().unwrap();
    let args = tui_args(addr, &item.model, Some(SESSION)).unwrap();
    assert_eq!(
        args,
        [
            "--remote",
            "ws://127.0.0.1:2381",
            "--remote-auth-token-env",
            AUTH_ENV,
            "--no-alt-screen",
            "--model",
            "local/custom",
            "resume",
            SESSION
        ]
    );
    let plain = tui_args(addr, "", None).unwrap();
    assert!(!plain.iter().any(|arg| arg == "--model" || arg == "resume"));
    assert!(tui_args(addr, "", Some("--last")).is_err());
    assert!(tui_args(addr, "--help", None).is_err());
}

#[test]
fn codex_ignores_temporary_title_threads_and_background_picker_reads() {
    let mut t = opened();
    for (id, method, ephemeral) in [(1, "thread/start", true), (2, "thread/read", false)] {
        t.request(&json!({"id":id,"method":method,"params":{"ephemeral":ephemeral}}).to_string());
        assert!(t
            .receive(&json!({"id":id,"result":{"thread":{"id":uuid::Uuid::new_v4().to_string()}}}))
            .is_none());
    }
    assert!(t
        .receive(&json!({"method":"turn/started","params":{"threadId":"aux"}}))
        .is_none());
    assert_eq!(t.current, SESSION);
    assert_eq!(t.phase, Some(AgyAgentPhase::Idle));
    assert!(t
        .receive(&json!({"method":"thread/started","params":{"thread":{"id":"unrelated"}}}))
        .is_none());
    t.request(r#"{"id":3,"method":"thread/resume","params":{"threadId":"no-such-thread"}}"#);
    assert!(t
        .receive(&json!({"id":3,"error":{"message":"missing"}}))
        .is_none());
    assert_eq!(t.current, SESSION);
}

#[test]
fn codex_lifecycle_tracks_model_tools_approval_title_and_failure() {
    let mut t = opened();
    let mut send = |method: &str, mut params: Value, phase| {
        params["threadId"] = json!(SESSION);
        let update = t.receive(&json!({"method":method,"params":params}));
        assert_eq!(t.phase, Some(phase), "{method}");
        update
    };
    use AgyAgentPhase::*;
    send(
        "thread/settings/updated",
        json!({"threadSettings":{"model":"changed"}}),
        Idle,
    );
    send("turn/started", json!({}), Working);
    send(
        "item/started",
        json!({"item":{"type":"commandExecution"}}),
        ToolUse,
    );
    send(
        "item/commandExecution/requestApproval",
        json!({}),
        Reviewing,
    );
    send("serverRequest/resolved", json!({}), Working);
    send(
        "thread/status/changed",
        json!({"status":{"type":"idle"}}),
        Working,
    );
    send("turn/completed", json!({"turn":{"status":"failed"}}), Error);
    send("turn/started", json!({}), Working);
    send(
        "turn/completed",
        json!({"turn":{"status":"interrupted"}}),
        Idle,
    );
    let update = send(
        "thread/name/updated",
        json!({"threadName":"  新标题  "}),
        Idle,
    )
    .unwrap();
    assert_eq!(update.title.as_deref(), Some("新标题"));
    assert_eq!(t.model.as_deref(), Some("changed"));
}

#[test]
fn codex_worldline_survives_restart_deduplicates_pages_and_indexes_first_turn() {
    use crate::threads::{AgentKind, Thread};
    let mut t = opened();
    let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
    thread.terminal_thread = true;
    thread.codex_session_id = Some(SESSION.into());
    let user = json!({"type":"userMessage","id":"u","startedAtMs":1001,"content":[
        {"type":"image","url":"data:image/png;base64,do-not-store"},
        {"type":"text","text":"[Image #1] 第一行\n第二行"}
    ]});
    let answer = json!({"type":"agentMessage","id":"a","text":"定位完成","startedAtMs":1201});
    let progress = json!({"type":"agentMessage","id":"p","text":"检查进度","startedAtMs":1101});
    for (method, item) in [
        ("item/started", &user),
        ("item/completed", &user),
        ("item/completed", &progress),
        ("item/completed", &answer),
    ] {
        let mut update = t
            .receive(
                &json!({"method":method,"params":{"threadId":SESSION,"turnId":"one","item":item}}),
            )
            .unwrap();
        merge_messages(&mut thread.codex_messages, &mut update);
    }
    t.request(
        &json!({"id":5,"method":"thread/turns/list","params":{"threadId":SESSION}}).to_string(),
    );
    let mut page=t.receive(&json!({"id":5,"result":{"data":[
        {"id":"two","startedAt":2,"items":[{"type":"userMessage","id":"u2","content":[{"type":"text","text":"继续"}]}]},
        {"id":"one","startedAt":1,"items":[user,progress,answer,{"type":"reasoning","text":"do-not-store"}]}
    ]}})).unwrap();
    assert!(merge_messages(&mut thread.codex_messages, &mut page));
    let saved = serde_json::to_string(&thread).unwrap();
    assert!(!saved.contains("do-not-store"));
    let restored: Thread = serde_json::from_str(&saved).unwrap();
    assert_eq!(terminal_cli_kind(&restored), Some(TerminalCliKind::Codex));
    let timeline = CliTurnsSearchCache::default().turns_for_thread(Path::new("."), &restored);
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0].prompt, "[Image #1] 第一行\n第二行");
    assert_eq!(timeline[0].responses.len(), 2);
    assert_eq!(timeline[0].model.as_deref(), Some("my-model"));
    assert_eq!(timeline[0].response.as_deref(), Some("定位完成"));
    assert_eq!(timeline[1].prompt, "继续");
    let hits = crate::threads::search_cli_thread(&restored, &timeline, "定位完成", 10).unwrap();
    assert_eq!(hits.hits[0].item_id, 100002);
}

#[tokio::test]
async fn codex_connection_accepts_only_its_own_tui() {
    use tokio_tungstenite::{client_async, tungstenite::client::IntoClientRequest};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // 用只读一行才响应的子进程模拟 app-server，确保等待 TUI 握手期间 stdin 保持打开。
    #[cfg(windows)]
    let mut command = Command::new("cmd.exe");
    #[cfg(windows)]
    command
        .creation_flags(0x08000000)
        .args(["/D", "/Q", "/C", "set /p request= && echo ready"]);
    #[cfg(not(windows))]
    let mut command = Command::new("sh");
    #[cfg(not(windows))]
    command.args(["-c", "read -r request && echo ready"]);
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let task = tokio::spawn(bridge(listener, "local-test".to_string(), child, |_, _| {}));
    let url = format!("ws://{addr}");
    let stream = TcpStream::connect(addr).await.unwrap();
    assert!(client_async(&url, stream).await.is_err());
    let mut req = url.into_client_request().unwrap();
    req.headers_mut()
        .insert("authorization", "Bearer local-test".parse().unwrap());
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut client, _) = client_async(req, stream).await.unwrap();
    client
        .send(Frame::text(r#"{"method":"initialize","id":1}"#))
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply.into_text().unwrap().trim(), "ready");
    task.abort();
}
