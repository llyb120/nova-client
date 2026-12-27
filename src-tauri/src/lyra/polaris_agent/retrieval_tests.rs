use super::*;
use std::fs;

fn whole(file: &str) -> Selection {
    Selection {
        file: file.into(),
        full: true,
        ..Default::default()
    }
}

fn put(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn private_error_hit_beats_six_dispatchers_and_survives_a_whole_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut src = String::from("export const LIMIT = 3;\n");
    let mut calls = String::new();
    for m in 0..6 {
        let mut names = Vec::new();
        let mut defs = String::new();
        for n in 0..4 {
            let name = format!("work_{m}_{n}");
            names.push(name.clone());
            calls.push_str(&format!("{name}();"));
            defs.push_str(&format!("export function {name}() {{}}\n"));
        }
        put(dir.path(), &format!("part{m}.ts"), &defs);
        src.push_str(&format!("import {{ {} }} from './part{m}';\n", names.join(", ")));
    }
    for n in 0..6 {
        src.push_str(&format!("export function dispatch_{n}() {{ {calls} }}\n"));
    }
    src.push_str(&"// padding\n".repeat(400));
    src.push_str("function parse_retry_budget() { throw Error('quota exceeded'); }\n");
    put(dir.path(), "worker.ts", &src);
    let files = (0..6).map(|n| format!("part{n}.ts")).collect::<Vec<_>>();
    let ws = Workspace::open(dir.path(), None, &files).unwrap();
    let brief = ws.briefing("排查 retry 调用链失败", &["quota exceeded".into()]);
    assert_eq!(brief.candidates[0].symbols, ["parse_retry_budget"]);
    let brief = ws.briefing("查找报错 “quota exceeded” 的来源", &[]);
    let result = ws
        .assemble_focused(&[whole("worker.ts")], &[], &brief.evidence)
        .unwrap()
        .text;
    assert!(result.contains("quota exceeded") && result.contains("const LIMIT"));
    assert!(!result.contains("dispatch_5"));
}

#[test]
fn paths_get_slots_and_an_oversize_file_does_not_stop_search() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "huge.rs", &" ".repeat(1100 * 1024));
    for n in 0..18 {
        put(
            dir.path(),
            &format!("hit{n}.rs"),
            &format!("fn noise_{n}() {{ /* clue_{n} */ }}\n"),
        );
    }
    put(dir.path(), "inventory.rs", "pub fn choose_stock() {}\n");
    let ws = Workspace::open(dir.path(), None, &["huge.rs".into()]).unwrap();
    let brief = ws.briefing(
        "检查 inventory",
        &["clue_".into(), "noise_".into(), "clue_1".into()],
    );
    assert!(brief.candidates.iter().any(|s| s.file == "inventory.rs"));
}

#[test]
fn slash_separates_names_and_test_attributes_do_not_leak() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "entry.rs",
        r##"#[test]
fn unit_only() {}
fn foo_bar() {}
// #[test]
fn baz_qux() { log("#[test]"); }
#[cfg(test)]
mod tests {
    fn helper_only() {}
}
"##,
    );
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let brief = ws.briefing("比较 foo_bar/baz_qux", &[]);
    assert_eq!(brief.related.len(), 2, "{}", brief.text);
    assert!(!brief
        .candidates
        .iter()
        .any(|s| s.symbols.iter().any(|v| v.ends_with("_only"))));
}

#[test]
fn wrapper_can_deliver_a_body_larger_than_the_dependency_pool() {
    let dir = tempfile::tempdir().unwrap();
    let src = include_str!("../turn.rs");
    put(dir.path(), "turn.rs", src);
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let sel = Selection {
        file: "turn.rs".into(),
        symbols: vec!["run_turn".into()],
        ..Default::default()
    };
    let text = ws.assemble(&[sel], &[], true).unwrap().text;
    let start = src.find("fn run_turn_inner").unwrap();
    let end = src[start..].find("\n}").unwrap() + start + 2;
    assert!(text.contains(&src[start..end].replace("\r\n", "\n")));
}

