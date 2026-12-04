//! Direct native CDP WebSocket engine for Headless Chrome (zero extension overhead!).
//! Manages the headless Chrome lifecycle, multiplexed CDP WebSocket, event-driven navigation
//! waits, virtual cursor execution, iframe mapping, and live Page.startScreencast sidebar frames.
use crate::browser::protocol::{key_spec, normalized_url, upload_files, RawActResult, RawView, Step, TabInfo, ViewOptions, PAGE_RUNTIME};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const RETRY_AFTER: Duration = Duration::from_secs(15);
const TABS_PER_SESSION: usize = 6;
const IDLE_RECLAIM: Duration = Duration::from_secs(15 * 60);
const COOKIE_RESYNC_AFTER: Duration = Duration::from_secs(60);
const STORAGE_RESYNC_AFTER: Duration = Duration::from_secs(300);
const DEVTOOLS_LIMIT: usize = 500;
const HEADLESS_WINDOW_WIDTH: u32 = 1600;
const HEADLESS_WINDOW_HEIGHT: u32 = 1000;
const EV_OPENED: &str = "headless:opened";
pub(crate) const EV_FRAME: &str = "headless:frame";
/// Chrome 130+ enables HTTPS-Upgrades / HTTPS-First by default on fresh/headless profiles,
/// which rewrites HTTP-only intranet sites to HTTPS and fails with ERR_BLOCKED_BY_CLIENT.
const HEADLESS_DISABLED_FEATURES: &str =
    "HttpsUpgrades,HttpsFirstBalancedModeAutoEnable,HttpsFirstModeV2ForTypicallySecureUsers,HttpsFirstModeV2ForEngagedSites";

#[derive(Clone, Debug)]
struct TargetEntry {
    target_id: String,
    tag: String,
    title: String,
    url: String,
    opener_id: Option<String>,
    created_at: Instant,
}

#[derive(Clone, Debug)]
struct FrameRoute {
    frame_id: String,
    session_id: Option<String>,
    parent_chain: Vec<(String, Option<String>)>, // (child_frame_id, parent_session_id)
}

#[derive(Default)]
struct DevtoolsLog {
    since: i64,
    console: VecDeque<Value>,
    network: HashMap<String, Value>,
    network_order: VecDeque<String>,
}

#[derive(Clone, Debug)]
struct AxRoute {
    backend_node_id: i64,
    x: f64,
    y: f64,
    rect: [f64; 4],
    role: String,
    name: String,
}

#[derive(Default)]
struct SessionMeta {
    main_frame_id: String,
    /// `(cdp_session_or_empty, frame_id) -> executionContextId`
    contexts: HashMap<(String, String), i64>,
    loading: bool,
    last_nav: Option<Instant>,
    dialog: Option<Value>,
    cursor: Option<(f64, f64)>,
    cursor_active: bool,
    /// Child OOPIF targets attached under this tab: `target_id -> session_id`
    child_sessions: HashMap<String, String>,
    /// Last observed element IDs belonging to sub-frames: `element_id -> FrameRoute`
    frame_routes: HashMap<u32, FrameRoute>,
    /// Last observed Closed Shadow DOM AX fallback elements: `element_id -> AxRoute`
    ax_routes: HashMap<u32, AxRoute>,
    overlay_frame: Option<FrameRoute>,
    scroll_frame: Option<FrameRoute>,
    devtools: Option<DevtoolsLog>,
}

struct ScreencastState {
    session_id: String,
    tab_tag: String,
    thread_id: Option<String>,
    last_heartbeat: Instant,
    last_emit: Instant,
    latest_b64: Option<String>,
}

struct CdpInner {
    tx: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    alive: AtomicBool,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    /// `target_id -> TargetEntry`
    targets: Mutex<HashMap<String, TargetEntry>>,
    /// `tag -> target_id`
    tag_to_target: Mutex<HashMap<String, String>>,
    next_tag: AtomicU64,
    /// `target_id -> cdp_session_id`
    target_sessions: Mutex<HashMap<String, String>>,
    /// `cdp_session_id -> SessionMeta`
    sessions: Mutex<HashMap<String, SessionMeta>>,
    /// Active tab tag (last focused/opened)
    active_tag: Mutex<Option<String>>,
    load_notify: Notify,
    screencast: Mutex<Option<ScreencastState>>,
    downloads: Mutex<VecDeque<Value>>,
    download_dir: PathBuf,
    app: Option<AppHandle>,
}

#[derive(Clone)]
pub(crate) struct CdpClient {
    inner: Arc<CdpInner>,
}

