//! Persistent local WebSocket bridge for the Nova Chrome extension (v0.2.0).
//! Replaces legacy HTTP Connection:close long-polling with full-duplex WebSocket frames
//! and compound macro commands (1 round-trip per tool call instead of 15–30).
use crate::browser::protocol::PAGE_RUNTIME;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    Message,
};

pub(crate) const EXTENSION_ID: &str = "mdicifjlbgnkkdkcbfdnebeghhlamjbm";

const EXTENSION_FILES: [(&str, &str); 5] = [
    ("manifest.json", include_str!("../../../extensions/nova-chrome/manifest.json")),
    ("worker.js", include_str!("../../../extensions/nova-chrome/worker.js")),
    ("popup.html", include_str!("../../../extensions/nova-chrome/popup.html")),
    ("popup.js", include_str!("../../../extensions/nova-chrome/popup.js")),
    ("content.js", include_str!("../../../extensions/nova-chrome/content.js")),
];

const WS_READ_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn runtime_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(PAGE_RUNTIME.as_bytes());
        digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
    })
}

struct WsClient {
    conn_id: u64,
    tx: mpsc::UnboundedSender<String>,
    browser: &'static str,
    connected_at: Instant,
}

pub(crate) struct ExtBridge {
    start: tokio::sync::Mutex<()>,
    port: Mutex<Option<u16>>,
    next_conn_id: AtomicU64,
    clients: Mutex<HashMap<String, WsClient>>,
    primary: Mutex<Option<String>>,
    pending: Mutex<HashMap<String, (u64, oneshot::Sender<Result<Value, String>>)>>,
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
            prefer_headless: AtomicBool::new(false),
            session_headless: Mutex::new(HashMap::new()),
            app: OnceLock::new(),
        }
    }

    fn live_clients(&self) -> Vec<(String, &'static str)> {
        let clients = self.clients.lock().unwrap();
        let mut out: Vec<_> = clients.iter().map(|(id, c)| (id.clone(), c.browser)).collect();
        out.sort();
        out
    }

    fn primary_client(&self) -> Option<(String, u64, &'static str, mpsc::UnboundedSender<String>)> {
        let clients = self.clients.lock().unwrap();
        if clients.is_empty() {
            return None;
        }
        let mut primary = self.primary.lock().unwrap();
        let chrome = clients.iter().find(|(_, c)| c.browser == "Google Chrome");
        let chosen_id = match primary.as_ref().and_then(|id| clients.get(id).map(|c| (id, c))) {
            Some((id, c)) if c.browser == "Google Chrome" || chrome.is_none() => id.clone(),
            _ => chrome
                .or_else(|| clients.iter().min_by_key(|(_, c)| c.connected_at))
                .map(|(id, _)| id.clone())?,
        };
        *primary = Some(chosen_id.clone());
        let c = clients.get(&chosen_id)?;
        Some((chosen_id, c.conn_id, c.browser, c.tx.clone()))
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
        {
            let mut clients = self.clients.lock().unwrap();
            if clients.get(client_id).is_some_and(|c| c.conn_id == conn_id) {
                clients.remove(client_id);
            }
        }
        let stale: Vec<oneshot::Sender<Result<Value, String>>> = {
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
                return Err("操作已取消".into());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("Chrome 扩展执行 {op} 超时；请先查看页面状态，不要盲目重放"));
            }
            let slice = if cancelled.is_some() {
                remaining.min(Duration::from_millis(120))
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

pub(crate) fn timeout_for_request(op: &str, args: &Value) -> Duration {
    match op {
        "act" => {
            let wait_ms: u64 = args["steps"]
                .as_array()
                .map(|steps| {
                    steps
                        .iter()
                        .filter(|s| s["op"].as_str() == Some("wait"))
                        .map(|s| s["ms"].as_u64().unwrap_or(250).min(10_000))
                        .sum()
                })
                .unwrap_or(0)
                .min(60_000);
            Duration::from_secs(25) + Duration::from_millis(wait_ms)
        }
        "view" | "open" | "goto" | "reload" | "cookies_import" => Duration::from_secs(25),
        "eval" if args["withView"] == true => Duration::from_secs(15),
        _ => Duration::from_secs(10),
    }
}

pub(crate) fn init(app: &AppHandle) {
    let bridge = Arc::new(ExtBridge::new());
    let _ = bridge.app.set(app.clone());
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
    bridge(app).prefer_headless.store(enabled, Ordering::Relaxed);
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

pub(crate) fn primary_browser(app: &AppHandle) -> Option<&'static str> {
    bridge(app).primary_client().map(|(_, _, b, _)| b)
}

pub(crate) fn live_browsers(app: &AppHandle) -> Vec<String> {
    bridge(app).live_clients().into_iter().map(|(_, b)| b.to_string()).collect()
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
    let _ = ensure_listening(app).await;
    let state = bridge(app);
    let Some((_, conn_id, _, tx)) = state.primary_client() else {
        return Err("Chrome 扩展未连接；请在 Chrome 中加载 Nova Chrome 扩展，或开启「无头浏览器」开关".into());
    };
    let timeout = timeout_for_request(op, &args);
    state.call_client(conn_id, &tx, op, args, timeout, cancelled).await
}

pub(crate) async fn export_cookies(app: &AppHandle) -> Result<Vec<Value>, String> {
    let res = request(app, "cookies_export", json!({})).await?;
    Ok(res["cookies"].as_array().cloned().unwrap_or_default())
}

pub(crate) async fn export_origin_storage(app: &AppHandle, origin: &str) -> Result<Vec<Vec<String>>, String> {
    let res = request(app, "origin_storage_export", json!({ "origin": origin })).await?;
    let pairs = res["pairs"]
        .as_array()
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
        .unwrap_or_default();
    Ok(pairs)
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
    for (id, conn_id, browser, tx) in list {
        let status = state
            .call_client(conn_id, &tx, "status", json!({}), Duration::from_secs(3), None)
            .await
            .unwrap_or(Value::Null);
        out.push(json!({
            "clientId": id,
            "browser": browser,
            "version": status["version"],
            "incognitoAllowed": status["incognitoAllowed"] == true,
        }));
    }
    out
}

/// Fetches status once per connected extension, reloads any outdated ones, and returns `(upgraded, current_statuses)`
/// so callers don't repeat `status` RPCs 3 times.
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
    let mut upgraded = Vec::new();
    let mut statuses = Vec::with_capacity(list.len());
    for (id, conn_id, browser, tx) in list {
        let status = state
            .call_client(conn_id, &tx, "status", json!({}), Duration::from_secs(3), None)
            .await
            .unwrap_or(Value::Null);
        if status["version"].as_str() != target_ver.as_deref() {
            if state.call_client(conn_id, &tx, "reload_ext", json!({}), Duration::from_secs(3), None).await.is_ok() {
                state.disconnect_client(&id, conn_id);
                upgraded.push(json!(browser));
                continue;
            }
        }
        statuses.push(json!({
            "clientId": id,
            "browser": browser,
            "version": status["version"],
            "incognitoAllowed": status["incognitoAllowed"] == true,
        }));
    }
    if !upgraded.is_empty() {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        statuses = extension_statuses(app).await;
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
    Ok(port)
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

fn browser_name(ua: &str) -> &'static str {
    if ua.contains("Edg/") { "Microsoft Edge" }
    else if ua.contains("OPR/") { "Opera" }
    else if ua.contains("Chrome/") { "Google Chrome" }
    else { "Chrome" }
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
        serve_http(stream).await
    }
}

