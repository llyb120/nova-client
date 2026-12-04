//! Unified pointer-driven browser engine shared by Headless Chrome (direct CDP WS)
//! and Real Chrome (extension persistent WS).
use crate::browser::{
    annotate::{process_screenshot_bytes_with_guard, process_screenshot_with_guard, ShotMapping, SomBox},
    cdp_direct, ext_ws,
    protocol::{
        key_spec, normalized_url, upload_files, upload_files_with_allowlist, RawActResult, RawView,
        Step, TabInfo, ViewOptions,
    },
    tools,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Listener, Manager};

static APP: OnceLock<AppHandle> = OnceLock::new();
const SNAPSHOT_MAX: usize = 64;
const SNAPSHOT_PER_OWNER_MAX: usize = 8;
const SNAPSHOT_TTL: Duration = Duration::from_secs(180);
const ACTIVE_TABS_MAX: usize = 256;
const EVAL_SPILL_BYTES: usize = 65_536;
const LIST_SPILL_BYTES: usize = 32_768;
const REAL_CHROME_YIELD_WINDOW_MS: u64 = 1500;
const REAL_CHROME_ESCAPE_WINDOW_MS: u64 = 5000;

fn check_headed_user_yield(
    headless: bool,
    mutating: bool,
    tool_name: &str,
    escaped: bool,
    intervened: bool,
) -> Option<Value> {
    if headless || !mutating {
        return None;
    }
    if escaped {
        return Some(json!({
            "ok": false,
            "status": "user_intervened",
            "userIntervened": true,
            "escaped": true,
            "tool": tool_name,
            "completed": 0,
            "error": "检测到用户按了 Esc 急停，已立即中止真实 Chrome 操作并放手；本次动作未执行，请勿重试，等待用户进一步指示。",
            "delta": { "changed": false, "userIntervened": true, "escaped": true }
        }));
    }
    if intervened {
        return Some(json!({
            "ok": false,
            "status": "user_intervened",
            "userIntervened": true,
            "tool": tool_name,
            "completed": 0,
            "error": "检测到用户正在操作鼠标或键盘，真实 Chrome 自动化已立即放手让出控制权；本次动作未执行，请等用户完成操作或确认后再继续。",
            "delta": { "changed": false, "userIntervened": true }
        }));
    }
    None
}

fn is_chromium_browser_process(summary: &Value) -> bool {
    let exe = summary["exe"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !exe.is_empty() {
        return matches!(
            exe.as_str(),
            "chrome"
                | "msedge"
                | "chromium"
                | "brave"
                | "arc"
                | "vivaldi"
                | "opera"
                | "chrome_beta"
                | "chrome_dev"
                | "chrome_canary"
        );
    }
    let app = summary["app"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    !app.is_empty()
        && !app.contains("nova")
        && ["chrome", "edge", "chromium", "brave", "arc", "vivaldi", "opera"]
            .iter()
            .any(|kw| app.contains(kw))
}

fn is_native_os_dialog(summary: &Value) -> bool {
    let class = summary["class"].as_str().unwrap_or_default().trim();
    if class == "#32770"
        || class.eq_ignore_ascii_case("Credential Dialog Xaml Host")
        || class.eq_ignore_ascii_case("Shell_Dialog")
        || class.eq_ignore_ascii_case("NUIDialog")
    {
        return true;
    }
    let exe = summary["exe"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(exe.as_str(), "credentialuibroker" | "consent")
}

fn is_chrome_browser_window(summary: &Value) -> bool {
    is_chromium_browser_process(summary) && !is_native_os_dialog(summary)
}

fn detect_chrome_handoff(
    before: Option<&Value>,
    after: Option<&Value>,
    self_pid: u32,
) -> Option<Value> {
    let after = after?;
    let after_hwnd = after["hwnd"].as_u64().filter(|&id| id > 0)?;
    let after_pid = after["pid"].as_u64().unwrap_or(0) as u32;
    if self_pid != 0 && after_pid == self_pid {
        return None;
    }
    if is_chrome_browser_window(after) {
        return None;
    }
    let before_hwnd = before.and_then(|b| b["hwnd"].as_u64()).filter(|&id| id > 0);
    if before_hwnd == Some(after_hwnd) {
        return None;
    }
    let before_is_chrome = before.is_some_and(is_chrome_browser_window);
    let before_is_self = self_pid != 0
        && before.is_some_and(|b| b["pid"].as_u64().unwrap_or(0) as u32 == self_pid);
    let after_is_dialog = is_native_os_dialog(after);
    // Only emit handoff when foreground genuinely transitioned away from Chrome (or from Nova via Chrome)
    // or into a Chromium-owned native OS dialog (e.g. #32770 Open/Save/Print).
    if !before_is_chrome && !before_is_self && !(after_is_dialog && is_chromium_browser_process(after))
    {
        return None;
    }

    let app = after["app"].as_str().unwrap_or_default();
    let class = after["class"].as_str().unwrap_or_default();
    let title = after["title"].as_str().unwrap_or_default();
    let reason = if class == "#32770" {
        "动作后弹出系统原生对话框（文件/保存/打印/确认框），浏览器 DOM 无法直接操作，请切用剑来接管".to_string()
    } else if after_is_dialog {
        "动作后弹出系统身份认证/安全对话框，请切用剑来查看并按需交由用户处理".to_string()
    } else {
        let label = if !title.trim().is_empty() { title } else { app };
        format!("动作后前台已从浏览器切换至外部桌面窗口「{label}」（{app}），请切用剑来接管")
    };
    Some(json!({
        "target": "jianlai",
        "reason": reason,
        "windowId": after_hwnd,
        "app": app,
        "class": class,
        "title": title,
        "suggestedCall": {
            "tool": "jianlai_view",
            "arguments": {
                "target": "window",
                "windowId": after_hwnd
            }
        }
    }))
}

struct AbortOnDrop(Option<tauri::async_runtime::JoinHandle<()>>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[derive(Clone)]
struct ActiveTabBinding {
    tag: String,
    headless_epoch: u64,
    last_used: Instant,
}

#[derive(Clone)]
struct TabSnapshot {
    owner_key: String,
    id: String,
    url: String,
    captured: Instant,
    last_used: Instant,
    viewport: [f64; 3],
    scroll: [f64; 4],
    overlay_open: bool,
    item_sig: u64,
    mapping: Option<ShotMapping>,
    items: Vec<Value>,
    item_lines: Vec<(u32, String)>,
    delivered: Option<crate::visual_guard::Delivered>,
}

pub(crate) struct EngineState {
    started_ms: i64,
    /// Fine-grained per-`(mode, tab)` async mutexes replacing global serialization.
    tab_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `"{owner}:{root}" -> active tab binding (with headless epoch + LRU timestamp)`
    active_tabs: Mutex<HashMap<String, ActiveTabBinding>>,
    /// `"{owner}:{root}:{tag}" -> latest TabSnapshot` (true LRU <= 64, <= 8 per owner, TTL 180s)
    snapshots: Mutex<HashMap<String, TabSnapshot>>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            started_ms: chrono::Utc::now().timestamp_millis(),
            tab_locks: Mutex::new(HashMap::new()),
            active_tabs: Mutex::new(HashMap::new()),
            snapshots: Mutex::new(HashMap::new()),
        }
    }
}

impl EngineState {
    fn lock_for(&self, mode: &str, tab_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let key = format!("{mode}:{tab_key}");
        let mut locks = self.tab_locks.lock().unwrap();
        if locks.len() > 256 {
            locks.retain(|_, v| Arc::strong_count(v) > 1);
        }
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// True-LRU read: updates `last_used` so frequently read snapshots stay warm.
    fn get_snapshot(&self, key: &str) -> Option<TabSnapshot> {
        let mut snaps = self.snapshots.lock().unwrap();
        let expired = snaps.get(key).is_some_and(|s| s.captured.elapsed() > SNAPSHOT_TTL);
        if expired {
            snaps.remove(key);
            return None;
        }
        let snap = snaps.get_mut(key)?;
        snap.last_used = Instant::now();
        Some(snap.clone())
    }

    fn insert_snapshot(&self, key: String, snap: TabSnapshot) {
        let owner_key = snap.owner_key.clone();
        let mut snaps = self.snapshots.lock().unwrap();
        snaps.insert(key, snap);
        snaps.retain(|_, v| v.captured.elapsed() <= SNAPSHOT_TTL);
        // Per-owner quota prevents one chat/subagent from starving all others.
        loop {
            let owner_count = snaps.values().filter(|v| v.owner_key == owner_key).count();
            if owner_count <= SNAPSHOT_PER_OWNER_MAX {
                break;
            }
            let oldest_owner = snaps
                .iter()
                .filter(|(_, v)| v.owner_key == owner_key)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_owner {
                snaps.remove(&k);
            } else {
                break;
            }
        }
        // Global true-LRU eviction by `last_used`
        while snaps.len() > SNAPSHOT_MAX {
            let oldest = snaps
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                snaps.remove(&k);
            } else {
                break;
            }
        }
    }
}

fn key_matches_thread(key: &str, thread_id: &str) -> bool {
    key == thread_id
        || key.starts_with(&format!("ui:{thread_id}:"))
        || key.starts_with(&format!("{thread_id}:"))
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
    if thread_id.trim().is_empty() {
        return;
    }
    let Some(state) = app.try_state::<EngineState>() else { return };
    state.active_tabs.lock().unwrap().retain(|k, _| !key_matches_thread(k, thread_id));
    state.snapshots.lock().unwrap().retain(|k, _| !key_matches_thread(k, thread_id));
}

fn items_signature(items: &[Value]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    items.len().hash(&mut h);
    for it in items {
        it["role"].as_str().unwrap_or_default().hash(&mut h);
        it["name"].as_str().unwrap_or_default().hash(&mut h);
        it["val"].as_str().unwrap_or_default().hash(&mut h);
        it["checked"].as_bool().hash(&mut h);
        it["expanded"].as_bool().hash(&mut h);
        it["inOverlay"].as_bool().hash(&mut h);
    }
    h.finish()
}

pub(crate) fn init(app: &AppHandle) {
    app.manage(EngineState::default());
    ext_ws::init(app);
    cdp_direct::init_headless(app);
    let enabled = app
        .state::<crate::AppState>()
        .settings
        .lock()
        .unwrap()
        .headless_browser_enabled;
    ext_ws::set_prefer_headless(app, enabled);
    let _ = APP.set(app.clone());
    // Dismiss any active virtual mouse cursor only when the task/turn finishes, cancels, or errors
    // (never mid-task while another turn is actively driving the browser).
    let cleanup_app = app.clone();
    app.listen(crate::acp::EV_TURN, move |e| {
        let Ok(v) = serde_json::from_str::<Value>(e.payload()) else { return };
        if v["running"].as_bool().unwrap_or(false) {
            return;
        }
        let ended_tid = v["threadId"].as_str().map(str::to_owned);
        let app_handle = cleanup_app.clone();
        tauri::async_runtime::spawn(async move {
            let another_running = app_handle.try_state::<crate::AppState>().is_some_and(|st| {
                st.store.lock().ok().is_some_and(|store| {
                    store.threads.iter().any(|t| {
                        ended_tid.as_deref() != Some(t.id.as_str()) && crate::is_running(&st, t)
                    })
                })
            });
            if another_running {
                return;
            }
            cdp_direct::dismiss_headless_cursor(&app_handle, None).await;
            if ext_ws::is_connected(&app_handle) {
                let _ = ext_ws::request(&app_handle, "cursor_hide", json!({})).await;
            }
        });
    });
}

fn app_handle() -> Result<&'static AppHandle, String> {
    APP.get().ok_or_else(|| "浏览器工具仅在 Nova 桌面应用内可用".into())
}

pub(crate) fn tool_owner(root: &Path, owner: &str) -> Result<String, String> {
    if owner.trim().is_empty() || owner.len() > 4096 {
        return Err("缺少有效会话标识".into());
    }
    let root = dunce::canonicalize(root).map_err(|e| e.to_string())?;
    if !root.is_dir() {
        return Err("工具工作目录不存在".into());
    }
    Ok(format!("{owner}:{}", root.display()))
}

fn session_key(root: &Path, owner: &str) -> Result<String, String> {
    tool_owner(root, owner)
}

fn shot_dir(app: &AppHandle, owner: &str) -> PathBuf {
    let dir = crate::jianlai::shot_folder(owner, "browser-shots");
    let _ = std::fs::create_dir_all(&dir);
    if dir.is_dir() {
        dir
    } else {
        let fallback = app.state::<crate::AppState>().config_dir.join("browser-shots");
        let _ = std::fs::create_dir_all(&fallback);
        fallback
    }
}

fn bind_tab(state: &EngineState, skey: &str, tag: &str, headless_epoch: u64) {
    let mut active = state.active_tabs.lock().unwrap();
    if active.len() >= ACTIVE_TABS_MAX && !active.contains_key(skey) {
        if let Some(oldest_key) = active
            .iter()
            .min_by_key(|(_, b)| b.last_used)
            .map(|(k, _)| k.clone())
        {
            active.remove(&oldest_key);
        }
    }
    active.insert(
        skey.to_string(),
        ActiveTabBinding {
            tag: tag.to_string(),
            headless_epoch: if tag.starts_with('H') { headless_epoch } else { 0 },
            last_used: Instant::now(),
        },
    );
}

fn resolve_tab(
    state: &EngineState,
    skey: &str,
    explicit: Option<&str>,
    current_headless_epoch: Option<u64>,
) -> Result<String, String> {
    if let Some(tag) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if tag.strip_prefix('C').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            let active = state.active_tabs.lock().unwrap();
            let (_, client) = active
                .get(skey)
                .and_then(|b| b.tag.strip_prefix('C'))
                .and_then(|t| t.split_once('-'))
                .filter(|(n, id)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !id.is_empty())
                .ok_or_else(|| format!("短标签 {tag} 缺少浏览器标识；请调用 browser_tabs(action=\"list\") 并使用返回的完整 tag，无需重新打开网页"))?;
            return Ok(format!("{tag}-{client}"));
        }
        return Ok(tag.to_string());
    }
    let mut active = state.active_tabs.lock().unwrap();
    if let Some(binding) = active.get_mut(skey) {
        if let Some(cur_ep) = current_headless_epoch {
            if binding.tag.starts_with('H') && binding.headless_epoch != 0 && cur_ep != 0 && binding.headless_epoch != cur_ep {
                let stale_tag = binding.tag.clone();
                active.remove(skey);
                drop(active);
                state.snapshots.lock().unwrap().remove(&format!("{skey}:{stale_tag}"));
                return Err("无头浏览器进程已重启，原标签页上下文已失效；请重新调用 browser_tabs(action=\"open\", url=...) 或 browser_tabs(action=\"list\") 打开页面".into());
            }
        }
        binding.last_used = Instant::now();
        return Ok(binding.tag.clone());
    }
    Err("尚未绑定标签页；请先调用 browser_tabs(action=\"list\") 查找或 browser_tabs(action=\"open\", url=...) 打开网页".into())
}

