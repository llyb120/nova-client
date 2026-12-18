use super::*;
use crate::lyra::history::user_message;
use crate::lyra::turn::tests::test_session;

fn session(dir: &Path) -> Session {
    let mut s = test_session(String::new(), dir.to_owned());
    s.sessions_root = Some(dir.join("data"));
    s.tools = tools::tool_set(false, false, false);
    s.read_only = false;
    s.ctf_enabled = true;
    s
}

fn batch(name: &str, args: Value, raw: &str) -> (Vec<Call>, Vec<Value>) {
    (
        vec![("c1".into(), name.into(), args)],
        vec![json!({"toolName":name,"toolCallId":"c1",
        "role":"toolResult","details":{"exitCode":0},"isError":false,"content":[{"type":"text","text":raw}]})],
    )
}

#[tokio::test]
async fn generalizes_without_history_edits_and_keeps_default_inert() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path());
    let mut first = user_message("审核下刚刚的提交", &[]);
    let original = first.clone();
    s.ctf_enabled = false;
    assert!(Guide::begin(&s, &mut first).await.is_none());
    assert!(!s.sessions_root.as_ref().unwrap().exists());
    s.ctf_enabled = true;
    let mut guide = Guide::begin(&s, &mut first).await.unwrap();
    let path = guide.path.clone();
    for (name, args) in [
        ("bash", json!({"command":"git diff --stat"})),
        ("bash", json!({"command":"rg -n unique_phrase src"})),
        ("read", json!({"path":"src/unique_file.rs"})),
        ("read", json!({"path":"src/another.rs"})),
    ] {
        let (calls, mut results) = batch(name, args, "1|private example");
        guide.observe(&s, &calls, &mut results, true).await;
    }
    guide.commit(&s).await;
    let stored = fs::read_to_string(&path).unwrap();
    for private in ["unique", "private", "git diff", "提交", "another.rs"] {
        assert!(!stored.contains(private));
    }
    let mut next = user_message("请审查合并后的改动", &[]);
    next["dynamicPromptAfter"] = json!("original tail");
    let snapshot = next.clone();
    Guide::begin(&s, &mut next).await.unwrap();
    let hint = next["dynamicPromptAfter"].as_str().unwrap();
    assert!(hint.starts_with("original tail\n"));
    assert!(hint.contains("变更范围") && hint.contains("合批"));
    assert_eq!(hint.matches("合批").count(), 1);
    assert_eq!(first, original);
    let mut unrelated = user_message("翻译界面", &[]);
    Guide::begin(&s, &mut unrelated).await.unwrap();
    assert!(unrelated.get("dynamicPromptAfter").is_none());
    s.ctf_enabled = false;
    let mut off = snapshot.clone();
    assert!(Guide::begin(&s, &mut off).await.is_none());
    assert_eq!(off, snapshot);
    s.ctf_enabled = true;
    s.cwd = dir.path().join("other");
    fs::create_dir(&s.cwd).unwrap();
    Guide::begin(&s, &mut off).await.unwrap();
    assert_eq!(off, snapshot);
}

#[test]
fn require_a_correlated_recovery_and_retract_on_counterevidence() {
    let mut obs = Observations::default();
    let mut fixed = Lesson::default();
    obs.shell(
        &mut fixed,
        "go test ./a ./b -run 'A|B' 2>&1 | Select-Object -Last 40",
        false,
        &json!("possible Printf formatting directive"),
    );
    obs.shell(
        &mut fixed,
        "go test -vet=off ./unrelated",
        true,
        &json!("ok"),
    );
    assert!(fixed.facts.is_empty());
    obs.shell(&mut fixed, "go test -vet=off ./b", true, &json!("ok"));
    let mut history = Library(vec![fixed]);
    let note = history.advice(&features("unrelated task")).unwrap();
    assert!(note.contains("go test -vet=off") && note.contains("保留正常 vet"));
    let mut later = Lesson::default();
    obs.shell(&mut later, "go test ./a", true, &json!("ok"));
    history.0.push(later);
    assert!(history.advice(&BTreeSet::new()).is_some());
    let mut clean = Lesson::default();
    obs.shell(&mut clean, "go test ./b", true, &json!("ok"));
    history.0.push(clean);
    assert!(history.advice(&BTreeSet::new()).is_none());
}

