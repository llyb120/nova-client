//! 外部 MCP 自动化服务（单工具 `nova_automation`）：
//! 1. **主进程 Streamable HTTP MCP 服务端**（`127.0.0.1:<port>/mcp`）：
//!    - 强制校验回环 `Host`/`Origin` 与随机 Bearer Token（恒时比对）；
//!    - 支持标准 MCP `initialize` / `ping` / `tools/list` / `tools/call` / `DELETE`；
//!    - 把 `intent` 派发到独立的普通 Lyra 会话；`scope` 是任务类型，不限制工具权限。
//! 2. **Stdio MCP 桥接子模式**（`Nova --mcp-automation`）：
//!    - 绕过 GUI 单实例锁，通过 stdio 与 Claude Code / Cursor / Codex / agy 等客户端通信，
//!      并将 `tools/call` 经本机回环 HTTP 转发给正在运行的 Nova 主进程。

use crate::acp::EV_THREADS;
use crate::antigravity::sidecar::constant_time_eq;
use crate::settings::{Scene, Settings};
use crate::threads::{AgentKind, Item, Thread};
use crate::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};

pub const MCP_AUTOMATION_CLI_FLAG: &str = "--mcp-automation";
pub const ENV_MCP_AUTOMATION_URL: &str = "NOVA_AUTOMATION_MCP_URL";
pub const ENV_MCP_AUTOMATION_TOKEN: &str = "NOVA_AUTOMATION_MCP_TOKEN";
pub const DISCOVERY_FILE_NAME: &str = "automation-mcp.json";
pub const INTERNAL_DISCOVERY_FILE_NAME: &str = "automation-mcp-internal.json";
pub const AUTOMATION_TOOL_NAME: &str = "nova_automation";
pub(crate) const DELEGATE_TOOL_NAME: &str = "nova_delegate";
pub(crate) const ORCHESTRATOR_CONTEXT_ENV: &str = "NOVA_ORCHESTRATOR_CONTEXT";