impl CdpClient {
    pub(crate) async fn connect(ws_url: &str, app: Option<AppHandle>) -> Result<Self, String> {
        let req = ws_url.into_client_request().map_err(|e| e.to_string())?;
        let parsed = tauri::Url::parse(ws_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("127.0.0.1");
        let port = parsed.port().ok_or("CDP WebSocket 缺少端口")?;
        let stream = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("连接无头浏览器 CDP 失败：{e}"))?;
        let _ = stream.set_nodelay(true);
        let (ws, _) = tokio_tungstenite::client_async(req, stream)
            .await
            .map_err(|e| format!("无头浏览器 CDP 握手失败：{e}"))?;
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();

        let download_dir = app
            .as_ref()
            .and_then(|a| a.try_state::<crate::AppState>().map(|s| s.config_dir.join("headless-downloads")))
            .unwrap_or_else(|| std::env::temp_dir().join("nova-headless-downloads"));
        let _ = std::fs::create_dir_all(&download_dir);

        let inner = Arc::new(CdpInner {
            tx,
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            pending: Mutex::new(HashMap::new()),
            targets: Mutex::new(HashMap::new()),
            tag_to_target: Mutex::new(HashMap::new()),
            next_tag: AtomicU64::new(1),
            target_sessions: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            active_tag: Mutex::new(None),
            load_notify: Notify::new(),
            screencast: Mutex::new(None),
            downloads: Mutex::new(VecDeque::new()),
            download_dir: download_dir.clone(),
            app,
        });

        // Writer task
        let write_inner = inner.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if sink.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            write_inner.alive.store(false, Ordering::SeqCst);
        });

        // Reader & event router task
        let read_inner = inner.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(Ok(msg)) = source.next().await {
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                    if let Some(sender) = read_inner.pending.lock().unwrap().remove(&id) {
                        let reply = if let Some(err) = val.get("error") {
                            let msg = err["message"].as_str().unwrap_or("CDP 错误");
                            Err(msg.to_string())
                        } else {
                            Ok(val.get("result").cloned().unwrap_or(json!({})))
                        };
                        let _ = sender.send(reply);
                    }
                } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                    let session_id = val.get("sessionId").and_then(Value::as_str);
                    let params = val.get("params").unwrap_or(&Value::Null);
                    handle_event(&read_inner, session_id, method, params);
                }
            }
            read_inner.alive.store(false, Ordering::SeqCst);
            let mut pending = read_inner.pending.lock().unwrap();
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err("无头浏览器 CDP 连接已断开".into()));
            }
        });

        let client = Self { inner };
        // Pipeline target discovery, initial target list, and headless download tracking.
        let (disc_res, list_res, _) = tokio::join!(
            client.call("Target.setDiscoverTargets", json!({"discover": true}), None),
            client.call("Target.getTargets", json!({}), None),
            client.call(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": download_dir.to_string_lossy(),
                    "eventsEnabled": true
                }),
                None
            ),
        );
        disc_res?;
        if let Ok(list) = list_res {
            if let Some(infos) = list["targetInfos"].as_array() {
                for info in infos {
                    upsert_target(&client.inner, info);
                }
            }
        }
        Ok(client)
    }

    pub(crate) fn list_downloads(&self, download_id: Option<&str>, since: Option<i64>) -> Value {
        let cutoff = since.unwrap_or_else(|| chrono::Utc::now().timestamp_millis() - 600_000);
        let items: Vec<Value> = self
            .inner
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|d| {
                if let Some(id) = download_id {
                    d["id"].as_str() == Some(id)
                } else {
                    d["startedAtMs"].as_i64().unwrap_or(0) >= cutoff
                }
            })
            .cloned()
            .collect();
        json!({
            "downloads": items,
            "downloadDir": self.inner.download_dir.to_string_lossy(),
        })
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    pub(crate) async fn call(&self, method: &str, params: Value, session_id: Option<&str>) -> Result<Value, String> {
        if !self.is_alive() {
            return Err("无头浏览器已断开".into());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        if self.inner.tx.send(payload.to_string()).is_err() {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err("无头浏览器连接已关闭".into());
        }
        match tokio::time::timeout(Duration::from_secs(12), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("无头浏览器响应中断".into()),
            Err(_) => {
                self.inner.pending.lock().unwrap().remove(&id);
                Err(format!("CDP {method} 超时"))
            }
        }
    }

    fn resolve_target_id(&self, tag: &str) -> Result<String, String> {
        self.inner
            .tag_to_target
            .lock()
            .unwrap()
            .get(tag)
            .cloned()
            .ok_or_else(|| format!("标签 {tag} 不存在或已关闭"))
    }

    pub(crate) fn list_tabs(&self) -> Vec<TabInfo> {
        let active = self.inner.active_tag.lock().unwrap().clone();
        let targets = self.inner.targets.lock().unwrap();
        let sessions = self.inner.sessions.lock().unwrap();
        let target_sessions = self.inner.target_sessions.lock().unwrap();
        let id_to_tag: HashMap<&str, &str> = targets.iter().map(|(id, t)| (id.as_str(), t.tag.as_str())).collect();
        let mut list: Vec<(&TargetEntry, TabInfo)> = targets
            .values()
            .map(|t| {
                let loading = target_sessions
                    .get(&t.target_id)
                    .and_then(|sid| sessions.get(sid))
                    .is_some_and(|s| s.loading);
                let controllable = t.url.starts_with("http://") || t.url.starts_with("https://") || t.url == "about:blank";
                let info = TabInfo {
                    tag: t.tag.clone(),
                    title: t.title.clone(),
                    url: t.url.clone(),
                    active: active.as_deref() == Some(t.tag.as_str()),
                    incognito: false,
                    loading,
                    controllable,
                    opener_tag: t.opener_id.as_deref().and_then(|o| id_to_tag.get(o).copied()).map(str::to_string),
                };
                (t, info)
            })
            .collect();
        list.sort_by_key(|(t, _)| t.created_at);
        list.into_iter().map(|(_, info)| info).collect()
    }

    async fn ensure_session(&self, tag: &str) -> Result<String, String> {
        let target_id = self.resolve_target_id(tag)?;
        if let Some(sid) = self.inner.target_sessions.lock().unwrap().get(&target_id).cloned() {
            return Ok(sid);
        }
        let attached = self
            .call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}), None)
            .await?;
        let sid = attached["sessionId"]
            .as_str()
            .ok_or("无法附加到无头标签")?
            .to_string();
        // Pipeline Page.enable, runtime registration, and Page.getFrameTree over multiplexed CDP WS
        let (_, _, tree_res) = tokio::join!(
            self.call("Page.enable", json!({}), Some(&sid)),
            self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": PAGE_RUNTIME, "worldName": "nova"}),
                Some(&sid),
            ),
            self.call("Page.getFrameTree", json!({}), Some(&sid)),
        );
        let tree = tree_res?;
        let main_frame_id = tree["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        {
            let mut ts = self.inner.target_sessions.lock().unwrap();
            ts.insert(target_id.clone(), sid.clone());
            let mut sm = self.inner.sessions.lock().unwrap();
            sm.insert(
                sid.clone(),
                SessionMeta {
                    main_frame_id,
                    ..Default::default()
                },
            );
        }
        Ok(sid)
    }

    async fn ensure_world(&self, tab_sid: &str, cdp_sid: &str, frame_id: &str) -> Result<i64, String> {
        let key = (cdp_sid.to_string(), frame_id.to_string());
        if let Some(ctx) = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .and_then(|m| m.contexts.get(&key).copied())
        {
            return Ok(ctx);
        }
        let created = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": frame_id, "worldName": "nova"}),
                Some(cdp_sid),
            )
            .await?;
        let ctx = created["executionContextId"]
            .as_i64()
            .ok_or("创建页面隔离环境失败")?;
        // Probe if addScriptToEvaluateOnNewDocument already injected v8 before sending 62KB source!
        let already = self
            .call(
                "Runtime.evaluate",
                json!({"expression": "globalThis.__novaBrowser?.v === 8", "contextId": ctx, "returnByValue": true, "silent": true}),
                Some(cdp_sid),
            )
            .await
            .ok()
            .is_some_and(|v| v["result"]["value"] == true);
        if !already {
            let _ = self
                .call(
                    "Runtime.evaluate",
                    json!({"expression": PAGE_RUNTIME, "contextId": ctx, "returnByValue": false}),
                    Some(cdp_sid),
                )
                .await;
        }
        // Restore virtual cursor immediately in top frame after navigation while session is active.
        let (saved_cursor, cursor_active) = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .filter(|m| m.main_frame_id == frame_id && cdp_sid == tab_sid)
            .map(|m| (m.cursor, m.cursor_active))
            .unwrap_or((None, false));
        if cursor_active || saved_cursor.is_some() {
            let expr = match (cursor_active, saved_cursor) {
                (true, Some((cx, cy))) => format!("__novaBrowser.cursor.show({cx},{cy})"),
                (true, None) => "__novaBrowser.cursor.show()".into(),
                (false, Some((cx, cy))) => format!("__novaBrowser.cursor.sync({cx},{cy})"),
                (false, None) => String::new(),
            };
            if !expr.is_empty() {
                let _ = self
                    .call("Runtime.evaluate", json!({"expression": expr, "contextId": ctx}), Some(cdp_sid))
                    .await;
            }
        }
        if let Some(meta) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
            meta.contexts.insert(key, ctx);
        }
        Ok(ctx)
    }

    async fn eval_in_frame(&self, tab_sid: &str, cdp_sid: &str, frame_id: &str, expr: &str) -> Result<Value, String> {
        for attempt in 0..2 {
            let ctx = self.ensure_world(tab_sid, cdp_sid, frame_id).await?;
            let reply = self
                .call(
                    "Runtime.evaluate",
                    json!({
                        "expression": expr,
                        "contextId": ctx,
                        "returnByValue": true,
                        "awaitPromise": true
                    }),
                    Some(cdp_sid),
                )
                .await;
            match reply {
                Ok(val) => {
                    if let Some(exc) = val.get("exceptionDetails") {
                        let desc = exc["exception"]["description"]
                            .as_str()
                            .or_else(|| exc["text"].as_str())
                            .unwrap_or("页面脚本执行失败");
                        if attempt == 0 && (desc.contains("__novaBrowser") || desc.contains("Cannot find context")) {
                            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                                m.contexts.remove(&(cdp_sid.to_string(), frame_id.to_string()));
                            }
                            continue;
                        }
                        return Err(desc.to_string());
                    }
                    return Ok(val["result"]["value"].clone());
                }
                Err(err)
                    if attempt == 0
                        && (err.contains("Cannot find context")
                            || err.contains("Execution context was destroyed")) =>
                {
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                        m.contexts.remove(&(cdp_sid.to_string(), frame_id.to_string()));
                    }
                }
                Err(err) => return Err(err),
            }
        }
        Err("页面上下文重建失败".into())
    }

    fn main_frame(&self, tab_sid: &str) -> Result<String, String> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .map(|m| m.main_frame_id.clone())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "主框架未就绪".into())
    }

    async fn navigate_with_preload(&self, sid: &str, href: &str) -> Result<(), String> {
        let preload_id = if let Some(app) = self.inner.app.as_ref() {
            if let Some(script) = prepare_origin_storage_preload_script(app, href).await {
                self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"source": script}),
                    Some(sid),
                )
                .await
                .ok()
                .and_then(|v| v["identifier"].as_str().map(str::to_string))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(sid) {
            m.loading = true;
            m.contexts.clear();
        }
        let nav = self.call("Page.navigate", json!({"url": href}), Some(sid)).await;
        let nav_err = match &nav {
            Ok(v) => v["errorText"]
                .as_str()
                .filter(|e| !e.is_empty() && *e != "net::ERR_ABORTED")
                .map(|e| format!("打开页面失败（{e}）：{href}")),
            Err(e) => Some(e.clone()),
        };
        if nav_err.is_none() {
            self.wait_for_load(sid, Duration::from_millis(3500)).await;
        }
        if let Some(id) = preload_id {
            let _ = self
                .call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    Some(sid),
                )
                .await;
        }
        if let Some(err) = nav_err {
            return Err(err);
        }
        Ok(())
    }

    pub(crate) async fn open_tab(&self, url: &str) -> Result<TabInfo, String> {
        let href = if url.is_empty() || url == "about:blank" {
            "about:blank".to_string()
        } else {
            normalized_url(url)?.to_string()
        };
        // Create as about:blank first so Page.enable and loading tracking are active before navigation starts.
        let created = self
            .call("Target.createTarget", json!({"url": "about:blank"}), None)
            .await?;
        let target_id = created["targetId"].as_str().ok_or("创建标签失败")?.to_string();
        // Register immediately even before Target.targetCreated arrives.
        let tag = upsert_target(
            &self.inner,
            &json!({"targetId": target_id, "type": "page", "url": "about:blank", "title": ""}),
        );
        *self.inner.active_tag.lock().unwrap() = Some(tag.clone());
        let sid = self.ensure_session(&tag).await?;
        if href != "about:blank" {
            if let Err(err) = self.navigate_with_preload(&sid, &href).await {
                let _ = self.close_tab(&tag).await;
                return Err(err);
            }
        }
        Ok(self
            .list_tabs()
            .into_iter()
            .find(|t| t.tag == tag)
            .unwrap_or(TabInfo {
                tag,
                title: String::new(),
                url: href,
                active: true,
                incognito: false,
                loading: false,
                controllable: true,
                opener_tag: None,
            }))
    }

    pub(crate) async fn close_tab(&self, tag: &str) -> Result<(), String> {
        let target_id = self.resolve_target_id(tag)?;
        let _ = self.call("Target.closeTarget", json!({"targetId": target_id}), None).await;
        remove_target(&self.inner, &target_id);
        Ok(())
    }

    pub(crate) async fn select_tab(&self, tag: &str) -> Result<(), String> {
        let target_id = self.resolve_target_id(tag)?;
        let _ = self.call("Target.activateTarget", json!({"targetId": target_id}), None).await;
        *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
        Ok(())
    }

    pub(crate) async fn goto(&self, tag: &str, url: &str) -> Result<(), String> {
        let href = normalized_url(url)?.to_string();
        let sid = self.ensure_session(tag).await?;
        *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
        self.navigate_with_preload(&sid, &href).await
    }

    pub(crate) async fn navigate_history(&self, tag: &str, delta: i32) -> Result<(), String> {
        let sid = self.ensure_session(tag).await?;
        let history = self.call("Page.getNavigationHistory", json!({}), Some(&sid)).await?;
        let current = history["currentIndex"].as_i64().unwrap_or(0);
        let entries = history["entries"].as_array().ok_or("无导航历史")?;
        let next = (current + delta as i64) as usize;
        let entry_id = entries
            .get(next)
            .and_then(|e| e["id"].as_i64())
            .ok_or(if delta < 0 { "已到最早历史记录" } else { "已到最新历史记录" })?;
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
            m.loading = true;
            m.contexts.clear();
        }
        self.call("Page.navigateToHistoryEntry", json!({"entryId": entry_id}), Some(&sid)).await?;
        self.wait_for_load(&sid, Duration::from_millis(3000)).await;
        Ok(())
    }

    pub(crate) async fn reload(&self, tag: &str) -> Result<(), String> {
        let sid = self.ensure_session(tag).await?;
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
            m.loading = true;
            m.contexts.clear();
        }
        self.call("Page.reload", json!({}), Some(&sid)).await?;
        self.wait_for_load(&sid, Duration::from_millis(3500)).await;
        Ok(())
    }

    async fn wait_for_load(&self, sid: &str, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            let (loading, has_dialog) = {
                let sessions = self.inner.sessions.lock().unwrap();
                match sessions.get(sid) {
                    Some(m) => (m.loading, m.dialog.is_some()),
                    None => (false, false),
                }
            };
            if has_dialog {
                return;
            }
            if !loading {
                // Quick readyState sanity check
                if let Ok(res) = self
                    .call(
                        "Runtime.evaluate",
                        json!({"expression": "document.readyState", "returnByValue": true}),
                        Some(sid),
                    )
                    .await
                {
                    let state = res["result"]["value"].as_str().unwrap_or("complete");
                    if state == "complete" || state == "interactive" {
                        break;
                    }
                } else {
                    break;
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let notified = self.inner.load_notify.notified();
            let _ = tokio::time::timeout(left.min(Duration::from_millis(120)), notified).await;
        }
        // Brief paint/SPA hydration settle (max 220ms, fast exit 45ms if quiet)
        let has_dialog = self.inner.sessions.lock().unwrap().get(sid).is_some_and(|m| m.dialog.is_some());
        if !has_dialog {
            if let Ok(frame) = self.main_frame(sid) {
                let _ = self.eval_in_frame(sid, sid, &frame, "__novaBrowser.waitQuiet(80, 220, 45)").await;
            }
        }
    }

    fn has_active_screencast(&self) -> bool {
        self.inner
            .screencast
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.last_heartbeat.elapsed() <= Duration::from_secs(7))
    }

    /// Compute live `(ox, oy, sx, sy, clip_rect)` of a nested iframe chain in top-level CSS pixels.
    async fn iframe_transform(&self, tab_sid: &str, chain: &[(String, Option<String>)]) -> Result<(f64, f64, f64, f64, [f64; 4]), String> {
        let (mut ox, mut oy, mut sx, mut sy) = (0.0, 0.0, 1.0, 1.0);
        let mut clip = [0.0f64, 0.0f64, f64::INFINITY, f64::INFINITY];
        let mut has_clip = false;
        // Walk from innermost to outermost, accumulating linear scale, offset, and visible content-box clip.
        for (child_frame_id, parent_session) in chain {
            let p_sid = parent_session.as_deref().unwrap_or(tab_sid);
            let owner = self
                .call("DOM.getFrameOwner", json!({"frameId": child_frame_id}), Some(p_sid))
                .await?;
            let backend = owner["backendNodeId"].as_i64().ok_or("框架元素不可访问")?;
            let resolved = self
                .call("DOM.resolveNode", json!({"backendNodeId": backend}), Some(p_sid))
                .await?;
            let obj_id = resolved["object"]["objectId"].as_str().ok_or("无法解析框架节点")?;
            let rect_res = self
                .call(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": obj_id,
                        "returnByValue": true,
                        "functionDeclaration": "function(){const r=this.getBoundingClientRect();const cs=getComputedStyle(this);const sx=this.offsetWidth?r.width/this.offsetWidth:1;const sy=this.offsetHeight?r.height/this.offsetHeight:1;const pl=parseFloat(cs.paddingLeft)||0,pt=parseFloat(cs.paddingTop)||0,pr=parseFloat(cs.paddingRight)||0,pb=parseFloat(cs.paddingBottom)||0;const bl=this.clientLeft||0,bt=this.clientTop||0;return [r.x+(bl+pl)*sx,r.y+(bt+pt)*sy,sx,sy,Math.max(0,(this.clientWidth-pl-pr)*sx),Math.max(0,(this.clientHeight-pt-pb)*sy)];}"
                    }),
                    Some(p_sid),
                )
                .await;
            let _ = self.call("Runtime.releaseObject", json!({"objectId": obj_id}), Some(p_sid)).await;
            let arr = rect_res?["result"]["value"].as_array().cloned().ok_or("框架坐标无效")?;
            let fx = arr.first().and_then(Value::as_f64).unwrap_or(0.0);
            let fy = arr.get(1).and_then(Value::as_f64).unwrap_or(0.0);
            let fsx = arr.get(2).and_then(Value::as_f64).unwrap_or(1.0);
            let fsy = arr.get(3).and_then(Value::as_f64).unwrap_or(1.0);
            let fcw = arr.get(4).and_then(Value::as_f64).unwrap_or(f64::INFINITY);
            let fch = arr.get(5).and_then(Value::as_f64).unwrap_or(f64::INFINITY);
            if has_clip {
                clip[0] = (fx + clip[0] * fsx).max(fx);
                clip[1] = (fy + clip[1] * fsy).max(fy);
                clip[2] = (fx + clip[2] * fsx).min(fx + fcw);
                clip[3] = (fy + clip[3] * fsy).min(fy + fch);
            } else {
                clip = [fx, fy, fx + fcw, fy + fch];
                has_clip = true;
            }
            ox = fx + ox * fsx;
            oy = fy + oy * fsy;
            sx *= fsx;
            sy *= fsy;
        }
        Ok((ox, oy, sx, sy, clip))
    }

    async fn fallback_ax_items(
        &self,
        tab_sid: &str,
        base_offset: u32,
        vw: f64,
        vh: f64,
        ax_routes: &mut HashMap<u32, AxRoute>,
    ) -> Vec<Value> {
        const ROLES: &[&str] = &[
            "button", "link", "textbox", "searchbox", "combobox", "checkbox", "radio", "switch", "tab", "menuitem", "option",
        ];
        let mut out = Vec::new();
        let Ok(res) = self.call("Accessibility.getFullAXTree", json!({"depth": 8}), Some(tab_sid)).await else {
            return out;
        };
        let Some(nodes) = res["nodes"].as_array() else { return out; };
        let mut id = base_offset;
        for node in nodes {
            if out.len() >= 40 { break; }
            if node["ignored"] == true { continue; }
            let Some(backend_id) = node["backendDOMNodeId"].as_i64() else { continue; };
            let role = node["role"]["value"].as_str().unwrap_or_default().to_lowercase();
            if !ROLES.contains(&role.as_str()) { continue; }
            let name = clip(node["name"]["value"].as_str().unwrap_or_default(), 100);
            let Ok(bm) = self.call("DOM.getBoxModel", json!({"backendNodeId": backend_id}), Some(tab_sid)).await else {
                continue;
            };
            let quad = bm["model"]["border"].as_array().or_else(|| bm["model"]["content"].as_array());
            let Some(q) = quad.filter(|a| a.len() >= 8) else { continue; };
            let xs = [0, 2, 4, 6].map(|i| q[i].as_f64().unwrap_or(0.0));
            let ys = [1, 3, 5, 7].map(|i| q[i].as_f64().unwrap_or(0.0));
            let (l, r) = (xs.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max));
            let (t, b) = (ys.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::NEG_INFINITY, f64::max));
            let (w, h) = (r - l, b - t);
            if w < 4.0 || h < 4.0 || r <= 0.0 || l >= vw || b <= 0.0 || t >= vh {
                continue;
            }
            let cx = ((l + r) * 0.5).round();
            let cy = ((t + b) * 0.5).round();
            let rect = [l.round(), t.round(), w.round(), h.round()];
            id += 1;
            ax_routes.insert(
                id,
                AxRoute { backend_node_id: backend_id, x: cx, y: cy, rect, role: role.clone(), name: name.clone() },
            );
            let mut entry = json!({
                "id": id,
                "role": role,
                "name": name,
                "x": cx,
                "y": cy,
                "rect": rect,
                "inView": true,
            });
            if matches!(role.as_str(), "textbox" | "searchbox" | "combobox") {
                entry["editable"] = json!(true);
            }
            out.push(entry);
        }
        out
    }

    pub(crate) async fn view(&self, tag: &str, opts: &ViewOptions) -> Result<RawView, String> {
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        let (saved_cursor, open_dialog) = {
            let mut sessions = self.inner.sessions.lock().unwrap();
            if let Some(m) = sessions.get_mut(&sid) {
                m.cursor_active = true;
                (m.cursor, m.dialog.clone())
            } else {
                (None, None)
            }
        };

        // If a native JS dialog is blocking the renderer, report immediately without hanging in Runtime.evaluate!
        if let Some(dialog) = open_dialog {
            let tab = self.list_tabs().into_iter().find(|t| t.tag == tag);
            let kind = dialog["type"].as_str().unwrap_or("dialog");
            let msg = dialog["message"].as_str().unwrap_or_default();
            return Ok(RawView {
                url: tab.as_ref().map(|t| t.url.clone()).unwrap_or_default(),
                title: tab.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
                ready_state: "interactive".into(),
                viewport: [HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64, 1.0],
                scroll: [0.0, 0.0, HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64],
                scroll_info: None,
                cursor: saved_cursor.map(|(x, y)| [x, y]),
                focused: None,
                overlay: None,
                items: Vec::new(),
                text: format!("[原生浏览器弹窗 ({kind})] {msg}\n请使用 browser_act 的 op=\"dialog\"（accept=true/false，可选 promptText）处理该弹窗。"),
                observe_ms: 0,
                screenshot_b64: None,
                screenshot_error: Some("原生弹窗阻塞中，处理弹窗后自动恢复截图".into()),
                zoom_css: None,
                visual_viewport: None,
                dialog: Some(dialog),
            });
        }

        // Optional zoom_id resolution before fresh observe (uses existing live WeakRef).
        let mut zoom_css = opts.zoom_rect;
        if let Some(zid) = opts.zoom_id {
            if let Ok(resolved) = self.resolve_element(&sid, zid, "").await {
                if let Some(arr) = resolved["rect"].as_array() {
                    if arr.len() == 4 {
                        zoom_css = Some([
                            arr[0].as_f64().unwrap_or(0.0),
                            arr[1].as_f64().unwrap_or(0.0),
                            arr[2].as_f64().unwrap_or(0.0),
                            arr[3].as_f64().unwrap_or(0.0),
                        ]);
                    }
                }
            }
        }

        // Fold cursor.show into observe() to eliminate 1 CDP RTT on every view/act!
        let mut obs_arg = json!({
            "scope": opts.scope.as_deref().unwrap_or("viewport"),
            "query": opts.query.as_deref().unwrap_or(""),
            "maxItems": opts.max_items.unwrap_or(100),
            "maxTextChars": opts.max_text_chars.unwrap_or(3000),
            "idOffset": 0,
            "showCursor": true
        });
        if let Some((cx, cy)) = saved_cursor {
            obs_arg["cursorX"] = json!(cx);
            obs_arg["cursorY"] = json!(cy);
        }

        // Run read-only DOM observation and JPEG screenshot capture concurrently!
        let shot_fut = async {
            if opts.screenshot {
                match self
                    .call(
                        "Page.captureScreenshot",
                        json!({"format": "jpeg", "quality": 85, "fromSurface": true, "optimizeForSpeed": true}),
                        Some(&sid),
                    )
                    .await
                {
                    Ok(shot) => (shot["data"].as_str().map(str::to_string), None),
                    Err(err) => (None, Some(err)),
                }
            } else {
                (None, None)
            }
        };

        let obs_fut = async {
            let main_val = self
                .eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.observe({obs_arg})"))
                .await?;

            let mut items = main_val["items"].as_array().cloned().unwrap_or_default();
            let mut text = main_val["text"].as_str().unwrap_or_default().to_string();
            let mut overlay = (!main_val["overlay"].is_null()).then(|| main_val["overlay"].clone());
            let mut scroll_info = (!main_val["scrollInfo"].is_null()).then(|| main_val["scrollInfo"].clone());
            let mut frame_routes: HashMap<u32, FrameRoute> = HashMap::new();
            let mut ax_routes: HashMap<u32, AxRoute> = HashMap::new();
            let mut overlay_frame: Option<FrameRoute> = None;
            let mut scroll_frame: Option<FrameRoute> = None;

            if main_val["hasIframes"] == true {
                let _ = self
                    .call(
                        "Target.setAutoAttach",
                        json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                        Some(&sid),
                    )
                    .await;
                if let Ok(tree) = self.call("Page.getFrameTree", json!({}), Some(&sid)).await {
                    let mut children: Vec<(String, Option<String>, Vec<(String, Option<String>)>)> = Vec::new();
                    let mut frame_sessions: HashMap<String, (Option<String>, Vec<(String, Option<String>)>)> = HashMap::new();
                    collect_child_frames_with_map(&tree["frameTree"], None, &[], &mut children, &mut frame_sessions);
                    // Resolve nested OOPIF parent chains via frame.parentId
                    let child_sids: Vec<String> = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .map(|m| m.child_sessions.values().cloned().collect())
                        .unwrap_or_default();
                    let oopif_futs = child_sids.into_iter().map(|csid| async move {
                        let ctree = self.call("Page.getFrameTree", json!({}), Some(&csid)).await.ok()?;
                        Some((csid, ctree["frameTree"].clone()))
                    });
                    let mut pending_oopif: Vec<(String, Value)> = futures_util::future::join_all(oopif_futs)
                        .await
                        .into_iter()
                        .flatten()
                        .collect();
                    for pass in 0..3 {
                        if pending_oopif.is_empty() { break; }
                        let mut remaining = Vec::new();
                        for (csid, ftree) in pending_oopif {
                            let Some(fid) = ftree["frame"]["id"].as_str().map(str::to_string) else { continue; };
                            let pid = ftree["frame"]["parentId"].as_str();
                            let parent_info = pid.and_then(|p| frame_sessions.get(p).cloned());
                            if pid.is_some() && parent_info.is_none() && pass < 2 {
                                remaining.push((csid, ftree));
                                continue;
                            }
                            let (parent_sid, mut chain) = match parent_info {
                                Some((ps, pchain)) => (ps, pchain),
                                None => (None, Vec::new()),
                            };
                            chain.insert(0, (fid.clone(), parent_sid));
                            if !children.iter().any(|c| c.0 == fid) {
                                children.push((fid.clone(), Some(csid.clone()), chain.clone()));
                            }
                            collect_child_frames_with_map(&ftree, Some(csid), &chain, &mut children, &mut frame_sessions);
                        }
                        pending_oopif = remaining;
                    }
                    let top_vw = main_val["viewport"].get(0).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64);
                    let top_vh = main_val["viewport"].get(1).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64);
                    // Measure transforms, filter tiny/offscreen frames, and rank top 6 by visible area
                    let measure_futs = children.into_iter().take(16).map(|(fid, cdp_sid, chain)| {
                        let tab_sid = sid.clone();
                        async move {
                            let (ox, oy, sx, sy, clip) = self.iframe_transform(&tab_sid, &chain).await.ok()?;
                            let vl = clip[0].max(0.0);
                            let vt = clip[1].max(0.0);
                            let vr = clip[2].min(top_vw);
                            let vb = clip[3].min(top_vh);
                            if (vr - vl) < 24.0 || (vb - vt) < 24.0 {
                                return None;
                            }
                            let area = (vr - vl) * (vb - vt);
                            Some((area, fid, cdp_sid, chain, ox, oy, sx, sy, clip))
                        }
                    });
                    let mut measured: Vec<_> = futures_util::future::join_all(measure_futs)
                        .await
                        .into_iter()
                        .flatten()
                        .collect();
                    measured.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                    measured.truncate(6);

                    let base_offset = items.iter().filter_map(|i| i["id"].as_u64()).max().unwrap_or(0) as u32;
                    let scope_str = opts.scope.as_deref().unwrap_or("viewport");
                    let query_str = opts.query.as_deref().unwrap_or("");
                    let futs = measured.into_iter().enumerate().map(|(idx, (_, fid, cdp_sid, chain, ox, oy, sx, sy, clip))| {
                        let tab_sid = sid.clone();
                        async move {
                            let target_sid = cdp_sid.as_deref().unwrap_or(&tab_sid);
                            let f_arg = json!({
                                "scope": scope_str,
                                "query": query_str,
                                "maxItems": 40,
                                "maxTextChars": 1000,
                                "idOffset": base_offset + (idx as u32) * 64
                            });
                            let fval = self
                                .eval_in_frame(&tab_sid, target_sid, &fid, &format!("__novaBrowser.observe({f_arg})"))
                                .await
                                .ok()?;
                            Some((fid, cdp_sid, chain, ox, oy, sx, sy, clip, fval))
                        }
                    });
                    for entry in futures_util::future::join_all(futs).await.into_iter().flatten() {
                        let (fid, cdp_sid, chain, ox, oy, sx, sy, clip, fval) = entry;
                        let route_obj = FrameRoute {
                            frame_id: fid,
                            session_id: cdp_sid,
                            parent_chain: chain,
                        };
                        if let Some(fitems) = fval["items"].as_array() {
                            for mut item in fitems.iter().cloned() {
                                if let Some(id) = item["id"].as_u64().map(|n| n as u32) {
                                    let lx = item["x"].as_f64().unwrap_or(0.0);
                                    let ly = item["y"].as_f64().unwrap_or(0.0);
                                    let tx = ox + lx * sx;
                                    let ty = oy + ly * sy;
                                    if tx < clip[0] || tx > clip[2] || ty < clip[1] || ty > clip[3]
                                        || tx < 0.0 || tx > top_vw || ty < 0.0 || ty > top_vh
                                    {
                                        continue;
                                    }
                                    item["x"] = json!(tx.round());
                                    item["y"] = json!(ty.round());
                                    if let Some(r) = item["rect"].as_array() {
                                        if r.len() == 4 {
                                            item["rect"] = json!([
                                                (ox + r[0].as_f64().unwrap_or(0.0) * sx).round(),
                                                (oy + r[1].as_f64().unwrap_or(0.0) * sy).round(),
                                                (r[2].as_f64().unwrap_or(0.0) * sx).round(),
                                                (r[3].as_f64().unwrap_or(0.0) * sy).round(),
                                            ]);
                                        }
                                    }
                                    frame_routes.insert(id, route_obj.clone());
                                    items.push(item);
                                }
                            }
                        }
                        if overlay.is_none() && !fval["overlay"].is_null() {
                            let mut fov = fval["overlay"].clone();
                            if let Some(r) = fov["rect"].as_array().filter(|a| a.len() == 4) {
                                fov["rect"] = json!([
                                    (ox + r[0].as_f64().unwrap_or(0.0) * sx).round(),
                                    (oy + r[1].as_f64().unwrap_or(0.0) * sy).round(),
                                    (r[2].as_f64().unwrap_or(0.0) * sx).round(),
                                    (r[3].as_f64().unwrap_or(0.0) * sy).round(),
                                ]);
                            }
                            if let Some(pt) = fov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                                fov["outsidePoint"] = json!([
                                    (ox + pt[0].as_f64().unwrap_or(0.0) * sx).round(),
                                    (oy + pt[1].as_f64().unwrap_or(0.0) * sy).round(),
                                ]);
                            }
                            overlay = Some(fov);
                            overlay_frame = Some(route_obj.clone());
                        }
                        let fvp_w = fval["viewport"].get(0).and_then(Value::as_f64).unwrap_or(0.0) * sx;
                        let fvp_h = fval["viewport"].get(1).and_then(Value::as_f64).unwrap_or(0.0) * sy;
                        let f_more = fval["scrollInfo"]["moreBelow"].as_i64().unwrap_or(0);
                        let cur_more = scroll_info.as_ref().and_then(|s| s["moreBelow"].as_i64()).unwrap_or(0);
                        if cur_more <= 80 && f_more > 80 && fvp_w >= 300.0 && fvp_h >= 200.0 {
                            if scroll_frame.is_none() || f_more > cur_more {
                                scroll_info = Some(fval["scrollInfo"].clone());
                                scroll_frame = Some(route_obj);
                            }
                        }
                        if let Some(ftxt) = fval["text"].as_str().filter(|s| !s.is_empty()) {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(ftxt);
                        }
                    }
                }
            }

            // Closed Shadow DOM fallback via CDP Accessibility.getFullAXTree
            if items.len() < 3 && main_val["hasCustomElements"] == true {
                let top_vw = main_val["viewport"].get(0).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64);
                let top_vh = main_val["viewport"].get(1).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64);
                let base_offset = items.iter().filter_map(|i| i["id"].as_u64()).max().unwrap_or(0) as u32;
                let ax_items = self.fallback_ax_items(&sid, base_offset, top_vw, top_vh, &mut ax_routes).await;
                items.extend(ax_items);
            }

            if let Some(meta) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                meta.frame_routes = frame_routes;
                meta.ax_routes = ax_routes;
                meta.overlay_frame = overlay_frame;
                meta.scroll_frame = scroll_frame;
            }
            Ok::<_, String>((main_val, items, text, overlay, scroll_info))
        };

        let (obs_res, (screenshot_b64, screenshot_error)) = tokio::join!(obs_fut, shot_fut);
        let (main_val, items, text, overlay, scroll_info) = obs_res?;

        let vp = main_val["viewport"].as_array();
        let viewport = [
            vp.and_then(|a| a.first()).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64),
            vp.and_then(|a| a.get(1)).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64),
            vp.and_then(|a| a.get(2)).and_then(Value::as_f64).unwrap_or(1.0),
        ];
        let sc = main_val["scroll"].as_array();
        let scroll = [
            sc.and_then(|a| a.first()).and_then(Value::as_f64).unwrap_or(0.0),
            sc.and_then(|a| a.get(1)).and_then(Value::as_f64).unwrap_or(0.0),
            sc.and_then(|a| a.get(2)).and_then(Value::as_f64).unwrap_or(viewport[0]),
            sc.and_then(|a| a.get(3)).and_then(Value::as_f64).unwrap_or(viewport[1]),
        ];
        let cursor = main_val["cursor"].as_array().and_then(|a| {
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?])
        });
        let visual_viewport = main_val["visualViewport"].as_array().and_then(|a| {
            Some([
                a.first()?.as_f64()?,
                a.get(1)?.as_f64()?,
                a.get(2)?.as_f64()?,
                a.get(3)?.as_f64()?,
            ])
        });
        let dialog = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());

        Ok(RawView {
            url: main_val["url"].as_str().unwrap_or_default().to_string(),
            title: main_val["title"].as_str().unwrap_or_default().to_string(),
            ready_state: main_val["readyState"].as_str().unwrap_or("complete").to_string(),
            viewport,
            scroll,
            scroll_info,
            cursor,
            focused: (!main_val["focused"].is_null()).then(|| main_val["focused"].clone()),
            overlay,
            items,
            text,
            observe_ms: main_val["observeMs"].as_u64().unwrap_or(0),
            screenshot_b64,
            screenshot_error,
            zoom_css,
            visual_viewport,
            dialog,
        })
    }

    async fn resolve_element(&self, tab_sid: &str, id: u32, action_kind: &str) -> Result<Value, String> {
        let (ax_route, route) = {
            let sessions = self.inner.sessions.lock().unwrap();
            let meta = sessions.get(tab_sid);
            (
                meta.and_then(|m| m.ax_routes.get(&id).cloned()),
                meta.and_then(|m| m.frame_routes.get(&id).cloned()),
            )
        };
        if let Some(ax) = ax_route {
            if let Ok(bm) = self.call("DOM.getBoxModel", json!({"backendNodeId": ax.backend_node_id}), Some(tab_sid)).await {
                if let Some(q) = bm["model"]["content"].as_array().or_else(|| bm["model"]["border"].as_array()).filter(|a| a.len() >= 8) {
                    let xs = [0, 2, 4, 6].map(|i| q[i].as_f64().unwrap_or(0.0));
                    let ys = [1, 3, 5, 7].map(|i| q[i].as_f64().unwrap_or(0.0));
                    let (l, r) = (xs.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max));
                    let (t, b) = (ys.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::NEG_INFINITY, f64::max));
                    return Ok(json!({
                        "x": (l + r) * 0.5,
                        "y": (t + b) * 0.5,
                        "rect": [l, t, r - l, b - t],
                        "tag": ax.role,
                        "role": ax.role,
                        "name": ax.name,
                        "editable": matches!(ax.role.as_str(), "textbox" | "searchbox" | "combobox"),
                    }));
                }
            }
            return Ok(json!({
                "x": ax.x,
                "y": ax.y,
                "rect": ax.rect,
                "tag": ax.role,
                "role": ax.role,
                "name": ax.name,
                "editable": matches!(ax.role.as_str(), "textbox" | "searchbox" | "combobox"),
            }));
        }
        let expr = format!("__novaBrowser.resolve({id},{})", json!(action_kind));
        if let Some(route) = route {
            let target_sid = route.session_id.as_deref().unwrap_or(tab_sid);
            let mut val = self
                .eval_in_frame(tab_sid, target_sid, &route.frame_id, &expr)
                .await?;
            let (ox, oy, sx, sy, _) = self.iframe_transform(tab_sid, &route.parent_chain).await?;
            let lx = val["x"].as_f64().unwrap_or(0.0);
            let ly = val["y"].as_f64().unwrap_or(0.0);
            val["x"] = json!(ox + lx * sx);
            val["y"] = json!(oy + ly * sy);
            if let Some(r) = val["rect"].as_array() {
                if r.len() == 4 {
                    val["rect"] = json!([
                        ox + r[0].as_f64().unwrap_or(0.0) * sx,
                        oy + r[1].as_f64().unwrap_or(0.0) * sy,
                        r[2].as_f64().unwrap_or(0.0) * sx,
                        r[3].as_f64().unwrap_or(0.0) * sy,
                    ]);
                }
            }
            Ok(val)
        } else {
            let main_frame = self.main_frame(tab_sid)?;
            self.eval_in_frame(tab_sid, tab_sid, &main_frame, &expr)
                .await
        }
    }

    async fn move_cursor(&self, tab_sid: &str, x: f64, y: f64, duration_ms: u64) -> Result<(), String> {
        let main_frame = self.main_frame(tab_sid)?;
        let _ = self
            .eval_in_frame(
                tab_sid,
                tab_sid,
                &main_frame,
                &format!("__novaBrowser.cursor.moveTo({x:.1},{y:.1},{duration_ms})"),
            )
            .await;
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
            m.cursor = Some((x, y));
            m.cursor_active = true;
        }
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": x, "y": y}),
            Some(tab_sid),
        )
        .await?;
        Ok(())
    }

    async fn click_point(&self, tab_sid: &str, x: f64, y: f64, button: &str, clicks: u8) -> Result<(), String> {
        let main_frame = self.main_frame(tab_sid)?;
        let _ = self
            .eval_in_frame(
                tab_sid,
                tab_sid,
                &main_frame,
                &format!("__novaBrowser.cursor.click({x:.1},{y:.1})"),
            )
            .await;
        for n in 1..=clicks.clamp(1, 2) {
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type": "mousePressed", "x": x, "y": y, "button": button, "clickCount": n}),
                Some(tab_sid),
            )
            .await?;
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": n}),
                Some(tab_sid),
            )
            .await?;
        }
        Ok(())
    }

    async fn press_key(&self, tab_sid: &str, name: &str, show_badge: bool) -> Result<(), String> {
        let (key, code, vk, modifiers, command) =
            key_spec(name).ok_or_else(|| format!("不支持的按键：{name}"))?;
        if show_badge {
            if let Ok(main_frame) = self.main_frame(tab_sid) {
                let expr = format!("__novaBrowser.cursor.badge({})", json!(name));
                let _ = self.eval_in_frame(tab_sid, tab_sid, &main_frame, &expr).await;
            }
        }
        let mut down = json!({"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        if let Some(cmd) = command {
            down["commands"] = json!([cmd]);
        }
        let up = json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        self.call("Input.dispatchKeyEvent", down, Some(tab_sid)).await?;
        self.call("Input.dispatchKeyEvent", up, Some(tab_sid)).await?;
        Ok(())
    }

    pub(crate) async fn dismiss_cursor(&self, tag: Option<&str>) {
        let sids: Vec<String> = match tag {
            Some(t) => self
                .resolve_target_id(t)
                .ok()
                .and_then(|tid| self.inner.target_sessions.lock().unwrap().get(&tid).cloned())
                .into_iter()
                .collect(),
            None => self.inner.sessions.lock().unwrap().keys().cloned().collect(),
        };
        for sid in sids {
            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                m.cursor_active = false;
            }
            if let Ok(frame) = self.main_frame(&sid) {
                let _ = self.eval_in_frame(&sid, &sid, &frame, "__novaBrowser?.cursor?.dismiss?.(false)").await;
            }
        }
    }

    fn recent_error_summary(&self, sid: &str, since_ms: i64) -> Option<Value> {
        let sessions = self.inner.sessions.lock().unwrap();
        let log = sessions.get(sid)?.devtools.as_ref()?;
        let console_errs: Vec<Value> = log
            .console
            .iter()
            .filter(|e| {
                matches!(e["level"].as_str(), Some("error")) || e["source"].as_str() == Some("exception")
            })
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|e| json!(clip(e["text"].as_str().unwrap_or_default(), 240)))
            .collect();
        let net_errs: Vec<Value> = log
            .network_order
            .iter()
            .filter_map(|id| log.network.get(id))
            .filter(|e| {
                (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400))
                    && e["startedAt"].as_i64().unwrap_or(since_ms) >= since_ms - 2000
            })
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|e| {
                let method = e["method"].as_str().unwrap_or("REQ");
                let status = e["status"]
                    .as_i64()
                    .map(|s| s.to_string())
                    .or_else(|| e["errorText"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "ERR".into());
                let url = clip(e["url"].as_str().unwrap_or_default(), 160);
                json!(format!("{method} {status} {url}"))
            })
            .collect();
        if console_errs.is_empty() && net_errs.is_empty() {
            return None;
        }
        let mut out = json!({});
        if !console_errs.is_empty() { out["console"] = json!(console_errs); }
        if !net_errs.is_empty() { out["network"] = json!(net_errs); }
        Some(out)
    }

    pub(crate) async fn act(&self, tag: &str, steps: &[Step], root: &Path, view_opts: Option<&ViewOptions>) -> Result<RawActResult, String> {
        self.act_with_options(tag, steps, root, view_opts, None, None).await
    }

    pub(crate) async fn act_with_options(
        &self,
        tag: &str,
        steps: &[Step],
        root: &Path,
        view_opts: Option<&ViewOptions>,
        expect_state: Option<&Value>,
        cancelled: Option<&AtomicBool>,
    ) -> Result<RawActResult, String> {
        let started = Instant::now();
        let started_ms = chrono::Utc::now().timestamp_millis();
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        let before_tags: HashSet<String> = self.list_tabs().into_iter().map(|t| t.tag).collect();

        // Stale-snapshot coordinate guard when any step uses raw x/y pixels
        let uses_raw_coords = steps.iter().any(|s| match s {
            Step::Click { id: None, x: Some(_), y: Some(_), .. }
            | Step::Hover { id: None, x: Some(_), y: Some(_) }
            | Step::Type { id: None, x: Some(_), y: Some(_), .. }
            | Step::Drag { .. } => true,
            _ => false,
        });
        let has_dialog_now = self.inner.sessions.lock().unwrap().get(&sid).is_some_and(|m| m.dialog.is_some());
        if uses_raw_coords && !has_dialog_now {
            if let Some(exp) = expect_state {
                if let Ok(qs) = self.eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser.quickState()").await {
                    let exp_url = exp["url"].as_str().unwrap_or_default();
                    let cur_url = qs["url"].as_str().unwrap_or_default();
                    let stale_err = if !exp_url.is_empty() && !cur_url.is_empty() && exp_url != cur_url {
                        Some("页面已跳转，旧截图坐标已失效，请按最新视图重新操作".to_string())
                    } else if let (Some(ey), Some(cy)) = (exp["scrollY"].as_f64(), qs["scrollY"].as_f64()) {
                        if (cy - ey).abs() > 24.0 {
                            Some(format!("页面已滚动（原 y={:.0} -> 现 y={:.0}），旧截图坐标已失效，请按最新视图重新操作", ey, cy))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(err) = stale_err {
                        let view = if let Some(vopts) = view_opts {
                            self.view(tag, vopts).await.ok()
                        } else {
                            None
                        };
                        return Ok(RawActResult {
                            ok: false,
                            completed: 0,
                            error: Some(err),
                            actions: Vec::new(),
                            opened_tabs: Vec::new(),
                            view,
                            action_ms: started.elapsed().as_millis() as u64,
                            dialog: None,
                            recent_errors: None,
                        });
                    }
                }
            }
        }

        let mut actions_log = Vec::with_capacity(steps.len());
        let mut completed = 0usize;
        let mut failure = None;
        let mut may_navigate = false;

        let active_cast = self.has_active_screencast();
        let glide_ms = if !active_cast { 0 } else if steps.len() > 2 { 50 } else { 110 };
        let scroll_glide_ms = if active_cast { 50 } else { 0 };

        for step in steps {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                failure = Some("操作已取消".into());
                break;
            }
            let open_dialog = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
            if let (Some(dlg), false) = (open_dialog, matches!(step, Step::Dialog { .. })) {
                let kind = dlg["type"].as_str().unwrap_or("dialog");
                let msg = clip(dlg["message"].as_str().unwrap_or_default(), 120);
                failure = Some(format!("当前页面存在未处理的原生弹窗（{kind}: \"{msg}\"），请先使用 op=\"dialog\"（accept=true/false）处理"));
                break;
            }
            let outcome: Result<String, String> = async {
                match step {
                Step::Dialog { accept, prompt_text } => {
                    let ok_accept = accept.unwrap_or(true);
                    let mut params = json!({"accept": ok_accept});
                    if let Some(pt) = prompt_text {
                        params["promptText"] = json!(pt);
                    }
                    let kind = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .and_then(|m| m.dialog.as_ref().and_then(|d| d["type"].as_str()).map(str::to_string))
                        .unwrap_or_else(|| "dialog".into());
                    self.call("Page.handleJavaScriptDialog", params, Some(&sid)).await?;
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                        m.dialog = None;
                    }
                    may_navigate = true;
                    Ok(format!("{} {kind} dialog", if ok_accept { "accepted" } else { "dismissed" }))
                }
                Step::Click { id, x, y, button, clicks } => {
                    may_navigate = true;
                    let btn = button.as_deref().unwrap_or("left");
                    let cnt = clicks.unwrap_or(1);
                    let (tx, ty, desc) = if let Some(eid) = id {
                        let r = self.resolve_element(&sid, *eid, "click").await?;
                        let nm = r["name"].as_str().unwrap_or_default();
                        (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0), format!("[{eid}] \"{nm}\""))
                    } else if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py, "target".to_string())
                    } else {
                        return Err("click 需提供 id 或 x/y 坐标".into());
                    };
                    self.move_cursor(&sid, tx, ty, glide_ms).await?;
                    self.click_point(&sid, tx, ty, btn, cnt).await?;
                    Ok(format!("clicked {desc}"))
                }
                Step::Type { text, id, x, y, clear, submit } => {
                    let mut is_select = false;
                    let mut is_date_like = false;
                    let (target_sid, target_fid, is_ax) = if let Some(eid) = id {
                        let (route, ax) = {
                            let sessions = self.inner.sessions.lock().unwrap();
                            let meta = sessions.get(&sid);
                            (
                                meta.and_then(|m| m.frame_routes.get(eid).cloned()),
                                meta.is_some_and(|m| m.ax_routes.contains_key(eid)),
                            )
                        };
                        match route {
                            Some(r) => (r.session_id.unwrap_or_else(|| sid.clone()), r.frame_id, ax),
                            None => (sid.clone(), main_frame.clone(), ax),
                        }
                    } else {
                        (sid.clone(), main_frame.clone(), false)
                    };
                    let mut before_val: Option<String> = None;
                    let target_desc = if let Some(eid) = id {
                        let r = self.resolve_element(&sid, *eid, "type").await?;
                        let (tx, ty) = (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0));
                        is_select = r["tag"].as_str() == Some("select");
                        is_date_like = r["tag"].as_str() == Some("input")
                            && matches!(r["inputType"].as_str(), Some("date" | "time" | "datetime-local" | "month" | "week"));
                        before_val = r["currentValue"].as_str().map(str::to_string);
                        self.move_cursor(&sid, tx, ty, glide_ms).await?;
                        if !is_select && !is_date_like {
                            self.click_point(&sid, tx, ty, "left", 1).await?;
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            if !is_ax {
                                let _ = self
                                    .eval_in_frame(&sid, &target_sid, &target_fid, &format!("__novaBrowser.focusEditableTarget({eid})"))
                                    .await;
                            }
                        }
                        format!("[{eid}]")
                    } else if let (Some(px), Some(py)) = (x, y) {
                        self.move_cursor(&sid, *px, *py, glide_ms).await?;
                        self.click_point(&sid, *px, *py, "left", 1).await?;
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        "target".to_string()
                    } else {
                        "focused".to_string()
                    };
                    if is_select {
                        let eid = id.unwrap();
                        let sel = self
                            .eval_in_frame(
                                &sid,
                                &target_sid,
                                &target_fid,
                                &format!("__novaBrowser.selectOption({eid},{})", json!(text)),
                            )
                            .await?;
                        let chosen = sel["selected"].as_str().unwrap_or(text.as_str());
                        Ok(format!("selected \"{chosen}\" in {target_desc}"))
                    } else if is_date_like {
                        let eid = id.unwrap();
                        let dl = self
                            .eval_in_frame(
                                &sid,
                                &target_sid,
                                &target_fid,
                                &format!("__novaBrowser.setDateLikeValue({eid},{})", json!(text)),
                            )
                            .await?;
                        let val = dl["value"].as_str().unwrap_or(text.as_str());
                        Ok(format!("set date/time \"{val}\" in {target_desc}"))
                    } else {
                        if before_val.is_none() && !is_ax && submit != &Some(true) && !text.is_empty() {
                            before_val = self
                                .eval_in_frame(
                                    &sid,
                                    &target_sid,
                                    &target_fid,
                                    "__novaBrowser.readEditableValue?.(null) ?? null",
                                )
                                .await
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_string));
                        }
                        if clear.unwrap_or(true) {
                            #[cfg(target_os = "macos")]
                            let select_all = "Meta+A";
                            #[cfg(not(target_os = "macos"))]
                            let select_all = "Ctrl+A";
                            let _ = self.press_key(&sid, select_all, false).await;
                            let _ = self.press_key(&sid, "Backspace", false).await;
                            let _ = self
                                .eval_in_frame(&sid, &target_sid, &target_fid, "__novaBrowser.ensureCleared()")
                                .await;
                        }
                        if !text.is_empty() {
                            self.call("Input.insertText", json!({"text": text}), Some(&sid)).await?;
                        }
                        if !is_ax && submit != &Some(true) && !text.is_empty() {
                            let id_js = id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                            let ver = self
                                .eval_in_frame(
                                    &sid,
                                    &target_sid,
                                    &target_fid,
                                    &format!(
                                        "__novaBrowser.verifyTyped({id_js},{},{},{})",
                                        json!(text),
                                        clear.unwrap_or(true),
                                        json!(before_val),
                                    ),
                                )
                                .await
                                .ok();
                            if let Some(v) = ver.filter(|v| v["ok"] == false) {
                                let reason = v["reason"].as_str().unwrap_or("值未写入或焦点丢失");
                                return Err(format!("向 {target_desc} 输入失败：{reason}"));
                            }
                        }
                        if submit == &Some(true) {
                            may_navigate = true;
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            self.press_key(&sid, "Enter", true).await?;
                        }
                        let preview: String = text.chars().take(40).collect();
                        Ok(format!("typed \"{preview}\" into {target_desc}{}", if submit == &Some(true) { " + Enter" } else { "" }))
                    }
                }
                Step::Hover { id, x, y } => {
                    let (tx, ty, desc) = if let Some(eid) = id {
                        let r = self.resolve_element(&sid, *eid, "hover").await?;
                        (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0), format!("[{eid}]"))
                    } else if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py, "target".to_string())
                    } else {
                        return Err("hover 需提供 id 或 x/y 坐标".into());
                    };
                    self.move_cursor(&sid, tx, ty, glide_ms).await?;
                    Ok(format!("hovered {desc}"))
                }
                Step::Drag { x1, y1, x2, y2, duration_ms } => {
                    let dur = duration_ms.unwrap_or(240).clamp(80, 1500);
                    let segs = (dur / 24).clamp(6, 14);
                    self.move_cursor(&sid, *x1, *y1, glide_ms).await?;
                    // Pure in-page rAF cursor glide (eliminates up to 28 serial Runtime.evaluate calls!)
                    let _ = self
                        .eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.glideDrag({x1:.1},{y1:.1},{x2:.1},{y2:.1},{dur})"))
                        .await;
                    self.call("Input.dispatchMouseEvent", json!({"type":"mousePressed","x":x1,"y":y1,"button":"left","buttons":1,"clickCount":1}), Some(&sid)).await?;
                    for i in 1..=segs {
                        let t = i as f64 / segs as f64;
                        let ease = t * t * (3.0 - 2.0 * t);
                        let nx = x1 + (x2 - x1) * ease;
                        let ny = y1 + (y2 - y1) * ease;
                        self.call("Input.dispatchMouseEvent", json!({"type":"mouseMoved","x":nx,"y":ny,"button":"left","buttons":1}), Some(&sid)).await?;
                        tokio::time::sleep(Duration::from_millis(dur / segs)).await;
                    }
                    self.call("Input.dispatchMouseEvent", json!({"type":"mouseReleased","x":x2,"y":y2,"button":"left","clickCount":1}), Some(&sid)).await?;
                    let _ = self.eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.drag('end',{x2:.1},{y2:.1})")).await;
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                        m.cursor = Some((*x2, *y2));
                    }
                    Ok("dragged".into())
                }
                Step::Scroll { dy, dx, id, x, y } => {
                    let id_js = id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let route = {
                        let sessions = self.inner.sessions.lock().unwrap();
                        let meta = sessions.get(&sid);
                        if let Some(eid) = id {
                            meta.and_then(|m| m.frame_routes.get(eid).cloned())
                        } else if x.is_none() && y.is_none() {
                            meta.and_then(|m| m.scroll_frame.clone())
                        } else {
                            None
                        }
                    };
                    let (target_sid, target_fid) = match route.as_ref() {
                        Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                        None => (sid.as_str(), main_frame.as_str()),
                    };
                    let info = self
                        .eval_in_frame(&sid, target_sid, target_fid, &format!("__novaBrowser.scrollTarget({id_js})"))
                        .await
                        .ok();
                    let (mut tx, mut ty) = if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py)
                    } else if let Some(ref iv) = info {
                        (iv["x"].as_f64().unwrap_or(640.0), iv["y"].as_f64().unwrap_or(400.0))
                    } else if let Some(eid) = id {
                        let r = self.resolve_element(&sid, *eid, "").await?;
                        (r["x"].as_f64().unwrap_or(640.0), r["y"].as_f64().unwrap_or(400.0))
                    } else {
                        (640.0, 400.0)
                    };
                    if let (Some(r), true, true) = (route.as_ref(), info.is_some(), x.is_none() && y.is_none()) {
                        if let Ok((ox, oy, sx, sy, _)) = self.iframe_transform(&sid, &r.parent_chain).await {
                            tx = ox + tx * sx;
                            ty = oy + ty * sy;
                        }
                    }
                    let before_top = info.as_ref().and_then(|v| v["top"].as_i64()).unwrap_or(0);
                    let before_left = info.as_ref().and_then(|v| v["left"].as_i64()).unwrap_or(0);
                    self.move_cursor(&sid, tx, ty, scroll_glide_ms).await?;
                    self.call(
                        "Input.dispatchMouseEvent",
                        json!({"type": "mouseWheel", "x": tx, "y": ty, "deltaX": dx, "deltaY": dy}),
                        Some(&sid),
                    )
                    .await?;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let after = self
                        .eval_in_frame(
                            &sid,
                            target_sid,
                            target_fid,
                            &format!("__novaBrowser.verifyOrFallbackScroll({id_js},{dx},{dy},{before_top},{before_left})"),
                        )
                        .await
                        .ok();
                    if let Some(a) = after.filter(|v| v["afterTop"].is_i64()) {
                        Ok(format!(
                            "scrolled y: {} -> {}/{}",
                            a["beforeTop"].as_i64().unwrap_or(before_top),
                            a["afterTop"].as_i64().unwrap_or(before_top),
                            a["maxY"].as_i64().unwrap_or(0)
                        ))
                    } else {
                        Ok(format!("scrolled dx={dx} dy={dy}"))
                    }
                }
                Step::Press { key } => {
                    if key.eq_ignore_ascii_case("Enter") {
                        may_navigate = true;
                    }
                    self.press_key(&sid, key, true).await?;
                    Ok(format!("pressed {key}"))
                }
                Step::Dismiss => {
                    may_navigate = true;
                    let mut ov_route: Option<FrameRoute> = None;
                    let mut ov = self
                        .eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser.overlayState()")
                        .await
                        .unwrap_or_else(|_| json!({"open": false}));
                    if ov["open"] != true {
                        let candidate = self
                            .inner
                            .sessions
                            .lock()
                            .unwrap()
                            .get(&sid)
                            .and_then(|m| m.overlay_frame.clone());
                        if let Some(r) = candidate {
                            let r_sid = r.session_id.as_deref().unwrap_or(&sid);
                            if let Ok(mut fov) = self.eval_in_frame(&sid, r_sid, &r.frame_id, "__novaBrowser.overlayState()").await {
                                if fov["open"] == true {
                                    if let Ok((ox, oy, sx, sy, _)) = self.iframe_transform(&sid, &r.parent_chain).await {
                                        if let Some(pt) = fov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                                            fov["outsidePoint"] = json!([
                                                ox + pt[0].as_f64().unwrap_or(0.0) * sx,
                                                oy + pt[1].as_f64().unwrap_or(0.0) * sy,
                                            ]);
                                        }
                                    }
                                    ov = fov;
                                    ov_route = Some(r);
                                }
                            }
                        }
                    }
                    let pt = if ov["open"] == true {
                        ov["outsidePoint"].as_array().filter(|a| a.len() == 2)
                    } else {
                        ov["safeBlankPoint"].as_array().filter(|a| a.len() == 2)
                    };
                    if let Some(pt) = pt {
                        let ox = pt[0].as_f64().unwrap_or(20.0);
                        let oy = pt[1].as_f64().unwrap_or(20.0);
                        self.move_cursor(&sid, ox, oy, glide_ms).await?;
                        self.click_point(&sid, ox, oy, "left", 1).await?;
                        tokio::time::sleep(Duration::from_millis(140)).await;
                        let (chk_sid, chk_fid) = match ov_route.as_ref() {
                            Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                            None => (sid.as_str(), main_frame.as_str()),
                        };
                        let after = self
                            .eval_in_frame(&sid, chk_sid, chk_fid, "__novaBrowser.overlayState()")
                            .await
                            .unwrap_or_else(|_| json!({"open": false}));
                        if ov["open"] == true && after["open"] == true {
                            self.press_key(&sid, "Escape", true).await?;
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            Ok("dismissed overlay (clicked blank space + Escape)".into())
                        } else {
                            Ok("dismissed overlay by clicking blank space".into())
                        }
                    } else {
                        self.press_key(&sid, "Escape", true).await?;
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Ok("pressed Escape to dismiss overlay".into())
                    }
                }
                Step::Wait { ms } => {
                    let _ = self.eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser?.cursor?.keepAlive?.()").await;
                    let total = (*ms).min(10000);
                    let mut elapsed = 0u64;
                    while elapsed < total {
                        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            return Err("操作已取消".into());
                        }
                        let step_ms = (total - elapsed).min(100);
                        tokio::time::sleep(Duration::from_millis(step_ms)).await;
                        elapsed += step_ms;
                    }
                    Ok(format!("waited {ms}ms"))
                }
                Step::Upload { selector, id, files } => {
                    let resolved_files = upload_files(root, files)?;
                    let sel_js = selector.as_deref().map(|s| json!(s).to_string()).unwrap_or_else(|| "null".into());
                    let id_js = id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let expr = format!("__novaBrowser.findFileInput({sel_js},{id_js})");
                    let mut targets: Vec<(String, String)> = Vec::new();
                    {
                        let sessions = self.inner.sessions.lock().unwrap();
                        if let Some(eid) = id {
                            if let Some(r) = sessions.get(&sid).and_then(|m| m.frame_routes.get(eid)) {
                                targets.push((r.session_id.clone().unwrap_or_else(|| sid.clone()), r.frame_id.clone()));
                            }
                        }
                        if targets.is_empty() {
                            targets.push((sid.clone(), main_frame.clone()));
                            let mut seen = HashSet::from([(sid.clone(), main_frame.clone())]);
                            if let Some(meta) = sessions.get(&sid) {
                                for r in meta.frame_routes.values() {
                                    let k = (r.session_id.clone().unwrap_or_else(|| sid.clone()), r.frame_id.clone());
                                    if seen.insert(k.clone()) {
                                        targets.push(k);
                                    }
                                }
                            }
                        }
                    }
                    let mut uploaded = false;
                    let mut last_err = None;
                    for (t_sid, t_fid) in targets {
                        let Ok(ctx) = self.ensure_world(&sid, &t_sid, &t_fid).await else { continue };
                        let Ok(reply) = self
                            .call("Runtime.evaluate", json!({"expression": expr, "contextId": ctx, "returnByValue": false}), Some(&t_sid))
                            .await
                        else {
                            continue;
                        };
                        if let Some(exc) = reply.get("exceptionDetails") {
                            last_err = Some(exc["exception"]["description"].as_str().unwrap_or("上传目标校验失败").to_string());
                            continue;
                        }
                        let Some(obj) = reply["result"]["objectId"].as_str() else { continue };
                        let up = self.call("DOM.setFileInputFiles", json!({"objectId": obj, "files": resolved_files}), Some(&t_sid)).await;
                        let _ = self.call("Runtime.releaseObject", json!({"objectId": obj}), Some(&t_sid)).await;
                        match up {
                            Ok(_) => { uploaded = true; break; }
                            Err(e) => last_err = Some(e),
                        }
                    }
                    if !uploaded {
                        return Err(last_err.unwrap_or_else(|| "未找到可用的 file input（支持 selector、元素 id 或自动定位唯一 file input）".into()));
                    }
                    Ok(format!("uploaded {} file(s)", resolved_files.len()))
                }
                }
            }
            .await;
            match outcome {
                Ok(msg) => {
                    completed += 1;
                    actions_log.push(msg);
                }
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
            // Check if a popup/new tab was opened mid-batch
            let newly_opened: Vec<TabInfo> = self
                .list_tabs()
                .into_iter()
                .filter(|t| !before_tags.contains(&t.tag) && t.opener_tag.as_deref() == Some(tag))
                .collect();
            if !newly_opened.is_empty() && completed < steps.len() {
                break;
            }
        }

        // Smart event-driven settle (fast early exit when no DOM mutations occur!)
        let dialog_after = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
        if failure.is_none() && dialog_after.is_none() {
            if may_navigate {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let (is_loading, has_dlg) = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&sid)
                    .map(|m| (m.loading, m.dialog.is_some()))
                    .unwrap_or((false, false));
                if !has_dlg {
                    if is_loading {
                        self.wait_for_load(&sid, Duration::from_millis(3000)).await;
                    } else {
                        let _ = self.eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser.waitQuiet(80, 600, 35)").await;
                    }
                }
            } else {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }

        let opened_tabs: Vec<TabInfo> = self
            .list_tabs()
            .into_iter()
            .filter(|t| !before_tags.contains(&t.tag) && t.opener_tag.as_deref() == Some(tag))
            .collect();

        // If a single new controllable tab was opened by the action, observe it automatically!
        let observe_tag = if opened_tabs.len() == 1 && opened_tabs[0].controllable {
            let new_tag = opened_tabs[0].tag.clone();
            if let Ok(nsid) = self.ensure_session(&new_tag).await {
                self.wait_for_load(&nsid, Duration::from_millis(3000)).await;
            }
            *self.inner.active_tag.lock().unwrap() = Some(new_tag.clone());
            new_tag
        } else {
            tag.to_string()
        };

        let view = if let Some(vopts) = view_opts {
            self.view(&observe_tag, vopts).await.ok()
        } else {
            None
        };
        let final_dialog = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
        let recent_errors = self.recent_error_summary(&sid, started_ms);

        Ok(RawActResult {
            ok: failure.is_none(),
            completed,
            error: failure,
            actions: actions_log,
            opened_tabs,
            view,
            action_ms: started.elapsed().as_millis() as u64,
            dialog: final_dialog,
            recent_errors,
        })
    }

    pub(crate) async fn eval(&self, tag: &str, code: &str, with_view: bool) -> Result<Value, String> {
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        let res = tokio::time::timeout(
            Duration::from_secs(6),
            self.eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.evalCode({})", json!(code))),
        )
        .await
        .map_err(|_| "脚本执行超过 6 秒超时")??;
        let mut out = if res["ok"] == true {
            json!({"ok": true, "value": res["value"]})
        } else {
            json!({"ok": false, "error": res["error"].as_str().unwrap_or("脚本执行失败")})
        };
        if with_view {
            if let Ok(v) = self.view(tag, &ViewOptions::default()).await {
                out["rawView"] = serde_json::to_value(v).unwrap_or(Value::Null);
            }
        }
        Ok(out)
    }

    pub(crate) async fn debug(&self, tag: &str, kind: &str, query: Option<&str>, level: Option<&str>, limit: usize, request_id: Option<&str>, clear: bool) -> Result<Value, String> {
        let sid = self.ensure_session(tag).await?;
        let needs_enable = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(&sid)
            .is_some_and(|m| m.devtools.is_none());
        if needs_enable {
            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                m.devtools = Some(DevtoolsLog {
                    since: chrono::Utc::now().timestamp_millis(),
                    ..Default::default()
                });
            }
            for method in ["Runtime.enable", "Log.enable", "Network.enable"] {
                let _ = self.call(method, json!({}), Some(&sid)).await;
            }
        }
        if let Some(rid) = request_id {
            let body = self
                .call("Network.getResponseBody", json!({"requestId": rid}), Some(&sid))
                .await?;
            let text = body["body"].as_str().unwrap_or_default();
            let clipped: String = text.chars().take(65536).collect();
            return Ok(json!({
                "tab": tag,
                "requestId": rid,
                "base64Encoded": body["base64Encoded"] == true,
                "bodyLength": text.len(),
                "body": clipped,
            }));
        }
        let q = query.map(|s| s.to_lowercase());
        let mut sessions = self.inner.sessions.lock().unwrap();
        let log = sessions.get_mut(&sid).and_then(|m| m.devtools.as_mut()).ok_or("DevTools 未启用")?;
        let keep = |e: &Value| -> bool {
            let text_ok = q.as_ref().is_none_or(|q| {
                e["text"].as_str().is_some_and(|s| s.to_lowercase().contains(q))
                    || e["url"].as_str().is_some_and(|s| s.to_lowercase().contains(q))
            });
            let level_ok = level.is_none_or(|lvl| {
                e["level"].as_str() == Some(lvl)
                    || (lvl == "error" && (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400)))
            });
            text_ok && level_ok
        };
        let mut out = json!({"tab": tag, "recordingSince": log.since});
        if kind != "network" {
            let items: Vec<Value> = log.console.iter().filter(|e| keep(e)).cloned().collect();
            let total = items.len();
            let tail = items.into_iter().rev().take(limit).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
            out["console"] = json!({"total": total, "items": tail});
        }
        if kind != "console" {
            let all_net: Vec<&Value> = log
                .network_order
                .iter()
                .filter_map(|id| log.network.get(id))
                .collect();
            let items: Vec<Value> = all_net.iter().copied().filter(|e| keep(e)).cloned().collect();
            let total = items.len();
            let tail = items.into_iter().rev().take(limit).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
            let mut net_obj = json!({"total": total, "items": tail});
            if q.is_some() && total == 0 && !all_net.is_empty() {
                net_obj["unfilteredTotal"] = json!(all_net.len());
                let samples: Vec<Value> = all_net
                    .iter()
                    .rev()
                    .filter(|e| matches!(e["type"].as_str(), Some("Fetch" | "XHR")))
                    .take(6)
                    .filter_map(|e| e["url"].as_str().map(|s| json!(s)))
                    .collect();
                if !samples.is_empty() {
                    net_obj["sampleUrls"] = json!(samples);
                }
            }
            out["network"] = net_obj;
        }
        if clear {
            log.console.clear();
            log.network.clear();
            log.network_order.clear();
        }
        Ok(out)
    }

    pub(crate) async fn export_cookies(&self) -> Result<Vec<Value>, String> {
        let res = self.call("Storage.getCookies", json!({}), None).await?;
        Ok(res["cookies"].as_array().cloned().unwrap_or_default())
    }

    pub(crate) async fn import_cookies(&self, cookies: &[Value]) -> Result<usize, String> {
        if cookies.is_empty() {
            return Ok(0);
        }
        let existing = self.export_cookies().await.unwrap_or_default();
        let same: HashMap<String, String> = existing
            .iter()
            .map(|c| (cookie_key(c), c["value"].as_str().unwrap_or_default().to_string()))
            .collect();
        let params: Vec<Value> = cookies
            .iter()
            .filter(|c| same.get(&cookie_key(c)).map(String::as_str) != Some(c["value"].as_str().unwrap_or_default()))
            .filter_map(cookie_param)
            .collect();
        if params.is_empty() {
            return Ok(0);
        }
        let mut imported = 0usize;
        let mut last_err: Option<String> = None;
        for chunk in params.chunks(200) {
            match self.set_cookies_resilient(chunk).await {
                Ok(n) => imported += n,
                Err(err) => {
                    if !self.is_alive() {
                        return Err(err);
                    }
                    last_err = Some(err);
                }
            }
        }
        if imported == 0 {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        Ok(imported)
    }

    async fn set_cookies_resilient(&self, cookies: &[Value]) -> Result<usize, String> {
        if cookies.is_empty() {
            return Ok(0);
        }
        match self.call("Storage.setCookies", json!({"cookies": cookies}), None).await {
            Ok(_) => Ok(cookies.len()),
            Err(err) => {
                if !self.is_alive() || cookies.len() == 1 {
                    return Err(err);
                }
                // Bisect failed chunks so one invalid cookie never drops the remaining valid cookies.
                let mid = cookies.len() / 2;
                let left = Box::pin(self.set_cookies_resilient(&cookies[..mid])).await.unwrap_or(0);
                let right = Box::pin(self.set_cookies_resilient(&cookies[mid..])).await.unwrap_or(0);
                let total = left + right;
                if total > 0 {
                    Ok(total)
                } else {
                    Err(err)
                }
            }
        }
    }

    pub(crate) async fn export_storage(&self, tag: &str) -> Result<Vec<Vec<String>>, String> {
        let sid = self.ensure_session(tag).await?;
        let res = self
            .call(
                "Runtime.evaluate",
                json!({"expression": "JSON.stringify(Object.entries(localStorage))", "returnByValue": true}),
                Some(&sid),
            )
            .await?;
        let pairs: Vec<Vec<String>> =
            serde_json::from_str(res["result"]["value"].as_str().unwrap_or("[]")).unwrap_or_default();
        Ok(pairs.into_iter().filter(|p| p.len() == 2).collect())
    }

    /// Ensure smooth Page.startScreencast is running on `tag` for the sidebar preview.
    pub(crate) async fn ensure_screencast(&self, tag: &str, thread_id: Option<String>) -> Result<Option<String>, String> {
        let sid = self.ensure_session(tag).await?;
        let (need_start, old_sid, existing_frame) = {
            let mut sc = self.inner.screencast.lock().unwrap();
            match sc.as_mut() {
                Some(state) if state.session_id == sid => {
                    state.last_heartbeat = Instant::now();
                    state.thread_id = thread_id;
                    (false, None, state.latest_b64.clone())
                }
                other => {
                    let prev = other.as_ref().map(|s| s.session_id.clone());
                    *sc = Some(ScreencastState {
                        session_id: sid.clone(),
                        tab_tag: tag.to_string(),
                        thread_id,
                        last_heartbeat: Instant::now(),
                        last_emit: Instant::now() - Duration::from_secs(1),
                        latest_b64: None,
                    });
                    (true, prev, None)
                }
            }
        };
        if let Some(prev) = old_sid {
            let _ = self.call("Page.stopScreencast", json!({}), Some(&prev)).await;
        }
        if need_start {
            let _ = self
                .call(
                    "Page.startScreencast",
                    json!({
                        "format": "jpeg",
                        "quality": 72,
                        "maxWidth": HEADLESS_WINDOW_WIDTH,
                        "maxHeight": HEADLESS_WINDOW_HEIGHT,
                        "everyNthFrame": 1
                    }),
                    Some(&sid),
                )
                .await;
        }
        if existing_frame.is_some() {
            return Ok(existing_frame);
        }
        // Return an immediate frame on first open without waiting for next repaint.
        let shot = self
            .call(
                "Page.captureScreenshot",
                json!({"format": "jpeg", "quality": 72, "fromSurface": true}),
                Some(&sid),
            )
            .await?;
        let b64 = shot["data"].as_str().map(str::to_string);
        if let Some(ref data) = b64 {
            if let Some(state) = self.inner.screencast.lock().unwrap().as_mut() {
                if state.session_id == sid {
                    state.latest_b64 = Some(data.clone());
                }
            }
        }
        Ok(b64)
    }

    pub(crate) async fn stop_idle_screencast(&self) {
        let stop_sid = {
            let mut sc = self.inner.screencast.lock().unwrap();
            match sc.as_ref() {
                Some(s) if s.last_heartbeat.elapsed() > Duration::from_secs(7) => {
                    let sid = s.session_id.clone();
                    *sc = None;
                    Some(sid)
                }
                _ => None,
            }
        };
        if let Some(sid) = stop_sid {
            let _ = self.call("Page.stopScreencast", json!({}), Some(&sid)).await;
        }
    }
}

