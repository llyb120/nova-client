use super::*;

fn receipt(body: &str, rows: Value) -> Value {
    let mut outcome = text_outcome(body, false);
    outcome.details = Some(json!({"exitCode":0,"flowSections":rows}));
    finish("s", "bash", outcome, &mut |_| {})
}

#[tokio::test]
async fn only_linked_inventory_hits_are_followed_once() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    let mut state = State::default();
    begin(&mut state, &mut s, "核对数据来源").await;
    std::fs::write(root.path().join("notes.txt"), "ProductionLimit reference").unwrap();
    invoke(
        &mut state,
        &mut s,
        json!({"action":"call","tool":"read","args":{"path":"notes.txt"}}),
    )
    .await;
    let rows = (0..21)
        .map(|n| {
            let label = if n == 12 {
                "ProductionLimit"
            } else {
                "example"
            };
            std::fs::write(
                root.path().join(format!("entry{n}.txt")),
                format!("{label}\nproof-{n}"),
            )
            .unwrap();
            format!("entry{n}.txt:1:{label}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let call = (
        "s".into(),
        "bash".into(),
        json!({"command":"rg -n 'ProductionLimit|example' ."}),
    );
    for _ in 0..2 {
        state.observe_batch(
            &s,
            std::slice::from_ref(&call),
            &[receipt(&rows, Value::Null)],
        );
        state.advance(&mut s, &mut |_| {}).await;
    }
    let runs: Vec<_> = s
        .history
        .items()
        .iter()
        .filter(|v| v["toolName"] == "flow")
        .collect();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["details"]["calls"], 1);
    assert!(text_content(&runs[0]["content"]).contains("proof-12"));
}

#[tokio::test]
async fn mixed_producers_never_cross_bind_or_reopen_a_covered_range() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    s.shell.as_mut().unwrap().kind = crate::lyra::prompt::ShellKind::PowerShell;
    let mut state = State::default();
    begin(&mut state, &mut s, "核对资料").await;
    for name in ["a", "b", "c"] {
        std::fs::write(
            root.path().join(format!("{name}.txt")),
            format!("item\nproof-{name}"),
        )
        .unwrap();
    }
    let cmd = "Get-Content a.txt; rg -n item b.txt; rg -n item a.txt";
    let call = ("s".into(), "bash".into(), json!({"command":cmd}));
    let a = "item\nc.txt:1:item\n";
    let b = "1:item\n";
    let text = format!("{a}{b}{b}");
    for rows in [
        Value::Null,
        json!([[a.len(), 0], [a.len() + b.len(), 0], [text.len(), 0]]),
    ] {
        state.observe_batch(&s, std::slice::from_ref(&call), &[receipt(&text, rows)]);
        state.advance(&mut s, &mut |_| {}).await;
    }
    let runs: Vec<_> = s
        .history
        .items()
        .iter()
        .filter(|v| v["toolName"] == "flow")
        .collect();
    assert_eq!(runs.len(), 1);
    let result = text_content(&runs[0]["content"]);
    assert!(
        result.contains("proof-b") && !result.contains("proof-a") && !result.contains("proof-c"),
        "{result}"
    );
}

