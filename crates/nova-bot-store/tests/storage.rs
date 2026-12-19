use nova_bot_store::{execute, open, Op};
use rusqlite::Connection;
use serde_json::{json, Value};
fn run(db: &mut Connection, op: Value) -> anyhow::Result<Value> {
    execute(db, serde_json::from_value::<Op>(op)?)
}
fn write(
    db: &mut Connection,
    id: &str,
    rev: Option<i64>,
    notes: Vec<Value>,
) -> anyhow::Result<Value> {
    run(
        db,
        json!({"kind":"commit","id":id,"expected":rev,"body":{"id":id,"name":id,"revision":rev.unwrap_or(0)+1,"memory":["private"],"context":["private"]},"wake":false,"changes":[],"append":notes}),
    )
}
#[test]
fn tail_older_receipt_restart_and_isolation() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    write(
        &mut db,
        "A",
        None,
        (0..10000)
            .map(|i| json!({"id":format!("a{i}"),"text":format!("line{i}"),"role":"user"}))
            .collect(),
    )?;
    write(&mut db, "B", None, vec![json!({"id":"a0","text":"B"})])?;
    drop(db);
    let mut db = open(folder.path())?;
    let idx = run(&mut db, json!({"kind":"index"}))?;
    assert_eq!(
        idx,
        json!([{"id":"A","name":"A","wake":false},{"id":"B","name":"B","wake":false}])
    );
    let snap = run(&mut db, json!({"kind":"read","id":"A"}))?;
    assert_eq!(snap["total"], 10000);
    assert_eq!(snap["bot"]["lines"].as_array().unwrap().len(), 32);
    assert_eq!(snap["bot"]["lines"][0]["id"], "a9968");
    let older = run(
        &mut db,
        json!({"kind":"page","id":"A","revision":1,"before":9968}),
    )?;
    assert_eq!(older.as_array().unwrap().len(), 32);
    assert_eq!(older[31]["id"], "a9967");
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":"A","line":"a0"}))?["text"],
        "line0"
    );
    assert!(run(
        &mut db,
        json!({"kind":"page","id":"B","revision":1,"before":9968})
    )
    .is_err());
    run(&mut db, json!({"kind":"remove","id":"A","expected":1}))?;
    assert!(run(&mut db, json!({"kind":"line","id":"A","line":"a0"}))?.is_null());
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":"B","line":"a0"}))?["text"],
        "B"
    );
    Ok(())
}
#[test]
fn stale_revision_replayed_line_and_bad_mutation_roll_back_every_part() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    write(&mut db, "A", None, vec![json!({"id":"one","text":"Hi"})])?;
    let mut second = open(folder.path())?;
    write(&mut db, "A", Some(1), vec![json!({"id":"two"})])?;
    assert!(write(&mut second, "A", Some(1), vec![]).is_err());
    assert!(write(
        &mut db,
        "A",
        Some(2),
        vec![json!({"id":"three"}), json!({"id":"one"})]
    )
    .is_err());
    assert!(run(&mut db,json!({"kind":"commit","id":"A","expected":2,"body":{"name":"x","id":"A","revision":3},"wake":true,"changes":[{"seq":0,"row":{"id":"two"}}],"append":[]})).is_err());
    assert!(run(&mut db, json!({"kind":"line","id":"A","line":"three"}))?.is_null());
    let s = run(&mut db, json!({"kind":"read","id":"A"}))?;
    assert_eq!(s["bot"]["name"], "A");
    assert_eq!(s["bot"]["revision"], 2);
    assert_eq!(s["total"], 2);
    run(
        &mut db,
        json!({"kind":"commit","id":"A","expected":2,"body":{"name":"A","id":"A","revision":3},"wake":false,"changes":[{"seq":1,"row":{"id":"two","filesForwarded":true}}],"append":[]}),
    )?;
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":"A","line":"two"}))?["filesForwarded"],
        true
    );
    Ok(())
}
#[test]
fn disk_full_is_atomic() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    write(&mut db, "A", None, vec![])?;
    let pages: i64 = db.pragma_query_value(None, "page_count", |r| r.get(0))?;
    db.pragma_update(None, "max_page_count", pages)?;
    assert!(write(
        &mut db,
        "A",
        Some(1),
        vec![json!({"id":"pending","text":"x".repeat(512000)})]
    )
    .is_err());
    let snap = run(&mut db, json!({"kind":"read","id":"A"}))?;
    assert_eq!(snap["total"], 0);
    assert_eq!(snap["bot"]["revision"], 1);
    Ok(())
}
