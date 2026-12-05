//! 星轨：Butterfly 面板里的待办清单，`~/.nova/orbit.json`。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};

const MAX_ITEMS: usize = 500;
const MAX_TEXT_CHARS: usize = 500;
pub const EV_ORBIT: &str = "orbit:changed";

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub done: bool,
    /// 标星：排在待办最前。
    pub star: bool,
    pub created_at: i64,
    pub done_at: i64,
}

static LOCK: Mutex<()> = Mutex::new(());

fn path() -> PathBuf {
    crate::lyra::config::nova_root().join("orbit.json")
}

fn load() -> Result<Vec<Item>, String> {
    match std::fs::read_to_string(path()) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("orbit.json 解析失败：{e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("读取 orbit.json 失败：{e}")),
    }
}

/// 读改写一次并通知界面刷新。
fn change<T>(app: &AppHandle, f: impl FnOnce(&mut Vec<Item>) -> Result<T, String>) -> Result<T, String> {
    let out = {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = load()?;
        let out = f(&mut items)?;
        let tmp = path().with_extension("json.tmp");
        let json = serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(path().parent().unwrap()).and_then(|_| std::fs::write(&tmp, json)).and_then(|_| std::fs::rename(&tmp, path()))
            .map_err(|e| format!("保存 orbit.json 失败：{e}"))?;
        out
    };
    let _ = app.emit(EV_ORBIT, json!({}));
    Ok(out)
}

fn clean(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() { return Err("内容不能为空".into()); }
    if text.chars().count() > MAX_TEXT_CHARS { return Err(format!("每条最多 {MAX_TEXT_CHARS} 字")); }
    Ok(text.to_string())
}

pub(crate) fn list() -> Result<Vec<Item>, String> {
    load()
}

/// 新增到最前面。
pub(crate) fn add(app: &AppHandle, text: &str) -> Result<Value, String> {
    let text = clean(text)?;
    change(app, |items| {
        if items.len() >= MAX_ITEMS { return Err(format!("星轨最多 {MAX_ITEMS} 条，先清掉已完成的")); }
        let now = crate::threads::now_ms();
        let item = Item { id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(), text, created_at: now, ..Default::default() };
        let out = json!({"ok": true, "id": item.id});
        items.insert(0, item);
        Ok(out)
    })
}

pub(crate) fn set_done(app: &AppHandle, id: &str, done: bool) -> Result<Value, String> {
    change(app, |items| {
        let item = items.iter_mut().find(|i| i.id == id).ok_or("没有这条事项")?;
        item.done = done;
        item.done_at = if done { crate::threads::now_ms() } else { 0 };
        Ok(json!({"ok": true}))
    })
}

/// 界面编辑：patch 里的 text / star 有哪个改哪个。
pub(crate) fn edit(app: &AppHandle, id: &str, patch: &Value) -> Result<(), String> {
    let text = patch["text"].as_str().map(clean).transpose()?;
    change(app, |items| {
        let item = items.iter_mut().find(|i| i.id == id).ok_or("没有这条事项")?;
        if let Some(text) = text.filter(|t| *t != item.text) { item.text = text; }
        if let Some(star) = patch["star"].as_bool().filter(|s| *s != item.star) { item.star = star; }
        Ok(())
    })
}

pub(crate) fn remove(app: &AppHandle, id: &str) -> Result<(), String> {
    change(app, |items| {
        let at = items.iter().position(|i| i.id == id).ok_or("没有这条事项")?;
        items.remove(at);
        Ok(())
    })
}

pub(crate) fn clear_done(app: &AppHandle) -> Result<(), String> {
    change(app, |items| {
        items.retain(|i| !i.done);
        Ok(())
    })
}

// ---------- 前端命令 ----------

#[tauri::command]
pub fn orbit_list() -> Result<Vec<Item>, String> {
    list()
}

#[tauri::command]
pub fn orbit_add(app: AppHandle, text: String) -> Result<Value, String> {
    add(&app, &text)
}

#[tauri::command]
pub fn orbit_done(app: AppHandle, id: String, done: bool) -> Result<Value, String> {
    set_done(&app, &id, done)
}

#[tauri::command]
pub fn orbit_edit(app: AppHandle, id: String, patch: Value) -> Result<(), String> {
    edit(&app, &id, &patch)
}

#[tauri::command]
pub fn orbit_remove(app: AppHandle, id: String) -> Result<(), String> {
    remove(&app, &id)
}

#[tauri::command]
pub fn orbit_clear_done(app: AppHandle) -> Result<(), String> {
    clear_done(&app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_trimmed_and_bounded() {
        assert_eq!(clean("  买牛奶 ").unwrap(), "买牛奶");
        assert!(clean("   ").is_err());
        assert!(clean(&"x".repeat(MAX_TEXT_CHARS + 1)).is_err());
    }
}
