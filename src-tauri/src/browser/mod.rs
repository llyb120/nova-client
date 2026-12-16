//! Unified next-gen browser automation subsystem:
//! - Top-Layer animated virtual mouse cursor & pointer-driven interaction (`page_runtime.js`)
//! - Direct CDP for managed headless or explicitly attached Chrome (`cdp_direct.rs`, `cdp_attached.rs`)
//! - Fast JPEG + Rust-side crisp Set-of-Mark (`[1][2]`) annotation (`annotate.rs`)
//! - Compact 6-tool model interface (`tools.rs`) & unified engine (`engine.rs`)
pub(crate) mod annotate;
mod cdp_attached;
pub(crate) mod cdp_direct;
pub(crate) mod engine;
pub(crate) mod protocol;
pub(crate) mod tools;

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use tauri::{AppHandle, Manager};

fn sidebar_client(app: &AppHandle, thread_id: &str, tag: &str) -> Result<cdp_direct::CdpClient, String> {
    if cdp_attached::is_tag(tag) {
        return cdp_attached::login_sync(app)
            .filter(|sync| sync.owns(thread_id, tag))
            .map(|sync| sync.client)
            .ok_or_else(|| "同步标签已断开或不属于当前会话".into());
    }
    if !cdp_direct::session_tags(app, thread_id).contains(tag) {
        return Err("该标签不属于当前会话，请刷新面板".into());
    }
    cdp_direct::current_client(app).ok_or_else(|| "无头浏览器未启动".into())
}

/// 侧栏手动操作：把一次点击/拖拽/滚动/键盘/导航送进指定标签。
/// 一律走 Tauri IPC，所以 Starlink 下自动在目标机上执行（无需额外白名单）。
#[tauri::command]
pub async fn headless_browser_control(
    app: AppHandle,
    webview: tauri::Webview,
    thread_id: String,
    tab_tag: String,
    action: Value,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    // 防越权：只能操作本会话自己的标签。
    let client = sidebar_client(&app, &thread_id, &tab_tag)?;
    cdp_direct::mark_active_tab_for_thread(&app, &thread_id, &tab_tag);
    let parsed: cdp_direct::ManualBrowserAction =
        serde_json::from_value(action).map_err(|error| format!("无效的操作：{error}"))?;
    cdp_direct::touch(&app);
    let result = client.manual_control(&tab_tag, &parsed).await?;
    // 只有可能改变标签/导航/标题的动作才需要前端重拉视图；
    // 拖拽 move 与滚轮一秒几十次，每次全量刷新会把侧栏卡死。
    let needs_refresh = matches!(
        parsed,
        cdp_direct::ManualBrowserAction::Goto { .. }
            | cdp_direct::ManualBrowserAction::Back
            | cdp_direct::ManualBrowserAction::Forward
            | cdp_direct::ManualBrowserAction::Reload
            | cdp_direct::ManualBrowserAction::Click { .. }
            | cdp_direct::ManualBrowserAction::Press { .. }
    );
    if needs_refresh {
        let _ = tauri::Emitter::emit(&app, "headless:manual", json!({ "threadId": thread_id, "tabTag": tab_tag }));
    }
    Ok(result)
}

/// 手动模式新建标签页：无头未启动时也能一键启动并开页。
#[tauri::command]
pub async fn headless_browser_new_tab(
    app: AppHandle,
    webview: tauri::Webview,
    thread_id: String,
    url: Option<String>,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    let tab = cdp_direct::open_manual_tab(&app, &thread_id, url.as_deref()).await?;
    Ok(json!({
        "tag": tab.tag,
        "title": tab.title,
        "url": tab.url,
        "active": tab.active,
        "loading": tab.loading,
    }))
}

/// 关闭会话自己的标签（防越权关闭其他会话的页）。
#[tauri::command]
pub async fn headless_browser_close_tab(
    app: AppHandle,
    webview: tauri::Webview,
    thread_id: String,
    tab_tag: String,
) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    cdp_direct::close_manual_tab(&app, &thread_id, &tab_tag).await
}

pub(crate) fn init(app: &AppHandle) {
    engine::init(app);
}

pub(crate) fn apply_headless(app: &AppHandle, enabled: bool) {
    cdp_direct::set_prefer_headless(app, enabled);
    if !enabled && cdp_attached::current(app).is_some() {
        cdp_direct::stop_headless(app);
    }
}

pub(crate) fn stop_headless(app: &AppHandle) {
    cdp_direct::stop_headless(app);
}

#[allow(unused_imports)]
pub(crate) use cdp_direct::prewarm_headless;
pub(crate) use cdp_direct::require_headed;

pub(crate) fn bind_thread(app: &AppHandle, thread_id: &str, owner: &str) {
    cdp_direct::bind_thread(app, thread_id, owner);
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
    if let Some(sync) = cdp_attached::login_sync(app) {
        sync.release(thread_id);
    }
    cdp_direct::release_thread(app, thread_id);
    engine::release_thread(app, thread_id);
}