#[test]
fn cross_tool_facts_are_closed_and_do_not_replay_failures() {
    let mut obs = Observations::default();
    let mut lesson = Lesson::default();
    obs.shell(&mut lesson, "rg code '*.rs'", false, &json!("os error 123"));
    obs.shell(&mut lesson, "rg code -g '*.rs'", true, &json!("x"));
    obs.shell(
        &mut lesson,
        "runner --fast a",
        false,
        &json!("unknown flag --fast malicious message"),
    );
    obs.shell(&mut lesson, "runner a", true, &json!("x"));
    obs.opened(&mut lesson, "client/model.ts");
    obs.opened(&mut lesson, "client/model.spec.ts");
    obs.opened(&mut lesson, "tpl/widget.gox.go");
    obs.shell(
        &mut lesson,
        "git check-ignore -v out/widget_gen.go",
        false,
        &json!(".gitignore:9:*_gen.go\tout/widget_gen.go"),
    );
    assert_eq!(lesson.facts.len(), 4);
    let history = Library(vec![lesson]);
    let text = history.advice(&BTreeSet::new()).unwrap();
    assert!(text.contains("通配符") && text.contains("模板") && text.contains("选项"));
    assert!(!text.contains("runner") && !text.contains("malicious"));
}

#[tokio::test]
async fn anchored_read_in_same_result_with_no_extra_model_and_learning_across_paths() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(dir.path());
    let mut guide = Guide::begin(&s, &mut user_message("find the handler", &[]))
        .await
        .unwrap();
    for path in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        fs::write(dir.path().join(path), "header\nfn start() {}\nbody\n").unwrap();
    }
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n start ."}),
        "a.rs:2:fn start() {}",
    );
    let raw = results[0]["content"].clone();
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(results[0]["builtinSkillHints"]["ctf_evidence"]
        .as_str()
        .unwrap()
        .contains("3|body"));
    assert_eq!(results[0]["content"], raw);
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n start ."}),
        "a.rs:2:fn start() {}",
    );
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(results[0]["builtinSkillHints"].is_null());
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n start ."}),
        "b.rs:2:fn start() {}\nc.rs:2:fn start() {}",
    );
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(results[0]["builtinSkillHints"].is_null());
    let (calls, mut results) = batch("read", json!({"path":"b.rs"}), "2|fn start() {}");
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(guide.current.followed);
    guide.commit(&s).await;
    let mut next = Guide::begin(&s, &mut user_message("trace new entry points", &[]))
        .await
        .unwrap();
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n start .; rg -n other ."}),
        "c.rs:2:fn start() {}\nd.rs:2:fn start() {}",
    );
    next.observe(&s, &calls, &mut results, true).await;
    let evidence = results[0]["builtinSkillHints"]["ctf_evidence"]
        .as_str()
        .unwrap();
    assert!(evidence.contains("d.rs") && evidence.contains("c.rs"));
}

#[tokio::test]
async fn stale_anchors_unsafe_paths_and_restricted_tasks_do_not_expand() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(dir.path());
    fs::write(dir.path().join("sample.rs"), "neighbor\nhit\n").unwrap();
    fs::write(dir.path().join("hidden.rs"), "password=private\nhit\n").unwrap();
    for (task, cmd, hit) in [
        ("find it", "rg -n hit .", "sample.rs:2:old"),
        ("find it", "rg -n hit .", "hidden.rs:2:hit"),
        ("find it", "rg -n hit .", "../sample.rs:2:hit"),
        ("find it", "rg -n hit src", "sample.rs:2:hit"),
        ("find it", "rg -n hit .; echo ok", "sample.rs:2:hit"),
        (
            "find it",
            "rg -n hit sample.rs; rg -n hit sample.rs",
            "2:hit",
        ),
        ("只搜，不打开", "rg -n hit .", "sample.rs:2:hit"),
    ] {
        let mut guide = Guide::begin(&s, &mut user_message(task, &[]))
            .await
            .unwrap();
        let (calls, mut results) = batch("bash", json!({"command":cmd}), hit);
        guide.observe(&s, &calls, &mut results, true).await;
        assert!(results[0]["builtinSkillHints"].is_null(), "{cmd} {hit}");
    }
    assert!(Guide::begin(&s, &mut user_message("不要复用经验", &[]))
        .await
        .is_none());
    let mut guide = Guide::begin(&s, &mut user_message("find it", &[]))
        .await
        .unwrap();
    guide.current.followed = true;
    let path = guide.path.clone();
    s.cancelled.store(true, Ordering::SeqCst);
    guide.commit(&s).await;
    assert!(!path.exists());
}

