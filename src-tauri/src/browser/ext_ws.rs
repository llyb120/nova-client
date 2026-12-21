//! Persistent local WebSocket bridge for the Nova Chrome extension (v0.2.24+).
//! Full-duplex WebSocket frames (JSON + optional binary JPEG frames), cooperative cancel
//! propagation, semver upgrade verification, and connection-status event emission.
use crate::browser::protocol::{runtime_hash as proto_runtime_hash, stamped_page_runtime};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot, Notify},
};
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    Message,
};

pub(crate) const EXTENSION_ID: &str = "mdicifjlbgnkkdkcbfdnebeghhlamjbm";
pub(crate) const EV_EXT_STATUS: &str = "browser:ext-status";

const EXTENSION_FILES: [(&str, &str); 5] = [
    ("manifest.json", include_str!("../../../extensions/nova-chrome/manifest.json")),
    ("worker.js", include_str!("../../../extensions/nova-chrome/worker.js")),
    ("popup.html", include_str!("../../../extensions/nova-chrome/popup.html")),
    ("popup.js", include_str!("../../../extensions/nova-chrome/popup.js")),
    ("content.js", include_str!("../../../extensions/nova-chrome/content.js")),
];

const WS_READ_TIMEOUT: Duration = Duration::from_secs(60);
const RECONNECT_GRACE_MAX: Duration = Duration::from_millis(2500);
const NUDGE_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(10);
const RECENT_CONNECT_WINDOW: Duration = Duration::from_secs(90);
const RELOAD_ATTEMPT_COOLDOWN: Duration = Duration::from_secs(120);

pub(crate) fn runtime_hash() -> &'static str {
    proto_runtime_hash()
}

/// Returns `true` strictly when `installed` is older than `target` by dotted semver components.
/// Prevents kicking/reloading newer dev extension builds.
pub(crate) fn version_is_older(installed: Option<&str>, target: Option<&str>) -> bool {
    let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(i) = installed.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u64>().unwrap_or(0))
            .collect()
    };
    let a = parse(i);
    let b = parse(t);
    let len = a.len().max(b.len());
    for idx in 0..len {
        let av = a.get(idx).copied().unwrap_or(0);
        let bv = b.get(idx).copied().unwrap_or(0);
        if av != bv {
            return av < bv;
        }
    }
    false
}

pub(crate) struct WsReply {
    pub value: Value,
    pub binary: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveTabMeta {
    pub window_id: Option<i64>,
    pub focused: Option<bool>,
    pub title: String,
    pub url: String,
    pub controllable: bool,
}

struct WsClient {
    conn_id: u64,
    tx: mpsc::UnboundedSender<String>,
    browser: &'static str,
    exe_stem: &'static str,
    connected_at: Instant,
    active_tabs: Option<Vec<ActiveTabMeta>>,
}

pub(crate) struct ExtBridge {
    start: tokio::sync::Mutex<()>,
    port: Mutex<Option<u16>>,
    next_conn_id: AtomicU64,
    clients: Mutex<HashMap<String, WsClient>>,
    primary: Mutex<Option<String>>,
    pending: Mutex<HashMap<String, (u64, oneshot::Sender<Result<WsReply, String>>)>>,
    reload_attempts: Mutex<HashMap<String, (String, String, Instant)>>,
    connect_notify: Notify,
    last_connected_at: Mutex<Option<Instant>>,
    last_failed_grace: Mutex<Option<(Instant, Option<u16>)>>,
    last_unsupported_sibling: Arc<Mutex<Option<u16>>>,
    prefer_headless: AtomicBool,
    session_headless: Mutex<HashMap<String, (bool, Instant)>>,
    app: OnceLock<AppHandle>,
}

impl ExtBridge {
    fn new() -> Self {
        Self {
            start: tokio::sync::Mutex::new(()),
            port: Mutex::new(None),
            next_conn_id: AtomicU64::new(1),
            clients: Mutex::new(HashMap::new()),
            primary: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            reload_attempts: Mutex::new(HashMap::new()),
            connect_notify: Notify::new(),
            last_connected_at: Mutex::new(None),
            last_failed_grace: Mutex::new(None),
            last_unsupported_sibling: Arc::new(Mutex::new(None)),
            prefer_headless: AtomicBool::new(false),
            session_headless: Mutex::new(HashMap::new()),
            app: OnceLock::new(),
        }
    }

    /// Guards `reload_ext` with a `120s` cooldown per `(client_id, from_ver, target_ver)` so an
    /// unpacked extension loaded from a custom directory (whose disk files stay at `from_ver`)
    /// never enters an infinite `320ms` reload loop. Clears state when `!version_is_older`.
    pub(crate) fn should_attempt_reload_at(
        &self,
        client_id: &str,
        from_ver: Option<&str>,
        target_ver: Option<&str>,
        now: Instant,
    ) -> bool {
        if !version_is_older(from_ver, target_ver) {
            self.reload_attempts.lock().unwrap().remove(client_id);
            return false;
        }
        let from_str = from_ver.map(str::trim).unwrap_or_default().to_string();
        let target_str = target_ver.map(str::trim).unwrap_or_default().to_string();
        let mut attempts = self.reload_attempts.lock().unwrap();
        attempts.retain(|_, (_, _, at)| now.saturating_duration_since(*at) < RELOAD_ATTEMPT_COOLDOWN);
        if let Some((prev_from, prev_to, prev_at)) = attempts.get(client_id) {
            if *prev_from == from_str
                && *prev_to == target_str
                && now.saturating_duration_since(*prev_at) < RELOAD_ATTEMPT_COOLDOWN
            {
                return false;
            }
        }
        attempts.insert(client_id.to_string(), (from_str, target_str, now));
        true
    }

    pub(crate) fn broadcast_discover(&self, port: u16) -> usize {
        let payload = json!({ "type": "discover", "port": port }).to_string();
        let senders: Vec<mpsc::UnboundedSender<String>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.tx.clone())
            .collect();
        let mut sent = 0usize;
        for tx in senders {
            if tx.send(payload.clone()).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    pub(crate) fn had_recent_connection(&self) -> bool {
        self.last_connected_at
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() <= RECENT_CONNECT_WINDOW)
    }

    pub(crate) fn clear_failed_grace(&self) {
        *self.last_failed_grace.lock().unwrap() = None;
        *self.last_unsupported_sibling.lock().unwrap() = None;
    }

    pub(crate) fn active_failed_grace_at(&self, now: Instant) -> Option<Option<u16>> {
        let mut slot = self.last_failed_grace.lock().unwrap();
        let (at, port) = (*slot)?;
        if now.saturating_duration_since(at) < NUDGE_NEGATIVE_CACHE_TTL {
            Some(port)
        } else {
            *slot = None;
            None
        }
    }

    pub(crate) fn cached_unsupported_sibling_port(&self) -> Option<u16> {
        (*self.last_unsupported_sibling.lock().unwrap())
            .or_else(|| self.active_failed_grace_at(Instant::now()).flatten())
    }

