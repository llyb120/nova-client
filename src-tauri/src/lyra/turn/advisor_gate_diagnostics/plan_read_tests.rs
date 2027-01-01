use super::*;

fn mixed(declare: bool) -> Option<Vec<Value>> {
    calls(&[
        (
            "A1",
            "edit",
            json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}),
        ),
        (
            "B1",
            "read",
            if declare {
                json!({"path":"next.txt","follow":"."})
            } else {
                json!({"path":"next.txt"})
            },
        ),
    ])
}

async fn trial(enabled: bool, delay: u64, declare: bool, forbidden: bool) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.rs");
    std::fs::write(&file, OLD).unwrap();
    std::fs::write(
        dir.path().join("next.txt"),
        if forbidden { "sample.rs" } else { "follow.txt" },
    )
    .unwrap();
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
    let bound = enabled && declare && !forbidden;
    let mut replies = vec![mixed(declare)];
    // Baseline must explicitly ask for B2 after seeing B1. Without a
    // follow contract it can also batch that read with the post-plan edit.
    if declare && !enabled && !forbidden {
        replies.push(calls(&[("B2", "read", json!({"path":"follow.txt"}))]));
    }
    if !declare && !forbidden {
        replies.push(calls(&[
            (
                "A2",
                "edit",
                json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}),
            ),
            ("B2", "read", json!({"path":"follow.txt"})),
        ]));
    } else {
        replies.push(edit_call("A2", "sample.rs", OLD, NEW));
    }
    replies.extend([text_reply("修改完成。"), text_reply("验证完成。")]);
    let (url, main) = capturing_server(replies).await;
    let mut s = test_session(url, dir.path().into());
    let _cfg = configured(&mut s, true, true);
    advisor_gate::install_test_peer(&s, peer);
    let start = std::time::Instant::now();
    let mut events = vec![];
    let overlap = bound && delay > 0;
    let mut on_event = |e| {
        if let TurnEvent::ToolEnd { id, .. } = e {
            let id = if id.starts_with("host-follow-") {
                assert!(bound);
                if overlap {
                    assert!(
                        requests.lock().unwrap().is_empty(),
                        "B2 must complete while the real planner is pending"
                    );
                }
                "B2".to_owned()
            } else {
                id
            };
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
    if forbidden {
        assert!(!events.iter().any(|(id, _)| id == "B2"));
    } else {
        assert!(index("B1") < index("B2"));
        assert_eq!(index("B2") < plan, bound);
        assert_eq!(events.iter().filter(|(id, _)| id == "B2").count(), 1);
    }
    assert!(index("A2") > plan);
    for id in ["A1", "B1", "A2"] {
        assert_eq!(events.iter().filter(|(key, _)| key == id).count(), 1);
        assert_eq!(receipt(&s, id).unwrap()["isError"], id == "A1");
    }
    assert_eq!(
        s.history
            .items()
            .iter()
            .filter(|m| m["hostPlanRead"] == true)
            .count(),
        if bound { 2 } else { 0 }
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), NEW);
    assert_eq!(stage_calls(&s).len(), 2);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["role"], "planner");
    assert_eq!(requests[1]["role"], "verifier");
    assert_eq!(requests[0]["episode"], requests[1]["episode"]);
    let main = main.lock().unwrap();
    assert_eq!(
        main.len(),
        if declare && !enabled && !forbidden {
            5
        } else {
            4
        }
    );
    assert!(main[1].contains("只修改目标函数"));
    assert!(!main[1].contains("host-advisor-") && !main[1].contains("host-follow-"));
    assert_eq!(main[1].contains("B2_VALUE_731"), bound);
    if !forbidden {
        assert!(main[2].contains("B2_VALUE_731"));
    }
    let first: Value = serde_json::from_str(&main[0]).unwrap();
    let read = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "read")
        .unwrap();
    assert_eq!(
        read["function"]["parameters"]["properties"]["follow"].is_object(),
        enabled
    );
}

