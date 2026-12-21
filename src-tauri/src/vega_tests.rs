use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn vega_publish_is_selective_checks_races_and_rejects_push_failure() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().to_str().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| crate::gitwt::run(cwd, args).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Nova test"]);
    run(&["config", "user.email", "test@example.org"]);
    run(&["init", "--bare", origin.path().to_str().unwrap()]);
    run(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    let put = |p: &str, text: &str| fs::write(root.path().join(p), text).unwrap();
    put("a", "base");
    run(&["add", "a"]);
    run(&["commit", "-qm", "base"]);
    put("a", "new");
    put("b", "private");
    put(".env", "HIDDEN=1");
    put("c", "next");
    run(&["add", "b"]);
    let before = git::preview(cwd).unwrap();
    let r = "refs/heads/test";
    assert!(git::publish(&before, &[".env".into()], "secret", r).is_err());
    put("a", "moved");
    assert!(git::publish(&before, &["a".into()], "stale", r).is_err());
    let payload = git::publish(
        &git::preview(cwd).unwrap(),
        &["a".into(), "c".into()],
        "selected",
        r,
    )
    .unwrap();
    assert_eq!(run(&["ls-tree", "--name-only", "HEAD"]), "a\nc");
    assert_eq!(run(&["diff", "--cached", "--name-only"]), "b");
    assert_eq!(
        git::publish(&git::preview(cwd).unwrap(), &[], "", r).unwrap(),
        payload
    );
    assert!(!git::current(cwd, &payload));
    run(&[
        "remote",
        "set-url",
        "origin",
        root.path().join("missing").to_str().unwrap(),
    ]);
    assert!(git::publish(&git::preview(cwd).unwrap(), &[], "", r).is_err());
    assert!(git::publish(&git::preview(cwd).unwrap(), &[], "", "+refs/heads/main").is_err());
}

