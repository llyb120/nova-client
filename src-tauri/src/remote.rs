//! server 侧远程会话客户端。
//!
//! 优先复用 relay `/v2/ws` 上行与命令推送；旧服务器回退 HTTP `/v2/remote/sync`
//! + `/v2/remote/events`，主 SSE 冗余分流。上下行并行，长连接不阻塞状态上传。
//! 网页端刚打开（bootstrap state）时服务端会 refreshRequested，唤醒桌面补发。
//! 每个运行会话独立维护基线：首包快照，中间与收尾只发变化条目（约 400ms 一拍）。
//! 服务端会回传当前查看会话的轻量校验点；发现缺包或修订错位时只补对应会话。
//! 打开历史会话走一次性 kind=threads 轻量包（不重传 models/projects）；仅首连预热最新会话。
//! 工具条目只同步展示摘要，大 HTTP 请求使用 gzip；大 SSE 事件使用逐事件 gzip+base64。

use crate::http_stream::{decode_sse_json, SseDecoder, SSE_IDLE_TIMEOUT_SECS};
use crate::relay::{gzip_json, resolve_relay_server};
use crate::threads::{AgentKind, Item, PromptImage, Thread};
use crate::{delete_thread, is_running, AppState, SCRATCH_MARK};

#[path = "remote_terminal_ask.rs"]
pub(crate) mod remote_terminal_ask;

pub(crate) use remote_terminal_ask::{
    parse_free_text_for_ask as parse_free_text_for_ask_public,
    ParsedAskAction as ParsedAskActionPublic,
};
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, Mutex};
use tokio::time::{sleep, timeout};

const ACTIVE_INTERVAL: Duration = Duration::from_millis(400);
const IDLE_CONFIG_INTERVAL: Duration = Duration::from_secs(5);
const COMMAND_WATCH_DURATION: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(65);
const REMOTE_HTTP_COMPRESS_AT: usize = 1024;
const REMOTE_SCRATCH_PATH: &str = "__nova_scratch__";
/// 首次连接只预热最新会话；其余历史按点击请求，兼顾首屏速度与流量。
const PREFETCH_RECENT: usize = 1;
const REMOTE_FILE_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// `/fire` 由前端编排（阶段会话 / 验收循环）；Rust 只负责拦截并投递。
/// 任意会进入 `dispatch_prompt` 的来源（IPC、远程、后台重发等）共用此事件。
pub const EV_FIRE_START: &str = "fire:start";
/// 有界面时，远程提示词交给前端统一输入入口处理内置/自定义指令。
pub const EV_REMOTE_PROMPT_DISPATCH: &str = "remote-prompt:dispatch";
/// 有界面时，远程发送/新建反重力 CLI 提示词交由前端终端会话投递。
pub const EV_REMOTE_TERMINAL_SEND: &str = "remote-terminal:send";
/// 保留给前端兜底监听的远程停止反重力 CLI 事件（活 PTY 已优先由 Rust 直写）。
#[allow(dead_code)]
pub const EV_REMOTE_TERMINAL_CANCEL: &str = "remote-terminal:cancel";
/// 保留给前端兜底监听的远程提问卡片事件（提问已改为由 Rust 直写 PTY 执行）。
#[allow(dead_code)]
pub const EV_REMOTE_TERMINAL_ASK: &str = "remote-terminal:ask";

/// 远程 send 在会话忙碌时交给前端 `promptQueue` 展示并 FIFO 投递。
pub const EV_PROMPT_QUEUE_ENQUEUE: &str = "prompt-queue:enqueue";
/// 远程网页撤回排队提示词。
pub const EV_PROMPT_QUEUE_REMOVE: &str = "prompt-queue:remove";
/// 远程网页立即发送排队提示词（运行中走引导）。
pub const EV_PROMPT_QUEUE_SEND_NOW: &str = "prompt-queue:send-now";

/// 远程提示词队列条目：无界面（headless）时暂存，回合结束后按 FIFO 自动投递。
#[derive(Clone)]
struct QueuedRemotePrompt {
    id: String,
    text: String,
    images: Vec<PromptImage>,
}

#[derive(Clone, PartialEq, Eq)]
struct RemoteConfig {
    server: String,
    token: String,
    name: String,
    proxy: String,
    device_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteProject {
    path: String,
    name: String,
}

#[derive(Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RemoteTerminalMenu {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
}

#[derive(Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RemoteThreadMeta {
    id: String,
    title: String,
    cwd: String,
    agent_kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_thread_id: Option<String>,
    created_at: i64,
    updated_at: i64,
    starred: bool,
    running: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    terminal_thread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agy_phase: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSnapshot {
    projects: Vec<RemoteProject>,
    threads: Vec<RemoteThreadMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<Value>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    thread_snapshots: HashMap<String, Value>,
    models: HashMap<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    terminal_menus: Vec<RemoteTerminalMenu>,
    permissions: Vec<Value>,
}

#[derive(Clone, PartialEq, Eq)]
struct RemoteAgySnapshot {
    turns: Vec<crate::workspace_terminal::AgyTurn>,
    phase: Option<String>,
    terminal_ready: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteThreadDelta {
    id: String,
    title: String,
    cwd: String,
    agent_kind: String,
    model: String,
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_thread_id: Option<String>,
    created_at: i64,
    updated_at: i64,
    starred: bool,
    running: bool,
    plan: Value,
    base: ThreadCheckpoint,
    checkpoint: ThreadCheckpoint,
    item_count: usize,
    items: Vec<Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ThreadCheckpoint {
    item_count: usize,
    hash: String,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct RemoteCommand {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    thread_id: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    agent_kind: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<PromptImage>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    request_key: String,
    #[serde(default)]
    option_id: String,
    /// 网页侧生成的排队条目 id，用于撤回 / 立刻发送与桌面队列对齐。
    #[serde(default)]
    queue_id: String,
    #[serde(default)]
    reasoning_effort: String,
    #[serde(default)]
    starred: bool,
    #[serde(default)]
    ask_id: String,
    #[serde(default)]
    skip: bool,
    #[serde(default)]
    submissions: Vec<Value>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct CommandResult {
    id: i64,
    ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Clone)]
struct ServerResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    commands: Vec<RemoteCommand>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    requested_thread_ids: Vec<String>,
    #[serde(default)]
    need_full: bool,
    #[serde(default)]
    revision: i64,
    #[serde(default)]
    resync: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    thread_checkpoints: HashMap<String, ThreadCheckpoint>,
}

#[derive(Clone)]
struct RemoteTransport {
    cfg: RemoteConfig,
    http: reqwest::Client,
    socket: Arc<crate::relay_socket::RelaySocket>,
    incoming_tx: mpsc::UnboundedSender<Result<ServerResponse, String>>,
    incoming: Arc<Mutex<mpsc::UnboundedReceiver<Result<ServerResponse, String>>>>,
}

impl RemoteTransport {
    async fn sync(&self, body: Value) -> Result<ServerResponse, String> {
        if let Some(result) = self.socket.request(&self.cfg.server, &self.cfg.token,
            json!({"version":2, "op":"remote.sync", "data": &body})).await {
            return parse_remote_response(result?);
        }
        let raw = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let mut request = self
            .http
            .post(remote_sync_url(&self.cfg.server)?)
            .header("Authorization", format!("Bearer {}", self.cfg.token))
            .header(
                "X-Relay-Name-Encoded",
                crate::relay::urlencode(&self.cfg.name),
            )
            .header("X-Relay-Device", &self.cfg.device_id)
            .header("Content-Type", "application/json")
            .timeout(REQUEST_TIMEOUT);
        request = if raw.len() >= REMOTE_HTTP_COMPRESS_AT {
            request
                .header("Content-Encoding", "gzip")
                .body(gzip_json(&body)?)
        } else {
            request.body(raw)
        };
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("远控同步返回 HTTP {status}"));
        }
        let value: Value = response.json().await.map_err(|e| e.to_string())?;
        parse_remote_response(value)
    }

    async fn pull(&self) -> Result<ServerResponse, String> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .unwrap_or_else(|| Err("远控事件通道已关闭".into()))
    }

    fn start_command_sse(&self) -> tauri::async_runtime::JoinHandle<()> {
        tauri::async_runtime::spawn(remote_sse_loop(
            self.cfg.clone(),
            self.http.clone(),
            self.incoming_tx.clone(),
            self.socket.clone(),
        ))
    }
}

/// relay WS/主 SSE 的远控事件订阅者。WS 接通时关闭辅助 SSE；
/// 旧服务端保留两条 SSE 冗余，command id 会过滤重复命令。
static MAIN_SSE_SUBSCRIBERS: OnceLock<
    StdMutex<Vec<mpsc::UnboundedSender<Result<ServerResponse, String>>>>,
> = OnceLock::new();

pub(crate) fn publish_main_sse(value: Value) {
    let response = parse_remote_response(value);
    let subscribers = MAIN_SSE_SUBSCRIBERS.get_or_init(|| StdMutex::new(Vec::new()));
    subscribers
        .lock()
        .unwrap()
        .retain(|subscriber| subscriber.send(response.clone()).is_ok());
}

fn start_transport(cfg: RemoteConfig, socket: Arc<crate::relay_socket::RelaySocket>) -> RemoteTransport {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(20));
    if !cfg.proxy.trim().is_empty() {
        if let Ok(proxy) = reqwest::Proxy::all(cfg.proxy.trim()) {
            builder = builder.proxy(proxy);
        }
    }
    let http = builder.build().unwrap_or_default();
    let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
    MAIN_SSE_SUBSCRIBERS
        .get_or_init(|| StdMutex::new(Vec::new()))
        .lock()
        .unwrap()
        .push(incoming_tx.clone());
    RemoteTransport {
        cfg,
        http,
        socket,
        incoming_tx,
        incoming: Arc::new(Mutex::new(incoming_rx)),
    }
}

async fn remote_sse_loop(
    cfg: RemoteConfig,
    http: reqwest::Client,
    incoming: mpsc::UnboundedSender<Result<ServerResponse, String>>,
    socket: Arc<crate::relay_socket::RelaySocket>,
) {
    let mut backoff = Duration::from_secs(1);
    let mut changes = socket.subscribe();
    loop {
        // 未确认旧协议前等待主 WS（包括重连），不能自行另开 HTTP/SSE 通道。
        changes.borrow_and_update();
        if !socket.legacy(&cfg.server, &cfg.token) {
            tokio::select! {
                _ = incoming.closed() => return,
                _ = changes.changed() => continue,
            }
        }
        let result = tokio::select! {
            result = remote_sse_once(&cfg, &http, &incoming, &mut backoff) => result,
            _ = changes.changed() => continue,
        };
        if incoming.is_closed() {
            return;
        }
        let error = result.err().unwrap_or_else(|| "远控 SSE 已断开".into());
        let _ = incoming.send(Err(error));
        let jitter = Duration::from_millis((crate::threads::now_ms() % 500) as u64);
        sleep(backoff + jitter).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn remote_sse_once(
    cfg: &RemoteConfig,
    http: &reqwest::Client,
    incoming: &mpsc::UnboundedSender<Result<ServerResponse, String>>,
    backoff: &mut Duration,
) -> Result<(), String> {
    let request = http
        .get(remote_events_url(&cfg.server)?)
        .header("Authorization", format!("Bearer {}", cfg.token))
        .header("X-Relay-Name-Encoded", crate::relay::urlencode(&cfg.name))
        .header("X-Relay-Device", &cfg.device_id)
        .header("Accept", "text/event-stream")
        .header("Accept-Encoding", "identity")
        .header("X-Nova-SSE-Lane", "auxiliary")
        .header("X-Nova-SSE-Encoding", "gzip-base64")
        .header("Cache-Control", "no-cache");
    let mut response = timeout(Duration::from_secs(20), request.send())
        .await
        .map_err(|_| "建立远控 SSE 超时（20s）".to_string())?
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("远控 SSE 返回 HTTP {}", response.status()));
    }
    // 握手成功即重置历史退避；后续短断线可在约 1 秒内自愈。
    *backoff = Duration::from_secs(1);
    let mut decoder = SseDecoder::new();
    loop {
        let chunk =
            match timeout(Duration::from_secs(SSE_IDLE_TIMEOUT_SECS), response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => {
                    for event in decoder.finish()? {
                        let value = decode_sse_json(&event)?;
                        let _ = incoming.send(parse_remote_response(value));
                    }
                    return Ok(());
                }
                Ok(Err(error)) => return Err(error.to_string()),
                Err(_) => {
                    return Err(format!(
                        "远控 SSE 接收空闲超时（{}s 无心跳/数据）",
                        SSE_IDLE_TIMEOUT_SECS
                    ))
                }
            };
        for event in decoder.push(&chunk)? {
            let value = decode_sse_json(&event)?;
            let _ = incoming.send(parse_remote_response(value));
        }
    }
}

fn parse_remote_response(value: Value) -> Result<ServerResponse, String> {
    if value.get("op").and_then(Value::as_str) == Some("error") {
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("远控协议错误")
            .to_string());
    }
    let payload = if matches!(
        value.get("op").and_then(Value::as_str),
        Some("device" | "remote.device")
    ) || value.get("response").is_some()
    {
        value.get("response").cloned().unwrap_or(Value::Null)
    } else {
        value
    };
    serde_json::from_value(payload).map_err(|e| e.to_string())
}

fn remote_sync_url(server: &str) -> Result<String, String> {
    remote_http_url(server, "/v2/remote/sync")
}

fn remote_events_url(server: &str) -> Result<String, String> {
    remote_http_url(server, "/v2/remote/events")
}

fn remote_http_url(server: &str, path: &str) -> Result<String, String> {
    if !server.starts_with("http://") && !server.starts_with("https://") {
        return Err("中转站地址必须以 http:// 或 https:// 开头".into());
    }
    Ok(format!("{}{path}", server.trim_end_matches('/')))
}

/// 兼容旧服务端把空集合编码成 `null`。协议升级期间不能因为一个空字段让整条
/// HTTP/SSE 响应解析失败，否则历史会话的按需同步请求永远到不了客户端。
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        run(app).await;
    });
}

