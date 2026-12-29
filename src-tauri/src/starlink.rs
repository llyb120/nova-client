//! Starlink：A 机前端透明操作 B 机 Nova 后端（Tauri IPC 全量转发）。
//!
//! 前端与 Rust 的三条链路都被搬到中转站的同一条全双工 WebSocket 上：
//!   - **Commands**：A 侧拦截 `main` webview 的 invoke，原样发给 B；B 用
//!     `Webview::on_message` 直接投给本机命令表（零命令重写），再把响应回传。
//!   - **Channels**：B 扫描 invoke payload 里的 `__CHANNEL__:<id>`，换成本地合成 id
//!     （`0x8000_0000` 起）；`Builder::channel_interceptor` 命中合成 id 时把消息推回 A。
//!   - **Events**：A 的 `listen` 改为向 B 订阅，B 用 `app.listen_any` 旁听并推回。
//!
//! 帧格式是 `{op, clientId, ...}`；`clientId` 是唯一由中转站解释的字段（定向/广播）。

pub(crate) mod bots;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::http::{header::HeaderName, HeaderMap, HeaderValue};
use tauri::ipc::{CallbackFn, Invoke, InvokeBody, InvokeError, InvokeResponse, InvokeResponseBody};
use tauri::webview::InvokeRequest;
use tauri::{AppHandle, Emitter, Listener, Manager, State, Webview};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::WebSocketStream;

pub const EVENT_STATE: &str = "starlink:state";
pub const EVENT_HOST_STATUS: &str = "starlink:host-status";
pub const EVENT_REMOTE_EVENT: &str = "starlink:remote-event";
pub const EVENT_CHANNEL: &str = "starlink:channel";

const CHANNEL_PREFIX: &str = "__CHANNEL__:";
/// 合成 channel id 起点：本机 transformCallback 的 id 是 u32 随机值，高位段留给自己，
/// 命中即说明这条 channel 属于远端。
const SYNTHETIC_CHANNEL_BASE: u32 = 0x8000_0000;
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const COMPRESS_MIN_BYTES: usize = 1024;
const BINARY_ENVELOPE_MAGIC: [u8; 2] = *b"NV";
const BINARY_ENVELOPE_MAX_HEADER: usize = 64 * 1024;
const WEB_ASSET_CHUNK_THRESHOLD: usize = 256 * 1024;
const WEB_ASSET_CHUNK_SIZE: usize = 128 * 1024;
const CHANNEL_BATCH_WINDOW: Duration = Duration::from_millis(16);
const CHANNEL_BATCH_MAX_ITEMS: usize = 32;
const CHANNEL_BATCH_MAX_BYTES: usize = 32 * 1024;
const ASSET_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// 跨机传输的单文件上限（base64 后仍要能装进一帧）。
const LOCAL_FILE_MAX_BYTES: u64 = 20 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
const CLIENT_ASSET_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const RECONNECT_DELAYS_SECS: [u64; 4] = [1, 2, 5, 10];


/// 只能在 A 本机执行的命令：窗口/剪贴板/本机文件，以及 Starlink 自身的控制面。
/// `starlink_browse_dir` 是例外——它必须在目标机上跑。
const LOCAL_ONLY_COMMANDS: &[&str] = &[
    "nova_recent_provider_responses",
    "starlink_status",
    "starlink_connect",
    "starlink_disconnect",
    "starlink_publish_window_tabs",
    "starlink_claim_bot",
    "starlink_finish_bot",
    "starlink_claim_tab_edit",
    "starlink_finish_tab_edit",
    "starlink_set_host_enabled",
    "starlink_pairing_code",
    "starlink_subscribe",
    "starlink_unsubscribe",
    "starlink_emit",
    "start_window_drag",
    "show_main_window",
    "set_window_background_color",
    "minimize_window",
    "toggle_window_maximize",
    "get_window_layout",
    "set_window_layout",
    "clipboard_image",
    "clipboard_file_paths",
    "read_local_attachment",
    "open_url",
    "take_restore_thread",
    "take_restore_bots",
    "signature_pending",
    "meteor_set_shortcut_recording",
    // 跨机文件读写：原生文件框在 A，字节必须在 A 落盘/读取。
    "starlink_read_local_file",
    "starlink_write_local_file",
];

type WsSocket = WebSocketStream<reqwest::Upgraded>;

#[derive(Clone)]
pub struct StarlinkState {
    pub client: Arc<StarlinkClient>,
    pub host: Arc<StarlinkHost>,
}

impl StarlinkState {
    pub fn new() -> Self {
        Self {
            client: Arc::new(StarlinkClient::new()),
            host: Arc::new(StarlinkHost::new()),
        }
    }
}

impl Default for StarlinkState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostStatus {
    pub enabled: bool,
    pub connected: bool,
    pub clients: usize,
    pub name: String,
    pub has_token: bool,
    pub last_error: Option<String>,
}

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct StarlinkStatus {
    pub active: bool,
    /// disconnected / connecting / connected / reconnecting
    pub state: String,
    pub server: String,
    pub target_id: String,
    pub host_name: String,
    pub host_version: String,
    pub last_error: Option<String>,
    /// 本机中转站地址与已记住的 Starlink 地址，供设置页带出默认值。
    pub local_relay_server: String,
    pub local_starlink_server: String,
    pub host: HostStatus,
}

// ---------------------------------------------------------------- A 侧：client

enum Pending {
    Invoke(oneshot::Sender<Result<InvokeResponseBody, InvokeError>>),
    Asset(oneshot::Sender<Result<(String, Vec<u8>), String>>),
}

struct ClientSession {
    out: mpsc::UnboundedSender<HostOutMsg>,
    generation: u64,
}

/// 桌面端接入方（A 机）远程图片 32 MiB 内存 LRU 缓存，滚动/切会话免重复跨网拉取。
struct ClientAssetCache {
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<String, (String, Vec<u8>)>,
    order: VecDeque<String>,
}

impl ClientAssetCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<(String, Vec<u8>)> {
        let value = self.entries.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|item| item == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_string());
        Some(value)
    }

    fn put(&mut self, key: String, mime: String, bytes: Vec<u8>) {
        let size = bytes.len();
        if size > self.max_bytes {
            return;
        }
        if let Some((_, prev)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.len());
            if let Some(pos) = self.order.iter().position(|item| item == &key) {
                self.order.remove(pos);
            }
        }
        self.total_bytes += size;
        self.order.push_back(key.clone());
        self.entries.insert(key, (mime, bytes));
        while self.total_bytes > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, removed)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.len());
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

pub struct StarlinkClient {
    active: AtomicBool,
    relay_binary: AtomicBool,
    generation: AtomicU64,
    state: Mutex<String>,
    server: Mutex<String>,
    target_id: Mutex<String>,
    host_name: Mutex<String>,
    host_version: Mutex<String>,
    last_error: Mutex<Option<String>>,
    session: Mutex<Option<ClientSession>>,
    task: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    pending: Mutex<HashMap<u64, Pending>>,
    asset_cache: Mutex<ClientAssetCache>,
    next_id: AtomicU64,
    subscribed: Mutex<HashSet<String>>,
}

impl StarlinkClient {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            relay_binary: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            state: Mutex::new("disconnected".into()),
            server: Mutex::new(String::new()),
            target_id: Mutex::new(String::new()),
            host_name: Mutex::new(String::new()),
            host_version: Mutex::new(String::new()),
            last_error: Mutex::new(None),
            session: Mutex::new(None),
            task: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            asset_cache: Mutex::new(ClientAssetCache::new(CLIENT_ASSET_CACHE_MAX_BYTES)),
            next_id: AtomicU64::new(1),
            subscribed: Mutex::new(HashSet::new()),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn session_out(&self) -> Option<mpsc::UnboundedSender<HostOutMsg>> {
        self.session.lock().unwrap().as_ref().map(|session| session.out.clone())
    }

    fn send(&self, frame: Value) -> bool {
        self.session_out()
            .is_some_and(|out| out.send(HostOutMsg::Json(frame)).is_ok())
    }

    fn status(&self, app: &AppHandle) -> StarlinkStatus {
        let state = app.state::<crate::AppState>();
        let (local_relay_server, local_starlink_server) = {
            let settings = state.settings.lock().unwrap();
            (
                crate::relay::resolve_relay_server(&settings.relay_server),
                settings.starlink_server.clone(),
            )
        };
        StarlinkStatus {
            active: self.is_active(),
            state: self.state.lock().unwrap().clone(),
            server: self.server.lock().unwrap().clone(),
            target_id: self.target_id.lock().unwrap().clone(),
            host_name: self.host_name.lock().unwrap().clone(),
            host_version: self.host_version.lock().unwrap().clone(),
            last_error: self.last_error.lock().unwrap().clone(),
            local_relay_server,
            local_starlink_server,
            host: app.state::<StarlinkState>().host.status(app),
        }
    }

    fn emit_state(&self, app: &AppHandle) {
        let _ = app.emit_to("main", EVENT_STATE, self.status(app));
    }

    fn set_state(&self, app: Option<&AppHandle>, state: &str) {
        *self.state.lock().unwrap() = state.to_string();
        // 手机不能靠 is_active 守卫：断开时 active 已经置 false，前端仍需收到 disconnected。
        if let Some(app) = app {
            self.emit_state(app);
        }
    }

    /// 连接握手通过后激活：此后 `main` webview 的 invoke 全部转发到目标机。
    async fn connect(self: &Arc<Self>, app: &AppHandle, server: String, token: String) -> Result<StarlinkStatus, String> {
        self.shutdown_session(app);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *self.server.lock().unwrap() = server.clone();
        *self.target_id.lock().unwrap() = target_id(&token);
        *self.host_name.lock().unwrap() = String::new();
        *self.host_version.lock().unwrap() = String::new();
        *self.last_error.lock().unwrap() = None;
        self.set_state(Some(app), "connecting");

        let (report_tx, report_rx) = oneshot::channel::<Result<(), String>>();
        let client = self.clone();
        let task = tauri::async_runtime::spawn(client_loop(
            app.clone(),
            client,
            server,
            token,
            generation,
            Some(report_tx),
        ));
        {
            let mut slot = self.task.lock().unwrap();
            if let Some(previous) = slot.replace(task) {
                previous.abort();
            }
        }
        match timeout(CONNECT_TIMEOUT + Duration::from_secs(5), report_rx).await {
            Ok(Ok(Ok(()))) => Ok(self.status(app)),
            Ok(Ok(Err(error))) => {
                self.shutdown_session(app);
                Err(error)
            }
            Ok(Err(_)) => {
                self.shutdown_session(app);
                Err("连接 Starlink 失败：握手未完成".into())
            }
            Err(_) => {
                self.shutdown_session(app);
                Err("连接 Starlink 超时，请检查中转站地址与目标机是否在线".into())
            }
        }
    }

