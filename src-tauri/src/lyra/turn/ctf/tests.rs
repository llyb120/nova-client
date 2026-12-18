use super::EvidenceView;
use crate::lyra::{
    history::{text_content, user_message},
    tools,
    turn::{
        finish, run_turn,
        tests::{capturing_server, test_session, text_reply},
        text_outcome,
    },
};
use serde_json::{json, Value};

#[test]
fn only_visible_identical_ranges_are_folded_in_model_projection() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let line = "material that should never be returned twice.".repeat(4);
    let first_call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"host","arguments":{"path":"notes.md","offset":2}}]});
    let first_read = finish(
        "host",
        "read",
        text_outcome(format!("[m00001] 2|{line}\r\n3|previous"), false),
        &mut |_| {},
    );
    let search = format!(
        "## {}:1-3\nleft\n{line}\ncurrent\n\n## other.md:2-2\n{line}\n",
        dir.join("notes.md").display()
    );
    let search = finish("p", "polaris", text_outcome(search, false), &mut |_| {});
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"notes.md"}}]});
    let read = finish(
        "r",
        "read",
        text_outcome(format!("[m00004] 2|{line}\n3|current"), false),
        &mut |_| {},
    );
    let original = vec![
        first_call,
        first_read,
        search.clone(),
        call.clone(),
        read.clone(),
    ];
    let mut view = original.clone();
    let fresh = view.clone();
    projection.project(dir, &mut view, &fresh, &mut ledger);
    let shown = text_content(&view[2]["content"]);
    assert_eq!(shown.matches(&line).count(), 1, "{shown}");
    assert!(shown.contains("left") && shown.contains("current") && shown.contains("[CTF Learn]"));
    assert!(text_content(&view[4]["content"]).starts_with("[m00004] [CTF Learn]"));
    assert!(text_content(&view[4]["content"]).contains("3|current"));
    assert!(!text_content(&view[4]["content"]).contains(&line));
    assert_eq!(original[4], read);
    let mut trimmed = original[2..].to_vec();
    let fresh = trimmed.clone();
    projection.project(dir, &mut trimmed, &fresh, &mut ledger);
    assert_eq!(trimmed, original[2..]);
    let mut reset = vec![
        original[0].clone(),
        original[1].clone(),
        user_message("新问题", &[]),
        search.clone(),
        call,
        read.clone(),
    ];
    let fresh = reset.clone();
    projection.project(dir, &mut reset, &fresh, &mut ledger);
    assert_eq!(reset[3], search);
    assert_eq!(reset[5], read);
}

#[test]
fn fold_ordinary_search_and_read_only_when_original_is_still_visible() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let long = "same source content, byte for byte ".repeat(6);
    let search = |id: &str, after: &str| {
        let source = format!("Polaris\n文件清单（1 个文件）：\n- source.rs: 7-9\n\n## {}:7-9\n{long}\n{after}\ntail\n",dir.join("source.rs").display());
        finish(id, "polaris", text_outcome(source, false), &mut |_| {})
    };
    let a = search("p1", "before");
    let b = search("p2", "changed");
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"source.rs","offset":7}}]});
    let read = finish(
        "r",
        "read",
        text_outcome(format!("7|{long}\n8|new"), false),
        &mut |_| {},
    );
    let mut live = vec![a.clone(), b.clone(), call.clone(), read.clone()];
    let fresh = live.clone();
    projection.project(dir, &mut live, &fresh, &mut ledger);
    assert_eq!(live[0], a);
    assert!(!text_content(&live[1]["content"]).contains(&long));
    assert!(text_content(&live[1]["content"]).contains("changed"));
    assert!(!text_content(&live[3]["content"]).contains(&long));
    assert!(text_content(&live[3]["content"]).contains("8|new"));
    let mut reset = vec![a, user_message("new request", &[]), b.clone()];
    let fresh = reset.clone();
    projection.project(dir, &mut reset, &fresh, &mut ledger);
    assert_eq!(reset[2], b);
    let mut evicted = vec![call, read.clone()];
    let fresh = evicted.clone();
    projection.project(dir, &mut evicted, &fresh, &mut ledger);
    assert_eq!(evicted[1], read);
}