pub const SERVER_NAME: &str = "nova-automation";
const DEFAULT_WAIT_SEC: u64 = 120;
const MAX_WAIT_SEC: u64 = 600;
const SESSION_IDLE_TTL: Duration = Duration::from_secs(30 * 60);
const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(5 * 60);
const PROGRESS_POLL_INTERVAL: Duration = Duration::from_secs(1);
const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(30);
const HEADER_CLIENT_REQUEST_ID: &str = "x-nova-request-id";
const HEADER_ORCHESTRATOR_CONTEXT: &str = "x-nova-orchestrator-context";
const PROFILES_FILE_NAME: &str = "automation-mcp-profiles.json";
const MCP_STAGE_UPLOADS_DIR: &str = ".nova-mcp-uploads";
const MAX_ALLOW_PATHS_PER_CALL: usize = 32;
const MAX_ALLOW_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_RETAINED_MCP_THREADS: usize = 50;
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationMcpDiscovery {
    pub url: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationMcpStatus {
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    pub url: String,
    pub token: String,
    pub executable_path: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BridgeCliConfig {
    pub url: Option<String>,
    pub token: Option<String>,
    pub data_dir: PathBuf,
    pub internal: bool,
    pub orchestrator_context: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpTool {
    Automation,
    Delegate,
}

impl McpTool {
    fn as_str(self) -> &'static str {
        match self {
            Self::Automation => AUTOMATION_TOOL_NAME,
            Self::Delegate => DELEGATE_TOOL_NAME,
        }
    }
}

#[derive(Default)]
struct RuntimeState {
    enabled: bool,
    configured_port: u16,
    bound_port: u16,
    url: String,
    token: String,
    error: Option<String>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

#[derive(Default)]
struct InternalRuntimeState {
    bound_port: u16,
    url: String,
    token: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RunSignal {
    generation: u64,
    running: bool,
}

struct AutomationSessionTrack {
    scope: String,
    tool_profile: String,
    last_start_item_id: u64,
    last_active: Instant,
    generation: u64,
    signal_tx: watch::Sender<RunSignal>,
}

/// 跟踪尚未返回 `session_id` 的首次 `run` 请求，以及注册后至后台启动窗口内的取消信号，消除孤儿任务。
#[derive(Default)]
struct InFlightRequestTracker {
    request_to_thread: HashMap<String, String>,
    pre_cancelled: HashSet<String>,
    cancelled_threads: HashSet<String>,
}

impl InFlightRequestTracker {
    /// 建线程前优先检查该请求是否已被预取消；命中时直接消费，避免创建空 `[MCP]` 孤儿线程。
    fn consume_pre_cancelled(&mut self, request_id: &str) -> bool {
        self.pre_cancelled.remove(request_id)
    }

    fn register(&mut self, request_id: &str, thread_id: &str) -> bool {
        if self.pre_cancelled.remove(request_id) {
            return false;
        }
        self.cancelled_threads.remove(thread_id);
        self.request_to_thread
            .insert(request_id.to_string(), thread_id.to_string());
        true
    }

    fn unregister(&mut self, request_id: &str, thread_id: Option<&str>) {
        self.request_to_thread.remove(request_id);
        self.pre_cancelled.remove(request_id);
        if let Some(tid) = thread_id {
            self.cancelled_threads.remove(tid);
        }
    }

    fn mark_thread_cancelled(&mut self, thread_id: &str) {
        if self.cancelled_threads.len() > 256 {
            self.cancelled_threads.clear();
        }
        self.cancelled_threads.insert(thread_id.to_string());
    }

    fn clear_thread_cancelled(&mut self, thread_id: &str) {
        self.cancelled_threads.remove(thread_id);
    }

    fn is_thread_cancelled(&self, thread_id: &str) -> bool {
        self.cancelled_threads.contains(thread_id)
    }

    /// 返回已关联的 `thread_id`；若请求尚未注册则预标记取消，阻止后续启动。
    /// 若已注册，则同时标记 `cancelled_threads`，封死 `register` 到后台 `run_prompt` 之间的竞态空窗。
    fn cancel(&mut self, request_id: &str) -> Option<String> {
        if let Some(tid) = self.request_to_thread.get(request_id).cloned() {
            self.mark_thread_cancelled(&tid);
            return Some(tid);
        }
        if self.pre_cancelled.len() > 256 {
            self.pre_cancelled.clear();
        }
        self.pre_cancelled.insert(request_id.to_string());
        None
    }
}

fn profiles_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join("runtime").join(PROFILES_FILE_NAME)
}

fn load_persisted_tool_profile(config_dir: &Path, thread_id: &str) -> Option<String> {
    let raw = std::fs::read_to_string(profiles_file_path(config_dir)).ok()?;
    let map: HashMap<String, String> = serde_json::from_str(&raw).ok()?;
    map.get(thread_id).cloned()
}

fn save_persisted_tool_profile(config_dir: &Path, thread_id: &str, profile: &str) {
    let path = profiles_file_path(config_dir);
    let mut map: HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if map.len() > 512 {
        map.clear();
    }
    map.insert(thread_id.to_string(), profile.to_string());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn remove_persisted_tool_profile(config_dir: &Path, thread_id: &str) {
    let path = profiles_file_path(config_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut map) = serde_json::from_str::<HashMap<String, String>>(&raw) else {
        return;
    };
    if map.remove(thread_id).is_some() {
        if let Ok(text) = serde_json::to_string(&map) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// 原子认领已有会话的运行权（在 `sessions` 互斥锁内校验 `running` 并同步翻转），消除同 `session_id` 并发 `run` TOCTOU。
fn claim_existing_session_track(
    sessions: &mut HashMap<String, AutomationSessionTrack>,
    thread_id: &str,
    stored_scope: &str,
    requested_profile: Option<String>,
    persisted_profile: Option<String>,
    last_item_id: u64,
    lyra_running: bool,
) -> Result<(String, u64, watch::Sender<RunSignal>, watch::Receiver<RunSignal>), String> {
    if lyra_running
        || sessions
            .get(thread_id)
            .is_some_and(|e| e.signal_tx.borrow().running)
    {
        return Err("该自动化会话当前正在执行中，请先等待完成（status）或中止（cancel）后再继续发送新意图".into());
    }
    let default_profile = requested_profile
        .clone()
        .or(persisted_profile)
        .unwrap_or_else(|| "full".into());
    let entry = sessions.entry(thread_id.to_string()).or_insert_with(|| {
        let (tx, _) = watch::channel(RunSignal::default());
        AutomationSessionTrack {
            scope: stored_scope.to_string(),
            tool_profile: default_profile,
            last_start_item_id: last_item_id,
            last_active: Instant::now(),
            generation: 0,
            signal_tx: tx,
        }
    });
    entry.scope = stored_scope.to_string();
    if let Some(p) = requested_profile {
        entry.tool_profile = p;
    }
    entry.last_start_item_id = last_item_id;
    entry.last_active = Instant::now();
    entry.generation += 1;
    let gen = entry.generation;
    entry.signal_tx.send_replace(RunSignal {
        generation: gen,
        running: true,
    });
    Ok((
        entry.tool_profile.clone(),
        gen,
        entry.signal_tx.clone(),
        entry.signal_tx.subscribe(),
    ))
}

fn find_idle_session_ids(
    sessions: &HashMap<String, AutomationSessionTrack>,
    ttl: Duration,
    is_running: impl Fn(&str) -> bool,
) -> Vec<String> {
    find_idle_session_ids_at(sessions, Instant::now(), ttl, is_running)
}

fn find_idle_session_ids_at(
    sessions: &HashMap<String, AutomationSessionTrack>,
    now: Instant,
    ttl: Duration,
    is_running: impl Fn(&str) -> bool,
) -> Vec<String> {
    sessions
        .iter()
        .filter(|(tid, track)| {
            now.checked_duration_since(track.last_active)
                .unwrap_or_default()
                >= ttl
                && !is_running(tid)
        })
        .map(|(tid, _)| tid.clone())
        .collect()
}

fn should_require_headed_browser(headed_only: bool, effective_scope: &str) -> bool {
    headed_only || matches!(effective_scope, "both" | "desktop")
}

fn is_unc_or_device_path_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("\\\\") || trimmed.starts_with("//")
}

fn is_sensitive_credential_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    for seg in &segs {
        if matches!(
            *seg,
            ".ssh"
                | ".gnupg"
                | ".aws"
                | ".azure"
                | ".kube"
                | ".docker"
                | ".npmrc"
                | ".pypirc"
                | ".netrc"
                | "keyrings"
        ) {
            return true;
        }
    }
    if norm.contains("/google/chrome/user data")
        || norm.contains("/microsoft/edge/user data")
        || norm.contains("/chromium/user data")
        || norm.contains("/brave-browser/user data")
        || norm.contains("/mozilla/firefox/profiles")
        || norm.contains("/gcloud/credentials")
        || norm.contains("/.config/gcloud")
    {
        return true;
    }
    false
}

fn validate_mcp_cwd(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("cwd 不能为空字符串".into());
    }
    if is_unc_or_device_path_str(trimmed) {
        return Err("安全限制：cwd 不允许使用 UNC 网络路径或设备路径".into());
    }
    let candidate = Path::new(trimmed);
    if !candidate.is_absolute() {
        return Err(format!("cwd 必须是已存在的本地绝对路径：{trimmed}"));
    }
    let canon = dunce::canonicalize(candidate)
        .map_err(|e| format!("无法解析 cwd 目录（{trimmed}）：{e}"))?;
    if is_unc_or_device_path_str(&canon.to_string_lossy()) {
        return Err("安全限制：cwd 解析目标不允许指向 UNC 网络共享".into());
    }
    if !canon.is_dir() {
        return Err(format!("cwd 必须是目录：{trimmed}"));
    }
    if is_sensitive_credential_path(&canon) {
        return Err("安全限制：禁止将系统或浏览器敏感凭据目录设为自动化会话 cwd".into());
    }
    Ok(canon)
}

fn validate_mcp_allow_file(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("allow_paths 中不能包含空路径".into());
    }
    if is_unc_or_device_path_str(trimmed) {
        return Err(format!("安全限制：allow_paths 不允许使用 UNC 网络路径或设备路径（{trimmed}）"));
    }
    let candidate = Path::new(trimmed);
    if !candidate.is_absolute() {
        return Err(format!("allow_paths 必须是已存在的本地文件绝对路径：{trimmed}"));
    }
    let canon = dunce::canonicalize(candidate)
        .map_err(|e| format!("无法解析 allow_paths 文件（{trimmed}）：{e}"))?;
    if is_unc_or_device_path_str(&canon.to_string_lossy()) {
        return Err(format!("安全限制：allow_paths 解析目标不允许指向 UNC 网络共享（{trimmed}）"));
    }
    if is_sensitive_credential_path(&canon) {
        return Err(format!("安全限制：禁止授权读取或上传敏感凭据路径（{trimmed}）"));
    }
    let meta = std::fs::metadata(&canon)
        .map_err(|e| format!("无法读取 allow_paths 文件元数据（{trimmed}）：{e}"))?;
    if !meta.is_file() {
        return Err(format!("allow_paths 仅支持普通文件，不支持目录或特殊文件：{trimmed}"));
    }
    if meta.len() > MAX_ALLOW_FILE_BYTES {
        return Err(format!(
            "allow_paths 单文件大小超过 256MB 上限（{} bytes）：{trimmed}",
            meta.len()
        ));
    }
    Ok(canon)
}

fn stage_allow_paths_into_cwd(session_cwd: &Path, raw_paths: &[String]) -> Result<Vec<PathBuf>, String> {
    if raw_paths.is_empty() {
        return Ok(Vec::new());
    }
    if raw_paths.len() > MAX_ALLOW_PATHS_PER_CALL {
        return Err(format!(
            "allow_paths 单次最多支持 {MAX_ALLOW_PATHS_PER_CALL} 个文件，当前传入 {} 个",
            raw_paths.len()
        ));
    }
    let canon_cwd = dunce::canonicalize(session_cwd).unwrap_or_else(|_| session_cwd.to_path_buf());
    let stage_dir = canon_cwd.join(MCP_STAGE_UPLOADS_DIR);
    let mut staged = Vec::with_capacity(raw_paths.len());
    for (idx, raw) in raw_paths.iter().enumerate() {
        let src = validate_mcp_allow_file(raw)?;
        if src.starts_with(&canon_cwd) {
            staged.push(src);
            continue;
        }
        std::fs::create_dir_all(&stage_dir)
            .map_err(|e| format!("无法创建受控上传暂存目录（{}）：{e}", stage_dir.display()))?;
        let file_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("upload.bin");
        let mut dest = stage_dir.join(file_name);
        if dest.exists() {
            let same_len = std::fs::metadata(&dest)
                .ok()
                .zip(std::fs::metadata(&src).ok())
                .is_some_and(|(a, b)| a.len() == b.len());
            if !same_len {
                let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("upload");
                let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
                let alt_name = if ext.is_empty() {
                    format!("{stem}-{idx}")
                } else {
                    format!("{stem}-{idx}.{ext}")
                };
                dest = stage_dir.join(alt_name);
            }
        }
        if !dest.exists()
            && std::fs::hard_link(&src, &dest).is_err()
        {
            std::fs::copy(&src, &dest)
                .map_err(|e| format!("无法暂存授权文件（{} -> {}）：{e}", src.display(), dest.display()))?;
        }
        staged.push(dest);
    }
    Ok(staged)
}

fn parse_allow_paths_arg(arguments: &Value) -> Result<Vec<String>, String> {
    let Some(val) = arguments.get("allow_paths") else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = val.as_array() else {
        return Err("allow_paths 必须是字符串数组".into());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("allow_paths 数组元素必须是文件路径字符串".into());
        };
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn cleanup_session_ephemeral_files(config_dir: &Path, thread_id: &str, session_cwd: Option<&Path>) {
    if let Some(cwd) = session_cwd {
        let stage_dir = cwd.join(MCP_STAGE_UPLOADS_DIR);
        if stage_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&stage_dir);
        }
    }
    for sub in [
        config_dir.join("tool-results").join(thread_id),
        config_dir.join("runtime").join("tool-results").join(thread_id),
    ] {
        if sub.is_dir() {
            let _ = std::fs::remove_dir_all(&sub);
        }
    }
}

/// The Tauri setup hook and synchronous commands need not be running on Tokio.
/// Register with the same long-lived I/O driver that serves this socket, not the
/// caller's (possibly absent or short-lived) runtime. Never block the GUI thread.
fn register_mcp_listener(socket: std::net::TcpListener) -> std::io::Result<TcpListener> {
    let runtime = tauri::async_runtime::handle();
    let _entered = runtime.inner().enter();
    TcpListener::from_std(socket)
}

pub struct AutomationMcpManager {
    app: AppHandle,
    config_dir: PathBuf,
    runtime: Mutex<RuntimeState>,
    internal: Mutex<InternalRuntimeState>,
    sessions: Mutex<HashMap<String, AutomationSessionTrack>>,
    in_flight: Mutex<InFlightRequestTracker>,
}

impl AutomationMcpManager {
    pub fn new(app: AppHandle, config_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            app,
            config_dir,
            runtime: Mutex::new(RuntimeState::default()),
            internal: Mutex::new(InternalRuntimeState::default()),
            sessions: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(InFlightRequestTracker::default()),
        })
    }

    /// 清理超过空闲 TTL 的非运行会话，释放浏览器标签绑定、暂存目录与超额历史线程。
    pub fn sweep_idle_sessions(&self, ttl: Duration) -> usize {
        let lyra = self.app.state::<AppState>().lyra.clone();
        let expired = {
            let mut map = self.sessions.lock().unwrap();
            let ids = find_idle_session_ids(&map, ttl, |tid| lyra.is_running(tid));
            for id in &ids {
                map.remove(id);
            }
            ids
        };
        for tid in &expired {
            self.cleanup_session_artifacts(tid, false);
        }
        self.prune_excess_mcp_threads();
        expired.len()
    }

    fn cleanup_session_artifacts(&self, thread_id: &str, remove_profile_and_scratch: bool) {
        let state = self.app.state::<AppState>();
        crate::browser::release_thread(&self.app, thread_id);
        state.lyra.forget_session_of_thread(thread_id);
        self.in_flight.lock().unwrap().clear_thread_cancelled(thread_id);
        let thread_cwd = state
            .store
            .lock()
            .unwrap()
            .get(thread_id)
            .map(|t| PathBuf::from(&t.cwd));
        cleanup_session_ephemeral_files(&self.config_dir, thread_id, thread_cwd.as_deref());
        if remove_profile_and_scratch {
            remove_persisted_tool_profile(&self.config_dir, thread_id);
        }
    }

    fn prune_excess_mcp_threads(&self) {
        let state = self.app.state::<AppState>();
        let active_ids: HashSet<String> = self
            .sessions
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let mut removed_threads = Vec::new();
        {
            let mut store = state.store.lock().unwrap();
            let inactive_mcp_indices: Vec<usize> = store
                .threads
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    t.automation_scope.is_some()
                        && !active_ids.contains(&t.id)
                        && !state.lyra.is_running(&t.id)
                })
                .map(|(idx, _)| idx)
                .collect();
            if inactive_mcp_indices.len() <= MAX_RETAINED_MCP_THREADS {
                return;
            }
            let drop_count = inactive_mcp_indices.len() - MAX_RETAINED_MCP_THREADS;
            let drop_set: HashSet<usize> = inactive_mcp_indices.into_iter().take(drop_count).collect();
            let mut idx = 0usize;
            store.threads.retain(|t| {
                let drop_this = drop_set.contains(&idx);
                idx += 1;
                if drop_this {
                    removed_threads.push(t.clone());
                    false
                } else {
                    true
                }
            });
            if !removed_threads.is_empty() {
                let trash = state.thread_trash.lock().unwrap();
                store.cleanup_unused_scratch_dirs(&removed_threads, &trash);
                drop(trash);
                store.save();
            }
        }
        if !removed_threads.is_empty() {
            for t in &removed_threads {
                remove_persisted_tool_profile(&self.config_dir, &t.id);
                cleanup_session_ephemeral_files(&self.config_dir, &t.id, Some(Path::new(&t.cwd)));
            }
            let _ = self.app.emit(EV_THREADS, json!({}));
        }
    }

    pub fn sync_from_settings(self: &Arc<Self>, settings: &Settings) {
        if crate::server::is_headless() {
            return;
        }
        let want_enabled = settings.automation_mcp_enabled;
        let want_port = settings.automation_mcp_port;
        let want_token = settings.automation_mcp_token.trim().to_string();

        let (needs_restart, was_running) = {
            let guard = self.runtime.lock().unwrap();
            let running = guard.shutdown_tx.is_some();
            if !want_enabled {
                (false, running)
            } else {
                let same = running
                    && guard.enabled
                    && guard.configured_port == want_port
                    && guard.token == want_token;
                (!same, running)
            }
        };

        if !want_enabled {
            if was_running || !self.runtime.lock().unwrap().url.is_empty() {
                self.shutdown_external();
            } else {
                let mut guard = self.runtime.lock().unwrap();
                guard.enabled = false;
                guard.configured_port = want_port;
                guard.token = want_token;
                guard.error = None;
            }
            return;
        }

        if !needs_restart {
            return;
        }

        self.shutdown_external();
        if want_token.is_empty() {
            let mut guard = self.runtime.lock().unwrap();
            guard.enabled = true;
            guard.configured_port = want_port;
            guard.error = Some("缺少 MCP 鉴权 Token，请点击「重置 Token」后保存".into());
            return;
        }

        let this = self.clone();
        let (tx, rx) = oneshot::channel::<()>();
        let addr = format!("127.0.0.1:{want_port}");
        let listener = match std::net::TcpListener::bind(&addr) {
            Ok(l) => {
                if let Err(err) = l.set_nonblocking(true) {
                    let mut guard = self.runtime.lock().unwrap();
                    guard.enabled = true;
                    guard.configured_port = want_port;
                    guard.token = want_token;
                    guard.error = Some(format!("设置本地 MCP 服务非阻塞失败：{err}"));
                    return;
                }
                match register_mcp_listener(l) {
                    Ok(listener) => listener,
                    Err(err) => {
                        let mut guard = self.runtime.lock().unwrap();
                        guard.enabled = true;
                        guard.configured_port = want_port;
                        guard.token = want_token;
                        guard.error = Some(format!("初始化本地 MCP 监听失败：{err}"));
                        return;
                    }
                }
            }
            Err(err) => {
                let mut guard = self.runtime.lock().unwrap();
                guard.enabled = true;
                guard.configured_port = want_port;
                guard.token = want_token;
                guard.error = Some(format!("绑定 127.0.0.1:{want_port} 失败：{err}"));
                return;
            }
        };

        let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(want_port);
        let url = format!("http://127.0.0.1:{bound_port}/mcp");
        let discovery = AutomationMcpDiscovery {
            url: url.clone(),
            port: bound_port,
            token: want_token.clone(),
            pid: std::process::id(),
        };
        if let Err(err) = write_discovery_file(&self.config_dir, &discovery) {
            eprintln!("[automation-mcp] 写入服务发现文件失败：{err}");
        }

        let token_for_task = want_token.clone();
        let task = tauri::async_runtime::spawn(async move {
            run_http_server(listener, this, token_for_task, rx, false).await;
        });

        let mut guard = self.runtime.lock().unwrap();
        guard.enabled = true;
        guard.configured_port = want_port;
        guard.bound_port = bound_port;
        guard.url = url;
        guard.token = want_token;
        guard.error = None;
        guard.shutdown_tx = Some(tx);
        guard.task = Some(task);
    }

    fn shutdown_external(&self) {
        let (tx, task) = {
            let mut guard = self.runtime.lock().unwrap();
            guard.enabled = false;
            guard.bound_port = 0;
            guard.url.clear();
            guard.error = None;
            (guard.shutdown_tx.take(), guard.task.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        if let Some(task) = task {
            task.abort();
        }
        remove_discovery_file(&self.config_dir);
    }

    fn shutdown_internal(&self) {
        let (tx, task) = {
            let mut guard = self.internal.lock().unwrap();
            guard.bound_port = 0;
            guard.url.clear();
            guard.token.clear();
            (guard.shutdown_tx.take(), guard.task.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        if let Some(task) = task {
            task.abort();
        }
        remove_internal_discovery_file(&self.config_dir);
    }

    pub fn shutdown(&self) {
        self.shutdown_external();
        self.shutdown_internal();
    }

    /// 确保内置 Antigravity（ACP 与终端 CLI）专用的回环自动化 MCP 端点常驻运行；
    /// 独立于用户可控的外部 MCP 开关，使用随机本地端口与随机会话令牌。
    pub fn ensure_internal_endpoint(self: &Arc<Self>) -> Result<AutomationMcpDiscovery, String> {
        if crate::server::is_headless() {
            return Err("无头服务模式不支持本地自动化 MCP".into());
        }
        let mut guard = self.internal.lock().unwrap();
        if guard.shutdown_tx.is_some() && !guard.url.is_empty() {
            return Ok(AutomationMcpDiscovery {
                url: guard.url.clone(),
                port: guard.bound_port,
                token: guard.token.clone(),
                pid: std::process::id(),
            });
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|err| format!("绑定本地内置 MCP 服务失败：{err}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("设置本地内置 MCP 服务非阻塞失败：{err}"))?;
        let listener = register_mcp_listener(listener)
            .map_err(|err| format!("初始化本地内置 MCP 监听失败：{err}"))?;

        let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        if bound_port == 0 {
            return Err("无法获取本地内置 MCP 监听端口".into());
        }
        let url = format!("http://127.0.0.1:{bound_port}/mcp");
        let token = uuid::Uuid::new_v4().to_string();
        let discovery = AutomationMcpDiscovery {
            url: url.clone(),
            port: bound_port,
            token: token.clone(),
            pid: std::process::id(),
        };
        if let Err(err) = write_discovery_to(&internal_discovery_path(&self.config_dir), &discovery) {
            eprintln!("[automation-mcp] 写入内置服务发现文件失败：{err}");
        }

        let (tx, rx) = oneshot::channel::<()>();
        let this = self.clone();
        let token_for_task = token.clone();
        let task = tauri::async_runtime::spawn(async move {
            run_http_server(listener, this, token_for_task, rx, true).await;
        });

        guard.bound_port = bound_port;
        guard.url = url;
        guard.token = token;
        guard.shutdown_tx = Some(tx);
        guard.task = Some(task);
        Ok(discovery)
    }

    pub fn status(&self, settings: &Settings) -> AutomationMcpStatus {
        let guard = self.runtime.lock().unwrap();
        let running = guard.shutdown_tx.is_some();
        let port = if running {
            guard.bound_port
        } else {
            settings.automation_mcp_port
        };
        let url = if running && !guard.url.is_empty() {
            guard.url.clone()
        } else {
            format!("http://127.0.0.1:{}/mcp", settings.automation_mcp_port)
        };
        let exe = std::env::current_exe()
            .map(|p| dunce::canonicalize(&p).unwrap_or(p))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "Nova.exe".into());
        AutomationMcpStatus {
            enabled: settings.automation_mcp_enabled,
            running,
            port,
            url,
            token: settings.automation_mcp_token.clone(),
            executable_path: exe,
            error: guard.error.clone(),
        }
    }

    async fn handle_tool_call(
        self: &Arc<Self>,
        tool: McpTool,
        arguments: &Value,
        headed_only: bool,
        orchestrator_context: Option<&str>,
        client_request_id: Option<&str>,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Value {
        match tool {
            McpTool::Automation => {
                self.sweep_idle_sessions(SESSION_IDLE_TTL);
                let action = arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("run");

                match action {
                    "run" => self.action_run(arguments, headed_only, client_request_id, progress_tx).await,
                    "status" => self.action_status(arguments),
                    "cancel" => self.action_cancel(arguments).await,
                    "close" => self.action_close(arguments).await,
                    other => tool_error_result(format!("不支持的 action：{other}（可选 run / status / cancel / close）")),
                }
            }
            McpTool::Delegate => {
                let action = arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("run");
                if action == "cancel"
                    && arguments
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_none_or(str::is_empty)
                {
                    if let Some(req_id) = arguments
                        .get("client_request_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        crate::orchestrator::cancel_mcp_delegate_request(&self.app, req_id).await;
                        return tool_json_result(
                            json!({
                                "status": "cancelled",
                                "summary": "已请求取消委派任务。",
                            }),
                            false,
                        );
                    }
                }
                match crate::orchestrator::handle_mcp_delegate_call(
                    &self.app,
                    arguments.clone(),
                    orchestrator_context.map(str::to_string),
                    client_request_id.map(str::to_string),
                    progress_tx,
                )
                .await
                {
                    Ok(payload) => tool_json_result(payload, false),
                    Err(err) => tool_error_result(err),
                }
            }
        }
    }

    async fn action_run(
        self: &Arc<Self>,
        arguments: &Value,
        headed_only: bool,
        client_request_id: Option<&str>,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Value {
        let intent = arguments
            .get("intent")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if intent.is_empty() {
            return tool_error_result("action=run 时必须提供非空的 intent".into());
        }

        let raw_scope = arguments
            .get("scope")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_profile = arguments
            .get("tool_profile")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let session_id_arg = arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let wait_sec = arguments
            .get("wait_sec")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_WAIT_SEC)
            .clamp(1, MAX_WAIT_SEC);
        let raw_cwd = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let validated_cwd = match raw_cwd {
            Some(c) => match validate_mcp_cwd(c) {
                Ok(p) => Some(p),
                Err(err) => return tool_error_result(err),
            },
            None => None,
        };
        let raw_allow_paths = match parse_allow_paths_arg(arguments) {
            Ok(v) => v,
            Err(err) => return tool_error_result(err),
        };
        for raw_file in &raw_allow_paths {
            if let Err(err) = validate_mcp_allow_file(raw_file) {
                return tool_error_result(err);
            }
        }

        // 先检查是否已预取消，命中时直接返回，绝不创建孤儿 `[MCP]` 线程。
        if let Some(req_id) = client_request_id.filter(|s| !s.is_empty()) {
            if self.in_flight.lock().unwrap().consume_pre_cancelled(req_id) {
                return tool_json_result(
                    json!({
                        "session_id": session_id_arg,
                        "scope": raw_scope.unwrap_or("both"),
                        "status": "cancelled",
                        "tool_steps": 0,
                        "recent_steps": [],
                        "summary": "自动化任务在启动前已被取消。",
                    }),
                    false,
                );
            }
        }

        let (thread_id, session_cwd, effective_scope, effective_profile, start_item_id, generation, signal_tx, mut signal_rx) =
            match session_id_arg {
                Some(existing_id) => {
                    match self.prepare_existing_session(
                        &existing_id,
                        raw_scope,
                        raw_profile,
                        validated_cwd.as_deref(),
                    ) {
                        Ok(v) => v,
                        Err(err) => return tool_error_result(err),
                    }
                }
                None => {
                    let scope = match normalize_scope(raw_scope.unwrap_or("both")) {
                        Ok(s) => s.to_string(),
                        Err(err) => return tool_error_result(err),
                    };
                    let profile = match normalize_tool_profile(raw_profile.unwrap_or("full")) {
                        Ok(p) => p.to_string(),
                        Err(err) => return tool_error_result(err),
                    };
                    match self.create_new_session(&intent, &scope, &profile, validated_cwd.as_deref()) {
                        Ok(v) => v,
                        Err(err) => return tool_error_result(err),
                    }
                }
            };

        let effective_intent = if raw_allow_paths.is_empty() {
            intent
        } else {
            match stage_allow_paths_into_cwd(&session_cwd, &raw_allow_paths) {
                Ok(staged_files) => {
                    let list = staged_files
                        .iter()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "{intent}\n\n[MCP 已授权本地文件（可直接用于 read 或 browser_act(op=\"upload\")）：{list}]"
                    )
                }
                Err(err) => {
                    signal_tx.send_replace(RunSignal {
                        generation,
                        running: false,
                    });
                    return tool_error_result(err);
                }
            }
        };

        if let Some(req_id) = client_request_id.filter(|s| !s.is_empty()) {
            let allowed = self.in_flight.lock().unwrap().register(req_id, &thread_id);
            if !allowed {
                signal_tx.send_replace(RunSignal { generation, running: false });
                return tool_json_result(
                    json!({
                        "session_id": thread_id,
                        "scope": effective_scope,
                        "status": "cancelled",
                        "tool_steps": 0,
                        "recent_steps": [],
                        "summary": "自动化任务在启动前已被取消。",
                    }),
                    false,
                );
            }
        } else {
            self.in_flight.lock().unwrap().clear_thread_cancelled(&thread_id);
        }

        if should_require_headed_browser(headed_only, &effective_scope) {
            crate::browser::require_headed(&self.app, &thread_id);
        }
        let lyra = self.app.state::<AppState>().lyra.clone();
        let manager_bg = self.clone();
        let tid_bg = thread_id.clone();
        let req_id_bg = client_request_id.map(str::to_string);
        let run_opts = crate::lyra::runtime::PromptRunOptions {
            tool_profile: Some(effective_profile.clone()),
            tool_scope: Some(effective_scope.clone()),
            max_tool_rounds: None,
            display_text: None,
            advisor_host_event:false,
        };
        tauri::async_runtime::spawn(async move {
            let cancelled_before_start = manager_bg
                .in_flight
                .lock()
                .unwrap()
                .is_thread_cancelled(&tid_bg);
            if !cancelled_before_start {
                lyra.run_prompt_with_options(tid_bg.clone(), effective_intent, Vec::new(), run_opts)
                    .await;
            }
            signal_tx.send_replace(RunSignal {
                generation,
                running: false,
            });
            if let Some(track) = manager_bg.sessions.lock().unwrap().get_mut(&tid_bg) {
                track.last_active = Instant::now();
            }
            if let Some(req_id) = req_id_bg {
                manager_bg
                    .in_flight
                    .lock()
                    .unwrap()
                    .unregister(&req_id, Some(&tid_bg));
            } else {
                manager_bg
                    .in_flight
                    .lock()
                    .unwrap()
                    .clear_thread_cancelled(&tid_bg);
            }
        });

        let wait_deadline = Duration::from_secs(wait_sec);
        let start_wait = Instant::now();
        let mut last_progress_sig: (usize, String) = (0, String::new());
        let mut last_heartbeat = Instant::now();
        loop {
            let sig = signal_rx.borrow_and_update().clone();
            if sig.generation >= generation && !sig.running {
                break;
            }
            let remaining = wait_deadline.saturating_sub(start_wait.elapsed());
            if remaining.is_zero() {
                break;
            }
            if let Some(tx) = &progress_tx {
                let step_wait = remaining.min(PROGRESS_POLL_INTERVAL);
                tokio::select! {
                    changed = signal_rx.changed() => {
                        if changed.is_err() { break; }
                    }
                    _ = tokio::time::sleep(step_wait) => {
                        let (steps, latest) = self.current_step_progress(&thread_id, start_item_id);
                        let next_sig = (steps, latest.clone());
                        if next_sig != last_progress_sig && steps > 0 {
                            last_progress_sig = next_sig;
                            last_heartbeat = Instant::now();
                            let msg = if latest.is_empty() {
                                format!("已完成 {steps} 步操作…")
                            } else {
                                format!("[{steps}步] {latest}")
                            };
                            let _ = tx.send(msg);
                        } else if last_heartbeat.elapsed() >= PROGRESS_HEARTBEAT_INTERVAL {
                            last_heartbeat = Instant::now();
                            let _ = tx.send(format!("Nova 正在执行自动化任务（已执行 {steps} 步）…"));
                        }
                    }
                }
            } else {
                match tokio::time::timeout(remaining, signal_rx.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) | Err(_) => break,
                }
            }
        }

        if let Some(track) = self.sessions.lock().unwrap().get_mut(&thread_id) {
            track.last_active = Instant::now();
        }
        self.collect_session_report(&thread_id, &effective_scope, start_item_id)
    }

    fn action_status(self: &Arc<Self>, arguments: &Value) -> Value {
        let Some(thread_id) = arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return tool_error_result("action=status 时必须提供 session_id".into());
        };
        let (scope, start_item_id) = match self.lookup_session(thread_id) {
            Ok(v) => v,
            Err(err) => return tool_error_result(err),
        };
        self.collect_session_report(thread_id, &scope, start_item_id)
    }

    async fn action_cancel(self: &Arc<Self>, arguments: &Value) -> Value {
        let session_id = arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let client_request_id = arguments
            .get("client_request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let thread_id = match (session_id, client_request_id) {
            (Some(sid), _) => sid,
            (None, Some(req_id)) => {
                let maybe_tid = self.in_flight.lock().unwrap().cancel(&req_id);
                match maybe_tid {
                    Some(tid) => tid,
                    None => {
                        return tool_json_result(
                            json!({
                                "status": "cancelled",
                                "summary": "已登记取消请求，将在任务启动前或就绪后立即中止。",
                            }),
                            false,
                        );
                    }
                }
            }
            (None, None) => {
                return tool_error_result("action=cancel 时必须提供 session_id（或 client_request_id）".into());
            }
        };
        if let Err(err) = self.lookup_session(&thread_id) {
            return tool_error_result(err);
        }
        self.in_flight
            .lock()
            .unwrap()
            .mark_thread_cancelled(&thread_id);
        let lyra = self.app.state::<AppState>().lyra.clone();
        lyra.cancel(&thread_id).await;
        tool_json_result(
            json!({
                "session_id": thread_id,
                "status": "cancelled",
                "summary": "已请求中断当前自动化任务。",
            }),
            false,
        )
    }

    async fn action_close(self: &Arc<Self>, arguments: &Value) -> Value {
        let Some(thread_id) = arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return tool_error_result("action=close 时必须提供 session_id".into());
        };
        if let Err(err) = self.lookup_session(thread_id) {
            return tool_error_result(err);
        }
        let lyra = self.app.state::<AppState>().lyra.clone();
        if lyra.is_running(thread_id) {
            lyra.cancel(thread_id).await;
        }
        self.sessions.lock().unwrap().remove(thread_id);
        self.cleanup_session_artifacts(thread_id, true);
        self.prune_excess_mcp_threads();
        tool_json_result(
            json!({
                "session_id": thread_id,
                "status": "closed",
                "summary": "已关闭自动化会话并释放浏览器标签绑定与暂存资源。",
            }),
            false,
        )
    }

    fn prepare_existing_session(
        &self,
        thread_id: &str,
        requested_scope: Option<&str>,
        requested_profile: Option<&str>,
        requested_cwd: Option<&Path>,
    ) -> Result<(String, PathBuf, String, String, u64, u64, watch::Sender<RunSignal>, watch::Receiver<RunSignal>), String> {
        let state = self.app.state::<AppState>();
        let requested_profile_norm = match requested_profile {
            Some(raw) => Some(normalize_tool_profile(raw)?.to_string()),
            None => None,
        };
        let persisted_profile = load_persisted_tool_profile(&self.config_dir, thread_id);
        let (stored_scope, session_cwd, last_item_id) = {
            let mut store = state.store.lock().unwrap();
            let thread = store
                .get_mut(thread_id)
                .ok_or_else(|| format!("自动化会话不存在：{thread_id}"))?;
            let scope = thread
                .automation_scope
                .clone()
                .ok_or("不能通过 MCP 接管普通用户会话，请省略 session_id 创建新的自动化会话")?;
            let mut changed = false;
            let effective = match requested_scope {
                Some(raw) => {
                    let norm = normalize_scope(raw)?;
                    if norm != scope {
                        thread.automation_scope = Some(norm.to_string());
                        changed = true;
                    }
                    norm.to_string()
                }
                None => scope,
            };
            if let Some(new_cwd) = requested_cwd {
                let new_cwd_str = new_cwd.to_string_lossy().into_owned();
                if thread.cwd != new_cwd_str {
                    thread.cwd = new_cwd_str;
                    changed = true;
                }
            }
            let cwd_path = PathBuf::from(&thread.cwd);
            if changed {
                store.save_thread(thread_id);
            }
            let max_id = store
                .get(thread_id)
                .and_then(|t| t.items.last().map(Item::id))
                .unwrap_or(0);
            (effective, cwd_path, max_id)
        };
        let (effective_profile, generation, signal_tx, signal_rx) = {
            let mut map = self.sessions.lock().unwrap();
            claim_existing_session_track(
                &mut map,
                thread_id,
                &stored_scope,
                requested_profile_norm.clone(),
                persisted_profile,
                last_item_id,
                state.lyra.is_running(thread_id),
            )?
        };
        if requested_profile_norm.is_some() {
            save_persisted_tool_profile(&self.config_dir, thread_id, &effective_profile);
        }
        Ok((thread_id.to_string(), session_cwd, stored_scope, effective_profile, last_item_id, generation, signal_tx, signal_rx))
    }

    fn create_new_session(
        &self,
        intent: &str,
        scope: &str,
        tool_profile: &str,
        requested_cwd: Option<&Path>,
    ) -> Result<(String, PathBuf, String, String, u64, u64, watch::Sender<RunSignal>, watch::Receiver<RunSignal>), String> {
        let state = self.app.state::<AppState>();
        let model = state
            .scene_models(Scene::Computer)
            .into_iter()
            .find(|(kind, _)| *kind == AgentKind::Lyra)
            .map(|(_, m)| m)
            .filter(|m| !m.trim().is_empty());

        let cwd = match requested_cwd {
            Some(p) => p.to_string_lossy().into_owned(),
            None => crate::remote::make_scratch_dir()?,
        };
        let session_cwd = PathBuf::from(&cwd);
        let mut thread = Thread::new(cwd, AgentKind::Lyra, model, Some("build".into()), None, false);
        thread.title = format!("[MCP] {}", summarize_title(intent));
        thread.title_locked = true;
        thread.automation_scope = Some(scope.to_string());
        let thread_id = thread.id.clone();

        {
            let mut store = state.store.lock().unwrap();
            store.threads.push(thread);
            store.save_thread(&thread_id);
        }
        let _ = self.app.emit(EV_THREADS, json!({}));

        let (signal_tx, signal_rx) = watch::channel(RunSignal {
            generation: 1,
            running: true,
        });
        self.sessions.lock().unwrap().insert(
            thread_id.clone(),
            AutomationSessionTrack {
                scope: scope.to_string(),
                tool_profile: tool_profile.to_string(),
                last_start_item_id: 0,
                last_active: Instant::now(),
                generation: 1,
                signal_tx: signal_tx.clone(),
            },
        );
        save_persisted_tool_profile(&self.config_dir, &thread_id, tool_profile);
        Ok((thread_id, session_cwd, scope.to_string(), tool_profile.to_string(), 0, 1, signal_tx, signal_rx))
    }

    fn lookup_session(&self, thread_id: &str) -> Result<(String, u64), String> {
        {
            let mut map = self.sessions.lock().unwrap();
            if let Some(s) = map.get_mut(thread_id) {
                s.last_active = Instant::now();
                return Ok((s.scope.clone(), s.last_start_item_id));
            }
        }
        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let thread = store
            .get(thread_id)
            .ok_or_else(|| format!("自动化会话不存在：{thread_id}"))?;
        let scope = thread
            .automation_scope
            .clone()
            .ok_or("该会话不是外部 MCP 自动化会话")?;
        Ok((scope, 0))
    }

    fn current_step_progress(&self, thread_id: &str, start_item_id: u64) -> (usize, String) {
        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let Some(thread) = store.get(thread_id) else {
            return (0, String::new());
        };
        let mut steps = 0usize;
        let mut latest = String::new();
        for item in thread.items.iter().filter(|i| i.id() > start_item_id) {
            if let Item::Tool { call, .. } = item {
                steps += 1;
                latest = format!("{} ({})", call.title, call.status);
            }
        }
        (steps, latest)
    }

    fn collect_session_report(
        &self,
        thread_id: &str,
        scope: &str,
        start_item_id: u64,
    ) -> Value {
        let state = self.app.state::<AppState>();
        let running = state.lyra.is_running(thread_id);
        let store = state.store.lock().unwrap();
        let Some(thread) = store.get(thread_id) else {
            return tool_error_result(format!("会话已不存在：{thread_id}"));
        };

        let mut last_assistant: Option<String> = None;
        let mut last_error: Option<String> = None;
        let mut turn_stop: Option<String> = None;
        let mut tool_steps = 0usize;

        for item in thread.items.iter().filter(|i| i.id() > start_item_id) {
            match item {
                Item::Assistant { text, .. } if !text.trim().is_empty() => {
                    last_assistant = Some(text.trim().to_string());
                }
                Item::System { text, level, .. } if level == "error" && !text.trim().is_empty() => {
                    last_error = Some(text.trim().to_string());
                }
                Item::Tool { .. } => {
                    tool_steps += 1;
                }
                Item::Turn { stop_reason, .. } => {
                    turn_stop = Some(stop_reason.clone());
                }
                _ => {}
            }
        }
        let telemetry = extract_session_telemetry(&thread.items, start_item_id);

        let build_payload = |status: &str, summary: String| -> Value {
            let mut payload = json!({
                "session_id": thread_id,
                "scope": scope,
                "status": status,
                "tool_steps": tool_steps,
                "recent_steps": telemetry.recent_steps,
                "summary": summary,
            });
            if let Some(url) = &telemetry.current_url {
                payload["current_url"] = json!(url);
            }
            if let Some(win) = &telemetry.active_window {
                payload["active_window"] = json!(win);
            }
            if let Some(shot) = &telemetry.latest_screenshot {
                payload["latest_screenshot"] = json!(shot);
            }
            payload
        };

        if running {
            let summary = last_assistant
                .unwrap_or_else(|| format!("任务正在执行中（已执行 {tool_steps} 步操作），可用同一 session_id 调 action=status 查询结果。"));
            return tool_json_result(build_payload("running", summary), false);
        }

        if turn_stop.as_deref() == Some("cancelled") {
            return tool_json_result(
                build_payload("cancelled", last_assistant.unwrap_or_else(|| "自动化任务已被取消。".into())),
                false,
            );
        }

        if turn_stop.as_deref() == Some("error") || last_error.is_some() {
            let msg = last_error
                .or(last_assistant)
                .unwrap_or_else(|| "自动化执行失败".into());
            return tool_json_result(build_payload("error", msg), true);
        }

        tool_json_result(
            build_payload("completed", last_assistant.unwrap_or_else(|| "自动化任务已结束（未返回额外文本）。".into())),
            false,
        )
    }
}

#[derive(Default, Debug)]
struct SessionTelemetry {
    recent_steps: Vec<Value>,
    current_url: Option<String>,
    active_window: Option<String>,
    latest_screenshot: Option<String>,
}

fn parse_tool_payload(call: &crate::threads::ToolCall) -> Option<Value> {
    if let Some(raw) = &call.raw_output {
        if raw.is_object() {
            if let Some(text) = raw
                .pointer("/content/0/text")
                .and_then(Value::as_str)
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if parsed.is_object() {
                        return Some(parsed);
                    }
                }
            }
            return Some(raw.clone());
        }
    }
    for item in &call.content {
        if let Some(text) = item.pointer("/content/text").and_then(Value::as_str) {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                if parsed.is_object() {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn extract_session_telemetry(items: &[Item], start_item_id: u64) -> SessionTelemetry {
    let mut telemetry = SessionTelemetry::default();
    let mut all_steps = Vec::new();
    for item in items.iter().filter(|i| i.id() > start_item_id) {
        let Item::Tool { call, .. } = item else { continue };
        all_steps.push(json!({
            "tool": call.title,
            "status": call.status,
        }));
        if let Some(parsed) = parse_tool_payload(call) {
            if let Some(url) = parsed.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                telemetry.current_url = Some(url.to_string());
            }
            if let Some(app_title) = parsed
                .get("activeWindow")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let app = parsed.pointer("/foreground/1").and_then(Value::as_str);
                    let title = parsed.pointer("/foreground/2").and_then(Value::as_str);
                    match (app, title) {
                        (Some(a), Some(t)) if !t.is_empty() => Some(format!("{a} - {t}")),
                        (Some(a), _) => Some(a.to_string()),
                        _ => parsed
                            .get("windowId")
                            .and_then(Value::as_u64)
                            .map(|id| format!("window#{id}")),
                    }
                })
            {
                telemetry.active_window = Some(app_title);
            }
            if let Some(path) = parsed
                .get("images")
                .and_then(Value::as_array)
                .and_then(|imgs| imgs.iter().rev().find_map(|img| img.get("path").and_then(Value::as_str)))
                .or_else(|| parsed.get("imagePath").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
            {
                telemetry.latest_screenshot = Some(path.to_string());
            }
        }
    }
    let keep_from = all_steps.len().saturating_sub(5);
    telemetry.recent_steps = all_steps.split_off(keep_from);
    telemetry
}

pub fn normalize_scope(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chrome" | "browser" => Ok("chrome"),
        "desktop" | "jianlai" => Ok("desktop"),
        "both" | "all" | "" => Ok("both"),
        other => Err(format!("不支持的 scope：{other}（可选 chrome / desktop / both）")),
    }
}

