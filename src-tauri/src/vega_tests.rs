use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn vega_optional_git_context_handles_git_and_non_git_dirs() {
    let plain = tempfile::tempdir().unwrap();
    assert_eq!(git::optional_context(plain.path().to_str().unwrap()), json!({}));

    let repo_dir = tempfile::tempdir().unwrap();
    let cwd = repo_dir.path().to_str().unwrap();
    let run = |args: &[&str]| crate::gitwt::run(cwd, args).unwrap();
    run(&["init", "-q", "-b", "feat/handoff"]);
    run(&["config", "user.name", "Nova test"]);
    run(&["config", "user.email", "test@example.org"]);
    run(&[
        "remote",
        "add",
        "origin",
        "https://user:secret@github.com/team/demo.git",
    ]);
    // Even before any commit exists, optional_context returns sanitized repo + branch without error.
    let pre_commit = git::optional_context(cwd);
    assert_eq!(pre_commit["repo"], "https://github.com/team/demo.git");
    assert_eq!(pre_commit["branch"], "feat/handoff");
    assert_eq!(pre_commit["ref"], "refs/heads/feat/handoff");
    assert!(pre_commit["sha"].is_null());

    fs::write(repo_dir.path().join("README.md"), "hi\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-qm", "init"]);
    let post_commit = git::optional_context(cwd);
    assert_eq!(post_commit["repo"], "https://github.com/team/demo.git");
    assert_eq!(post_commit["branch"], "feat/handoff");
    assert!(post_commit["sha"].as_str().is_some_and(|s| s.len() == 40));

    // Convenience project matching normalizes SSH and HTTPS forms.
    assert_eq!(
        git::match_local_project(&[cwd.to_owned()], "git@github.com:team/demo.git"),
        Some(cwd.to_owned())
    );
    assert_eq!(
        git::match_local_project(&[cwd.to_owned()], "https://github.com/other/project.git"),
        None
    );
}

#[test]
fn vega_complete_receipt_works_without_git_fields_and_checks_log_hash() {
    let payload = json!({
        "stage": "stage-1",
        "requestId": "req-00000001",
        "criteria": "整理发布说明"
    });
    let mut journal = json!({
        "id": "req-00000001",
        "payload": payload,
        "taskId": "task-1",
        "state": "pending"
    });
    let log_text = json!({
        "taskId": "task-1",
        "requestId": "req-00000001",
        "stage": "stage-1",
        "verdict": "passed",
        "status": "done",
        "criteria": "整理发布说明",
        "conclusion": "发布说明已整理完成",
        "proof": "",
        "evidence": [],
        "remaining": [],
        "unverified": []
    })
    .to_string();
    let report = json!({
        "taskId": "task-1",
        "requestId": "req-00000001",
        "stage": "stage-1",
        "criteria": "整理发布说明",
        "verdict": "passed",
        "status": "done",
        "conclusion": "发布说明已整理完成",
        "proof": "",
        "evidence": [],
        "remaining": [],
        "unverified": [],
        "log": { "text": log_text, "sha256": hash(&log_text) }
    });
    let mut tampered = report.clone();
    tampered["log"]["text"] = json!("wrong");
    assert!(complete_receipt(&mut journal, &tampered).is_err());

    let msg = complete_receipt(&mut journal, &report).unwrap().unwrap();
    assert!(msg.contains("已完成"));
    assert!(msg.contains("发布说明已整理完成"));
    assert!(complete_receipt(&mut journal, &report).unwrap().is_none());
}