fn parse_screenshot_arg(val: Option<&Value>, default_bool: bool) -> (bool, bool) {
    match val {
        Some(Value::Bool(b)) => (*b, false),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("auto") => (true, true),
        _ => (default_bool, false),
    }
}

fn extract_raw_view(mut val: Value, binary: Option<Vec<u8>>, nested_key: Option<&str>) -> Option<RawView> {
    let view_val = match nested_key {
        Some(k) => val.as_object_mut()?.remove(k)?,
        None => val,
    };
    let mut raw: RawView = serde_json::from_value(view_val).ok()?;
    if binary.is_some() {
        raw.screenshot_bytes = binary;
    }
    Some(raw)
}

fn strip_coords_tail(line: &str) -> &str {
    line.rsplit_once(" @(").map(|(head, _)| head).unwrap_or(line)
}

fn compute_elements_diff(prev: &[(u32, String)], curr: &[(u32, String)]) -> Option<String> {
    let prev_map: HashMap<u32, &str> = prev.iter().map(|(id, l)| (*id, l.as_str())).collect();
    let curr_ids: HashSet<u32> = curr.iter().map(|(id, _)| *id).collect();
    let mut diffs: Vec<String> = Vec::new();
    for (id, line) in curr {
        match prev_map.get(id) {
            None => diffs.push(format!("+ {line}")),
            Some(old_line) => {
                if strip_coords_tail(old_line) != strip_coords_tail(line) {
                    diffs.push(format!("~ {line}"));
                }
            }
        }
    }
    for (id, old_line) in prev {
        if !curr_ids.contains(id) {
            let short = strip_coords_tail(old_line);
            let clipped: String = short.chars().take(80).collect();
            diffs.push(format!("- {clipped}"));
        }
    }
    if diffs.is_empty() {
        return None;
    }
    let total = diffs.len();
    if total > 40 {
        diffs.truncate(40);
        diffs.push(format!("... (+{} more changes)", total - 40));
    }
    Some(diffs.join("\n"))
}