fn collect_child_frames_with_map(
    node: &Value,
    cdp_sid: Option<String>,
    parent_chain: &[(String, Option<String>)],
    out: &mut Vec<(String, Option<String>, Vec<(String, Option<String>)>)>,
    frame_map: &mut HashMap<String, (Option<String>, Vec<(String, Option<String>)>)>,
) {
    if let Some(cur_id) = node["frame"]["id"].as_str() {
        frame_map.insert(cur_id.to_string(), (cdp_sid.clone(), parent_chain.to_vec()));
    }
    if let Some(children) = node["childFrames"].as_array() {
        for child in children {
            if let Some(fid) = child["frame"]["id"].as_str() {
                let mut chain = vec![(fid.to_string(), cdp_sid.clone())];
                chain.extend_from_slice(parent_chain);
                out.push((fid.to_string(), cdp_sid.clone(), chain.clone()));
                collect_child_frames_with_map(child, cdp_sid.clone(), &chain, out, frame_map);
            }
        }
    }
}

fn upsert_target(inner: &CdpInner, info: &Value) -> String {
    if info["type"].as_str() != Some("page") {
        return String::new();
    }
    let Some(target_id) = info["targetId"].as_str() else { return String::new() };
    let mut targets = inner.targets.lock().unwrap();
    if let Some(existing) = targets.get_mut(target_id) {
        if let Some(title) = info["title"].as_str() {
            existing.title = title.to_string();
        }
        if let Some(url) = info["url"].as_str() {
            existing.url = url.to_string();
        }
        return existing.tag.clone();
    }
    let n = inner.next_tag.fetch_add(1, Ordering::Relaxed);
    let tag = format!("H{n}");
    targets.insert(
        target_id.to_string(),
        TargetEntry {
            target_id: target_id.to_string(),
            tag: tag.clone(),
            title: info["title"].as_str().unwrap_or_default().to_string(),
            url: info["url"].as_str().unwrap_or_default().to_string(),
            opener_id: info["openerId"].as_str().map(str::to_string),
            created_at: Instant::now(),
        },
    );
    inner.tag_to_target.lock().unwrap().insert(tag.clone(), target_id.to_string());
    tag
}