    /// Waits up to `max_wait` (woken immediately when a Chrome extension WS connects, or aborted
    /// immediately on `cancelled`/`cancel_notify`) ONLY when `should_wait` is true (e.g. extension
    /// recently disconnected during reload or a Chromium browser is running). Returns `None`
    /// instantaneously when `!should_wait` so disconnected/offline paths never block.
    ///
    /// When a grace wait times out without any client connecting, caches the failure (along with
    /// any active sibling listener that returned non-2xx to `POST /nudge`) for `10s` so back-to-back
    /// calls skip repeating the `2.5s` sleep while still firing a non-blocking sibling nudge.
    pub(crate) async fn wait_for_primary_client(
        &self,
        max_wait: Duration,
        should_wait: bool,
        cancelled: Option<&AtomicBool>,
        cancel_notify: Option<&Notify>,
    ) -> Option<(String, u64, &'static str, mpsc::UnboundedSender<String>)> {
        if let Some(c) = self.primary_client() {
            self.clear_failed_grace();
            return Some(c);
        }
        if !should_wait || max_wait.is_zero() {
            return None;
        }
        if let Some(p) = *self.port.lock().unwrap() {
            spawn_sibling_nudge_into(p, self.last_unsupported_sibling.clone());
        }
        if !self.had_recent_connection() && self.active_failed_grace_at(Instant::now()).is_some() {
            return None;
        }
        let deadline = tokio::time::Instant::now() + max_wait;
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                if let Some(c) = self.primary_client() {
                    self.clear_failed_grace();
                    return Some(c);
                }
                let unsupported = *self.last_unsupported_sibling.lock().unwrap();
                *self.last_failed_grace.lock().unwrap() = Some((Instant::now(), unsupported));
                return None;
            }
            let connected_fut = self.connect_notify.notified();
            tokio::pin!(connected_fut);
            connected_fut.as_mut().enable();
            if let Some(c) = self.primary_client() {
                self.clear_failed_grace();
                return Some(c);
            }
            let slice = if cancelled.is_some() && cancel_notify.is_none() {
                remaining.min(Duration::from_millis(25))
            } else {
                remaining
            };
            if let Some(cn) = cancel_notify {
                let cancelled_fut = cn.notified();
                tokio::select! {
                    _ = &mut connected_fut => {},
                    _ = cancelled_fut => {},
                    _ = tokio::time::sleep(slice) => {},
                }
            } else {
                tokio::select! {
                    _ = &mut connected_fut => {},
                    _ = tokio::time::sleep(slice) => {},
                }
            }
        }
    }

    fn emit_status_change(&self) {
        let Some(app) = self.app.get() else { return };
        let browsers: Vec<String> = self.live_clients().into_iter().map(|(_, b)| b.to_string()).collect();
        let connected = !browsers.is_empty();
        let primary = self.primary_client().map(|(_, _, b, _)| b);
        let mut payload = json!({
            "connected": connected,
            "browser": primary,
            "browsers": browsers,
            "extensionId": EXTENSION_ID,
            "bundledVersion": bundled_version(),
        });
        if !connected {
            payload["installedVersion"] = Value::Null;
            payload["incognitoAllowed"] = Value::Null;
            payload["outdated"] = json!(false);
        }
        let _ = app.emit(EV_EXT_STATUS, payload);
    }

    fn live_clients(&self) -> Vec<(String, &'static str)> {
        let clients = self.clients.lock().unwrap();
        let mut out: Vec<_> = clients.iter().map(|(id, c)| (id.clone(), c.browser)).collect();
        out.sort();
        out
    }

    pub(crate) fn is_browser_exe_connected(&self, exe_stem: &str) -> bool {
        let stem = normalize_exe_stem(exe_stem);
        if stem.is_empty() || stem == "firefox" {
            return false;
        }
        let clients = self.clients.lock().unwrap();
        clients.values().any(|c| c.exe_stem == stem)
    }

    pub(crate) fn update_client_active_tabs(&self, client_id: &str, conn_id: u64, raw: Option<&Value>) {
        let Some(parsed) = parse_active_tabs(raw) else {
            return;
        };
        let mut clients = self.clients.lock().unwrap();
        if let Some(c) = clients.get_mut(client_id).filter(|c| c.conn_id == conn_id) {
            c.active_tabs = Some(parsed);
        }
    }

    pub(crate) fn is_browser_window_controllable(&self, exe_stem: &str, window_title: &str) -> Option<bool> {
        let stem = normalize_exe_stem(exe_stem);
        if stem.is_empty() || stem == "firefox" {
            return Some(false);
        }
        let tabs: Vec<ActiveTabMeta> = {
            let clients = self.clients.lock().unwrap();
            let mut matched_exe = false;
            let mut has_any_meta = false;
            let mut collected = Vec::new();
            for c in clients.values().filter(|c| c.exe_stem == stem) {
                matched_exe = true;
                if let Some(ref list) = c.active_tabs {
                    has_any_meta = true;
                    collected.extend(list.iter().cloned());
                }
            }
            if !matched_exe {
                return Some(false);
            }
            if !has_any_meta {
                return None;
            }
            collected
        };
        match_active_tab_controllable(&tabs, window_title)
    }

    fn update_client_user_agent(&self, client_id: &str, conn_id: u64, ua: Option<&str>) -> &'static str {
        let Some(ua_str) = ua.map(str::trim).filter(|s| !s.is_empty()) else {
            let clients = self.clients.lock().unwrap();
            return clients
                .get(client_id)
                .filter(|c| c.conn_id == conn_id)
                .map(|c| c.browser)
                .unwrap_or("Google Chrome");
        };
        let new_stem = browser_exe_stem_from_ua(ua_str);
        let new_browser = browser_name(ua_str);
        let mut changed = false;
        {
            let mut clients = self.clients.lock().unwrap();
            if let Some(c) = clients.get_mut(client_id).filter(|c| c.conn_id == conn_id) {
                if c.exe_stem != new_stem || c.browser != new_browser {
                    c.exe_stem = new_stem;
                    c.browser = new_browser;
                    changed = true;
                }
            }
        }
        if changed {
            self.emit_status_change();
        }
        new_browser
    }

    fn primary_client(&self) -> Option<(String, u64, &'static str, mpsc::UnboundedSender<String>)> {
        let clients = self.clients.lock().unwrap();
        if clients.is_empty() {
            return None;
        }
        let mut primary = self.primary.lock().unwrap();
        let chrome = clients.iter().find(|(_, c)| c.exe_stem == "chrome");
        let chosen_id = match primary.as_ref().and_then(|id| clients.get(id).map(|c| (id, c))) {
            Some((id, c)) if c.exe_stem == "chrome" || chrome.is_none() => id.clone(),
            _ => chrome
                .or_else(|| clients.iter().min_by_key(|(_, c)| c.connected_at))
                .map(|(id, _)| id.clone())?,
        };
        *primary = Some(chosen_id.clone());
        let c = clients.get(&chosen_id)?;
        Some((chosen_id, c.conn_id, c.browser, c.tx.clone()))
    }

    fn ordered_clients(&self) -> Vec<(String, u64, &'static str, mpsc::UnboundedSender<String>)> {
        let primary = self.primary_client();
        let primary_id = primary.as_ref().map(|(id, _, _, _)| id.clone());
        let mut out = Vec::new();
        if let Some(p) = primary {
            out.push(p);
        }
        let clients = self.clients.lock().unwrap();
        let mut rest: Vec<_> = clients
            .iter()
            .filter(|(id, _)| primary_id.as_deref() != Some(id.as_str()))
            .map(|(id, c)| (id.clone(), c.conn_id, c.browser, c.tx.clone(), c.connected_at))
            .collect();
        rest.sort_by_key(|(_, _, _, _, at)| *at);
        for (id, conn_id, browser, tx, _) in rest {
            out.push((id, conn_id, browser, tx));
        }
        out
    }

    fn session_prefer(&self, owner: &str) -> bool {
        let global = self.prefer_headless.load(Ordering::Relaxed);
        let mut sessions = self.session_headless.lock().unwrap();
        if let Some(entry) = sessions.get_mut(owner) {
            entry.1 = Instant::now();
            return entry.0;
        }
        if sessions.len() >= 1024 {
            let mut order: Vec<(String, Instant)> = sessions.iter().map(|(k, (_, at))| (k.clone(), *at)).collect();
            order.sort_by_key(|(_, at)| *at);
            for (k, _) in order.into_iter().take(512) {
                sessions.remove(&k);
            }
        }
        sessions.insert(owner.to_string(), (global, Instant::now()));
        global
    }

    fn disconnect_client(&self, client_id: &str, conn_id: u64) {
        let mut removed = false;
        {
            let mut clients = self.clients.lock().unwrap();
            if clients.get(client_id).is_some_and(|c| c.conn_id == conn_id) {
                clients.remove(client_id);
                removed = true;
            }
        }
        let stale: Vec<oneshot::Sender<Result<WsReply, String>>> = {
            let mut pending = self.pending.lock().unwrap();
            let ids: Vec<String> = pending
                .iter()
                .filter_map(|(req_id, (cid, _))| (*cid == conn_id).then(|| req_id.clone()))
                .collect();
            ids.into_iter()
                .filter_map(|req_id| pending.remove(&req_id).map(|(_, tx)| tx))
                .collect()
        };
        for tx in stale {
            let _ = tx.send(Err("Chrome 扩展连接已断开".into()));
        }
        if removed {
            *self.last_connected_at.lock().unwrap() = Some(Instant::now());
            *self.last_failed_grace.lock().unwrap() = None;
            self.emit_status_change();
        }
    }

    async fn call_client_reply(
        &self,
        conn_id: u64,
        tx: &mpsc::UnboundedSender<String>,
        op: &str,
        args: Value,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
        cancel_notify: Option<&Notify>,
    ) -> Result<WsReply, String> {
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("操作已取消".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (reply_tx, mut reply_rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), (conn_id, reply_tx));
        let payload = json!({ "type": "cmd", "id": id, "op": op, "args": args });
        if tx.send(payload.to_string()).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err("Chrome 扩展连接已断开".into());
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                self.pending.lock().unwrap().remove(&id);
                // Actively propagate cancel frame to the Chrome extension so doAct/wait stops immediately!
                let _ = tx.send(json!({ "type": "cancel", "id": id }).to_string());
                return Err("操作已取消".into());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                self.pending.lock().unwrap().remove(&id);
                let _ = tx.send(json!({ "type": "cancel", "id": id }).to_string());
                return Err(format!("Chrome 扩展执行 {op} 超时；请先查看页面状态，不要盲目重放"));
            }
            if let Some(notify) = cancel_notify {
                let notified = notify.notified();
                tokio::select! {
                    res = &mut reply_rx => {
                        return match res {
                            Ok(r) => r,
                            Err(_) => Err("Chrome 扩展连接中断".into()),
                        };
                    }
                    _ = notified => continue,
                    _ = tokio::time::sleep(remaining) => continue,
                }
            } else {
                let slice = if cancelled.is_some() {
                    remaining.min(Duration::from_millis(25))
                } else {
                    remaining
                };
                match tokio::time::timeout(slice, &mut reply_rx).await {
                    Ok(Ok(res)) => return res,
                    Ok(Err(_)) => return Err("Chrome 扩展连接中断".into()),
                    Err(_) => continue,
                }
            }
        }
    }

    async fn call_client(
        &self,
        conn_id: u64,
        tx: &mpsc::UnboundedSender<String>,
        op: &str,
        args: Value,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        self.call_client_reply(conn_id, tx, op, args, timeout, cancelled, None)
            .await
            .map(|r| r.value)
    }
}

pub(crate) fn timeout_for_request(op: &str, args: &Value) -> Duration {
    match op {
        "act" => {
            let extra_ms: u64 = args["steps"]
                .as_array()
                .map(|steps| {
                    steps
                        .iter()
                        .map(|s| match s["op"].as_str() {
                            Some("wait") => s["ms"].as_u64().unwrap_or(250).min(10_000),
                            Some("wait_until") => s["timeoutMs"].as_u64().unwrap_or(10_000).min(60_000),
                            Some("collect_list") => 45_000,
                            _ => 0,
                        })
                        .sum()
                })
                .unwrap_or(0)
                .min(120_000);
            Duration::from_secs(25) + Duration::from_millis(extra_ms)
        }
        "view" | "open" | "goto" | "reload" | "cookies_import" => Duration::from_secs(25),
        "eval" if args["withView"] == true => Duration::from_secs(15),
        _ => Duration::from_secs(10),
    }
}

static GLOBAL_BRIDGE: OnceLock<std::sync::Weak<ExtBridge>> = OnceLock::new();

pub(crate) fn init(app: &AppHandle) {
    let bridge = Arc::new(ExtBridge::new());
    let _ = bridge.app.set(app.clone());
    let _ = GLOBAL_BRIDGE.set(Arc::downgrade(&bridge));
    app.manage(bridge);
    if let Err(err) = release_extension(app) {
        eprintln!("Browser extension release: {err}");
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = ensure_listening(&app).await {
            eprintln!("Browser WS bridge: {err}");
        }
    });
}

fn bridge(app: &AppHandle) -> Arc<ExtBridge> {
    app.state::<Arc<ExtBridge>>().inner().clone()
}

pub(crate) fn set_prefer_headless(app: &AppHandle, enabled: bool) {
    let b = bridge(app);
    b.prefer_headless.store(enabled, Ordering::Relaxed);
    b.session_headless.lock().unwrap().clear();
}

pub(crate) fn prefers_headless(app: &AppHandle) -> bool {
    bridge(app).prefer_headless.load(Ordering::Relaxed)
}

pub(crate) fn prefers_headless_for(app: &AppHandle, owner: &str) -> bool {
    prefers_headless(app) && bridge(app).session_prefer(owner)
}

pub(crate) fn is_connected(app: &AppHandle) -> bool {
    bridge(app).primary_client().is_some()
}

/// Lock-light global check for whether any browser extension client is connected.
#[allow(dead_code)]
pub(crate) fn is_any_connected() -> bool {
    #[cfg(test)]
    if let Some(override_bridge) = TEST_BRIDGE.with(|slot| slot.borrow().clone()) {
        return override_bridge.primary_client().is_some();
    }
    GLOBAL_BRIDGE
        .get()
        .and_then(std::sync::Weak::upgrade)
        .is_some_and(|b| b.primary_client().is_some())
}

#[cfg(test)]
std::thread_local! {
    static TEST_BRIDGE: std::cell::RefCell<Option<Arc<ExtBridge>>> = const { std::cell::RefCell::new(None) };
}

/// Lock-light per-browser-executable connection check (`exe_stem` normalized lowercase without `.exe`).
/// Returns `true` ONLY when an active connected Nova extension client matches `exe_stem`
/// (e.g. `false` for `"msedge"`/`"brave"`/`"firefox"` when only `"chrome"` is connected;
/// `"firefox"` is always `false`).
pub fn is_browser_exe_connected(exe_stem: &str) -> bool {
    let stem = normalize_exe_stem(exe_stem);
    if stem.is_empty() || stem == "firefox" {
        return false;
    }
    #[cfg(test)]
    if let Some(override_bridge) = TEST_BRIDGE.with(|slot| slot.borrow().clone()) {
        return override_bridge.is_browser_exe_connected(&stem);
    }
    GLOBAL_BRIDGE
        .get()
        .and_then(std::sync::Weak::upgrade)
        .is_some_and(|b| b.is_browser_exe_connected(&stem))
}

/// Live active-tab controllability check for a browser window (`exe_stem` + Win32 `window_title` or URL).
/// - Returns `Some(false)` when `exe_stem` is NOT connected via `ext_ws` (or is `"firefox"` / non-browser).
/// - Returns `Some(tab.controllable)` when connected and `activeTabs` has a matching window/focused tab entry
///   (`false` for ANY `chrome://`, `edge://`, `about:`, `view-source:`, `chrome-extension://`,
///   Chrome/Edge Web Store, PDF viewer, etc. in ANY OS language).
/// - Returns `None` only when connected and live tab metadata hasn't arrived yet (or hasn't caught up to a brand-new window title), allowing clean caller fallback.
pub fn is_browser_window_controllable(exe_stem: &str, window_title: &str) -> Option<bool> {
    let stem = normalize_exe_stem(exe_stem);
    if stem.is_empty() || stem == "firefox" {
        return Some(false);
    }
    #[cfg(test)]
    if let Some(override_bridge) = TEST_BRIDGE.with(|slot| slot.borrow().clone()) {
        return override_bridge.is_browser_window_controllable(&stem, window_title);
    }
    let Some(bridge) = GLOBAL_BRIDGE.get().and_then(std::sync::Weak::upgrade) else {
        return Some(false);
    };
    bridge.is_browser_window_controllable(&stem, window_title)
}

pub(crate) fn primary_browser(app: &AppHandle) -> Option<&'static str> {
    bridge(app).primary_client().map(|(_, _, b, _)| b)
}

pub(crate) fn live_browsers(app: &AppHandle) -> Vec<String> {
    bridge(app).live_clients().into_iter().map(|(_, b)| b.to_string()).collect()
}

