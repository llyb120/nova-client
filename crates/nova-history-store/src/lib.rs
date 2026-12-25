//! Authoritative ordinary histories; the page API is never used to reconstruct model inputs.
use anyhow::{anyhow,bail,Context,Result};
use rusqlite::{params,Connection,OpenFlags,OptionalExtension,Transaction};
use serde::{Serialize,Deserialize};
use serde_json::{json,Value};
use std::{fs,path::Path};

pub use rusqlite;
pub use rusqlite::TransactionBehavior;
pub const DIR:&str="session-history";
pub const DB:&str="history.sqlite";
pub const PAGE:usize=96;
pub const STALE:&str="历史已更新，请重试";
const VERSION:i64=1;
const SCHEMA:&str=r#"
CREATE TABLE control (name TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE sessions (
  id TEXT PRIMARY KEY, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  cwd TEXT NOT NULL, parent TEXT, stage_source TEXT, agent TEXT NOT NULL,
  revision TEXT NOT NULL, item_count INTEGER NOT NULL,
  title_folded TEXT NOT NULL, metadata TEXT NOT NULL, ready INTEGER NOT NULL DEFAULT 1,
  source_stamp TEXT
) WITHOUT ROWID;
CREATE INDEX sessions_recent ON sessions(updated_at DESC,id);
CREATE INDEX sessions_project ON sessions(cwd,updated_at DESC);
CREATE INDEX sessions_parent ON sessions(parent,created_at);
CREATE TABLE tombstones(id TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE events (
  thread_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL, item_id TEXT NOT NULL, kind TEXT NOT NULL, ts INTEGER NOT NULL,
  summary TEXT, payload TEXT NOT NULL, PRIMARY KEY(thread_id,seq)
) WITHOUT ROWID;
CREATE INDEX events_anchor ON events(thread_id,item_id);
CREATE INDEX events_turns ON events(thread_id,seq) WHERE kind='turn';
CREATE TABLE searchable (
  ordinal INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, seq INTEGER NOT NULL, text TEXT NOT NULL,
  UNIQUE(thread_id,seq), FOREIGN KEY(thread_id,seq) REFERENCES events(thread_id,seq) ON DELETE CASCADE
);
CREATE VIRTUAL TABLE text_search USING fts5(text,content='searchable',content_rowid='ordinal',tokenize='trigram case_sensitive 1');
CREATE TRIGGER search_insert AFTER INSERT ON searchable BEGIN
  INSERT INTO text_search(rowid,text) VALUES(new.ordinal,new.text);
END;
CREATE TRIGGER search_remove AFTER DELETE ON searchable BEGIN
  INSERT INTO text_search(text_search,rowid,text) VALUES('delete',old.ordinal,old.text);
END;
CREATE TRIGGER search_update AFTER UPDATE OF text ON searchable BEGIN
  INSERT INTO text_search(text_search,rowid,text) VALUES('delete',old.ordinal,old.text);
  INSERT INTO text_search(rowid,text) VALUES(new.ordinal,new.text);
END;
"#;

fn configure(db:&Connection)->Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(3))?;
    db.pragma_update(None,"foreign_keys","ON")?;
    db.pragma_update(None,"synchronous","FULL")?;
    Ok(())
}