pub fn normalize_tool_profile(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "full" | "" => Ok("full"),
        "minimal" => Ok("minimal"),
        other => Err(format!("不支持的 tool_profile：{other}（可选 full / minimal）")),
    }
}

fn summarize_title(intent: &str) -> String {
    let single_line = intent.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in single_line.chars().enumerate() {
        if i >= 24 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "自动化会话".into()
    } else {
        out
    }
}

pub fn nova_automation_tool_definition() -> Value {
    json!({
        "name": AUTOMATION_TOOL_NAME,
        "description": "将浏览器（Chrome）或桌面（剑来）操作意图委托给 Nova 独立自动化会话执行，并返回最终结论；适合外部 Agent 通过自然语言意图驱动复杂界面交互，同时保持多轮会话上下文。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["run", "status", "cancel", "close"],
                    "default": "run",
                    "description": "操作类型：run=新建或延续会话执行意图（默认），status=查询运行中会话进度与结论，cancel=中止运行中的任务，close=结束并释放会话资源"
                },
                "intent": {
                    "type": "string",
                    "description": "自然语言任务意图、约束条件与验收标准（action=run 时必填）"
                },
                "scope": {
                    "type": "string",
                    "enum": ["chrome", "desktop", "both"],
                    "default": "both",
                    "description": "任务类型：chrome=浏览器，desktop=桌面，both=两者（默认）；默认 tool_profile=full 时与普通 Lyra 会话权限相同，不限制工具。"
                },
                "tool_profile": {
                    "type": "string",
                    "enum": ["full", "minimal"],
                    "default": "full",
                    "description": "可选工具集档位：full（默认，保留完整 Lyra 能力）或 minimal（按 scope 裁剪无关编码工具与规则，降低 token 开销）"
                },
                "session_id": {
                    "type": "string",
                    "description": "会话 ID：action=run 时省略则新建独立会话，传入则在同一会话内继续多轮操控；action=status/cancel/close 时必填"
                },
                "wait_sec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 600,
                    "default": 120,
                    "description": "本次调用最多等待的秒数（默认 120）；超时后会话仍在后台执行，可用同一 session_id 调 action=status 轮询"
                },
                "cwd": {
                    "type": "string",
                    "description": "可选：指定自动化会话的工作目录绝对路径（默认创建独立临时目录）；会话内的文件读取与浏览器零弹窗上传以此目录为基准"
                },
                "allow_paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "可选：显式授权给本会话读取或通过 browser_act(op=\"upload\") 零弹窗上传的本地文件绝对路径列表（单文件上限 256MB，禁止敏感凭据目录）"
                }
            }
        },
        "_meta": {
            "antigravity/alwaysLoad": true
        }
    })
}

