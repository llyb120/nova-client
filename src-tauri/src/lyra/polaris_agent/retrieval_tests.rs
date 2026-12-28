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

// A fixed model selection of the entry must return the genuine one-hop
// source in the first packet. No dependency name in the task, no extra
// selector or source seed, no model invocation.
const GO_LOCAL_IMPORT_TASK: &str = "分析 svc/entry.go 的 CheckoutTotal 调用链";
const GO_LOCAL_IMPORT_PATH: &str = "example.invalid/polaris-import/dao";

fn go_local_import_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let fixture: Value = serde_json::from_str(include_str!("../../../../scripts/fixtures/polaris-go-local-import.json")).unwrap();
    for (file, source) in fixture.as_object().unwrap() {
        put(dir.path(), file, source.as_str().unwrap());
    }
    dir
}

fn go_local_import_entry() -> Selection {
    Selection { file: "svc/entry.go".into(), symbols: vec!["CheckoutTotal".into()], ..Default::default() }
}

fn go_local_import_caller(root: &Path, import: &str, qualifier: &str) {
    put(root, "svc/entry.go", &format!(
        "package svc\n\n{import}\n\nfunc CheckoutTotal() int {{\n    return {qualifier}.LoadTotal()\n}}\n"
    ));
}

fn go_local_import_workspace(root: &Path) -> Workspace {
    Workspace::open(root, None, &["svc/entry.go".into()]).unwrap()
}

fn go_local_import_assemble(ws: &Workspace, task: &str, compact: bool, select: &[Selection]) -> (String, usize) {
    let output = if compact {
        ws.assemble_compact(select, &[], CompactAssembleOptions {
            task, max_total_bytes: 9 * 1024, want_tests: false,
        })
    } else {
        let brief = ws.briefing(task, &[]);
        ws.assemble_focused(select, &[], &brief.evidence)
    }.unwrap();
    (output.text, output.file_count)
}

// Contiguous exact source body inside the named block, including compact
// original line numbers. A file-name mention, another same-name function,
// or a brace elsewhere in the packet must not count as recalled source.
fn go_local_import_has_body(text: &str, file: &str, start: usize, source: &[&str], compact: bool) -> bool {
    let expected = source.iter().enumerate().map(|(i, line)| {
        if compact { format!("{}|{line}", start + i) } else { (*line).to_string() }
    }).collect::<Vec<_>>();
    let suffix = format!("/{file}");
    text.split("\n## ").skip(1).any(|section| {
        let Some((header, body)) = section.split_once('\n') else { return false; };
        let Some((path, _range)) = header.rsplit_once(':') else { return false; };
        let path = path.replace('\\', "/");
        if path != file && !path.ends_with(suffix.as_str()) { return false; }
        let actual = body.lines().collect::<Vec<_>>();
        actual.windows(expected.len()).any(|window| {
            window.iter().zip(&expected).all(|(got, want)| *got == want.as_str())
        })
    })
}

fn go_local_import_first_packet(alias: bool, compact: bool) {
    let dir = go_local_import_fixture();
    let qualifier = if alias { "records" } else {
        go_local_import_caller(dir.path(), &format!("import \"{GO_LOCAL_IMPORT_PATH}\""), "dao");
        "dao"
    };
    let ws = go_local_import_workspace(dir.path());
    let start = Instant::now();
    let (text, files) = go_local_import_assemble(&ws, GO_LOCAL_IMPORT_TASK, compact, &[go_local_import_entry()]);
    let call = format!("    return {qualifier}.LoadTotal()");
    let entry = ["func CheckoutTotal() int {", call.as_str(), "}"];
    let helper = ["func LoadTotal() int {", "    return 1729", "}"];
    let entry_ok = go_local_import_has_body(&text, "svc/entry.go", 5, &entry, compact);
    let helper_ok = go_local_import_has_body(&text, "dao/fetch.go", 3, &helper, compact);
    let wrong = text.contains("return 9999") || text.contains("return 7777");
    eprintln!("GO_LOCAL_IMPORT_FIRST_PACKET alias={alias} compact={compact} entry_lines={} helper_lines={} wrong={wrong} files={files} first_packet_ms={} fixed_selections=1 model_requests=0",
        if entry_ok { 3 } else { 0 }, if helper_ok { 3 } else { 0 }, start.elapsed().as_millis());
    assert!(entry_ok, "missing selected entry body: {text}");
    assert!(helper_ok, "missing exact directly imported body from dao/fetch.go: {text}");
    assert!(!wrong, "homonymous package or test body leaked: {text}");
    assert_eq!(text.matches(entry[0]).count(), 1, "{text}");
    assert_eq!(text.matches(helper[0]).count(), 1, "{text}");
    assert_eq!(files, 2, "{text}");
}

#[test]
fn go_local_import_alias_focused_first_packet() { go_local_import_first_packet(true, false); }
#[test]
fn go_local_import_alias_compact_first_packet() { go_local_import_first_packet(true, true); }
#[test]
fn go_local_import_default_focused_first_packet() { go_local_import_first_packet(false, false); }
#[test]
fn go_local_import_default_compact_first_packet() { go_local_import_first_packet(false, true); }

fn go_local_import_assert_no_guess(ws: &Workspace, task: &str, compact: bool, call: &str, case: &str) {
    let (text, files) = go_local_import_assemble(ws, task, compact, &[go_local_import_entry()]);
    assert!(text.contains("func CheckoutTotal(") && text.contains(call), "{case} compact={compact}: lost selected body: {text}");
    for marker in ["return 1729", "return 9999", "return 7777", "return 4319"] {
        assert!(!text.contains(marker), "{case} compact={compact}: inferred unproved body {marker}: {text}");
    }
    assert_eq!(files, 1, "{case} compact={compact}: {text}");
}