#[test]
fn call_hints_respect_owners_aliases_and_module_paths() {
    let dir = tempfile::tempdir().unwrap();
    let files=[
        ("src/lib.rs", "use crate::api::{other, nested::{load as read_it, save}};\nimpl One {\n fn entry(&self) { self.work(); read_it(); api::send(); }\n fn work(&self) {}\n}\nimpl Two {\n fn work(&self) {}\n}\n"),
        ("src/api.rs","pub fn send() {}\n"),
        ("src/api/nested.rs","pub fn load() {}\n"),
        ("src/ui.tsx","import { Card } from '@/Card';\nclass Screen {\n render() { this.draw(); other.fake(); return <Card />; }\n draw() {}\n}\nfunction fake() {}\n"),
        ("src/Card.tsx","export function Card() { return null; }\n"),
        ("app.py","from .delivery import deliver as ship\ndef checkout():\n    return ship()\n"),
        ("delivery.py","def deliver():\n    return 42\n"),
        ("go.mod","module example.com/shop\n"),
        ("main.go","package main\nimport store \"example.com/shop/dao\"\nfunc Start() { store.Fetch() }\n"),
        ("dao/store.go","package dao\nfunc Fetch() {}\n"),
    ];
    for (path, src) in files {
        put(dir.path(), path, src);
    }
    let ws = Workspace::open(dir.path(), None, &files.map(|(f, _)| f.into())).unwrap();
    let brief = ws.briefing("分析入口及调用链", &[]);
    for (name, want) in [
        ("fn entry(", &["work", "load", "send"][..]),
        ("render()", &["draw", "Card"]),
        ("checkout()", &["deliver"]),
        ("Start()", &["Fetch"]),
    ] {
        let row = brief
            .text
            .lines()
            .find(|s| s.starts_with("[#") && s.contains(name))
            .unwrap();
        let hint = row.split_once('→').unwrap_or((row, "")).1;
        assert!(
            want.iter().all(|n| hint.contains(n)) && !hint.contains("fake"),
            "{row}"
        );
    }
}

#[test]
fn explicit_prefix_is_preserved_and_large_indirect_or_unrelated_helpers_stay_out() {
    let dir = tempfile::tempdir().unwrap();
    let src = format!(
        "// PREFIX\n{}pub fn submit() {{ persist(); let _callback = inspect; enormous(); }}\n\
        fn persist() {{\n{}    commit_write();\n}}\n\
        fn inspect() {{\n{}    callback_only();\n}}\n\
        fn enormous() {{\n{}    unrelated_tail();\n}}\n",
        "// noise\n".repeat(400),
        "    step();\n".repeat(100),
        "    step();\n".repeat(120),
        "    step();\n".repeat(1700)
    );
    put(dir.path(), "store.rs", &src);
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let brief = ws.briefing("分析 store 入口", &[]);
    let sel = Selection {
        file: "store.rs".into(),
        start: Some(1),
        end: Some(250),
        ..Default::default()
    };
    let result = ws.assemble_focused(&[sel], &[], &brief.evidence).unwrap().text;
    assert!(result.contains("// PREFIX") && !result.contains("fn submit"));
    let sel = Selection {
        file: "store.rs".into(),
        symbols: vec!["submit".into()],
        ..Default::default()
    };
    let result = ws.assemble_focused(&[sel], &[], &brief.evidence).unwrap().text;
    assert!(result.contains("commit_write();"));
    assert!(!result.contains("callback_only();") && !result.contains("unrelated_tail();"));
}

#[test]
fn huge_symbol_still_returns_the_literal_site_and_bulk_headers_cannot_evict_it() {
    let dir = tempfile::tempdir().unwrap();
    let header = format!("// {}\n", "x".repeat(460)).repeat(380);
    for f in ["left.rs", "right.rs"] {
        put(dir.path(), f, &header);
    }
    let big = format!(
        "fn internal() {{\n{}    panic!(\"invalid ticket\");\n}}\n",
        "    prepare();\n".repeat(18000)
    );
    put(dir.path(), "late.rs", &big);
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let brief = ws.briefing("定位 “invalid ticket”", &[]);
    let mut sels = ["left.rs", "right.rs"]
        .map(|file| Selection {
            file: file.into(),
            start: Some(1),
            end: Some(250),
            ..Default::default()
        })
        .to_vec();
    sels.push(whole("late.rs"));
    let text = ws.assemble_focused(&sels, &[], &brief.evidence).unwrap().text;
    assert!(text.contains("invalid ticket") && text.contains("补选正文"));
    assert!(text.len() < 225 * 1024);
}