fn spill_json_file(app: &AppHandle, owner: &str, prefix: &str, json_text: &str) -> Result<String, String> {
    let dir = shot_dir(app, owner);
    let path = dir.join(format!("{prefix}-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&path, json_text.as_bytes()).map_err(|e| format!("写入临时结果文件失败：{e}"))?;
    Ok(path.to_string_lossy().to_string())
}

pub(crate) fn is_headless_for(owner: &str) -> bool {
    APP.get().is_some_and(|app| {
        ext_ws::prefers_headless_for(app, owner) && !cdp_direct::requires_headed(app, owner)
    })
}

/// Public entry point for Lyra tool execution (delegates to cancellable variant).
pub(crate) async fn execute_tool(root: &Path, name: &str, args: &Value, owner: &str) -> Result<Value, String> {
    execute_tool_cancellable(root, name, args, owner, None).await
}

/// Cancellable entry point for Wave 2 visual tool cancellation propagation.
pub(crate) async fn execute_tool_cancellable(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err("操作已取消".into());
    }
    let checked = tools::validate(name, args)?;
    let app = app_handle()?;
    let skey = session_key(root, owner)?;

    if name == "browser_experience" {
        return execute_experience(app, &skey, &checked).await;
    }
    let headless = ext_ws::prefers_headless_for(app, owner) && !cdp_direct::requires_headed(app, owner);
    if name == "browser_debug" && checked["kind"].as_str() == Some("status") {
        let mut status = crate::browser::extension_status_summary(app).await;
        status["headlessPreferred"] = json!(headless);
        return Ok(status);
    }

    let mutating = matches!(name, "browser_act" | "browser_eval")
        || (name == "browser_tabs" && checked["action"].as_str() != Some("list"));

    // Wave A2: Real Chrome 8ms physical human yield + Esc emergency stop (never affects headless Chrome).
    if let Some(yielded) = check_headed_user_yield(
        headless,
        mutating,
        name,
        crate::jianlai::escape_requested(REAL_CHROME_ESCAPE_WINDOW_MS),
        crate::jianlai::user_intervened_recently(REAL_CHROME_YIELD_WINDOW_MS),
    ) {
        return Ok(yielded);
    }

    if !headless {
        crate::employee::claim_desktop(owner, mutating).await?;
    }
    let _lease = if !headless && mutating {
        Some(
            crate::jianlai::acquire_physical_desktop_lock(
                "chrome",
                Duration::from_secs(10),
                cancelled.clone(),
            )
            .await?,
        )
    } else {
        None
    };

    let state = app.state::<EngineState>();
    let cancel_ref = cancelled.as_deref();

    let mut result = match name {
        "browser_tabs" => exec_tabs(app, &state, &skey, owner, headless, &checked, cancel_ref).await?,
        "browser_view" => exec_view(app, &state, &skey, owner, headless, &checked, cancel_ref).await?,
        "browser_act" => exec_act(app, &state, &skey, root, owner, headless, &checked, cancel_ref).await?,
        "browser_eval" => exec_eval(app, &state, &skey, owner, headless, &checked, cancel_ref).await?,
        "browser_debug" => exec_debug(app, &state, &skey, owner, headless, &checked, cancel_ref).await?,
        _ => return Err(format!("未知浏览器工具：{name}")),
    };

    // Attach site experience hints automatically when first landing on a site.
    if let Some(url) = result["url"].as_str() {
        if let Ok(parsed) = tauri::Url::parse(url) {
            let origin = parsed.origin().ascii_serialization();
            if let Some(hint) = crate::tool_experience::hint(&crate::tool_experience::dir(), "chrome", &skey, &origin) {
                result["experienceHint"] = hint;
            }
        }
    }
    Ok(result)
}

async fn exec_tabs(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let action = args["action"].as_str().unwrap_or("list");
    let with_view = args["view"].as_bool().unwrap_or(true);
    let view_opts = ViewOptions::default();
    let mode = if headless { "headless" } else { "real" };
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let lock_key = match action {
        "list" | "open" => "_tabs".to_string(),
        _ => resolve_tab(state, skey, args["tab"].as_str(), cur_epoch).unwrap_or_else(|_| "_tabs".to_string()),
    };
    let tab_mutex = state.lock_for(mode, &lock_key);
    let guard = tab_mutex.lock().await;

    if headless {
        let client = cdp_direct::ensure_headless(app).await?;
        let epoch = cdp_direct::headless_epoch(app);
        match action {
            "list" => {
                // Purge stale active bindings from an older crashed headless epoch
                state.active_tabs.lock().unwrap().retain(|_, b| {
                    !(b.tag.starts_with('H') && b.headless_epoch != 0 && b.headless_epoch != epoch)
                });
                let mut tabs = client.list_tabs();
                if let Some(q) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let ql = q.to_lowercase();
                    tabs.retain(|t| t.title.to_lowercase().contains(&ql) || t.url.to_lowercase().contains(&ql));
                    if tabs.len() == 1 && tabs[0].controllable {
                        let tag = tabs[0].tag.clone();
                        bind_tab(state, skey, &tag, epoch);
                        cdp_direct::claim_tab(app, owner, &tag);
                        let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                        let raw_opt = if with_view { client.view_cancellable(&tag, &view_opts, cancelled).await.ok() } else { None };
                        drop(guard);
                        if let Some(raw) = raw_opt {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        return Ok(out);
                    }
                }
                Ok(json!({ "tabs": compact_tabs(&tabs), "mode": "headless" }))
            }
            "open" => {
                let url = args["url"].as_str().unwrap_or("about:blank");
                let tab = client.open_tab(url).await?;
                let tag = tab.tag.clone();
                bind_tab(state, skey, &tag, epoch);
                cdp_direct::claim_tab(app, owner, &tag);
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&client.list_tabs()) });
                let view_res = if with_view && url != "about:blank" {
                    Some(client.view_cancellable(&tag, &view_opts, cancelled).await)
                } else {
                    None
                };
                drop(guard);
                if let Some(res) = view_res {
                    match res {
                        Ok(raw) => {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        Err(e) => out["viewError"] = json!(e),
                    }
                }
                Ok(out)
            }
            "goto" | "switch" | "close" | "back" | "forward" | "reload" => {
                let tag = resolve_tab(state, skey, args["tab"].as_str(), Some(epoch))?;
                match action {
                    "goto" => {
                        let url = args["url"].as_str().ok_or("goto 需要 url")?;
                        client.goto(&tag, url).await?;
                    }
                    "switch" => client.select_tab(&tag).await?,
                    "close" => {
                        client.close_tab(&tag).await?;
                        state.active_tabs.lock().unwrap().retain(|k, b| !(k == skey && b.tag == tag));
                        state.snapshots.lock().unwrap().remove(&format!("{skey}:{tag}"));
                        return Ok(json!({ "closed": tag, "tabs": compact_tabs(&client.list_tabs()) }));
                    }
                    "back" => client.navigate_history(&tag, -1).await?,
                    "forward" => client.navigate_history(&tag, 1).await?,
                    "reload" => client.reload(&tag).await?,
                    _ => unreachable!(),
                }
                bind_tab(state, skey, &tag, epoch);
                cdp_direct::claim_tab(app, owner, &tag);
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&client.list_tabs()) });
                let view_res = if with_view {
                    Some(client.view_cancellable(&tag, &view_opts, cancelled).await)
                } else {
                    None
                };
                drop(guard);
                if let Some(res) = view_res {
                    match res {
                        Ok(raw) => {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        Err(e) => out["viewError"] = json!(e),
                    }
                }
                Ok(out)
            }
            _ => Err(format!("未知 action：{action}")),
        }
    } else {
        // Real Chrome via persistent WebSocket extension (supports binary screenshot frames!)
        match action {
            "list" => {
                let filter = args["incognito"].as_bool().map_or_else(|| json!({}), |v| json!({ "incognito": v }));
                let res = ext_ws::request_cancellable(app, "tabs", filter, cancelled).await?;
                let mut tabs: Vec<TabInfo> = serde_json::from_value(res["tabs"].clone())
                    .map_err(|e| format!("无法解析 Chrome 标签列表：{e}"))?;
                if let Some(q) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let ql = q.to_lowercase();
                    tabs.retain(|t| t.title.to_lowercase().contains(&ql) || t.url.to_lowercase().contains(&ql));
                    if tabs.len() == 1 && tabs[0].controllable {
                        let tag = tabs[0].tag.clone();
                        bind_tab(state, skey, &tag, 0);
                        let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                        let raw_opt = if with_view {
                            ext_ws::request_with_binary_cancellable(app, "view", json!({ "tabTag": tag, "viewOpts": view_opts }), cancelled)
                                .await
                                .ok()
                                .and_then(|(val, bin)| extract_raw_view(val, bin, None))
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some(raw) = raw_opt {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        return Ok(out);
                    }
                }
                Ok(json!({ "tabs": compact_tabs(&tabs), "incognitoAllowed": res["incognitoAllowed"] }))
            }
            "open" => {
                let url = match args["url"].as_str() {
                    Some(u) => Some(normalized_url(u)?.to_string()),
                    None => None,
                };
                let mut payload = json!({ "url": url, "incognito": args.get("incognito") });
                if with_view && url.is_some() {
                    payload["viewOpts"] = serde_json::to_value(&view_opts).unwrap();
                }
                let (val, bin) = ext_ws::request_with_binary_cancellable(app, "open", payload, cancelled).await?;
                let tag = val["tabTag"].as_str().ok_or("打开标签失败")?.to_string();
                bind_tab(state, skey, &tag, 0);
                let tabs: Vec<TabInfo> = serde_json::from_value(val["tabs"].clone()).unwrap_or_default();
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                let raw_opt = extract_raw_view(val, bin, Some("view"));
                drop(guard);
                if let Some(raw) = raw_opt {
                    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                    merge_object(&mut out, formatted);
                }
                Ok(out)
            }
            "goto" | "switch" | "close" | "back" | "forward" | "reload" => {
                let tag = resolve_tab(state, skey, args["tab"].as_str(), None)?;
                let op = match action {
                    "switch" => "select_tab",
                    "close" => "close_tab",
                    other => other,
                };
                let mut payload = json!({ "tabTag": tag });
                if action == "goto" {
                    let u = args["url"].as_str().ok_or("goto 需要 url")?;
                    payload["url"] = json!(normalized_url(u)?.to_string());
                }
                if action != "close" && with_view {
                    payload["viewOpts"] = serde_json::to_value(&view_opts).unwrap();
                }
                let (val, bin) = ext_ws::request_with_binary_cancellable(app, op, payload, cancelled).await?;
                let tabs: Vec<TabInfo> = serde_json::from_value(val["tabs"].clone()).unwrap_or_default();
                if action == "close" {
                    state.active_tabs.lock().unwrap().retain(|k, b| !(k == skey && b.tag == tag));
                    state.snapshots.lock().unwrap().remove(&format!("{skey}:{tag}"));
                    return Ok(json!({ "closed": tag, "tabs": compact_tabs(&tabs) }));
                }
                bind_tab(state, skey, &tag, 0);
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                let raw_opt = extract_raw_view(val, bin, Some("view"));
                drop(guard);
                if let Some(raw) = raw_opt {
                    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                    merge_object(&mut out, formatted);
                }
                Ok(out)
            }
            _ => Err(format!("未知 action：{action}")),
        }
    }
}

async fn exec_view(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let tag = resolve_tab(state, skey, args["tab"].as_str(), cur_epoch)?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));

    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let (want_shot, is_auto) = parse_screenshot_arg(args.get("screenshot"), true);
    let diff_requested = args["diff"] == true;

    let mut opts = ViewOptions {
        scope: args["scope"].as_str().map(str::to_string),
        query: args["query"].as_str().map(str::to_string),
        max_items: args["maxItems"].as_u64().map(|n| n as u32),
        max_text_chars: args["maxTextChars"].as_u64().map(|n| n as u32),
        screenshot: want_shot,
        screenshot_auto: is_auto,
        annotate: true,
        zoom_id: None,
        zoom_rect: None,
        prev_url: prev_snap.as_ref().map(|s| s.url.clone()),
        prev_overlay: prev_snap.as_ref().is_some_and(|s| s.overlay_open),
        has_prev_shot: prev_snap.as_ref().is_some_and(|s| s.mapping.is_some()),
    };

    if let Some(zoom) = args.get("zoom").and_then(Value::as_object) {
        // Explicit zoom always requires a screenshot
        opts.screenshot = true;
        opts.screenshot_auto = false;
        if let Some(id) = zoom.get("id").and_then(Value::as_u64) {
            opts.zoom_id = Some(id as u32);
        } else if let (Some(x), Some(y), Some(w), Some(h)) = (
            zoom.get("x").and_then(Value::as_f64),
            zoom.get("y").and_then(Value::as_f64),
            zoom.get("width").and_then(Value::as_f64),
            zoom.get("height").and_then(Value::as_f64),
        ) {
            // Map image pixel zoom rect -> CSS coordinates using latest snapshot mapping (never silent identity fallback!).
            let Some(m) = prev_snap.as_ref().and_then(|s| s.mapping.as_ref()) else {
                return Err("当前标签页缺少最新截图坐标映射（可能已过期或上次未截图），无法按像素区域 zoom；请先调用 browser_view(screenshot=true) 或改用 zoom.id".into());
            };
            let (cx0, cy0) = m.image_to_css(x, y)?;
            let (cx1, cy1) = m.image_to_css((x + w).min(m.pixel_width as f64), (y + h).min(m.pixel_height as f64))?;
            opts.zoom_rect = Some([cx0, cy0, (cx1 - cx0).max(1.0), (cy1 - cy0).max(1.0)]);
        }
    }

    let mode = if headless { "headless" } else { "real" };
    let tab_mutex = state.lock_for(mode, &tag);
    let raw = {
        let _guard = tab_mutex.lock().await;
        if headless {
            let client = cdp_direct::ensure_headless(app).await?;
            let epoch = cdp_direct::headless_epoch(app);
            bind_tab(state, skey, &tag, epoch);
            cdp_direct::claim_tab(app, owner, &tag);
            client.view_cancellable(&tag, &opts, cancelled).await?
        } else {
            let (val, bin) = ext_ws::request_with_binary_cancellable(app, "view", json!({ "tabTag": tag, "viewOpts": opts }), cancelled).await?;
            extract_raw_view(val, bin, None).ok_or("解析页面视图失败")?
        }
    };

    let track_stream = opts.query.as_deref().is_none_or(str::is_empty) && opts.zoom_id.is_none() && opts.zoom_rect.is_none();
    let shot_skipped = raw.screenshot_b64.is_none() && raw.screenshot_bytes.is_none();
    let use_diff = diff_requested || (is_auto && shot_skipped);
    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, track_stream, use_diff).await?;
    Ok(formatted)
}