#[tokio::test]
#[ignore = "requires VEGA_TEST_REPO pointing to the matching Vega checkout and Node 24"]
async fn vega_real_mcp_text_handoff() {
    let path = std::env::var("VEGA_TEST_REPO").unwrap();
    let mut service = Command::new("node")
        .args(["--import", "tsx", "tests/nova-fixture.ts"])
        .current_dir(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = BufReader::new(service.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let f: Value = serde_json::from_str(&line).unwrap();
    let cwd = field(&f, "source").unwrap();
    let target = field(&f, "target").unwrap();
    let no_git = field(&f, "noGitTarget").unwrap();
    let raw = json!({"mcpServers":{"vega":{"url":f["url"],"headers":{"Authorization":format!("Bearer {}",field(&f,"token").unwrap())}}}});
    let config = mcp::config_from_root(&raw).unwrap();
    assert_eq!(verified_from(&config).await, ["vega"]);
    let (config, _) = configured_http(&config, "vega").unwrap();
    let client = || McpSession::new(config.clone(), cwd.into(), false).unwrap();
    let call = |tool: &'static str, args: Value| {
        let mut session = client();
        async move { session.desktop_call("vega", tool, args).await.unwrap() }
    };

    let out = tempfile::tempdir().unwrap();
    // 1. Plain non-Git Bot task + Git-annotated Bot task.
    for (bot, with_git, criteria, expected) in [
        (no_git, false, "普通任务：总结发布说明", "passed"),
        (target, true, "核对 sample.txt 并检查 Android", "partial"),
    ] {
        let mut p = json!({
            "target": bot,
            "requestId": id(),
            "stage": id(),
            "criteria": criteria,
        });
        if with_git {
            p["repo"] = f["repo"].clone();
            p["branch"] = json!("main");
        }
        let sent = call("nova_verify", p.clone()).await;
        assert_eq!(sent["taskId"], call("nova_verify", p.clone()).await["taskId"]);
        let stored = out.path().join("pending.json");
        fs::write(
            &stored,
            json!({"id":p["requestId"],"taskId":sent["taskId"],"payload":p,"cwd":cwd,"stage":p["stage"],"state":"pending"}).to_string(),
        )
        .unwrap();
        let mut j: Value = serde_json::from_slice(&fs::read(&stored).unwrap()).unwrap();
        let query = json!({"target":bot,"requestId":j["id"],"taskId":j["taskId"]});
        let mut data = Value::Null;
        for _ in 0..80 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            data = call("nova_result", query.clone()).await;
            if data["verdict"] != "pending" {
                break;
            }
        }
        assert_eq!(data["verdict"], expected, "{data}");
        let msg = complete_receipt(&mut j, &data).unwrap().unwrap();
        let mut stage = Thread::new(
            cwd.into(),
            AgentKind::Lyra,
            Some("small".into()),
            Some("plan".into()),
            None,
            false,
        );
        stage.id = field(&j, "stage").unwrap().into();
        assert!(append_once(&mut stage, msg.clone()).is_some());
        let mut restored: Thread =
            serde_json::from_str(&serde_json::to_string(&stage).unwrap()).unwrap();
        assert!(append_once(&mut restored, msg.clone()).is_none());
        assert!(context(&restored).is_some());
        restored.push_user("继续".into(), vec![]);
        assert!(context(&restored).is_none());
        let log = fs::read_to_string(write_log(out.path(), &j).unwrap()).unwrap();
        assert!(log.contains(criteria));
        if expected == "partial" {
            assert!(msg.contains("部分完成") && msg.contains("Android"));
            assert!(msg.contains("main"));
        } else {
            assert!(msg.contains("已完成"));
        }
    }

    // 2. Preview & take both a Git Bot task and a No-Git Bot task cleanly.
    let git_meta = call("nova_preview", json!({"target": target, "taskId": f["taskId"]})).await;
    assert_eq!(git_meta["repo"], f["repo"]);
    assert_eq!(git_meta["branch"], "main");
    let claim = json!({"target": target, "taskId": f["taskId"], "requestId": id()});
    let taken = call("nova_take", claim.clone()).await;
    assert_eq!(taken["taken"], true);
    assert_eq!(taken, call("nova_take", claim).await);

    let plain_meta =
        call("nova_preview", json!({"target": no_git, "taskId": f["noGitTaskId"]})).await;
    assert!(plain_meta["repo"].is_null());
    let plain_taken = call(
        "nova_take",
        json!({"target": no_git, "taskId": f["noGitTaskId"], "requestId": id()}),
    )
    .await;
    assert_eq!(plain_taken["taken"], true);

    drop(service.stdin.take());
    assert!(service.wait().unwrap().success());
}

#[test]
fn vega_detection_does_not_depend_on_service_name_or_url_path() {
    let cfg = mcp::config_from_root(&json!({"mcpServers":{
        "renamed":{"url":"https://host.invalid/api/vega/mcp/xm0123456789abcdef0123456789abcdef"},
        "other-path":{"url":"https://host.invalid/custom/mcp?tenant=1"},
        "disabled":{"disabled":true,"url":"https://host.invalid/mcp"},
        "vega":{"command":"vega"},
        "vega-cli":{"command":"vega"}
    }}))
    .unwrap();
    let keys: Vec<_> = cfg
        .servers
        .iter()
        .filter(|(_, s)| super::vega_candidate(s))
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(keys, ["other-path", "renamed"]);
}

#[tokio::test]
async fn vega_standard_mcp_uses_configured_headers_and_authorized_tool_names() {
    use crate::lyra::mcp::http_tests::HttpFixture;
    for (mode, available) in [
        ("handoff", true),
        ("handoff_stale_marker", true),
        ("handoff_partial", false),
        ("handoff_lookalike", false),
        ("handoff_unrelated", false),
        ("unauthorized", false),
    ] {
        let mock = HttpFixture::new(mode).await;
        let mut cfg = mock.config(2000);
        let Transport::StreamableHttp { headers, .. } =
            &mut cfg.servers.get_mut("test").unwrap().transport
        else {
            unreachable!()
        };
        headers.insert("X-Workspace".into(), "workspace-42".into());
        assert_eq!(!verified_from(&cfg).await.is_empty(), available, "{mode}");
        assert_eq!(mock.count("initialize"), 1, "{mode}");
        assert_eq!(mock.count("tools/call"), 0, "a probe must never call a tool");
        if mode == "handoff" {
            assert_eq!(mock.count("tools/list"), 2);
            let (one, _) = configured_http(&cfg, "test").unwrap();
            let mut client = McpSession::new(one, PathBuf::new(), false).unwrap();
            assert_eq!(
                client
                    .desktop_call("test", "nova_tasks", json!({}))
                    .await
                    .unwrap(),
                json!({"tasks":[]})
            );
            assert_eq!(mock.count("tools/call"), 1);
        }
        assert!(
            mock.records.lock().unwrap().iter().all(|r| r["authorized"] == true
                && r["workspace"] == "workspace-42"
                && r["desktopHeader"].is_null()),
            "all requests must carry only configured auth and application headers"
        );
    }
}