#[test]
fn overview_uses_paths_as_topics_but_respects_explicit_literals() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "src/billing/server.rs",
        r#"pub fn client() {}
fn emit() {}
fn store() {}
fn route() { emit(); store(); }
fn check() { panic!("denied"); }
"#,
    );
    let repeated = (0..8)
        .map(|i| format!("fn note_{i}() {{ /* billing */ }}\n"))
        .collect::<String>();
    put(dir.path(), "other.rs", &repeated);
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let task = "梳理 D:/work/demo-client 的 billing 整体架构";
    let overview = ws.briefing(task, &[]);
    assert_eq!(overview.candidates[0].symbols, ["route"], "{}", overview.text);
    let precise = ws.briefing(task, &["denied".into()]);
    assert_eq!(precise.candidates[0].symbols, ["check"], "{}", precise.text);
    assert!(precise.text.split_once("## 可直接选择").unwrap().1.len() <= 4800);
}

// Replay the two selector patterns against real source. Neither query supplies function names.
#[test]
fn lyra_architecture_returns_implementations_from_whole_files_and_bulk_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lyra");
    let dest = dir.path().join("src/lyra");
    fs::create_dir_all(&dest).unwrap();
    let files = [
        "mod",
        "runtime",
        "turn",
        "session",
        "config",
        "provider",
        "tools",
        "context",
        "history",
        "memory",
        "route",
        "bridge",
        "mcp",
        "local_provider",
        "codebuddy_provider",
    ];
    let paths = files
        .iter()
        .map(|f| {
            let name = format!("{f}.rs");
            fs::copy(source.join(&name), dest.join(&name)).unwrap();
            format!("src/lyra/{name}")
        })
        .collect::<Vec<_>>();
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let task = "分析 Lyra 整体架构、入口、调度、provider 和工具调用的主链路";
    let brief = ws.briefing(task, &[]);
    assert!(brief.text.contains("run_turn_inner"), "{}", brief.text);
    for prefixes in [false, true] {
        let selections: Vec<Selection> = paths
            .iter()
            .map(|p| {
                if prefixes {
                    Selection {
                        file: p.clone(),
                        start: Some(1),
                        end: Some(250),
                        ..Default::default()
                    }
                } else {
                    whole(p)
                }
            })
            .collect();
        let result = ws.assemble_focused(&selections, &[], &brief.evidence).unwrap();
        for needle in [
            "fn run_turn_inner",
            "fn run_tools_with_speculative",
            "fn stream_chat(",
            "fn execute_inner",
            "fn handle_prompt(",
        ] {
            assert!(
                result.text.contains(needle),
                "prefixes={prefixes} missing {needle}\n{}",
                result.text.lines().take(34).collect::<Vec<_>>().join("\n")
            );
        }
    }
}

// Same package and same-stem mutually exclusive platform helpers. The model
// selects the entry once; the host must return all six required source lines
// in the first assembly and never substitute the other target's body.
fn go_platform_pair() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let fixture: Value = serde_json::from_str(include_str!("../../../../scripts/fixtures/polaris-go-platform.json")).unwrap();
    for (file, source) in fixture.as_object().unwrap() {
        put(dir.path(), file, source.as_str().unwrap());
    }
    dir
}

fn go_platform_entry() -> Selection {
    Selection { file: "svc/entry.go".into(), symbols: vec!["StartEntry".into()], ..Default::default() }
}

