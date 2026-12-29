use nova_bot_store::{execute, open, Op};
use rusqlite::Connection;
use serde_json::{json, Value};
fn run(db: &mut Connection, op: Value) -> anyhow::Result<Value> {
    execute(db, serde_json::from_value::<Op>(op)?)
}
fn grant(db: &mut Connection, scope: &str) -> anyhow::Result<String> {
    Ok(run(db,json!({"kind":"prepareCreate","scope":scope}))?.as_str().unwrap().to_owned())
}
fn write(
    db: &mut Connection,
    id: &str,
    rev: Option<i64>,
    notes: Vec<Value>,
) -> anyhow::Result<Value> {
    run(
        db,
        json!({"kind":"commit","id":id,"expected":rev,"scope":rev.is_none().then_some("local"),"body":{"id":id,"name":id,"revision":rev.unwrap_or(0)+1,"memory":["private"],"context":["private"]},"wake":false,"changes":[],"append":notes}),
    )
}
#[test]
fn tail_older_receipt_restart_and_isolation() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    let a = grant(&mut db,"local")?;
    let b = grant(&mut db,"local")?;
    write(
        &mut db,
        &a,
        None,
        (0..10000)
            .map(|i| json!({"id":format!("a{i}"),"text":format!("line{i}"),"role":"user"}))
            .collect(),
    )?;
    write(&mut db, &b, None, vec![json!({"id":"a0","text":"B"})])?;
    drop(db);
    let mut db = open(folder.path())?;
    let idx = run(&mut db, json!({"kind":"index"}))?;
    assert_eq!(
        idx,
        json!([{"id":a,"name":a,"wake":false},{"id":b,"name":b,"wake":false}])
    );
    let snap = run(&mut db, json!({"kind":"read","id":a}))?;
    assert_eq!(snap["total"], 10000);
    assert_eq!(snap["bot"]["lines"].as_array().unwrap().len(), 32);
    assert_eq!(snap["bot"]["lines"][0]["id"], "a9968");
    let older = run(
        &mut db,
        json!({"kind":"page","id":a,"revision":1,"before":9968}),
    )?;
    assert_eq!(older.as_array().unwrap().len(), 32);
    assert_eq!(older[31]["id"], "a9967");
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":a,"line":"a0"}))?["text"],
        "line0"
    );
    assert!(run(
        &mut db,
        json!({"kind":"page","id":b,"revision":1,"before":9968})
    )
    .is_err());
    run(&mut db, json!({"kind":"remove","id":a,"expected":1}))?;
    assert!(run(&mut db, json!({"kind":"line","id":a,"line":"a0"}))?.is_null());
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":b,"line":"a0"}))?["text"],
        "B"
    );
    Ok(())
}
#[test]
fn stale_revision_replayed_line_and_bad_mutation_roll_back_every_part() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    let a = grant(&mut db,"local")?;
    write(&mut db, &a, None, vec![json!({"id":"one","text":"Hi"})])?;
    let mut second = open(folder.path())?;
    write(&mut db, &a, Some(1), vec![json!({"id":"two"})])?;
    assert!(write(&mut second, &a, Some(1), vec![]).is_err());
    assert!(write(
        &mut db,
        &a,
        Some(2),
        vec![json!({"id":"three"}), json!({"id":"one"})]
    )
    .is_err());
    assert!(run(&mut db,json!({"kind":"commit","id":a,"expected":2,"body":{"name":"x","id":a,"revision":3},"wake":true,"changes":[{"seq":0,"row":{"id":"two"}}],"append":[]})).is_err());
    assert!(run(&mut db, json!({"kind":"line","id":a,"line":"three"}))?.is_null());
    let s = run(&mut db, json!({"kind":"read","id":a}))?;
    assert_eq!(s["bot"]["name"], a);
    assert_eq!(s["bot"]["revision"], 2);
    assert_eq!(s["total"], 2);
    run(
        &mut db,
        json!({"kind":"commit","id":a,"expected":2,"body":{"name":a,"id":a,"revision":3},"wake":false,"changes":[{"seq":1,"row":{"id":"two","filesForwarded":true}}],"append":[]}),
    )?;
    assert_eq!(
        run(&mut db, json!({"kind":"line","id":a,"line":"two"}))?["filesForwarded"],
        true
    );
    Ok(())
}
#[test]
fn disk_full_is_atomic() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let mut db = open(folder.path())?;
    let a = grant(&mut db,"local")?;
    write(&mut db, &a, None, vec![])?;
    let pages: i64 = db.pragma_query_value(None, "page_count", |r| r.get(0))?;
    db.pragma_update(None, "max_page_count", pages)?;
    assert!(write(
        &mut db,
        &a,
        Some(1),
        vec![json!({"id":"pending","text":"x".repeat(512000)})]
    )
    .is_err());
    let snap = run(&mut db, json!({"kind":"read","id":a}))?;
    assert_eq!(snap["total"], 0);
    assert_eq!(snap["bot"]["revision"], 1);
    Ok(())
}