fn remove_target(inner: &CdpInner, target_id: &str) {
    if let Some(removed) = inner.targets.lock().unwrap().remove(target_id) {
        inner.tag_to_target.lock().unwrap().remove(&removed.tag);
    }
    if let Some(sid) = inner.target_sessions.lock().unwrap().remove(target_id) {
        inner.sessions.lock().unwrap().remove(&sid);
        let mut sc = inner.screencast.lock().unwrap();
        if sc.as_ref().is_some_and(|s| s.session_id == sid) {
            *sc = None;
        }
    }
}

fn handle_event(inner: &CdpInner, session_id: Option<&str>, method: &str, params: &Value) {
    match method {
        "Target.targetCreated" | "Target.targetInfoChanged" => {
            upsert_target(inner, &params["targetInfo"]);
        }
        "Target.targetDestroyed" => {
            if let Some(tid) = params["targetId"].as_str() {
                remove_target(inner, tid);
            }
        }
        "Target.attachedToTarget" => {
            if let Some(sid) = session_id {
                if params["targetInfo"]["type"] == "iframe" {
                    if let (Some(tid), Some(csid)) = (params["targetInfo"]["targetId"].as_str(), params["sessionId"].as_str()) {
                        if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                            m.child_sessions.insert(tid.to_string(), csid.to_string());
                        }
                    }
                }
            }
        }
        "Target.detachedFromTarget" => {
            if let (Some(sid), Some(csid)) = (session_id, params["sessionId"].as_str()) {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    m.child_sessions.retain(|_, v| v != csid);
                }
            }
        }
        "Page.frameStartedLoading" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    if params["frameId"].as_str() == Some(m.main_frame_id.as_str()) {
                        m.loading = true;
                        m.last_nav = Some(Instant::now());
                    }
                }
            }
        }
        "Page.frameNavigated" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    let fid = params["frame"]["id"].as_str().unwrap_or_default();
                    if fid == m.main_frame_id {
                        m.contexts.clear();
                        m.child_sessions.clear();
                    } else {
                        m.contexts.retain(|(_, f), _| f != fid);
                    }
                }
            }
        }
        "Page.javascriptDialogOpening" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    m.dialog = Some(json!({
                        "type": params["type"].as_str().unwrap_or("alert"),
                        "message": clip(params["message"].as_str().unwrap_or_default(), 1000),
                        "defaultPrompt": params["defaultPrompt"].as_str().unwrap_or_default(),
                        "url": clip(params["url"].as_str().unwrap_or_default(), 512),
                    }));
                    m.loading = false;
                }
                inner.load_notify.notify_waiters();
            }
        }
        "Page.javascriptDialogClosed" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    m.dialog = None;
                }
            }
        }
        "Browser.downloadWillBegin" => {
            let guid = params["guid"].as_str().unwrap_or_default().to_string();
            if !guid.is_empty() {
                let suggested = params["suggestedFilename"].as_str().unwrap_or_default();
                let path = inner.download_dir.join(&guid).to_string_lossy().to_string();
                let now_ms = chrono::Utc::now().timestamp_millis();
                let mut dl = inner.downloads.lock().unwrap();
                dl.push_back(json!({
                    "id": guid,
                    "url": clip(params["url"].as_str().unwrap_or_default(), 4096),
                    "suggestedFilename": suggested,
                    "path": path,
                    "state": "in_progress",
                    "bytesReceived": 0,
                    "totalBytes": 0,
                    "startedAtMs": now_ms,
                }));
                while dl.len() > 100 {
                    dl.pop_front();
                }
            }
        }
        "Browser.downloadProgress" => {
            let guid = params["guid"].as_str().unwrap_or_default();
            if !guid.is_empty() {
                let mut dl = inner.downloads.lock().unwrap();
                if let Some(item) = dl.iter_mut().rev().find(|d| d["id"].as_str() == Some(guid)) {
                    let state = params["state"].as_str().unwrap_or("in_progress");
                    item["state"] = json!(if state == "completed" { "complete" } else { state });
                    if let Some(r) = params["receivedBytes"].as_f64() {
                        item["bytesReceived"] = json!(r.round() as u64);
                    }
                    if let Some(t) = params["totalBytes"].as_f64() {
                        item["totalBytes"] = json!(t.round() as u64);
                    }
                    if state == "completed" {
                        item["exists"] = json!(true);
                    }
                }
            }
        }
        "Page.domContentEventFired" | "Page.loadEventFired" | "Page.frameStoppedLoading" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    if method != "Page.frameStoppedLoading" || params["frameId"].as_str() == Some(m.main_frame_id.as_str()) {
                        m.loading = false;
                    }
                }
                inner.load_notify.notify_waiters();
            }
        }
        "Page.screencastFrame" => {
            let Some(sid) = session_id else { return };
            let ack_id = params["sessionId"].as_i64().unwrap_or(0);
            // Always ACK immediately so Chrome keeps streaming smoothly.
            let ack_rpc = json!({
                "id": inner.next_id.fetch_add(1, Ordering::Relaxed),
                "method": "Page.screencastFrameAck",
                "params": { "sessionId": ack_id },
                "sessionId": sid
            });
            let _ = inner.tx.send(ack_rpc.to_string());
            let Some(data) = params["data"].as_str() else { return };
            let emit_info = {
                let mut sc = inner.screencast.lock().unwrap();
                let Some(state) = sc.as_mut().filter(|s| s.session_id == sid) else { return };
                state.latest_b64 = Some(data.to_string());
                if state.last_emit.elapsed() >= Duration::from_millis(50) {
                    state.last_emit = Instant::now();
                    Some((state.tab_tag.clone(), state.thread_id.clone()))
                } else {
                    None
                }
            };
            if let (Some(app), Some((tab_tag, thread_id))) = (&inner.app, emit_info) {
                let app = app.clone();
                let image = format!("data:image/jpeg;base64,{data}");
                // Offload Tauri IPC emit so the CDP reader task never blocks on UI delivery
                tauri::async_runtime::spawn(async move {
                    let _ = app.emit(
                        EV_FRAME,
                        json!({
                            "threadId": thread_id,
                            "tabTag": tab_tag,
                            "image": image,
                        }),
                    );
                });
            }
        }
        "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" | "Log.entryAdded"
        | "Network.requestWillBeSent" | "Network.responseReceived"
        | "Network.loadingFinished" | "Network.loadingFailed" => {
            let Some(sid) = session_id else { return };
            let mut sessions = inner.sessions.lock().unwrap();
            let Some(log) = sessions.get_mut(sid).and_then(|m| m.devtools.as_mut()) else { return };
            record_devtools(log, method, params);
        }
        _ => {}
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