#[test]
fn go_local_import_default_package_name_and_external_prefix_never_guess() {
    for compact in [false, true] {
        let mismatch = go_local_import_fixture();
        // Valid Go: a default import binds the declared package name, not
        // necessarily the directory basename. Do not guess this mapping.
        put(mismatch.path(), "dao/fetch.go", "package ledger\n\nfunc LoadTotal() int {\n    return 1729\n}\n");
        go_local_import_caller(mismatch.path(), &format!("import \"{GO_LOCAL_IMPORT_PATH}\""), "ledger");
        go_local_import_assert_no_guess(&go_local_import_workspace(mismatch.path()), GO_LOCAL_IMPORT_TASK, compact, "ledger.LoadTotal()", "default-package-mismatch");
        let external = go_local_import_fixture();
        go_local_import_caller(external.path(), "import records \"example.invalid/polaris-import-other/dao\"", "records");
        go_local_import_assert_no_guess(&go_local_import_workspace(external.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "similar-external-module");
    }
}

#[test]
fn go_local_import_local_and_parameter_shadowing_never_select_imported_body() {
    for compact in [false, true] {
        for (signature, prefix) in [("func CheckoutTotal() int {", "    records := LocalRecords{}\n"),
            ("func CheckoutTotal(records LocalRecords) int {", "")] {
            let dir = go_local_import_fixture();
            // The import is real and used elsewhere. A file-wide occurrence
            // of the alias doesn't prove it binds the selected call.
            put(dir.path(), "svc/entry.go", &format!(
                "package svc\n\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\n{signature}\n{prefix}    return records.LoadTotal()\n}}\n\ntype LocalRecords struct{{}}\n\nfunc (r LocalRecords) LoadTotal() int {{\n    return 3141\n}}\n\nfunc UseImportedRecords() int {{\n    return records.LoadTotal()\n}}\n"
            ));
            go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", signature);
        }
    }
}

#[test]
fn go_local_import_nearest_caller_and_target_module_boundaries_are_not_guessed() {
    for compact in [false, true] {
        for (path, module) in [("svc/go.mod", "example.invalid/polaris-import/svc"), ("dao/go.mod", GO_LOCAL_IMPORT_PATH)] {
            let dir = go_local_import_fixture();
            put(dir.path(), path, &format!("module {module}\n\ngo 1.23\n"));
            go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", path);
        }
    }
}

#[test]
fn go_local_import_unadmitted_late_and_unreadable_sources_prevent_uniqueness() {
    for compact in [false, true] {
        for case in ["ignored", "late", "removed"] {
            let dir = go_local_import_fixture();
            let other = "dao/uncertain.go";
            let body = "package dao\n\nfunc LoadTotal() int {\n    return 4319\n}\n";
            if case == "ignored" {
                assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().unwrap().success());
                put(dir.path(), ".gitignore", "/dao/uncertain.go\n");
            }
            if case != "late" { put(dir.path(), other, body); }
            let ws = go_local_import_workspace(dir.path());
            assert_eq!(ws.allowed.contains(other), case == "removed", "{case}: unexpected admission");
            if case == "late" { put(dir.path(), other, body); }
            if case == "removed" { fs::remove_file(dir.path().join(other)).unwrap(); }
            go_local_import_assert_no_guess(&ws, GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", case);
        }
    }
}

#[test]
fn go_local_import_partial_sixteen_source_budget_never_assumes_uniqueness() {
    for compact in [false, true] {
        for prefix in ["a", "z"] {
            let dir = go_local_import_fixture();
            // Wanted source can fall either inside or outside the existing
            // cap. In both orders one uninspected source remains.
            for n in 0..16 {
                put(dir.path(), &format!("dao/{prefix}_{n:02}.go"), &format!("package dao\n\nconst Noise{n} = {n}\n"));
            }
            let ws = go_local_import_workspace(dir.path());
            assert_eq!(ws.allowed.iter().filter(|f| f.starts_with("dao/") && f.ends_with(".go") && !f.ends_with("_test.go")).count(), 17);
            go_local_import_assert_no_guess(&ws, GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", prefix);
        }
    }
}

#[test]
fn go_local_import_directory_name_budget_cannot_prove_a_large_package() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        // The existing 32-name metadata bound counts all entries, not just
        // loaded Go sources. Two existing Go files plus 31 other names.
        for n in 0..31 { put(dir.path(), &format!("dao/names_{n:02}.txt"), "irrelevant name metadata\n"); }
        assert_eq!(fs::read_dir(dir.path().join("dao")).unwrap().count(), 33);
        go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "name-budget");
    }
}

#[test]
fn go_local_import_unknown_arch_cgo_and_custom_constraints_do_not_guess() {
    for compact in [false, true] {
        for (file, source, task) in [
            ("dao/fetch_amd64.go", "package dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n", "分析 svc/entry.go 的 CheckoutTotal 调用链 GOOS=linux"),
            ("dao/fetch.go", "package dao\n\nimport \"C\"\n\nfunc LoadTotal() int {\n    return 1729\n}\n", "分析 svc/entry.go 的 CheckoutTotal 调用链 GOOS=linux GOARCH=amd64"),
            ("dao/fetch.go", "//go:build feature_flag\n\npackage dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n", "分析 svc/entry.go 的 CheckoutTotal 调用链 GOOS=linux GOARCH=amd64 CGO_ENABLED=0"),
            ("dao/fetch_windows.go", "package dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n", "分析 svc/entry.go 的 CheckoutTotal 调用链 GOOS=linux GOARCH=amd64 CGO_ENABLED=0"),
        ] {
            let dir = go_local_import_fixture();
            fs::remove_file(dir.path().join("dao/fetch.go")).unwrap();
            put(dir.path(), file, source);
            go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), task, compact, "records.LoadTotal()", file);
        }
    }
}

#[test]
fn go_local_import_explicit_comparison_keeps_both_selected_bodies() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        let select = [go_local_import_entry(),
            Selection { file: "dao/fetch.go".into(), symbols: vec!["LoadTotal".into()], ..Default::default() },
            Selection { file: "other/fetch.go".into(), symbols: vec!["LoadTotal".into()], ..Default::default() }];
        let (text, count) = go_local_import_assemble(&go_local_import_workspace(dir.path()),
            "比较两个明确选择的实现", compact, &select);
        assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &["func LoadTotal() int {", "    return 1729", "}"], compact), "{text}");
        assert!(go_local_import_has_body(&text, "other/fetch.go", 3, &["func LoadTotal() int {", "    return 9999", "}"], compact), "{text}");
        assert!(!text.contains("return 7777"), "{text}");
        assert_eq!(count, 3, "{text}");
    }
}


#[test]
fn go_local_import_respects_remaining_preexisting_source_budget() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        // The original same-stem selection already consumes 15 slots.
        // The complete imported package would require two more bodies.
        for n in 0..15 {
            put(dir.path(), &format!("svc/entry_z_{n:02}.go"), &format!("package svc\n\nconst ExistingNoise{n} = {n}\n"));
        }
        put(dir.path(), "dao/second.go", "package dao\n\nconst AnotherUnrelated = 1\n");
        go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "remaining-shared-source-budget");
    }
}