async fn run(app: AppHandle) {
    let mut last_cfg: Option<RemoteConfig> = None;
    let mut transport: Option<RemoteTransport> = None;
    let mut command_sse_task: Option<tauri::async_runtime::JoinHandle<()>> = None;
    let (pull_tx, mut pull_rx) = mpsc::unbounded_channel();
    let mut pull_task: Option<tauri::async_runtime::JoinHandle<()>> = None;
    let mut pull_generation = 0u64;
    let mut requested: HashSet<String> = HashSet::new();
    let mut revision = 0i64;
    // 只保留正在流式同步的逐会话基线。历史会话按需发一次快照后立即释放，
    // 不把 server 缓存误当成永久订阅，也不让一个会话的基线影响另一个会话。
    let mut previous: HashMap<String, (Thread, bool, Option<RemoteAgySnapshot>)> = HashMap::new();
    let mut force_full = false;
    let mut ack_id = 0i64;
    let mut processed_id = 0i64;
    let mut results: Vec<CommandResult> = Vec::new();
    let mut catalog_signature = String::new();
    let mut project_signature = String::new();
    let mut model_signature = String::new();
    let mut terminal_menu_signature = String::new();
    let mut permission_signature = String::new();
    // 远程命令通过异步任务启动。初始快照可能先看到 running=false，随后任务才登记运行；
    // 在这段窗口内主动跟踪命令涉及的会话，避免释放基线后漏掉整个短任务。
    let mut command_watch: HashMap<String, Instant> = HashMap::new();
    // 提示词队列：目标会话正忙时暂存远程 send 命令，回合结束后按 FIFO 自动投递。
    let mut prompt_queue: HashMap<String, Vec<QueuedRemotePrompt>> = HashMap::new();

    loop {
        let Some(cfg) = config(&app) else {
            if let Some(task) = pull_task.take() {
                task.abort();
            }
            if let Some(task) = command_sse_task.take() {
                task.abort();
            }
            transport = None;
            pull_generation = pull_generation.wrapping_add(1);
            last_cfg = None;
            requested.clear();
            revision = 0;
            previous.clear();
            force_full = false;
            catalog_signature.clear();
            project_signature.clear();
            model_signature.clear();
            terminal_menu_signature.clear();
            permission_signature.clear();
            command_watch.clear();
            prompt_queue.clear();
            // 设置页开启后尽快生效；关闭时命令执行入口还会再次校验开关。
            sleep(Duration::from_secs(1)).await;
            continue;
        };
        if last_cfg.as_ref() != Some(&cfg) {
            if let Some(task) = pull_task.take() {
                task.abort();
            }
            if let Some(task) = command_sse_task.take() {
                task.abort();
            }
            pull_generation = pull_generation.wrapping_add(1);
            let socket = app.state::<AppState>().relay.socket.clone();
            let next_transport = start_transport(cfg.clone(), socket);
            command_sse_task = Some(next_transport.start_command_sse());
            transport = Some(next_transport);
            last_cfg = Some(cfg.clone());
            requested.clear();
            revision = 0;
            previous.clear();
            // 连上中转站后立刻推一次快照，避免网页端打开时仍是空列表。
            force_full = true;
            ack_id = 0;
            processed_id = 0;
            results.clear();
            catalog_signature.clear();
            project_signature.clear();
            model_signature.clear();
            terminal_menu_signature.clear();
            permission_signature.clear();
            command_watch.clear();
            prompt_queue.clear();
        }

        while let Ok((generation, result)) = pull_rx.try_recv() {
            if generation != pull_generation {
                continue;
            }
            pull_task.take();
            if let Ok(response) = result {
                apply_pull_response(
                    &app,
                    response,
                    &mut revision,
                    &mut force_full,
                    &mut previous,
                    &mut processed_id,
                    &mut ack_id,
                    &mut results,
                    &mut requested,
                    &mut command_watch,
                    &mut prompt_queue,
                )
                .await;
            }
        }
        if pull_task.is_none() && revision > 0 && !force_full && results.is_empty() {
            pull_task = Some(spawn_pull(
                transport.as_ref().expect("remote transport").clone(),
                pull_generation,
                pull_tx.clone(),
            ));
        }

        let now = Instant::now();
        command_watch.retain(|id, until| {
            now < *until || previous.get(id).is_some_and(|(_, running, _)| *running)
        });
        previous.retain(|id, (_, running, _)| {
            *running || requested.contains(id) || command_watch.contains_key(id)
        });
        // requested 是 server 的一次性 cache-miss 队列；另外保留上一拍仍在运行的会话，
        // 确保 running=false 与最后一段内容一定能作为收尾增量送达。
        let mut sync_ids = requested.clone();
        sync_ids.extend(command_watch.keys().cloned());
        sync_ids.extend(
            previous
                .iter()
                .filter_map(|(id, (_, running, _))| (*running).then(|| id.clone())),
        );
        if force_full && revision == 0 {
            for id in recent_thread_ids(&app, PREFETCH_RECENT) {
                sync_ids.insert(id);
            }
        }

        let current = sync_threads(&app, &sync_ids);
        let running_now: HashMap<String, bool> = current
            .iter()
            .map(|(id, (thread, _))| (id.clone(), thread_running(&app, thread)))
            .collect();
        let any_running = running_now.values().any(|running| *running);
        let metas = thread_metas(&app);
        let next_catalog_signature = catalog_signature_for(&metas);
        let catalog_changed = next_catalog_signature != catalog_signature;
        let current_projects = projects(&app);
        let next_project_signature =
            serde_json::to_string(&current_projects).unwrap_or_else(|_| "[]".into());
        let projects_changed = next_project_signature != project_signature;
        let current_models = models(&app);
        let next_model_signature = model_signature_for(&current_models);
        let models_changed = next_model_signature != model_signature;
        let current_terminal_menus = terminal_menus(&app);
        let next_terminal_menu_signature =
            serde_json::to_string(&current_terminal_menus).unwrap_or_else(|_| "[]".into());
        let terminal_menus_changed = next_terminal_menu_signature != terminal_menu_signature;
        let permissions = remote_permissions(&app, &current);
        let next_permission_signature =
            serde_json::to_string(&permissions).unwrap_or_else(|_| "[]".into());
        let permissions_changed = next_permission_signature != permission_signature;
        let needs_snapshot = current.keys().any(|id| !previous.contains_key(id));
        let dirty_ids: HashSet<String> = current
            .iter()
            .filter_map(|(id, (thread, agy))| {
                let (old, old_running, old_agy) = previous.get(id)?;
                let running = running_now.get(id).copied().unwrap_or(false);
                thread_changed(old, *old_running, old_agy.as_ref(), thread, running, agy.as_ref())
                    .then(|| id.clone())
            })
            .collect();
        let has_dirty_agy = dirty_ids
            .iter()
            .any(|id| current.get(id).is_some_and(|(_, agy)| agy.is_some()));
        let want_upload = force_full
            || catalog_changed
            || projects_changed
            || models_changed
            || terminal_menus_changed
            || needs_snapshot
            || !dirty_ids.is_empty()
            || permissions_changed
            || !results.is_empty();

        if !want_upload {
            if any_running || !command_watch.is_empty() || !permissions.is_empty() {
                // 内容同步继续按活动间隔检查；服务端命令由独立 SSE 并发领取，
                // 不会再被一个长任务或无可见输出的工具调用挡住。
                sleep(ACTIVE_INTERVAL).await;
                continue;
            }
            tokio::select! {
                received = pull_rx.recv() => {
                    if let Some((generation, result)) = received {
                        if generation == pull_generation {
                            pull_task.take();
                            if let Ok(response) = result {
                                apply_pull_response(
                                    &app,
                                    response,
                                    &mut revision,
                                    &mut force_full,
                                    &mut previous,
                                    &mut processed_id,
                                    &mut ack_id,
                                    &mut results,
                                    &mut requested,
                                    &mut command_watch,
                                    &mut prompt_queue,
                                )
                                .await;
                            }
                        }
                    }
                }
                // 管理指令可能在独立进程里改掉 Relay 地址/Token。低频回到循环顶部
                // 重读 live settings，并在配置变化时主动 abort 旧 SSE。
                _ = sleep(IDLE_CONFIG_INTERVAL) => {}
            }
            continue;
        }

        let next_revision = revision.saturating_add(1).max(1);
        let snapshot_threads: HashMap<String, (Thread, Option<RemoteAgySnapshot>)> = current
            .iter()
            .filter_map(|(id, (thread, agy))| {
                (!previous.contains_key(id) || (dirty_ids.contains(id) && agy.is_some()))
                    .then(|| (id.clone(), (thread.clone(), agy.clone())))
            })
            .collect();
        let (body, sent_ids, sent_catalog) = if force_full
            || revision == 0
            || models_changed
            || projects_changed
            || terminal_menus_changed
        {
            let checkpoints = checkpoints_for(&current);
            (
                json!({
                    "deviceName": cfg.name,
                    "ackId": ack_id,
                    "results": results,
                    "kind": "full",
                    "baseRevision": revision,
                    "revision": next_revision,
                    "snapshot": full_snapshot(&app, &current, permissions.clone()),
                    "threadCheckpoints": checkpoints,
                }),
                current.keys().cloned().collect::<HashSet<_>>(),
                true,
            )
        } else if catalog_changed || needs_snapshot || has_dirty_agy || dirty_ids.is_empty() {
            // 新会话/目录变化/反重力 CLI 世界线更新/单纯命令结果走轻量包。只附带缺基线或反重力会话快照；
            // 已有基线的普通运行会话留到下一拍继续发增量，避免被另一个历史会话拖成全量。
            let checkpoints = checkpoints_for(&snapshot_threads);
            (
                json!({
                    "deviceName": cfg.name,
                    "ackId": ack_id,
                    "results": results,
                    "kind": "threads",
                    "baseRevision": revision,
                    "revision": next_revision,
                    "snapshot": threads_pack_with_metas(&app, metas.clone(), &snapshot_threads, permissions.clone()),
                    "threadCheckpoints": checkpoints,
                }),
                snapshot_threads.keys().cloned().collect::<HashSet<_>>(),
                true,
            )
        } else {
            let mut deltas = Vec::with_capacity(dirty_ids.len());
            let mut delta_ok = true;
            for id in &dirty_ids {
                let Some((current_thread, _)) = current.get(id) else {
                    delta_ok = false;
                    break;
                };
                let Some((old, _, _)) = previous.get(id) else {
                    delta_ok = false;
                    break;
                };
                let Some(delta) = make_delta(old, current_thread, &app) else {
                    delta_ok = false;
                    break;
                };
                deltas.push(delta);
            }
            if !delta_ok {
                // 只把本次涉及的会话改走快照，不清空其他会话基线。
                for id in &dirty_ids {
                    previous.remove(id);
                }
                continue;
            }
            (
                json!({
                    "deviceName": cfg.name,
                    "ackId": ack_id,
                    "results": results,
                    "kind": "delta",
                    "baseRevision": revision,
                    "revision": next_revision,
                    "delta": { "threads": deltas },
                    "permissions": permissions,
                }),
                dirty_ids.clone(),
                false,
            )
        };

        // 构造同步包期间用户可能刚关闭开关；关闭后不再向 server 上传任何数据。
        if !remote_control_enabled(&app) {
            continue;
        }
        match sync(transport.as_ref().expect("remote transport"), &body).await {
            Ok(resp) => {
                revision = resp.revision;
                let mut next_requested = reconcile_response(&app, &resp, &mut previous);
                if resp.resync {
                    for id in &sent_ids {
                        if !response_confirms_thread(&resp, &current, id) {
                            previous.remove(id);
                            next_requested.insert(id.clone());
                        }
                    }
                }
                if !resp.need_full {
                    for id in &sent_ids {
                        if next_requested.contains(id) {
                            continue;
                        }
                        if resp.resync && !response_confirms_thread(&resp, &current, id) {
                            continue;
                        }
                        if let Some((thread, agy)) = current.get(id) {
                            let completed_after_baseline = previous
                                .get(id)
                                .is_some_and(|(_, was_running, _)| *was_running)
                                && !running_now.get(id).copied().unwrap_or(false);
                            previous.insert(
                                id.clone(),
                                (
                                    thread.clone(),
                                    running_now.get(id).copied().unwrap_or(false),
                                    agy.clone(),
                                ),
                            );
                            if completed_after_baseline {
                                if agy.is_some() {
                                    // 反重力 CLI transcript 最终结论可能比 idle 状态信号晚几百毫秒落盘。
                                    command_watch.insert(
                                        id.clone(),
                                        Instant::now() + Duration::from_secs(3),
                                    );
                                } else {
                                    command_watch.remove(id);
                                }
                            }
                            // 空闲且无在途投递时排水：不依赖 running→idle 边沿，
                            // 避免 send 失败或漏掉边沿后队列永久卡住。
                            let idle = !running_now.get(id).copied().unwrap_or(false);
                            if idle && !command_watch.contains_key(id) {
                                dispatch_next_queued_prompt(
                                    &app,
                                    id,
                                    &mut prompt_queue,
                                    &mut command_watch,
                                    &mut next_requested,
                                );
                            }
                        }
                    }
                    // 已入队但本拍未上传的会话也要尝试排水。
                    let queued_ids: Vec<String> = prompt_queue.keys().cloned().collect();
                    for id in queued_ids {
                        if sent_ids.contains(&id) || command_watch.contains_key(&id) {
                            continue;
                        }
                        if running_now.get(&id).copied().unwrap_or(false) {
                            continue;
                        }
                        dispatch_next_queued_prompt(
                            &app,
                            &id,
                            &mut prompt_queue,
                            &mut command_watch,
                            &mut next_requested,
                        );
                    }
                    if sent_catalog && !resp.resync {
                        catalog_signature = next_catalog_signature;
                        project_signature = next_project_signature;
                        terminal_menu_signature = next_terminal_menu_signature;
                    }
                    if !resp.resync {
                        model_signature = next_model_signature;
                        permission_signature = next_permission_signature;
                    }
                }
                force_full = resp.need_full;
                results.clear();
                requested = next_requested;
                process_commands(
                    &app,
                    resp.commands,
                    &mut processed_id,
                    &mut ack_id,
                    &mut results,
                    &mut requested,
                    &mut command_watch,
                    &mut prompt_queue,
                )
                .await;
            }
            Err(e) => sleep(error_backoff(&e)).await,
        }
        if any_running
            || !command_watch.is_empty()
            || !permissions.is_empty()
            || force_full
            || !results.is_empty()
        {
            sleep(ACTIVE_INTERVAL).await;
        }
    }
}

fn spawn_pull(
    transport: RemoteTransport,
    generation: u64,
    tx: mpsc::UnboundedSender<(u64, Result<ServerResponse, String>)>,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let result = pull(&transport).await;
        if let Err(error) = &result {
            sleep(error_backoff(error)).await;
        }
        let _ = tx.send((generation, result));
    })
}

async fn apply_pull_response(
    app: &AppHandle,
    response: ServerResponse,
    revision: &mut i64,
    force_full: &mut bool,
    previous: &mut HashMap<String, (Thread, bool, Option<RemoteAgySnapshot>)>,
    processed_id: &mut i64,
    ack_id: &mut i64,
    results: &mut Vec<CommandResult>,
    requested: &mut HashSet<String>,
    command_watch: &mut HashMap<String, Instant>,
    prompt_queue: &mut HashMap<String, Vec<QueuedRemotePrompt>>,
) {
    // pull/SSE 与内容上传并发，较早发出的事件可能晚于一次 sync 返回。
    // 普通修订只能前进；但 needFull 表示服务端已丢弃快照（例如重启后
    // revision 归零），必须无条件接受，否则本地高 revision 会把信号吃掉，
    // 空闲桌面永远不会重传全量，只能靠重启客户端恢复。
    if apply_device_revision(&response, revision, force_full) {
        previous.clear();
        requested.extend(reconcile_response(app, &response, previous));
    } else if !response.need_full && response.revision >= *revision {
        *revision = response.revision;
        requested.extend(reconcile_response(app, &response, previous));
    }
    process_commands(
        app,
        response.commands,
        processed_id,
        ack_id,
        results,
        requested,
        command_watch,
        prompt_queue,
    )
    .await;
}

/// 接受服务端设备修订。`need_full` 表示快照已失效，即使 revision 回退也要采纳。
fn apply_device_revision(
    response: &ServerResponse,
    revision: &mut i64,
    force_full: &mut bool,
) -> bool {
    if !response.need_full {
        return false;
    }
    *revision = response.revision;
    *force_full = true;
    true
}

fn error_backoff(error: &str) -> Duration {
    if error.contains("423") || error.contains("409") {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(3)
    }
}

fn config(app: &AppHandle) -> Option<RemoteConfig> {
    let state = app.state::<AppState>();
    let s = state.settings.lock().unwrap().clone();
    if !s.remote_control_enabled {
        return None;
    }
    let server = resolve_relay_server(&s.relay_server);
    let token = s.relay_token.trim().to_string();
    if server.is_empty() || token.is_empty() {
        return None;
    }
    let name = crate::server::configured_name()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "Nova".into());
    let proxy = crate::server::configured_proxy().unwrap_or_default();
    Some(RemoteConfig {
        server,
        token,
        name,
        proxy,
        device_id: state.relay.device_id().to_string(),
    })
}

fn remote_control_enabled(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .settings
        .lock()
        .unwrap()
        .remote_control_enabled
}

async fn pull(transport: &RemoteTransport) -> Result<ServerResponse, String> {
    transport.pull().await
}