pub fn initialize(root:&Path)->Result<Connection> {
    fs::create_dir_all(root.join(DIR))?;
    let mut db=Connection::open(root.join(DIR).join(DB))?;
    configure(&db)?;
    let mode:String=db.query_row("PRAGMA journal_mode=WAL",[],|r|r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {bail!("用户数据目录不支持 SQLite WAL");}
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match version(&tx)? {
        0=>{tx.execute_batch(SCHEMA)?;tx.pragma_update(None,"user_version",VERSION)?;},
        VERSION=>{},
        _=>bail!("未知会话数据库版本，原文件未修改"),
    }
    tx.commit()?;
    Ok(db)
}

fn version(db:&Connection)->Result<i64> {
    Ok(db.pragma_query_value(None,"user_version",|r|r.get(0))?)
}

pub fn open(root:&Path)->Result<Connection> {
    let db=Connection::open_with_flags(root.join(DIR).join(DB),OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    configure(&db)?;
    if version(&db)?!=VERSION {bail!("会话数据库版本不受支持");}
    Ok(db)
}

pub fn complete(db:&Connection)->Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM control WHERE name='legacy_complete')",[],|r|r.get(0))?)
}
pub fn mark_complete(tx:&Transaction<'_>)->Result<()> {
    tx.execute("INSERT OR IGNORE INTO control VALUES('legacy_complete')",[])?;Ok(())
}
pub fn tombstones(db:&Connection)->Result<Vec<String>> {
    let mut q=db.prepare("SELECT id FROM tombstones")?;
    let rows=q.query_map([],|r|r.get(0))?;
    let out=rows.collect::<rusqlite::Result<_>>()?;Ok(out)
}
pub fn delete(tx:&Transaction<'_>,id:&str)->Result<()> {
    tx.execute("INSERT OR IGNORE INTO tombstones VALUES(?1)",[id])?;
    tx.execute("DELETE FROM sessions WHERE id=?1",[id])?;Ok(())
}
pub fn has_record(db:&Connection,id:&str)->Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND ready=1 UNION ALL SELECT 1 FROM tombstones WHERE id=?1)",[id],|r|r.get(0))?)
}
pub fn catalog(db:&Connection)->Result<Vec<Value>> {
    let mut q=db.prepare("SELECT metadata FROM sessions WHERE ready=1 ORDER BY created_at,id")?;
    let rows=q.query_map([],|r|r.get::<_,String>(0))?;
    rows.map(|row|decode(row?)).collect()
}

fn decode(s:String)->Result<Value>{Ok(serde_json::from_str(&s)?)}
fn str_field<'a>(v:&'a Value,k:&str)->&'a str{v[k].as_str().unwrap_or("")}
fn int_field(v:&Value,k:&str)->i64{v[k].as_i64().unwrap_or_default()}
pub fn fold(s:&str)->String{s.chars().map(|c|c.to_lowercase().next().unwrap_or(c)).collect()}
fn metadata(v:&Value)->Result<Value>{
    Ok(Value::Object(v.as_object().context("元数据不是对象")?.iter().filter(|(k,_)|k.as_str()!="items").map(|(k,x)|(k.clone(),x.clone())).collect()))
}
fn items(v:&Value)->Result<&[Value]>{Ok(v["items"].as_array().context("缺少条目数组")?)}

pub fn summary(v:&Value)->Option<Value>{
    match str_field(v,"type") {
        "tool"=>Some(json!({"type":"tool","id":v["id"],"ts":v["ts"],"toolCallId":v["toolCallId"],"title":v["title"],
           "kind":v["kind"],"status":v["status"],"parallel":v["parallel"],"locations":v["locations"],"content":[],"deferred":true})),
        "thought"=>Some(json!({"type":"thought","id":v["id"],"ts":v["ts"],"text":"","deferred":true})),
        "user" if v["images"].as_array().is_some_and(|a|!a.is_empty())=>
          Some(json!({"type":"user","id":v["id"],"ts":v["ts"],"text":v["text"],"images":[],"deferred":true})),
        _=>None
    }
}