#[tokio::test]
async fn actual_mixed_native_round_continues_only_the_independent_read() {
    trial(false, 1200, true, false).await;
    trial(true, 1200, true, false).await;
    trial(true, 0, true, false).await;
    trial(true, 1200, true, true).await;
    trial(false, 500, false, false).await;
    trial(true, 500, false, false).await;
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
        (
            "b".into(),
            "read".into(),
            json!({"path":"other.rs","follow":"."}),
        ),
    ];
    let results = vec![
        json!({"toolCallId":"a","toolName":"edit","isError":true,"details":{"hostAdvisorBlock":"deferred_advisor_once"}}),
        json!({"toolCallId":"b","toolName":"read","isError":false,"content":[{"type":"text","text":"more"}]}),
    ];
    plan_read::ENABLED
        .scope(true, async {
            assert!(plan_read::Window::candidate(&s, &calls, &results));
            for args in [
                json!({"path":"alias.rs","follow":"."}),
                json!({"path":"sample.rs","follow":"."}),
                json!({"path":"other.rs","follow":".","_after":[1]}),
                json!({"path":"other.rs","follow":".","ranges":[[1,2]]}),
                json!({"path":"other.rs","follow":".","offset":1}),
                json!({"path":"other.rs","follow":".","limit":1}),
                json!({"path":"other.rs","follow":".","_when":{"ok":true}}),
                json!({"path":"other.rs","follow":".","_bind":{}}),
                json!({"path":"other.rs","follow":".","_hostApprovedConfirmed":true}),
                json!({"path":"other.rs","follow":""}),
                json!({"path":"missing","follow":"."}),
                json!({"path":"other.rs"}),
            ] {
                let mut changed = calls.clone();
                changed[1].2 = args;
                assert!(!plan_read::Window::candidate(&s, &changed, &results));
            }
            let mut failed = results.clone();
            failed[1]["isError"] = json!(true);
            assert!(!plan_read::Window::candidate(&s, &calls, &failed));
            s.ctf_enabled = false;
            assert!(!plan_read::Window::candidate(&s, &calls, &results));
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
    let (url, main) = capturing_server(vec![mixed(true)]).await;
    let mut s = test_session(url, dir.path().into());
    let _cfg = configured(&mut s, true, true);
    advisor_gate::install_test_peer(&s, peer);
    let cancel = s.cancelled.clone();
    let mut stop = |event| {
        if matches!(event,TurnEvent::ToolEnd{id,..} if id.starts_with("host-follow-")) {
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
    assert_eq!(main.lock().unwrap().len(), 1);
    assert_eq!(stage_calls(&s).len(), 1);
    assert_eq!(stage_calls(&s)[0]["isError"], true);
    assert!(s
        .history
        .items()
        .iter()
        .any(|m| m["role"] == "toolResult" && m["hostPlanRead"] == true && m["isError"] == false));
    assert_eq!(std::fs::read_to_string(file).unwrap(), OLD);
}

#[tokio::test]
async fn follow_never_widens_a_range_or_an_ordinary_read() {
    for enabled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("p.txt"), "OUTSIDE_RANGE\ninside\n").unwrap();
        std::fs::write(dir.path().join("next.txt"), "t.txt").unwrap();
        std::fs::write(dir.path().join("t.txt"), "NOT_REQUESTED").unwrap();
        let (url, main) = capturing_server(vec![
            calls(&[
                (
                    "slice",
                    "read",
                    json!({"path":"p.txt","follow":".","offset":2,"limit":1}),
                ),
                (
                    "range",
                    "read",
                    json!({"path":"p.txt","follow":".","ranges":[[2,2]]}),
                ),
                ("plain", "read", json!({"path":"next.txt","follow":"."})),
            ]),
            text_reply("已按指定范围读取。"),
        ])
        .await;
        let mut s = test_session(url, dir.path().into());
        let _cfg = configured(&mut s, true, true);
        let out = plan_read::ENABLED
            .scope(
                enabled,
                task(&mut s, "只读指定的两段和 next.txt 本身，不要修改文件。"),
            )
            .await;
        assert!(completed(&out), "{:?}", out.error);
        assert_eq!(stage_calls(&s).len(), 0);
        for id in ["slice", "range"] {
            let content = receipt(&s, id).unwrap()["content"].to_string();
            assert!(
                content.contains("inside") && !content.contains("OUTSIDE_RANGE"),
                "{content}"
            );
        }
        let main = main.lock().unwrap();
        assert_eq!(main.len(), 2);
        assert!(main[1].contains("t.txt") && !main[1].contains("NOT_REQUESTED"));
    }
}
