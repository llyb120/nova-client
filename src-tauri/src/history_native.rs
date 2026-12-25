//! Host-owned SQLite with a non-destructive, resumable legacy overlay.
use crate::threads::{Item,Thread,ThreadStore};
use nova_history_store as db;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::{HashMap,HashSet},fs,path::{Path,PathBuf},sync::{Arc,OnceLock},time::SystemTime};

#[derive(Clone)]
pub(crate) enum Source{Db,File(PathBuf),Aggregate(Arc<Thread>)}
pub(crate) struct Cold{pub source:Source,pub cached:OnceLock<Thread>}
pub(crate) struct Inventory{
    remaining:Vec<(String,Source)>,
    signatures:HashMap<PathBuf,(u64,Option<SystemTime>)>,
    damaged:usize,
    // The inventory writes after moving out of the active ThreadStore.
    _profile_lock:Arc<ProfileLock>,
}
pub(crate) struct ProfileLock(fs::File);

impl ProfileLock {
    fn acquire(root: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(root.join("session-history.lock")).map_err(e)?;
        file.try_lock().map_err(|err|format!("另一 Nova 进程正在占用此会话目录：{err}"))?;
        Ok(Self(file))
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // On Unix, flock belongs to the open file description. A concurrent fork can
        // still hold it before exec closes CLOEXEC handles. Release our lock now rather
        // than relying on this File being the description's last remaining reference.
        let _ = self.0.unlock();
    }
}

pub(crate) struct OpenHistory{
    pub lock:Arc<ProfileLock>,pub rows:Vec<Thread>,pub cold:HashMap<String,Cold>,pub inventory:Inventory
}
pub(crate) fn e(error:impl std::fmt::Display)->String{error.to_string()}

fn stamp(path:&Path)->std::io::Result<(u64,Option<SystemTime>)>{
    let meta=fs::symlink_metadata(path)?;
    if !meta.file_type().is_file(){return Err(std::io::Error::other("不是普通历史文件"));}
    Ok((meta.len(),meta.modified().ok()))
}
fn live_files(root:&Path)->Result<Vec<PathBuf>,String>{
    let entries=match fs::read_dir(root.join("threads")){
        Ok(v)=>v,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(vec![]),Err(err)=>return Err(e(err)),
    };
    let mut paths=vec![];
    for row in entries{
        let path=row.map_err(e)?.path();
        if path.extension().is_some_and(|ext|ext=="json"){paths.push(path);}
    }
    paths.sort();Ok(paths)
}
fn shell(mut thread:Thread)->Thread{
    thread.items=vec![];thread
}
pub(crate) fn open(root:&Path)->Result<OpenHistory,String>{
    fs::create_dir_all(root).map_err(e)?;
    let lock=Arc::new(ProfileLock::acquire(root)?);
    let marker=root.join(db::DIR).join("authoritative-v1");
    let conn=if marker.try_exists().map_err(e)?{
        db::open(root).map_err(|err|format!("无法打开权威 Nova 会话数据库，未用旧记录覆盖：{err}"))?
    }else{
        let conn=db::initialize(root).map_err(e)?;
        crate::thread_storage::atomic_write(&marker,b"Nova ordinary history v1\n")?;
        conn
    };
    let mut rows=db::catalog(&conn).map_err(e)?.into_iter().map(serde_json::from_value)
        .collect::<Result<Vec<Thread>,_>>().map_err(e)?;
    let mut cold:HashMap<_,_>=rows.iter().map(|t|(t.id.clone(),Cold{source:Source::Db,cached:OnceLock::new()})).collect();
    let mut inventory=Inventory{remaining:Vec::new(),signatures:HashMap::new(),damaged:0,_profile_lock:lock.clone()};
    if db::complete(&conn).map_err(e)?{return Ok(OpenHistory{lock,rows,cold,inventory});}
    let mut excluded=db::tombstones(&conn).map_err(e)?.into_iter().collect::<HashSet<_>>();
    excluded.extend(cold.keys().cloned());
    let files=live_files(root)?;
    let file_set=files.iter().cloned().collect::<HashSet<_>>();
    for path in files{
        match stamp(&path){
            Ok(s)=>{inventory.signatures.insert(path.clone(),s);},
            Err(_)=>{inventory.damaged+=1;continue;},
        }
        match crate::thread_storage::metadata(&path){
            Ok(row)=>{
                if excluded.contains(&row.id){continue;}
                if cold.contains_key(&row.id){inventory.damaged+=1;continue;}
                let source=Source::File(path);
                inventory.remaining.push((row.id.clone(),source.clone()));
                cold.insert(row.id.clone(),Cold{source,cached:OnceLock::new()});
                rows.push(row);
            },
            Err(_)=>inventory.damaged+=1,
        }
    }
    let aggregate=root.join("threads.json");
    match stamp(&aggregate){
        Ok(s)=>{
            inventory.signatures.insert(aggregate.clone(),s);
            #[derive(Deserialize)] struct Old{threads:Vec<Thread>}
            match fs::read(&aggregate).map_err(e).and_then(|bytes|serde_json::from_slice::<Old>(&bytes).map_err(e)){
                Ok(old)=>for thread in old.threads{
                    if excluded.contains(&thread.id)||cold.contains_key(&thread.id){continue;}
                    // A damaged live index must block an older aggregate copy of the same ID.
                    if file_set.contains(&root.join("threads").join(ThreadStore::thread_file_name(&thread.id))){continue;}
                    let mut body=thread;
                    let saved=std::mem::take(&mut body.items);
                    let meta=body.clone();
                    body.items=saved;
                    let source=Source::Aggregate(Arc::new(body));
                    inventory.remaining.push((meta.id.clone(),source.clone()));
                    cold.insert(meta.id.clone(),Cold{source,cached:OnceLock::new()});
                    rows.push(meta);
                },
                Err(_)=>inventory.damaged+=1,
            }
        },
        Err(err) if err.kind()==std::io::ErrorKind::NotFound=>{},
        Err(_)=>inventory.damaged+=1,
    }
    rows.sort_by_key(|t|t.created_at);Ok(OpenHistory{lock,rows,cold,inventory})
}

