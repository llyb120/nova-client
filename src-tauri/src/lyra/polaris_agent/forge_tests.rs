//! Fixed-selector replay. These are actual native edits, not model-quality tests.
use crate::lyra::edit::edit;
use crate::nova_tools_native::context::explore::{Selection, Workspace};
use serde_json::json;
use std::fs;

#[test]
fn forge_caller_round_trip_uses_existing_edit_constraints() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let caller = "from .delivery import deliver as ship\ndef checkout():\n    return ship()\n";
    let target = "def deliver():\n    return 42\n";
    let decoy = "def checkout(other):\n    return other.deliver()\n";
    let files = ["app.py", "delivery.py", "other.py"];
    for (file, body) in files.iter().zip([caller, target, decoy]) {
        fs::write(root.join(file), body).unwrap();
    }
    let ws = Workspace::open(root, None, &files.map(String::from)).unwrap();
    let b = ws.edit_briefing("调整配送方式并同步接入处", &[]);
    let sel = Selection {
        file: "delivery.py".into(),
        symbols: vec!["deliver".into()],
        ..Default::default()
    };
    let out = ws
        .assemble_for_edit(&[sel], &[], &b.evidence, &b.edit_links)
        .unwrap()
        .text;
    assert!(
        out.contains("return ship()") && out.contains(target) && !out.contains("other.deliver()")
    );
    let apply = |old: &str, new: &str| json!({"oldText":old,"newText":new});
    let change = apply("def deliver():", "def deliver(cost):");
    let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
    assert!(edit(
        root,
        "delivery.py",
        json!([change, apply("return 404", "return cost")])
    )
    .is_err());
    assert_eq!(read("delivery.py"), target);
    edit(
        root,
        "delivery.py",
        json!([change, apply("return 42", "return cost")]),
    )
    .unwrap();
    assert_eq!(read("delivery.py"), "def deliver(cost):\n    return cost\n");
    let update = || {
        edit(
            root,
            "app.py",
            json!([apply("return ship()", "return ship(42)")]),
        )
    };
    std::thread::scope(|s| {
        let first = s.spawn(update);
        let second = s.spawn(update);
        assert_ne!(
            first.join().unwrap().is_ok(),
            second.join().unwrap().is_ok()
        );
    });
    assert!(update().is_err());
    assert_eq!(read("app.py"), caller.replace("ship()", "ship(42)"));
    assert_eq!(read("other.py"), decoy);
}

#[test]
fn forge_native_snapshot_rejects_byte_change_before_edit() {
    use crate::lyra::edit::{check_expected_snapshot, edit_at_snapshot};
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let original = "def deliver():\n    return 42\n";
    let changed = original.replace('\n', "\r\n");
    let hash = format!("{:x}", Sha256::digest(original.as_bytes()));
    fs::write(path.join("delivery.py"), &changed).unwrap();
    let edits = json!([{"oldText":"return 42","newText":"return 7"}]);
    assert!(check_expected_snapshot(changed.as_bytes(), Some(&hash)).is_err());
    assert!(edit_at_snapshot(path, "delivery.py", edits.clone(), Some(&hash)).is_err());
    assert_eq!(
        fs::read(path.join("delivery.py")).unwrap(),
        changed.as_bytes()
    );
    let latest = format!("{:x}", Sha256::digest(changed.as_bytes()));
    edit_at_snapshot(path, "delivery.py", edits, Some(&latest)).unwrap();
    assert_eq!(
        fs::read_to_string(path.join("delivery.py")).unwrap(),
        changed.replace("return 42", "return 7")
    );
}

#[test]
fn forge_guarded_rollback_preserves_later_native_edit() {
    use crate::lyra::edit::{edit_at_snapshot, restore_guarded_snapshot};
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("work.py");
    fs::write(&file, "first").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"first"));
    let result = edit_at_snapshot(
        dir.path(),
        "work.py",
        json!([{"oldText":"first","newText":"second"}]),
        Some(&hash),
    )
    .unwrap();
    let post = result["details"]["snapshotAfter"].as_str().unwrap();
    edit(
        dir.path(),
        "work.py",
        json!([{"oldText":"second","newText":"third"}]),
    )
    .unwrap();
    assert!(restore_guarded_snapshot(None, "work.py", &file, b"first", post).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "third");
}

/// Record coverage of fixed call sites in Nova itself. No provider, no generated edits.
#[test]
#[ignore = "local corpus measurement; run with --ignored --nocapture"]
fn forge_nova_source_replay() {
    let dir = tempfile::tempdir().unwrap();
    let file = "edit.rs";
    fs::write(dir.path().join(file), include_str!("../edit.rs")).unwrap();
    let mut summary = [0usize; 4];
    for (name, caller) in [
        ("detect_line_ending", "render_edit"),
        ("normalize_to_lf", "render_edit"),
        ("line_similarity", "best_match_line"),
        ("best_match_line", "not_found_error"),
        ("parse_edit_input", "edit"),
        ("generate_display_diff", "generate_diff"),
        ("line_spans", "apply_edits"),
        ("not_found_error", "apply_edits"),
    ] {
        let task = format!("调整 {name} 的接口，确保所有直接使用方兼容");
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let sel = Selection {
            file: file.into(),
            symbols: vec![name.into()],
            ..Default::default()
        };
        let choices = std::slice::from_ref(&sel);
        let a = ws.briefing(&task, &[]);
        let b = ws.edit_briefing(&task, &[]);
        assert_eq!(a.text, b.text);
        let base = ws.assemble_focused(choices, &[], &a.evidence).unwrap().text;
        let pilot = ws
            .assemble_for_edit(choices, &[], &b.evidence, &b.edit_links)
            .unwrap()
            .text;
        let marker = format!("fn {caller}(");
        let hit = |text: &str| usize::from(text.contains(&marker));
        let row = [hit(&base), hit(&pilot), base.len(), pilot.len()];
        println!("{name} -> {caller}: {row:?}");
        for (total, val) in summary.iter_mut().zip(row) {
            *total += val;
        }
        assert!(pilot.starts_with(&base));
    }
    println!("covered baseline/pilot, bytes baseline/pilot: {summary:?}");
}
