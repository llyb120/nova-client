//! Unified next-gen browser automation subsystem:
//! - Top-Layer animated virtual mouse cursor & pointer-driven interaction (`page_runtime.js`)
//! - Direct CDP for managed headless or explicitly attached Chrome (`cdp_direct.rs`, `cdp_attached.rs`)
//! - Persistent local WebSocket + compound macro commands for Real Chrome (`ext_ws.rs`)
//! - Fast JPEG + Rust-side crisp Set-of-Mark (`[1][2]`) annotation (`annotate.rs`)
//! - Compact 6-tool model interface (`tools.rs`) & unified engine (`engine.rs`)
pub(crate) mod annotate;
mod cdp_attached;
pub(crate) mod cdp_direct;
pub(crate) mod engine;
pub(crate) mod ext_ws;
pub(crate) mod protocol;
pub(crate) mod tools;

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::Path,
    process::Command,
    sync::{atomic::AtomicBool, Arc},
};
use tauri::{AppHandle, Manager};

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
    if !cdp_direct::session_tags(&app, &thread_id).contains(&tab_tag) {
        return Err("该标签不属于当前会话，请刷新面板".into());
    }
    cdp_direct::mark_active_tab_for_thread(&app, &thread_id, &tab_tag);
    let parsed: cdp_direct::ManualBrowserAction =
        serde_json::from_value(action).map_err(|error| format!("无效的操作：{error}"))?;
    let client = cdp_direct::current_client(&app).ok_or("无头浏览器未启动")?;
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
    ext_ws::set_prefer_headless(app, enabled);
    if !enabled {
        cdp_direct::stop_headless(app);
    }
}

pub(crate) fn stop_headless(app: &AppHandle) {
    cdp_direct::stop_headless(app);
}

#[allow(unused_imports)]
pub(crate) use cdp_direct::prewarm_headless;
pub(crate) use cdp_direct::require_headed;
#[allow(unused_imports)]
pub(crate) use ext_ws::EV_EXT_STATUS;

pub(crate) fn bind_thread(app: &AppHandle, thread_id: &str, owner: &str) {
    cdp_direct::bind_thread(app, thread_id, owner);
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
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

/// 查询真实 Chrome 扩展 WebSocket 连接、已装版本、无痕权限与关联浏览器列表（即使开启无头模式也可用）。
/// 合并升级检测与状态采集为单次每客户端 RPC，避免重复 3x `status` 往返。
pub(crate) async fn extension_status_summary(app: &AppHandle) -> Value {
    let _ = ext_ws::ensure_listening(app).await;
    collect_extension_status_summary(app).await
}

/// 在 WS 已监听时采集完整扩展状态并广播 `browser:ext-status`（避免与 `ensure_listening` 形成异步递归周期）。
pub(crate) async fn collect_extension_status_summary(app: &AppHandle) -> Value {
    let (upgraded, raw_statuses) = ext_ws::upgrade_and_collect_statuses(app).await;
    let bundled_version = ext_ws::bundled_version();
    let connected = ext_ws::is_connected(app);
    let primary_id = ext_ws::primary_client_id(app);
    let primary_status = primary_id
        .as_deref()
        .and_then(|pid| raw_statuses.iter().find(|s| s["clientId"].as_str() == Some(pid)))
        .or_else(|| raw_statuses.first());
    let installed_version = primary_status
        .and_then(|s| s["version"].as_str().map(String::from));
    let incognito_allowed = primary_status.map(|s| s["incognitoAllowed"] == true);
    let extensions: Vec<Value> = raw_statuses
        .into_iter()
        .map(|mut e| {
            if let Some(obj) = e.as_object_mut() {
                obj.remove("clientId");
            }
            e["outdated"] = json!(ext_ws::version_is_older(
                e["version"].as_str(),
                bundled_version.as_deref()
            ));
            e
        })
        .collect();
    let outdated = connected
        && (ext_ws::version_is_older(installed_version.as_deref(), bundled_version.as_deref())
            || extensions.iter().any(|e| e["outdated"] == true));
    let summary = json!({
        "connected": connected,
        "listenPort": ext_ws::listen_port(app),
        "chromiumRunning": ext_ws::is_chromium_running(),
        "incognitoAllowed": incognito_allowed,
        "version": installed_version,
        "installedVersion": installed_version,
        "bundledVersion": bundled_version,
        "outdated": outdated,
        "upgraded": upgraded,
        "extensions": extensions,
        "headlessPreferred": ext_ws::prefers_headless(app),
        "extensionId": ext_ws::EXTENSION_ID,
    });
    ext_ws::emit_rich_status(app, &summary);
    summary
}

/// Detect Chrome binary, extension WebSocket connection, version & incognito permission,
/// and release bundled extension files (v0.2.0) to disk.
#[tauri::command]
pub async fn chrome_dependency_status(
    app: AppHandle,
    quick: Option<bool>,
) -> Result<Value, String> {
    let dir = ext_ws::release_extension(&app)?;
    let bundled_version = ext_ws::bundled_version();
    if quick == Some(true) {
        return Ok(json!({
            "chromePath": ext_ws::find_chrome().map(|p| p.to_string_lossy().to_string()),
            "bundledVersion": bundled_version,
            "extensionDir": dir.to_string_lossy(),
            "extensionId": ext_ws::EXTENSION_ID,
        }));
    }
    let mut out = extension_status_summary(&app).await;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("chromePath".into(), json!(ext_ws::find_chrome().map(|p| p.to_string_lossy().to_string())));
        obj.insert("extensionDir".into(), json!(dir.to_string_lossy()));
    }
    Ok(out)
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
        let port = ext_ws::ensure_listening(&app).await?;
        let mut browsers = ext_ws::live_browsers(&app);
        let direct = cdp_attached::current(&app).is_some();
        if direct {
            browsers.push("Chrome (CDP)".into());
        }
        let headless_connected = cdp_direct::current_client(&app).is_some();
        if headless_connected {
            browsers.push("Google Chrome (无头)".into());
        }
        return Ok(json!({
            "connected": direct || ext_ws::is_connected(&app) || headless_connected,
            "cdpConnected": direct,
            "browser": ext_ws::primary_browser(&app),
            "browsers": browsers,
            "origin": format!("http://127.0.0.1:{port}"),
            "extensionId": ext_ws::EXTENSION_ID,
            "headlessPreferred": ext_ws::prefers_headless(&app),
            "headlessConnected": headless_connected,
        }));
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
    if !ext_ws::prefers_headless(&app) {
        return Ok(json!({ "enabled": false }));
    }
    let Some(client) = cdp_direct::current_client(&app) else {
        return Ok(json!({ "enabled": true, "running": false }));
    };
    cdp_direct::touch(&app);
    let all = client.list_tabs();
    let live: HashSet<String> = all.iter().map(|t| t.tag.clone()).collect();
    cdp_direct::prune_dead_tabs(&app, &live);

    let owned = thread_id.as_deref().map(|id| cdp_direct::session_tags(&app, id));
    let mut list: Vec<Value> = all
        .into_iter()
        .filter(|t| owned.as_ref().is_none_or(|set| set.contains(&t.tag)))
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
            "notice": cdp_direct::notice(&app),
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
        "notice": cdp_direct::notice(&app),
        "viewportWidth": viewport_width,
        "viewportHeight": viewport_height,
        "editable": editable,
    }))
}