fn go_platform_assembly(target: &str, compact: bool) {
    let dir = go_platform_pair();
    let ws = Workspace::open(dir.path(), None, &["svc/entry.go".into()]).unwrap();
    let task = format!("分析 svc/entry.go 的 StartEntry 调用链，仅目标 GOOS={target} GOARCH=amd64 CGO_ENABLED=0");
    let brief_start = Instant::now();
    let brief = (!compact).then(|| ws.briefing(&task, &[]));
    let brief_ms = brief.as_ref().map_or(0, |_| brief_start.elapsed().as_millis());
    let assemble_start = Instant::now();
    let output = if let Some(brief) = brief {
        ws.assemble_focused(&[go_platform_entry()], &[], &brief.evidence)
    } else {
        ws.assemble_compact(&[go_platform_entry()], &[], CompactAssembleOptions {
            task: &task, max_total_bytes: 9 * 1024, want_tests: false,
        })
    }.unwrap();
    let active = if target == "windows" { "WINDOWS_ONLY_861" } else { "LINUX_ONLY_962" };
    let inactive = if target == "windows" { "LINUX_ONLY_962" } else { "WINDOWS_ONLY_861" };
    let entry = ["func StartEntry() string {", "    return selectNativeLabel()", "}"];
    let return_line = format!("    return \"{active}\"");
    let helper = ["func selectNativeLabel() string {", return_line.as_str(), "}"];
    let exact = |line: &str, n: usize| {
        if compact { output.text.contains(&format!("{n}|{line}")) }
        else { output.text.lines().any(|l| l == line) }
    };
    let entry_ok = if compact { entry.iter().enumerate().all(|(i, line)| exact(line, i + 3)) }
        else { output.text.contains(&entry.join("\n")) };
    let helper_ok = if compact { helper.iter().enumerate().all(|(i, line)| exact(line, i + 5)) }
        else { output.text.contains(&helper.join("\n")) };
    eprintln!("GO_PLATFORM_PAIR target={target} compact={compact} entry_lines={} helper_lines={} wrong={} files={} brief_ms={brief_ms} assemble_ms={} fixed_selections=1 model_requests=0",
        if entry_ok { 3 } else { 0 }, if helper_ok { 3 } else { 0 },
        output.text.contains(inactive), output.file_count, assemble_start.elapsed().as_millis());
    assert!(entry_ok && helper_ok, "missing exact first-assembly body: {}", output.text);
    assert!(output.text.contains(&format!("entry_{target}.go")), "wrong source: {}", output.text);
    assert!(!output.text.contains(inactive), "inactive target leaked: {}", output.text);
    assert_eq!(output.text.matches(entry[0]).count(), 1);
    assert_eq!(output.text.matches(helper[0]).count(), 1);
    assert_eq!(output.file_count, 2, "{}", output.text);
}

#[test]
fn go_platform_pair_windows_focused_first_assembly() { go_platform_assembly("windows", false); }
#[test]
fn go_platform_pair_linux_focused_first_assembly() { go_platform_assembly("linux", false); }
#[test]
fn go_platform_pair_windows_compact_first_assembly() { go_platform_assembly("windows", true); }
#[test]
fn go_platform_pair_linux_compact_first_assembly() { go_platform_assembly("linux", true); }

#[test]
fn go_platform_pair_unknown_never_guesses_and_explicit_comparison_keeps_both() {
    let dir = go_platform_pair();
    let ws = Workspace::open(dir.path(), None, &["svc/entry.go".into()]).unwrap();
    for compact in [false, true] {
        let run = |task: &str, select: &[Selection]| {
            if compact {
                ws.assemble_compact(select, &[], CompactAssembleOptions {
                    task, max_total_bytes: 9 * 1024, want_tests: false,
                })
            } else {
                let brief = ws.briefing(task, &[]);
                ws.assemble_focused(select, &[], &brief.evidence)
            }.unwrap()
        };
        let unknown = run("分析 svc/entry.go 的 StartEntry 调用链，目标平台未知", &[go_platform_entry()]);
        assert!(unknown.text.contains("func StartEntry()"));
        assert!(!unknown.text.contains("WINDOWS_ONLY_861") && !unknown.text.contains("LINUX_ONLY_962"), "do not guess: {}", unknown.text);
        let select = [go_platform_entry(),
            Selection { file: "svc/entry_windows.go".into(), symbols: vec!["selectNativeLabel".into()], ..Default::default() },
            Selection { file: "svc/entry_linux.go".into(), symbols: vec!["selectNativeLabel".into()], ..Default::default() }];
        let comparison = run("比较 GOOS=windows 与 GOOS=linux 两个实现", &select);
        assert_eq!(comparison.text.matches("WINDOWS_ONLY_861").count(), 1);
        assert_eq!(comparison.text.matches("LINUX_ONLY_962").count(), 1);
        assert_eq!(comparison.file_count, 3);
    }
}