async fn serve_ws(stream: tokio::net::TcpStream, state: Arc<ExtBridge>) -> Result<(), String> {
    let expected_origin = format!("chrome-extension://{EXTENSION_ID}");
    let mut client_id = String::new();
    let mut client_runtime_hash = String::new();
    let mut browser: &'static str = "Google Chrome";

    let ws = tokio_tungstenite::accept_hdr_async(stream, |req: &Request, res: Response| {
        let origin = req
            .headers()
            .get("origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if origin != expected_origin {
            return Err(ErrorResponse::new(Some("Invalid extension origin".into())));
        }
        let ua = req
            .headers()
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        browser = browser_name(ua);
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some(v) = pair.strip_prefix("clientId=") {
                    client_id = v.to_string();
                } else if let Some(v) = pair.strip_prefix("runtimeHash=") {
                    client_runtime_hash = v.to_string();
                }
            }
        }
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

    // Send hello with bundled version + hash-negotiated page_runtime.js (skips 62KB when cached).
    let rhash = runtime_hash();
    let hello = if client_runtime_hash == rhash {
        json!({
            "type": "hello",
            "version": bundled_version(),
            "runtimeHash": rhash,
            "runtimeCached": true,
        })
    } else {
        json!({
            "type": "hello",
            "version": bundled_version(),
            "runtimeHash": rhash,
            "runtime": PAGE_RUNTIME,
        })
    };
    let _ = tx.send(hello.to_string());

    state.clients.lock().unwrap().insert(
        client_id.clone(),
        WsClient { conn_id, tx: tx.clone(), browser, connected_at: Instant::now() },
    );

    let writer = tauri::async_runtime::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Ok(Some(Ok(msg))) = tokio::time::timeout(WS_READ_TIMEOUT, source.next()).await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
        match val["type"].as_str().unwrap_or_default() {
            "ping" => {
                let _ = tx.send(r#"{"type":"pong"}"#.to_string());
            }
            "reply" => {
                if let Some(id) = val["id"].as_str() {
                    if let Some((_, sender)) = state.pending.lock().unwrap().remove(id) {
                        let res = if let Some(err) = val["error"].as_str() {
                            Err(err.to_string())
                        } else {
                            Ok(val["result"].clone())
                        };
                        let _ = sender.send(res);
                    }
                }
            }
            "miniapp_triggers" => {
                if let Some(id) = val["id"].as_str() {
                    let reply = json!({
                        "type": "host_reply",
                        "id": id,
                        "result": { "triggers": crate::miniapp_window::browser_triggers() }
                    });
                    let _ = tx.send(reply.to_string());
                }
            }
            "miniapp_launch" => {
                if let Some(id) = val["id"].as_str().map(str::to_string) {
                    let tx = tx.clone();
                    let app = state.app.get().cloned();
                    let body = val.clone();
                    tauri::async_runtime::spawn(async move {
                        let outcome = match app {
                            Some(ref app) => crate::miniapp_window::browser_launch(app, &body).await,
                            None => Err("Nova 尚未就绪".into()),
                        };
                        let reply = match outcome {
                            Ok(()) => json!({"type": "host_reply", "id": id, "result": {"ok": true}}),
                            Err(err) => json!({"type": "host_reply", "id": id, "error": err}),
                        };
                        let _ = tx.send(reply.to_string());
                    });
                }
            }
            _ => {}
        }
    }

    writer.abort();
    state.disconnect_client(&client_id, conn_id);
    Ok(())
}