fn read_legacy(source:&Source)->Result<Thread,String>{
    match source{Source::File(path)=>crate::thread_storage::read(path),Source::Aggregate(thread)=>Ok((**thread).clone()),Source::Db=>Err("没有可用旧源".into())}
}
pub(crate) fn read_full(root:&Path,id:&str,source:&Source)->Result<Thread,String>{
    let conn=db::open(root).map_err(e)?;
    if let Some(v)=db::full(&conn,id).map_err(e)?{return serde_json::from_value(v).map_err(e);}
    if matches!(source,Source::Db)||db::has_record(&conn,id).map_err(e)?{return Err("会话不存在".into());}
    let row=read_legacy(source)?;
    if row.id!=id{return Err("旧会话 ID 已改变，未覆盖原文件".into());}
    Ok(row)
}
impl Inventory{
    pub(crate) fn damaged_count(&self)->usize{self.damaged}
    fn unchanged(&self,root:&Path)->Result<bool,String>{
        let mut files=live_files(root)?;
        let aggregate=root.join("threads.json");
        if aggregate.try_exists().map_err(e)?{files.push(aggregate);}
        Ok(files.len()==self.signatures.len()&&files.iter().all(|p|stamp(p).ok().as_ref()==self.signatures.get(p)))
    }
    pub(crate) fn run(self,root:&Path)->Result<Vec<Thread>,String>{
        let mut conn=db::open(root).map_err(e)?;
        if db::complete(&conn).map_err(e)?{return Ok(vec![]);}
        let mut promoted=vec![];
        let mut failures=self.damaged;
        for (id,source) in &self.remaining{
            if db::has_record(&conn,id).map_err(e)?{continue;}
            let thread=match read_legacy(source){Ok(t) if &t.id==id=>t,_=>{failures+=1;continue;}};
            let mut frame=serde_json::to_value(&thread).map_err(e)?;
            let events=std::mem::take(&mut frame["items"]).as_array_mut().map(std::mem::take).ok_or("旧会话缺少消息数组")?;
            let version=fingerprint(&frame,&events)?;
            let mut offset={
                let tx=conn.transaction_with_behavior(db::TransactionBehavior::Immediate).map_err(e)?;
                let Some(n)=db::begin_import(&tx,&frame,&version).map_err(e)? else{continue;};
                tx.commit().map_err(e)?;n
            };
            if offset>events.len(){return Err("历史迁移游标超出原数据".into());}
            let mut superseded=false;
            while offset<events.len(){
                let end=batch_end(&events,offset)?;
                frame["items"]=Value::Array(events[offset..end].to_vec());
                let tx=conn.transaction_with_behavior(db::TransactionBehavior::Immediate).map_err(e)?;
                if !db::import_batch(&tx,&frame,offset,&version).map_err(e)?{superseded=true;break;}
                tx.commit().map_err(e)?;offset=end;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if superseded{continue;}
            frame.as_object_mut().ok_or("会话元数据不是对象")?.remove("items");
            let tx=conn.transaction_with_behavior(db::TransactionBehavior::Immediate).map_err(e)?;
            if !db::finish_import(&tx,&frame,events.len(),&version).map_err(e)?{continue;}
            tx.commit().map_err(e)?;
            promoted.push(shell(thread));
        }
        if failures==0&&self.unchanged(root)?{
            let tx=conn.transaction_with_behavior(db::TransactionBehavior::Immediate).map_err(e)?;
            for (id,_) in &self.remaining{
                if !db::has_record(&tx,id).map_err(e)?{return Err("旧会话尚未全部验证".into());}
            }
            db::mark_complete(&tx).map_err(e)?;tx.commit().map_err(e)?;
        }else{
            eprintln!("[threads] 旧历史尚未全部验证（不可读记录数 {failures}），保留原文件，新写入不回滚");
        }
        Ok(promoted)
    }
}

fn fingerprint(meta:&Value,events:&[Value])->Result<String,String>{
    use sha2::{Digest,Sha256};
    struct Sink(Sha256);
    impl std::io::Write for Sink{
        fn write(&mut self,b:&[u8])->std::io::Result<usize>{self.0.update(b);Ok(b.len())}
        fn flush(&mut self)->std::io::Result<()>{Ok(())}
    }
    let mut sink=Sink(Sha256::new());
    serde_json::to_writer(&mut sink,meta).map_err(e)?;
    serde_json::to_writer(&mut sink,events).map_err(e)?;
    Ok(format!("{:x}",sink.0.finalize()))
}
fn batch_end(events:&[Value],start:usize)->Result<usize,String>{
    struct Count(usize);
    impl std::io::Write for Count{
        fn write(&mut self,b:&[u8])->std::io::Result<usize>{self.0+=b.len();Ok(b.len())}
        fn flush(&mut self)->std::io::Result<()>{Ok(())}
    }
    let mut bytes=0;let mut end=start;
    for row in events.iter().skip(start).take(128){
        let mut n=Count(0);serde_json::to_writer(&mut n,row).map_err(e)?;
        if end>start&&bytes+n.0>512*1024{break;}
        end+=1;bytes+=n.0;
    }
    Ok(end)
}
pub(crate) fn value_with_items(root:&Path,thread:&mut Thread)->Result<Value,String>{
    use base64::Engine as _;
    let assets=root.join("thread-assets");
    for item in &mut thread.items{
        if let Item::User{images,..}=item{
            for image in images{
                if image.data.is_some()||!image.mime_type.starts_with("image/"){continue;}
                if let Some(path)=image.uri.as_deref().and_then(crate::threads::file_uri_to_local_path){
                    if Path::new(&path).starts_with(&assets){
                        let bytes=fs::read(path).map_err(e)?;
                        image.data=Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                        image.uri=None;
                    }
                }
            }
        }
    }
    serde_json::to_value(thread).map_err(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{AgentKind,ThreadStore};

    #[cfg(unix)]
    #[test]
    fn profile_owner_unlocks_while_fork_like_file_description_is_still_open() {
        let temp = tempfile::tempdir().unwrap();
        let first = open(temp.path()).unwrap();
        // dup shares the same open file description, just like a fork before exec.
        let inherited = first.lock.0.try_clone().unwrap();
        assert!(open(temp.path()).err().unwrap().contains("另一 Nova 进程正在占用"));
        drop(first);
        let second = open(temp.path()).unwrap();
        drop(inherited);
        assert!(open(temp.path()).err().unwrap().contains("另一 Nova 进程正在占用"));
        drop(second);
        assert!(open(temp.path()).is_ok());
    }

    #[test]
    fn pending_sqlite_snapshot_keeps_the_profile_locked_after_store_drop() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut store = ThreadStore::load_runtime(root.to_owned()).unwrap();
        let (at, inventory) = store.take_history_inventory().unwrap();
        inventory.run(&at).unwrap();
        let mut row = Thread::new("/fixture".into(), AgentKind::Lyra, None, None, None, false);
        row.push_user("last background update".into(), vec![]);
        let id = row.id.clone();
        store.threads.push(row);
        store.save_thread(&id);
        let mut pending = store.take_persist_snapshot().unwrap();
        drop(store);
        assert!(open(root).err().unwrap().contains("另一 Nova 进程正在占用"));
        ThreadStore::write_persist_snapshot(&mut pending).unwrap();
        drop(pending);
        let reopened = ThreadStore::load_runtime(root.to_owned()).unwrap();
        assert!(matches!(reopened.get(&id).unwrap().items.as_slice(), [Item::User {text,..}] if text == "last background update"));
    }

    #[test]
    fn detached_history_import_keeps_the_profile_locked_until_migration_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut row = Thread::new("/fixture".into(), AgentKind::Lyra, None, None, None, false);
        row.push_user("legacy import pending".into(), vec![]);
        let id = row.id.clone();
        fs::write(root.join("threads.json"), serde_json::to_vec(&serde_json::json!({"threads":[row]})).unwrap()).unwrap();
        let mut store = ThreadStore::load_runtime(root.to_owned()).unwrap();
        let (at, inventory) = store.take_history_inventory().unwrap();
        drop(store);
        assert!(open(root).err().unwrap().contains("另一 Nova 进程正在占用"));
        inventory.run(&at).unwrap();
        let reopened = ThreadStore::load_runtime(root.to_owned()).unwrap();
        assert!(matches!(reopened.get(&id).unwrap().items.as_slice(), [Item::User {text,..}] if text == "legacy import pending"));
    }