async fn sync(transport: &RemoteTransport, value: &Value) -> Result<ServerResponse, String> {
    transport.sync(value.clone()).await
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{WebSocketStream, tungstenite::{Message, protocol::Role}};

    #[tokio::test]
    async fn websocket_remote_sync_and_push_need_no_http_or_auxiliary_sse() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let socket = crate::relay_socket::RelaySocket::new();
        let transport = start_transport(RemoteConfig { server: base.clone(), token: "test".into(), name: "test".into(), proxy: String::new(), device_id: "test-device".into() }, socket.clone());
        let auxiliary = transport.start_command_sse();
        assert!(transport.sync(json!({"kind":"full","revision":1})).await.is_err());
        assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err(), "WS pending: must not open HTTP/SSE connection");
        let (client, server) = tokio::io::duplex(16384);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let mut ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
            ws.send(Message::Text(json!({"version":2,"op":"ready"}).to_string().into())).await.unwrap();
            let message = ws.next().await.unwrap().unwrap();
            let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            assert_eq!(frame["op"], "remote.sync");
            assert_eq!(frame["data"]["revision"], 1);
            ws.send(Message::Text(json!({"version":2,"op":"ack", "requestId":frame["requestId"], "response":{"revision":1,"commands":[]}}).to_string().into())).await.unwrap();
            ws.send(Message::Text(json!({"version":2,"op":"remote.device", "response":{"revision":1,"requestedThreadIds":["thread-1"],"commands":[]}}).to_string().into())).await.unwrap();
            let _ = stop_rx.await;
        });
        let runner = tokio::spawn(async move {
            let ws = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            socket.run(ws, &base, "test", |frame| {
                if frame["op"] == "remote.device" { publish_main_sse(frame); }
            }, || { let _ = ready_tx.send(()); }).await
        });
        ready_rx.await.unwrap();
        let response = timeout(Duration::from_secs(3), transport.sync(json!({"kind":"full","revision":1}))).await.unwrap().unwrap();
        assert_eq!(response.revision, 1);
        let pushed = timeout(Duration::from_secs(3), transport.pull()).await.unwrap().unwrap();
        assert_eq!(pushed.requested_thread_ids, vec!["thread-1"]);
        assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err(), "WS active: must not open HTTP/SSE connection");
        stop_tx.send(()).unwrap();
        peer.await.unwrap();
        assert!(runner.await.unwrap().is_err());
        assert!(transport.sync(json!({"kind":"full","revision":2})).await.is_err());
        assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err(), "WS reconnecting: must not open HTTP/SSE connection");
        auxiliary.abort();
        let _ = auxiliary.await;
    }

    #[tokio::test]
    async fn confirmed_legacy_server_keeps_http_remote_sync() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let socket = crate::relay_socket::RelaySocket::new();
        socket.set_legacy(&base, "test", true);
        let mut transport = start_transport(RemoteConfig { server: base, token: "test".into(), name: "test".into(), proxy: String::new(), device_id: "test-device".into() }, socket);
        transport.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let peer = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(stream.read_u8().await.unwrap());
                assert!(headers.len() < 4096);
            }
            assert!(headers.starts_with(b"POST /v2/remote/sync HTTP/1.1\r\n"));
            let headers = String::from_utf8(headers).unwrap();
            let length: usize = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
            }).unwrap();
            assert!(length < 1024);
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["revision"], 1);
            let body = r#"{"revision":1,"commands":[]}"#;
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        let response = timeout(Duration::from_secs(3), transport.sync(json!({"revision":1}))).await.unwrap().unwrap();
        assert_eq!(response.revision, 1);
        peer.await.unwrap();
    }
}

fn eligible(t: &Thread) -> bool {
    t.roaming_role.is_none()
        // 旧版本的训练记录及隐藏后台/旧数字员工会话继续保持本地隔离，不因功能移除而上传。
        && !t.experience_thread
        && !t.employee_thread
        && (!t.terminal_thread || crate::workspace_terminal::is_cli_terminal_thread(t))
        && crate::server::path_allowed(&t.cwd)
}

fn cli_agent_kind_str(cli_kind: crate::workspace_terminal::TerminalCliKind) -> &'static str {
    cli_kind.as_str()
}

fn thread_metas(app: &AppHandle) -> Vec<RemoteThreadMeta> {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    let mut items: Vec<_> = store
        .threads
        .iter()
        .filter(|t| eligible(t))
        .map(|t| {
            let cli_kind = crate::workspace_terminal::terminal_cli_kind(t);
            let is_cli = cli_kind.is_some();
            let agent_kind = match cli_kind {
                Some(kind) => cli_agent_kind_str(kind).to_string(),
                None => t.agent_kind.as_str().to_string(),
            };
            let model = if is_cli {
                t.terminal_config
                    .as_ref()
                    .map(|cfg| cfg.model.trim().to_string())
                    .unwrap_or_default()
            } else {
                t.model.clone().unwrap_or_default()
            };
            let agy_phase = is_cli
                .then(|| {
                    state
                        .terminals
                        .thread_phase(&t.id)
                        .map(|phase| phase.as_str().to_string())
                })
                .flatten();
            RemoteThreadMeta {
                id: t.id.clone(),
                title: t.title.clone(),
                cwd: t.cwd.clone(),
                agent_kind,
                model,
                mode: t.mode.clone().unwrap_or_default(),
                parent_thread_id: t.parent_thread_id.clone(),
                created_at: t.created_at,
                updated_at: t.updated_at,
                starred: t.starred,
                running: is_running(&state, t),
                terminal_thread: is_cli,
                agy_phase,
            }
        })
        .collect();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

fn projects(app: &AppHandle) -> Vec<RemoteProject> {
    let state = app.state::<AppState>();
    let mut paths = state.projects.lock().unwrap().projects.clone();
    {
        let store = state.store.lock().unwrap();
        paths.extend(
            store
                .threads
                .iter()
                .filter(|t| eligible(t))
                .map(|t| t.cwd.clone()),
        );
    }
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| !p.contains(SCRATCH_MARK) && std::path::Path::new(p).is_dir())
        .filter(|p| seen.insert(p.clone()))
        .map(|path| RemoteProject {
            name: basename(&path),
            path,
        })
        .collect()
}

fn models(app: &AppHandle) -> HashMap<String, Value> {
    let state = app.state::<AppState>();
    if state.settings.lock().unwrap().simple_mode {
        return HashMap::from([("lyra".into(), json!({"simpleMode": true}))]);
    }
    let mut out = HashMap::new();
    for kind in [AgentKind::Lyra, AgentKind::Antigravity] {
        if !state.agent_enabled(&kind) {
            continue;
        }
        let available = state
            .backend_availability
            .lock()
            .unwrap()
            .get(kind.as_str())
            .copied()
            .unwrap_or(true);
        if !available {
            continue;
        }
        let value = match kind {
            AgentKind::Lyra => match state.lyra.get_model_options() {
                Some(v) => v,
                None => {
                    state.lyra.spawn_revalidate_model_options();
                    json!({ "configOptions": [], "modes": null, "pending": true })
                }
            },
            AgentKind::Antigravity => match state.antigravity.get_model_options() {
                Some(v) => v,
                None => {
                    state.antigravity.spawn_revalidate_model_options();
                    json!({ "configOptions": [], "modes": null, "pending": true })
                }
            },
            _ => continue,
        };
        out.insert(kind.as_str().to_string(), value);
    }
    out
}

fn terminal_menus(app: &AppHandle) -> Vec<RemoteTerminalMenu> {
    let state = app.state::<AppState>();
    let mut menus: Vec<RemoteTerminalMenu> = {
        let settings = state.settings.lock().unwrap();
        settings
            .terminal_menu_items
            .iter()
            .filter(|item| {
                matches!(
                    item.mode,
                    crate::settings::TerminalMenuMode::Antigravity
                        | crate::settings::TerminalMenuMode::Devin
                        | crate::settings::TerminalMenuMode::Codex
                ) && !item.name.trim().is_empty()
            })
            .map(|item| RemoteTerminalMenu {
                id: item.id.clone(),
                name: item.name.trim().to_string(),
                model: item.model.trim().to_string(),
            })
            .collect()
    };
    if menus.is_empty() {
        let (agy_available, devin_available, codex_available) = {
            let avail = state.backend_availability.lock().unwrap();
            (
                avail.get(AgentKind::Antigravity.as_str()).copied().unwrap_or(false),
                avail.get("devin").copied().unwrap_or(false),
                avail.get("codex").copied().unwrap_or(false),
            )
        };
        if agy_available {
            menus.push(RemoteTerminalMenu {
                id: "__default_agy__".to_string(),
                name: "Antigravity CLI".to_string(),
                model: String::new(),
            });
        }
        if codex_available {
            menus.push(RemoteTerminalMenu {
                id: "__default_codex__".to_string(),
                name: "Codex CLI".to_string(),
                model: String::new(),
            });
        }
        if devin_available {
            menus.push(RemoteTerminalMenu {
                id: "__default_devin__".to_string(),
                name: "Devin CLI".to_string(),
                model: String::new(),
            });
        }
    }
    menus
}

/// HashMap 每次创建时迭代顺序可能不同；签名必须先按后端 key 排序，否则远程循环会把
/// 相同模型列表误判为持续变化并反复上传。
fn model_signature_for(models: &HashMap<String, Value>) -> String {
    let mut rows: Vec<_> = models.iter().collect();
    rows.sort_by(|(left, _), (right, _)| left.cmp(right));
    serde_json::to_string(&rows).unwrap_or_default()
}

/// 浏览器按需读取过的会话 + 所有正在运行的普通/反重力 CLI 会话加入同步集合。
/// 浏览器选择只形成只读快照请求，不修改桌面端 active_thread，也不影响其他浏览器。
fn sync_threads(
    app: &AppHandle,
    requested: &HashSet<String>,
) -> HashMap<String, (Thread, Option<RemoteAgySnapshot>)> {
    let state = app.state::<AppState>();
    let selected_threads: Vec<Thread> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|t| eligible(t))
            .filter(|t| requested.contains(&t.id) || is_running(&state, t))
            .cloned()
            .collect()
    };
    selected_threads
        .into_iter()
        .map(|thread| {
            let agy = if crate::workspace_terminal::is_cli_terminal_thread(&thread) {
                let turns =
                    crate::workspace_terminal::agy_turns_for_thread_ref(&state.config_dir, &thread);
                let phase = state
                    .terminals
                    .thread_phase(&thread.id)
                    .map(|p| p.as_str().to_string());
                let terminal_ready = state.terminals.has_live_session_for_thread(&thread.id);
                Some(RemoteAgySnapshot {
                    turns,
                    phase,
                    terminal_ready,
                })
            } else {
                None
            };
            (thread.id.clone(), (thread, agy))
        })
        .collect()
}

fn thread_running(app: &AppHandle, thread: &Thread) -> bool {
    let state = app.state::<AppState>();
    is_running(&state, thread)
}

fn full_snapshot(
    app: &AppHandle,
    synced: &HashMap<String, (Thread, Option<RemoteAgySnapshot>)>,
    permissions: Vec<Value>,
) -> RemoteSnapshot {
    RemoteSnapshot {
        projects: projects(app),
        threads: thread_metas(app),
        thread: None,
        thread_snapshots: synced
            .iter()
            .map(|(id, (thread, agy))| (id.clone(), remote_thread_value(thread, agy.as_ref())))
            .collect(),
        models: models(app),
        terminal_menus: terminal_menus(app),
        permissions,
    }
}

/// 轻量包：带项目/会话目录与指定会话快照，供打开历史、配置热更新与模型刷新。
fn threads_pack_with_metas(
    app: &AppHandle,
    metas: Vec<RemoteThreadMeta>,
    synced: &HashMap<String, (Thread, Option<RemoteAgySnapshot>)>,
    permissions: Vec<Value>,
) -> RemoteSnapshot {
    RemoteSnapshot {
        projects: projects(app),
        threads: metas,
        thread: None,
        thread_snapshots: synced
            .iter()
            .map(|(id, (thread, agy))| (id.clone(), remote_thread_value(thread, agy.as_ref())))
            .collect(),
        // 模型后台刷新完成时会走轻量 threads 包；这里必须携带最新模型，否则首次
        // full 快照中的空列表会永久留在网页缓存中。
        models: models(app),
        terminal_menus: terminal_menus(app),
        permissions,
    }
}

fn is_active_ask_phase(phase: Option<crate::workspace_terminal::AgyAgentPhase>) -> bool {
    phase.is_some_and(crate::workspace_terminal::AgyAgentPhase::is_running)
}

fn validate_agy_ask_phase(
    phase: Option<crate::workspace_terminal::AgyAgentPhase>,
) -> Result<(), String> {
    if !is_active_ask_phase(phase) {
        return Err("反重力 CLI 当前未处于等待回答状态".into());
    }
    Ok(())
}

fn collect_terminal_ask_permission_for_snapshot(
    thread: &Thread,
    terminal_ready: bool,
    phase: Option<crate::workspace_terminal::AgyAgentPhase>,
    turns: &[crate::workspace_terminal::AgyTurn],
) -> Option<Value> {
    if !eligible(thread)
        || !crate::workspace_terminal::is_agy_terminal_thread(thread)
        || !terminal_ready
        || !is_active_ask_phase(phase)
    {
        return None;
    }
    let ask = remote_terminal_ask::find_active_pending_agy_ask(turns)?;
    Some(remote_terminal_ask::synthesize_terminal_ask_permission(
        &thread.id, ask,
    ))
}

fn merge_remote_permissions(
    mut base_permissions: Vec<Value>,
    terminal_ask_permissions: Vec<Value>,
) -> Vec<Value> {
    base_permissions.extend(terminal_ask_permissions);
    base_permissions.sort_by(|a, b| {
        let ka = a.get("requestKey").and_then(Value::as_str).unwrap_or("");
        let kb = b.get("requestKey").and_then(Value::as_str).unwrap_or("");
        ka.cmp(kb)
    });
    base_permissions
}

fn remote_permissions(
    app: &AppHandle,
    synced: &HashMap<String, (Thread, Option<RemoteAgySnapshot>)>,
) -> Vec<Value> {
    let state = app.state::<AppState>();
    let base: Vec<Value> = state
        .remote_permissions
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect();
    let mut terminal_asks = Vec::new();
    let mut checked_ids = HashSet::new();

    // 优先复用本拍 sync_threads 已读取的 turns，避免每 400ms 重复读磁盘。
    for (id, (thread, agy)) in synced {
        if let Some(view) = agy {
            checked_ids.insert(id.clone());
            let phase = state.terminals.thread_phase(id);
            if let Some(perm) = collect_terminal_ask_permission_for_snapshot(
                thread,
                view.terminal_ready,
                phase,
                &view.turns,
            ) {
                terminal_asks.push(perm);
            }
        }
    }

    // 兜底覆盖未进入 synced 但已有活 PTY 且处于运行态的 Antigravity CLI 会话。
    let extra_candidates: Vec<Thread> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|t| {
                !checked_ids.contains(&t.id)
                    && eligible(t)
                    && crate::workspace_terminal::is_agy_terminal_thread(t)
                    && state.terminals.has_live_session_for_thread(&t.id)
            })
            .cloned()
            .collect()
    };
    for thread in extra_candidates {
        let phase = state.terminals.thread_phase(&thread.id);
        if !is_active_ask_phase(phase) {
            continue;
        }
        let turns =
            crate::workspace_terminal::agy_turns_for_thread_ref(&state.config_dir, &thread);
        if let Some(perm) =
            collect_terminal_ask_permission_for_snapshot(&thread, true, phase, &turns)
        {
            terminal_asks.push(perm);
        }
    }

    merge_remote_permissions(base, terminal_asks)
}