#[test]
fn go_local_import_new_index_cannot_leak_to_a_different_shadowed_seed() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        put(dir.path(), "dao/fetch.go", "package dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n\nfunc LoadExtra() int {\n    return 4319\n}\n");
        put(dir.path(), "svc/shadow.go", &format!(
            "package svc\n\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\nfunc Shadowed(records LocalRecords) int {{\n    return records.LoadExtra()\n}}\n\nfunc UseRealImport() int {{\n    return records.LoadTotal()\n}}\n\ntype LocalRecords struct{{}}\n\nfunc (r LocalRecords) LoadExtra() int {{\n    return 914\n}}\n"
        ));
        let select = [go_local_import_entry(), Selection {
            file: "svc/shadow.go".into(), symbols: vec!["Shadowed".into()], ..Default::default()
        }];
        let (text, count) = go_local_import_assemble(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, &select);
        assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &["func LoadTotal() int {", "    return 1729", "}"], compact), "{text}");
        assert!(text.contains("records.LoadExtra()"), "{text}");
        assert!(!text.contains("return 4319"), "new package loaded for a valid call leaked into a shadowed call: {text}");
        assert_eq!(count, 3, "{text}");
    }
}

#[test]
fn go_local_import_explicit_alias_binds_actual_package_without_default_name_guess() {
    for compact in [false, true] {
        for task in [GO_LOCAL_IMPORT_TASK, "分析 svc/entry.go 的 CheckoutTotal 调用链 GOOS=linux GOARCH=amd64 CGO_ENABLED=0"] {
            let dir = go_local_import_fixture();
            put(dir.path(), "dao/fetch.go", "package ledger\n\nfunc LoadTotal() int {\n    return 1729\n}\n");
            let (text, count) = go_local_import_assemble(&go_local_import_workspace(dir.path()), task, compact, &[go_local_import_entry()]);
            assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &["func LoadTotal() int {", "    return 1729", "}"], compact), "{text}");
            assert_eq!(count, 2, "{text}");
        }
    }
}

#[test]
fn go_local_import_never_follows_replacement_workspace_or_vendor_paths() {
    for compact in [false, true] {
        let replaced = go_local_import_fixture();
        put(replaced.path(), "go.mod", &format!(
            "module example.invalid/polaris-import\n\ngo 1.23\n\nreplace {GO_LOCAL_IMPORT_PATH} => ../external\n"
        ));
        go_local_import_assert_no_guess(&go_local_import_workspace(replaced.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "replace");
        let workspace = go_local_import_fixture();
        put(workspace.path(), "go.work", "go 1.23\n\nuse ./dao\n");
        go_local_import_assert_no_guess(&go_local_import_workspace(workspace.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "workspace");
        let vendored = go_local_import_fixture();
        go_local_import_caller(vendored.path(), "import records \"example.invalid/polaris-import/vendor/dao\"", "records");
        put(vendored.path(), "vendor/dao/fetch.go", "package dao\n\nfunc LoadTotal() int {\n    return 4319\n}\n");
        go_local_import_assert_no_guess(&go_local_import_workspace(vendored.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "vendor");
    }
}


#[test]
fn go_local_import_range_only_cannot_hide_parameter_or_local_shadowing() {
    for compact in [false, true] {
        for (signature, prefix, line) in [("func CheckoutTotal() int {", "    records := LocalRecords{}\n", 7),
            ("func CheckoutTotal(records LocalRecords) int {", "", 6)] {
            let dir = go_local_import_fixture();
            put(dir.path(), "svc/entry.go", &format!(
                "package svc\n\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\n{signature}\n{prefix}    return records.LoadTotal()\n}}\n\ntype LocalRecords struct{{}}\n\nfunc (r LocalRecords) LoadTotal() int {{\n    return 3141\n}}\n\nfunc UseRealImport() int {{\n    return records.LoadTotal()\n}}\n"
            ));
            let selection = Selection {file:"svc/entry.go".into(), start:Some(line), end:Some(line), ..Default::default()};
            let (text, count) = go_local_import_assemble(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, &[selection]);
            assert!(text.contains("return records.LoadTotal()"), "{text}");
            assert!(!text.contains("return 1729"), "selected range hid a shadowed qualifier: {text}");
            assert_eq!(count, 1, "{text}");
        }
    }
}

#[test]
fn go_local_import_range_proves_full_scope_but_only_reads_selected_calls() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        put(dir.path(), "svc/entry.go", &format!("package svc\n\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\nfunc CheckoutTotal() int {{\n    records.LoadExtra()\n    return records.LoadTotal()\n}}\n"));
        put(dir.path(), "dao/fetch.go", "package dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n\nfunc LoadExtra() int {\n    return 4319\n}\n");
        let selection = Selection {file:"svc/entry.go".into(), start:Some(7), end:Some(7), ..Default::default()};
        let (text, count) = go_local_import_assemble(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, &[selection]);
        assert!(text.contains("return records.LoadTotal()"), "{text}");
        assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &["func LoadTotal() int {", "    return 1729", "}"], compact), "{text}");
        assert!(!text.contains("return 4319"), "full-scope binding leaked an unselected call: {text}");
        assert_eq!(count, 2, "{text}");
    }
}

#[test]
fn go_local_import_large_package_cannot_consume_an_unbounded_new_read() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        // Within the legacy 2MiB single-file limit but above the total
        // additional package-source budget; do not scan the new package.
        put(dir.path(), "dao/large.go", &format!("package dao\n// {}\n", "x".repeat(1024 * 1024)));
        let ws = go_local_import_workspace(dir.path());
        assert!(ws.allowed.contains("dao/large.go"));
        go_local_import_assert_no_guess(&ws, GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "additional-byte-budget");
    }
}


#[test]
fn go_local_import_nested_workspace_and_compound_cgo_are_not_guessed() {
    for compact in [false, true] {
        for path in ["svc/go.work", "dao/go.work"] {
            let dir = go_local_import_fixture();
            put(dir.path(), path, "go 1.23\n\nuse .\n");
            go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", path);
        }
        let dir = go_local_import_fixture();
        put(dir.path(), "dao/fetch.go", "package dao\n\nimport (\"C\")\n\nfunc LoadTotal() int {\n    return 1729\n}\n");
        go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "compound-cgo");
    }
}