    #[test]
    fn native_mixed_profile_migrates_restarts_and_never_lists_or_searches_bot_brain(){
        let temp=tempfile::tempdir().unwrap();let root=temp.path();
        let mut ordinary=Thread::new("/synthetic".into(),AgentKind::Lyra,Some("test/engine".into()),None,None,false);
        let mut brain=ordinary.clone();brain.id="brain-private".into();brain.bot_brain=true;
        brain.acp_session_id=Some("bot-provider-resume".into());
        brain.acp_account_id=Some("bot-preserved-account".into());
        brain.title="私有独特脑标题".into();
        ordinary.acp_session_id=Some("ordinary-provider-resume".into());
        ordinary.agy_conversation_id=Some("unchanged-cli-link".into());
        ordinary.title="普通窗口".into();
        ordinary.push_user("共享独特中文短语".into(),vec![]);
        for i in 1..300{ordinary.push_user(format!("消息 {i}"),vec![]);}
        brain.push_user("共享独特中文短语 私有独特脑内容".into(),vec![]);
        let id=ordinary.id.clone();
        let old=root.join("threads").join(ThreadStore::thread_file_name(&id));
        crate::thread_storage::write(&old,&mut ordinary).unwrap();
        let mut stage=brain.clone();stage.id="ordinary-stage".into();stage.bot_brain=false;
        stage.title="Stage".into();stage.acp_session_id=None;stage.items.clear();
        stage.stage_source_thread_id=Some(id.clone());stage.parent_thread_id=Some(id.clone());
        let aggregate=root.join("threads.json");fs::write(&aggregate,serde_json::to_vec(&serde_json::json!({"threads":[brain,stage]})).unwrap()).unwrap();
        let backup=(fs::read(&old).unwrap(),fs::read(&aggregate).unwrap());
        let mut store=ThreadStore::load_runtime(root.to_path_buf()).unwrap();
        assert!(store.threads.iter().all(|row|row.items.is_empty()));
        let original_context=crate::threads::render_stage_context(store.get(&id).unwrap());
        let (at,plan)=store.take_history_inventory().unwrap();
        store.promote_history(plan.run(&at).unwrap());
        assert_eq!(crate::threads::render_stage_context(store.get(&id).unwrap()),original_context);
        assert_eq!(store.history_page(&id,None).unwrap().unwrap().items.len(),96);
        let row=store.get_mut(&id).unwrap();let start=row.items.len();row.push_user("更新一条".into(),vec![]);
        store.save_thread_from(&id,start);ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();
        drop(store);
        let mut store=ThreadStore::load_runtime(root.to_path_buf()).unwrap();
        for show_mcp in [false,true]{
            let list=store.threads.iter().filter(|t|t.visible_in_history(show_mcp)).map(|t|t.id.as_str()).collect::<HashSet<_>>();
            assert_eq!(list,HashSet::from([id.as_str(),"ordinary-stage"]));
            let hits=store.indexed_candidates("共享独特中文短语").unwrap();
            assert_eq!(hits,HashSet::from([id.clone()]));
            assert!(store.history_search(&id,"共享独特中文短语",5).is_some());
            assert!(store.history_search("brain-private","共享独特中文短语",5).is_none());
            assert!(store.history_at("brain-private",1).unwrap().is_none());
            assert!(store.history_items("brain-private",&[1]).is_err());
        }
        let brain=store.get_mut("brain-private").unwrap();
        assert!(brain.bot_brain);
        assert_eq!(brain.acp_session_id.as_deref(),Some("bot-provider-resume"));
        assert_eq!(brain.acp_account_id.as_deref(),Some("bot-preserved-account"));
        assert_eq!(brain.items.len(),1);
        let row=store.get(&id).unwrap();
        assert_eq!(row.items.len(),301);
        assert_eq!(row.agy_conversation_id.as_deref(),Some("unchanged-cli-link"));
        assert_eq!(store.get_metadata("ordinary-stage").unwrap().stage_source_thread_id.as_deref(),Some(id.as_str()));
        store.threads.retain(|t|t.id!=id);store.save_now();drop(store);
        let store=ThreadStore::load_runtime(root.to_path_buf()).unwrap();
        assert!(store.get(&id).is_none());
        assert!(store.get("brain-private").is_some());
        assert_eq!((fs::read(old).unwrap(),fs::read(aggregate).unwrap()),backup);
    }
}