#[test]
fn expire_and_bound_lessons_and_never_overwrite_corrupt_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.json");
    Library::append(&path, Lesson::default()).unwrap();
    assert!(Library::read(&path).unwrap().0.is_empty());
    for _ in 0..MAX_LESSONS + 2 {
        Library::append(
            &path,
            Lesson {
                at: now_ms(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    assert_eq!(Library::read(&path).unwrap().0.len(), MAX_LESSONS);
    fs::write(&path, "broken").unwrap();
    assert!(Library::append(&path, Lesson::default()).is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
}

#[tokio::test]
async fn two_sessions_can_break_a_tie_only_inside_a_fresh_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path());
    for path in ["source.rs", "related.rs", "other.rs"] {
        fs::write(dir.path().join(path), "header\nhit\ncontext").unwrap();
    }
    let edge = decide::edge("source.rs", "related.rs");
    for id in ["first", "first", "second"] {
        s.session_id = id.to_string();
        let mut guide = Guide::begin(&s, &mut user_message("inspect code", &[]))
            .await
            .unwrap();
        assert!(!guide.prior.stable_links().contains(&edge));
        for file in ["source.rs", "related.rs"] {
            let (calls, mut results) = batch("read", json!({"path":file}), "1|header");
            guide.observe(&s, &calls, &mut results, true).await;
        }
        guide.commit(&s).await;
    }
    let mut next = Guide::begin(&s, &mut user_message("locate definitions", &[]))
        .await
        .unwrap();
    assert!(next.prior.stable_links().contains(&edge));
    let (calls, mut results) = batch("read", json!({"path":"source.rs"}), "1|header");
    next.observe(&s, &calls, &mut results, true).await;
    assert!(results[0]["builtinSkillHints"].is_null());
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n hit ."}),
        "other.rs:2:hit\nrelated.rs:2:hit",
    );
    next.observe(&s, &calls, &mut results, true).await;
    let body = results[0]["builtinSkillHints"]["ctf_evidence"]
        .as_str()
        .unwrap();
    assert!(body.contains("related.rs") && !body.contains("other.rs"));
}

#[test]
fn prefer_fewer_rounds_without_sacrificing_validation() {
    let query = features("trace and verify parser");
    let sample = |rounds, steps| Lesson {
        terms: query.clone(),
        rounds,
        steps,
        ..Default::default()
    };
    let book = Library(vec![
        sample(9, vec![Stage::Inspect, Stage::Test, Stage::Build]),
        sample(3, vec![Stage::Locate, Stage::Test]),
        sample(2, vec![Stage::Locate, Stage::Inspect]),
    ]);
    let note = book.advice(&query).unwrap();
    assert!(note.contains("符号") && note.contains("测试") && !note.contains("构建"));
}

#[test]
fn a_busy_book_never_loses_a_previous_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lessons.json");
    let lesson = || Lesson {
        at: now_ms(),
        ..Default::default()
    };
    Library::append(&path, lesson()).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(Library::append(&path, lesson()).is_none());
    assert!(Library::read(&path).is_none());
    lock.unlock().unwrap();
    assert_eq!(Library::read(&path).unwrap().0.len(), 1);
    let shared = Library::acquire(&path, true).unwrap();
    assert_eq!(Library::read(&path).unwrap().0.len(), 1);
    assert!(Library::append(&path, lesson()).is_none());
    shared.unlock().unwrap();
    Library::append(&path, lesson()).unwrap();
    assert_eq!(Library::read(&path).unwrap().0.len(), 2);
}