#[test]
fn go_local_import_real_build_header_after_commented_package_is_not_guessed() {
    for compact in [false, true] {
        let dir = go_local_import_fixture();
        // A line spelling "package" in a leading block comment is not the
        // declaration. !darwin is active on both Linux and Windows, but not
        // target-independent; don't use it to fill the first packet.
        put(dir.path(), "dao/fetch.go", "/*\npackage fake\n*/\n//go:build !darwin\n\npackage dao\n\nfunc LoadTotal() int {\n    return 1729\n}\n");
        go_local_import_assert_no_guess(&go_local_import_workspace(dir.path()), GO_LOCAL_IMPORT_TASK, compact, "records.LoadTotal()", "real-build-header");
    }
}

// Diagnostic for partial-primary overlap, pinned to the existing synthetic
// local-module fixture from #131. The selector picked the entire genuine
// caller but only one or two original callee lines. It did NOT choose the
// missing lines. The native resolver must prove the exact direct call and
// the assembler must retain its bounded body, not mistake overlap for
// coverage. No model or ranking changes are needed for these native cases.
const OVERLAP_TASK: &str = "分析 svc/entry.go 的入口及额度获取逻辑";
const OVERLAP_BODY: [&str; 3] = ["func LoadTotal() int {", "    return 1729", "}"];
const OVERLAP_ENTRY: [&str; 3] = ["func CheckoutTotal() int {", "    return records.LoadTotal()", "}"];

fn overlap_selection(file: &str, start: usize, end: usize) -> Selection {
    Selection { file: file.into(), start: Some(start), end: Some(end), ..Default::default() }
}

fn overlap_line_coverage(text: &str, file: &str, start: usize, expected: &[&str], compact: bool) -> usize {
    let suffix = format!("/{file}");
    let mut covered = vec![false; expected.len()];
    for section in text.split("\n## ").skip(1) {
        let Some((header, body)) = section.split_once('\n') else { continue; };
        let Some((path, range)) = header.rsplit_once(':') else { continue; };
        let path = path.replace('\\', "/");
        if path != file && !path.ends_with(suffix.as_str()) { continue; }
        let Some((from, to)) = range.split_once('-') else { continue; };
        let (Ok(from), Ok(to)) = (from.parse::<usize>(), to.parse::<usize>()) else { continue; };
        for (index, row) in body.lines().enumerate() {
            let (number, original) = if compact {
                let Some((number, original)) = row.split_once('|') else { continue; };
                let Ok(number) = number.parse::<usize>() else { continue; };
                (number, original)
            } else {
                (from + index, row)
            };
            if number < from || number > to || number < start { continue; }
            let offset = number - start;
            if expected.get(offset).is_some_and(|want| *want == original) { covered[offset] = true; }
        }
    }
    covered.into_iter().filter(|ok| *ok).count()
}

fn overlap_assert_packet(text: &str, compact: bool, start: usize, end: usize, elapsed: u128) {
    let entry = go_local_import_has_body(text, "svc/entry.go", 5, &OVERLAP_ENTRY, compact);
    let body = go_local_import_has_body(text, "dao/fetch.go", 3, &OVERLAP_BODY, compact);
    let entry_lines = overlap_line_coverage(text, "svc/entry.go", 5, &OVERLAP_ENTRY, compact);
    let helper_lines = overlap_line_coverage(text, "dao/fetch.go", 3, &OVERLAP_BODY, compact);
    let wrong = text.contains("return 9999") || text.contains("return 7777");
    eprintln!("POLARIS_OVERLAP compact={compact} selected={start}-{end} entry_lines={entry_lines} exact_helper_lines={helper_lines} contiguous_helper={body} wrong={wrong} bytes={} elapsed_ms={elapsed}", text.len());
    assert_eq!(entry_lines, 3);
    assert_eq!(helper_lines, 3);
    assert!(entry, "entry missing: {text}");
    assert!(body, "proved helper body missing despite partially selected path: {text}");
    assert!(!wrong, "wrong package/test leaked: {text}");
    assert_eq!(text.matches(OVERLAP_BODY[0]).count(), 1, "repeated helper signature: {text}");
    assert_eq!(text.matches(OVERLAP_BODY[1]).count(), 1, "repeated helper body: {text}");
    assert!(text.len() <= if compact { 10 * 1024 } else { 220 * 1024 });
}

fn overlap_native(compact: bool, start: usize, end: usize) {
    let dir = go_local_import_fixture();
    let ws = go_local_import_workspace(dir.path());
    let selection = [go_local_import_entry(), overlap_selection("dao/fetch.go", start, end)];
    let started = Instant::now();
    let (text, files) = go_local_import_assemble(&ws, OVERLAP_TASK, compact, &selection);
    overlap_assert_packet(&text, compact, start, end, started.elapsed().as_millis());
    assert_eq!(files, 2, "{text}");
    if compact { assert!(text.len() <= 9 * 1024); }
}

#[test]
fn polaris_overlap_partial_prefix_compact() { overlap_native(true, 3, 3); }
#[test]
fn polaris_overlap_partial_middle_compact() { overlap_native(true, 4, 4); }
#[test]
fn polaris_overlap_partial_suffix_compact() { overlap_native(true, 4, 5); }
#[test]
fn polaris_overlap_partial_prefix_focused_control() { overlap_native(false, 3, 3); }
#[test]
fn polaris_overlap_full_coverage_control() {
    for compact in [false, true] { overlap_native(compact, 3, 5); }
}

#[test]
fn polaris_overlap_wrong_or_ambiguous_import_never_extends_selected_signature() {
    for compact in [false, true] {
        let external = go_local_import_fixture();
        go_local_import_caller(external.path(), "import records \"example.invalid/polaris-import-other/dao\"", "records");
        let selection = [go_local_import_entry(), overlap_selection("dao/fetch.go", 3, 3)];
        let (text, _) = go_local_import_assemble(&go_local_import_workspace(external.path()), OVERLAP_TASK, compact, &selection);
        assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &OVERLAP_BODY[..1], compact), "{text}");
        assert!(!text.contains("return 1729"), "selected local signature does not establish external binding: {text}");

        let ambiguous = go_local_import_fixture();
        put(ambiguous.path(), "dao/competing.go", "package dao\n\nfunc LoadTotal() int {\n    return 4319\n}\n");
        let selection = [go_local_import_entry(), overlap_selection("dao/fetch.go", 3, 3),
            overlap_selection("dao/competing.go", 3, 3)];
        let (text, _) = go_local_import_assemble(&go_local_import_workspace(ambiguous.path()), OVERLAP_TASK, compact, &selection);
        assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &OVERLAP_BODY[..1], compact), "{text}");
        assert!(go_local_import_has_body(&text, "dao/competing.go", 3, &OVERLAP_BODY[..1], compact), "{text}");
        assert!(!text.contains("return 1729") && !text.contains("return 4319"),
            "explicit candidate signatures do not prove which body binds: {text}");
    }
}

