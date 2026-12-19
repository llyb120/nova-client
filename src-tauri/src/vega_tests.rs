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
    let config=mcp::config_from_root(&json!({"mcpServers":{"vega":{"url":f["url"],"headers":{"Authorization":format!("Bearer {}",field(&f,"token").unwrap()),"X-Nova-Desktop":"1"}}}})).unwrap();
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
fn visibility_requires_an_enabled_vega_export_not_a_matching_service_name() {
    let id = "xm0123456789abcdef0123456789abcdef";
    for (url, yes) in [
        (format!("https://vega.invalid/api/mcp/{id}"), true),
        (format!("http://127.0.0.1:8000/api/mcp/{id}"), true),
        (format!("http://[::1]/api/mcp/{id}"), true),
        (format!("http://vega.invalid/api/mcp/{id}"), false),
        (format!("https://user@vega.invalid/api/mcp/{id}"), false),
        (format!("https://vega.invalid/prefix/api/mcp/{id}"), false),
        (format!("https://vega.invalid/api/mcp/{id}/more"), false),
        (format!("https://vega.invalid/api/mcp/{id}?foo=bar"), false),
        (format!("https://vega.invalid/api/mcp/{id}#frag"), false),
        ("https://vega.invalid/api/mcp/oauth".into(), false),
        ("https://vega.invalid/api/mcp/xm001".into(), false),
    ] {
        assert_eq!(super::vega_url(&url), yes, "{url}");
    }
    let cfg = mcp::config_from_root(&json!({"mcpServers":{
        "renamed":{"url":format!("https://host.invalid/api/mcp/{id}")},
        "disabled":{"disabled":true,"url":format!("https://host.invalid/api/mcp/{id}")},
        "vega":{"url":"https://host.invalid/mcp"},
        "vega-cli":{"command":"vega"}
    }})).unwrap();
    let keys:Vec<_> = cfg.servers.iter().filter(|(_,s)| super::vega_server(s)).map(|(k,_)| k.as_str()).collect();
    assert_eq!(keys, ["renamed"]);
}
