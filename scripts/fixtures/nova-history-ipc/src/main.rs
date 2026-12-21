use anyhow::{bail, Context, Result};
use nova_history_store::{self as history, Cursor, TransactionBehavior};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const A: &str = "history-a";
const B: &str = "history-b";
const BRAIN: &str = "history-private-brain";

fn metadata(id: &str) -> Value {
    json!({"id":id,"title":id,"cwd":"/test","agentKind":"lyra","model":"test/test",
        "createdAt":1,"updatedAt":2,"running":false,"unreadTurns":0})
}
fn item(id: u64) -> Value {
    if id == 629 {
        return json!({"id":id,"ts":id,"type":"tool","toolCallId":"lazy","title":"延迟工具","kind":"other",
            "status":"completed","content":[{"type":"text","text":"从数据库延迟读取"}]});
    }
    json!({"id":id,"ts":id,"type":match (id-1)%3 {0=>"user",1=>"assistant",_=>"turn"},
        "text":format!("记录 {id}，会话滚动。{}", "有长有短。".repeat((id%5) as usize)),
        "images":[],"totalTokens":10})
}

fn main() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = history::initialize(tmp.path())?;
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id,n) in [(A,720),(B,6)] {
            let mut full = metadata(id);
            full["items"] = json!((1..=n).map(item).collect::<Vec<_>>());
            if id==A { full["items"][1]["text"]=json!("共同检索词 ordinary-only"); }
            history::put(&tx,&full)?;
            history::verify(&tx,&full)?;
        }
        let mut brain=metadata(BRAIN);
        brain["botBrain"]=json!(true);
        brain["title"]=json!("共同检索词 private-title");
        brain["acpSessionId"]=json!("private-resume-id");
        brain["items"]=json!([{"id":1,"ts":1,"type":"user","text":"共同检索词 private-synthetic-only"}]);
        history::put(&tx,&brain)?;
        history::verify(&tx,&brain)?;
        history::mark_complete(&tx)?;
        tx.commit()?;
    }
    drop(db);
    let mut db = history::open(tmp.path())?;
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let answer = (|| -> Result<Value> {
            let call: Value = serde_json::from_str(&line?)?;
            let args = &call["args"];
            let id = args["threadId"].as_str().unwrap_or(A);
            Ok(match call["cmd"].as_str().unwrap_or("") {
                "list_threads" => json!(history::catalog(&db)?.into_iter()
                    .filter(|t|t["botBrain"]!=true).map(|t|t["id"].clone()).collect::<Vec<_>>()),
                "search_threads" => json!(history::search_candidates(&db,args["query"].as_str().unwrap_or_default())?),
                "get_thread_view" => {
                    let mut view = metadata(id);
                    let page = history::page(&db,id,None,96)?.context("missing thread")?;
                    for (key,value) in serde_json::to_value(page)?.as_object().unwrap() {
                        view[key] = value.clone();
                    }
                    view
                }
                "get_thread_history_page" => {
                    let cursor = Cursor {before:args["before"].as_i64().context("cursor position")?,
                        revision:args["revision"].as_str().context("cursor revision")?.to_owned()};
                    if args["direction"] == "after" {
                        serde_json::to_value(history::page_after(&db,id,cursor,96)?)?
                    } else {
                        serde_json::to_value(history::page(&db,id,Some(cursor),96)?)?
                    }
                }
                "get_thread_history_at" => serde_json::to_value(history::around(&db,id,args["itemId"].as_u64().context("item ID")?,96)?)?,
                "get_thread_items" => serde_json::to_value(history::raw(&db,id,&serde_json::from_value::<Vec<u64>>(args["itemIds"].clone())?)?)?,
                "get_thread" => history::full(&db,id)?.context("missing thread")?,
                "append" | "truncate" => {
                    let mut value = history::full(&db,A)?.context("missing A")?;
                    let items = value["items"].as_array_mut().context("missing items")?;
                    if call["cmd"] == "append" { items.push(item(721)); } else { items.truncate(96); }
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    history::put(&tx,&value)?;
                    tx.commit()?;
                    Value::Null
                }
                other => bail!("unexpected test command: {other}"),
            })
        })();
        let result = match answer {Ok(value)=>json!({"ok":value}),Err(error)=>json!({"error":error.to_string()})};
        writeln!(output,"{result}")?;
        output.flush()?;
    }
    Ok(())
}