fn record_devtools(log: &mut DevtoolsLog, method: &str, params: &Value) {
    let push_console = |log: &mut DevtoolsLog, entry: Value| {
        log.console.push_back(entry);
        while log.console.len() > DEVTOOLS_LIMIT {
            log.console.pop_front();
        }
    };
    match method {
        "Runtime.consoleAPICalled" => {
            let text = params["args"]
                .as_array()
                .map(|args| {
                    args.iter()
                        .map(|a| {
                            a["value"]
                                .as_str()
                                .map(str::to_string)
                                .or_else(|| a["description"].as_str().map(str::to_string))
                                .unwrap_or_else(|| a["value"].to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            push_console(log, json!({"source": "console", "level": params["type"], "text": clip(&text, 2000), "time": params["timestamp"]}));
        }
        "Runtime.exceptionThrown" => {
            let d = &params["exceptionDetails"];
            let desc = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("Exception");
            push_console(log, json!({"source": "exception", "level": "error", "text": clip(desc, 2000), "url": clip(d["url"].as_str().unwrap_or_default(), 2048)}));
        }
        "Log.entryAdded" => {
            let e = &params["entry"];
            push_console(log, json!({"source": e["source"], "level": e["level"], "text": clip(e["text"].as_str().unwrap_or_default(), 2000), "url": clip(e["url"].as_str().unwrap_or_default(), 2048)}));
        }
        "Network.requestWillBeSent" => {
            let Some(rid) = params["requestId"].as_str() else { return };
            if !log.network.contains_key(rid) {
                log.network_order.push_back(rid.to_string());
                while log.network_order.len() > DEVTOOLS_LIMIT {
                    if let Some(old) = log.network_order.pop_front() {
                        log.network.remove(&old);
                    }
                }
            }
            log.network.insert(
                rid.to_string(),
                json!({
                    "requestId": rid,
                    "method": params["request"]["method"],
                    "url": clip(params["request"]["url"].as_str().unwrap_or_default(), 2048),
                    "type": params["type"],
                    "startedAt": (params["wallTime"].as_f64().unwrap_or(0.0) * 1000.0).round() as i64,
                }),
            );
        }
        "Network.responseReceived" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["status"] = params["response"]["status"].clone();
                req["statusText"] = params["response"]["statusText"].clone();
                req["mimeType"] = params["response"]["mimeType"].clone();
            }
        }
        "Network.loadingFinished" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["finished"] = json!(true);
                req["encodedBytes"] = params["encodedDataLength"].clone();
            }
        }
        "Network.loadingFailed" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["failed"] = json!(true);
                req["errorText"] = params["errorText"].clone();
            }
        }
        _ => {}
    }
}