pub fn nova_delegate_tool_definition() -> Value {
    json!({
        "name": DELEGATE_TOOL_NAME,
        "description": "【仅在当前 Nova 会话已开启「指挥会话」且收到 [会话内指挥协作者] 配置简报时才允许调用；未开启或收到 [会话内指挥模式已关闭] 时严禁调用或自由发挥，必须由当前会话独立完成】在当前会话内将子任务委派给已配置的协作者或 Nova 内的其他模型/已有会话（例如驱动 Lyra 下的 GPT/Codex/Claude 模型或直接驱动已有 Nova 会话）执行，并返回结构化结果便于继续推进或迭代；调用前必须严格遵守当前会话配置的阶段分工（stages 归属，可通过 action=\"get_config\" 或最新配置提示查看）：标注为主模型/当前会话亲自负责（owner=self）的阶段（如方案规划、调研设计或验收）必须由你自己亲自完成，严禁委派给目标模型代做；仅将归属目标（owner=target）的阶段连同你的明确方案与指令交给目标执行。支持读取当前会话指挥配置、列出可用模型与已有会话、多轮续聊、后台异步执行与自动完成回调（background=true）、查询进度（status）、读取完整回复（read）与显式中止（cancel）。单次 MCP 等待上限 120s（默认 60s），若返回 status=\"running\" 表示任务正在后台安全执行（不会被取消），可等待自动回调或调用 action=\"status\" 继续等待。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["get_config", "list_models", "list_sessions", "run", "status", "read", "cancel", "close"],
                    "default": "run",
                    "description": "操作类型：get_config=查看当前会话的指挥配置（目标协作者、强制阶段分工归属与活跃会话ID）；list_models=列出可用模型及已配置的协作者；list_sessions=列出可直接驱动的已有 Nova 会话；run=驱动配置的主目标、指定模型或已有会话执行任务（默认）；status=等待或查询执行中会话状态；read=读取被驱动会话近期回复；cancel=显式中止运行中的委派任务；close=结束追踪并释放委派句柄"
                },
                "worker": {
                    "type": "string",
                    "description": "目标别名。规划与验证模式按本轮职责指定 planner 或 verifier，由主模型实现，自动续聊，无需传 model 或 session_id。其他模式可省略以使用主目标。"
                },
                "agent_kind": {
                    "type": "string",
                    "enum": ["lyra", "antigravity"],
                    "description": "可选：目标后端（默认 lyra；未使用 worker 别名且未指定已有 session_id 时可显式指定）"
                },
                "model": {
                    "type": "string",
                    "description": "可选：目标模型 ID 或模糊关键词（如 local-codex/gpt-5.4 或 gpt-5.4）"
                },
                "reasoning_effort": {
                    "type": "string",
                    "description": "可选：推理强度/档位（如 low / medium / high / xhigh）"
                },
                "session_id": {
                    "type": "string",
                    "description": "可选：已有 Nova 会话 ID 或历史委派会话 ID；action=run 时传入可直接驱动该已有会话或在同一会话内继续多轮协作；action=status/read/cancel/close 时必填"
                },
                "new_session": {
                    "type": "boolean",
                    "default": false,
                    "description": "默认 false，自动续聊同一个目标会话保留上下文；规划器和验证器始终续聊，其他目标需要全新会话时才设为 true"
                },
                "cwd": {
                    "type": "string",
                    "description": "可选：新建委派会话的工作目录（默认继承当前会话目录或临时目录）"
                },
                "title": {
                    "type": "string",
                    "description": "可选：新建委派会话的展示标题"
                },
                "prompt": {
                    "type": "string",
                    "description": "要交给目标模型或已有会话执行的任务说明、主模型已确认的方案/约束与验收标准（action=run 时必填；严禁把归属主模型亲自负责的规划阶段直接甩给目标）"
                },
                "system_prompt": {
                    "type": "string",
                    "description": "可选：附加给目标工作模型的角色/系统指令"
                },
                "wait_sec": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 120,
                    "default": 60,
                    "description": "本次 MCP 调用最多等待的秒数（action=run 与 action=status 均默认 60，上限 120，确保始终安全低于客户端 180s 超时）；传 0 表示立即后台发起并返回 session_id 与 status=running。返回 status=running 表示任务正在后台安全执行（不会被取消），可等待完成回调或用同一 session_id 调 action=status(wait_sec=60) 继续等待"
                },
                "background": {
                    "type": "boolean",
                    "default": false,
                    "description": "可选（action=run）：设为 true 等价于 wait_sec=0 且 notify_on_complete=true——立即返回 session_id 与 status=running，任务在后台继续执行，完成后自动向当前指挥会话推送 [后台委派已完成] 回调通知；推荐用于长耗时编码/重构/测试任务"
                },
                "notify_on_complete": {
                    "type": "boolean",
                    "description": "可选（action=run）：后台任务达到终态且当前指挥会话空闲时，是否自动向当前指挥会话发送 [后台委派已完成] 回调通知（background=true 时默认 true，同步等待时默认 false；若已通过 status/read 拿到终态则自动去重跳过）"
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 500,
                    "maximum": 100000,
                    "default": 16000,
                    "description": "可选（action=read）：返回文本的最大字符数（默认 16000，范围 500–100000）"
                },
                "last_turns": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "default": 3,
                    "description": "可选（action=read）：返回最近 N 轮对话（默认 3，范围 1–20）"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
                    "description": "可选（action=list_sessions）：返回的最大会话数（默认 30，范围 1–100）"
                },
                "query": {
                    "type": "string",
                    "description": "可选（action=list_sessions）：按标题、目录或模型筛选已有会话的关键词"
                },
                "context_token": {
                    "type": "string",
                    "description": "可选：会话上下文令牌（如 thread:<id>；当环境未自动透传 NOVA_ORCHESTRATOR_CONTEXT 时用于显式绑定当前会话的指挥配置）"
                }
            }
        },
        "_meta": {
            "antigravity/alwaysLoad": true
        }
    })
}

fn mcp_tool_definitions(internal: bool) -> Vec<Value> {
    let mut auto_tool = nova_automation_tool_definition();
    if internal {
        auto_tool["description"] = json!(format!(
            "{} 浏览器操作仅支持已连接 Nova Chrome 扩展的有头浏览器，不回退到无头模式。",
            auto_tool["description"].as_str().unwrap_or_default()
        ));
    }
    vec![auto_tool, nova_delegate_tool_definition()]
}

fn normalize_automation_tool_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("mcp_nova-automation_")
        .or_else(|| trimmed.strip_prefix("mcp_nova_automation_"))
        .unwrap_or(trimmed)
}

fn resolve_mcp_tool(raw: &str) -> Option<McpTool> {
    match normalize_automation_tool_name(raw) {
        AUTOMATION_TOOL_NAME => Some(McpTool::Automation),
        DELEGATE_TOOL_NAME => Some(McpTool::Delegate),
        _ => None,
    }
}

/// Decides whether an MCP transport abort (`notifications/cancelled` or SSE disconnect)
/// should cancel the underlying background task:
/// - `nova_delegate`: NEVER cancel (detach-only so client 180s timeouts never destroy
///   running worker sessions; only explicit `action="cancel"` or UI cancel stops workers).
/// - `nova_automation`: only cancel when `action == "run"` (or omitted); NEVER cancel
///   when polling `action == "status"` / `"read"` / `"cancel"` / `"close"`.
fn should_cancel_on_transport_abort(tool: McpTool, arguments: &Value) -> bool {
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("run");
    matches!(tool, McpTool::Automation) && action == "run"
}

fn tool_json_result(payload: Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn tool_error_result(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

// ============================================================================
// 本地 Streamable HTTP Server (127.0.0.1:<port>/mcp)
// ============================================================================

async fn run_http_server(
    listener: TcpListener,
    manager: Arc<AutomationMcpManager>,
    token: String,
    mut shutdown_rx: oneshot::Receiver<()>,
    headed_only: bool,
) {
    let mut sweep_ticker = tokio::time::interval(IDLE_SWEEP_INTERVAL);
    sweep_ticker.tick().await;
    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            _ = sweep_ticker.tick() => {
                manager.sweep_idle_sessions(SESSION_IDLE_TTL);
            }
            accept_res = listener.accept() => {
                let Ok((stream, _peer)) = accept_res else {
                    break;
                };
                let manager = manager.clone();
                let token = token.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = handle_http_connection(stream, manager, token, headed_only).await;
                });
            }
        }
    }
}

async fn handle_http_connection(
    mut stream: TcpStream,
    manager: Arc<AutomationMcpManager>,
    token: String,
    headed_only: bool,
) -> Result<(), String> {
    let Some(req) = read_http_request(&mut stream).await? else {
        return Ok(());
    };
    let wants_sse = req
        .headers
        .get("accept")
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
    let client_req_id = req.headers.get(HEADER_CLIENT_REQUEST_ID).cloned();
    let orchestrator_ctx = req
        .headers
        .get(HEADER_ORCHESTRATOR_CONTEXT)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    if wants_sse && req.method == "POST" {
        if let Some(err_resp) = validate_http_access(&req, &token) {
            return write_http_response(&mut stream, &err_resp).await;
        }
        if let Ok(msg) = serde_json::from_slice::<Value>(&req.body) {
            let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
            let req_id = msg.get("id").filter(|v| !v.is_null()).cloned();
            if method == "tools/call" && req_id.is_some() {
                let req_id = req_id.unwrap();
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                let progress_token = params
                    .pointer("/_meta/progressToken")
                    .filter(|v| !v.is_null())
                    .cloned();
                let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let Some(resolved_tool) = resolve_mcp_tool(tool_name) else {
                    let resp = json_rpc_http_response(
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": tool_error_result(format!("未知工具：{tool_name}"))
                        }),
                        vec![],
                    );
                    return write_http_response(&mut stream, &resp).await;
                };
                let on_disconnect: Option<Arc<dyn Fn() + Send + Sync>> =
                    if should_cancel_on_transport_abort(resolved_tool, &arguments) {
                        let cancel_manager = manager.clone();
                        let cancel_req_id = client_req_id.clone();
                        let cancel_sid = arguments
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        Some(Arc::new(move || {
                            let mgr = cancel_manager.clone();
                            let mut args = json!({ "action": "cancel" });
                            if let Some(sid) = &cancel_sid {
                                args["session_id"] = json!(sid);
                            } else if let Some(req_id) = &cancel_req_id {
                                args["client_request_id"] = json!(req_id);
                            } else {
                                return;
                            }
                            tauri::async_runtime::spawn(async move {
                                let _ = mgr.action_cancel(&args).await;
                            });
                        }))
                    } else {
                        None
                    };
                return stream_tool_call_sse_with_disconnect(
                    &mut stream,
                    req_id,
                    progress_token,
                    on_disconnect,
                    |progress_tx| {
                        let manager = manager.clone();
                        let client_req_id = client_req_id.clone();
                        let orchestrator_ctx = orchestrator_ctx.clone();
                        Box::pin(async move {
                            manager
                                .handle_tool_call(
                                    resolved_tool,
                                    &arguments,
                                    headed_only,
                                    orchestrator_ctx.as_deref(),
                                    client_req_id.as_deref(),
                                    Some(progress_tx),
                                )
                                .await
                        })
                    },
                )
                .await;
            }
        }
    }

    let non_sse_cancel = extract_non_sse_run_cancel_args(&req, client_req_id.as_deref());
    if let Some(cancel_args) = non_sse_cancel {
        let mgr_for_call = manager.clone();
        let req_id_for_call = client_req_id.clone();
        let orch_ctx_for_call = orchestrator_ctx.clone();
        let mut dispatch_fut =
            std::pin::pin!(dispatch_http_request(req, &token, headed_only, move |tool, arguments| {
                let manager = mgr_for_call.clone();
                let client_req_id = req_id_for_call.clone();
                let orchestrator_ctx = orch_ctx_for_call.clone();
                Box::pin(async move {
                    manager
                        .handle_tool_call(
                            tool,
                            &arguments,
                            headed_only,
                            orchestrator_ctx.as_deref(),
                            client_req_id.as_deref(),
                            None,
                        )
                        .await
                })
            }));
        let resp = tokio::select! {
            r = &mut dispatch_fut => r,
            _ = wait_tcp_peer_disconnect(&stream) => {
                let mgr = manager.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = mgr.action_cancel(&cancel_args).await;
                });
                return Err("HTTP 客户端已断开，已触发自动化任务取消".into());
            }
        };
        return write_http_response(&mut stream, &resp).await;
    }

    let resp = dispatch_http_request(req, &token, headed_only, move |tool, arguments| {
        let manager = manager.clone();
        let client_req_id = client_req_id.clone();
        let orchestrator_ctx = orchestrator_ctx.clone();
        Box::pin(async move {
            manager
                .handle_tool_call(
                    tool,
                    &arguments,
                    headed_only,
                    orchestrator_ctx.as_deref(),
                    client_req_id.as_deref(),
                    None,
                )
                .await
        })
    })
    .await;
    write_http_response(&mut stream, &resp).await
}

fn extract_non_sse_run_cancel_args(
    req: &ParsedHttpRequest,
    client_req_id: Option<&str>,
) -> Option<Value> {
    if req.method != "POST" {
        return None;
    }
    let msg: Value = serde_json::from_slice(&req.body).ok()?;
    if msg.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let params = msg.get("params")?;
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let resolved_tool = resolve_mcp_tool(tool_name)?;
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    if !should_cancel_on_transport_abort(resolved_tool, arguments) {
        return None;
    }
    if let Some(sid) = arguments
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(json!({ "action": "cancel", "session_id": sid }));
    }
    if let Some(req_id) = client_req_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(json!({ "action": "cancel", "client_request_id": req_id }));
    }
    None
}

async fn wait_tcp_peer_disconnect(stream: &TcpStream) {
    let mut probe = [0u8; 1];
    loop {
        if stream.readable().await.is_err() {
            return;
        }
        match stream.try_read(&mut probe) {
            Ok(0) => return,
            Ok(_) => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return,
        }
    }
}