/// Lightweight HTTP handler for `/health` pre-connect probes (so the extension only opens
/// WebSockets to live Nova ports instead of spamming Chrome's extension error log) and the
/// legacy 0.1.x `/pair` + `/poll` upgrade shim.
async fn serve_http(mut stream: tokio::net::TcpStream) -> Result<(), String> {
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf))
        .await
        .map_err(|_| "http read timeout")?
        .map_err(|e| e.to_string())?;
    let head = std::str::from_utf8(&buf[..n]).unwrap_or_default();
    let header_block = head.split("\r\n\r\n").next().unwrap_or(head);
    let expected = format!("chrome-extension://{EXTENSION_ID}");
    let origin_header = header_block.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("origin").then(|| v.trim())
    });
    let valid_origin = origin_header == Some(expected.as_str());
    let is_health = head.starts_with("GET /health ") || head.starts_with("GET /health?");
    let (status, body) = if is_health {
        if origin_header.is_some() && !valid_origin {
            (StatusCode::FORBIDDEN, json!({"error": "Invalid origin"}))
        } else {
            (StatusCode::OK, json!({"ok": true, "app": "nova", "version": bundled_version()}))
        }
    } else if !valid_origin {
        (StatusCode::FORBIDDEN, json!({"error": "Invalid origin"}))
    } else if head.starts_with("OPTIONS ") {
        (StatusCode::OK, json!({}))
    } else if head.starts_with("POST /pair ") {
        (StatusCode::OK, json!({"token": "upgrade-token-000000000000000000000000"}))
    } else if head.starts_with("POST /poll ") {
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
    let candidates: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|key| std::env::var_os(key))
        .map(|base| PathBuf::from(base).join(r"Google\Chrome\Application\chrome.exe"))
        .collect();
    #[cfg(target_os = "macos")]
    let candidates = vec![PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .flat_map(|dir| ["google-chrome", "google-chrome-stable"].map(|name| dir.join(name)))
        .collect();
    candidates.into_iter().find(|path| path.is_file())
}

pub(crate) fn bundled_version() -> Option<String> {
    serde_json::from_str::<Value>(EXTENSION_FILES[0].1)
        .ok()
        .and_then(|m| m["version"].as_str().map(String::from))
}

pub(crate) fn release_extension(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .state::<crate::AppState>()
        .config_dir
        .join("chrome-extension")
        .join("nova-chrome");
    std::fs::create_dir_all(&dir).map_err(|e| format!("释放 Chrome 扩展失败：{e}"))?;
    for (name, content) in EXTENSION_FILES {
        std::fs::write(dir.join(name), content).map_err(|e| format!("释放 Chrome 扩展失败：{e}"))?;
    }
    Ok(dir)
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

        // 5. Dynamic timeout accounts for wait steps in act
        let dyn_t = timeout_for_request("act", &json!({"steps": [{"op": "wait", "ms": 8000}, {"op": "wait", "ms": 5000}]}));
        assert_eq!(dyn_t, Duration::from_secs(38));

        drop(ws2);
        server.abort();
    }
}
