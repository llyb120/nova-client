//! Host-owned Bot records. No browser migration, background uploader, or ordinary thread data.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub const PAGE: i64 = 32;
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Op {
    Index,
    Read {
        id: String,
    },
    Page {
        id: String,
        revision: i64,
        before: i64,
    },
    Line {
        id: String,
        line: String,
    },
    Commit {
        id: String,
        expected: Option<i64>,
        body: Value,
        wake: bool,
        changes: Vec<Edit>,
        append: Vec<Value>,
    },
    Remove {
        id: String,
        expected: i64,
    },
}
#[derive(Deserialize)]
pub struct Edit {
    pub seq: i64,
    pub row: Value,
}
const SCHEMA: &str = "
 CREATE TABLE IF NOT EXISTS bot (
 id TEXT PRIMARY KEY, name TEXT NOT NULL, revision INTEGER NOT NULL, total INTEGER NOT NULL,
 wake INTEGER NOT NULL, body TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS line (
 bot TEXT NOT NULL REFERENCES bot(id) ON DELETE CASCADE, seq INTEGER NOT NULL, id TEXT NOT NULL,
 body TEXT NOT NULL, PRIMARY KEY(bot,seq), UNIQUE(bot,id)) WITHOUT ROWID;";
pub fn open(root: &Path) -> Result<Connection> {
    let folder = root.join("personal-bots");
    std::fs::create_dir_all(&folder)?;
    let db = Connection::open(folder.join("history.sqlite"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}
fn text<'a>(v: &'a Value, field: &str) -> Result<&'a str> {
    v[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("无效 Bot 记录")
}
fn page(db: &Connection, id: &str, before: i64) -> Result<Vec<Value>> {
    let mut stmt =
        db.prepare("SELECT body FROM line WHERE bot=?1 AND seq>=?2 AND seq<?3 ORDER BY seq")?;
    let rows = stmt.query_map(params![id, (before - PAGE).max(0), before], |r| {
        r.get::<_, String>(0)
    })?;
    rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
}
const STALE: &str = "Bot 已变化，请核对最新内容再操作。";
pub fn execute(db: &mut Connection, op: Op) -> Result<Value> {
    match op {
        Op::Index => {
            let mut q = db.prepare("SELECT id,name,wake FROM bot ORDER BY rowid")?;
            let rows = q.query_map([],|r| Ok(json!({"id": r.get::<_,String>(0)?, "name": r.get::<_,String>(1)?, "wake":r.get::<_,bool>(2)?})))?;
            Ok(Value::Array(rows.collect::<rusqlite::Result<Vec<_>>>()?))
        }
        Op::Read { id } => {
            let tx = db.transaction()?;
            let meta = tx
                .query_row("SELECT body,total FROM bot WHERE id=?1", [&id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .optional()?;
            let Some((s, total)) = meta else {
                return Ok(Value::Null);
            };
            let mut bot: Value = serde_json::from_str(&s)?;
            bot["lines"] = Value::Array(page(&tx, &id, total)?);
            Ok(json!({"bot":bot, "total":total}))
        }
        Op::Page {
            id,
            revision,
            before,
        } => {
            let tx = db.transaction()?;
            let total = tx
                .query_row(
                    "SELECT total FROM bot WHERE id=?1 AND revision=?2",
                    params![id, revision],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .context(STALE)?;
            ensure!(before >= 0 && before <= total, STALE);
            Ok(Value::Array(page(&tx, &id, before)?))
        }
        Op::Line { id, line } => {
            let row = db
                .query_row(
                    "SELECT body FROM line WHERE bot=?1 AND id=?2",
                    params![id, line],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            Ok(match row {
                Some(v) => serde_json::from_str(&v)?,
                None => Value::Null,
            })
        }
        Op::Remove { id, expected } => {
            ensure!(
                1 == db.execute(
                    "DELETE FROM bot WHERE id=? AND revision=?",
                    params![id, expected]
                )?,
                STALE
            );
            Ok(Value::Null)
        }
        Op::Commit {
            id,
            expected,
            body,
            wake,
            changes,
            append,
        } => {
            ensure!(
                text(&body, "id")? == id && body.get("lines").is_none(),
                "无效 Bot 元数据"
            );
            let name = text(&body, "name")?;
            let next = body["revision"].as_i64().context("无效版本")?;
            ensure!(
                next > 0 && Some(next) == expected.unwrap_or(0).checked_add(1),
                STALE
            );
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let old = tx
                .query_row("SELECT revision,total FROM bot WHERE id=?1", [&id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })
                .optional()?;
            ensure!(old.map(|(rev, _)| rev) == expected, STALE);
            let start = old.map_or(0, |(_, n)| n);
            let total = start
                .checked_add(append.len().try_into()?)
                .context("消息数量无效")?;
            let body = serde_json::to_string(&body)?;
            tx.execute("INSERT INTO bot(id,name,revision,total,wake,body) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET name=excluded.name,revision=excluded.revision,total=excluded.total,wake=excluded.wake,body=excluded.body",
                params![id,name,next,total,wake,body])?;
            for Edit { seq, row } in changes {
                ensure!(
                    seq >= 0
                        && seq < start
                        && 1 == tx.execute(
                            "UPDATE line SET body=?1 WHERE bot=?2 AND id=?3 AND seq=?4",
                            params![serde_json::to_string(&row)?, id, text(&row, "id")?, seq]
                        )?,
                    STALE
                );
            }
            for (n, row) in append.into_iter().enumerate() {
                let written = tx.execute(
                    "INSERT INTO line(bot,seq,id,body) VALUES(?,?,?,?)",
                    params![
                        id,
                        start + n as i64,
                        text(&row, "id")?,
                        serde_json::to_string(&row)?
                    ],
                )?;
                if written != 1 {
                    bail!("保存消息失败")
                }
            }
            tx.commit()?;
            Ok(json!(total))
        }
    }
}