#[tokio::test]
async fn expensive_rounds_only_append_bounded_advice_and_reset_on_steer() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    let mut state = State::default();
    let mut notices = vec![];
    let args = [("s".into(), "bash".into(), json!({"command":"git status"}))];
    for i in 1..=25 {
        s.history
            .record(json!({"role":"assistant","usage":{"output":3000}}));
        let before = s.history.items().to_owned();
        let mut results = [receipt("new result", Value::Null)];
        state.progress.record(&s, &args, &mut results);
        assert_eq!(before, s.history.items());
        if results[0]["content"].as_array().unwrap().len() > 1 {
            notices.push(i);
        }
        if i == 19 {
            state.clear();
        }
    }
    assert_eq!(notices, [6, 12, 25]);
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_runs_once_and_does_not_mask_native_failure() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    let tmp = root.path().join("scratch.txt");
    std::fs::write(&tmp, "tmp").unwrap();
    let mut calls = [
        (
            "check".into(),
            "bash".into(),
            json!({"command":"cmd /c exit 7\nRemove-Item scratch.txt -Force"}),
        ),
        (
            "follow".into(),
            "bash".into(),
            json!({"command":"echo unexpected > unexpected.txt"}),
        ),
    ];
    let (results, _) = State::default()
        .dispatch(&mut s, &mut calls, &mut |_| {})
        .await;
    assert!(!tmp.exists());
    assert_eq!(results[0]["details"]["exitCode"], 7, "{results:?}");
    assert_eq!(results[1]["details"]["flowSkipped"], true);
    assert!(!root.path().join("unexpected.txt").exists());
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_inventory_provider_finishes_without_a_manual_followup() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for (file, text) in [
        ("index.txt", "index-marker"),
        ("report.txt", "second-proof"),
    ] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    for args in [
        &["init", "--quiet"][..],
        &["add", "index.txt", "report.txt"][..],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    for enabled in [false, true, false] {
        let mut s = if enabled {
            learning_session(dir)
        } else {
            super::trace::legacy(dir)
        };
        let (wire,reads)=super::trace::provider(&mut s,"核对资料来源",|raw|{
            let body:Value=serde_json::from_str(raw).unwrap();
            let log=body["messages"].to_string();
            if !log.contains("index-marker"){
                return model_calls(vec![json!({"tool":"bash","args":{"command":"Get-Content index.txt; git ls-files index.txt report*"}})]);
            }
            if !log.contains("second-proof"){
                return model_calls(vec![json!({"tool":"read","args":{"path":"report.txt"}})]);
            }
            text_reply("ok")
        }).await;
        assert_eq!(wire.len(), if enabled { 2 } else { 3 }, "{wire:?}");
        assert_eq!(reads, ["report.txt"]);
        assert!(wire.iter().all(|r| !r.contains("__flow_")));
        let first = s
            .history
            .items()
            .iter()
            .find(|r| r["toolName"] == "bash")
            .unwrap();
        assert_eq!(first["details"]["flowSections"].is_array(), enabled);
    }
}

#[cfg(any(windows, unix))]
#[tokio::test]
async fn lone_active_foreground_command_can_finish_across_normal_yield() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    let cmd = match s.shell.as_ref().unwrap().kind {
        crate::lyra::prompt::ShellKind::PowerShell => {
            "Write-Output progress; Start-Sleep -Seconds 11; Write-Output completed"
        }
        crate::lyra::prompt::ShellKind::Bash => "echo progress; sleep 11; echo completed",
    };
    let mut calls = [(
        "job".into(),
        "bash".into(),
        json!({"command":cmd,"timeout":25}),
    )];
    let (results, _) = State::default()
        .dispatch(&mut s, &mut calls, &mut |_| {})
        .await;
    assert_eq!(results[0]["details"]["exitCode"], 0, "{results:?}");
    assert!(text_content(&results[0]["content"]).contains("completed"));
    assert!(tools::pending_bash_all(&s.session_id).is_empty());
    assert!(powershell::CAPTURE.try_with(|_| ()).is_err());
}

#[tokio::test]
async fn verified_content_in_a_mixed_query_teaches_only_the_read_relation() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c", "d"] {
        std::fs::write(
            root.path().join(format!("{name}.txt")),
            format!("needle\nproof-{name}"),
        )
        .unwrap();
    }
    for (cold, pair, question) in [
        (true, ["a", "b"], "核对前期资料"),
        (false, ["c", "d"], "整理后续数据"),
    ] {
        let mut s = learning_session(root.path());
        s.shell.as_mut().unwrap().kind = crate::lyra::prompt::ShellKind::PowerShell;
        let mut state = State::default();
        assert!(!begin(&mut state, &mut s, question).await);
        let cmd = (
            "s".into(),
            "bash".into(),
            json!({"command":"rg -n needle ."}),
        );
        let text = format!("{}.txt:1:needle\n{}.txt:1:needle", pair[0], pair[1]);
        state.observe_batch(&s, &[cmd], &[receipt(&text, Value::Null)]);
        state.advance(&mut s, &mut |_| {}).await;
        if cold {
            assert!(!s.history.items().iter().any(|m| m["toolName"] == "flow"));
            let cmd = (
                "s".into(),
                "bash".into(),
                json!({"command":"Get-Content a.txt; git status --short"}),
            );
            let text = "needle\nproof-a\n";
            state.observe_batch(
                &s,
                &[cmd],
                &[receipt(text, json!([[text.len(), 0], [text.len(), 0]]))],
            );
            state.advance(&mut s, &mut |_| {}).await;
        }
        let run = s.history.items().last().unwrap();
        assert_eq!(run["details"]["trace"]["replay"], !cold);
        assert_eq!(run["details"]["calls"], if cold { 1 } else { 2 });
        let body = text_content(&run["content"]);
        assert!(body.contains(&format!("proof-{}", pair[1])));
        assert!(!body.contains("proof-a"));
        if cold {
            teach(&mut state, &mut s, "已核对").await;
        }
    }
}