fn state(db:&Connection,id:&str)->Result<Option<(i64,bool)>> {
    Ok(db.query_row("SELECT item_count,ready FROM sessions WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
}
fn save_meta(tx:&Transaction<'_>,v:&Value,count:i64)->Result<()> {
    let id=str_field(v,"id");if id.is_empty(){bail!("会话 ID 为空");}
    tx.execute(r#"INSERT INTO sessions(id,created_at,updated_at,cwd,parent,stage_source,agent,revision,item_count,title_folded,metadata)
      VALUES(?1,?2,?3,?4,?5,?6,?7,lower(hex(randomblob(16))),?8,?9,?10)
      ON CONFLICT(id) DO UPDATE SET created_at=excluded.created_at,updated_at=excluded.updated_at,cwd=excluded.cwd,
      parent=excluded.parent,stage_source=excluded.stage_source,agent=excluded.agent,item_count=excluded.item_count,
      title_folded=excluded.title_folded,metadata=excluded.metadata"#,
      params![id,int_field(v,"createdAt"),int_field(v,"updatedAt"),str_field(v,"cwd"),
        v["parentThreadId"].as_str(),v["stageSourceThreadId"].as_str(),str_field(v,"agentKind"),count,
        fold(str_field(v,"title")),serde_json::to_string(&metadata(v)?)?])?;
    Ok(())
}

enum Mode { Whole, RuntimeTail, ImportTail }

fn put_rows(tx:&Transaction<'_>,v:&Value,start:usize,mode:Mode)->Result<()> {
    let id=str_field(v,"id");
    let rows=items(v)?;
    let from=i64::try_from(start)?;
    let count=i64::try_from(start.checked_add(rows.len()).context("会话过长")?)?;
    let old=state(tx,id)?;
    let old_count=old.map_or(0,|v|v.0);
    match mode {
        Mode::Whole=>{tx.execute("DELETE FROM tombstones WHERE id=?1",[id])?;},
        Mode::RuntimeTail if old.is_some_and(|(n,ready)|ready&&from<=n&&count>=n)=>{},
        Mode::ImportTail if old.is_some_and(|(n,ready)|!ready&&from==n)=>{},
        _=>bail!("旧会话游标或快照边界变化，需重新读取"),
    }
    save_meta(tx,v,count)?;
    let indexable=!(v["botBrain"].as_bool().unwrap_or(false)||v["experienceThread"].as_bool().unwrap_or(false)||v["employeeThread"].as_bool().unwrap_or(false));
    if !indexable{tx.execute("DELETE FROM searchable WHERE thread_id=?1",[id])?;}
    let mut invalidate=old_count>count;
    let mut probe=tx.prepare_cached("SELECT item_id,payload FROM events WHERE thread_id=?1 AND seq=?2")?;
    let mut write=tx.prepare_cached("INSERT INTO events VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(thread_id,seq) DO UPDATE SET item_id=excluded.item_id,kind=excluded.kind,ts=excluded.ts,summary=excluded.summary,payload=excluded.payload")?;
    let mut indexed=tx.prepare_cached("INSERT INTO searchable(thread_id,seq,text) VALUES(?1,?2,?3) ON CONFLICT(thread_id,seq) DO UPDATE SET text=excluded.text WHERE text<>excluded.text")?;
    let mut unindex=tx.prepare_cached("DELETE FROM searchable WHERE thread_id=?1 AND seq=?2")?;
    for (offset,row) in rows.iter().enumerate() {
        let seq=from+offset as i64;
        let item=row["id"].as_u64().context("会话条目缺少有效 ID")?.to_string();
        let kind=str_field(row,"type");
        let payload=serde_json::to_string(row)?;
        if seq<old_count {
            let (old_id,previous):(String,String)=probe.query_row(params![id,seq],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if previous==payload {continue;}
            invalidate|=old_id!=item||seq<old_count-1;
        }
        let skinny=summary(row).map(|x|serde_json::to_string(&x)).transpose()?;
        write.execute(params![id,seq,item,kind,int_field(row,"ts"),skinny,payload])?;
        let text=str_field(row,"text");
        if indexable&&matches!(kind,"user"|"assistant")&&!text.is_empty(){indexed.execute(params![id,seq,fold(text)])?;}
        else{unindex.execute(params![id,seq])?;}
    }
    if count<old_count {tx.execute("DELETE FROM events WHERE thread_id=?1 AND seq>=?2",params![id,count])?;}
    if invalidate{tx.execute("UPDATE sessions SET revision=lower(hex(randomblob(16))) WHERE id=?1",[id])?;}
    if matches!(mode,Mode::Whole){tx.execute("UPDATE sessions SET ready=1,source_stamp=NULL WHERE id=?1 AND ready=0",[id])?;}
    Ok(())
}
pub fn put(tx:&Transaction<'_>,whole:&Value)->Result<()>{put_rows(tx,whole,0,Mode::Whole)}
pub fn put_suffix(tx:&Transaction<'_>,suffix:&Value,start:usize)->Result<()> {
    if start==0 {put(tx,suffix)}else{put_rows(tx,suffix,start,Mode::RuntimeTail)}
}
pub fn begin_import(tx:&Transaction<'_>,meta:&Value,stamp:&str)->Result<Option<usize>> {
    let id=str_field(meta,"id");
    if has_record(tx,id)?{return Ok(None);}
    if let Some((seen,n))=tx.query_row("SELECT source_stamp,item_count FROM sessions WHERE id=?1 AND ready=0",[id],
         |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?{
        if seen==stamp{return Ok(Some(usize::try_from(n)?));}
        tx.execute("DELETE FROM sessions WHERE id=?1 AND ready=0",[id])?;
    }
    save_meta(tx,meta,0)?;
    tx.execute("UPDATE sessions SET ready=0,source_stamp=?2 WHERE id=?1",params![id,stamp])?;
    Ok(Some(0))
}
pub fn import_batch(tx:&Transaction<'_>,frame:&Value,start:usize,stamp:&str)->Result<bool> {
    let id=str_field(frame,"id");
    if has_record(tx,id)?{return Ok(false);}
    let seen:Option<String>=tx.query_row("SELECT source_stamp FROM sessions WHERE id=?1 AND ready=0",[id],|r|r.get(0)).optional()?;
    if seen.as_deref()!=Some(stamp){bail!("旧会话导入源已变化");}
    put_rows(tx,frame,start,Mode::ImportTail)?;
    verify_range(tx,id,items(frame)?,start)?;
    Ok(true)
}
pub fn finish_import(tx:&Transaction<'_>,meta:&Value,count:usize,stamp:&str)->Result<bool> {
    let id=str_field(meta,"id");
    if has_record(tx,id)?{return Ok(false);}
    let (seen,size,stored)=tx.query_row("SELECT source_stamp,item_count,metadata FROM sessions WHERE id=?1 AND ready=0",[id],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?)))?;
    if size!=count as i64||seen!=stamp||decode(stored)?!=metadata(meta)?{bail!("旧会话未通过完整性校验");}
    tx.execute("UPDATE sessions SET ready=1,source_stamp=NULL WHERE id=?1",[id])?;Ok(true)
}
fn verify_range(tx:&Transaction<'_>,id:&str,expected:&[Value],start:usize)->Result<()> {
    let mut q=tx.prepare("SELECT payload FROM events WHERE thread_id=?1 AND seq>=?2 AND seq<?3 ORDER BY seq")?;
    let mut rows=q.query(params![id,start as i64,(start+expected.len()) as i64])?;
    for original in expected{
        if decode(rows.next()?.context("迁移行缺失")?.get(0)?)?!=*original{bail!("迁移前后行不一致");}
    }
    Ok(())
}
pub fn verify(tx:&Transaction<'_>,whole:&Value)->Result<()> {
    let id=str_field(whole,"id");
    let expected=items(whole)?;
    let (stored,count):(String,i64)=tx.query_row("SELECT metadata,item_count FROM sessions WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if decode(stored)?!=metadata(whole)?||count!=expected.len() as i64{bail!("迁移元数据不一致");}
    verify_range(tx,id,expected,0)
}
pub fn full(db:&Connection,id:&str)->Result<Option<Value>>{
    let tx=db.unchecked_transaction()?;
    let Some((mut v,count))=tx.query_row("SELECT metadata,item_count FROM sessions WHERE id=?1 AND ready=1",[id],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?.map(|(s,n)|decode(s).map(|v|(v,n))).transpose()?
    else{return Ok(None);};
    let rows=read_payload(&tx,id,None)?;
    if rows.len() as i64!=count{bail!("会话数据库不完整");}
    v["items"]=Value::Array(rows);tx.commit()?;Ok(Some(v))
}
fn read_payload(db:&Connection,id:&str,kind:Option<&str>)->Result<Vec<Value>> {
    let mut q=db.prepare(if kind.is_some(){"SELECT payload FROM events WHERE thread_id=?1 AND kind='turn' ORDER BY seq"}else{
        "SELECT payload FROM events WHERE thread_id=?1 ORDER BY seq"})?;
    let rows=q.query_map([id],|r|r.get::<_,String>(0))?;
    rows.map(|r|decode(r?)).collect()
}
pub fn turns(db:&Connection,id:&str)->Result<Option<Vec<Value>>>{
    let tx=db.unchecked_transaction()?;
    if !state(&tx,id)?.is_some_and(|s|s.1){return Ok(None);}
    let values=read_payload(&tx,id,Some("turn"))?;tx.commit()?;Ok(Some(values))
}

/// Read only human text following the last matching dispatch. In particular,
/// a background check must not hydrate entire cold sessions or attachments.
pub fn user_followups(db: &Connection, id: &str, expected: &str, limit: usize) -> Result<Vec<(String, i64)>> {
    let mut stmt = db.prepare(
        "SELECT json_extract(payload,'$.text'),ts FROM events
         WHERE thread_id=?1 AND kind='user' AND seq > (
             SELECT seq FROM events WHERE thread_id=?1 AND kind='user'
               AND trim(json_extract(payload,'$.text'),char(9,10,13,32))=?2
             ORDER BY seq DESC LIMIT 1
         ) ORDER BY seq LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![id, expected.trim(), i64::try_from(limit)?], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Clone,Debug,Serialize,Deserialize,Eq,PartialEq)]
pub struct Cursor{pub before:i64,pub revision:String}
#[derive(Debug,Serialize)]
#[serde(rename_all="camelCase")]
pub struct Page{
    pub items:Vec<Value>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub history_before:Option<Cursor>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub history_after:Option<Cursor>,
    pub history_revision:String,
}
enum Window{Before(Option<Cursor>),After(Cursor),Around(u64)}
pub fn page(db:&Connection,id:&str,at:Option<Cursor>,limit:usize)->Result<Option<Page>>{window(db,id,Window::Before(at),limit)}
pub fn page_after(db:&Connection,id:&str,at:Cursor,limit:usize)->Result<Option<Page>>{window(db,id,Window::After(at),limit)}
pub fn around(db:&Connection,id:&str,item:u64,limit:usize)->Result<Option<Page>>{window(db,id,Window::Around(item),limit)}
pub fn anchor_window(count:i64,seq:i64,size:i64)->(i64,i64){
    let start=seq.saturating_sub(size/3).min(count.saturating_sub(size)).max(0);(start,start.saturating_add(size).min(count))
}
pub fn anchor_ordinal(db:&Connection,id:&str,item:u64)->Result<Option<i64>>{
    Ok(db.query_row("SELECT seq FROM events WHERE thread_id=?1 AND item_id=?2 ORDER BY seq LIMIT 1",
        params![id,item.to_string()],|r|r.get(0)).optional()?)
}
fn window(db:&Connection,id:&str,select:Window,limit:usize)->Result<Option<Page>> {
    let tx=db.unchecked_transaction()?;
    let Some((count,revision))=tx.query_row("SELECT item_count,revision FROM sessions WHERE id=?1 AND ready=1",[id],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?
    else{return if matches!(select,Window::Before(Some(_))|Window::After(_)){Err(anyhow!(STALE))}else{Ok(None)};};
    let valid=|c:Cursor|->Result<i64>{
        if c.revision!=revision||c.before<0||c.before>count{bail!(STALE);}Ok(c.before)
    };
    let size=limit.clamp(1,PAGE) as i64;
    let (start,end)=match select{
        Window::Before(c)=>{let end=c.map(valid).transpose()?.unwrap_or(count);(end.saturating_sub(size).max(0),end)},
        Window::After(c)=>{let start=valid(c)?;(start,start.saturating_add(size).min(count))},
        Window::Around(item)=>{let Some(seq)=anchor_ordinal(&tx,id,item)? else{return Ok(None);};anchor_window(count,seq,size)},
    };
    let rows={
        let mut q=tx.prepare("SELECT coalesce(summary,payload) FROM events WHERE thread_id=?1 AND seq>=?2 AND seq<?3 ORDER BY seq")?;
        let rows=q.query_map(params![id,start,end],|r|r.get::<_,String>(0))?;
        rows.map(|r|decode(r?)).collect::<Result<Vec<_>>>()?
    };
    if rows.len() as i64!=end-start{bail!("会话数据库页不完整");}
    tx.commit()?;Ok(Some(Page{items:rows,
      history_before:(start>0).then(||Cursor{before:start,revision:revision.clone()}),
      history_after:(end<count).then(||Cursor{before:end,revision:revision.clone()}),history_revision:revision}))
}

pub fn raw(db:&Connection,id:&str,ids:&[u64])->Result<Vec<Value>>{
    let tx=db.unchecked_transaction()?;
    if !state(&tx,id)?.is_some_and(|s|s.1){return Ok(vec![]);}
    let mut result=Vec::new();
    {
        let mut q=tx.prepare_cached("SELECT seq,payload FROM events WHERE thread_id=?1 AND item_id=?2")?;
        for item in ids {
            for hit in q.query_map(params![id,item.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?{
                result.push(hit?);
            }
        }
    }
    tx.commit()?;
    result.sort_unstable_by_key(|r|r.0);result.dedup_by_key(|r|r.0);
    result.into_iter().map(|(_,s)|decode(s)).collect()
}

pub struct SearchMatch{pub total:usize,pub matched:Vec<(u64,String)>}
pub fn search_rows(db:&Connection,id:&str,query:&str,limit:usize)->Result<Option<SearchMatch>>{
    let tx=db.unchecked_transaction()?;
    if !state(&tx,id)?.is_some_and(|s|s.1){return Ok(None);}
    let term=fold(query.trim());
    let total=tx.query_row("SELECT count(*) FROM searchable WHERE thread_id=?1 AND instr(text,?2)>0",params![id,term],|r|r.get::<_,i64>(0))? as usize;
    let matched={
        let mut q=tx.prepare(r#"SELECT events.item_id,json_extract(events.payload,'$.text')
          FROM searchable JOIN events USING(thread_id,seq) WHERE searchable.thread_id=?1 AND instr(searchable.text,?2)>0
          ORDER BY searchable.seq LIMIT ?3"#)?;
        let rows=q.query_map(params![id,term,limit.min(20) as i64],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?;
        rows.map(|r|{let(id,s)=r?;Ok((id.parse()?,s))}).collect::<Result<_>>()?
    };tx.commit()?;Ok(Some(SearchMatch{total,matched}))
}
pub fn search_candidates(db:&Connection,query:&str)->Result<Vec<String>>{
    let term=fold(query.trim());if term.is_empty(){return Ok(vec![]);}
    if term.chars().count()>=3&&!term.contains('\0'){
        let phrase=format!("\"{}\"",term.replace('"',"\"\""));
        let mut q=db.prepare("SELECT id FROM sessions WHERE ready=1 AND json_extract(metadata,'$.botBrain') IS NOT 1 AND json_extract(metadata,'$.experienceThread') IS NOT 1 AND json_extract(metadata,'$.employeeThread') IS NOT 1 AND instr(title_folded,?1)>0 UNION SELECT DISTINCT thread_id FROM text_search JOIN searchable ON text_search.rowid=searchable.ordinal JOIN sessions ON sessions.id=searchable.thread_id WHERE sessions.ready=1 AND text_search MATCH ?2")?;
        let hits=q.query_map(params![term,phrase],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;return Ok(hits);
    }
    let mut q=db.prepare("SELECT id FROM sessions WHERE ready=1 AND json_extract(metadata,'$.botBrain') IS NOT 1 AND json_extract(metadata,'$.experienceThread') IS NOT 1 AND json_extract(metadata,'$.employeeThread') IS NOT 1 AND instr(title_folded,?1)>0 UNION SELECT DISTINCT thread_id FROM searchable JOIN sessions ON sessions.id=searchable.thread_id WHERE sessions.ready=1 AND instr(text,?1)>0")?;
    let hits=q.query_map([term],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;Ok(hits)
}