#[test]
fn polaris_overlap_shadowed_compact_does_not_expand_selected_import_signature() {
    let dir = go_local_import_fixture();
    // The path is real and selected, but the caller's records name is
    // shadowed by a parameter. Completing a partly selected helper must not
    // promote a generic name match into a new proved imported call.
    put(dir.path(), "svc/entry.go", &format!(
        "package svc\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\nfunc CheckoutTotal(records LocalRecords) int {{\n    return records.LoadTotal()\n}}\n\ntype LocalRecords struct{{}}\nfunc (r LocalRecords) LoadTotal() int {{ return 3141 }}\nfunc UseImportedRecords() int {{ return records.LoadTotal() }}\n"
    ));
    let selection = [go_local_import_entry(), overlap_selection("dao/fetch.go", 3, 3)];
    let (text, _) = go_local_import_assemble(&go_local_import_workspace(dir.path()), OVERLAP_TASK, true, &selection);
    assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &OVERLAP_BODY[..1], true), "{text}");
    assert!(!text.contains("return 1729"), "shadowed binding must not extend the selected signature: {text}");
}

#[test]
fn polaris_overlap_clipped_shadow_scope_and_real_unshadowed_call() {
    let dir = go_local_import_fixture();
    put(dir.path(), "svc/entry.go", &format!(
        "package svc\nimport records \"{GO_LOCAL_IMPORT_PATH}\"\n\nfunc CheckoutTotal(records LocalRecords) int {{\n    return records.LoadTotal()\n}}\n\ntype LocalRecords struct{{}}\nfunc (r LocalRecords) LoadTotal() int {{ return 3141 }}\nfunc UseImportedRecords() int {{ return records.LoadTotal() }}\n"
    ));
    // The selected slice excludes the declaration of the shadowing parameter.
    // Its genuine containing function still disqualifies the generic import.
    let clipped = [overlap_selection("svc/entry.go", 5, 5), overlap_selection("dao/fetch.go", 3, 3)];
    let (text, _) = go_local_import_assemble(&go_local_import_workspace(dir.path()), OVERLAP_TASK, true, &clipped);
    assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &OVERLAP_BODY[..1], true), "{text}");
    assert!(!text.contains("return 1729"), "clipping cannot erase lexical shadow evidence: {text}");

    // The same source file really does contain a different, unshadowed call.
    // Select that call explicitly: the same partial import now needs its body.
    let bound = [Selection {file:"svc/entry.go".into(), symbols:vec!["UseImportedRecords".into()], ..Default::default()},
        overlap_selection("dao/fetch.go", 3, 3)];
    let (text, _) = go_local_import_assemble(&go_local_import_workspace(dir.path()), OVERLAP_TASK, true, &bound);
    assert!(go_local_import_has_body(&text, "dao/fetch.go", 3, &OVERLAP_BODY, true), "{text}");
}

#[test]
fn polaris_overlap_small_budget_and_out_of_root_selection_control() {
    let dir = go_local_import_fixture();
    let ws = go_local_import_workspace(dir.path());
    let selection = [go_local_import_entry(), overlap_selection("dao/fetch.go", 3, 3), whole("../outside.go")];
    let budget = 512;
    let output = ws.assemble_compact(&selection, &[], CompactAssembleOptions {
        task: OVERLAP_TASK, max_total_bytes: budget, want_tests: false,
    }).unwrap();
    assert!(output.text.len() <= budget, "compact response exceeds explicit budget");
    assert_eq!(output.file_count, 2, "out-of-root path must not be read or become a source");
}

// Real run_with_delivery (selector parser + production Workspace + assembly)
// driven by the repository's existing loopback fixture. Exactly one local
// HTTP selector response; no paid model, user key or real account.
async fn overlap_loopback(compact: bool) {
    use crate::lyra::turn::tests::{capturing_server, text_reply};
    let (url, bodies) = capturing_server(vec![text_reply(
        r#"{"select":[{"file":"svc/entry.go","symbols":["CheckoutTotal"]},{"file":"dao/fetch.go","start":3,"end":3}],"done":true}"#
    )]).await;
    let dir = go_local_import_fixture();
    let config = json!({"provider":{"p":{"api":"openai-completions","options":{"baseURL":url},
        "models":{"m":{"reasoning":true,"options":{"supportsThinkingToggle":false,"reasoning_effort":"none"}}}}}});
    let model = crate::lyra::config::resolve_model(&config, Some("p/m"), &HashMap::new()).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let args = json!({"task":OVERLAP_TASK,"files":["svc/entry.go"]});
    let now = Instant::now();
    let output = run_with_delivery(dir.path(), &args, &model, &http,
        &Arc::new(AtomicBool::new(false)), compact).await.unwrap();
    assert_eq!(bodies.lock().unwrap().len(), 1, "selector must not require a second request");
    assert!(output.contains("模型请求=1"), "{output}");
    overlap_assert_packet(&output, compact, 3, 3, now.elapsed().as_millis());
}
#[tokio::test]
async fn polaris_overlap_one_selector_request_compact() { overlap_loopback(true).await; }
#[tokio::test]
async fn polaris_overlap_one_selector_request_focused_control() { overlap_loopback(false).await; }