/// 目录签名刻意排除 updated_at/running：这两个高频字段由逐会话增量携带，
/// 避免流式输出时退化成每 400ms 重传完整会话。标题/模型/目录变化仍会触发轻量目录包。
fn catalog_signature_for(metas: &[RemoteThreadMeta]) -> String {
    let rows: Vec<_> = metas
        .iter()
        .map(|m| {
            (
                &m.id,
                &m.title,
                &m.cwd,
                &m.agent_kind,
                &m.model,
                &m.mode,
                &m.parent_thread_id,
                m.created_at,
                m.starred,
                m.terminal_thread,
            )
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

fn thread_changed(
    old: &Thread,
    old_running: bool,
    old_agy: Option<&RemoteAgySnapshot>,
    current: &Thread,
    running: bool,
    current_agy: Option<&RemoteAgySnapshot>,
) -> bool {
    old_running != running
        || old_agy != current_agy
        || old.title != current.title
        || old.cwd != current.cwd
        || old.agent_kind != current.agent_kind
        || old.model != current.model
        || old.mode != current.mode
        || old.starred != current.starred
        || old.plan != current.plan
        || old.items.len() != current.items.len()
        || old
            .items
            .iter()
            .zip(current.items.iter())
            .any(|(before, after)| remote_item_value(before) != remote_item_value(after))
}

fn recent_thread_ids(app: &AppHandle, limit: usize) -> Vec<String> {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    let mut items: Vec<_> = store.threads.iter().filter(|t| eligible(t)).collect();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
        .into_iter()
        .take(limit)
        .map(|t| t.id.clone())
        .collect()
}

fn synthesize_agy_items(turns: &[crate::workspace_terminal::AgyTurn]) -> Vec<Value> {
    let mut items = Vec::new();
    for turn in turns {
        let base_id = (turn.index as u64) * 100;
        let images: Vec<Value> = turn
            .images
            .iter()
            .map(|path| {
                json!({
                    "name": basename(path),
                    "mimeType": "application/octet-stream",
                })
            })
            .collect();
        items.push(json!({
            "type": "user",
            "id": base_id,
            "text": turn.prompt,
            "ts": turn.prompt_timestamp,
            "images": images,
        }));
        if !turn.responses.is_empty() {
            for (r_idx, resp) in turn.responses.iter().enumerate() {
                items.push(json!({
                    "type": "assistant",
                    "id": base_id + 50 + (r_idx as u64),
                    "text": resp.text,
                    "ts": resp.timestamp.unwrap_or(turn.prompt_timestamp),
                }));
            }
        } else if let Some(resp) = &turn.response {
            items.push(json!({
                "type": "assistant",
                "id": base_id + 50,
                "text": resp,
                "ts": turn.response_timestamp.unwrap_or(turn.prompt_timestamp),
            }));
        }
    }
    items
}

fn remote_thread_value(thread: &Thread, agy: Option<&RemoteAgySnapshot>) -> Value {
    let mut thread_copy = thread.clone();
    for item in &mut thread_copy.items {
        compact_remote_item(item);
    }
    let mut value = serde_json::to_value(&thread_copy).unwrap_or(Value::Null);
    if let (Some(view), Some(obj)) = (agy, value.as_object_mut()) {
        let agent_kind = crate::workspace_terminal::terminal_cli_kind(thread)
            .map(cli_agent_kind_str)
            .unwrap_or_else(|| AgentKind::Antigravity.as_str())
            .to_string();
        obj.insert("items".into(), Value::Array(synthesize_agy_items(&view.turns)));
        obj.insert("terminalThread".into(), Value::Bool(true));
        obj.insert("agentKind".into(), Value::String(agent_kind));
        if let Some(model) = thread_copy
            .terminal_config
            .as_ref()
            .map(|cfg| cfg.model.trim())
            .filter(|m| !m.is_empty())
        {
            obj.insert("model".into(), Value::String(model.to_string()));
        }
        obj.insert(
            "agyTurns".into(),
            serde_json::to_value(&view.turns).unwrap_or_else(|_| json!([])),
        );
        obj.insert(
            "agyPhase".into(),
            serde_json::to_value(&view.phase).unwrap_or(Value::Null),
        );
        obj.insert("terminalReady".into(), Value::Bool(view.terminal_ready));
    }
    value
}

fn remote_item_value(item: &Item) -> Value {
    let mut item = item.clone();
    compact_remote_item(&mut item);
    serde_json::to_value(item).unwrap_or(Value::Null)
}

fn thread_checkpoint(thread: &Thread, agy: Option<&RemoteAgySnapshot>) -> ThreadCheckpoint {
    let (item_count, payload) = if let Some(view) = agy {
        let items = synthesize_agy_items(&view.turns);
        let count = items.len();
        let payload = json!({
            "items": items,
            "plan": thread.plan,
            "agyTurns": &view.turns,
            "agyPhase": &view.phase,
            "terminalReady": view.terminal_ready,
        });
        (count, payload)
    } else {
        let payload = json!({
            "items": thread.items.iter().map(remote_item_value).collect::<Vec<_>>(),
            "plan": thread.plan,
        });
        (thread.items.len(), payload)
    };
    let mut hash = 0xcbf29ce484222325u64;
    for byte in serde_json::to_vec(&payload).unwrap_or_default() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    ThreadCheckpoint {
        item_count,
        hash: format!("{hash:016x}"),
    }
}

fn checkpoints_for(
    threads: &HashMap<String, (Thread, Option<RemoteAgySnapshot>)>,
) -> HashMap<String, ThreadCheckpoint> {
    threads
        .iter()
        .map(|(id, (thread, agy))| (id.clone(), thread_checkpoint(thread, agy.as_ref())))
        .collect()
}

fn reconcile_response(
    app: &AppHandle,
    response: &ServerResponse,
    previous: &mut HashMap<String, (Thread, bool, Option<RemoteAgySnapshot>)>,
) -> HashSet<String> {
    let mut requested: HashSet<String> = response.requested_thread_ids.iter().cloned().collect();
    let ids: HashSet<String> = response.thread_checkpoints.keys().cloned().collect();
    let local = sync_threads(app, &ids);
    for (id, server_checkpoint) in &response.thread_checkpoints {
        let Some((thread, agy)) = local.get(id) else {
            continue;
        };
        if thread_checkpoint(thread, agy.as_ref()) != *server_checkpoint {
            previous.remove(id);
            requested.insert(id.clone());
        }
    }
    requested
}

fn response_confirms_thread(
    response: &ServerResponse,
    current: &HashMap<String, (Thread, Option<RemoteAgySnapshot>)>,
    id: &str,
) -> bool {
    current.get(id).is_some_and(|(thread, agy)| {
        response.thread_checkpoints.get(id) == Some(&thread_checkpoint(thread, agy.as_ref()))
    })
}

// 远控会话只展示工具做了什么，不传输命令输出、原始入参/出参、文件 diff 和历史定位详情。
fn compact_remote_item(item: &mut Item) {
    match item {
        Item::User { images, .. } => {
            for image in images {
                image.data = None;
                image.uri = None;
            }
        }
        Item::Tool { call, .. } => {
            call.content.clear();
            call.raw_input = None;
            call.raw_output = None;
            call.locations.clear();
        }
        _ => {}
    }
}

fn make_delta(previous: &Thread, current: &Thread, app: &AppHandle) -> Option<RemoteThreadDelta> {
    if previous.id != current.id || current.items.len() < previous.items.len() {
        return None;
    }
    for (old, new) in previous.items.iter().zip(current.items.iter()) {
        if old.id() != new.id() {
            return None;
        }
    }
    let mut changed = Vec::new();
    for (index, item) in current.items.iter().enumerate() {
        let differs = previous
            .items
            .get(index)
            .map(|old| remote_item_value(old) != remote_item_value(item))
            .unwrap_or(true);
        if differs {
            changed.push(remote_item_value(item));
        }
    }
    let state = app.state::<AppState>();
    let running = is_running(&state, current);
    Some(RemoteThreadDelta {
        id: current.id.clone(),
        title: current.title.clone(),
        cwd: current.cwd.clone(),
        agent_kind: current.agent_kind.as_str().to_string(),
        model: current.model.clone().unwrap_or_default(),
        mode: current.mode.clone().unwrap_or_default(),
        parent_thread_id: current.parent_thread_id.clone(),
        created_at: current.created_at,
        // 流式输出期间 updated_at 会高频变化。若每拍都同步，手机端按更新时间排序的
        // 会话会反复跳到列表顶部，并可能打断正在查看的历史会话；结束时再提交最终时间。
        updated_at: remote_delta_updated_at(previous, current, running),
        starred: current.starred,
        running,
        plan: current.plan.clone().unwrap_or(Value::Null),
        base: thread_checkpoint(previous, None),
        checkpoint: thread_checkpoint(current, None),
        item_count: current.items.len(),
        items: changed,
    })
}

fn remote_delta_updated_at(previous: &Thread, current: &Thread, running: bool) -> i64 {
    if running {
        previous.updated_at
    } else {
        current.updated_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_command_detection_matches_frontend() {
        assert!(is_fire_command("/fire"));
        assert!(is_fire_command("/FIRE do it"));
        assert!(is_fire_command("/fire\nline"));
        assert!(!is_fire_command("/firefox"));
        assert!(!is_fire_command("fire now"));
        assert!(is_target_only_command("/target rules"));
        assert!(!is_target_only_command("/fire\n/target rules"));
    }

    #[test]
    fn fire_input_validation_requires_goal_and_single_target() {
        assert!(validate_fire_input("/fire").is_err());
        assert!(validate_fire_input("/fire   ").is_err());
        assert!(validate_fire_input("/fire ship it").is_ok());
        assert!(validate_fire_input("/fire ship it\n/target must pass tests").is_ok());
        assert!(validate_fire_input("/fire ship it\n/target").is_err());
        assert!(validate_fire_input("/fire ship it\n/target a\n/target b").is_err());
    }

    #[test]
    fn model_signature_does_not_depend_on_hashmap_order() {
        let mut left = HashMap::new();
        left.insert("codex".to_string(), json!({ "models": ["gpt-5"] }));
        left.insert("lyra".to_string(), json!({ "models": ["kimi"] }));
        let mut right = HashMap::new();
        right.insert("lyra".to_string(), json!({ "models": ["kimi"] }));
        right.insert("codex".to_string(), json!({ "models": ["gpt-5"] }));

        assert_eq!(model_signature_for(&left), model_signature_for(&right));
        right.insert("codex".to_string(), json!({ "models": ["gpt-5.1"] }));
        assert_ne!(model_signature_for(&left), model_signature_for(&right));
    }

    #[test]
    fn remote_tool_items_only_keep_summary() {
        let item: Item = serde_json::from_value(json!({
            "type": "tool",
            "id": 7,
            "ts": 1,
            "toolCallId": "call-1",
            "title": "修改 src/main.rs",
            "kind": "edit",
            "status": "completed",
            "content": [{"type": "diff", "oldText": "secret old", "newText": "secret new"}],
            "locations": [{"path": "src/main.rs", "line": 42, "extra": "detail"}],
            "rawInput": {"patch": "internal"},
            "rawOutput": {"diff": "internal"}
        }))
        .unwrap();

        let value = remote_item_value(&item);
        assert_eq!(value["title"], "修改 src/main.rs");
        assert_eq!(value["kind"], "edit");
        assert_eq!(value["status"], "completed");
        assert_eq!(value["locations"], json!([]));
        assert_eq!(value["content"], json!([]));
        assert!(value.get("rawInput").is_none());
        assert!(value.get("rawOutput").is_none());
    }

    #[test]
    fn internal_tool_output_does_not_count_as_remote_change() {
        let before: Item = serde_json::from_value(json!({
            "type": "tool", "id": 7, "ts": 1, "toolCallId": "call-1",
            "title": "cargo test", "kind": "execute", "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "line 1"}}],
            "locations": [], "rawOutput": {"text": "line 1"}
        }))
        .unwrap();
        let after: Item = serde_json::from_value(json!({
            "type": "tool", "id": 7, "ts": 1, "toolCallId": "call-1",
            "title": "cargo test", "kind": "execute", "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "line 1\nline 2"}}],
            "locations": [], "rawOutput": {"text": "line 1\nline 2"}
        }))
        .unwrap();
        assert_eq!(remote_item_value(&before), remote_item_value(&after));
    }

    #[test]
    fn checkpoint_covers_visible_text_and_plan() {
        let mut thread = Thread::new("C:/work".into(), AgentKind::Lyra, None, None, None, false);
        thread.items.push(Item::Assistant {
            id: 1,
            text: "first".into(),
            ts: 1,
        });
        let before = thread_checkpoint(&thread, None);
        thread.plan = Some(json!([{"step": "test", "status": "pending"}]));
        assert_ne!(before, thread_checkpoint(&thread, None));
    }

    #[test]
    fn server_response_accepts_null_collections() {
        let response: ServerResponse = serde_json::from_value(json!({
            "commands": null,
            "requestedThreadIds": null,
            "threadCheckpoints": null,
            "revision": 3
        }))
        .unwrap();

        assert!(response.commands.is_empty());
        assert!(response.requested_thread_ids.is_empty());
        assert!(response.thread_checkpoints.is_empty());
        assert_eq!(response.revision, 3);
    }

    #[test]
    fn need_full_accepts_revision_reset_after_server_restart() {
        let response = ServerResponse {
            commands: Vec::new(),
            requested_thread_ids: Vec::new(),
            need_full: true,
            revision: 0,
            resync: false,
            thread_checkpoints: HashMap::new(),
        };
        let mut revision = 42;
        let mut force_full = false;
        assert!(apply_device_revision(
            &response,
            &mut revision,
            &mut force_full
        ));
        assert_eq!(revision, 0);
        assert!(force_full);

        let stale = ServerResponse {
            need_full: false,
            revision: 1,
            ..response
        };
        let mut revision = 42;
        let mut force_full = false;
        assert!(!apply_device_revision(
            &stale,
            &mut revision,
            &mut force_full
        ));
        assert_eq!(revision, 42);
        assert!(!force_full);
    }

    #[test]
    fn remote_command_accepts_prompt_attachments() {
        let command: RemoteCommand = serde_json::from_value(json!({
            "id": 7,
            "type": "send",
            "threadId": "thread-1",
            "text": "inspect",
            "images": [{
                "name": "screen.png",
                "mimeType": "image/png",
                "data": "aW1hZ2U=",
                "size": 5
            }]
        }))
        .unwrap();

        assert_eq!(command.images.len(), 1);
        assert_eq!(command.images[0].name, "screen.png");
        assert_eq!(command.images[0].mime_type, "image/png");
        assert_eq!(command.images[0].data.as_deref(), Some("aW1hZ2U="));
    }

    #[test]
    fn remote_star_command_and_catalog_signature_include_starred() {
        let command: RemoteCommand = serde_json::from_value(json!({
            "id": 8,
            "type": "star",
            "threadId": "thread-1",
            "starred": true
        }))
        .unwrap();
        assert!(command.starred);

        let meta = RemoteThreadMeta {
            id: "thread-1".into(),
            title: "thread".into(),
            cwd: "C:/work".into(),
            agent_kind: "codex".into(),
            model: String::new(),
            mode: String::new(),
            parent_thread_id: None,
            created_at: 1,
            updated_at: 2,
            starred: false,
            running: false,
            terminal_thread: false,
            agy_phase: None,
        };
        let before = catalog_signature_for(std::slice::from_ref(&meta));
        let mut starred = meta;
        starred.starred = true;
        assert_ne!(before, catalog_signature_for(&[starred]));
    }

    #[test]
    fn experience_threads_are_never_eligible_for_remote_sync() {
        let mut thread = Thread::new(
            std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .to_string(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        thread.experience_thread = true;

        assert!(!eligible(&thread));
    }

    #[test]
    fn hidden_employee_threads_are_never_eligible_for_remote_sync() {
        let mut thread = Thread::new(
            std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .to_string(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        thread.employee_thread = true;

        assert!(!eligible(&thread));
    }

    #[test]
    fn running_delta_keeps_sort_timestamp_stable_until_completion() {
        let mut previous = Thread::new("C:/work".into(), AgentKind::Lyra, None, None, None, false);
        previous.updated_at = 10;
        let mut current = previous.clone();
        current.updated_at = 20;

        assert_eq!(remote_delta_updated_at(&previous, &current, true), 10);
        assert_eq!(remote_delta_updated_at(&previous, &current, false), 20);
    }

    #[test]
    fn remote_http_urls_use_dedicated_endpoints() {
        assert_eq!(
            remote_sync_url("https://relay.example/base/").unwrap(),
            "https://relay.example/base/v2/remote/sync"
        );
        assert_eq!(
            remote_events_url("http://127.0.0.1:8320").unwrap(),
            "http://127.0.0.1:8320/v2/remote/events"
        );
    }

    #[test]
    fn remote_response_accepts_http_and_sse_envelopes() {
        let raw = json!({"revision": 2, "commands": []});
        assert_eq!(parse_remote_response(raw).unwrap().revision, 2);
        let wrapped = json!({
            "op": "device",
            "response": {"revision": 3, "commands": []}
        });
        assert_eq!(parse_remote_response(wrapped).unwrap().revision, 3);
        let main_sse = json!({
            "op": "remote.device",
            "response": {"revision": 4, "commands": []}
        });
        assert_eq!(parse_remote_response(main_sse).unwrap().revision, 4);
    }

    #[test]
    fn remote_file_path_normalizes_slash_prefixed_windows_drive() {
        assert_eq!(
            normalize_remote_file_path(" /D:/code/nova/file.rs "),
            "D:/code/nova/file.rs"
        );
        assert_eq!(
            normalize_remote_file_path("/c:\\code\\nova\\file.rs"),
            "c:\\code\\nova\\file.rs"
        );
        assert_eq!(
            normalize_remote_file_path("/home/user/file.rs"),
            "/home/user/file.rs"
        );
        assert_eq!(normalize_remote_file_path("src/file.rs"), "src/file.rs");
    }

    #[test]
    fn remote_file_path_accepts_linux_file_uris_and_url_encoding() {
        assert_eq!(
            normalize_remote_file_path("file:///home/nova/output/%E6%8A%A5%E5%91%8A.pdf"),
            "/home/nova/output/报告.pdf"
        );
        assert_eq!(
            normalize_remote_file_path("/home/nova/output/my%20report.txt"),
            "/home/nova/output/my report.txt"
        );
    }

    #[test]
    fn equivalent_remote_cwds_match_after_canonicalization() {
        let root = std::env::temp_dir().join(format!("nova-remote-cwd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let with_dot = root.join(".");
        assert!(remote_cwd_matches(
            &root.to_string_lossy(),
            &with_dot.to_string_lossy()
        ));
        assert!(!remote_cwd_matches(&root.to_string_lossy(), ""));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn agy_terminal_threads_are_eligible_while_plain_terminal_threads_are_not() {
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut plain = Thread::new(cwd.clone(), AgentKind::Lyra, None, None, None, false);
        plain.terminal_thread = true;
        assert!(!eligible(&plain));

        let mut agy = Thread::new(cwd, AgentKind::Lyra, None, None, None, false);
        agy.terminal_thread = true;
        agy.terminal_config = Some(crate::threads::TerminalSessionConfig {
            mode: crate::settings::TerminalMenuMode::Antigravity,
            ..Default::default()
        });
        assert!(eligible(&agy));
    }

    #[test]
    fn agy_worldline_projection_and_checkpoint_cover_turns_and_phase() {
        let mut thread = Thread::new("C:/work".into(), AgentKind::Lyra, None, None, None, false);
        thread.terminal_thread = true;
        thread.terminal_config = Some(crate::threads::TerminalSessionConfig {
            mode: crate::settings::TerminalMenuMode::Antigravity,
            model: "gemini-4-neon-high".into(),
            ..Default::default()
        });
        let snap = RemoteAgySnapshot {
            turns: vec![crate::workspace_terminal::AgyTurn {
                index: 1,
                prompt: "检查这个仓库".into(),
                images: vec!["C:/tmp/a.png".into()],
                prompt_timestamp: 1000,
                response: Some("已完成检查".into()),
                response_timestamp: Some(2000),
                model: Some("gemini-4-neon-high".into()),
                responses: Vec::new(),
                asks: Vec::new(),
                background_tasks: Vec::new(),
                ..Default::default()
            }],
            phase: Some("idle".into()),
            terminal_ready: true,
        };
        let value = remote_thread_value(&thread, Some(&snap));
        assert_eq!(value["terminalThread"], true);
        assert_eq!(value["agentKind"], "antigravity");
        assert_eq!(value["model"], "gemini-4-neon-high");
        assert_eq!(value["agyPhase"], "idle");
        assert_eq!(value["terminalReady"], true);
        assert_eq!(value["agyTurns"].as_array().unwrap().len(), 1);
        assert_eq!(value["items"].as_array().unwrap().len(), 2);
        assert_eq!(value["items"][0]["type"], "user");
        assert_eq!(value["items"][1]["type"], "assistant");

        let cp1 = thread_checkpoint(&thread, Some(&snap));
        assert_eq!(cp1.item_count, 2);
        let mut updated = snap.clone();
        updated.phase = Some("reviewing".into());
        assert_ne!(cp1, thread_checkpoint(&thread, Some(&updated)));
    }

    #[test]
    fn remote_command_deserializes_agy_ask_fields() {
        let command: RemoteCommand = serde_json::from_value(json!({
            "id": 9,
            "type": "agy_ask",
            "threadId": "thread-1",
            "askId": "3:0",
            "skip": false,
            "submissions": [{ "selectedIndices": [1], "customText": "" }]
        }))
        .unwrap();
        assert_eq!(command.kind, "agy_ask");
        assert_eq!(command.ask_id, "3:0");
        assert!(!command.skip);
        assert_eq!(command.submissions.len(), 1);
    }

    fn make_agy_cli_thread() -> Thread {
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut thread = Thread::new(cwd, AgentKind::Lyra, None, None, None, false);
        thread.terminal_thread = true;
        thread.terminal_config = Some(crate::threads::TerminalSessionConfig {
            mode: crate::settings::TerminalMenuMode::Antigravity,
            ..Default::default()
        });
        thread
    }

    fn make_pending_ask_turns(question_count: usize) -> Vec<crate::workspace_terminal::AgyTurn> {
        let questions = (0..question_count)
            .map(|i| crate::workspace_terminal::AgyAskQuestion {
                question: format!("问题 {}", i + 1),
                options: vec!["(Recommended) 方案A".into(), "方案B".into()],
                is_multi_select: false,
                answers: Vec::new(),
                skipped: false,
            })
            .collect();
        vec![crate::workspace_terminal::AgyTurn {
            index: 1,
            prompt: "帮我决定".into(),
            images: Vec::new(),
            prompt_timestamp: 1000,
            response: None,
            response_timestamp: None,
            model: None,
            responses: Vec::new(),
            asks: vec![crate::workspace_terminal::AgyAskBlock {
                id: "2:0".into(),
                step_index: 2,
                preamble: Some("请确认方案".into()),
                questions,
                status: crate::workspace_terminal::AgyAskStatus::Pending,
                raw_answer: None,
                timestamp: Some(1500),
            }],
            background_tasks: Vec::new(),
            ..Default::default()
        }]
    }

    #[test]
    fn terminal_ask_permission_projection_guards_phase_and_pty_and_sorts_deterministically() {
        let thread = make_agy_cli_thread();
        let turns = make_pending_ask_turns(2);

        // Live PTY + Reviewing -> projected.
        let perm = collect_terminal_ask_permission_for_snapshot(
            &thread,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &turns,
        )
        .expect("should project active pending ask");
        assert_eq!(perm["threadId"], thread.id);
        assert_eq!(perm["agentKind"], "antigravity");
        assert_eq!(perm["requestKey"], format!("agy-term-ask:{}:2:0", thread.id));
        assert_eq!(perm["questions"].as_array().unwrap().len(), 2);

        // Idle / Error / None (cold-booting PTY) / dead PTY -> NOT projected.
        assert!(collect_terminal_ask_permission_for_snapshot(
            &thread,
            false,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &turns,
        )
        .is_none());
        assert!(collect_terminal_ask_permission_for_snapshot(&thread, true, None, &turns).is_none());
        assert!(collect_terminal_ask_permission_for_snapshot(
            &thread,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Idle),
            &turns,
        )
        .is_none());
        assert!(collect_terminal_ask_permission_for_snapshot(
            &thread,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Error),
            &turns,
        )
        .is_none());

        // validate_agy_ask_phase rejects None / Idle / Error and accepts running phases.
        assert!(validate_agy_ask_phase(None).is_err());
        assert!(validate_agy_ask_phase(Some(crate::workspace_terminal::AgyAgentPhase::Idle)).is_err());
        assert!(validate_agy_ask_phase(Some(crate::workspace_terminal::AgyAgentPhase::Error)).is_err());
        assert!(validate_agy_ask_phase(Some(crate::workspace_terminal::AgyAgentPhase::Reviewing)).is_ok());
        assert!(validate_agy_ask_phase(Some(crate::workspace_terminal::AgyAgentPhase::Working)).is_ok());
        assert!(validate_agy_ask_phase(Some(crate::workspace_terminal::AgyAgentPhase::ToolUse)).is_ok());

        // Non-ask Reviewing (no pending ask in turns) -> NOT projected.
        assert!(collect_terminal_ask_permission_for_snapshot(
            &thread,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &[],
        )
        .is_none());

        // Deterministic sort order by requestKey.
        let merged = merge_remote_permissions(
            vec![json!({ "requestKey": "zzz" }), json!({ "requestKey": "agy-elicit-1" })],
            vec![perm.clone()],
        );
        let keys: Vec<&str> = merged
            .iter()
            .filter_map(|v| v["requestKey"].as_str())
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn cli_remote_send_routes_pending_ask_unblocks_non_ask_reviewing_and_handles_headless() {
        let one_q_turns = make_pending_ask_turns(1);
        let three_q_turns = make_pending_ask_turns(3);

        // Pending ask + Reviewing -> routes text directly to key steps (does NOT block!).
        let plan_opt = plan_cli_remote_send(
            true,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &one_q_turns,
            "2",
            false,
        )
        .unwrap();
        assert_eq!(
            plan_opt,
            CliRemoteSendPlan::AnswerAskSteps(vec![remote_terminal_ask::TerminalKeyStep::Bytes {
                bytes: vec![0x32],
                delay_after_ms: 85,
            }])
        );

        // Headless mode with live PTY + pending ask ALSO routes directly (never rejected).
        let plan_headless_skip = plan_cli_remote_send(
            true,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &three_q_turns,
            "跳过",
            true,
        )
        .unwrap();
        assert_eq!(
            plan_headless_skip,
            CliRemoteSendPlan::AnswerAskSteps(remote_terminal_ask::build_agy_ask_skip_steps(3))
        );

        // Reviewing WITHOUT pending ask (permission/trust/Devin/stale reviewing) -> WriteLivePrompt (unblocked!).
        let plan_non_ask = plan_cli_remote_send(
            true,
            true,
            Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
            &[],
            "y",
            false,
        )
        .unwrap();
        assert_eq!(plan_non_ask, CliRemoteSendPlan::WriteLivePrompt);

        // No live PTY in GUI -> EmitWebviewSend; no live PTY in headless -> Err.
        assert_eq!(
            plan_cli_remote_send(true, false, None, &[], "hi", false).unwrap(),
            CliRemoteSendPlan::EmitWebviewSend
        );
        assert!(plan_cli_remote_send(true, false, None, &[], "hi", true).is_err());

        // Live PTY in GUI during cold startup (phase == None), EVEN with stale pending ask on disk -> EmitWebviewSend.
        assert_eq!(
            plan_cli_remote_send(true, true, None, &[], "hi", false).unwrap(),
            CliRemoteSendPlan::EmitWebviewSend
        );
        assert_eq!(
            plan_cli_remote_send(true, true, None, &one_q_turns, "hi", false).unwrap(),
            CliRemoteSendPlan::EmitWebviewSend
        );
        // Idle PTY with stale pending ask on disk -> WriteLivePrompt (do NOT inject ask keystrokes into idle `> ` prompt).
        assert_eq!(
            plan_cli_remote_send(
                true,
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Idle),
                &one_q_turns,
                "hi",
                false
            )
            .unwrap(),
            CliRemoteSendPlan::WriteLivePrompt
        );
    }

    #[test]
    fn cli_remote_stop_handles_multi_question_ask_parked_swarm_and_normal_turns() {
        let one_q = make_pending_ask_turns(1);
        let three_q = make_pending_ask_turns(3);
        // Pending asks -> Esc per question.
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
                &one_q,
                true,
                0
            ),
            CliRemoteStopPlan::SendEsc(1)
        );
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
                &three_q,
                true,
                0
            ),
            CliRemoteStopPlan::SendEsc(3)
        );
        // Idle / None phase with stale pending ask -> single Esc (never treated as active ask).
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Idle),
                &three_q,
                false,
                0
            ),
            CliRemoteStopPlan::SendEsc(1)
        );
        assert_eq!(
            plan_cli_remote_stop(true, None, &three_q, false, 0),
            CliRemoteStopPlan::SendEsc(1)
        );
        // Non-Antigravity CLI (Devin) -> double Esc (`Cancel agent (esc twice)`).
        assert_eq!(
            plan_cli_remote_stop(
                false,
                Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
                &three_q,
                true,
                0
            ),
            CliRemoteStopPlan::SendEsc(2)
        );
        // Active parked swarm (ToolUse, coordinator idle, background subagents > 0, no ask) -> CloseParkedSwarm.
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::ToolUse),
                &[],
                false,
                2
            ),
            CliRemoteStopPlan::CloseParkedSwarm
        );
        // Busy coordinator with subagents -> SendEsc(1) to cancel coordinator turn first.
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Working),
                &[],
                true,
                2
            ),
            CliRemoteStopPlan::SendEsc(1)
        );
        // Reviewing with subagents (e.g. non-ask confirmation) -> SendEsc(1), not CloseParkedSwarm.
        assert_eq!(
            plan_cli_remote_stop(
                true,
                Some(crate::workspace_terminal::AgyAgentPhase::Reviewing),
                &[],
                false,
                2
            ),
            CliRemoteStopPlan::SendEsc(1)
        );
    }

    #[test]
    fn remote_terminal_send_event_includes_cwd() {
        let ev = build_remote_terminal_send_event("thread-1", "D:/code/repo", "hello");
        assert_eq!(ev["threadId"], "thread-1");
        assert_eq!(ev["cwd"], "D:/code/repo");
        assert_eq!(ev["payload"], "hello");
        assert!(ev.get("nativeImagePaths").is_none());

        let with_img = build_remote_terminal_send_event_with_images(
            "thread-1",
            "D:/code/repo",
            "看图\n\n附件文件：\n- C:/a.png\n- C:/b.pdf",
            "看图",
            &["C:/a.png".to_string()],
            &["C:/b.pdf".to_string()],
        );
        assert_eq!(with_img["text"], "看图");
        assert_eq!(with_img["nativeImagePaths"], json!(["C:/a.png"]));
        assert_eq!(with_img["fallbackPaths"], json!(["C:/b.pdf"]));
    }

    #[test]
    fn remote_terminal_ask_submissions_support_indices_and_answer_labels() {
        let turns = make_pending_ask_turns(2);
        let questions = &turns[0].asks[0].questions;
        let parsed = remote_terminal_ask::parse_remote_ask_submissions(
            questions,
            &[
                json!({ "selectedIndices": [1], "customText": "" }),
                json!({ "answers": ["方案A"] }),
            ],
        );
        assert_eq!(parsed[0].selected_indices, vec![1]);
        assert!(!parsed[0].skipped);
        assert_eq!(parsed[1].selected_indices, vec![0]);
        assert!(!parsed[1].skipped);
    }
}