async fn write_sse_frame(stream: &mut TcpStream, payload: &Value) -> Result<(), String> {
    let data = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let frame = format!("event: message\ndata: {data}\n\n");
    stream.write_all(frame.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

async fn write_sse_comment(stream: &mut TcpStream, comment: &str) -> Result<(), String> {
    let clean = comment.replace(['\r', '\n'], " ");
    let frame = format!(": {clean}\n\n");
    stream.write_all(frame.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

#[cfg(test)]
async fn stream_tool_call_sse<F>(
    stream: &mut TcpStream,
    req_id: Value,
    progress_token: Option<Value>,
    run_call: F,
) -> Result<(), String>
where
    F: FnOnce(
        mpsc::UnboundedSender<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>>,
{
    stream_tool_call_sse_with_disconnect(stream, req_id, progress_token, None, run_call).await
}

async fn stream_tool_call_sse_with_disconnect<F>(
    stream: &mut TcpStream,
    req_id: Value,
    progress_token: Option<Value>,
    on_disconnect: Option<Arc<dyn Fn() + Send + Sync>>,
    run_call: F,
) -> Result<(), String>
where
    F: FnOnce(
        mpsc::UnboundedSender<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>>,
{
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())?;

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut call_fut = std::pin::pin!(run_call(tx));
    let mut step = 0u64;
    let result = loop {
        tokio::select! {
            res = &mut call_fut => break res,
            _ = wait_tcp_peer_disconnect(stream) => {
                if let Some(cb) = &on_disconnect {
                    cb();
                    return Err("SSE 客户端已断开，已触发任务取消：peer EOF".into());
                }
                return Err("SSE 客户端已断开（后台任务继续运行）：peer EOF".into());
            }
            maybe_msg = rx.recv() => {
                if let Some(message) = maybe_msg {
                    // MCP 2025-03-26: only emit `notifications/progress` when the client supplied
                    // `_meta.progressToken`; otherwise emit an SSE comment keepalive frame.
                    let write_res = if let Some(pt) = &progress_token {
                        step += 1;
                        write_sse_frame(stream, &json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/progress",
                            "params": {
                                "progressToken": pt,
                                "progress": step,
                                "message": message,
                            },
                        })).await
                    } else {
                        write_sse_comment(stream, &message).await
                    };
                    if let Err(err) = write_res {
                        if let Some(cb) = &on_disconnect {
                            cb();
                            return Err(format!("SSE 客户端已断开，已触发任务取消：{err}"));
                        }
                        return Err(format!("SSE 客户端已断开（后台任务继续运行）：{err}"));
                    }
                }
            }
        }
    };
    if let Err(err) = write_sse_frame(
        stream,
        &json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": result,
        }),
    )
    .await
    {
        if let Some(cb) = &on_disconnect {
            cb();
        }
        return Err(err);
    }
    Ok(())
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct HttpResponseSpec {
    status: u16,
    reason: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
    content_type: &'static str,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<ParsedHttpRequest>, String> {
    let mut buf = Vec::with_capacity(2048);
    let mut header_end = None;
    let mut chunk = [0u8; 2048];
    while header_end.is_none() {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| "读取 HTTP 请求头超时".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err("不完整的 HTTP 请求".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            let _ = write_http_response(
                stream,
                &HttpResponseSpec {
                    status: 431,
                    reason: "Request Header Fields Too Large",
                    extra_headers: vec![],
                    body: b"Header too large".to_vec(),
                    content_type: "text/plain; charset=utf-8",
                },
            )
            .await;
            return Ok(None);
        }
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
        }
    }

    let header_end = header_end.unwrap();
    let header_text = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let raw_target = parts.next().unwrap_or_default();
    let path = raw_target.split('?').next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let mut body = buf[header_end..].to_vec();
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    if is_chunked {
        body = read_chunked_body(stream, body).await?;
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        if len > MAX_HTTP_BODY_BYTES {
            let _ = write_http_response(
                stream,
                &HttpResponseSpec {
                    status: 413,
                    reason: "Payload Too Large",
                    extra_headers: vec![],
                    body: b"Payload too large".to_vec(),
                    content_type: "text/plain; charset=utf-8",
                },
            )
            .await;
            return Ok(None);
        }
        while body.len() < len {
            let need = (len - body.len()).min(8192);
            let mut tmp = vec![0u8; need];
            let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut tmp))
                .await
                .map_err(|_| "读取 HTTP 请求体超时".to_string())?
                .map_err(|e| e.to_string())?;
            if n == 0 {
                let _ = write_http_response(
                    stream,
                    &HttpResponseSpec {
                        status: 400,
                        reason: "Bad Request",
                        extra_headers: vec![],
                        body: b"Incomplete HTTP request body".to_vec(),
                        content_type: "text/plain; charset=utf-8",
                    },
                )
                .await;
                return Err("HTTP 请求体提前结束（与 Content-Length 不符）".into());
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
    }

    Ok(Some(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

async fn read_chunked_body(stream: &mut TcpStream, mut buffered: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    loop {
        let crlf = loop {
            if let Some(pos) = buffered.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            let mut tmp = [0u8; 2048];
            let n = tokio::time::timeout(CHUNK_READ_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| "读取 chunked 请求体超时".to_string())?
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("chunked 请求体提前结束".into());
            }
            buffered.extend_from_slice(&tmp[..n]);
            if buffered.len() > MAX_HTTP_BODY_BYTES {
                return Err("chunked 请求体过大".into());
            }
        };
        let size_line = String::from_utf8_lossy(&buffered[..crlf]).to_string();
        buffered.drain(..crlf + 2);
        let size_hex = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| "无效的 chunk 长度".to_string())?;
        if size == 0 {
            return Ok(decoded);
        }
        if decoded.len().saturating_add(size) > MAX_HTTP_BODY_BYTES {
            return Err("请求体超过大小限制".into());
        }
        while buffered.len() < size + 2 {
            let mut tmp = [0u8; 4096];
            let n = tokio::time::timeout(CHUNK_READ_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| "读取 chunked 请求数据超时".to_string())?
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("chunked 数据提前结束".into());
            }
            buffered.extend_from_slice(&tmp[..n]);
        }
        decoded.extend_from_slice(&buffered[..size]);
        buffered.drain(..size + 2);
    }
}

fn validate_http_access(req: &ParsedHttpRequest, expected_token: &str) -> Option<HttpResponseSpec> {
    if let Some(host) = req.headers.get("host") {
        if !is_loopback_host(host) {
            return Some(HttpResponseSpec {
                status: 403,
                reason: "Forbidden",
                extra_headers: vec![],
                body: b"Forbidden host".to_vec(),
                content_type: "text/plain; charset=utf-8",
            });
        }
    }
    if let Some(origin) = req.headers.get("origin") {
        if !is_loopback_origin(origin) {
            return Some(HttpResponseSpec {
                status: 403,
                reason: "Forbidden",
                extra_headers: vec![],
                body: b"Forbidden origin".to_vec(),
                content_type: "text/plain; charset=utf-8",
            });
        }
    }
    if req.path != "/mcp" && req.path != "/mcp/" {
        return Some(HttpResponseSpec {
            status: 404,
            reason: "Not Found",
            extra_headers: vec![],
            body: b"Not Found".to_vec(),
            content_type: "text/plain; charset=utf-8",
        });
    }
    let provided_token = req
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .unwrap_or("");
    if expected_token.is_empty()
        || !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes())
    {
        return Some(HttpResponseSpec {
            status: 401,
            reason: "Unauthorized",
            extra_headers: vec![("WWW-Authenticate".into(), "Bearer".into())],
            body: b"Unauthorized".to_vec(),
            content_type: "text/plain; charset=utf-8",
        });
    }
    None
}

fn is_loopback_host(host_header: &str) -> bool {
    let trimmed = host_header.trim();
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn is_loopback_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or("");
    let authority = rest.split('/').next().unwrap_or("");
    !authority.is_empty() && is_loopback_host(authority)
}

async fn dispatch_http_request<F>(
    req: ParsedHttpRequest,
    expected_token: &str,
    internal: bool,
    on_tool_call: F,
) -> HttpResponseSpec
where
    F: FnOnce(McpTool, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>>,
{
    if let Some(host) = req.headers.get("host") {
        if !is_loopback_host(host) {
            return HttpResponseSpec {
                status: 403,
                reason: "Forbidden",
                extra_headers: vec![],
                body: b"Forbidden host".to_vec(),
                content_type: "text/plain; charset=utf-8",
            };
        }
    }
    if let Some(origin) = req.headers.get("origin") {
        if !is_loopback_origin(origin) {
            return HttpResponseSpec {
                status: 403,
                reason: "Forbidden",
                extra_headers: vec![],
                body: b"Forbidden origin".to_vec(),
                content_type: "text/plain; charset=utf-8",
            };
        }
    }
    if req.method == "OPTIONS" {
        return HttpResponseSpec {
            status: 204,
            reason: "No Content",
            extra_headers: vec![
                ("Access-Control-Allow-Origin".into(), "*".into()),
                ("Access-Control-Allow-Methods".into(), "POST, DELETE, OPTIONS".into()),
                ("Access-Control-Allow-Headers".into(), "Content-Type, Authorization, Mcp-Session-Id, X-Nova-Request-Id, X-Nova-Orchestrator-Context".into()),
            ],
            body: Vec::new(),
            content_type: "text/plain; charset=utf-8",
        };
    }
    if req.path != "/mcp" && req.path != "/mcp/" {
        return HttpResponseSpec {
            status: 404,
            reason: "Not Found",
            extra_headers: vec![],
            body: b"Not Found".to_vec(),
            content_type: "text/plain; charset=utf-8",
        };
    }

    let provided_token = req
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .unwrap_or("");
    if expected_token.is_empty()
        || !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes())
    {
        return HttpResponseSpec {
            status: 401,
            reason: "Unauthorized",
            extra_headers: vec![("WWW-Authenticate".into(), "Bearer".into())],
            body: b"Unauthorized".to_vec(),
            content_type: "text/plain; charset=utf-8",
        };
    }

    if req.method == "DELETE" {
        return HttpResponseSpec {
            status: 204,
            reason: "No Content",
            extra_headers: vec![],
            body: Vec::new(),
            content_type: "text/plain; charset=utf-8",
        };
    }
    if req.method != "POST" {
        return HttpResponseSpec {
            status: 405,
            reason: "Method Not Allowed",
            extra_headers: vec![("Allow".into(), "POST, DELETE, OPTIONS".into())],
            body: b"Method Not Allowed".to_vec(),
            content_type: "text/plain; charset=utf-8",
        };
    }

    let msg: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => {
            return json_rpc_http_response(
                json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                }),
                vec![],
            );
        }
    };

    let id = msg.get("id").filter(|v| !v.is_null()).cloned();
    if id.is_none() {
        return HttpResponseSpec {
            status: 202,
            reason: "Accepted",
            extra_headers: vec![],
            body: Vec::new(),
            content_type: "application/json",
        };
    }
    let req_id = id.unwrap();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("2025-03-26");
            let session_header = req
                .headers
                .get("mcp-session-id")
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            json_rpc_http_response(
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": protocol_version,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": SERVER_NAME,
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                }),
                vec![("Mcp-Session-Id".into(), session_header)],
            )
        }
        "ping" => json_rpc_http_response(
            json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            vec![],
        ),
        "tools/list" => json_rpc_http_response(
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": mcp_tool_definitions(internal)
                }
            }),
            vec![],
        ),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let Some(resolved_tool) = resolve_mcp_tool(tool_name) else {
                return json_rpc_http_response(
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": tool_error_result(format!("未知工具：{tool_name}"))
                    }),
                    vec![],
                );
            };
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let result = on_tool_call(resolved_tool, arguments).await;
            json_rpc_http_response(
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result
                }),
                vec![],
            )
        }
        other => json_rpc_http_response(
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            }),
            vec![],
        ),
    }
}

fn json_rpc_http_response(body: Value, extra_headers: Vec<(String, String)>) -> HttpResponseSpec {
    HttpResponseSpec {
        status: 200,
        reason: "OK",
        extra_headers,
        body: serde_json::to_vec(&body).unwrap_or_default(),
        content_type: "application/json; charset=utf-8",
    }
}

async fn write_http_response(stream: &mut TcpStream, resp: &HttpResponseSpec) -> Result<(), String> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.content_type,
        resp.body.len()
    );
    for (k, v) in &resp.extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    if !resp.body.is_empty() {
        stream
            .write_all(&resp.body)
            .await
            .map_err(|e| e.to_string())?;
    }
    stream.flush().await.map_err(|e| e.to_string())
}

// ============================================================================
// 服务发现文件读写 & Stdio 桥接子模式 (`Nova --mcp-automation`)
// ============================================================================

fn discovery_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DISCOVERY_FILE_NAME)
}

fn internal_discovery_path(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime").join(INTERNAL_DISCOVERY_FILE_NAME)
}

fn write_discovery_to(path: &Path, info: &AutomationMcpDiscovery) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let data = serde_json::to_vec_pretty(info).map_err(|e| e.to_string())?;
    std::fs::write(path, data).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn write_discovery_file(data_dir: &Path, info: &AutomationMcpDiscovery) -> Result<(), String> {
    write_discovery_to(&discovery_path(data_dir), info)
}

fn remove_discovery_file(data_dir: &Path) {
    let _ = std::fs::remove_file(discovery_path(data_dir));
}

fn remove_internal_discovery_file(data_dir: &Path) {
    let _ = std::fs::remove_file(internal_discovery_path(data_dir));
}

pub fn read_discovery_file(data_dir: &Path) -> Result<AutomationMcpDiscovery, String> {
    let path = discovery_path(data_dir);
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        "未检测到运行中的 Nova 外部 MCP 服务：请先启动 Nova 客户端，并在「设置 → 外部 MCP 自动化」中开启服务。".to_string()
    })?;
    serde_json::from_str::<AutomationMcpDiscovery>(&raw)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))
}

pub fn read_internal_discovery_file(data_dir: &Path) -> Result<AutomationMcpDiscovery, String> {
    let path = internal_discovery_path(data_dir);
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        "未检测到运行中的 Nova 自动化 MCP 服务，请确认 Nova 客户端正在运行。".to_string()
    })?;
    serde_json::from_str::<AutomationMcpDiscovery>(&raw)
        .map_err(|e| format!("读取 {} 失败：{e}", path.display()))
}

pub fn current_executable_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前 Nova 可执行文件路径：{e}"))?;
    Ok(dunce::canonicalize(&exe).unwrap_or(exe))
}

pub fn build_acp_mcp_server_spec(
    exe_path: &Path,
    data_dir: &Path,
    endpoint: &AutomationMcpDiscovery,
    orchestrator_context: Option<&str>,
) -> Value {
    let mut env = vec![
        json!({ "name": ENV_MCP_AUTOMATION_URL, "value": endpoint.url }),
        json!({ "name": ENV_MCP_AUTOMATION_TOKEN, "value": endpoint.token }),
    ];
    if let Some(ctx) = orchestrator_context.map(str::trim).filter(|s| !s.is_empty()) {
        env.push(json!({ "name": ORCHESTRATOR_CONTEXT_ENV, "value": ctx }));
    }
    json!({
        "name": SERVER_NAME,
        "command": exe_path.to_string_lossy().into_owned(),
        "args": [
            MCP_AUTOMATION_CLI_FLAG,
            "--internal",
            "--data-dir",
            data_dir.to_string_lossy().into_owned(),
        ],
        "env": env,
    })
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return std::fs::write(path, bytes).map_err(|e| e.to_string());
    };
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"),
        uuid::Uuid::new_v4().simple()
    ));
    if let Err(err) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Devin 的 local scope 独立于用户全局配置；stdio 桥自行读取内部服务发现文件。
pub(crate) fn sync_devin_local_mcp_config(cwd: &Path, exe: &Path, data_dir: &Path) -> Result<(), String> {
    use std::io::{ErrorKind, Write};
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().map_err(|_| "无法锁定 Devin MCP 配置")?;
    let dir = dunce::canonicalize(cwd).map_err(|e| e.to_string())?.join(".devin");
    match std::fs::create_dir(&dir) {
        Ok(()) => {},
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {},
        Err(e) => return Err(e.to_string()),
    }
    if dunce::canonicalize(&dir).map_err(|e| e.to_string())? != dir { return Err(".devin 目录已重定向".into()); }
    let path = dir.join("mcp_config.local.json");
    let mut root: Value = match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 4 * 1024 * 1024 && dunce::canonicalize(&path).ok().as_ref() == Some(&path) => {
            let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            serde_json::from_reader(file).map_err(|_| "已有 Devin MCP 配置不是有效 JSON，未修改")?
        }
        Err(e) if e.kind() == ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.to_string()),
        _ => return Err("Devin MCP 配置不是普通文件或超过大小限制".into()),
    };
    let servers = root.as_object_mut().ok_or("Devin MCP 配置不是对象")?.entry("mcpServers")
        .or_insert_with(|| json!({})).as_object_mut().ok_or("mcpServers 不是对象，未修改")?;
    let spec = json!({"command": exe, "transport": "stdio", "args": [MCP_AUTOMATION_CLI_FLAG, "--internal", "--data-dir", data_dir]});
    if let Some(existing) = servers.get(SERVER_NAME) {
        return if existing == &spec { Ok(()) } else { Err("已有同名 Devin MCP 配置，未覆盖".into()) };
    }
    servers.insert(SERVER_NAME.into(), spec);
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut tmp, &root).map_err(|e| e.to_string())?;
    tmp.write_all(b"\n").map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
#[test]
fn devin_local_mcp_merge_is_repeatable_and_preserves_user_config() {
    let work = tempfile::tempdir().unwrap();
    let sync = || sync_devin_local_mcp_config(work.path(), Path::new("Nova App"), Path::new("Nova Data"));
    let dir = work.path().join(".devin");
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("mcp_config.local.json");
    std::fs::write(&file, r#"{"mcpServers":{"custom":{}},"keep":true}"#).unwrap();
    sync().unwrap();
    sync().unwrap();
    let root: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(root["keep"], true);
    assert_eq!(root["mcpServers"]["custom"], json!({}));
    assert_eq!(root["mcpServers"][SERVER_NAME], json!({"transport":"stdio", "command":"Nova App", "args":["--mcp-automation","--internal","--data-dir","Nova Data"]}));
    for invalid in ["{", r#"{"mcpServers":{"nova-automation":{"disabled":true}}}"#] {
        std::fs::write(&file, invalid).unwrap();
        assert!(sync().is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), invalid);
    }
}

/// 将 `nova-automation` 合并写入隔离账号目录下的 `~/.gemini/config/mcp_config.json`，
/// 保留用户已配置的其他 MCP 服务器条目；不将鉴权令牌明文落盘到配置文件。
pub fn sync_agy_profile_mcp_config(
    profile_home: &Path,
    exe_path: &Path,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    let config_path = profile_home.join(".gemini").join("config").join("mcp_config.json");
    let mut root = match std::fs::read_to_string(&config_path) {
        Ok(raw) if !raw.trim().is_empty() => serde_json::from_str::<Value>(&raw)
            .ok()
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({})),
        _ => json!({}),
    };
    let root_obj = root.as_object_mut().expect("root is JSON object");
    if !root_obj.get("mcpServers").is_some_and(Value::is_object) {
        root_obj.insert("mcpServers".into(), json!({}));
    }
    let servers = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .expect("mcpServers is JSON object");
    servers.insert(
        SERVER_NAME.to_string(),
        json!({
            "command": exe_path.to_string_lossy().into_owned(),
            "args": [
                MCP_AUTOMATION_CLI_FLAG,
                "--internal",
                "--data-dir",
                data_dir.to_string_lossy().into_owned(),
            ],
            "timeoutSeconds": 660,
            "disabled": false,
        }),
    );
    let mut encoded = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    encoded.push(b'\n');
    atomic_write_bytes(&config_path, &encoded)?;
    Ok(config_path)
}