// Fixed authoritative selections from the #146 native diagnostic. The
// caller is complete, but the imported definition's signature alone is
// explicitly selected. A lexical shadow is not proof to enlarge that range.
fn compact_import_shadow_fixture(rust: bool, caller_text: &str, selected_line: Option<usize>, expected_body: bool) {
    compact_import_shadow_fixture_with_other(rust,caller_text,selected_line,expected_body,"");
}
fn compact_import_shadow_fixture_with_other(rust: bool, caller_text: &str, selected_line: Option<usize>, expected_body: bool, other_append: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (caller, dao, other, symbol, dep, wrong) = if rust {
        put(dir.path(), "Cargo.toml", "[package]\nname = \"polaris_matrix\"\nversion = \"0.0.0\"\nedition = \"2021\"\n");
        put(dir.path(), "src/lib.rs", "pub mod checkout;\npub mod dao;\npub mod other;\n");
        ("src/checkout.rs", "src/dao.rs", "src/other.rs", "checkout_total",
            "pub fn fetch_total() -> u32 {\n    let base = 1729;\n    base + 1\n}\n",
            "pub fn fetch_total() -> u32 {\n    9999\n}\n")
    } else {
        ("src/checkout.ts", "src/dao.ts", "other/dao.ts", "checkoutTotal",
            "export function loadTotal(): number {\n  const base = 1729;\n  return base + 1;\n}\n",
            "export function loadTotal(): number {\n  return 9999;\n}\n")
    };
    put(dir.path(), caller, caller_text);
    put(dir.path(), dao, dep);
    put(dir.path(), other, &format!("{wrong}{other_append}"));
    let ws = Workspace::open(dir.path(), None, &[caller.into(), dao.into()]).unwrap();
    let select_caller = selected_line.map(|line| overlap_selection(caller, line, line))
        .unwrap_or_else(|| Selection {file: caller.into(), symbols: vec![symbol.into()], ..Default::default()});
    let selections = [select_caller, overlap_selection(dao, 1, 1)];
    let task = if rust {
        "追踪 src/checkout.rs 的 checkout_total 实际调用，返回真正 fetch_total 定义"
    } else {
        "追踪 src/checkout.ts 的 checkoutTotal 实际调用，返回入口及真正 loadTotal 代码"
    };
    let out = ws.assemble_compact(&selections, &[], CompactAssembleOptions {
        task, max_total_bytes: 9 * 1024, want_tests: false,
    }).unwrap();
    let gold: Vec<_> = if let Some(line) = selected_line {
        caller_text.lines().skip(line - 1).take(1).collect()
    } else { caller_text.lines().skip(2).collect() };
    let signature: Vec<_> = dep.lines().take(1).collect();
    let body: Vec<_> = dep.lines().skip(1).collect();
    let wrong: Vec<_> = wrong.lines().skip(1).take(1).collect();
    let caller_lines = overlap_line_coverage(&out.text, caller, selected_line.unwrap_or(3), &gold, true);
    let signature_lines = overlap_line_coverage(&out.text, dao, 1, &signature, true);
    let body_lines = overlap_line_coverage(&out.text, dao, 2, &body, true);
    let wrong_lines = overlap_line_coverage(&out.text, other, 2, &wrong, true);
    eprintln!("POLARIS_COMPACT_SHADOW rust={rust} line={selected_line:?} expected_body={expected_body} entry={caller_lines} signature={signature_lines} body={body_lines} wrong={wrong_lines} files={}", out.file_count);
    assert_eq!(caller_lines, gold.len(), "selected caller lost: {}", out.text);
    assert_eq!(signature_lines, 1, "explicit signature lost: {}", out.text);
    // The source map alone does not count. Every expected body line must
    // actually appear with its exact path, source line number and text.
    assert_eq!(body_lines, if expected_body {body.len()} else {0}, "unproved body or lost genuine dependency: {}", out.text);
    assert_eq!(wrong_lines, 0, "unrelated definition: {}", out.text);
    if !other_append.is_empty() {
        assert!(!out.text.contains("4319"),"qualified unrelated callable leaked: {}",out.text);
    }
    assert_eq!(out.file_count, 2);
    assert!(out.text.len() <= 9 * 1024);
}

#[test]
fn polaris_compact_ts_parameter_shadow() {
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(loadAmount: () => number): number {\n  return loadAmount();\n}\n", None, false);
}
#[test]
fn polaris_compact_ts_local_shadow() {
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(): number {\n  const loadAmount = () => 3141;\n  return loadAmount();\n}\n", None, false);
}
#[test]
fn polaris_compact_rust_parameter_shadow() {
    compact_import_shadow_fixture(true, "use crate::dao::fetch_total as load_total;\n\npub fn checkout_total(load_total: fn() -> u32) -> u32 {\n    load_total()\n}\n", None, false);
}

#[test]
fn polaris_compact_clipped_shadow_retains_binding_identity() {
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(loadAmount: () => number): number {\n  return loadAmount();\n}\n", Some(4), false);
    compact_import_shadow_fixture(true, "use crate::dao::fetch_total as load_total;\n\npub fn checkout_total() -> u32 {\n    let load_total = || 3141;\n    load_total()\n}\n", Some(5), false);
}
#[test]
fn polaris_compact_shadow_does_not_mask_real_other_call() {
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(): number {\n  { const loadAmount = () => 3141; loadAmount(); }\n  return loadAmount();\n}\n", None, true);
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(): number {\n  const invoke = (loadAmount: () => number) => { return loadAmount(); };\n  return invoke(() => 3141) + loadAmount();\n}\n", None, true);
    compact_import_shadow_fixture(true, "use crate::dao::fetch_total as load_total;\n\npub fn checkout_total() -> u32 {\n    let before = load_total();\n    let load_total = || 3141;\n    before + load_total()\n}\n", None, true);
    compact_import_shadow_fixture(true, "use crate::dao::fetch_total as load_total;\n\npub fn checkout_total() -> u32 {\n    let load_total = { let before = load_total(); move || before };\n    load_total()\n}\n", None, true);
}
#[test]
fn polaris_compact_callback_parameter_not_imported_definition() {
    // Same simple block callback shape as the real Vega Engine.waitIdle:
    // its Promise resolve parameter encloses the nested finish closure.
    // An actual later outer call, however, may still bind the import.
    let scoped = "import { loadTotal as loadAmount } from './dao';\n\nexport async function checkoutTotal(): Promise<number> {\n  return new Promise<number>((loadAmount) => {\n    const finish = (ok: number) => { loadAmount(ok); };\n    finish(3141);\n  });\n}\n";
    compact_import_shadow_fixture(false, scoped, None, false);
    let unshadowed = "import { loadTotal as loadAmount } from './dao';\n\nexport async function checkoutTotal(): Promise<number> {\n  const value = await new Promise<number>((loadAmount) => {\n    const finish = (ok: number) => { loadAmount(ok); };\n    finish(3141);\n  });\n  return loadAmount() + value;\n}\n";
    compact_import_shadow_fixture(false, unshadowed, None, true);
}

#[test]
fn polaris_compact_ts_qualified_occurrence_cannot_consume_unqualified_import() {
    compact_import_shadow_fixture(false, "import { loadTotal as loadAmount } from './dao';\n\nexport function checkoutTotal(service: any): number {\n  { const loadAmount = () => 3141; loadAmount(); }\n  service.loadAmount();\n  return loadAmount();\n}\n", None, true);
}
#[test]
fn polaris_compact_rust_qualified_occurrence_cannot_consume_unqualified_import() {
    compact_import_shadow_fixture_with_other(true, "use crate::dao::fetch_total as load_total;\n\npub fn checkout_total() -> u32 {\n    { let load_total = || 3141; load_total(); }\n    crate::other::load_total();\n    load_total()\n}\n", None, true,
        "\npub fn load_total() -> u32 { 4319 }\n");
}