pub(crate) fn tool_owner(root: &Path, owner: &str) -> Result<String, String> {
    engine::tool_owner(root, owner)
}

pub(crate) fn is_headless_for(owner: &str) -> bool {
    engine::is_headless_for(owner)
}

#[allow(dead_code)]
pub(crate) async fn execute_tool(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
) -> Result<Value, String> {
    execute_tool_cancellable(root, name, args, owner, None).await
}

pub(crate) async fn execute_tool_cancellable(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    engine::execute_tool_cancellable(root, name, args, owner, cancelled).await
}

/// Connection control stays on this machine, outside the browser_* and Starlink APIs.
#[tauri::command]
pub async fn chrome_cdp_connection(
    app: AppHandle,
    webview: tauri::Webview,
    operation: String,
    args: Value,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    cdp_attached::control(&app, &operation, &args).await
}

#[tauri::command]
pub async fn chrome_browser_ui(
    app: AppHandle,
    webview: tauri::Webview,
    operation: String,
    args: Value,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    if matches!(operation.as_str(), "connect" | "status") {
        let mut status = cdp_attached::status(&app);
        let running = cdp_direct::current_client(&app).is_some();
        status["headlessConnected"] = json!(running);
        status["headlessPreferred"] = json!(cdp_direct::prefers_headless(&app));
        status["connected"] = json!(running || status["cdpConnected"] == true);
        return Ok(status);
    }
    let state = app.state::<crate::AppState>();
    let id = state
        .active_thread
        .lock()
        .unwrap()
        .clone()
        .ok_or("请先打开会话")?;
    let root = state
        .store
        .lock()
        .unwrap()
        .get(&id)
        .map(|t| std::path::PathBuf::from(&t.cwd))
        .ok_or("会话不存在")?;
    let (tool_name, tool_args) = match operation.as_str() {
        "tabs" => ("browser_tabs", json!({"action": "list"})),
        "open" => ("browser_tabs", json!({"action": "open", "url": args["url"]})),
        "view" | "inspect" => ("browser_view", args),
        _ => (operation.as_str(), args),
    };
    engine::execute_tool(&root, tool_name, &tool_args, &format!("ui:{id}")).await
}

/// Sidebar Headless Browser view: returns this session's tabs + ensures smooth real-time
/// Page.startScreencast pushing live frames (showing the animated virtual cursor!).
#[tauri::command]
pub async fn headless_browser_view(
    app: AppHandle,
    webview: tauri::Webview,
    thread_id: Option<String>,
    tab_tag: Option<String>,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    let sync = cdp_attached::login_sync(&app);
    let managed = cdp_direct::current_client(&app);
    if sync.is_none() && managed.is_none() {
        return Ok(json!({ "enabled": cdp_direct::prefers_headless(&app), "running": false }));
    }
    let mut all = managed.as_ref().map(|c| c.list_tabs()).unwrap_or_default();
    if managed.is_some() {
        cdp_direct::touch(&app);
        let live: HashSet<String> = all.iter().map(|t| t.tag.clone()).collect();
        cdp_direct::prune_dead_tabs(&app, &live);
    }
    if let Some(tid) = thread_id.as_deref() {
        let owned = cdp_direct::session_tags(&app, tid);
        all.retain(|t| owned.contains(&t.tag));
        if let Some(shared) = &sync {
            all.extend(shared.tabs(tid));
        }
    }
    let mut list: Vec<Value> = all
        .into_iter()
        .map(|t| {
            json!({
                "tag": t.tag,
                "title": t.title,
                "url": t.url,
                "active": t.active,
                "loading": t.loading,
            })
        })
        .collect();

    let mut chosen = tab_tag.filter(|tag| list.iter().any(|t| t["tag"] == *tag));
    if chosen.is_none() {
        let thread_active = thread_id
            .as_deref()
            .and_then(|id| cdp_direct::active_tab_for_thread(&app, id));
        chosen = thread_active
            .filter(|tag| list.iter().any(|t| t["tag"] == *tag))
            .or_else(|| {
                list.iter()
                    .find(|t| t["active"] == true)
                    .and_then(|t| t["tag"].as_str().map(str::to_string))
            })
            .or_else(|| list.last().and_then(|t| t["tag"].as_str().map(str::to_string)));
    }
    let Some(tag) = chosen else {
        return Ok(json!({
            "enabled": true,
            "running": true,
            "connected": true,
            "tabs": list,
            "tabTag": Value::Null,
            "notice": if sync.is_some() { "已开启登录态同步。新页面将在所选 Chrome 中以后台标签打开。" } else { "无头使用独立配置。可在设置 → 剑来开启登录态同步。" },
        }));
    };
    // Highlight chosen tab in list
    for item in &mut list {
        item["active"] = json!(item["tag"] == tag);
    }
    let current = list
        .iter()
        .find(|t| t["tag"] == tag)
        .cloned()
        .unwrap_or(Value::Null);

    let client = if cdp_attached::is_tag(&tag) {
        sidebar_client(&app, thread_id.as_deref().ok_or("请打开会话")?, &tag)?
    } else {
        managed.ok_or("无头浏览器未启动")?
    };
    let (image, image_error) = match client.ensure_screencast(&tag, thread_id).await {
        Ok(Some(b64)) => (Some(format!("data:image/jpeg;base64,{b64}")), Value::Null),
        Ok(None) => (None, Value::Null),
        Err(err) => (None, json!(err)),
    };

    // 视口尺寸 + 焦点是否在输入框：手动点击的坐标换算与输入提示都靠它。
    // 查询都带短超时，失败就回退到窗口常量，绝不让面板卡在白屏。
    let (viewport_width, viewport_height, editable) = client.viewport_and_editable(&tag).await;

    Ok(json!({
        "enabled": true,
        "running": true,
        "connected": true,
        "tabs": list,
        "tabTag": tag,
        "title": current["title"],
        "url": current["url"],
        "loading": current["loading"],
        "image": image,
        "imageError": image_error,
        "notice": cdp_attached::is_tag(&tag).then_some("登录态同步中 · 当前页面是 Chrome 后台标签，账号操作会同步生效"),
        "viewportWidth": viewport_width,
        "viewportHeight": viewport_height,
        "editable": editable,
    }))
}