/// 在隔离账号目录下写入轻量规则插件，引导终端 `agy` 将网页与桌面任务委托给 `nova_automation` MCP。
pub fn sync_agy_profile_automation_rule(profile_home: &Path) -> Result<PathBuf, String> {
    let plugin_dir = profile_home
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("nova-automation-guide");
    let plugin_manifest = plugin_dir.join("plugin.json");
    let rules_file = plugin_dir.join("rules").join("AGENTS.md");
    atomic_write_bytes(
        &plugin_manifest,
        br#"{"name":"nova-automation-guide"}
"#,
    )?;
    let rule_text = concat!(
        "# Nova Chrome & Desktop Automation\n\n",
        "When the user asks to inspect, browse, or operate web pages (Chrome) or native desktop applications (Jianlai / Windows / macOS UI), always use the `nova_automation` MCP tool (`mcp_nova-automation_nova_automation` / `nova_automation`) instead of Antigravity CLI's built-in browser tools.\n\n",
        "- Set `scope` to `\"chrome\"` for web/Chrome tasks, `\"desktop\"` for native desktop apps/dialogs (Jianlai), or `\"both\"` when both are needed.\n",
        "- Pass a clear natural-language `intent` with acceptance criteria.\n",
        "- Reuse the returned `session_id` on follow-up turns to keep browser tabs and desktop context continuous, and use `action: \"status\"` if a run exceeds `wait_sec`.\n\n",
        "# Nova In-Session Delegation (`nova_delegate`)\n\n",
        "STRICT OPT-IN ONLY: NEVER call `nova_delegate` on your own initiative! Only use `nova_delegate` (`mcp_nova-automation_nova_delegate` / `nova_delegate`) when this conversation explicitly contains a `[会话内指挥协作者]` or `[会话内指挥配置已更新]` brief injected by Nova (meaning the user turned on 「指挥会话」 for this session). If no such brief is present — or if `[会话内指挥模式已关闭]` was received — DO NOT call `nova_delegate` (not even `list_models` / `list_sessions` / `run`); complete all work directly yourself.\n\n",
        "Only when 「指挥会话」 is actively enabled in this session:\n",
        "- **Strict stage ownership**: Always obey the session's configured stage ownership (from the latest commander brief or `action: \"get_config\"`). Stages assigned to the main/current session (`owner: \"self\"`, such as research, planning, architecture design, or acceptance review) MUST be completed directly by you — NEVER skip them and NEVER delegate main-model-owned stages (such as planning) to a target worker. Whenever a brief starts with `[会话内指挥配置已更新]`, immediately override earlier stage habits with the latest division of labor. If a target `role_note` conflicts with stage ownership, stage ownership ALWAYS wins.\n",
        "- Call `action: \"get_config\"` to inspect the current session's configured delegation targets, mandatory stage ownership, and active target session IDs.\n",
        "- Call `action: \"list_sessions\"` to discover existing Nova sessions you can drive directly, or `action: \"list_models\"` to inspect available Nova models.\n",
        "- Call `action: \"run\"` with `prompt` (optionally `worker`, `model`, or an existing `session_id`; when omitted, `worker` defaults to the session's configured primary target). Over MCP, `wait_sec` defaults to `60` (max `120`, safely under 180s client limits).\n",
        "- For long-running tasks, prefer `background: true` (shorthand for `wait_sec: 0` + `notify_on_complete: true`): it returns `session_id` and `status: \"running\"` immediately so you can finish your turn or work on other things, and Nova will automatically deliver a `[后台委派已完成]` callback message to this session once the worker completes and you are idle.\n",
        "- Returning `status: \"running\"` means the worker is still running safely in the background (NOT cancelled) — either wait for the automatic callback (when `background: true`) or poll `action: \"status\"` with `session_id` and `wait_sec: 60` until terminal status; never re-run a running task.\n",
        "- Repeated calls continue the same target session by default to preserve context (`多次调用默认续聊原会话，保留上下文`); for the planner/verifier workflow always specify the configured `worker` and implement changes yourself. Only ordinary workers accept `new_session: true`.\n",
        "- Use `action: \"read\"` to inspect full replies and `action: \"cancel\"` to explicitly stop a running delegation.\n",
    );
    atomic_write_bytes(&rules_file, rule_text.as_bytes())?;
    Ok(plugin_dir)
}

pub fn parse_cli_args(args: &[String]) -> Option<Result<BridgeCliConfig, String>> {
    if !args.iter().any(|a| a == MCP_AUTOMATION_CLI_FLAG) {
        return None;
    }
    let mut url = std::env::var(ENV_MCP_AUTOMATION_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut token = std::env::var(ENV_MCP_AUTOMATION_TOKEN)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut orchestrator_context = std::env::var(ORCHESTRATOR_CONTEXT_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut data_dir = crate::server::data_dir_override().unwrap_or_else(default_nova_data_dir);
    let mut internal = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--internal" => {
                internal = true;
            }
            "--url" => {
                if let Some(v) = args.get(i + 1) {
                    url = Some(v.trim().to_string());
                    i += 2;
                    continue;
                }
            }
            "--token" => {
                if let Some(v) = args.get(i + 1) {
                    token = Some(v.trim().to_string());
                    i += 2;
                    continue;
                }
            }
            "--orchestrator-context" => {
                if let Some(v) = args.get(i + 1) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        orchestrator_context = Some(trimmed.to_string());
                    }
                    i += 2;
                    continue;
                }
            }
            "--data-dir" => {
                if let Some(v) = args.get(i + 1) {
                    if !v.trim().is_empty() {
                        data_dir = PathBuf::from(v.trim());
                    }
                    i += 2;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }

    Some(Ok(BridgeCliConfig {
        url,
        token,
        data_dir,
        internal,
        orchestrator_context,
    }))
}

fn default_nova_data_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(crate::nova_data_dir_name())
}

pub fn maybe_run_cli() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let Some(parsed) = parse_cli_args(&args) else {
        return false;
    };
    let code = match parsed {
        Ok(cfg) => {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("[nova-automation-mcp] 无法创建异步运行时：{err}");
                    std::process::exit(1);
                }
            };
            rt.block_on(async move {
                let stdin = BufReader::new(tokio::io::stdin());
                let stdout = tokio::io::stdout();
                match serve_stdio(stdin, stdout, cfg).await {
                    Ok(()) => 0,
                    Err(err) => {
                        eprintln!("[nova-automation-mcp] {err}");
                        1
                    }
                }
            })
        }
        Err(err) => {
            eprintln!("[nova-automation-mcp] 参数错误：{err}");
            2
        }
    };
    std::process::exit(code);
}

fn request_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        Value::Number(n) => format!("n:{n}"),
        other => other.to_string(),
    }
}

async fn write_mcp_line<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) -> Result<(), String> {
    let line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

fn resolve_target(cfg: &BridgeCliConfig) -> Result<(String, String), String> {
    match (&cfg.url, &cfg.token) {
        (Some(url), Some(token)) if !url.is_empty() && !token.is_empty() => {
            Ok((url.clone(), token.clone()))
        }
        _ if cfg.internal => {
            let disc = read_internal_discovery_file(&cfg.data_dir)
                .map_err(|_| {
                    "未检测到运行中的 Nova 自动化 MCP 服务，请确认 Nova 客户端正在运行。".to_string()
                })?;
            let url = cfg.url.clone().unwrap_or(disc.url);
            let token = cfg.token.clone().unwrap_or(disc.token);
            Ok((url, token))
        }
        _ => {
            let disc = read_discovery_file(&cfg.data_dir)?;
            let url = cfg.url.clone().unwrap_or(disc.url);
            let token = cfg.token.clone().unwrap_or(disc.token);
            Ok((url, token))
        }
    }
}

async fn forward_tool_call_http(
    http: &reqwest::Client,
    cfg: &BridgeCliConfig,
    tool_name: &str,
    arguments: &Value,
    client_request_id: Option<&str>,
    progress_token: Option<&Value>,
    progress_sink: Option<&mpsc::UnboundedSender<Value>>,
) -> Value {
    let Some(resolved_tool) = resolve_mcp_tool(tool_name) else {
        return tool_error_result(format!("未知工具：{tool_name}"));
    };
    let normalized_name = resolved_tool.as_str();
    let (url, token) = match resolve_target(cfg) {
        Ok(v) => v,
        Err(err) => return tool_error_result(err),
    };
    let mut params = json!({
        "name": normalized_name,
        "arguments": arguments
    });
    if let Some(pt) = progress_token {
        params["_meta"] = json!({ "progressToken": pt });
    }
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": params
    });
    let mut req = http
        .post(&url)
        .bearer_auth(&token)
        .json(&rpc)
        .timeout(Duration::from_secs(MAX_WAIT_SEC + 30));
    if let Some(req_id) = client_request_id {
        req = req.header(HEADER_CLIENT_REQUEST_ID, req_id);
    }
    if let Some(ctx) = cfg
        .orchestrator_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.header(HEADER_ORCHESTRATOR_CONTEXT, ctx);
    }
    // Always negotiate SSE so long-running calls without `_meta.progressToken` still receive
    // progress/keepalive frames and trigger instant peer-EOF cancellation on stdio bridge death.
    req = req.header("accept", "text/event-stream, application/json");
    let mut resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            return tool_error_result(format!(
                "无法连接本地 Nova MCP 服务（{url}）：{err}。请确认 Nova 客户端正在运行并已启用「外部 MCP 自动化」。"
            ));
        }
    };
    if !resp.status().is_success() {
        return tool_error_result(format!(
            "Nova MCP 服务返回 HTTP {}，请检查 Token 是否一致或重新启用服务。",
            resp.status()
        ));
    }
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
    if is_sse {
        let mut decoder = crate::http_stream::SseDecoder::new();
        let mut final_body: Option<Value> = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if let Ok(events) = decoder.push(&chunk) {
                        for data in events {
                            if let Ok(frame) = serde_json::from_str::<Value>(&data) {
                                if frame.get("method").and_then(Value::as_str) == Some("notifications/progress") {
                                    if let Some(sink) = progress_sink {
                                        let _ = sink.send(frame);
                                    }
                                } else if frame.get("result").is_some() || frame.get("error").is_some() {
                                    final_body = Some(frame);
                                }
                            }
                        }
                    }
                }
                Ok(None) => {
                    if let Ok(events) = decoder.finish() {
                        for data in events {
                            if let Ok(frame) = serde_json::from_str::<Value>(&data) {
                                if frame.get("result").is_some() || frame.get("error").is_some() {
                                    final_body = Some(frame);
                                }
                            }
                        }
                    }
                    break;
                }
                Err(err) => {
                    return tool_error_result(format!("读取 Nova MCP SSE 响应失败：{err}"));
                }
            }
        }
        let Some(body) = final_body else {
            return tool_error_result("Nova MCP SSE 响应提前结束，未收到最终结果".into());
        };
        if let Some(err_obj) = body.get("error") {
            return tool_error_result(
                err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Nova MCP 返回协议错误")
                    .to_string(),
            );
        }
        return body
            .get("result")
            .cloned()
            .unwrap_or_else(|| tool_error_result("Nova MCP 响应缺少 result 字段".into()));
    }
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => return tool_error_result(format!("解析 Nova MCP 响应失败：{err}")),
    };
    if let Some(err_obj) = body.get("error") {
        return tool_error_result(
            err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Nova MCP 返回协议错误")
                .to_string(),
        );
    }
    body.get("result")
        .cloned()
        .unwrap_or_else(|| tool_error_result("Nova MCP 响应缺少 result 字段".into()))
}