#[tokio::test]
#[ignore = "requires VEGA_TEST_REPO pointing to the matching Vega checkout and Node 24"]
async fn vega_real_mcp_and_git() {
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
    let raw = json!({"mcpServers":{"vega":{"url":f["url"],"headers":{"Authorization":format!("Bearer {}",field(&f,"token").unwrap())}}}});
    let config = mcp::config_from_root(&raw).unwrap();
    assert_eq!(verified_from(&config).await, ["vega"]);
    let (config, _) = configured_http(&config, "vega").unwrap();
    let client = || McpSession::new(config.clone(), cwd.into(), false).unwrap();
    let call = |tool: &'static str, mut args: Value| {
        let mut session = client();
        args["target"] = json!(target);
        async move { session.desktop_call("vega", tool, args).await.unwrap() }
    };
    let original = call("nova_tasks", json!({})).await;
    assert_eq!(original["tasks"].as_array().unwrap().len(), 1);
    let repo = field(&original, "repo").unwrap();
    crate::gitwt::run(
        cwd,
        &["remote", "set-url", "origin", &format!("{repo}-missing")],
    )
    .unwrap();
    let r = "refs/heads/trial";
    assert!(git::publish(&git::preview(cwd).unwrap(), &[], "", r).is_err());
    assert_eq!(original, call("nova_tasks", json!({})).await);
    crate::gitwt::run(cwd, &["remote", "set-url", "origin", repo]).unwrap();
    let root = std::path::Path::new(cwd);
    fs::write(root.join("sample.txt"), "ok").unwrap();
    fs::write(
        root.join("acceptance.test.cjs"),
        "require('node:assert').equal(require('fs').readFileSync('sample.txt','utf8'),'ok')",
    )
    .unwrap();
    let candidate = git::publish(
        &git::preview(cwd).unwrap(),
        &["sample.txt".into(), "acceptance.test.cjs".into()],
        "trial",
        r,
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    for (criteria, expected) in [
        ("check sample.txt", "passed"),
        ("check sample.txt and Android", "partial"),
    ] {
        let mut p = candidate.clone();
        p["requestId"] = json!(id());
        p["stage"] = json!(id());
        p["criteria"] = json!(criteria);
        p["suite"] = json!(original["checks"].to_string());
        let sent = call("nova_verify", p.clone()).await;
        assert_eq!(
            sent["taskId"],
            call("nova_verify", p.clone()).await["taskId"]
        );
        let stored = out.path().join("pending.json");
        fs::write(&stored,json!({"id":p["requestId"],"taskId":sent["taskId"],"payload":p,"cwd":cwd,"stage":p["stage"],"state":"pending"}).to_string()).unwrap();
        // Fresh connections and disk state only. The partial fixture advances the chat by 42 rows.
        let mut j: Value = serde_json::from_slice(&fs::read(stored).unwrap()).unwrap();
        let query = json!({"requestId":j["id"],"taskId":j["taskId"],"sha":j["payload"]["sha"]});
        let mut data = Value::Null;
        for _ in 0..80 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            data = call("nova_result", query.clone()).await;
            if data["verdict"] != "pending" {
                break;
            }
        }
        assert_eq!(data["verdict"], expected, "{}", data);
        let mut wrong = data.clone();
        wrong["sha"] = json!("0".repeat(40));
        assert!(complete_receipt(&mut j, &wrong).is_err());
        let mut broken = data.clone();
        broken["log"]["text"] = json!("wrong");
        assert!(complete_receipt(&mut j, &broken).is_err());
        let msg = complete_receipt(&mut j, &data).unwrap().unwrap();
        assert!(complete_receipt(&mut j, &call("nova_result", query).await)
            .unwrap()
            .is_none());
        let mut stage = Thread::new(
            cwd.into(),
            AgentKind::Lyra,
            Some("small".into()),
            Some("plan".into()),
            None,
            false,
        );
        stage.id = field(&j, "stage").unwrap().into();
        assert_eq!(stage.id, data["stage"]);
        assert!(append_once(&mut stage, msg.clone()).is_some());
        let mut restored: Thread =
            serde_json::from_str(&serde_json::to_string(&stage).unwrap()).unwrap();
        assert!(append_once(&mut restored, msg.clone()).is_none());
        assert!(context(&restored)
            .unwrap()
            .contains(field(&p, "sha").unwrap()));
        restored.push_user("继续".into(), vec![]);
        assert!(context(&restored).is_none());
        let log = fs::read_to_string(write_log(out.path(), &j).unwrap()).unwrap();
        assert!(log.contains("acceptance.test.cjs"));
        assert!(log.contains(field(&p, "sha").unwrap()));
        if expected == "partial" {
            assert!(
                msg.contains("部分交付") && msg.contains("Android") && !msg.contains("验收通过")
            );
            assert!(log.contains("Android 设备未验证"));
        } else {
            assert!(msg.contains("验收通过"));
        }
    }
    let meta = call("nova_preview", json!({"taskId":f["taskId"]})).await;
    let claim = json!({"taskId":f["taskId"],"requestId":id(),"revision":meta["revision"]});
    fs::write(root.join("editing"), "keep").unwrap();
    assert!(git::preflight(cwd, &meta, false).is_err());
    git::preflight(cwd, &meta, true).unwrap();
    let data = call("nova_take", claim.clone()).await;
    assert_eq!(data, call("nova_take", claim).await);
    let wt = out.path().join("checkout");
    let mut bad = data.clone();
    bad["files"] = json!(["unexpected"]);
    assert!(git::restore_claim(cwd, Some(wt.to_str().unwrap()), &bad, false).is_err());
    assert!(!wt.exists());
    for retry in [false, true] {
        git::restore_claim(cwd, Some(wt.to_str().unwrap()), &data, retry).unwrap();
    }
    assert_eq!(fs::read_to_string(wt.join("extra.txt")).unwrap(), "done\n");
    assert_eq!(fs::read_to_string(root.join("editing")).unwrap(), "keep");
    // Exercise current-directory mode on a separate local clone.
    let local = out.path().join("local");
    let dir = local.to_str().unwrap();
    crate::gitwt::run(cwd, &["clone", "-b", "trial", repo, dir]).unwrap();
    git::preflight(dir, &meta, false).unwrap();
    git::restore_claim(dir, None, &data, false).unwrap();
    git::resume_base(dir, &data).unwrap();
    git::restore_claim(dir, None, &data, true).unwrap();
    fs::write(local.join("editing"), "keep").unwrap();
    assert!(git::restore_claim(dir, None, &data, true).is_err());
    assert_eq!(
        fs::read_to_string(local.join("sample.txt")).unwrap(),
        "unfinished\n"
    );
    assert_eq!(
        fs::read_to_string(local.join("extra.txt")).unwrap(),
        "done\n"
    );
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
    }})).unwrap();
    let keys:Vec<_> = cfg.servers.iter().filter(|(_,s)| super::vega_candidate(s)).map(|(k,_)| k.as_str()).collect();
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
        let Transport::StreamableHttp { headers, .. } = &mut cfg.servers.get_mut("test").unwrap().transport else { unreachable!() };
        headers.insert("X-Workspace".into(), "workspace-42".into());
        assert_eq!(!verified_from(&cfg).await.is_empty(), available, "{mode}");
        assert_eq!(mock.count("initialize"), 1, "{mode}");
        assert_eq!(mock.count("tools/call"), 0, "a probe must never call a tool");
        if mode == "handoff" {
            assert_eq!(mock.count("tools/list"), 2);
            let (one, _) = configured_http(&cfg, "test").unwrap();
            let mut client = McpSession::new(one, PathBuf::new(), false).unwrap();
            assert_eq!(client.desktop_call("test", "nova_tasks", json!({})).await.unwrap(), json!({"tasks":[]}));
            assert_eq!(mock.count("tools/call"), 1);
        }
        assert!(mock.records.lock().unwrap().iter().all(|r|
            r["authorized"] == true && r["workspace"] == "workspace-42" && r["desktopHeader"].is_null()
        ), "all requests must carry only configured auth and application headers");
    }
}