// The body/line gold below is from the actual public Vega #265 corpus:
// a8e44d175bd15ebc704705c7f33763840d4d2e9b, engine.ts blob ea0fc6aa7f059e7d0d1fec9ca43a21f6d7f5a627.
// Preserve physical positions and verbatim method lines; the full repository
// diagnostic independently tests the actual untrimmed corpus.
fn polaris_owner_fixture_at(source: &mut String, line: usize, block: &str) {
    let next = source.lines().count() + 1;
    assert!(line >= next);
    source.push_str(&"\n".repeat(line - next));
    source.push_str(block);
    source.push('\n');
}
fn polaris_owner_wait_idle_source() -> String {
    let mut src = String::new();
    polaris_owner_fixture_at(&mut src, 68, r#"import { basename, dirname, extname, resolve } from "node:path";"#);
    polaris_owner_fixture_at(&mut src, 443, r#"export type AgentEvent = {
  type: string;
  targetUser?: string;
  session?: string;
  taskId?: string;
  data?: any;
};"#);
    polaris_owner_fixture_at(&mut src, 506, "export class Engine {");
    polaris_owner_fixture_at(&mut src, 635, r#"  closing = false;
  private _draining = false;
  isDraining(): boolean {
    return this._draining || this.closing;
  }
  beginDrain(): void {
    this._draining = true;
    this.employee?.beginDrain?.();
  }
  private async flushPendingPersistence() {
    await Promise.allSettled([
      ...this.backgroundWrites,
      flushSoulUpdates(this.store).catch(() => {}),
      this.providers.flushUsage().catch(() => {}),
    ]);
  }
  async waitIdle(timeoutMs: number): Promise<boolean> {
    const budget = Math.max(0, Number.isFinite(timeoutMs) ? timeoutMs : 0);
    if (this.active.size === 0) {
      if (budget > 0 && this.isDraining()) await this.flushPendingPersistence();
      return true;
    }
    if (budget === 0) return false;
    const drained = await new Promise<boolean>((resolve) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      let poll: ReturnType<typeof setInterval> | undefined;
      const finish = (ok: boolean) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        clearInterval(poll);
        this.events.off("event", onEvent);
        resolve(ok);
      };
      const onEvent = (e: AgentEvent) => {
        if (e.type === "done" && this.active.size === 0) finish(true);
      };
      this.events.on("event", onEvent);
      poll = setInterval(() => {
        if (this.active.size === 0) finish(true);
      }, 25);
      poll.unref?.();
      timer = setTimeout(() => finish(this.active.size === 0), budget);
      timer.unref?.();
      if (this.active.size === 0) finish(true);
    });
    if (drained && this.isDraining()) await this.flushPendingPersistence();
    return drained;
  }"#);
    src.push_str("}\n");
    src
}
fn polaris_owner_packets(src: &str, path: &str, task: &str, selections: &[Selection]) -> Vec<(bool, String)> {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), path, src);
    let ws = Workspace::open(dir.path(), None, &[]).unwrap();
    let brief = ws.briefing(task, &[]);
    [true,false].into_iter().map(|compact| {
        let result = if compact {
            ws.assemble_compact(selections, &[], CompactAssembleOptions {
                task, max_total_bytes: 9 * 1024, want_tests: false,
            }).unwrap()
        } else {
            ws.assemble_focused(selections, &[], &brief.evidence).unwrap()
        };
        if compact { assert!(result.text.len() <= 9 * 1024); }
        (compact,result.text)
    }).collect()
}
fn polaris_owner_range(path: &str, start: usize, end: usize) -> Selection {
    Selection { file:path.into(), start:Some(start),end:Some(end),..Default::default() }
}
fn polaris_owner_symbol(path: &str, name: &str) -> Selection {
    Selection { file:path.into(),symbols:vec![name.into()],..Default::default() }
}
fn polaris_owner_exact(text: &str, compact: bool, source: &str, file: &str, start: usize, end: usize) -> usize {
    let gold:Vec<_> = source.lines().skip(start-1).take(end-start+1).collect();
    overlap_line_coverage(text,file,start,&gold,compact)
}

#[test]
fn polaris_same_owner_real_vega_wait_idle_one_hop() {
    let source = polaris_owner_wait_idle_source();
    let file = "server/core/engine.ts";
    let task = "分析 server/core/engine.ts 中 Engine.waitIdle 的调用与持久化退出条件";
    for (compact,text) in polaris_owner_packets(&source,file,task,&[polaris_owner_range(file,651,684)]) {
        let caller=polaris_owner_exact(&text,compact,&source,file,651,684);
        let drain=polaris_owner_exact(&text,compact,&source,file,637,639);
        let flush=polaris_owner_exact(&text,compact,&source,file,644,650);
        eprintln!("POLARIS_REAL_VEGA_WAIT_IDLE compact={compact} caller={caller}/34 drain={drain}/3 flush={flush}/7 bytes={}",text.len());
        assert_eq!((caller,drain,flush),(34,3,7),"real owner dependencies not fully emitted: {text}");
        assert!(text.contains("resolve(ok);") && !text.contains("fn resolve("));
    }
    // The full caller proves the owner, but does not authorize dependencies
    // from real callsites outside a deliberately clipped range.
    for (compact,text) in polaris_owner_packets(&source,file,task,&[polaris_owner_range(file,651,653)]) {
        assert_eq!(polaris_owner_exact(&text,compact,&source,file,651,653),3);
        assert_eq!(polaris_owner_exact(&text,compact,&source,file,637,639),0);
        assert_eq!(polaris_owner_exact(&text,compact,&source,file,644,650),0);
    }
}

#[test]
fn polaris_same_owner_distinct_classes_and_one_hop() {
    let src=r#"class Other {
  loadValue() {
    return 919191;
  }
}
class Own {
  loadValue() {
    return 172901 + this.deepTail();
  }
  deepTail() {
    return 772211;
  }
  entryPoint(other: Other) {
    other.loadValue();
    return this.loadValue();
  }
}
"#;
    for (_,text) in polaris_owner_packets(src,"src/entry.ts","分析 entryPoint 入口",&[polaris_owner_symbol("src/entry.ts","entryPoint")]) {
        assert!(text.contains("return 172901 + this.deepTail();"),"correct owner helper absent: {text}");
        assert!(!text.contains("919191") && !text.contains("772211"),"wrong owner/transitive tail: {text}");
    }
}