fn initial(db:&mut Connection,id:&str,scope:Option<&str>,lines:Vec<Value>)->anyhow::Result<Value>{
    run(db,json!({"kind":"commit","id":id,"expected":null,"scope":scope,
        "body":{"id":id,"name":"new bot","revision":1},"wake":false,"changes":[],"append":lines}))
}
fn ticket_count(db:&Connection)->anyhow::Result<i64>{
    Ok(db.query_row("SELECT count(*) FROM bot_create_ticket",[],|r|r.get(0))?)
}
#[test]
fn creation_grants_are_bound_atomic_single_use_and_deleted_ids_never_reappear() -> anyhow::Result<()> {
    let folder=tempfile::tempdir()?;
    let mut db=open(folder.path())?;
    let relay_a=format!("relay-{}", "a".repeat(64));
    let relay_b=format!("relay-{}", "b".repeat(64));
    let id=grant(&mut db,&relay_a)?;
    assert!(initial(&mut db,&id,None,vec![]).is_err());
    assert!(initial(&mut db,&id,Some(&relay_b),vec![]).is_err());
    assert!(initial(&mut db,&id,Some("local"),vec![]).is_err());
    assert_eq!(ticket_count(&db)?,1);
    // A failing initial write must not consume the grant.
    assert!(initial(&mut db,&id,Some(&relay_a),vec![json!({"id":"x"}),json!({"id":"x"})]).is_err());
    assert_eq!(ticket_count(&db)?,1);
    let mut other=open(folder.path())?;
    initial(&mut db,&id,Some(&relay_a),vec![json!({"id":"history","text":"deleted"} )])?;
    assert_eq!(ticket_count(&db)?,0);
    assert!(initial(&mut other,&id,Some(&relay_a),vec![]).is_err());
    run(&mut db,json!({"kind":"remove","id":id,"expected":1}))?;
    assert!(initial(&mut other,&id,Some(&relay_a),vec![]).is_err());
    assert!(run(&mut db,json!({"kind":"read","id":id}))?.is_null());
    assert!(run(&mut db,json!({"kind":"line","id":id,"line":"history"}))?.is_null());
    assert_eq!(ticket_count(&db)?,0); // no deletion tombstone
    let fresh=grant(&mut db,&relay_a)?;
    assert_ne!(fresh,id);
    initial(&mut db,&fresh,Some(&relay_a),vec![])?;
    assert_eq!(ticket_count(&db)?,0);
    Ok(())
}
#[test]
fn creation_grants_cancel_expire_and_have_bounded_slots() -> anyhow::Result<()> {
    let folder=tempfile::tempdir()?;
    let mut db=open(folder.path())?;
    let first=grant(&mut db,"local")?;
    run(&mut db,json!({"kind":"cancelCreate","id":first,"scope":format!("relay-{}", "b".repeat(64))}))?;
    assert_eq!(ticket_count(&db)?,1);
    run(&mut db,json!({"kind":"cancelCreate","id":first,"scope":"local"}))?;
    assert!(initial(&mut db,&first,Some("local"),vec![]).is_err());
    let expired=grant(&mut db,"local")?;
    db.execute("UPDATE bot_create_ticket SET expires_at=0 WHERE id=?1",[&expired])?;
    assert!(initial(&mut db,&expired,Some("local"),vec![]).is_err());
    for _ in 0..8 {grant(&mut db,"local")?;}
    assert!(grant(&mut db,"local").is_err());
    assert_eq!(ticket_count(&db)?,8);
    assert!(grant(&mut db,"untrusted-client").is_err());
    for i in 0..15 {
        let scope=format!("relay-{i:064x}");
        for _ in 0..8 {grant(&mut db,&scope)?;}
    }
    assert_eq!(ticket_count(&db)?,128);
    assert!(grant(&mut db,&format!("relay-{:064x}", 100)).is_err());
    db.execute("UPDATE bot_create_ticket SET expires_at=0",[])?;
    let fresh=grant(&mut db,"local")?;
    assert_eq!(ticket_count(&db)?,1);
    initial(&mut db,&fresh,Some("local"),vec![])?;
    assert_eq!(ticket_count(&db)?,0);
    Ok(())
}