fn go_platform_variant_assembly(dir: &Path, task: &str, compact: bool, select: &[Selection]) -> String {
    let ws = Workspace::open(dir, None, &["svc/entry.go".into()]).unwrap();
    if compact {
        ws.assemble_compact(select, &[], CompactAssembleOptions {
            task, max_total_bytes: 9 * 1024, want_tests: false,
        })
    } else {
        let brief = ws.briefing(task, &[]);
        ws.assemble_focused(select, &[], &brief.evidence)
    }.unwrap().text
}

#[test]
fn go_platform_pair_unknown_constraints_never_pick_an_implementation() {
    // The Windows filename alone cannot prove a custom tag, architecture,
    // compound expression, or implicit cgo requirement is satisfied.
    for (file, header, extra, task) in [
        ("entry_windows.go", "//go:build windows && custom_feature\n\n", "", "GOOS=windows GOARCH=amd64"),
        ("entry_windows.go", "//go:build windows || custom_feature\n\n", "", "GOOS=windows GOARCH=amd64"),
        ("entry_windows.go", "// +build windows\n\n", "", "GOOS=windows GOARCH=amd64"),
        ("entry_windows_amd64.go", "//go:build windows\n\n", "", "GOOS=windows"),
        ("entry_windows.go", "//go:build windows\n\n", "import \"C\"\n", "GOOS=windows GOARCH=amd64 CGO_ENABLED=0"),
        ("entry_windows.go", "//go:build windows\n\n", "", "GOOS=windows GOARCH=amd64 -tags=custom_feature"),
    ] {
        let dir = go_platform_pair();
        let path = dir.path().join("svc/entry_windows.go");
        fs::remove_file(path).unwrap();
        put(dir.path(), &format!("svc/{file}"), &format!(
            "{header}package svc\n{extra}\nfunc selectNativeLabel() string {{\n    return \"WINDOWS_ONLY_861\"\n}}\n"
        ));
        for compact in [false, true] {
            let out = go_platform_variant_assembly(dir.path(), task, compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()"), "{out}");
            assert!(!out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "{task}: {out}");
        }
    }
    // Explicit architecture makes the same filename decidable.
    let dir = go_platform_pair();
    fs::rename(dir.path().join("svc/entry_windows.go"), dir.path().join("svc/entry_windows_amd64.go")).unwrap();
    for compact in [false, true] {
        let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64", compact, &[go_platform_entry()]);
        assert!(out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "{out}");
    }
}

#[test]
fn go_platform_pair_no_false_unique_from_fake_header_or_conflicting_target() {
    let dir = go_platform_pair();
    // This is an ordinary leading block comment, not an actual build tag.
    // It leaves another active same-name definition; the host cannot guess.
    put(dir.path(), "svc/entry_extra.go", "/*\n//go:build linux\n*/\npackage svc\n\nfunc selectNativeLabel() string {\n    return \"EXTRA_ACTIVE_725\"\n}\n");
    for compact in [false, true] {
        for task in ["GOOS=windows GOARCH=amd64", "比较 GOOS=windows 与 GOOS=linux"] {
            let out = go_platform_variant_assembly(dir.path(), task, compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()"), "{out}");
            for wrong in ["WINDOWS_ONLY_861", "LINUX_ONLY_962", "EXTRA_ACTIVE_725"] {
                assert!(!out.contains(wrong), "must not guess {wrong}: {out}");
            }
        }
    }
}

#[test]
fn go_platform_pair_explicit_selection_and_qualified_import_stay_independent() {
    let dir = go_platform_pair();
    let linux = Selection { file: "svc/entry_linux.go".into(), symbols: vec!["selectNativeLabel".into()], ..Default::default() };
    for compact in [false, true] {
        let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64; inspect this explicit Linux file too",
            compact, &[go_platform_entry(), linux.clone()]);
        assert_eq!(out.matches("LINUX_ONLY_962").count(), 1, "an explicit range is authoritative: {out}");
    }

    // A qualified external package name is not a same-package call. An
    // unrelated local homonym must not be attached just because GOOS is set.
    put(dir.path(), "svc/entry.go", "package svc\nimport foreign \"example.invalid/other\"\n\nfunc StartEntry() string { return foreign.SelectNativeLabel() }\n");
    for (os, marker) in [("windows", "WINDOWS_ONLY_861"), ("linux", "LINUX_ONLY_962")] {
        put(dir.path(), &format!("svc/entry_{os}.go"), &format!(
            "//go:build {os}\n\npackage svc\n\nfunc SelectNativeLabel() string {{\n    return \"{marker}\"\n}}\n"
        ));
    }
    for compact in [false, true] {
        let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64", compact, &[go_platform_entry()]);
        assert!(out.contains("foreign.SelectNativeLabel()") && !out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "{out}");
    }
}

#[test]
fn go_platform_pair_first_dot_follows_go_filename_rules() {
    let dir = go_platform_pair();
    fs::rename(dir.path().join("svc/entry_windows.go"), dir.path().join("svc/entry.extra_linux.go")).unwrap();
    fs::remove_file(dir.path().join("svc/entry_linux.go")).unwrap();
    // Go uses the basename before the first dot. The first file is
    // Windows-only by its header; the second is Linux-only by its name.
    put(dir.path(), "svc/entry_linux.extra.go", "package svc\n\nfunc selectNativeLabel() string {\n    return \"LINUX_ONLY_962\"\n}\n");
    for compact in [false, true] {
        for (os, file, active, inactive) in [
            ("windows", "entry.extra_linux.go", "WINDOWS_ONLY_861", "LINUX_ONLY_962"),
            ("linux", "entry_linux.extra.go", "LINUX_ONLY_962", "WINDOWS_ONLY_861"),
        ] {
            let out = go_platform_variant_assembly(dir.path(), &format!("GOOS={os} GOARCH=amd64 CGO_ENABLED=0"), compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()") && out.contains(file), "{os}: {out}");
            assert!(out.contains(active) && !out.contains(inactive), "{os}: {out}");
            let line = format!("    return \"{active}\"");
            if compact { assert!(out.contains(&format!("{}|{line}", if os == "windows" { 6 } else { 4 })), "{out}"); }
            else { assert!(out.lines().any(|l| l == line), "{out}"); }
            assert_eq!(out.matches("func selectNativeLabel() string {").count(), 1, "{out}");
        }
    }
}

#[test]
fn go_platform_pair_inexact_assignments_never_claim_known_target() {
    let dir = go_platform_pair();
    for compact in [false, true] {
        for task in [
            "GOOS=windows-invalid",
            "GOOS=windows GOOS=$TARGET",
            "GOOS=windows GOOS=",
            "GOOS=windows GOARCH=$ARCH",
            "GOOS=windows CGO_ENABLED=0/1",
            "GOOS=windows GOARCH=amd64-linux",
            "GOOS=windows; GOOS=linux",
        ] {
            let out = go_platform_variant_assembly(dir.path(), task, compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()"), "{out}");
            assert!(!out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "{task}: {out}");
        }
    }
}

#[test]
fn go_platform_pair_partial_packages_do_not_disambiguate() {
    for capped in [false, true] {
        let dir = go_platform_pair();
        if capped {
            // Both implementation files are ahead of these fillers in the
            // existing sorted 16-source budget. Some package sources remain
            // uninspected: the host cannot newly choose a target.
            for n in 0..18 {
                put(dir.path(), &format!("svc/entry_z_{n:02}.go"), &format!("package svc\n\nconst Noise{n} = {n}\n"));
            }
        } else {
            // Same-directory source outside the existing stem loader.
            put(dir.path(), "svc/other.go", "package svc\n\nfunc Independent() {}\n");
        }
        for compact in [false, true] {
            let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64 CGO_ENABLED=0", compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()"), "{out}");
            assert!(!out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "capped={capped}: {out}");
        }
    }
}

#[test]
fn go_platform_pair_partial_budget_cannot_choose_only_loaded_variant() {
    let dir = go_platform_pair();
    for n in 0..15 {
        put(dir.path(), &format!("svc/entry_a_{n:02}.go"), &format!("package svc\n\nconst Noise{n} = {n}\n"));
    }
    // The sorted 16-source budget loads Linux but omits Windows. Neither
    // target is entitled to claim a unique platform implementation.
    for compact in [false, true] {
        for os in ["windows", "linux"] {
            let out = go_platform_variant_assembly(dir.path(), &format!("GOOS={os} GOARCH=amd64"), compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()"), "{out}");
            assert!(!out.contains("WINDOWS_ONLY_861") && !out.contains("LINUX_ONLY_962"), "{os}: {out}");
        }
    }
    // Preserving an ordinary unique dependency does not require expanding
    // that budget, and should not regress common non-platform lookups.
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "svc/entry.go", "package svc\n\nfunc StartEntry() string {\n    return selectNativeLabel()\n}\n");
    put(dir.path(), "svc/entry_helper.go", "package svc\n\nfunc selectNativeLabel() string {\n    return \"ORDINARY_HELPER_124\"\n}\n");
    put(dir.path(), "svc/other.go", "package svc\n\nfunc Other() {}\n");
    for compact in [false, true] {
        let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64", compact, &[go_platform_entry()]);
        assert!(out.contains("ORDINARY_HELPER_124"), "{out}");
    }
}

#[test]
fn go_platform_pair_unadmitted_name_prevents_new_disambiguation() {
    let dir = go_platform_pair();
    // Workspace's cached inventory may be missing a new package source.
    // Only compare the already-admitted names; do not load the late file.
    let ws = Workspace::open(dir.path(), None, &["svc/entry.go".into()]).unwrap();
    put(dir.path(), "svc/other.go", "package svc\n\nfunc selectNativeLabel() string {\n    return \"UNADMITTED_431\"\n}\n");
    for compact in [false, true] {
        let task = "GOOS=windows GOARCH=amd64";
        let start = Instant::now();
        let output = if compact {
            ws.assemble_compact(&[go_platform_entry()], &[], CompactAssembleOptions {
                task, max_total_bytes: 9 * 1024, want_tests: false,
            })
        } else {
            let brief = ws.briefing(task, &[]);
            ws.assemble_focused(&[go_platform_entry()], &[], &brief.evidence)
        }.unwrap();
        eprintln!("GO_PLATFORM_PARTIAL compact={compact} full_fixture_ms={} files={} fixed_selections=1 model_requests=0",
            start.elapsed().as_millis(), output.file_count);
        assert!(output.text.contains("func StartEntry()"), "{}", output.text);
        for marker in ["WINDOWS_ONLY_861", "LINUX_ONLY_962", "UNADMITTED_431"] {
            assert!(!output.text.contains(marker), "{}", output.text);
        }
    }
}

#[test]
fn go_platform_pair_retired_arch_filename_tags_are_not_ordinary_implementations() {
    for arch in ["armbe", "arm64be", "ppc", "riscv", "s390", "sparc"] {
        let dir = go_platform_pair();
        // The target can still have a correct Windows implementation while
        // a historical filename tag excludes this differently named source.
        put(dir.path(), &format!("svc/entry_{arch}.go"), "package svc\n\nfunc selectNativeLabel() string {\n    return \"RETIRED_ARCH_325\"\n}\n");
        for compact in [false, true] {
            let out = go_platform_variant_assembly(dir.path(), "GOOS=windows GOARCH=amd64", compact, &[go_platform_entry()]);
            assert!(out.contains("WINDOWS_ONLY_861") && !out.contains("RETIRED_ARCH_325"), "{arch}: {out}");
        }
        // Without a valid Windows definition do not promote the obsolete
        // filename's implementation into a successful lookup.
        // A fresh workspace root avoids the deliberately cached previous file list.
        let missing = go_platform_pair();
        fs::remove_file(missing.path().join("svc/entry_windows.go")).unwrap();
        put(missing.path(), &format!("svc/entry_{arch}.go"), "package svc\n\nfunc selectNativeLabel() string {\n    return \"RETIRED_ARCH_325\"\n}\n");
        for compact in [false, true] {
            let out = go_platform_variant_assembly(missing.path(), "GOOS=windows GOARCH=amd64", compact, &[go_platform_entry()]);
            assert!(out.contains("func StartEntry()") && !out.contains("RETIRED_ARCH_325") && !out.contains("LINUX_ONLY_962"), "{arch}: {out}");
        }
    }
}