async fn process_commands(
    app: &AppHandle,
    commands: Vec<RemoteCommand>,
    processed_id: &mut i64,
    ack_id: &mut i64,
    results: &mut Vec<CommandResult>,
    requested: &mut HashSet<String>,
    command_watch: &mut HashMap<String, Instant>,
    prompt_queue: &mut HashMap<String, Vec<QueuedRemotePrompt>>,
) {
    for cmd in commands {
        if cmd.id <= *processed_id {
            continue;
        }
        let result = execute_command(app, &cmd, prompt_queue).await;
        *processed_id = cmd.id;
        *ack_id = cmd.id;
        if result.ok && !result.thread_id.is_empty() {
            requested.insert(result.thread_id.clone());
            command_watch.insert(
                result.thread_id.clone(),
                Instant::now() + COMMAND_WATCH_DURATION,
            );
        }
        // create/send/stop 的会话 id 已加入一次性请求集；下一拍会按该会话独立选择
        // 快照或增量，不再把一个命令升级成全局 full。
        results.push(result);
    }
}

async fn execute_command(
    app: &AppHandle,
    cmd: &RemoteCommand,
    prompt_queue: &mut HashMap<String, Vec<QueuedRemotePrompt>>,
) -> CommandResult {
    let fail = |error: String| CommandResult {
        id: cmd.id,
        ok: false,
        error,
        thread_id: String::new(),
        data: None,
    };
    let ok_thread = |thread_id: String| CommandResult {
        id: cmd.id,
        ok: true,
        error: String::new(),
        thread_id,
        data: None,
    };
    if !remote_control_enabled(app) {
        return fail("本机未允许远程控制".into());
    }
    if matches!(cmd.kind.as_str(), "send" | "queue_send_now") {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        if store
            .get(&cmd.thread_id)
            .is_some_and(|t| !crate::workspace_terminal::is_cli_terminal_thread(t) && !t.agent_kind.is_supported())
        {
            return fail("已移除后端不可用，请先选择其他后端".into());
        }
    }
    match cmd.kind.as_str() {
        "create" => {
            let simple = app.state::<AppState>().settings.lock().unwrap().simple_mode;
            if !simple && cmd.agent_kind == "agy_terminal" {
                match create_agy_terminal_thread(app, cmd).await {
                    Ok(thread) => {
                        match send_agy_terminal_prompt(app, &thread.id, &cmd.text, cmd.images.clone())
                            .await
                        {
                            Ok(()) => ok_thread(thread.id),
                            Err(e) => fail(e),
                        }
                    }
                    Err(e) => fail(e),
                }
            } else {
                match create_thread(app, cmd, simple).and_then(|thread| {
                    send_prompt(app, &thread.id, &cmd.text, cmd.images.clone())?;
                    Ok(thread.id)
                }) {
                    Ok(id) => ok_thread(id),
                    Err(e) => fail(e),
                }
            }
        }
        "send" => {
            if cmd.text.trim().is_empty() && cmd.images.is_empty() {
                return fail("内容和附件不能同时为空".into());
            }
            let (is_agy_cli, is_acp_antigravity, busy) = {
                let state = app.state::<AppState>();
                let store = state.store.lock().unwrap();
                let Some(thread) = store.get(&cmd.thread_id) else {
                    return fail("会话不存在".into());
                };
                if !eligible(thread) {
                    return fail("该会话不支持远程操作".into());
                }
                let is_agy = crate::workspace_terminal::is_cli_terminal_thread(thread);
                let is_acp_agy = !is_agy && thread.agent_kind == AgentKind::Antigravity;
                let busy = if is_agy {
                    false
                } else {
                    is_running(&state, thread) || prompt_queue.contains_key(&cmd.thread_id)
                };
                (is_agy, is_acp_agy, busy)
            };
            if is_agy_cli {
                match send_agy_terminal_prompt(app, &cmd.thread_id, &cmd.text, cmd.images.clone())
                    .await
                {
                    Ok(()) => ok_thread(cmd.thread_id.clone()),
                    Err(e) => fail(e),
                }
            } else {
                // Antigravity ACP 存在待回答 elicitation 提问时，将纯文本消息直接路由为提问回答/跳过，
                // 避免落入 prompt_queue 导致回合因等待提问而永久死锁。
                if is_acp_antigravity && cmd.images.is_empty() && !cmd.text.trim().is_empty() {
                    let antigravity = app.state::<AppState>().antigravity.clone();
                    if antigravity.has_pending_elicitation_for_thread(&cmd.thread_id) {
                        match antigravity
                            .respond_pending_elicitation_with_text(&cmd.thread_id, &cmd.text)
                            .await
                        {
                            Ok(true) => return ok_thread(cmd.thread_id.clone()),
                            Ok(false) => {}
                            Err(e) => return fail(e),
                        }
                    }
                }
                if busy {
                    let queue_id = if cmd.queue_id.trim().is_empty() {
                        format!(
                            "{}:queued:{}:{}",
                            cmd.thread_id,
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis())
                                .unwrap_or(0),
                            prompt_queue
                                .get(&cmd.thread_id)
                                .map(|q| q.len())
                                .unwrap_or(0)
                        )
                    } else {
                        cmd.queue_id.clone()
                    };
                    // 有界面时交给前端 promptQueue：可显示撤回/发送，并与桌面输入共用一条队列。
                    if !crate::server::is_headless() {
                        let _ = app.emit(
                            EV_PROMPT_QUEUE_ENQUEUE,
                            json!({
                                "threadId": cmd.thread_id,
                                "text": cmd.text,
                                "images": cmd.images,
                                "id": queue_id,
                            }),
                        );
                        return CommandResult {
                            id: cmd.id,
                            ok: true,
                            error: String::new(),
                            thread_id: cmd.thread_id.clone(),
                            data: Some(json!({ "queued": true, "queueId": queue_id })),
                        };
                    }
                    prompt_queue
                        .entry(cmd.thread_id.clone())
                        .or_default()
                        .push(QueuedRemotePrompt {
                            id: queue_id.clone(),
                            text: cmd.text.clone(),
                            images: cmd.images.clone(),
                        });
                    CommandResult {
                        id: cmd.id,
                        ok: true,
                        error: String::new(),
                        thread_id: cmd.thread_id.clone(),
                        data: Some(json!({ "queued": true, "queueId": queue_id })),
                    }
                } else {
                    match send_prompt(app, &cmd.thread_id, &cmd.text, cmd.images.clone()) {
                        Ok(()) => ok_thread(cmd.thread_id.clone()),
                        Err(e) => fail(e),
                    }
                }
            }
        }
        "agy_ask" => {
            if cmd.thread_id.trim().is_empty() {
                return fail("缺少会话标识".into());
            }
            match answer_agy_terminal_ask(
                app,
                &cmd.thread_id,
                &cmd.ask_id,
                cmd.skip,
                &cmd.submissions,
            )
            .await
            {
                Ok(()) => ok_thread(cmd.thread_id.clone()),
                Err(e) => fail(e),
            }
        }
        "queue_withdraw" => {
            let queue_id = cmd.queue_id.trim();
            if cmd.thread_id.trim().is_empty() || queue_id.is_empty() {
                return fail("缺少队列条目".into());
            }
            if !crate::server::is_headless() {
                let _ = app.emit(
                    EV_PROMPT_QUEUE_REMOVE,
                    json!({ "threadId": cmd.thread_id, "id": queue_id }),
                );
                return ok_thread(cmd.thread_id.clone());
            }
            let Some(queue) = prompt_queue.get_mut(&cmd.thread_id) else {
                return fail("队列条目不存在".into());
            };
            let before = queue.len();
            queue.retain(|item| item.id != queue_id);
            if queue.len() == before {
                return fail("队列条目不存在".into());
            }
            if queue.is_empty() {
                prompt_queue.remove(&cmd.thread_id);
            }
            ok_thread(cmd.thread_id.clone())
        }
        "queue_send_now" => {
            let queue_id = cmd.queue_id.trim();
            if cmd.thread_id.trim().is_empty() || queue_id.is_empty() {
                return fail("缺少队列条目".into());
            }
            if !crate::server::is_headless() {
                let _ = app.emit(
                    EV_PROMPT_QUEUE_SEND_NOW,
                    json!({
                        "threadId": cmd.thread_id,
                        "id": queue_id,
                        "steerNow": true,
                    }),
                );
                return ok_thread(cmd.thread_id.clone());
            }
            let Some(queue) = prompt_queue.get_mut(&cmd.thread_id) else {
                return fail("队列条目不存在".into());
            };
            let Some(index) = queue.iter().position(|item| item.id == queue_id) else {
                return fail("队列条目不存在".into());
            };
            let next = queue.remove(index);
            if queue.is_empty() {
                prompt_queue.remove(&cmd.thread_id);
            }
            match send_prompt(app, &cmd.thread_id, &next.text, next.images.clone()) {
                Ok(()) => ok_thread(cmd.thread_id.clone()),
                Err(e) => {
                    let q = prompt_queue.entry(cmd.thread_id.clone()).or_default();
                    q.insert(index.min(q.len()), next);
                    fail(e)
                }
            }
        }
        "stop" => match stop_thread(app, &cmd.thread_id).await {
            Ok(()) => ok_thread(cmd.thread_id.clone()),
            Err(e) => fail(e),
        },
        "delete" => {
            match delete_thread(app.clone(), app.state::<AppState>(), cmd.thread_id.clone()) {
                Ok(()) => CommandResult {
                    id: cmd.id,
                    ok: true,
                    error: String::new(),
                    thread_id: String::new(),
                    data: None,
                },
                Err(e) => fail(e),
            }
        }
        "star" => match star_remote_thread(app, &cmd.thread_id, cmd.starred) {
            Ok(()) => ok_thread(cmd.thread_id.clone()),
            Err(e) => fail(e),
        },
        "rename" => match rename_remote_thread(app, &cmd.thread_id, &cmd.title) {
            Ok(()) => ok_thread(cmd.thread_id.clone()),
            Err(e) => fail(e),
        },
        "configure" => match configure_remote_thread(app, cmd) {
            Ok(()) => ok_thread(cmd.thread_id.clone()),
            Err(e) => fail(e),
        },
        "permission" => {
            match respond_remote_permission(app, &cmd.request_key, &cmd.option_id).await {
                Ok(resolved_thread_id) => CommandResult {
                    id: cmd.id,
                    ok: true,
                    error: String::new(),
                    thread_id: if !cmd.thread_id.trim().is_empty() {
                        cmd.thread_id.clone()
                    } else {
                        resolved_thread_id.unwrap_or_default()
                    },
                    data: None,
                },
                Err(e) => fail(e),
            }
        }
        "git_status" => match remote_git_status(app, &cmd.cwd) {
            Ok(data) => CommandResult {
                id: cmd.id,
                ok: true,
                error: String::new(),
                thread_id: String::new(),
                data: Some(data),
            },
            Err(e) => fail(e),
        },
        "git_file" => match remote_git_file(app, &cmd.cwd, &cmd.path) {
            Ok(data) => CommandResult {
                id: cmd.id,
                ok: true,
                error: String::new(),
                thread_id: String::new(),
                data: Some(data),
            },
            Err(e) => fail(e),
        },
        "remote_file" => match remote_file(app, &cmd.thread_id, &cmd.cwd, &cmd.path) {
            Ok(data) => CommandResult {
                id: cmd.id,
                ok: true,
                error: String::new(),
                thread_id: String::new(),
                data: Some(data),
            },
            Err(e) => fail(e),
        },
        _ => fail("不支持的远程操作".into()),
    }
}