#[test]
fn polaris_same_owner_unproved_receivers_stay_out() {
    let decorated_caller = "class Own {\n  loadValue() {\n    return 998871;\n  }\n  @replacement /* reason */\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n";
    // The preexisting expand_leading_comments treats a line ending in
    // */ that does not begin in /* as an open block-comment continuation.
    // A symbol selection in this tiny fixture therefore starts at line 1,
    // including loadValue independently of dependency resolution. Keep the
    // original close-adjacent source as an exact range control; then leave
    // over the old 24-line leading-envelope cap between the preceding
    // definition and the same decorated symbol for the symbol control.
    let file = "src/entry.ts";
    for (compact, text) in polaris_owner_packets(decorated_caller, file,
        "entryPoint implementation", &[polaris_owner_range(file, 5, 8)]) {
        assert_eq!(polaris_owner_exact(&text, compact, decorated_caller, file, 5, 8), 4,
            "the selected decorated caller must remain verbatim: {text}");
        assert_eq!(polaris_owner_exact(&text, compact, decorated_caller, file, 2, 4), 0,
            "unproved same-owner dependency outside the explicit range: {text}");
        assert!(!text.contains("998871"), "unproved helper: {text}");
    }
    let separated_caller = decorated_caller.replacen("  @replacement",
        &format!("{}  @replacement", "\n".repeat(30)), 1);
    let cases=[
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint(other: Own) {\n    return other.loadValue();\n  }\n}\n","different object"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    function callback() { return this.loadValue(); }\n    return callback();\n  }\n}\n","nested regular this"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    const other = { call() { return this.loadValue(); } };\n    return other.call();\n  }\n}\n","nested object method"),
        ("class Parent {}\nclass Own extends Parent {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","inherited receiver"),
        ("class Own {\n  static loadValue() {\n    return 998871;\n  }\n  static entryPoint() {\n    return this.loadValue();\n  }\n}\n","static receiver"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint(replacement: any) {\n    this.loadValue = replacement;\n    return this.loadValue();\n  }\n}\n","dynamic rebinding"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this[\"loadValue\"]();\n  }\n}\n","computed receiver"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint(this: Other) {\n    return this.loadValue();\n  }\n}\nclass Other {\n  loadValue() {\n    return 998873;\n  }\n}\n","explicit this receiver"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint(this: Own) {\n    return this.loadValue();\n  }\n}\n","explicit self receiver is not inferred"),
        ("@replacement /* reason */\nclass Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","owner decorator with trailing block comment"),
        ("@replacement(\n  true\n) // reason\nclass Own {\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","multiline owner decorator with trailing comment"),
        (separated_caller.as_str(),"caller decorator with trailing block comment"),
        ("class Own {\n  loadValue() {\n    return 998871;\n  }\n  @replacement(\n    true\n  ) // reason\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","multiline caller decorator with trailing comment"),
        ("class Own {\n  @replacement /* reason */\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","target decorator with trailing block comment"),
        ("class Own {\n  @replacement(\n    true\n  ) // reason\n  loadValue() {\n    return 998871;\n  }\n  entryPoint() {\n    return this.loadValue();\n  }\n}\n","multiline target decorator with trailing comment"),
    ];
    for (source,why) in cases {
        for (compact,text) in polaris_owner_packets(source,"src/entry.ts","分析 entryPoint 入口",&[polaris_owner_symbol("src/entry.ts","entryPoint")]) {
            assert!(text.contains("entryPoint") && !text.contains("998871") && !text.contains("998873"),"{why} unproved qualified helper: {text}");
            if why == "caller decorator with trailing block comment" {
                assert_eq!(polaris_owner_exact(&text, compact, source, file, 35, 38), 4,
                    "separated decorated caller missing: {text}");
                assert_eq!(polaris_owner_exact(&text, compact, source, file, 2, 4), 0,
                    "separated unproved helper emitted: {text}");
            }
        }
    }
}

#[test]
fn polaris_same_owner_keeps_helper_budget() {
    let source=format!("class Own {{\n  loadValue() {{\n{}    return 998872;\n  }}\n  entryPoint() {{\n    return this.loadValue();\n  }}\n}}\n",
        (0..400).map(|i|format!("    const filler{i} = \"{}\";\n", "x".repeat(80))).collect::<String>());
    for (_,text) in polaris_owner_packets(&source,"src/entry.ts","分析 entryPoint 入口",&[polaris_owner_symbol("src/entry.ts","entryPoint")]) {
        assert!(text.contains("return this.loadValue();") && !text.contains("998872"),"large helper wrongly promoted");
    }
}

#[test]
fn polaris_same_owner_actual_rust_history_control() {
    // Byte-exact actual Nova history.rs excerpt, blob 4fbbacf4527b405e1ec8931afbab3a7f7936b222.
    // The new TS-only positive rule must not start expanding qualified Rust self calls.
    let mut source=String::new();
    polaris_owner_fixture_at(&mut source,14,r#"impl History {
    pub fn new(items: Vec<Value>, rollout: Option<Rollout>) -> Self {
        Self { items, rollout }
    }

    pub fn items(&self) -> &[Value] {
        &self.items
    }

    pub fn record(&mut self, message: Value) {
        if let Some(rollout) = self.rollout.as_mut() {
            rollout.append(&message);
        }
        self.items.push(message);
    }

    /// 为没有结果的工具调用补上 aborted 结果并落盘（Codex：中断时合成 aborted 输出）。
    pub fn close_pending_calls(&mut self, text: &str) {
        for (id, name) in pending_calls(&self.items) {
            self.record(json!({
                "role": "toolResult",
                "toolCallId": id,
                "toolName": name,
                "content": [{ "type": "text", "text": text }],
                "isError": true,
                "timestamp": now_ms(),
            }));
        }
    }

    /// 对齐 Codex：保留 reasoning、签名和原生 ID，只修复工具配对并裁剪旧 DOM。
    pub fn for_prompt(messages: &[Value]) -> Vec<Value> {
        let mut out = repair_interrupted_tool_pairs(messages);
        trim_browser_dom(&mut out);
        out
    }
}"#);
    let file="src/history.rs";
    for (compact,text) in polaris_owner_packets(&source,file,"分析 close_pending_calls",&[polaris_owner_range(file,31,42)]) {
        assert_eq!(polaris_owner_exact(&text,compact,&source,file,31,42),12);
        assert_eq!(polaris_owner_exact(&text,compact,&source,file,23,28),0,"Rust self unexpectedly changed: {text}");
    }
}