/// Broadcast a rich `browser:ext-status` payload (including version/incognito/outdated) to the frontend.
pub(crate) fn emit_rich_status(app: &AppHandle, summary: &Value) {
    let browsers = live_browsers(app);
    let primary = primary_browser(app);
    let payload = json!({
        "connected": summary["connected"].as_bool().unwrap_or(!browsers.is_empty()),
        "browser": primary,
        "browsers": browsers,
        "incognitoAllowed": summary.get("incognitoAllowed").cloned().unwrap_or(Value::Null),
        "installedVersion": summary.get("installedVersion").cloned().unwrap_or(Value::Null),
        "bundledVersion": summary.get("bundledVersion").cloned().unwrap_or_else(|| json!(bundled_version())),
        "outdated": summary["outdated"].as_bool().unwrap_or(false),
        "extensionId": EXTENSION_ID,
    });
    let _ = app.emit(EV_EXT_STATUS, payload);
}

pub(crate) async fn request(app: &AppHandle, op: &str, args: Value) -> Result<Value, String> {
    request_cancellable(app, op, args, None).await
}

pub(crate) async fn request_cancellable(
    app: &AppHandle,
    op: &str,
    args: Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    request_with_binary_cancellable(app, op, args, cancelled)
        .await
        .map(|(v, _)| v)
}

/// Sends a command to the primary Real Chrome extension and returns `(json_result, optional_binary_jpeg)`.
pub(crate) async fn request_with_binary_cancellable(
    app: &AppHandle,
    op: &str,
    args: Value,
    cancelled: Option<&AtomicBool>,
) -> Result<(Value, Option<Vec<u8>>), String> {
    request_with_binary_notified(app, op, args, cancelled, None).await
}

#[cfg(windows)]
fn is_chromium_browser_running() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32First, Process32Next, PROCESSENTRY32, TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32>() as u32;
        let mut found = false;
        if Process32First(snapshot, &mut entry) != 0 {
            loop {
                let raw = &entry.szExeFile;
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                let name: String = raw[..end]
                    .iter()
                    .map(|&b| (b as u8 as char).to_ascii_lowercase())
                    .collect();
                if matches!(
                    name.as_str(),
                    "chrome.exe"
                        | "msedge.exe"
                        | "chromium.exe"
                        | "brave.exe"
                        | "vivaldi.exe"
                        | "opera.exe"
                        | "arc.exe"
                        | "chrome_beta.exe"
                        | "chrome_dev.exe"
                        | "chrome_canary.exe"
                ) {
                    found = true;
                    break;
                }
                if Process32Next(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(not(windows))]
fn is_chromium_browser_running() -> bool {
    false
}

pub(crate) fn listen_port(app: &AppHandle) -> Option<u16> {
    *bridge(app).port.lock().unwrap()
}

pub(crate) fn is_chromium_running() -> bool {
    is_chromium_browser_running()
}

#[cfg(test)]
pub(crate) fn disconnected_extension_error(listen_port: Option<u16>, chromium_running: bool) -> String {
    disconnected_extension_error_with_sibling(listen_port, chromium_running, None)
}

pub(crate) fn disconnected_extension_error_with_sibling(
    listen_port: Option<u16>,
    chromium_running: bool,
    unsupported_sibling_port: Option<u16>,
) -> String {
    if chromium_running {
        if let Some(bad_port) = unsupported_sibling_port {
            if let Some(port) = listen_port {
                let role = if port == 47653 { "端口" } else { "备用端口" };
                return format!(
                    "Chrome 扩展未连接（当前 Nova 实例监听{role} 127.0.0.1:{port}，端口 127.0.0.1:{bad_port} 未响应 /nudge，可能是旧版 Nova 实例正占用扩展连接；请关闭或升级旧版 Nova，或在 chrome://extensions 中刷新「Nova Chrome」扩展，或开启「无头浏览器」开关）"
                );
            }
            return format!(
                "Chrome 扩展未连接（端口 127.0.0.1:{bad_port} 未响应 /nudge，可能是旧版 Nova 实例正占用扩展连接；请关闭或升级旧版 Nova，或在 Chrome 中加载/刷新 Nova Chrome 扩展，或开启「无头浏览器」开关）"
            );
        }
        if listen_port != Some(47653) {
            if let Some(port) = listen_port {
                return format!(
                    "Chrome 扩展未连接（当前 Nova 实例监听备用端口 127.0.0.1:{port}，主端口 47653 可能被另一 Nova 实例占用；若浏览器已安装旧版扩展，请在 chrome://extensions 中刷新「Nova Chrome」扩展以自动连接多实例，或开启「无头浏览器」开关）"
                );
            }
            return "Chrome 扩展未连接（本地桥接端口 47653–47662 未就绪；请在 Chrome 中加载/刷新 Nova Chrome 扩展，或开启「无头浏览器」开关）".into();
        }
    }
    "Chrome 扩展未连接；请在 Chrome 中加载 Nova Chrome 扩展，或开启「无头浏览器」开关".into()
}

/// Event-driven cancellable variant using `Notify` (`<1ms` abort wakeup, zero polling timers).
pub(crate) async fn request_with_binary_notified(
    app: &AppHandle,
    op: &str,
    args: Value,
    cancelled: Option<&AtomicBool>,
    cancel_notify: Option<&Notify>,
) -> Result<(Value, Option<Vec<u8>>), String> {
    let _ = ensure_listening(app).await;
    let state = bridge(app);
    let (_, conn_id, _, tx) = match state.primary_client() {
        Some(c) => c,
        None => {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("操作已取消".into());
            }
            let chromium_running = is_chromium_browser_running();
            let should_wait = state.had_recent_connection() || chromium_running;
            match state
                .wait_for_primary_client(RECONNECT_GRACE_MAX, should_wait, cancelled, cancel_notify)
                .await
            {
                Some(c) => c,
                None => {
                    if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err("操作已取消".into());
                    }
                    let cur_port = *state.port.lock().unwrap();
                    let unsupported_port = state.cached_unsupported_sibling_port();
                    return Err(disconnected_extension_error_with_sibling(cur_port, chromium_running, unsupported_port));
                }
            }
        }
    };
    let timeout = timeout_for_request(op, &args);
    let reply = state.call_client_reply(conn_id, &tx, op, args, timeout, cancelled, cancel_notify).await?;
    Ok((reply.value, reply.binary))
}

pub(crate) struct OriginStorageSnapshot {
    pub(crate) local: Vec<Vec<String>>,
    pub(crate) session: Vec<Vec<String>>,
}

fn parse_storage_pairs(val: &Value) -> Vec<Vec<String>> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let pair = item.as_array()?;
                    if pair.len() != 2 {
                        return None;
                    }
                    Some(vec![
                        pair[0].as_str()?.to_string(),
                        pair[1].as_str()?.to_string(),
                    ])
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn export_cookies(app: &AppHandle) -> Result<Vec<Value>, String> {
    let state = bridge(app);
    let clients = state.ordered_clients();
    if clients.is_empty() {
        let res = request(app, "cookies_export", json!({})).await?;
        return Ok(res["cookies"].as_array().cloned().unwrap_or_default());
    }
    if clients.len() == 1 {
        let (_, conn_id, _, tx) = &clients[0];
        let res = state
            .call_client(*conn_id, tx, "cookies_export", json!({}), Duration::from_secs(10), None)
            .await?;
        return Ok(res["cookies"].as_array().cloned().unwrap_or_default());
    }
    let futs = clients.iter().map(|(_, conn_id, _, tx)| {
        let st = state.clone();
        let conn_id = *conn_id;
        let tx = tx.clone();
        async move {
            st.call_client(conn_id, &tx, "cookies_export", json!({}), Duration::from_secs(10), None)
                .await
        }
    });
    let results = futures_util::future::join_all(futs).await;
    let mut merged = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut any_ok = false;
    let mut last_err: Option<String> = None;
    for res in results {
        match res {
            Ok(val) => {
                any_ok = true;
                if let Some(arr) = val["cookies"].as_array() {
                    for cookie in arr {
                        let key = crate::browser::cdp_direct::cookie_key(cookie);
                        if seen.insert(key) {
                            merged.push(cookie.clone());
                        }
                    }
                }
            }
            Err(err) => last_err = Some(err),
        }
    }
    if any_ok {
        Ok(merged)
    } else {
        Err(last_err.unwrap_or_else(|| "导出真实浏览器 Cookie 失败".into()))
    }
}

pub(crate) async fn export_origin_storage_snapshot(
    app: &AppHandle,
    origin: &str,
) -> Result<OriginStorageSnapshot, String> {
    let state = bridge(app);
    let clients = state.ordered_clients();
    let args = json!({ "origin": origin });
    if clients.is_empty() {
        let res = request(app, "origin_storage_export", args).await?;
        return Ok(OriginStorageSnapshot {
            local: parse_storage_pairs(&res["pairs"]),
            session: parse_storage_pairs(&res["sessionPairs"]),
        });
    }
    let mut any_ok = false;
    let mut last_err: Option<String> = None;
    for (_, conn_id, _, tx) in clients {
        match state
            .call_client(conn_id, &tx, "origin_storage_export", args.clone(), Duration::from_secs(2), None)
            .await
        {
            Ok(res) => {
                any_ok = true;
                let local = parse_storage_pairs(&res["pairs"]);
                let session = parse_storage_pairs(&res["sessionPairs"]);
                if !local.is_empty() || !session.is_empty() {
                    return Ok(OriginStorageSnapshot { local, session });
                }
            }
            Err(err) => last_err = Some(err),
        }
    }
    if any_ok {
        Ok(OriginStorageSnapshot {
            local: Vec::new(),
            session: Vec::new(),
        })
    } else {
        Err(last_err.unwrap_or_else(|| "导出真实浏览器站点存储失败".into()))
    }
}

pub(crate) async fn import_cookies(app: &AppHandle, cookies: &[Value]) -> Result<usize, String> {
    if cookies.is_empty() {
        return Ok(0);
    }
    let existing = export_cookies(app).await.unwrap_or_default();
    let same: HashMap<String, String> = existing
        .iter()
        .map(|c| (crate::browser::cdp_direct::cookie_key(c), c["value"].as_str().unwrap_or_default().to_string()))
        .collect();
    let filtered: Vec<Value> = cookies
        .iter()
        .filter(|c| same.get(&crate::browser::cdp_direct::cookie_key(c)).map(String::as_str) != Some(c["value"].as_str().unwrap_or_default()))
        .filter_map(crate::browser::cdp_direct::cookie_param)
        .collect();
    if filtered.is_empty() {
        return Ok(0);
    }
    let res = request(app, "cookies_import", json!({ "cookies": filtered })).await?;
    Ok(res["count"].as_u64().unwrap_or(filtered.len() as u64) as usize)
}

pub(crate) async fn extension_statuses(app: &AppHandle) -> Vec<Value> {
    let state = bridge(app);
    let list: Vec<(String, u64, &'static str, mpsc::UnboundedSender<String>)> = {
        state
            .clients
            .lock()
            .unwrap()
            .iter()
            .map(|(id, c)| (id.clone(), c.conn_id, c.browser, c.tx.clone()))
            .collect()
    };
    let mut out = Vec::new();
    for (id, conn_id, _browser, tx) in list {
        let status = state
            .call_client(conn_id, &tx, "status", json!({}), Duration::from_secs(3), None)
            .await
            .unwrap_or(Value::Null);
        let browser = state.update_client_user_agent(&id, conn_id, status["userAgent"].as_str());
        state.update_client_active_tabs(&id, conn_id, status.get("activeTabs"));
        out.push(json!({
            "clientId": id,
            "browser": browser,
            "version": status["version"],
            "incognitoAllowed": status["incognitoAllowed"] == true,
        }));
    }
    out
}