#[test]
fn frozen_projection_survives_restart_and_cwd_but_cannot_reference_removed_source() {
    use crate::lyra::context::{context_path, ContextWindow};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let source = dir.join("evidence.md");
    let body = format!("1|{}", "重复内容".repeat(40));
    let pair = |id: &str| {
        [
            json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":id,
            "arguments":{"path":source}}]}),
            finish(id, "read", text_outcome(body.clone(), false), &mut |_| {}),
        ]
    };
    let mut raw = Vec::from(pair("first"));
    raw.extend(pair("second"));
    let load = || ContextWindow::load(dir, "prefix", 200_000, 0);
    let mut context = load();
    let mut projector = EvidenceView::default();
    let mut old = raw.clone();
    context.with_ctf_folds(|ledger| projector.project(dir, &mut old, &[], ledger));
    assert_eq!(
        old, raw,
        "historical duplicates cannot be shortened retroactively"
    );
    assert!(!context_path(dir, "prefix").exists());
    let next = pair("third");
    raw.extend(next.clone());
    let mut sent = raw.clone();
    context.with_ctf_folds(|ledger| projector.project(dir, &mut sent, &next, ledger));
    assert_eq!(&sent[..4], old.as_slice());
    assert!(text_content(&sent[5]["content"]).contains("[CTF Learn]"));
    let ledger_file = std::fs::read_to_string(context_path(dir, "prefix")).unwrap();
    assert!(!ledger_file.contains("evidence.md") && !ledger_file.contains("重复内容"));
    assert!(ledger_file.contains("ctfFolds"));
    // Resume a pre-migration CTF session with the exact same rendered prefix.
    std::fs::write(
        context_path(dir, "prefix"),
        ledger_file.replace("ctfFolds", "flowFolds"),
    )
    .unwrap();
    let mut reopened = load();
    let mut retry = raw.clone();
    retry.push(user_message("new input", &[]));
    let other = dir.join("elsewhere");
    reopened
        .with_ctf_folds(|ledger| EvidenceView::default().project(&other, &mut retry, &[], ledger));
    assert_eq!(&retry[..sent.len()], sent.as_slice());
    let mut evicted = raw[4..].to_vec();
    reopened.with_ctf_folds(|ledger| projector.project(dir, &mut evicted, &[], ledger));
    assert_eq!(evicted, raw[4..]);
    let mut changed = raw.clone();
    changed[3]["content"][0]["text"] = json!("1|replacement");
    reopened.with_ctf_folds(|ledger| projector.project(dir, &mut changed, &[], ledger));
    assert_eq!(changed[5], raw[5]);
}

#[tokio::test]
async fn provider_prefix_is_append_only_and_off_preserves_full_receipts() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let line = "exactly the same bytes from earlier.".repeat(9);
    std::fs::write(dir.join("proof.txt"), &line).unwrap();
    for ctf in [true, false] {
        let mut s = test_session(String::new(), dir.to_path_buf());
        s.read_only = false;
        s.shell = Some(crate::lyra::prompt::detect_shell());
        s.tools.extend(tools::tool_set(false, false, false));
        s.ctf_enabled = ctf;
        if ctf {
            tools::upgrade_tools_for_ctf(&mut s.tools);
        }
        let data = tempfile::tempdir().unwrap();
        s.sessions_root = Some(data.path().to_owned());
        let read = |id: &str| {
            Some(vec![json!({
                "choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{
                    "name":"read","arguments":json!({"path":"proof.txt","limit":match id { "one"=>2, "two"=>3, _=>4 }}).to_string()
                }}]},"finish_reason":"tool_calls"}]
            })])
        };
        let (url, bodies) = capturing_server(vec![
            read("one"),
            read("two"),
            read("three"),
            text_reply("ok"),
        ])
        .await;
        s.model.model.base_url = url;
        let out = run_turn(&mut s, Some(user_message("check", &[])), &mut |_| {}).await;
        assert!(out.error.is_none(), "{out:?}");
        let sent: Vec<Value> = bodies
            .lock()
            .unwrap()
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect();
        assert_eq!(sent.len(), 4);
        for pair in sent.windows(2) {
            let before = pair[0]["messages"].as_array().unwrap();
            let after = pair[1]["messages"].as_array().unwrap();
            assert!(after.starts_with(before));
            assert_eq!(pair[0]["tools"], pair[1]["tools"]);
        }
        let last = sent[3]["messages"].to_string();
        assert_eq!(last.matches(&line).count(), if ctf { 1 } else { 3 });
        assert!(!s.tools.iter().any(|tool| tool.name == "flow"));
        assert!(!data.path().join(".flow-learn-v1").exists());
        if !ctf {
            assert!(!last.contains("Nova Learn"));
            assert!(!data.path().join(".scheduler-guide-v1").exists());
            assert!(!s.tools.iter().any(|t| t.name == "ctf_flow"));
            assert!(s
                .tools
                .iter()
                .find(|t| t.name == "read")
                .unwrap()
                .parameters["properties"]
                .get("ranges")
                .is_none());
            assert!(s
                .history
                .items()
                .iter()
                .all(|m| m["builtinSkillHints"]["ctf_evidence"].is_null()
                    && m["builtinSkillHints"]["learn_package"].is_null()));
        }
        assert_eq!(last.matches("[CTF Learn]").count(), if ctf { 2 } else { 0 });
        assert_eq!(
            s.history
                .items()
                .iter()
                .filter(|v| text_content(&v["content"]).contains(&line))
                .count(),
            3
        );
    }
}
