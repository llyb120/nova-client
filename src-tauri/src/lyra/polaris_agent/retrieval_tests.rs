use super::*;
use std::fs;

fn whole(file: &str) -> Selection {
    Selection { file: file.into(), full: true, ..Default::default() }
}

#[test]
fn call_hints_use_real_imports_and_ignore_quoted_commented_and_ambiguous_calls() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("checkout.ts"), r#"import { submitOrder as send } from './orders';
export function checkout() {
    // fakeCall()
    console.log("fakeCall()");
    other.fakeCall();
    send();
}
function fakeCall() {}
"#).unwrap();
    fs::write(dir.path().join("orders.ts"), "export function submitOrder() { return 1; }\n").unwrap();
    fs::write(dir.path().join("other.ts"), "export function submitOrder() { return 2; }\n").unwrap();
    let files = ["checkout.ts".into(), "orders.ts".into(), "other.ts".into()];
    let ws = Workspace::open(dir.path(), None, &files).unwrap();
    let brief = ws.briefing("分析 checkout 入口及调用链", &[]);
    let row = brief.text.lines().find(|s| s.starts_with("[#") && s.contains("checkout.ts:2-")).unwrap();
    assert!(row.contains("→ submitOrder") && !row.contains("fakeCall"), "{row}");
}

#[test]
fn prefer_late_bodies_and_keep_explicit_ranges_and_long_direct_callees() {
    let dir = tempfile::tempdir().unwrap();
    let src = format!("// HEADER\n{}pub fn route() {{ persist(); }}\nfn persist() {{\n{}    finish_write();\n}}\n",
        "// unrelated\n".repeat(400), "    prepare();\n".repeat(90));
    fs::write(dir.path().join("storage.rs"), src).unwrap();
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let chain = ws.focus_sources("分析 storage 入口及调用链", vec![whole("storage.rs")], false);
    let result = ws.assemble(&chain, &[], true).unwrap().text;
    assert!(result.contains("fn route()") && result.contains("finish_write();"));
    assert!(!result.contains("// HEADER"));
    let first = Selection { file: "storage.rs".into(), start: Some(1), end: Some(2), ..Default::default() };
    let precise = ws.focus_sources("查看头两行", vec![first], false);
    let text = ws.assemble(&precise, &[], true).unwrap().text;
    assert!(text.contains("// HEADER") && !text.contains("persist"));
    let one = Selection { file: "storage.rs".into(), symbols: vec!["route".into()], ..Default::default() };
    assert!(ws.assemble(&[one], &[], true).unwrap().text.contains("finish_write();"));
}

#[test]
fn python_file_fallback_finds_a_late_entry() {
    let dir = tempfile::tempdir().unwrap();
    let src = format!("{}def submit():\n    return deliver()\ndef deliver():\n    return 42\n",
        "# preamble\n".repeat(400));
    fs::write(dir.path().join("orders.py"), src).unwrap();
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let focus = ws.focus_sources("分析 orders 的实现", vec![whole("orders.py")], false);
    let text = ws.assemble(&focus, &[], true).unwrap().text;
    assert!(text.contains("def submit()") && text.contains("return 42"));
}

// Replay the two selector patterns against real source. Neither query supplies function names.
#[test]
fn lyra_architecture_returns_implementations_from_whole_files_and_bulk_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lyra");
    let dest = dir.path().join("src/lyra");
    fs::create_dir_all(&dest).unwrap();
    let files = ["mod", "runtime", "turn", "session", "config", "provider", "tools", "context",
        "history", "memory", "route", "bridge", "mcp", "local_provider", "codebuddy_provider"];
    let paths = files.iter().map(|f| {
        let name = format!("{f}.rs");
        fs::copy(source.join(&name), dest.join(&name)).unwrap();
        format!("src/lyra/{name}")
    }).collect::<Vec<_>>();
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let task = "分析 Lyra 整体架构、入口、调度、provider 和工具调用的主链路";
    let brief = ws.briefing(task, &[]);
    assert!(brief.text.contains("run_turn_inner"), "{}", brief.text);
    for prefixes in [false, true] {
        let selections = paths.iter().map(|p| {
            if prefixes {
                Selection { file: p.clone(), start: Some(1), end: Some(250), ..Default::default() }
            } else { whole(p) }
        }).collect();
        let focus = ws.focus_sources(task, selections, false);
        let result = ws.assemble(&focus, &[], true).unwrap();
        for needle in ["fn run_turn_inner", "fn run_tools_with_speculative", "fn stream_chat(",
            "fn execute_inner", "fn handle_prompt("] {
            assert!(result.text.contains(needle), "prefixes={prefixes} missing {needle}\n{}",
                result.text.lines().take(34).collect::<Vec<_>>().join("\n"));
        }
    }
}

#[tokio::test]
async fn bulk_headers_cannot_evict_a_called_implementation_from_the_response() {
    let (url, bodies) = crate::lyra::turn::tests::capturing_server(vec![
        crate::lyra::turn::tests::text_reply(
            r#"{"select":["orders.ts:1-250","billing.ts:1-250","storage.ts:1-250"],"done":true}"#
        )
    ]).await;
    let (dir, model, http) = super::tests::polaris_fixture(&url, false);
    let header = format!("// {}\n", "x".repeat(430)).repeat(380);
    for (name, body) in [
        ("orders", "import { pay } from './billing';\nexport function submit() { return pay(); }"),
        ("billing", "import { put } from './storage';\nexport function pay() { return put(); }"),
        ("storage", "export function put() { return persist(); }\nfunction persist() { return 37; }"),
    ] {
        fs::write(dir.path().join(format!("{name}.ts")), format!("{header}{body}\n")).unwrap();
    }
    let args = json!({"task": "分析 orders、billing、storage 的完整调用链"});
    let output = run(dir.path(), &args, &model, &http, &Arc::new(AtomicBool::new(false))).await.unwrap();
    for body in ["return pay();", "return put();", "return persist();", "return 37;"] {
        assert!(output.contains(body), "missing {body}");
    }
    assert_eq!(bodies.lock().unwrap().len(), 1);
    assert!(output.len() < 225 * 1024, "{}", output.len());
}