fn star_remote_thread(app: &AppHandle, thread_id: &str, starred: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut store = state.store.lock().unwrap();
    let thread = store.get_mut(thread_id).ok_or("会话不存在")?;
    if !eligible(thread) {
        return Err("该会话不支持远程操作".into());
    }
    thread.starred = starred;
    store.save();
    let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    Ok(())
}

fn rename_remote_thread(app: &AppHandle, thread_id: &str, title: &str) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("标题不能为空".into());
    }
    let state = app.state::<AppState>();
    let mut store = state.store.lock().unwrap();
    let thread = store.get_mut(thread_id).ok_or("会话不存在")?;
    if !eligible(thread) {
        return Err("该会话不支持远程操作".into());
    }
    thread.title = title.to_string();
    store.save();
    let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    Ok(())
}

fn configure_remote_thread(app: &AppHandle, cmd: &RemoteCommand) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state.settings.lock().unwrap().simple_mode && (!cmd.agent_kind.is_empty() || !cmd.model.is_empty()) {
        return Err("简易模式的模型由中转站管理".into());
    }
    let old_kind;
    let new_kind;
    let agent_changed;
    let model_changed;
    let switched_item;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&cmd.thread_id).ok_or("会话不存在")?;
        if !eligible(thread) {
            return Err("该会话不支持远程操作".into());
        }
        if thread.terminal_thread {
            return Err("反重力 CLI 会话暂不支持远程切换模型".into());
        }
        if is_running(&state, thread) {
            return Err("请先停止当前轮次再切换模型或模式".into());
        }
        // 解析目标 agent；为空时保持当前 agent（仅切模型/模式）。
        new_kind = if cmd.agent_kind.trim().is_empty() {
            thread.agent_kind.clone()
        } else {
            AgentKind::from_str(&cmd.agent_kind)
                .ok_or_else(|| format!("未知后端: {}", cmd.agent_kind))?
        };
        if !new_kind.is_supported() {
            return Err("已移除后端不可用，请先选择其他后端".into());
        }
        old_kind = thread.agent_kind.clone();
        agent_changed = old_kind != new_kind;
        let requested_model = cmd.model.trim();
        let next_model = if requested_model.is_empty() {
            if !cmd.agent_kind.trim().is_empty() {
                None
            } else {
                thread.model.clone()
            }
        } else {
            Some(requested_model.to_string())
        };
        model_changed = thread.model != next_model;
        if agent_changed || model_changed {
            thread.auto_routed_model = None;
            thread.auto_route_selection = None;
        }
        if agent_changed {
            // 旧 remote session 属于旧 agent，作废；下次发消息时新 agent 重新建会话
            thread.acp_session_id = None;
            thread.agent_kind = new_kind.clone();
            // 标记上下文接力：仅当已有历史时才有意义
            thread.handoff_from = if thread.items.is_empty() {
                None
            } else {
                Some(old_kind.clone())
            };
            let label = new_kind.label();
            let note = if thread.handoff_from.is_some() {
                format!(
                    "已切换到 {label}。下一条消息会把此前的对话上下文一并交给 {label}，便于无缝接续。"
                )
            } else {
                format!("已切换到 {label}，后续消息将由 {label} 处理。")
            };
            switched_item = Some(thread.push_system(note, "info"));
        } else {
            switched_item = None;
        }
        thread.model = next_model;
        if !cmd.mode.trim().is_empty() {
            thread.mode = Some(cmd.mode.trim().to_string());
        }
        if !cmd.reasoning_effort.trim().is_empty() {
            thread.reasoning_effort = Some(cmd.reasoning_effort.trim().to_string());
        }
        thread.updated_at = crate::threads::now_ms();
        store.save();
    }
    if agent_changed {
        // 旧 remote session 只属于切换前的后端，清理旧 agent 的 session 缓存。
        // 不能清理目标后端：独占连接的 manager 会异步杀连接，可能误杀新连接。
        match old_kind {
            AgentKind::Lyra => state.lyra.forget_session_of_thread(&cmd.thread_id),
            AgentKind::Antigravity => state.antigravity.forget_session_of_thread(&cmd.thread_id),
            _ => {}
        }
        if let Some(item) = switched_item {
            let _ = app.emit(
                crate::acp::EV_UPDATE,
                json!({ "threadId": cmd.thread_id, "op": { "t": "upsert", "item": item } }),
            );
        }
        let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    } else if model_changed {
        // 同 agent 仅切模型：作废旧 session 让新模型生效。
        // 仅切 mode 不需要作废 session（mode 每轮下发，不绑定 session）。
        match new_kind {
            AgentKind::Lyra => state.lyra.forget_session_of_thread(&cmd.thread_id),
            AgentKind::Antigravity => state.antigravity.forget_session_of_thread(&cmd.thread_id),
            _ => {}
        }
        let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    }
    Ok(())
}

async fn answer_agy_terminal_ask(
    app: &AppHandle,
    thread_id: &str,
    ask_id: &str,
    skip: bool,
    raw_submissions: &[Value],
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let cli_kind = {
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        let kind = crate::workspace_terminal::terminal_cli_kind(thread);
        if !eligible(thread)
            || !matches!(
                kind,
                Some(
                    crate::workspace_terminal::TerminalCliKind::Antigravity
                        | crate::workspace_terminal::TerminalCliKind::Codex
                )
            )
        {
            return Err("该会话不支持回答 CLI 提问".into());
        }
        kind.unwrap()
    };
    let terminals = state.terminals.clone();
    if !terminals.has_live_session_for_thread(thread_id) {
        return Err("CLI 终端未运行，无法回答提问".into());
    }
    validate_agy_ask_phase(terminals.thread_phase(thread_id))?;
    let turns = crate::workspace_terminal::agy_turns_for_thread(&state, thread_id);
    let pending_ask = remote_terminal_ask::find_active_pending_agy_ask(&turns)
        .ok_or("当前没有待回答的提问")?;
    let expected_id = ask_id.trim();
    if !expected_id.is_empty() && pending_ask.id != expected_id {
        return Err("该提问已失效或已更新".into());
    }
    if cli_kind == crate::workspace_terminal::TerminalCliKind::Codex {
        return if skip {
            crate::workspace_terminal::codex::skip_live_codex_ask(thread_id, &pending_ask.id)
        } else {
            let subs: Vec<crate::workspace_terminal::codex::CodexAskSubmissionItem> =
                remote_terminal_ask::parse_remote_ask_submissions(
                    &pending_ask.questions,
                    raw_submissions,
                )
                .into_iter()
                .map(|s| crate::workspace_terminal::codex::CodexAskSubmissionItem {
                    selected_indices: s.selected_indices,
                    custom_text: s.custom_text,
                    skipped: s.skipped,
                })
                .collect();
            crate::workspace_terminal::codex::submit_live_codex_ask(
                thread_id,
                &pending_ask.id,
                &subs,
            )
        };
    }
    let steps = if skip {
        remote_terminal_ask::build_agy_ask_skip_steps(pending_ask.questions.len())
    } else {
        let submissions =
            remote_terminal_ask::parse_remote_ask_submissions(&pending_ask.questions, raw_submissions);
        remote_terminal_ask::build_agy_ask_key_steps(&pending_ask.questions, &submissions)
    };
    remote_terminal_ask::execute_key_steps_on_thread(&terminals, thread_id, &steps).await
}