#[allow(clippy::too_many_arguments)]
async fn exec_act(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    root: &Path,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let tag = resolve_tab(state, skey, args["tab"].as_str(), cur_epoch)?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));

    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let mapping = prev_snap.as_ref().and_then(|s| s.mapping.clone());

    let raw_steps = args["steps"].as_array().ok_or("缺少 steps")?;
    let mut steps: Vec<Step> = Vec::with_capacity(raw_steps.len());
    let mut uses_raw_coords = false;
    let mut needs_visual_step = false;
    for raw in raw_steps {
        let mut step: Step = serde_json::from_value(raw.clone())
            .map_err(|e| format!("动作步骤格式无效：{e}"))?;
        let is_hover = matches!(step, Step::Hover { .. });
        // Validate & map image-pixel coordinates -> CSS viewport coordinates!
        match &mut step {
            Step::Click { id, x, y, .. } | Step::Hover { id, x, y } => {
                if is_hover {
                    needs_visual_step = true;
                }
                if id.is_none() {
                    uses_raw_coords = true;
                    let (px, py) = (x.ok_or("缺少 id 或 x/y 坐标")?, y.ok_or("缺少 id 或 x/y 坐标")?);
                    let (cx, cy) = map_point(mapping.as_ref(), px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Type { id, x, y, .. } => {
                if id.is_none() && (x.is_some() || y.is_some()) {
                    uses_raw_coords = true;
                    let (px, py) = (x.ok_or("type 坐标缺少 x")?, y.ok_or("type 坐标缺少 y")?);
                    let (cx, cy) = map_point(mapping.as_ref(), px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Drag { x1, y1, x2, y2, from_id, to_id, .. } => {
                needs_visual_step = true;
                if from_id.is_none() {
                    if let (Some(px1), Some(py1)) = (*x1, *y1) {
                        uses_raw_coords = true;
                        let (cx1, cy1) = map_point(mapping.as_ref(), px1, py1)?;
                        *x1 = Some(cx1);
                        *y1 = Some(cy1);
                    }
                }
                if to_id.is_none() {
                    if let (Some(px2), Some(py2)) = (*x2, *y2) {
                        uses_raw_coords = true;
                        let (cx2, cy2) = map_point(mapping.as_ref(), px2, py2)?;
                        *x2 = Some(cx2);
                        *y2 = Some(cy2);
                    }
                }
            }
            Step::Scroll { id, x, y, .. } => {
                if id.is_none() && (x.is_some() || y.is_some()) {
                    let (px, py) = (x.unwrap_or(640.0), y.unwrap_or(400.0));
                    let (cx, cy) = map_point(mapping.as_ref(), px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Press { key } => {
                if key_spec(key).is_none() {
                    return Err(format!("不支持的按键：{key}"));
                }
            }
            Step::Upload { files, .. } => {
                // Fast path: workspace <cwd>. Fallback: strict session download allowlist (NEVER broad ~/Downloads!).
                match upload_files(root, files) {
                    Ok(ok_files) => *files = ok_files,
                    Err(_) => {
                        let mut extra_dirs: Vec<PathBuf> = Vec::new();
                        let mut extra_files: Vec<PathBuf> = Vec::new();
                        if headless {
                            let dl_dir = app.state::<crate::AppState>().config_dir.join("headless-downloads");
                            extra_dirs.push(dl_dir);
                            if let Some(c) = cdp_direct::current_client(app) {
                                extra_files.extend(c.completed_download_paths());
                            }
                        } else if let Ok(dl) = ext_ws::request_cancellable(
                            app,
                            "downloads",
                            json!({ "since": state.started_ms }),
                            cancelled,
                        )
                        .await
                        {
                            if let Some(arr) = dl["downloads"].as_array() {
                                for d in arr {
                                    if d["state"].as_str() == Some("complete") && d["exists"] != false {
                                        if let Some(p) = d["path"].as_str().filter(|s| !s.is_empty()) {
                                            extra_files.push(PathBuf::from(p));
                                        }
                                    }
                                }
                            }
                        }
                        *files = upload_files_with_allowlist(root, files, &extra_dirs, &extra_files)?;
                    }
                }
            }
            Step::Wait { .. }
            | Step::WaitUntil { .. }
            | Step::Expect { .. }
            | Step::CollectList { .. }
            | Step::Dismiss
            | Step::Dialog { .. } => {}
        }
        steps.push(step);
    }

    let expect_state = if uses_raw_coords {
        prev_snap.as_ref().map(|s| {
            json!({
                "url": s.url,
                "scrollX": s.scroll[0],
                "scrollY": s.scroll[1],
                "vw": s.viewport[0],
                "vh": s.viewport[1],
            })
        })
    } else {
        None
    };

    let clipboard_before = crate::clipboard::sequence();
    let (want_shot, mut is_auto) = parse_screenshot_arg(args.get("screenshot"), true);
    if is_auto && (uses_raw_coords || needs_visual_step) {
        is_auto = false;
    }
    let view_opts = ViewOptions {
        screenshot: want_shot,
        screenshot_auto: is_auto,
        prev_url: prev_snap.as_ref().map(|s| s.url.clone()),
        prev_overlay: prev_snap.as_ref().is_some_and(|s| s.overlay_open),
        has_prev_shot: prev_snap.as_ref().is_some_and(|s| s.mapping.is_some()),
        ..Default::default()
    };

    let mode = if headless { "headless" } else { "real" };
    let tab_mutex = state.lock_for(mode, &tag);
    // Wave A3: Probe foreground window (<0.2ms read-only Win32) before & after headed real-Chrome act
    // to automatically detect native OS dialogs (#32770/auth) or external desktop app handoffs.
    let mut fg_before: Option<Value> = None;
    let mut fg_after: Option<Value> = None;
    let mut act_res: RawActResult = {
        let _guard = tab_mutex.lock().await;
        if headless {
            let client = cdp_direct::ensure_headless(app).await?;
            let epoch = cdp_direct::headless_epoch(app);
            bind_tab(state, skey, &tag, epoch);
            cdp_direct::claim_tab(app, owner, &tag);
            client
                .act_with_options(&tag, &steps, root, Some(&view_opts), expect_state.as_ref(), cancelled)
                .await?
        } else {
            // Re-check physical human yield right before sending real-Chrome interactive input.
            if let Some(yielded) = check_headed_user_yield(
                false,
                true,
                "browser_act",
                crate::jianlai::escape_requested(REAL_CHROME_ESCAPE_WINDOW_MS),
                crate::jianlai::user_intervened_recently(REAL_CHROME_YIELD_WINDOW_MS),
            ) {
                return Ok(yielded);
            }
            fg_before = crate::jianlai::foreground_window_summary();
            let mut payload = json!({
                "tabTag": tag,
                "steps": steps,
                "viewOpts": view_opts,
            });
            if let Some(ref exp) = expect_state {
                payload["expectState"] = exp.clone();
            }
            // Cooperative 8ms physical human input / Esc watcher while headed multi-step act is in flight.
            let act_cancel = Arc::new(AtomicBool::new(
                cancelled.is_some_and(|c| c.load(Ordering::Relaxed)),
            ));
            let mid_flight_yield = Arc::new(AtomicBool::new(false));
            let mid_flight_escaped = Arc::new(AtomicBool::new(false));
            let watch_cancel = act_cancel.clone();
            let watch_yield = mid_flight_yield.clone();
            let watch_escaped = mid_flight_escaped.clone();
            let _watcher = AbortOnDrop(Some(tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(8));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    if crate::jianlai::escape_requested(REAL_CHROME_ESCAPE_WINDOW_MS) {
                        watch_escaped.store(true, Ordering::Release);
                        watch_yield.store(true, Ordering::Release);
                        watch_cancel.store(true, Ordering::Release);
                        break;
                    }
                    if crate::jianlai::user_intervened_recently(REAL_CHROME_YIELD_WINDOW_MS) {
                        watch_yield.store(true, Ordering::Release);
                        watch_cancel.store(true, Ordering::Release);
                        break;
                    }
                }
            })));
            // Also bridge parent cancellation into act_cancel.
            let combined_cancel = if let Some(parent) = cancelled {
                let c_flag = act_cancel.clone();
                let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
                let req_fut = ext_ws::request_with_binary_cancellable(app, "act", payload, Some(&act_cancel));
                tokio::pin!(req_fut);
                let mut poll_parent = tokio::time::interval(Duration::from_millis(12));
                let res = loop {
                    tokio::select! {
                        out = &mut req_fut => break out,
                        _ = poll_parent.tick() => {
                            if parent.load(Ordering::Relaxed) {
                                c_flag.store(true, Ordering::Release);
                            }
                        }
                        _ = &mut done_rx => {}
                    }
                };
                drop(done_tx);
                res
            } else {
                ext_ws::request_with_binary_cancellable(app, "act", payload, Some(&act_cancel)).await
            };
            drop(_watcher);
            let (val, bin) = match combined_cancel {
                Ok(pair) => pair,
                Err(err) => {
                    if mid_flight_yield.load(Ordering::Acquire) {
                        let esc = mid_flight_escaped.load(Ordering::Acquire);
                        let msg = if esc {
                            "执行期间检测到用户按了 Esc 急停，已立即中止真实 Chrome 批动作并放手；部分步骤可能已执行，请勿盲目重放不可逆操作。"
                        } else {
                            "执行期间检测到用户正在操作鼠标或键盘，已立即中止真实 Chrome 批动作并让出控制权；部分步骤可能已执行，请等用户完成后再观察继续。"
                        };
                        return Ok(json!({
                            "ok": false,
                            "status": "user_intervened",
                            "userIntervened": true,
                            "escaped": esc,
                            "partial": true,
                            "tab": tag,
                            "error": msg,
                            "delta": { "changed": false, "userIntervened": true, "escaped": esc }
                        }));
                    }
                    return Err(err);
                }
            };
            fg_after = crate::jianlai::foreground_window_summary();
            let mut parsed: RawActResult = serde_json::from_value(val)
                .map_err(|e| format!("解析动作结果失败：{e}"))?;
            if let (Some(bytes), Some(ref mut v)) = (bin, parsed.view.as_mut()) {
                v.screenshot_bytes = Some(bytes);
            }
            parsed
        }
    };
    let handoff = (!headless)
        .then(|| detect_chrome_handoff(fg_before.as_ref(), fg_after.as_ref(), std::process::id()))
        .flatten();

    // If a single controllable popup tab opened, automatically bind the session to it!
    let final_tag = if act_res.opened_tabs.len() == 1 && act_res.opened_tabs[0].controllable {
        let new_tag = act_res.opened_tabs[0].tag.clone();
        let epoch = if headless { cdp_direct::headless_epoch(app) } else { 0 };
        bind_tab(state, skey, &new_tag, epoch);
        if headless {
            cdp_direct::claim_tab(app, owner, &new_tag);
        }
        new_tag
    } else {
        tag.clone()
    };

    let mut out = json!({
        "ok": act_res.ok,
        "tab": final_tag,
        "completed": act_res.completed,
        "actions": act_res.actions,
        "actionMs": act_res.action_ms,
    });
    if let Some(err) = act_res.error {
        out["error"] = json!(err);
    }
    if let Some(ref dlg) = act_res.dialog {
        out["dialog"] = dlg.clone();
    }
    if let Some(ref fc) = act_res.file_chooser {
        out["fileChooser"] = fc.clone();
    }
    if let Some(v) = act_res.verified {
        out["verified"] = json!(v);
    }
    if !act_res.expect_results.is_empty() {
        out["expectResults"] = json!(act_res.expect_results);
    }
    if let Some(coll) = act_res.collected.take() {
        let serialized = serde_json::to_string(&coll).unwrap_or_default();
        if serialized.len() > LIST_SPILL_BYTES {
            match spill_json_file(app, owner, "list", &serialized) {
                Ok(path) => {
                    let sample: Vec<Value> = coll["items"]
                        .as_array()
                        .map(|a| a.iter().take(10).cloned().collect())
                        .unwrap_or_default();
                    out["collected"] = json!({
                        "totalCollected": coll["totalCollected"],
                        "scrolls": coll["scrolls"],
                        "reachedEnd": coll["reachedEnd"],
                        "truncated": true,
                        "bytes": serialized.len(),
                        "filePath": path,
                        "sample": sample,
                    });
                }
                Err(_) => out["collected"] = coll,
            }
        } else {
            out["collected"] = coll;
        }
    }
    if let Some(notes) = args.get("notes").filter(|v| !v.is_null()) {
        out["notes"] = notes.clone();
    }
    if !act_res.opened_tabs.is_empty() {
        out["openedTabs"] = json!(compact_tabs(&act_res.opened_tabs));
    }
    if let Some(copied) = crate::clipboard::copied_since(clipboard_before) {
        out["clipboard"] = copied;
    }

    // Record semantic steps into site experience auto-trail.
    let before_url = prev_snap.as_ref().map(|s| s.url.as_str()).unwrap_or_default();
    let trail_steps: Vec<String> = steps[..act_res.completed.min(steps.len())]
        .iter()
        .filter_map(|st| trail_step(prev_snap.as_ref().map(|s| s.items.as_slice()).unwrap_or(&[]), st))
        .collect();

    if let Some(mut raw_view) = act_res.view {
        let after_url = raw_view.url.clone();
        let after_title = raw_view.title.clone();
        let after_overlay_open = raw_view.overlay.is_some();
        let after_focused = raw_view.focused.clone();
        let after_dialog = raw_view.dialog.clone().or_else(|| act_res.dialog.clone());
        let after_fc = raw_view.file_chooser.clone().or_else(|| act_res.file_chooser.clone());
        let after_item_sig = items_signature(&raw_view.items);
        let after_scroll_y = raw_view
            .scroll_info
            .as_ref()
            .and_then(|si| si["y"].as_f64())
            .unwrap_or(raw_view.scroll[1]);
        let after_scroll_x = raw_view.scroll[0];
        let mut shot_taken = raw_view.screenshot_b64.is_some() || raw_view.screenshot_bytes.is_some();

        let url_changed = prev_snap.as_ref().is_some_and(|p| p.url != after_url);
        let scroll_changed = prev_snap.as_ref().is_some_and(|p| {
            (p.scroll[0] - after_scroll_x).abs() > 2.0 || (p.scroll[1] - after_scroll_y).abs() > 2.0
        });
        let overlay_changed = prev_snap.as_ref().is_some_and(|p| p.overlay_open != after_overlay_open);
        let items_changed = prev_snap.as_ref().is_none_or(|p| p.item_sig != after_item_sig);

        // If screenshot="auto" skipped the shot, and the action failed, stalled, or assertion failed -> capture visual fallback!
        let pre_changed = url_changed
            || scroll_changed
            || overlay_changed
            || items_changed
            || after_dialog.is_some()
            || after_fc.is_some()
            || handoff.is_some()
            || !act_res.opened_tabs.is_empty();
        if is_auto && !shot_taken && (!act_res.ok || !pre_changed || act_res.verified == Some(false)) {
            let fallback_opts = ViewOptions { screenshot: true, ..Default::default() };
            let fallback_view = {
                let _guard = tab_mutex.lock().await;
                if headless {
                    if let Ok(client) = cdp_direct::ensure_headless(app).await {
                        client.view_cancellable(&final_tag, &fallback_opts, cancelled).await.ok()
                    } else {
                        None
                    }
                } else {
                    ext_ws::request_with_binary_cancellable(app, "view", json!({ "tabTag": final_tag, "viewOpts": fallback_opts }), cancelled)
                        .await
                        .ok()
                        .and_then(|(val, bin)| extract_raw_view(val, bin, None))
                }
            };
            if let Some(fv) = fallback_view {
                raw_view = fv;
                shot_taken = raw_view.screenshot_b64.is_some() || raw_view.screenshot_bytes.is_some();
            }
        }

        let use_diff = is_auto && !shot_taken;
        let (formatted, shot_unchanged) =
            format_view_opts_async(app, state, skey, owner, &final_tag, raw_view, true, true, use_diff).await?;
        merge_object(&mut out, formatted);

        // Structured post-action delta: when screenshot=false (shot_taken=false), never falsely claim visual_changed!
        let visual_changed = shot_taken && !shot_unchanged;
        let changed = url_changed
            || scroll_changed
            || overlay_changed
            || items_changed
            || visual_changed
            || after_dialog.is_some()
            || after_fc.is_some()
            || handoff.is_some()
            || !act_res.opened_tabs.is_empty();
        let mut delta = json!({
            "changed": changed,
            "urlChanged": url_changed,
            "scrollChanged": scroll_changed,
            "overlayChanged": overlay_changed,
        });
        if let Some(f) = after_focused {
            delta["focus"] = f;
        }
        if let Some(d) = after_dialog {
            delta["dialog"] = d;
        }
        if let Some(fc) = after_fc {
            delta["fileChooser"] = fc;
        }
        if let Some(h) = handoff {
            delta["handoff"] = h;
        }
        if !act_res.ok || !changed {
            if let Some(ref errs) = act_res.recent_errors {
                delta["recentErrors"] = errs.clone();
            }
        }
        out["delta"] = delta;

        if !trail_steps.is_empty() {
            crate::tool_experience::record("chrome", skey, before_url, &after_url, &after_title, trail_steps);
        }
    } else if !act_res.ok || handoff.is_some() {
        let mut delta = json!({ "changed": handoff.is_some() });
        if let Some(h) = handoff {
            delta["handoff"] = h;
        }
        if let Some(ref errs) = act_res.recent_errors {
            delta["recentErrors"] = errs.clone();
        }
        out["delta"] = delta;
    }

    Ok(out)
}

async fn exec_eval(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let tag = resolve_tab(state, skey, args["tab"].as_str(), cur_epoch)?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));
    let code = args["code"].as_str().ok_or("缺少 code")?;
    let frame_id = args["frameId"].as_str();
    let element_id = args["elementId"].as_u64().map(|n| n as u32);
    let with_view = args["view"].as_bool().unwrap_or(false);
    let mode = if headless { "headless" } else { "real" };
    let tab_mutex = state.lock_for(mode, &tag);

    let (mut res, raw_opt) = if headless {
        let _guard = tab_mutex.lock().await;
        let client = cdp_direct::ensure_headless(app).await?;
        let epoch = cdp_direct::headless_epoch(app);
        bind_tab(state, skey, &tag, epoch);
        cdp_direct::claim_tab(app, owner, &tag);
        let mut res = client
            .eval_with_options(&tag, code, frame_id, element_id, with_view, cancelled)
            .await?;
        res["tab"] = json!(tag);
        let raw_opt = res
            .as_object_mut()
            .and_then(|o| o.remove("rawView"))
            .and_then(|v| serde_json::from_value::<RawView>(v).ok());
        (res, raw_opt)
    } else {
        let _guard = tab_mutex.lock().await;
        let mut payload = json!({ "tabTag": tag, "code": code, "withView": with_view });
        if let Some(fid) = frame_id {
            payload["frameId"] = json!(fid);
        }
        if let Some(eid) = element_id {
            payload["elementId"] = json!(eid);
        }
        let (mut res, bin) = ext_ws::request_with_binary_cancellable(app, "eval", payload, cancelled).await?;
        res["tab"] = json!(tag);
        let raw_opt = res
            .as_object_mut()
            .and_then(|o| o.remove("view"))
            .and_then(|v| serde_json::from_value::<RawView>(v).ok())
            .map(|mut rv| {
                if bin.is_some() {
                    rv.screenshot_bytes = bin;
                }
                rv
            });
        (res, raw_opt)
    };

    // Auto-spill large eval results (> 64KB) to a temp JSON file so LLM context never blows up!
    if res["ok"] == true {
        if let Some(val) = res.get("value") {
            let serialized = serde_json::to_string(val).unwrap_or_default();
            if serialized.len() > EVAL_SPILL_BYTES {
                if let Ok(path) = spill_json_file(app, owner, "eval", &serialized) {
                    let preview: String = serialized.chars().take(1000).collect();
                    if let Some(obj) = res.as_object_mut() {
                        obj.remove("value");
                        obj.remove("jsonBytes");
                        obj.insert("truncated".into(), json!(true));
                        obj.insert("bytes".into(), json!(serialized.len()));
                        obj.insert("filePath".into(), json!(path));
                        obj.insert("preview".into(), json!(preview));
                    }
                }
            } else if let Some(obj) = res.as_object_mut() {
                obj.remove("jsonBytes");
            }
        }
    }

    if let Some(raw) = raw_opt {
        let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
        merge_object(&mut res, formatted);
    }
    Ok(res)
}

async fn exec_debug(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let kind = args["kind"].as_str().unwrap_or("console");
    if kind == "downloads" {
        if headless {
            let client = cdp_direct::ensure_headless(app).await?;
            return Ok(client.list_downloads(args["downloadId"].as_str(), args["since"].as_i64()));
        }
        return ext_ws::request_cancellable(
            app,
            "downloads",
            json!({ "downloadId": args.get("downloadId"), "since": args.get("since") }),
            cancelled,
        )
        .await;
    }
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let tag = resolve_tab(state, skey, args["tab"].as_str(), cur_epoch)?;
    let mode = if headless { "headless" } else { "real" };
    let tab_mutex = state.lock_for(mode, &tag);
    let _guard = tab_mutex.lock().await;
    if headless {
        let client = cdp_direct::ensure_headless(app).await?;
        cdp_direct::claim_tab(app, owner, &tag);
        client
            .debug(
                &tag,
                kind,
                args["query"].as_str(),
                args["level"].as_str(),
                args["limit"].as_u64().unwrap_or(100) as usize,
                args["requestId"].as_str(),
                args["clear"] == true,
            )
            .await
    } else {
        ext_ws::request_cancellable(
            app,
            "debug",
            json!({
                "tabTag": tag,
                "kind": kind,
                "query": args.get("query"),
                "level": args.get("level"),
                "limit": args.get("limit"),
                "requestId": args.get("requestId"),
                "clear": args.get("clear"),
            }),
            cancelled,
        )
        .await
    }
}

async fn execute_experience(app: &AppHandle, skey: &str, args: &Value) -> Result<Value, String> {
    let action = args["action"].as_str().ok_or("缺少 action")?;
    let op = match action {
        "search" => "experience_search",
        "save" => "experience_save",
        "feedback" => "experience_feedback",
        _ => return Err(format!("未知经验动作：{action}")),
    };
    let mut exp = args.clone();
    if let Some(o) = exp.as_object_mut() {
        o.remove("action");
        o.remove("tab");
        o.remove("snapshotId");
        if let Some(id) = o.remove("routeId") {
            o.insert("id".into(), id);
        }
        if op == "experience_save" {
            o.insert("outcome".into(), json!("success"));
        } else if op == "experience_feedback" && o.get("outcome").and_then(Value::as_str) == Some("failed") {
            // Backward-compatible mapping for tool_experience::execute (accepts success/transient/precondition/invalid)
            o.insert("outcome".into(), json!("invalid"));
        }
    }
    let mut wrapped = json!({ "operation": op, "experience": exp });

    // Jianpu recording save path
    if let Some(rec_id) = args["recordingId"].as_str().filter(|s| !s.is_empty()).map(str::to_string) {
        if op != "experience_save" {
            return Err("recordingId 仅用于 save".into());
        }
        let scope = args["scope"].as_str().unwrap_or_default().to_string();
        let skey = skey.to_string();
        return tokio::task::spawn_blocking(move || {
            let observed = crate::jianpu::scope_of(&rec_id, "chrome", &scope)?;
            wrapped["snapshotId"] = json!(format!("{}{rec_id}", crate::tool_experience::DEMO));
            let result = crate::tool_experience::execute(
                &crate::tool_experience::dir(),
                "chrome",
                &skey,
                &wrapped,
                Some(&observed),
            )?;
            if let Some(route) = result["experience"]["id"].as_str() {
                crate::jianpu::link_route(&rec_id, route);
            }
            Ok(result)
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    let observed_origin = if op == "experience_search" {
        None
    } else {
        let state = app.state::<EngineState>();
        let tag = resolve_tab(&state, skey, args["tab"].as_str(), None)?;
        let snap = state
            .get_snapshot(&format!("{skey}:{tag}"))
            .ok_or("保存或反馈经验前需先查看该标签页（180秒内）")?;
        wrapped["snapshotId"] = json!(args["snapshotId"].as_str().unwrap_or(&snap.id));
        let parsed = tauri::Url::parse(&snap.url).map_err(|e| e.to_string())?;
        Some(parsed.origin().ascii_serialization())
    };

    let skey = skey.to_string();
    if op == "experience_save" {
        return crate::tool_experience::execute_async(
            &crate::tool_experience::dir(),
            "chrome",
            &skey,
            &wrapped,
            observed_origin.as_deref(),
        );
    }
    tokio::task::spawn_blocking(move || {
        crate::tool_experience::execute(
            &crate::tool_experience::dir(),
            "chrome",
            &skey,
            &wrapped,
            observed_origin.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[allow(clippy::too_many_arguments)]
async fn format_view_opts_async(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    tag: &str,
    raw: RawView,
    draw_som: bool,
    track_stream: bool,
    diff_mode: bool,
) -> Result<(Value, bool), String> {
    let snap_id = uuid::Uuid::new_v4().to_string();
    let css_w = raw.viewport[0].max(1.0);
    let css_h = raw.viewport[1].max(1.0);
    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let prev_delivered = prev_snap.as_ref().and_then(|s| s.delivered.clone());

    // Build SoM boxes from visible items
    let som_boxes: Vec<SomBox> = raw
        .items
        .iter()
        .filter_map(|it| {
            let id = it["id"].as_u64()? as u32;
            let r = it["rect"].as_array()?;
            if r.len() != 4 { return None; }
            Some(SomBox {
                id,
                rect: [
                    r[0].as_f64().unwrap_or(0.0),
                    r[1].as_f64().unwrap_or(0.0),
                    r[2].as_f64().unwrap_or(0.0),
                    r[3].as_f64().unwrap_or(0.0),
                ],
            })
        })
        .collect();

    let crop_css = raw.zoom_css.map(|r| (r[0], r[1], r[2], r[3]));
    let base_css = raw
        .visual_viewport
        .map(|v| (v[0], v[1], v[2].max(1.0), v[3].max(1.0)))
        .unwrap_or((0.0, 0.0, css_w, css_h));
    let mut mapping: Option<ShotMapping> = None;
    let mut new_delivered: Option<crate::visual_guard::Delivered> = None;
    let mut shot_error = raw.screenshot_error.clone();
    let mut images_val = Vec::new();
    let mut shot_unchanged = false;

    // Offload JPEG decode/resize/SoM/encode to blocking pool (outside any tab lock!).
    // Prefer zero-base64 raw binary bytes when received over WS binary frames!
    let shot_input = if let Some(bytes) = raw.screenshot_bytes.clone() {
        Some(Err(bytes))
    } else {
        raw.screenshot_b64.clone().map(Ok)
    };
    if let Some(src) = shot_input {
        let out_path = shot_dir(app, owner).join(&snap_id);
        let stream = (track_stream && crop_css.is_none()).then(|| format!("{tag}:viewport"));
        let mut entry = json!({
            "imageId": format!("{snap_id}-0"),
            "snapshotId": snap_id,
        });
        let prev_clone = prev_delivered.clone();
        let boxes_clone = som_boxes;
        let blocked = tokio::task::spawn_blocking(move || {
            let res = match src {
                Ok(b64) => process_screenshot_with_guard(
                    &b64,
                    base_css,
                    crop_css,
                    &boxes_clone,
                    draw_som,
                    &out_path,
                    &mut entry,
                    prev_clone.as_ref(),
                    stream,
                ),
                Err(bytes) => process_screenshot_bytes_with_guard(
                    &bytes,
                    base_css,
                    crop_css,
                    &boxes_clone,
                    draw_som,
                    &out_path,
                    &mut entry,
                    prev_clone.as_ref(),
                    stream,
                ),
            };
            (res, entry)
        })
        .await
        .map_err(|e| format!("截图处理线程异常：{e}"))?;
        let (res, entry) = blocked;
        match res {
            Ok((m, deliv)) => {
                shot_unchanged = entry["unchanged"] == true;
                images_val.push(entry);
                mapping = Some(m);
                new_delivered = deliv;
            }
            Err(err) => shot_error = Some(err),
        }
    }

    let scroll_for_snap = if let Some(ref si) = raw.scroll_info {
        [
            raw.scroll[0],
            si["y"].as_f64().unwrap_or(raw.scroll[1]),
            raw.scroll[2],
            si["totalH"].as_f64().unwrap_or(raw.scroll[3]),
        ]
    } else {
        raw.scroll
    };
    // If screenshot was skipped (screenshot=false / auto), preserve previous mapping ONLY if URL + scroll + viewport are unchanged!
    if mapping.is_none() {
        if let Some(ref ps) = prev_snap {
            if ps.url == raw.url
                && (ps.scroll[0] - scroll_for_snap[0]).abs() <= 2.0
                && (ps.scroll[1] - scroll_for_snap[1]).abs() <= 2.0
                && ps.viewport == raw.viewport
            {
                mapping = ps.mapping.clone();
            }
        }
    }

    // Format compact element lines with exact screenshot-pixel @(x, y) coordinates!
    let mut lines = Vec::with_capacity(raw.items.len());
    let mut item_lines: Vec<(u32, String)> = Vec::with_capacity(raw.items.len());
    for it in &raw.items {
        let id = it["id"].as_u64().unwrap_or(0) as u32;
        let role = it["role"].as_str().unwrap_or("el");
        let name = it["name"].as_str().unwrap_or_default();
        let cx = it["x"].as_f64().unwrap_or(0.0);
        let cy = it["y"].as_f64().unwrap_or(0.0);
        if crop_css.is_some() {
            if let Some(m) = mapping.as_ref() {
                let in_crop = it["rect"]
                    .as_array()
                    .filter(|r| r.len() == 4)
                    .map(|r| {
                        let rx = r[0].as_f64().unwrap_or(0.0);
                        let ry = r[1].as_f64().unwrap_or(0.0);
                        let rw = r[2].as_f64().unwrap_or(0.0);
                        let rh = r[3].as_f64().unwrap_or(0.0);
                        rx + rw > m.css_x
                            && rx < m.css_x + m.css_width
                            && ry + rh > m.css_y
                            && ry < m.css_y + m.css_height
                    })
                    .unwrap_or_else(|| {
                        cx >= m.css_x
                            && cx <= m.css_x + m.css_width
                            && cy >= m.css_y
                            && cy <= m.css_y + m.css_height
                    });
                if !in_crop {
                    continue;
                }
            }
        }
        let (px, py) = mapping
            .as_ref()
            .map(|m| m.css_to_image(cx, cy))
            .unwrap_or((cx.round() as i32, cy.round() as i32));
        let mut line = format!("[{id}] {role} {}", json!(name));
        if let Some(val) = it["val"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!(" val={}", json!(val)));
        }
        if let Some(opts_arr) = it["opts"].as_array().filter(|a| !a.is_empty()) {
            line.push_str(&format!(" options={}", json!(opts_arr)));
        }
        if let Some(chk) = it["checked"].as_bool() {
            line.push_str(&format!(" checked={chk}"));
        }
        if let Some(exp) = it["expanded"].as_bool() {
            line.push_str(&format!(" expanded={exp}"));
        }
        if let Some(href) = it["href"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!(" href={}", json!(href)));
        }
        if let Some(cv) = it["canvas"].as_array() {
            line.push_str(&format!(" canvas={}x{}", cv.first().and_then(Value::as_u64).unwrap_or(0), cv.get(1).and_then(Value::as_u64).unwrap_or(0)));
        }
        if it["editable"] == true { line.push_str(" editable"); }
        if it["richEditor"] == true { line.push_str(" rich-editor"); }
        if it["picker"] == true { line.push_str(" picker"); }
        if it["disabled"] == true { line.push_str(" disabled"); }
        if it["scroll"] == true {
            if let Some(sy) = it["scrollY"].as_array().filter(|a| a.len() == 2) {
                let top = sy[0].as_i64().unwrap_or(0);
                let max = sy[1].as_i64().unwrap_or(0);
                if max > top + 20 {
                    line.push_str(&format!(" scroll={top}/{max}(↓more)"));
                } else {
                    line.push_str(&format!(" scroll={top}/{max}"));
                }
            } else {
                line.push_str(" scroll");
            }
        }
        if it["inOverlay"] == true { line.push_str(" [overlay]"); }
        if it["inView"] == false { line.push_str(" offscreen"); }
        line.push_str(&format!(" @({px},{py})"));
        item_lines.push((id, line.clone()));
        lines.push(line);
    }

    let overlay_out = raw.overlay.map(|mut ov| {
        if let Some(m) = mapping.as_ref() {
            if let Some(pt) = ov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                let (px, py) = m.css_to_image(pt[0].as_f64().unwrap_or(0.0), pt[1].as_f64().unwrap_or(0.0));
                ov["outsidePoint"] = json!([px, py]);
            }
            if let Some(r) = ov["rect"].as_array().filter(|a| a.len() == 4) {
                let (x0, y0) = m.css_to_image(r[0].as_f64().unwrap_or(0.0), r[1].as_f64().unwrap_or(0.0));
                let (x1, y1) = m.css_to_image(
                    r[0].as_f64().unwrap_or(0.0) + r[2].as_f64().unwrap_or(0.0),
                    r[1].as_f64().unwrap_or(0.0) + r[3].as_f64().unwrap_or(0.0),
                );
                ov["rect"] = json!([x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]);
            }
        }
        if ov["hasConfirm"] == false {
            if let Some(pt) = ov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                ov["hint"] = json!(format!(
                    "当前弹层内无确认按钮；选完后可用 op=\"dismiss\" 或点击空白处 @({},{}) 收起弹层使选择生效（切勿误点已选标签内的 ×）",
                    pt[0], pt[1]
                ));
            } else {
                ov["hint"] = json!("当前弹层内无确认按钮；选完后可用 op=\"dismiss\" 收起弹层（切勿误点已选标签内的 ×）");
            }
        }
        ov
    });

    let cursor_img = raw.cursor.map(|[cx, cy]| {
        let (px, py) = mapping
            .as_ref()
            .map(|m| m.css_to_image(cx, cy))
            .unwrap_or((cx.round() as i32, cy.round() as i32));
        json!([px, py])
    });

    let vp_out = mapping
        .as_ref()
        .map(|m| json!([m.pixel_width, m.pixel_height]))
        .unwrap_or_else(|| json!([css_w.round() as i32, css_h.round() as i32]));

    let overlay_open = overlay_out.is_some();
    let item_sig = items_signature(&raw.items);
    let now = Instant::now();
    let same_url_prev_lines = prev_snap
        .as_ref()
        .filter(|ps| ps.url == raw.url && !ps.item_lines.is_empty())
        .map(|ps| ps.item_lines.clone());
    state.insert_snapshot(
        snap_key,
        TabSnapshot {
            owner_key: skey.to_string(),
            id: snap_id.clone(),
            url: raw.url.clone(),
            captured: now,
            last_used: now,
            viewport: raw.viewport,
            scroll: scroll_for_snap,
            overlay_open,
            item_sig,
            mapping,
            items: raw.items,
            item_lines: item_lines.clone(),
            delivered: new_delivered.or(prev_delivered),
        },
    );

    let (scroll_y_out, scroll_total_out, scroll_hint) = if let Some(ref si) = raw.scroll_info {
        let y = si["y"].as_i64().unwrap_or(raw.scroll[1].round() as i64);
        let max_y = si["maxY"].as_i64().unwrap_or(0);
        let view_h = si["viewH"].as_i64().unwrap_or(css_h.round() as i64).max(1);
        let total_h = si["totalH"].as_i64().unwrap_or(raw.scroll[3].round() as i64);
        let more = si["moreBelow"].as_i64().unwrap_or((max_y - y).max(0));
        let hint = if more > 80 {
            let screens = (more as f64 / view_h as f64).max(0.2);
            match si["containerId"].as_u64() {
                Some(cid) => Some(format!("下方还有约 {screens:.1} 屏未显示（主滚动区 [{cid}]，y={y}/{max_y}，可用 op=\"scroll\" dy=600 向下查看完整表格/明细）")),
                None => Some(format!("下方还有约 {screens:.1} 屏未显示（y={y}/{max_y}，可用 op=\"scroll\" dy=600 向下查看完整内容）")),
            }
        } else {
            None
        };
        (y, total_h, hint)
    } else {
        (raw.scroll[1].round() as i64, raw.scroll[3].round() as i64, None)
    };

    let full_elements = lines.join("\n");
    let mut out = json!({
        "tab": tag,
        "snapshotId": snap_id,
        "url": raw.url,
        "title": raw.title,
        "viewport": vp_out,
        "scroll": [scroll_y_out, scroll_total_out],
        "elements": full_elements,
        "text": raw.text,
        "observeMs": raw.observe_ms,
    });
    if diff_mode {
        if let Some(prev_lines) = same_url_prev_lines {
            match compute_elements_diff(&prev_lines, &item_lines) {
                None => {
                    out["elements"] = json!("(元素清单与上次相同，无变化)");
                    out["elementsUnchanged"] = json!(true);
                }
                Some(diff_str) if diff_str.len() + 60 < full_elements.len() => {
                    out["elementsDiff"] = json!(diff_str);
                    out["elements"] = json!("(见 elementsDiff；其余未列出元素与上次相同，需全量清单传 diff=false)");
                }
                Some(diff_str) => {
                    out["elementsDiff"] = json!(diff_str);
                }
            }
        }
    }
    if let Some(hint) = scroll_hint {
        out["scrollHint"] = json!(hint);
    }
    if let Some(c) = cursor_img {
        out["cursor"] = c;
    }
    if let Some(f) = raw.focused {
        out["focused"] = f;
    }
    if let Some(ov) = overlay_out {
        out["overlay"] = ov;
    }
    if let Some(dlg) = raw.dialog {
        out["dialog"] = dlg;
    }
    if let Some(mut fc) = raw.file_chooser {
        if let Some(o) = fc.as_object_mut() {
            o.insert("hint".into(), json!("已拦截原生文件选择框（未弹出系统窗口）；请直接调用 browser_act(op=\"upload\", files=[...]) 传入文件路径完成上传"));
        }
        out["fileChooser"] = fc;
    }
    if let Some(mut ag) = raw.auth_gate {
        if let Some(o) = ag.as_object_mut() {
            o.insert("hint".into(), json!("检测到登录/人机校验/验证码拦截，严禁绕过验证码；请提示用户手动完成后再继续"));
        }
        out["authGate"] = ag;
    }
    if let Some(lh) = raw.loading_hint {
        out["loadingHint"] = lh;
    }
    if let Some(vg) = raw.virtual_grid {
        out["virtualGrid"] = vg;
    }
    if let Some(pi) = raw.pdf_info {
        out["pdfInfo"] = pi;
    }
    if !raw.frames.is_empty() {
        out["frames"] = json!(raw.frames);
    }
    if !images_val.is_empty() {
        out["images"] = json!(images_val);
    }
    if let Some(err) = shot_error {
        out["screenshotError"] = json!(err);
    }
    Ok((out, shot_unchanged))
}

fn map_point(mapping: Option<&ShotMapping>, px: f64, py: f64) -> Result<(f64, f64), String> {
    let Some(m) = mapping else {
        return Err("当前标签页缺少最新截图坐标映射（可能已过期、页面已跳转或上次未截图），请先调用 browser_view(screenshot=true) 再按截图像素坐标操作".into());
    };
    m.image_to_css(px, py)
}

fn compact_tabs(tabs: &[TabInfo]) -> Vec<Value> {
    tabs.iter()
        .map(|t| {
            let url: String = if t.url.chars().count() > 120 {
                format!("{}…", t.url.chars().take(120).collect::<String>())
            } else {
                t.url.clone()
            };
            let mut obj = json!({ "tag": t.tag, "title": t.title, "url": url });
            if t.active { obj["active"] = json!(true); }
            if t.incognito { obj["incognito"] = json!(true); }
            if t.loading { obj["loading"] = json!(true); }
            if !t.controllable { obj["controllable"] = json!(false); }
            obj
        })
        .collect()
}

fn merge_object(dst: &mut Value, src: Value) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in s {
            d.insert(k.clone(), v.clone());
        }
    }
}

fn trail_step(items: &[Value], step: &Step) -> Option<String> {
    let find = |id: u32| {
        items.iter().find(|i| i["id"].as_u64() == Some(id as u64)).map(|i| {
            let name = crate::tool_experience::step_name(i["name"].as_str().unwrap_or_default());
            let role = i["role"].as_str().unwrap_or("元素");
            if name.is_empty() { role.to_string() } else { format!("{role}「{name}」") }
        })
    };
    match step {
        Step::Click { id: Some(id), .. } => Some(format!("点击 {}", find(*id)?)),
        Step::Type { id: Some(id), .. } => Some(format!("填写 {}", find(*id)?)),
        Step::Press { key } => Some(format!("按 {key}")),
        Step::Dismiss => Some("点击空白处收起弹层".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_snap(owner: &str, id: &str, age_secs: u64) -> TabSnapshot {
        let t = Instant::now() - Duration::from_secs(age_secs);
        TabSnapshot {
            owner_key: owner.to_string(),
            id: id.to_string(),
            url: format!("https://example.com/{id}"),
            captured: t,
            last_used: t,
            viewport: [1500.0, 760.0, 1.0],
            scroll: [0.0, 0.0, 1500.0, 760.0],
            overlay_open: false,
            item_sig: 1,
            mapping: None,
            items: Vec::new(),
            item_lines: Vec::new(),
            delivered: None,
        }
    }

    #[test]
    fn short_chrome_tags_stay_in_the_bound_browser() {
        let state = EngineState::default();
        bind_tab(&state, "session", "C4-32d2cdd2", 0);
        assert_eq!(resolve_tab(&state, "session", Some("C3"), None).unwrap(), "C3-32d2cdd2");
        assert_eq!(resolve_tab(&state, "session", None, None).unwrap(), "C4-32d2cdd2");
        assert_eq!(resolve_tab(&state, "session", Some("C3-deadbeef"), None).unwrap(), "C3-deadbeef");
        assert!(resolve_tab(&state, "other", Some("C3"), None).unwrap_err().contains("完整 tag"));
        bind_tab(&state, "session", "H1", 1);
        assert!(resolve_tab(&state, "session", Some("C3"), None).is_err());
        // Headless crash epoch mismatch must refuse silently targeting new H1(about:blank)!
        assert_eq!(resolve_tab(&state, "session", None, Some(1)).unwrap(), "H1");
        let err = resolve_tab(&state, "session", None, Some(2)).unwrap_err();
        assert!(err.contains("重启"), "expected restart error: {err}");
    }

    #[test]
    fn snapshot_cache_enforces_true_lru_owner_quota_and_per_tab_locks() {
        let state = EngineState::default();
        // Per-owner cap (8) + read renewal (H0 read -> becomes MRU -> survives while H1 evicted!)
        for i in 0..SNAPSHOT_PER_OWNER_MAX {
            state.insert_snapshot(
                format!("ownerA:root:H{i}"),
                mk_snap("ownerA:root", &format!("snap-{i}"), (20 - i) as u64),
            );
        }
        // Touch H0 so its last_used is now newest!
        assert!(state.get_snapshot("ownerA:root:H0").is_some());
        state.insert_snapshot(
            "ownerA:root:H99".into(),
            mk_snap("ownerA:root", "snap-99", 0),
        );
        let snaps = state.snapshots.lock().unwrap();
        assert_eq!(snaps.len(), SNAPSHOT_PER_OWNER_MAX);
        assert!(snaps.contains_key("ownerA:root:H0"), "recently read H0 must survive true LRU eviction");
        assert!(!snaps.contains_key("ownerA:root:H1"), "oldest unread H1 should be evicted");
        drop(snaps);

        // Global cap (64) across 10 owners (8 each = 80 > 64)
        for o in 0..10 {
            for t in 0..8 {
                let owner = format!("o{o}:root");
                state.insert_snapshot(
                    format!("{owner}:H{t}"),
                    mk_snap(&owner, &format!("s-{o}-{t}"), (100 - (o * 8 + t)) as u64),
                );
            }
        }
        assert_eq!(state.snapshots.lock().unwrap().len(), SNAPSHOT_MAX);

        let l1 = state.lock_for("headless", "H1");
        let l2 = state.lock_for("headless", "H2");
        assert!(!Arc::ptr_eq(&l1, &l2), "different tabs must use independent locks");
        assert!(Arc::ptr_eq(&l1, &state.lock_for("headless", "H1")), "same tab shares one lock");
    }

    #[test]
    fn map_point_forbids_silent_identity_fallback_when_mapping_missing() {
        let err = map_point(None, 100.0, 200.0).unwrap_err();
        assert!(err.contains("缺少最新截图坐标映射"), "err={err}");
    }

    #[test]
    fn release_thread_uses_exact_prefix_not_substring() {
        assert!(key_matches_thread("t1:/repo", "t1"));
        assert!(key_matches_thread("ui:t1:/repo:H1", "t1"));
        assert!(!key_matches_thread("t10:/repo", "t1"), "t1 must NOT match t10!");
        assert!(!key_matches_thread("ui:t10:/repo:H1", "t1"));
        assert!(!key_matches_thread("owner:/path/containing/t1/sub", "t1"));
    }

    #[test]
    fn elements_diff_and_screenshot_auto_parsing() {
        assert_eq!(parse_screenshot_arg(Some(&json!("auto")), true), (true, true));
        assert_eq!(parse_screenshot_arg(Some(&json!(false)), true), (false, false));
        assert_eq!(parse_screenshot_arg(Some(&json!(true)), false), (true, false));

        let prev = vec![
            (1, "[1] button \"Submit\" @(100,200)".to_string()),
            (2, "[2] input \"Email\" val=\"a\" @(100,260)".to_string()),
            (3, "[3] link \"Old\" @(100,320)".to_string()),
        ];
        // Pure coordinate drift on [1] is ignored; [2] val changed; [3] removed; [4] added
        let curr = vec![
            (1, "[1] button \"Submit\" @(102,204)".to_string()),
            (2, "[2] input \"Email\" val=\"ab\" @(100,260)".to_string()),
            (4, "[4] button \"Next\" @(200,300)".to_string()),
        ];
        let diff = compute_elements_diff(&prev, &curr).expect("diff");
        assert!(!diff.contains("Submit"), "unchanged item should be elided: {diff}");
        assert!(diff.contains("~ [2] input \"Email\" val=\"ab\""), "diff={diff}");
        assert!(diff.contains("+ [4] button \"Next\""), "diff={diff}");
        assert!(diff.contains("- [3] link \"Old\""), "diff={diff}");
    }

    #[test]
    fn chrome_handoff_detects_native_dialog_credential_and_external_apps() {
        let chrome = json!({
            "hwnd": 1001, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "app": "Google Chrome", "exe": "chrome", "title": "OA 系统 - Google Chrome"
        });
        let chrome_popup = json!({
            "hwnd": 1002, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "app": "Google Chrome", "exe": "chrome", "title": "OAuth Login - Google Chrome"
        });
        let save_dialog = json!({
            "hwnd": 2001, "pid": 4000, "class": "#32770",
            "app": "Google Chrome", "exe": "chrome", "title": "另存为"
        });
        let cred_dialog = json!({
            "hwnd": 2002, "pid": 5100, "class": "Credential Dialog Xaml Host",
            "app": "Windows 安全中心", "exe": "CredentialUIBroker", "title": "Windows 安全中心"
        });
        let wechat = json!({
            "hwnd": 3001, "pid": 6200, "class": "WeChatMainWndForPC",
            "app": "微信", "exe": "WeChat", "title": "微信"
        });
        let nova = json!({
            "hwnd": 9001, "pid": 7777, "class": "Chrome_WidgetWin_1",
            "app": "Nova", "exe": "nova", "title": "Nova"
        });

        // Chrome -> same Chrome window or another Chrome browser window: no handoff.
        assert!(detect_chrome_handoff(Some(&chrome), Some(&chrome), 7777).is_none());
        assert!(detect_chrome_handoff(Some(&chrome), Some(&chrome_popup), 7777).is_none());
        // Chrome -> Nova self window: never handoff to self.
        assert!(detect_chrome_handoff(Some(&chrome), Some(&nova), 7777).is_none());

        // Chrome -> Chrome-owned #32770 native Save/Print/Open dialog: MUST handoff!
        let h_save = detect_chrome_handoff(Some(&chrome), Some(&save_dialog), 7777).expect("save dialog handoff");
        assert_eq!(h_save["target"], "jianlai");
        assert_eq!(h_save["windowId"], 2001);
        assert_eq!(h_save["class"], "#32770");
        assert_eq!(h_save["title"], "另存为");
        assert_eq!(h_save["suggestedCall"]["tool"], "jianlai_view");
        assert_eq!(h_save["suggestedCall"]["arguments"], json!({ "target": "window", "windowId": 2001 }));

        // Chrome -> Windows Credential Dialog: MUST handoff!
        let h_cred = detect_chrome_handoff(Some(&chrome), Some(&cred_dialog), 7777).expect("cred dialog handoff");
        assert_eq!(h_cred["target"], "jianlai");
        assert_eq!(h_cred["windowId"], 2002);
        assert!(h_cred["reason"].as_str().unwrap_or_default().contains("认证"));

        // Chrome -> external app (WeChat / WeCom / Feishu / WPS): MUST handoff!
        let h_wx = detect_chrome_handoff(Some(&chrome), Some(&wechat), 7777).expect("wechat handoff");
        assert_eq!(h_wx["target"], "jianlai");
        assert_eq!(h_wx["windowId"], 3001);
        assert_eq!(h_wx["app"], "微信");
        assert_eq!(h_wx["suggestedCall"]["arguments"]["windowId"], 3001);

        // Nova -> act focuses Chrome -> opens WeChat: MUST handoff!
        assert!(detect_chrome_handoff(Some(&nova), Some(&wechat), 7777).is_some());
        // Unrelated background app unchanged: no handoff.
        assert!(detect_chrome_handoff(Some(&wechat), Some(&wechat), 7777).is_none());
    }

    #[test]
    fn headed_chrome_user_yield_and_escape_stop_never_affect_headless() {
        // Headless Chrome is NEVER affected by human physical mouse/keyboard or Esc!
        assert!(check_headed_user_yield(true, true, "browser_act", true, true).is_none());
        // Read-only headed queries (browser_view/browser_debug/tabs list) are unaffected.
        assert!(check_headed_user_yield(false, false, "browser_view", true, true).is_none());
        // Headed mutating with no user input proceeds normally.
        assert!(check_headed_user_yield(false, true, "browser_act", false, false).is_none());

        // Headed mutating yields immediately on physical human input.
        let yielded = check_headed_user_yield(false, true, "browser_act", false, true).expect("must yield");
        assert_eq!(yielded["ok"], false);
        assert_eq!(yielded["status"], "user_intervened");
        assert_eq!(yielded["userIntervened"], true);
        assert_eq!(yielded["delta"]["userIntervened"], true);

        // Headed mutating yields with escaped=true on Esc emergency stop.
        let escaped = check_headed_user_yield(false, true, "browser_act", true, false).expect("must stop on Esc");
        assert_eq!(escaped["status"], "user_intervened");
        assert_eq!(escaped["escaped"], true);
        assert_eq!(escaped["delta"]["escaped"], true);

        #[cfg(windows)]
        {
            let now = crate::threads::now_ms();
            crate::agent_glow::set_esc_at_for_test(now);
            assert!(crate::jianlai::escape_requested(5000));
            crate::agent_glow::set_esc_at_for_test(now - 10_000);
            assert!(!crate::jianlai::escape_requested(5000));
            crate::agent_glow::set_esc_at_for_test(0);
        }
    }
}