// ==================== Headless Process Manager ====================

pub(crate) struct HeadlessManager {
    child: Mutex<Option<Child>>,
    client: Mutex<Option<CdpClient>>,
    start: tokio::sync::Mutex<()>,
    cookie_sync: tokio::sync::Mutex<()>,
    profile: PathBuf,
    failure: Mutex<Option<(String, Instant)>>,
    cookies_from_disk: Mutex<bool>,
    last_cookie_sync: Mutex<Option<Instant>>,
    synced_storage_origins: Mutex<HashMap<String, Instant>>,
    notice: Mutex<Option<String>>,
    threads: Mutex<HashMap<String, Vec<String>>>,
    headed_threads: Mutex<HashSet<String>>,
    tabs: Mutex<Vec<(String, String)>>,
    last_used: Mutex<Instant>,
}

pub(crate) fn init_headless(app: &AppHandle) {
    let profile = app.state::<crate::AppState>().config_dir.join("headless-browser");
    app.manage(HeadlessManager {
        child: Mutex::new(None),
        client: Mutex::new(None),
        start: tokio::sync::Mutex::new(()),
        cookie_sync: tokio::sync::Mutex::new(()),
        profile,
        failure: Mutex::new(None),
        cookies_from_disk: Mutex::new(false),
        last_cookie_sync: Mutex::new(None),
        synced_storage_origins: Mutex::new(HashMap::new()),
        notice: Mutex::new(None),
        threads: Mutex::new(HashMap::new()),
        headed_threads: Mutex::new(HashSet::new()),
        tabs: Mutex::new(Vec::new()),
        last_used: Mutex::new(Instant::now()),
    });
    let reclaimer = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Some(client) = current_client(&reclaimer) {
                client.stop_idle_screencast().await;
            }
            if let Some(mgr) = reclaimer.try_state::<HeadlessManager>() {
                let idle = mgr.last_used.lock().unwrap().elapsed();
                if idle >= IDLE_RECLAIM && mgr.client.lock().unwrap().is_some() {
                    stop_headless(&reclaimer);
                }
            }
        }
    });
}

pub(crate) fn current_client(app: &AppHandle) -> Option<CdpClient> {
    let mgr = app.try_state::<HeadlessManager>()?;
    let guard = mgr.client.lock().unwrap();
    guard.as_ref().filter(|c| c.is_alive()).cloned()
}

pub(crate) fn touch(app: &AppHandle) {
    if let Some(mgr) = app.try_state::<HeadlessManager>() {
        *mgr.last_used.lock().unwrap() = Instant::now();
    }
}

pub(crate) fn stop_headless(app: &AppHandle) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    *mgr.client.lock().unwrap() = None;
    if let Some(mut child) = mgr.child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    mgr.tabs.lock().unwrap().clear();
    *mgr.failure.lock().unwrap() = None;
    *mgr.last_cookie_sync.lock().unwrap() = None;
    mgr.synced_storage_origins.lock().unwrap().clear();
    *mgr.notice.lock().unwrap() = None;
}

pub(crate) fn bind_thread(app: &AppHandle, thread_id: &str, owner: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let mut threads = mgr.threads.lock().unwrap();
    let roots = threads.entry(thread_id.to_string()).or_default();
    if !roots.iter().any(|r| r == owner) {
        roots.push(owner.to_string());
    }
}

fn owned_by(roots: &[String], owner: &str) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    roots.iter().any(|root| owner == root || owner.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with(sep)))
}

fn thread_of(mgr: &HeadlessManager, owner: &str) -> Option<String> {
    mgr.threads
        .lock()
        .unwrap()
        .iter()
        .find(|(_, roots)| owned_by(roots, owner))
        .map(|(id, _)| id.clone())
}

pub(crate) fn require_headed(app: &AppHandle, thread_id: &str) {
    app.state::<HeadlessManager>().headed_threads.lock().unwrap().insert(thread_id.to_owned());
}

pub(crate) fn requires_headed(app: &AppHandle, owner: &str) -> bool {
    let mgr = app.state::<HeadlessManager>();
    let headed = mgr.headed_threads.lock().unwrap();
    let threads = mgr.threads.lock().unwrap();
    headed_owner(&headed, &threads, owner)
}

fn headed_owner(headed: &HashSet<String>, threads: &HashMap<String, Vec<String>>, owner: &str) -> bool {
    headed.iter().any(|id| threads.get(id).is_some_and(|roots| owned_by(roots, owner)))
}

#[cfg(test)]
#[test]
fn headed_owner_is_scoped_to_cli_session_and_its_children() {
    let headed = HashSet::from(["cli".into()]);
    let threads = HashMap::from([("cli".into(), vec!["session".into()]), ("chat".into(), vec!["session2".into()])]);
    assert!(headed_owner(&headed, &threads, "session"));
    assert!(headed_owner(&headed, &threads, &format!("session{}child", std::path::MAIN_SEPARATOR)));
    assert!(!headed_owner(&headed, &threads, "session2"));
}

pub(crate) fn claim_tab(app: &AppHandle, owner: &str, tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let (added, evicted) = {
        let mut tabs = mgr.tabs.lock().unwrap();
        if tabs.iter().any(|(t, o)| t == tag && o != owner) {
            return;
        }
        let added = !tabs.iter().any(|(t, _)| t == tag);
        if added {
            tabs.push((tag.to_string(), owner.to_string()));
        }
        let mine: Vec<String> = tabs.iter().filter(|(_, o)| o == owner).map(|(t, _)| t.clone()).collect();
        let extra = mine.len().saturating_sub(TABS_PER_SESSION);
        let evicted: Vec<String> = mine.into_iter().take(extra).collect();
        if !evicted.is_empty() {
            tabs.retain(|(t, _)| !evicted.contains(t));
        }
        (added, evicted)
    };
    if added {
        if let Some(thread_id) = thread_of(&mgr, owner) {
            let _ = app.emit(EV_OPENED, json!({ "threadId": thread_id }));
        }
    }
    if !evicted.is_empty() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(client) = current_client(&app) {
                for tag in evicted {
                    let _ = client.close_tab(&tag).await;
                }
            }
        });
    }
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    mgr.headed_threads.lock().unwrap().remove(thread_id);
    let Some(roots) = mgr.threads.lock().unwrap().remove(thread_id) else { return };
    let closing: Vec<String> = {
        let mut tabs = mgr.tabs.lock().unwrap();
        let mut out = Vec::new();
        tabs.retain(|(tag, owner)| {
            if owned_by(&roots, owner) {
                out.push(tag.clone());
                false
            } else {
                true
            }
        });
        out
    };
    if !closing.is_empty() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(client) = current_client(&app) {
                for tag in closing {
                    let _ = client.close_tab(&tag).await;
                }
            }
        });
    }
}

pub(crate) fn session_tags(app: &AppHandle, thread_id: &str) -> HashSet<String> {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return HashSet::new() };
    let Some(roots) = mgr.threads.lock().unwrap().get(thread_id).cloned() else { return HashSet::new() };
    let tags = mgr
        .tabs
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, owner)| owned_by(&roots, owner))
        .map(|(tag, _)| tag.clone())
        .collect();
    tags
}

pub(crate) async fn dismiss_headless_cursor(app: &AppHandle, tag: Option<&str>) {
    if let Some(client) = current_client(app) {
        client.dismiss_cursor(tag).await;
    }
}