async fn respond_terminal_ask_permission(
    app: &AppHandle,
    thread_id: &str,
    ask_id: &str,
    option_id: &str,
) -> Result<Option<String>, String> {
    let state = app.state::<AppState>();
    let cli_kind = {
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        let kind = crate::workspace_terminal::terminal_cli_kind(thread);
        if !eligible(thread)
            || !matches!(
                kind,
                Some(
                    crate::workspace_terminal::TerminalCliKind::Antigravity
                        | crate::workspace_terminal::TerminalCliKind::Codex
                )
            )
        {
            return Err("该会话不支持回答 CLI 提问".into());
        }
        kind.unwrap()
    };
    let terminals = state.terminals.clone();
    if !terminals.has_live_session_for_thread(thread_id) {
        return Err("CLI 终端未运行，无法回答提问".into());
    }
    validate_agy_ask_phase(terminals.thread_phase(thread_id))?;
    let turns = crate::workspace_terminal::agy_turns_for_thread(&state, thread_id);
    let pending_ask = remote_terminal_ask::find_active_pending_agy_ask(&turns)
        .ok_or("当前没有待回答的提问")?;
    if !ask_id.trim().is_empty() && pending_ask.id != ask_id.trim() {
        return Err("该提问已失效或已更新".into());
    }
    let parsed =
        remote_terminal_ask::parse_permission_option_id_for_ask(&pending_ask.questions, option_id);
    if cli_kind == crate::workspace_terminal::TerminalCliKind::Codex {
        match parsed {
            remote_terminal_ask::ParsedAskAction::SkipAll => {
                crate::workspace_terminal::codex::skip_live_codex_ask(thread_id, &pending_ask.id)?;
            }
            remote_terminal_ask::ParsedAskAction::Submit(submissions) => {
                let subs: Vec<crate::workspace_terminal::codex::CodexAskSubmissionItem> =
                    submissions
                        .into_iter()
                        .map(|s| crate::workspace_terminal::codex::CodexAskSubmissionItem {
                            selected_indices: s.selected_indices,
                            custom_text: s.custom_text,
                            skipped: s.skipped,
                        })
                        .collect();
                crate::workspace_terminal::codex::submit_live_codex_ask(
                    thread_id,
                    &pending_ask.id,
                    &subs,
                )?;
            }
        }
        return Ok(Some(thread_id.to_string()));
    }
    let steps = match parsed {
        remote_terminal_ask::ParsedAskAction::SkipAll => {
            remote_terminal_ask::build_agy_ask_skip_steps(pending_ask.questions.len())
        }
        remote_terminal_ask::ParsedAskAction::Submit(submissions) => {
            remote_terminal_ask::build_agy_ask_key_steps(&pending_ask.questions, &submissions)
        }
    };
    remote_terminal_ask::execute_key_steps_on_thread(&terminals, thread_id, &steps).await?;
    Ok(Some(thread_id.to_string()))
}

async fn respond_remote_permission(
    app: &AppHandle,
    request_key: &str,
    option_id: &str,
) -> Result<Option<String>, String> {
    if let Some((thread_id, ask_id)) =
        remote_terminal_ask::parse_terminal_ask_request_key(request_key)
    {
        return respond_terminal_ask_permission(app, thread_id, ask_id, option_id).await;
    }
    if request_key.starts_with("agy-elicit-") {
        let antigravity = app.state::<AppState>().antigravity.clone();
        let thread_id = antigravity.thread_id_for_elicitation(request_key);
        antigravity.respond_permission(request_key, option_id).await?;
        return Ok(thread_id);
    }
    let lyra = app.state::<AppState>().lyra.clone();
    if lyra.has_pending_permission(request_key) {
        lyra.respond_permission(request_key, option_id).await?;
        return Ok(None);
    }
    Err("未知或已移除后端的权限请求".into())
}

fn remote_file(app: &AppHandle, thread_id: &str, cwd: &str, path: &str) -> Result<Value, String> {
    let thread_cwd = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if !eligible(thread) || !remote_cwd_matches(&thread.cwd, cwd) {
            return Err("文件不属于该会话".into());
        }
        thread.cwd.clone()
    };
    let normalized_path = normalize_remote_file_path(path);
    if normalized_path.is_empty() {
        return Err("文件路径为空".into());
    }
    let requested = std::path::Path::new(&normalized_path);
    let abs = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        std::path::Path::new(&thread_cwd).join(requested)
    };
    let abs = dunce::canonicalize(abs).map_err(|_| "文件不存在")?;
    let meta = abs.metadata().map_err(|e| format!("读取文件失败：{e}"))?;
    if !meta.is_file() {
        return Err("目标不是文件".into());
    }
    if meta.len() > REMOTE_FILE_MAX_BYTES {
        return Err("文件超过 50 MiB，无法通过中转下载".into());
    }
    let bytes = std::fs::read(&abs).map_err(|e| format!("读取文件失败：{e}"))?;
    let name = abs
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("download")
        .to_string();
    Ok(json!({
        "name": name,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

// Web links can arrive as file:// URIs or URL-encoded paths. Codex links on
// Windows may additionally use /D:/path, which Rust does not see as a drive path.
fn normalize_remote_file_path(path: &str) -> String {
    let path = path.trim();
    // 远程浏览器可能在 Windows 上查看 Linux 主机会话，因此不能使用按本机平台
    // 转换分隔符的 file_uri_to_local_path；只去协议前缀并解码 URL 即可。
    let encoded = path.strip_prefix("file://").unwrap_or(path);
    let decoded = crate::threads::percent_decode(encoded);
    let path = decoded.as_str();
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && matches!(bytes[3], b'/' | b'\\')
    {
        path[1..].to_string()
    } else {
        path.to_string()
    }
}

fn remote_cwd_matches(thread_cwd: &str, command_cwd: &str) -> bool {
    let command_cwd = command_cwd.trim();
    if command_cwd.is_empty() {
        return false;
    }
    if thread_cwd == command_cwd {
        return true;
    }
    match (
        dunce::canonicalize(thread_cwd),
        dunce::canonicalize(command_cwd),
    ) {
        (Ok(thread_cwd), Ok(command_cwd)) => thread_cwd == command_cwd,
        _ => false,
    }
}

fn ensure_remote_git_cwd(app: &AppHandle, cwd: &str) -> Result<String, String> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err("缺少项目目录".into());
    }
    if !projects(app).iter().any(|p| p.path == cwd)
        && !{
            let state = app.state::<AppState>();
            let store = state.store.lock().unwrap();
            store.threads.iter().any(|t| eligible(t) && t.cwd == cwd)
        }
    {
        return Err("只能查看电脑端已有项目的 git 变化".into());
    }
    // repo_root 本身会失败于非仓库，省掉额外的 is_repo 进程启动（Windows 上很贵）
    crate::gitwt::repo_root(cwd).map_err(|_| "该目录不是 git 仓库".into())
}

fn remote_git_status(app: &AppHandle, cwd: &str) -> Result<Value, String> {
    let root = ensure_remote_git_cwd(app, cwd)?;
    // -b 把分支信息放进同一条 status，少一次 git 进程；
    // 默认 untracked=normal（目录级），比 -uall 枚举全部未跟踪文件快得多。
    let porcelain = crate::gitwt::run(
        &root,
        &[
            "status",
            "--porcelain=v1",
            "-b",
            "--untracked-files=normal",
            "--ignore-submodules=dirty",
        ],
    )?;
    let mut branch = "HEAD".to_string();
    let mut files = Vec::new();
    for line in porcelain.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            let name = rest
                .split("...")
                .next()
                .unwrap_or(rest)
                .split_whitespace()
                .next()
                .unwrap_or("HEAD");
            branch = name.to_string();
            continue;
        }
        if line.len() < 3 {
            continue;
        }
        let x = line.as_bytes()[0] as char;
        let y = line.as_bytes()[1] as char;
        let rest = &line[3..];
        // rename: "R  old -> new"
        let path = if let Some((_, new_path)) = rest.split_once(" -> ") {
            new_path
        } else {
            rest
        };
        let status = match (x, y) {
            ('?', '?') => "untracked",
            ('A', _) | (_, 'A') => "added",
            ('D', _) | (_, 'D') => "deleted",
            ('R', _) | (_, 'R') => "renamed",
            _ => "modified",
        };
        files.push(json!({
            "path": path,
            "index": x.to_string(),
            "worktree": y.to_string(),
            "status": status,
        }));
    }
    Ok(json!({
        "repo": root,
        "branch": branch,
        "files": files,
    }))
}

fn looks_binary(sample: &[u8]) -> bool {
    sample.iter().any(|&b| b == 0)
}

fn truncate_str(mut s: String, limit: usize) -> (String, bool) {
    if s.len() <= limit {
        return (s, false);
    }
    // 尽量按 UTF-8 边界截断，避免 panic
    let mut end = limit;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    (s, true)
}