#[test]
fn vega_probe_requires_all_five_handoff_tools_in_any_order_or_with_extras() {
    let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let all = [
        "list_targets",
        "nova_take",
        "send_message",
        "nova_result",
        "nova_preview",
        "nova_verify",
        "nova_tasks",
        "read_reply",
    ];
    assert!(super::has_vega_tools(&names(&all)));
    assert!(super::has_vega_tools(&names(&all[1..7])));
    for missing in super::VEGA_HANDOFF_TOOLS {
        let partial: Vec<_> = all.iter().copied().filter(|name| *name != missing).collect();
        assert!(!super::has_vega_tools(&names(&partial)), "missing {missing}");
    }
    assert!(!super::has_vega_tools(&names(&[
        "list_targets",
        "send_message",
        "read_reply"
    ])));
    assert!(!super::has_vega_tools(&names(&[
        "nova_tasks_extra",
        "nova_verify",
        "nova_result",
        "nova_preview",
        "nova_take"
    ])));
    assert!(!super::has_vega_tools(&[]));
}

#[test]
fn sqlite_receipts_reopen_once_without_losing_the_parent_or_stage_role() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    let (root, inventory) = store.take_history_inventory().unwrap();
    store.promote_history(inventory.run(&root).unwrap());
    let mut parent = Thread::new("/fixture".into(), AgentKind::Lyra, None, None, None, false);
    let mut stage = parent.clone();
    stage.id = id();
    stage.vega_verification = true;
    stage.parent_thread_id = Some(parent.id.clone());
    stage.stage_source_thread_id = Some(parent.id.clone());
    for i in 0..150 {
        parent.push_user(format!("history {i}"), vec![]);
    }
    let ids = [parent.id.clone(), stage.id.clone()];
    store.threads.extend([parent, stage]);
    for id in &ids {
        store.save_thread(id);
    }
    store.flush_pending_now().unwrap();
    let receipt_ids: Vec<_> = ids
        .iter()
        .map(|id| {
            store_receipt(&mut store, id, "Vega · fixture".into())
                .unwrap()
                .unwrap()
                .id()
        })
        .collect();
    store.flush_pending_now().unwrap();
    drop(store);
    let mut store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    for (id, expected) in ids.iter().zip(receipt_ids) {
        assert_eq!(
            store_receipt(&mut store, id, "Vega · fixture".into())
                .unwrap()
                .unwrap()
                .id(),
            expected
        );
    }
    assert!(store_receipt(&mut store, "deleted", "Vega · fixture".into())
        .unwrap()
        .is_none());
    store.flush_pending_now().unwrap();
    drop(store);
    let store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    assert_eq!(store.get(&ids[0]).unwrap().items.len(), 151);
    let stage = store.get(&ids[1]).unwrap();
    assert_eq!(stage.items.len(), 1);
    assert!(stage.vega_verification);
    assert_eq!(stage.stage_source_thread_id.as_ref(), Some(&ids[0]));
    assert!(store.get_metadata("deleted").is_none());
}

#[test]
fn handoff_flush_overtaking_background_preserves_disjoint_append_and_tombstone() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    let (root, inventory) = store.take_history_inventory().unwrap();
    store.promote_history(inventory.run(&root).unwrap());
    let make = || Thread::new("/fixture".into(), AgentKind::Lyra, None, None, None, false);
    let (other, removed, stage) = (make(), make(), make());
    let (other_id, removed_id, stage_id) =
        (other.id.clone(), removed.id.clone(), stage.id.clone());
    store.threads.extend([other, removed, stage]);
    store.save();
    store.flush_pending_now().unwrap();
    store
        .get_mut(&other_id)
        .unwrap()
        .push_user("ordinary user edit".into(), vec![]);
    store.save_thread_from(&other_id, 0);
    store.threads.retain(|row| row.id != removed_id);
    store.save_thread(&removed_id);
    let mut earlier = store.take_persist_snapshot().unwrap();
    store_receipt(&mut store, &stage_id, "Vega · independent receipt".into()).unwrap();
    store.flush_pending_now().unwrap();
    crate::ThreadStore::write_persist_snapshot(&mut earlier).unwrap();
    drop(earlier);
    drop(store);
    let store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    assert!(
        matches!(store.get(&other_id).unwrap().items.as_slice(), [crate::Item::User { text, .. }] if text == "ordinary user edit")
    );
    assert!(
        matches!(store.get(&stage_id).unwrap().items.as_slice(), [crate::Item::System { text, .. }] if text == "Vega · independent receipt")
    );
    assert!(store.get_metadata(&removed_id).is_none());
    let db = nova_history_store::open(temp.path()).unwrap();
    assert!(nova_history_store::tombstones(&db)
        .unwrap()
        .contains(&removed_id));
}