/// Open the current URL using the connected browser’s own login state,
/// and optionally switching this thread's active AI browser control to that headed Chrome tab.
#[tauri::command]
pub async fn headless_browser_open(
    app: AppHandle,
    webview: tauri::Webview,
    tab_tag: String,
    thread_id: Option<String>,
    switch_control: Option<bool>,
) -> Result<Value, String> {
    if webview.label() != "main" {
        return Err("仅 Nova 主界面可用".into());
    }
    open_headless_in_chrome(app, tab_tag, thread_id, switch_control).await
}

async fn open_headless_in_chrome(
    app: AppHandle,
    tab_tag: String,
    thread_id: Option<String>,
    switch_control: Option<bool>,
) -> Result<Value, String> {
    let tid = thread_id.as_deref().filter(|id| !id.trim().is_empty()).ok_or("请先打开会话")?;
    let client = sidebar_client(&app, tid, &tab_tag)?;
    let tab = client
        .list_tabs()
        .into_iter()
        .find(|t| t.tag == tab_tag)
        .ok_or("标签已关闭，请刷新面板")?;
    let url = tab.url;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("只能在真实浏览器打开 HTTP(S) 页面".into());
    }
    let real_tag = if cdp_attached::is_tag(&tab_tag) {
        client.select_tab(&tab_tag).await?;
        Some(tab_tag.clone())
    } else {
        let direct = cdp_attached::current(&app).ok_or(cdp_attached::OFFLINE)?;
        Some(direct.open_tab(&url).await?.tag)
    };
    let should_switch = switch_control.unwrap_or(true);
    let mut switched = false;
    if should_switch {
        if let (Some(tid), Some(rt)) = (
            thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            real_tag.as_deref(),
        ) {
            cdp_direct::require_headed(&app, tid);
            engine::bind_thread_to_real_tab(&app, tid, rt);
            switched = true;
            let _ = tauri::Emitter::emit(
                &app,
                "headless:switched-headed",
                json!({ "threadId": tid, "fromTab": tab_tag, "toTab": rt, "realTabTag": rt, "url": url }),
            );
        }
    }
    Ok(json!({
        "opened": real_tag.is_some(),
        "switched": switched,
        "browser": "chrome",
        "tabTag": real_tag,
        "cookies": 0,
        "localStorage": 0,
        "warnings": ["已在真实 Chrome 打开，使用该浏览器自己的登录态"],
    }))
}

fn find_chrome() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates: Vec<PathBuf> = {
        let mut out = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(key) {
                out.push(PathBuf::from(&base).join(r"Google\Chrome\Application\chrome.exe"));
            }
        }
        // Fallback to Chromium-based Microsoft Edge or Chromium if Google Chrome is absent.
        for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(key) {
                out.push(PathBuf::from(&base).join(r"Microsoft\Edge\Application\msedge.exe"));
                out.push(PathBuf::from(&base).join(r"Chromium\Application\chrome.exe"));
            }
        }
        out
    };
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = {
        let mut out = vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            let apps = PathBuf::from(home).join("Applications");
            out.push(apps.join("Google Chrome.app/Contents/MacOS/Google Chrome"));
            out.push(apps.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge"));
            out.push(apps.join("Chromium.app/Contents/MacOS/Chromium"));
        }
        out
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: Vec<PathBuf> = {
        let names = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "microsoft-edge-stable"];
        let mut out: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .collect();
        for name in names {
            out.push(PathBuf::from("/usr/bin").join(name));
        }
        out
    };
    candidates.into_iter().find(|path| path.is_file())
}