fn remote_git_file(app: &AppHandle, cwd: &str, path: &str) -> Result<Value, String> {
    let root = ensure_remote_git_cwd(app, cwd)?;
    let path = path.trim().trim_start_matches(['/', '\\']);
    if path.is_empty() || path.contains("..") {
        return Err("文件路径无效".into());
    }
    let abs = std::path::Path::new(&root).join(path);
    // 已跟踪文件一律走统一 diff（改几行不再传双全文）；未跟踪才传 newText
    const FULL_TEXT_LIMIT: usize = 120_000;
    const UNIFIED_LIMIT: usize = 600_000;
    const SAMPLE: usize = 8_192;

    let in_head = crate::gitwt::run(&root, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
    let new_meta = abs.metadata().ok();
    let new_is_file = new_meta.as_ref().map(|m| m.is_file()).unwrap_or(false);

    // 先抽样判二进制，避免把大二进制读进内存
    if new_is_file {
        if let Ok(mut f) = std::fs::File::open(&abs) {
            use std::io::Read;
            let mut buf = vec![0u8; SAMPLE];
            let n = f.read(&mut buf).unwrap_or(0);
            if looks_binary(&buf[..n]) {
                return Ok(json!({
                    "path": path,
                    "binary": true,
                    "oldText": "",
                    "newText": "",
                    "unified": "",
                    "truncated": false,
                }));
            }
        }
    }

    // 已跟踪：始终用 git 统一 diff，真实改动几行就只传几行
    if in_head {
        let unified = crate::gitwt::run_raw(
            &root,
            &[
                "diff",
                "--no-color",
                "--unified=3",
                "--ignore-cr-at-eol",
                "HEAD",
                "--",
                path,
            ],
        )
        .unwrap_or_default();
        if unified.contains("Binary files ") || looks_binary(unified.as_bytes()) {
            return Ok(json!({
                "path": path,
                "binary": true,
                "oldText": "",
                "newText": "",
                "unified": "",
                "truncated": false,
            }));
        }
        let (unified, truncated) = truncate_str(unified, UNIFIED_LIMIT);
        // 删除文件时 git diff 通常仍有输出；若为空则回退展示旧内容头
        if unified.is_empty() && !new_is_file {
            let old = crate::gitwt::run_raw(&root, &["show", &format!("HEAD:{path}")])
                .unwrap_or_default();
            if looks_binary(old.as_bytes()) {
                return Ok(json!({
                    "path": path,
                    "binary": true,
                    "oldText": "",
                    "newText": "",
                    "unified": "",
                    "truncated": false,
                }));
            }
            let (old, truncated) = truncate_str(old, FULL_TEXT_LIMIT);
            return Ok(json!({
                "path": path,
                "binary": false,
                "oldText": old,
                "newText": "",
                "unified": "",
                "truncated": truncated,
            }));
        }
        return Ok(json!({
            "path": path,
            "binary": false,
            "oldText": "",
            "newText": "",
            "unified": unified,
            "truncated": truncated,
        }));
    }

    // 未跟踪：只传截断后的新内容，前端按整文件新增展示
    let new_text = if new_is_file {
        std::fs::read_to_string(&abs).unwrap_or_default()
    } else {
        String::new()
    };
    if looks_binary(new_text.as_bytes()) {
        return Ok(json!({
            "path": path,
            "binary": true,
            "oldText": "",
            "newText": "",
            "unified": "",
            "truncated": false,
        }));
    }
    let (new_text, truncated) = truncate_str(new_text, FULL_TEXT_LIMIT);
    Ok(json!({
        "path": path,
        "binary": false,
        "oldText": "",
        "newText": new_text,
        "unified": "",
        "truncated": truncated,
    }))
}

async fn create_agy_terminal_thread(app: &AppHandle, cmd: &RemoteCommand) -> Result<Thread, String> {
    if crate::server::is_headless() {
        return Err("无界面模式暂不支持新建 CLI 终端会话".into());
    }
    if cmd.text.trim().is_empty() && cmd.images.is_empty() {
        return Err("内容和附件不能同时为空".into());
    }
    let scratch = cmd.cwd == REMOTE_SCRATCH_PATH;
    if !scratch && !projects(app).iter().any(|p| p.path == cmd.cwd) {
        return Err("只能选择电脑端已有项目".into());
    }
    let state = app.state::<AppState>();
    let preset_id = cmd.model.trim();
    let matched_preset = {
        let settings = state.settings.lock().unwrap();
        settings
            .terminal_menu_items
            .iter()
            .find(|item| {
                matches!(
                    item.mode,
                    crate::settings::TerminalMenuMode::Antigravity
                        | crate::settings::TerminalMenuMode::Devin
                        | crate::settings::TerminalMenuMode::Codex
                ) && !preset_id.is_empty()
                    && preset_id != "__default_agy__"
                    && preset_id != "__default_devin__"
                    && preset_id != "__default_codex__"
                    && item.id == preset_id
            })
            .cloned()
    };
    let is_devin = matched_preset
        .as_ref()
        .is_some_and(|p| p.mode == crate::settings::TerminalMenuMode::Devin)
        || (matched_preset.is_none() && preset_id == "__default_devin__");
    let is_codex = matched_preset
        .as_ref()
        .is_some_and(|p| p.mode == crate::settings::TerminalMenuMode::Codex)
        || (matched_preset.is_none() && preset_id == "__default_codex__");
    let mut terminal_config = match matched_preset.as_ref() {
        Some(preset) => crate::threads::TerminalSessionConfig {
            menu_item_id: Some(preset.id.clone()),
            mode: preset.mode,
            bypass_permissions: preset.bypass_permissions,
            model: preset.model.trim().to_string(),
            agy_account_id: if preset.mode == crate::settings::TerminalMenuMode::Antigravity {
                preset.agy_account_id.clone()
            } else {
                None
            },
            codex_account_id: if preset.mode == crate::settings::TerminalMenuMode::Codex {
                preset.codex_account_id.clone()
            } else {
                None
            },
            unlock_region: preset.mode == crate::settings::TerminalMenuMode::Antigravity
                && preset.unlock_region,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
        None => crate::threads::TerminalSessionConfig {
            menu_item_id: None,
            mode: if is_codex {
                crate::settings::TerminalMenuMode::Codex
            } else if is_devin {
                crate::settings::TerminalMenuMode::Devin
            } else {
                crate::settings::TerminalMenuMode::Antigravity
            },
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: None,
            codex_account_id: None,
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
    };
    if terminal_config.mode == crate::settings::TerminalMenuMode::Antigravity
        && terminal_config.agy_account_id.is_none()
    {
        let antigravity = state.antigravity.clone();
        terminal_config.agy_account_id = Some(
            tauri::async_runtime::spawn_blocking(move || antigravity.current_terminal_account_id())
                .await
                .map_err(|e| e.to_string())??,
        );
    }
    if terminal_config.mode == crate::settings::TerminalMenuMode::Codex
        && terminal_config.codex_account_id.is_none()
    {
        let codex_accounts = state.codex_accounts.clone();
        let app_clone = app.clone();
        if let Ok(Ok(Some(acc_id))) = tauri::async_runtime::spawn_blocking(move || {
            codex_accounts.resolve_or_sync_current_terminal_account(Some(&app_clone))
        })
        .await
        {
            terminal_config.codex_account_id = Some(acc_id);
        }
    }
    let cwd = if scratch {
        make_scratch_dir()?
    } else {
        cmd.cwd.clone()
    };
    let mut thread = Thread::new(cwd.clone(), AgentKind::Lyra, None, None, None, false);
    thread.terminal_thread = true;
    thread.terminal_config = Some(terminal_config);
    thread.title = matched_preset
        .as_ref()
        .map(|p| p.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            if is_codex {
                "Codex"
            } else if is_devin {
                "Devin"
            } else {
                "Antigravity"
            }
            .to_string()
        });
    thread.updated_at = crate::threads::now_ms();
    {
        let mut store = state.store.lock().unwrap();
        store.threads.push(thread.clone());
        store.save();
    }
    if !scratch {
        state.projects.lock().unwrap().touch(&cwd);
        state.relay.publish_folders();
    }
    let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    Ok(thread)
}

#[derive(Debug, PartialEq, Eq)]
enum CliRemoteSendPlan {
    AnswerAskSteps(Vec<remote_terminal_ask::TerminalKeyStep>),
    WriteLivePrompt,
    EmitWebviewSend,
}

fn plan_cli_remote_send(
    is_agy_terminal: bool,
    has_live: bool,
    phase: Option<crate::workspace_terminal::AgyAgentPhase>,
    turns: &[crate::workspace_terminal::AgyTurn],
    payload: &str,
    is_headless: bool,
) -> Result<CliRemoteSendPlan, String> {
    if has_live && is_agy_terminal && is_active_ask_phase(phase) {
        if let Some(pending_ask) = remote_terminal_ask::find_active_pending_agy_ask(turns) {
            let steps = match remote_terminal_ask::parse_free_text_for_ask(
                &pending_ask.questions,
                payload,
            ) {
                remote_terminal_ask::ParsedAskAction::SkipAll => {
                    remote_terminal_ask::build_agy_ask_skip_steps(pending_ask.questions.len())
                }
                remote_terminal_ask::ParsedAskAction::Submit(submissions) => {
                    remote_terminal_ask::build_agy_ask_key_steps(
                        &pending_ask.questions,
                        &submissions,
                    )
                }
            };
            return Ok(CliRemoteSendPlan::AnswerAskSteps(steps));
        }
    }
    if has_live && (phase.is_some() || is_headless) {
        return Ok(CliRemoteSendPlan::WriteLivePrompt);
    }
    if !is_headless {
        return Ok(CliRemoteSendPlan::EmitWebviewSend);
    }
    Err("无界面模式下未运行终端 CLI".into())
}

#[cfg(test)]
fn build_remote_terminal_send_event(thread_id: &str, cwd: &str, payload: &str) -> Value {
    build_remote_terminal_send_event_with_images(thread_id, cwd, payload, payload, &[], &[])
}

fn build_remote_terminal_send_event_with_images(
    thread_id: &str,
    cwd: &str,
    payload: &str,
    text: &str,
    native_image_paths: &[String],
    fallback_paths: &[String],
) -> Value {
    let mut ev = json!({
        "threadId": thread_id,
        "cwd": cwd,
        "payload": payload,
    });
    if !native_image_paths.is_empty() || !fallback_paths.is_empty() {
        ev["text"] = json!(text);
        ev["nativeImagePaths"] = json!(native_image_paths);
        ev["fallbackPaths"] = json!(fallback_paths);
    }
    ev
}

#[derive(Debug, PartialEq, Eq)]
enum CliRemoteStopPlan {
    SendEsc(usize),
    CloseParkedSwarm,
}

fn plan_cli_remote_stop(
    is_agy_terminal: bool,
    phase: Option<crate::workspace_terminal::AgyAgentPhase>,
    turns: &[crate::workspace_terminal::AgyTurn],
    coordinator_busy: bool,
    subagent_count: u64,
) -> CliRemoteStopPlan {
    if is_agy_terminal && is_active_ask_phase(phase) {
        if let Some(pending_ask) = remote_terminal_ask::find_active_pending_agy_ask(turns) {
            return CliRemoteStopPlan::SendEsc(pending_ask.questions.len().max(1));
        }
        if phase != Some(crate::workspace_terminal::AgyAgentPhase::Reviewing)
            && !coordinator_busy
            && subagent_count > 0
        {
            return CliRemoteStopPlan::CloseParkedSwarm;
        }
    }
    if !is_agy_terminal {
        // Devin CLI 默认键位要求按两次 Esc（`Cancel agent (esc twice)`）才能中断运行中的轮次。
        return CliRemoteStopPlan::SendEsc(2);
    }
    CliRemoteStopPlan::SendEsc(1)
}

async fn send_agy_terminal_prompt(
    app: &AppHandle,
    thread_id: &str,
    text: &str,
    images: Vec<PromptImage>,
) -> Result<(), String> {
    if text.trim().is_empty() && images.is_empty() {
        return Err("内容和附件不能同时为空".into());
    }
    let state = app.state::<AppState>();
    let (thread_cwd, is_agy_terminal, is_codex) = {
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if !eligible(thread) {
            return Err("该会话不支持远程操作".into());
        }
        (
            thread.cwd.clone(),
            crate::workspace_terminal::is_agy_terminal_thread(thread),
            crate::workspace_terminal::terminal_cli_kind(thread)
                == Some(crate::workspace_terminal::TerminalCliKind::Codex),
        )
    };
    let paths = crate::workspace_terminal::save_remote_terminal_attachments(images)?;
    let (native_image_paths, fallback_paths) = if is_agy_terminal || is_codex {
        crate::workspace_terminal::partition_agy_attachment_paths(&paths)
    } else {
        (Vec::new(), paths.clone())
    };
    let payload = crate::workspace_terminal::format_terminal_prompt_with_paths(text, &paths);
    if payload.trim().is_empty() {
        return Err("内容和附件不能同时为空".into());
    }
    let terminals = state.terminals.clone();
    let has_live = terminals.has_live_session_for_thread(thread_id);
    let phase = terminals.thread_phase(thread_id);
    let turns = if has_live && is_agy_terminal {
        crate::workspace_terminal::agy_turns_for_thread(&state, thread_id)
    } else {
        Vec::new()
    };
    match plan_cli_remote_send(
        is_agy_terminal,
        has_live,
        phase,
        &turns,
        &payload,
        crate::server::is_headless(),
    )? {
        CliRemoteSendPlan::AnswerAskSteps(steps) => {
            remote_terminal_ask::execute_key_steps_on_thread(&terminals, thread_id, &steps).await
        }
        CliRemoteSendPlan::WriteLivePrompt => {
            remote_terminal_ask::write_prompt_with_images_to_live_thread(
                &terminals,
                thread_id,
                text,
                &native_image_paths,
                &fallback_paths,
            )
            .await
        }
        CliRemoteSendPlan::EmitWebviewSend => app
            .emit(
                EV_REMOTE_TERMINAL_SEND,
                build_remote_terminal_send_event_with_images(
                    thread_id,
                    &thread_cwd,
                    &payload,
                    text,
                    &native_image_paths,
                    &fallback_paths,
                ),
            )
            .map_err(|error| format!("转交终端 CLI 提示词失败: {error}")),
    }
}

fn create_thread(app: &AppHandle, cmd: &RemoteCommand, simple: bool) -> Result<Thread, String> {
    let scratch = simple || cmd.cwd == REMOTE_SCRATCH_PATH;
    if !scratch && !projects(app).iter().any(|p| p.path == cmd.cwd) {
        return Err("只能选择电脑端已有项目".into());
    }
    let state = app.state::<AppState>();
    let (kind, model) = if simple {
        state.scene_model(crate::settings::Scene::Lightweight)?
    } else {
        (AgentKind::from_str(&cmd.agent_kind).ok_or("模型后端无效")?, cmd.model.clone())
    };
    if !state.agent_enabled(&kind) {
        return Err(format!("{} 后端已关闭", kind.label()));
    }
    let cwd = if scratch {
        make_scratch_dir()?
    } else {
        cmd.cwd.clone()
    };
    let mut thread = Thread::new(
        cwd.clone(),
        kind,
        Some(model).filter(|s| !s.is_empty()),
        Some(cmd.mode.clone()).filter(|s| !s.is_empty()),
        None,
        false, // 临时目录只决定 cwd；Server 创建的会话仍是普通持久会话。
    );
    // 远程入口不支持创建目录/worktree，只把已存在目录记录为最近项目。
    thread.updated_at = crate::threads::now_ms();
    {
        let mut store = state.store.lock().unwrap();
        store.threads.push(thread.clone());
        store.save();
    }
    if !scratch {
        state.projects.lock().unwrap().touch(&cwd);
        state.relay.publish_folders();
    }
    let _ = app.emit(crate::acp::EV_THREADS, json!({}));
    Ok(thread)
}

pub(crate) fn make_scratch_dir() -> Result<String, String> {
    let name = format!(
        "remote-{}-{}",
        chrono::Local::now().format("%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..4]
    );
    let dir = std::env::temp_dir().join(SCRATCH_MARK).join(name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

/// 在会话空闲时投递一条 headless 远程排队提示词；失败则放回队首并短暂退避。
fn dispatch_next_queued_prompt(
    app: &AppHandle,
    thread_id: &str,
    prompt_queue: &mut HashMap<String, Vec<QueuedRemotePrompt>>,
    command_watch: &mut HashMap<String, Instant>,
    requested: &mut HashSet<String>,
) -> bool {
    let Some(next) = prompt_queue
        .get_mut(thread_id)
        .and_then(|q| (!q.is_empty()).then(|| q.remove(0)))
    else {
        return false;
    };
    if prompt_queue.get(thread_id).map_or(true, |q| q.is_empty()) {
        prompt_queue.remove(thread_id);
    }
    match send_prompt(app, thread_id, &next.text, next.images.clone()) {
        Ok(()) => {
            command_watch.insert(
                thread_id.to_string(),
                Instant::now() + COMMAND_WATCH_DURATION,
            );
            requested.insert(thread_id.to_string());
            true
        }
        Err(_) => {
            prompt_queue
                .entry(thread_id.to_string())
                .or_default()
                .insert(0, next);
            // 避免投递失败时每拍狂重试。
            command_watch.insert(
                thread_id.to_string(),
                Instant::now() + Duration::from_secs(2),
            );
            false
        }
    }
}

fn send_prompt(
    app: &AppHandle,
    thread_id: &str,
    text: &str,
    images: Vec<PromptImage>,
) -> Result<(), String> {
    if text.trim().is_empty() && images.is_empty() {
        return Err("内容和附件不能同时为空".into());
    }
    let state = app.state::<AppState>();
    {
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if !eligible(thread) {
            return Err("该会话不支持远程操作".into());
        }
        if !thread.agent_kind.is_supported() {
            return Err("已移除后端不可用，请先选择其他后端".into());
        }
    }
    // 有界面时先交给前端统一输入入口，让远程文本与桌面 Composer 一样处理
    // `/easy`、`/plan` 等客户端指令；前端展开后再经 IPC 投递。
    // headless 没有前端事件消费者，继续直接发送普通提示词。
    if !crate::server::is_headless() {
        app.emit(
            EV_REMOTE_PROMPT_DISPATCH,
            json!({
                "threadId": thread_id,
                "text": text,
                "images": images,
            }),
        )
        .map_err(|error| format!("转交远程提示词失败: {error}"))?;
        return Ok(());
    }
    crate::dispatch_prompt(app, thread_id.to_string(), text.to_string(), images)
}

/// 识别并投递 `/fire`。`Ok(true)` 表示已交给前端；`Ok(false)` 表示非 Fire 指令。
/// 供 `dispatch_prompt` 调用，覆盖 IPC / 远程 / 后台重发等全部入口。
pub(crate) fn route_fire_command(
    app: &AppHandle,
    thread_id: &str,
    text: &str,
    images: &[PromptImage],
) -> Result<bool, String> {
    let trimmed = text.trim();
    if is_target_only_command(trimmed) {
        return Err("/target 只能与 /fire 一起发送".into());
    }
    if !is_fire_command(trimmed) {
        return Ok(false);
    }
    if crate::server::is_headless() {
        return Err("/fire 在无界面（headless）模式下暂不支持".into());
    }
    if !images.is_empty() {
        return Err("/fire 暂不支持附件".into());
    }
    // 与前端 startFireRelay 对齐的前置校验，避免无效事件进入 UI。
    validate_fire_input(trimmed)?;
    {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if thread.roaming_role.is_some() {
            return Err("/fire 仅支持本地普通会话".into());
        }
        if !thread.agent_kind.is_supported() {
            return Err("已移除后端不可用，请先选择其他后端".into());
        }
        if is_running(&state, thread) {
            return Err("请等待当前会话结束后再启动 /fire".into());
        }
    }
    let _ = app.emit(
        EV_FIRE_START,
        json!({ "threadId": thread_id, "text": trimmed }),
    );
    Ok(true)
}

fn is_fire_command(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"/fire") {
        return false;
    }
    bytes.len() == 5 || matches!(bytes[5], b' ' | b'\t' | b'\n' | b'\r')
}

fn is_target_only_command(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 7 || !bytes[..7].eq_ignore_ascii_case(b"/target") {
        return false;
    }
    bytes.len() == 7 || matches!(bytes[7], b' ' | b'\t' | b'\n' | b'\r')
}

fn validate_fire_input(input: &str) -> Result<(), String> {
    let body = strip_fire_prefix(input);
    let mut target_starts = Vec::new();
    let lower = body.to_ascii_lowercase();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if at_line_start && lower.as_bytes()[i..i + 7] == *b"/target" {
            let after = i + 7;
            if after == bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n' | b'\r') {
                target_starts.push(i);
                i = after;
                continue;
            }
        }
        i += 1;
    }
    if target_starts.len() > 1 {
        return Err("每个 /fire 只能指定一次 /target".into());
    }
    if let Some(start) = target_starts.first().copied() {
        let goal = body[..start].trim();
        if goal.is_empty() {
            return Err("请在 /fire 后输入目标".into());
        }
        let after_keyword = body[start + 7..].trim_start_matches([' ', '\t']);
        if after_keyword.trim().is_empty() {
            return Err("请在 /target 后输入验收规则".into());
        }
        return Ok(());
    }
    if body.trim().is_empty() {
        return Err("请在 /fire 后输入目标".into());
    }
    Ok(())
}

fn strip_fire_prefix(input: &str) -> &str {
    let bytes = input.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"/fire") {
        return input;
    }
    let mut rest = &input[5..];
    if let Some(stripped) = rest.strip_prefix("\r\n") {
        return stripped;
    }
    if let Some(stripped) = rest.strip_prefix('\n').or_else(|| rest.strip_prefix('\r')) {
        return stripped;
    }
    while let Some(stripped) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')) {
        rest = stripped;
    }
    rest
}

async fn stop_thread(app: &AppHandle, thread_id: &str) -> Result<(), String> {
    let (is_cli, is_agy_terminal, is_codex) = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if !eligible(thread) {
            return Err("该会话不支持远程操作".into());
        }
        let is_cli = crate::workspace_terminal::is_cli_terminal_thread(thread);
        let is_agy = crate::workspace_terminal::is_agy_terminal_thread(thread);
        let is_codex = crate::workspace_terminal::terminal_cli_kind(thread)
            == Some(crate::workspace_terminal::TerminalCliKind::Codex);
        if !is_cli && !thread.agent_kind.is_supported() {
            return Err("已移除后端不可用".into());
        }
        (is_cli, is_agy, is_codex)
    };
    if is_cli {
        let state = app.state::<AppState>();
        let terminals = state.terminals.clone();
        if !terminals.has_live_session_for_thread(thread_id) {
            return Err("CLI 终端未运行，无法中断".into());
        }
        if is_codex {
            return remote_terminal_ask::send_cancel_to_live_thread(&terminals, thread_id, 1).await;
        }
        let phase = terminals.thread_phase(thread_id);
        let turns = if is_agy_terminal {
            crate::workspace_terminal::agy_turns_for_thread(&state, thread_id)
        } else {
            Vec::new()
        };
        let coordinator_busy = terminals.thread_coordinator_busy(thread_id);
        let subagent_count = terminals.thread_subagent_count(thread_id).unwrap_or(0);
        return match plan_cli_remote_stop(
            is_agy_terminal,
            phase,
            &turns,
            coordinator_busy,
            subagent_count,
        ) {
            CliRemoteStopPlan::CloseParkedSwarm => {
                // 蜂群停泊态下仅发 Esc 无法停止后台运行中的 worker；直接关闭当前 CLI 进程树
                // （保留会话与看板历史，后续远程发消息会自动 --resume 拉起新终端）。
                terminals.close_for_thread(thread_id);
                Ok(())
            }
            CliRemoteStopPlan::SendEsc(esc_count) => {
                remote_terminal_ask::send_cancel_to_live_thread(&terminals, thread_id, esc_count)
                    .await
            }
        };
    }
    let state = app.state::<AppState>();
    crate::cancel_turn(app.clone(), state, thread_id.to_string(), None, None).await
}

fn basename(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_string()
}