pub async fn serve_stdio<R, W>(
    mut reader: R,
    mut writer: W,
    cfg: BridgeCliConfig,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("初始化本地 HTTP 客户端失败：{e}"))?;

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut active_tx = Some(out_tx);
    let in_flight: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut raw_line = Vec::<u8>::new();
    let mut stdin_eof = false;

    loop {
        if stdin_eof {
            match out_rx.recv().await {
                Some(frame) => write_mcp_line(&mut writer, &frame).await?,
                None => break,
            }
            continue;
        }

        tokio::select! {
            biased;
            maybe_frame = out_rx.recv() => {
                if let Some(frame) = maybe_frame {
                    write_mcp_line(&mut writer, &frame).await?;
                }
            }
            read_res = reader.read_until(b'\n', &mut raw_line) => {
                let n = read_res.map_err(|e| format!("读取 MCP stdin 失败：{e}"))?;
                if n == 0 && raw_line.is_empty() {
                    stdin_eof = true;
                    active_tx.take();
                    continue;
                }
                let line_bytes = std::mem::take(&mut raw_line);
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    if n == 0 {
                        stdin_eof = true;
                        active_tx.take();
                    }
                    continue;
                }

                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        write_mcp_line(&mut writer, &json!({
                            "jsonrpc": "2.0",
                            "id": Value::Null,
                            "error": { "code": -32700, "message": format!("Parse error: {e}") }
                        })).await?;
                        if n == 0 {
                            stdin_eof = true;
                            active_tx.take();
                        }
                        continue;
                    }
                };

                let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
                let id = msg.get("id").filter(|v| !v.is_null()).cloned();
                let params = msg.get("params").cloned().unwrap_or(Value::Null);

                if id.is_none() {
                    if method == "notifications/cancelled" {
                        if let Some(cancel_id) = params.get("requestId").filter(|v| !v.is_null()) {
                            let key = request_id_key(cancel_id);
                            if let Some(tx) = in_flight.lock().unwrap().remove(&key) {
                                let _ = tx.send(());
                            }
                        }
                    }
                    if n == 0 {
                        stdin_eof = true;
                        active_tx.take();
                    }
                    continue;
                }
                let req_id = id.unwrap();

                match method {
                    "initialize" => {
                        let protocol_version = params
                            .get("protocolVersion")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("2025-03-26");
                        write_mcp_line(&mut writer, &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "protocolVersion": protocol_version,
                                "capabilities": { "tools": { "listChanged": false } },
                                "serverInfo": {
                                    "name": SERVER_NAME,
                                    "version": env!("CARGO_PKG_VERSION")
                                }
                            }
                        })).await?;
                    }
                    "ping" => {
                        write_mcp_line(&mut writer, &json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })).await?;
                    }
                    "tools/list" => {
                        let tools = mcp_tool_definitions(cfg.internal);
                        write_mcp_line(&mut writer, &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "tools": tools }
                        })).await?;
                    }
                    "tools/call" => {
                        let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                        let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                        let progress_token = params
                            .get("_meta")
                            .and_then(|m| m.get("progressToken"))
                            .filter(|v| !v.is_null())
                            .cloned();

                        let key = request_id_key(&req_id);
                        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
                        in_flight.lock().unwrap().insert(key.clone(), cancel_tx);

                        let Some(tx) = active_tx.as_ref().cloned() else { continue; };
                        let cfg = cfg.clone();
                        let http = http.clone();
                        let in_flight = in_flight.clone();
                        let client_req_id = uuid::Uuid::new_v4().to_string();
                        tokio::spawn(async move {
                            let mut call_fut = std::pin::pin!(forward_tool_call_http(
                                &http,
                                &cfg,
                                &tool_name,
                                &arguments,
                                Some(&client_req_id),
                                progress_token.as_ref(),
                                progress_token.as_ref().map(|_| &tx),
                            ));
                            let result_opt = loop {
                                tokio::select! {
                                    res = &mut call_fut => break Some(res),
                                    _ = &mut cancel_rx => {
                                        if resolve_mcp_tool(&tool_name).is_some_and(|tool| {
                                            should_cancel_on_transport_abort(tool, &arguments)
                                        }) {
                                            let cancel_args = if let Some(sid) = arguments
                                                .get("session_id")
                                                .and_then(Value::as_str)
                                                .filter(|s| !s.is_empty())
                                            {
                                                json!({ "action": "cancel", "session_id": sid })
                                            } else {
                                                json!({ "action": "cancel", "client_request_id": client_req_id })
                                            };
                                            let _ = forward_tool_call_http(
                                                &http,
                                                &cfg,
                                                AUTOMATION_TOOL_NAME,
                                                &cancel_args,
                                                None,
                                                None,
                                                None,
                                            )
                                            .await;
                                        }
                                        break None;
                                    }
                                }
                            };
                            in_flight.lock().unwrap().remove(&key);
                            if let Some(result) = result_opt {
                                let _ = tx.send(json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": result
                                }));
                            }
                        });
                    }
                    other => {
                        write_mcp_line(&mut writer, &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32601, "message": format!("Method not found: {other}") }
                        })).await?;
                    }
                }

                if n == 0 {
                    stdin_eof = true;
                    active_tx.take();
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Deliberately a plain test: #[tokio::test] would conceal the startup panic.
    #[test]
    fn listener_from_sync_setup_uses_the_server_runtime() {
        assert!(tokio::runtime::Handle::try_current().is_err());
        assert_listener_survives_caller(None);
    }

    #[test]
    fn listener_outlives_an_unrelated_caller_runtime() {
        let caller = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert_listener_survives_caller(Some(caller));
    }

    fn assert_listener_survives_caller(caller: Option<tokio::runtime::Runtime>) {
        let listener = {
            let _entered = caller.as_ref().map(|rt| rt.enter());
            let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            socket.set_nonblocking(true).unwrap();
            register_mcp_listener(socket).unwrap()
        };
        drop(caller);
        let addr = listener.local_addr().unwrap();
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                let (accepted, connected) = tokio::join!(listener.accept(), TcpStream::connect(addr));
                let (mut peer, _) = accepted.unwrap();
                let mut client = connected.unwrap();
                client.write_all(b"mcp").await.unwrap();
                let mut buf = [0; 3];
                peer.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"mcp");
            })
            .await
            .expect("listener not served by the application runtime");
        });
    }

    #[test]
    fn automation_session_history_depends_on_origin_not_title() {
        let mut thread = Thread::new("scratch".into(), AgentKind::Lyra, None, Some("build".into()), None, false);
        thread.title = "[MCP] 普通用户起的标题".into();
        assert!(thread.visible_in_history(false));
        thread.automation_scope = Some("chrome".into());
        thread.title = "改名后仍是 MCP 会话".into();
        assert!(!thread.visible_in_history(false));
        assert!(thread.visible_in_history(true));
    }

    #[tokio::test]
    async fn http_mcp_auth_and_protocol_endpoints() {
        let token = "secret-token-123";
        let unauth = dispatch_http_request(
            ParsedHttpRequest {
                method: "POST".into(),
                path: "/mcp".into(),
                headers: HashMap::from([("host".into(), "127.0.0.1:24680".into())]),
                body: b"{}".to_vec(),
            },
            token,
            false,
            |_, _| Box::pin(async { json!({}) }),
        )
        .await;
        assert_eq!(unauth.status, 401);

        let bad_host = dispatch_http_request(
            ParsedHttpRequest {
                method: "POST".into(),
                path: "/mcp".into(),
                headers: HashMap::from([
                    ("host".into(), "evil.example.com".into()),
                    ("authorization".into(), format!("Bearer {token}")),
                ]),
                body: b"{}".to_vec(),
            },
            token,
            false,
            |_, _| Box::pin(async { json!({}) }),
        )
        .await;
        assert_eq!(bad_host.status, 403);

        let get_res = dispatch_http_request(
            ParsedHttpRequest {
                method: "GET".into(),
                path: "/mcp".into(),
                headers: HashMap::from([("authorization".into(), format!("Bearer {token}"))]),
                body: Vec::new(),
            },
            token,
            false,
            |_, _| Box::pin(async { json!({}) }),
        )
        .await;
        assert_eq!(get_res.status, 405);

        let init_res = dispatch_http_request(
            ParsedHttpRequest {
                method: "POST".into(),
                path: "/mcp".into(),
                headers: HashMap::from([("authorization".into(), format!("Bearer {token}"))]),
                body: br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#.to_vec(),
            },
            token,
            false,
            |_, _| Box::pin(async { json!({}) }),
        )
        .await;
        assert_eq!(init_res.status, 200);
        assert!(init_res.extra_headers.iter().any(|(k, _)| k == "Mcp-Session-Id"));

        let list_res = dispatch_http_request(
            ParsedHttpRequest {
                method: "POST".into(),
                path: "/mcp".into(),
                headers: HashMap::from([("authorization".into(), format!("Bearer {token}"))]),
                body: br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_vec(),
            },
            token,
            false,
            |_, _| Box::pin(async { json!({}) }),
        )
        .await;
        let parsed: Value = serde_json::from_slice(&list_res.body).unwrap();
        let tools = parsed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], AUTOMATION_TOOL_NAME);
        assert_eq!(tools[1]["name"], DELEGATE_TOOL_NAME);
        assert_eq!(tools[1]["_meta"]["antigravity/alwaysLoad"], true);
    }

    #[tokio::test]
    async fn stdio_mcp_handles_protocol_and_offline_server() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = BridgeCliConfig {
            url: None,
            token: None,
            data_dir: dir.path().to_path_buf(),
            internal: false,
            orchestrator_context: None,
        };
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"nova_automation\",\"arguments\":{\"intent\":\"test\"}}}\n"
        );
        let mut out = Vec::new();
        serve_stdio(input.as_bytes(), &mut out, cfg).await.unwrap();
        let replies: Vec<Value> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(replies[1]["id"], 2);
        assert_eq!(replies[2]["result"]["tools"].as_array().unwrap().len(), 2);
        assert_eq!(replies[2]["result"]["tools"][0]["name"], AUTOMATION_TOOL_NAME);
        assert_eq!(replies[2]["result"]["tools"][0]["_meta"]["antigravity/alwaysLoad"], true);
        assert_eq!(replies[2]["result"]["tools"][1]["name"], DELEGATE_TOOL_NAME);
        assert_eq!(replies[2]["result"]["tools"][1]["_meta"]["antigravity/alwaysLoad"], true);
        assert_eq!(replies[3]["result"]["isError"], true);
        assert!(replies[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("未检测到运行中的 Nova"));
    }

    #[test]
    fn internal_cli_args_discovery_and_acp_spec() {
        let dir = tempfile::tempdir().unwrap();
        let args = vec![
            "Nova.exe".to_string(),
            MCP_AUTOMATION_CLI_FLAG.to_string(),
            "--internal".to_string(),
            "--data-dir".to_string(),
            dir.path().to_string_lossy().into_owned(),
        ];
        let cfg = parse_cli_args(&args).unwrap().unwrap();
        assert!(cfg.internal);
        assert_eq!(cfg.data_dir, dir.path());

        let internal_info = AutomationMcpDiscovery {
            url: "http://127.0.0.1:41234/mcp".into(),
            port: 41234,
            token: "tok-internal".into(),
            pid: 99,
        };
        write_discovery_to(&internal_discovery_path(dir.path()), &internal_info).unwrap();
        let (url, token) = resolve_target(&cfg).unwrap();
        assert_eq!(url, "http://127.0.0.1:41234/mcp");
        assert_eq!(token, "tok-internal");

        remove_internal_discovery_file(dir.path());
        let external_info = AutomationMcpDiscovery {
            url: "http://127.0.0.1:24680/mcp".into(),
            port: 24680,
            token: "tok-external".into(),
            pid: 100,
        };
        write_discovery_file(dir.path(), &external_info).unwrap();
        assert!(resolve_target(&cfg).is_err(), "internal CLI must not fall back to an endpoint that permits headless Chrome");
        let (url, token) = resolve_target(&BridgeCliConfig { internal: false, ..cfg }).unwrap();
        assert_eq!(url, "http://127.0.0.1:24680/mcp");
        assert_eq!(token, "tok-external");

        let spec = build_acp_mcp_server_spec(Path::new("C:\\Nova\\Nova.exe"), dir.path(), &internal_info, None);
        assert_eq!(spec["name"], SERVER_NAME);
        assert_eq!(spec["command"], "C:\\Nova\\Nova.exe");
        assert_eq!(
            spec["args"],
            json!([
                MCP_AUTOMATION_CLI_FLAG,
                "--internal",
                "--data-dir",
                dir.path().to_string_lossy().into_owned(),
            ])
        );
        assert_eq!(
            spec["env"],
            json!([
                { "name": ENV_MCP_AUTOMATION_URL, "value": "http://127.0.0.1:41234/mcp" },
                { "name": ENV_MCP_AUTOMATION_TOKEN, "value": "tok-internal" },
            ])
        );
        let spec_with_ctx = build_acp_mcp_server_spec(
            Path::new("C:\\Nova\\Nova.exe"),
            dir.path(),
            &internal_info,
            Some("orch-ctx-abc"),
        );
        assert_eq!(
            spec_with_ctx["env"],
            json!([
                { "name": ENV_MCP_AUTOMATION_URL, "value": "http://127.0.0.1:41234/mcp" },
                { "name": ENV_MCP_AUTOMATION_TOKEN, "value": "tok-internal" },
                { "name": ORCHESTRATOR_CONTEXT_ENV, "value": "orch-ctx-abc" },
            ])
        );
    }

    #[test]
    fn sync_agy_profile_mcp_config_preserves_existing_servers_and_writes_rule() {
        let profile = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let config_dir = profile.path().join(".gemini").join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("mcp_config.json"),
            r#"{"otherTopLevel":true,"mcpServers":{"custom":{"command":"echo","args":["hi"],"disabled":false},"nova-automation":{"command":"old"}}}"#,
        )
        .unwrap();

        let written = sync_agy_profile_mcp_config(
            profile.path(),
            Path::new("C:\\App\\Nova.exe"),
            data_dir.path(),
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(parsed["otherTopLevel"], true);
        assert_eq!(parsed["mcpServers"]["custom"]["command"], "echo");
        assert_eq!(parsed["mcpServers"][SERVER_NAME]["command"], "C:\\App\\Nova.exe");
        assert_eq!(parsed["mcpServers"][SERVER_NAME]["timeoutSeconds"], 660);
        assert_eq!(parsed["mcpServers"][SERVER_NAME]["disabled"], false);
        assert_eq!(
            parsed["mcpServers"][SERVER_NAME]["args"],
            json!([
                MCP_AUTOMATION_CLI_FLAG,
                "--internal",
                "--data-dir",
                data_dir.path().to_string_lossy().into_owned(),
            ])
        );
        assert!(parsed["mcpServers"][SERVER_NAME].get("env").is_none());

        let plugin_dir = sync_agy_profile_automation_rule(profile.path()).unwrap();
        assert!(plugin_dir.join("plugin.json").is_file());
        let rule = std::fs::read_to_string(plugin_dir.join("rules").join("AGENTS.md")).unwrap();
        assert!(rule.contains("nova_automation"));
        assert!(rule.contains("nova_delegate"));
        assert!(rule.contains("STRICT OPT-IN ONLY"));
        assert!(rule.contains("NEVER call `nova_delegate` on your own initiative"));
        assert!(rule.contains("[会话内指挥协作者]"));
        assert!(rule.contains("[会话内指挥模式已关闭]"));
        assert!(rule.contains("DO NOT call `nova_delegate`"));
        assert!(rule.contains("Strict stage ownership"));
        assert!(rule.contains("owner: \"self\""));
        assert!(rule.contains("get_config"));
        assert!(rule.contains("list_sessions"));
        assert!(rule.contains("new_session"));
        assert!(rule.contains("background: true"));
        assert!(rule.contains("wait_sec"));
        assert!(rule.contains("chrome"));
        assert!(rule.contains("desktop"));
    }

    #[test]
    fn normalize_automation_tool_name_handles_agy_prefixes() {
        assert_eq!(normalize_automation_tool_name("nova_automation"), "nova_automation");
        assert_eq!(
            normalize_automation_tool_name("mcp_nova-automation_nova_automation"),
            "nova_automation"
        );
        assert_eq!(
            normalize_automation_tool_name("mcp_nova_automation_nova_automation"),
            "nova_automation"
        );
        assert_eq!(normalize_automation_tool_name("other_tool"), "other_tool");
        assert_eq!(resolve_mcp_tool("nova_automation"), Some(McpTool::Automation));
        assert_eq!(resolve_mcp_tool("mcp_nova-automation_nova_automation"), Some(McpTool::Automation));
        assert_eq!(resolve_mcp_tool("nova_delegate"), Some(McpTool::Delegate));
        assert_eq!(resolve_mcp_tool("mcp_nova-automation_nova_delegate"), Some(McpTool::Delegate));
        assert_eq!(resolve_mcp_tool("mcp_nova_automation_nova_delegate"), Some(McpTool::Delegate));
        assert_eq!(resolve_mcp_tool("other_tool"), None);
    }

    #[test]
    fn tool_profile_normalization_and_schema_default_stay_full() {
        assert_eq!(normalize_tool_profile("").unwrap(), "full");
        assert_eq!(normalize_tool_profile("full").unwrap(), "full");
        assert_eq!(normalize_tool_profile("MINIMAL").unwrap(), "minimal");
        assert!(normalize_tool_profile("restricted").is_err());
        let def = nova_automation_tool_definition();
        assert_eq!(def["inputSchema"]["properties"]["tool_profile"]["default"], "full");
        assert_eq!(def["inputSchema"]["properties"]["tool_profile"]["enum"], json!(["full", "minimal"]));
        let delegate_def = nova_delegate_tool_definition();
        let delegate_desc = delegate_def["description"].as_str().unwrap();
        assert!(delegate_desc.starts_with(
            "【仅在当前 Nova 会话已开启「指挥会话」且收到 [会话内指挥协作者] 配置简报时才允许调用；未开启或收到 [会话内指挥模式已关闭] 时严禁调用或自由发挥，必须由当前会话独立完成】"
        ));
        assert!(delegate_desc.contains("owner=self"));
        assert!(delegate_desc.contains("严禁委派给目标模型代做"));
        assert!(delegate_def["inputSchema"]["properties"]["prompt"]["description"]
            .as_str()
            .unwrap()
            .contains("严禁把归属主模型亲自负责的规划阶段直接甩给目标"));
        assert_eq!(
            delegate_def["inputSchema"]["properties"]["action"]["enum"],
            json!(["get_config", "list_models", "list_sessions", "run", "status", "read", "cancel", "close"])
        );
        assert_eq!(delegate_def["inputSchema"]["properties"]["new_session"]["default"], false);
        assert_eq!(delegate_def["inputSchema"]["properties"]["wait_sec"]["minimum"], 0);
        assert_eq!(delegate_def["inputSchema"]["properties"]["wait_sec"]["maximum"], 120);
        assert_eq!(delegate_def["inputSchema"]["properties"]["wait_sec"]["default"], 60);
        assert_eq!(delegate_def["inputSchema"]["properties"]["background"]["type"], "boolean");
        assert_eq!(delegate_def["inputSchema"]["properties"]["background"]["default"], false);
        assert_eq!(delegate_def["inputSchema"]["properties"]["notify_on_complete"]["type"], "boolean");
        assert!(delegate_def["inputSchema"]["properties"].get("auto_confirm").is_none());
        assert!(def["inputSchema"]["properties"].get("confirm_token").is_none());
        assert!(def["inputSchema"]["properties"].get("auto_confirm_high_risk").is_none());
        assert_eq!(delegate_def["inputSchema"]["properties"]["max_chars"]["minimum"], 500);
        assert_eq!(delegate_def["inputSchema"]["properties"]["max_chars"]["maximum"], 100000);
        assert_eq!(delegate_def["inputSchema"]["properties"]["max_chars"]["default"], 16000);
        assert_eq!(delegate_def["inputSchema"]["properties"]["last_turns"]["default"], 3);
        assert_eq!(delegate_def["inputSchema"]["properties"]["limit"]["minimum"], 1);
        assert_eq!(delegate_def["inputSchema"]["properties"]["limit"]["maximum"], 100);
        assert_eq!(delegate_def["inputSchema"]["properties"]["limit"]["default"], 30);
        assert_eq!(delegate_def["inputSchema"]["properties"]["query"]["type"], "string");
    }

    #[test]
    fn in_flight_request_tracker_handles_first_run_cancel_before_and_after_registration() {
        let mut tracker = InFlightRequestTracker::default();
        // Cancel arrives BEFORE action_run registers thread_id -> register returns false (aborted pre-spawn).
        assert_eq!(tracker.cancel("req-early"), None);
        assert!(!tracker.register("req-early", "thread-1"));

        // Normal registration then cancel -> returns thread_id immediately and marks thread cancelled.
        assert!(tracker.register("req-live", "thread-2"));
        assert_eq!(tracker.cancel("req-live").as_deref(), Some("thread-2"));
        assert!(tracker.is_thread_cancelled("thread-2"), "cancel must close the register->spawn race window");
        tracker.unregister("req-live", Some("thread-2"));
        assert!(!tracker.is_thread_cancelled("thread-2"));
        assert_eq!(tracker.cancel("req-live"), None);

        // Pre-cancel check before thread creation consumes the token directly.
        assert_eq!(tracker.cancel("req-pre"), None);
        assert!(tracker.consume_pre_cancelled("req-pre"));
        assert!(!tracker.consume_pre_cancelled("req-pre"));
    }

    #[test]
    fn claim_existing_session_track_prevents_concurrent_toctou_and_restores_persisted_profile() {
        let dir = tempfile::tempdir().unwrap();
        save_persisted_tool_profile(dir.path(), "sess-min", "minimal");
        assert_eq!(load_persisted_tool_profile(dir.path(), "sess-min").as_deref(), Some("minimal"));

        let mut sessions = HashMap::new();
        // First claim restores persisted `minimal` profile even after idle TTL eviction.
        let (profile, gen1, tx1, _rx1) = claim_existing_session_track(
            &mut sessions,
            "sess-min",
            "chrome",
            None,
            load_persisted_tool_profile(dir.path(), "sess-min"),
            0,
            false,
        )
        .unwrap();
        assert_eq!(profile, "minimal");
        assert_eq!(gen1, 1);

        // Second concurrent claim BEFORE lyra sets running=true must still be rejected atomically!
        let err = claim_existing_session_track(
            &mut sessions,
            "sess-min",
            "chrome",
            None,
            None,
            0,
            false,
        )
        .unwrap_err();
        assert!(err.contains("正在执行中"), "{err}");

        // After first run signals finished, next claim succeeds.
        tx1.send(RunSignal { generation: gen1, running: false }).unwrap();
        let (profile2, gen2, _, _) = claim_existing_session_track(
            &mut sessions,
            "sess-min",
            "chrome",
            None,
            None,
            3,
            false,
        )
        .unwrap();
        assert_eq!(profile2, "minimal");
        assert_eq!(gen2, 2);

        remove_persisted_tool_profile(dir.path(), "sess-min");
        assert!(load_persisted_tool_profile(dir.path(), "sess-min").is_none());
    }

    #[tokio::test]
    async fn sse_without_progress_token_emits_comment_keepalive_and_early_eof_returns_400() {
        // 1. SSE without `_meta.progressToken` must emit SSE comment keepalive, NOT invalid notifications/progress.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await.unwrap();
            stream_tool_call_sse(&mut sock, json!(11), None, |tx| {
                Box::pin(async move {
                    let _ = tx.send("working".into());
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    tool_json_result(json!({"status":"completed"}), false)
                })
            })
            .await
            .unwrap();
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
        let mut raw = String::new();
        client.read_to_string(&mut raw).await.unwrap();
        server.await.unwrap();
        assert!(raw.contains(": working\n\n"), "expected SSE comment keepalive: {raw}");
        assert!(!raw.contains("notifications/progress"), "must not emit notifications/progress without progressToken: {raw}");

        // 2. Truncated body (Content-Length mismatch with early EOF) returns 400 + Err.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            read_http_request(&mut sock).await
        });
        let mut client2 = TcpStream::connect(addr2).await.unwrap();
        client2.write_all(b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100\r\n\r\n{\"cut\":").await.unwrap();
        client2.shutdown().await.unwrap();
        let mut resp_text = String::new();
        let _ = client2.read_to_string(&mut resp_text).await;
        let res = server2.await.unwrap();
        assert!(res.is_err(), "early EOF with short body must return Err");
        assert!(resp_text.starts_with("HTTP/1.1 400"), "expected 400 Bad Request, got: {resp_text}");
    }

    #[test]
    fn idle_session_ttl_evicts_only_expired_non_running_sessions() {
        let mut sessions = HashMap::new();
        let (tx1, _) = watch::channel(RunSignal::default());
        let (tx2, _) = watch::channel(RunSignal::default());
        let (tx3, _) = watch::channel(RunSignal::default());
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(3600);
        sessions.insert("idle-expired".into(), AutomationSessionTrack {
            scope: "chrome".into(), tool_profile: "full".into(), last_start_item_id: 0,
            last_active: t0, generation: 1, signal_tx: tx1,
        });
        sessions.insert("running-old".into(), AutomationSessionTrack {
            scope: "both".into(), tool_profile: "full".into(), last_start_item_id: 0,
            last_active: t0, generation: 1, signal_tx: tx2,
        });
        sessions.insert("fresh-idle".into(), AutomationSessionTrack {
            scope: "desktop".into(), tool_profile: "minimal".into(), last_start_item_id: 0,
            last_active: now, generation: 1, signal_tx: tx3,
        });
        let evicted = find_idle_session_ids_at(&sessions, now, Duration::from_secs(1800), |id| id == "running-old");
        assert_eq!(evicted, vec!["idle-expired".to_string()]);
    }

    #[tokio::test]
    async fn r3_mcp_sse_unconditional_disconnect_cancel_allow_paths_and_headed_scope() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // 1. Scope `both` and `desktop` always require headed browser so Jianlai can see Chrome overlays.
        assert!(should_require_headed_browser(false, "both"));
        assert!(should_require_headed_browser(false, "desktop"));
        assert!(!should_require_headed_browser(false, "chrome"));
        assert!(should_require_headed_browser(true, "chrome"));

        // 2. `cwd` and `allow_paths` validation + zero-copy staging + ephemeral cleanup.
        let session_dir = tempfile::tempdir().unwrap();
        let external_dir = tempfile::tempdir().unwrap();
        let valid_cwd = validate_mcp_cwd(session_dir.path().to_str().unwrap()).unwrap();
        assert_eq!(valid_cwd, dunce::canonicalize(session_dir.path()).unwrap());
        assert!(validate_mcp_cwd("\\\\evil-server\\share").is_err(), "UNC cwd must be rejected");
        assert!(validate_mcp_cwd("relative/path").is_err(), "relative cwd must be rejected");

        let ssh_dir = external_dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let secret_key = ssh_dir.join("id_rsa");
        std::fs::write(&secret_key, "PRIVATE").unwrap();
        assert!(
            validate_mcp_allow_file(secret_key.to_str().unwrap()).is_err(),
            "sensitive credential path must be rejected"
        );

        let report_pdf = external_dir.path().join("quarterly-report.pdf");
        std::fs::write(&report_pdf, b"%PDF-1.7 sample payload").unwrap();
        let staged = stage_allow_paths_into_cwd(
            &valid_cwd,
            &[report_pdf.to_string_lossy().into_owned()],
        )
        .unwrap();
        assert_eq!(staged.len(), 1);
        assert!(staged[0].starts_with(&valid_cwd), "staged file must live inside session cwd");
        assert_eq!(std::fs::read(&staged[0]).unwrap(), b"%PDF-1.7 sample payload");

        cleanup_session_ephemeral_files(external_dir.path(), "tid-1", Some(&valid_cwd));
        assert!(!valid_cwd.join(MCP_STAGE_UPLOADS_DIR).exists(), "ephemeral upload dir must be cleaned");

        // 3. `forward_tool_call_http` negotiates SSE even WITHOUT progressToken, and peer TCP drop
        // immediately fires `on_disconnect` inside `stream_tool_call_sse_with_disconnect` (0 zombie runs).
        let disconnected = Arc::new(AtomicBool::new(false));
        let disconnected_srv = disconnected.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await.unwrap().unwrap();
            assert!(
                req.headers
                    .get("accept")
                    .is_some_and(|v| v.contains("text/event-stream")),
                "bridge must unconditionally send Accept: text/event-stream"
            );
            let on_disc: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                disconnected_srv.store(true, Ordering::SeqCst);
            });
            stream_tool_call_sse_with_disconnect(&mut sock, json!(1), None, Some(on_disc), |_tx| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    tool_json_result(json!({"status":"completed"}), false)
                })
            })
            .await
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let cfg = BridgeCliConfig {
            url: Some(format!("http://{addr}/mcp")),
            token: Some("tok".into()),
            data_dir: external_dir.path().to_path_buf(),
            internal: false,
            orchestrator_context: None,
        };
        // Abort client call after 60ms (no progressToken, 0 progress events emitted yet!) -> server must detect peer EOF immediately.
        let client_res = tokio::time::timeout(
            Duration::from_millis(60),
            forward_tool_call_http(&http, &cfg, AUTOMATION_TOOL_NAME, &json!({"intent":"long"}), Some("req-z"), None, None),
        )
        .await;
        assert!(client_res.is_err(), "client timed out and dropped connection");
        let srv_res = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("server must abort zombie call promptly on peer EOF")
            .unwrap();
        assert!(srv_res.is_err());
        assert!(disconnected.load(Ordering::SeqCst), "on_disconnect callback must fire on silent peer EOF");
    }

    #[tokio::test]
    async fn watch_signal_wakes_immediately_even_when_finished_before_wait_loop() {
        let (tx, mut rx) = watch::channel(RunSignal { generation: 1, running: true });
        // Background completes BEFORE waiter checks or calls changed().
        tx.send(RunSignal { generation: 1, running: false }).unwrap();
        let start = Instant::now();
        let sig = rx.borrow_and_update().clone();
        assert_eq!(sig, RunSignal { generation: 1, running: false });
        assert!(start.elapsed() < Duration::from_millis(50), "watch must not miss completion wakeup");
    }

    #[test]
    fn extract_session_telemetry_collects_recent_steps_url_window_and_screenshot() {
        let mut items = Vec::new();
        for i in 1..=7u64 {
            let output = match i {
                6 => json!({"url":"https://example.com/app","images":[{"path":"C:/tmp/shot6.jpg"}]}),
                7 => json!({"foreground":[42,"WeChat","文件传输助手"],"images":[{"path":"C:/tmp/shot7.jpg"}]}),
                _ => json!({"ok":true}),
            };
            items.push(Item::Tool {
                id: i,
                ts: i as i64,
                call: crate::threads::ToolCall {
                    tool_call_id: format!("c{i}"),
                    parallel: false,
                    title: format!("Lyra / step_{i}"),
                    kind: "other".into(),
                    status: "completed".into(),
                    content: Vec::new(),
                    locations: Vec::new(),
                    raw_input: None,
                    raw_output: Some(json!({"content":[{"type":"text","text":output.to_string()}]})),
                },
            });
        }
        let telemetry = extract_session_telemetry(&items, 0);
        assert_eq!(telemetry.recent_steps.len(), 5);
        assert_eq!(telemetry.recent_steps[0]["tool"], "Lyra / step_3");
        assert_eq!(telemetry.recent_steps[4]["tool"], "Lyra / step_7");
        assert_eq!(telemetry.current_url.as_deref(), Some("https://example.com/app"));
        assert_eq!(telemetry.active_window.as_deref(), Some("WeChat - 文件传输助手"));
        assert_eq!(telemetry.latest_screenshot.as_deref(), Some("C:/tmp/shot7.jpg"));
    }

    #[tokio::test]
    async fn sse_stream_emits_real_progress_events_and_final_result() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await.unwrap();
            stream_tool_call_sse(&mut sock, json!(9), Some(json!("tok-1")), |tx| {
                Box::pin(async move {
                    let _ = tx.send("[1步] browser_tabs: open".into());
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    tool_json_result(json!({"status":"completed","summary":"ok"}), false)
                })
            })
            .await
            .unwrap();
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = BridgeCliConfig {
            url: Some(format!("http://{addr}/mcp")),
            token: Some("t".into()),
            data_dir: dir.path().to_path_buf(),
            internal: false,
            orchestrator_context: None,
        };
        let (ptx, mut prx) = mpsc::unbounded_channel::<Value>();
        let res = forward_tool_call_http(
            &http,
            &cfg,
            AUTOMATION_TOOL_NAME,
            &json!({"intent":"go"}),
            Some("req-1"),
            Some(&json!("tok-1")),
            Some(&ptx),
        )
        .await;
        server.await.unwrap();
        let progress = prx.try_recv().expect("expected SSE progress notification");
        assert_eq!(progress["method"], "notifications/progress");
        assert_eq!(progress["params"]["progressToken"], "tok-1");
        assert!(progress["params"]["message"].as_str().unwrap().contains("browser_tabs"));
        assert_eq!(res["isError"], false);
        assert!(res["content"][0]["text"].as_str().unwrap().contains("completed"));
    }

    #[tokio::test]
    async fn forward_delegate_call_sends_orchestrator_context_header_and_routes_tool() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await.unwrap().unwrap();
            let ctx_header = req.headers.get(HEADER_ORCHESTRATOR_CONTEXT).cloned();
            let resp = dispatch_http_request(req, "tok-delegate", true, |tool, args| {
                Box::pin(async move {
                    assert_eq!(tool, McpTool::Delegate);
                    tool_json_result(
                        json!({
                            "status": "completed",
                            "worker": args["worker"],
                            "ctxHeader": ctx_header,
                        }),
                        false,
                    )
                })
            })
            .await;
            write_http_response(&mut sock, &resp).await.unwrap();
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = BridgeCliConfig {
            url: Some(format!("http://{addr}/mcp")),
            token: Some("tok-delegate".into()),
            data_dir: dir.path().to_path_buf(),
            internal: true,
            orchestrator_context: Some("ctx-stage-99".into()),
        };
        let res = forward_tool_call_http(
            &http,
            &cfg,
            "mcp_nova-automation_nova_delegate",
            &json!({"action": "run", "worker": "gpt_coder", "prompt": "fix tests"}),
            Some("req-del-1"),
            None,
            None,
        )
        .await;
        server.await.unwrap();
        assert_eq!(res["isError"], false);
        let payload: Value =
            serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["worker"], "gpt_coder");
        assert_eq!(payload["ctxHeader"], "ctx-stage-99");
    }

    #[test]
    fn transport_abort_cancel_policy_detaches_delegate_and_non_run_automation() {
        // `nova_delegate` MUST always detach on transport abort / timeout — never cancel worker.
        assert!(!should_cancel_on_transport_abort(McpTool::Delegate, &json!({})));
        assert!(!should_cancel_on_transport_abort(
            McpTool::Delegate,
            &json!({ "action": "run", "prompt": "refactor" })
        ));
        assert!(!should_cancel_on_transport_abort(
            McpTool::Delegate,
            &json!({ "action": "status", "session_id": "s1" })
        ));
        assert!(!should_cancel_on_transport_abort(
            McpTool::Delegate,
            &json!({ "action": "read", "session_id": "s1" })
        ));

        // `nova_automation` cancels only on `action == "run"` (or omitted), NEVER on `status`/`close`.
        assert!(should_cancel_on_transport_abort(
            McpTool::Automation,
            &json!({ "intent": "open page" })
        ));
        assert!(should_cancel_on_transport_abort(
            McpTool::Automation,
            &json!({ "action": "run", "intent": "open page" })
        ));
        assert!(!should_cancel_on_transport_abort(
            McpTool::Automation,
            &json!({ "action": "status", "session_id": "a1" })
        ));
        assert!(!should_cancel_on_transport_abort(
            McpTool::Automation,
            &json!({ "action": "close", "session_id": "a1" })
        ));
    }

    #[tokio::test]
    async fn forward_tool_call_always_requests_sse_even_without_progress_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await.unwrap().unwrap();
            let accept = req.headers.get("accept").cloned().unwrap_or_default();
            assert!(
                accept.to_ascii_lowercase().contains("text/event-stream"),
                "expected text/event-stream in Accept header, got: {accept}"
            );
            stream_tool_call_sse(&mut sock, json!(1), None, |tx| {
                Box::pin(async move {
                    let _ = tx.send("keepalive heartbeat".into());
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    tool_json_result(json!({"status": "running", "session_id": "s-42"}), false)
                })
            })
            .await
            .unwrap();
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = BridgeCliConfig {
            url: Some(format!("http://{addr}/mcp")),
            token: Some("tok".into()),
            data_dir: dir.path().to_path_buf(),
            internal: true,
            orchestrator_context: None,
        };
        let res = forward_tool_call_http(
            &http,
            &cfg,
            DELEGATE_TOOL_NAME,
            &json!({"action": "run", "prompt": "long task"}),
            Some("req-sse-1"),
            None,
            None,
        )
        .await;
        server.await.unwrap();
        assert_eq!(res["isError"], false);
        let payload: Value =
            serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["status"], "running");
        assert_eq!(payload["session_id"], "s-42");
    }

    #[tokio::test]
    async fn stdio_cancelled_notification_detaches_delegate_without_sending_cancel_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let saw_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_cancel_srv = saw_cancel.clone();
        let (started_tx, started_rx) = oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let mut started_tx = Some(started_tx);
            loop {
                let accept = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
                let Ok(Ok((mut sock, _))) = accept else { break };
                let saw_cancel_conn = saw_cancel_srv.clone();
                if let Some(tx) = started_tx.take() {
                    let _ = tx.send(());
                }
                tokio::spawn(async move {
                    if let Ok(Some(req)) = read_http_request(&mut sock).await {
                        if let Ok(body) = serde_json::from_slice::<Value>(&req.body) {
                            let action = body.pointer("/params/arguments/action").and_then(Value::as_str);
                            if action == Some("cancel") {
                                saw_cancel_conn.store(true, std::sync::atomic::Ordering::SeqCst);
                                let resp = json_rpc_http_response(
                                    json!({"jsonrpc":"2.0","id":1,"result":tool_json_result(json!({"status":"cancelled"}), false)}),
                                    vec![],
                                );
                                let _ = write_http_response(&mut sock, &resp).await;
                                return;
                            }
                        }
                        // Hold the initial `run` connection open until the client detaches.
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                });
            }
        });

        let (mut stdin_writer, stdin_reader) = tokio::io::duplex(4096);
        let dir = tempfile::tempdir().unwrap();
        let cfg = BridgeCliConfig {
            url: Some(format!("http://{addr}/mcp")),
            token: Some("tok".into()),
            data_dir: dir.path().to_path_buf(),
            internal: true,
            orchestrator_context: None,
        };
        let bridge = tokio::spawn(async move {
            let mut out = Vec::new();
            serve_stdio(BufReader::new(stdin_reader), &mut out, cfg)
                .await
                .unwrap();
        });

        stdin_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"nova_delegate\",\"arguments\":{\"action\":\"run\",\"prompt\":\"build\"}}}\n",
            )
            .await
            .unwrap();
        started_rx.await.unwrap();
        stdin_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":7,\"reason\":\"Request timed out\"}}\n",
            )
            .await
            .unwrap();
        drop(stdin_writer);

        bridge.await.unwrap();
        server.await.unwrap();
        assert!(
            !saw_cancel.load(std::sync::atomic::Ordering::SeqCst),
            "notifications/cancelled on nova_delegate must detach without forwarding action=cancel"
        );
    }
}