pub(crate) async fn ensure_headless(app: &AppHandle) -> Result<CdpClient, String> {
    touch(app);
    if let Some(c) = current_client(app) {
        maybe_resync_cookies(app, &c).await;
        return Ok(c);
    }
    let mgr = app.state::<HeadlessManager>();
    let _lock = mgr.start.lock().await;
    if let Some(c) = current_client(app) {
        maybe_resync_cookies(app, &c).await;
        return Ok(c);
    }
    if let Some((err, at)) = mgr.failure.lock().unwrap().as_ref() {
        if at.elapsed() < RETRY_AFTER {
            return Err(err.clone());
        }
    }
    // Kill any leftover dead process
    if let Some(mut old) = mgr.child.lock().unwrap().take() {
        let _ = old.kill();
        let _ = old.wait();
    }
    match launch_headless(app, &mgr).await {
        Ok(client) => {
            *mgr.client.lock().unwrap() = Some(client.clone());
            *mgr.failure.lock().unwrap() = None;
            *mgr.last_cookie_sync.lock().unwrap() = None;
            mgr.synced_storage_origins.lock().unwrap().clear();
            // Wait (bounded 2s) for real Chrome login-cookie sync BEFORE returning so the very first
            // navigation already carries up-to-date cookies even when Windows locks Chrome's Cookies DB.
            sync_cookies_bounded(app, &client, Duration::from_secs(2)).await;
            Ok(client)
        }
        Err(err) => {
            stop_headless(app);
            let msg = format!("{err}；可在新会话页关闭「无头浏览器」开关改用真实浏览器");
            *mgr.failure.lock().unwrap() = Some((msg.clone(), Instant::now()));
            Err(msg)
        }
    }
}

async fn maybe_resync_cookies(app: &AppHandle, client: &CdpClient) {
    if !crate::browser::ext_ws::is_connected(app) {
        return;
    }
    let needs_sync = app.try_state::<HeadlessManager>().is_some_and(|mgr| {
        mgr.last_cookie_sync
            .lock()
            .unwrap()
            .is_none_or(|at| at.elapsed() >= COOKIE_RESYNC_AFTER)
    });
    if needs_sync {
        // Run periodic 60s cookie resync asynchronously in background so hot-path tool calls never stall!
        if let Some(mgr) = app.try_state::<HeadlessManager>() {
            *mgr.last_cookie_sync.lock().unwrap() = Some(Instant::now());
        }
        let app = app.clone();
        let client = client.clone();
        tauri::async_runtime::spawn(async move {
            sync_cookies_bounded(&app, &client, Duration::from_secs(3)).await;
        });
    }
}

async fn sync_cookies_bounded(app: &AppHandle, headless: &CdpClient, budget: Duration) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let _guard = mgr.cookie_sync.lock().await;
    let disk_cookies = *mgr.cookies_from_disk.lock().unwrap();
    if !crate::browser::ext_ws::is_connected(app) {
        *mgr.notice.lock().unwrap() = if disk_cookies {
            None
        } else {
            Some("未同步登录态：Chrome 扩展未连接且本机 Cookie 文件被占用；无头浏览器可能未登录".into())
        };
        return;
    }
    let res = match tokio::time::timeout(budget, sync_cookies_from_real(app, headless)).await {
        Ok(r) => r,
        Err(_) => Err("同步真实 Chrome 登录态超时".into()),
    };
    let notice = match res {
        Ok(n) => {
            *mgr.last_cookie_sync.lock().unwrap() = Some(Instant::now());
            if n > 0 {
                eprintln!("[headless] 已从真实 Chrome 同步 {n} 条 Cookie");
            }
            None
        }
        Err(err) => {
            eprintln!("[headless] Cookie 同步失败：{err}");
            if disk_cookies {
                None
            } else {
                Some(format!("未同步登录态：{err}；无头浏览器可能未登录"))
            }
        }
    };
    *mgr.notice.lock().unwrap() = notice;
}

async fn sync_cookies_from_real(app: &AppHandle, headless: &CdpClient) -> Result<usize, String> {
    let cookies = crate::browser::ext_ws::export_cookies(app).await?;
    headless.import_cookies(&cookies).await
}

fn build_origin_storage_preload_script(origin: &str, pairs: &[Vec<String>]) -> Option<String> {
    if pairs.is_empty() {
        return None;
    }
    let origin_json = serde_json::to_string(origin).ok()?;
    let pairs_json = serde_json::to_string(pairs).ok()?;
    Some(format!(
        "(()=>{{try{{if(location.origin!=={origin_json})return;const pairs={pairs_json};for(const p of pairs){{if(Array.isArray(p)&&p.length===2&&typeof p[0]==='string'&&typeof p[1]==='string'){{try{{localStorage.setItem(p[0],p[1]);}}catch{{}}}}}}}}catch{{}}}})();"
    ))
}

async fn prepare_origin_storage_preload_script(app: &AppHandle, href: &str) -> Option<String> {
    if !crate::browser::ext_ws::is_connected(app) {
        return None;
    }
    let parsed = tauri::Url::parse(href).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    if origin.is_empty() || origin == "null" {
        return None;
    }
    let mgr = app.try_state::<HeadlessManager>()?;
    {
        let synced = mgr.synced_storage_origins.lock().unwrap();
        if synced.get(&origin).is_some_and(|at| at.elapsed() < STORAGE_RESYNC_AFTER) {
            return None;
        }
    }
    let pairs = tokio::time::timeout(
        Duration::from_millis(1500),
        crate::browser::ext_ws::export_origin_storage(app, &origin),
    )
    .await
    .ok()?
    .ok()?;
    let script = build_origin_storage_preload_script(&origin, &pairs)?;
    mgr.synced_storage_origins
        .lock()
        .unwrap()
        .insert(origin, Instant::now());
    Some(script)
}

#[cfg(windows)]
fn headless_job_handle() -> Option<isize> {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    struct JobHandle(isize);
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}
    static JOB: OnceLock<Option<JobHandle>> = OnceLock::new();
    JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            return None;
        }
        Some(JobHandle(job as isize))
    })
    .as_ref()
    .map(|h| h.0)
}

#[cfg(windows)]
fn assign_to_headless_job(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    if let Some(job) = headless_job_handle() {
        let handle = child.as_raw_handle();
        unsafe {
            AssignProcessToJobObject(job as _, handle as _);
        }
    }
}