/// Open the current headless tab in Real Chrome (only the extension transfers login state),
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
    if let Some(tid) = thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !cdp_direct::session_tags(&app, tid).contains(&tab_tag) {
            return Err("该标签不属于当前会话".into());
        }
    }
    let client = cdp_direct::current_client(&app).ok_or("无头浏览器未启动")?;
    let tab = client
        .list_tabs()
        .into_iter()
        .find(|t| t.tag == tab_tag)
        .ok_or("标签已关闭，请刷新面板")?;
    let url = tab.url;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("只能在真实浏览器打开 HTTP(S) 页面".into());
    }
    let mut warnings = Vec::new();
    // An attached browser uses its own session. Never move credentials between
    // profiles via this path, even when the extension is also installed.
    let (real_tag, imported, restored) = if let Some(direct) = cdp_attached::current(&app) {
        let opened = direct.open_tab(&url).await?;
        warnings.push("已通过 CDP 打开，使用目标 Chrome 自己的登录态".into());
        (Some(opened.tag), 0, 0)
    } else if !ext_ws::is_connected(&app) {
        let chrome = ext_ws::find_chrome().ok_or("未找到 Google Chrome")?;
        Command::new(chrome)
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开真实 Chrome 失败：{e}"))?;
        warnings.push("真实 Chrome 未连接 CDP 或扩展：只打开了页面，未回写无头登录态，也未切换 AI 控制权".into());
        return Ok(json!({
            "opened": true, "switched": false, "browser": "system",
            "cookies": 0, "localStorage": 0, "warnings": warnings,
        }));
    } else {
        let cookies = client.export_cookies().await.unwrap_or_else(|e| {
            warnings.push(format!("读取无头 cookie 失败：{e}"));
            Vec::new()
        });
        let storage = client.export_storage(&tab_tag).await.unwrap_or_else(|e| {
            warnings.push(format!("读取无头 localStorage 失败：{e}"));
            Vec::new()
        });
        if cookies.is_empty() && storage.is_empty() {
            warnings.push("无头浏览器当前没有登录态可回写".into());
        }
        let imported = ext_ws::import_cookies(&app, &cookies).await.unwrap_or_else(|e| {
            warnings.push(format!("回写 cookie 失败：{e}"));
            0
        });
        let opened = ext_ws::request(&app, "open", json!({ "url": url, "focus": true })).await?;
        let real_tag = opened["tabTag"].as_str().map(str::to_string);
        let mut restored = 0usize;
        if let Some(ref rt) = real_tag {
            if !storage.is_empty() {
                match ext_ws::request(&app, "apply_storage", json!({ "tabTag": rt, "pairs": storage })).await {
                    Ok(r) => restored = r["count"].as_u64().unwrap_or(0) as usize,
                    Err(e) => warnings.push(format!("回写 localStorage 失败：{e}")),
                }
            }
        }
        (real_tag, imported, restored)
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
                json!({ "threadId": tid, "fromTab": tab_tag, "toTab": rt, "url": url }),
            );
        }
    }
    Ok(json!({
        "opened": real_tag.is_some(),
        "switched": switched,
        "browser": "chrome",
        "tabTag": real_tag,
        "cookies": imported,
        "localStorage": restored,
        "warnings": warnings,
    }))
}