#[test]
fn vega_probe_requires_all_five_handoff_tools_in_any_order_or_with_extras() {
    let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let all = ["list_targets", "nova_take", "send_message", "nova_result", "nova_preview", "nova_verify", "nova_tasks", "read_reply"];
    assert!(super::has_vega_tools(&names(&all)));
    assert!(super::has_vega_tools(&names(&all[1..7])));
    for missing in super::VEGA_HANDOFF_TOOLS {
        let partial: Vec<_> = all.iter().copied().filter(|name| *name != missing).collect();
        assert!(!super::has_vega_tools(&names(&partial)), "missing {missing}");
    }
    assert!(!super::has_vega_tools(&names(&["list_targets", "send_message", "read_reply"])));
    assert!(!super::has_vega_tools(&names(&["nova_tasks_extra", "nova_verify", "nova_result", "nova_preview", "nova_take"])));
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
    for i in 0..150 { parent.push_user(format!("history {i}"), vec![]); }
    let ids = [parent.id.clone(), stage.id.clone()];
    store.threads.extend([parent, stage]);
    for id in &ids { store.save_thread(id); }
    store.flush_pending_now().unwrap();
    let receipt_ids: Vec<_> = ids.iter().map(|id| store_receipt(&mut store,id,"Vega · fixture".into()).unwrap().unwrap().id()).collect();
    store.flush_pending_now().unwrap();
    drop(store);
    let mut store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    for (id, expected) in ids.iter().zip(receipt_ids) { assert_eq!(store_receipt(&mut store,id,"Vega · fixture".into()).unwrap().unwrap().id(), expected); }
    assert!(store_receipt(&mut store,"deleted","Vega · fixture".into()).unwrap().is_none());
    store.flush_pending_now().unwrap();
    drop(store);
    let store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    assert_eq!(store.get(&ids[0]).unwrap().items.len(),151);
    let stage = store.get(&ids[1]).unwrap();
    assert_eq!(stage.items.len(),1);
    assert!(stage.vega_verification);
    assert_eq!(stage.stage_source_thread_id.as_ref(),Some(&ids[0]));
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
    let (other_id, removed_id, stage_id) = (other.id.clone(), removed.id.clone(), stage.id.clone());
    store.threads.extend([other, removed, stage]);
    store.save();
    store.flush_pending_now().unwrap();
    store.get_mut(&other_id).unwrap().push_user("ordinary user edit".into(),vec![]);
    store.save_thread_from(&other_id,0);
    store.threads.retain(|row|row.id != removed_id);
    store.save_thread(&removed_id);
    // The background flusher has already drained both disjoint dirty entries,
    // but deliberately hasn't written its snapshot yet.
    let mut earlier = store.take_persist_snapshot().unwrap();
    store_receipt(&mut store,&stage_id,"Vega · independent receipt".into()).unwrap();
    store.flush_pending_now().unwrap(); // This write wins the revision race.
    crate::ThreadStore::write_persist_snapshot(&mut earlier).unwrap();
    drop(earlier);
    drop(store);
    let store = crate::ThreadStore::load_runtime(temp.path().to_owned()).unwrap();
    assert!(matches!(store.get(&other_id).unwrap().items.as_slice(),[crate::Item::User{text,..}] if text == "ordinary user edit"));
    assert!(matches!(store.get(&stage_id).unwrap().items.as_slice(),[crate::Item::System{text,..}] if text == "Vega · independent receipt"));
    assert!(store.get_metadata(&removed_id).is_none());
    let db=nova_history_store::open(temp.path()).unwrap();
    assert!(nova_history_store::tombstones(&db).unwrap().contains(&removed_id));
}