    /// 断开：中止连接循环、清空订阅与挂起请求，恢复本机模式。
    fn shutdown_session(&self, app: &AppHandle) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
        *self.session.lock().unwrap() = None;
        self.relay_binary.store(false, Ordering::Relaxed);
        self.active.store(false, Ordering::SeqCst);
        self.subscribed.lock().unwrap().clear();
        self.asset_cache.lock().unwrap().clear();
        self.fail_pending("Starlink 连接已断开");
        self.set_state(Some(app), "disconnected");
    }

    fn fail_pending(&self, message: &str) {
        let pending: Vec<Pending> = {
            let mut map = self.pending.lock().unwrap();
            map.drain().map(|(_, value)| value).collect()
        };
        for entry in pending {
            match entry {
                Pending::Invoke(tx) => {
                    let _ = tx.send(Err(InvokeError::from(message)));
                }
                Pending::Asset(tx) => {
                    let _ = tx.send(Err(message.to_string()));
                }
            }
        }
    }

    fn install_session(&self, out: mpsc::UnboundedSender<HostOutMsg>, generation: u64) {
        *self.session.lock().unwrap() = Some(ClientSession { out, generation });
    }

    fn clear_session(&self, generation: u64) {
        let mut session = self.session.lock().unwrap();
        if session.as_ref().is_some_and(|item| item.generation == generation) {
            *session = None;
            self.relay_binary.store(false, Ordering::Relaxed);
        }
    }

    fn mark_connected(&self, app: &AppHandle, ready: &Value) {
        if let Some(name) = ready.get("hostName").and_then(Value::as_str) {
            *self.host_name.lock().unwrap() = name.to_string();
        }
        if let Some(version) = ready.get("hostVersion").and_then(Value::as_str) {
            *self.host_version.lock().unwrap() = version.to_string();
        }
        let bin_ok = ready.get("binaryEnvelope").and_then(Value::as_bool).unwrap_or(false);
        self.relay_binary.store(bin_ok, Ordering::Relaxed);
        *self.last_error.lock().unwrap() = None;
        self.active.store(true, Ordering::SeqCst);
        self.set_state(Some(app), "connected");
    }

    /// 自动订阅：前端注册过的远端事件在重连后重新订阅。
    fn resubscribe(&self) {
        let events: Vec<String> = self.subscribed.lock().unwrap().iter().cloned().collect();
        for event in events {
            let _ = self.send(json!({"op": "subscribe", "event": event}));
        }
    }

    pub fn subscribe(&self, event: &str) -> Result<(), String> {
        if !valid_event_name(event) {
            return Err("事件名无效".into());
        }
        let first = self.subscribed.lock().unwrap().insert(event.to_string());
        if first && self.is_active() {
            let _ = self.send(json!({"op": "subscribe", "event": event}));
        }
        Ok(())
    }

    pub fn unsubscribe(&self, event: &str) {
        if self.subscribed.lock().unwrap().remove(event) && self.is_active() {
            let _ = self.send(json!({"op": "unsubscribe", "event": event}));
        }
    }

    pub fn emit(&self, event: &str, payload: Value) -> Result<(), String> {
        if !valid_event_name(event) {
            return Err("事件名无效".into());
        }
        if self.is_active() {
            let _ = self.send(json!({"op": "emit", "event": event, "payload": payload}));
        }
        Ok(())
    }

    /// 拦截 `main` webview 的 invoke：命中就转发到目标机并异步回填，未命中交回本机命令表。
    pub fn maybe_forward_invoke(&self, invoke: Invoke<tauri::Wry>) -> Result<(), Invoke<tauri::Wry>> {
        if !self.is_active() || invoke.message.webview_ref().label() != "main" {
            return Err(invoke);
        }
        let cmd = invoke.message.command().to_string();
        // `plugin:*` 是宿主进程自己的一套机制：窗口/托盘/菜单、事件注册表、原生对话框、
        // resource rid 都只属于 A，转发到 B 会让「最大化按钮去动目标机的窗口」之类行为直接失效。
        // 需要落到 B 的两项（图片资源地址、版本号）分别由 coreShim / appShim 单独接管。
        if cmd.starts_with("plugin:") || LOCAL_ONLY_COMMANDS.contains(&cmd.as_str()) {
            return Err(invoke);
        }
        // `report_activity` 需要转发给目标机以开启对应会话的实时推流，同时也顺带刷新本机活跃时间戳。
        if cmd == "report_activity" {
            *invoke.message.webview_ref().state::<crate::AppState>().last_activity_ms.lock().unwrap() =
                crate::threads::now_ms();
        }
        // 激活状态下绝不在 A 机悄悄执行远端命令：重连中直接拒绝，避免动到本机文件/会话。
        let Some(out) = self.session_out() else {
            invoke.resolver.reject("Starlink 正在重连中，未在目标机执行");
            return Ok(());
        };
        let headers = headers_to_json(invoke.message.headers());
        let id = self.next_request_id();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, Pending::Invoke(tx));
        let out_msg = match invoke.message.payload() {
            InvokeBody::Json(value) => {
                let mut frame = json!({"op": "invoke", "id": id, "cmd": cmd, "payload": value.clone()});
                if !headers.is_empty() {
                    frame["headers"] = Value::Object(headers.into_iter().collect());
                }
                HostOutMsg::Json(frame)
            }
            InvokeBody::Raw(bytes) => {
                let mut frame = json!({"op": "invoke", "id": id, "cmd": cmd, "payload": Value::Null});
                if !headers.is_empty() {
                    frame["headers"] = Value::Object(headers.into_iter().collect());
                }
                if self.relay_binary.load(Ordering::Relaxed) {
                    HostOutMsg::BinaryEnvelope {
                        header: frame,
                        body: bytes.clone(),
                    }
                } else {
                    frame["rawBodyBase64"] =
                        Value::String(base64::engine::general_purpose::STANDARD.encode(bytes));
                    HostOutMsg::Json(frame)
                }
            }
        };
        if out.send(out_msg).is_err() {
            self.pending.lock().unwrap().remove(&id);
            invoke.resolver.reject("Starlink 正在重连中，未在目标机执行");
            return Ok(());
        }
        invoke.resolver.respond_async_serialized(async move {
            match rx.await {
                Ok(Ok(body)) => Ok(body),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(InvokeError::from("Starlink 连接已中断，请重试")),
            }
        });
        Ok(())
    }

    async fn request_asset(&self, path: String) -> Result<(String, Vec<u8>), String> {
        if let Some(cached) = self.asset_cache.lock().unwrap().get(&path) {
            return Ok(cached);
        }
        let id = self.next_request_id();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, Pending::Asset(tx));
        if !self.send(json!({"op": "asset", "id": id, "path": path})) {
            self.pending.lock().unwrap().remove(&id);
            return Err("Starlink 未连接".into());
        }
        match timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(Ok((mime, bytes)))) => {
                self.asset_cache
                    .lock()
                    .unwrap()
                    .put(path, mime.clone(), bytes.clone());
                Ok((mime, bytes))
            }
            Ok(Ok(Err(error))) => Err(error),
            Ok(Err(_)) => Err("Starlink 连接已中断".into()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err("读取目标机文件超时".into())
            }
        }
    }

    pub async fn handle_asset_protocol(&self, path: String) -> tauri::http::Response<Vec<u8>> {
        match self.request_asset(path).await {
            Ok((mime, bytes)) => tauri::http::Response::builder()
                .status(200)
                .header("Content-Type", mime)
                .header("Access-Control-Allow-Origin", "*")
                .header("Cache-Control", "private, max-age=300")
                .body(bytes)
                .unwrap_or_default(),
            Err(error) => tauri::http::Response::builder()
                .status(404)
                .header("Content-Type", "text/plain; charset=utf-8")
                .header("Access-Control-Allow-Origin", "*")
                .body(error.into_bytes())
                .unwrap_or_default(),
        }
    }

    fn handle_frame(&self, app: &AppHandle, frame: Value, binary: Option<Vec<u8>>) {
        match frame.get("op").and_then(Value::as_str).unwrap_or_default() {
            "invoke.res" => {
                let Some(id) = frame.get("id").and_then(Value::as_u64) else { return };
                let reply = if frame.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    match frame.get("kind").and_then(Value::as_str) {
                        Some("raw") => {
                            let bytes = match binary {
                                Some(bytes) => bytes,
                                None => frame
                                    .get("dataBase64")
                                    .and_then(Value::as_str)
                                    .and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok())
                                    .unwrap_or_default(),
                            };
                            Ok(InvokeResponseBody::Raw(bytes))
                        }
                        _ => Ok(InvokeResponseBody::Json(
                            frame.get("data").and_then(Value::as_str).unwrap_or("null").to_string(),
                        )),
                    }
                } else {
                    Err(InvokeError(
                        frame
                            .get("error")
                            .cloned()
                            .filter(|value| !value.is_null())
                            .unwrap_or_else(|| json!("目标机执行失败")),
                    ))
                };
                if let Some(Pending::Invoke(tx)) = self.pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(reply);
                }
            }
            "asset.res" => {
                let Some(id) = frame.get("id").and_then(Value::as_u64) else { return };
                let reply = if frame.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    let mime = frame
                        .get("mime")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_string();
                    let bytes = match binary {
                        Some(bytes) => Some(bytes),
                        None => frame
                            .get("dataBase64")
                            .and_then(Value::as_str)
                            .and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok()),
                    };
                    match bytes {
                        Some(bytes) => Ok((mime, bytes)),
                        None => Err("目标机返回的图片数据无效".to_string()),
                    }
                } else {
                    Err(frame
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("无法读取目标机文件")
                        .to_string())
                };
                if let Some(Pending::Asset(tx)) = self.pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(reply);
                }
            }
            "event" => {
                let _ = app.emit_to(
                    "main",
                    EVENT_REMOTE_EVENT,
                    json!({
                        "event": frame.get("event").cloned().unwrap_or(Value::Null),
                        "id": frame.get("id").cloned().unwrap_or(Value::from(0)),
                        "payload": frame.get("payload").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
            "channel" => {
                emit_channel_item(app, &frame);
            }
            "channel.batch" => {
                if let Some(items) = frame.get("items").and_then(Value::as_array) {
                    for item in items {
                        emit_channel_item(app, item);
                    }
                }
            }
            "error" => {
                let message = frame
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("目标机报告错误")
                    .to_string();
                *self.last_error.lock().unwrap() = Some(message);
                self.emit_state(app);
            }
            _ => {}
        }
    }
}

fn emit_channel_item(app: &AppHandle, item: &Value) {
    let _ = app.emit_to(
        "main",
        EVENT_CHANNEL,
        json!({
            "chId": item.get("chId").cloned().unwrap_or(Value::Null),
            "index": item.get("index").cloned().unwrap_or(Value::from(0)),
            "kind": item.get("kind").cloned().unwrap_or(Value::from("json")),
            "data": item.get("data").cloned().unwrap_or(Value::Null),
            "dataBase64": item.get("dataBase64").cloned().unwrap_or(Value::Null),
        }),
    );
}

async fn client_loop(
    app: AppHandle,
    client: Arc<StarlinkClient>,
    server: String,
    token: String,
    generation: u64,
    mut report: Option<oneshot::Sender<Result<(), String>>>,
) {
    let mut attempt = 0usize;
    loop {
        if client.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        match client_session(&app, &client, &server, &token, generation, &mut report).await {
            Ok(()) => {
                if let Some(report) = report.take() {
                    let _ = report.send(Err("Starlink 连接已关闭".into()));
                }
                return;
            }
            Err(error) => {
                // 首轮握手失败直接反馈给连接命令：401/503 不会自己变好，不进重连循环。
                if let Some(report) = report.take() {
                    let _ = report.send(Err(error));
                    return;
                }
                *client.last_error.lock().unwrap() = Some(error);
                client.fail_pending("Starlink 连接已中断，请重试");
                client.set_state(Some(&app), "reconnecting");
            }
        }
        let delay = RECONNECT_DELAYS_SECS[attempt.min(RECONNECT_DELAYS_SECS.len() - 1)];
        attempt += 1;
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}

async fn client_session(
    app: &AppHandle,
    client: &Arc<StarlinkClient>,
    server: &str,
    token: &str,
    generation: u64,
    report: &mut Option<oneshot::Sender<Result<(), String>>>,
) -> Result<(), String> {
    let socket = open_socket(
        server,
        token,
        "/v2/starlink/client",
        vec![
            ("X-Relay-Version", app.package_info().version.to_string()),
            ("X-Starlink-Caps", "bin,batch".to_string()),
        ],
    )
    .await?;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<HostOutMsg>();
    client.install_session(out_tx, generation);
    let result = client_socket_loop(app, client, socket, &mut out_rx, generation, report).await;
    client.clear_session(generation);
    result
}

async fn client_socket_loop(
    app: &AppHandle,
    client: &Arc<StarlinkClient>,
    socket: WsSocket,
    out_rx: &mut mpsc::UnboundedReceiver<HostOutMsg>,
    generation: u64,
    report: &mut Option<oneshot::Sender<Result<(), String>>>,
) -> Result<(), String> {
    let (mut sink, mut stream) = socket.split();
    let first = timeout(CONNECT_TIMEOUT, stream.next())
        .await
        .map_err(|_| "连接 Starlink 超时，请检查中转站地址与目标机是否在线".to_string())?
        .ok_or("Starlink 连接在握手前关闭")?
        .map_err(|error| format!("连接 Starlink 失败：{error}"))?;
    let ready = decode_ws_msg(first)?;
    if ready.get("op").and_then(Value::as_str) != Some("ready") {
        return Err("目标机未返回 Starlink 握手信息".into());
    }
    client.mark_connected(app, &ready);
    client.resubscribe();
    if let Some(report) = report.take() {
        let _ = report.send(Ok(()));
    }
    loop {
        if client.generation.load(Ordering::SeqCst) != generation {
            return Ok(());
        }
        tokio::select! {
            message = stream.next() => {
                let message = message.ok_or("Starlink 连接已关闭")?.map_err(|error| error.to_string())?;
                match message {
                    Message::Ping(_) => {
                        let _ = sink.flush().await;
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => return Err("Starlink 连接已关闭".into()),
                    message => {
                        let decoded = decode_ws_envelope(message)?;
                        client.handle_frame(app, decoded.frame, decoded.binary);
                    }
                }
            }
            Some(msg) = out_rx.recv() => {
                let zero_decompress = client.relay_binary.load(Ordering::Relaxed);
                let message = encode_out_msg(&msg, zero_decompress)?;
                timeout(WRITE_TIMEOUT, sink.send(message))
                    .await
                    .map_err(|_| "Starlink 发送超时".to_string())?
                    .map_err(|error| format!("Starlink 发送失败：{error}"))?;
            }
        }
    }
}

// ---------------------------------------------------------------- B 侧：host

enum HostOutMsg {
    Json(Value),
    BinaryEnvelope { header: Value, body: Vec<u8> },
}

#[derive(Default, Clone, Copy)]
struct ClientCaps {
    tabs: TabSession,
    binary: bool,
    batch: bool,
}

#[derive(Default)]
struct ChannelBatchBuf {
    items: Vec<Value>,
    bytes: usize,
}

struct HostConn {
    /// 高优先级通道：控制面、invoke JSON 响应、事件与终端输出，始终优先出队。
    high_tx: mpsc::UnboundedSender<HostOutMsg>,
    /// 低优先级通道：大体积静态资源（web.asset 分片、远程图片），避免队头阻塞交互帧。
    low_tx: mpsc::UnboundedSender<HostOutMsg>,
}

struct ChannelBinding {
    client_id: String,
    client_cb: u32,
}

struct EventSub {
    clients: HashSet<String>,
    event_id: Option<tauri::EventId>,
    listening: bool,
}

/// Latest-wins coalescing queue for high-frequency `headless:frame` events forwarded over Starlink
/// so slow mobile links never backlog hundreds of megabytes of stale JPEGs or starve `high_tx` RPCs.
#[derive(Default)]
struct HeadlessFrameQueue {
    latest: HashMap<(String, String), Value>,
    order: VecDeque<(String, String)>,
}

impl HeadlessFrameQueue {
    const MAX_KEYS: usize = 64;

    fn enqueue(&mut self, client_id: &str, scope: &str, frame: Value) {
        let key = (client_id.to_string(), scope.to_string());
        if let Some(slot) = self.latest.get_mut(&key) {
            *slot = frame;
            return;
        }
        if self.latest.len() >= Self::MAX_KEYS {
            if let Some(evicted) = self.order.pop_front() {
                self.latest.remove(&evicted);
            }
        }
        self.latest.insert(key.clone(), frame);
        self.order.push_back(key);
    }

    fn pop_next(&mut self) -> Option<Value> {
        while let Some(key) = self.order.pop_front() {
            if let Some(frame) = self.latest.remove(&key) {
                return Some(frame);
            }
        }
        None
    }

    fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }

    fn remove_client(&mut self, client_id: &str) {
        self.latest.retain(|(cid, _), _| cid != client_id);
        self.order.retain(|(cid, _)| cid != client_id);
    }

    fn clear(&mut self) {
        self.latest.clear();
        self.order.clear();
    }
}

/// 确实由 `register_channel` 分配过、随后被移除的合成 channel。
/// 只有这些 ID 的残留帧该被吞掉：本机 `new Channel()` 的随机 u32 有一半 ≥ `SYNTHETIC_CHANNEL_BASE`，
/// 绝不能因为高位就当成远端 channel 拦下（否则本机终端会白屏）。
#[derive(Default)]
struct RetiredChannels {
    set: HashSet<u32>,
    order: std::collections::VecDeque<u32>,
}

impl RetiredChannels {
    const LIMIT: usize = 4096;

    fn insert(&mut self, id: u32) {
        if !self.set.insert(id) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > Self::LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
    }

    fn remove(&mut self, id: u32) {
        if self.set.remove(&id) {
            self.order.retain(|item| *item != id);
        }
    }

    fn contains(&self, id: u32) -> bool {
        self.set.contains(&id)
    }
}

// This file is local to the Host. Never include it in settings broadcasts, team
// presence, log messages or a URL query. A new relay must not inherit the old secret.
#[derive(serde::Deserialize, Serialize)]
struct Pairing {
    scope: String,
    code: String,
}

impl Pairing {
    fn load(dir: &Path) -> Result<Option<Self>, String> {
        let bytes = match std::fs::read(dir.join("starlink-pairing")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let pair: Self = serde_json::from_slice(&bytes)
            .map_err(|_| "无法读取本机 Starlink 配对文件".to_string())?;
        if pair.code.len() != 36 || !pair.code.starts_with("sl1_")
            || !pair.code[4..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("本机 Starlink 配对码无效".into());
        }
        Ok(Some(pair))
    }

    fn generate(dir: &Path, scope: String) -> Result<String, String> {
        let pair = Self { scope, code: format!("sl1_{}", uuid::Uuid::new_v4().simple()) };
        // NamedTempFile is private (0600 on Unix). Replace atomically before
        // disconnecting the current Host, so a write failure keeps it usable.
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &pair).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(dir.join("starlink-pairing")).map_err(|e| e.to_string())?;
        Ok(pair.code)
    }

    fn for_host(dir: &Path, server: &str, token: &str) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        let scope = format!("{:x}", Sha256::digest(format!("{server}\0{token}")));
        if let Some(pair) = Self::load(dir)? {
            if pair.scope == scope {
                return Ok(pair.code);
            }
        }
        Self::generate(dir, scope)
    }
}

pub(crate) fn regenerate_pairing(dir: &Path) -> Result<String, String> {
    let pair = Pairing::load(dir)?.ok_or("请先开启本机 Starlink 服务")?;
    Pairing::generate(dir, pair.scope)
}

// The main WebView owns tab order. Only IDs travel through Starlink. Local
// drafts, file paths, window handles and the rest of localStorage stay local.
#[derive(Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowTab {
    root_id: String,
    thread_id: String,
    pinned: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowTabs {
    can_close: bool,
    version: u8,
    window: &'static str,
    source: String,
    revision: u64,
    tabs: Vec<WindowTab>,
    current: Option<String>,
}

impl WindowTabs {
    fn new() -> Self {
        Self {
            can_close: true,
            version: 1,
            window: "main",
            source: uuid::Uuid::new_v4().to_string(),
            revision: 0,
            tabs: Vec::new(),
            current: None,
        }
    }

    fn update(&mut self, tabs: Vec<WindowTab>, current: Option<String>) -> bool {
        if self.revision != 0 && self.tabs == tabs && self.current == current {
            return false;
        }
        self.tabs = tabs;
        self.current = current;
        self.revision += 1;
        true
    }
}

// Unique to a single authenticated relay connection. Sequence numbers are
// consumed before dispatch, including when the client never receives the ACK.
#[derive(Default, Clone, Copy)]
struct TabSession {
    id: uuid::Uuid,
    last: u64,
}

impl TabSession {
    fn new() -> Self {
        Self { id: uuid::Uuid::new_v4(), last: 0 }
    }

    fn check(&mut self, tab: &TabEdit, reserve: bool) -> Result<(), String> {
        if self.id.is_nil() || tab.session != self.id.to_string() || tab.sequence == 0
            || (reserve && tab.sequence <= self.last) || (!reserve && tab.sequence != self.last)
        {
            return Err("标签操作已过期，请重新选择".into());
        }
        if reserve {
            self.last = tab.sequence;
        }
        Ok(())
    }
}

#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum TabAction {
    Open,
    Close,
    Pin { pinned: bool },
    Move { anchor: String, after: bool },
    ResumeTerminal { mode: crate::settings::TerminalMenuMode, binding: Option<String> },
}

// Only dispatch_invoke can enqueue edits. The main WebView resolves open
// requests against its visible thread graph, never against client metadata.
#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TabEdit {
    session: String,
    sequence: u64,
    source: String,
    window: String,
    revision: u64,
    root_id: String,
    thread_id: String,
    action: TabAction,
}