/// Fetches status once per connected extension, reloads strictly older versions (`semver <`),
/// waits event-driven for reconnect, and only reports `upgraded` when post-reload version verified.
pub(crate) async fn upgrade_and_collect_statuses(app: &AppHandle) -> (Vec<Value>, Vec<Value>) {
    let state = bridge(app);
    let target_ver = bundled_version();
    let list: Vec<(String, u64, &'static str, mpsc::UnboundedSender<String>)> = {
        state
            .clients
            .lock()
            .unwrap()
            .iter()
            .map(|(id, c)| (id.clone(), c.conn_id, c.browser, c.tx.clone()))
            .collect()
    };
    let mut reloaded_ids: HashMap<String, &'static str> = HashMap::new();
    let mut statuses = Vec::with_capacity(list.len());
    for (id, conn_id, _browser, tx) in list {
        let status = state
            .call_client(conn_id, &tx, "status", json!({}), Duration::from_secs(3), None)
            .await
            .unwrap_or(Value::Null);
        let browser = state.update_client_user_agent(&id, conn_id, status["userAgent"].as_str());
        state.update_client_active_tabs(&id, conn_id, status.get("activeTabs"));
        if state.should_attempt_reload_at(
            &id,
            status["version"].as_str(),
            target_ver.as_deref(),
            Instant::now(),
        ) {
            if state.call_client(conn_id, &tx, "reload_ext", json!({}), Duration::from_secs(3), None).await.is_ok() {
                state.disconnect_client(&id, conn_id);
                reloaded_ids.insert(id, browser);
                continue;
            } else {
                state.reload_attempts.lock().unwrap().remove(&id);
            }
        }
        statuses.push(json!({
            "clientId": id,
            "browser": browser,
            "version": status["version"],
            "incognitoAllowed": status["incognitoAllowed"] == true,
        }));
    }
    let mut upgraded = Vec::new();
    if !reloaded_ids.is_empty() {
        // Event-driven wait up to 3.5s until reloaded clients reconnect (returns immediately when ready).
        let deadline = Instant::now() + Duration::from_millis(3500);
        loop {
            let all_back = {
                let clients = state.clients.lock().unwrap();
                reloaded_ids.keys().all(|id| clients.contains_key(id))
            };
            if all_back {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let notified = state.connect_notify.notified();
            let _ = tokio::time::timeout(left.min(Duration::from_millis(250)), notified).await;
        }
        statuses = extension_statuses(app).await;
        let mut seen_upgraded = HashSet::new();
        for s in &statuses {
            if let Some(cid) = s["clientId"].as_str() {
                if let Some(&browser) = reloaded_ids.get(cid) {
                    if !version_is_older(s["version"].as_str(), target_ver.as_deref()) && seen_upgraded.insert(browser) {
                        upgraded.push(json!(browser));
                    }
                }
            }
        }
    }
    (upgraded, statuses)
}

pub(crate) fn primary_client_id(app: &AppHandle) -> Option<String> {
    bridge(app).primary_client().map(|(id, _, _, _)| id)
}

pub(crate) async fn ensure_listening(app: &AppHandle) -> Result<u16, String> {
    let state = bridge(app);
    let _lock = state.start.lock().await;
    if let Some(p) = *state.port.lock().unwrap() {
        return Ok(p);
    }
    let ports = std::env::var("NOVA_CHROME_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .map(|p| p..=p)
        .unwrap_or(47653..=47662);
    let listener = bind_listener(ports).await?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    *state.port.lock().unwrap() = Some(port);

    let shared = state.clone();
    tauri::async_runtime::spawn(async move {
        let slots = Arc::new(tokio::sync::Semaphore::new(64));
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
            let shared = shared.clone();
            tauri::async_runtime::spawn(async move {
                let _slot = slot;
                let _ = stream.set_nodelay(true);
                let _ = handle_connection(stream, shared).await;
            });
        }
    });
    spawn_sibling_nudge_into(port, state.last_unsupported_sibling.clone());
    Ok(port)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SiblingNudgeStatus {
    Unreachable,
    Nudged,
    Unsupported,
}

pub(crate) async fn probe_nudge_single_port(sibling_port: u16, target_port: u16) -> SiblingNudgeStatus {
    let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::TcpStream::connect(("127.0.0.1", sibling_port)),
    )
    .await
    else {
        return SiblingNudgeStatus::Unreachable;
    };
    let _ = stream.set_nodelay(true);
    let body = format!(r#"{{"port":{target_port}}}"#);
    let req = format!(
        "POST /nudge HTTP/1.1\r\nHost: 127.0.0.1:{sibling_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let io_res = tokio::time::timeout(Duration::from_millis(200), async move {
        stream.write_all(req.as_bytes()).await?;
        read_nudge_status(&mut stream).await
    })
    .await;
    match io_res {
        Ok(Ok(status)) => status,
        _ => SiblingNudgeStatus::Unreachable,
    }
}

// A TCP read can end anywhere in the status line. Never cache a timeout,
// connection reset or partial response as evidence of an outdated sibling.
async fn read_nudge_status(stream: &mut (impl AsyncReadExt + Unpin)) -> std::io::Result<SiblingNudgeStatus> {
    let mut buf = [0u8; 256];
    let mut used = 0;
    while used < buf.len() {
        let n = stream.read(&mut buf[used..]).await?;
        if n == 0 {
            break;
        }
        used += n;
        if let Some(end) = buf[..used].iter().position(|&b| b == b'\n') {
            let code = std::str::from_utf8(&buf[..end]).ok()
                .filter(|line| line.starts_with("HTTP/"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse::<u16>().ok());
            return Ok(match code {
                Some(200..=299) => SiblingNudgeStatus::Nudged,
                Some(100..=599) => SiblingNudgeStatus::Unsupported,
                _ => SiblingNudgeStatus::Unreachable,
            });
        }
    }
    Ok(SiblingNudgeStatus::Unreachable)
}

#[cfg(test)]
pub(crate) async fn nudge_single_port(sibling_port: u16, target_port: u16) -> bool {
    probe_nudge_single_port(sibling_port, target_port).await == SiblingNudgeStatus::Nudged
}

pub(crate) async fn probe_nudge_ports(my_port: u16, ports: &[u16]) -> Option<u16> {
    let tasks = ports
        .iter()
        .copied()
        .filter(|&p| p != my_port)
        .map(|sibling| async move { (sibling, probe_nudge_single_port(sibling, my_port).await) });
    futures_util::future::join_all(tasks)
        .await
        .into_iter()
        .filter_map(|(port, status)| (status == SiblingNudgeStatus::Unsupported).then_some(port))
        .min()
}

pub(crate) async fn nudge_sibling_ports(my_port: u16) -> Option<u16> {
    if !(47653..=47662).contains(&my_port) {
        return None;
    }
    const PORTS: [u16; 10] = [47653, 47654, 47655, 47656, 47657, 47658, 47659, 47660, 47661, 47662];
    probe_nudge_ports(my_port, &PORTS).await
}

fn spawn_sibling_nudge_into(my_port: u16, unsupported_slot: Arc<Mutex<Option<u16>>>) {
    if !(47653..=47662).contains(&my_port) {
        return;
    }
    let fut = async move {
        let unsupported = nudge_sibling_ports(my_port).await;
        *unsupported_slot.lock().unwrap() = unsupported;
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

async fn bind_listener(ports: std::ops::RangeInclusive<u16>) -> Result<tokio::net::TcpListener, String> {
    let mut last_err = None;
    for port in ports.clone() {
        match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => return Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => last_err = Some(e),
            Err(e) => return Err(format!("浏览器端口 {port} 启动失败：{e}")),
        }
    }
    Err(format!("浏览器端口 {}–{} 均被占用：{}", ports.start(), ports.end(), last_err.unwrap()))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn normalize_exe_stem(exe_stem: &str) -> String {
    let trimmed = exe_stem.trim();
    let leaf = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let lower = leaf.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).trim().to_string()
}

/// Returns `true` strictly when a tab URL can be controlled by `browser_*` tools (ordinary HTTP/HTTPS web page,
/// NOT `chrome://`, `edge://`, `brave://`, `about:`, `view-source:`, `chrome-extension://`, `devtools://`,
/// `file://`, Chrome/Edge/Opera Web Store, or direct `.pdf` viewer).
pub(crate) fn is_controllable_tab_url(raw_url: &str) -> bool {
    let u = raw_url.trim();
    if u.is_empty() {
        return false;
    }
    let Ok(parsed) = tauri::Url::parse(u) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    if host == "chromewebstore.google.com"
        || (host == "chrome.google.com" && (path == "/webstore" || path.starts_with("/webstore/")))
        || (host == "microsoftedge.microsoft.com" && (path == "/addons" || path.starts_with("/addons/")))
        || host == "addons.opera.com"
    {
        return false;
    }
    if path.ends_with(".pdf") {
        return false;
    }
    true
}

fn parse_active_tabs(raw: Option<&Value>) -> Option<Vec<ActiveTabMeta>> {
    let arr = raw?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let title = item["title"].as_str().unwrap_or_default().to_string();
        let url = item["url"].as_str().unwrap_or_default().to_string();
        let url_ok = if url.trim().is_empty() {
            item["controllable"].as_bool().unwrap_or(false)
        } else {
            is_controllable_tab_url(&url)
        };
        let controllable = item["controllable"].as_bool().unwrap_or(url_ok) && url_ok;
        out.push(ActiveTabMeta {
            window_id: item["windowId"].as_i64(),
            focused: item["focused"].as_bool(),
            title,
            url,
            controllable,
        });
    }
    Some(out)
}

fn normalize_title_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                cleaned.push(lc);
            }
            prev_space = false;
        }
    }
    cleaned.trim().to_string()
}

fn strip_browser_window_suffix(norm_win: &str) -> &str {
    let mut s = norm_win.trim();
    for paren in [
        " (incognito)",
        "（无痕模式）",
        " (inprivate)",
        " [inprivate]",
        " (private)",
    ] {
        if let Some(head) = s.strip_suffix(paren) {
            s = head.trim();
        }
    }
    for suf in [
        " - google chrome",
        " - microsoft edge",
        " - brave",
        " - chromium",
        " - vivaldi",
        " - opera",
        " - arc",
        " — mozilla firefox",
        " - mozilla firefox",
    ] {
        if let Some(head) = s.strip_suffix(suf) {
            s = head.trim();
            break;
        }
    }
    s
}