async fn launch_headless(app: &AppHandle, mgr: &HeadlessManager) -> Result<CdpClient, String> {
    let chrome = crate::browser::ext_ws::find_chrome()
        .ok_or("未找到 Google Chrome：无头浏览器需要本机安装 Chrome")?;
    let profile = mgr.profile.clone();
    // Run filesystem profile seeding off the async runtime thread so Tokio workers never block!
    let (copied, cookies_from_disk, warnings) = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
        cleanup_stale_seed_tmp(&profile);
        seed_profile(&profile)
    })
    .await
    .map_err(|e| format!("初始化无头配置目录失败：{e}"))?;
    *mgr.cookies_from_disk.lock().unwrap() = cookies_from_disk;
    for w in &warnings {
        eprintln!("[headless] {w}");
    }
    let mut cmd = Command::new(&chrome);
    cmd.arg("--headless=new")
        .arg(format!("--user-data-dir={}", mgr.profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(format!("--disable-features={HEADLESS_DISABLED_FEATURES}"))
        .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
        .arg("--force-device-scale-factor=1")
        .arg("--remote-debugging-port=0")
        .arg("about:blank");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let child = cmd.spawn().map_err(|e| format!("启动无头 Chrome 失败：{e}"))?;
    #[cfg(windows)]
    assign_to_headless_job(&child);
    *mgr.child.lock().unwrap() = Some(child);

    let started = Instant::now();
    let (port, path) = wait_debug_port(&mgr.profile, started).await?;
    let ws_url = format!("ws://127.0.0.1:{port}{path}");
    let client = CdpClient::connect(&ws_url, Some(app.clone())).await?;
    eprintln!("[headless] 原生 CDP WebSocket 已直连（复制 {copied} 项登录态文件）");
    Ok(client)
}

async fn wait_debug_port(profile: &Path, started: Instant) -> Result<(u16, String), String> {
    let file = profile.join("DevToolsActivePort");
    loop {
        if let Ok(text) = std::fs::read_to_string(&file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port.trim().parse::<u16>() {
                    return Ok((port, path.trim().to_string()));
                }
            }
        }
        if started.elapsed() >= Duration::from_secs(12) {
            return Err("读不到无头 Chrome 的调试端口".into());
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

pub(crate) fn notice(app: &AppHandle) -> Option<String> {
    app.try_state::<HeadlessManager>()
        .and_then(|m| m.notice.lock().unwrap().clone())
}

pub(crate) fn prune_dead_tabs(app: &AppHandle, live_tags: &HashSet<String>) {
    if let Some(mgr) = app.try_state::<HeadlessManager>() {
        mgr.tabs.lock().unwrap().retain(|(tag, _)| live_tags.contains(tag));
    }
}

pub(crate) fn cookie_key(cookie: &Value) -> String {
    format!(
        "{}\u{1}{}\u{1}{}",
        cookie["name"].as_str().unwrap_or_default(),
        cookie["domain"].as_str().unwrap_or_default(),
        cookie["path"].as_str().unwrap_or_default()
    )
}

pub(crate) fn cookie_param(cookie: &Value) -> Option<Value> {
    if cookie.get("partitionKey").is_some_and(|k| !k.is_null()) {
        return None;
    }
    let name = cookie["name"].as_str().filter(|n| !n.is_empty())?;
    let value = cookie["value"].as_str()?;
    let domain = cookie["domain"].as_str().filter(|d| !d.is_empty())?;
    let secure = cookie["secure"] == true;
    let path = cookie["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("/");
    if name.starts_with("__Secure-") && !secure {
        return None;
    }
    if name.starts_with("__Host-") && (!secure || domain.starts_with('.') || path != "/") {
        return None;
    }
    let mut param = json!({
        "name": name, "value": value, "path": path,
        "secure": secure, "httpOnly": cookie["httpOnly"] == true,
    });
    if domain.starts_with('.') {
        param["domain"] = json!(domain);
    } else {
        let scheme = if secure { "https" } else { "http" };
        param["url"] = json!(format!("{scheme}://{domain}{path}"));
    }
    if let Some(ss) = cookie["sameSite"].as_str().filter(|v| matches!(*v, "Strict" | "Lax" | "None")) {
        if ss != "None" || secure {
            param["sameSite"] = json!(ss);
        }
    }
    if let Some(exp) = cookie["expires"].as_f64().filter(|e| *e > 0.0) {
        param["expires"] = json!(exp);
    }
    Some(param)
}

const MAX_SEED_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn cleanup_stale_seed_tmp(profile: &Path) {
    let default_dir = profile.join("Default");
    if let Ok(entries) = std::fs::read_dir(&default_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().contains(".seed-tmp-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn seed_profile(target: &Path) -> (usize, bool, Vec<String>) {
    let Some(source) = chrome_user_data_dir() else {
        return (0, false, vec!["未找到本机 Chrome 用户目录：无头浏览器将不带本机登录态".into()]);
    };
    seed_profile_from(&source, target)
}

fn seed_profile_from(source: &Path, target: &Path) -> (usize, bool, Vec<String>) {
    let mut copied = 0;
    let mut cookies = false;
    let mut warnings = Vec::new();
    // Skip `Default/IndexedDB` (often hundreds of MB to multi-GB on active profiles);
    // Cookies + Local/Session Storage + live origin_storage_export cover auth without multi-second cold start.
    let entries: [&[&str]; 10] = [
        &["Local State"],
        &["Default", "Cookies"],
        &["Default", "Cookies-journal"],
        &["Default", "Cookies-wal"],
        &["Default", "Network", "Cookies"],
        &["Default", "Network", "Cookies-journal"],
        &["Default", "Network", "Cookies-wal"],
        &["Default", "Local Storage"],
        &["Default", "Session Storage"],
        &["Default", "Web Data"],
    ];
    for parts in entries {
        let from = parts.iter().fold(source.to_path_buf(), |p, part| p.join(part));
        if !from.exists() {
            continue;
        }
        let to = parts.iter().fold(target.to_path_buf(), |p, part| p.join(part));
        let label = parts.join("/");
        let (ok, dir_warnings) = copy_path_best_effort(&from, &to, &label);
        warnings.extend(dir_warnings);
        if ok {
            copied += 1;
            if parts.last() == Some(&"Cookies") {
                cookies = true;
            }
        }
    }
    (copied, cookies, warnings)
}

fn copy_dir_best_effort(from: &Path, to: &Path, label: &str, warnings: &mut Vec<String>) -> usize {
    let entries = match std::fs::read_dir(from) {
        Ok(rd) => rd,
        Err(err) => {
            warnings.push(format!("读取 {label} 失败：{err}"));
            return 0;
        }
    };
    if let Err(err) = std::fs::create_dir_all(to) {
        warnings.push(format!("创建 {label} 失败：{err}"));
        return 0;
    }
    let mut copied_files = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                warnings.push(format!("遍历 {label} 失败：{err}"));
                continue;
            }
        };
        let name = entry.file_name();
        if name == "LOCK" {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let child_label = format!("{label}/{}", name.to_string_lossy());
        if src.is_dir() {
            copied_files += copy_dir_best_effort(&src, &dst, &child_label, warnings);
        } else if src.is_file() {
            if src.metadata().is_ok_and(|m| m.len() > MAX_SEED_FILE_BYTES) {
                continue;
            }
            match std::fs::copy(&src, &dst) {
                Ok(_) => copied_files += 1,
                Err(err) => warnings.push(format!("复制 {child_label} 失败：{err}")),
            }
        }
    }
    copied_files
}

fn copy_path_best_effort(from: &Path, to: &Path, label: &str) -> (bool, Vec<String>) {
    let mut warnings = Vec::new();
    if from.is_dir() {
        // Stage directory copies into a clean sibling dir before replacing target so stale
        // LevelDB segments from previous headless runs never mix with fresh MANIFEST/CURRENT.
        let stage = to.with_file_name(format!(
            "{}.seed-tmp-{}",
            to.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&stage);
        let before = warnings.len();
        let copied_files = copy_dir_best_effort(from, &stage, label, &mut warnings);
        if copied_files == 0 {
            let _ = std::fs::remove_dir_all(&stage);
            return (false, warnings);
        }
        if warnings.len() == before {
            // Complete clean snapshot: replace target directory atomically where possible.
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::remove_dir_all(to);
            if std::fs::rename(&stage, to).is_ok() {
                return (true, warnings);
            }
        }
        // Partial copy (some files locked) or rename fallback: merge copied files without wiping existing state.
        let merged = copy_dir_best_effort(&stage, to, label, &mut warnings);
        let _ = std::fs::remove_dir_all(&stage);
        (merged > 0, warnings)
    } else if from.is_file() {
        if let Some(parent) = to.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                warnings.push(format!("创建 {label} 目录失败：{err}"));
                return (false, warnings);
            }
        }
        match std::fs::copy(from, to) {
            Ok(_) => (true, warnings),
            Err(err) => {
                warnings.push(format!("复制 {label} 失败：{err}"));
                (false, warnings)
            }
        }
    } else {
        (false, warnings)
    }
}

fn chrome_user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|b| PathBuf::from(b).join("Google").join("Chrome").join("User Data"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support/Google/Chrome"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/google-chrome"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::annotate::{process_screenshot, SomBox};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn cookie_param_filters_invalid_prefixes_and_samesite() {
        assert!(cookie_param(&json!({
            "name": "__Secure-sid", "value": "1", "domain": "example.com", "path": "/", "secure": false
        })).is_none());
        assert!(cookie_param(&json!({
            "name": "__Host-sid", "value": "1", "domain": ".example.com", "path": "/", "secure": true
        })).is_none());
        assert!(cookie_param(&json!({
            "name": "__Host-sid", "value": "1", "domain": "example.com", "path": "/app", "secure": true
        })).is_none());
        let host_ok = cookie_param(&json!({
            "name": "__Host-sid", "value": "abc", "domain": "example.com", "path": "/", "secure": true
        })).expect("valid __Host- cookie");
        assert_eq!(host_ok["url"], "https://example.com/");
        assert!(host_ok.get("domain").is_none());

        let non_secure_none = cookie_param(&json!({
            "name": "sid", "value": "1", "domain": ".intlgame.com", "path": "/", "secure": false, "sameSite": "None"
        })).expect("non-secure cookie should keep cookie while stripping invalid SameSite=None");
        assert_eq!(non_secure_none["domain"], ".intlgame.com");
        assert!(non_secure_none.get("sameSite").is_none());

        let secure_none = cookie_param(&json!({
            "name": "sid", "value": "1", "domain": ".intlgame.com", "path": "/", "secure": true, "sameSite": "None"
        })).expect("secure SameSite=None cookie");
        assert_eq!(secure_none["sameSite"], "None");
    }

    #[test]
    fn seed_profile_replaces_stale_leveldb_files_and_skips_lock() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("Default/Network")).unwrap();
        std::fs::write(src.path().join("Default/Network/Cookies"), b"fresh-cookies").unwrap();
        std::fs::create_dir_all(src.path().join("Default/Local Storage/leveldb")).unwrap();
        std::fs::write(src.path().join("Default/Local Storage/leveldb/CURRENT"), b"MANIFEST-000002\n").unwrap();
        std::fs::write(src.path().join("Default/Local Storage/leveldb/LOCK"), b"").unwrap();
        std::fs::create_dir_all(src.path().join("Default/IndexedDB/big.indexeddb")).unwrap();
        std::fs::write(src.path().join("Default/IndexedDB/big.indexeddb/0001.ldb"), b"huge").unwrap();

        std::fs::create_dir_all(dst.path().join("Default/Local Storage/leveldb")).unwrap();
        std::fs::write(dst.path().join("Default/Local Storage/leveldb/stale.ldb"), b"old").unwrap();

        let (copied, has_cookies, warnings) = seed_profile_from(src.path(), dst.path());
        assert!(has_cookies);
        assert!(copied >= 2);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert!(dst.path().join("Default/Local Storage/leveldb/CURRENT").exists());
        assert!(!dst.path().join("Default/Local Storage/leveldb/LOCK").exists());
        assert!(!dst.path().join("Default/Local Storage/leveldb/stale.ldb").exists());
        assert!(!dst.path().join("Default/IndexedDB").exists(), "IndexedDB must be skipped to prevent slow cold start");
    }

    #[test]
    fn origin_storage_preload_script_and_disabled_features() {
        assert!(HEADLESS_DISABLED_FEATURES.contains("HttpsUpgrades"));
        assert!(HEADLESS_DISABLED_FEATURES.contains("HttpsFirstBalancedModeAutoEnable"));
        assert!(build_origin_storage_preload_script("http://cp.intlgame.com", &[]).is_none());
        let script = build_origin_storage_preload_script(
            "http://cp.intlgame.com",
            &[vec!["token".into(), "secret".into()]],
        )
        .expect("script");
        assert!(script.contains("http://cp.intlgame.com"));
        assert!(script.contains("localStorage.setItem"));
    }

    #[tokio::test]
    async fn real_headless_chrome_pointer_and_som_roundtrip() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Nova E2E</title>
<style>body{font-family:system-ui,sans-serif;margin:0;padding:28px;background:#f8fafc;color:#0f172a}
.card{background:#fff;border:1px solid #e2e8f0;border-radius:14px;padding:24px;max-width:760px}
.row{display:flex;gap:12px;align-items:center;margin-top:16px}
input{padding:9px 12px;border:1.5px solid #cbd5e1;border-radius:8px;font-size:15px;width:240px}
button{padding:9px 18px;border-radius:8px;border:0;background:#4f46e5;color:#fff;font-weight:600;cursor:pointer}
button.sec{background:#e2e8f0;color:#0f172a}
#log{margin-top:16px;padding:12px;background:#f1f5f9;border-radius:8px;font-family:monospace}
canvas{display:block;margin-top:16px;border:1px solid #cbd5e1;border-radius:8px}</style>
<div class="card"><h1 style="margin:0 0 8px">Nova 虚拟指针 + SoM 实测</h1>
<div class="row"><input id="q" placeholder="搜索项目或订单" value="old value"><button id="go">立即搜索</button><button id="sec" class="sec">高级筛选</button></div>
<div id="log">idle</div><canvas id="cv" width="480" height="140"></canvas></div>
<script>
const log=document.getElementById('log');
document.getElementById('go').onclick=()=>{log.textContent='SUBMIT:'+document.getElementById('q').value};
const c=document.getElementById('cv').getContext('2d');
c.fillStyle='#eef2ff';c.fillRect(0,0,480,140);c.fillStyle='#4f46e5';c.fillRect(160,40,160,56);
c.fillStyle='#fff';c.font='bold 15px sans-serif';c.fillText('Canvas Button',188,74);
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions::default()).await.unwrap();
        assert!(v1.items.len() >= 4, "expected input + buttons + canvas: {:?}", v1.items);
        // Session started operating: virtual cursor must be immediately visible and stay visible (no blinking).
        let cursor_check = "(() => { const h = document.getElementById('__nova-cursor-host'); if (!h) return 'missing'; const cs = getComputedStyle(h); return cs.visibility + '|' + cs.opacity; })()";
        let state_v1 = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_v1["value"], "visible|1", "cursor must appear immediately on first view: {state_v1}");

        let input_id = v1.items.iter().find(|i| i["role"] == "input").unwrap()["id"].as_u64().unwrap() as u32;
        let go_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("立即搜索")).unwrap()["id"].as_u64().unwrap() as u32;

        let act = client
            .act(
                &tab.tag,
                &[
                    Step::Type { text: "Nova V2 指针引擎".into(), id: Some(input_id), x: None, y: None, clear: Some(true), submit: Some(false) },
                    Step::Click { id: Some(go_id), x: None, y: None, button: None, clicks: None },
                ],
                dir.path(),
                Some(&ViewOptions::default()),
            )
            .await
            .unwrap();
        assert!(act.ok, "act failed: {:?}", act.error);
        assert_eq!(act.completed, 2);
        let v2 = act.view.unwrap();
        assert!(v2.text.contains("SUBMIT:Nova V2 指针引擎"), "text={}", v2.text);
        assert!(v2.cursor.is_some(), "virtual cursor position must be reported");
        let state_v2 = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_v2["value"], "visible|1", "cursor must stay continuously visible after act & screenshot: {state_v2}");

        // Navigating during an active session must immediately restore the cursor on the new document.
        client.goto(&tab.tag, &format!("http://127.0.0.1:{port}/?page=2")).await.unwrap();
        let state_nav = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_nav["value"], "visible|1", "cursor must restore automatically after navigation: {state_nav}");

        // Session ends -> cursor fades out and cleanly unmounts with zero DOM residue.
        client.dismiss_cursor(None).await;
        tokio::time::sleep(Duration::from_millis(320)).await;
        let state_end = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_end["value"], "missing", "cursor must unmount cleanly on session end: {state_end}");

        // Render annotated SoM screenshot using annotate.rs
        let boxes: Vec<SomBox> = v2.items.iter().filter_map(|i| {
            let r = i["rect"].as_array()?;
            Some(SomBox { id: i["id"].as_u64()? as u32, rect: [r[0].as_f64()?, r[1].as_f64()?, r[2].as_f64()?, r[3].as_f64()?] })
        }).collect();
        let out_shot = std::env::var_os("NOVA_E2E_SHOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.path().join("annotated"));
        let map = process_screenshot(v2.screenshot_b64.as_deref().unwrap(), (v2.viewport[0], v2.viewport[1]), None, &boxes, true, &out_shot).unwrap();
        assert_eq!(map.pixel_width as f64, v2.viewport[0]);
        assert_eq!(map.pixel_height as f64, v2.viewport[1]);
        assert!(map.path.exists());

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_accuracy_select_sr_only_and_nested_controls() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Accuracy E2E</title>
<style>
body{margin:0;font-family:system-ui,sans-serif;padding:80px 24px 900px}
header{position:fixed;top:0;left:0;right:0;height:60px;background:#0f172a;color:#fff;z-index:50;display:flex;align-items:center;padding:0 20px}
.sr-only{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}
.tag{display:inline-flex;align-items:center;gap:8px;padding:6px 12px;background:#e2e8f0;border-radius:6px;cursor:pointer}
.tag .x{background:#ef4444;color:#fff;border:0;border-radius:4px;cursor:pointer;padding:2px 6px}
</style>
<header>Sticky Header</header>
<div tabindex="0" id="card">
  <div id="inner-btn" style="cursor:pointer;display:inline-block;padding:8px 14px;background:#4f46e5;color:#fff">打开设置</div>
</div>
<label class="sr-wrap" style="display:inline-flex;align-items:center;gap:8px;margin-top:12px;cursor:pointer">
  <input id="agree" type="checkbox" class="sr-only"><span>同意条款</span>
</label>
<div style="margin-top:12px">
  <select id="city"><option value="bj">北京</option><option value="sh">上海</option><option value="sz">深圳</option></select>
</div>
<div style="margin-top:12px">
  <div id="chip" role="button" class="tag"><span>Filter</span><button id="chip-x" class="x">×</button></div>
</div>
<button id="sticky-victim" style="margin-top:20px">底部按钮</button>
<div id="out" style="margin-top:16px"></div>
<script>
const out=document.getElementById('out');
document.getElementById('inner-btn').onclick=()=>out.textContent='CARD_CLICK';
document.getElementById('agree').onchange=e=>out.textContent='AGREE:'+e.target.checked;
document.getElementById('city').onchange=e=>out.textContent='CITY:'+e.target.value;
document.getElementById('chip').onclick=()=>out.textContent='CHIP_BODY';
document.getElementById('chip-x').onclick=e=>{e.stopPropagation();out.textContent='CHIP_X';};
document.getElementById('sticky-victim').onclick=()=>out.textContent='VICTIM';
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let view = client.view(&tab.tag, &ViewOptions::default()).await.unwrap();

        let inner_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("打开设置")).expect("inner button inside tabindex=0")["id"].as_u64().unwrap() as u32;
        let agree_id = view.items.iter().find(|i| i["role"] == "checkbox").expect("sr-only checkbox via label")["id"].as_u64().unwrap() as u32;
        let city_item = view.items.iter().find(|i| i["role"] == "select").expect("select control");
        let city_id = city_item["id"].as_u64().unwrap() as u32;
        assert!(city_item["opts"].as_array().is_some_and(|o| o.iter().any(|v| v == "上海")));
        let chip_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("Filter")).expect("chip")["id"].as_u64().unwrap() as u32;
        let victim_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("底部按钮")).expect("victim")["id"].as_u64().unwrap() as u32;

        // 1. Click inner button inside tabindex=0, toggle sr-only checkbox, select <select> option, and click chip avoiding nested x
        let act1 = client.act(
            &tab.tag,
            &[
                Step::Click { id: Some(inner_id), x: None, y: None, button: None, clicks: None },
                Step::Click { id: Some(agree_id), x: None, y: None, button: None, clicks: None },
                Step::Type { text: "上海".into(), id: Some(city_id), x: None, y: None, clear: None, submit: None },
                Step::Click { id: Some(chip_id), x: None, y: None, button: None, clicks: None },
            ],
            dir.path(),
            Some(&ViewOptions::default()),
        ).await.unwrap();
        assert!(act1.ok, "act1 failed: {:?}", act1.error);
        assert!(act1.view.as_ref().unwrap().text.contains("CHIP_BODY"), "nested × button must be avoided: {}", act1.view.as_ref().unwrap().text);

        // 2. Scroll victim underneath fixed sticky header, then resolve & click it (resolve must auto-scroll it clear of header!)
        client.eval(&tab.tag, "document.getElementById('sticky-victim').scrollIntoView({block:'start'});window.scrollBy(0,-10);", false).await.unwrap();
        let act2 = client.act(
            &tab.tag,
            &[Step::Click { id: Some(victim_id), x: None, y: None, button: None, clicks: None }],
            dir.path(),
            Some(&ViewOptions::default()),
        ).await.unwrap();
        assert!(act2.ok, "act2 failed: {:?}", act2.error);
        assert!(act2.view.as_ref().unwrap().text.contains("VICTIM"), "sticky-header auto-scroll must uncover target: {}", act2.view.as_ref().unwrap().text);

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_dialogs_guardrails_date_and_shadow_upload() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Guardrails E2E</title>
<style>body{margin:0;padding:24px 24px 1200px;font-family:system-ui,sans-serif}</style>
<fieldset disabled><button id="fs-btn">禁区按钮</button></fieldset>
<input id="ro" value="fixed" readonly style="display:block;margin-top:8px">
<input id="dt" type="date" style="display:block;margin-top:8px">
<div id="ce" contenteditable="true" style="margin-top:8px;border:1px solid #ccc;padding:6px;min-height:24px">old rich text</div>
<button id="dlg-btn" style="margin-top:8px">触发确认框</button>
<div id="shadow-host" style="margin-top:8px"></div>
<div id="out" style="margin-top:8px">idle</div>
<script>
const out = document.getElementById('out');
document.getElementById('dlg-btn').onclick = () => {
  const ok = confirm('确认继续吗？');
  out.textContent = 'DLG:' + ok;
};
const host = document.getElementById('shadow-host');
const sr = host.attachShadow({ mode: 'open' });
const fi = document.createElement('input');
fi.type = 'file';
fi.id = 'sh-file';
fi.onchange = () => { out.textContent = 'FILE:' + (fi.files?.[0]?.name || ''); };
sr.appendChild(fi);
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let upload_path = dir.path().join("sample.txt");
        std::fs::write(&upload_path, b"hello upload").unwrap();

        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();

        let fs_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("禁区按钮")).expect("fieldset disabled btn")["id"].as_u64().unwrap() as u32;
        let ro_id = v1.items.iter().find(|i| i["val"].as_str() == Some("fixed")).expect("readonly input")["id"].as_u64().unwrap() as u32;
        let dt_id = v1.items.iter().find(|i| i["role"] == "input" && i["id"].as_u64() != Some(ro_id as u64)).expect("date input")["id"].as_u64().unwrap() as u32;
        let ce_id = v1.items.iter().find(|i| i["val"].as_str().unwrap_or("").contains("old rich")).expect("contenteditable")["id"].as_u64().unwrap() as u32;
        let dlg_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("触发确认框")).expect("dialog btn")["id"].as_u64().unwrap() as u32;

        // 1. fieldset:disabled & readonly must be refused
        let r_fs = client.act(&tab.tag, &[Step::Click { id: Some(fs_id), x: None, y: None, button: None, clicks: None }], dir.path(), None).await.unwrap();
        assert!(!r_fs.ok && r_fs.error.as_deref().unwrap_or("").contains("disabled"), "fieldset disabled refused: {:?}", r_fs.error);

        let r_ro = client.act(&tab.tag, &[Step::Type { text: "hack".into(), id: Some(ro_id), x: None, y: None, clear: Some(true), submit: Some(false) }], dir.path(), None).await.unwrap();
        assert!(!r_ro.ok && r_ro.error.as_deref().unwrap_or("").contains("readonly"), "readonly refused: {:?}", r_ro.error);

        // 2. date input + contenteditable clear & type + Shadow DOM upload without selector!
        let r_form = client.act(
            &tab.tag,
            &[
                Step::Type { text: "2026-06-15".into(), id: Some(dt_id), x: None, y: None, clear: Some(true), submit: Some(false) },
                Step::Type { text: "clean text".into(), id: Some(ce_id), x: None, y: None, clear: Some(true), submit: Some(false) },
                Step::Upload { selector: None, id: None, files: vec!["sample.txt".into()] },
            ],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_form.ok, "form+upload failed: {:?}", r_form.error);
        let v_form = r_form.view.unwrap();
        assert!(v_form.text.contains("FILE:sample.txt"), "shadow upload must fire onchange: {}", v_form.text);
        let dt_val = client.eval(&tab.tag, "document.getElementById('dt').value", false).await.unwrap();
        assert_eq!(dt_val["value"], "2026-06-15");
        let ce_val = client.eval(&tab.tag, "document.getElementById('ce').innerText.trim()", false).await.unwrap();
        assert_eq!(ce_val["value"], "clean text");

        // 3. Stale coordinate guard after scroll
        client.eval(&tab.tag, "window.scrollTo(0, 400)", false).await.unwrap();
        let expect = json!({"url": v1.url, "scrollY": 0.0});
        let r_stale = client.act_with_options(
            &tab.tag,
            &[Step::Click { id: None, x: Some(100.0), y: Some(100.0), button: None, clicks: None }],
            dir.path(),
            None,
            Some(&expect),
            None,
        ).await.unwrap();
        assert!(!r_stale.ok && r_stale.error.as_deref().unwrap_or("").contains("已滚动"), "stale scroll refused: {:?}", r_stale.error);
        client.eval(&tab.tag, "window.scrollTo(0, 0)", false).await.unwrap();

        // 4. Native JS confirm dialog: view reports dialog without hanging, op=dialog accepts it!
        let _ = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let r_open_dlg = client.act(
            &tab.tag,
            &[Step::Click { id: Some(dlg_id), x: None, y: None, button: None, clicks: None }],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_open_dlg.dialog.is_some(), "confirm dialog must be captured without hanging");
        let r_accept = client.act(
            &tab.tag,
            &[Step::Dialog { accept: Some(true), prompt_text: None }],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_accept.ok, "dialog accept failed: {:?}", r_accept.error);
        assert!(r_accept.dialog.is_none());
        assert!(r_accept.view.unwrap().text.contains("DLG:true"));

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }
}