// Exact old production SQLite schema, as shipped before creation grants.
// Opening the real existing file must preserve rows, history and revision;
// no backfilled authorization may make a legacy deleted ID creatable.
#[test]
fn legacy_bot_database_migrates_without_losing_history_or_authorizing_old_ids() -> anyhow::Result<()> {
    let folder=tempfile::tempdir()?;
    let old_dir=folder.path().join("personal-bots");
    std::fs::create_dir_all(&old_dir)?;
    let legacy=Connection::open(old_dir.join("history.sqlite"))?;
    legacy.execute_batch("
        PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS bot (
        id TEXT PRIMARY KEY, name TEXT NOT NULL, revision INTEGER NOT NULL, total INTEGER NOT NULL,
        wake INTEGER NOT NULL, body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS line (
        bot TEXT NOT NULL REFERENCES bot(id) ON DELETE CASCADE, seq INTEGER NOT NULL, id TEXT NOT NULL,
        body TEXT NOT NULL, PRIMARY KEY(bot,seq), UNIQUE(bot,id)) WITHOUT ROWID;")?;
    let a="f40a1fa1-0000-4000-8000-000000000001";
    let b="f40a1fa1-0000-4000-8000-000000000002";
    let a_body=json!({"id":a,"name":"Old A","revision":7,"memory":["A synthetic memory"],
        "context":["A synthetic context"],"pending":"old-pending"});
    let b_body=json!({"id":b,"name":"Old B","revision":3,"memory":["B synthetic memory"]});
    let a_line=json!({"id":"shared-line","role":"user","text":"A old line"});
    let a_answer=json!({"id":"a-answer","role":"assistant","text":"A old answer"});
    let b_line=json!({"id":"shared-line","role":"user","text":"B old line"});
    for (id,name,rev,wake,body,lines) in [
        (a,"Old A",7,1,&a_body,vec![&a_line,&a_answer]),
        (b,"Old B",3,0,&b_body,vec![&b_line]),
    ]{
        legacy.execute("INSERT INTO bot(id,name,revision,total,wake,body) VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![id,name,rev,lines.len() as i64,wake,body.to_string()])?;
        for (seq,line) in lines.iter().enumerate(){
            legacy.execute("INSERT INTO line(bot,seq,id,body) VALUES(?1,?2,?3,?4)",
                rusqlite::params![id,seq as i64,line["id"].as_str().unwrap(),line.to_string()])?;
        }
    }
    assert_eq!(legacy.query_row("SELECT count(*) FROM sqlite_master WHERE name='bot_create_ticket'",[],|r|r.get::<_,i64>(0))?,0);
    drop(legacy);
    // Simultaneous first access from two host renderers can both open the old
    // DB. CREATE IF NOT EXISTS must be repeatable, not corrupt the old rows.
    let start=std::sync::Barrier::new(2);
    std::thread::scope(|scope|->anyhow::Result<()>{
        let first=scope.spawn(||{start.wait();open(folder.path()).map(drop)});
        let second=scope.spawn(||{start.wait();open(folder.path()).map(drop)});
        first.join().unwrap()?;second.join().unwrap()?;Ok(())
    })?;
    let mut db=open(folder.path())?;
    assert_eq!(ticket_count(&db)?,0);
    assert_eq!(run(&mut db,json!({"kind":"index"}))?,json!([
        {"id":a,"name":"Old A","wake":true},{"id":b,"name":"Old B","wake":false}]));
    let old=run(&mut db,json!({"kind":"read","id":a}))?;
    let mut expected_body=a_body.clone();
    expected_body["lines"]=json!([a_line,a_answer]);
    assert_eq!(old,json!({"bot":expected_body,"total":2}));
    assert_eq!(run(&mut db,json!({"kind":"page","id":a,"revision":7,"before":2}))?,
        json!([a_line,a_answer]));
    assert_eq!(run(&mut db,json!({"kind":"line","id":b,"line":"shared-line"}))?,b_line);
    // Existing rows can still be updated with their existing CAS revision,
    // without requesting a new grant or altering another Bot's lines.
    let mut revised=a_body.clone();revised["revision"]=json!(8);revised["name"]=json!("Old A updated");
    run(&mut db,json!({"kind":"commit","id":a,"expected":7,"body":revised,"wake":false,
        "changes":[],"append":[{"id":"a-new","text":"updated after migration"}]}))?;
    assert_eq!(run(&mut db,json!({"kind":"read","id":a}))?["bot"]["revision"],8);
    assert_eq!(run(&mut db,json!({"kind":"read","id":a}))?["total"],3);
    run(&mut db,json!({"kind":"remove","id":a,"expected":8}))?;
    assert!(initial(&mut db,a,None,vec![]).is_err());
    assert!(initial(&mut db,a,Some("local"),vec![]).is_err());
    assert!(run(&mut db,json!({"kind":"line","id":a,"line":"shared-line"}))?.is_null());
    assert_eq!(ticket_count(&db)?,0);
    let fresh=grant(&mut db,"local")?;
    assert_ne!(fresh,a);assert_ne!(fresh,b);
    initial(&mut db,&fresh,Some("local"),vec![])?;
    drop(db);
    let mut db=open(folder.path())?;
    assert!(run(&mut db,json!({"kind":"read","id":a}))?.is_null());
    let mut b_expected=b_body;b_expected["lines"]=json!([b_line]);
    assert_eq!(run(&mut db,json!({"kind":"read","id":b}))?,json!({"bot":b_expected,"total":1}));
    assert_eq!(run(&mut db,json!({"kind":"read","id":fresh}))?["bot"]["id"],fresh);
    assert_eq!(ticket_count(&db)?,0);
    Ok(())
}