impl TabEdit {
    fn validate(&self, current: &WindowTabs) -> Result<(), String> {
        if self.source != current.source || self.window != current.window
            || self.revision == 0 || self.revision != current.revision
        {
            return Err("目标窗口已变化，请刷新标签后重试".into());
        }
        let tab = current.tabs.iter().find(|tab| tab.root_id == self.root_id);
        match (&self.action, tab) {
            (TabAction::Open, None) if !self.root_id.is_empty() && !self.thread_id.is_empty() => Ok(()),
            (_, Some(tab)) if tab.thread_id == self.thread_id => match &self.action {
                TabAction::Close if tab.pinned => Err("请先取消固定".into()),
                TabAction::Move { anchor, .. } if *anchor == tab.root_id ||
                    !current.tabs.iter().any(|t| t.root_id == *anchor && t.pinned == tab.pinned) =>
                    Err("只能在同一固定区域内移动标签".into()),
                _ => Ok(()),
            },
            _ => Err("目标标签已关闭或切换".into()),
        }
    }
}

struct PendingTabEdit {
    id: String,
    client: String,
    tab: TabEdit,
    claimed: bool,
    reply: oneshot::Sender<Result<(), String>>,
}

async fn request_tab_edit(
    host: &StarlinkHost, app: &AppHandle, client: &str, payload: Value,
) -> Result<(), String> {
    let tab: TabEdit = serde_json::from_value(payload).map_err(|_| "无效的目标标签")?;
    if let TabAction::ResumeTerminal { mode, binding } = &tab.action {
        // Consume this connection's sequence before waiting for the PTY lock.
        // No command, cwd, account or process ID is accepted from the viewer.
        let window = app.get_webview("main").ok_or("目标机主窗口未就绪")?;
        crate::workspace_terminal::require_main(&window)?;
        host.check_tab_edit(app, client, &tab, true)?;
        return crate::workspace_terminal::resume_starlink_pty(
            app, &tab.thread_id, *mode, binding.as_deref(),
            &|| host.check_tab_edit(app, client, &tab, false),
        ).await;
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (reply, rx) = oneshot::channel();
    {
        let mut slot = host.pending_edit.lock().unwrap();
        if slot.is_some() {
            return Err("目标窗口正在处理标签请求，请稍后重试".into());
        }
        host.check_tab_edit(app, client, &tab, true)?;
        *slot = Some(PendingTabEdit {
            id: id.clone(), client: client.to_owned(), tab, claimed: false, reply,
        });
    }
    let result = if app.emit_to("main", "window-tabs:edit-request", &id).is_ok() {
        timeout(Duration::from_secs(5), rx).await.ok().and_then(Result::ok)
    } else {
        None
    };
    let mut slot = host.pending_edit.lock().unwrap();
    if slot.as_ref().is_some_and(|pending| pending.id == id) {
        *slot = None;
    }
    result.unwrap_or_else(|| Err("目标窗口未确认操作，请检查标签列表".into()))
}

impl StarlinkHost {
    fn check_tab_edit(&self, app: &AppHandle, client: &str, tab: &TabEdit, reserve: bool) -> Result<(), String> {
        let status = self.status(app);
        if crate::server::is_headless() || app.state::<StarlinkState>().client.is_active()
            || !status.enabled || !status.connected
        {
            return Err("目标窗口未连接".into());
        }
        tab.validate(&self.window_tabs.lock().unwrap())?;
        let mut clients = self.clients.lock().unwrap();
        clients.get_mut(client).ok_or("目标窗口未连接")?.tabs.check(tab, reserve)
    }
}

#[tauri::command]
pub fn starlink_claim_tab_edit(app: AppHandle, webview: Webview, id: String, inspect: bool) -> Result<TabEdit, String> {
    crate::workspace_terminal::require_main(&webview)?;
    let host = &app.state::<StarlinkState>().host;
    let mut slot = host.pending_edit.lock().unwrap();
    let pending = slot.as_mut().filter(|p| p.id == id && !p.claimed).ok_or("标签请求已失效")?;
    // A list refresh may await IPC. Recheck both the connection and the
    // revision after it completes, immediately before the one-shot claim.
    host.check_tab_edit(&app, &pending.client, &pending.tab, false)?;
    pending.claimed = !inspect;
    Ok(pending.tab.clone())
}

#[tauri::command]
pub fn starlink_finish_tab_edit(
    app: AppHandle, webview: Webview, id: String, error: Option<String>,
) -> Result<(), String> {
    crate::workspace_terminal::require_main(&webview)?;
    let host = &app.state::<StarlinkState>().host;
    let mut slot = host.pending_edit.lock().unwrap();
    if slot.as_ref().is_some_and(|p| p.id == id && p.claimed) {
        if let Some(pending) = slot.take() {
            let _ = pending.reply.send(error.map_or(Ok(()), Err));
        }
    }
    Ok(())
}

pub struct StarlinkHost {
    bot_requests: Mutex<HashMap<String, bots::Pending>>,
    pending_edit: Mutex<Option<PendingTabEdit>>,
    window_tabs: Mutex<WindowTabs>,
    conn: Mutex<Option<HostConn>>,
    pairing: Mutex<Option<String>>,
    notify: tokio::sync::Notify,
    batch_notify: tokio::sync::Notify,
    headless_frames: Mutex<HeadlessFrameQueue>,
    headless_frame_notify: tokio::sync::Notify,
    relay_binary: AtomicBool,
    status: Mutex<HostStatus>,
    channels: Mutex<HashMap<u32, ChannelBinding>>,
    retired_channels: Mutex<RetiredChannels>,
    channel_batches: Mutex<HashMap<String, ChannelBatchBuf>>,
    events: Mutex<HashMap<String, EventSub>>,
    clients: Mutex<HashMap<String, ClientCaps>>,
    /// 各 Starlink 客户端的焦点和可见分屏会话：用于流式输出门控放行，且不覆盖本机主窗口的 active_thread。
    client_active_threads: Mutex<HashMap<String, HashSet<String>>>,
    next_channel: AtomicU32,
}

impl StarlinkHost {
    fn new() -> Self {
        Self {
            window_tabs: Mutex::new(WindowTabs::new()),
            bot_requests: Mutex::new(HashMap::new()),
            pending_edit: Mutex::new(None),
            conn: Mutex::new(None),
            pairing: Mutex::new(None),
            notify: tokio::sync::Notify::new(),
            batch_notify: tokio::sync::Notify::new(),
            headless_frames: Mutex::new(HeadlessFrameQueue::default()),
            headless_frame_notify: tokio::sync::Notify::new(),
            relay_binary: AtomicBool::new(false),
            status: Mutex::new(HostStatus::default()),
            channels: Mutex::new(HashMap::new()),
            retired_channels: Mutex::new(RetiredChannels::default()),
            channel_batches: Mutex::new(HashMap::new()),
            events: Mutex::new(HashMap::new()),
            clients: Mutex::new(HashMap::new()),
            client_active_threads: Mutex::new(HashMap::new()),
            next_channel: AtomicU32::new(SYNTHETIC_CHANNEL_BASE),
        }
    }

    pub(crate) fn reload_pairing(&self, dir: &Path) {
        let changed = self.pairing.lock().unwrap().as_ref().is_some_and(|code| {
            Pairing::load(dir).ok().flatten().is_none_or(|pair| &pair.code != code)
        });
        if changed {
            self.notify_config_changed();
        }
    }

    pub fn notify_config_changed(&self) {
        self.pairing.lock().unwrap().take();
        // Block late callbacks immediately, even before the socket task observes Notify.
        self.conn.lock().unwrap().take();
        self.notify.notify_one();
    }

    fn report_client_activity(&self, client_id: &str, payload: &Value) {
        if client_id.is_empty() {
            return;
        }
        let primary = payload.get("threadId").or_else(|| payload.get("thread_id"));
        let panes = payload.get("visibleThreadIds").or_else(|| payload.get("visible_thread_ids"));
        let visible: HashSet<String> = primary.into_iter()
            .chain(panes.and_then(Value::as_array).into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        let mut active = self.client_active_threads.lock().unwrap();
        if visible.is_empty() {
            active.remove(client_id);
        } else {
            active.insert(client_id.to_owned(), visible);
        }
    }

    pub fn is_thread_active_on_any_client(&self, thread_id: &str) -> bool {
        self.client_active_threads.lock().unwrap().values().any(|ids| ids.contains(thread_id))
    }

    fn status(&self, app: &AppHandle) -> HostStatus {
        let state = app.state::<crate::AppState>();
        let (enabled, has_token) = {
            let settings = state.settings.lock().unwrap();
            (
                settings.starlink_host_enabled,
                !settings.relay_token.trim().is_empty(),
            )
        };
        let mut status = self.status.lock().unwrap().clone();
        status.enabled = enabled;
        status.has_token = has_token;
        if !enabled {
            status.connected = false;
            status.clients = 0;
        }
        status
    }

    fn set_connected(&self, app: &AppHandle, connected: bool, name: &str) {
        let changed = {
            let mut status = self.status.lock().unwrap();
            let changed = status.connected != connected || status.name != name;
            status.connected = connected;
            if !name.is_empty() {
                status.name = name.to_string();
            }
            if !connected {
                status.clients = 0;
            }
            if connected {
                status.last_error = None;
            }
            changed
        };
        if changed {
            self.emit_status(app);
        }
    }

    fn set_error(&self, app: &AppHandle, error: String) {
        {
            let mut status = self.status.lock().unwrap();
            status.connected = false;
            status.clients = 0;
            status.last_error = Some(error);
        }
        self.emit_status(app);
    }

    fn emit_status(&self, app: &AppHandle) {
        let status = self.status(app);
        let _ = app.emit_to("main", EVENT_HOST_STATUS, status);
    }

    fn enqueue_headless_frame(&self, client_id: &str, payload: Value) {
        if self.conn.lock().unwrap().is_none() {
            return;
        }
        let scope = payload
            .get("threadId")
            .and_then(Value::as_str)
            .or_else(|| payload.get("tabTag").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        let frame = json!({
            "op": "event",
            "event": crate::browser::cdp_direct::EV_FRAME,
            "id": 0,
            "payload": payload,
            "clientId": client_id,
        });
        self.headless_frames.lock().unwrap().enqueue(client_id, &scope, frame);
        self.headless_frame_notify.notify_one();
    }

    fn take_next_headless_frame(&self) -> Option<HostOutMsg> {
        let (frame, has_more) = {
            let mut q = self.headless_frames.lock().unwrap();
            let next = q.pop_next();
            (next, !q.is_empty())
        };
        if has_more {
            self.headless_frame_notify.notify_one();
        }
        frame.map(HostOutMsg::Json)
    }

    fn send(&self, client_id: &str, mut frame: Value) -> bool {
        if let Value::Object(map) = &mut frame {
            map.insert("clientId".into(), Value::String(client_id.to_string()));
        }
        self.send_high_msg(HostOutMsg::Json(frame))
    }

    fn send_high_msg(&self, msg: HostOutMsg) -> bool {
        match self.conn.lock().unwrap().as_ref() {
            Some(conn) => conn.high_tx.send(msg).is_ok(),
            None => false,
        }
    }

    fn send_low_msg(&self, client_id: Option<&str>, mut msg: HostOutMsg) -> bool {
        if let Some(client_id) = client_id {
            match &mut msg {
                HostOutMsg::Json(Value::Object(map))
                | HostOutMsg::BinaryEnvelope { header: Value::Object(map), .. } => {
                    map.insert("clientId".into(), Value::String(client_id.to_string()));
                }
                _ => {}
            }
        }
        match self.conn.lock().unwrap().as_ref() {
            Some(conn) => conn.low_tx.send(msg).is_ok(),
            None => false,
        }
    }

    fn client_caps(&self, client_id: &str) -> ClientCaps {
        self.clients.lock().unwrap().get(client_id).copied().unwrap_or_default()
    }

    fn send_binary_to_client(&self, client_id: &str, mut header: Value, body: Vec<u8>, low_priority: bool) -> bool {
        let use_binary = self.relay_binary.load(Ordering::Relaxed) && self.client_caps(client_id).binary;
        let msg = if use_binary {
            if let Value::Object(map) = &mut header {
                map.insert("clientId".into(), Value::String(client_id.to_string()));
            }
            HostOutMsg::BinaryEnvelope { header, body }
        } else {
            if let Value::Object(map) = &mut header {
                map.insert("clientId".into(), Value::String(client_id.to_string()));
                map.insert(
                    "dataBase64".into(),
                    Value::String(base64::engine::general_purpose::STANDARD.encode(body)),
                );
            }
            HostOutMsg::Json(header)
        };
        if low_priority {
            self.send_low_msg(None, msg)
        } else {
            self.send_high_msg(msg)
        }
    }

    fn flush_client_channel_batch(&self, client_id: &str) {
        let items = {
            let mut batches = self.channel_batches.lock().unwrap();
            batches
                .remove(client_id)
                .map(|buf| buf.items)
                .filter(|items| !items.is_empty())
        };
        if let Some(items) = items {
            let _ = self.send(client_id, json!({ "op": "channel.batch", "items": items }));
        }
    }

    fn flush_all_channel_batches(&self) {
        let drained: Vec<(String, Vec<Value>)> = {
            let mut batches = self.channel_batches.lock().unwrap();
            batches
                .drain()
                .filter_map(|(client_id, buf)| (!buf.items.is_empty()).then_some((client_id, buf.items)))
                .collect()
        };
        for (client_id, items) in drained {
            let _ = self.send(&client_id, json!({ "op": "channel.batch", "items": items }));
        }
    }

    fn register_channel(&self, client_id: &str, client_cb: u32) -> u32 {
        let synthetic = self.next_channel.fetch_add(1, Ordering::Relaxed);
        // 极端回绕下该 ID 可能曾退役过：重新启用前先从退役表移除。
        self.retired_channels.lock().unwrap().remove(synthetic);
        self.channels.lock().unwrap().insert(
            synthetic,
            ChannelBinding {
                client_id: client_id.to_string(),
                client_cb,
            },
        );
        synthetic
    }

    /// 记录退役的合成 channel（必须在 `detach_by_channel_ids` 之前调用）。
    fn remember_retired(&self, dropped: &[u32]) {
        if dropped.is_empty() {
            return;
        }
        let mut retired = self.retired_channels.lock().unwrap();
        for id in dropped {
            retired.insert(*id);
        }
    }

    /// 精确判断某 Channel ID 是否属于当前活跃的远端合成 channel。
    pub fn is_remote_channel(&self, id: u32) -> bool {
        self.channels.lock().unwrap().contains_key(&id)
    }

    /// `Builder::channel_interceptor`：命中活跃合成 id 就推回发起方，命中退役合成 id 就吞掉。
    pub fn intercept_channel(&self, callback: CallbackFn, index: usize, body: &InvokeResponseBody) -> bool {
        if callback.0 < SYNTHETIC_CHANNEL_BASE {
            return false;
        }
        let binding = match self.channels.lock().unwrap().get(&callback.0) {
            Some(binding) => ChannelBinding {
                client_id: binding.client_id.clone(),
                client_cb: binding.client_cb,
            },
            // 只有确实退役的远端合成 channel 才吞掉；本机随机高位 Channel 一律放行。
            None => return self.retired_channels.lock().unwrap().contains(callback.0),
        };
        let mut item = json!({
            "chId": binding.client_cb,
            "index": index,
        });
        let est_bytes = match body {
            InvokeResponseBody::Json(text) => {
                item["kind"] = Value::String("json".into());
                item["data"] = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.clone()));
                text.len() + 32
            }
            InvokeResponseBody::Raw(bytes) => {
                item["kind"] = Value::String("raw".into());
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                let len = encoded.len() + 32;
                item["dataBase64"] = Value::String(encoded);
                len
            }
        };
        if self.client_caps(&binding.client_id).batch {
            let flush_now = {
                let mut batches = self.channel_batches.lock().unwrap();
                let entry = batches.entry(binding.client_id.clone()).or_default();
                entry.items.push(item);
                entry.bytes += est_bytes;
                entry.items.len() >= CHANNEL_BATCH_MAX_ITEMS || entry.bytes >= CHANNEL_BATCH_MAX_BYTES
            };
            if flush_now {
                self.flush_client_channel_batch(&binding.client_id);
            } else {
                self.batch_notify.notify_one();
            }
            return true;
        }
        if let Value::Object(map) = &mut item {
            map.insert("op".into(), Value::String("channel".into()));
        }
        let _ = self.send(&binding.client_id, item);
        true
    }

    fn add_client(&self, app: &AppHandle, client_id: &str, caps: ClientCaps) {
        let count = {
            let mut clients = self.clients.lock().unwrap();
            clients.insert(client_id.to_string(), ClientCaps {
                tabs: TabSession::new(), ..caps
            });
            clients.len()
        };
        {
            let mut status = self.status.lock().unwrap();
            status.clients = count;
        }
        self.emit_status(app);
    }

    fn drop_client(&self, app: &AppHandle, client_id: &str) {
        let count = {
            let mut clients = self.clients.lock().unwrap();
            clients.remove(client_id);
            clients.len()
        };
        {
            let mut slot = self.pending_edit.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.client == client_id) {
                *slot = None;
            }
        }
        self.clear_bot_client(client_id);
        let dropped: Vec<u32> = {
            let channels = self.channels.lock().unwrap();
            channels
                .iter()
                .filter(|(_, binding)| binding.client_id == client_id)
                .map(|(id, _)| *id)
                .collect()
        };
        // 先记退役再移除：否则这段窗口里到达的残留帧会回落到本机 webview。
        self.remember_retired(&dropped);
        if !dropped.is_empty() {
            self.channels
                .lock()
                .unwrap()
                .retain(|_, binding| binding.client_id != client_id);
        }
        // 远端断开只解绑终端视图订阅，`agy --resume` 进程继续在目标机跑。
        // 退出阶段状态可能已释放，用 try_state 避免后台任务 panic。
        if let Some(terminals) = app.try_state::<crate::workspace_terminal::TerminalManager>() {
            terminals.detach_by_channel_ids(&dropped);
        }
        self.channel_batches.lock().unwrap().remove(client_id);
        self.headless_frames.lock().unwrap().remove_client(client_id);
        self.client_active_threads.lock().unwrap().remove(client_id);
        let stale: Vec<String> = {
            let mut events = self.events.lock().unwrap();
            let mut stale = Vec::new();
            for (event, sub) in events.iter_mut() {
                sub.clients.remove(client_id);
                if sub.clients.is_empty() {
                    stale.push(event.clone());
                }
            }
            stale
        };
        for event in stale {
            if let Some(sub) = self.events.lock().unwrap().remove(&event) {
                if let Some(id) = sub.event_id {
                    app.unlisten(id);
                }
            }
        }
        {
            let mut status = self.status.lock().unwrap();
            status.clients = count;
        }
        self.emit_status(app);
    }

    fn subscribe_event(self: &Arc<Self>, app: &AppHandle, client_id: &str, event: &str) -> bool {
        if !valid_event_name(event) {
            return false;
        }
        let needs_listen = {
            let mut events = self.events.lock().unwrap();
            let sub = events.entry(event.to_string()).or_insert_with(|| EventSub {
                clients: HashSet::new(),
                event_id: None,
                listening: false,
            });
            sub.clients.insert(client_id.to_string());
            if !sub.listening {
                sub.listening = true;
                true
            } else {
                false
            }
        };
        if needs_listen {
            let host = self.clone();
            let name = event.to_string();
            let event_id = app.listen_any(event, move |event| {
                let payload = serde_json::from_str::<Value>(event.payload())
                    .unwrap_or_else(|_| Value::String(event.payload().to_string()));
                let targets: Vec<String> = host
                    .events
                    .lock()
                    .unwrap()
                    .get(&name)
                    .map(|sub| sub.clients.iter().cloned().collect())
                    .unwrap_or_default();
                for client_id in targets {
                    if name == crate::browser::cdp_direct::EV_FRAME {
                        host.enqueue_headless_frame(&client_id, payload.clone());
                    } else {
                        let _ = host.send(
                            &client_id,
                            json!({"op": "event", "event": name, "id": 0, "payload": payload}),
                        );
                    }
                }
            });
            let unlisten_orphan = {
                let mut events = self.events.lock().unwrap();
                match events.get_mut(event) {
                    Some(sub) if !sub.clients.is_empty() => {
                        sub.event_id = Some(event_id);
                        false
                    }
                    _ => {
                        events.remove(event);
                        true
                    }
                }
            };
            if unlisten_orphan {
                app.unlisten(event_id);
            }
        }
        true
    }

    fn unsubscribe_event(&self, app: &AppHandle, client_id: &str, event: &str) {
        let event_id = {
            let mut events = self.events.lock().unwrap();
            match events.get_mut(event) {
                Some(sub) => {
                    sub.clients.remove(client_id);
                    if sub.clients.is_empty() {
                        events.remove(event).and_then(|removed| removed.event_id)
                    } else {
                        return;
                    }
                }
                None => return,
            }
        };
        if let Some(id) = event_id {
            app.unlisten(id);
        }
    }

    async fn run(self: &Arc<Self>, app: &AppHandle, server: &str, token: &str, name: &str) -> Result<(), String> {
        let pairing = {
            let mut active = self.pairing.lock().unwrap();
            let state = app.state::<crate::AppState>();
            let code = Pairing::for_host(&state.config_dir, server, token)?;
            *active = Some(code.clone());
            code
        };
        let handshake = open_socket(
            server,
            token,
            "/v2/starlink/host",
            vec![
                ("X-Relay-Name-Encoded", crate::relay::urlencode(name)),
                (
                    "X-Relay-Device",
                    app.state::<crate::AppState>().relay.device_id().to_string(),
                ),
                ("X-Relay-Version", starlink_host_version(app)),
                ("X-Starlink-Pairing", pairing),
            ],
        );
        let socket = tokio::select! {
            biased;
            _ = self.notify.notified() => return Ok(()),
            result = handshake => result?,
        };
        let (high_tx, mut high_rx) = mpsc::unbounded_channel::<HostOutMsg>();
        let (low_tx, mut low_rx) = mpsc::unbounded_channel::<HostOutMsg>();
        self.relay_binary.store(false, Ordering::Relaxed);
        *self.conn.lock().unwrap() = Some(HostConn { high_tx, low_tx });
        let result = tokio::select! {
            biased;
            _ = self.notify.notified() => Ok(()),
            result = self.socket_loop(app, socket, &mut high_rx, &mut low_rx) => result,
        };
        *self.conn.lock().unwrap() = None;
        self.bot_requests.lock().unwrap().clear();
        *self.pending_edit.lock().unwrap() = None;
        *self.window_tabs.lock().unwrap() = WindowTabs::new();
        self.relay_binary.store(false, Ordering::Relaxed);
        self.clients.lock().unwrap().clear();
        let dropped: Vec<u32> = {
            let channels = self.channels.lock().unwrap();
            channels.keys().copied().collect()
        };
        // 先记退役再清空：消除“已离开 channels、尚未进入退役表”的窗口。
        self.remember_retired(&dropped);
        self.channels.lock().unwrap().clear();
        if let Some(terminals) = app.try_state::<crate::workspace_terminal::TerminalManager>() {
            terminals.detach_by_channel_ids(&dropped);
        }
        self.client_active_threads.lock().unwrap().clear();
        self.channel_batches.lock().unwrap().clear();
        self.headless_frames.lock().unwrap().clear();
        let stale: Vec<EventSub> = self.events.lock().unwrap().drain().map(|(_, sub)| sub).collect();
        for sub in stale {
            if let Some(id) = sub.event_id {
                app.unlisten(id);
            }
        }
        self.set_connected(app, false, "");
        result
    }

    async fn socket_loop(
        self: &Arc<Self>,
        app: &AppHandle,
        socket: WsSocket,
        high_rx: &mut mpsc::UnboundedReceiver<HostOutMsg>,
        low_rx: &mut mpsc::UnboundedReceiver<HostOutMsg>,
    ) -> Result<(), String> {
        let (mut sink, mut stream) = socket.split();
        let mut paired_relay = false;
        let mut batch_armed = false;
        let batch_timer = tokio::time::sleep(CHANNEL_BATCH_WINDOW);
        tokio::pin!(batch_timer);
        loop {
            tokio::select! {
                biased;
                message = stream.next() => {
                    let message = message.ok_or("Starlink 连接已关闭")?.map_err(|error| error.to_string())?;
                    match message {
                        Message::Ping(_) => { let _ = sink.flush().await; }
                        Message::Pong(_) => {}
                        Message::Close(_) => return Err("Starlink 连接已关闭".into()),
                        message => {
                            let decoded = decode_ws_envelope(message)?;
                            let frame = decoded.frame;
                            let binary = decoded.binary;
                            if !paired_relay {
                                if frame["op"] != "host.ready" || frame["pairing"] != true {
                                    return Err("中转站不支持独立配对码，请升级中转站".into());
                                }
                                paired_relay = true;
                            }
                            if matches!(frame["op"].as_str(), Some("invoke" | "subscribe" | "unsubscribe" | "emit" | "asset")) {
                                let Some(id) = frame["clientId"].as_str() else { continue };
                                if !self.clients.lock().unwrap().contains_key(id) { continue; }
                            }
                            match frame.get("op").and_then(Value::as_str).unwrap_or_default() {
                                "host.ready" => {
                                    let name = frame.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                                    let bin_ok = frame.get("binaryEnvelope").and_then(Value::as_bool).unwrap_or(false);
                                    self.relay_binary.store(bin_ok, Ordering::Relaxed);
                                    self.set_connected(app, true, &name);
                                }
                                "client.open" => {
                                    if let Some(client_id) = frame.get("clientId").and_then(Value::as_str) {
                                        let caps = parse_client_caps(frame.get("caps"));
                                        self.add_client(app, client_id, caps);
                                    }
                                }
                                "client.close" => {
                                    if let Some(client_id) = frame.get("clientId").and_then(Value::as_str) {
                                        self.drop_client(app, client_id);
                                    }
                                }
                                "invoke" => {
                                    if frame["cmd"] == "host_bot_request" {
                                        let client = frame["clientId"].as_str().unwrap_or_default().to_owned();
                                        let host = self.clone();
                                        let session = host.client_caps(&client).tabs.id;
                                        let app = app.clone();
                                        tauri::async_runtime::spawn(async move {
                                            host.dispatch_bot(&app, &client, session, frame).await;
                                        });
                                        continue;
                                    }
                                    // `starlink_ping`：移动端切回前台时的连接活性探针，同步内联回复，不经 webview 且无副作用。
                                    if frame.get("cmd").and_then(Value::as_str) == Some("starlink_ping") {
                                        let client_id = frame.get("clientId").and_then(Value::as_str).unwrap_or_default();
                                        let id = frame.get("id").cloned().unwrap_or(Value::Null);
                                        let _ = self.send(
                                            client_id,
                                            json!({"op": "invoke.res", "id": id, "ok": true, "kind": "json", "data": "true"}),
                                        );
                                        continue;
                                    }
                                    // `report_activity` 同步内联处理：
                                    //   1) 严格保证先于紧随其后的 `send_prompt` / `get_thread_view` 生效，绝不竞态丢首段流式输出；
                                    //   2) 按 clientId 独立登记在 `client_active_threads`，不覆盖本机主窗口的 `active_thread`；
                                    //   3) 同步刷新目标机 `last_activity_ms`，防止静默更新在远端对话期间重启目标机。
                                    if frame.get("cmd").and_then(Value::as_str) == Some("report_activity") {
                                        let client_id = frame.get("clientId").and_then(Value::as_str).unwrap_or_default();
                                        let id = frame.get("id").cloned().unwrap_or(Value::Null);
                                        self.report_client_activity(client_id, &frame["payload"]);
                                        *app.state::<crate::AppState>().last_activity_ms.lock().unwrap() =
                                            crate::threads::now_ms();
                                        let _ = self.send(
                                            client_id,
                                            json!({"op": "invoke.res", "id": id, "ok": true, "kind": "json", "data": "null"}),
                                        );
                                        continue;
                                    }
                                    let host = self.clone();
                                    let app = app.clone();
                                    tauri::async_runtime::spawn(async move {
                                        let client_id = frame.get("clientId").and_then(Value::as_str).unwrap_or_default().to_string();
                                        match dispatch_invoke(host.clone(), app, &client_id, &frame, binary).await {
                                            InvokeReply::Json(response) => {
                                                let _ = host.send(&client_id, response);
                                            }
                                            InvokeReply::RawBinary { header, bytes } => {
                                                let _ = host.send_binary_to_client(&client_id, header, bytes, false);
                                            }
                                        }
                                    });
                                }
                                "subscribe" => {
                                    if let (Some(client_id), Some(event)) = (
                                        frame.get("clientId").and_then(Value::as_str),
                                        frame.get("event").and_then(Value::as_str),
                                    ) {
                                        self.subscribe_event(app, client_id, event);
                                    }
                                }
                                "unsubscribe" => {
                                    if let (Some(client_id), Some(event)) = (
                                        frame.get("clientId").and_then(Value::as_str),
                                        frame.get("event").and_then(Value::as_str),
                                    ) {
                                        self.unsubscribe_event(app, client_id, event);
                                    }
                                }
                                "emit" => {
                                    if let Some(event) = frame.get("event").and_then(Value::as_str) {
                                        if valid_event_name(event) {
                                            let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
                                            let _ = app.emit(event, payload);
                                        }
                                    }
                                }
                                "asset" => {
                                    let host = self.clone();
                                    let client_id = frame.get("clientId").and_then(Value::as_str).unwrap_or_default().to_string();
                                    let id = frame.get("id").cloned().unwrap_or(Value::Null);
                                    let path = frame.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
                                    tauri::async_runtime::spawn(async move {
                                        match read_asset(&path).await {
                                            Ok((mime, bytes)) => {
                                                let header = json!({"op": "asset.res", "id": id, "ok": true, "mime": mime});
                                                let _ = host.send_binary_to_client(&client_id, header, bytes, true);
                                            }
                                            Err(error) => {
                                                let reply = json!({"op": "asset.res", "id": id, "ok": false, "error": error});
                                                let _ = host.send_low_msg(Some(&client_id), HostOutMsg::Json(reply));
                                            }
                                        }
                                    });
                                }
                                "web.asset" => {
                                    let host = self.clone();
                                    let app = app.clone();
                                    let client_id = frame
                                        .get("clientId")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|value| !value.is_empty())
                                        .map(str::to_string);
                                    let id = frame.get("id").cloned().unwrap_or(Value::Null);
                                    let path = frame.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
                                    tauri::async_runtime::spawn(async move {
                                        let use_binary = host.relay_binary.load(Ordering::Relaxed);
                                        let version = starlink_host_version(&app);
                                        match read_web_asset(&app, &path).await {
                                            Ok(asset) if use_binary => {
                                                send_web_asset_binary(&host, client_id.as_deref(), id, &version, asset);
                                            }
                                            Ok(asset) => {
                                                let reply = json!({
                                                    "op": "web.asset.res",
                                                    "id": id,
                                                    "ok": true,
                                                    "path": asset.path,
                                                    "mime": asset.mime,
                                                    "immutable": asset.immutable,
                                                    "version": version,
                                                    "dataBase64": base64::engine::general_purpose::STANDARD.encode(asset.bytes),
                                                });
                                                let _ = host.send_low_msg(client_id.as_deref(), HostOutMsg::Json(reply));
                                            }
                                            Err((status, error)) => {
                                                let reply = json!({
                                                    "op": "web.asset.res",
                                                    "id": id,
                                                    "ok": false,
                                                    "status": status,
                                                    "error": error,
                                                });
                                                let _ = host.send_low_msg(client_id.as_deref(), HostOutMsg::Json(reply));
                                            }
                                        }
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                }
                // 高优先级队列：交互帧、事件与微批终端帧始终优先于大静态资源出队。
                Some(msg) = high_rx.recv() => {
                    let zero_decompress = self.relay_binary.load(Ordering::Relaxed);
                    let message = encode_out_msg(&msg, zero_decompress)?;
                    timeout(WRITE_TIMEOUT, sink.send(message))
                        .await
                        .map_err(|_| "Starlink 发送超时".to_string())?
                        .map_err(|error| format!("Starlink 发送失败：{error}"))?;
                }
                _ = &mut batch_timer, if batch_armed => {
                    batch_armed = false;
                    self.flush_all_channel_batches();
                }
                _ = self.batch_notify.notified(), if !batch_armed => {
                    batch_timer.as_mut().reset(tokio::time::Instant::now() + CHANNEL_BATCH_WINDOW);
                    batch_armed = true;
                }
                // 低优先级队列：静态资源分片与图片，让位于所有交互帧。
                Some(msg) = low_rx.recv() => {
                    let zero_decompress = self.relay_binary.load(Ordering::Relaxed);
                    let message = encode_out_msg(&msg, zero_decompress)?;
                    timeout(WRITE_TIMEOUT, sink.send(message))
                        .await
                        .map_err(|_| "Starlink 发送超时".to_string())?
                        .map_err(|error| format!("Starlink 发送失败：{error}"))?;
                }
                // 无头浏览器实时预览帧：最低优先级 + 最新帧覆写合帧，绝不阻塞交互 RPC 或无限堆积内存。
                _ = self.headless_frame_notify.notified() => {
                    if let Some(msg) = self.take_next_headless_frame() {
                        let zero_decompress = self.relay_binary.load(Ordering::Relaxed);
                        let message = encode_out_msg(&msg, zero_decompress)?;
                        timeout(WRITE_TIMEOUT, sink.send(message))
                            .await
                            .map_err(|_| "Starlink 发送超时".to_string())?
                            .map_err(|error| format!("Starlink 发送失败：{error}"))?;
                    }
                }
            }
        }
    }
}

fn parse_client_caps(value: Option<&Value>) -> ClientCaps {
    let mut caps = ClientCaps::default();
    let Some(items) = value.and_then(Value::as_array) else {
        return caps;
    };
    for item in items {
        match item.as_str().unwrap_or_default() {
            "bin" => caps.binary = true,
            "batch" => caps.batch = true,
            _ => {}
        }
    }
    caps
}

fn is_compressible_web_mime(mime: &str) -> bool {
    let base = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    base.starts_with("text/")
        || matches!(
            base.as_str(),
            "application/javascript"
                | "application/json"
                | "application/manifest+json"
                | "image/svg+xml"
                | "application/wasm"
        )
}

fn maybe_gzip_asset(mime: &str, raw: Vec<u8>) -> (Vec<u8>, &'static str) {
    if raw.len() < COMPRESS_MIN_BYTES || !is_compressible_web_mime(mime) {
        return (raw, "");
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    if encoder.write_all(&raw).is_ok() {
        if let Ok(compressed) = encoder.finish() {
            if compressed.len() < raw.len() {
                return (compressed, "gzip");
            }
        }
    }
    (raw, "")
}

/// 零 Base64 二进制直通发送前端资源：可压缩类型在桌面端一次性 gzip；超 256 KiB 按 128 KiB 分片低优发送。
fn send_web_asset_binary(
    host: &StarlinkHost,
    client_id: Option<&str>,
    id: Value,
    version: &str,
    asset: WebAssetPayload,
) {
    let (payload, encoding) = maybe_gzip_asset(&asset.mime, asset.bytes);
    if payload.len() <= WEB_ASSET_CHUNK_THRESHOLD {
        let header = json!({
            "op": "web.asset.res",
            "id": id,
            "ok": true,
            "path": asset.path,
            "mime": asset.mime,
            "immutable": asset.immutable,
            "version": version,
            "encoding": encoding,
        });
        let _ = host.send_low_msg(client_id, HostOutMsg::BinaryEnvelope { header, body: payload });
        return;
    }

    let chunks: Vec<&[u8]> = payload.chunks(WEB_ASSET_CHUNK_SIZE).collect();
    let total = chunks.len();
    for (seq, slice) in chunks.into_iter().enumerate() {
        let is_final = seq + 1 == total;
        let header = if seq == 0 {
            json!({
                "op": "web.asset.chunk",
                "id": id,
                "seq": seq,
                "total": total,
                "final": is_final,
                "path": asset.path,
                "mime": asset.mime,
                "immutable": asset.immutable,
                "version": version,
                "encoding": encoding,
            })
        } else {
            json!({
                "op": "web.asset.chunk",
                "id": id,
                "seq": seq,
                "total": total,
                "final": is_final,
            })
        };
        let _ = host.send_low_msg(
            client_id,
            HostOutMsg::BinaryEnvelope {
                header,
                body: slice.to_vec(),
            },
        );
    }
}

enum InvokeReply {
    Json(Value),
    RawBinary { header: Value, bytes: Vec<u8> },
}

/// Local AGY account login and executable/connection changes are host settings,
/// not a side effect of viewing the target from another device. Existing saved
/// model selection and unrelated provider edits remain usable remotely.
fn agy_provider_remote_forbidden(cmd: &str, payload: &Value, raw: bool, saved: Option<&Value>) -> bool {
    if cmd.starts_with("nova_agy_provider_") { return true; }
    if cmd == "fetch_lyra_models" {
        return raw || crate::lyra::config::is_agy_provider(&payload["provider"]);
    }
    if cmd != "save_lyra_config" { return false; }
    if raw { return true; }
    let incoming = &payload["config"]["provider"];
    let Some(s) = saved else { return true };
    let native = |providers: &Value| -> Option<std::collections::BTreeMap<String, Value>> {
        providers.as_object()?.iter()
            .filter(|(_, p)| crate::lyra::config::is_agy_provider(p))
            .map(|(id, p)| crate::lyra::config::agy_provider_options(p).ok().map(|options| (id.clone(), options)))
            .collect()
    };
    match (native(incoming), native(&s["provider"])) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    }
}

/// 在目标机上执行一条远端 invoke：换成合成 channel id 后交给本机命令表。
async fn dispatch_invoke(
    host: Arc<StarlinkHost>,
    app: AppHandle,
    client_id: &str,
    frame: &Value,
    binary: Option<Vec<u8>>,
) -> InvokeReply {
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or_default().to_string();
    let fail = |error: Value| InvokeReply::Json(json!({"op": "invoke.res", "id": id, "ok": false, "error": error}));
    let fail_text = |error: String| fail(Value::String(error));
    if cmd.starts_with("starlink_") && cmd != "starlink_browse_dir" {
        return fail_text("Starlink 控制命令不能在远端执行".into());
    }
    if cmd == "nova_recent_provider_responses" {
        return fail_text("原始 Provider 响应仅允许在本机诊断".into());
    }
    if cmd == "vega_action" {
        return fail_text("Vega 交接仅允许在本机桌面操作".into());
    }
    let raw = binary.is_some() || frame.get("rawBodyBase64").and_then(Value::as_str).is_some();
    if cmd.starts_with("nova_agy_provider_") || matches!(cmd.as_str(), "fetch_lyra_models" | "save_lyra_config") {
        let saved = if cmd == "save_lyra_config" {
            crate::lyra::presets::saved_config(&crate::lyra::config::nova_root()).ok()
        } else { None };
        if agy_provider_remote_forbidden(&cmd, &frame["payload"], raw, saved.as_ref()) {
            return fail_text("请在目标机本机 Nova 设置中管理 AGY ACP 账号和连接。".into());
        }
    }
    if matches!(cmd.as_str(), "bot_drive_listing" | "personal_bot_store" | "personal_bot_lightweight" | "claim_bot_input" | "bot_work_status" | "bot_brain_turn" | "bot_inspect_session" | "bot_mark_brain_thread" | "bot_promote_brain_to_work" | "personal_bot_summarize")
        || !frame["payload"]["botLink"].is_null()
        || frame["payload"]["botBrain"].as_bool() == Some(true)
    {
        return fail_text("请由目标机主窗口管理 Bot".into());
    }
    if cmd == "get_host_window_tabs" {
        let mut snapshot = json!(get_host_window_tabs(app));
        if snapshot.is_object() {
            let session = host.client_caps(client_id).tabs.id;
            if session.is_nil() {
                return fail_text("目标窗口未连接".into());
            }
            snapshot["personalBots"] = json!(2);
            snapshot["personalBotIndex"] = Value::Bool(true);
            // Grant negotiation is independent of the existing read/write Bot protocol.
            snapshot["personalBotCreateGrants"] = Value::Bool(true);
            snapshot["editSession"] = Value::String(session.to_string());
            snapshot["canResumeTerminal"] = Value::Bool(true);
        }
        return InvokeReply::Json(json!({"op": "invoke.res", "id": id, "ok": true, "kind": "json", "data": snapshot.to_string()}));
    }
    if cmd == "edit_host_window_tab" {
        return match request_tab_edit(&host, &app, client_id, frame["payload"].clone()).await {
            Ok(()) => InvokeReply::Json(json!({"op": "invoke.res", "id": id, "ok": true, "kind": "json", "data": "null"})),
            Err(error) => fail_text(error),
        };
    }
    let Some(webview) = app.get_webview("main") else {
        return fail_text("目标机主窗口未就绪".into());
    };
    let body = match binary {
        Some(bytes) => InvokeBody::Raw(bytes),
        None => match frame.get("rawBodyBase64").and_then(Value::as_str) {
            Some(encoded) => match base64::engine::general_purpose::STANDARD.decode(encoded) {
                Ok(bytes) => InvokeBody::Raw(bytes),
                Err(error) => return fail_text(format!("原始请求体解码失败：{error}")),
            },
            None => {
                let mut payload = frame.get("payload").cloned().unwrap_or(Value::Null);
                rewrite_channels(&host, client_id, &mut payload);
                InvokeBody::Json(payload)
            }
        },
    };
    let mut headers = HeaderMap::new();
    if let Some(map) = frame.get("headers").and_then(Value::as_object) {
        for (name, value) in map {
            let (Ok(name), Some(value)) = (HeaderName::from_bytes(name.as_bytes()), value.as_str()) else {
                continue;
            };
            if let Ok(value) = HeaderValue::from_str(value) {
                headers.insert(name, value);
            }
        }
    }
    let url = webview.url().ok().filter(|url| !url.scheme().eq_ignore_ascii_case("about")).unwrap_or_else(default_local_url);
    let request = InvokeRequest {
        cmd,
        callback: CallbackFn(0),
        error: CallbackFn(0),
        url,
        body,
        headers,
        invoke_key: app.invoke_key().to_string(),
    };
    let (tx, rx) = oneshot::channel::<InvokeResponse>();
    let dispatch = webview.clone();
    tauri::async_runtime::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            dispatch.on_message(
                request,
                Box::new(move |_webview: Webview<tauri::Wry>, _cmd: String, response: InvokeResponse, _callback: CallbackFn, _error: CallbackFn| {
                    let _ = tx.send(response);
                }),
            );
        })
        .await;
    });
    match rx.await {
        Ok(InvokeResponse::Ok(InvokeResponseBody::Json(text))) => {
            InvokeReply::Json(json!({"op": "invoke.res", "id": id, "ok": true, "kind": "json", "data": text}))
        }
        Ok(InvokeResponse::Ok(InvokeResponseBody::Raw(bytes))) => InvokeReply::RawBinary {
            header: json!({"op": "invoke.res", "id": id, "ok": true, "kind": "raw"}),
            bytes,
        },
        Ok(InvokeResponse::Err(error)) => fail(error.0),
        Err(_) => fail_text("目标机未返回结果".into()),
    }
}

/// 把 payload 里的 `__CHANNEL__:<client cb id>` 换成本地合成 id，并登记回去的映射。
fn rewrite_channels(host: &StarlinkHost, client_id: &str, value: &mut Value) {
    match value {
        Value::String(text) => {
            let Some(raw) = text.strip_prefix(CHANNEL_PREFIX) else { return };
            let Ok(client_cb) = raw.parse::<u32>() else { return };
            let synthetic = host.register_channel(client_id, client_cb);
            *text = format!("{CHANNEL_PREFIX}{synthetic}");
        }
        Value::Array(items) => {
            for item in items {
                rewrite_channels(host, client_id, item);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                rewrite_channels(host, client_id, item);
            }
        }
        _ => {}
    }
}

fn default_local_url() -> tauri::Url {
    #[cfg(windows)]
    let raw = "http://tauri.localhost/";
    #[cfg(not(windows))]
    let raw = "tauri://localhost/";
    tauri::Url::parse(raw).expect("内置本地地址有效")
}

fn headers_to_json(headers: &HeaderMap) -> HashMap<String, Value> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), Value::String(value.to_string())))
        })
        .collect()
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LocalFilePayload {
    pub name: String,
    pub data_base64: String,
}

