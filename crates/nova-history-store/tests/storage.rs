use nova_history_store as h;
use serde_json::{json,Value};

#[test]
fn user_followups_start_at_last_exact_human_prompt() {
    let root = tempfile::tempdir().unwrap();
    let mut db = h::initialize(root.path()).unwrap();
    let mut original = thread("review", 0);
    original["items"] = json!([
        {"id":1,"type":"user","text":"task"},
        {"id":2,"type":"user","text":"previous"},
        {"id":3,"type":"user","text":" task\n"},
        {"id":4,"type":"assistant","text":"suggestion"},
        {"id":5,"type":"user","text":"correction","ts":22},
        {"id":6,"type":"assistant","text":"task"},
        {"id":7,"type":"user","text":"later"}
    ]);
    let tx = db.transaction().unwrap();
    h::put(&tx, &original).unwrap();
    tx.commit().unwrap();
    assert_eq!(h::user_followups(&db, "review", "task", 1).unwrap(), vec![("correction".into(), 22)]);
    assert!(h::user_followups(&db, "review", "missing", 4).unwrap().is_empty());
    assert!(h::user_followups(&db, "review", "suggestion", 4).unwrap().is_empty());
}

fn row(id:usize)->Value{
    json!({"id":if id<2{1}else{id},"ts":1_000_000-id,"type":if id%3==0{"tool"}else if id%3==1{"assistant"}else{"user"},
      "text":if id%3==0{"只在工具中"}else{"中文与 Unicode Sample"},"content":["真实原文"],"toolCallId":"t"})
}
fn thread(id:&str,count:usize)->Value{
    json!({"id":id,"cwd":"/临时/proj","title":"真实测试","createdAt":1,"updatedAt":2,"agentKind":"lyra",
      "parentThreadId":"p","stageSourceThreadId":"s","acpSessionId":"unchanged",
      "items":(0..count).map(row).collect::<Vec<_>>()})
}
#[test]
fn exact_payload_order_direct_seek_and_stale_cursor(){
    let root=tempfile::tempdir().unwrap();let mut db=h::initialize(root.path()).unwrap();
    let original=thread("t",1001);
    let tx=db.transaction().unwrap();h::put(&tx,&original).unwrap();h::verify(&tx,&original).unwrap();tx.commit().unwrap();
    assert_eq!(h::full(&db,"t").unwrap().unwrap(),original);
    assert!(h::catalog(&db).unwrap()[0].get("items").is_none());
    let first=h::around(&db,"t",1,96).unwrap().unwrap();
    assert_eq!(first.items.len(),96);assert_eq!(first.items[0]["id"],1);assert!(first.history_before.is_none());
    assert!(first.items.iter().any(|r|r["type"]=="tool"&&r["deferred"]==true));
    assert_eq!(h::raw(&db,"t",&[1,1]).unwrap().len(),2);
    let next=h::page_after(&db,"t",first.history_after.unwrap(),96).unwrap().unwrap();assert_eq!(next.items[0]["id"],96);
    let mid=h::around(&db,"t",500,96).unwrap().unwrap();assert_eq!(mid.items[32]["id"],500);
    let prior=h::page(&db,"t",mid.history_before,96).unwrap().unwrap();assert_eq!(prior.items.last().unwrap()["id"],467);
    let latest=h::page(&db,"t",None,96).unwrap().unwrap();assert_eq!(latest.items.last().unwrap()["id"],1000);assert!(latest.history_after.is_none());
    let cursor=latest.history_before;
    assert!(h::around(&db,"t",99_999,96).unwrap().is_none());
    let plan:String=db.query_row("EXPLAIN QUERY PLAN SELECT seq FROM events WHERE thread_id='t' AND item_id='1' ORDER BY seq LIMIT 1",[],|r|r.get(3)).unwrap();
    assert!(plan.contains("COVERING INDEX events_anchor"),"{plan}");
    let tx=db.transaction().unwrap();h::put(&tx,&thread("t",8)).unwrap();tx.commit().unwrap();
    assert!(h::page(&db,"t",cursor,96).unwrap_err().to_string().contains(h::STALE));
}
#[test]
fn staged_data_waits_for_validation_and_live_saves_and_deletes_win(){
    let tmp=tempfile::tempdir().unwrap();let mut w=h::initialize(tmp.path()).unwrap();
    let r=h::open(tmp.path()).unwrap();
    let mut frame=thread("t",2);
    let tx=w.transaction().unwrap();assert_eq!(h::begin_import(&tx,&frame,"old").unwrap(),Some(0));
    assert!(h::import_batch(&tx,&frame,0,"old").unwrap());tx.commit().unwrap();
    assert!(h::catalog(&r).unwrap().is_empty());assert!(h::full(&r,"t").unwrap().is_none());
    assert!(h::page(&r,"t",None,96).unwrap().is_none());assert!(h::raw(&r,"t",&[1]).unwrap().is_empty());
    assert!(h::around(&r,"t",1,96).unwrap().is_none());
    drop(w);let mut w=h::open(tmp.path()).unwrap();
    let tx=w.transaction().unwrap();assert_eq!(h::begin_import(&tx,&frame,"old").unwrap(),Some(2));
    h::put(&tx,&thread("t",4)).unwrap();assert!(!h::finish_import(&tx,&frame,2,"old").unwrap());tx.commit().unwrap();
    assert_eq!(h::full(&r,"t").unwrap().unwrap(),thread("t",4));
    frame["id"]=json!("cutover");
    let tx=w.transaction().unwrap();assert_eq!(h::begin_import(&tx,&frame,"old").unwrap(),Some(0));
    assert!(h::import_batch(&tx,&frame,0,"old").unwrap());tx.commit().unwrap();
    let tx=w.transaction().unwrap();assert_eq!(h::begin_import(&tx,&frame,"new").unwrap(),Some(0));
    assert!(h::import_batch(&tx,&frame,0,"new").unwrap());assert!(h::finish_import(&tx,&frame,2,"new").unwrap());
    h::mark_complete(&tx).unwrap();tx.commit().unwrap();
    assert!(h::complete(&r).unwrap());assert_eq!(h::full(&r,"cutover").unwrap(),Some(frame.clone()));
    let tx=w.transaction().unwrap();h::delete(&tx,"cutover").unwrap();assert_eq!(h::begin_import(&tx,&frame,"new").unwrap(),None);tx.commit().unwrap();
    assert!(h::full(&r,"cutover").unwrap().is_none());
}
#[test]
fn one_append_writes_one_row_and_keeps_stable_pages(){
    let root=tempfile::tempdir().unwrap();let mut w=h::initialize(root.path()).unwrap();let r=h::open(root.path()).unwrap();
    let tx=w.transaction().unwrap();h::put(&tx,&thread("a",1000)).unwrap();tx.commit().unwrap();
    let old=h::page(&r,"a",None,96).unwrap().unwrap();
    w.execute_batch("CREATE TEMP TABLE stats(k TEXT); CREATE TEMP TRIGGER record_ins AFTER INSERT ON events BEGIN INSERT INTO stats VALUES('add'); END; CREATE TEMP TRIGGER record_upd AFTER UPDATE ON events BEGIN INSERT INTO stats VALUES('update'); END;").unwrap();
    let mut next=thread("a",0);next["items"]=json!([row(1000)]);
    let tx=w.transaction().unwrap();h::put_suffix(&tx,&next,1000).unwrap();
    assert_eq!(h::page(&r,"a",None,96).unwrap().unwrap().items.last().unwrap()["id"],999);tx.commit().unwrap();
    assert_eq!(w.query_row("SELECT count(*) FROM stats",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(w.query_row("SELECT k FROM stats",[],|r|r.get::<_,String>(0)).unwrap(),"add");
    let new=h::page(&r,"a",None,96).unwrap().unwrap();assert_eq!(new.history_revision,old.history_revision);
    assert!(h::page(&r,"a",old.history_before,96).is_ok());
}
#[test]
fn unicode_and_bot_private_cannot_be_discovered_via_fts(){
    let root=tempfile::tempdir().unwrap();let mut db=h::initialize(root.path()).unwrap();
    let mut private=thread("brain",6);private["botBrain"]=json!(true);
    private["title"]=json!("不可泄露标题");private["items"][1]["text"]=json!("中文 private-only");
    let tx=db.transaction().unwrap();h::put(&tx,&thread("visible",6)).unwrap();h::put(&tx,&private).unwrap();tx.commit().unwrap();
    assert_eq!(h::search_candidates(&db,"中文").unwrap(),vec!["visible"]);
    assert_eq!(h::search_candidates(&db,"Unicode sample").unwrap(),vec!["visible"]);
    for q in ["private-only","不可泄露","只在工具中"]{assert!(h::search_candidates(&db,q).unwrap().is_empty());}
    assert_eq!(h::full(&db,"brain").unwrap().unwrap(),private);
}

#[cfg(unix)]
#[test]
fn stage_kill_actor(){
    let Some(root)=std::env::var_os("NOVA_STAGE_ACTOR_TEMP") else{return;};
    let root=std::path::PathBuf::from(root);
    let mut db=h::open(&root).unwrap();
    let frame=thread("killed",128);
    let tx=db.transaction().unwrap();
    assert_eq!(h::begin_import(&tx,&frame,"same-source").unwrap(),Some(0));
    assert!(h::import_batch(&tx,&frame,0,"same-source").unwrap());tx.commit().unwrap();
    std::fs::write(root.join("test-ready"),b"staged").unwrap();
    loop {std::thread::sleep(std::time::Duration::from_secs(1));}
}
#[cfg(unix)]
#[test]
fn child_killed_after_committed_stage_may_resume_without_exposing_partial_history(){
    let temp=tempfile::tempdir().unwrap();let root=temp.path();
    let mut db=h::initialize(root).unwrap();
    let mut child=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","stage_kill_actor"])
      .env("NOVA_STAGE_ACTOR_TEMP",root).stdout(std::process::Stdio::null()).spawn().unwrap();
    let marker=root.join("test-ready");
    let deadline=std::time::Instant::now()+std::time::Duration::from_secs(8);
    while !marker.exists()&&std::time::Instant::now()<deadline{
        if child.try_wait().unwrap().is_some(){panic!("staging test helper failed");}
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();child.wait().unwrap();
    assert!(marker.exists());
    assert!(h::catalog(&db).unwrap().is_empty());assert!(h::page(&db,"killed",None,96).unwrap().is_none());
    assert!(h::around(&db,"killed",1,96).unwrap().is_none());assert!(h::raw(&db,"killed",&[1]).unwrap().is_empty());
    let full=thread("killed",512);
    let mut frame=full.clone();frame["items"]=Value::Array(full["items"].as_array().unwrap()[128..].to_vec());
    let tx=db.transaction().unwrap();assert_eq!(h::begin_import(&tx,&frame,"same-source").unwrap(),Some(128));
    assert!(h::import_batch(&tx,&frame,128,"same-source").unwrap());
    assert!(h::finish_import(&tx,&frame,512,"same-source").unwrap());tx.commit().unwrap();
    assert_eq!(h::full(&db,"killed").unwrap().unwrap(),full);
}