fn has_browser_title_boundary(norm_win: &str, tab_title: &str) -> bool {
    let Some(rest) = norm_win.strip_prefix(tab_title) else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if rest.starts_with(" - ")
        || rest.starts_with(" — ")
        || rest.starts_with(" – ")
        || rest.starts_with(" (")
        || rest.starts_with('（')
    {
        return true;
    }
    // Microsoft Edge multi-tab title suffix (`"<title> and 3 more pages - Personal - Microsoft Edge"`
    // / `"<title> 和另外 3 个页面..."` / `"<title> 外 3 ページ..."`).
    if let Some(after_and) = rest
        .strip_prefix(" and ")
        .or_else(|| rest.strip_prefix(" 和另外 "))
        .or_else(|| rest.strip_prefix(" 外 "))
    {
        if after_and.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn is_explicit_url_input(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    low.contains("://")
        || low.starts_with("about:")
        || low.starts_with("view-source:")
        || low.starts_with("data:")
        || low.starts_with("blob:")
        || low.starts_with("javascript:")
}

fn url_leaf_filename(raw_url: &str) -> Option<String> {
    let parsed = tauri::Url::parse(raw_url.trim()).ok()?;
    let leaf = parsed.path().rsplit('/').next().filter(|s| !s.is_empty())?;
    let decoded = percent_decode(leaf);
    let norm = normalize_title_text(&decoded);
    (!norm.is_empty()).then_some(norm)
}

fn match_active_tab_controllable(tabs: &[ActiveTabMeta], window_title: &str) -> Option<bool> {
    let trimmed = window_title.trim();
    if is_explicit_url_input(trimmed) {
        let norm_in = normalize_title_text(trimmed);
        if let Some(hit) = tabs.iter().find(|t| !t.url.is_empty() && normalize_title_text(&t.url) == norm_in) {
            return Some(hit.controllable);
        }
        return Some(is_controllable_tab_url(trimmed));
    }

    if tabs.is_empty() {
        return None;
    }

    let norm_win = normalize_title_text(trimmed);
    if norm_win.is_empty() {
        if let Some(focused) = tabs.iter().find(|t| t.focused == Some(true)) {
            return Some(focused.controllable);
        }
        return (tabs.len() == 1).then(|| tabs[0].controllable);
    }

    let stripped_win = strip_browser_window_suffix(&norm_win);
    let mut best_score: Option<(u8, usize, bool, i64, bool)> = None;

    for tab in tabs {
        let tab_title = normalize_title_text(&tab.title);
        let tab_url = normalize_title_text(&tab.url);
        let url_no_scheme = tab_url
            .split_once("://")
            .map(|(_, r)| r.trim_end_matches('/'))
            .unwrap_or(tab_url.as_str());

        let rank = if !tab_title.is_empty() && (stripped_win == tab_title || norm_win == tab_title) {
            5u8
        } else if !tab_title.is_empty() && has_browser_title_boundary(stripped_win, &tab_title) {
            4u8
        } else if !tab_title.is_empty() && has_browser_title_boundary(&norm_win, &tab_title) {
            3u8
        } else if !tab_url.is_empty()
            && (stripped_win == tab_url
                || (!url_no_scheme.is_empty() && stripped_win == url_no_scheme)
                || url_leaf_filename(&tab.url).is_some_and(|leaf| leaf == stripped_win))
        {
            2u8
        } else if tabs.len() == 1 && tab_title.is_empty() && tab.focused != Some(false) {
            1u8
        } else {
            0u8
        };

        if rank == 0 {
            continue;
        }
        let candidate = (
            rank,
            tab_title.len(),
            tab.focused == Some(true),
            tab.window_id.unwrap_or(0),
            tab.controllable,
        );
        if best_score.is_none_or(|cur| (candidate.0, candidate.1, candidate.2, candidate.3) > (cur.0, cur.1, cur.2, cur.3)) {
            best_score = Some(candidate);
        }
    }

    best_score.map(|(_, _, _, _, controllable)| controllable)
}

/// Maps a browser `User-Agent` (or brand hint) to its canonical executable stem (lowercase, no `.exe`).
/// Backward-compatible: when `ua` is absent/empty (e.g. an already-loaded v0.2.14 Chrome extension
/// before reload or minimal WS client without `User-Agent`), defaults to `"chrome"`.
pub(crate) fn browser_exe_stem_from_ua(ua: &str) -> &'static str {
    let trimmed = ua.trim();
    if trimmed.is_empty() {
        return "chrome";
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("edg/")
        || low.contains("edga/")
        || low.contains("edgios/")
        || low.contains("microsoft edge")
        || low == "msedge"
        || low == "edge"
    {
        "msedge"
    } else if low.contains("brave") {
        "brave"
    } else if low.contains("opr/") || low.contains("opera") {
        "opera"
    } else if low.contains("vivaldi") {
        "vivaldi"
    } else if low.contains("arc/") || low == "arc" {
        "arc"
    } else if low.contains("chromium/") || low == "chromium" {
        "chromium"
    } else if low.contains("firefox/") || low.contains("fxios/") || low == "firefox" {
        "firefox"
    } else {
        "chrome"
    }
}

fn browser_name(ua: &str) -> &'static str {
    match browser_exe_stem_from_ua(ua) {
        "msedge" => "Microsoft Edge",
        "brave" => "Brave",
        "opera" => "Opera",
        "vivaldi" => "Vivaldi",
        "arc" => "Arc",
        "chromium" => "Chromium",
        _ => "Google Chrome",
    }
}

async fn handle_connection(stream: tokio::net::TcpStream, state: Arc<ExtBridge>) -> Result<(), String> {
    let mut peek_buf = [0u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.peek(&mut peek_buf))
        .await
        .map_err(|_| "peek timeout")?
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(());
    }
    if peek_buf[..n].starts_with(b"GET /ws") {
        serve_ws(stream, state).await
    } else {
        serve_http(stream, state).await
    }
}

async fn serve_ws(stream: tokio::net::TcpStream, state: Arc<ExtBridge>) -> Result<(), String> {
    let expected_origin = format!("chrome-extension://{EXTENSION_ID}");
    let mut client_id = String::new();
    let mut client_runtime_hash = String::new();
    let mut browser: &'static str = "Google Chrome";
    let mut exe_stem: &'static str = "chrome";

    let ws = tokio_tungstenite::accept_hdr_async(stream, |req: &Request, res: Response| {
        let origin = req
            .headers()
            .get("origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if origin != expected_origin {
            return Err(ErrorResponse::new(Some("Invalid extension origin".into())));
        }
        let header_ua = req
            .headers()
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let mut query_ua = String::new();
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some(v) = pair.strip_prefix("clientId=") {
                    client_id = percent_decode(v);
                } else if let Some(v) = pair.strip_prefix("runtimeHash=") {
                    client_runtime_hash = percent_decode(v);
                } else if let Some(v) = pair.strip_prefix("ua=") {
                    query_ua = percent_decode(v);
                }
            }
        }
        let effective_ua = if query_ua.trim().is_empty() {
            header_ua
        } else {
            query_ua.as_str()
        };
        browser = browser_name(effective_ua);
        exe_stem = browser_exe_stem_from_ua(effective_ua);
        if client_id.is_empty() {
            client_id = uuid::Uuid::new_v4().to_string();
        }
        Ok(res)
    })
    .await
    .map_err(|e| e.to_string())?;

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut source) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    // Send hello with bundled version, binary frame support, and hash-stamped page_runtime.js.
    let rhash = runtime_hash();
    let hello = if client_runtime_hash == rhash {
        json!({
            "type": "hello",
            "version": bundled_version(),
            "runtimeHash": rhash,
            "runtimeCached": true,
            "binaryFrames": true,
        })
    } else {
        json!({
            "type": "hello",
            "version": bundled_version(),
            "runtimeHash": rhash,
            "runtime": stamped_page_runtime(),
            "binaryFrames": true,
        })
    };
    let _ = tx.send(hello.to_string());

    state.clients.lock().unwrap().insert(
        client_id.clone(),
        WsClient {
            conn_id,
            tx: tx.clone(),
            browser,
            exe_stem,
            connected_at: Instant::now(),
            active_tabs: None,
        },
    );
    *state.last_connected_at.lock().unwrap() = Some(Instant::now());
    state.clear_failed_grace();
    state.connect_notify.notify_waiters();
    state.emit_status_change();
    if let Some(app_handle) = state.app.get().cloned() {
        // Async rich follow-up: query extension version/incognito permission and push full status to UI.
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = crate::browser::collect_extension_status_summary(&app_handle).await;
        });
    }

    let writer = tauri::async_runtime::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Ok(Some(Ok(msg))) = tokio::time::timeout(WS_READ_TIMEOUT, source.next()).await {
        match msg {
            Message::Binary(bin) => {
                // Wire format: [4B big-endian metaLen][UTF-8 JSON meta][raw JPEG bytes]
                if bin.len() < 4 {
                    continue;
                }
                let meta_len = u32::from_be_bytes([bin[0], bin[1], bin[2], bin[3]]) as usize;
                if bin.len() < 4 + meta_len {
                    continue;
                }
                let Ok(meta_str) = std::str::from_utf8(&bin[4..4 + meta_len]) else { continue };
                let Ok(val) = serde_json::from_str::<Value>(meta_str) else { continue };
                if matches!(val["type"].as_str(), Some("reply" | "reply_bin")) {
                    if let Some(id) = val["id"].as_str() {
                        if let Some((_, sender)) = state.pending.lock().unwrap().remove(id) {
                            let res = if let Some(err) = val["error"].as_str() {
                                Err(err.to_string())
                            } else {
                                let raw_jpeg = bin[4 + meta_len..].to_vec();
                                Ok(WsReply {
                                    value: val["result"].clone(),
                                    binary: (!raw_jpeg.is_empty()).then_some(raw_jpeg),
                                })
                            };
                            let _ = sender.send(res);
                        }
                    }
                }
                continue;
            }
            Message::Close(_) => break,
            Message::Text(text) => {
                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                match val["type"].as_str().unwrap_or_default() {
                    "ping" => {
                        let _ = tx.send(r#"{"type":"pong"}"#.to_string());
                    }
                    "active_tabs" => {
                        if let Some(ua) = val["userAgent"].as_str() {
                            let _ = state.update_client_user_agent(&client_id, conn_id, Some(ua));
                        }
                        state.update_client_active_tabs(&client_id, conn_id, val.get("activeTabs"));
                    }
                    "reply" => {
                        if let Some(id) = val["id"].as_str() {
                            if let Some((_, sender)) = state.pending.lock().unwrap().remove(id) {
                                let res = if let Some(err) = val["error"].as_str() {
                                    Err(err.to_string())
                                } else {
                                    Ok(WsReply {
                                        value: val["result"].clone(),
                                        binary: None,
                                    })
                                };
                                let _ = sender.send(res);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => continue,
        }
    }

    writer.abort();
    state.disconnect_client(&client_id, conn_id);
    Ok(())
}

/// Lightweight HTTP handler for `/health` pre-connect probes, loopback sibling-instance
/// `POST /nudge` broadcasts (`{"type":"discover","port":p}`), and the legacy 0.1.x `/pair` + `/poll` shim.
async fn serve_http(mut stream: tokio::net::TcpStream, state: Arc<ExtBridge>) -> Result<(), String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let read_res = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let n = stream.read(&mut tmp).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() >= 8192 {
                break;
            }
            if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let body_start = hdr_end + 4;
                let hdr_str = std::str::from_utf8(&buf[..hdr_end]).unwrap_or_default();
                let content_len = hdr_str
                    .lines()
                    .skip(1)
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0)
                    .min(4096);
                if buf.len() >= body_start + content_len {
                    break;
                }
            }
        }
        Ok::<(), String>(())
    })
    .await;
    read_res.map_err(|_| "http read timeout".to_string())??;

    let (header_bytes, body_bytes) = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(idx) => (&buf[..idx], &buf[idx + 4..]),
        None => (&buf[..], &[][..]),
    };
    let header_block = std::str::from_utf8(header_bytes).unwrap_or_default();
    let request_line = header_block.lines().next().unwrap_or_default();
    let expected = format!("chrome-extension://{EXTENSION_ID}");
    let origin_header = header_block.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("origin").then(|| v.trim())
    });
    let has_non_empty_origin = origin_header.is_some_and(|o| !o.is_empty());
    let valid_origin = origin_header == Some(expected.as_str());
    let is_health = request_line.starts_with("GET /health ") || request_line.starts_with("GET /health?");
    let is_nudge = request_line.starts_with("POST /nudge ") || request_line.starts_with("POST /nudge?");
    let (status, body) = if is_health {
        if has_non_empty_origin && !valid_origin {
            (StatusCode::FORBIDDEN, json!({"error": "Invalid origin"}))
        } else {
            (StatusCode::OK, json!({"ok": true, "app": "nova", "version": bundled_version()}))
        }
    } else if is_nudge {
        if has_non_empty_origin && !valid_origin {
            (StatusCode::FORBIDDEN, json!({"error": "Invalid origin"}))
        } else {
            let parsed_port = serde_json::from_slice::<Value>(body_bytes)
                .ok()
                .and_then(|v| v["port"].as_u64())
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| (47653..=47662).contains(p));
            if let Some(port) = parsed_port {
                let notified = state.broadcast_discover(port);
                (StatusCode::OK, json!({"ok": true, "app": "nova", "port": port, "notified": notified}))
            } else {
                (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "Invalid port"}))
            }
        }
    } else if !valid_origin {
        (StatusCode::FORBIDDEN, json!({"error": "Invalid origin"}))
    } else if request_line.starts_with("OPTIONS ") {
        (StatusCode::OK, json!({}))
    } else if request_line.starts_with("POST /pair ") {
        (StatusCode::OK, json!({"token": "upgrade-token-000000000000000000000000"}))
    } else if request_line.starts_with("POST /poll ") {
        (StatusCode::OK, json!({"command": Value::Null, "version": bundled_version()}))
    } else {
        (StatusCode::NOT_FOUND, json!({}))
    };
    let text = body.to_string();
    let resp = format!(
        "HTTP/1.1 {} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAccess-Control-Allow-Origin: {}\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\n\r\n{}",
        status.as_u16(),
        text.len(),
        expected,
        text
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    Ok(())
}