/// 读 A 本机文件为 base64（Starlink 下 Skills zip / 账号导入等原始文件在 A 机）。
#[tauri::command]
pub async fn starlink_read_local_file(
    webview: tauri::Webview,
    path: String,
) -> Result<LocalFilePayload, String> {
    use base64::Engine as _;
    crate::workspace_terminal::require_main(&webview)?;
    let file = std::path::PathBuf::from(path);
    let metadata = std::fs::metadata(&file).map_err(|error| format!("无法读取文件：{error}"))?;
    if !metadata.is_file() {
        return Err("该路径不是普通文件".into());
    }
    if metadata.len() > LOCAL_FILE_MAX_BYTES {
        return Err("文件超过 20 MiB，无法经 Starlink 传输".into());
    }
    let name = file
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_string();
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(&file))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("无法读取文件：{error}"))?;
    Ok(LocalFilePayload {
        name,
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// 把 base64 内容写到 A 本机文件（原子写，避免半截文件）。
#[tauri::command]
pub async fn starlink_write_local_file(
    webview: tauri::Webview,
    path: String,
    data_base64: String,
) -> Result<(), String> {
    use base64::Engine as _;
    crate::workspace_terminal::require_main(&webview)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .map_err(|error| format!("文件内容解码失败：{error}"))?;
    if bytes.len() as u64 > LOCAL_FILE_MAX_BYTES {
        return Err("文件超过 20 MiB，无法经 Starlink 传输".into());
    }
    let target = std::path::PathBuf::from(path);
    tokio::task::spawn_blocking(move || crate::thread_storage::atomic_write(&target, &bytes))
        .await
        .map_err(|error| error.to_string())?
}

fn valid_event_name(event: &str) -> bool {
    event != bots::WAKE && !event.is_empty()
        && event.len() <= 128
        && event
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'/' | b':' | b'_'))
}

