use super::*;

fn mixed() -> Option<Vec<Value>> {
    calls(&[
        (
            "A1",
            "edit",
            json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}),
        ),
        ("B1", "read", json!({"path":"next.txt"})),
    ])
}

async fn trial(enabled: bool, delay: u64, forbidden: bool) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.rs");
    std::fs::write(&file, OLD).unwrap();
    std::fs::write(dir.path().join("next.txt"), "follow.txt").unwrap();
    std::fs::write(dir.path().join("follow.txt"), "B2_VALUE_731").unwrap();
    let check = file.clone();
    let (peer, requests) = delayed_peer(2, Duration::from_millis(delay), move |q| {
        if q["role"] == "planner" {
            assert_eq!(std::fs::read_to_string(&check).unwrap(), OLD);
            plan_receipt(q, 1)
        } else {
            assert_eq!(std::fs::read_to_string(&check).unwrap(), NEW);
            verify_receipt(q, 1)
        }
    })
    .await;
    let next = if forbidden {
        edit_call("B2", "sample.rs", OLD, "not permitted")
    } else {
        calls(&[("B2", "read", json!({"path":"follow.txt"}))])
    };
    let (url, main) = capturing_server(vec![
        mixed(),
        next,
        edit_call("A2", "sample.rs", OLD, NEW),
        text_reply("修改完成。"),
        text_reply("验证完成。"),
    ])
    .await;
    let mut s = test_session(url, dir.path().into());
    let _cfg = configured(&mut s, true, true);
    advisor_gate::install_test_peer(&s, peer);
    let start = std::time::Instant::now();
    let mut events = vec![];
    let overlap = enabled && delay > 300;
    let mut on_event = |e| {
        if let TurnEvent::ToolEnd { id, .. } = e {
            if id == "B2" {
                assert_eq!(
                    requests.lock().unwrap().is_empty(),
                    overlap,
                    "real planner must still be pending, not just its UI receipt"
                );
            }
            events.push((id, start.elapsed().as_millis()));
        }
    };
    let task = run_turn(
        &mut s,
        Some(user_message(
            "修改 sample.rs 的代码，让 value 返回 9；另按 next.txt 的指引读文件。",
            &[],
        )),
        &mut on_event,
    );
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        plan_read::ENABLED.scope(enabled, task),
    )
    .await
    .unwrap();
    assert!(completed(&out), "{:?}", out.error);
    eprintln!("plan_read enabled={enabled} delay={delay}ms events={events:?}");
    let index = |id: &str| events.iter().position(|(key, _)| key == id).unwrap();
    let plan = events
        .iter()
        .position(|(id, _)| id.starts_with("host-advisor-"))
        .unwrap();
    assert!(index("B1") < index("B2"));
    assert_eq!(index("B2") < plan, overlap);
    assert!(index("A2") > plan);
    for id in ["A1", "B1", "A2", "B2"] {
        assert_eq!(events.iter().filter(|(key, _)| key == id).count(), 1);
        assert_eq!(
            receipt(&s, id).unwrap()["isError"],
            id == "A1" || (id == "B2" && forbidden)
        );
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), NEW);
    assert_eq!(stage_calls(&s).len(), 2);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["role"], "planner");
    assert_eq!(requests[1]["role"], "verifier");
    assert_eq!(requests[0]["episode"], requests[1]["episode"]);
    let main = main.lock().unwrap();
    assert_eq!(main.len(), 5);
    assert!(main[1].contains("follow.txt"));
    assert_eq!(main[1].contains("只修改目标函数"), !overlap);
    if overlap {
        let middle: Value = serde_json::from_str(&main[1]).unwrap();
        assert_eq!(middle["tools"].as_array().unwrap().len(), 1);
        assert_eq!(middle["tools"][0]["function"]["name"], "read");
    }
    assert!(main[2].contains("只修改目标函数"));
    assert!(!main[2].contains("host-advisor-"));
    if !forbidden {
        assert!(main[2].contains("B2_VALUE_731"));
    }
}

#[tokio::test]
async fn actual_mixed_native_round_continues_only_the_independent_read() {
    trial(false, 1200, false).await;
    trial(true, 1200, false).await;
    trial(true, 0, false).await;
    trial(true, 1200, true).await;
}

#[tokio::test]
async fn same_file_failed_read_and_declared_edges_stay_serial() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.rs"), OLD).unwrap();
    std::fs::hard_link(dir.path().join("sample.rs"), dir.path().join("alias.rs")).unwrap();
    std::fs::write(dir.path().join("other.rs"), OLD).unwrap();
    let mut s = test_session("http://127.0.0.1:1".into(), dir.path().into());
    let _cfg = configured(&mut s, true, true);
    let calls = vec![
        ("a".into(), "edit".into(), json!({"path":"sample.rs"})),
        ("b".into(), "read".into(), json!({"path":"other.rs"})),
    ];
    let results = vec![
        json!({"toolCallId":"a","toolName":"edit","isError":true,"details":{"hostAdvisorBlock":"deferred_advisor_once"}}),
        json!({"toolCallId":"b","toolName":"read","isError":false,"content":[{"type":"text","text":"more"}]}),
    ];
    plan_read::ENABLED
        .scope(true, async {
            assert!(plan_read::Window::candidate(&s, &calls, &results).is_some());
            for args in [
                json!({"path":"alias.rs"}),
                json!({"path":"sample.rs"}),
                json!({"path":"other.rs","_after":[1]}),
                json!({"path":"missing"}),
            ] {
                let mut changed = calls.clone();
                changed[1].2 = args;
                assert!(plan_read::Window::candidate(&s, &changed, &results).is_none());
            }
            let mut failed = results.clone();
            failed[1]["isError"] = json!(true);
            assert!(plan_read::Window::candidate(&s, &calls, &failed).is_none());
            s.ctf_enabled = false;
            assert!(plan_read::Window::candidate(&s, &calls, &results).is_none());
        })
        .await;
}

#[tokio::test]
async fn cancelled_slow_plan_never_replays_edit_or_drops_finished_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.rs");
    std::fs::write(&file, OLD).unwrap();
    std::fs::write(dir.path().join("next.txt"), "follow.txt").unwrap();
    std::fs::write(dir.path().join("follow.txt"), "B2_VALUE_731").unwrap();
    let (peer, _) = delayed_peer(1, Duration::from_secs(10), |q| plan_receipt(q, 1)).await;
    let (url, main) = capturing_server(vec![
        mixed(),
        calls(&[("B2", "read", json!({"path":"follow.txt"}))]),
    ])
    .await;
    let mut s = test_session(url, dir.path().into());
    let _cfg = configured(&mut s, true, true);
    advisor_gate::install_test_peer(&s, peer);
    let cancel = s.cancelled.clone();
    let mut stop = |event| {
        if matches!(event,TurnEvent::ToolEnd{id,..} if id=="B2") {
            cancel.store(true, Ordering::SeqCst);
        }
    };
    let task = run_turn(
        &mut s,
        Some(user_message(
            "修改 sample.rs 代码并按 next.txt 指引读文件。",
            &[],
        )),
        &mut stop,
    );
    let out = tokio::time::timeout(Duration::from_secs(5), plan_read::ENABLED.scope(true, task))
        .await
        .unwrap();
    assert!(out.cancelled);
    assert_eq!(main.lock().unwrap().len(), 2);
    assert_eq!(stage_calls(&s).len(), 1);
    assert_eq!(stage_calls(&s)[0]["isError"], true);
    assert_eq!(receipt(&s, "B2").unwrap()["isError"], false);
    assert_eq!(std::fs::read_to_string(file).unwrap(), OLD);
}