#[tokio::test]
async fn highlighted_matches_are_verified_without_rewriting_receipts() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    s.shell.as_mut().unwrap().kind = crate::lyra::prompt::ShellKind::PowerShell;
    let mut state = State::default();
    begin(&mut state, &mut s, "核对记录").await;
    let cmd = "rg -n marker . | Select-String -Pattern marker";
    for (name, file, suffix, expected) in [
        ("stable", "marker and marker", "", true),
        ("stale", "marker and changed", "", false),
        ("spaces", "marker and marker  ", "  ", true),
        ("trimmed", "marker and marker", "  ", false),
    ] {
        std::fs::write(
            root.path().join(format!("{name}.txt")),
            format!("{file}\nproof"),
        )
        .unwrap();
        let raw = format!("{name}.txt:1:\x1b[7mmarker\x1b[0m and \x1b[7mmarker\x1b[0m{suffix}\r\n");
        let result = receipt(&raw, Value::Null);
        let call = ("s".into(), "bash".into(), json!({"command":cmd}));
        state.observe_batch(&s, &[call], std::slice::from_ref(&result));
        state.advance(&mut s, &mut |_| {}).await;
        assert_eq!(result["content"][0]["text"], raw);
        let run = s.history.items().last().unwrap();
        assert_eq!(run["details"]["trace"]["ok"], expected);
        assert_eq!(text_content(&run["content"]).contains("proof"), expected);
        assert_eq!(body(run)["review"].is_array(), !expected);
    }
}

#[tokio::test]
async fn native_bounded_map_teaches_only_after_every_live_target_was_verified() {
    for (complete, group) in [(false, 1), (true, 1), (true, 2)] {
        let root = tempfile::tempdir().unwrap();
        let mut s = learning_session(root.path());
        let mut state = State::default();
        begin(&mut state, &mut s, "核对记录中的日期").await;
        for name in ["a", "b", "c", "d"] {
            std::fs::write(
                root.path().join(format!("{name}.txt")),
                format!("marker\nproof-{name}"),
            )
            .unwrap();
        }
        let search = (
            "s".into(),
            "bash".into(),
            json!({"command":"rg -n marker ."}),
        );
        let rows = if complete {
            "a.txt:1:marker\nb.txt:1:marker"
        } else {
            "a.txt:1:marker\nb.txt:1:marker\ne.txt:1:marker"
        };
        state.observe_batch(
            &s,
            std::slice::from_ref(&search),
            &[receipt(rows, Value::Null)],
        );
        let mut calls = ["a", "b"].map(|name| {
            (
                name.into(),
                "read".into(),
                json!({"path":format!("{name}.txt"),"offset":1,"limit":2}),
            )
        });
        for chunk in calls.chunks_mut(group) {
            let (results, _) = state.dispatch(&mut s, chunk, &mut |_| {}).await;
            for result in results {
                s.history.record(result);
            }
            state
                .advance(&mut s, &mut |_| panic!("bounded input"))
                .await;
        }
        teach(&mut state, &mut s, "完成核对").await;

        let mut s = learning_session(root.path());
        let mut state = State::default();
        begin(&mut state, &mut s, "汇总全新资料").await;
        state.observe_batch(
            &s,
            &[search],
            &[receipt("c.txt:1:marker\nd.txt:1:marker", Value::Null)],
        );
        state.advance(&mut s, &mut |_| {}).await;
        let result = s.history.items().last().unwrap();
        assert_eq!(result["details"]["trace"]["replay"] == true, complete);
        if complete {
            let text = text_content(&result["content"]);
            assert!(
                text.contains("proof-c") && text.contains("proof-d") && !text.contains("proof-a")
            );
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn native_report_cannot_mask_failure_or_release_a_dependent_command() {
    let root = tempfile::tempdir().unwrap();
    let mut s = learning_session(root.path());
    let mut calls = [
        (
            "check".into(),
            "bash".into(),
            json!({"command":r#"cmd /c exit 7 2>&1 | Select-Object -First 10; echo "EXIT:$LASTEXITCODE""#}),
        ),
        (
            "effect".into(),
            "bash".into(),
            json!({"command":"echo bad > unexpected.txt"}),
        ),
    ];
    let (results, _) = State::default()
        .dispatch(&mut s, &mut calls, &mut |_| {})
        .await;
    assert_eq!(results[0]["details"]["exitCode"], 7, "{results:?}");
    assert!(text_content(&results[0]["content"]).contains("EXIT:7"));
    assert_eq!(results[1]["details"]["flowSkipped"], true);
    assert!(!root.path().join("unexpected.txt").exists());
}