async fn open_socket(
    server: &str,
    token: &str,
    path: &str,
    headers: Vec<(&'static str, String)>,
) -> Result<WsSocket, String> {
    if server.trim().is_empty() {
        return Err("请先填写中转站地址".into());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client
        .get(format!("{}{path}", server.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {token}"));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    match crate::relay_socket::upgrade(request).await {
        Ok(Some(socket)) => Ok(socket),
        Ok(None) => Err("中转站未提供 Starlink 端点，请升级中转站".into()),
        Err(error) => Err(map_handshake_error(error)),
    }
}

fn map_handshake_error(error: String) -> String {
    if let Some(status) = error
        .split("HTTP ")
        .nth(1)
        .and_then(|rest| rest.trim().parse::<u16>().ok())
    {
        return match status {
            401 => "凭据无效或配对已撤销".to_string(),
            503 => "目标机不在线或未开启 Starlink".to_string(),
            404 | 405 | 426 | 501 => "中转站未提供 Starlink 端点，请升级中转站".to_string(),
            other => format!("连接 Starlink 失败：HTTP {other}"),
        };
    }
    format!("连接 Starlink 失败：{error}")
}

fn encode_out_msg(msg: &HostOutMsg, zero_decompress_route: bool) -> Result<Message, String> {
    match msg {
        HostOutMsg::Json(value) if zero_decompress_route => encode_routed_json_msg(value),
        HostOutMsg::Json(value) => encode_ws_msg(value),
        HostOutMsg::BinaryEnvelope { header, body } => encode_binary_envelope(header, body),
    }
}

/// 当中转站支持 NV 封包且 JSON >= 1 KiB 时，用极小路由头 `{"op":"_z","clientId":...}` 包裹压缩体，
/// 让中转站完全免解压、免反序列化、免二次压缩原样透传（大幅降低 Nova↔Nova 延迟与服务端 CPU）。
fn encode_routed_json_msg(value: &Value) -> Result<Message, String> {
    let raw = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err("Starlink 帧超过 32 MiB".into());
    }
    if raw.len() < COMPRESS_MIN_BYTES {
        return Ok(Message::Text(String::from_utf8_lossy(&raw).into_owned().into()));
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&raw).map_err(|error| error.to_string())?;
    let compressed = encoder.finish().map_err(|error| error.to_string())?;
    let route_header = match value.get("clientId").and_then(Value::as_str) {
        Some(client_id) if !client_id.is_empty() => json!({"op": "_z", "clientId": client_id}),
        _ => json!({"op": "_z"}),
    };
    encode_binary_envelope(&route_header, &compressed)
}

/// NV 二进制直通封包：`[2B "NV"][4B headerLen BE][UTF-8 JSON header][原始/预压缩二进制体]`。
fn encode_binary_envelope(header: &Value, body: &[u8]) -> Result<Message, String> {
    let header_bytes = serde_json::to_vec(header).map_err(|error| error.to_string())?;
    if header_bytes.is_empty() || header_bytes.len() > BINARY_ENVELOPE_MAX_HEADER {
        return Err("Starlink 二进制帧头超限".into());
    }
    let total = 6 + header_bytes.len() + body.len();
    if total > MAX_FRAME_BYTES {
        return Err("Starlink 二进制帧超过 32 MiB".into());
    }
    let mut buf = Vec::with_capacity(total);
    buf.extend_from_slice(&BINARY_ENVELOPE_MAGIC);
    buf.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(&header_bytes);
    buf.extend_from_slice(body);
    Ok(Message::Binary(buf.into()))
}

struct DecodedWsFrame {
    frame: Value,
    binary: Option<Vec<u8>>,
}

fn decode_ws_envelope(message: Message) -> Result<DecodedWsFrame, String> {
    if let Message::Binary(bytes) = &message {
        if bytes.len() >= 6 && bytes[0..2] == BINARY_ENVELOPE_MAGIC {
            if bytes.len() > MAX_FRAME_BYTES {
                return Err("Starlink 二进制帧超过 32 MiB".into());
            }
            let header_len = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
            if header_len == 0 || header_len > BINARY_ENVELOPE_MAX_HEADER || 6 + header_len > bytes.len() {
                return Err("Starlink 二进制帧头无效".into());
            }
            let frame = serde_json::from_slice::<Value>(&bytes[6..6 + header_len])
                .map_err(|error| format!("Starlink 二进制帧头解析失败：{error}"))?;
            let payload = &bytes[6 + header_len..];
            if frame.get("op").and_then(Value::as_str) == Some("_z") {
                let decoder = GzDecoder::new(payload);
                let mut raw = Vec::new();
                decoder
                    .take((MAX_FRAME_BYTES + 1) as u64)
                    .read_to_end(&mut raw)
                    .map_err(|error| format!("Starlink 零解压透传帧解压失败：{error}"))?;
                if raw.len() > MAX_FRAME_BYTES {
                    return Err("Starlink 帧超过 32 MiB".into());
                }
                let mut inner = serde_json::from_slice::<Value>(&raw)
                    .map_err(|error| format!("Starlink 帧解析失败：{error}"))?;
                // 中转站仅在极小外层头写入了 clientId：解包后同步回内层 JSON。
                if let (Some(cid), Value::Object(map)) =
                    (frame.get("clientId").and_then(Value::as_str), &mut inner)
                {
                    if !cid.is_empty() {
                        map.insert("clientId".into(), Value::String(cid.to_string()));
                    }
                }
                return Ok(DecodedWsFrame {
                    frame: inner,
                    binary: None,
                });
            }
            return Ok(DecodedWsFrame {
                frame,
                binary: Some(payload.to_vec()),
            });
        }
    }
    Ok(DecodedWsFrame {
        frame: decode_ws_msg(message)?,
        binary: None,
    })
}

fn encode_ws_msg(value: &Value) -> Result<Message, String> {
    let raw = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err("Starlink 帧超过 32 MiB".into());
    }
    if raw.len() < COMPRESS_MIN_BYTES {
        return Ok(Message::Text(String::from_utf8_lossy(&raw).into_owned().into()));
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&raw).map_err(|error| error.to_string())?;
    let compressed = encoder.finish().map_err(|error| error.to_string())?;
    if compressed.len() > MAX_FRAME_BYTES {
        return Err("Starlink 压缩帧超过 32 MiB".into());
    }
    Ok(Message::Binary(compressed.into()))
}

fn decode_ws_msg(message: Message) -> Result<Value, String> {
    match message {
        Message::Text(text) if text.len() <= MAX_FRAME_BYTES => {
            serde_json::from_str(text.as_str()).map_err(|error| format!("Starlink 帧解析失败：{error}"))
        }
        Message::Binary(bytes) => {
            let decoder = GzDecoder::new(&bytes[..]);
            let mut raw = Vec::new();
            // 限制解压上限，避免压缩炸弹把内存吃光。
            decoder
                .take((MAX_FRAME_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .map_err(|error| format!("Starlink 帧解压失败：{error}"))?;
            if raw.len() > MAX_FRAME_BYTES {
                return Err("Starlink 帧超过 32 MiB".into());
            }
            serde_json::from_slice(&raw).map_err(|error| format!("Starlink 帧解析失败：{error}"))
        }
        _ => Err("无效的 Starlink 帧".into()),
    }
}

async fn read_asset(path: &str) -> Result<(String, Vec<u8>), String> {
    const ALLOWED: [&str; 11] = [
        "png", "jpg", "jpeg", "webp", "gif", "bmp", "svg", "ico", "avif", "tif", "tiff",
    ];
    let file = std::path::Path::new(path);
    let extension = file
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    if !ALLOWED.contains(&extension.as_str()) {
        return Err("该文件类型不支持通过 Starlink 图片通道读取".into());
    }
    let metadata = std::fs::metadata(file).map_err(|error| format!("无法读取文件：{error}"))?;
    if metadata.len() > ASSET_MAX_BYTES {
        return Err("图片超过 20 MiB".into());
    }
    let bytes = tokio::task::spawn_blocking({
        let path = file.to_path_buf();
        move || std::fs::read(path)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("无法读取文件：{error}"))?;
    let mime = match extension.as_str() {
        "svg" => "image/svg+xml".to_string(),
        "ico" => "image/x-icon".to_string(),
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "tif" | "tiff" => "image/tiff".to_string(),
        other => format!("image/{other}"),
    };
    Ok((mime, bytes))
}

#[derive(Debug)]
struct WebAssetPayload {
    path: String,
    mime: String,
    immutable: bool,
    bytes: Vec<u8>,
}

/// 规范化中转站发来的前端静态资源路径，拦截目录穿越与非法字符。
fn normalize_web_asset_path(raw: &str) -> Result<String, &'static str> {
    let without_suffix = raw.split(['?', '#']).next().unwrap_or_default();
    let decoded = percent_decode(without_suffix);
    if decoded.contains('\0') || decoded.contains('\\') {
        return Err("非法的前端资源路径");
    }
    let trailing_slash = decoded.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains(':') {
            return Err("非法的前端资源路径");
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        return Ok("index.html".to_string());
    }
    let mut normalized = parts.join("/");
    if trailing_slash {
        normalized.push_str("/index.html");
    }
    if normalized.len() > 512 {
        return Err("前端资源路径过长");
    }
    Ok(normalized)
}

fn is_immutable_web_asset(normalized: &str) -> bool {
    normalized.starts_with("assets/")
}

fn has_file_extension(normalized: &str) -> bool {
    let last = normalized.rsplit('/').next().unwrap_or(normalized);
    matches!(last.rfind('.'), Some(idx) if idx > 0 && idx + 1 < last.len())
}

fn web_asset_mime(normalized: &str, fallback: &str) -> String {
    let ext = std::path::Path::new(normalized)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8".to_string(),
        "js" | "mjs" => "text/javascript; charset=utf-8".to_string(),
        "css" => "text/css; charset=utf-8".to_string(),
        "json" => "application/json; charset=utf-8".to_string(),
        "webmanifest" => "application/manifest+json; charset=utf-8".to_string(),
        "svg" => "image/svg+xml".to_string(),
        "png" => "image/png".to_string(),
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "webp" => "image/webp".to_string(),
        "gif" => "image/gif".to_string(),
        "ico" => "image/x-icon".to_string(),
        "woff" => "font/woff".to_string(),
        "woff2" => "font/woff2".to_string(),
        "ttf" => "font/ttf".to_string(),
        "otf" => "font/otf".to_string(),
        "wasm" => "application/wasm".to_string(),
        "txt" => "text/plain; charset=utf-8".to_string(),
        _ => {
            let trimmed = fallback.trim();
            if trimmed.is_empty() {
                "application/octet-stream".to_string()
            } else {
                trimmed.to_string()
            }
        }
    }
}

fn is_dev_unbundled_assets(app: &AppHandle) -> bool {
    app.asset_resolver().iter().next().is_none()
}

fn starlink_host_version(app: &AppHandle) -> String {
    let base = app.package_info().version.to_string();
    if is_dev_unbundled_assets(app) {
        format!("{base}-dev")
    } else {
        base
    }
}

fn dev_project_root() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?;
    if root.join("package.json").is_file() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

fn read_disk_web_asset(dist_dir: &Path, normalized: &str) -> Result<WebAssetPayload, (u16, String)> {
    let candidate = dist_dir.join(normalized);
    let (resolved_path, target_file) = if candidate.is_file() {
        (normalized.to_string(), candidate)
    } else if normalized != "index.html" && !has_file_extension(normalized) {
        let fallback = dist_dir.join("index.html");
        if !fallback.is_file() {
            return Err((404, "前端入口 index.html 不存在（请先执行 npm run build）".to_string()));
        }
        ("index.html".to_string(), fallback)
    } else {
        return Err((404, format!("前端资源不存在：{normalized}")));
    };
    let root = dist_dir.canonicalize().map_err(|_| (404, "请先执行 npm run build".to_string()))?;
    let target_file = target_file.canonicalize().map_err(|_| (404, "资源不存在".to_string()))?;
    if !target_file.starts_with(root) {
        return Err((403, "资源路径越界".to_string()));
    }
    let metadata = std::fs::metadata(&target_file)
        .map_err(|error| (500, format!("无法读取前端资源元信息：{error}")))?;
    if metadata.len() > ASSET_MAX_BYTES {
        return Err((413, "前端资源超过 20 MiB".to_string()));
    }
    let bytes = std::fs::read(&target_file)
        .map_err(|error| (500, format!("无法读取前端资源：{error}")))?;
    let mime = web_asset_mime(&resolved_path, "");
    Ok(WebAssetPayload {
        immutable: is_immutable_web_asset(&resolved_path),
        path: resolved_path,
        mime,
        bytes,
    })
}

fn lookup_embedded_web_asset(app: &AppHandle, normalized: &str) -> Option<(String, Vec<u8>)> {
    let resolver = app.asset_resolver();
    let mut has_embedded_index = false;
    let mut exact_match = false;
    for (key, _) in resolver.iter() {
        has_embedded_index = true;
        if key.trim_start_matches('/') == normalized {
            exact_match = true;
            break;
        }
    }
    // 生产包里 `get()` 遇到缺失资源会静默回退到 `index.html`：若精确键不存在必须显式拒绝，
    // 防止缺失的旧 chunk 被当成 HTML 返回并按 immutable 缓存。
    if has_embedded_index && !exact_match {
        return None;
    }
    let asset = resolver.get(normalized.to_string())?;
    let mime = web_asset_mime(normalized, &asset.mime_type);
    Some((mime, asset.bytes))
}

/// 读取桌面端内嵌的前端静态资源，供中转站在纯中转模式下按需拉取并缓存；
/// 在 `npm run tauri dev` 等未内嵌产物的开发模式下，仅读取预先构建的 `dist/`。
async fn read_web_asset(app: &AppHandle, raw_path: &str) -> Result<WebAssetPayload, (u16, String)> {
    let normalized = normalize_web_asset_path(raw_path).map_err(|error| (400, error.to_string()))?;
    if cfg!(debug_assertions) && is_dev_unbundled_assets(app) {
        if let Some(root) = dev_project_root() {
            let dist_dir = root.join("dist");
            let path_owned = normalized.clone();
            return tokio::task::spawn_blocking(move || read_disk_web_asset(&dist_dir, &path_owned))
                .await
                .map_err(|error| (500, error.to_string()))?;
        }
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let (resolved_path, (mime, bytes)) = match lookup_embedded_web_asset(&app, &normalized) {
            Some(found) => (normalized.clone(), found),
            // 无后缀路径（SPA 路由）才允许回退到 index.html；带后缀的资源缺失必须返回 404。
            None if normalized != "index.html" && !has_file_extension(&normalized) => {
                let found = lookup_embedded_web_asset(&app, "index.html")
                    .ok_or_else(|| (404, "前端入口 index.html 不存在".to_string()))?;
                ("index.html".to_string(), found)
            }
            None => return Err((404, format!("前端资源不存在：{normalized}"))),
        };
        if bytes.len() as u64 > ASSET_MAX_BYTES {
            return Err((413, "前端资源超过 20 MiB".to_string()));
        }
        Ok(WebAssetPayload {
            immutable: is_immutable_web_asset(&resolved_path),
            path: resolved_path,
            mime,
            bytes,
        })
    })
    .await
    .map_err(|error| (500, error.to_string()))?
}

// ---------------------------------------------------------------- 命令

fn target_id(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    digest[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

fn host_config(app: &AppHandle) -> Option<(String, String, String)> {
    let state = app.state::<crate::AppState>();
    let settings = state.settings.lock().unwrap();
    if !settings.starlink_host_enabled {
        return None;
    }
    let token = settings.relay_token.trim().to_string();
    if token.is_empty() {
        return None;
    }
    // 本机作为目标机：只连自己的团队中转站。starlink_server 是「我连别人」时记住的地址，
    // 用它会把 host 挂到错误的服务器上。
    let server = crate::relay::resolve_relay_server(&settings.relay_server);
    if server.is_empty() {
        return None;
    }
    let name = crate::relay::relay_display_name(&settings);
    Some((server, token, name))
}

/// 本机 host 服务：只在开启且配了团队 token 时连中转站，断线退避重连。
pub fn start_host(app: AppHandle) {
    let state = app.state::<StarlinkState>().host.clone();
    tauri::async_runtime::spawn(async move {
        let mut attempt = 0usize;
        loop {
            let Some((server, token, name)) = host_config(&app) else {
                state.set_connected(&app, false, "");
                {
                    let mut status = state.status.lock().unwrap();
                    status.last_error = None;
                }
                state.notify.notified().await;
                attempt = 0;
                continue;
            };
            match state.run(&app, &server, &token, &name).await {
                Ok(()) => {
                    attempt = 0;
                    continue;
                }
                Err(error) => {
                    state.set_error(&app, error);
                    attempt += 1;
                }
            }
            let delay = RECONNECT_DELAYS_SECS[attempt.min(RECONNECT_DELAYS_SECS.len() - 1)];
            tokio::select! {
                _ = state.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
        }
    });
}

#[tauri::command]
pub fn starlink_status(app: AppHandle) -> StarlinkStatus {
    app.state::<StarlinkState>().client.status(&app)
}

#[tauri::command]
pub async fn starlink_connect(app: AppHandle, server: String, token: String) -> Result<StarlinkStatus, String> {
    let server = crate::relay::resolve_relay_server(server.trim());
    let token = token.trim().to_string();
    if server.is_empty() {
        return Err("请先填写 Starlink 中转站地址".into());
    }
    if token.is_empty() {
        return Err("请先填写目标机的 Starlink 配对码".into());
    }
    let client = app.state::<StarlinkState>().client.clone();
    let status = client.connect(&app, server.clone(), token).await?;
    // 马上要 reload 切入目标机：先把本机 PTY 上的旧本机视图摘干净，
    // 否则旧 webview 的僵尸订阅者会占着 primary 并卡死本机读线程。
    if let Some(terminals) = app.try_state::<crate::workspace_terminal::TerminalManager>() {
        terminals.detach_local_viewers();
    }
    // 记住中转地址：与本机 relay_server 相同时不必单独存（空 = 回退 relay_server）。
    let updated = {
        let state = app.state::<crate::AppState>();
        let mut settings = state.settings.lock().unwrap();
        let same_as_relay = crate::relay::resolve_relay_server(&settings.relay_server) == server;
        let next = if same_as_relay { String::new() } else { server };
        if settings.starlink_server == next {
            None
        } else {
            settings.starlink_server = next;
            settings.save(&state.config_dir);
            Some(settings.clone())
        }
    };
    // emit 必须在锁外：监听方会回读 settings，持锁广播就是死锁。
    if let Some(updated) = updated {
        let _ = tauri::Emitter::emit(&app, "settings:changed", &updated);
    }
    Ok(status)
}

#[tauri::command]
pub fn starlink_disconnect(app: AppHandle) -> StarlinkStatus {
    let state = app.state::<StarlinkState>();
    state.client.shutdown_session(&app);
    state.client.status(&app)
}

// This command is local only. dispatch_invoke rejects starlink_* before
// constructing an IPC request on behalf of a remote client.
#[tauri::command]
pub fn starlink_publish_window_tabs(
    app: AppHandle,
    webview: Webview,
    tabs: Vec<WindowTab>,
    current: Option<String>,
) -> Result<(), String> {
    crate::workspace_terminal::require_main(&webview)?;
    let state = app.state::<StarlinkState>();
    let status = state.host.status(&app);
    if crate::server::is_headless() || state.client.is_active() || !status.enabled || !status.connected {
        return Ok(());
    }
    let changed = state.host.window_tabs.lock().unwrap().update(tabs, current);
    if changed && status.clients > 0 {
        // A client can emit events too. This event only invalidates the
        // snapshot, it never supplies trusted tab IDs or changes focus.
        let _ = app.emit("window-tabs:changed", ());
    }
    Ok(())
}

#[tauri::command]
pub fn get_host_window_tabs(app: AppHandle) -> Option<WindowTabs> {
    let state = app.state::<StarlinkState>();
    let status = state.host.status(&app);
    if crate::server::is_headless() || state.client.is_active() || !status.enabled || !status.connected {
        return None;
    }
    let snapshot = state.host.window_tabs.lock().unwrap().clone();
    Some(snapshot)
}

#[tauri::command]
pub fn starlink_pairing_code(app: AppHandle, regenerate: Option<bool>) -> Result<String, String> {
    let state = app.state::<StarlinkState>();
    let status = state.host.status(&app);
    if !status.enabled || !status.connected || state.client.is_active() {
        return Err("请先开启本机 Starlink 服务并等待就绪".into());
    }
    let active = state.host.pairing.lock().unwrap();
    let code = active.as_ref().ok_or("配对码已失效")?;
    if !regenerate.unwrap_or(false) {
        return Ok(code.clone());
    }
    let new_code = regenerate_pairing(&app.state::<crate::AppState>().config_dir)?;
    drop(active);
    state.host.notify_config_changed();
    Ok(new_code)
}

#[tauri::command]
pub fn starlink_set_host_enabled(app: AppHandle, enabled: bool) -> Result<StarlinkStatus, String> {
    let state = app.state::<StarlinkState>();
    {
        let app_state = app.state::<crate::AppState>();
        let changed = {
            let mut settings = app_state.settings.lock().unwrap();
            if settings.starlink_host_enabled == enabled {
                None
            } else {
                settings.starlink_host_enabled = enabled;
                settings.save(&app_state.config_dir);
                Some(settings.clone())
            }
        };
        if let Some(updated) = changed {
            state.host.notify_config_changed();
            let _ = app.emit("settings:changed", &updated);
        }
    }
    Ok(state.client.status(&app))
}

#[tauri::command]
pub fn starlink_subscribe(app: AppHandle, event: String) -> Result<(), String> {
    app.state::<StarlinkState>().client.subscribe(&event)
}

#[tauri::command]
pub fn starlink_unsubscribe(app: AppHandle, event: String) {
    app.state::<StarlinkState>().client.unsubscribe(&event);
}

#[tauri::command]
pub fn starlink_emit(app: AppHandle, event: String, payload: Option<Value>) -> Result<(), String> {
    app.state::<StarlinkState>()
        .client
        .emit(&event, payload.unwrap_or(Value::Null))
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDirEntry {
    pub name: String,
    pub path: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDirShortcut {
    pub label: String,
    pub path: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDirListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<RemoteDirEntry>,
    pub shortcuts: Vec<RemoteDirShortcut>,
    pub home: String,
}

/// 浏览**目标机**的目录：A 端远程选目录时用它。
#[tauri::command]
pub fn starlink_browse_dir(state: State<'_, crate::AppState>, path: Option<String>) -> Result<RemoteDirListing, String> {
    let projects = state.projects.lock().unwrap().projects.clone();
    browse_dir(path.as_deref(), &projects)
}

fn browse_dir(path: Option<&str>, projects: &[String]) -> Result<RemoteDirListing, String> {
    let home = user_home();
    let target = path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&home));
    let mut entries = Vec::new();
    let listing = std::fs::read_dir(&target).map_err(|error| format!("无法读取目录 {}：{error}", target.display()))?;
    for entry in listing.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        entries.push(RemoteDirEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path().display().to_string(),
        });
    }
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    let mut shortcuts = Vec::new();
    if !home.is_empty() {
        shortcuts.push(RemoteDirShortcut {
            label: "主目录".into(),
            path: home.clone(),
        });
    }
    for root in root_shortcuts() {
        shortcuts.push(root);
    }
    let mut seen: HashSet<String> = shortcuts.iter().map(|item| item.path.to_lowercase()).collect();
    for project in projects {
        if seen.insert(project.to_lowercase()) {
            shortcuts.push(RemoteDirShortcut {
                label: project.rsplit(['\\', '/']).next().unwrap_or(project).to_string(),
                path: project.clone(),
            });
        }
    }
    Ok(RemoteDirListing {
        path: target.display().to_string(),
        parent: target.parent().map(|parent| parent.display().to_string()),
        entries,
        shortcuts,
        home,
    })
}

fn user_home() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

fn root_shortcuts() -> Vec<RemoteDirShortcut> {
    #[cfg(windows)]
    {
        ('A'..='Z')
            .filter_map(|letter| {
                let path = format!("{letter}:\\");
                std::path::Path::new(&path)
                    .exists()
                    .then(|| RemoteDirShortcut {
                        label: format!("{letter}:"),
                        path,
                    })
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![RemoteDirShortcut {
            label: "/".into(),
            path: "/".into(),
        }]
    }
}

/// 原生 asset 协议把路径放在 URI path 里（Windows 为 `http://asset.localhost/...`）。
/// 只去掉最前面那个 URL 路径斜杠：Unix 绝对路径自身也以 `/` 开头，全剔就会变成相对路径。
pub fn decode_asset_path(uri_path: &str) -> String {
    percent_decode(uri_path.strip_prefix('/').unwrap_or(uri_path))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names_match_tauri_rules() {
        assert!(valid_event_name("chat:delta"));
        assert!(valid_event_name("session-shortcut:new-session"));
        assert!(!valid_event_name(""));
        assert!(!valid_event_name("bad name"));
        assert!(!valid_event_name(&"a".repeat(129)));
    }

    #[test]
    fn intercept_channel_never_swallows_local_high_bit_channels() {
        let host = StarlinkHost::new();
        // 回归保护：本机 `new Channel()` 的随机 u32 有一半落在高位段，
        // 它们从未经 register_channel 分配，必须一律放行（否则本机终端白屏）。
        for id in [SYNTHETIC_CHANNEL_BASE + 99_999, 0xFFFF_1234, 17] {
            assert!(
                !host.intercept_channel(CallbackFn(id), 0, &InvokeResponseBody::Json("{}".into())),
                "本机 channel {id:#x} 被误吞"
            );
            assert!(!host.is_remote_channel(id));
        }
    }

    #[test]
    fn retired_synthetic_channels_are_swallowed_but_not_reported_remote() {
        let host = StarlinkHost::new();
        let active = host.register_channel("client-a", 17);
        assert_eq!(active, SYNTHETIC_CHANNEL_BASE);
        assert!(host.is_remote_channel(active));
        assert!(host.intercept_channel(
            CallbackFn(active),
            0,
            &InvokeResponseBody::Json("{}".into())
        ));
        // 模拟客户端断开：移入退役表后到达的残留帧应被吞掉。
        let dropped: Vec<u32> = {
            let mut channels = host.channels.lock().unwrap();
            let dropped: Vec<u32> = channels.keys().copied().collect();
            channels.clear();
            dropped
        };
        host.remember_retired(&dropped);
        assert!(!host.is_remote_channel(active));
        assert!(host.intercept_channel(
            CallbackFn(active),
            0,
            &InvokeResponseBody::Json("{}".into())
        ));

        // 退役表有上限，超限 FIFO 淘汰后不应再拦截。
        let mut retired = RetiredChannels::default();
        for offset in 0..(RetiredChannels::LIMIT as u32 + 8) {
            retired.insert(SYNTHETIC_CHANNEL_BASE + offset);
        }
        assert!(!retired.contains(SYNTHETIC_CHANNEL_BASE));
        assert!(retired.contains(SYNTHETIC_CHANNEL_BASE + 8));
    }

    #[test]
    fn channel_ids_are_rewritten_recursively() {
        let host = StarlinkHost::new();
        let mut payload = json!({
            "channel": "__CHANNEL__:17",
            "nested": {"list": ["plain", "__CHANNEL__:42"]},
            "number": 7,
        });
        rewrite_channels(&host, "client-a", &mut payload);
        let first = payload["channel"].as_str().unwrap();
        let second = payload["nested"]["list"][1].as_str().unwrap();
        assert_eq!(first, format!("{CHANNEL_PREFIX}{SYNTHETIC_CHANNEL_BASE}"));
        assert_eq!(second, format!("{CHANNEL_PREFIX}{}", SYNTHETIC_CHANNEL_BASE + 1));
        assert_eq!(payload["nested"]["list"][0], "plain");
        let channels = host.channels.lock().unwrap();
        assert_eq!(channels[&SYNTHETIC_CHANNEL_BASE].client_cb, 17);
        assert_eq!(channels[&(SYNTHETIC_CHANNEL_BASE + 1)].client_id, "client-a");
    }

    #[test]
    fn frames_round_trip_and_compress() {
        let small = json!({"op": "event", "payload": 1});
        let message = encode_ws_msg(&small).unwrap();
        assert!(matches!(message, Message::Text(_)));
        assert_eq!(decode_ws_msg(message).unwrap(), small);

        let large = json!({"op": "event", "payload": "x".repeat(8192)});
        let message = encode_ws_msg(&large).unwrap();
        let Message::Binary(bytes) = &message else { panic!("大帧必须是 gzip 二进制") };
        assert!(bytes.len() < 4096);
        assert_eq!(decode_ws_msg(message).unwrap(), large);
    }

    #[test]
    fn window_tabs_are_scoped_ordered_and_do_not_serialize_drafts() {
        let mut first = WindowTabs::new();
        assert_ne!(first.source, WindowTabs::new().source);
        assert!(first.update(vec![], None));
        assert!(!first.update(vec![], None));
        let tab = |id: &str| WindowTab {
            root_id: id.to_owned(),
            thread_id: id.to_owned(),
            pinned: false,
        };
        assert!(first.update(vec![tab("a"), tab("b")], Some("b".into())));
        assert!(first.update(vec![tab("b"), tab("a")], Some("b".into())));
        assert!(first.update(vec![tab("b"), tab("a")], Some("a".into())));
        let wire = serde_json::to_value(first).unwrap();
        assert_eq!(wire["window"], "main");
        assert_eq!(wire["revision"], 4);
        assert_eq!(wire["tabs"][0], json!({"rootId":"b", "threadId":"b", "pinned":false}));
        assert!(serde_json::from_value::<WindowTab>(json!({
            "rootId":"a", "threadId":"a", "pinned":false, "draft":"private"
        })).is_err());
    }

    #[test]
    fn terminal_resume_is_scoped_to_the_exact_window_and_connection() {
        let mut snapshot = WindowTabs::new();
        snapshot.update(vec![WindowTab {
            root_id: "root".into(), thread_id: "stage".into(), pinned: true,
        }], None);
        let mut client = TabSession::new();
        let action = json!({"kind": "resumeTerminal", "mode": "antigravity", "binding": "saved"});
        let req = TabEdit {
            session: client.id.to_string(), sequence: 1, action: serde_json::from_value(action.clone()).unwrap(),
            source: snapshot.source.clone(), window: "main".into(), revision: snapshot.revision,
            root_id: "root".into(), thread_id: "stage".into(),
        };
        assert!(req.validate(&snapshot).is_ok());
        for field in ["command", "args", "cwd", "account", "ptyId"] {
            let mut invalid = action.clone();
            invalid[field] = json!("client-controlled");
            assert!(serde_json::from_value::<TabAction>(invalid).is_err());
        }
        assert!(TabEdit { thread_id: "root".into(), ..req.clone() }.validate(&snapshot).is_err());
        assert!(TabEdit { source: "other".into(), ..req.clone() }.validate(&snapshot).is_err());
        assert!(client.check(&req, true).is_ok());
        assert!(client.check(&req, true).is_err());
        assert!(TabSession::new().check(&req, false).is_err());
        snapshot.update(vec![], None);
        assert!(req.validate(&snapshot).is_err());
    }

    #[test]
    fn close_requires_exact_window_revision_stage_and_unpinned_root() {
        let mut snapshot = WindowTabs::new();
        snapshot.update(vec![WindowTab {
            root_id: "root".into(), thread_id: "stage".into(), pinned: false,
        }], None);
        let mut client = TabSession::new();
        let req = TabEdit {
            session: client.id.to_string(), sequence: 1, action: TabAction::Close,
            source: snapshot.source.clone(), window: "main".into(), revision: snapshot.revision,
            root_id: "root".into(), thread_id: "stage".into(),
        };
        assert!(req.validate(&snapshot).is_ok());
        for invalid in [
            TabEdit { source: "other".into(), ..req.clone() },
            TabEdit { window: "other".into(), ..req.clone() },
            TabEdit { root_id: "stage".into(), ..req.clone() },
            TabEdit { thread_id: "root".into(), ..req.clone() },
            TabEdit { revision: 0, ..req.clone() },
        ] {
            assert!(invalid.validate(&snapshot).is_err());
        }
        assert!(client.check(&req, true).is_ok());
        assert!(client.check(&req, false).is_ok());
        assert!(client.check(&req, true).is_err());
        assert!(TabSession::new().check(&req, true).is_err());
        let open = TabEdit { root_id: "new".into(), thread_id: "new".into(), action: TabAction::Open, ..req.clone() };
        assert!(open.validate(&snapshot).is_ok());
        assert!(TabEdit { revision: 0, ..open }.validate(&snapshot).is_err());
        assert!(TabEdit { action: TabAction::Move { anchor: "unknown".into(), after: true }, ..req.clone() }.validate(&snapshot).is_err());
        snapshot.tabs[0].pinned = true;
        assert!(TabEdit { action: TabAction::Pin { pinned: false }, ..req.clone() }.validate(&snapshot).is_ok());
        assert!(req.validate(&snapshot).is_err());
        snapshot.update(vec![], None);
        assert!(req.validate(&snapshot).is_err());
        assert!(LOCAL_ONLY_COMMANDS.contains(&"starlink_claim_tab_edit"));
        assert!(LOCAL_ONLY_COMMANDS.contains(&"starlink_finish_tab_edit"));
    }

    #[test]
    fn agy_provider_settings_cannot_launch_or_change_local_account_via_starlink() {
        let saved=json!({"provider":{"agy":{"preset":"agy-acp","options":{"agyAccount":"work"}},"normal":{"api":"openai-responses"}}});
        for cmd in ["nova_agy_provider_accounts","nova_agy_provider_create_account","nova_agy_provider_login","nova_agy_provider_auth_status"] {
            assert!(agy_provider_remote_forbidden(cmd,&json!({}),false,None));
        }
        assert!(agy_provider_remote_forbidden("fetch_lyra_models",&json!({"provider":{"api":"agy-acp"}}),false,None));
        assert!(!agy_provider_remote_forbidden("fetch_lyra_models",&json!({"provider":{"api":"openai-responses"}}),false,None));
        assert!(agy_provider_remote_forbidden("fetch_lyra_models",&json!({}),true,None));
        let preserved=json!({"config":{"provider":{"agy":{"preset":"agy-acp","options":{"agyAccount":"work"}},"normal":{"api":"anthropic-messages"}}}});
        assert!(!agy_provider_remote_forbidden("save_lyra_config",&preserved,false,Some(&saved)));
        let mut changed=preserved.clone();changed["config"]["provider"]["agy"]["options"]["agyBinary"]=json!("other-binary");
        assert!(agy_provider_remote_forbidden("save_lyra_config",&changed,false,Some(&saved)));
        changed=preserved.clone();changed["config"]["provider"]["agy"]["options"]["agyAccount"]=json!("other");
        assert!(agy_provider_remote_forbidden("save_lyra_config",&changed,false,Some(&saved)));
        assert!(agy_provider_remote_forbidden("save_lyra_config",&preserved,true,Some(&saved)));
        assert!(!agy_provider_remote_forbidden("send_prompt",&json!({"model":"agy/m"}),false,None));
    }

    #[test]
    fn local_only_commands_stay_on_the_frontend_machine() {
        for cmd in [
            "starlink_status",
            "starlink_pairing_code",
            "starlink_publish_window_tabs",
            "start_window_drag",
            "clipboard_image",
            "read_local_attachment",
            "take_restore_thread",
            "take_restore_bots",
            // 跨机文件读写：原生文件框在 A，字节必须在 A 落盘/读取。
            "starlink_read_local_file",
            "starlink_write_local_file",
        ] {
            assert!(LOCAL_ONLY_COMMANDS.contains(&cmd), "{cmd} 必须留在 A 本机");
        }
        // 目录浏览与活跃会话上报必须在目标机生效，其余业务命令全部转发。
        assert!(!LOCAL_ONLY_COMMANDS.contains(&"starlink_browse_dir"));
        assert!(!LOCAL_ONLY_COMMANDS.contains(&"report_activity"));
        assert!(!LOCAL_ONLY_COMMANDS.contains(&"get_status"));
    }

    #[test]
    fn client_active_threads_track_per_client_and_clear() {
        let host = StarlinkHost::new();
        assert!(!host.is_thread_active_on_any_client("t-1"));
        host.report_client_activity("c-1", &json!({"threadId":"t-1","visibleThreadIds":["t-1","pane"]}));
        assert!(host.is_thread_active_on_any_client("pane"));
        host.report_client_activity("c-2", &json!({"threadId":"t-2"}));
        assert!(host.is_thread_active_on_any_client("t-1"));
        assert!(host.is_thread_active_on_any_client("t-2"));
        assert!(!host.is_thread_active_on_any_client("t-3"));

        // c-1 切换到 t-3，不应影响 c-2 对 t-2 的流式观察。
        host.report_client_activity("c-1", &json!({"threadId":"t-3"}));
        assert!(!host.is_thread_active_on_any_client("pane"));
        assert!(!host.is_thread_active_on_any_client("t-1"));
        assert!(host.is_thread_active_on_any_client("t-2"));
        assert!(host.is_thread_active_on_any_client("t-3"));

        // 退出会话页（None）时移除。
        host.report_client_activity("c-1", &Value::Null);
        assert!(!host.is_thread_active_on_any_client("t-3"));
        assert!(host.is_thread_active_on_any_client("t-2"));
    }

    #[test]
    fn asset_paths_are_percent_decoded() {
        assert_eq!(decode_asset_path("/C%3A%5CUsers%5Ca%20b.png"), "C:\\Users\\a b.png");
        assert_eq!(decode_asset_path("/tmp/x.png"), "tmp/x.png");
        // Unix 绝对路径不能把开头的斜杠吃掉
        assert_eq!(decode_asset_path("//tmp/x.png"), "/tmp/x.png");
        assert_eq!(decode_asset_path("/bad%2"), "bad%2");
    }

    #[test]
    fn handshake_errors_are_explained() {
        assert_eq!(map_handshake_error("WS 握手返回 HTTP 401".into()), "凭据无效或配对已撤销");
        assert_eq!(map_handshake_error("WS 握手返回 HTTP 503".into()), "目标机不在线或未开启 Starlink");
    }

    #[test]
    fn browse_dir_lists_only_directories() {
        let root = std::env::temp_dir().join(format!("nova-starlink-{}", std::process::id()));
        let child = root.join("sub");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(root.join("file.txt"), b"x").unwrap();
        let listing = browse_dir(Some(root.to_str().unwrap()), &["/proj/demo".to_string()]).unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "sub");
        assert_eq!(listing.entries[0].path, child.display().to_string());
        assert_eq!(listing.parent, root.parent().map(|path| path.display().to_string()));
        assert!(listing.shortcuts.iter().any(|item| item.path == "/proj/demo"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn web_asset_paths_are_normalized_and_guarded() {
        assert_eq!(normalize_web_asset_path("").unwrap(), "index.html");
        assert_eq!(normalize_web_asset_path("/").unwrap(), "index.html");
        assert_eq!(normalize_web_asset_path("/index.html?token=abc#top").unwrap(), "index.html");
        assert_eq!(
            normalize_web_asset_path("/assets/index-AbC123.js?v=1").unwrap(),
            "assets/index-AbC123.js"
        );
        assert_eq!(normalize_web_asset_path("/sub/").unwrap(), "sub/index.html");
        assert!(normalize_web_asset_path("../secret.txt").is_err());
        assert!(normalize_web_asset_path("/assets/%2e%2e/secret.txt").is_err());
        assert!(normalize_web_asset_path("assets\\foo.js").is_err());
        assert!(normalize_web_asset_path("C:/Windows/win.ini").is_err());
        assert!(normalize_web_asset_path("a\0b.js").is_err());
    }

    #[test]
    fn web_asset_mime_and_immutability_follow_vite_layout() {
        assert!(is_immutable_web_asset("assets/index-abc.js"));
        assert!(!is_immutable_web_asset("index.html"));
        assert!(!is_immutable_web_asset("starlink-sw.js"));
        assert!(has_file_extension("assets/index-abc.js"));
        assert!(!has_file_extension("chat/session-1"));
        assert_eq!(web_asset_mime("index.html", ""), "text/html; charset=utf-8");
        assert_eq!(web_asset_mime("assets/app.js", ""), "text/javascript; charset=utf-8");
        assert_eq!(web_asset_mime("manifest.webmanifest", "text/plain"), "application/manifest+json; charset=utf-8");
        assert_eq!(web_asset_mime("assets/logo.svg", ""), "image/svg+xml");
        assert_eq!(web_asset_mime("assets/font.woff2", ""), "font/woff2");
        assert_eq!(web_asset_mime("assets/custom.bin", "application/custom"), "application/custom");
    }

    #[test]
    fn binary_envelope_round_trips_without_base64() {
        let header = json!({"op": "asset.res", "id": 7, "ok": true, "mime": "image/png"});
        let body = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
        let msg = encode_binary_envelope(&header, &body).unwrap();
        let Message::Binary(raw) = &msg else { panic!("必须是二进制帧") };
        assert_eq!(&raw[0..2], b"NV");
        let decoded = decode_ws_envelope(msg).unwrap();
        assert_eq!(decoded.frame, header);
        assert_eq!(decoded.binary.unwrap(), body);
    }

    #[test]
    fn maybe_gzip_asset_compresses_text_and_skips_binary_formats() {
        let js = "export const hello = 'world';\n".repeat(200).into_bytes();
        let (gz, enc) = maybe_gzip_asset("text/javascript; charset=utf-8", js.clone());
        assert_eq!(enc, "gzip");
        assert!(gz.len() < js.len() / 2);

        let png = vec![0x89; 4096];
        let (out, enc) = maybe_gzip_asset("image/png", png.clone());
        assert_eq!(enc, "");
        assert_eq!(out, png);
    }

    #[test]
    fn persistent_pairing_is_private_and_bound_to_relay_identity() {
        let dir = tempfile::tempdir().unwrap();
        let load = |server, owner| Pairing::for_host(dir.path(), server, owner).unwrap();
        let code = load("server", "team-credential");
        assert_eq!(code.len(), 36);
        assert_eq!(code, load("server", "team-credential"));
        let file = dir.path().join("starlink-pairing");
        assert!(!std::fs::read_to_string(&file).unwrap().contains("team-credential"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let next = regenerate_pairing(dir.path()).unwrap();
        assert_ne!(code, next);
        assert_eq!(next, load("server", "team-credential"));
        let switched = load("server2", "team-credential");
        assert_ne!(next, switched);
        assert_ne!(switched, load("server2", "other-team"));
        std::fs::write(file, b"invalid").unwrap();
        assert!(Pairing::for_host(dir.path(), "server", "team-credential").is_err());
    }

    #[test]
    fn disabling_host_drops_both_output_lanes_before_late_callbacks() {
        let host = StarlinkHost::new();
        let (high_tx, mut high_rx) = mpsc::unbounded_channel();
        let (low_tx, mut low_rx) = mpsc::unbounded_channel();
        *host.conn.lock().unwrap() = Some(HostConn { high_tx, low_tx });
        host.notify_config_changed();
        assert!(!host.send("old", json!({"op":"event"})));
        assert!(!host.send_low_msg(None, HostOutMsg::Json(json!({"op":"web.asset.res"}))));
        assert!(high_rx.try_recv().is_err());
        assert!(low_rx.try_recv().is_err());
    }

    #[test]
    fn large_web_asset_splits_into_128kb_chunks_on_low_priority_lane() {
        let host = StarlinkHost::new();
        let (high_tx, mut high_rx) = mpsc::unbounded_channel();
        let (low_tx, mut low_rx) = mpsc::unbounded_channel();
        *host.conn.lock().unwrap() = Some(HostConn { high_tx, low_tx });

        // 300 KiB 不可压缩二进制，超过 256 KiB 阈值应按 128 KiB 切成 3 片进入 low_rx。
        let payload = vec![0xAB; 300 * 1024];
        send_web_asset_binary(
            &host,
            None,
            json!("wa-9"),
            "0.1.900",
            WebAssetPayload {
                path: "assets/big.bin".into(),
                mime: "application/octet-stream".into(),
                immutable: true,
                bytes: payload.clone(),
            },
        );
        assert!(high_rx.try_recv().is_err(), "静态资源不应占用高优先级通道");
        let mut reassembled = Vec::new();
        let mut count = 0usize;
        while let Ok(HostOutMsg::BinaryEnvelope { header, body }) = low_rx.try_recv() {
            assert_eq!(header["op"], "web.asset.chunk");
            assert_eq!(header["seq"], count);
            if count == 0 {
                assert_eq!(header["mime"], "application/octet-stream");
            }
            reassembled.extend_from_slice(&body);
            count += 1;
        }
        assert_eq!(count, 3);
        assert_eq!(reassembled, payload);
    }

    #[test]
    fn channel_batching_coalesces_for_capable_clients_and_stays_legacy_otherwise() {
        let host = StarlinkHost::new();
        let (high_tx, mut high_rx) = mpsc::unbounded_channel();
        let (low_tx, _low_rx) = mpsc::unbounded_channel();
        *host.conn.lock().unwrap() = Some(HostConn { high_tx, low_tx });

        host.clients.lock().unwrap().insert(
            "c-batch".into(),
            ClientCaps {
                binary: true,
                batch: true,
                ..ClientCaps::default()
            },
        );
        host.clients.lock().unwrap().insert("c-old".into(), ClientCaps::default());

        let ch_batch = host.register_channel("c-batch", 10);
        let ch_old = host.register_channel("c-old", 20);

        // 旧客户端立即逐帧发送 op="channel"。
        assert!(host.intercept_channel(CallbackFn(ch_old), 0, &InvokeResponseBody::Json("\"hi\"".into())));
        let HostOutMsg::Json(old_frame) = high_rx.try_recv().unwrap() else { panic!("expected json") };
        assert_eq!(old_frame["op"], "channel");
        assert_eq!(old_frame["chId"], 20);

        // 新客户端先进入微批缓存，flush 时合并成一条 op="channel.batch"。
        assert!(host.intercept_channel(CallbackFn(ch_batch), 0, &InvokeResponseBody::Json("\"a\"".into())));
        assert!(host.intercept_channel(CallbackFn(ch_batch), 1, &InvokeResponseBody::Json("\"b\"".into())));
        assert!(high_rx.try_recv().is_err());
        host.flush_all_channel_batches();
        let HostOutMsg::Json(batch_frame) = high_rx.try_recv().unwrap() else { panic!("expected json") };
        assert_eq!(batch_frame["op"], "channel.batch");
        assert_eq!(batch_frame["items"].as_array().unwrap().len(), 2);
        assert_eq!(batch_frame["items"][0]["index"], 0);
        assert_eq!(batch_frame["items"][1]["index"], 1);
    }

    #[test]
    fn zero_decompression_routed_envelope_round_trips_and_propagates_client_id() {
        let large = json!({"op": "invoke", "id": 5, "cmd": "save", "payload": "nova".repeat(500)});
        let msg = encode_routed_json_msg(&large).unwrap();
        let Message::Binary(raw) = &msg else { panic!("大帧应走 NV _z 封包") };
        assert_eq!(&raw[0..2], b"NV");
        // 模拟中转站只重写极小外层头 clientId（不解压 body）
        let hdr_len = u32::from_be_bytes([raw[2], raw[3], raw[4], raw[5]]) as usize;
        let body = &raw[6 + hdr_len..];
        let rewritten = encode_binary_envelope(&json!({"op": "_z", "clientId": "c-99"}), body).unwrap();
        let decoded = decode_ws_envelope(rewritten).unwrap();
        assert!(decoded.binary.is_none());
        assert_eq!(decoded.frame["op"], "invoke");
        assert_eq!(decoded.frame["clientId"], "c-99");
        assert_eq!(decoded.frame["id"], 5);
    }

    #[test]
    fn client_asset_cache_evicts_lru_and_clears() {
        let mut cache = ClientAssetCache::new(10);
        cache.put("a.png".into(), "image/png".into(), vec![1; 5]);
        cache.put("b.png".into(), "image/png".into(), vec![2; 5]);
        assert!(cache.get("a.png").is_some());
        cache.put("c.png".into(), "image/png".into(), vec![3; 5]);
        assert!(cache.get("b.png").is_none());
        assert!(cache.get("a.png").is_some());
        cache.clear();
        assert!(cache.get("a.png").is_none());
    }

    #[test]
    fn disk_assets_are_confined_to_dist() {
        let tmp = tempfile::tempdir().unwrap();
        let dist = tmp.path().join("dist");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::write(dist.join("index.html"), "ok").unwrap();
        std::fs::write(dist.join("assets/main-abc.js"), "script").unwrap();
        std::fs::write(tmp.path().join("other.js"), "secret").unwrap();
        assert!(read_disk_web_asset(&dist, "assets/main-abc.js").unwrap().immutable);
        assert_eq!(read_disk_web_asset(&dist, "chat/123").unwrap().path, "index.html");
        assert_eq!(read_disk_web_asset(&dist, "assets/missing.js").unwrap_err().0, 404);
        assert!(read_disk_web_asset(&dist, "../other.js").is_err());
    }

    #[test]
    fn headless_frame_queue_coalesces_latest_per_client_and_scope_without_starving_high_lane() {
        let host = StarlinkHost::new();
        let (high_tx, mut high_rx) = mpsc::unbounded_channel();
        let (low_tx, mut low_rx) = mpsc::unbounded_channel();
        *host.conn.lock().unwrap() = Some(HostConn { high_tx, low_tx });

        host.enqueue_headless_frame("c1", json!({ "threadId": "t1", "tabTag": "H2", "image": "old-1" }));
        host.enqueue_headless_frame("c1", json!({ "threadId": "t1", "tabTag": "H2", "image": "latest-1" }));
        host.enqueue_headless_frame("c1", json!({ "threadId": "t2", "tabTag": "H3", "image": "latest-2" }));
        host.enqueue_headless_frame("c2", json!({ "threadId": "t1", "tabTag": "H2", "image": "c2-frame" }));

        // Must never push headless:frame onto high_tx or low_tx!
        assert!(high_rx.try_recv().is_err());
        assert!(low_rx.try_recv().is_err());

        // Removing c2 drops only c2's pending frame.
        host.headless_frames.lock().unwrap().remove_client("c2");

        let Some(HostOutMsg::Json(f1)) = host.take_next_headless_frame() else { panic!("expected first frame") };
        assert_eq!(f1["clientId"], "c1");
        assert_eq!(f1["payload"]["threadId"], "t1");
        assert_eq!(f1["payload"]["image"], "latest-1");

        let Some(HostOutMsg::Json(f2)) = host.take_next_headless_frame() else { panic!("expected second frame") };
        assert_eq!(f2["clientId"], "c1");
        assert_eq!(f2["payload"]["threadId"], "t2");
        assert_eq!(f2["payload"]["image"], "latest-2");

        assert!(host.take_next_headless_frame().is_none());
    }
}