pub(crate) fn find_chrome() -> Option<PathBuf> {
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

pub(crate) fn bundled_version() -> Option<String> {
    serde_json::from_str::<Value>(EXTENSION_FILES[0].1)
        .ok()
        .and_then(|m| m["version"].as_str().map(String::from))
}

pub(crate) fn release_extension_with_files(
    dir: &std::path::Path,
    files: &[(&str, &str)],
    bundled_ver: Option<&str>,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("释放 Chrome 扩展失败：{e}"))?;
    let disk_ver = std::fs::read_to_string(dir.join("manifest.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|m| m["version"].as_str().map(String::from));
    if version_is_older(bundled_ver, disk_ver.as_deref()) {
        return Ok(dir.to_path_buf());
    }
    for &(name, content) in files {
        let target = dir.join(name);
        // Skip redundant disk writes when file content is byte-identical (prevents Windows Defender/Chrome lock churn).
        if std::fs::read(&target).is_ok_and(|existing| existing == content.as_bytes()) {
            continue;
        }
        std::fs::write(&target, content).map_err(|e| format!("释放 Chrome 扩展失败：{e}"))?;
    }
    Ok(dir.to_path_buf())
}

pub(crate) fn release_extension(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .state::<crate::AppState>()
        .config_dir
        .join("chrome-extension")
        .join("nova-chrome");
    release_extension_with_files(&dir, &EXTENSION_FILES, bundled_version().as_deref())
}

#[cfg(test)]
pub(crate) struct TestBridgeGuard;

#[cfg(test)]
impl Drop for TestBridgeGuard {
    fn drop(&mut self) {
        TEST_BRIDGE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
pub(crate) fn install_test_bridge(bridge: Arc<ExtBridge>) -> TestBridgeGuard {
    TEST_BRIDGE.with(|slot| {
        *slot.borrow_mut() = Some(bridge);
    });
    TestBridgeGuard
}

#[cfg(test)]
pub(crate) fn install_test_connected_uas(uas: &[&str]) -> TestBridgeGuard {
    let bridge = Arc::new(ExtBridge::new());
    {
        let mut clients = bridge.clients.lock().unwrap();
        for (idx, ua) in uas.iter().enumerate() {
            let (tx, _rx) = mpsc::unbounded_channel();
            clients.insert(
                format!("test-client-{idx}"),
                WsClient {
                    conn_id: (idx + 1) as u64,
                    tx,
                    browser: browser_name(ua),
                    exe_stem: browser_exe_stem_from_ua(ua),
                    connected_at: Instant::now(),
                    active_tabs: None,
                },
            );
        }
    }
    install_test_bridge(bridge)
}

#[cfg(test)]
pub(crate) fn install_test_active_tabs(clients_spec: &[(&str, Value)]) -> TestBridgeGuard {
    let bridge = Arc::new(ExtBridge::new());
    {
        let mut clients = bridge.clients.lock().unwrap();
        for (idx, (ua, tabs_val)) in clients_spec.iter().enumerate() {
            let (tx, _rx) = mpsc::unbounded_channel();
            clients.insert(
                format!("test-client-{idx}"),
                WsClient {
                    conn_id: (idx + 1) as u64,
                    tx,
                    browser: browser_name(ua),
                    exe_stem: browser_exe_stem_from_ua(ua),
                    connected_at: Instant::now(),
                    active_tabs: parse_active_tabs(Some(tabs_val)),
                },
            );
        }
    }
    install_test_bridge(bridge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    #[tokio::test]
    async fn ws_bridge_authenticates_origin_delivers_runtime_and_upgrades_legacy_clients() {
        let state = Arc::new(ExtBridge::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let s = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, s).await;
                });
            }
        });

        // 1. /health pre-connect probe + legacy 0.1.x HTTP /poll shim.
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let bad_health = http
            .get(format!("http://127.0.0.1:{port}/health"))
            .header("Origin", "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_health.status(), 403);
        let health: Value = http
            .get(format!("http://127.0.0.1:{port}/health"))
            .header("Origin", format!("chrome-extension://{EXTENSION_ID}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["ok"], true);
        assert_eq!(health["app"], "nova");
        assert_eq!(health["version"].as_str(), bundled_version().as_deref());
        let health_no_origin: Value = http
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health_no_origin["ok"], true);
        assert_eq!(health_no_origin["app"], "nova");

        let bad = http
            .post(format!("http://127.0.0.1:{port}/pair"))
            .header("Origin", "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 403);
        let poll: Value = http
            .post(format!("http://127.0.0.1:{port}/poll"))
            .header("Origin", format!("chrome-extension://{EXTENSION_ID}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(poll["version"].as_str(), bundled_version().as_deref());

        // 2. WebSocket handshake rejects foreign origin and accepts fixed extension origin.
        let mut bad_req = format!("ws://127.0.0.1:{port}/ws?clientId=bad").into_client_request().unwrap();
        bad_req.headers_mut().insert("Origin", "https://evil.example".parse().unwrap());
        let bad_stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert!(tokio_tungstenite::client_async(bad_req, bad_stream).await.is_err());

        let mut req = format!("ws://127.0.0.1:{port}/ws?clientId=ext-test-1").into_client_request().unwrap();
        req.headers_mut().insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        req.headers_mut().insert("User-Agent", "Mozilla/5.0 Chrome/130.0.0.0".parse().unwrap());
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();

        // First message must be `hello` carrying bundled version and single-source-of-truth runtime.
        let hello_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let hello: Value = serde_json::from_str(&hello_txt).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["version"].as_str(), bundled_version().as_deref());
        assert!(hello["runtime"].as_str().unwrap().contains("__novaBrowser"));

        // 3. Round-trip command over persistent WebSocket.
        let (_, conn_id, _, tx) = state.primary_client().unwrap();
        let call_state = state.clone();
        let tx_call = tx.clone();
        let call = tokio::spawn(async move {
            call_state.call_client(conn_id, &tx_call, "tabs", json!({}), Duration::from_secs(3), None).await
        });
        let cmd_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let cmd: Value = serde_json::from_str(&cmd_txt).unwrap();
        assert_eq!(cmd["type"], "cmd");
        assert_eq!(cmd["op"], "tabs");
        ws.send(Message::Text(json!({"type":"reply","id":cmd["id"],"result":{"tabs":[{"tag":"C1"}]}}).to_string().into())).await.unwrap();
        let reply = call.await.unwrap().unwrap();
        assert_eq!(reply["tabs"][0]["tag"], "C1");

        // 4. Runtime hash negotiation skips 62KB runtime when cached, and reconnect with same clientId
        //    is NOT evicted when the old connection disconnects; old pending calls fail immediately!
        let mut req2 = format!("ws://127.0.0.1:{port}/ws?clientId=ext-test-1&runtimeHash={}", runtime_hash())
            .into_client_request()
            .unwrap();
        req2.headers_mut().insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        req2.headers_mut().insert("User-Agent", "Mozilla/5.0 Chrome/130.0.0.0".parse().unwrap());
        let stream2 = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut ws2, _) = tokio_tungstenite::client_async(req2, stream2).await.unwrap();
        let hello2: Value = serde_json::from_str(&ws2.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(hello2["runtimeCached"], true);
        assert!(hello2.get("runtime").is_none(), "cached runtimeHash must omit full 62KB runtime");

        // Trigger in-flight call on old conn_id then close old WS -> must fail fast (not wait 25s)
        // while keeping the newer ws2 connection registered in state.clients!
        let inflight_state = state.clone();
        let inflight = tokio::spawn(async move {
            inflight_state.call_client(conn_id, &tx, "view", json!({}), Duration::from_secs(20), None).await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(ws);
        let t0 = Instant::now();
        let err = inflight.await.unwrap().unwrap_err();
        assert!(err.contains("断开") || err.contains("中断"), "err={err}");
        assert!(t0.elapsed() < Duration::from_secs(2), "disconnect must drain pending immediately");
        assert!(state.primary_client().is_some(), "disconnecting old conn must NOT remove newer same-clientId conn");

        // 5. Dynamic timeout accounts for wait & wait_until & collect_list steps in act
        let dyn_t = timeout_for_request("act", &json!({"steps": [{"op": "wait", "ms": 8000}, {"op": "wait_until", "timeoutMs": 15000}]}));
        assert_eq!(dyn_t, Duration::from_secs(48));

        // 6. Binary WS reply frame ([4B BE metaLen][UTF-8 JSON][raw JPEG bytes]) decodes cleanly!
        let (_, conn_id2, _, tx2) = state.primary_client().unwrap();
        let bin_state = state.clone();
        let tx2_call = tx2.clone();
        let bin_call = tokio::spawn(async move {
            bin_state.call_client_reply(conn_id2, &tx2_call, "view", json!({}), Duration::from_secs(3), None, None).await
        });
        let bcmd: Value = serde_json::from_str(&ws2.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        let meta_bytes = json!({"type": "reply_bin", "id": bcmd["id"], "result": {"url": "https://bin.test"}}).to_string().into_bytes();
        let jpeg_bytes: Vec<u8> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0xff, 0xd9];
        let mut frame = Vec::with_capacity(4 + meta_bytes.len() + jpeg_bytes.len());
        frame.extend_from_slice(&(meta_bytes.len() as u32).to_be_bytes());
        frame.extend_from_slice(&meta_bytes);
        frame.extend_from_slice(&jpeg_bytes);
        ws2.send(Message::Binary(frame.into())).await.unwrap();
        let bin_reply = bin_call.await.unwrap().unwrap();
        assert_eq!(bin_reply.value["url"], "https://bin.test");
        assert_eq!(bin_reply.binary.as_deref(), Some(jpeg_bytes.as_slice()));

        // 7. Cancellation propagates {"type":"cancel","id"} frame over WS immediately!
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_state = state.clone();
        let tx2_cancel = tx2.clone();
        let flag_clone = cancel_flag.clone();
        let cancel_call = tokio::spawn(async move {
            cancel_state.call_client(conn_id2, &tx2_cancel, "act", json!({}), Duration::from_secs(10), Some(&flag_clone)).await
        });
        let ccmd: Value = serde_json::from_str(&ws2.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        cancel_flag.store(true, Ordering::Relaxed);
        let cancel_frame: Value = serde_json::from_str(&ws2.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(cancel_frame["type"], "cancel");
        assert_eq!(cancel_frame["id"], ccmd["id"]);
        let cancel_err = cancel_call.await.unwrap().unwrap_err();
        assert!(cancel_err.contains("取消"), "cancel_err={cancel_err}");

        drop(ws2);
        server.abort();
    }

    #[test]
    fn semver_version_is_older_never_downgrades_newer_builds() {
        assert_eq!(bundled_version().as_deref(), Some("0.2.24"));
        assert!(version_is_older(None, Some("0.2.24")));
        assert!(version_is_older(Some("0.2.23"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.22"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.21"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.20"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.19"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.18"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.17"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.16"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.15"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.14"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.13"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.12"), Some("0.2.24")));
        assert!(version_is_older(Some("0.2.9"), Some("0.2.24")));
        assert!(!version_is_older(Some("0.2.24"), Some("0.2.24")));
        assert!(!version_is_older(Some("0.2.25"), Some("0.2.24")));
        assert!(!version_is_older(Some("0.10.0"), Some("0.2.24")));
        assert!(!version_is_older(Some("1.0.0"), Some("0.2.24")));
        assert!(!version_is_older(Some("0.2.19"), None));
    }

    #[tokio::test]
    async fn per_browser_exe_connection_isolates_chrome_edge_brave_and_backward_compat_clients() {
        let state = Arc::new(ExtBridge::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let s = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, s).await;
                });
            }
        });

        // 0. Disconnected: every browser exe returns false.
        {
            let _guard = install_test_bridge(state.clone());
            for stem in ["chrome", "chrome.exe", "msedge", "msedge.exe", "brave", "firefox", ""] {
                assert!(!is_browser_exe_connected(stem), "stem={stem}");
            }
        }

        // 1. Backward-compat v0.2.14 client connecting WITHOUT `User-Agent` header or `&ua=` query param:
        //    defaults to `"chrome"` while `"msedge"` / `"brave"` / `"firefox"` remain `false`!
        let mut legacy_req = format!("ws://127.0.0.1:{port}/ws?clientId=legacy-chrome")
            .into_client_request()
            .unwrap();
        legacy_req
            .headers_mut()
            .insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        legacy_req.headers_mut().remove("User-Agent");
        let legacy_stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut legacy_ws, _) = tokio_tungstenite::client_async(legacy_req, legacy_stream).await.unwrap();
        let _ = legacy_ws.next().await.unwrap().unwrap();
        {
            let _guard = install_test_bridge(state.clone());
            assert!(is_browser_exe_connected("chrome"));
            assert!(is_browser_exe_connected("Chrome.EXE"));
            assert!(is_browser_exe_connected(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
            assert!(!is_browser_exe_connected("msedge"));
            assert!(!is_browser_exe_connected("msedge.exe"));
            assert!(!is_browser_exe_connected("brave"));
            assert!(!is_browser_exe_connected("firefox"));
        }
        drop(legacy_ws);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state.is_browser_exe_connected("chrome"));

        // 2. Chrome UA client connected (`chrome.exe`), Edge (`msedge.exe`) NOT connected:
        let chrome_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        let mut chrome_req = format!("ws://127.0.0.1:{port}/ws?clientId=chrome-1")
            .into_client_request()
            .unwrap();
        chrome_req
            .headers_mut()
            .insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        chrome_req.headers_mut().insert("User-Agent", chrome_ua.parse().unwrap());
        let chrome_stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut chrome_ws, _) = tokio_tungstenite::client_async(chrome_req, chrome_stream).await.unwrap();
        let _ = chrome_ws.next().await.unwrap().unwrap();
        {
            let _guard = install_test_bridge(state.clone());
            assert!(is_browser_exe_connected("chrome"));
            assert!(!is_browser_exe_connected("msedge"));
            assert!(!is_browser_exe_connected("brave"));
            assert!(!is_browser_exe_connected("firefox"));
        }

        // 3. Switch to Edge (`Edg/131.0.0.0`): once Chrome disconnects and Edge connects,
        //    `msedge` is `true` and `chrome` is `false`!
        drop(chrome_ws);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let edge_ua_encoded = "Mozilla%2F5.0%20Chrome%2F131.0.0.0%20Safari%2F537.36%20Edg%2F131.0.2903.70";
        let mut edge_req = format!("ws://127.0.0.1:{port}/ws?clientId=edge-1&ua={edge_ua_encoded}")
            .into_client_request()
            .unwrap();
        edge_req
            .headers_mut()
            .insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        let edge_stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut edge_ws, _) = tokio_tungstenite::client_async(edge_req, edge_stream).await.unwrap();
        let _ = edge_ws.next().await.unwrap().unwrap();
        {
            let _guard = install_test_bridge(state.clone());
            assert!(is_browser_exe_connected("msedge"));
            assert!(is_browser_exe_connected("msedge.exe"));
            assert!(!is_browser_exe_connected("chrome"));
            assert!(!is_browser_exe_connected("brave"));
            assert!(!is_browser_exe_connected("firefox"));
        }

        // 4. Brave brand hint via `&ua=` or `update_client_user_agent` + Firefox always `false`:
        let (_, edge_conn_id, _, _) = state.primary_client().unwrap();
        state.update_client_user_agent("edge-1", edge_conn_id, Some("Mozilla/5.0 Chrome/131.0.0.0 Brave"));
        {
            let _guard = install_test_bridge(state.clone());
            assert!(is_browser_exe_connected("brave"));
            assert!(is_browser_exe_connected("brave.exe"));
            assert!(!is_browser_exe_connected("chrome"));
            assert!(!is_browser_exe_connected("msedge"));
            assert!(!is_browser_exe_connected("firefox"));
        }
        // Even if a spoofed UA mentions Firefox, `is_browser_exe_connected("firefox")` stays `false`!
        state.update_client_user_agent("edge-1", edge_conn_id, Some("Mozilla/5.0 Firefox/132.0"));
        {
            let _guard = install_test_bridge(state.clone());
            assert!(!is_browser_exe_connected("firefox"));
            assert!(!is_browser_exe_connected("firefox.exe"));
            assert!(!is_browser_exe_connected("chrome"));
        }

        drop(edge_ws);
        server.abort();
    }

    #[tokio::test]
    async fn live_active_tabs_controllability_tracks_any_os_language_multi_window_and_ws_push() {
        // 1. Disconnected / Firefox / non-browser ALWAYS returns Some(false).
        {
            let _none = install_test_connected_uas(&[]);
            assert_eq!(is_browser_window_controllable("chrome", "GitHub - Google Chrome"), Some(false));
            assert_eq!(is_browser_window_controllable("msedge", "GitHub - Microsoft Edge"), Some(false));
            assert_eq!(is_browser_window_controllable("firefox", "GitHub — Mozilla Firefox"), Some(false));
            assert_eq!(is_browser_window_controllable("Code", "main.rs - Visual Studio Code"), Some(false));
        }

        // 2. Connected WITHOUT activeTabs metadata yet returns None (clean fallback!), while unconnected browsers stay Some(false).
        {
            let _chrome_no_meta = install_test_connected_uas(&[
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36",
            ]);
            assert_eq!(is_browser_window_controllable("chrome", "GitHub - Google Chrome"), None);
            assert_eq!(is_browser_window_controllable("chrome.exe", "拡張機能 - Google Chrome"), None);
            assert_eq!(is_browser_window_controllable("msedge", "GitHub - Microsoft Edge"), Some(false));
            assert_eq!(is_browser_window_controllable("firefox", "GitHub — Mozilla Firefox"), Some(false));
        }

        // 3. Connected WITH live activeTabs resolves ANY OS language internal WebUI, Web Store, PDF viewer, and multi-window Chrome/Edge!
        {
            let chrome_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36";
            let edge_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
            let _guard = install_test_active_tabs(&[
                (
                    chrome_ua,
                    json!([
                        { "windowId": 10, "focused": true, "title": "Account Settings Guide | Acme Docs", "url": "https://docs.acme.com/settings", "controllable": true },
                        { "windowId": 11, "focused": false, "title": "拡張機能", "url": "chrome://extensions/", "controllable": false },
                        { "windowId": 12, "focused": false, "title": "Einstellungen", "url": "chrome://settings/", "controllable": false },
                        { "windowId": 13, "focused": false, "title": "Nouvel onglet", "url": "chrome://newtab/", "controllable": false },
                        { "windowId": 14, "focused": false, "title": "Experiments", "url": "chrome://flags/", "controllable": false },
                        { "windowId": 15, "focused": false, "title": "Nova - Chrome ウェブストア", "url": "https://chromewebstore.google.com/detail/nova/mdicifjlbgnkkdkcbfdnebeghhlamjbm", "controllable": false },
                        { "windowId": 16, "focused": false, "title": "", "url": "https://acme.com/files/Q4%20Report.pdf", "controllable": true }
                    ]),
                ),
                (
                    edge_ua,
                    json!([
                        { "windowId": 20, "focused": true, "title": "GitHub · Pull Requests", "url": "https://github.com/pulls", "controllable": true },
                        { "windowId": 21, "focused": false, "title": "アドオン", "url": "https://microsoftedge.microsoft.com/addons/Microsoft-Edge-Extensions-Home", "controllable": false }
                    ]),
                ),
            ]);

            // Ordinary web page (even with "Settings" in title!) -> Some(true)
            assert_eq!(
                is_browser_window_controllable("chrome", "Account Settings Guide | Acme Docs - Google Chrome"),
                Some(true)
            );
            // Empty window title resolves focused Chrome window -> Some(true)
            assert_eq!(is_browser_window_controllable("chrome", ""), Some(true));

            // Japanese / German / French / chrome://flags / Web Store / PDF viewer -> ALL Some(false)!
            assert_eq!(is_browser_window_controllable("chrome", "拡張機能 - Google Chrome"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "Einstellungen - Datenschutz - Google Chrome"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "Nouvel onglet - Google Chrome"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "Experiments - Google Chrome"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "Nova - Chrome ウェブストア - Google Chrome"), Some(false));
            // Note: windowId 16 even passed `"controllable": true`, and Rust `is_controllable_tab_url` still enforced `false` on `.pdf`!
            assert_eq!(is_browser_window_controllable("chrome", "Q4 Report.pdf - Google Chrome"), Some(false));

            // Microsoft Edge multi-tab title with zero-width space `\u{200b}` & `and 3 more pages`!
            assert_eq!(
                is_browser_window_controllable("msedge.exe", "GitHub · Pull Requests and 3 more pages - Personal - Microsoft\u{200b} Edge"),
                Some(true)
            );
            assert_eq!(
                is_browser_window_controllable("msedge", "アドオン - Microsoft\u{200b} Edge"),
                Some(false)
            );

            // Direct URL inputs also work deterministically
            assert_eq!(is_browser_window_controllable("chrome", "view-source:https://github.com"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "about:blank"), Some(false));
            assert_eq!(is_browser_window_controllable("chrome", "https://github.com/pulls"), Some(true));
            // Unconnected Brave remains Some(false)
            assert_eq!(is_browser_window_controllable("brave", "GitHub - Brave"), Some(false));
        }

        // 4. End-to-end WebSocket `{"type":"active_tabs"}` push updates live bridge state!
        let state = Arc::new(ExtBridge::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let s = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, s).await;
                });
            }
        });

        let mut req = format!("ws://127.0.0.1:{port}/ws?clientId=push-client-1")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        req.headers_mut()
            .insert("User-Agent", "Mozilla/5.0 Chrome/131.0.0.0".parse().unwrap());
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        let _ = ws.next().await.unwrap().unwrap();

        assert_eq!(state.is_browser_window_controllable("chrome", "設定 - Google Chrome"), None);
        ws.send(
            Message::Text(
                json!({
                    "type": "active_tabs",
                    "activeTabs": [
                        { "windowId": 1, "focused": true, "title": "設定", "url": "chrome://settings/", "controllable": false }
                    ]
                })
                .to_string()
                .into(),
            ),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(state.is_browser_window_controllable("chrome", "設定 - Google Chrome"), Some(false));

        drop(ws);
        server.abort();
    }

    #[tokio::test]
    async fn reconnect_grace_returns_instantly_when_offline_and_wakes_immediately_on_ws_reconnect() {
        let state = Arc::new(ExtBridge::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let s = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, s).await;
                });
            }
        });

        // 1. Offline / never connected (`should_wait = false`): returns `None` instantaneously (<50ms).
        assert_eq!(RECONNECT_GRACE_MAX, Duration::from_millis(2500));
        assert!(!state.had_recent_connection());
        let t_off = Instant::now();
        assert!(state.wait_for_primary_client(RECONNECT_GRACE_MAX, false, None, None).await.is_none());
        assert!(t_off.elapsed() < Duration::from_millis(50), "offline path must return instantly");

        // 2. Connect once then disconnect (simulating Chrome extension reload) -> `had_recent_connection()` becomes true!
        let connect_client = move |cid: &'static str| async move {
            let mut req = format!("ws://127.0.0.1:{port}/ws?clientId={cid}").into_client_request().unwrap();
            req.headers_mut().insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
            req.headers_mut().insert("User-Agent", "Mozilla/5.0 Chrome/131.0.0.0".parse().unwrap());
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
            let _ = ws.next().await.unwrap().unwrap(); // consume hello
            ws
        };
        let ws1 = connect_client("reload-1").await;
        assert!(state.primary_client().is_some());
        drop(ws1);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(state.primary_client().is_none());
        assert!(state.had_recent_connection(), "recent disconnect must arm transient reconnect grace");

        // 3. Tool arrives during brief reload gap: reconnect arrives 60ms later and wakes `wait_for_primary_client` immediately!
        let reconnect_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            connect_client("reload-2").await
        });
        let t_wait = Instant::now();
        let reconnected = state
            .wait_for_primary_client(RECONNECT_GRACE_MAX, state.had_recent_connection(), None, None)
            .await;
        let elapsed = t_wait.elapsed();
        assert!(reconnected.is_some(), "must seamlessly acquire reconnected extension client");
        assert!(elapsed < Duration::from_millis(400), "must wake immediately on reconnect, took {elapsed:?}");
        let ws2 = reconnect_task.await.unwrap();

        // 4. Explicit cancellation aborts grace wait immediately!
        drop(ws2);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let cancel_flag = Arc::new(AtomicBool::new(true));
        let t_cancel = Instant::now();
        assert!(
            state
                .wait_for_primary_client(RECONNECT_GRACE_MAX, true, Some(&cancel_flag), None)
                .await
                .is_none()
        );
        assert!(t_cancel.elapsed() < Duration::from_millis(50), "cancelled grace wait must abort immediately");

        server.abort();
    }

    #[test]
    fn release_extension_never_downgrades_newer_disk_build_and_reload_cooldown_prevents_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nova-chrome");

        // 1. Fresh directory writes bundled 0.2.24 files cleanly.
        release_extension_with_files(&dir, &EXTENSION_FILES, Some("0.2.24")).unwrap();
        let m1: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m1["version"], "0.2.24");

        // 2. Older disk version ("0.2.20") IS upgraded to bundled "0.2.24".
        std::fs::write(dir.join("manifest.json"), r#"{"version":"0.2.20"}"#).unwrap();
        std::fs::write(dir.join("worker.js"), "// old worker").unwrap();
        release_extension_with_files(&dir, &EXTENSION_FILES, Some("0.2.24")).unwrap();
        let m2: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m2["version"], "0.2.24");
        assert!(std::fs::read_to_string(dir.join("worker.js")).unwrap().contains("v0.2.24"));

        // 3. Newer unpacked build on disk ("0.2.99") MUST NOT be overwritten by an older Nova binary ("0.2.24")!
        std::fs::write(dir.join("manifest.json"), r#"{"version":"0.2.99"}"#).unwrap();
        std::fs::write(dir.join("worker.js"), "// future v0.2.99 worker").unwrap();
        release_extension_with_files(&dir, &EXTENSION_FILES, Some("0.2.24")).unwrap();
        let m3: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m3["version"], "0.2.99", "older Nova build must never downgrade newer manifest.json on disk");
        assert_eq!(std::fs::read_to_string(dir.join("worker.js")).unwrap(), "// future v0.2.99 worker");

        // 4. `should_attempt_reload_at` enforces 120s cooldown per `(client_id, from_ver, target_ver)`
        //    so custom-path unpacked extensions never enter a 320ms infinite reload loop!
        let bridge = ExtBridge::new();
        let t0 = Instant::now();
        assert!(bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.18"), t0));
        assert!(
            !bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.18"), t0 + Duration::from_millis(320)),
            "must suppress immediate 320ms repeat reload for unchanged custom-path extension"
        );
        assert!(
            !bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.18"), t0 + Duration::from_secs(119)),
            "cooldown stays active within 120s"
        );
        // Independent client_id still reloads immediately
        assert!(bridge.should_attempt_reload_at("chrome-default", Some("0.2.17"), Some("0.2.18"), t0 + Duration::from_secs(1)));
        // Bumping target version re-allows reload immediately
        assert!(bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.19"), t0 + Duration::from_secs(2)));
        // Upgrading client so `!version_is_older` clears cooldown state
        assert!(!bridge.should_attempt_reload_at("edge-custom", Some("0.2.19"), Some("0.2.19"), t0 + Duration::from_secs(3)));
        assert!(
            bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.19"), t0 + Duration::from_secs(4)),
            "cleared cooldown must allow reload if client switches back to older branch"
        );
        // Cooldown expiry (>= 120s) re-allows reload
        assert!(bridge.should_attempt_reload_at("edge-custom", Some("0.2.17"), Some("0.2.19"), t0 + Duration::from_secs(125)));

        // 5. Secondary-port disconnected diagnostic preserves exact "Chrome 扩展未连接" prefix!
        let primary_err = disconnected_extension_error(Some(47653), true);
        assert_eq!(primary_err, "Chrome 扩展未连接；请在 Chrome 中加载 Nova Chrome 扩展，或开启「无头浏览器」开关");
        let sec_err = disconnected_extension_error(Some(47654), true);
        assert!(sec_err.starts_with("Chrome 扩展未连接"), "must preserve exact prefix: {sec_err}");
        assert!(sec_err.contains("47654") && sec_err.contains("47653"), "must surface secondary port conflict: {sec_err}");
        let no_chrome_err = disconnected_extension_error(Some(47654), false);
        assert_eq!(no_chrome_err, primary_err);
    }

    #[tokio::test]
    async fn loopback_nudge_guards_origin_validates_port_and_broadcasts_discover_over_ws() {
        let state = Arc::new(ExtBridge::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let s = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, s).await;
                });
            }
        });

        let mut req = format!("ws://127.0.0.1:{port}/ws?clientId=nudge-ws-1").into_client_request().unwrap();
        req.headers_mut().insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        req.headers_mut().insert("User-Agent", "Mozilla/5.0 Chrome/131.0.0.0".parse().unwrap());
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        let _ = ws.next().await.unwrap().unwrap(); // consume hello

        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Foreign or opaque ("null") Origin headers MUST be rejected with 403!
        for bad_origin in ["https://evil.example", "http://localhost:3000", "null"] {
            let resp = http
                .post(format!("http://127.0.0.1:{port}/nudge"))
                .header("Origin", bad_origin)
                .json(&json!({ "port": 47654 }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 403, "origin={bad_origin}");
        }

        // 2. Out-of-range port MUST be rejected with 400!
        for bad_port in [80u64, 47652, 47663, 65535] {
            let resp = http
                .post(format!("http://127.0.0.1:{port}/nudge"))
                .json(&json!({ "port": bad_port }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 400, "port={bad_port}");
        }

        // 3. Local Rust `nudge_single_port` (no Origin header) succeeds and broadcasts `{"type":"discover","port":47654}`!
        assert!(nudge_single_port(port, 47654).await);
        let msg_txt = tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let discover: Value = serde_json::from_str(&msg_txt).unwrap();
        assert_eq!(discover, json!({ "type": "discover", "port": 47654 }));

        // 4. Extension Origin header ALSO succeeds!
        let ext_ok = http
            .post(format!("http://127.0.0.1:{port}/nudge"))
            .header("Origin", format!("chrome-extension://{EXTENSION_ID}"))
            .json(&json!({ "port": 47655 }))
            .send()
            .await
            .unwrap();
        assert_eq!(ext_ok.status(), 200);
        let discover2: Value = serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(1), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(discover2, json!({ "type": "discover", "port": 47655 }));

        drop(ws);
        server.abort();
    }

    #[tokio::test]
    async fn automation_nudge_needs_a_complete_http_status() {
        let mut split = b"HTTP/1.1 2".as_slice().chain(b"00 OK\r\n".as_slice());
        assert_eq!(read_nudge_status(&mut split).await.unwrap(), SiblingNudgeStatus::Nudged);
        for mut incomplete in [b"HTTP/1.1 4".as_slice(), b"not-http 404\r\n", b""] {
            assert_eq!(read_nudge_status(&mut incomplete).await.unwrap(), SiblingNudgeStatus::Unreachable);
        }
    }

    #[tokio::test]
    async fn sibling_nudge_probe_and_negative_cache_skip_repeated_grace_sleep_until_expiry_or_connect() {
        // 1. Spawn a mock legacy sibling returning HTTP 404 (no /nudge support) and a modern sibling returning 200.
        let legacy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let legacy_port = legacy_listener.local_addr().unwrap().port();
        let legacy_task = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = legacy_listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
                });
            }
        });

        let modern_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let modern_port = modern_listener.local_addr().unwrap().port();
        let modern_task = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = modern_listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").await;
                });
            }
        });

        let unused_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_port = unused_listener.local_addr().unwrap().port();
        drop(unused_listener);

        assert_eq!(probe_nudge_single_port(legacy_port, 47654).await, SiblingNudgeStatus::Unsupported);
        assert_eq!(probe_nudge_single_port(modern_port, 47654).await, SiblingNudgeStatus::Nudged);
        assert_eq!(probe_nudge_single_port(unused_port, 47654).await, SiblingNudgeStatus::Unreachable);
        assert_eq!(probe_nudge_ports(47654, &[unused_port, modern_port, legacy_port]).await, Some(legacy_port));
        assert_eq!(probe_nudge_ports(47654, &[unused_port, modern_port]).await, None);

        // 2. Grace timeout populates the 10s negative cache with the unsupported sibling port.
        let bridge = Arc::new(ExtBridge::new());
        *bridge.last_unsupported_sibling.lock().unwrap() = Some(47653);

        // Cancelled wait must NOT populate negative cache.
        let cancel_flag = Arc::new(AtomicBool::new(true));
        assert!(bridge.wait_for_primary_client(Duration::from_millis(120), true, Some(&cancel_flag), None).await.is_none());
        assert!(bridge.last_failed_grace.lock().unwrap().is_none(), "cancelled wait must not poison negative cache");

        let t1 = Instant::now();
        assert!(bridge.wait_for_primary_client(Duration::from_millis(90), true, None, None).await.is_none());
        assert!(t1.elapsed() >= Duration::from_millis(70), "first grace wait should actually wait until timeout");
        assert_eq!(bridge.active_failed_grace_at(Instant::now()), Some(Some(47653)));
        assert_eq!(bridge.cached_unsupported_sibling_port(), Some(47653));

        // 3. Back-to-back call within 10s (and !had_recent_connection) skips repeating the 2.5s sleep!
        let t2 = Instant::now();
        assert!(bridge.wait_for_primary_client(RECONNECT_GRACE_MAX, true, None, None).await.is_none());
        assert!(t2.elapsed() < Duration::from_millis(60), "negative cache must skip repeated 2.5s grace wait, took {:?}", t2.elapsed());

        // 4. Error message preserves exact "Chrome 扩展未连接" prefix and names the legacy sibling port!
        let err = disconnected_extension_error_with_sibling(Some(47654), true, bridge.cached_unsupported_sibling_port());
        assert!(err.starts_with("Chrome 扩展未连接"), "must keep exact prefix: {err}");
        assert!(err.contains("47654") && err.contains("47653") && err.contains("/nudge"), "err={err}");

        // 5. After 10s TTL expiry, active_failed_grace_at clears and grace wait runs again.
        let expired_at = Instant::now() - NUDGE_NEGATIVE_CACHE_TTL - Duration::from_millis(50);
        *bridge.last_failed_grace.lock().unwrap() = Some((expired_at, Some(47653)));
        let t3 = Instant::now();
        assert!(bridge.wait_for_primary_client(Duration::from_millis(80), true, None, None).await.is_none());
        assert!(t3.elapsed() >= Duration::from_millis(60), "expired negative cache must allow fresh grace wait");

        // 6. Active `had_recent_connection()` bypasses negative cache so extension reload grace always waits.
        *bridge.last_connected_at.lock().unwrap() = Some(Instant::now());
        let t4 = Instant::now();
        assert!(bridge.wait_for_primary_client(Duration::from_millis(80), true, None, None).await.is_none());
        assert!(t4.elapsed() >= Duration::from_millis(60), "recent connection must bypass negative cache");

        // 7. Connecting any WS client clears last_failed_grace & last_unsupported_sibling immediately!
        *bridge.last_connected_at.lock().unwrap() = None;
        *bridge.last_failed_grace.lock().unwrap() = Some((Instant::now(), Some(47653)));
        *bridge.last_unsupported_sibling.lock().unwrap() = Some(47653);
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_port = ws_listener.local_addr().unwrap().port();
        let shared = bridge.clone();
        let ws_server = tokio::spawn(async move {
            let Ok((stream, _)) = ws_listener.accept().await else { return };
            let _ = handle_connection(stream, shared).await;
        });
        let mut req = format!("ws://127.0.0.1:{ws_port}/ws?clientId=clear-cache-1").into_client_request().unwrap();
        req.headers_mut().insert("Origin", format!("chrome-extension://{EXTENSION_ID}").parse().unwrap());
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", ws_port)).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        let _ = ws.next().await.unwrap().unwrap();
        assert!(bridge.last_failed_grace.lock().unwrap().is_none(), "WS connect must clear negative cache immediately");
        assert_eq!(bridge.cached_unsupported_sibling_port(), None, "WS connect must clear cached sibling port");

        drop(ws);
        ws_server.abort();
        legacy_task.abort();
        modern_task.abort();
    }

    #[test]
    fn toggling_prefer_headless_clears_cached_session_preference() {
        let bridge = ExtBridge::new();
        bridge.prefer_headless.store(false, Ordering::Relaxed);
        assert!(!bridge.session_prefer("owner-1"));

        // Simulating set_prefer_headless(true) must clear stale cached false for existing owners!
        bridge.prefer_headless.store(true, Ordering::Relaxed);
        bridge.session_headless.lock().unwrap().clear();
        assert!(bridge.session_prefer("owner-1"));
    }
}