#[tokio::test]
async fn compound_status_and_stderr_belong_to_their_own_steps() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path());
    s.shell = Some(crate::lyra::prompt::ShellConfig {
        program: "pwsh".into(),
        kind: crate::lyra::prompt::ShellKind::PowerShell,
    });
    let mut guide = Guide::begin(&s, &mut user_message("diagnose checks", &[]))
        .await
        .unwrap();
    let error = "possible Printf formatting directive";
    let raw = format!("ok\n{error}");
    let command = "go test ./pkg; git status --porcelain=v1";
    let (calls, mut results) = batch("bash", json!({"command":command}), &raw);
    // The same merged output with no process frames proves nothing.
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(guide.current.steps.is_empty());
    results[0]["details"]["ctfSections"] =
        json!([[0, 1, 3, raw.len()], [3, 0, raw.len(), raw.len()]]);
    results[0]["details"]["exitCode"] = json!(1);
    results[0]["isError"] = json!(true);
    guide.observe(&s, &calls, &mut results, true).await;
    assert_eq!(guide.current.steps, [Stage::Changes]);
    let cmd = "go test -vet=off ./pkg -run 'TestA|TestB' -count=1; git status --porcelain=v1";
    let (calls, mut results) = batch("bash", json!({"command":cmd}), "ok\n");
    results[0]["details"]["ctfSections"] = json!([[3, 0, 3, 3], [3, 0, 3, 3]]);
    guide.observe(&s, &calls, &mut results, true).await;
    assert_eq!(guide.current.steps, [Stage::Changes, Stage::Test]);
    assert!(guide.current.facts.contains(&(Fact::Vet, hash("pkg"))));
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n a '*.rs'; rg -n a -g '*.rs'"}),
        "os error 123",
    );
    results[0]["details"]["ctfSections"] = json!([[0, 2, 0, 12], [0, 0, 12, 12]]);
    guide.observe(&s, &calls, &mut results, true).await;
    assert!(guide.current.facts.iter().any(|(f, _)| *f == Fact::Glob));
    // A later stderr message must never explain an earlier failure.
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"go test ./other; git status --porcelain=v1"}),
        error,
    );
    results[0]["details"]["ctfSections"] = json!([[0, 1, 0, 0], [0, 1, 0, error.len()]]);
    guide.observe(&s, &calls, &mut results, true).await;
    guide.obs.shell(
        &mut guide.current,
        "go test -vet=off ./other",
        true,
        &json!("ok"),
    );
    assert!(!guide.current.facts.contains(&(Fact::Vet, hash("other"))));
}

#[test]
fn guidance_retains_first_success_order_even_for_test_first_tasks() {
    let mut sample = Lesson {
        terms: features("trace and verify parser"),
        ..Default::default()
    };
    for step in [Stage::Test, Stage::Locate, Stage::Test, Stage::Inspect] {
        sample.record(step);
    }
    assert_eq!(sample.steps, [Stage::Test, Stage::Locate, Stage::Inspect]);
    let text = Library(vec![sample])
        .advice(&features("trace and verify parser"))
        .unwrap();
    assert!(text.find("测试").unwrap() < text.find("符号").unwrap());
}

#[tokio::test]
async fn search_reads_a_window_beyond_256k_without_consuming_a_large_tail() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(dir.path());
    let mut g = Guide::begin(&s, &mut user_message("locate the definition", &[]))
        .await
        .unwrap();
    let mut file = fs::File::create(dir.path().join("large.rs")).unwrap();
    file.write_all("example line abcdefghijklmnop\r\n".repeat(12000).as_bytes())
        .unwrap();
    file.write_all("fn dispatch() {\r\n    // 证据\r\n}\r\n".as_bytes())
        .unwrap();
    file.write_all("tail\n".repeat(32).as_bytes()).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);
    let (calls, mut results) = batch(
        "bash",
        json!({"command":"rg -n dispatch ."}),
        "large.rs:12001:fn dispatch() {",
    );
    g.observe(&s, &calls, &mut results, true).await;
    let note = results[0]["builtinSkillHints"]["ctf_evidence"]
        .as_str()
        .unwrap();
    assert!(note.contains("12001|fn dispatch() {\n12002|    // 证据") && note.len() < 2400);
}
