//! Main-webview-only interactive PTYs, retained while the workspace is hidden.
mod agy_model;
pub(crate) mod codex;
pub(crate) mod devin;
use crate::antigravity::accounts::{terminal_account_home, terminal_cli_dir};
use crate::AppState;
use portable_pty::{native_pty_system, Child, ChildKiller, CommandBuilder, MasterPty, PtySize};
use regex::Regex;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
};
use tauri::{ipc::Channel, AppHandle, Emitter, Manager, State, Webview};
const MAX_TERMINALS: usize = 32;
const OUTPUT_WINDOW: usize = 128 * 1024;
/// 供新附着视图回放的历史输出上限；`agy` 等 TUI 靠它重绘当前帧。
const REPLAY_BUFFER_BYTES: usize = 256 * 1024;
const REPLAY_CHUNK_BYTES: usize = 32 * 1024;
/// 次级视图积压超过该值说明对端已卡死（Starlink WS 队列快满），直接解除订阅。
const SECONDARY_MAX_PENDING: usize = 2 * 1024 * 1024;
const INPUT_LIMIT: usize = 64 * 1024;
/// 单次 `terminal_write_prompt` 接受的最大提示词长度（2 MiB）。
const PROMPT_INPUT_LIMIT: usize = 2 * 1024 * 1024;
const WATCHER_ACTIVE_POLL_MS: u64 = 250;
const WATCHER_IDLE_POLL_MS: u64 = 1500;
const WATCHER_IDLE_BACKOFF_TICKS: u32 = 8;
const AGY_MODEL_READY_MAX_WAIT_SECS: u64 = 45;
const DEVIN_LOG_DISCOVER_EMPTY_SECS: u64 = 1;
const DEVIN_LOG_DISCOVER_TRACKED_SECS: u64 = 10;
const DEVIN_LOG_DISCOVER_IDLE_SECS: u64 = 30;
#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TerminalEvent {
    #[cfg(windows)]
    WindowsPty {
        build: Option<u32>,
    },
    Data {
        data: Vec<u8>,
    },
    Exit {
        code: Option<u32>,
    },
    Error {
        message: String,
    },
    /// 视图已挂上会话：随后才是 `Replay`（历史）与持续 `Data`。
    Attached {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "viewerId")]
        viewer_id: u64,
        primary: bool,
    },
    Replay {
        data: Vec<u8>,
    },
    /// 主视图易主（原主视图断开或退出）时通知新的 `subscribers[0]`。
    Role {
        primary: bool,
    },
    /// 慢速副视图因后台长期未 ack 被摘除时通知其待前台恢复后重挂，不误判为进程退出。
    Detached {
        message: String,
    },
}

struct OutputSubscriber {
    viewer_id: u64,
    channel_id: Option<u32>,
    /// 远端（Starlink 客户端）视图：本机只有一个 main webview，新本机视图可以顶掉旧本机视图。
    is_remote: bool,
    pending: usize,
    send: Box<dyn Fn(TerminalEvent) -> Result<(), String> + Send + Sync>,
}

/// 单个锁保护输出背压、回放缓冲与订阅者列表：附着/广播/确认三者的原子性靠它保证。
struct OutputHub {
    closed: bool,
    reaped: bool,
    next_viewer_id: u64,
    replay: VecDeque<u8>,
    subscribers: Vec<OutputSubscriber>,
}

impl Default for OutputHub {
    fn default() -> Self {
        Self {
            closed: false,
            reaped: false,
            next_viewer_id: 1,
            replay: VecDeque::new(),
            subscribers: Vec::new(),
        }
    }
}

/// The PTY holds a weak reference, so cancelling a turn automatically drops its observer.
#[derive(Default)]
pub(crate) struct CliReply {
    tag: String,
    text: Mutex<Option<String>>,
}

impl CliReply {
    pub(crate) fn take(&self) -> Option<String> {
        self.text.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

pub(crate) struct AgyPromptEditorChannel {
    stage_path: PathBuf,
    ack_path: PathBuf,
    lock: Mutex<()>,
}

impl AgyPromptEditorChannel {
    fn new(stage_path: PathBuf, ack_path: PathBuf) -> Self {
        Self {
            stage_path,
            ack_path,
            lock: Mutex::new(()),
        }
    }
}

impl Drop for AgyPromptEditorChannel {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.stage_path);
        let _ = std::fs::remove_file(&self.ack_path);
        let _ = std::fs::remove_file(agy_prompt_abort_path(&self.stage_path));
    }
}

/// A terminal commander can forward only files actually pasted through Nova.
/// Never open a filename supplied by a transcript or scraped from prompt text.
#[derive(Default)]
struct TerminalInputImages {
    pending: Vec<String>,
    current: Vec<String>,
    turn: Option<(usize, i64)>,
}

impl TerminalInputImages {
    fn observe(&mut self, turn: &AgyTurn) {
        let key = (turn.index, turn.prompt_timestamp);
        if self.turn == Some(key) || turn.prompt.starts_with("[后台委派已完成]\n目标：") {
            return;
        }
        self.turn = Some(key);
        self.current.clear();
        if !turn.images.is_empty() || turn.prompt_after_images() != turn.prompt.trim_start() {
            self.current = std::mem::take(&mut self.pending);
        } else {
            self.pending.clear();
        }
    }
}

pub(crate) struct Session {
    reply: Mutex<std::sync::Weak<CliReply>>,
    input_images: Mutex<TerminalInputImages>,
    thread_id: Option<String>,
    cli_kind: Option<TerminalCliKind>,
    alt_screen: bool,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
    last_activity_ms: AtomicI64,
    last_output_ms: AtomicI64,
    last_resize_ms: AtomicI64,
    last_cancel_ms: AtomicI64,
    last_control_reply_ms: AtomicI64,
    output_seq: AtomicU64,
    watcher_notify: tokio::sync::Notify,
    output: Mutex<OutputHub>,
    ready: Condvar,
    size: Mutex<(u16, u16)>,
    /// 防并发重复 nudge（`terminal_redraw`）。
    redrawing: AtomicBool,
    /// 当前是否正在执行提示词写入事务（防止并发重绘/焦点回报穿插吞字或吞回车）。
    prompt_in_flight: AtomicBool,
    /// 同一终端会话内的提示词写入互斥锁（跨桌面与 Starlink 多视图串行化）。
    prompt_tx: tokio::sync::Mutex<()>,
    /// Antigravity CLI 外部编辑器快速提示词注入通道（`Ctrl+G` + `--agy-prompt-editor`）。
    prompt_editor: OnceLock<Arc<AgyPromptEditorChannel>>,
}
impl Session {
    pub(crate) fn watch_reply(&self, tag: String) -> Arc<CliReply> {
        let reply = Arc::new(CliReply { tag, ..Default::default() });
        *self.reply.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&reply);
        reply
    }

    fn observe_turns(&self, turns: &[AgyTurn]) {
        if let Some(turn) = turns.last() {
            self.input_images.lock().unwrap_or_else(|e| e.into_inner()).observe(turn);
        }
        let reply = self.reply.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
        let Some(reply) = reply else { return };
        if let Some(turn) = turns.iter().rev().find(|t| t.prompt_after_images().starts_with(&reply.tag)) {
            *reply.text.lock().unwrap_or_else(|e| e.into_inner()) = turn.conclusion().map(str::to_owned);
        }
    }

    pub(crate) fn is_codex(&self) -> bool {
        self.cli_kind == Some(TerminalCliKind::Codex)
    }
    pub(crate) fn is_devin(&self) -> bool {
        self.cli_kind == Some(TerminalCliKind::Devin)
    }
    pub(crate) fn is_antigravity(&self) -> bool {
        self.cli_kind == Some(TerminalCliKind::Antigravity)
    }
    fn set_prompt_editor(&self, channel: Arc<AgyPromptEditorChannel>) {
        let _ = self.prompt_editor.set(channel);
    }
    fn prompt_editor(&self) -> Option<Arc<AgyPromptEditorChannel>> {
        self.prompt_editor.get().cloned()
    }
    fn touch_activity(&self) {
        self.last_activity_ms
            .store(crate::threads::now_ms(), Ordering::Relaxed);
    }
    fn touch_output_activity(&self) {
        let now = crate::threads::now_ms();
        self.last_activity_ms.store(now, Ordering::Relaxed);
        self.last_output_ms.store(now, Ordering::Relaxed);
        self.output_seq.fetch_add(1, Ordering::Relaxed);
    }
    fn output_seq(&self) -> u64 {
        self.output_seq.load(Ordering::Relaxed)
    }
    fn last_output_ms(&self) -> i64 {
        self.last_output_ms.load(Ordering::Relaxed)
    }
    fn mark_resize(&self) {
        self.last_resize_ms
            .store(crate::threads::now_ms(), Ordering::Relaxed);
    }
    fn mark_cancel_sent(&self) {
        self.last_cancel_ms
            .store(crate::threads::now_ms(), Ordering::Relaxed);
    }
    fn mark_control_reply_sent(&self) {
        self.last_control_reply_ms
            .store(crate::threads::now_ms(), Ordering::Relaxed);
    }
    fn is_prompt_in_flight(&self) -> bool {
        self.prompt_in_flight.load(Ordering::Acquire)
    }
    fn write_guard_remaining_ms(&self, now_ms: i64) -> u64 {
        const ESC_GUARD_MS: i64 = 160;
        const RESIZE_GUARD_MS: i64 = 150;
        const CONTROL_REPLY_GUARD_MS: i64 = 60;
        let wait_since = |ts: i64, guard: i64| -> u64 {
            if ts > 0 {
                (ts.saturating_add(guard).saturating_sub(now_ms)).max(0) as u64
            } else {
                0
            }
        };
        wait_since(self.last_cancel_ms.load(Ordering::Relaxed), ESC_GUARD_MS)
            .max(wait_since(
                self.last_resize_ms.load(Ordering::Relaxed),
                RESIZE_GUARD_MS,
            ))
            .max(wait_since(
                self.last_control_reply_ms.load(Ordering::Relaxed),
                CONTROL_REPLY_GUARD_MS,
            ))
    }
    fn touch_input_activity(&self) {
        self.touch_activity();
        self.watcher_notify.notify_waiters();
    }
    fn idle_ms(&self, now_ms: i64) -> u64 {
        now_ms
            .saturating_sub(self.last_activity_ms.load(Ordering::Relaxed))
            .max(0) as u64
    }
    fn stop(&self) {
        let mut hub = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if hub.closed {
            return;
        }
        hub.closed = true;
        let reaped = hub.reaped;
        self.ready.notify_all();
        // The output thread must drain while process termination/ConPTY close
        // runs. Never hold its flow-control mutex across blocking OS calls.
        drop(hub);
        self.watcher_notify.notify_waiters();
        if !reaped {
            if let Some(pid) = self.pid {
                crate::acp::kill_process_tree(pid);
            }
            let _ = self.killer.lock().unwrap_or_else(|e| e.into_inner()).kill();
        }
        // A startup query may already have reached a now-disposed renderer.
        // Complete that handshake even when no further output is delivered.
        #[cfg(windows)]
        self.finish_cursor_handshake();
    }
    #[cfg(windows)]
    fn finish_cursor_handshake(&self) {
        self.mark_control_reply_sent();
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writer.write_all(b"\x1b[1;1R").and_then(|_| writer.flush());
    }
    fn finish(&self) {
        self.output.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.ready.notify_all();
        self.watcher_notify.notify_waiters();
    }
    fn acknowledge(&self, viewer_id: Option<u64>, bytes: usize) {
        let mut hub = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let target = match viewer_id {
            Some(id) => hub.subscribers.iter_mut().find(|s| s.viewer_id == id),
            None => hub.subscribers.first_mut(),
        };
        if let Some(sub) = target {
            sub.pending = sub.pending.saturating_sub(bytes);
        }
        drop(hub);
        self.ready.notify_all();
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.output.lock().unwrap_or_else(|e| e.into_inner()).closed
    }
    fn current_size(&self) -> (u16, u16) {
        *self.size.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set_size(&self, cols: u16, rows: u16) {
        *self.size.lock().unwrap_or_else(|e| e.into_inner()) = (cols, rows);
    }
    /// 把新视图原子地接上会话：`Attached` + 历史 `Replay` 必须在同一次持锁内完成，
    /// 否则并发读线程的新输出会插到历史之前，造成乱序或丢帧。
    fn attach(
        &self,
        session_id: &str,
        channel_id: Option<u32>,
        is_remote: bool,
        send: Box<dyn Fn(TerminalEvent) -> Result<(), String> + Send + Sync>,
    ) -> Result<(u64, bool), String> {
        let mut hub = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if hub.closed {
            return Err("终端已退出".into());
        }
        if !is_remote {
            // 本机只有一个 main webview：F5 / 切入或退出 Starlink 的重载可能留下
            // 永远收不到回调的僵尸本地视图，它占着 primary 且 pending 满了会卡死读线程。
            let removed_primary = hub.subscribers.first().is_some_and(|sub| !sub.is_remote);
            hub.subscribers.retain(|sub| sub.is_remote);
            if removed_primary {
                if let Some(next) = hub.subscribers.first() {
                    let _ = (next.send)(TerminalEvent::Role { primary: true });
                }
            }
        }
        let viewer_id = hub.next_viewer_id;
        hub.next_viewer_id = hub.next_viewer_id.saturating_add(1);
        let primary = hub.subscribers.is_empty();
        #[cfg(windows)]
        send(TerminalEvent::WindowsPty {
            build: conpty_build_number(),
        })?;
        send(TerminalEvent::Attached {
            session_id: session_id.to_string(),
            viewer_id,
            primary,
        })?;
        if !hub.replay.is_empty() {
            let replay: Vec<u8> = hub.replay.iter().copied().collect();
            for chunk in replay.chunks(REPLAY_CHUNK_BYTES) {
                send(TerminalEvent::Replay {
                    data: chunk.to_vec(),
                })?;
            }
            // 环形截断可能把某个 OSC/DCS/APC 或多行同步输出块切在半截：补一帧极短的
            // 复位序列，否则新 xterm 解析器会一直卡在未闭合状态。
            send(TerminalEvent::Replay {
                data: b"\x1b\\\x1b[?2026l\x1b[0m".to_vec(),
            })?;
        }
        hub.subscribers.push(OutputSubscriber {
            viewer_id,
            channel_id,
            is_remote,
            pending: 0,
            send,
        });
        drop(hub);
        self.ready.notify_all();
        Ok((viewer_id, primary))
    }
    fn detach_matching(&self, matches: impl Fn(&OutputSubscriber) -> bool) {
        let mut hub = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let was_primary = hub.subscribers.first().is_some_and(&matches);
        let before = hub.subscribers.len();
        hub.subscribers.retain(|sub| !matches(sub));
        if hub.subscribers.len() != before && was_primary {
            if let Some(next) = hub.subscribers.first() {
                let _ = (next.send)(TerminalEvent::Role { primary: true });
            }
        }
        drop(hub);
        self.ready.notify_all();
    }
    fn detach_viewer(&self, viewer_id: u64) {
        self.detach_matching(|sub| sub.viewer_id == viewer_id);
    }
    fn detach_by_channel_ids(&self, channel_ids: &HashSet<u32>) {
        self.detach_matching(|sub| sub.channel_id.is_some_and(|id| channel_ids.contains(&id)));
    }
    fn broadcast(&self, event: TerminalEvent, clear: bool) {
        let mut hub = self.output.lock().unwrap_or_else(|e| e.into_inner());
        for sub in &hub.subscribers {
            let _ = (sub.send)(event.clone());
        }
        if clear {
            hub.subscribers.clear();
        }
        drop(hub);
        self.ready.notify_all();
    }
    pub(crate) fn write_bytes(&self, data: &[u8]) -> Result<(), String> {
        if self.is_closed() {
            return Err("终端已关闭".into());
        }
        self.touch_input_activity();
        let mut writer = self.writer.lock().map_err(|e| e.to_string())?;
        writer
            .write_all(data)
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())
    }
}
/// Wait independently of the output reader. ConPTY does not send EOF until the
/// pseudoconsole is closed; waiting for EOF before dropping the master deadlocks.
/// Keep draining output concurrently with ClosePseudoConsole on Windows 10.
fn wait_for_exit(mut child: Box<dyn Child + Send + Sync>, session: &Session) -> Option<u32> {
    let code = child.wait().ok().map(|status| status.exit_code());
    session
        .output
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reaped = true;
    #[cfg(windows)]
    {
        let master = session
            .master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(master); // Never close the pseudoconsole under a mutex or on the reader.
    }
    code
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalCliKind {
    Antigravity,
    Devin,
    Codex,
}

impl TerminalCliKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Devin => "devin",
            Self::Codex => "codex",
        }
    }

    fn done_notification(self, is_error: bool) -> &'static str {
        match (self, is_error) {
            (Self::Antigravity, true) => "反重力 CLI 执行出错",
            (Self::Antigravity, false) => "反重力 CLI 已完成",
            (Self::Devin, true) => "Devin CLI 执行出错",
            (Self::Devin, false) => "Devin CLI 已完成",
            (Self::Codex, true) => "Codex CLI 执行出错",
            (Self::Codex, false) => "Codex CLI 已完成",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionRuntimeInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub running: bool,
    pub task_count: u64,
    pub subagent_count: u64,
    pub idle_ms: u64,
    pub has_child_process: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgyAgentPhase {
    Idle,
    Working,
    ToolUse,
    Reviewing,
    Error,
}

impl AgyAgentPhase {
    pub fn is_running(self) -> bool {
        matches!(self, Self::Working | Self::ToolUse | Self::Reviewing)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::ToolUse => "tool_use",
            Self::Reviewing => "reviewing",
            Self::Error => "error",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Reviewing => 4,
            Self::ToolUse => 3,
            Self::Working => 2,
            Self::Error => 1,
            Self::Idle => 0,
        }
    }

    fn max_phase(self, other: Self) -> Self {
        if other.priority() > self.priority() {
            other
        } else {
            self
        }
    }
}

#[derive(Clone, Debug)]
struct AgySessionState {
    thread_id: String,
    cli_kind: TerminalCliKind,
    phase: AgyAgentPhase,
    started_at: Option<i64>,
    task_count: Option<u64>,
    subagent_count: Option<u64>,
    coordinator_busy: bool,
    has_swarm: bool,
    model_label: Option<String>,
    turn_cancelled: bool,
}

#[derive(Clone, Debug, Default)]
struct AgyLiveStateUpdate {
    task_count: Option<u64>,
    subagent_count: Option<u64>,
    coordinator_busy: Option<bool>,
    has_swarm: Option<bool>,
    model_label: Option<String>,
    turn_cancelled: Option<bool>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCliRuntimeState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_count: Option<u64>,
    pub coordinator_busy: bool,
    pub has_swarm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_label: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_cancelled: bool,
}

// If the origin was reclaimed (or is a legacy CLI), only an unambiguous replacement is safe.
fn select_callback_pty<'a>(live: impl Iterator<Item = &'a str>, origin: Option<&str>) -> Option<&'a str> {
    let mut count = 0;
    let mut candidate = None;
    for id in live {
        if Some(id) == origin {
            return Some(id);
        }
        count += 1;
        candidate = Some(id);
    }
    candidate.filter(|_| count == 1)
}

#[derive(Clone, Default)]
pub struct TerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    agy_states: Arc<Mutex<HashMap<String, AgySessionState>>>,
    /// 同一 thread 的 terminal_create 串行化：避免并发重复拉起 `agy --resume`。
    creating_threads: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// 终端创建与存储清理互斥：读锁允许并发启动终端，写锁在无活跃终端时保护 profile/日志清理。
    storage_gate: Arc<tokio::sync::RwLock<()>>,
}
impl TerminalManager {
    pub(crate) fn active_terminal_snapshot(&self) -> (HashSet<String>, bool) {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids = HashSet::with_capacity(map.len());
        let mut any_live = false;
        for (id, session) in map.iter() {
            ids.insert(id.clone());
            if !session.is_closed() {
                any_live = true;
            }
        }
        drop(map);
        let any_agy_running = self
            .agy_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|s| s.phase.is_running());
        let creating_now = self.storage_gate.try_write().is_err();
        (ids, any_live || any_agy_running || creating_now)
    }

    pub(crate) fn try_lock_storage_maintenance(
        &self,
    ) -> Option<(tokio::sync::OwnedRwLockWriteGuard<()>, HashSet<String>, bool)> {
        let guard = self.storage_gate.clone().try_write_owned().ok()?;
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids = HashSet::with_capacity(map.len());
        let mut any_live = false;
        for (id, session) in map.iter() {
            ids.insert(id.clone());
            if !session.is_closed() {
                any_live = true;
            }
        }
        drop(map);
        let any_agy_running = self
            .agy_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|s| s.phase.is_running());
        Some((guard, ids, any_live || any_agy_running))
    }

    pub(crate) async fn lock_thread_create(&self, thread_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = self.creating_threads.lock().unwrap_or_else(|e| e.into_inner());
            gates
                .entry(thread_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        gate.lock_owned().await
    }
    fn find_live_session_for_thread(&self, thread_id: &str) -> Option<(String, Arc<Session>)> {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .find(|(_, s)| s.thread_id.as_deref() == Some(thread_id) && !s.is_closed())
            .map(|(id, s)| (id.clone(), s.clone()))
    }
    /// Starlink 远端断开时解除对应 channel 的订阅，让回放缓冲继续供重连使用。
    pub fn detach_by_channel_ids(&self, channel_ids: &[u32]) {
        if channel_ids.is_empty() {
            return;
        }
        let ids: HashSet<u32> = channel_ids.iter().copied().collect();
        let sessions: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.detach_by_channel_ids(&ids);
        }
    }
    pub fn detach_viewer(&self, id: &str, viewer_id: u64) -> Result<(), String> {
        self.get(id)?.detach_viewer(viewer_id);
        Ok(())
    }
    /// 切入 Starlink / 重载前摘掉本机遗留视图：旧 webview 即将消失，不能再占着 primary。
    pub fn detach_local_viewers(&self) {
        let sessions: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.detach_matching(|sub| !sub.is_remote);
        }
    }
    pub fn is_thread_running(&self, thread_id: &str) -> bool {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .values()
            .any(|s| s.thread_id == thread_id && s.phase.is_running())
    }
    pub fn thread_phase(&self, thread_id: &str) -> Option<AgyAgentPhase> {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .values()
            .filter(|s| s.thread_id == thread_id)
            .map(|s| s.phase)
            .reduce(AgyAgentPhase::max_phase)
    }
    pub fn thread_task_count(&self, thread_id: &str) -> Option<u64> {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        let mut saw_any = false;
        let mut total = 0u64;
        for s in states.values().filter(|s| s.thread_id == thread_id) {
            if let Some(count) = s.task_count {
                saw_any = true;
                total = total.saturating_add(count);
            }
        }
        saw_any.then_some(total)
    }
    pub fn thread_subagent_count(&self, thread_id: &str) -> Option<u64> {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        let mut saw_any = false;
        let mut total = 0u64;
        for s in states.values().filter(|s| s.thread_id == thread_id) {
            if let Some(count) = s.subagent_count {
                saw_any = true;
                total = total.saturating_add(count);
            }
        }
        saw_any.then_some(total)
    }
    pub fn thread_coordinator_busy(&self, thread_id: &str) -> bool {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .values()
            .any(|s| s.thread_id == thread_id && s.coordinator_busy)
    }
    pub(crate) fn is_session_coordinator_busy(&self, session_id: &str) -> Option<bool> {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .get(session_id)
            .map(|s| s.phase.is_running() && s.coordinator_busy)
    }
    pub fn thread_has_swarm(&self, thread_id: &str) -> bool {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .values()
            .any(|s| s.thread_id == thread_id && s.has_swarm)
    }
    pub fn thread_started_at(&self, thread_id: &str) -> Option<i64> {
        let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .values()
            .filter(|s| s.thread_id == thread_id && s.phase.is_running())
            .filter_map(|s| s.started_at)
            .min()
    }
    fn set_session_agy_state(
        &self,
        session_id: &str,
        thread_id: &str,
        cli_kind: TerminalCliKind,
        phase: AgyAgentPhase,
        update: AgyLiveStateUpdate,
    ) -> (bool, bool, bool, AgySessionState) {
        let mut states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        let was_running = states
            .values()
            .any(|s| s.thread_id == thread_id && s.phase.is_running());
        let prev = states.get(session_id).cloned();
        let next_task_count = update.task_count.or_else(|| prev.as_ref().and_then(|s| s.task_count));
        let next_subagent_count = update
            .subagent_count
            .or_else(|| prev.as_ref().and_then(|s| s.subagent_count));
        let next_coordinator_busy = update
            .coordinator_busy
            .unwrap_or_else(|| phase.is_running() && next_subagent_count.unwrap_or(0) == 0 && next_task_count.unwrap_or(0) == 0);
        let next_has_swarm = update
            .has_swarm
            .unwrap_or_else(|| prev.as_ref().is_some_and(|s| s.has_swarm));
        let next_model_label = update
            .model_label
            .or_else(|| prev.as_ref().and_then(|s| s.model_label.clone()));
        let next_turn_cancelled = if phase.is_running() {
            false
        } else {
            update
                .turn_cancelled
                .unwrap_or_else(|| prev.as_ref().is_some_and(|s| s.turn_cancelled))
        };
        let changed = prev.as_ref().map(|s| s.phase) != Some(phase)
            || prev.as_ref().and_then(|s| s.task_count) != next_task_count
            || prev.as_ref().and_then(|s| s.subagent_count) != next_subagent_count
            || prev.as_ref().map(|s| s.coordinator_busy) != Some(next_coordinator_busy)
            || prev.as_ref().map(|s| s.has_swarm) != Some(next_has_swarm)
            || prev.as_ref().and_then(|s| s.model_label.as_deref()) != next_model_label.as_deref()
            || prev.as_ref().map(|s| s.turn_cancelled) != Some(next_turn_cancelled);
        let started_at = if phase.is_running() {
            prev.and_then(|s| s.started_at)
                .or_else(|| Some(crate::threads::now_ms()))
        } else {
            None
        };
        let next_state = AgySessionState {
            thread_id: thread_id.to_string(),
            cli_kind,
            phase,
            started_at,
            task_count: next_task_count,
            subagent_count: next_subagent_count,
            coordinator_busy: next_coordinator_busy,
            has_swarm: next_has_swarm,
            model_label: next_model_label,
            turn_cancelled: next_turn_cancelled,
        };
        states.insert(session_id.to_string(), next_state.clone());
        let now_running = states
            .values()
            .any(|s| s.thread_id == thread_id && s.phase.is_running());
        (was_running, now_running, changed, next_state)
    }
    #[cfg(test)]
    fn set_session_agy_phase(
        &self,
        session_id: &str,
        thread_id: &str,
        cli_kind: TerminalCliKind,
        phase: AgyAgentPhase,
        task_count_update: Option<u64>,
    ) -> (bool, bool, bool, Option<u64>) {
        let (was_running, now_running, changed, next) = self.set_session_agy_state(
            session_id,
            thread_id,
            cli_kind,
            phase,
            AgyLiveStateUpdate {
                task_count: task_count_update,
                ..Default::default()
            },
        );
        (was_running, now_running, changed, next.task_count)
    }
    fn remove_session_agy_state(&self, session_id: &str) -> Option<(String, TerminalCliKind, bool, bool)> {
        let mut states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
        let prev = states.remove(session_id)?;
        let was_running = prev.phase.is_running()
            || states
                .values()
                .any(|s| s.thread_id == prev.thread_id && s.phase.is_running());
        let now_running = states
            .values()
            .any(|s| s.thread_id == prev.thread_id && s.phase.is_running());
        Some((prev.thread_id, prev.cli_kind, was_running, now_running))
    }
    fn apply_cli_state(
        &self,
        app: &AppHandle,
        session_id: &str,
        thread_id: &str,
        cli_kind: TerminalCliKind,
        phase: AgyAgentPhase,
        update: AgyLiveStateUpdate,
    ) {
        let (was_running, now_running, changed, next) =
            self.set_session_agy_state(session_id, thread_id, cli_kind, phase, update);
        if changed {
            let mut payload = serde_json::json!({
                "threadId": thread_id,
                "sessionId": session_id,
                "state": phase.as_str(),
                "coordinatorBusy": next.coordinator_busy,
                "hasSwarm": next.has_swarm,
            });
            if let Some(count) = next.task_count {
                payload["taskCount"] = serde_json::json!(count);
            }
            if let Some(count) = next.subagent_count {
                payload["subagentCount"] = serde_json::json!(count);
            }
            if let Some(ref model) = next.model_label {
                payload["modelLabel"] = serde_json::json!(model);
            }
            if next.turn_cancelled {
                payload["turnCancelled"] = serde_json::json!(true);
            }
            let _ = app.emit(EV_TERMINAL_AGY_STATE, payload);
        }
        if was_running != now_running {
            let stop_reason = if now_running {
                None
            } else if phase == AgyAgentPhase::Error {
                Some("error")
            } else if next.turn_cancelled {
                Some("cancelled")
            } else {
                Some("end_turn")
            };
            emit_agy_turn_transition(app, thread_id, cli_kind, now_running, stop_reason);
        }
    }
    fn apply_cli_phase(
        &self,
        app: &AppHandle,
        session_id: &str,
        thread_id: &str,
        cli_kind: TerminalCliKind,
        phase: AgyAgentPhase,
    ) {
        self.apply_cli_state(
            app,
            session_id,
            thread_id,
            cli_kind,
            phase,
            AgyLiveStateUpdate::default(),
        );
    }
    fn apply_agy_state(
        &self,
        app: &AppHandle,
        session_id: &str,
        thread_id: &str,
        phase: AgyAgentPhase,
        update: AgyLiveStateUpdate,
    ) {
        self.apply_cli_state(
            app,
            session_id,
            thread_id,
            TerminalCliKind::Antigravity,
            phase,
            update,
        );
    }
    fn clear_agy_session(&self, app: &AppHandle, session_id: &str) {
        let Some((thread_id, cli_kind, was_running, now_running)) =
            self.remove_session_agy_state(session_id)
        else {
            return;
        };
        let fallback_state = self
            .thread_phase(&thread_id)
            .map(|p| p.as_str())
            .unwrap_or("idle");
        let fallback_task_count = self.thread_task_count(&thread_id).unwrap_or(0);
        let fallback_subagent_count = self.thread_subagent_count(&thread_id).unwrap_or(0);
        let fallback_coordinator_busy = self.thread_coordinator_busy(&thread_id);
        let fallback_has_swarm = self.thread_has_swarm(&thread_id);
        let _ = app.emit(
            EV_TERMINAL_AGY_STATE,
            serde_json::json!({
                "threadId": &thread_id,
                "sessionId": session_id,
                "state": fallback_state,
                "taskCount": fallback_task_count,
                "subagentCount": fallback_subagent_count,
                "coordinatorBusy": fallback_coordinator_busy,
                "hasSwarm": fallback_has_swarm,
            }),
        );
        if was_running && !now_running {
            emit_agy_turn_transition(app, &thread_id, cli_kind, false, Some("cancelled"));
        }
    }
    fn get(&self, id: &str) -> Result<Arc<Session>, String> {
        self.sessions
            .lock()
            .map_err(|e| e.to_string())?
            .get(id)
            .cloned()
            .ok_or_else(|| "终端已关闭".into())
    }
    pub(crate) fn commander_images(&self, tid: &str, pty: &str) -> Option<(usize, i64, Vec<String>)> {
        let session = self.get(pty).ok()?;
        if session.thread_id.as_deref() != Some(tid) || session.is_closed() {
            return None;
        }
        let images = session.input_images.lock().ok()?;
        let (index, ts) = images.turn?;
        (!images.current.is_empty()).then(|| (index, ts, images.current.clone()))
    }
    pub fn close_all(&self) {
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in sessions {
            session.stop();
        }
    }
    fn close(&self, id: &str) -> Result<(), String> {
        let session = self.sessions.lock().map_err(|e| e.to_string())?.remove(id);
        if let Some(session) = session {
            session.stop();
        }
        Ok(())
    }
    pub fn has_live_session_for_thread(&self, thread_id: &str) -> bool {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .any(|s| s.thread_id.as_deref() == Some(thread_id) && !s.is_closed())
    }
    pub(crate) fn idle_callback_pty(
        &self,
        thread_id: &str,
        origin: Option<&str>,
    ) -> Option<(String, Arc<Session>)> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let live = sessions.iter()
            .filter(|(_, s)| s.thread_id.as_deref() == Some(thread_id) && s.cli_kind.is_some() && !s.is_closed())
            .map(|(id, _)| id.as_str());
        let id = select_callback_pty(live, origin)?;
        let target = (id.to_owned(), sessions.get(id)?.clone());
        drop(sessions);
        self.pty_is_idle(&target.0).then_some(target)
    }

    pub(crate) fn pty_is_idle(&self, id: &str) -> bool {
        self.agy_states.lock().unwrap_or_else(|e| e.into_inner())
            .get(id).is_some_and(|s| s.phase == AgyAgentPhase::Idle)
    }

    pub fn write_to_thread(&self, thread_id: &str, data: &[u8]) -> Result<(), String> {
        let session = self
            .live_session_for_thread(thread_id)
            .ok_or_else(|| "终端未运行".to_string())?;
        session.write_bytes(data)
    }
    pub(crate) fn live_session_for_thread(&self, thread_id: &str) -> Option<Arc<Session>> {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .find(|s| s.thread_id.as_deref() == Some(thread_id) && !s.is_closed())
            .cloned()
    }
    pub fn close_for_thread(&self, thread_id: &str) {
        let sessions: Vec<_> = {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, s)| s.thread_id.as_deref() == Some(thread_id))
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };
        for session in sessions {
            session.stop();
        }
    }
    /// 返回所有活跃 PTY 会话的运行状态快照，供前端空闲自动回收与 LRU 淘汰决策。
    /// 仅对 `check_shell_children` 指定的普通 Shell 会话做一次进程快照检测子进程，避免无谓开销。
    pub fn runtime_snapshot(
        &self,
        check_shell_children: &HashSet<String>,
    ) -> Vec<TerminalSessionRuntimeInfo> {
        let now = crate::threads::now_ms();
        let sessions: Vec<(String, Arc<Session>)> = {
            let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.iter()
                .filter(|(_, s)| !s.is_closed())
                .map(|(id, s)| (id.clone(), s.clone()))
                .collect()
        };
        let states_snapshot: HashMap<String, AgySessionState> = {
            let states = self.agy_states.lock().unwrap_or_else(|e| e.into_inner());
            states.clone()
        };

        let mut pids_to_check = Vec::new();
        for (id, session) in &sessions {
            if session.cli_kind.is_none() && check_shell_children.contains(id) {
                if let Some(pid) = session.pid {
                    pids_to_check.push(pid);
                }
            }
        }
        let busy_roots = if pids_to_check.is_empty() {
            HashSet::new()
        } else {
            crate::acp::busy_descendant_roots(&pids_to_check)
        };

        sessions
            .into_iter()
            .map(|(id, session)| {
                let state = states_snapshot.get(&id);
                let phase = state.map(|s| s.phase);
                let task_count = state.and_then(|s| s.task_count).unwrap_or(0);
                let subagent_count = state.and_then(|s| s.subagent_count).unwrap_or(0);
                let running = phase.is_some_and(AgyAgentPhase::is_running)
                    || task_count > 0
                    || subagent_count > 0;
                let has_child_process = session.cli_kind.is_none()
                    && session.pid.is_some_and(|pid| busy_roots.contains(&pid));
                TerminalSessionRuntimeInfo {
                    id,
                    thread_id: session.thread_id.clone(),
                    cli_kind: session.cli_kind.map(|k| k.as_str().to_string()),
                    phase: phase.map(|p| p.as_str().to_string()),
                    running,
                    task_count,
                    subagent_count,
                    idle_ms: session.idle_ms(now),
                    has_child_process,
                }
            })
            .collect()
    }
}
pub(crate) fn require_main(webview: &Webview) -> Result<(), String> {
    let url = webview.url().map_err(|e| e.to_string())?;
    let local = url.scheme() == "tauri"
        || (matches!(url.scheme(), "http" | "https")
            && matches!(
                url.host_str(),
                Some("tauri.localhost" | "localhost" | "127.0.0.1" | "[::1]")
            ));
    if webview.label() != "main" || !local {
        return Err("此操作仅允许本地主界面访问".into());
    }
    Ok(())
}
/// 该 Channel 是否属于 Starlink 远端客户端（而不是本机 main webview）。
fn is_remote_channel(app: &AppHandle, channel_id: u32) -> bool {
    app.try_state::<crate::starlink::StarlinkState>()
        .is_some_and(|state| state.host.is_remote_channel(channel_id))
}

fn size(cols: u16, rows: u16) -> Result<PtySize, String> {
    if !(1..=1000).contains(&cols) || !(1..=1000).contains(&rows) {
        return Err("终端尺寸必须为 1–1000 行/列".into());
    }
    Ok(PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    })
}
fn resolve_shell_and_args(
    default_shell: &str,
    default_args: &[String],
    config: Option<&crate::threads::TerminalSessionConfig>,
) -> (String, Vec<String>) {
    match config {
        Some(cfg) if !cfg.shell.trim().is_empty() => (cfg.shell.trim().to_owned(), cfg.args.clone()),
        Some(cfg) if !cfg.args.is_empty() => (default_shell.to_owned(), cfg.args.clone()),
        _ => (default_shell.to_owned(), default_args.to_vec()),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCreateResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init_command: Option<String>,
    /// 该会话启用了 TUI altscreen（如反重力 CLI 的 `altScreenMode: "always"`）。
    /// Windows ConPTY 会吞掉 `\x1b[?1049h` 与 `\x1b[?1000h`，前端据此禁用冗余 scrollback 并在无原生鼠标追踪时桥接滚轮。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alt_screen: bool,
    /// 可自动 `--resume` 续聊的托管 CLI 类型（`"antigravity"` / `"devin"`），普通 Shell 为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer_id: Option<u64>,
    /// 复用了已在该会话上运行的 PTY（未重新拉起 CLI）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reused: bool,
    #[serde(default)]
    pub primary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalAttachResult {
    pub session_id: String,
    pub viewer_id: u64,
    pub primary: bool,
    pub alt_screen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_kind: Option<&'static str>,
    pub cols: u16,
    pub rows: u16,
}

const AGY_LOG_ENV_VAR: &str = "NOVA_AGY_LOG_FILE";
const AGY_SETTINGS_ENV_VAR: &str = "NOVA_AGY_SETTINGS_FILE";
const AGY_STATE_FILE_ENV_VAR: &str = "NOVA_AGY_STATE_FILE";
const AGY_TITLE_CMD_ENV_VAR: &str = "NOVA_AGY_TITLE_CMD";
const AGY_TITLE_EXE_ENV_VAR: &str = "NOVA_AGY_TITLE_EXE";
const AGY_PROMPT_EDITOR_FLAG: &str = "--agy-prompt-editor";
const AGY_PROMPT_STAGE_ENV_VAR: &str = "NOVA_AGY_PROMPT_STAGE_FILE";
const AGY_PROMPT_ACK_ENV_VAR: &str = "NOVA_AGY_PROMPT_ACK_FILE";
const AGY_PROMPT_ORIG_EDITOR_ENV_VAR: &str = "NOVA_AGY_ORIG_EDITOR";
const AGY_PROMPT_ORIG_VISUAL_ENV_VAR: &str = "NOVA_AGY_ORIG_VISUAL";
const AGY_PROMPT_STAGE_MAX_AGE_SECS: u64 = 15;
const AGY_PROMPT_ABORT_MAX_AGE_SECS: u64 = 5;
const AGY_PROMPT_EDITOR_MIN_BYTES: usize = 192;
const AGY_PROMPT_EDITOR_MIN_NEWLINES: usize = 2;
const DEVIN_WIRE_LOG_ENV_VAR: &str = "CHISEL_ACP_WIRE_LOG";
pub const EV_TERMINAL_AGY_STATE: &str = "terminal:agy-state";
pub const EV_TERMINAL_AGY_PROMPTS: &str = "terminal:agy-prompts";
pub const EV_TERMINAL_AGY_TURNS: &str = "terminal:agy-turns";
pub const EV_TERMINAL_AGY_SWARM: &str = "terminal:agy-swarm";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyUserPrompt {
    pub index: usize,
    pub text: String,
    pub timestamp: i64,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AgyAskStatus {
    Pending,
    Answered,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyAskQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub is_multi_select: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyAskBlock {
    pub id: String,
    pub step_index: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    pub questions: Vec<AgyAskQuestion>,
    pub status: AgyAskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyTurnResponse {
    pub step_index: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyBackgroundTask {
    pub id: String,
    pub short_id: String,
    pub command: String,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgySwarmMember {
    pub name: String,
    pub role: String,
    pub state: String,
    pub is_aux: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post_time: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgySwarmPostPreview {
    pub seq: u64,
    pub agent: String,
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgySwarmState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_line: Option<String>,
    pub post_count: u64,
    pub active_workers: u64,
    pub total_workers: u64,
    pub members: Vec<AgySwarmMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_post: Option<AgySwarmPostPreview>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyProcessLocation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyProcessItem {
    pub id: String,
    pub step_index: u64,
    /// `"thought"` | `"tool"` | `"note"`
    pub item_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub title: String,
    /// `"in_progress"` | `"completed"` | `"failed"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<AgyProcessLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyTurn {
    pub index: usize,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    pub prompt_timestamp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_timestamp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responses: Vec<AgyTurnResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<AgyAskBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_tasks: Vec<AgyBackgroundTask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_items: Vec<AgyProcessItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
}

impl AgyTurn {
    /// Codex can put image placeholders before the turn tag. Do not match
    /// tags quoted later in a manual prompt or another turn's response.
    pub(crate) fn prompt_after_images(&self) -> &str {
        let mut text = self.prompt.trim_start();
        loop {
            if let Some(rest) = text.strip_prefix("[图片]") {
                text = rest.trim_start();
            } else if let Some((_, rest)) = text.strip_prefix("[Image #")
                .and_then(|s| s.split_once(']'))
                .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                text = rest.trim_start();
            } else {
                return text;
            }
        }
    }

    pub(crate) fn conclusion(&self) -> Option<&str> {
        self.response.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .or_else(|| self.responses.iter().rev().map(|r| r.text.trim()).find(|s| !s.is_empty()))
    }
}

/// Antigravity CLI `title` 状态回调子模式（`nova --agy-state-sink`）：
/// 从 stdin 读取 CLI 推送的 JSON 状态快照并原子写入 `NOVA_AGY_STATE_FILE`，不输出任何内容。
pub fn maybe_run_agy_state_sink() -> bool {
    if !std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--agy-state-sink")
    {
        return false;
    }
    let Some(state_path) = std::env::var_os(AGY_STATE_FILE_ENV_VAR)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    else {
        return true;
    };
    let mut buf = Vec::new();
    if std::io::stdin()
        .take(256 * 1024)
        .read_to_end(&mut buf)
        .is_err()
        || buf.iter().all(|b| b.is_ascii_whitespace())
    {
        return true;
    }
    if let Some(parent) = state_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut tmp_os = state_path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_os);
    if std::fs::write(&tmp_path, &buf).is_ok() {
        if std::fs::rename(&tmp_path, &state_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::write(&state_path, &buf);
        }
    } else {
        let _ = std::fs::write(&state_path, &buf);
    }
    true
}

fn agy_prompt_abort_path(stage_path: &Path) -> PathBuf {
    let mut os = stage_path.as_os_str().to_os_string();
    os.push(".abort");
    PathBuf::from(os)
}

fn consume_fresh_agy_prompt_abort(stage_path: &Path) -> bool {
    let abort_path = agy_prompt_abort_path(stage_path);
    let Ok(meta) = std::fs::metadata(&abort_path) else {
        return false;
    };
    let fresh = meta
        .modified()
        .ok()
        .and_then(|ts| std::time::SystemTime::now().duration_since(ts).ok())
        .is_none_or(|age| age.as_secs() <= AGY_PROMPT_ABORT_MAX_AGE_SECS);
    let _ = std::fs::remove_file(&abort_path);
    fresh
}

/// 原子认领并消费一次 Nova 暂存的 `agy` 提示词：仅当暂存文件存在且在有效期（15 秒）内时
/// 追加写入 `agy` 打开的临时编辑文件并落盘 ack；返回 `Ok(true)` 表示已完成快速注入，
/// 返回 `Ok(false)` 表示当前属于用户手动触发（应透传给原编辑器）。
fn try_consume_staged_agy_prompt(
    target_path: &Path,
    stage_path: &Path,
    ack_path: Option<&Path>,
) -> Result<bool, String> {
    let meta = match std::fs::metadata(stage_path) {
        Ok(meta) if meta.is_file() => meta,
        _ => return Ok(false),
    };
    let fresh = meta
        .modified()
        .ok()
        .and_then(|ts| std::time::SystemTime::now().duration_since(ts).ok())
        .is_none_or(|age| age.as_secs() <= AGY_PROMPT_STAGE_MAX_AGE_SECS);
    let mut claim_os = stage_path.as_os_str().to_os_string();
    claim_os.push(format!(".claim.{}", std::process::id()));
    let claim_path = PathBuf::from(claim_os);
    if std::fs::rename(stage_path, &claim_path).is_err() {
        return Ok(false);
    }
    if !fresh {
        let _ = std::fs::remove_file(&claim_path);
        return Ok(false);
    }
    let staged = std::fs::read_to_string(&claim_path)
        .map_err(|e| format!("读取暂存提示词失败：{e}"))?;
    let _ = std::fs::remove_file(&claim_path);
    let existing = std::fs::read_to_string(target_path).unwrap_or_default();
    let combined = if existing.is_empty() {
        staged
    } else {
        format!("{existing}{staged}")
    };
    std::fs::write(target_path, combined.as_bytes())
        .map_err(|e| format!("写入提示词编辑文件失败：{e}"))?;
    if let Some(ack) = ack_path {
        let payload = format!("{}\n", std::process::id());
        let mut tmp_os = ack.as_os_str().to_os_string();
        tmp_os.push(format!(".tmp.{}", std::process::id()));
        let tmp_path = PathBuf::from(tmp_os);
        if std::fs::write(&tmp_path, payload.as_bytes()).is_err()
            || std::fs::rename(&tmp_path, ack).is_err()
        {
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::write(ack, payload.as_bytes());
        }
    }
    Ok(true)
}

fn resolve_fallback_editor(editor_spec: Option<&str>) -> (String, Vec<String>) {
    let tokens = editor_spec
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(AGY_PROMPT_EDITOR_FLAG))
        .map(split_shell_tokens)
        .unwrap_or_default();
    if let Some((first, rest)) = tokens.split_first() {
        (first.clone(), rest.to_vec())
    } else if cfg!(windows) {
        ("notepad.exe".to_string(), Vec::new())
    } else {
        ("vi".to_string(), Vec::new())
    }
}

fn spawn_fallback_editor(editor_spec: Option<&str>, extra_args: &[std::ffi::OsString]) -> i32 {
    let (program, preset_args) = resolve_fallback_editor(editor_spec);
    match std::process::Command::new(&program)
        .args(&preset_args)
        .args(extra_args)
        .status()
    {
        Ok(status) => status.code().unwrap_or(0),
        Err(err) => {
            eprintln!("[nova] launch fallback editor `{program}` failed: {err}");
            1
        }
    }
}

/// Antigravity CLI 外部编辑器快速提示词注入子模式（`nova --agy-prompt-editor <file>`）：
/// - 当 Nova 刚为本会话暂存了长提示词时，将暂存内容原子合并写入 `<file>`、落盘 ack 并立刻退出（百毫秒级）；
/// - 当用户自己在终端中按 `Ctrl+G` 或 `/open` 时（无暂存文件），透明透传给原 `$EDITOR` / `$VISUAL` / 系统默认编辑器。
pub fn maybe_run_agy_prompt_editor() -> bool {
    if !std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == AGY_PROMPT_EDITOR_FLAG)
    {
        return false;
    }
    let extra_args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
    if let (Some(target_arg), Some(stage_path)) = (
        extra_args.last(),
        std::env::var_os(AGY_PROMPT_STAGE_ENV_VAR)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty()),
    ) {
        let ack_path = std::env::var_os(AGY_PROMPT_ACK_ENV_VAR)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        match try_consume_staged_agy_prompt(Path::new(target_arg), &stage_path, ack_path.as_deref())
        {
            Ok(true) => return true,
            Ok(false) => {
                // 若主进程刚刚超时撤销了一次 Ctrl+G 注入并改走回退路径，迟到的子进程直接静默退出，
                // 绝不弹出记事本/外部编辑器打扰用户。
                if consume_fresh_agy_prompt_abort(&stage_path) {
                    return true;
                }
            }
            Err(err) => {
                eprintln!("[nova] agy prompt editor inject failed: {err}");
                std::process::exit(1);
            }
        }
    }
    let orig_editor = std::env::var(AGY_PROMPT_ORIG_EDITOR_ENV_VAR)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var(AGY_PROMPT_ORIG_VISUAL_ENV_VAR)
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    let code = spawn_fallback_editor(orig_editor.as_deref(), &extra_args);
    if code != 0 {
        std::process::exit(code);
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgyRawAgentState {
    Idle,
    Working,
    ToolUse,
    Reviewing,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
struct AgyStateSnapshot {
    raw_state: Option<AgyRawAgentState>,
    phase: Option<AgyAgentPhase>,
    conversation_id: Option<String>,
    title: Option<String>,
    quota: Option<serde_json::Value>,
    task_count: u64,
    pending_input_count: u64,
    subagent_count: u64,
    artifact_count: u64,
    coordinator_busy: bool,
    has_swarm_subagent: bool,
    model_label: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AgyWatcherContext {
    active_ask_from_log: bool,
    has_pending_ask_in_turns: bool,
    has_inflight_tool_call: bool,
    turn_cancelled: bool,
    turn_errored: bool,
    resumed_inactive: bool,
}

fn resolve_agy_idle_equivalent_phase(
    task_count: u64,
    subagent_count: u64,
    pending_input_count: u64,
) -> (AgyAgentPhase, bool) {
    if task_count > 0 || subagent_count > 0 {
        (AgyAgentPhase::ToolUse, false)
    } else if pending_input_count > 0 {
        (AgyAgentPhase::Working, true)
    } else {
        (AgyAgentPhase::Idle, false)
    }
}

/// 结合日志与 transcript 上下文解析实时状态快照的有效阶段与协调者忙碌标志：
/// Antigravity CLI >= 1.5.20 在回合结束/取消/冷恢复时若会话存在未审阅产物（`artifact_count > 0`），
/// 会持续汇报 `agent_state: "reviewing"`（对应终端 `N artifact · /artifact to review` 提示，实际已回到 `>` 空闲输入态）。
/// 仅在确实存在待回答 `ask_question` 或回合进行中未完成的工具审批时，才将其提升为阻塞态 `Reviewing`。
/// 当日志已捕获致命 `agent executor error:`（例如第三方额度耗尽 HTTP 429）且无活跃子代理/待处理输入时，
/// 即使仍有后台常驻任务（如 `vite` dev server，导致 `task_count > 0`），也必须收敛为 `Error` 而非永久卡在 `ToolUse`。
fn resolve_agy_effective_state(
    snap: &AgyStateSnapshot,
    ctx: AgyWatcherContext,
) -> Option<(AgyAgentPhase, bool)> {
    let resolve_idle_or_error = || {
        if ctx.turn_errored && snap.subagent_count == 0 && snap.pending_input_count == 0 {
            (AgyAgentPhase::Error, false)
        } else {
            resolve_agy_idle_equivalent_phase(
                snap.task_count,
                snap.subagent_count,
                snap.pending_input_count,
            )
        }
    };
    match snap.raw_state {
        Some(AgyRawAgentState::Working) => Some((AgyAgentPhase::Working, true)),
        Some(AgyRawAgentState::ToolUse) => Some((AgyAgentPhase::ToolUse, true)),
        Some(AgyRawAgentState::Error) => Some((AgyAgentPhase::Error, false)),
        Some(AgyRawAgentState::Idle) => Some(resolve_idle_or_error()),
        Some(AgyRawAgentState::Reviewing) => {
            let has_pending_ask = ctx.active_ask_from_log
                || (!ctx.resumed_inactive
                    && !ctx.turn_cancelled
                    && !ctx.turn_errored
                    && ctx.has_pending_ask_in_turns);
            if has_pending_ask {
                return Some((AgyAgentPhase::Reviewing, true));
            }
            if snap.artifact_count > 0 {
                if !ctx.resumed_inactive
                    && !ctx.turn_cancelled
                    && !ctx.turn_errored
                    && ctx.has_inflight_tool_call
                {
                    Some((AgyAgentPhase::Reviewing, true))
                } else {
                    Some(resolve_idle_or_error())
                }
            } else if ctx.resumed_inactive || ctx.turn_cancelled || ctx.turn_errored {
                Some(resolve_idle_or_error())
            } else {
                Some((AgyAgentPhase::Reviewing, true))
            }
        }
        None => snap.phase.map(|p| (p, snap.coordinator_busy)),
    }
}

fn observe_agy_log_context(text: &str, ctx: &mut AgyWatcherContext) {
    for line in text.lines() {
        if line.contains("GetConversationDetail: found conversation ")
            && line.contains("(active=false)")
        {
            ctx.resumed_inactive = true;
            ctx.active_ask_from_log = false;
            ctx.turn_errored = false;
        }
        if line.contains("Forwarding user message to conversation ")
            || line.contains("Forwarding mid-turn user message immediately to conversation ")
        {
            ctx.resumed_inactive = false;
            ctx.turn_cancelled = false;
            ctx.turn_errored = false;
            ctx.active_ask_from_log = false;
        }
        if line.contains("Surfacing ask_question at step ") {
            ctx.resumed_inactive = false;
            ctx.turn_cancelled = false;
            ctx.turn_errored = false;
            ctx.active_ask_from_log = true;
        }
        if line.contains("AskQuestion response for conversation ") {
            ctx.active_ask_from_log = false;
            ctx.turn_cancelled = false;
            ctx.turn_errored = false;
        }
        if line.contains("AskQuestion cancelled by user")
            || line.contains("Cancelling in-progress response for conversation ")
        {
            ctx.active_ask_from_log = false;
            ctx.turn_cancelled = true;
            ctx.turn_errored = false;
        }
        if line.contains("streamGenerateContent") && line.contains("ResponseID:") {
            ctx.turn_errored = false;
        }
        if line.contains("agent executor error:") || line.contains("SendUserMessage failed:") {
            ctx.active_ask_from_log = false;
            ctx.turn_errored = true;
        }
    }
}

fn is_agy_subagent_active_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "working" | "tool_use" | "in_progress" | "pending" | "starting" | "active"
    )
}

fn is_agy_swarm_aux_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    for base in ["monitor", "narrator"] {
        if lower == base {
            return true;
        }
        if let Some(rest) = lower.strip_prefix(base).and_then(|s| s.strip_prefix('-')) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn is_agy_swarm_aux_role(role: &str) -> bool {
    let lower = role.trim().to_ascii_lowercase();
    if lower.contains("swarm_monitor")
        || lower.contains("stall monitor")
        || lower.contains("swarm_narrator")
        || lower.contains("swarm's narrator")
    {
        return true;
    }
    if let Some(inner) = lower
        .strip_prefix("swarm worker (")
        .and_then(|s| s.strip_suffix(')'))
    {
        return is_agy_swarm_aux_name(inner);
    }
    false
}

fn parse_agy_state_snapshot(text: &str) -> Option<AgyStateSnapshot> {
    let val = serde_json::from_str::<serde_json::Value>(text).ok()?;
    if !val.is_object() {
        return None;
    }
    let task_count = val["task_count"].as_u64().unwrap_or(0);
    let pending_input_count = val["pending_input_count"].as_u64().unwrap_or(0);
    let artifact_count = val["artifact_count"].as_u64().unwrap_or(0);
    let mut subagent_count = 0u64;
    let mut has_swarm_subagent = false;
    if let Some(subagents) = val["subagents"].as_array() {
        for item in subagents {
            let name = item["name"].as_str().unwrap_or("");
            let role = item["role"].as_str().unwrap_or("");
            let status = item["status"].as_str().unwrap_or("");
            let is_aux = is_agy_swarm_aux_name(name) || is_agy_swarm_aux_role(role);
            let is_swarm_worker_role = role
                .trim()
                .to_ascii_lowercase()
                .starts_with("swarm worker (");
            if is_aux || name.eq_ignore_ascii_case("worker") || is_swarm_worker_role {
                has_swarm_subagent = true;
            }
            if !is_aux && is_agy_subagent_active_status(status) {
                subagent_count = subagent_count.saturating_add(1);
            }
        }
    }
    let raw_state = match val["agent_state"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("working") => Some(AgyRawAgentState::Working),
        Some("tool_use") => Some(AgyRawAgentState::ToolUse),
        Some("reviewing") => Some(AgyRawAgentState::Reviewing),
        Some("idle") => Some(AgyRawAgentState::Idle),
        Some("error") => Some(AgyRawAgentState::Error),
        _ => None,
    };
    let (phase, coordinator_busy) = match raw_state {
        Some(AgyRawAgentState::Working) => (Some(AgyAgentPhase::Working), true),
        Some(AgyRawAgentState::ToolUse) => (Some(AgyAgentPhase::ToolUse), true),
        Some(AgyRawAgentState::Reviewing) => {
            if artifact_count == 0 {
                (Some(AgyAgentPhase::Reviewing), true)
            } else {
                let (p, busy) = resolve_agy_idle_equivalent_phase(
                    task_count,
                    subagent_count,
                    pending_input_count,
                );
                (Some(p), busy)
            }
        }
        Some(AgyRawAgentState::Idle) => {
            let (p, busy) = resolve_agy_idle_equivalent_phase(
                task_count,
                subagent_count,
                pending_input_count,
            );
            (Some(p), busy)
        }
        Some(AgyRawAgentState::Error) => (Some(AgyAgentPhase::Error), false),
        None => (None, false),
    };
    let conversation_id = val["conversation_id"]
        .as_str()
        .or_else(|| val["session_id"].as_str())
        .map(str::trim)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .map(|id| id.to_ascii_lowercase());
    let title = val["conversation_title"]
        .as_str()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty());
    let quota = val.get("quota").filter(|v| v.is_object()).cloned();
    let model_label = val["model"]["display_name"]
        .as_str()
        .or_else(|| val["model"]["id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(AgyStateSnapshot {
        raw_state,
        phase,
        conversation_id,
        title,
        quota,
        task_count,
        pending_input_count,
        subagent_count,
        artifact_count,
        coordinator_busy,
        has_swarm_subagent,
        model_label,
    })
}

// 两次 idle 回调之间可能已由日志推进到 working；按文件版本去重，不能按 JSON 内容去重。
fn read_fresh_agy_state(
    path: &Path,
    last_stamp: &mut Option<(Option<std::time::SystemTime>, u64)>,
    closing: bool,
) -> Option<AgyStateSnapshot> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let stamp = (meta.modified().ok(), meta.len());
    if !closing && *last_stamp == Some(stamp) { return None; }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let snapshot = parse_agy_state_snapshot(&text)?;
    *last_stamp = Some(stamp);
    Some(snapshot)
}

fn extract_agy_log_phase_signal(text: &str, seen_any_phase: bool) -> Option<AgyAgentPhase> {
    let mut seen = seen_any_phase;
    let mut next_phase = None;
    for line in text.lines() {
        if !seen
            && (line.contains("CLI ready for user input")
                || line.contains("Full redraw completed (RerenderAll)"))
        {
            seen = true;
            next_phase = Some(AgyAgentPhase::Idle);
        }
        if line.contains("Forwarding user message to conversation ")
            || line.contains("Forwarding mid-turn user message immediately to conversation ")
        {
            seen = true;
            next_phase = Some(AgyAgentPhase::Working);
        }
        if line.contains("Surfacing ask_question at step ") {
            seen = true;
            next_phase = Some(AgyAgentPhase::Reviewing);
        }
        if line.contains("AskQuestion response for conversation ") {
            seen = true;
            next_phase = Some(AgyAgentPhase::Working);
        }
        if line.contains("AskQuestion cancelled by user")
            || line.contains("Cancelling in-progress response for conversation ")
        {
            seen = true;
            next_phase = Some(AgyAgentPhase::Idle);
        }
        if line.contains("agent executor error:") || line.contains("SendUserMessage failed:") {
            seen = true;
            next_phase = Some(AgyAgentPhase::Error);
        }
        if line.contains("streamGenerateContent")
            && line.contains("ResponseID:")
            && next_phase == Some(AgyAgentPhase::Error)
        {
            next_phase = Some(AgyAgentPhase::Working);
        }
    }
    next_phase
}

fn agy_title_command_value() -> &'static str {
    if cfg!(windows) {
        // Windows: agy statusline_runner uses `cmd /c <command>` via Go exec.Command, which
        // escapes quotes inside `<command>`. Keep bare %VAR% here and put the quoted exe in env.
        "%NOVA_AGY_TITLE_CMD%"
    } else {
        "\"$NOVA_AGY_TITLE_EXE\" --agy-state-sink"
    }
}

fn agy_has_custom_editor_or_vim_setting(existing_cli_dir: Option<&Path>) -> bool {
    let Some(cli_dir) = existing_cli_dir else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(cli_dir.join("settings.json")) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let has_editor = val["editor"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    let has_vim = val["vimMode"].as_bool() == Some(true)
        || val["editorMode"]
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("vim"));
    has_editor || has_vim
}

fn agy_prompt_editor_command_value(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    if cfg!(windows) {
        format!("\"{raw}\" {AGY_PROMPT_EDITOR_FLAG}")
    } else {
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\" {AGY_PROMPT_EDITOR_FLAG}")
    }
}

fn apply_agy_prompt_editor_env(command: &mut CommandBuilder, channel: &AgyPromptEditorChannel) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Ok(orig) = std::env::var("EDITOR") {
        if !orig.trim().is_empty() && !orig.contains(AGY_PROMPT_EDITOR_FLAG) {
            command.env(AGY_PROMPT_ORIG_EDITOR_ENV_VAR, orig);
        }
    }
    if let Ok(orig) = std::env::var("VISUAL") {
        if !orig.trim().is_empty() && !orig.contains(AGY_PROMPT_EDITOR_FLAG) {
            command.env(AGY_PROMPT_ORIG_VISUAL_ENV_VAR, orig);
        }
    }
    let editor_cmd = agy_prompt_editor_command_value(&exe);
    command.env("EDITOR", &editor_cmd);
    command.env("VISUAL", &editor_cmd);
    command.env(AGY_PROMPT_STAGE_ENV_VAR, &channel.stage_path);
    command.env(AGY_PROMPT_ACK_ENV_VAR, &channel.ack_path);
}

fn agy_trusted_workspace_paths(cwd: &Path, existing_cli_dir: Option<&Path>) -> Vec<String> {
    let mut paths = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !paths.iter().any(|existing| existing == &candidate) {
            paths.push(candidate);
        }
    };
    if let Some(cli_dir) = existing_cli_dir {
        if let Ok(text) = std::fs::read_to_string(cli_dir.join("settings.json")) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(entries) = val["trustedWorkspaces"].as_array() {
                    for entry in entries {
                        if let Some(item) = entry.as_str() {
                            push_unique(item.to_string());
                        }
                    }
                }
            }
        }
    }
    push_unique(dunce::simplified(cwd).to_string_lossy().into_owned());
    if let Ok(canonical) = dunce::canonicalize(cwd) {
        push_unique(canonical.to_string_lossy().into_owned());
    }
    paths
}

fn write_agy_settings_file(
    path: &Path,
    trusted_workspace: Option<&Path>,
    existing_cli_dir: Option<&Path>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // 使用 agy 的 full screen (altscreen) 渲染模式，避免内联滚动回写与 Windows ConPTY/xterm.js
    // 缓冲不同步导致的重复行与行内覆盖错位；鼠标滚轮滚动与框选复制均由 agy altscreen 原生接管。
    // 同时在会话级 --settings 中预信任用户显式选中的当前工作目录（不写入磁盘 settings.json），
    // 防止新文件夹首次启动时弹出 Workspace Trust 确认框吞掉自动发送的首条消息。
    let mut payload = serde_json::json!({
        "altScreenMode": "always",
        "title": {
            "type": "command",
            "command": agy_title_command_value(),
        }
    });
    if let Some(cwd) = trusted_workspace {
        let trusted = agy_trusted_workspace_paths(cwd, existing_cli_dir);
        if !trusted.is_empty() {
            payload["trustedWorkspaces"] = serde_json::json!(trusted);
        }
    }
    let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

fn apply_agy_state_env(command: &mut CommandBuilder, state_path: &Path) {
    command.env(AGY_STATE_FILE_ENV_VAR, state_path);
    if let Ok(exe) = std::env::current_exe() {
        if cfg!(windows) {
            command.env(
                AGY_TITLE_CMD_ENV_VAR,
                format!("\"{}\" --agy-state-sink", exe.display()),
            );
        } else {
            command.env(AGY_TITLE_EXE_ENV_VAR, exe);
        }
    }
}

fn default_shell_path() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".into())
    }
}

fn effective_shell_name(shell: &str) -> String {
    let resolved = if shell.trim().is_empty() {
        default_shell_path()
    } else {
        shell.trim().to_owned()
    };
    Path::new(&resolved)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&resolved)
        .to_ascii_lowercase()
}

fn shell_env_ref(shell: &str, var: &str) -> String {
    match effective_shell_name(shell).as_str() {
        "cmd" | "cmd.exe" => format!("%{var}%"),
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => format!("$env:{var}"),
        _ => format!("${var}"),
    }
}

fn is_agy_executable(token: &str, configured_path: &str) -> bool {
    let unquoted = token
        .trim()
        .trim_matches('"')
        .trim_matches('\'');
    if unquoted.is_empty() {
        return false;
    }
    let name = Path::new(unquoted)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    if name == "agy" || name == "agy.exe" {
        return true;
    }
    let cfg = configured_path.trim().trim_matches('"').trim_matches('\'');
    if cfg.is_empty() {
        return false;
    }
    if cfg!(windows) {
        if unquoted.eq_ignore_ascii_case(cfg) {
            return true;
        }
        let cfg_name = Path::new(cfg)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cfg)
            .to_ascii_lowercase();
        !cfg_name.is_empty() && name == cfg_name
    } else {
        unquoted == cfg
    }
}

fn split_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let first = s.chars().next()?;
    if first == '"' || first == '\'' {
        let idx = first.len_utf8();
        for (offset, ch) in s[idx..].char_indices() {
            if ch == first {
                let end = idx + offset + ch.len_utf8();
                return Some((&s[..end], &s[end..]));
            }
        }
        Some((s, ""))
    } else {
        let end = s
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        Some((&s[..end], &s[end..]))
    }
}

fn is_agy_non_interactive_tail(tail: &str) -> bool {
    let tokens = split_shell_tokens(tail);
    let Some(first) = tokens.first() else {
        return false;
    };
    if matches!(
        first.as_str(),
        "acp"
            | "agent"
            | "agents"
            | "changelog"
            | "help"
            | "install"
            | "mcp"
            | "mic-serve"
            | "models"
            | "plugin"
            | "plugins"
            | "remote-control"
            | "update"
    ) {
        return true;
    }
    tokens.iter().any(|tok| {
        matches!(
            tok.as_str(),
            "-p" | "--print" | "--prompt" | "-h" | "--help" | "-v" | "--version"
        ) || tok.starts_with("--print=")
            || tok.starts_with("--prompt=")
    })
}

fn split_interactive_command<'a>(line: &'a str) -> Option<(&'a str, &'a str, &'a str, &'a str)> {
    let trimmed_start = line.trim_start();
    let indent = &line[..line.len() - trimmed_start.len()];
    let (prefix, rest) = if let Some(after_amp) = trimmed_start.strip_prefix('&') {
        if after_amp.starts_with(char::is_whitespace) {
            let after_ws = after_amp.trim_start();
            let prefix_len = trimmed_start.len() - after_ws.len();
            (&trimmed_start[..prefix_len], after_ws)
        } else {
            ("", trimmed_start)
        }
    } else {
        ("", trimmed_start)
    };
    let (exe_tok, tail) = split_first_token(rest)?;
    Some((indent, prefix, exe_tok, tail))
}

fn interactive_agy_line<'a>(
    line: &'a str,
    antigravity_path: &str,
) -> Option<(&'a str, &'a str, &'a str, &'a str)> {
    let (indent, prefix, exe_tok, tail) = split_interactive_command(line)?;
    if !is_agy_executable(exe_tok, antigravity_path) || is_agy_non_interactive_tail(tail) {
        return None;
    }
    Some((indent, prefix, exe_tok, tail))
}

fn rewrite_agy_line(
    line: &str,
    antigravity_path: &str,
    log_env_ref: &str,
    settings_env_ref: Option<&str>,
    resume_id: Option<&str>,
    launch_exe: Option<&str>,
) -> Option<String> {
    let (indent, prefix, exe_tok, tail) = interactive_agy_line(line, antigravity_path)?;
    let tokens = split_shell_tokens(tail);
    let has_resume = tokens.iter().any(|tok| {
        matches!(
            tok.as_str(),
            "-r" | "--resume" | "--conversation" | "-c" | "--continue"
        ) || tok.starts_with("--resume=")
            || tok.starts_with("--conversation=")
    });
    let has_log_file = tokens
        .iter()
        .any(|tok| tok == "--log-file" || tok.starts_with("--log-file="));
    let has_settings = tokens
        .iter()
        .any(|tok| tok == "--settings" || tok.starts_with("--settings="));
    let mut injected = String::new();
    if let Some(cid) = resume_id.filter(|id| !id.is_empty() && !has_resume) {
        injected.push_str(" --resume ");
        injected.push_str(cid);
    }
    if !has_log_file {
        injected.push_str(" --log-file \"");
        injected.push_str(log_env_ref);
        injected.push('"');
    }
    if let Some(settings_ref) = settings_env_ref.filter(|_| !has_settings) {
        injected.push_str(" --settings \"");
        injected.push_str(settings_ref);
        injected.push('"');
    }
    // 只改带路径的 token：裸 `agy` 由终端 PATH 前置副本目录盖住，直接替换会破坏 PowerShell 裸命令。
    let exe = launch_exe
        .filter(|_| {
            let unquoted = exe_tok.trim().trim_matches('"').trim_matches('\'');
            unquoted.contains('\\') || unquoted.contains('/')
        })
        .map(|path| format!("\"{path}\""))
        .unwrap_or_else(|| exe_tok.to_string());
    Some(format!("{indent}{prefix}{exe}{injected}{tail}"))
}

fn rewrite_agy_init_command(
    raw: &str,
    antigravity_path: &str,
    log_env_ref: &str,
    settings_env_ref: Option<&str>,
    resume_id: Option<&str>,
    launch_exe: Option<&str>,
) -> Option<String> {
    let mut matched = false;
    let mut lines = Vec::new();
    for line in raw.replace("\r\n", "\n").split('\n') {
        if let Some(updated) = rewrite_agy_line(
            line,
            antigravity_path,
            log_env_ref,
            settings_env_ref,
            resume_id,
            launch_exe,
        ) {
            matched = true;
            lines.push(updated);
        } else {
            lines.push(line.to_string());
        }
    }
    matched.then(|| lines.join("\n"))
}

fn pin_agy_terminal_account(
    thread: &mut crate::threads::Thread,
    account_id: &str,
    init_command: Option<&str>,
) -> Result<bool, String> {
    let config = thread.terminal_config.get_or_insert_with(|| crate::threads::TerminalSessionConfig {
        init_command: init_command.unwrap_or_default().to_owned(),
        ..Default::default()
    });
    if let Some(pinned) = config.agy_account_id.as_deref() {
        return if pinned == account_id { Ok(false) } else { Err("反重力终端账号已绑定，请重新启动终端".into()) };
    }
    config.agy_account_id = Some(account_id.to_owned());
    // The old shared conversation has no account owner. Never resume it under a newly pinned account.
    thread.agy_conversation_id = None;
    Ok(true)
}

fn agy_history_path(
    config_dir: &Path,
    thread: &crate::threads::Thread,
) -> Result<Option<(PathBuf, String)>, String> {
    let Some(cid) = thread.agy_conversation_id.as_ref().filter(|id| uuid::Uuid::parse_str(id).is_ok()) else {
        return Ok(None);
    };
    let Some(account_id) = thread.terminal_config.as_ref().and_then(|cfg| cfg.agy_account_id.as_deref()) else {
        return Ok(None);
    };
    let dir = terminal_cli_dir(&terminal_account_home(config_dir, account_id)?);
    Ok(Some((dir, cid.clone())))
}

#[test]
fn agy_terminal_history_and_resume_stay_in_the_selected_profile() {
    let root = tempfile::tempdir().unwrap();
    let id_a = uuid::Uuid::new_v4().to_string();
    let id_b = uuid::Uuid::new_v4().to_string();
    let dir_a = terminal_cli_dir(&terminal_account_home(root.path(), &id_a).unwrap());
    let dir_b = terminal_cli_dir(&terminal_account_home(root.path(), &id_b).unwrap());
    let cid = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(dir_a.join("brain").join(&cid)).unwrap();
    assert!(agy_conversation_exists(&dir_a, &cid));
    assert!(!agy_conversation_exists(&dir_b, &cid));

    let mut thread = crate::threads::Thread::new(".".into(), crate::threads::AgentKind::Lyra, None, None, None, false);
    thread.agy_conversation_id = Some(cid.clone());
    assert!(agy_history_path(root.path(), &thread).unwrap().is_none());
    assert!(pin_agy_terminal_account(&mut thread, &id_a, Some("agy")).unwrap());
    assert!(thread.agy_conversation_id.is_none(), "the prior shared conversation must not be resumed");
    assert_eq!(thread.terminal_config.as_ref().unwrap().init_command, "agy");
    thread.agy_conversation_id = Some(cid.clone());
    assert!(!pin_agy_terminal_account(&mut thread, &id_a, None).unwrap());
    assert!(pin_agy_terminal_account(&mut thread, &id_b, None).is_err());
    assert_eq!(agy_history_path(root.path(), &thread).unwrap(), Some((dir_a, cid)));
    assert!(terminal_account_home(root.path(), "../default").is_err());
}

fn agy_conversation_exists(cli_dir: &Path, conv_id: &str) -> bool {
    if uuid::Uuid::parse_str(conv_id).is_err() {
        return false;
    }
    cli_dir.join("conversations").join(format!("{conv_id}.db")).is_file()
        || cli_dir.join("brain").join(conv_id).is_dir()
}

fn extract_agy_conversation_ids(text: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?:Forwarding user message to conversation|Sending user message to conversation|Full redraw completed \(RerenderAll\) for conversation) ([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})",
        )
        .unwrap()
    });
    re.captures_iter(text)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_ascii_lowercase()))
        .collect()
}

fn read_agy_annotation_title(pbtxt: &str) -> Option<String> {
    let marker = "title:\"";
    let start = pbtxt.find(marker)? + marker.len();
    let bytes = pbtxt.as_bytes();
    let mut out = Vec::new();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            break;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            match next {
                b'n' => {
                    out.push(b' ');
                    i += 2;
                    continue;
                }
                b'r' | b't' => {
                    out.push(b' ');
                    i += 2;
                    continue;
                }
                b'\\' | b'"' | b'\'' => {
                    out.push(next);
                    i += 2;
                    continue;
                }
                b'0'..=b'7' if i + 3 < bytes.len()
                    && (b'0'..=b'7').contains(&bytes[i + 2])
                    && (b'0'..=b'7').contains(&bytes[i + 3]) =>
                {
                    let val = ((next - b'0') << 6)
                        | ((bytes[i + 2] - b'0') << 3)
                        | (bytes[i + 3] - b'0');
                    out.push(val);
                    i += 4;
                    continue;
                }
                _ => {
                    out.push(next);
                    i += 2;
                    continue;
                }
            }
        }
        out.push(b);
        i += 1;
    }
    let title = String::from_utf8(out).ok()?;
    let trimmed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!trimmed.is_empty()).then_some(trimmed)
}

fn format_prompt_title(prompt: &str) -> Option<String> {
    let collapsed = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut out: String = collapsed.chars().take(28).collect();
    if collapsed.chars().count() > 28 {
        out.push('…');
    }
    Some(out)
}

fn is_agy_slash_ui_command(display: &str) -> bool {
    let trimmed = display.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(cmd) = parts.next() else {
        return true;
    };
    let rest: Vec<&str> = parts.collect();
    if cmd.eq_ignore_ascii_case("/swarm") {
        let Some(first_arg) = rest.first().map(|s| s.to_ascii_lowercase()) else {
            return true;
        };
        return matches!(
            first_arg.as_str(),
            "board" | "status" | "dismiss" | "kill" | "help" | "models" | "model" | "title"
        );
    }
    if rest.is_empty() {
        return true;
    }
    matches!(
        cmd.to_ascii_lowercase().as_str(),
        "/model"
            | "/models"
            | "/agents"
            | "/artifact"
            | "/diff"
            | "/config"
            | "/changelog"
            | "/clear"
            | "/tasks"
            | "/help"
            | "/exit"
            | "/quit"
            | "/compact"
            | "/status"
            | "/resume"
            | "/settings"
            | "/mcp"
            | "/login"
            | "/logout"
            | "/cost"
            | "/usage"
            | "/theme"
            | "/vim"
            | "/copy"
    )
}

fn read_agy_first_prompt(history_path: &Path, conv_id: &str) -> Option<String> {
    let text = std::fs::read_to_string(history_path).ok()?;
    let mut first_any: Option<String> = None;
    for line in text.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if !val["conversationId"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(conv_id))
        {
            continue;
        }
        let Some(display) = val["display"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if first_any.is_none() {
            first_any = format_prompt_title(display);
        }
        if val["type"].as_str() != Some("slash_command") && !is_agy_slash_ui_command(display) {
            return format_prompt_title(display);
        }
    }
    first_any
}

fn read_agy_user_prompts(history_path: &Path, conv_id: &str) -> Vec<AgyUserPrompt> {
    let Ok(text) = std::fs::read_to_string(history_path) else {
        return Vec::new();
    };
    let mut prompts = Vec::new();
    for line in text.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if !val["conversationId"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(conv_id))
        {
            continue;
        }
        if val["type"].as_str() == Some("slash_command") {
            continue;
        }
        let Some(display) = val["display"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if is_agy_slash_ui_command(display) {
            continue;
        }
        let timestamp = val["timestamp"].as_i64().unwrap_or(0);
        prompts.push(AgyUserPrompt {
            index: prompts.len() + 1,
            text: display.to_string(),
            timestamp,
        });
    }
    prompts
}

fn read_agy_user_prompts_by_conversation(
    history_path: &Path,
) -> HashMap<String, Vec<AgyUserPrompt>> {
    let Ok(file) = std::fs::File::open(history_path) else {
        return HashMap::new();
    };
    let mut by_conv: HashMap<String, Vec<AgyUserPrompt>> = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(cid) = val["conversationId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if val["type"].as_str() == Some("slash_command") {
            continue;
        }
        let Some(display) = val["display"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if is_agy_slash_ui_command(display) {
            continue;
        }
        let timestamp = val["timestamp"].as_i64().unwrap_or(0);
        let list = by_conv.entry(cid.to_ascii_lowercase()).or_default();
        list.push(AgyUserPrompt {
            index: list.len() + 1,
            text: display.to_string(),
            timestamp,
        });
    }
    by_conv
}

fn parse_rfc3339_ms(raw: Option<&str>) -> i64 {
    raw.and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

fn parse_agy_user_input_content(raw: &str) -> (String, Vec<String>) {
    let prompt = if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        let body = match after.find("</USER_REQUEST>") {
            Some(end) => &after[..end],
            None => after,
        };
        body.trim_matches(|c| c == '\r' || c == '\n').to_string()
    } else {
        raw.trim().to_string()
    };

    let mut images = Vec::new();
    if let Some(meta_start) = raw.find("<ADDITIONAL_METADATA>") {
        let meta_after = &raw[meta_start + "<ADDITIONAL_METADATA>".len()..];
        let meta = match meta_after.find("</ADDITIONAL_METADATA>") {
            Some(end) => &meta_after[..end],
            None => meta_after,
        };
        let mut collecting_uploads = false;
        for line in meta.lines() {
            let trimmed = line.trim();
            if !collecting_uploads {
                if trimmed.starts_with("The user has uploaded ") {
                    collecting_uploads = true;
                }
                continue;
            }
            if trimmed.is_empty() {
                break;
            }
            if let Some(path) = trimmed.strip_prefix("- ") {
                let cleaned = path.trim();
                if !cleaned.is_empty() && !images.iter().any(|existing| existing == cleaned) {
                    images.push(cleaned.to_string());
                }
            } else {
                break;
            }
        }
    }

    (prompt, images)
}

fn is_ask_question_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("ask_question")
        || trimmed
            .rsplit_once(':')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("ask_question"))
}

fn is_swarm_wait_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("swarm_wait")
        || trimmed
            .rsplit_once(':')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("swarm_wait"))
}

fn parse_ask_question_tool_call(tc: &serde_json::Value) -> Option<Vec<AgyAskQuestion>> {
    let parsed_args;
    let raw_args = if !tc["args"].is_null() {
        &tc["args"]
    } else {
        &tc["arguments"]
    };
    let args = if raw_args.is_object() {
        raw_args
    } else if let Some(raw) = raw_args.as_str() {
        parsed_args = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        &parsed_args
    } else {
        return None;
    };
    let parsed_questions;
    let arr = if let Some(arr) = args["questions"].as_array() {
        arr
    } else if let Some(raw_q) = args["questions"].as_str() {
        parsed_questions = serde_json::from_str::<serde_json::Value>(raw_q).ok()?;
        parsed_questions.as_array()?
    } else {
        return None;
    };
    let mut questions = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(question) = item["question"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let options = item["options"]
            .as_array()
            .map(|opts| {
                opts.iter()
                    .filter_map(|opt| {
                        opt.as_str()
                            .or_else(|| opt["text"].as_str())
                            .or_else(|| opt["label"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let is_multi_select = item["is_multi_select"]
            .as_bool()
            .or_else(|| item["isMultiSelect"].as_bool())
            .unwrap_or(false);
        questions.push(AgyAskQuestion {
            question: question.to_string(),
            options,
            is_multi_select,
            answers: Vec::new(),
            skipped: false,
        });
    }
    (!questions.is_empty()).then_some(questions)
}

/// 将 `agy` 以 `", "` 拼接的多选答案拆分回独立条目，优先精确匹配已知选项（兼容选项自身包含逗号的情况）。
fn split_multi_select_answer(answer: &str, options: &[String]) -> Vec<String> {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if options.is_empty() {
        return vec![trimmed.to_string()];
    }
    // 优先尝试更长的选项名，避免前缀选项提前截断含逗号的完整选项。
    let mut sorted_opts: Vec<&str> = options.iter().map(String::as_str).collect();
    sorted_opts.sort_by(|a, b| b.len().cmp(&a.len()));

    let mut out = Vec::new();
    let mut rest = trimmed;
    while !rest.is_empty() {
        let mut matched = None;
        for opt in &sorted_opts {
            if let Some(after) = rest.strip_prefix(opt) {
                if after.is_empty() || after.starts_with(", ") {
                    matched = Some((*opt, after));
                    break;
                }
            }
        }
        if let Some((opt, after)) = matched {
            out.push(opt.to_string());
            rest = after.strip_prefix(", ").unwrap_or(after).trim_start();
        } else {
            break;
        }
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    if out.is_empty() {
        vec![trimmed.to_string()]
    } else {
        out
    }
}

fn parse_ask_answer_prefix(line: &str, total: usize) -> Option<(usize, &str)> {
    let rest = line.strip_prefix('A')?;
    let (digits, after_colon) = rest.split_once(':')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx = digits.parse::<usize>().ok()?;
    if idx == 0 || idx > total {
        return None;
    }
    let body = after_colon.strip_prefix(' ').unwrap_or(after_colon);
    Some((idx - 1, body))
}

fn parse_ask_question_output(content: &str, questions: &mut [AgyAskQuestion]) {
    if questions.is_empty() {
        return;
    }
    let mut buckets: Vec<Vec<&str>> = vec![Vec::new(); questions.len()];
    let mut current_idx: Option<usize> = None;
    let mut matched_prefix = false;
    for line in content.lines() {
        if let Some((idx, body)) = parse_ask_answer_prefix(line, questions.len()) {
            matched_prefix = true;
            current_idx = Some(idx);
            buckets[idx].push(body);
        } else if let Some(idx) = current_idx {
            buckets[idx].push(line);
        }
    }
    if !matched_prefix && questions.len() == 1 {
        let trimmed = content.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("Step was canceled")
            && !trimmed.starts_with("Step is WAITING")
        {
            buckets[0].push(trimmed);
        }
    }
    for (q, lines) in questions.iter_mut().zip(buckets) {
        let joined = lines.join("\n");
        let ans = joined.trim();
        if ans.is_empty() {
            continue;
        }
        if ans.eq_ignore_ascii_case("User Skipped") {
            q.skipped = true;
            q.answers.clear();
        } else {
            q.skipped = false;
            q.answers = if q.is_multi_select {
                split_multi_select_answer(ans, &q.options)
            } else {
                vec![ans.to_string()]
            };
        }
    }
}

fn strip_agy_step_metadata_header(raw: &str) -> String {
    let mut lines = raw.lines().peekable();
    while let Some(line) = lines.peek() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("Created At:") || t.starts_with("Completed At:") {
            lines.next();
        } else {
            break;
        }
    }
    lines.collect::<Vec<_>>().join("\n").trim().to_string()
}

fn apply_ask_question_step_result(ask: &mut AgyAskBlock, status_str: &str, raw_content: &str) {
    if matches!(
        status_str,
        "WAITING"
            | "RUNNING"
            | "PENDING"
            | "QUEUED"
            | "GENERATING"
            | "CORTEX_STEP_STATUS_WAITING"
            | "CORTEX_STEP_STATUS_RUNNING"
            | "CORTEX_STEP_STATUS_PENDING"
            | "CORTEX_STEP_STATUS_QUEUED"
            | "CORTEX_STEP_STATUS_GENERATING"
    ) {
        return;
    }
    let cleaned = strip_agy_step_metadata_header(raw_content);
    if matches!(
        status_str,
        "CANCELED"
            | "CANCELLED"
            | "ERROR"
            | "CLEARED"
            | "CORTEX_STEP_STATUS_CANCELED"
            | "CORTEX_STEP_STATUS_CANCELLED"
            | "CORTEX_STEP_STATUS_ERROR"
            | "CORTEX_STEP_STATUS_CLEARED"
    ) || cleaned.eq_ignore_ascii_case("Step was canceled")
        || cleaned.starts_with("AskQuestion cancelled")
    {
        ask.status = AgyAskStatus::Cancelled;
        return;
    }
    if cleaned.starts_with("Step is WAITING") {
        return;
    }
    if status_str == "DONE"
        || status_str == "CORTEX_STEP_STATUS_DONE"
        || !cleaned.is_empty()
    {
        parse_ask_question_output(&cleaned, &mut ask.questions);
        ask.raw_answer = (!cleaned.is_empty()).then(|| cleaned);
        ask.status = AgyAskStatus::Answered;
    }
}

fn is_valid_agy_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains('%')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | ':' | '.'))
}

fn agy_background_task_short_id(id: &str) -> String {
    let tail = id.rsplit('/').next().unwrap_or(id).trim();
    if let Some(num) = tail.strip_prefix("task-") {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return num.to_string();
        }
    }
    tail.to_string()
}

fn parse_agy_background_task_start(
    cleaned: &str,
    step_status: &str,
    created_at: Option<i64>,
) -> Option<AgyBackgroundTask> {
    const PREFIX: &str = "Tool is running as a background task with task id:";
    let mut lines = cleaned.lines();
    let first = lines.next()?.trim();
    let rest = first.strip_prefix(PREFIX)?.trim();
    let id = rest.split_whitespace().next()?.trim();
    if !is_valid_agy_task_id(id) {
        return None;
    }
    let mut command = String::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("Log output:") || trimmed.starts_with("Log output:") {
            break;
        }
        if let Some(desc) = trimmed.strip_prefix("Task Description:") {
            command = desc.trim().to_string();
            break;
        }
    }
    let terminal_status = match step_status {
        "CANCELED" | "CANCELLED" | "CORTEX_STEP_STATUS_CANCELED" | "CORTEX_STEP_STATUS_CANCELLED" => {
            Some("cancelled")
        }
        "ERROR" | "FAILED" | "CORTEX_STEP_STATUS_ERROR" => Some("failed"),
        _ => None,
    };
    Some(AgyBackgroundTask {
        id: id.to_string(),
        short_id: agy_background_task_short_id(id),
        command,
        running: terminal_status.is_none(),
        started_at: created_at,
        status: Some(terminal_status.unwrap_or("running").to_string()),
    })
}

fn parse_agy_background_task_settlements(
    step_type: &str,
    raw_content: &str,
) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    if step_type == "SYSTEM_MESSAGE" {
        let mut cursor = raw_content;
        while let Some(idx) = cursor.find("Task id \"") {
            let after = &cursor[idx + "Task id \"".len()..];
            let Some(end_quote) = after.find('"') else {
                break;
            };
            let id = after[..end_quote].trim();
            let tail = after[end_quote + 1..].trim_start();
            if is_valid_agy_task_id(id) {
                let tail_lower = tail
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if tail_lower.starts_with("was canceled") || tail_lower.starts_with("was cancelled") {
                    out.push((id.to_string(), "cancelled"));
                } else if tail_lower.starts_with("failed") {
                    out.push((id.to_string(), "failed"));
                } else if tail_lower.starts_with("finished") {
                    out.push((id.to_string(), "completed"));
                }
            }
            cursor = &after[end_quote + 1..];
        }
        return out;
    }
    if step_type == "GENERIC" {
        let cleaned = strip_agy_step_metadata_header(raw_content);
        let first = cleaned.lines().next().unwrap_or("").trim();
        if let Some(after_quote) = first.strip_prefix("Task \"") {
            if let Some(end_quote) = after_quote.find('"') {
                let id = after_quote[..end_quote].trim();
                let tail = after_quote[end_quote + 1..].trim().to_ascii_lowercase();
                if is_valid_agy_task_id(id)
                    && (tail.starts_with("cancelled")
                        || tail.starts_with("canceled")
                        || tail.starts_with("killed"))
                {
                    out.push((id.to_string(), "cancelled"));
                }
            }
        } else if let Some(id_rest) = first.strip_prefix("Task:") {
            let id = id_rest.trim();
            if is_valid_agy_task_id(id) {
                for line in cleaned.lines().skip(1).take(4) {
                    if let Some(status_raw) = line.trim().strip_prefix("Status:") {
                        let status = status_raw.trim().to_ascii_uppercase();
                        match status.as_str() {
                            "COMPLETED" | "DONE" | "FINISHED" | "EXITED" => {
                                out.push((id.to_string(), "completed"));
                            }
                            "CANCELLED" | "CANCELED" | "KILLED" => {
                                out.push((id.to_string(), "cancelled"));
                            }
                            "FAILED" | "ERROR" => {
                                out.push((id.to_string(), "failed"));
                            }
                            _ => {}
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

fn is_agy_one_shot_timer_command(command: &str) -> bool {
    let trimmed = command.trim();
    trimmed
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("timer:"))
        && !trimmed[6..].trim().is_empty()
}

fn parse_agy_system_message_senders(raw_content: &str) -> Vec<String> {
    let mut senders = Vec::new();
    for line in raw_content.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("[Message]") else {
            continue;
        };
        if !rest.starts_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        // Only inspect message metadata before `content=` so prompt/stdout text cannot spoof a sender.
        let header = rest.split(" content=").next().unwrap_or(rest);
        for token in header.split_ascii_whitespace() {
            if let Some(id) = token.strip_prefix("sender=") {
                let id = id.trim();
                if is_valid_agy_task_id(id) && !senders.iter().any(|s| s == id) {
                    senders.push(id.to_string());
                }
            }
        }
    }
    senders
}

fn settle_agy_background_task(turns: &mut [AgyTurn], task_id: &str, status: &str) {
    for turn in turns.iter_mut().rev() {
        if let Some(task) = turn.background_tasks.iter_mut().find(|t| t.id == task_id) {
            task.running = false;
            task.status = Some(status.to_string());
            return;
        }
    }
}

fn settle_agy_one_shot_timer_task(turns: &mut [AgyTurn], task_id: &str) {
    for turn in turns.iter_mut().rev() {
        if let Some(task) = turn.background_tasks.iter_mut().find(|t| t.id == task_id) {
            if task.running && is_agy_one_shot_timer_command(&task.command) {
                task.running = false;
                task.status = Some("completed".to_string());
            }
            return;
        }
    }
}

fn reconcile_agy_turns_with_live_task_count(turns: &mut [AgyTurn], live_task_count: Option<u64>) {
    let Some(limit) = live_task_count else {
        return;
    };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut running_refs: Vec<(usize, usize, bool, i64)> = Vec::new();
    for (turn_idx, turn) in turns.iter().enumerate() {
        for (task_idx, task) in turn.background_tasks.iter().enumerate() {
            if task.running {
                running_refs.push((
                    turn_idx,
                    task_idx,
                    is_agy_one_shot_timer_command(&task.command),
                    task.started_at.unwrap_or(0),
                ));
            }
        }
    }
    if running_refs.len() <= limit {
        return;
    }
    let excess = running_refs.len() - limit;
    // 优先结算已触发但缺少终止记录的一次性计时器，再按启动时间/出现顺序结算最旧的僵尸任务，
    // 仅保留最新活跃的 `limit` 个后台任务与实时 `task_count` 对齐。
    running_refs.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    for &(turn_idx, task_idx, _, _) in running_refs.iter().take(excess) {
        let task = &mut turns[turn_idx].background_tasks[task_idx];
        task.running = false;
        if task.status.as_deref() == Some("running") || task.status.is_none() {
            task.status = Some("completed".to_string());
        }
    }
}

#[cfg(test)]
fn read_agy_transcript_turns(transcript_path: &Path) -> Vec<AgyTurn> {
    read_agy_transcript_turns_inner(transcript_path, true)
}

fn read_agy_transcript_turns_inner(transcript_path: &Path, include_aux: bool) -> Vec<AgyTurn> {
    read_agy_transcript_turns_with_signals(transcript_path, include_aux).0
}

fn is_agy_terminal_step_status(status: &str) -> bool {
    matches!(
        status,
        "DONE"
            | "ERROR"
            | "CANCELED"
            | "CANCELLED"
            | "CORTEX_STEP_STATUS_DONE"
            | "CORTEX_STEP_STATUS_ERROR"
            | "CORTEX_STEP_STATUS_CANCELED"
            | "CORTEX_STEP_STATUS_CANCELLED"
    )
}

pub(crate) fn truncate_cli_preview(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

pub(crate) fn unquote_cli_arg(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
            if let Ok(inner) = serde_json::from_str::<String>(trimmed) {
                let inner_trimmed = inner.trim();
                return (!inner_trimmed.is_empty()).then(|| inner_trimmed.to_string());
            }
        }
        return Some(trimmed.to_string());
    }
    if val.is_number() || val.is_boolean() {
        return Some(val.to_string());
    }
    None
}

fn cli_path_basename(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

fn cli_arg_u64(args: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        let v = &args[*key];
        if let Some(n) = v.as_u64() {
            return Some(n);
        }
        if let Some(s) = unquote_cli_arg(v) {
            if let Ok(n) = s.parse::<u64>() {
                return Some(n);
            }
        }
    }
    None
}

fn cli_arg_str(args: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = unquote_cli_arg(&args[*key]) {
            return Some(s);
        }
    }
    None
}

pub(crate) fn classify_cli_tool_call(
    raw_name: &str,
    raw_args: &serde_json::Value,
) -> (String, String, Vec<AgyProcessLocation>, Option<String>) {
    let parsed_str;
    let args = if raw_args.is_object() {
        raw_args
    } else if let Some(s) = raw_args.as_str() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
            parsed_str = v;
            &parsed_str
        } else {
            raw_args
        }
    } else {
        raw_args
    };

    let short_name = raw_name
        .trim()
        .rsplit_once(':')
        .map(|(_, tail)| tail)
        .unwrap_or(raw_name.trim());
    let lower = short_name.to_ascii_lowercase();

    let path = cli_arg_str(
        args,
        &[
            "Path",
            "path",
            "AbsolutePath",
            "file_path",
            "filePath",
            "TargetFile",
            "DirectoryPath",
            "SearchPath",
        ],
    );
    let line = cli_arg_u64(args, &["StartLine", "start_line", "line", "Line"]);
    let mut locations = Vec::new();
    if let Some(ref p) = path {
        if !p.contains('\n') && p.len() < 400 {
            locations.push(AgyProcessLocation {
                path: p.clone(),
                line,
            });
        }
    }

    let summary_arg = cli_arg_str(args, &["toolSummary", "summary", "Description", "description"]);
    let cmd_arg = cli_arg_str(args, &["CommandLine", "command", "cmd"]);
    let query_arg = cli_arg_str(args, &["query", "Query", "Pattern", "pattern"]);
    let url_arg = cli_arg_str(args, &["url", "Url", "URL"]);

    let (kind, title) = if matches!(
        lower.as_str(),
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "read" | "read_resource"
    ) {
        let target = path.as_deref().map(cli_path_basename).unwrap_or(short_name);
        ("read".to_string(), format!("读取 {target}"))
    } else if matches!(
        lower.as_str(),
        "edit_file"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "apply_patch"
            | "str_replace"
            | "edit"
            | "write"
    ) {
        let target = path.as_deref().map(cli_path_basename).unwrap_or(short_name);
        let verb = if lower.contains("write") { "写入" } else { "编辑" };
        ("edit".to_string(), format!("{verb} {target}"))
    } else if matches!(
        lower.as_str(),
        "run_command" | "bash" | "shell" | "exec" | "exec_command" | "commandexecution"
    ) {
        let desc = summary_arg
            .as_deref()
            .or(cmd_arg.as_deref())
            .unwrap_or(short_name);
        ("execute".to_string(), format!("执行 {}", truncate_cli_preview(desc, 96)))
    } else if matches!(
        lower.as_str(),
        "grep_search" | "find_by_name" | "list_dir" | "search_web" | "websearch" | "grep" | "glob" | "find"
    ) {
        let q = query_arg
            .as_deref()
            .or_else(|| path.as_deref().map(cli_path_basename))
            .unwrap_or(short_name);
        let verb = if lower.contains("web") {
            "搜索网页"
        } else if lower.contains("list") {
            "浏览目录"
        } else {
            "搜索"
        };
        ("search".to_string(), format!("{verb} {}", truncate_cli_preview(q, 80)))
    } else if lower.contains("fetch") || url_arg.is_some() {
        let target = url_arg.as_deref().unwrap_or(short_name);
        ("fetch".to_string(), format!("访问 {}", truncate_cli_preview(target, 80)))
    } else if lower.contains("subagent") || lower.contains("swarm") || lower.contains("agent") {
        let role = cli_arg_str(args, &["Role", "role", "name", "action", "brief"]);
        let title = match role {
            Some(r) => format!("{short_name}: {}", truncate_cli_preview(&r, 72)),
            None => short_name.to_string(),
        };
        ("think".to_string(), title)
    } else {
        let extra = summary_arg
            .as_deref()
            .or(cmd_arg.as_deref())
            .or(query_arg.as_deref())
            .or_else(|| path.as_deref().map(cli_path_basename));
        let title = match extra {
            Some(detail) => format!("{short_name}: {}", truncate_cli_preview(detail, 76)),
            None => short_name.to_string(),
        };
        ("other".to_string(), title)
    };

    let input_preview = if let Some(cmd) = cmd_arg {
        Some(truncate_cli_preview(&cmd, 1200))
    } else if let Some(p) = path {
        Some(match line {
            Some(l) => format!("{p}:{l}"),
            None => p,
        })
    } else if let Some(q) = query_arg {
        Some(truncate_cli_preview(&q, 1200))
    } else if args.is_object() && !args.as_object().is_some_and(|m| m.is_empty()) {
        serde_json::to_string_pretty(args)
            .ok()
            .map(|s| truncate_cli_preview(&s, 1200))
    } else if let Some(s) = raw_args.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(truncate_cli_preview(s, 1200))
    } else {
        None
    };

    (kind, title, locations, input_preview)
}

fn parse_agy_step_duration_ms(raw_content: &str) -> Option<i64> {
    let mut created: Option<i64> = None;
    let mut completed: Option<i64> = None;
    for line in raw_content.lines().take(6) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Created At:") {
            let ms = parse_rfc3339_ms(Some(rest.trim()));
            if ms > 0 {
                created = Some(ms);
            }
        } else if let Some(rest) = t.strip_prefix("Completed At:") {
            let ms = parse_rfc3339_ms(Some(rest.trim()));
            if ms > 0 {
                completed = Some(ms);
            }
        }
    }
    match (created, completed) {
        (Some(s), Some(e)) if e >= s => Some(e - s),
        _ => None,
    }
}

fn settle_inflight_process_items(turn: &mut AgyTurn, target_status: &str) {
    for item in &mut turn.process_items {
        if item.item_type == "tool" && item.status.as_deref() == Some("in_progress") {
            item.status = Some(target_status.to_string());
        }
    }
}

fn read_agy_transcript_turns_with_signals(
    transcript_path: &Path,
    include_aux: bool,
) -> (Vec<AgyTurn>, bool) {
    let Ok(file) = std::fs::File::open(transcript_path) else {
        return (Vec::new(), false);
    };
    let mut turns: Vec<AgyTurn> = Vec::new();
    let mut pending_tool_calls: usize = 0;
    let mut inflight_tool_indices: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    for (line_idx, line) in BufReader::new(file).lines().map_while(Result::ok).enumerate() {
        if !include_aux
            && !line.contains("\"USER_INPUT\"")
            && !line.contains("\"PLANNER_RESPONSE\"")
        {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let step_type = val["type"].as_str().unwrap_or("");
        let source = val["source"].as_str().unwrap_or("");
        if step_type == "USER_INPUT" && source == "USER_EXPLICIT" {
            pending_tool_calls = 0;
            inflight_tool_indices.clear();
            let raw = val["content"].as_str().unwrap_or("");
            let (prompt, images) = parse_agy_user_input_content(raw);
            if prompt.trim().is_empty() && images.is_empty() {
                continue;
            }
            if include_aux {
                if let Some(prev) = turns.last_mut() {
                    settle_inflight_process_items(prev, "completed");
                    for ask in &mut prev.asks {
                        if ask.status == AgyAskStatus::Pending {
                            ask.status = AgyAskStatus::Cancelled;
                        }
                    }
                }
            }
            turns.push(AgyTurn {
                index: turns.len() + 1,
                prompt,
                images: if include_aux { images } else { Vec::new() },
                prompt_timestamp: parse_rfc3339_ms(val["created_at"].as_str()),
                ..Default::default()
            });
            continue;
        }
        if step_type == "ERROR_MESSAGE" {
            pending_tool_calls = 0;
            inflight_tool_indices.clear();
            if include_aux {
                if let Some(last) = turns.last_mut() {
                    settle_inflight_process_items(last, "failed");
                }
            }
            continue;
        }
        if step_type == "SYSTEM_MESSAGE" {
            if !include_aux {
                continue;
            }
            let raw_content = val["content"].as_str().unwrap_or("");
            for (task_id, status) in parse_agy_background_task_settlements(step_type, raw_content) {
                settle_agy_background_task(&mut turns, &task_id, status);
            }
            for sender_id in parse_agy_system_message_senders(raw_content) {
                settle_agy_one_shot_timer_task(&mut turns, &sender_id);
            }
            continue;
        }
        if step_type == "PLANNER_RESPONSE" && source == "MODEL" {
            let step_index = val["step_index"].as_u64().unwrap_or(line_idx as u64);
            let ts = parse_rfc3339_ms(val["created_at"].as_str());
            let step_ts = (ts > 0).then_some(ts);
            if include_aux {
                inflight_tool_indices.clear();
                if let Some(last) = turns.last_mut() {
                    settle_inflight_process_items(last, "completed");
                    for ask in &mut last.asks {
                        if ask.step_index < step_index && ask.status == AgyAskStatus::Pending {
                            ask.status = AgyAskStatus::Answered;
                        }
                    }
                    if let Some(n) = val["input_tokens"]
                        .as_u64()
                        .or_else(|| val["usage"]["input_tokens"].as_u64())
                    {
                        last.input_tokens = Some(last.input_tokens.unwrap_or(0).saturating_add(n));
                    }
                    if let Some(n) = val["output_tokens"]
                        .as_u64()
                        .or_else(|| val["usage"]["output_tokens"].as_u64())
                    {
                        last.output_tokens = Some(last.output_tokens.unwrap_or(0).saturating_add(n));
                    }
                    if let Some(n) = val["cache_read_tokens"]
                        .as_u64()
                        .or_else(|| val["usage"]["cache_read_tokens"].as_u64())
                    {
                        last.cache_read_tokens = Some(last.cache_read_tokens.unwrap_or(0).saturating_add(n));
                    }
                    if let Some(thinking) = val["thinking"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        let thought_id = format!("thought:{step_index}");
                        let text = truncate_cli_preview(thinking, 4000);
                        if let Some(existing) = last.process_items.iter_mut().find(|p| p.id == thought_id) {
                            existing.title = text;
                        } else {
                            last.process_items.push(AgyProcessItem {
                                id: thought_id,
                                step_index,
                                item_type: "thought".into(),
                                kind: None,
                                title: text,
                                status: None,
                                locations: Vec::new(),
                                input_preview: None,
                                output_preview: None,
                                timestamp: step_ts,
                                duration_ms: None,
                            });
                        }
                    }
                }
            }
            let tool_calls = val["tool_calls"].as_array();
            let has_tool_calls = tool_calls.is_some_and(|arr| !arr.is_empty());
            if include_aux {
                if let Some(calls) = tool_calls {
                    pending_tool_calls = calls
                        .iter()
                        .filter(|tc| {
                            !tc["name"].as_str().is_some_and(|name| {
                                is_ask_question_tool_name(name) || is_swarm_wait_tool_name(name)
                            })
                        })
                        .count();
                } else {
                    pending_tool_calls = 0;
                }
                if let (Some(calls), Some(last)) = (tool_calls, turns.last_mut()) {
                    let ask_calls: Vec<(usize, Vec<AgyAskQuestion>)> = calls
                        .iter()
                        .enumerate()
                        .filter_map(|(call_idx, tc)| {
                            let name = tc["name"].as_str()?;
                            if !is_ask_question_tool_name(name) {
                                return None;
                            }
                            let questions = parse_ask_question_tool_call(tc)?;
                            Some((call_idx, questions))
                        })
                        .collect();
                    if ask_calls.is_empty() {
                        if let Some(mid_text) = val["content"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let note_id = format!("note:{step_index}");
                            let text = truncate_cli_preview(mid_text, 2000);
                            if !last.process_items.iter().any(|p| p.id == note_id) {
                                last.process_items.push(AgyProcessItem {
                                    id: note_id,
                                    step_index,
                                    item_type: "note".into(),
                                    kind: None,
                                    title: text,
                                    status: None,
                                    locations: Vec::new(),
                                    input_preview: None,
                                    output_preview: None,
                                    timestamp: step_ts,
                                    duration_ms: None,
                                });
                            }
                        }
                    } else {
                        let preamble = val["content"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let timestamp = step_ts;
                        let multi_call = ask_calls.len() > 1;
                        for (call_idx, questions) in ask_calls {
                            let id = if multi_call {
                                format!("{step_index}:{call_idx}")
                            } else {
                                step_index.to_string()
                            };
                            if let Some(existing) = last.asks.iter_mut().find(|a| a.id == id) {
                                if existing.status == AgyAskStatus::Pending {
                                    existing.preamble = preamble.clone();
                                    existing.questions = questions;
                                    existing.timestamp = timestamp;
                                }
                            } else {
                                last.asks.push(AgyAskBlock {
                                    id,
                                    step_index,
                                    preamble: preamble.clone(),
                                    questions,
                                    status: AgyAskStatus::Pending,
                                    raw_answer: None,
                                    timestamp,
                                });
                            }
                        }
                    }
                    for (call_idx, tc) in calls.iter().enumerate() {
                        let Some(name) = tc["name"].as_str().filter(|s| !s.trim().is_empty()) else {
                            continue;
                        };
                        if is_ask_question_tool_name(name) {
                            continue;
                        }
                        let raw_args = if !tc["args"].is_null() {
                            &tc["args"]
                        } else {
                            &tc["arguments"]
                        };
                        let (kind, title, locations, input_preview) =
                            classify_cli_tool_call(name, raw_args);
                        let item_id = format!("tool:{step_index}:{call_idx}");
                        let pos = last.process_items.len();
                        last.process_items.push(AgyProcessItem {
                            id: item_id,
                            step_index,
                            item_type: "tool".into(),
                            kind: Some(kind),
                            title,
                            status: Some("in_progress".into()),
                            locations,
                            input_preview,
                            output_preview: None,
                            timestamp: step_ts,
                            duration_ms: None,
                        });
                        if !is_swarm_wait_tool_name(name) {
                            inflight_tool_indices.push_back(pos);
                        }
                    }
                }
            }
            if has_tool_calls {
                continue;
            }
            let Some(content) = val["content"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if let Some(last) = turns.last_mut() {
                let resp_ts = step_ts;
                let model = val["model"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let entry = AgyTurnResponse {
                    step_index,
                    text: content.to_string(),
                    timestamp: resp_ts,
                    model: model.clone(),
                };
                if let Some(existing) = last.responses.iter_mut().find(|r| r.step_index == step_index) {
                    *existing = entry;
                } else {
                    last.responses.push(entry);
                }
                last.response = Some(content.to_string());
                last.response_timestamp = resp_ts;
                last.model = model;
            }
            continue;
        }
        if !include_aux {
            continue;
        }
        if step_type == "ASK_QUESTION" {
            let Some(last) = turns.last_mut() else {
                continue;
            };
            let step_index = val["step_index"].as_u64().unwrap_or(line_idx as u64);
            let target_idx = last
                .asks
                .iter()
                .rposition(|a| a.status == AgyAskStatus::Pending)
                .or_else(|| {
                    last.asks
                        .len()
                        .checked_sub(1)
                        .filter(|&i| last.asks[i].step_index <= step_index)
                });
            let Some(ask) = target_idx.map(|i| &mut last.asks[i]) else {
                continue;
            };
            let status_str = val["status"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            let content = val["content"].as_str().unwrap_or("");
            apply_ask_question_step_result(ask, &status_str, content);
            continue;
        }
        if step_type == "GENERIC" {
            let status_str = val["status"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            let raw_content = val["content"].as_str().unwrap_or("");
            let cleaned = strip_agy_step_metadata_header(raw_content);
            let ts = parse_rfc3339_ms(val["created_at"].as_str());
            let created_at = (ts > 0).then_some(ts);
            let bg_task_start = parse_agy_background_task_start(&cleaned, &status_str, created_at);
            let is_bg_task_start = bg_task_start.is_some();
            if is_agy_terminal_step_status(&status_str) || is_bg_task_start {
                pending_tool_calls = pending_tool_calls.saturating_sub(1);
            }
            let mut matched_inflight_tool = false;
            if let Some(last) = turns.last_mut() {
                if let Some(&tool_pos) = inflight_tool_indices.front() {
                    matched_inflight_tool = true;
                    if let Some(proc_item) = last.process_items.get_mut(tool_pos) {
                        let is_failed = matches!(
                            status_str.as_str(),
                            "ERROR"
                                | "FAILED"
                                | "CANCELED"
                                | "CANCELLED"
                                | "CORTEX_STEP_STATUS_ERROR"
                                | "CORTEX_STEP_STATUS_CANCELED"
                                | "CORTEX_STEP_STATUS_CANCELLED"
                        );
                        let is_terminal = is_agy_terminal_step_status(&status_str) || is_bg_task_start;
                        proc_item.status = Some(
                            if is_failed {
                                "failed"
                            } else if is_terminal {
                                "completed"
                            } else {
                                "in_progress"
                            }
                            .into(),
                        );
                        if let Some(dur) = parse_agy_step_duration_ms(raw_content) {
                            proc_item.duration_ms = Some(dur);
                        }
                        if !cleaned.trim().is_empty() {
                            proc_item.output_preview = Some(truncate_cli_preview(&cleaned, 2400));
                        }
                        if is_terminal {
                            inflight_tool_indices.pop_front();
                        }
                    }
                }
            }
            if let Some(bg_task) = bg_task_start {
                if let Some(last) = turns.last_mut() {
                    if let Some(existing) = last.background_tasks.iter_mut().find(|t| t.id == bg_task.id) {
                        if !bg_task.command.is_empty() {
                            existing.command = bg_task.command;
                        }
                        if existing.started_at.is_none() {
                            existing.started_at = bg_task.started_at;
                        }
                        if !bg_task.running {
                            existing.running = false;
                            existing.status = bg_task.status;
                        }
                    } else {
                        last.background_tasks.push(bg_task);
                    }
                }
            } else {
                for (task_id, status) in parse_agy_background_task_settlements(step_type, raw_content) {
                    settle_agy_background_task(&mut turns, &task_id, status);
                }
            }
            let Some(last) = turns.last_mut() else {
                continue;
            };
            let step_index = val["step_index"].as_u64().unwrap_or(line_idx as u64);
            let Some(target_idx) = last
                .asks
                .iter()
                .rposition(|a| a.status == AgyAskStatus::Pending && a.step_index < step_index)
            else {
                continue;
            };
            let ask = &mut last.asks[target_idx];
            let total_q = ask.questions.len();
            let has_answer_prefix = cleaned
                .lines()
                .any(|l| parse_ask_answer_prefix(l, total_q).is_some());
            let is_ask_signal = cleaned.eq_ignore_ascii_case("User Skipped")
                || cleaned.eq_ignore_ascii_case("Step was canceled")
                || cleaned.starts_with("AskQuestion cancelled")
                || cleaned.starts_with("Step is WAITING");
            let is_adjacent_single = !matched_inflight_tool
                && total_q == 1
                && step_index == ask.step_index + 1
                && !cleaned.is_empty()
                && !cleaned.starts_with("Showing ")
                && !cleaned.starts_with("Command exited")
                && !cleaned.starts_with("Task ");
            let is_adjacent_cancel = !matched_inflight_tool
                && step_index == ask.step_index + 1
                && matches!(
                    status_str.as_str(),
                    "CANCELED"
                        | "CANCELLED"
                        | "CORTEX_STEP_STATUS_CANCELED"
                        | "CORTEX_STEP_STATUS_CANCELLED"
                );
            if has_answer_prefix || is_ask_signal || is_adjacent_single || is_adjacent_cancel {
                apply_ask_question_step_result(ask, &status_str, &cleaned);
            }
        }
    }
    (turns, pending_tool_calls > 0)
}

type TranscriptDirStamp = [Option<(Option<std::time::SystemTime>, u64)>; 2];

fn agy_transcript_dir_stamp(cli_dir: &Path, conv_id: &str) -> TranscriptDirStamp {
    let logs_dir = cli_dir
        .join("brain")
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    let stamp = |name: &str| {
        std::fs::metadata(logs_dir.join(name))
            .ok()
            .map(|meta| (meta.modified().ok(), meta.len()))
    };
    [stamp("transcript_full.jsonl"), stamp("transcript.jsonl")]
}

fn agy_transcript_path(cli_dir: &Path, conv_id: &str) -> PathBuf {
    let logs_dir = cli_dir
        .join("brain")
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    let full = logs_dir.join("transcript_full.jsonl");
    if full.is_file() {
        full
    } else {
        logs_dir.join("transcript.jsonl")
    }
}

fn normalize_prompt_for_dedup(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn merge_agy_transcript_and_history(
    mut turns: Vec<AgyTurn>,
    history: Vec<AgyUserPrompt>,
) -> Vec<AgyTurn> {
    if turns.is_empty() {
        return history
            .into_iter()
            .map(|p| AgyTurn {
                index: p.index,
                prompt: p.text,
                prompt_timestamp: p.timestamp,
                ..Default::default()
            })
            .collect();
    }
    // 若最后一轮仍存在待回答提问（ask_question 阻塞中），不再在其后追加仅出现在 history.jsonl 的尾部合成空轮次，
    // 避免遮蔽待回答提问卡片及远程提问状态。
    if turns_have_active_pending_ask(&turns) {
        return turns;
    }
    // history.jsonl 可能包含被取消、未送达或排队时时间戳早于 transcript 的条目，
    // 不能按数组下标长度对齐，只追加严格晚于 transcript 最新用户输入且未重复的尾部待同步输入。
    let last_prompt_ts = turns
        .iter()
        .map(|t| t.prompt_timestamp)
        .max()
        .unwrap_or(0);
    let recent_prompts: Vec<String> = turns
        .iter()
        .rev()
        .take(4)
        .map(|t| normalize_prompt_for_dedup(&t.prompt))
        .collect();
    for p in history {
        if p.timestamp <= last_prompt_ts {
            continue;
        }
        let norm = normalize_prompt_for_dedup(&p.text);
        if p.timestamp <= last_prompt_ts.saturating_add(2000)
            && recent_prompts.iter().any(|existing| existing == &norm)
        {
            continue;
        }
        turns.push(AgyTurn {
            index: turns.len() + 1,
            prompt: p.text,
            prompt_timestamp: p.timestamp,
            ..Default::default()
        });
    }
    turns
}

fn turns_have_active_pending_ask(turns: &[AgyTurn]) -> bool {
    let Some(candidate) = turns.iter().rev().find(|t| {
        !t.prompt.trim().is_empty()
            || !t.images.is_empty()
            || !t.asks.is_empty()
            || !t.responses.is_empty()
            || t.response.is_some()
            || !t.background_tasks.is_empty()
    }) else {
        return false;
    };
    let Some(pending) = candidate
        .asks
        .iter()
        .rev()
        .find(|a| a.status == AgyAskStatus::Pending)
    else {
        return false;
    };
    if !candidate.responses.is_empty() {
        !candidate
            .responses
            .iter()
            .any(|r| r.step_index > pending.step_index)
    } else {
        candidate.response.is_none()
    }
}

fn read_agy_turns_with_signals(cli_dir: &Path, conv_id: &str) -> (Vec<AgyTurn>, bool) {
    let (turns, inflight_tool_call) =
        read_agy_transcript_turns_with_signals(&agy_transcript_path(cli_dir, conv_id), true);
    let history = read_agy_user_prompts(&cli_dir.join("history.jsonl"), conv_id);
    (merge_agy_transcript_and_history(turns, history), inflight_tool_call)
}

fn read_agy_turns(cli_dir: &Path, conv_id: &str) -> Vec<AgyTurn> {
    read_agy_turns_with_signals(cli_dir, conv_id).0
}

fn agy_swarm_dir(cli_dir: &Path, conv_id: &str) -> PathBuf {
    cli_dir
        .join("brain")
        .join(conv_id)
        .join(".system_generated")
        .join("swarm")
}

type SwarmDirStamp = [Option<(Option<std::time::SystemTime>, u64)>; 4];

fn agy_swarm_dir_stamp(swarm_dir: &Path) -> SwarmDirStamp {
    let file_stamp = |name: &str| {
        std::fs::metadata(swarm_dir.join(name))
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
    };
    [
        file_stamp("swarm.json"),
        file_stamp("members.json"),
        file_stamp("plan.json"),
        file_stamp("board.jsonl"),
    ]
}

fn summarize_swarm_post(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    let mut out: String = collapsed.chars().take(max_chars).collect();
    if collapsed.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn swarm_member_state_rank(state: &str) -> u8 {
    match state {
        "working" => 0,
        "waiting" => 1,
        "stopped" => 2,
        "killed" => 3,
        _ => 4,
    }
}

fn read_agy_swarm_state(
    cli_dir: &Path,
    conv_id: &str,
    live_session: bool,
    live_subagent_count: Option<u64>,
) -> Option<AgySwarmState> {
    let swarm_dir = agy_swarm_dir(cli_dir, conv_id);
    let swarm_json_path = swarm_dir.join("swarm.json");
    let members_path = swarm_dir.join("members.json");
    if !swarm_json_path.is_file() && !members_path.is_file() {
        return None;
    }

    let mut title: Option<String> = None;
    let mut goal_title: Option<String> = None;
    let mut goal_line: Option<String> = None;
    let mut task_map: HashMap<String, String> = HashMap::new();

    if let Ok(plan_text) = std::fs::read_to_string(swarm_dir.join("plan.json")) {
        if let Ok(plan_val) = serde_json::from_str::<serde_json::Value>(&plan_text) {
            goal_title = plan_val["goal"]["title"]
                .as_str()
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty());
            goal_line = plan_val["goal"]["line"]
                .as_str()
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty());
            if let Some(tasks_obj) = plan_val["tasks"].as_object() {
                for (name, desc) in tasks_obj {
                    if let Some(s) = desc.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        task_map.insert(name.clone(), s.to_string());
                    }
                }
            }
        }
    }

    let mut post_count = 0u64;
    let mut latest_post: Option<AgySwarmPostPreview> = None;
    let mut member_last_post: HashMap<String, (u64, String)> = HashMap::new();
    if let Ok(board_file) = std::fs::File::open(swarm_dir.join("board.jsonl")) {
        for line in BufReader::new(board_file).lines().map_while(Result::ok) {
            let Ok(entry) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(seq) = entry["seq"].as_u64() else {
                continue;
            };
            post_count = post_count.saturating_add(1);
            let agent = entry["agent"].as_str().unwrap_or("").trim().to_string();
            let time = entry["time"].as_str().unwrap_or("").trim().to_string();
            let kind = entry["kind"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let summary = summarize_swarm_post(entry["text"].as_str().unwrap_or(""), 140);
            if !agent.is_empty() {
                member_last_post.insert(agent.clone(), (seq, time.clone()));
            }
            latest_post = Some(AgySwarmPostPreview {
                seq,
                agent,
                time,
                kind,
                summary,
            });
        }
    }

    let mut members = Vec::new();
    if let Ok(members_text) = std::fs::read_to_string(&members_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&members_text) {
            title = val["title"]
                .as_str()
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty());
            if let Some(map) = val["members"].as_object() {
                for (name, info) in map {
                    let role = info["role"].as_str().unwrap_or("worker").trim().to_string();
                    let killed = info["killed"].as_bool().unwrap_or(false);
                    let phase = info["phase"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_uppercase();
                    let wake_mode = info["wake_mode"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    let is_aux = role != "coordinator" && is_agy_swarm_aux_name(name);
                    let mut state = if killed {
                        "killed".to_string()
                    } else if phase != "RUNNING" {
                        "stopped".to_string()
                    } else if wake_mode == "working" {
                        "working".to_string()
                    } else {
                        "waiting".to_string()
                    };
                    if !live_session && matches!(state.as_str(), "working" | "waiting") {
                        state = "stopped".to_string();
                    } else if live_session
                        && role != "coordinator"
                        && !is_aux
                        && live_subagent_count == Some(0)
                        && state == "working"
                    {
                        state = "waiting".to_string();
                    }
                    let model = info["model"]
                        .as_str()
                        .or_else(|| info["applied_model"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let task = task_map.get(name).cloned();
                    let (last_post_seq, last_post_time) = match member_last_post.get(name) {
                        Some((seq, time)) => (Some(*seq), (!time.is_empty()).then(|| time.clone())),
                        None => (None, None),
                    };
                    members.push(AgySwarmMember {
                        name: name.clone(),
                        role,
                        state,
                        is_aux,
                        task,
                        model,
                        last_post_seq,
                        last_post_time,
                    });
                }
            }
        }
    }

    members.sort_by(|a, b| {
        let a_group = if a.role == "coordinator" {
            2u8
        } else if a.is_aux {
            1u8
        } else {
            0u8
        };
        let b_group = if b.role == "coordinator" {
            2u8
        } else if b.is_aux {
            1u8
        } else {
            0u8
        };
        a_group
            .cmp(&b_group)
            .then_with(|| swarm_member_state_rank(&a.state).cmp(&swarm_member_state_rank(&b.state)))
            .then_with(|| a.name.cmp(&b.name))
    });

    let active_workers = members
        .iter()
        .filter(|m| m.role != "coordinator" && !m.is_aux && m.state == "working")
        .count() as u64;
    let total_workers = members
        .iter()
        .filter(|m| m.role != "coordinator" && !m.is_aux && m.state != "killed")
        .count() as u64;

    Some(AgySwarmState {
        title,
        goal_title,
        goal_line,
        post_count,
        active_workers,
        total_workers,
        members,
        latest_post,
    })
}

fn apply_agy_thread_update(
    app: &AppHandle,
    thread_id: &str,
    new_conv_id: Option<&str>,
    new_title: Option<&str>,
    emit_title_generated: bool,
) {
    let state = app.state::<AppState>();
    let mut changed = false;
    let mut title_updated = false;
    {
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(thread) = store.get_mut(thread_id) {
            if let Some(cid) = new_conv_id {
                if thread.agy_conversation_id.as_deref() != Some(cid) {
                    thread.agy_conversation_id = Some(cid.to_string());
                    changed = true;
                }
            }
            if let Some(title) = new_title {
                if !thread.title_locked && thread.title != title {
                    thread.title = title.to_string();
                    changed = true;
                    title_updated = true;
                }
            }
        }
        if changed {
            store.save();
        }
    }
    if changed {
        if title_updated && emit_title_generated {
            let _ = app.emit(
                crate::acp::EV_TITLE_GENERATED,
                serde_json::json!({ "threadId": thread_id }),
            );
        }
        let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
    }
}

fn emit_agy_turn_transition(
    app: &AppHandle,
    thread_id: &str,
    cli_kind: TerminalCliKind,
    running: bool,
    stop_reason: Option<&str>,
) {
    let state = app.state::<AppState>();
    state.sleep_inhibitor.set_running(thread_id, running);
    let title = {
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let title = if let Some(thread) = store.get_mut(thread_id) {
            thread.updated_at = crate::threads::now_ms();
            thread.title.clone()
        } else {
            String::new()
        };
        if !title.is_empty() {
            store.save_thread(thread_id);
        }
        title
    };
    let _ = app.emit(
        crate::acp::EV_TURN,
        serde_json::json!({
            "threadId": thread_id,
            "running": running,
            "stopReason": stop_reason,
        }),
    );
    let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
    if !running && matches!(stop_reason, Some("end_turn" | "error")) && !title.is_empty() {
        let body = cli_kind.done_notification(stop_reason == Some("error"));
        crate::sys_notify::notify_thread_done(
            app,
            thread_id,
            &title,
            body,
            crate::acp::EV_NOTIFY_OPEN,
        );
    }
}

// ============================================================================
// Devin CLI 终端适配（会话恢复、实时状态、ATIF 世界线、标题同步）
// ============================================================================

fn devin_cli_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join("devin").join("cli"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join("Library/Application Support/devin/cli"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })
            .map(|d| d.join("devin/cli"))
    }
}

fn is_valid_devin_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn devin_session_exists(cli_dir: &Path, sid: &str) -> bool {
    is_valid_devin_session_id(sid)
        && (cli_dir.join("transcripts").join(format!("{sid}.json")).is_file()
            || cli_dir.join("sessions.db").is_file())
}

fn is_devin_executable(token: &str, configured_path: &str) -> bool {
    let unquoted = token.trim().trim_matches('"').trim_matches('\'');
    if unquoted.is_empty() {
        return false;
    }
    let name = Path::new(unquoted)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    if matches!(name.as_str(), "devin" | "devin.exe" | "devin.cmd" | "devin.bat") {
        return true;
    }
    let cfg = configured_path.trim().trim_matches('"').trim_matches('\'');
    if cfg.is_empty() {
        return false;
    }
    if cfg!(windows) {
        if unquoted.eq_ignore_ascii_case(cfg) {
            return true;
        }
        let cfg_name = Path::new(cfg)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cfg)
            .to_ascii_lowercase();
        !cfg_name.is_empty() && name == cfg_name
    } else {
        unquoted == cfg
    }
}

fn is_devin_non_interactive_tail(tail: &str) -> bool {
    let tokens = split_shell_tokens(tail);
    let Some(first) = tokens.first() else {
        return false;
    };
    if matches!(
        first.as_str(),
        "acp"
            | "auth"
            | "cloud"
            | "desktop"
            | "doctor"
            | "forward"
            | "help"
            | "list"
            | "ls"
            | "mcp"
            | "migrate"
            | "models"
            | "plugins"
            | "rm"
            | "rules"
            | "sandbox"
            | "setup"
            | "skills"
            | "ssh"
            | "uninstall"
            | "update"
            | "version"
    ) {
        return true;
    }
    tokens.iter().any(|tok| {
        matches!(
            tok.as_str(),
            "-p" | "--print" | "-h" | "--help" | "-V" | "--version"
        ) || tok.starts_with("--print=")
    })
}

fn interactive_devin_line<'a>(
    line: &'a str,
    devin_path: &str,
) -> Option<(&'a str, &'a str, &'a str, &'a str)> {
    let (indent, prefix, exe_tok, tail) = split_interactive_command(line)?;
    if !is_devin_executable(exe_tok, devin_path) || is_devin_non_interactive_tail(tail) {
        return None;
    }
    Some((indent, prefix, exe_tok, tail))
}

fn rewrite_devin_line(
    line: &str,
    devin_path: &str,
    resume_id: Option<&str>,
) -> Option<String> {
    let (indent, prefix, exe_tok, tail) = interactive_devin_line(line, devin_path)?;
    let tokens = split_shell_tokens(tail);
    let has_resume = tokens.iter().any(|tok| {
        matches!(tok.as_str(), "-r" | "--resume" | "-c" | "--continue")
            || tok.starts_with("--resume=")
    });
    let mut injected = String::new();
    if let Some(sid) = resume_id.filter(|id| is_valid_devin_session_id(id) && !has_resume) {
        injected.push_str(" --resume ");
        injected.push_str(sid);
    }
    Some(format!("{indent}{prefix}{exe_tok}{injected}{tail}"))
}

fn rewrite_devin_init_command(
    raw: &str,
    devin_path: &str,
    resume_id: Option<&str>,
) -> Option<String> {
    let mut matched = false;
    let mut lines = Vec::new();
    for line in raw.replace("\r\n", "\n").split('\n') {
        if let Some(updated) = rewrite_devin_line(line, devin_path, resume_id) {
            matched = true;
            lines.push(updated);
        } else {
            lines.push(line.to_string());
        }
    }
    matched.then(|| lines.join("\n"))
}

fn resolve_devin_terminal_program(configured: &str) -> Result<PathBuf, String> {
    let configured = configured.trim().trim_matches(['"', '\'']);
    let configured = if configured.is_empty() { "devin" } else { configured };
    let resolved = crate::acp::resolve_program_on_path(configured).ok_or_else(|| {
        format!("未找到 Devin CLI（{configured}），请检查设置或 PATH")
    })?;
    #[cfg(windows)]
    {
        let is_batch = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        if is_batch {
            if let Some(parent) = resolved.parent() {
                for pkg in ["devin-win32-x64", "devin-win32-arm64"] {
                    let native = parent
                        .join("node_modules")
                        .join("devin")
                        .join("node_modules")
                        .join(pkg)
                        .join("bin")
                        .join("devin.exe");
                    if native.is_file() {
                        return Ok(native);
                    }
                }
            }
        }
    }
    Ok(resolved)
}

fn devin_command_args(
    bypass_permissions: bool,
    model: Option<&str>,
    resume_id: Option<&str>,
) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    if bypass_permissions {
        args.push("--permission-mode".into());
        args.push("dangerous".into());
        args.push("--respect-workspace-trust".into());
        args.push("false".into());
    }
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        args.push("--model".into());
        args.push(m.into());
    }
    if let Some(sid) = resume_id.filter(|id| is_valid_devin_session_id(id)) {
        args.push("--resume".into());
        args.push(sid.into());
    }
    args
}

fn devin_command(
    program: &Path,
    cwd: &Path,
    bypass_permissions: bool,
    model: Option<&str>,
    resume_id: Option<&str>,
    wire_log_path: Option<&Path>,
) -> Result<CommandBuilder, String> {
    if model.is_some_and(|m| m.contains('\0')) {
        return Err("Devin CLI 模型参数含有无效字符".into());
    }
    if !cwd.is_dir() {
        return Err(format!("终端工作目录不存在：{}", cwd.display()));
    }
    let args = devin_command_args(bypass_permissions, model, resume_id);
    let is_batch = cfg!(windows)
        && program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let mut command = if is_batch {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        let mut cmd = CommandBuilder::new(comspec);
        cmd.arg("/C");
        cmd.arg(program.as_os_str());
        cmd.args(args);
        cmd
    } else {
        let mut cmd = CommandBuilder::new(program.as_os_str());
        cmd.args(args);
        cmd
    };
    command.cwd(dunce::simplified(cwd));
    apply_terminal_env(&mut command, Some(TerminalCliKind::Devin));
    if let Some(wire_path) = wire_log_path {
        command.env(DEVIN_WIRE_LOG_ENV_VAR, wire_path);
    }
    Ok(command)
}

fn extract_devin_step_message(val: &serde_json::Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.is_empty() {
                    parts.push(s.to_string());
                }
            } else if let Some(s) = item["text"].as_str().or_else(|| item["content"].as_str()) {
                if !s.is_empty() {
                    parts.push(s.to_string());
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn is_devin_ask_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("ask_user_question")
        || trimmed.eq_ignore_ascii_case("ask_question")
        || trimmed
            .rsplit_once(':')
            .is_some_and(|(_, suffix)| {
                suffix.eq_ignore_ascii_case("ask_user_question")
                    || suffix.eq_ignore_ascii_case("ask_question")
            })
}

fn parse_devin_ask_questions_from_value(raw_args: &serde_json::Value) -> Option<Vec<AgyAskQuestion>> {
    let parsed_args;
    let args = if raw_args.is_object() {
        raw_args
    } else if let Some(raw) = raw_args.as_str() {
        parsed_args = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        &parsed_args
    } else {
        return None;
    };
    let arr = args["questions"].as_array()?;
    let mut questions = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(question) = item["question"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let options = item["options"]
            .as_array()
            .map(|opts| {
                opts.iter()
                    .filter_map(|opt| {
                        opt.as_str()
                            .or_else(|| opt["label"].as_str())
                            .or_else(|| opt["text"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let is_multi_select = item["multiSelect"]
            .as_bool()
            .or_else(|| item["multi_select"].as_bool())
            .or_else(|| item["is_multi_select"].as_bool())
            .or_else(|| item["isMultiSelect"].as_bool())
            .unwrap_or(false);
        questions.push(AgyAskQuestion {
            question: question.to_string(),
            options,
            is_multi_select,
            answers: Vec::new(),
            skipped: false,
        });
    }
    (!questions.is_empty()).then_some(questions)
}

fn parse_devin_ask_tool_call(tc: &serde_json::Value) -> Option<Vec<AgyAskQuestion>> {
    let raw_args = if !tc["arguments"].is_null() {
        &tc["arguments"]
    } else {
        &tc["args"]
    };
    parse_devin_ask_questions_from_value(raw_args)
}

fn read_devin_transcript_turns(transcript_path: &Path) -> Vec<AgyTurn> {
    let Ok(text) = std::fs::read_to_string(transcript_path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let fallback_model = root["agent"]["model_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(steps) = root["steps"].as_array() else {
        return Vec::new();
    };
    let mut turns: Vec<AgyTurn> = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let source = step["source"].as_str().unwrap_or("");
        if source == "user" {
            let prompt = extract_devin_step_message(&step["message"])
                .trim()
                .to_string();
            if prompt.is_empty() {
                continue;
            }
            if let Some(prev) = turns.last_mut() {
                for ask in &mut prev.asks {
                    if ask.status == AgyAskStatus::Pending {
                        ask.status = AgyAskStatus::Cancelled;
                    }
                }
            }
            turns.push(AgyTurn {
                index: turns.len() + 1,
                prompt,
                prompt_timestamp: parse_rfc3339_ms(step["timestamp"].as_str()),
                ..Default::default()
            });
            continue;
        }
        if source == "agent" {
            let Some(last) = turns.last_mut() else {
                continue;
            };
            let step_index = step["step_id"].as_u64().unwrap_or((idx + 1) as u64);
            for ask in &mut last.asks {
                if ask.step_index < step_index && ask.status == AgyAskStatus::Pending {
                    ask.status = AgyAskStatus::Answered;
                }
            }
            let tool_calls = step["tool_calls"].as_array();
            let has_tool_calls = tool_calls.is_some_and(|arr| !arr.is_empty());
            if let Some(calls) = tool_calls {
                let mut obs_by_id: HashMap<String, String> = HashMap::new();
                if let Some(results) = step["observation"]["results"].as_array() {
                    for res in results {
                        if let Some(cid) = res["source_call_id"].as_str() {
                            let body = extract_devin_step_message(&res["content"]);
                            obs_by_id.insert(cid.to_string(), body);
                        }
                    }
                }
                let ask_calls: Vec<(usize, String, Vec<AgyAskQuestion>)> = calls
                    .iter()
                    .enumerate()
                    .filter_map(|(call_idx, tc)| {
                        let name = tc["function_name"]
                            .as_str()
                            .or_else(|| tc["name"].as_str())?;
                        if !is_devin_ask_tool_name(name) {
                            return None;
                        }
                        let questions = parse_devin_ask_tool_call(tc)?;
                        let call_id = tc["tool_call_id"].as_str().unwrap_or("").to_string();
                        Some((call_idx, call_id, questions))
                    })
                    .collect();
                if !ask_calls.is_empty() {
                    let message_text = extract_devin_step_message(&step["message"]);
                    let preamble = (!message_text.trim().is_empty())
                        .then(|| message_text.trim().to_string());
                    let ts = parse_rfc3339_ms(step["timestamp"].as_str());
                    let timestamp = (ts > 0).then_some(ts);
                    let multi_call = ask_calls.len() > 1;
                    for (call_idx, call_id, mut questions) in ask_calls {
                        let id = if multi_call {
                            format!("{step_index}:{call_idx}")
                        } else {
                            step_index.to_string()
                        };
                        let obs = (!call_id.is_empty())
                            .then(|| obs_by_id.get(&call_id))
                            .flatten();
                        let (status, raw_answer) = if let Some(obs_text) = obs {
                            let trimmed = obs_text.trim();
                            let lower = trimmed.to_ascii_lowercase();
                            if lower.contains("cancel") || lower.contains("declined") {
                                (AgyAskStatus::Cancelled, (!trimmed.is_empty()).then(|| trimmed.to_string()))
                            } else {
                                parse_ask_question_output(trimmed, &mut questions);
                                (AgyAskStatus::Answered, (!trimmed.is_empty()).then(|| trimmed.to_string()))
                            }
                        } else {
                            (AgyAskStatus::Pending, None)
                        };
                        last.asks.push(AgyAskBlock {
                            id,
                            step_index,
                            preamble: preamble.clone(),
                            questions,
                            status,
                            raw_answer,
                            timestamp,
                        });
                    }
                }
                let step_ts_raw = parse_rfc3339_ms(step["timestamp"].as_str());
                let step_ts = (step_ts_raw > 0).then_some(step_ts_raw);
                for (call_idx, tc) in calls.iter().enumerate() {
                    let Some(name) = tc["function_name"]
                        .as_str()
                        .or_else(|| tc["name"].as_str())
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    if is_devin_ask_tool_name(name) {
                        continue;
                    }
                    let raw_args = if !tc["arguments"].is_null() {
                        &tc["arguments"]
                    } else {
                        &tc["args"]
                    };
                    let (kind, title, locations, input_preview) =
                        classify_cli_tool_call(name, raw_args);
                    let call_id = tc["tool_call_id"].as_str().unwrap_or("");
                    let obs = (!call_id.is_empty())
                        .then(|| obs_by_id.get(call_id))
                        .flatten();
                    last.process_items.push(AgyProcessItem {
                        id: if call_id.is_empty() {
                            format!("devin-tool:{step_index}:{call_idx}")
                        } else {
                            call_id.to_string()
                        },
                        step_index,
                        item_type: "tool".into(),
                        kind: Some(kind),
                        title,
                        status: Some(if obs.is_some() { "completed" } else { "in_progress" }.into()),
                        locations,
                        input_preview,
                        output_preview: obs
                            .map(|s| truncate_cli_preview(s, 2400))
                            .filter(|s| !s.is_empty()),
                        timestamp: step_ts,
                        duration_ms: None,
                    });
                }
            }
            if has_tool_calls {
                continue;
            }
            let content = extract_devin_step_message(&step["message"]);
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }
            let ts = parse_rfc3339_ms(step["timestamp"].as_str());
            let resp_ts = (ts > 0).then_some(ts);
            let model = step["model_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| fallback_model.clone());
            let entry = AgyTurnResponse {
                step_index,
                text: trimmed.to_string(),
                timestamp: resp_ts,
                model: model.clone(),
            };
            if let Some(existing) = last.responses.iter_mut().find(|r| r.step_index == step_index) {
                *existing = entry;
            } else {
                last.responses.push(entry);
            }
            last.response = Some(trimmed.to_string());
            last.response_timestamp = resp_ts;
            last.model = model;
        }
    }
    turns
}

fn read_devin_turns(cli_dir: &Path, session_id: &str) -> Vec<AgyTurn> {
    if !is_valid_devin_session_id(session_id) {
        return Vec::new();
    }
    read_devin_transcript_turns(&cli_dir.join("transcripts").join(format!("{session_id}.json")))
}

fn devin_log_file_pid(file_name: &str) -> Option<u32> {
    let stem = file_name.strip_prefix("devin_")?.strip_suffix(".log")?;
    let (_, pid_str) = stem.rsplit_once('_')?;
    pid_str.parse::<u32>().ok().filter(|&p| p > 0)
}

fn extract_devin_wire_model_label(update: &serde_json::Value) -> Option<String> {
    let options = update["configOptions"].as_array()?;
    for opt in options {
        let is_model = opt["id"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("model"))
            || opt["category"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("model"));
        if !is_model {
            continue;
        }
        let current = opt["currentValue"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if let Some(items) = opt["options"].as_array() {
            for item in items {
                if item["value"].as_str().map(str::trim) == Some(current) {
                    if let Some(name) = item["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(name.to_string());
                    }
                }
                if let Some(group_items) = item["options"].as_array() {
                    for sub in group_items {
                        if sub["value"].as_str().map(str::trim) == Some(current) {
                            if let Some(name) = sub["name"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                return Some(name.to_string());
                            }
                        }
                    }
                }
            }
        }
        return Some(current.to_string());
    }
    None
}

fn extract_devin_wire_content_text(content: &serde_json::Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(obj) = content.as_object() {
        if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
            return text.to_string();
        }
        if let Some(inner) = obj.get("content") {
            let nested = extract_devin_wire_content_text(inner);
            if !nested.is_empty() {
                return nested;
            }
        }
        return String::new();
    }
    if let Some(arr) = content.as_array() {
        let mut out = String::new();
        for item in arr {
            let part = extract_devin_wire_content_text(item);
            if !part.is_empty() {
                out.push_str(&part);
            }
        }
        return out;
    }
    String::new()
}

fn classify_devin_stop_phase(cause: Option<&str>, error_message: Option<&str>) -> AgyAgentPhase {
    if error_message.is_some_and(|m| !m.trim().is_empty()) {
        return AgyAgentPhase::Error;
    }
    match cause.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("complete" | "cancelled" | "canceled" | "interrupted" | "tool_rejected") => {
            AgyAgentPhase::Idle
        }
        _ => AgyAgentPhase::Error,
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DevinWireDelta {
    phase: Option<AgyAgentPhase>,
    model_changed: bool,
    title: Option<String>,
    turns_changed: bool,
    turn_stopped: bool,
    turn_cancelled: bool,
    session_reset: bool,
}

/// 消费 Devin CLI 通过 `CHISEL_ACP_WIRE_LOG` 写出的实时 ACP JSONL 协议流：
/// - 启动阶段区分冷启动/历史回放（`available_commands_update` 之前不误报 `Working`）与真实就绪态（`Idle`）；
/// - 仅在会话真正落盘（恢复已有会话或收到 `user_message_chunk` / `agent_message_chunk` / 非空 `steps`）后才暴露持久化 `session_id`；
/// - 实时聚合用户提问、流式回复、工具调用、问答卡片与终态停止原因（含额度耗尽/取消/异常），不依赖回合结束后的 ATIF 导出。
#[derive(Debug)]
struct DevinWireTracker {
    initial_resume_id: Option<String>,
    saw_any_event: bool,
    session_id: Option<String>,
    session_persisted: bool,
    session_ready: bool,
    phase: Option<AgyAgentPhase>,
    model_label: Option<String>,
    title: Option<String>,
    title_updates: u32,
    turns: Vec<AgyTurn>,
    seen_user_msg_ids: HashSet<String>,
    active_user_msg_id: Option<String>,
    stream_msg_steps: HashMap<String, (usize, u64)>,
    stream_buffers: HashMap<(usize, u64), String>,
    active_anon_msg_step: Option<(usize, u64)>,
    ask_call_map: HashMap<String, (usize, String)>,
    next_step_index: u64,
}

impl DevinWireTracker {
    fn new(initial_resume_id: Option<String>) -> Self {
        Self {
            initial_resume_id,
            saw_any_event: false,
            session_id: None,
            session_persisted: false,
            session_ready: false,
            phase: None,
            model_label: None,
            title: None,
            title_updates: 0,
            turns: Vec::new(),
            seen_user_msg_ids: HashSet::new(),
            active_user_msg_id: None,
            stream_msg_steps: HashMap::new(),
            stream_buffers: HashMap::new(),
            active_anon_msg_step: None,
            ask_call_map: HashMap::new(),
            next_step_index: 1,
        }
    }

    fn persisted_session_id(&self) -> Option<&str> {
        self.session_persisted
            .then_some(self.session_id.as_deref())
            .flatten()
    }

    fn reset_for_session(&mut self, sid: &str, persisted: bool) {
        self.session_id = Some(sid.to_string());
        self.session_persisted = persisted;
        self.session_ready = false;
        self.phase = None;
        self.title = None;
        self.title_updates = 0;
        self.turns.clear();
        self.seen_user_msg_ids.clear();
        self.active_user_msg_id = None;
        self.stream_msg_steps.clear();
        self.stream_buffers.clear();
        self.active_anon_msg_step = None;
        self.ask_call_map.clear();
        self.next_step_index = 1;
    }

    fn set_phase(&mut self, next: AgyAgentPhase, delta: &mut DevinWireDelta) {
        if self.phase != Some(next) {
            self.phase = Some(next);
            delta.phase = Some(next);
        }
    }

    fn settle_pending_asks_cancelled(&mut self, delta: &mut DevinWireDelta) {
        for turn in &mut self.turns {
            for ask in &mut turn.asks {
                if ask.status == AgyAskStatus::Pending {
                    ask.status = AgyAskStatus::Cancelled;
                    delta.turns_changed = true;
                }
            }
        }
    }

    fn ingest_line(&mut self, line: &str) -> DevinWireDelta {
        let mut delta = DevinWireDelta::default();
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            return delta;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            return delta;
        };
        if !val.is_object() {
            return delta;
        }

        // 1. AgentStoppedNotification（回合终态：complete / cancelled / quota_exhausted 等）
        let stopped_obj = if val.get("cause").and_then(|v| v.as_str()).is_some() {
            Some(&val)
        } else if val["method"]
            .as_str()
            .is_some_and(|m| m.contains("agent_stopped"))
            && val["params"].is_object()
        {
            Some(&val["params"])
        } else {
            None
        };
        if let Some(stopped) = stopped_obj {
            self.saw_any_event = true;
            self.session_ready = true;
            self.active_anon_msg_step = None;
            self.active_user_msg_id = None;
            if let Some(model) = stopped["stats"]["modelLabel"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if self.model_label.as_deref() != Some(model) {
                    self.model_label = Some(model.to_string());
                    delta.model_changed = true;
                }
            }
            let cause = stopped["cause"].as_str();
            let err_msg = stopped["errorMessage"]
                .as_str()
                .or_else(|| stopped["error_message"].as_str());
            let next_phase = classify_devin_stop_phase(cause, err_msg);
            self.settle_pending_asks_cancelled(&mut delta);
            self.set_phase(next_phase, &mut delta);
            delta.turn_stopped = true;
            delta.turn_cancelled = err_msg.is_none_or(|m| m.trim().is_empty())
                && matches!(
                    cause.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
                    Some("cancelled" | "canceled" | "interrupted")
                );
            return delta;
        }

        // 2. 权限审批 / Elicitation 请求（JSON-RPC 请求或裸 params 对象）
        let method = val["method"].as_str().unwrap_or("");
        if method == "session/request_permission"
            || method == "elicitation/create"
            || (val.get("toolCall").is_some() && val.get("options").is_some())
            || val.get("requestedSchema").is_some()
        {
            self.saw_any_event = true;
            if self.session_ready {
                self.set_phase(AgyAgentPhase::Reviewing, &mut delta);
            }
            return delta;
        }

        // 3. SessionNotification: { sessionId, update: { sessionUpdate, ... } }
        let update_obj = if val["update"].is_object() {
            &val["update"]
        } else if val["params"]["update"].is_object() {
            &val["params"]["update"]
        } else {
            return delta;
        };
        let Some(kind) = update_obj["sessionUpdate"].as_str() else {
            return delta;
        };
        self.saw_any_event = true;

        let sid_opt = val["sessionId"]
            .as_str()
            .or_else(|| val["params"]["sessionId"].as_str())
            .map(str::trim)
            .filter(|s| is_valid_devin_session_id(s));
        if let Some(sid) = sid_opt {
            if self.session_id.as_deref() != Some(sid) {
                if self.session_id.is_some() {
                    self.reset_for_session(sid, false);
                    delta.session_reset = true;
                } else {
                    let resumed = self.initial_resume_id.as_deref() == Some(sid);
                    self.session_id = Some(sid.to_string());
                    self.session_persisted = resumed;
                }
            }
        }

        match kind {
            "config_option_update" => {
                if let Some(model) = extract_devin_wire_model_label(update_obj) {
                    if self.model_label.as_deref() != Some(model.as_str()) {
                        self.model_label = Some(model);
                        delta.model_changed = true;
                    }
                }
            }
            "available_commands_update" => {
                self.session_ready = true;
                if self.phase.is_none() {
                    self.set_phase(AgyAgentPhase::Idle, &mut delta);
                }
            }
            "session_info_update" => {
                if let Some(title) = update_obj["title"]
                    .as_str()
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| !s.is_empty())
                {
                    if self.title.as_deref() != Some(title.as_str()) {
                        self.title = Some(title.clone());
                        self.title_updates = self.title_updates.saturating_add(1);
                        delta.title = Some(title);
                    }
                }
                if let Some(state) = update_obj["_meta"]["cognition.ai/daemon/sessionStatus"]
                    ["state"]
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                {
                    match state.as_str() {
                        "working" => {
                            self.session_ready = true;
                            if !self.phase.is_some_and(AgyAgentPhase::is_running) {
                                self.set_phase(AgyAgentPhase::Working, &mut delta);
                            }
                        }
                        "waiting" => {
                            if self.session_ready
                                && self.phase.is_some_and(AgyAgentPhase::is_running)
                            {
                                self.set_phase(AgyAgentPhase::Reviewing, &mut delta);
                            }
                        }
                        "idle" => {
                            if self.session_ready && self.phase != Some(AgyAgentPhase::Error) {
                                self.settle_pending_asks_cancelled(&mut delta);
                                self.set_phase(AgyAgentPhase::Idle, &mut delta);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user_message_chunk" => {
                let raw_text = extract_devin_wire_content_text(&update_obj["content"]);
                let trimmed = raw_text.trim();
                if trimmed.is_empty() {
                    return delta;
                }
                self.session_persisted = true;
                self.active_anon_msg_step = None;
                let msg_id = update_obj["_meta"]["cognition.ai/clientMessageId"]
                    .as_str()
                    .or_else(|| update_obj["_meta"]["cognition.ai/eventId"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut appended_existing = false;
                if let Some(id) = msg_id {
                    if self.active_user_msg_id.as_deref() == Some(id) {
                        appended_existing = true;
                        if let Some(last) = self.turns.last_mut() {
                            if last.responses.is_empty() && last.prompt != trimmed {
                                last.prompt.push_str(&raw_text);
                                last.prompt = last.prompt.trim().to_string();
                                delta.turns_changed = true;
                            }
                        }
                    } else if self.seen_user_msg_ids.contains(id) {
                        appended_existing = true;
                    } else {
                        self.seen_user_msg_ids.insert(id.to_string());
                        self.active_user_msg_id = Some(id.to_string());
                    }
                } else {
                    self.active_user_msg_id = None;
                }
                if !appended_existing {
                    self.settle_pending_asks_cancelled(&mut delta);
                    let mut prompt_ts =
                        parse_rfc3339_ms(update_obj["_meta"]["cognition.ai/timestamp"].as_str());
                    if prompt_ts == 0 && self.session_ready {
                        prompt_ts = crate::threads::now_ms();
                    }
                    self.turns.push(AgyTurn {
                        index: self.turns.len() + 1,
                        prompt: trimmed.to_string(),
                        prompt_timestamp: prompt_ts,
                        ..Default::default()
                    });
                    delta.turns_changed = true;
                }
                if self.session_ready {
                    self.set_phase(AgyAgentPhase::Working, &mut delta);
                }
            }
            "agent_message_chunk" => {
                let raw_text = extract_devin_wire_content_text(&update_obj["content"]);
                if raw_text.is_empty() {
                    return delta;
                }
                self.session_persisted = true;
                self.active_user_msg_id = None;
                if let Some(turn_idx) = self.turns.len().checked_sub(1) {
                    let msg_key = update_obj["_meta"]["cognition.ai/streamingMessageId"]
                        .as_str()
                        .or_else(|| update_obj["_meta"]["cognition.ai/eventId"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let step_index = if let Some(key) = msg_key {
                        self.active_anon_msg_step = None;
                        if let Some(&(saved_turn, saved_step)) = self.stream_msg_steps.get(key) {
                            if saved_turn == turn_idx {
                                saved_step
                            } else {
                                let step = self.next_step_index;
                                self.next_step_index = self.next_step_index.saturating_add(1);
                                self.stream_msg_steps
                                    .insert(key.to_string(), (turn_idx, step));
                                step
                            }
                        } else {
                            let step = self.next_step_index;
                            self.next_step_index = self.next_step_index.saturating_add(1);
                            self.stream_msg_steps
                                .insert(key.to_string(), (turn_idx, step));
                            step
                        }
                    } else if let Some((saved_turn, saved_step)) = self.active_anon_msg_step {
                        if saved_turn == turn_idx {
                            saved_step
                        } else {
                            let step = self.next_step_index;
                            self.next_step_index = self.next_step_index.saturating_add(1);
                            self.active_anon_msg_step = Some((turn_idx, step));
                            step
                        }
                    } else {
                        let step = self.next_step_index;
                        self.next_step_index = self.next_step_index.saturating_add(1);
                        self.active_anon_msg_step = Some((turn_idx, step));
                        step
                    };
                    let buf = self
                        .stream_buffers
                        .entry((turn_idx, step_index))
                        .or_default();
                    buf.push_str(&raw_text);
                    let trimmed = buf.trim().to_string();
                    if !trimmed.is_empty() {
                        let parsed_ts =
                            parse_rfc3339_ms(update_obj["_meta"]["cognition.ai/timestamp"].as_str());
                        let resp_ts = if parsed_ts > 0 {
                            Some(parsed_ts)
                        } else if self.session_ready {
                            Some(crate::threads::now_ms())
                        } else {
                            None
                        };
                        let turn = &mut self.turns[turn_idx];
                        for ask in &mut turn.asks {
                            if ask.step_index < step_index && ask.status == AgyAskStatus::Pending {
                                ask.status = AgyAskStatus::Answered;
                            }
                        }
                        if let Some(existing) =
                            turn.responses.iter_mut().find(|r| r.step_index == step_index)
                        {
                            existing.text = trimmed.clone();
                            if existing.timestamp.is_none() {
                                existing.timestamp = resp_ts;
                            }
                            if self.model_label.is_some() {
                                existing.model = self.model_label.clone();
                            }
                        } else {
                            turn.responses.push(AgyTurnResponse {
                                step_index,
                                text: trimmed.clone(),
                                timestamp: resp_ts,
                                model: self.model_label.clone(),
                            });
                        }
                        turn.response = Some(trimmed);
                        if resp_ts.is_some() {
                            turn.response_timestamp = resp_ts;
                        }
                        if self.model_label.is_some() {
                            turn.model = self.model_label.clone();
                        }
                        delta.turns_changed = true;
                    }
                }
                if self.session_ready {
                    self.set_phase(AgyAgentPhase::Working, &mut delta);
                }
            }
            "agent_thought_chunk" => {
                self.session_persisted = true;
                self.active_anon_msg_step = None;
                self.active_user_msg_id = None;
                let raw_thought = extract_devin_wire_content_text(&update_obj["content"]);
                if !raw_thought.is_empty() {
                    if let Some(turn) = self.turns.last_mut() {
                        if let Some(last_proc) = turn
                            .process_items
                            .last_mut()
                            .filter(|p| p.item_type == "thought")
                        {
                            if last_proc.title.chars().count() < 4000 {
                                last_proc.title.push_str(&raw_thought);
                                if last_proc.title.chars().count() > 4000 {
                                    last_proc.title = truncate_cli_preview(&last_proc.title, 4000);
                                }
                                delta.turns_changed = true;
                            }
                        } else {
                            let step = self.next_step_index;
                            self.next_step_index = self.next_step_index.saturating_add(1);
                            turn.process_items.push(AgyProcessItem {
                                id: format!("devin-thought:{step}"),
                                step_index: step,
                                item_type: "thought".into(),
                                kind: None,
                                title: truncate_cli_preview(&raw_thought, 4000),
                                status: None,
                                locations: Vec::new(),
                                input_preview: None,
                                output_preview: None,
                                timestamp: self.session_ready.then(crate::threads::now_ms),
                                duration_ms: None,
                            });
                            delta.turns_changed = true;
                        }
                    }
                }
                if self.session_ready && !self.phase.is_some_and(AgyAgentPhase::is_running) {
                    self.set_phase(AgyAgentPhase::Working, &mut delta);
                }
            }
            "tool_call" | "tool_call_update" => {
                self.active_anon_msg_step = None;
                self.active_user_msg_id = None;
                let tool_call_id = update_obj["toolCallId"].as_str().unwrap_or("").trim();
                let tool_name = update_obj["_meta"]["cognition.ai/toolName"]
                    .as_str()
                    .or_else(|| update_obj["title"].as_str())
                    .or_else(|| update_obj["name"].as_str())
                    .or_else(|| update_obj["kind"].as_str())
                    .unwrap_or("");
                let status = update_obj["status"]
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase());
                let is_terminal = matches!(
                    status.as_deref(),
                    Some("completed" | "failed" | "cancelled" | "canceled")
                );
                let is_ask = is_devin_ask_tool_name(tool_name)
                    || (!tool_call_id.is_empty() && self.ask_call_map.contains_key(tool_call_id));
                if is_ask {
                    if !is_terminal {
                        if let Some(questions) =
                            parse_devin_ask_questions_from_value(&update_obj["rawInput"])
                        {
                            if let Some(turn_idx) = self.turns.len().checked_sub(1) {
                                let step_index = self.next_step_index;
                                let ask_id = if !tool_call_id.is_empty() {
                                    tool_call_id.to_string()
                                } else {
                                    step_index.to_string()
                                };
                                if !self.turns[turn_idx].asks.iter().any(|a| a.id == ask_id) {
                                    self.next_step_index = self.next_step_index.saturating_add(1);
                                    self.turns[turn_idx].asks.push(AgyAskBlock {
                                        id: ask_id.clone(),
                                        step_index,
                                        preamble: None,
                                        questions,
                                        status: AgyAskStatus::Pending,
                                        raw_answer: None,
                                        timestamp: self
                                            .session_ready
                                            .then(crate::threads::now_ms),
                                    });
                                    if !tool_call_id.is_empty() {
                                        self.ask_call_map
                                            .insert(tool_call_id.to_string(), (turn_idx, ask_id));
                                    }
                                    delta.turns_changed = true;
                                }
                            }
                        }
                        if self.session_ready {
                            self.set_phase(AgyAgentPhase::Reviewing, &mut delta);
                        }
                    } else {
                        if let Some((turn_idx, ask_id)) = (!tool_call_id.is_empty())
                            .then(|| self.ask_call_map.get(tool_call_id).cloned())
                            .flatten()
                        {
                            let raw_out = {
                                let primary = extract_devin_wire_content_text(&update_obj["rawOutput"]);
                                if !primary.trim().is_empty() {
                                    primary
                                } else {
                                    extract_devin_wire_content_text(&update_obj["content"])
                                }
                            };
                            let trimmed_out = raw_out.trim();
                            if let Some(ask) = self.turns[turn_idx]
                                .asks
                                .iter_mut()
                                .find(|a| a.id == ask_id)
                            {
                                let lower = trimmed_out.to_ascii_lowercase();
                                if matches!(
                                    status.as_deref(),
                                    Some("cancelled" | "canceled" | "failed")
                                ) || lower.contains("cancel")
                                    || lower.contains("declined")
                                {
                                    ask.status = AgyAskStatus::Cancelled;
                                } else {
                                    parse_ask_question_output(trimmed_out, &mut ask.questions);
                                    ask.status = AgyAskStatus::Answered;
                                }
                                if !trimmed_out.is_empty() {
                                    ask.raw_answer = Some(trimmed_out.to_string());
                                }
                                delta.turns_changed = true;
                            }
                        }
                        if self.session_ready && self.phase == Some(AgyAgentPhase::Reviewing) {
                            self.set_phase(AgyAgentPhase::Working, &mut delta);
                        }
                    }
                } else {
                    if let Some(turn) = self.turns.last_mut() {
                        let proc_id = if !tool_call_id.is_empty() {
                            format!("devin-tool:{tool_call_id}")
                        } else {
                            let step = self.next_step_index;
                            self.next_step_index = self.next_step_index.saturating_add(1);
                            format!("devin-tool:{step}")
                        };
                        let (kind, classified_title, locations, input_preview) =
                            classify_cli_tool_call(tool_name, &update_obj["rawInput"]);
                        let explicit_title = update_obj["title"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| truncate_cli_preview(s, 110));
                        let proc_status = match status.as_deref() {
                            Some("completed") => "completed",
                            Some("failed" | "cancelled" | "canceled") => "failed",
                            _ => "in_progress",
                        };
                        let raw_out = {
                            let primary = extract_devin_wire_content_text(&update_obj["rawOutput"]);
                            if !primary.trim().is_empty() {
                                primary
                            } else {
                                extract_devin_wire_content_text(&update_obj["content"])
                            }
                        };
                        let out_preview = (!raw_out.trim().is_empty())
                            .then(|| truncate_cli_preview(&raw_out, 2400));
                        if let Some(existing) = turn.process_items.iter_mut().find(|p| p.id == proc_id) {
                            existing.status = Some(proc_status.into());
                            if let Some(t) = explicit_title {
                                existing.title = t;
                            } else if !classified_title.is_empty() && existing.title.is_empty() {
                                existing.title = classified_title;
                            }
                            if !locations.is_empty() && existing.locations.is_empty() {
                                existing.locations = locations;
                            }
                            if input_preview.is_some() && existing.input_preview.is_none() {
                                existing.input_preview = input_preview;
                            }
                            if out_preview.is_some() {
                                existing.output_preview = out_preview;
                            }
                        } else {
                            let step = self.next_step_index;
                            self.next_step_index = self.next_step_index.saturating_add(1);
                            turn.process_items.push(AgyProcessItem {
                                id: proc_id,
                                step_index: step,
                                item_type: "tool".into(),
                                kind: Some(kind),
                                title: explicit_title.unwrap_or(classified_title),
                                status: Some(proc_status.into()),
                                locations,
                                input_preview,
                                output_preview: out_preview,
                                timestamp: self.session_ready.then(crate::threads::now_ms),
                                duration_ms: None,
                            });
                        }
                        delta.turns_changed = true;
                    }
                    if self.session_ready {
                        match status.as_deref() {
                            Some("in_progress") => {
                                self.set_phase(AgyAgentPhase::ToolUse, &mut delta);
                            }
                            Some("completed" | "failed" | "cancelled" | "canceled") => {
                                if self.phase == Some(AgyAgentPhase::Reviewing) {
                                    self.set_phase(AgyAgentPhase::Working, &mut delta);
                                }
                            }
                            _ => {
                                if self.phase != Some(AgyAgentPhase::Reviewing) {
                                    self.set_phase(AgyAgentPhase::ToolUse, &mut delta);
                                }
                            }
                        }
                    }
                }
            }
            "steps" => {
                if update_obj["steps"]
                    .as_array()
                    .is_some_and(|arr| !arr.is_empty())
                {
                    self.session_persisted = true;
                }
            }
            _ => {}
        }

        delta
    }
}

fn parse_devin_log_line(line: &str, current: Option<AgyAgentPhase>) -> (Option<String>, Option<AgyAgentPhase>) {
    static RE_SAVED_NODES: OnceLock<Regex> = OnceLock::new();
    let re_saved_nodes = RE_SAVED_NODES.get_or_init(|| {
        Regex::new(r"Saved \d+ message nodes for session ([A-Za-z0-9_-]+)").unwrap()
    });

    let mut session_id: Option<String> = None;
    if let Some(idx) = line.find("Created new session: ") {
        let rest = &line[idx + "Created new session: ".len()..];
        if let Some(tok) = rest.split_whitespace().next().filter(|s| is_valid_devin_session_id(s)) {
            session_id = Some(tok.to_string());
        }
    } else if let Some(idx) = line.find("ACP: saved session ") {
        let rest = &line[idx + "ACP: saved session ".len()..];
        if let Some(tok) = rest.split_whitespace().next().filter(|s| is_valid_devin_session_id(s)) {
            session_id = Some(tok.to_string());
        }
    } else if let Some(cap) = re_saved_nodes.captures(line) {
        if let Some(tok) = cap.get(1).map(|m| m.as_str()).filter(|s| is_valid_devin_session_id(s)) {
            session_id = Some(tok.to_string());
        }
    } else if let Some(idx) = line.find("Exported conversation to ") {
        let rest = line[idx + "Exported conversation to ".len()..].trim();
        let path = Path::new(rest);
        if path.extension().and_then(|e| e.to_str()) == Some("json")
            && path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) == Some("transcripts")
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| is_valid_devin_session_id(s)) {
                session_id = Some(stem.to_string());
            }
        }
    }

    // 3000.14+ 的消息写入和 ATIF 导出不再携带 session/prompt span。
    let saved_nodes = session_id.is_some() && line.contains("session_db_job: chisel_agent::session_db: Saved ");
    let exported = session_id.is_some() && line.contains("chisel_agent::session_export: Exported conversation to ");
    // 注意：先匹配结束/close 事件，再匹配 method="session/prompt" 启动事件，因为结束日志行也携带 method="session/prompt"。
    let phase = if exported
        || line.contains("REPL ready; starting event loop")
        || line.contains("ACP agent child spawned and initialized")
        || (line.contains("prompt:await_turn_completion:") && line.contains(": close"))
        || line.contains("ACP: saved session ")
        || (line.contains("method=\"session/prompt\"") && line.contains("chisel_agent::acp_server: close"))
        || line.contains("method=\"session/cancel\"")
    {
        Some(AgyAgentPhase::Idle)
    } else if (line.contains("Permission decision for tool ") && line.contains("prompting user"))
        || line.contains("elicitation/create")
        || line.contains(": eliciting answers from user")
    {
        Some(AgyAgentPhase::Reviewing)
    } else if line.contains("User approved tool permission:")
        || (line.contains("Permission decision for tool ") && line.contains("auto-decided Some(Allow)"))
        || line.contains(": auto-approved by bypass mode")
        || line.contains(": hidden tool auto-approved")
        || (line.contains("method=\"session/prompt\"") && line.contains("toolbox::tools::"))
    {
        Some(AgyAgentPhase::ToolUse)
    } else if line.contains("User rejected tool permission:")
        || line.contains("method=\"session/prompt\"")
        || (saved_nodes && !current.is_some_and(AgyAgentPhase::is_running))
    {
        Some(AgyAgentPhase::Working)
    } else {
        None
    };

    (session_id, phase)
}

async fn lookup_devin_session(program: &Path, cwd: &Path, session_id: &str) -> Option<serde_json::Value> {
    let is_batch = cfg!(windows)
        && program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let mut cmd = if is_batch {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        let mut c = tokio::process::Command::new(comspec);
        c.arg("/C");
        c.arg(program);
        c.args(["list", "--format", "json"]);
        c
    } else {
        let mut c = tokio::process::Command::new(program);
        c.args(["list", "--format", "json"]);
        c
    };
    cmd.envs(crate::path_env::DEVIN_DIRECT_ENV);
    cmd.current_dir(dunce::simplified(cwd));
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::null());
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(std::time::Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let list = serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout).ok()?;
    list.into_iter().find(|item| item["id"].as_str() == Some(session_id))
}

async fn read_devin_session_title(program: &Path, cwd: &Path, session_id: &str) -> Option<String> {
    lookup_devin_session(program, cwd, session_id).await?["title"]
        .as_str()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

fn apply_devin_thread_update(
    app: &AppHandle,
    thread_id: &str,
    new_session_id: Option<&str>,
    new_title: Option<&str>,
    emit_title_generated: bool,
) {
    let state = app.state::<AppState>();
    let mut changed = false;
    let mut title_updated = false;
    {
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(thread) = store.get_mut(thread_id) {
            if let Some(sid) = new_session_id {
                if thread.devin_session_id.as_deref() != Some(sid) {
                    thread.devin_session_id = Some(sid.to_string());
                    changed = true;
                }
            }
            if let Some(title) = new_title {
                if !thread.title_locked && thread.title != title {
                    thread.title = title.to_string();
                    changed = true;
                    title_updated = true;
                }
            }
        }
        if changed {
            store.save();
        }
    }
    if changed {
        if title_updated && emit_title_generated {
            let _ = app.emit(
                crate::acp::EV_TITLE_GENERATED,
                serde_json::json!({ "threadId": thread_id }),
            );
        }
        let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
    }
}

fn watcher_poll_interval(busy: bool, quiet_ticks: u32) -> std::time::Duration {
    let ms = if busy || quiet_ticks < WATCHER_IDLE_BACKOFF_TICKS {
        WATCHER_ACTIVE_POLL_MS
    } else {
        WATCHER_IDLE_POLL_MS
    };
    std::time::Duration::from_millis(ms)
}

fn should_discover_devin_logs(
    tracked_count: usize,
    busy: bool,
    last_scan: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    let Some(last) = last_scan else {
        return true;
    };
    // Devin 会分别启动 REPL 主进程与 ACP 子进程（各写一份 devin_*.log）；
    // 在找到 2 份日志前保持 1s 快速发现，避免只发现父进程日志后直接退避 30s 漏掉子进程日志。
    let interval_secs = if tracked_count < 2 {
        DEVIN_LOG_DISCOVER_EMPTY_SECS
    } else if busy {
        DEVIN_LOG_DISCOVER_TRACKED_SECS
    } else {
        DEVIN_LOG_DISCOVER_IDLE_SECS
    };
    now.saturating_duration_since(last) >= std::time::Duration::from_secs(interval_secs)
}

fn discover_devin_log_files(
    logs_dir: &Path,
    root_pid: u32,
    started_at: std::time::SystemTime,
    existing: &HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let pids = crate::acp::descendant_pids(root_pid);
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if existing.contains(&path) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(log_pid) = devin_log_file_pid(name) else {
            continue;
        };
        if !pids.contains(&log_pid) {
            continue;
        }
        let recent = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .is_none_or(|mtime| mtime >= started_at);
        if recent {
            found.push(path);
        }
    }
    found
}

fn spawn_devin_session_watcher(
    app: AppHandle,
    manager: TerminalManager,
    session_id: String,
    session: Arc<Session>,
    thread_id: String,
    program: PathBuf,
    cwd: PathBuf,
    cli_dir: Option<PathBuf>,
    wire_log_path: Option<PathBuf>,
    initial_session_id: Option<String>,
    bind_conversation: bool,
) {
    let root_pid = session.pid;
    let started_at = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(5))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    tauri::async_runtime::spawn(async move {
        let mut tracked_logs: HashMap<PathBuf, (u64, Vec<u8>)> = HashMap::new();
        let mut wire_offset = 0u64;
        let mut wire_carry = Vec::<u8>::new();
        let mut wire_tracker = DevinWireTracker::new(initial_session_id.clone());
        let mut active_devin_id = initial_session_id;
        let mut current_phase: Option<AgyAgentPhase> = None;
        let mut saw_prompt = false;
        let mut turn_completed = false;
        let mut prompt_title_applied = false;
        let mut summary_title_applied = false;
        let mut title_attempts = 0u8;
        let mut last_title_probe: Option<std::time::Instant> = None;
        let mut last_log_discover: Option<std::time::Instant> = None;
        let mut last_transcript_stamp: Option<(PathBuf, Option<std::time::SystemTime>, u64)> = None;
        let mut last_turns: Option<Vec<AgyTurn>> = None;
        let mut quiet_ticks = 0u32;

        loop {
            let wake = session.watcher_notify.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();

            let closing = session.is_closed();
            let mut had_activity = false;

            // 1. 优先消费 CHISEL_ACP_WIRE_LOG 实时结构化事件流（毫秒级状态/模型/标题/实时对话）
            if let Some(ref wp) = wire_log_path {
                if let Ok(meta) = std::fs::metadata(wp) {
                    if meta.len() < wire_offset {
                        wire_offset = 0;
                        wire_carry.clear();
                    }
                    if meta.len() > wire_offset {
                        if let Ok(mut file) = std::fs::File::open(wp) {
                            if file.seek(SeekFrom::Start(wire_offset)).is_ok() {
                                let mut chunk = Vec::new();
                                if file.read_to_end(&mut chunk).is_ok() && !chunk.is_empty() {
                                    wire_offset += chunk.len() as u64;
                                    had_activity = true;
                                    session.touch_activity();
                                    wire_carry.extend_from_slice(&chunk);
                                    let complete_end = if closing {
                                        wire_carry.len()
                                    } else {
                                        wire_carry
                                            .iter()
                                            .rposition(|&b| b == b'\n')
                                            .map(|i| i + 1)
                                            .unwrap_or(0)
                                    };
                                    if complete_end > 0 {
                                        let text =
                                            String::from_utf8_lossy(&wire_carry[..complete_end])
                                                .into_owned();
                                        wire_carry.drain(..complete_end);
                                        let mut batch_phase: Option<AgyAgentPhase> = None;
                                        let mut batch_model_changed = false;
                                        let mut batch_turns_changed = false;
                                        let mut batch_turn_cancelled: Option<bool> = None;
                                        for line in text.lines() {
                                            let delta = wire_tracker.ingest_line(line);
                                            if delta.session_reset {
                                                active_devin_id = wire_tracker
                                                    .persisted_session_id()
                                                    .map(str::to_string);
                                                prompt_title_applied = false;
                                                summary_title_applied = false;
                                                title_attempts = 0;
                                                last_title_probe = None;
                                                last_transcript_stamp = None;
                                                last_turns = None;
                                            }
                                            if bind_conversation {
                                                if let Some(sid) =
                                                    wire_tracker.persisted_session_id()
                                                {
                                                    if active_devin_id.as_deref() != Some(sid) {
                                                        active_devin_id = Some(sid.to_string());
                                                        prompt_title_applied = false;
                                                        summary_title_applied = false;
                                                        title_attempts = 0;
                                                        last_title_probe = None;
                                                        last_transcript_stamp = None;
                                                        apply_devin_thread_update(
                                                            &app,
                                                            &thread_id,
                                                            Some(sid),
                                                            None,
                                                            false,
                                                        );
                                                    }
                                                }
                                                if let Some(ref title) = delta.title {
                                                    if wire_tracker.session_persisted
                                                        || active_devin_id.is_some()
                                                    {
                                                        let first_prompt_title = wire_tracker
                                                            .turns
                                                            .first()
                                                            .and_then(|t| {
                                                                format_prompt_title(&t.prompt)
                                                            });
                                                        apply_devin_thread_update(
                                                            &app,
                                                            &thread_id,
                                                            active_devin_id.as_deref(),
                                                            Some(title),
                                                            true,
                                                        );
                                                        prompt_title_applied = true;
                                                        if wire_tracker.title_updates >= 2
                                                            || first_prompt_title
                                                                .as_deref()
                                                                .is_some_and(|p| p != title)
                                                        {
                                                            summary_title_applied = true;
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(phase) = delta.phase {
                                                batch_phase = Some(phase);
                                                if phase.is_running() {
                                                    saw_prompt = true;
                                                    batch_turn_cancelled = Some(false);
                                                } else if saw_prompt {
                                                    turn_completed = true;
                                                    batch_turn_cancelled = Some(delta.turn_cancelled);
                                                }
                                            }
                                            if delta.model_changed {
                                                batch_model_changed = true;
                                            }
                                            if delta.turns_changed {
                                                batch_turns_changed = true;
                                            }
                                        }
                                        if let Some(phase) = batch_phase {
                                            current_phase = Some(phase);
                                            manager.apply_cli_state(
                                                &app,
                                                &session_id,
                                                &thread_id,
                                                TerminalCliKind::Devin,
                                                phase,
                                                AgyLiveStateUpdate {
                                                    coordinator_busy: Some(phase.is_running()),
                                                    model_label: wire_tracker.model_label.clone(),
                                                    turn_cancelled: batch_turn_cancelled,
                                                    ..Default::default()
                                                },
                                            );
                                        } else if batch_model_changed {
                                            if let Some(phase) = current_phase {
                                                manager.apply_cli_state(
                                                    &app,
                                                    &session_id,
                                                    &thread_id,
                                                    TerminalCliKind::Devin,
                                                    phase,
                                                    AgyLiveStateUpdate {
                                                        coordinator_busy: Some(phase.is_running()),
                                                        model_label: wire_tracker
                                                            .model_label
                                                            .clone(),
                                                        ..Default::default()
                                                    },
                                                );
                                            }
                                        }
                                        if batch_turns_changed && !wire_tracker.turns.is_empty() {
                                            if bind_conversation
                                                && !prompt_title_applied
                                                && !summary_title_applied
                                            {
                                                if let (Some(sid), Some(first_title)) = (
                                                    active_devin_id.as_deref(),
                                                    wire_tracker
                                                        .turns
                                                        .first()
                                                        .and_then(|t| format_prompt_title(&t.prompt)),
                                                ) {
                                                    apply_devin_thread_update(
                                                        &app,
                                                        &thread_id,
                                                        Some(sid),
                                                        Some(&first_title),
                                                        true,
                                                    );
                                                    prompt_title_applied = true;
                                                }
                                            }
                                            if last_turns.as_ref() != Some(&wire_tracker.turns) {
                                                session.observe_turns(&wire_tracker.turns);
                                                let conv_id = active_devin_id
                                                    .as_deref()
                                                    .or(wire_tracker.session_id.as_deref())
                                                    .unwrap_or("");
                                                let _ = app.emit(
                                                    EV_TERMINAL_AGY_TURNS,
                                                    serde_json::json!({
                                                        "threadId": &thread_id,
                                                        "conversationId": conv_id,
                                                        "turns": &wire_tracker.turns,
                                                    }),
                                                );
                                                last_turns = Some(wire_tracker.turns.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 2. 传统 devin_*.log 兜底追踪（旧版 Devin CLI 或非 wire 通道下的权限提示/会话绑定）
            if let Some(ref dir) = cli_dir {
                let logs_dir = dir.join("logs");
                if let Some(pid) = root_pid {
                    let now = std::time::Instant::now();
                    let busy_phase = current_phase.is_some_and(AgyAgentPhase::is_running);
                    // 一旦 wire 日志已经就绪，无需 1s 高频扫描进程树，保留低频兜底即可。
                    let effective_tracked_count = if wire_tracker.saw_any_event {
                        tracked_logs.len().max(2)
                    } else {
                        tracked_logs.len()
                    };
                    if (closing && tracked_logs.is_empty() && !wire_tracker.saw_any_event)
                        || should_discover_devin_logs(
                            effective_tracked_count,
                            busy_phase,
                            last_log_discover,
                            now,
                        )
                    {
                        last_log_discover = Some(now);
                        let existing: HashSet<PathBuf> = tracked_logs.keys().cloned().collect();
                        let logs_dir_clone = logs_dir.clone();
                        if let Ok(discovered) = tokio::task::spawn_blocking(move || {
                            discover_devin_log_files(&logs_dir_clone, pid, started_at, &existing)
                        })
                        .await
                        {
                            for path in discovered {
                                tracked_logs.insert(path, (0, Vec::new()));
                                had_activity = true;
                            }
                        }
                    }
                }

                let mut log_paths: Vec<PathBuf> = tracked_logs.keys().cloned().collect();
                log_paths.sort();
                for log_path in log_paths {
                    let Some((offset, carry)) = tracked_logs.get_mut(&log_path) else {
                        continue;
                    };
                    let Ok(meta) = std::fs::metadata(&log_path) else {
                        continue;
                    };
                    if meta.len() < *offset {
                        *offset = 0;
                        carry.clear();
                    }
                    if meta.len() > *offset {
                        let Ok(mut file) = std::fs::File::open(&log_path) else {
                            continue;
                        };
                        if file.seek(SeekFrom::Start(*offset)).is_ok() {
                            let mut chunk = Vec::new();
                            if file.read_to_end(&mut chunk).is_ok() && !chunk.is_empty() {
                                *offset += chunk.len() as u64;
                                had_activity = true;
                                session.touch_activity();
                                carry.extend_from_slice(&chunk);
                                let complete_end = if closing {
                                    carry.len()
                                } else {
                                    carry
                                        .iter()
                                        .rposition(|&b| b == b'\n')
                                        .map(|i| i + 1)
                                        .unwrap_or(0)
                                };
                                if complete_end > 0 {
                                    let text = String::from_utf8_lossy(&carry[..complete_end])
                                        .into_owned();
                                    carry.drain(..complete_end);
                                    for line in text.lines() {
                                        let (found_sid, found_phase) =
                                            parse_devin_log_line(line, current_phase);
                                        if bind_conversation {
                                            if let Some(sid) = found_sid.as_deref() {
                                                if active_devin_id.as_deref() != Some(sid)
                                                    && (!wire_tracker.saw_any_event
                                                        || active_devin_id.is_none())
                                                {
                                                    active_devin_id = Some(sid.to_string());
                                                    prompt_title_applied = false;
                                                    summary_title_applied = false;
                                                    title_attempts = 0;
                                                    last_title_probe = None;
                                                    last_transcript_stamp = None;
                                                    if wire_tracker.turns.is_empty() {
                                                        last_turns = None;
                                                    }
                                                    apply_devin_thread_update(
                                                        &app,
                                                        &thread_id,
                                                        Some(sid),
                                                        None,
                                                        false,
                                                    );
                                                }
                                            }
                                        }
                                        if let Some(phase) = found_phase {
                                            if wire_tracker.saw_any_event {
                                                // wire 日志已接管生命周期时，传统日志仅补充未经 wire 暴露的审批阻塞态。
                                                if phase == AgyAgentPhase::Reviewing
                                                    && current_phase
                                                        .is_some_and(AgyAgentPhase::is_running)
                                                    && current_phase
                                                        != Some(AgyAgentPhase::Reviewing)
                                                {
                                                    current_phase = Some(AgyAgentPhase::Reviewing);
                                                    manager.apply_cli_state(
                                                        &app,
                                                        &session_id,
                                                        &thread_id,
                                                        TerminalCliKind::Devin,
                                                        AgyAgentPhase::Reviewing,
                                                        AgyLiveStateUpdate {
                                                            coordinator_busy: Some(true),
                                                            model_label: wire_tracker
                                                                .model_label
                                                                .clone(),
                                                            ..Default::default()
                                                        },
                                                    );
                                                }
                                                continue;
                                            }
                                            if (line.contains("REPL ready; starting event loop")
                                                || line.contains(
                                                    "ACP agent child spawned and initialized",
                                                ))
                                                && saw_prompt
                                            {
                                                continue;
                                            }
                                            current_phase = Some(phase);
                                            if phase.is_running() {
                                                saw_prompt = true;
                                            } else if phase == AgyAgentPhase::Idle && saw_prompt {
                                                turn_completed = true;
                                            }
                                            manager.apply_cli_phase(
                                                &app,
                                                &session_id,
                                                &thread_id,
                                                TerminalCliKind::Devin,
                                                phase,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(sid) = active_devin_id.as_deref() {
                    if wire_tracker.turns.is_empty() {
                        let transcript_path =
                            dir.join("transcripts").join(format!("{sid}.json"));
                        let transcript_stamp = std::fs::metadata(&transcript_path)
                            .ok()
                            .map(|meta| {
                                (transcript_path.clone(), meta.modified().ok(), meta.len())
                            });
                        if closing
                            || last_turns.is_none()
                            || last_transcript_stamp != transcript_stamp
                        {
                            last_transcript_stamp = transcript_stamp;
                            let transcript_for_read = transcript_path.clone();
                            let turns = tokio::task::spawn_blocking(move || {
                                read_devin_transcript_turns(&transcript_for_read)
                            })
                            .await
                            .unwrap_or_default();
                            if bind_conversation
                                && !prompt_title_applied
                                && !summary_title_applied
                            {
                                if let Some(first_title) =
                                    turns.first().and_then(|t| format_prompt_title(&t.prompt))
                                {
                                    apply_devin_thread_update(
                                        &app,
                                        &thread_id,
                                        Some(sid),
                                        Some(&first_title),
                                        true,
                                    );
                                    prompt_title_applied = true;
                                }
                            }
                            if last_turns.as_ref() != Some(&turns) {
                                session.observe_turns(&turns);
                                had_activity = true;
                                session.touch_activity();
                                let _ = app.emit(
                                    EV_TERMINAL_AGY_TURNS,
                                    serde_json::json!({
                                        "threadId": &thread_id,
                                        "conversationId": sid,
                                        "turns": &turns,
                                    }),
                                );
                                last_turns = Some(turns);
                            }
                        }
                    }

                    if bind_conversation
                        && !summary_title_applied
                        && (turn_completed
                            || last_turns
                                .as_ref()
                                .is_some_and(|t| t.iter().any(|x| x.response.is_some())))
                        && title_attempts < 3
                        && last_title_probe
                            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(3))
                    {
                        title_attempts += 1;
                        last_title_probe = Some(std::time::Instant::now());
                        if let Some(title) = read_devin_session_title(&program, &cwd, sid).await {
                            apply_devin_thread_update(
                                &app,
                                &thread_id,
                                Some(sid),
                                Some(&title),
                                true,
                            );
                            summary_title_applied = true;
                            prompt_title_applied = true;
                        }
                    }
                }
            }

            if closing {
                manager.clear_agy_session(&app, &session_id);
                break;
            }
            let busy = had_activity
                || current_phase.is_some_and(AgyAgentPhase::is_running)
                || (wire_log_path.is_some() && !wire_tracker.session_ready && quiet_ticks < 24);
            if busy {
                quiet_ticks = 0;
            } else {
                quiet_ticks = quiet_ticks.saturating_add(1);
            }
            let delay = watcher_poll_interval(busy, quiet_ticks);
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = wake => {
                    quiet_ticks = 0;
                }
            }
        }
        if let Some(wp) = wire_log_path {
            let _ = std::fs::remove_file(wp);
        }
    });
}

/// `agy` 冷启动时在 ~100ms 就会打印 `CLI ready for user input`（且 statusline 提前写出 `agent_state: "idle"`），
/// 但此时后台 OAuth + `fetchAvailableModels` 尚未返回，传给 `--model` 的模型名会被暂时忽略；
/// 若在此空窗期抢发首条提示词，会直接报错 `plan model not specified`。
/// 本门控在检测到模型尚未就绪时暂缓首个 `Idle` 广播，直至后台真正同步模型（或兜底超时）再放行。
#[derive(Debug)]
struct AgyStartupModelGate {
    expect_model_override: bool,
    saw_model_unready: bool,
    model_ready: bool,
    deferred_idle: bool,
    started_at: std::time::Instant,
}

impl AgyStartupModelGate {
    fn new(expect_model_override: bool, started_at: std::time::Instant) -> Self {
        Self {
            expect_model_override,
            saw_model_unready: false,
            model_ready: false,
            deferred_idle: false,
            started_at,
        }
    }

    fn observe_log(&mut self, text: &str) {
        for line in text.lines() {
            if line.contains("skipping fetchAvailableModels")
                || line.contains("failed to apply model override:")
                || line.contains("Failed to resolve model flag ")
            {
                self.saw_model_unready = true;
                self.model_ready = false;
            }
            if line.contains("Propagating selected model override to backend:") {
                self.model_ready = true;
            } else if !self.expect_model_override
                && line.contains("fetchAvailableModels Trace:")
                && !line.contains("Failed to make code assist backend request")
            {
                self.model_ready = true;
            } else if line.contains("Forwarding user message to conversation ")
                || line.contains("Forwarding mid-turn user message immediately to conversation ")
                || line.contains("Surfacing ask_question at step ")
            {
                self.model_ready = true;
            }
        }
    }

    fn is_holding_idle(&self, now: std::time::Instant) -> bool {
        if self.model_ready {
            return false;
        }
        if !self.expect_model_override && !self.saw_model_unready {
            return false;
        }
        now.saturating_duration_since(self.started_at)
            < std::time::Duration::from_secs(AGY_MODEL_READY_MAX_WAIT_SECS)
    }

    fn filter_phase(
        &mut self,
        phase: AgyAgentPhase,
        now: std::time::Instant,
    ) -> Option<AgyAgentPhase> {
        if phase == AgyAgentPhase::Idle && self.is_holding_idle(now) {
            self.deferred_idle = true;
            return None;
        }
        if phase != AgyAgentPhase::Idle {
            self.model_ready = true;
            self.deferred_idle = false;
        }
        Some(phase)
    }

    fn release_deferred_idle(&mut self, now: std::time::Instant) -> bool {
        if self.deferred_idle && !self.is_holding_idle(now) {
            self.deferred_idle = false;
            return true;
        }
        false
    }
}

fn spawn_agy_session_watcher(
    app: AppHandle,
    manager: TerminalManager,
    session_id: String,
    session: Arc<Session>,
    thread_id: String,
    log_path: PathBuf,
    state_path: Option<PathBuf>,
    settings_path: Option<PathBuf>,
    cli_dir: Option<PathBuf>,
    account_id: Option<String>,
    initial_conv_id: Option<String>,
    bind_conversation: bool,
    expect_model_override: bool,
) {
    tauri::async_runtime::spawn(async move {
        let mut offset = 0u64;
        let mut carry = Vec::<u8>::new();
        let mut active_conv_id = initial_conv_id;
        let mut current_phase: Option<AgyAgentPhase> = None;
        let mut seen_any_phase = false;
        let mut model_gate = AgyStartupModelGate::new(expect_model_override, std::time::Instant::now());
        let mut prompt_title_applied = false;
        let mut summary_title_applied = false;
        let mut last_state_stamp: Option<(Option<std::time::SystemTime>, u64)> = None;
        let mut last_state_snap: Option<AgyStateSnapshot> = None;
        let mut watcher_ctx = AgyWatcherContext::default();
        let mut last_task_count: Option<u64> = None;
        let mut last_subagent_count: Option<u64> = None;
        let mut last_has_swarm = false;
        let mut last_annotation_stamp: Option<(PathBuf, Option<std::time::SystemTime>, u64)> = None;
        let mut last_history_stamp: Option<(Option<std::time::SystemTime>, u64)> = None;
        let mut last_transcript_stamp: Option<TranscriptDirStamp> = None;
        let mut last_swarm_stamp: Option<(PathBuf, SwarmDirStamp)> = None;
        let mut last_prompts: Option<Vec<AgyUserPrompt>> = None;
        let mut last_turns: Option<Vec<AgyTurn>> = None;
        let mut last_swarm: Option<Option<AgySwarmState>> = None;
        let mut quiet_ticks = 0u32;

        loop {
            let wake = session.watcher_notify.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();

            let now = std::time::Instant::now();
            let closing = session.is_closed();
            let mut had_activity = false;
            let mut task_count_changed = false;
            let mut subagent_count_changed = false;

            // 先消费日志再消费 state.json，确保冷启动首帧先观察到 `skipping fetchAvailableModels` /
            // `failed to apply model override`，不会被提前写出的 `agent_state: "idle"` 绕过模型门控。
            if let Ok(meta) = std::fs::metadata(&log_path) {
                if meta.len() < offset {
                    offset = 0;
                    carry.clear();
                }
                if meta.len() > offset {
                    if let Ok(mut file) = std::fs::File::open(&log_path) {
                        if file.seek(SeekFrom::Start(offset)).is_ok() {
                            let mut chunk = Vec::new();
                            if file.read_to_end(&mut chunk).is_ok() && !chunk.is_empty() {
                                offset += chunk.len() as u64;
                                had_activity = true;
                                session.touch_activity();
                                carry.extend_from_slice(&chunk);
                                let complete_end = if closing {
                                    carry.len()
                                } else {
                                    carry
                                        .iter()
                                        .rposition(|&b| b == b'\n')
                                        .map(|i| i + 1)
                                        .unwrap_or(0)
                                };
                                if complete_end > 0 {
                                    let text = String::from_utf8_lossy(&carry[..complete_end])
                                        .into_owned();
                                    carry.drain(..complete_end);
                                    model_gate.observe_log(&text);
                                    let prev_turn_errored = watcher_ctx.turn_errored;
                                    observe_agy_log_context(&text, &mut watcher_ctx);
                                    if let Some(raw_phase) =
                                        extract_agy_log_phase_signal(&text, seen_any_phase)
                                    {
                                        last_state_snap = None;
                                        let coordinator_busy = raw_phase.is_running();
                                        let adjusted_phase = if raw_phase == AgyAgentPhase::Idle
                                            && (last_task_count.unwrap_or(0) > 0
                                                || last_subagent_count.unwrap_or(0) > 0)
                                        {
                                            AgyAgentPhase::ToolUse
                                        } else if raw_phase == AgyAgentPhase::Error
                                            && last_subagent_count.unwrap_or(0) > 0
                                        {
                                            AgyAgentPhase::ToolUse
                                        } else {
                                            raw_phase
                                        };
                                        if let Some(effective) =
                                            model_gate.filter_phase(adjusted_phase, now)
                                        {
                                            seen_any_phase = true;
                                            current_phase = Some(effective);
                                            manager.apply_agy_state(
                                                &app,
                                                &session_id,
                                                &thread_id,
                                                effective,
                                                AgyLiveStateUpdate {
                                                    coordinator_busy: Some(coordinator_busy),
                                                    has_swarm: last_has_swarm.then_some(true),
                                                    turn_cancelled: Some(watcher_ctx.turn_cancelled),
                                                    ..Default::default()
                                                },
                                            );
                                        }
                                    } else if watcher_ctx.turn_errored != prev_turn_errored {
                                        if let Some(ref snap) = last_state_snap {
                                            if matches!(
                                                snap.raw_state,
                                                Some(AgyRawAgentState::Idle | AgyRawAgentState::Reviewing)
                                            ) {
                                                if let Some((resolved_phase, coordinator_busy)) =
                                                    resolve_agy_effective_state(snap, watcher_ctx)
                                                {
                                                    if let Some(effective) =
                                                        model_gate.filter_phase(resolved_phase, now)
                                                    {
                                                        seen_any_phase = true;
                                                        current_phase = Some(effective);
                                                        manager.apply_agy_state(
                                                            &app,
                                                            &session_id,
                                                            &thread_id,
                                                            effective,
                                                            AgyLiveStateUpdate {
                                                                task_count: Some(snap.task_count),
                                                                subagent_count: Some(snap.subagent_count),
                                                                coordinator_busy: Some(coordinator_busy),
                                                                has_swarm: last_has_swarm.then_some(true),
                                                                model_label: snap.model_label.clone(),
                                                                turn_cancelled: Some(watcher_ctx.turn_cancelled),
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if bind_conversation {
                                        for cid in extract_agy_conversation_ids(&text) {
                                            if active_conv_id.as_deref() != Some(cid.as_str()) {
                                                if active_conv_id.is_some() {
                                                    watcher_ctx.turn_errored = false;
                                                }
                                                active_conv_id = Some(cid.clone());
                                                prompt_title_applied = false;
                                                summary_title_applied = false;
                                                last_annotation_stamp = None;
                                                last_history_stamp = None;
                                                last_transcript_stamp = None;
                                                last_swarm_stamp = None;
                                                last_prompts = None;
                                                last_turns = None;
                                                last_swarm = None;
                                                watcher_ctx.has_pending_ask_in_turns = false;
                                                watcher_ctx.has_inflight_tool_call = false;
                                                apply_agy_thread_update(
                                                    &app,
                                                    &thread_id,
                                                    Some(&cid),
                                                    None,
                                                    false,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(snap) = state_path.as_deref().and_then(|sp| read_fresh_agy_state(sp, &mut last_state_stamp, closing)) {
                had_activity = true;
                if matches!(
                    snap.raw_state,
                    Some(AgyRawAgentState::Idle | AgyRawAgentState::Error)
                ) {
                    watcher_ctx.active_ask_from_log = false;
                }
                last_state_snap = Some(snap.clone());
                if last_task_count != Some(snap.task_count) {
                    last_task_count = Some(snap.task_count);
                    task_count_changed = true;
                }
                if last_subagent_count != Some(snap.subagent_count) {
                    last_subagent_count = Some(snap.subagent_count);
                    subagent_count_changed = true;
                }
                if snap.has_swarm_subagent {
                    last_has_swarm = true;
                }
                if let Some((resolved_phase, coordinator_busy)) =
                    resolve_agy_effective_state(&snap, watcher_ctx)
                {
                    if let Some(effective) = model_gate.filter_phase(resolved_phase, now) {
                        seen_any_phase = true;
                        current_phase = Some(effective);
                        if effective.is_running() || snap.task_count > 0 || snap.subagent_count > 0 {
                            session.touch_activity();
                        }
                        manager.apply_agy_state(
                            &app,
                            &session_id,
                            &thread_id,
                            effective,
                            AgyLiveStateUpdate {
                                task_count: Some(snap.task_count),
                                subagent_count: Some(snap.subagent_count),
                                coordinator_busy: Some(coordinator_busy),
                                has_swarm: last_has_swarm.then_some(true),
                                model_label: snap.model_label.clone(),
                                turn_cancelled: Some(watcher_ctx.turn_cancelled),
                            },
                        );
                    }
                }
                if let Some(quota_obj) = snap.quota.as_ref() {
                    if let Some(quota_snap) = crate::antigravity::core::quota::parse_antigravity_state_quota(
                        quota_obj, account_id.clone(), crate::threads::now_ms(),
                    ) {
                        app.state::<AppState>().antigravity.ingest_live_quota_snapshot(quota_snap);
                    }
                }
                if bind_conversation {
                    if let Some(cid) = snap.conversation_id.as_deref() {
                        if active_conv_id.as_deref() != Some(cid) {
                            if active_conv_id.is_some() {
                                watcher_ctx.turn_errored = false;
                            }
                            active_conv_id = Some(cid.to_string());
                            prompt_title_applied = false;
                            summary_title_applied = false;
                            last_annotation_stamp = None;
                            last_history_stamp = None;
                            last_transcript_stamp = None;
                            last_swarm_stamp = None;
                            last_prompts = None;
                            last_turns = None;
                            last_swarm = None;
                            watcher_ctx.has_pending_ask_in_turns = false;
                            watcher_ctx.has_inflight_tool_call = false;
                            apply_agy_thread_update(&app, &thread_id, Some(cid), None, false);
                        }
                    }
                    if let Some(title) = snap.title.as_deref() {
                        if !summary_title_applied {
                            apply_agy_thread_update(&app, &thread_id, active_conv_id.as_deref(), Some(title), true);
                            summary_title_applied = true;
                            prompt_title_applied = true;
                        }
                    }
                }
            }

            if !closing && current_phase.is_none() && model_gate.release_deferred_idle(now) {
                seen_any_phase = true;
                current_phase = Some(AgyAgentPhase::Idle);
                manager.apply_agy_state(
                    &app,
                    &session_id,
                    &thread_id,
                    AgyAgentPhase::Idle,
                    AgyLiveStateUpdate {
                        task_count: Some(last_task_count.unwrap_or(0)),
                        subagent_count: Some(last_subagent_count.unwrap_or(0)),
                        coordinator_busy: Some(false),
                        has_swarm: last_has_swarm.then_some(true),
                        model_label: last_state_snap.as_ref().and_then(|s| s.model_label.clone()),
                        turn_cancelled: Some(watcher_ctx.turn_cancelled),
                    },
                );
            }

            if bind_conversation {
                if let (Some(cid), Some(dir)) = (active_conv_id.as_deref(), cli_dir.as_deref()) {
                    if !summary_title_applied {
                        let annotation_path = dir.join("annotations").join(format!("{cid}.pbtxt"));
                        let annotation_stamp = std::fs::metadata(&annotation_path)
                            .ok()
                            .map(|meta| (annotation_path.clone(), meta.modified().ok(), meta.len()));
                        if annotation_stamp.is_some()
                            && last_annotation_stamp != annotation_stamp
                        {
                            last_annotation_stamp = annotation_stamp;
                            if let Ok(pbtxt) = std::fs::read_to_string(&annotation_path) {
                                if let Some(title) = read_agy_annotation_title(&pbtxt) {
                                    apply_agy_thread_update(
                                        &app,
                                        &thread_id,
                                        Some(cid),
                                        Some(&title),
                                        true,
                                    );
                                    summary_title_applied = true;
                                    prompt_title_applied = true;
                                }
                            }
                        }
                        if !summary_title_applied && !prompt_title_applied {
                            let history_path = dir.join("history.jsonl");
                            if let Some(title) = read_agy_first_prompt(&history_path, cid) {
                                apply_agy_thread_update(
                                    &app,
                                    &thread_id,
                                    Some(cid),
                                    Some(&title),
                                    true,
                                );
                                prompt_title_applied = true;
                            }
                        }
                    }
                }
            }

            if let (Some(cid), Some(dir)) = (active_conv_id.as_deref(), cli_dir.as_deref()) {
                let history_path = dir.join("history.jsonl");
                let mut history_changed = false;
                if let Ok(meta) = std::fs::metadata(&history_path) {
                    let stamp = (meta.modified().ok(), meta.len());
                    if closing || last_prompts.is_none() || last_history_stamp.as_ref() != Some(&stamp) {
                        last_history_stamp = Some(stamp);
                        history_changed = true;
                        let history_for_read = history_path.clone();
                        let cid_owned = cid.to_string();
                        let prompts = tokio::task::spawn_blocking(move || {
                            read_agy_user_prompts(&history_for_read, &cid_owned)
                        })
                        .await
                        .unwrap_or_default();
                        if last_prompts.as_ref() != Some(&prompts) {
                            had_activity = true;
                            session.touch_activity();
                            let _ = app.emit(
                                EV_TERMINAL_AGY_PROMPTS,
                                serde_json::json!({
                                    "threadId": &thread_id,
                                    "conversationId": cid,
                                    "prompts": &prompts,
                                }),
                            );
                            last_prompts = Some(prompts);
                        }
                    }
                }
                let transcript_stamp = agy_transcript_dir_stamp(dir, cid);
                if closing
                    || history_changed
                    || task_count_changed
                    || last_turns.is_none()
                    || last_transcript_stamp.as_ref() != Some(&transcript_stamp)
                {
                    last_transcript_stamp = Some(transcript_stamp);
                    let dir_for_read = dir.to_path_buf();
                    let cid_owned = cid.to_string();
                    let (mut turns, has_inflight_tool_call) = tokio::task::spawn_blocking(move || {
                        read_agy_turns_with_signals(&dir_for_read, &cid_owned)
                    })
                    .await
                    .unwrap_or_default();
                    reconcile_agy_turns_with_live_task_count(&mut turns, last_task_count);
                    let prev_ctx = watcher_ctx;
                    watcher_ctx.has_inflight_tool_call = has_inflight_tool_call;
                    watcher_ctx.has_pending_ask_in_turns = turns_have_active_pending_ask(&turns);
                    if prev_ctx.has_pending_ask_in_turns && !watcher_ctx.has_pending_ask_in_turns {
                        watcher_ctx.active_ask_from_log = false;
                    }
                    if !closing
                        && (watcher_ctx.has_inflight_tool_call != prev_ctx.has_inflight_tool_call
                            || watcher_ctx.has_pending_ask_in_turns != prev_ctx.has_pending_ask_in_turns
                            || watcher_ctx.active_ask_from_log != prev_ctx.active_ask_from_log)
                    {
                        if let Some(ref snap) = last_state_snap {
                            if snap.raw_state == Some(AgyRawAgentState::Reviewing) {
                                if let Some((resolved_phase, coordinator_busy)) =
                                    resolve_agy_effective_state(snap, watcher_ctx)
                                {
                                    if let Some(effective) = model_gate.filter_phase(resolved_phase, now) {
                                        seen_any_phase = true;
                                        current_phase = Some(effective);
                                        manager.apply_agy_state(
                                            &app,
                                            &session_id,
                                            &thread_id,
                                            effective,
                                            AgyLiveStateUpdate {
                                                task_count: Some(snap.task_count),
                                                subagent_count: Some(snap.subagent_count),
                                                coordinator_busy: Some(coordinator_busy),
                                                has_swarm: last_has_swarm.then_some(true),
                                                model_label: snap.model_label.clone(),
                                                turn_cancelled: Some(watcher_ctx.turn_cancelled),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if last_turns.as_ref() != Some(&turns) {
                        session.observe_turns(&turns);
                        had_activity = true;
                        session.touch_activity();
                        let _ = app.emit(
                            EV_TERMINAL_AGY_TURNS,
                            serde_json::json!({
                                "threadId": &thread_id,
                                "conversationId": cid,
                                "turns": &turns,
                            }),
                        );
                        last_turns = Some(turns);
                    }
                }
                let swarm_dir = agy_swarm_dir(dir, cid);
                let swarm_stamp = (swarm_dir.clone(), agy_swarm_dir_stamp(&swarm_dir));
                if closing
                    || subagent_count_changed
                    || last_swarm.is_none()
                    || last_swarm_stamp.as_ref() != Some(&swarm_stamp)
                {
                    last_swarm_stamp = Some(swarm_stamp);
                    let dir_for_read = dir.to_path_buf();
                    let cid_owned = cid.to_string();
                    let live_flag = !closing;
                    let sub_count_snap = last_subagent_count;
                    let swarm = tokio::task::spawn_blocking(move || {
                        read_agy_swarm_state(&dir_for_read, &cid_owned, live_flag, sub_count_snap)
                    })
                    .await
                    .ok()
                    .flatten();
                    if swarm.is_some() && !last_has_swarm {
                        last_has_swarm = true;
                        if let Some(phase) = current_phase {
                            manager.apply_agy_state(
                                &app,
                                &session_id,
                                &thread_id,
                                phase,
                                AgyLiveStateUpdate {
                                    has_swarm: Some(true),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    if last_swarm.as_ref() != Some(&swarm) {
                        if swarm.is_some() {
                            had_activity = true;
                            session.touch_activity();
                        }
                        let _ = app.emit(
                            EV_TERMINAL_AGY_SWARM,
                            serde_json::json!({
                                "threadId": &thread_id,
                                "conversationId": cid,
                                "swarm": &swarm,
                            }),
                        );
                        last_swarm = Some(swarm);
                    }
                }
            }

            if closing {
                manager.clear_agy_session(&app, &session_id);
                break;
            }
            let busy = had_activity
                || model_gate.is_holding_idle(now)
                || current_phase.is_some_and(AgyAgentPhase::is_running)
                || (current_phase != Some(AgyAgentPhase::Error)
                    && last_task_count.unwrap_or(0) > 0)
                || last_subagent_count.unwrap_or(0) > 0;
            if busy {
                quiet_ticks = 0;
            } else {
                quiet_ticks = quiet_ticks.saturating_add(1);
            }
            let delay = watcher_poll_interval(busy, quiet_ticks);
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = wake => {
                    quiet_ticks = 0;
                }
            }
        }
        let _ = std::fs::remove_file(&log_path);
        if let Some(sp) = state_path {
            let _ = std::fs::remove_file(sp);
        }
        if let Some(sp) = settings_path {
            let _ = std::fs::remove_file(sp);
        }
    });
}

#[cfg(any(windows, test))]
fn terminal_proxy_env(
    server: &str,
    bypass: &str,
    existing_http: Option<&str>,
    existing_https: Option<&str>,
    existing_all: Option<&str>,
    existing_no_proxy: Option<&str>,
) -> HashMap<String, String> {
    if existing_http.is_some_and(|v| !v.trim().is_empty())
        || existing_https.is_some_and(|v| !v.trim().is_empty())
    {
        return HashMap::new();
    }
    let entries: Vec<_> = server
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if entries.is_empty() {
        return HashMap::new();
    }

    let lookup_proxy = |scheme: &str, default_prefix: &str, allow_fallback: bool| {
        let raw = entries
            .iter()
            .find_map(|s| {
                let (protocol, value) = s.split_once('=')?;
                protocol
                    .trim()
                    .eq_ignore_ascii_case(scheme)
                    .then_some(value.trim())
            })
            .or_else(|| {
                allow_fallback
                    .then(|| entries.iter().copied().find(|s| !s.contains('=')))
                    .flatten()
            })
            .filter(|v| !v.is_empty())?;
        Some(if raw.contains("://") {
            raw.to_owned()
        } else {
            format!("{default_prefix}://{raw}")
        })
    };

    let http_url = lookup_proxy("http", "http", true);
    let https_url = lookup_proxy("https", "http", true);
    let socks_url = lookup_proxy("socks", "socks5", false);

    let mut env = HashMap::new();
    if let Some(ref url) = http_url {
        env.insert("HTTP_PROXY".into(), url.clone());
    }
    if let Some(ref url) = https_url {
        env.insert("HTTPS_PROXY".into(), url.clone());
    }
    if existing_all.is_none_or(|v| v.trim().is_empty()) {
        if let Some(all_url) = https_url.or(http_url).or(socks_url) {
            env.insert("ALL_PROXY".into(), all_url);
        }
    }

    if !env.is_empty() {
        let mut rules = Vec::<String>::new();
        let mut push_unique = |item: String| {
            if !item.is_empty() && !rules.contains(&item) {
                rules.push(item);
            }
        };
        if let Some(existing) = existing_no_proxy {
            for host in existing.split(',').map(str::trim) {
                push_unique(host.to_owned());
            }
        }
        for host in bypass.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if host.eq_ignore_ascii_case("<local>") {
                push_unique("localhost".into());
                push_unique("127.0.0.1".into());
                continue;
            }
            if host.starts_with('<') {
                continue;
            }
            if let Some(prefix) = host.strip_suffix(".*") {
                let mut octets: Vec<_> = prefix.split('.').collect();
                if octets.len() <= 3 && octets.iter().all(|n| n.parse::<u8>().is_ok()) {
                    let bits = octets.len() * 8;
                    octets.resize(4, "0");
                    push_unique(format!("{}/{bits}", octets.join(".")));
                    continue;
                }
            }
            push_unique(host.to_owned());
        }
        if !rules.is_empty() {
            env.insert("NO_PROXY".into(), rules.join(","));
        }
    }
    env
}

fn apply_terminal_env(command: &mut CommandBuilder, cli: Option<TerminalCliKind>) {
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    // 明确标识现代 xterm.js 终端宿主管线，避免 Windows ConPTY 下 Devin CLI 等 TUI 误判为旧版 conhost
    // 并弹出 "Unsupported terminal — Windows Console Host (conhost) has limited support" 警告。
    command.env("TERM_PROGRAM", "Nova");
    command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    // xterm.js 按 1 列渲染 ○ / ● / … / 框线等 East Asian Ambiguous 符号；
    // 中文 Windows（CP 936 / zh-CN）下 Go 的 go-runewidth（BubbleTea / agy）默认按 2 列估算，
    // 统一置 0 可避免窄栏内联重绘时行宽与光标列位漂移导致的覆盖乱码。
    command.env("RUNEWIDTH_EASTASIAN", "0");
    if cli == Some(TerminalCliKind::Devin) {
        for (key, value) in crate::path_env::DEVIN_DIRECT_ENV {
            command.env(key, value);
        }
        return;
    }
    #[cfg(windows)]
    {
        let (enabled, server, bypass, _) = crate::path_env::windows_system_proxy();
        let env_var = |upper: &str, lower: &str| {
            std::env::var(upper)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var(lower).ok().filter(|v| !v.trim().is_empty()))
        };
        let existing_http = env_var("HTTP_PROXY", "http_proxy");
        let existing_https = env_var("HTTPS_PROXY", "https_proxy");
        let existing_all = env_var("ALL_PROXY", "all_proxy");
        let existing_no_proxy = env_var("NO_PROXY", "no_proxy");
        let mut upstream = existing_https.clone().or_else(|| existing_http.clone());
        if enabled != 0 {
            for (key, value) in terminal_proxy_env(
                &server,
                &bypass,
                existing_http.as_deref(),
                existing_https.as_deref(),
                existing_all.as_deref(),
                existing_no_proxy.as_deref(),
            ) {
                command.env(&key, &value);
                if key == "HTTPS_PROXY" {
                    upstream = Some(value);
                }
            }
        }
        if cli == Some(TerminalCliKind::Codex) {
            return;
        }
        // 终端里手输的 `agy` 也走同一个监控拦截代理（见 antigravity::monitor_bypass）。
        if let Some(bypass) = crate::antigravity::monitor_bypass::spawn(upstream) {
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
                command.env(key, &bypass.proxy_url);
            }
            command.env("AGY_PROXY_STRICT_SSL", "false");
        }
    }
}

fn agy_command_args(
    bypass_permissions: bool,
    model: Option<&str>,
    resume_id: Option<&str>,
    log_path: &Path,
    settings_path: Option<&Path>,
) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    if bypass_permissions {
        args.push("--dangerously-skip-permissions".into());
    }
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        args.push("--model".into());
        args.push(m.into());
    }
    if let Some(cid) = resume_id.filter(|id| !id.is_empty()) {
        args.push("--resume".into());
        args.push(cid.into());
    }
    args.push("--log-file".into());
    args.push(log_path.as_os_str().to_os_string());
    if let Some(settings) = settings_path {
        args.push("--settings".into());
        args.push(settings.as_os_str().to_os_string());
    }
    args
}

fn resolve_agy_terminal_program(configured: &str) -> Result<PathBuf, String> {
    let configured = configured.trim().trim_matches(['"', '\'']);
    let configured = if configured.is_empty() { "agy" } else { configured };
    crate::acp::resolve_program_on_path(configured).ok_or_else(|| {
        format!("未找到反重力 CLI（{configured}），请检查设置或 PATH")
    })
}

/// 解除地区限制副本所在的缓存根目录（`~/.nova/agy-unlocked`）。
fn agy_unlock_cache_root(app: &AppHandle) -> PathBuf {
    crate::nova_data_dir(app).join("agy-unlocked")
}

/// 判断路径是否为缓存根目录下的补丁副本。
fn is_agy_unlock_copy(program: &Path, cache_root: &Path) -> bool {
    program.parent().map_or(false, |dir| dir.starts_with(cache_root))
}

/// 解析终端要启动的 agy：该终端配置开启「解除地区限制」时改用补丁副本，原二进制保持不动；
/// 副本不可用（版本无特征等）仅记录日志并回退原版，不阻断终端启动。
fn resolve_agy_program_with_unlock(
    configured: &str,
    app: &AppHandle,
    unlock: bool,
) -> Result<PathBuf, String> {
    let resolved = resolve_agy_terminal_program(configured)?;
    if !unlock {
        return Ok(resolved);
    }
    let cache_root = agy_unlock_cache_root(app);
    match crate::antigravity::unlock::ensure_patched_copy(&resolved, &cache_root) {
        Ok(prepared) => {
            if prepared.state == crate::antigravity::unlock::PatchState::PatchedNow {
                let _ = app.emit(
                    crate::acp::EV_LOG,
                    format!(
                        "[Antigravity] 已生成解除地区限制副本（{}）：{}",
                        prepared.path.display(),
                        prepared.details.join(", ")
                    ),
                );
            }
            Ok(prepared.path)
        }
        Err(error) => {
            let _ = app.emit(
                crate::acp::EV_LOG,
                format!("[Antigravity] 地区限制副本不可用，回退原版启动：{error}"),
            );
            Ok(resolved)
        }
    }
}

fn apply_agy_account_env(command: &mut CommandBuilder, home: &Path) {
    command.env("HOME", home);
    #[cfg(windows)]
    {
        command.env("USERPROFILE", home);
        command.env(crate::antigravity::DISABLE_AUTO_UPDATE_ENV, "true");
        // 确保临时目录存在，避免隔离 profile 下 `agy` 按 Ctrl+G 创建 jetski-prompt-*.txt 时报目录不存在。
        let temp_dir = std::env::var_os("TEMP")
            .or_else(|| std::env::var_os("TMP"))
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home.join("AppData").join("Local").join("Temp"));
        let _ = std::fs::create_dir_all(&temp_dir);
    }
    command.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "true");
    command.env_remove("AGY_ADC_AUTH");
    command.env_remove("AGY_LLM_GATEWAY_URL");
}

fn apply_automation_mcp_env(
    command: &mut CommandBuilder,
    endpoint: &crate::automation_mcp::AutomationMcpDiscovery,
) {
    command.env(crate::automation_mcp::ENV_MCP_AUTOMATION_URL, &endpoint.url);
    command.env(
        crate::automation_mcp::ENV_MCP_AUTOMATION_TOKEN,
        &endpoint.token,
    );
}

fn agy_command(
    program: &Path,
    cwd: &Path,
    bypass_permissions: bool,
    model: Option<&str>,
    resume_id: Option<&str>,
    log_path: &Path,
    settings_path: Option<&Path>,
    state_path: Option<&Path>,
) -> Result<CommandBuilder, String> {
    if model.is_some_and(|m| m.contains('\0')) {
        return Err("反重力 CLI 模型参数含有无效字符".into());
    }
    if !cwd.is_dir() {
        return Err(format!("终端工作目录不存在：{}", cwd.display()));
    }
    let args = agy_command_args(bypass_permissions, model, resume_id, log_path, settings_path);
    let is_batch = cfg!(windows)
        && program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let mut command = if is_batch {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        let mut cmd = CommandBuilder::new(comspec);
        cmd.arg("/C");
        cmd.arg(program.as_os_str());
        cmd.args(args);
        cmd
    } else {
        let mut cmd = CommandBuilder::new(program.as_os_str());
        cmd.args(args);
        cmd
    };
    command.cwd(dunce::simplified(cwd));
    apply_terminal_env(&mut command, Some(TerminalCliKind::Antigravity));
    if let Some(sp) = state_path {
        apply_agy_state_env(&mut command, sp);
    }
    Ok(command)
}

fn shell_command(
    shell: &str,
    args: &[String],
    cwd: &std::path::Path,
) -> Result<CommandBuilder, String> {
    let shell = if shell.trim().is_empty() {
        default_shell_path()
    } else {
        shell.trim().to_owned()
    };
    if shell.contains('\0') || args.iter().any(|arg| arg.contains('\0')) {
        return Err("终端程序或参数含有无效字符".into());
    }
    if !cwd.is_dir() {
        return Err(format!("终端工作目录不存在：{}", cwd.display()));
    }
    let mut command = CommandBuilder::new(shell);
    command.args(args);
    command.cwd(dunce::simplified(cwd));
    Ok(command)
}
#[cfg(windows)]
fn conpty_build_number() -> Option<u32> {
    use windows_sys::Win32::System::SystemInformation::{GetVersionExW, OSVERSIONINFOW};
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // The app manifest declares Windows 10+ support so GetVersionExW reports the actual build.
    (unsafe { GetVersionExW(&mut version) } != 0 && version.dwMajorVersion >= 10)
        .then_some(version.dwBuildNumber)
}

#[cfg(test)]
fn start<F>(
    manager: TerminalManager,
    id: String,
    thread_id: Option<String>,
    command: CommandBuilder,
    size: PtySize,
    send: F,
) -> Result<(), String>
where
    F: Fn(TerminalEvent) -> Result<(), String> + Send + Sync + 'static,
{
    start_with_kind(manager, id, thread_id, None, false, command, size, None, false, send)
}

/// 回放缓冲裁剪：超限时从队首丢弃，并跳过残缺的 UTF-8 续字节，保证新视图从完整字符开始。
fn trim_replay(replay: &mut VecDeque<u8>) {
    let excess = replay.len().saturating_sub(REPLAY_BUFFER_BYTES);
    if excess == 0 {
        return;
    }
    replay.drain(..excess);
    while replay.front().is_some_and(|byte| (*byte & 0xC0) == 0x80) {
        replay.pop_front();
    }
}

fn start_with_kind<F>(
    manager: TerminalManager,
    id: String,
    thread_id: Option<String>,
    cli_kind: Option<TerminalCliKind>,
    alt_screen: bool,
    command: CommandBuilder,
    size: PtySize,
    channel_id: Option<u32>,
    is_remote: bool,
    send: F,
) -> Result<(), String>
where
    F: Fn(TerminalEvent) -> Result<(), String> + Send + Sync + 'static,
{
    let mut sessions = manager.sessions.lock().map_err(|e| e.to_string())?;
    if sessions.contains_key(&id) {
        return Err("终端标识已存在".into());
    }
    if sessions.len() >= MAX_TERMINALS {
        return Err("最多同时运行 32 个终端，请先关闭不用的标签".into());
    }
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|e| format!("创建终端失败：{e}"))?;
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("启动终端失败，请检查程序和参数：{e}"))?;
    drop(pair.slave);
    let pid = child.process_id();
    if let Some(pid) = pid {
        // 挂入全局 KILL_ON_JOB_CLOSE Job 对象：Nova 崩溃或被强杀时内核自动终结整棵 PTY 进程树。
        crate::acp::assign_pid_to_agent_job(pid);
    }
    let session = Arc::new(Session {
        reply: Mutex::default(),
        input_images: Mutex::default(),
        thread_id,
        cli_kind,
        alt_screen,
        master: Mutex::new(Some(pair.master)),
        writer: Mutex::new(writer),
        killer: Mutex::new(child.clone_killer()),
        pid,
        last_activity_ms: AtomicI64::new(crate::threads::now_ms()),
        last_output_ms: AtomicI64::new(crate::threads::now_ms()),
        last_resize_ms: AtomicI64::new(0),
        last_cancel_ms: AtomicI64::new(0),
        last_control_reply_ms: AtomicI64::new(0),
        output_seq: AtomicU64::new(0),
        watcher_notify: tokio::sync::Notify::new(),
        output: Mutex::new(OutputHub::default()),
        ready: Condvar::new(),
        size: Mutex::new((size.cols, size.rows)),
        redrawing: AtomicBool::new(false),
        prompt_in_flight: AtomicBool::new(false),
        prompt_tx: tokio::sync::Mutex::new(()),
        prompt_editor: OnceLock::new(),
    });
    // Publish only after the initial subscriber owns viewer 1. A concurrent
    // snapshot/attach must not take the temporary background viewer's ID.
    if let Err(error) = session.attach(&id, channel_id, is_remote, Box::new(send)) {
        drop(sessions);
        session.stop();
        let _ = child.wait();
        return Err(error);
    }
    sessions.insert(id.clone(), session.clone());
    drop(sessions);
    let (exit_tx, exit_rx) = std::sync::mpsc::channel();
    let live = session.clone();
    let cleanup = manager.clone();
    let thread_id = id.clone();
    let spawned = std::thread::Builder::new()
        .name("nova-terminal-reader".into())
        .spawn(move || {
            let mut buffer = [0u8; 8192];
            #[cfg(windows)]
            let mut cursor_query = 0usize;
            loop {
                let mut hub = live.output.lock().unwrap_or_else(|e| e.into_inner());
                // 无订阅者（如 Starlink 断网）也继续读入回放缓冲，让 CLI 照常跑；
                // 多订阅者时采用“全员都满才停”，慢视图不会卡住快视图。
                while !hub.closed
                    && !hub.subscribers.is_empty()
                    && hub.subscribers.iter().all(|s| s.pending >= OUTPUT_WINDOW)
                {
                    hub = live.ready.wait(hub).unwrap_or_else(|e| e.into_inner());
                }
                drop(hub); // Closed sessions still drain output so ConPTY can finish.
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        // Preserve a partial DSR across reads. During shutdown
                        // the renderer no longer answers, but ConPTY still needs
                        // its inherited cursor response before it can close.
                        #[cfg(windows)]
                        let mut queried_cursor = false;
                        #[cfg(windows)]
                        for &byte in &buffer[..count] {
                            if byte == b"\x1b[6n"[cursor_query] {
                                cursor_query += 1;
                                if cursor_query == 4 {
                                    queried_cursor = true;
                                    cursor_query = 0;
                                }
                            } else {
                                cursor_query = usize::from(byte == 0x1b);
                            }
                        }
                        let mut hub = live.output.lock().unwrap_or_else(|e| e.into_inner());
                        if hub.closed {
                            drop(hub);
                            #[cfg(windows)]
                            if queried_cursor {
                                live.finish_cursor_handshake();
                            }
                            continue;
                        }
                        hub.replay.extend(buffer[..count].iter().copied());
                        trim_replay(&mut hub.replay);
                        let multi = hub.subscribers.len() > 1;
                        let mut removed = false;
                        let mut index = 0;
                        while index < hub.subscribers.len() {
                            let delivered = {
                                let sub = &hub.subscribers[index];
                                // 积压失控的视图摘除前发一条轻量通知，便于手机端切回前台时主动重挂回放。
                                if multi && sub.pending >= SECONDARY_MAX_PENDING {
                                    let _ = (sub.send)(TerminalEvent::Detached {
                                        message: "后台输出积压，切回前台后将自动重连".into(),
                                    });
                                    false
                                } else {
                                    (sub.send)(TerminalEvent::Data {
                                        data: buffer[..count].to_vec(),
                                    })
                                    .is_ok()
                                }
                            };
                            if delivered {
                                let sub = &mut hub.subscribers[index];
                                sub.pending = sub.pending.saturating_add(count);
                                index += 1;
                                continue;
                            }
                            // 单个视图写失败只摘掉它自己：绝不因前端断开就杀掉机器上正在跑的 CLI。
                            let was_primary = index == 0;
                            hub.subscribers.remove(index);
                            removed = true;
                            if was_primary {
                                if let Some(next) = hub.subscribers.first() {
                                    let _ = (next.send)(TerminalEvent::Role { primary: true });
                                }
                            }
                        }
                        #[cfg(windows)]
                        let answer_cursor = queried_cursor && hub.subscribers.is_empty();
                        drop(hub);
                        #[cfg(windows)]
                        if answer_cursor {
                            live.finish_cursor_handshake();
                        }
                        if removed {
                            live.ready.notify_all();
                        }
                        live.touch_output_activity();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if cfg!(unix) && error.raw_os_error() == Some(5) => break,
                    Err(error)
                        if cfg!(windows) && error.kind() == std::io::ErrorKind::BrokenPipe =>
                    {
                        break
                    }
                    Err(error) => {
                        live.broadcast(TerminalEvent::Error {
                            message: error.to_string(),
                        }, false);
                        live.stop();
                        break;
                    }
                }
            }
            drop(reader);
            let code = exit_rx.recv().ok().flatten();
            live.finish();
            if let Ok(mut all) = cleanup.sessions.lock() {
                all.remove(&thread_id);
            }
            live.broadcast(TerminalEvent::Exit { code }, true);
        });
    if let Err(error) = spawned {
        session.stop();
        let _ = child.wait();
        manager.close(&id)?;
        return Err(format!("启动终端读取线程失败：{error}"));
    }
    let waiting = session.clone();
    let waiter = std::thread::Builder::new()
        .name("nova-terminal-exit".into())
        .spawn(move || {
            let code = wait_for_exit(child, &waiting);
            let _ = exit_tx.send(code);
        });
    if let Err(error) = waiter {
        session.stop();
        let master = session
            .master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(master);
        manager.close(&id)?;
        return Err(format!("启动终端退出线程失败：{error}"));
    }
    Ok(())
}
#[tauri::command]
pub async fn terminal_create(
    app: AppHandle,
    webview: Webview,
    state: State<'_, AppState>,
    manager: State<'_, TerminalManager>,
    id: String,
    thread_id: Option<String>,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    on_event: Channel<TerminalEvent>,
    init_command: Option<String>,
    allow_resume: Option<bool>,
) -> Result<TerminalCreateResult, String> {
    require_main(&webview)?;
    let created = create_terminal_pty(
        app.clone(), state, manager, id, thread_id.clone(), cwd, cols, rows, on_event,
        init_command, allow_resume, Launch::Viewer,
    ).await?;
    if !created.reused {
        if let Some(tid) = thread_id {
            let _ = app.emit("terminal:available", tid);
        }
    }
    Ok(created)
}

enum Launch<'a> {
    Viewer,
    Advisor,
    Starlink(&'a (dyn Fn() -> Result<(), String> + Sync)),
}

impl Launch<'_> {
    fn recheck(&self) -> Result<(), String> {
        if let Self::Starlink(check) = self {
            check()?;
        }
        Ok(())
    }
}

fn check_resume_binding(
    thread: &crate::threads::Thread,
    mode: crate::settings::TerminalMenuMode,
    binding: Option<&str>,
) -> Result<(), String> {
    use crate::settings::TerminalMenuMode::*;
    let cfg = thread.terminal_config.as_ref().ok_or("缺少终端配置，请在目标电脑检查")?;
    if !thread.terminal_thread || thread.roaming_role.as_deref() == Some("guest")
        || thread.subagent || cfg.mode != mode
    {
        return Err("当前标签不支持恢复此终端".into());
    }
    let saved = match mode {
        Command => {
            if !cfg.init_command.trim().is_empty() || !cfg.args.is_empty()
                || binding.is_some() || is_cli_terminal_thread(thread)
            {
                return Err("自定义启动命令需在目标电脑确认".into());
            }
            return Ok(());
        }
        Antigravity => {
            if cfg.agy_account_id.as_deref().is_none_or(|id| id.trim().is_empty()) {
                return Err("请先在目标电脑确认反重力账号".into());
            }
            thread.agy_conversation_id.as_deref()
        }
        Codex => {
            if cfg.codex_account_id.as_deref().is_none_or(|id| id.trim().is_empty()) {
                return Err("请先在目标电脑确认 Codex 账号".into());
            }
            thread.codex_session_id.as_deref()
        }
        Devin => thread.devin_session_id.as_deref(),
    };
    if saved.is_none_or(|id| id.trim().is_empty()) || saved != binding {
        return Err("原 CLI 会话标识已变化或缺失，请在目标电脑确认".into());
    }
    Ok(())
}

/// Only the authenticated, revision-checked main window edit path calls this.
/// A disconnected viewer reattaches normally after startup, never owns the PTY.
pub(crate) async fn resume_starlink_pty(
    app: &AppHandle,
    tid: &str,
    mode: crate::settings::TerminalMenuMode,
    binding: Option<&str>,
    authorize: &(dyn Fn() -> Result<(), String> + Sync),
) -> Result<(), String> {
    let check = || {
        authorize()?;
        let state = app.state::<AppState>();
        let store = state.store.lock().map_err(|e| e.to_string())?;
        check_resume_binding(store.get(tid).ok_or("终端会话不存在")?, mode, binding)
    };
    start_background_pty(app, tid, Launch::Starlink(&check)).await
}

pub(crate) async fn ensure_advisor_pty(app: &AppHandle, tid: &str) -> Result<(), String> {
    if app.state::<TerminalManager>().has_live_session_for_thread(tid) {
        return Ok(());
    }
    start_background_pty(app, tid, Launch::Advisor).await
}

// Share desktop startup and its per-thread lock. Drop only the temporary
// viewer so a concurrent desktop, advisor or paired client keeps its process.
async fn start_background_pty(app: &AppHandle, tid: &str, launch: Launch<'_>) -> Result<(), String> {
    let manager = app.state::<TerminalManager>();
    let created = create_terminal_pty(
        app.clone(), app.state(), manager.clone(), uuid::Uuid::new_v4().to_string(),
        Some(tid.to_owned()), None, 120, 36, Channel::new(|_| Ok(())), None, Some(true), launch,
    ).await?;
    if let (Some(id), Some(viewer)) = (created.session_id, created.viewer_id) {
        manager.detach_viewer(&id, viewer)?;
    }
    if !created.reused {
        let _ = app.emit("terminal:available", tid);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn create_terminal_pty(
    app: AppHandle,
    state: State<'_, AppState>,
    manager: State<'_, TerminalManager>,
    id: String,
    thread_id: Option<String>,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    on_event: Channel<TerminalEvent>,
    init_command: Option<String>,
    allow_resume: Option<bool>,
    launch: Launch<'_>,
) -> Result<TerminalCreateResult, String> {
    let advisor = matches!(launch, Launch::Advisor);
    let remote_resume = matches!(launch, Launch::Starlink(_));
    uuid::Uuid::parse_str(&id).map_err(|_| "无效的终端标识")?;
    let size = size(cols, rows)?;
    let _storage_read = manager.storage_gate.read().await;
    let channel_id = Some(on_event.id());
    let is_remote = is_remote_channel(&app, on_event.id());
    // 同一 thread 的创建串行化；已有存活 PTY 时只接上新视图，绝不重复拉起 `agy --resume`。
    let _create_guard = match thread_id.as_deref() {
        Some(tid) => Some(manager.lock_thread_create(tid).await),
        None => None,
    };
    launch.recheck()?;
    if let Some(tid) = thread_id.as_deref() {
        if let Some((existing_id, existing_session)) = manager.find_live_session_for_thread(tid) {
            // Never evict a real UI viewer if it opened the thread during startup.
            if advisor || remote_resume {
                return Ok(TerminalCreateResult {
                    init_command: None, alt_screen: existing_session.alt_screen,
                    cli_kind: existing_session.cli_kind.map(TerminalCliKind::as_str),
                    session_id: Some(existing_id), viewer_id: None, reused: true,
                    primary: false, cols: None, rows: None,
                });
            }
            let (cur_cols, cur_rows) = existing_session.current_size();
            let viewer = on_event.clone();
            let target = existing_id.clone();
            // A failed subscriber is not evidence that the process exited.
            // Propagate the error instead of spawning a second process.
            let (viewer_id, primary) = existing_session.attach(
                &target,
                Some(viewer.id()),
                is_remote,
                Box::new(move |event| viewer.send(event).map_err(|e| e.to_string())),
            )?;
            return Ok(TerminalCreateResult {
                init_command: None,
                alt_screen: existing_session.alt_screen,
                cli_kind: existing_session.cli_kind.map(TerminalCliKind::as_str),
                session_id: Some(existing_id),
                viewer_id: Some(viewer_id),
                reused: true,
                primary,
                cols: Some(cur_cols),
                rows: Some(cur_rows),
            });
        }
    }
    let session_id = id.clone();
    let cwd = match thread_id.as_deref() {
        Some(id) => crate::workspace_files::root(&state, id)?,
        None => match cwd.filter(|p| !p.trim().is_empty()) {
            Some(path) => PathBuf::from(path),
            None => std::env::current_dir().map_err(|e| e.to_string())?,
        },
    };
    let (thread_config, mut saved_agy_id, saved_devin_id, saved_codex_id, saved_codex_rollout) = match thread_id.as_deref() {
        Some(id) => {
            let store = state.store.lock().map_err(|e| e.to_string())?;
            store
                .get(id)
                .map(|thread| {
                    (
                        thread.terminal_config.clone(),
                        thread.agy_conversation_id.clone(),
                        thread.devin_session_id.clone(),
                        thread.codex_session_id.clone(),
                        thread.codex_rollout_path.clone(),
                    )
                })
                .unwrap_or((None, None, None, None, None))
        }
        None => (None, None, None, None, None),
    };
    if advisor && !thread_config.as_ref().is_some_and(|cfg| !cfg.mode.is_command()) {
        return Err("指挥目标必须是受管 CLI 终端".into());
    }
    let (shell, args, antigravity_path, devin_path, codex_cli_path) = {
        let settings = state.settings.lock().map_err(|e| e.to_string())?;
        let (shell, args) = resolve_shell_and_args(
            &settings.terminal_shell,
            &settings.terminal_args,
            thread_config.as_ref(),
        );
        (
            shell,
            args,
            settings.antigravity_path.clone(),
            settings.devin_path.clone(),
            settings.codex_cli_path.clone(),
        )
    };
    if let Some(cfg) = thread_config
        .as_ref()
        .filter(|cfg| cfg.mode == crate::settings::TerminalMenuMode::Codex)
    {
        let tid = thread_id.ok_or("Codex CLI 必须绑定终端会话")?;
        return codex::launch(
            app,
            &state,
            manager.inner().clone(),
            id,
            tid,
            cwd,
            size,
            on_event,
            cfg,
            allow_resume.unwrap_or(false),
            &launch,
        )
        .await;
    }
    let is_direct_agy = thread_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == crate::settings::TerminalMenuMode::Antigravity);
    let is_direct_devin = thread_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == crate::settings::TerminalMenuMode::Devin);
    let bypass_permissions = thread_config
        .as_ref()
        .map(|cfg| cfg.bypass_permissions)
        .unwrap_or(true);
    let agy_model = thread_config
        .as_ref()
        .map(|cfg| cfg.model.trim().to_string())
        .filter(|m| !m.is_empty());
    let unlock_region = thread_config
        .as_ref()
        .map(|cfg| cfg.unlock_region)
        .unwrap_or(false);
    let raw_init = thread_id.as_ref().and(init_command.as_deref());
    let direct_program = is_direct_agy.then(|| resolve_agy_program_with_unlock(&antigravity_path, &app, unlock_region)).transpose()?;
    let direct_devin_program = is_direct_devin
        .then(|| resolve_devin_terminal_program(&devin_path))
        .transpose()?;
    let programs = if let Some(program) = direct_program.as_ref() {
        vec![program.clone()]
    } else if is_direct_devin {
        Vec::new()
    } else {
        raw_init.unwrap_or_default().lines()
            .filter_map(|line| interactive_agy_line(line, &antigravity_path))
            .map(|(_, _, program, _)| resolve_agy_program_with_unlock(program, &app, unlock_region))
            .collect::<Result<Vec<_>, _>>()?
    };
    // shell + init 模式下，init 命令里的裸 `agy` 由 shell 按 PATH 解析：
    // 把补丁副本所在目录前置到终端进程 PATH，原二进制目录里的官方版自然被遮蔽；
    // 用户在终端里后续手输 `agy` 同样落到副本。直启模式不需要——它直接以副本路径 exec。
    let (agy_unlock_launch, agy_copy_dir) = {
        let cache_root = agy_unlock_cache_root(&app);
        let launch = programs
            .iter()
            .find(|p| is_agy_unlock_copy(p, &cache_root))
            .cloned();
        let dir = launch.as_ref().and_then(|p| p.parent().map(Path::to_path_buf));
        (launch, dir)
    };
    let agy_launch_arg = agy_unlock_launch
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let (agy_account_id, account_home) = if programs.is_empty() {
        (None, None)
    } else {
        let tid = thread_id.as_deref().ok_or("反重力 CLI 必须绑定终端会话")?;
        let account_id = thread_config.as_ref().and_then(|cfg| cfg.agy_account_id.clone());
        let needs_binding = account_id.is_none();
        let antigravity = state.antigravity.clone();
        let (account_id, home) = tauri::async_runtime::spawn_blocking(move || {
            for program in &programs {
                crate::antigravity::require_agy_file_token_support(program, "未启动终端以避免串号")?;
            }
            let account_id = match account_id {
                Some(id) => id,
                None => antigravity.current_terminal_account_id()?,
            };
            let home = antigravity.prepare_terminal_account_home(&account_id)?;
            Ok::<_, String>((account_id, home))
        }).await.map_err(|e| e.to_string())??;
        if needs_binding {
            let changed = {
                let mut store = state.store.lock().map_err(|e| e.to_string())?;
                let thread = store.get_mut(tid).ok_or("终端会话不存在")?;
                let changed = pin_agy_terminal_account(thread, &account_id, raw_init)?;
                saved_agy_id = thread.agy_conversation_id.clone();
                if changed {
                    store.save_thread(tid);
                }
                changed
            };
            if changed {
                let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
            }
        }
        (Some(account_id), Some(home))
    };
    let automation_endpoint = if let Some(ref home) = account_home {
        match state.automation_mcp.ensure_internal_endpoint() {
            Ok(endpoint) => {
                if let Ok(exe) = crate::automation_mcp::current_executable_path() {
                    if let Err(err) = crate::automation_mcp::sync_agy_profile_mcp_config(
                        home,
                        &exe,
                        &state.config_dir,
                    ) {
                        eprintln!("[workspace-terminal] sync agy mcp_config.json failed: {err}");
                    }
                    if let Err(err) = crate::automation_mcp::sync_agy_profile_automation_rule(home)
                    {
                        eprintln!("[workspace-terminal] sync agy automation rule failed: {err}");
                    }
                }
                Some(endpoint)
            }
            Err(err) => {
                eprintln!("[workspace-terminal] prepare automation mcp failed: {err}");
                None
            }
        }
    } else {
        None
    };

    let local_devin = is_direct_devin || (!is_direct_agy && account_home.is_none() && raw_init.is_some_and(|raw| raw.lines().any(|line| {
        interactive_devin_line(line, &devin_path).is_some_and(|(_, _, _, tail)| !split_shell_tokens(tail).iter().any(|t| t == "--cloud"))
    })));
    if local_devin {
        let mount = || -> Result<(), String> {
            state.automation_mcp.ensure_internal_endpoint()?;
            crate::automation_mcp::sync_devin_local_mcp_config(&cwd, &crate::automation_mcp::current_executable_path()?, &state.config_dir)
        };
        if let Err(err) = mount() {
            let _ = app.emit(crate::acp::EV_LOG, format!("[Devin] 未挂载 nova-automation MCP：{err}"));
        }
    }

    let cli_dir = account_home.as_deref().map(terminal_cli_dir);
    let has_saved_agy_id = saved_agy_id.is_some();
    let resume_id = if allow_resume.unwrap_or(false) {
        saved_agy_id.filter(|cid| cli_dir.as_deref().is_some_and(|dir| agy_conversation_exists(dir, cid)))
    } else {
        None
    };

    if remote_resume && is_direct_agy && resume_id.is_none() {
        return Err("原反重力会话存档不可用，请在目标电脑检查账号和记录".into());
    }
    if is_direct_agy && allow_resume == Some(true) && has_saved_agy_id && resume_id.is_none() {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        if thread_id
            .as_deref()
            .and_then(|id| store.get(id))
            .is_some_and(|t| t.bot_work.is_some())
        {
            return Err("原反重力会话存档不可用，未为 Bot 创建空白会话".into());
        }
    }
    if advisor && is_direct_agy && has_saved_agy_id && resume_id.is_none() {
        return Err("无法恢复反重力 CLI 历史，请检查账号及会话记录，或重置指挥会话绑定".into());
    }
    let orchestrator_context = thread_id
        .as_deref()
        .map(str::trim)
        .filter(|tid| !tid.is_empty())
        .map(|tid| crate::orchestrator::delegate::terminal_context_token(tid, &id));

    let manager_ref = manager.inner().clone();
    let id_for_spawn = id.clone();
    let thread_id_for_spawn = thread_id.clone();

    if let Some(program) = direct_program {
        let home = account_home.as_deref().ok_or("反重力终端缺少独立账号配置")?.to_owned();
        let log_dir = state.config_dir.join("terminal-agy-logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join(format!("{id}.log"));
        let settings_path = log_dir.join(format!("{id}.settings.json"));
        let state_path = log_dir.join(format!("{id}.state.json"));
        let (effective_settings, effective_state) =
            match write_agy_settings_file(&settings_path, Some(&cwd), cli_dir.as_deref()) {
                Ok(()) => (Some(settings_path), Some(state_path)),
                Err(error) => {
                    eprintln!("[workspace-terminal] write agy settings failed: {error}");
                    (None, None)
                }
            };
        let log_for_spawn = log_path.clone();
        let settings_for_spawn = effective_settings.clone();
        let state_for_spawn = effective_state.clone();
        let resume_for_spawn = resume_id.clone();
        let model_for_spawn = agy_model.clone();
        let automation_for_spawn = automation_endpoint.clone();
        let orchestrator_ctx_for_spawn = orchestrator_context.clone();
        let prompt_editor = (!agy_has_custom_editor_or_vim_setting(cli_dir.as_deref())).then(|| {
            Arc::new(AgyPromptEditorChannel::new(
                log_dir.join(format!("{id}.prompt.stage")),
                log_dir.join(format!("{id}.prompt.ack")),
            ))
        });
        let prompt_editor_for_spawn = prompt_editor.clone();
        let id_for_attach = id.clone();
        let manager_for_attach = manager_ref.clone();
        let alt_screen = effective_settings.is_some();
        launch.recheck()?;
        tauri::async_runtime::spawn_blocking(move || {
            let mut command = agy_command(
                &program,
                &cwd,
                bypass_permissions,
                model_for_spawn.as_deref(),
                resume_for_spawn.as_deref(),
                &log_for_spawn,
                settings_for_spawn.as_deref(),
                state_for_spawn.as_deref(),
            )?;
            apply_agy_account_env(&mut command, &home);
            if let Some(ref editor) = prompt_editor_for_spawn {
                apply_agy_prompt_editor_env(&mut command, editor);
            }
            if let Some(ref endpoint) = automation_for_spawn {
                apply_automation_mcp_env(&mut command, endpoint);
            }
            if let Some(ref ctx) = orchestrator_ctx_for_spawn {
                command.env(crate::automation_mcp::ORCHESTRATOR_CONTEXT_ENV, ctx);
            }
            start_with_kind(
                manager_ref,
                id_for_spawn,
                thread_id_for_spawn,
                Some(TerminalCliKind::Antigravity),
                alt_screen,
                command,
                size,
                channel_id,
                is_remote,
                move |event| on_event.send(event).map_err(|e| e.to_string()),
            )?;
            if let Some(editor) = prompt_editor_for_spawn {
                if let Ok(session) = manager_for_attach.get(&id_for_attach) {
                    session.set_prompt_editor(editor);
                }
            }
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| e.to_string())??;

        if let Some(tid) = thread_id {
            let bind_conversation = allow_resume.unwrap_or(false) || !has_saved_agy_id;
            let expect_model_override = agy_model.is_some();
            if let Ok(session) = manager.get(&id) {
                spawn_agy_session_watcher(
                    app,
                    manager.inner().clone(),
                    id,
                    session,
                    tid,
                    log_path,
                    effective_state,
                    effective_settings,
                    cli_dir,
                    agy_account_id,
                    resume_id,
                    bind_conversation,
                    expect_model_override,
                );
            }
        } else {
            if let Some(sp) = effective_settings {
                let _ = std::fs::remove_file(sp);
            }
            if let Some(sp) = effective_state {
                let _ = std::fs::remove_file(sp);
            }
        }
        return Ok(TerminalCreateResult {
            init_command: None,
            alt_screen,
            cli_kind: Some(TerminalCliKind::Antigravity.as_str()),
            session_id: Some(session_id),
            viewer_id: Some(1),
            reused: false,
            primary: true,
            cols: Some(size.cols),
            rows: Some(size.rows),
        });
    }

    let devin_cli_root = devin_cli_dir();
    let has_saved_devin_id = saved_devin_id.is_some();
    let devin_resume_id = if allow_resume.unwrap_or(false) {
        saved_devin_id.filter(|sid| devin_cli_root.as_deref().is_some_and(|dir| devin_session_exists(dir, sid)))
    } else {
        None
    };

    if let Some(program) = direct_devin_program {
        if remote_resume {
            let sid = devin_resume_id.as_deref().ok_or("原 Devin 会话存档不可用，请在目标电脑检查记录")?;
            // sessions.db alone does not identify a particular conversation.
            let transcript = devin_cli_root.as_deref().is_some_and(|dir| {
                dir.join("transcripts").join(format!("{sid}.json")).is_file()
            });
            if !transcript && lookup_devin_session(&program, &cwd, sid).await.is_none() {
                return Err("无法确认原 Devin 会话，请在目标电脑检查记录".into());
            }
        }
        launch.recheck()?;
        if advisor && has_saved_devin_id && devin_resume_id.is_none() {
            return Err("无法恢复 Devin CLI 历史，请检查会话记录，或重置指挥会话绑定".into());
        }
        let wire_log_path = if thread_id.is_some() {
            let log_dir = state.config_dir.join("terminal-devin-logs");
            let _ = std::fs::create_dir_all(&log_dir);
            Some(log_dir.join(format!("{id}.wire.jsonl")))
        } else {
            None
        };
        let resume_for_spawn = devin_resume_id.clone();
        let model_for_spawn = agy_model.clone();
        let program_for_spawn = program.clone();
        let cwd_for_spawn = cwd.clone();
        let wire_for_spawn = wire_log_path.clone();
        let spawn_result = tauri::async_runtime::spawn_blocking(move || {
            let command = devin_command(
                &program_for_spawn,
                &cwd_for_spawn,
                bypass_permissions,
                model_for_spawn.as_deref(),
                resume_for_spawn.as_deref(),
                wire_for_spawn.as_deref(),
            )?;
            start_with_kind(
                manager_ref,
                id_for_spawn,
                thread_id_for_spawn,
                Some(TerminalCliKind::Devin),
                false,
                command,
                size,
                channel_id,
                is_remote,
                move |event| on_event.send(event).map_err(|e| e.to_string()),
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|res| res);
        if let Err(err) = spawn_result {
            if let Some(wp) = wire_log_path {
                let _ = std::fs::remove_file(wp);
            }
            return Err(err);
        }

        if let Some(tid) = thread_id {
            let bind_conversation = allow_resume.unwrap_or(false) || !has_saved_devin_id;
            if let Ok(session) = manager.get(&id) {
                spawn_devin_session_watcher(
                    app,
                    manager.inner().clone(),
                    id,
                    session,
                    tid,
                    program,
                    cwd,
                    devin_cli_root,
                    wire_log_path,
                    devin_resume_id,
                    bind_conversation,
                );
            } else if let Some(wp) = wire_log_path {
                let _ = std::fs::remove_file(wp);
            }
        }
        return Ok(TerminalCreateResult {
            init_command: None,
            alt_screen: false,
            cli_kind: Some(TerminalCliKind::Devin.as_str()),
            session_id: Some(session_id),
            viewer_id: Some(1),
            reused: false,
            primary: true,
            cols: Some(size.cols),
            rows: Some(size.rows),
        });
    }

    let agy_env_ref = shell_env_ref(&shell, AGY_LOG_ENV_VAR);
    let agy_settings_env_ref = shell_env_ref(&shell, AGY_SETTINGS_ENV_VAR);
    let candidate_rewritten = raw_init.and_then(|raw| {
        rewrite_agy_init_command(
            raw,
            &antigravity_path,
            &agy_env_ref,
            Some(&agy_settings_env_ref),
            resume_id.as_deref(),
            agy_launch_arg.as_deref(),
        )
    });
    let (rewritten_init, agy_log_path, agy_settings_path, agy_state_path) =
        if let Some(rewritten) = candidate_rewritten {
            let log_dir = state.config_dir.join("terminal-agy-logs");
            let _ = std::fs::create_dir_all(&log_dir);
            let log_path = log_dir.join(format!("{id}.log"));
            let settings_path = log_dir.join(format!("{id}.settings.json"));
            let state_path = log_dir.join(format!("{id}.state.json"));
            match write_agy_settings_file(&settings_path, Some(&cwd), cli_dir.as_deref()) {
                Ok(()) => (
                    Some(rewritten),
                    Some(log_path),
                    Some(settings_path),
                    Some(state_path),
                ),
                Err(error) => {
                    eprintln!("[workspace-terminal] write agy settings failed: {error}");
                    let fallback = raw_init.and_then(|raw| {
                        rewrite_agy_init_command(
                            raw,
                            &antigravity_path,
                            &agy_env_ref,
                            None,
                            resume_id.as_deref(),
                            agy_launch_arg.as_deref(),
                        )
                    });
                    (fallback, Some(log_path), None, None)
                }
            }
        } else {
            (None, None, None, None)
        };
    let devin_init_rewritten = if rewritten_init.is_none() {
        raw_init.and_then(|raw| {
            rewrite_devin_init_command(raw, &devin_path, devin_resume_id.as_deref())
        })
    } else {
        None
    };
    let codex_resume_id = if allow_resume.unwrap_or(false) {
        let codex_home = codex::accounts::resolve_codex_home_for_account(
            &state.config_dir,
            thread_config.as_ref().and_then(|c| c.codex_account_id.as_deref()),
        );
        saved_codex_id.filter(|sid| {
            codex_home.as_deref().is_some_and(|dir| {
                codex::rollout::codex_session_exists(dir, sid, saved_codex_rollout.as_deref())
            })
        })
    } else {
        None
    };
    let codex_init_rewritten = if rewritten_init.is_none() && devin_init_rewritten.is_none() {
        raw_init.and_then(|raw| {
            codex::rewrite_codex_init_command(raw, &codex_cli_path, codex_resume_id.as_deref())
        })
    } else {
        None
    };
    let devin_watch_program = if devin_init_rewritten.is_some() {
        resolve_devin_terminal_program(&devin_path).ok()
    } else {
        None
    };
    let devin_wire_log_path = if thread_id.is_some() && devin_watch_program.is_some() {
        let log_dir = state.config_dir.join("terminal-devin-logs");
        let _ = std::fs::create_dir_all(&log_dir);
        Some(log_dir.join(format!("{id}.wire.jsonl")))
    } else {
        None
    };
    let shell_cli_kind = if thread_id.is_some() && agy_log_path.is_some() {
        Some(TerminalCliKind::Antigravity)
    } else if thread_id.is_some() && devin_watch_program.is_some() {
        Some(TerminalCliKind::Devin)
    } else if thread_id.is_some() && codex_init_rewritten.is_some() {
        Some(TerminalCliKind::Codex)
    } else {
        None
    };
    let env_cli_kind = devin_init_rewritten
        .as_ref()
        .map(|_| TerminalCliKind::Devin)
        .or_else(|| codex_init_rewritten.as_ref().map(|_| TerminalCliKind::Codex))
        .or(shell_cli_kind);
    let effective_init = rewritten_init.or(devin_init_rewritten).or(codex_init_rewritten);
    let log_for_spawn = agy_log_path.clone();
    let settings_for_spawn = agy_settings_path.clone();
    let state_for_spawn = agy_state_path.clone();
    let devin_wire_for_spawn = devin_wire_log_path.clone();
    let automation_for_spawn = automation_endpoint.clone();
    let orchestrator_ctx_for_spawn = orchestrator_context.clone();
    let cwd_for_spawn = cwd.clone();
    let alt_screen = agy_settings_path.is_some();
    if remote_resume && !args.is_empty() {
        return Err("自定义 Shell 参数需在目标电脑确认".into());
    }
    launch.recheck()?;
    let shell_spawn_result = tauri::async_runtime::spawn_blocking(move || {
        let mut command = shell_command(&shell, &args, &cwd_for_spawn)?;
        apply_terminal_env(&mut command, env_cli_kind);
        if let Some(home) = account_home.as_deref() {
            apply_agy_account_env(&mut command, home);
        }
        if let Some(ref endpoint) = automation_for_spawn {
            apply_automation_mcp_env(&mut command, endpoint);
        }
        if let Some(ref ctx) = orchestrator_ctx_for_spawn {
            command.env(crate::automation_mcp::ORCHESTRATOR_CONTEXT_ENV, ctx);
        }
        if let Some(copy_dir) = agy_copy_dir.as_deref() {
            let mut entries = vec![copy_dir.to_path_buf()];
            if let Some(existing) = std::env::var_os("PATH") {
                entries.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(entries) {
                command.env("PATH", joined);
            }
        }
        if let Some(ref log_path) = log_for_spawn {
            command.env(AGY_LOG_ENV_VAR, log_path);
        }
        if let Some(ref settings_path) = settings_for_spawn {
            command.env(AGY_SETTINGS_ENV_VAR, settings_path);
        }
        if let Some(ref state_path) = state_for_spawn {
            apply_agy_state_env(&mut command, state_path);
        }
        if let Some(ref wire_path) = devin_wire_for_spawn {
            command.env(DEVIN_WIRE_LOG_ENV_VAR, wire_path);
        }
        start_with_kind(
            manager_ref,
            id_for_spawn,
            thread_id_for_spawn,
            shell_cli_kind,
            alt_screen,
            command,
            size,
            channel_id,
            is_remote,
            move |event| on_event.send(event).map_err(|e| e.to_string()),
        )
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|res| res);
    if let Err(err) = shell_spawn_result {
        if let Some(wp) = devin_wire_log_path {
            let _ = std::fs::remove_file(wp);
        }
        return Err(err);
    }

    if let (Some(tid), Some(log_path)) = (thread_id.as_ref(), agy_log_path) {
        let bind_conversation = allow_resume.unwrap_or(false) || !has_saved_agy_id;
        let expect_model_override = effective_init
            .as_deref()
            .is_some_and(|s| s.contains("--model"));
        if let Ok(session) = manager.get(&id) {
            spawn_agy_session_watcher(
                app,
                manager.inner().clone(),
                id,
                session,
                tid.clone(),
                log_path,
                agy_state_path,
                agy_settings_path,
                cli_dir,
                agy_account_id,
                resume_id,
                bind_conversation,
                expect_model_override,
            );
        }
    } else if let (Some(tid), Some(program)) = (thread_id, devin_watch_program) {
        let bind_conversation = allow_resume.unwrap_or(false) || !has_saved_devin_id;
        if let Ok(session) = manager.get(&id) {
            spawn_devin_session_watcher(
                app,
                manager.inner().clone(),
                id,
                session,
                tid,
                program,
                cwd,
                devin_cli_root,
                devin_wire_log_path,
                devin_resume_id,
                bind_conversation,
            );
        } else if let Some(wp) = devin_wire_log_path {
            let _ = std::fs::remove_file(wp);
        }
    }
    Ok(TerminalCreateResult {
        init_command: effective_init,
        alt_screen,
        cli_kind: shell_cli_kind.map(TerminalCliKind::as_str),
        session_id: Some(session_id),
        viewer_id: Some(1),
        reused: false,
        primary: true,
        cols: Some(size.cols),
        rows: Some(size.rows),
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalWriteByteKind {
    BareEsc,
    FocusReport,
    ControlReply,
    Other,
}

fn classify_terminal_write_bytes(data: &[u8]) -> TerminalWriteByteKind {
    if data == [0x1b] {
        return TerminalWriteByteKind::BareEsc;
    }
    if data == b"\x1b[I" || data == b"\x1b[O" {
        return TerminalWriteByteKind::FocusReport;
    }
    if data.len() < 2 || data[0] != 0x1b {
        return TerminalWriteByteKind::Other;
    }
    // OSC / DCS 自动应答（颜色查询、DECRQSS 等）
    if data[1] == b']' || data[1] == b'P' {
        return TerminalWriteByteKind::ControlReply;
    }
    if data[1] != b'[' || data.len() < 3 {
        return TerminalWriteByteKind::Other;
    }
    let end = data.len() - 1;
    let is_digits = |slice: &[u8]| !slice.is_empty() && slice.iter().all(u8::is_ascii_digit);
    let is_num_list = |slice: &[u8], need_semicolon: bool| -> bool {
        if slice.is_empty() {
            return false;
        }
        let mut semicolons = 0usize;
        for &b in slice {
            if b == b';' {
                semicolons += 1;
            } else if !b.is_ascii_digit() {
                return false;
            }
        }
        !need_semicolon || semicolons > 0
    };
    let private_num_list = |slice: &[u8], need_semicolon: bool| -> bool {
        let trimmed = match slice.first() {
            Some(b'?' | b'>') => &slice[1..],
            _ => slice,
        };
        is_num_list(trimmed, need_semicolon)
    };
    let is_reply = match data[end] {
        b'R' | b't' => is_num_list(&data[2..end], true),
        b'n' => is_digits(&data[2..end]),
        b'c' => private_num_list(&data[2..end], false),
        b'y' => end >= 3 && data[end - 1] == b'$' && private_num_list(&data[2..end - 1], false),
        b'u' => data[2] == b'?' && is_num_list(&data[3..end], false),
        _ => false,
    };
    if is_reply {
        TerminalWriteByteKind::ControlReply
    } else {
        TerminalWriteByteKind::Other
    }
}

#[tauri::command]
pub async fn terminal_write(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    data: Vec<u8>,
) -> Result<(), String> {
    require_main(&webview)?;
    if data.len() > INPUT_LIMIT {
        return Err("单次终端输入不能超过 64 KiB".into());
    }
    let session = manager.get(&id)?;
    match classify_terminal_write_bytes(&data) {
        TerminalWriteByteKind::FocusReport => {
            // 焦点回报（ESC[I / ESC[O）为非必需通知；若正在向 PTY 注入提示词，直接忽略，
            // 避免多视图切窗焦点切换向 ConPTY 插入转义序列导致吞字或吞回车。
            if session.is_prompt_in_flight() {
                return Ok(());
            }
            session.mark_control_reply_sent();
        }
        TerminalWriteByteKind::BareEsc => {
            session.mark_cancel_sent();
        }
        TerminalWriteByteKind::ControlReply => {
            session.mark_control_reply_sent();
        }
        TerminalWriteByteKind::Other => {}
    }
    session.touch_input_activity();
    tauri::async_runtime::spawn_blocking(move || {
        let mut writer = session.writer.lock().map_err(|e| e.to_string())?;
        writer
            .write_all(&data)
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalPromptSubmitMode {
    None,
    Enter,
    Steer,
}

pub(crate) fn should_use_agy_prompt_editor(normalized: &str) -> bool {
    !normalized.is_empty()
        && (normalized.len() >= AGY_PROMPT_EDITOR_MIN_BYTES
            || normalized.bytes().filter(|&b| b == b'\n').count() >= AGY_PROMPT_EDITOR_MIN_NEWLINES)
}

/// 清洗写入 CLI 输入框的纯文本：统一换行为 `\n`，剥离 `\x1b` / NUL / C0 控制符（保留 `\n` 与 `\t`）及 DEL，
/// 防止粘贴日志或代码中的转义/控制字节被 ConPTY 或 TUI 解析为快捷键导致吞字、清行或误取消。
pub(crate) fn sanitize_terminal_prompt_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || (ch >= '\x20' && ch != '\x7f'))
        .collect()
}

fn split_utf8_chunks(text: &str, max_chunk_bytes: usize) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = max_chunk_bytes.max(4);
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let mut end = (start + limit).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text[start..]
                .chars()
                .next()
                .map(|c| start + c.len_utf8())
                .unwrap_or(text.len());
        }
        parts.push(&text[start..end]);
        start = end;
    }
    parts
}

fn encode_soft_multiline_chunks_fast(text: &str, max_chunk_bytes: usize) -> Vec<Vec<u8>> {
    let normalized = sanitize_terminal_prompt_text(text);
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx > 0 {
            chunks.push(vec![0x1b, 0x0d]);
        }
        if line.is_empty() {
            continue;
        }
        for part in split_utf8_chunks(line, max_chunk_bytes) {
            chunks.push(part.as_bytes().to_vec());
        }
    }
    chunks
}

/// 构造 UTF-8 字符边界安全的 bracketed paste 分块（永不在多字节中文字符或 `\x1b[200~`/`\x1b[201~` 中间截断）。
fn encode_bracketed_paste_chunks(text: &str, max_chunk_bytes: usize) -> Vec<Vec<u8>> {
    let cleaned = sanitize_terminal_prompt_text(text);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let parts = split_utf8_chunks(&cleaned, max_chunk_bytes);
    let total = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let mut buf = Vec::with_capacity(part.len() + 12);
            if i == 0 {
                buf.extend_from_slice(b"\x1b[200~");
            }
            buf.extend_from_slice(part.as_bytes());
            if i + 1 == total {
                buf.extend_from_slice(b"\x1b[201~");
            }
            buf
        })
        .collect()
}

fn try_paste_via_agy_prompt_editor_sync(
    session: &Session,
    channel: &AgyPromptEditorChannel,
    normalized: &str,
) -> Result<bool, String> {
    if session.is_closed() {
        return Err("终端已关闭".into());
    }
    let _guard = channel.lock.lock().unwrap_or_else(|e| e.into_inner());
    let abort_path = agy_prompt_abort_path(&channel.stage_path);
    let _ = std::fs::remove_file(&channel.ack_path);
    let _ = std::fs::remove_file(&abort_path);
    if let Some(parent) = channel.stage_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut tmp_os = channel.stage_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);
    if std::fs::write(&tmp_path, normalized.as_bytes()).is_err()
        || std::fs::rename(&tmp_path, &channel.stage_path).is_err()
    {
        let _ = std::fs::remove_file(&tmp_path);
        if std::fs::write(&channel.stage_path, normalized.as_bytes()).is_err() {
            return Ok(false);
        }
    }
    struct Cleanup<'a>(&'a Path, &'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
            let _ = std::fs::remove_file(self.1);
        }
    }
    let _cleanup = Cleanup(&channel.stage_path, &channel.ack_path);

    session.write_bytes(&[0x07])?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1800);
    let mut acked = false;
    while std::time::Instant::now() < deadline {
        if session.is_closed() {
            return Err("终端已关闭".into());
        }
        if channel.ack_path.exists() {
            acked = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !acked {
        // 尝试原子撤回 stage 文件：若已被子进程 rename 认领（NotFound），则再给子进程短暂时间写完 ack，
        // 避免主进程误判超时后重复注入；若成功撤回，则落盘短时 abort 标记抑制迟到进程弹窗。
        let removed_unclaimed = std::fs::remove_file(&channel.stage_path).is_ok();
        if !removed_unclaimed {
            let grace = std::time::Instant::now() + std::time::Duration::from_millis(800);
            while std::time::Instant::now() < grace {
                if session.is_closed() {
                    return Err("终端已关闭".into());
                }
                if channel.ack_path.exists() {
                    acked = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        if !acked {
            if removed_unclaimed {
                let _ = std::fs::write(&abort_path, b"abort");
                // 给 Ctrl+G 可能引发的响铃或迟到子进程短暂静默窗口，避免紧接着回退写入的文字被吞。
                let settle_end = std::time::Instant::now() + std::time::Duration::from_millis(150);
                while std::time::Instant::now() < settle_end {
                    if session.is_closed() {
                        return Err("终端已关闭".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            return Ok(false);
        }
    }

    // 关键：ack 落盘时子进程尚未完全退出（Windows 进程退出与 DLL 卸载需数十至数百毫秒）。
    // 先等待子进程真正退出，再等待 agy 恢复 altscreen/raw mode 与输入框重绘趋稳，
    // 否则 Enter（0x0d）会在 TUI 尚未恢复 stdin 读取前送出并被直接吞掉。
    let ack_pid = std::fs::read_to_string(&channel.ack_path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid != 0 && pid != std::process::id());
    let seq_at_ack = session.output_seq();
    if let Some(pid) = ack_pid {
        crate::acp::wait_pid_exit(pid, 2500);
    }
    if session.is_closed() {
        return Err("终端已关闭".into());
    }
    let exit_done_ms = crate::threads::now_ms();
    let seq_after_exit = session.output_seq();
    let output_changed_during_exit = seq_after_exit != seq_at_ack;
    let redraw_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut saw_post_exit_output = false;
    while std::time::Instant::now() < redraw_deadline {
        if session.is_closed() {
            return Err("终端已关闭".into());
        }
        if session.output_seq() != seq_after_exit {
            saw_post_exit_output = true;
        }
        let now = crate::threads::now_ms();
        let elapsed_since_exit = now.saturating_sub(exit_done_ms).max(0) as u64;
        let quiet_ms = now
            .saturating_sub(session.last_output_ms().max(exit_done_ms))
            .max(0) as u64;
        if saw_post_exit_output {
            if elapsed_since_exit >= 120 && quiet_ms >= 90 {
                break;
            }
        } else if output_changed_during_exit && elapsed_since_exit >= 220 && quiet_ms >= 90 {
            // 若 agy 已在 wait_pid_exit 尾部完成了恢复重绘，多观察 220ms 无新输出即可安全提交。
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    Ok(true)
}

async fn wait_for_session_write_guard(session: &Session) -> Result<(), String> {
    let deadline = crate::threads::now_ms().saturating_add(400);
    let redraw_deadline = crate::threads::now_ms().saturating_add(250);
    loop {
        if session.is_closed() {
            return Err("终端已关闭".into());
        }
        let now = crate::threads::now_ms();
        if now >= deadline {
            return Ok(());
        }
        let redraw_busy = session.redrawing.load(Ordering::Acquire) && now < redraw_deadline;
        let guard_ms = session.write_guard_remaining_ms(now);
        if !redraw_busy && guard_ms == 0 {
            return Ok(());
        }
        let step = if redraw_busy {
            15
        } else {
            guard_ms.min(25).max(5)
        };
        tokio::time::sleep(std::time::Duration::from_millis(step)).await;
    }
}

async fn wait_for_session_idle_settle(
    session: &Session,
    min_delay_ms: u64,
    idle_ms: u64,
    max_wait_ms: u64,
) -> Result<(), String> {
    let start = crate::threads::now_ms();
    loop {
        if session.is_closed() {
            return Err("终端已关闭".into());
        }
        let now = crate::threads::now_ms();
        let elapsed = now.saturating_sub(start).max(0) as u64;
        if elapsed >= max_wait_ms {
            return Ok(());
        }
        let quiet = now
            .saturating_sub(session.last_output_ms().max(start))
            .max(0) as u64;
        if elapsed >= min_delay_ms && quiet >= idle_ms {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
}

fn resolve_effective_submit_mode(
    requested: TerminalPromptSubmitMode,
    is_antigravity: bool,
    coordinator_busy: Option<bool>,
) -> TerminalPromptSubmitMode {
    if requested == TerminalPromptSubmitMode::Steer
        && is_antigravity
        && coordinator_busy == Some(false)
    {
        // Antigravity 在空闲或蜂群停泊态不接受 Alt+M 提交：自动降级为 Enter，避免内容停在输入框未发出。
        TerminalPromptSubmitMode::Enter
    } else {
        requested
    }
}

/// 单次统一向运行中的终端写入完整提示词并可选提交：
/// - 同一会话内通过 `session.prompt_tx` 跨多视图串行化，并在写入前后等待 `resize`/`redraw`/`Esc`/控制应答冷却；
/// - `Codex`：走 UTF-8 字符边界安全的分块 bracketed paste（Windows ConPTY 256B + 6ms 节拍）+ 输出稳态等待后 Enter；
/// - `Antigravity`（长文本/多行且具备外部编辑器通道时）：通过 `Ctrl+G` + `--agy-prompt-editor`
///   原子注入，等待子进程退出与 TUI 恢复重绘趋稳后再 Enter；
/// - 其他终端或回退路径：按 Windows ConPTY 256B / Unix 4KB 分块直写 PTY，并在 CLI 提交前等待输出稳态。
pub(crate) async fn write_prompt_to_session(
    session: Arc<Session>,
    text: String,
    submit: TerminalPromptSubmitMode,
    use_bracketed_paste: bool,
    allow_editor_fast_path: bool,
) -> Result<(), String> {
    write_prompt_to_session_inner(
        session,
        text,
        submit,
        use_bracketed_paste,
        allow_editor_fast_path,
        None,
    )
    .await
}

async fn write_prompt_to_session_inner(
    session: Arc<Session>,
    text: String,
    submit: TerminalPromptSubmitMode,
    use_bracketed_paste: bool,
    allow_editor_fast_path: bool,
    coordinator_busy_check: Option<Box<dyn Fn() -> Option<bool> + Send>>,
) -> Result<(), String> {
    if session.is_closed() {
        return Err("终端已关闭".into());
    }
    let normalized = sanitize_terminal_prompt_text(&text);
    if normalized.len() > PROMPT_INPUT_LIMIT {
        return Err("单次终端提示词不能超过 2 MiB".into());
    }

    let _tx_guard = session.prompt_tx.lock().await;
    write_prompt_locked(
        session.clone(),
        normalized,
        submit,
        use_bracketed_paste,
        allow_editor_fast_path,
        coordinator_busy_check,
    )
    .await
}

// The caller holds prompt_tx until the entire operation is acknowledged.
async fn write_prompt_locked(
    session: Arc<Session>,
    normalized: String,
    submit: TerminalPromptSubmitMode,
    use_bracketed_paste: bool,
    allow_editor_fast_path: bool,
    coordinator_busy_check: Option<Box<dyn Fn() -> Option<bool> + Send>>,
) -> Result<(), String> {
    if session.is_closed() {
        return Err("终端已关闭".into());
    }
    struct PromptInFlightGuard<'a>(&'a Session);
    impl Drop for PromptInFlightGuard<'_> {
        fn drop(&mut self) {
            self.0.prompt_in_flight.store(false, Ordering::Release);
        }
    }
    session.prompt_in_flight.store(true, Ordering::Release);
    let _in_flight = PromptInFlightGuard(&session);

    wait_for_session_write_guard(&session).await?;

    let initial_effective_submit = resolve_effective_submit_mode(
        submit,
        session.is_antigravity(),
        coordinator_busy_check.as_ref().and_then(|f| f()),
    );
    let is_conpty = cfg!(windows);
    let mut used_editor_fast_path = false;
    if !normalized.is_empty() {
        if session.is_codex() || (!is_conpty && use_bracketed_paste) {
            let chunks = encode_bracketed_paste_chunks(
                &normalized,
                if is_conpty { 256 } else { 4096 },
            );
            let total = chunks.len();
            for (i, chunk) in chunks.into_iter().enumerate() {
                if session.is_closed() {
                    return Err("终端已关闭".into());
                }
                let s = session.clone();
                tauri::async_runtime::spawn_blocking(move || s.write_bytes(&chunk))
                    .await
                    .map_err(|e| e.to_string())??;
                if is_conpty && i + 1 < total {
                    tokio::time::sleep(std::time::Duration::from_millis(6)).await;
                }
            }
        } else {
            if allow_editor_fast_path
                && initial_effective_submit != TerminalPromptSubmitMode::Steer
                && session.is_antigravity()
                && should_use_agy_prompt_editor(&normalized)
            {
                if let Some(channel) = session.prompt_editor() {
                    let s = session.clone();
                    let payload = normalized.clone();
                    used_editor_fast_path = tauri::async_runtime::spawn_blocking(move || {
                        try_paste_via_agy_prompt_editor_sync(&s, &channel, &payload)
                    })
                    .await
                    .map_err(|e| e.to_string())??;
                }
            }
            if !used_editor_fast_path {
                let chunks = encode_soft_multiline_chunks_fast(
                    &normalized,
                    if is_conpty { 256 } else { 4096 },
                );
                let total = chunks.len();
                for (i, chunk) in chunks.into_iter().enumerate() {
                    if session.is_closed() {
                        return Err("终端已关闭".into());
                    }
                    let is_soft_newline = chunk.as_slice() == [0x1b, 0x0d];
                    if is_soft_newline && i > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                        if session.is_closed() {
                            return Err("终端已关闭".into());
                        }
                    }
                    let s = session.clone();
                    tauri::async_runtime::spawn_blocking(move || s.write_bytes(&chunk))
                        .await
                        .map_err(|e| e.to_string())??;
                    if i + 1 < total {
                        let pause_ms = if is_soft_newline {
                            24
                        } else if is_conpty {
                            8
                        } else {
                            0
                        };
                        if pause_ms > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(pause_ms)).await;
                        }
                    }
                }
            }
        }
    }

    if submit != TerminalPromptSubmitMode::None {
        let effective_submit = resolve_effective_submit_mode(
            submit,
            session.is_antigravity(),
            coordinator_busy_check.as_ref().and_then(|f| f()),
        );
        if !used_editor_fast_path && !normalized.is_empty() {
            if session.is_devin() || session.is_codex() || session.is_antigravity() {
                if effective_submit == TerminalPromptSubmitMode::Steer {
                    wait_for_session_idle_settle(&session, 100, 75, 320).await?;
                } else {
                    wait_for_session_idle_settle(&session, 120, 90, 900).await?;
                }
            } else {
                let settle_ms = (100 + (normalized.len() / 2000) * 20).min(240) as u64;
                tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
            }
        }
        // 在真正送出 Enter/Alt+M 前再次避开刚刚到达的 resize / 控制应答（如编辑器恢复触发的 CPR）。
        wait_for_session_write_guard(&session).await?;
        if session.is_closed() {
            return Err("终端已关闭".into());
        }
        let final_submit = resolve_effective_submit_mode(
            submit,
            session.is_antigravity(),
            coordinator_busy_check.as_ref().and_then(|f| f()),
        );
        let submit_bytes: &'static [u8] =
            if final_submit == TerminalPromptSubmitMode::Steer
                && !session.is_devin()
                && !session.is_codex()
            {
                &[0x1b, 0x6d]
            } else {
                &[0x0d]
            };
        let s = session.clone();
        tauri::async_runtime::spawn_blocking(move || s.write_bytes(submit_bytes))
            .await
            .map_err(|e| e.to_string())??;
    }
    Ok(())
}

fn agy_model_choices<'a>(catalog: &'a serde_json::Value, key: &str) -> Vec<(&'a str, &'a str)> {
    catalog["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["id"] == key)
        .flat_map(|entry| entry["options"].as_array().into_iter().flatten())
        .filter_map(|item| {
            Some((
                item["value"].as_str()?,
                item["name"].as_str().unwrap_or_default(),
            ))
        })
        .collect()
}

/// A model change is a CLI control command, never a user turn. The same PTY,
/// account and conversation remain bound, including across a later --resume.
#[tauri::command]
pub async fn switch_agy_terminal_model(
    app: AppHandle,
    webview: Webview,
    manager: State<'_, TerminalManager>,
    state: State<'_, AppState>,
    thread_id: String,
    session_id: String,
    model: String,
) -> Result<String, String> {
    require_main(&webview)?;
    let command = agy_model::command(&model).ok_or("反重力 CLI 模型标识无效")?;
    let _creation = manager.lock_thread_create(&thread_id).await;
    let session = manager.get(&session_id)?;
    if !session.is_antigravity() || session.thread_id.as_deref() != Some(thread_id.as_str()) {
        return Err("当前终端不是该会话的反重力 CLI".into());
    }
    let _tx = session
        .prompt_tx
        .try_lock()
        .map_err(|_| "终端正在发送消息，请稍后切换")?;
    {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        let thread = store.get(&thread_id).ok_or("终端会话不存在")?;
        if !thread
            .terminal_config
            .as_ref()
            .is_some_and(|cfg| cfg.mode == crate::settings::TerminalMenuMode::Antigravity)
        {
            return Err("仅支持直接启动的反重力 CLI 会话".into());
        }
    }
    let catalog = state.antigravity.get_model_options().unwrap_or_default();
    let options = agy_model_choices(&catalog, "model");
    let levels = agy_model_choices(&catalog, "thought_level");
    let confirmed = || -> Result<Option<String>, String> {
        if session.is_closed() {
            return Err("原终端已关闭，未继续发送".into());
        }
        let states = manager.agy_states.lock().map_err(|e| e.to_string())?;
        let live = states.get(&session_id).ok_or("请等待反重力 CLI 就绪")?;
        if live.thread_id != thread_id || live.phase != AgyAgentPhase::Idle || live.coordinator_busy
        {
            return Err("请等待当前轮次结束后切换模型".into());
        }
        Ok(live
            .model_label
            .as_ref()
            .filter(|name| agy_model::matches(&model, name, &options, &levels))
            .cloned())
    };
    let mut label = confirmed()?;
    if label.is_none() {
        write_prompt_locked(
            session.clone(),
            command,
            TerminalPromptSubmitMode::Enter,
            false,
            false,
            None,
        )
        .await?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            label = confirmed()?;
            if label.is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("反重力 CLI 尚未确认目标模型，请检查终端小窗".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    {
        let mut store = state.store.lock().map_err(|e| e.to_string())?;
        let thread = store.get_mut(&thread_id).ok_or("终端会话不存在")?;
        let config = thread.terminal_config.as_mut().ok_or("终端配置不存在")?;
        config.model = model;
        store.save_thread(&thread_id);
    }
    let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
    label.ok_or_else(|| "反重力 CLI 未确认模型".into())
}

#[tauri::command]
pub async fn terminal_write_prompt(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    text: String,
    submit: TerminalPromptSubmitMode,
    use_bracketed_paste: Option<bool>,
    allow_editor_fast_path: Option<bool>,
) -> Result<(), String> {
    require_main(&webview)?;
    let session = manager.get(&id)?;
    let manager_ref = manager.inner().clone();
    let session_id = id.clone();
    write_prompt_to_session_inner(
        session,
        text,
        submit,
        use_bracketed_paste.unwrap_or(false),
        allow_editor_fast_path.unwrap_or(true),
        Some(Box::new(move || manager_ref.is_session_coordinator_busy(&session_id))),
    )
    .await
}
#[tauri::command]
pub async fn terminal_resize(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    require_main(&webview)?;
    let size = size(cols, rows)?;
    let session = manager.get(&id)?;
    tauri::async_runtime::spawn_blocking(move || {
        session
            .master
            .lock()
            .map_err(|e| e.to_string())?
            .as_ref()
            .ok_or("终端已退出")?
            .resize(size)
            .map_err(|e| e.to_string())?;
        session.set_size(size.cols, size.rows);
        session.mark_resize();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub fn terminal_ack(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    bytes: usize,
    viewer_id: Option<u64>,
) -> Result<(), String> {
    require_main(&webview)?;
    if let Ok(session) = manager.get(&id) {
        session.acknowledge(viewer_id, bytes.min(OUTPUT_WINDOW));
    }
    Ok(())
}
/// 把另一次前端（如 Starlink 重连、第二个窗口）接到已在运行的 PTY 上并回放历史输出。
#[tauri::command]
pub async fn terminal_attach(
    app: AppHandle,
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    on_event: Channel<TerminalEvent>,
    expected_thread_id: Option<String>,
    expected_mode: Option<crate::settings::TerminalMenuMode>,
) -> Result<TerminalAttachResult, String> {
    require_main(&webview)?;
    let session = manager.get(&id)?;
    if let Some(tid) = expected_thread_id {
        if session.thread_id.as_deref() != Some(tid.as_str()) || expected_mode.is_some_and(|mode| {
            use crate::settings::TerminalMenuMode::*;
            session.cli_kind != match mode {
                Command => None,
                Antigravity => Some(TerminalCliKind::Antigravity),
                Codex => Some(TerminalCliKind::Codex),
                Devin => Some(TerminalCliKind::Devin),
            }
        }) {
            return Err("目标终端与所选会话不匹配".into());
        }
    }
    let (cols, rows) = session.current_size();
    let alt_screen = session.alt_screen;
    let cli_kind = session.cli_kind.map(TerminalCliKind::as_str);
    let session_id = id.clone();
    let channel_id = Some(on_event.id());
    let is_remote = is_remote_channel(&app, on_event.id());
    let (viewer_id, primary) = tauri::async_runtime::spawn_blocking(move || {
        session.attach(
            &session_id,
            channel_id,
            is_remote,
            Box::new(move |event| on_event.send(event).map_err(|e| e.to_string())),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(TerminalAttachResult {
        session_id: id,
        viewer_id,
        primary,
        alt_screen,
        cli_kind,
        cols,
        rows,
    })
}
/// 只解除当前视图的订阅，保留对端机器上的 PTY。
#[tauri::command]
pub async fn terminal_detach(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    viewer_id: u64,
) -> Result<(), String> {
    require_main(&webview)?;
    let manager = manager.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        // 与 terminal_ack / terminal_close 一致：会话刚好退出时不报无意义的错。
        let _ = manager.detach_viewer(&id, viewer_id);
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}
/// 让 TUI 立刻全屏重绘：临时改一列（或一行）尺寸再恢复，只发 SIGWINCH / ConPTY RerenderAll。
/// 绝不把临时尺寸写回 `session.size`：那是真实终端尺寸。
#[tauri::command]
pub async fn terminal_redraw(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
) -> Result<(), String> {
    require_main(&webview)?;
    let session = match manager.get(&id) {
        Ok(session) => session,
        Err(_) => return Ok(()),
    };
    if session.is_closed() || session.is_prompt_in_flight() {
        return Ok(());
    }
    if session
        .redrawing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(());
    }
    let guard = RedrawGuard(session);
    let (cols, rows) = guard.0.current_size();
    if cols < 2 && rows < 2 {
        return Ok(());
    }
    let (nudge_cols, nudge_rows) = if rows > 2 {
        (cols, rows - 1)
    } else if cols > 2 {
        (cols - 1, rows)
    } else {
        (cols + 1, rows)
    };
    let live = guard.0.clone();
    let nudged = tauri::async_runtime::spawn_blocking(move || {
        live.master
            .lock()
            .map_err(|e| e.to_string())?
            .as_ref()
            .ok_or_else(|| "终端已退出".to_string())?
            .resize(PtySize {
                cols: nudge_cols,
                rows: nudge_rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
        live.mark_resize();
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| e.to_string())?;
    if nudged.is_err() {
        return Ok(());
    }
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    // 期间发生过真实 resize 或进程已退出，就不要用旧尺寸覆盖回去。
    if guard.0.is_closed() || guard.0.current_size() != (cols, rows) {
        return Ok(());
    }
    let live = guard.0.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        live.master
            .lock()
            .map_err(|e| e.to_string())?
            .as_ref()
            .ok_or_else(|| "终端已退出".to_string())?
            .resize(PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
        live.mark_resize();
        Ok::<(), String>(())
    })
    .await;
    Ok(())
}

/// 无论中途成功、失败还是提前返回，都释放 `redrawing` 标记。
struct RedrawGuard(Arc<Session>);

impl Drop for RedrawGuard {
    fn drop(&mut self) {
        self.0.redrawing.store(false, Ordering::Release);
    }
}

#[tauri::command]
pub async fn terminal_close(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
) -> Result<(), String> {
    require_main(&webview)?;
    let manager = manager.inner().clone();
    tauri::async_runtime::spawn_blocking(move || manager.close(&id))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn terminal_runtime_snapshot(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    check_shell_children: Option<Vec<String>>,
) -> Result<Vec<TerminalSessionRuntimeInfo>, String> {
    require_main(&webview)?;
    let manager = manager.inner().clone();
    let check_set: HashSet<String> = check_shell_children.unwrap_or_default().into_iter().collect();
    tauri::async_runtime::spawn_blocking(move || manager.runtime_snapshot(&check_set))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_agy_terminal_prompts(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Vec<AgyUserPrompt>, String> {
    let thread = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.get(&thread_id).cloned()
    };
    let Some(thread) = thread else {
        return Ok(Vec::new());
    };
    if matches!(
        terminal_cli_kind(&thread),
        Some(TerminalCliKind::Devin | TerminalCliKind::Codex)
    ) {
        return Ok(agy_turns_for_thread_ref(&state.config_dir, &thread)
            .into_iter()
            .map(|t| AgyUserPrompt {
                index: t.index,
                text: t.prompt,
                timestamp: t.prompt_timestamp,
            })
            .collect());
    }
    let Some((dir, cid)) = agy_history_path(&state.config_dir, &thread)? else {
        return Ok(Vec::new());
    };
    Ok(read_agy_user_prompts(&dir.join("history.jsonl"), &cid))
}

#[tauri::command]
pub fn get_agy_terminal_turns(
    state: State<'_, AppState>,
    manager: State<'_, TerminalManager>,
    thread_id: String,
) -> Result<Vec<AgyTurn>, String> {
    let mut turns = agy_turns_for_thread(&state, &thread_id);
    reconcile_agy_turns_with_live_task_count(&mut turns, manager.thread_task_count(&thread_id));
    Ok(turns)
}

#[tauri::command]
pub fn get_terminal_cli_phase(
    manager: State<'_, TerminalManager>,
    thread_id: String,
    session_id: Option<String>,
) -> Option<String> {
    let phase = if let Some(id) = session_id {
        manager.agy_states.lock().unwrap_or_else(|e| e.into_inner()).get(&id)
            .filter(|s| s.thread_id == thread_id).map(|s| s.phase)
    } else {
        manager.thread_phase(&thread_id)
    };
    phase.map(|p| p.as_str().to_string())
}

#[tauri::command]
pub fn get_terminal_cli_state(
    manager: State<'_, TerminalManager>,
    thread_id: String,
    session_id: Option<String>,
) -> Option<TerminalCliRuntimeState> {
    let states = manager.agy_states.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(id) = session_id {
        let s = states.get(&id).filter(|s| s.thread_id == thread_id)?;
        return Some(TerminalCliRuntimeState {
            phase: Some(s.phase.as_str().to_string()),
            task_count: s.task_count,
            subagent_count: s.subagent_count,
            coordinator_busy: s.coordinator_busy,
            has_swarm: s.has_swarm,
            model_label: s.model_label.clone(),
            turn_cancelled: s.turn_cancelled && s.phase == AgyAgentPhase::Idle,
        });
    }
    let matching: Vec<&AgySessionState> = states
        .values()
        .filter(|s| s.thread_id == thread_id)
        .collect();
    if matching.is_empty() {
        return None;
    }
    let phase = matching
        .iter()
        .map(|s| s.phase)
        .reduce(AgyAgentPhase::max_phase)
        .map(|p| p.as_str().to_string());
    let mut saw_task = false;
    let mut task_total = 0u64;
    let mut saw_sub = false;
    let mut sub_total = 0u64;
    let mut coordinator_busy = false;
    let mut has_swarm = false;
    let mut model_label = None;
    let mut any_turn_cancelled = false;
    for s in matching {
        if let Some(c) = s.task_count {
            saw_task = true;
            task_total = task_total.saturating_add(c);
        }
        if let Some(c) = s.subagent_count {
            saw_sub = true;
            sub_total = sub_total.saturating_add(c);
        }
        coordinator_busy |= s.coordinator_busy;
        has_swarm |= s.has_swarm;
        any_turn_cancelled |= s.turn_cancelled;
        if model_label.is_none() && s.model_label.is_some() {
            model_label = s.model_label.clone();
        }
    }
    let is_idle = phase.as_deref() == Some("idle");
    Some(TerminalCliRuntimeState {
        phase,
        task_count: saw_task.then_some(task_total),
        subagent_count: saw_sub.then_some(sub_total),
        coordinator_busy,
        has_swarm,
        model_label,
        turn_cancelled: any_turn_cancelled && is_idle,
    })
}

#[tauri::command]
pub fn get_agy_terminal_swarm(
    state: State<'_, AppState>,
    manager: State<'_, TerminalManager>,
    thread_id: String,
) -> Result<Option<AgySwarmState>, String> {
    let thread = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.get(&thread_id).cloned()
    };
    let Some(thread) = thread else {
        return Ok(None);
    };
    if terminal_cli_kind(&thread) != Some(TerminalCliKind::Antigravity) {
        return Ok(None);
    }
    let Some((dir, cid)) = agy_history_path(&state.config_dir, &thread)? else {
        return Ok(None);
    };
    let live_session = manager.has_live_session_for_thread(&thread_id);
    let live_subagent_count = manager.thread_subagent_count(&thread_id);
    Ok(read_agy_swarm_state(&dir, &cid, live_session, live_subagent_count))
}

pub(crate) fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.starts_with(&[0x49, 0x49, 0x2A, 0x00]) || bytes.starts_with(&[0x4D, 0x4D, 0x00, 0x2A]) {
        return Some("image/tiff");
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)]).ok()?;
    let trimmed = head.trim_start_matches('\u{FEFF}').trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<svg")
        && lower
            .as_bytes()
            .get(4)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
    {
        return Some("image/svg+xml");
    }
    if lower.starts_with("<?xml") && lower.contains("<svg") {
        return Some("image/svg+xml");
    }
    None
}

pub(crate) fn ensure_attachment_extension(name: &str, mime_type: &str) -> String {
    let trimmed = name.trim();
    let base = if trimmed.is_empty() {
        "attachment"
    } else {
        trimmed
    };
    let normalized_mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let image_ext: Option<&str> = match normalized_mime.as_str() {
        "image/png" | "image/x-png" => Some("png"),
        "image/jpeg" | "image/jpg" | "image/pjpeg" | "image/jfif" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        "image/tiff" | "image/tif" => Some("tiff"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    };
    if let Some(preferred) = image_ext {
        if let Some(dot) = base.rfind('.') {
            if dot > 0 && dot + 1 < base.len() {
                let ext = base[dot + 1..].to_ascii_lowercase();
                if matches!(
                    ext.as_str(),
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg"
                ) {
                    return base.to_string();
                }
                if matches!(ext.as_str(), "jfif" | "svg+xml" | "heic" | "heif" | "avif" | "ico") {
                    return format!("{}.{preferred}", &base[..dot]);
                }
            }
        }
        return format!("{base}.{preferred}");
    }
    if Path::new(base).extension().is_some() {
        return base.to_string();
    }
    let ext = match normalized_mime.as_str() {
        "application/pdf" => Some("pdf"),
        "text/plain" => Some("txt"),
        "text/markdown" => Some("md"),
        "application/json" => Some("json"),
        _ => None,
    };
    match ext {
        Some(e) => format!("{base}.{e}"),
        None => base.to_string(),
    }
}

pub(crate) fn terminal_cli_kind(thread: &crate::threads::Thread) -> Option<TerminalCliKind> {
    if !thread.terminal_thread {
        return None;
    }
    if thread.terminal_config.as_ref().is_some_and(|cfg| {
        cfg.mode == crate::settings::TerminalMenuMode::Antigravity || cfg.agy_account_id.is_some()
    }) || thread.agy_conversation_id.is_some()
    {
        return Some(TerminalCliKind::Antigravity);
    }
    if thread
        .terminal_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == crate::settings::TerminalMenuMode::Devin)
        || thread.devin_session_id.is_some()
    {
        return Some(TerminalCliKind::Devin);
    }
    if thread.terminal_config.as_ref().is_some_and(|cfg| {
        cfg.mode == crate::settings::TerminalMenuMode::Codex || cfg.codex_account_id.is_some()
    }) || thread.codex_session_id.is_some()
    {
        return Some(TerminalCliKind::Codex);
    }
    None
}

pub(crate) fn is_agy_terminal_thread(thread: &crate::threads::Thread) -> bool {
    terminal_cli_kind(thread) == Some(TerminalCliKind::Antigravity)
}

pub(crate) fn is_cli_terminal_thread(thread: &crate::threads::Thread) -> bool {
    terminal_cli_kind(thread).is_some()
}

pub(crate) fn agy_turns_for_thread_ref(
    config_dir: &Path,
    thread: &crate::threads::Thread,
) -> Vec<AgyTurn> {
    match terminal_cli_kind(thread) {
        Some(TerminalCliKind::Antigravity) => match agy_history_path(config_dir, thread) {
            Ok(Some((dir, cid))) => read_agy_turns(&dir, &cid),
            _ => Vec::new(),
        },
        Some(TerminalCliKind::Codex) => {
            if let Some(live) = codex::live_turns_for_thread(&thread.id) {
                return live;
            }
            let Some(sid) = thread.codex_session_id.as_deref() else {
                return Vec::new();
            };
            let Some(home) = codex::accounts::resolve_codex_home_for_account(
                config_dir,
                thread
                    .terminal_config
                    .as_ref()
                    .and_then(|c| c.codex_account_id.as_deref()),
            ) else {
                return Vec::new();
            };
            codex::rollout::read_codex_turns(&home, sid, thread.codex_rollout_path.as_deref())
        }
        Some(TerminalCliKind::Devin) => {
            let Some(sid) = thread.devin_session_id.as_deref() else {
                return Vec::new();
            };
            let Some(dir) = devin_cli_dir() else {
                return Vec::new();
            };
            read_devin_turns(&dir, sid)
        }
        None => Vec::new(),
    }
}

/// 单次会话搜索内复用的 CLI 轮次读取缓存（按账号目录仅解析一次 history.jsonl，避免重复磁盘扫描）。
#[derive(Default)]
pub(crate) struct CliTurnsSearchCache {
    agy_history: HashMap<PathBuf, HashMap<String, Vec<AgyUserPrompt>>>,
    devin_dir: Option<Option<PathBuf>>,
}

impl CliTurnsSearchCache {
    pub(crate) fn turns_for_thread(
        &mut self,
        config_dir: &Path,
        thread: &crate::threads::Thread,
    ) -> Vec<AgyTurn> {
        match terminal_cli_kind(thread) {
            Some(TerminalCliKind::Antigravity) => match agy_history_path(config_dir, thread) {
                Ok(Some((dir, cid))) => {
                    let turns = read_agy_transcript_turns_inner(
                        &agy_transcript_path(&dir, &cid),
                        false,
                    );
                    let by_conv = self.agy_history.entry(dir.clone()).or_insert_with(|| {
                        read_agy_user_prompts_by_conversation(&dir.join("history.jsonl"))
                    });
                    let history = by_conv
                        .get(&cid.to_ascii_lowercase())
                        .cloned()
                        .unwrap_or_default();
                    merge_agy_transcript_and_history(turns, history)
                }
                _ => Vec::new(),
            },
            Some(TerminalCliKind::Codex) => {
            if let Some(live) = codex::live_turns_for_thread(&thread.id) {
                return live;
            }
            let Some(sid) = thread.codex_session_id.as_deref() else {
                return Vec::new();
            };
            let Some(home) = codex::accounts::resolve_codex_home_for_account(
                config_dir,
                thread
                    .terminal_config
                    .as_ref()
                    .and_then(|c| c.codex_account_id.as_deref()),
            ) else {
                return Vec::new();
            };
            codex::rollout::read_codex_turns(&home, sid, thread.codex_rollout_path.as_deref())
        }
        Some(TerminalCliKind::Devin) => {
                let Some(sid) = thread.devin_session_id.as_deref() else {
                    return Vec::new();
                };
                let dir = self.devin_dir.get_or_insert_with(devin_cli_dir);
                let Some(dir) = dir.as_deref() else {
                    return Vec::new();
                };
                read_devin_turns(dir, sid)
            }
            None => Vec::new(),
        }
    }
}

pub(crate) fn agy_turns_for_thread(state: &AppState, thread_id: &str) -> Vec<AgyTurn> {
    let snapshot = {
        let Ok(store) = state.store.lock() else {
            return Vec::new();
        };
        store.get(thread_id).cloned()
    };
    let Some(thread) = snapshot else {
        return Vec::new();
    };
    agy_turns_for_thread_ref(&state.config_dir, &thread)
}

pub(crate) fn format_terminal_prompt_with_paths(text: &str, paths: &[String]) -> String {
    let trimmed = text.replace("\r\n", "\n").trim().to_string();
    let mut unique_paths = Vec::new();
    for raw in paths {
        let path = raw.trim();
        if !path.is_empty() && !unique_paths.iter().any(|existing| existing == path) {
            unique_paths.push(path.to_string());
        }
    }
    if unique_paths.is_empty() {
        return trimmed;
    }
    let lines: Vec<String> = unique_paths
        .into_iter()
        .map(|p| {
            if p.chars().any(char::is_whitespace) {
                format!("- \"{p}\"")
            } else {
                format!("- {p}")
            }
        })
        .collect();
    if trimmed.is_empty() {
        format!("请查看以下附件文件：\n{}", lines.join("\n"))
    } else {
        format!("{trimmed}\n\n附件文件：\n{}", lines.join("\n"))
    }
}

pub(crate) fn save_remote_terminal_attachments(
    attachments: Vec<crate::threads::PromptImage>,
) -> Result<Vec<String>, String> {
    use base64::Engine as _;
    let mut paths = Vec::with_capacity(attachments.len());
    for mut img in attachments {
        // Starlink/远端附件携带 data 时优先按字节落盘，避免与目标机同名本机 uri 意外冲突。
        if let Some(data) = img.data.as_deref().filter(|d| !d.is_empty()) {
            let mime_lower = img
                .mime_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let needs_sniff = mime_lower.is_empty()
                || matches!(
                    mime_lower.as_str(),
                    "application/octet-stream" | "binary/octet-stream" | "image/*"
                );
            if needs_sniff {
                if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                    if let Some(sniffed) = sniff_image_mime(&decoded) {
                        img.mime_type = sniffed.to_string();
                    }
                }
            }
            img.name = ensure_attachment_extension(&img.name, &img.mime_type);
            let saved = crate::threads::save_attachment_to_temp(&img)
                .ok_or_else(|| format!("保存附件「{}」到临时文件失败", img.name))?;
            paths.push(saved);
            continue;
        }
        if let Some(uri) = img.uri.as_deref() {
            if let Some(local) = crate::threads::file_uri_to_local_path(uri) {
                if Path::new(&local).exists() {
                    paths.push(local);
                    continue;
                }
            }
        }
    }
    Ok(paths)
}

pub(crate) const DEFAULT_AGY_IMAGE_ONLY_PROMPT: &str = "请查看图片";

/// 判断本地文件路径的扩展名是否属于反重力 CLI (`agy`) 原生支持的图片媒体格式。
pub(crate) fn is_agy_native_image_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | '\x1b')) {
        return false;
    }
    let Some(ext) = Path::new(trimmed).extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg"
    )
}

/// 将落盘后的附件路径按是否为反重力 CLI 原生图片拆分为 `(native_image_paths, fallback_paths)`（保序去重）。
pub(crate) fn partition_agy_attachment_paths(paths: &[String]) -> (Vec<String>, Vec<String>) {
    let mut native = Vec::new();
    let mut fallback = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        if is_agy_native_image_path(trimmed) {
            native.push(trimmed.to_string());
        } else {
            fallback.push(trimmed.to_string());
        }
    }
    (native, fallback)
}

/// 在原生图片粘贴完成后拼装最终写入 `agy` 输入框的文本：
/// - 若存在回退路径或非图片附件，走 `format_terminal_prompt_with_paths`；
/// - 若用户仅发送图片且已成功原生粘贴、且本次会回车提交，补最小占位文案 `请查看图片`
///   （实测 `agy 1.5.24` 在输入框文本为空时按 Enter 不会提交已挂载的图片）。
pub(crate) fn format_agy_prompt_after_image_paste(
    text: &str,
    pasted_image_count: usize,
    fallback_paths: &[String],
    submit: bool,
) -> String {
    if !fallback_paths.is_empty() {
        return format_terminal_prompt_with_paths(text, fallback_paths);
    }
    let trimmed = text.replace("\r\n", "\n").trim().to_string();
    if !trimmed.is_empty() {
        return trimmed;
    }
    if pasted_image_count > 0 && submit {
        return DEFAULT_AGY_IMAGE_ONLY_PROMPT.to_string();
    }
    String::new()
}

fn build_bracketed_paste_path_frame(path: &str) -> Option<Vec<u8>> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | '\x1b')) {
        return None;
    }
    let mut frame = Vec::with_capacity(trimmed.len() + 12);
    frame.extend_from_slice(b"\x1b[200~");
    frame.extend_from_slice(trimmed.as_bytes());
    frame.extend_from_slice(b"\x1b[201~");
    Some(frame)
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalAgyImagePasteResult {
    pub pasted_paths: Vec<String>,
    pub fallback_paths: Vec<String>,
}

fn paste_agy_images_to_session(
    session: Arc<Session>,
    paths: Vec<String>,
) -> TerminalAgyImagePasteResult {
    if paths.is_empty() {
        return TerminalAgyImagePasteResult::default();
    }
    if !matches!(
        session.cli_kind,
        Some(TerminalCliKind::Antigravity | TerminalCliKind::Codex)
    ) || session.is_closed()
    {
        return TerminalAgyImagePasteResult {
            pasted_paths: Vec::new(),
            fallback_paths: paths,
        };
    }

    let mut eligible = Vec::new();
    let mut ineligible = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() || !seen.insert(trimmed.clone()) {
            continue;
        }
        if is_agy_native_image_path(&trimmed) && Path::new(&trimmed).is_file() {
            eligible.push(trimmed);
        } else {
            ineligible.push(trimmed);
        }
    }
    if eligible.is_empty() {
        return TerminalAgyImagePasteResult {
            pasted_paths: Vec::new(),
            fallback_paths: ineligible,
        };
    }

    // Codex 在 Windows 下同样通过 bracketed paste 识别本地图片路径，不污染系统剪贴板。
    #[cfg(windows)]
    if !session.is_codex() {
        let res = crate::clipboard::paste_files_via_hdrop(&eligible, || {
            session.write_bytes(&[0x16])
        });
        let mut fallback_paths = ineligible;
        fallback_paths.extend(res.fallback_paths);
        return TerminalAgyImagePasteResult {
            pasted_paths: res.pasted_paths,
            fallback_paths,
        };
    }

    let (pasted_paths, mut failed_paths) = {
        let mut pasted = Vec::with_capacity(eligible.len());
        let mut failed = Vec::new();
        for (idx, path) in eligible.iter().enumerate() {
            let Some(frame) = build_bracketed_paste_path_frame(path) else {
                failed.push(path.clone());
                continue;
            };
            if session.write_bytes(&frame).is_err() {
                failed.extend(eligible[idx..].iter().cloned());
                break;
            }
            pasted.push(path.clone());
            let pause_ms = if idx + 1 < eligible.len() { 120 } else { 150 };
            std::thread::sleep(std::time::Duration::from_millis(pause_ms));
        }
        (pasted, failed)
    };

    let mut fallback_paths = ineligible;
    fallback_paths.append(&mut failed_paths);
    TerminalAgyImagePasteResult {
        pasted_paths,
        fallback_paths,
    }
}

pub(crate) async fn paste_pty_images(
    session: Arc<Session>,
    paths: Vec<String>,
) -> TerminalAgyImagePasteResult {
    if paths.is_empty() {
        return TerminalAgyImagePasteResult::default();
    }
    let fallback_on_panic = paths.clone();
    let target = session.clone();
    let result = tauri::async_runtime::spawn_blocking(move || paste_agy_images_to_session(target, paths))
        .await
        .unwrap_or(TerminalAgyImagePasteResult {
            pasted_paths: Vec::new(),
            fallback_paths: fallback_on_panic,
        });
    session.input_images.lock().unwrap_or_else(|e| e.into_inner()).pending = result.pasted_paths.clone();
    result
}

#[tauri::command]
pub async fn terminal_paste_agy_images(
    webview: Webview,
    manager: State<'_, TerminalManager>,
    id: String,
    paths: Vec<String>,
) -> Result<TerminalAgyImagePasteResult, String> {
    require_main(&webview)?;
    if paths.is_empty() {
        return Ok(TerminalAgyImagePasteResult::default());
    }
    let session = manager.get(&id)?;
    Ok(paste_pty_images(session, paths).await)
}

#[tauri::command]
pub fn save_terminal_attachments(
    webview: Webview,
    attachments: Vec<crate::threads::PromptImage>,
) -> Result<Vec<String>, String> {
    require_main(&webview)?;
    save_remote_terminal_attachments(attachments)
}

const HANDOFF_DIR_NAME: &str = "terminal-agy-handoffs";

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AgyTerminalHandoffResult {
    pub thread: crate::threads::Thread,
    pub handoff_path: String,
    pub prompt: String,
    pub turn_count: usize,
    pub artifact_count: usize,
}

fn sanitize_handoff_text(
    input: &str,
    config_dir: &Path,
    source_account_id: Option<&str>,
) -> String {
    let mut out = crate::antigravity::core::process::redact_stderr(input);
    let mut sensitive_prefixes: Vec<String> = Vec::new();
    if let Some(account_id) = source_account_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(home) = terminal_account_home(config_dir, account_id) {
            sensitive_prefixes.push(home.to_string_lossy().into_owned());
            if let Ok(canon) = dunce::canonicalize(&home) {
                sensitive_prefixes.push(canon.to_string_lossy().into_owned());
            }
        }
        sensitive_prefixes.push(format!("terminal-agy-profiles/{account_id}"));
        sensitive_prefixes.push(format!("terminal-agy-profiles\\{account_id}"));
    }
    let mut expanded: Vec<String> = Vec::new();
    for p in sensitive_prefixes {
        let forward = p.replace('\\', "/");
        let backward = p.replace('/', "\\");
        for candidate in [p, forward, backward] {
            if !candidate.is_empty() && !expanded.iter().any(|e| e == &candidate) {
                expanded.push(candidate);
            }
        }
    }
    // 先替换更长的绝对路径，再替换相对路径片段，避免残留前缀。
    expanded.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for prefix in expanded {
        if out.contains(&prefix) {
            out = out.replace(&prefix, "<previous-account-profile>");
        }
    }
    out
}

fn collect_agy_brain_artifacts(cli_dir: &Path, conv_id: &str) -> Vec<(String, String)> {
    let brain_dir = cli_dir.join("brain").join(conv_id);
    let Ok(entries) = std::fs::read_dir(&brain_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.contains(".resolved") {
            continue;
        }
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_md {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((mtime, name, path));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut artifacts = Vec::new();
    for (_, name, path) in candidates {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        if !text.is_empty() {
            artifacts.push((name, text));
        }
    }
    artifacts
}

fn read_git_status_summary(cwd: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(cwd)
        .args(["status", "--short", "--branch"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\n"))
}

fn format_agy_turn_response_text(turn: &AgyTurn) -> Option<String> {
    if !turn.responses.is_empty() {
        let joined = turn
            .responses
            .iter()
            .map(|r| r.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    turn.response
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn format_agy_turn_asks(turn: &AgyTurn) -> Option<String> {
    if turn.asks.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    for ask in &turn.asks {
        for q in &ask.questions {
            let answer = if q.skipped {
                "（已跳过）".to_string()
            } else if !q.answers.is_empty() {
                q.answers.join("、")
            } else if let Some(raw) = ask.raw_answer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                raw.to_string()
            } else {
                match ask.status {
                    AgyAskStatus::Pending => "（等待用户确认）".to_string(),
                    AgyAskStatus::Cancelled => "（已取消）".to_string(),
                    AgyAskStatus::Answered => "（已回答）".to_string(),
                }
            };
            lines.push(format!("- 问：{} -> 答：{}", q.question.trim(), answer));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn render_agy_handoff_markdown(
    source_title: &str,
    cwd: &str,
    turns: &[AgyTurn],
    artifacts: &[(String, String)],
    git_status: Option<&str>,
    extra_note: Option<&str>,
    config_dir: &Path,
    source_account_id: Option<&str>,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z").to_string();
    let title = if source_title.trim().is_empty() {
        "Antigravity 终端会话"
    } else {
        source_title.trim()
    };

    sections.push(format!(
        "# Antigravity 终端会话交接文档\n\n\
         - **原会话标题**：{title}\n\
         - **工作目录**：`{cwd}`\n\
         - **交接时间**：{now}\n\
         - **已记录对话轮数**：{}\n\n\
         > 你正在接替上一账号继续处理本工作区的任务。请以当前磁盘上的最新代码与文件为准，接着未完成的步骤推进，已完成的内容无需重复。",
        turns.len()
    ));

    if let Some(note) = extra_note.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("## 用户附加交接说明\n\n{note}"));
    }

    if let Some(status) = git_status.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("## 当前工作区 Git 状态\n\n```text\n{status}\n```"));
    }

    if !artifacts.is_empty() {
        let mut block = String::from("## 原会话文档产物");
        for (name, content) in artifacts {
            let body = content.trim();
            block.push_str(&format!("\n\n### {name}\n\n{body}"));
        }
        sections.push(block);
    }

    if turns.is_empty() {
        sections.push(
            "## 历史对话记录\n\n原会话尚无已落盘的对话记录，请结合当前工作区代码状态直接开始。"
                .to_string(),
        );
    } else {
        let total = turns.len();
        let mut history_block = String::from("## 历史对话记录");
        for (idx, turn) in turns.iter().enumerate() {
            let mut item = format!(
                "### 第 {} 轮\n\n**用户：**\n{}",
                idx + 1,
                turn.prompt.trim()
            );
            if let Some(asks) = format_agy_turn_asks(turn) {
                item.push_str(&format!("\n\n**交互确认：**\n{asks}"));
            }
            if let Some(resp) = format_agy_turn_response_text(turn) {
                item.push_str(&format!("\n\n**助手：**\n{}", resp.trim()));
            } else if idx + 1 == total {
                item.push_str(
                    "\n\n**助手：**\n（上一账号在本轮尚未完成回复或已中断，请直接接着本轮需求继续完成。）",
                );
            }
            history_block.push_str("\n\n");
            history_block.push_str(&item);
        }
        sections.push(history_block);
    }

    let raw = sections.join("\n\n");
    sanitize_handoff_text(&raw, config_dir, source_account_id)
}

fn handoff_thread_title(source_title: &str) -> String {
    let trimmed = source_title.trim();
    if trimmed.is_empty() {
        return "Antigravity · 接力".to_string();
    }
    if trimmed.ends_with(" · 接力") || trimmed.ends_with("· 接力") {
        trimmed.to_string()
    } else {
        format!("{trimmed} · 接力")
    }
}

fn sanitize_single_line_note(note: &str) -> String {
    note.chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_agy_handoff_prompt(
    handoff_path: &Path,
    extra_note: Option<&str>,
    has_turns: bool,
) -> String {
    let path_str = handoff_path.to_string_lossy();
    let quoted_path = if path_str.chars().any(char::is_whitespace) {
        format!("\"{path_str}\"")
    } else {
        path_str.into_owned()
    };
    let mut prompt = if has_turns {
        format!(
            "请先阅读交接文档 {quoted_path} 了解此前会话的上下文、已完成工作与未完成事项，再结合当前工作区最新代码状态直接接着继续推进；已完成的工作无需重复。"
        )
    } else {
        format!(
            "请先阅读交接文档 {quoted_path} 了解当前工作区状态，然后协助继续处理当前任务。"
        )
    };
    if let Some(note) = extra_note.map(sanitize_single_line_note).filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\n补充要求：{note}"));
    }
    prompt
}

fn write_handoff_markdown_file(
    config_dir: &Path,
    thread_id: &str,
    content: &str,
) -> Result<PathBuf, String> {
    let dir = config_dir.join(HANDOFF_DIR_NAME);
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.create(&dir)
        .map_err(|e| format!("创建交接文档目录失败：{e}"))?;
    let path = dir.join(format!("{thread_id}.md"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("创建交接文档失败：{e}"))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("写入交接文档失败：{e}"))?;
    Ok(path)
}

fn build_handoff_terminal_config(
    source_cfg: Option<&crate::threads::TerminalSessionConfig>,
    target_account_id: String,
) -> crate::threads::TerminalSessionConfig {
    match source_cfg {
        Some(cfg) if cfg.mode == crate::settings::TerminalMenuMode::Command => {
            crate::threads::TerminalSessionConfig {
                menu_item_id: cfg.menu_item_id.clone(),
                mode: crate::settings::TerminalMenuMode::Command,
                bypass_permissions: cfg.bypass_permissions,
                model: String::new(),
                agy_account_id: Some(target_account_id),
                codex_account_id: None,
                unlock_region: cfg.unlock_region,
                init_command: cfg.init_command.clone(),
                shell: cfg.shell.clone(),
                args: cfg.args.clone(),
            }
        }
        Some(cfg) => crate::threads::TerminalSessionConfig {
            menu_item_id: cfg.menu_item_id.clone(),
            mode: crate::settings::TerminalMenuMode::Antigravity,
            bypass_permissions: cfg.bypass_permissions,
            model: cfg.model.trim().to_string(),
            agy_account_id: Some(target_account_id),
            codex_account_id: None,
            unlock_region: cfg.unlock_region,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
        None => crate::threads::TerminalSessionConfig {
            menu_item_id: None,
            mode: crate::settings::TerminalMenuMode::Antigravity,
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: Some(target_account_id),
            codex_account_id: None,
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
    }
}

#[tauri::command]
pub async fn handoff_agy_terminal_thread(
    app: AppHandle,
    webview: Webview,
    state: State<'_, AppState>,
    source_thread_id: String,
    target_account_id: String,
    extra_note: Option<String>,
) -> Result<AgyTerminalHandoffResult, String> {
    require_main(&webview)?;
    let target_account_id = target_account_id.trim().to_string();
    uuid::Uuid::parse_str(&target_account_id).map_err(|_| "无效的目标反重力账号标识")?;

    let source = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store
            .get(&source_thread_id)
            .cloned()
            .ok_or("源终端会话不存在")?
    };
    if !is_agy_terminal_thread(&source) {
        return Err("仅支持从 Antigravity 终端会话发起换号接力".into());
    }
    if !Path::new(&source.cwd).is_dir() {
        return Err(format!("原会话工作目录不存在：{}", source.cwd));
    }
    let source_account_id = source
        .terminal_config
        .as_ref()
        .and_then(|cfg| cfg.agy_account_id.clone());
    if source_account_id.as_deref() == Some(target_account_id.as_str()) {
        return Err("目标账号与当前会话账号相同，请选择其他账号".into());
    }

    let mut new_thread = crate::threads::Thread::new(
        source.cwd.clone(),
        crate::threads::AgentKind::Lyra,
        None,
        None,
        None,
        false,
    );
    new_thread.terminal_thread = true;
    new_thread.title = handoff_thread_title(&source.title);
    new_thread.title_locked = true;
    new_thread.terminal_config = Some(build_handoff_terminal_config(
        source.terminal_config.as_ref(),
        target_account_id.clone(),
    ));
    new_thread.worktree = source.worktree.clone().or_else(|| {
        let worktrees = state.worktrees.lock().ok()?;
        worktrees
            .worktrees
            .iter()
            .find(|w| w.path == source.cwd)
            .map(|wt| crate::threads::Worktree {
                repo: wt.repo.clone(),
                path: wt.path.clone(),
                branch: wt.branch.clone(),
            })
    });

    let antigravity = state.antigravity.clone();
    let config_dir = state.config_dir.clone();
    let new_thread_id = new_thread.id.clone();
    let extra_note_clone = extra_note.clone();
    let target_for_prepare = target_account_id.clone();
    let (handoff_path, turn_count, artifact_count) = tauri::async_runtime::spawn_blocking(move || {
        // 先验证并准备目标账号的独立目录与凭据，确保新会话可直接启动。
        antigravity.prepare_terminal_account_home(&target_for_prepare)?;

        let turns = agy_turns_for_thread_ref(&config_dir, &source);
        let artifacts = match agy_history_path(&config_dir, &source) {
            Ok(Some((cli_dir, cid))) => collect_agy_brain_artifacts(&cli_dir, &cid),
            _ => Vec::new(),
        };
        let git_status = read_git_status_summary(Path::new(&source.cwd));
        let markdown = render_agy_handoff_markdown(
            &source.title,
            &source.cwd,
            &turns,
            &artifacts,
            git_status.as_deref(),
            extra_note_clone.as_deref(),
            &config_dir,
            source_account_id.as_deref(),
        );
        let path = write_handoff_markdown_file(&config_dir, &new_thread_id, &markdown)?;
        Ok::<_, String>((path, turns.len(), artifacts.len()))
    })
    .await
    .map_err(|e| e.to_string())??;

    let prompt = build_agy_handoff_prompt(&handoff_path, extra_note.as_deref(), turn_count > 0);
    let project_dir = new_thread
        .worktree
        .as_ref()
        .map(|wt| wt.repo.clone())
        .unwrap_or_else(|| new_thread.cwd.clone());
    {
        let mut store = state.store.lock().map_err(|e| e.to_string())?;
        store.threads.push(new_thread.clone());
        store.save();
    }
    if !project_dir.contains(crate::SCRATCH_MARK) {
        state.projects.lock().unwrap().touch(&project_dir);
        state.relay.publish_folders();
    }
    let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));

    Ok(AgyTerminalHandoffResult {
        thread: new_thread,
        handoff_path: handoff_path.to_string_lossy().into_owned(),
        prompt,
        turn_count,
        artifact_count,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dimensions_and_arguments() {
        assert!(size(80, 24).is_ok());
        assert!(size(0, 24).is_err());
        assert!(size(80, 0).is_err());
        assert!(size(1001, 24).is_err());
        let dir = tempfile::tempdir().unwrap();
        let command = shell_command(
            "custom shell",
            &["a b".into(), "x;echo unsafe".into()],
            dir.path(),
        )
        .unwrap();
        let args: Vec<_> = command
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["custom shell", "a b", "x;echo unsafe"]);
        assert!(shell_command("bad\0shell", &[], dir.path()).is_err());
        assert!(shell_command("sh", &[], &dir.path().join("missing")).is_err());

        let default_args = vec!["-NoLogo".into()];
        assert_eq!(
            resolve_shell_and_args("pwsh.exe", &default_args, None),
            ("pwsh.exe".into(), default_args.clone())
        );
        let custom_cmd_only = crate::threads::TerminalSessionConfig {
            init_command: "claude".into(),
            shell: "".into(),
            args: vec![],
            ..Default::default()
        };
        assert_eq!(
            resolve_shell_and_args("pwsh.exe", &default_args, Some(&custom_cmd_only)),
            ("pwsh.exe".into(), default_args.clone())
        );
        let custom_args_only = crate::threads::TerminalSessionConfig {
            init_command: "".into(),
            shell: "".into(),
            args: vec!["-l".into()],
            ..Default::default()
        };
        assert_eq!(
            resolve_shell_and_args("pwsh.exe", &default_args, Some(&custom_args_only)),
            ("pwsh.exe".into(), vec!["-l".into()])
        );
        let custom_shell = crate::threads::TerminalSessionConfig {
            init_command: "dir".into(),
            shell: " cmd.exe ".into(),
            args: vec![],
            ..Default::default()
        };
        assert_eq!(
            resolve_shell_and_args("pwsh.exe", &default_args, Some(&custom_shell)),
            ("cmd.exe".into(), vec![])
        );
    }

    #[test]
    fn agy_command_rewriting_and_metadata_parsing() {
        assert_eq!(shell_env_ref("cmd.exe", AGY_LOG_ENV_VAR), "%NOVA_AGY_LOG_FILE%");
        assert_eq!(shell_env_ref("pwsh.exe", AGY_LOG_ENV_VAR), "$env:NOVA_AGY_LOG_FILE");
        assert_eq!(shell_env_ref("/bin/zsh", AGY_LOG_ENV_VAR), "$NOVA_AGY_LOG_FILE");

        assert_eq!(
            rewrite_agy_init_command(
                "agy",
                "agy",
                "%NOVA_AGY_LOG_FILE%",
                Some("%NOVA_AGY_SETTINGS_FILE%"),
                None,
                None
            )
            .as_deref(),
            Some("agy --log-file \"%NOVA_AGY_LOG_FILE%\" --settings \"%NOVA_AGY_SETTINGS_FILE%\"")
        );
        // Use the test host's path separator when checking executable recognition.
        let agy_exe = if cfg!(windows) { r"C:\Tools\agy.exe" } else { "/opt/tools/agy" };
        assert_eq!(
            rewrite_agy_init_command(
                &format!("  & \"{agy_exe}\" --model pro\n"),
                "agy",
                "$env:NOVA_AGY_LOG_FILE",
                Some("$env:NOVA_AGY_SETTINGS_FILE"),
                Some("11111111-1111-4111-8111-111111111111"),
                None
            )
            .as_deref(),
            Some(format!("  & \"{agy_exe}\" --resume 11111111-1111-4111-8111-111111111111 --log-file \"$env:NOVA_AGY_LOG_FILE\" --settings \"$env:NOVA_AGY_SETTINGS_FILE\" --model pro\n").as_str())
        );
        // Existing resume / continue / log-file / settings flags are respected.
        assert_eq!(
            rewrite_agy_init_command(
                "agy -c --log-file custom.log --settings custom.json",
                "agy",
                "$NOVA_AGY_LOG_FILE",
                Some("$NOVA_AGY_SETTINGS_FILE"),
                Some("11111111-1111-4111-8111-111111111111"),
                None
            )
            .as_deref(),
            Some("agy -c --log-file custom.log --settings custom.json")
        );
        // Non-interactive subcommands and print mode are skipped.
        assert_eq!(rewrite_agy_init_command("agy models", "agy", "%NOVA_AGY_LOG_FILE%", Some("%NOVA_AGY_SETTINGS_FILE%"), None, None), None);
        assert_eq!(rewrite_agy_init_command("agy -p hello", "agy", "%NOVA_AGY_LOG_FILE%", Some("%NOVA_AGY_SETTINGS_FILE%"), None, None), None);
        assert_eq!(rewrite_agy_init_command("claude", "agy", "%NOVA_AGY_LOG_FILE%", Some("%NOVA_AGY_SETTINGS_FILE%"), None, None), None);

        // 带路径的 agy 改用补丁副本；裸 agy 保留原名，靠 PATH 前置遮蔽。
        assert_eq!(
            rewrite_agy_init_command(
                &format!("  & \"{agy_exe}\" --model pro"),
                "agy",
                "$env:NOVA_AGY_LOG_FILE",
                None,
                None,
                Some("C:\\cache\\agy-unlocked\\agy.exe")
            )
            .as_deref(),
            Some("  & \"C:\\cache\\agy-unlocked\\agy.exe\" --log-file \"$env:NOVA_AGY_LOG_FILE\" --model pro")
        );
        assert_eq!(
            rewrite_agy_init_command(
                "agy --model pro",
                "agy",
                "%NOVA_AGY_LOG_FILE%",
                None,
                None,
                Some("C:\\cache\\agy-unlocked\\agy.exe")
            )
            .as_deref(),
            Some("agy --log-file \"%NOVA_AGY_LOG_FILE%\" --model pro")
        );

        let log = "\
I1125 09:55:35.508 server.go:1269] Created conversation 00000000-0000-4000-8000-000000000001\n\
I1125 09:55:54.417 server.go:1883] Sending user message to conversation ad422cca-2fa4-445d-ad92-86f3c81768e1 (items=1)\n\
I1125 09:59:00.196 manager.go:1190] Full redraw completed (RerenderAll) for conversation f26dd82c-b1a5-4bb0-9d1f-5e655ebda1fa (epoch 1)\n";
        assert_eq!(
            extract_agy_conversation_ids(log),
            vec![
                "ad422cca-2fa4-445d-ad92-86f3c81768e1".to_string(),
                "f26dd82c-b1a5-4bb0-9d1f-5e655ebda1fa".to_string(),
            ]
        );

        assert_eq!(
            read_agy_annotation_title("title:\"自定义终端会话菜单调整\"  plan_execute:true").as_deref(),
            Some("自定义终端会话菜单调整")
        );
        assert_eq!(
            read_agy_annotation_title("title:\"Fix \\\"bug\\\" \\344\\270\\255\\346\\226\\207\"").as_deref(),
            Some("Fix \"bug\" 中文")
        );

        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.jsonl");
        std::fs::write(
            &history,
            concat!(
                "{\"display\":\"/model\",\"conversationId\":\"c1\"}\n",
                "{\"display\":\"  帮我排查一下   这个很长很长很长很长很长很长很长的问题  \",\"conversationId\":\"c1\"}\n",
                "{\"display\":\"第二条消息\",\"conversationId\":\"c1\"}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            read_agy_first_prompt(&history, "c1").as_deref(),
            Some("帮我排查一下 这个很长很长很长很长很长很长很长的问题")
        );
        assert_eq!(read_agy_first_prompt(&history, "missing"), None);
    }

    #[test]
    fn read_agy_user_prompts_filters_conversation_and_slash_commands() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.jsonl");
        std::fs::write(
            &history,
            concat!(
                "not-json\n",
                "{\"display\":\"/usage\",\"timestamp\":100,\"conversationId\":\"C1\",\"type\":\"slash_command\"}\n",
                "{\"display\":\"/thinking\",\"timestamp\":101,\"conversationId\":\"c1\"}\n",
                "{\"display\":\"   \",\"timestamp\":102,\"conversationId\":\"c1\"}\n",
                "{\"display\":\"第一条消息\\n带换行\",\"timestamp\":103,\"conversationId\":\"C1\"}\n",
                "{\"display\":\"其他会话消息\",\"timestamp\":104,\"conversationId\":\"c2\"}\n",
                "{\"display\":\"  第二条消息  \",\"timestamp\":105,\"conversationId\":\"c1\"}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            read_agy_user_prompts(&history, "c1"),
            vec![
                AgyUserPrompt {
                    index: 1,
                    text: "第一条消息\n带换行".to_string(),
                    timestamp: 103,
                },
                AgyUserPrompt {
                    index: 2,
                    text: "第二条消息".to_string(),
                    timestamp: 105,
                },
            ]
        );
        assert!(read_agy_user_prompts(&history, "missing").is_empty());
        assert!(read_agy_user_prompts(&dir.path().join("missing.jsonl"), "c1").is_empty());
    }

    #[test]
    fn read_agy_transcript_turns_extracts_user_inputs_and_final_conclusions() {
        let (plain_prompt, plain_imgs) = parse_agy_user_input_content("  直接文本  ");
        assert_eq!(plain_prompt, "直接文本");
        assert!(plain_imgs.is_empty());

        let raw_with_uploads = concat!(
            "<USER_REQUEST>\n",
            "第一行问题\n",
            "  第二行缩进\n",
            "</USER_REQUEST>\n",
            "<ADDITIONAL_METADATA>\n",
            "The current local time is: 2026-11-26T14:00:00+08:00.\n\n",
            "The user has uploaded 2 image(s):\n",
            "- C:/tmp/a.png\n",
            "- C:/tmp/b.jpg\n",
            "You can embed this image.\n",
            "</ADDITIONAL_METADATA>"
        );
        let (parsed_prompt, parsed_imgs) = parse_agy_user_input_content(raw_with_uploads);
        assert_eq!(parsed_prompt, "第一行问题\n  第二行缩进");
        assert_eq!(parsed_imgs, vec!["C:/tmp/a.png", "C:/tmp/b.jpg"]);

        let dir = tempfile::tempdir().unwrap();
        let conv_id = "11111111-1111-4111-8111-111111111111";
        let logs_dir = dir
            .path()
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript = logs_dir.join("transcript_full.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                "corrupted-line\n",
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-26T06:00:00Z\",\"content\":\"<USER_REQUEST>\\n帮我看下这个问题\\n</USER_REQUEST>\\n<ADDITIONAL_METADATA>\\nThe user has uploaded 1 image(s):\\n- C:/img/1.png\\n</ADDITIONAL_METADATA>\"}\n",
                "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:01Z\",\"model\":\"gemini-4-neon-high\",\"thinking\":\"secret\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
                "{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"created_at\":\"2026-11-26T06:00:02Z\",\"content\":\"tool output\"}\n",
                "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:03Z\",\"model\":\"gemini-4-neon-high\",\"content\":\"阶段播报\"}\n",
                "{\"step_index\":4,\"source\":\"SYSTEM\",\"type\":\"SYSTEM_MESSAGE\",\"created_at\":\"2026-11-26T06:00:04Z\",\"content\":\"sys\"}\n",
                "{\"step_index\":5,\"source\":\"SYSTEM\",\"type\":\"ERROR_MESSAGE\",\"created_at\":\"2026-11-26T06:00:05Z\",\"error\":\"transient\"}\n",
                "{\"step_index\":6,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:06Z\",\"model\":\"gemini-4-neon-high\",\"content\":\"最终结论：已定位原因。\"}\n",
                "{\"step_index\":7,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-26T06:01:00Z\",\"content\":\"<USER_REQUEST>\\n继续修复\\n</USER_REQUEST>\"}\n",
                "{\"step_index\":8,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:01:02Z\",\"model\":\"gemini-4-neon-high\",\"content\":\"中途文本\",\"tool_calls\":[{\"name\":\"edit_file\"}]}\n"
            ),
        )
        .unwrap();

        let turns = read_agy_turns(dir.path(), conv_id);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].index, 1);
        assert_eq!(turns[0].prompt, "帮我看下这个问题");
        assert_eq!(turns[0].images, vec!["C:/img/1.png"]);
        assert_eq!(turns[0].response.as_deref(), Some("最终结论：已定位原因。"));
        assert_eq!(turns[0].responses.len(), 2);
        assert_eq!(turns[0].responses[0].step_index, 3);
        assert_eq!(turns[0].responses[0].text, "阶段播报");
        assert_eq!(turns[0].responses[1].step_index, 6);
        assert_eq!(turns[0].responses[1].text, "最终结论：已定位原因。");
        assert_eq!(turns[0].model.as_deref(), Some("gemini-4-neon-high"));
        assert!(turns[0].prompt_timestamp > 0);
        assert!(turns[0].response_timestamp.unwrap_or(0) >= turns[0].prompt_timestamp);

        assert_eq!(turns[1].index, 2);
        assert_eq!(turns[1].prompt, "继续修复");
        assert!(turns[1].images.is_empty());
        assert_eq!(turns[1].response, None);

        // Falls back to history.jsonl when transcript does not exist yet.
        let conv_hist = "22222222-2222-4222-8222-222222222222";
        std::fs::write(
            dir.path().join("history.jsonl"),
            format!("{{\"display\":\"首条输入\",\"timestamp\":12345,\"conversationId\":\"{conv_hist}\"}}\n"),
        )
        .unwrap();
        let fallback = read_agy_turns(dir.path(), conv_hist);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].prompt, "首条输入");
        assert_eq!(fallback[0].prompt_timestamp, 12345);
        assert_eq!(fallback[0].response, None);

        // History entries older than or already reflected in transcript_full.jsonl (e.g. cancelled
        // or queued prompts) must never be re-appended after newer transcript turns; only strictly
        // newer non-duplicate prompts are merged as pending turns.
        let latest_ts = turns[1].prompt_timestamp;
        let pending_ts = latest_ts + 5_000;
        std::fs::write(
            dir.path().join("history.jsonl"),
            format!(
                concat!(
                    "{{\"display\":\"帮我看下这个问题\",\"timestamp\":{t0},\"conversationId\":\"{cid}\"}}\n",
                    "{{\"display\":\"被取消的中间输入\",\"timestamp\":{t_cancel},\"conversationId\":\"{cid}\"}}\n",
                    "{{\"display\":\"继续修复\",\"timestamp\":{t_dup},\"conversationId\":\"{cid}\"}}\n",
                    "{{\"display\":\"第三条刚发出的消息\",\"timestamp\":{t_new},\"conversationId\":\"{cid}\"}}\n"
                ),
                cid = conv_id,
                t0 = turns[0].prompt_timestamp,
                t_cancel = turns[0].prompt_timestamp + 500,
                t_dup = latest_ts + 400,
                t_new = pending_ts,
            ),
        )
        .unwrap();
        let merged = read_agy_turns(dir.path(), conv_id);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2].index, 3);
        assert_eq!(merged[2].prompt, "第三条刚发出的消息");
        assert_eq!(merged[2].prompt_timestamp, pending_ts);
        assert_eq!(merged[2].response, None);

        assert_eq!(
            ensure_attachment_extension("粘贴的图片", "image/png"),
            "粘贴的图片.png"
        );
        assert_eq!(
            ensure_attachment_extension("shot.jpg", "image/png"),
            "shot.jpg"
        );
    }

    #[test]
    fn read_agy_transcript_turns_extracts_live_process_items_and_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let conv_id = "33333333-3333-4333-8333-333333333333";
        let logs_dir = dir
            .path()
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript = logs_dir.join("transcript_full.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-26T06:00:00Z\",\"content\":\"<USER_REQUEST>\\n检查并运行测试\\n</USER_REQUEST>\"}\n",
                "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:01Z\",\"model\":\"gemini-4-neon-high\",\"thinking\":\"先读主模块\",\"usage\":{\"input_tokens\":1200,\"output_tokens\":350,\"cache_read_tokens\":400},\"tool_calls\":[{\"id\":\"tc-1\",\"name\":\"read_file\",\"arguments\":{\"Path\":\"D:/repo/src/main.rs\",\"StartLine\":10}}]}\n",
                "{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"TOOL_RESULT\",\"created_at\":\"2026-11-26T06:00:02Z\",\"tool_call_id\":\"tc-1\",\"content\":\"fn main() {}\"}\n",
                "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:03Z\",\"model\":\"gemini-4-neon-high\",\"tool_calls\":[{\"id\":\"tc-2\",\"name\":\"run_command\",\"arguments\":{\"CommandLine\":\"cargo test\"}}]}\n"
            ),
        )
        .unwrap();

        let (full_turns, _) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert_eq!(full_turns.len(), 1);
        let t = &full_turns[0];
        assert_eq!(t.input_tokens, Some(1200));
        assert_eq!(t.output_tokens, Some(350));
        assert_eq!(t.cache_read_tokens, Some(400));
        assert!(t.process_items.iter().any(|p| p.item_type == "thought" && p.title.contains("先读主模块")));
        let read_item = t
            .process_items
            .iter()
            .find(|p| p.kind.as_deref() == Some("read"))
            .expect("read tool item");
        assert_eq!(read_item.status.as_deref(), Some("completed"));
        assert_eq!(read_item.locations.len(), 1);
        assert_eq!(read_item.locations[0].path, "D:/repo/src/main.rs");
        assert_eq!(read_item.locations[0].line, Some(10));
        let cmd_item = t
            .process_items
            .iter()
            .find(|p| p.kind.as_deref() == Some("execute"))
            .expect("execute tool item");
        assert_eq!(cmd_item.status.as_deref(), Some("in_progress"));

        // Search/handoff mode (include_aux = false) keeps process_items empty for lightweight indexing.
        let (light_turns, _) = read_agy_transcript_turns_with_signals(&transcript, false);
        assert_eq!(light_turns.len(), 1);
        assert!(light_turns[0].process_items.is_empty());
    }

    #[test]
    fn read_agy_transcript_turns_parses_ask_question_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let conv_id = "33333333-3333-4333-8333-333333333333";
        let logs_dir = dir
            .path()
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript = logs_dir.join("transcript_full.jsonl");

        // 1. Pending ask_question (tool call + WAITING step)
        let pending_lines = [
            serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-27T07:00:00Z",
                "content": "<USER_REQUEST>\n帮我选架构方案\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:00:02Z",
                "content": "需要先确认两个细节：",
                "tool_calls": [{
                    "name": "default_api:ask_question",
                    "args": {
                        "questions": [
                            {
                                "question": "选择语言",
                                "options": ["Rust, Safe", "Go"],
                                "is_multi_select": false
                            },
                            {
                                "question": "需要哪些特性？",
                                "options": ["热更新", "日志, 审计", "单测"],
                                "is_multi_select": true
                            },
                            {
                                "question": "是否需要文档？",
                                "options": ["是", "否"],
                                "is_multi_select": false
                            }
                        ]
                    }
                }]
            }),
            serde_json::json!({
                "step_index": 2,
                "source": "SYSTEM",
                "type": "ASK_QUESTION",
                "status": "WAITING",
                "created_at": "2026-11-27T07:00:02Z",
                "content": "Step is WAITING for user approval"
            }),
        ];
        std::fs::write(
            &transcript,
            pending_lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let pending_turns = read_agy_turns(dir.path(), conv_id);
        assert_eq!(pending_turns.len(), 1);
        assert_eq!(pending_turns[0].asks.len(), 1);
        let ask0 = &pending_turns[0].asks[0];
        assert_eq!(ask0.status, AgyAskStatus::Pending);
        assert_eq!(ask0.preamble.as_deref(), Some("需要先确认两个细节："));
        assert_eq!(ask0.questions.len(), 3);
        assert_eq!(ask0.questions[0].options, vec!["Rust, Safe", "Go"]);
        assert!(!ask0.questions[0].is_multi_select);
        assert!(ask0.questions[1].is_multi_select);

        // 2. Answered ask_question (multi-select with comma option + multiline write-in + User Skipped)
        //    plus a second ask_question that gets canceled, followed by final conclusion and a new turn
        //    that auto-cancels an unclosed pending ask.
        let full_lines = [
            pending_lines[0].clone(),
            pending_lines[1].clone(),
            serde_json::json!({
                "step_index": 2,
                "source": "SYSTEM",
                "type": "ASK_QUESTION",
                "status": "DONE",
                "created_at": "2026-11-27T07:00:20Z",
                "content": "A1: Rust, Safe\nA2: 日志, 审计, 单测, 补充说明第一行\n第二行细节\nA3: User Skipped"
            }),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:00:22Z",
                "tool_calls": [{
                    "name": "ask_question",
                    "args": {
                        "questions": [{
                            "question": "确认继续？",
                            "options": ["继续", "取消"],
                            "isMultiSelect": false
                        }]
                    }
                }]
            }),
            serde_json::json!({
                "step_index": 4,
                "source": "SYSTEM",
                "type": "ASK_QUESTION",
                "status": "CANCELED",
                "created_at": "2026-11-27T07:00:25Z",
                "content": "Step was canceled"
            }),
            serde_json::json!({
                "step_index": 5,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:00:30Z",
                "model": "gemini-4-neon-high",
                "content": "好的，已按 Rust 方案输出。"
            }),
            serde_json::json!({
                "step_index": 6,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-27T07:01:00Z",
                "content": "<USER_REQUEST>\n下一轮提问\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 7,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:01:02Z",
                "tool_calls": [{
                    "name": "default_api:ask_question",
                    "args": "{\"questions\":[{\"question\":\"未关闭问题\",\"options\":[\"A\"],\"is_multi_select\":false}]}"
                }]
            }),
            // Subsequent PLANNER_RESPONSE without ASK_QUESTION closes prior pending ask as Answered,
            // and a subsequent USER_INPUT closes any remaining pending ask as Cancelled.
            serde_json::json!({
                "step_index": 8,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:01:05Z",
                "content": "直接回答了"
            }),
            serde_json::json!({
                "step_index": 9,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-27T07:01:06Z",
                "tool_calls": [{
                    "name": "default_api:ask_question",
                    "args": {
                        "questions": [{
                            "question": "会被下一轮取消的问题",
                            "options": ["X", "Y"],
                            "is_multi_select": false
                        }]
                    }
                }]
            }),
            serde_json::json!({
                "step_index": 10,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-27T07:02:00Z",
                "content": "<USER_REQUEST>\n新指令\n</USER_REQUEST>"
            }),
        ];
        std::fs::write(
            &transcript,
            full_lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let turns = read_agy_turns(dir.path(), conv_id);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].asks.len(), 2);

        let a0 = &turns[0].asks[0];
        assert_eq!(a0.status, AgyAskStatus::Answered);
        assert_eq!(a0.questions[0].answers, vec!["Rust, Safe"]);
        assert!(!a0.questions[0].skipped);
        assert_eq!(
            a0.questions[1].answers,
            vec!["日志, 审计", "单测", "补充说明第一行\n第二行细节"]
        );
        assert!(a0.questions[2].skipped);
        assert!(a0.questions[2].answers.is_empty());

        let a1 = &turns[0].asks[1];
        assert_eq!(a1.status, AgyAskStatus::Cancelled);
        assert_eq!(turns[0].response.as_deref(), Some("好的，已按 Rust 方案输出。"));

        assert_eq!(turns[1].asks.len(), 2);
        assert_eq!(turns[1].asks[0].status, AgyAskStatus::Answered);
        assert_eq!(turns[1].asks[1].status, AgyAskStatus::Cancelled);
        assert!(turns[2].asks.is_empty());

        // 3. Real agy 1.5.18 transcript format: `args.questions` encoded as a JSON string
        //    and answers persisted as a `GENERIC` step with `Created At:` / `Completed At:` headers.
        let real_lines = [
            serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-28T02:20:00Z",
                "content": "<USER_REQUEST>\n接入 MCP\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-28T02:21:00Z",
                "model": "gemini-4-neon-high",
                "content": "先补充一段说明"
            }),
            serde_json::json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-28T02:22:23Z",
                "tool_calls": [{
                    "name": "ask_question",
                    "args": {
                        "questions": "[{\"is_multi_select\":false,\"options\":[\"方案A\",\"方案B\"],\"question\":\"选择方案\"},{\"is_multi_select\":false,\"options\":[\"保留\",\"禁用\"],\"question\":\"浏览器工具\"}]"
                    }
                }]
            }),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-28T02:22:35Z",
                "content": "Created At: 2026-11-28T10:22:35+08:00\nCompleted At: 2026-11-28T10:32:34+08:00\nCreated At: 2026-11-28T10:22:35+08:00\nCompleted At: 2026-11-28T10:32:34+08:00\nA1: 方案A\nA2: 禁用"
            }),
        ];
        std::fs::write(
            &transcript,
            real_lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let real_turns = read_agy_turns(dir.path(), conv_id);
        assert_eq!(real_turns.len(), 1);
        assert_eq!(real_turns[0].responses.len(), 1);
        assert_eq!(real_turns[0].responses[0].text, "先补充一段说明");
        assert_eq!(real_turns[0].asks.len(), 1);
        assert_eq!(real_turns[0].asks[0].status, AgyAskStatus::Answered);
        assert_eq!(real_turns[0].asks[0].questions[0].answers, vec!["方案A"]);
        assert_eq!(real_turns[0].asks[0].questions[1].answers, vec!["禁用"]);
    }

    #[test]
    fn terminal_proxy_env_inherits_windows_proxy_and_respects_overrides() {
        let p = terminal_proxy_env("127.0.0.1:10808", "<local>;10.*;*.internal", None, None, None, None);
        assert_eq!(p["HTTP_PROXY"], "http://127.0.0.1:10808");
        assert_eq!(p["HTTPS_PROXY"], "http://127.0.0.1:10808");
        assert_eq!(p["ALL_PROXY"], "http://127.0.0.1:10808");
        assert_eq!(p["NO_PROXY"], "localhost,127.0.0.1,10.0.0.0/8,*.internal");

        // Respect explicit HTTP_PROXY / HTTPS_PROXY overrides.
        assert!(terminal_proxy_env(
            "127.0.0.1:10808",
            "<local>",
            Some("http://127.0.0.1:7890"),
            None,
            None,
            None,
        )
        .is_empty());

        // Keep existing ALL_PROXY and merge existing NO_PROXY without duplicates or leading commas.
        let merged = terminal_proxy_env(
            "127.0.0.1:10808",
            "<local>",
            None,
            None,
            Some("socks5://127.0.0.1:10809"),
            Some("localhost,example.com"),
        );
        assert!(!merged.contains_key("ALL_PROXY"));
        assert_eq!(merged["NO_PROXY"], "localhost,example.com,127.0.0.1");

        // Dedicated socks= entry maps to ALL_PROXY with socks5:// prefix.
        let socks = terminal_proxy_env("socks=127.0.0.1:1080", "", None, None, None, None);
        assert!(!socks.contains_key("HTTP_PROXY"));
        assert!(!socks.contains_key("HTTPS_PROXY"));
        assert_eq!(socks["ALL_PROXY"], "socks5://127.0.0.1:1080");
        assert!(!socks.contains_key("NO_PROXY"));

        assert!(terminal_proxy_env("", "<local>", None, None, None, None).is_empty());
    }

    #[test]
    fn agy_command_args_builds_bypass_resume_and_log_flags() {
        let log = Path::new("C:\\logs\\session.log");
        let settings = Path::new("C:\\logs\\session.settings.json");
        assert_eq!(
            agy_command_args(true, None, None, log, None),
            vec![
                std::ffi::OsString::from("--dangerously-skip-permissions"),
                std::ffi::OsString::from("--log-file"),
                log.as_os_str().to_os_string(),
            ]
        );
        assert_eq!(
            agy_command_args(false, None, Some("conv-123"), log, Some(settings)),
            vec![
                std::ffi::OsString::from("--resume"),
                std::ffi::OsString::from("conv-123"),
                std::ffi::OsString::from("--log-file"),
                log.as_os_str().to_os_string(),
                std::ffi::OsString::from("--settings"),
                settings.as_os_str().to_os_string(),
            ]
        );
        assert_eq!(
            agy_command_args(true, Some(" gemini-4-neon-high "), Some("conv-123"), log, None),
            vec![
                std::ffi::OsString::from("--dangerously-skip-permissions"),
                std::ffi::OsString::from("--model"),
                std::ffi::OsString::from("gemini-4-neon-high"),
                std::ffi::OsString::from("--resume"),
                std::ffi::OsString::from("conv-123"),
                std::ffi::OsString::from("--log-file"),
                log.as_os_str().to_os_string(),
            ]
        );
        assert_eq!(
            agy_command_args(false, Some("   "), None, log, None),
            vec![
                std::ffi::OsString::from("--log-file"),
                log.as_os_str().to_os_string(),
            ]
        );
    }

    #[test]
    fn parse_agy_state_snapshot_handles_all_phases_and_ignores_startup() {
        assert_eq!(parse_agy_state_snapshot("not json"), None);
        assert_eq!(parse_agy_state_snapshot("[]"), None);

        let startup = parse_agy_state_snapshot(
            r#"{"agent_state":"authenticating","session_id":"","conversation_id":""}"#,
        )
        .unwrap();
        assert_eq!(startup.phase, None);
        assert_eq!(startup.conversation_id, None);
        assert_eq!(startup.title, None);

        let initializing =
            parse_agy_state_snapshot(r#"{"agent_state":"INITIALIZING"}"#).unwrap();
        assert_eq!(initializing.phase, None);

        for (raw, expected) in [
            ("working", AgyAgentPhase::Working),
            ("TOOL_USE", AgyAgentPhase::ToolUse),
            ("reviewing", AgyAgentPhase::Reviewing),
            ("idle", AgyAgentPhase::Idle),
            ("error", AgyAgentPhase::Error),
        ] {
            let parsed =
                parse_agy_state_snapshot(&format!(r#"{{"agent_state":"{raw}"}}"#)).unwrap();
            assert_eq!(parsed.phase, Some(expected));
        }

        let fallback_cid = parse_agy_state_snapshot(
            r#"{"agent_state":"working","session_id":"AD422CCA-2FA4-445D-AD92-86F3C81768E1","conversation_title":"  修复   标题  "}"#,
        )
        .unwrap();
        assert_eq!(fallback_cid.phase, Some(AgyAgentPhase::Working));
        assert_eq!(
            fallback_cid.conversation_id.as_deref(),
            Some("ad422cca-2fa4-445d-ad92-86f3c81768e1")
        );
        assert_eq!(fallback_cid.title.as_deref(), Some("修复 标题"));

        let invalid_cid = parse_agy_state_snapshot(
            r#"{"agent_state":"idle","conversation_id":"not-a-uuid","session_id":"still-invalid","quota":{"gemini-5h":{"remaining_fraction":0.5}}}"#,
        )
        .unwrap();
        assert_eq!(invalid_cid.phase, Some(AgyAgentPhase::Idle));
        assert_eq!(invalid_cid.conversation_id, None);
        assert!(invalid_cid.quota.is_some());
        assert_eq!(invalid_cid.task_count, 0);
        assert_eq!(invalid_cid.pending_input_count, 0);

        let bg_task = parse_agy_state_snapshot(
            r#"{"agent_state":"idle","task_count":1,"pending_input_count":0}"#,
        )
        .unwrap();
        assert_eq!(bg_task.phase, Some(AgyAgentPhase::ToolUse));
        assert_eq!(bg_task.task_count, 1);

        let pending_q = parse_agy_state_snapshot(
            r#"{"agent_state":"idle","task_count":0,"pending_input_count":2}"#,
        )
        .unwrap();
        assert_eq!(pending_q.phase, Some(AgyAgentPhase::Working));
        assert_eq!(pending_q.pending_input_count, 2);
    }

    #[test]
    fn agy_rewritten_identical_idle_settles_log_started_turn() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path();
        let idle = r#"{"agent_state":"idle","task_count":0}"#;
        let mut stamp = None;
        std::fs::write(path, idle).unwrap();
        assert_eq!(read_fresh_agy_state(path, &mut stamp, false).unwrap().phase, Some(AgyAgentPhase::Idle));
        assert_eq!(extract_agy_log_phase_signal("Forwarding user message to conversation abc", true), Some(AgyAgentPhase::Working));
        assert!(read_fresh_agy_state(path, &mut stamp, false).is_none(), "unchanged old idle must not end a new turn");
        let later = stamp.unwrap().0.unwrap() + std::time::Duration::from_secs(2);
        std::fs::write(path, idle).unwrap();
        file.as_file().set_modified(later).unwrap();
        assert_eq!(read_fresh_agy_state(path, &mut stamp, false).unwrap().phase, Some(AgyAgentPhase::Idle));
        assert!(read_fresh_agy_state(path, &mut stamp, false).is_none());
    }

    #[test]
    fn extract_agy_log_phase_signal_tracks_ordered_lifecycle_transitions() {
        assert_eq!(
            extract_agy_log_phase_signal("CLI ready for user input\n", false),
            Some(AgyAgentPhase::Idle)
        );
        assert_eq!(
            extract_agy_log_phase_signal("CLI ready for user input\n", true),
            None
        );
        assert_eq!(
            extract_agy_log_phase_signal(
                "CLI ready for user input\nForwarding user message to conversation abc\n",
                false
            ),
            Some(AgyAgentPhase::Working)
        );
        assert_eq!(
            extract_agy_log_phase_signal(
                "Forwarding mid-turn user message immediately to conversation abc\n",
                true
            ),
            Some(AgyAgentPhase::Working)
        );
        assert_eq!(
            extract_agy_log_phase_signal(
                "Surfacing ask_question at step 69\nAskQuestion response for conversation abc step 69\n",
                true
            ),
            Some(AgyAgentPhase::Working)
        );
        assert_eq!(
            extract_agy_log_phase_signal("AskQuestion cancelled by user\n", true),
            Some(AgyAgentPhase::Idle)
        );
    }

    #[test]
    fn delegate_callback_prefers_origin_and_never_guesses_between_terminals() {
        let live = ["another", "origin", "third"];
        for id in live {
            assert_eq!(select_callback_pty(live.into_iter(), Some(id)), Some(id));
        }
        assert_eq!(select_callback_pty(live.into_iter(), None), None);
        assert_eq!(select_callback_pty(live.into_iter(), Some("closed")), None);
        assert_eq!(select_callback_pty(["resumed"].into_iter(), Some("closed")), Some("resumed"));
        assert_eq!(select_callback_pty(["legacy"].into_iter(), None), Some("legacy"));
        assert_eq!(select_callback_pty([].into_iter(), Some("closed")), None);
    }

    #[test]
    fn write_agy_settings_file_enables_alt_screen_mode_and_trusts_current_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let cli_dir = dir.path().join("cli");
        let existing_ws = dir.path().join("existing_repo");
        let new_ws = dir.path().join("new_folder");
        std::fs::create_dir_all(&cli_dir).unwrap();
        std::fs::create_dir_all(&existing_ws).unwrap();
        std::fs::create_dir_all(&new_ws).unwrap();
        let existing_str = dunce::simplified(&existing_ws).to_string_lossy().into_owned();
        std::fs::write(
            cli_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "colorScheme": "tokyo night",
                "trustedWorkspaces": [&existing_str],
            }))
            .unwrap(),
        )
        .unwrap();

        let path = dir.path().join("session.settings.json");
        write_agy_settings_file(&path, Some(&new_ws), Some(&cli_dir)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let val: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(val["altScreenMode"], "always");
        assert_eq!(val["title"]["type"], "command");
        let trusted: Vec<&str> = val["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        let new_ws_str = dunce::simplified(&new_ws).to_string_lossy().into_owned();
        assert!(trusted.contains(&existing_str.as_str()));
        assert!(trusted.contains(&new_ws_str.as_str()));
        // 确认未改动磁盘 settings.json
        let disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(cli_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(disk["trustedWorkspaces"], serde_json::json!([existing_str]));
    }

    #[test]
    fn read_agy_transcript_turns_tracks_background_tasks_and_ignores_stdout_noise() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let lines = [
            serde_json::json!({
                "step_index": 1,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-30T08:56:40Z",
                "content": "<USER_REQUEST>\n排查告警\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 5,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-11-30T08:57:01Z",
                "content": "Created At: 2026-11-30T16:57:01+08:00\nTool is running as a background task with task id: conv-1/task-5\nTask Description: git status; rg -n confirm\nTask logs are available at: file:///tmp/task-5.log\nLog output:\nOn branch master"
            }),
            serde_json::json!({
                "step_index": 8,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-30T08:57:20Z",
                "content": "Created At: 2026-11-30T16:57:20+08:00\nCompleted At: 2026-11-30T16:57:21+08:00\nCommand exited with code 0.\n\nCommand output:\nTool is running as a background task with task id: fake/task-99\nTask Description: should be ignored"
            }),
            serde_json::json!({
                "step_index": 10,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-11-30T09:06:28Z",
                "content": "<USER_REQUEST>\n优化\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 12,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-11-30T09:06:35Z",
                "content": "Created At: 2026-11-30T17:06:35+08:00\nTool is running as a background task with task id: conv-1/task-12\nTask Description: npm run check\nLog output:"
            }),
            serde_json::json!({
                "step_index": 13,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-11-30T09:06:50Z",
                "content": "<SYSTEM_MESSAGE>\n[Message] sender=conv-1/task-12 content=Task id \"conv-1/task-12\" finished with result:\nCommand exited with code 0.\n</SYSTEM_MESSAGE>"
            }),
            serde_json::json!({
                "step_index": 15,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-11-30T09:07:00Z",
                "content": "Created At: 2026-11-30T17:07:00+08:00\nTool is running as a background task with task id: conv-1/task-15\nTask Description: long search\nLog output:"
            }),
            serde_json::json!({
                "step_index": 16,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-30T09:07:10Z",
                "content": "Created At: 2026-11-30T17:07:10+08:00\nCompleted At: 2026-11-30T17:07:10+08:00\nTask \"conv-1/task-15\" cancelled."
            }),
        ];
        std::fs::write(
            &transcript,
            lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();

        let mut turns = read_agy_transcript_turns(&transcript);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].background_tasks.len(), 1);
        assert_eq!(turns[0].background_tasks[0].id, "conv-1/task-5");
        assert_eq!(turns[0].background_tasks[0].short_id, "5");
        assert_eq!(turns[0].background_tasks[0].command, "git status; rg -n confirm");
        assert!(turns[0].background_tasks[0].running);
        assert_eq!(turns[0].background_tasks[0].status.as_deref(), Some("running"));

        assert_eq!(turns[1].background_tasks.len(), 2);
        assert_eq!(turns[1].background_tasks[0].id, "conv-1/task-12");
        assert!(!turns[1].background_tasks[0].running);
        assert_eq!(turns[1].background_tasks[0].status.as_deref(), Some("completed"));
        assert_eq!(turns[1].background_tasks[1].id, "conv-1/task-15");
        assert!(!turns[1].background_tasks[1].running);
        assert_eq!(turns[1].background_tasks[1].status.as_deref(), Some("cancelled"));

        reconcile_agy_turns_with_live_task_count(&mut turns, Some(0));
        assert!(!turns[0].background_tasks[0].running);
        assert_eq!(turns[0].background_tasks[0].status.as_deref(), Some("completed"));
    }

    #[test]
    fn read_agy_transcript_turns_settles_one_shot_timer_messages_without_affecting_other_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let lines = [
            serde_json::json!({
                "step_index": 1,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-02T04:49:00Z",
                "content": "<USER_REQUEST>\n检查状态\n</USER_REQUEST>"
            }),
            // One-shot timer that fires normally via sender=<task_id> prompt message.
            serde_json::json!({
                "step_index": 152,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-02T04:49:07Z",
                "content": "Created At: 2026-12-02T12:49:07+08:00\nTool is running as a background task with task id: conv-1/task-152\nTask Description: Timer: 15s, Prompt: Check nova status\nTask logs are available at: file:///tmp/task-152.log"
            }),
            // One-shot timer that gets explicitly cancelled (must stay cancelled, not completed).
            serde_json::json!({
                "step_index": 153,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-02T04:49:08Z",
                "content": "Created At: 2026-12-02T12:49:08+08:00\nTool is running as a background task with task id: conv-1/task-153\nTask Description: Timer: 30s, Prompt: Cancel me\nTask logs are available at: file:///tmp/task-153.log"
            }),
            // One-shot timer still waiting (mentioned inside another message's content= payload).
            serde_json::json!({
                "step_index": 154,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-02T04:49:09Z",
                "content": "Created At: 2026-12-02T12:49:09+08:00\nTool is running as a background task with task id: conv-1/task-154\nTask Description: Timer: 60s, Prompt: Still waiting\nTask logs are available at: file:///tmp/task-154.log"
            }),
            // Recurring cron schedule (must remain running after firing once).
            serde_json::json!({
                "step_index": 155,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-02T04:49:10Z",
                "content": "Created At: 2026-12-02T12:49:10+08:00\nTool is running as a background task with task id: conv-1/task-155\nTask Description: Cron: */5 * * * *, Prompt: Periodic poll\nTask logs are available at: file:///tmp/task-155.log"
            }),
            // Long-running command sending a non-terminal progress notification (must remain running).
            serde_json::json!({
                "step_index": 156,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-02T04:49:11Z",
                "content": "Created At: 2026-12-02T12:49:11+08:00\nTool is running as a background task with task id: conv-1/task-156\nTask Description: node preview.mjs\nTask logs are available at: file:///tmp/task-156.log"
            }),
            serde_json::json!({
                "step_index": 160,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-12-02T04:49:22Z",
                "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-02T04:49:22Z sender=conv-1/task-152 priority=MESSAGE_PRIORITY_HIGH content=Check nova status sender=conv-1/task-154\n</SYSTEM_MESSAGE>"
            }),
            serde_json::json!({
                "step_index": 161,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-12-02T04:49:23Z",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-02T04:49:23Z sender=conv-1/task-153 priority=MESSAGE_PRIORITY_LOW content=Task id \"conv-1/task-153\" was canceled with result:\nTool execution was canceled\n</SYSTEM_MESSAGE>"
            }),
            serde_json::json!({
                "step_index": 162,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-12-02T04:49:25Z",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-02T04:49:25Z sender=conv-1/task-155 priority=MESSAGE_PRIORITY_HIGH content=Periodic poll\n[Message] timestamp=2026-12-02T04:49:25Z sender=conv-1/task-156 priority=MESSAGE_PRIORITY_HIGH content=Still running after 15s\n</SYSTEM_MESSAGE>"
            }),
        ];
        std::fs::write(
            &transcript,
            lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();

        let turns = read_agy_transcript_turns(&transcript);
        assert_eq!(turns.len(), 1);
        let tasks = &turns[0].background_tasks;
        assert_eq!(tasks.len(), 5);

        assert_eq!(tasks[0].id, "conv-1/task-152");
        assert!(!tasks[0].running);
        assert_eq!(tasks[0].status.as_deref(), Some("completed"));

        assert_eq!(tasks[1].id, "conv-1/task-153");
        assert!(!tasks[1].running);
        assert_eq!(tasks[1].status.as_deref(), Some("cancelled"));

        assert_eq!(tasks[2].id, "conv-1/task-154");
        assert!(tasks[2].running);
        assert_eq!(tasks[2].status.as_deref(), Some("running"));

        assert_eq!(tasks[3].id, "conv-1/task-155");
        assert!(tasks[3].running);
        assert_eq!(tasks[3].status.as_deref(), Some("running"));

        assert_eq!(tasks[4].id, "conv-1/task-156");
        assert!(tasks[4].running);
        assert_eq!(tasks[4].status.as_deref(), Some("running"));
    }

    #[test]
    fn terminal_manager_tracks_multi_session_agy_running_state() {
        let manager = TerminalManager::default();
        assert!(!manager.is_thread_running("t1"));
        assert_eq!(manager.thread_phase("t1"), None);
        assert_eq!(manager.thread_started_at("t1"), None);

        // Initial idle never reports a running transition.
        assert_eq!(
            manager.set_session_agy_phase("s1", "t1", TerminalCliKind::Antigravity, AgyAgentPhase::Idle, Some(0)),
            (false, false, true, Some(0))
        );
        assert!(!manager.is_thread_running("t1"));
        assert_eq!(manager.thread_task_count("t1"), Some(0));

        // s1 starts working.
        assert_eq!(
            manager.set_session_agy_phase("s1", "t1", TerminalCliKind::Antigravity, AgyAgentPhase::Working, Some(1)),
            (false, true, true, Some(1))
        );
        assert!(manager.is_thread_running("t1"));
        assert_eq!(manager.thread_phase("t1"), Some(AgyAgentPhase::Working));
        assert_eq!(manager.thread_task_count("t1"), Some(1));
        let started_s1 = manager.thread_started_at("t1").expect("started_at set");

        // s2 enters reviewing -> higher priority phase wins, running stays true.
        assert_eq!(
            manager.set_session_agy_phase("s2", "t1", TerminalCliKind::Antigravity, AgyAgentPhase::Reviewing, None),
            (true, true, true, None)
        );
        assert_eq!(manager.thread_phase("t1"), Some(AgyAgentPhase::Reviewing));

        // s1 transitions to ToolUse -> preserves its started_at and task_count.
        assert_eq!(
            manager.set_session_agy_phase("s1", "t1", TerminalCliKind::Antigravity, AgyAgentPhase::ToolUse, None),
            (true, true, true, Some(1))
        );
        assert_eq!(manager.thread_started_at("t1"), Some(started_s1));
        assert_eq!(manager.thread_task_count("t1"), Some(1));

        // Removing s2 while s1 is still ToolUse keeps thread running.
        assert_eq!(
            manager.remove_session_agy_state("s2"),
            Some(("t1".to_string(), TerminalCliKind::Antigravity, true, true))
        );
        assert!(manager.is_thread_running("t1"));
        assert_eq!(manager.thread_phase("t1"), Some(AgyAgentPhase::ToolUse));

        // Removing s1 transitions thread to not running.
        assert_eq!(
            manager.remove_session_agy_state("s1"),
            Some(("t1".to_string(), TerminalCliKind::Antigravity, true, false))
        );
        assert!(!manager.is_thread_running("t1"));
        assert_eq!(manager.thread_phase("t1"), None);
        assert_eq!(manager.thread_started_at("t1"), None);
    }
    fn collect_events(
        manager: &TerminalManager,
        id: &str,
        rx: &std::sync::mpsc::Receiver<TerminalEvent>,
    ) -> (String, Option<u32>) {
        let mut output = Vec::new();
        loop {
            let event = rx.recv_timeout(std::time::Duration::from_secs(20));
            if event.is_err() {
                if let Ok(session) = manager.get(id) {
                    let hub = session.output.lock().unwrap();
                    eprintln!(
                        "PTY timeout: closed={}, reaped={}, output={:?}",
                        hub.closed,
                        hub.reaped,
                        String::from_utf8_lossy(&output)
                    );
                }
                manager.close(id).unwrap();
            }
            match event.expect("terminal did not exit and release its PTY") {
                #[cfg(windows)]
                TerminalEvent::WindowsPty { .. } => assert!(output.is_empty()),
                TerminalEvent::Data { data } => {
                    if let Ok(session) = manager.get(id) {
                        session.acknowledge(None, data.len());
                    }
                    let previous_len = output.len();
                    output.extend(data);
                    // ConPTY requests the inherited cursor position. xterm answers
                    // this in the app; a read-only collector would stall cmd.exe.
                    // Retain the tail to handle queries split across PTY reads.
                    let queries = output[previous_len.saturating_sub(3)..]
                        .windows(4)
                        .filter(|bytes| *bytes == b"\x1b[6n")
                        .count();
                    if queries > 0 {
                        if let Ok(session) = manager.get(id) {
                            let mut writer = session.writer.lock().unwrap();
                            for _ in 0..queries {
                                writer.write_all(b"\x1b[1;1R").unwrap();
                            }
                            writer.flush().unwrap();
                        }
                    }
                }
                TerminalEvent::Error { message } => panic!("{message}"),
                TerminalEvent::Attached { .. }
                | TerminalEvent::Replay { .. }
                | TerminalEvent::Role { .. }
                | TerminalEvent::Detached { .. } => {}
                TerminalEvent::Exit { code } => {
                    return (String::from_utf8_lossy(&output).into_owned(), code)
                }
            }
        }
    }
    #[test]
    fn real_pty_output_resize_and_exit() {
        let dir = tempfile::tempdir().unwrap();
        let (shell, args) = if cfg!(windows) {
            (
                "cmd.exe",
                vec!["/D".into(), "/C".into(), "echo nova-pty-probe".into()],
            )
        } else {
            (
                "/bin/sh",
                vec!["-c".into(), "printf 'nova-pty-probe\\n'; pwd".into()],
            )
        };
        let pair = native_pty_system().openpty(size(80, 24).unwrap()).unwrap();
        pair.master.resize(size(100, 30).unwrap()).unwrap();
        assert_eq!(pair.master.get_size().unwrap().cols, 100);
        drop(pair);
        let manager = TerminalManager::default();
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        start(
            manager.clone(),
            id.clone(),
            None,
            shell_command(shell, &args, dir.path()).unwrap(),
            size(80, 24).unwrap(),
            move |event| tx.send(event).map_err(|e| e.to_string()),
        )
        .unwrap();
        #[cfg(windows)]
        assert!(matches!(
            rx.try_recv(),
            Ok(TerminalEvent::WindowsPty { .. })
        ));
        let (output, code) = collect_events(&manager, &id, &rx);
        assert!(output.contains("nova-pty-probe"), "{output:?}");
        assert_eq!(code, Some(0));
        assert!(manager.get(&id).is_err());
        if cfg!(unix) {
            assert!(output.contains(dir.path().to_str().unwrap()), "{output:?}");
        }
    }

    fn recv_text(
        session: &Session,
        rx: &std::sync::mpsc::Receiver<TerminalEvent>,
        needle: &str,
        timeout: std::time::Duration,
    ) -> String {
        let mut text = Vec::new();
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(TerminalEvent::Data { data }) => {
                    let previous_len = text.len();
                    text.extend(data);
                    // ConPTY 等继承光标位置应答；测试里没有 xterm，必须自己回答。
                    // Retain the tail so a query split across reads is still seen.
                    let queries = text[previous_len.saturating_sub(3)..]
                        .windows(4)
                        .filter(|bytes| *bytes == b"\x1b[6n")
                        .count();
                    if queries > 0 {
                        let mut writer = session.writer.lock().unwrap();
                        for _ in 0..queries {
                            writer.write_all(b"\x1b[1;1R").unwrap();
                        }
                        writer.flush().unwrap();
                    }
                    let rendered = String::from_utf8_lossy(&text);
                    if rendered.contains(needle) {
                        return rendered.into_owned();
                    }
                }
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
        panic!(
            "PTY 未在超时内输出 {needle}: {:?}",
            String::from_utf8_lossy(&text)
        );
    }

    fn spawn_shell(thread_id: Option<String>) -> (TerminalManager, String, std::sync::mpsc::Receiver<TerminalEvent>) {
        let dir = tempfile::tempdir().unwrap();
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let manager = TerminalManager::default();
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        start(
            manager.clone(),
            id.clone(),
            thread_id,
            shell_command(shell, &[], dir.path()).unwrap(),
            size(80, 24).unwrap(),
            move |event| tx.send(event).map_err(|e| e.to_string()),
        )
        .unwrap();
        drop(dir);
        (manager, id, rx)
    }

    #[test]
    fn attaching_a_second_viewer_replays_history_and_promotes_it_on_primary_detach() {
        let (manager, id, rx) = spawn_shell(Some("thread-attach".into()));
        let session = manager.get(&id).unwrap();
        session.write_bytes(b"echo nova-attach-probe\r").unwrap();
        recv_text(&session, &rx, "nova-attach-probe", std::time::Duration::from_secs(20));

        let (tx2, rx2) = std::sync::mpsc::channel();
        let (viewer_id, primary) = session
            .attach(
                &id,
                Some(7),
                true,
                Box::new(move |event| tx2.send(event).map_err(|e| e.to_string())),
            )
            .unwrap();
        assert_eq!(viewer_id, 2);
        assert!(!primary, "第二个视图必须是次级");
        let mut replay = Vec::new();
        let mut attached = None;
        while attached.is_none() || replay.is_empty() {
            match rx2
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("attach 事件流中断")
            {
                #[cfg(windows)]
                TerminalEvent::WindowsPty { .. } => {}
                TerminalEvent::Attached {
                    session_id,
                    viewer_id,
                    primary,
                } => attached = Some((session_id, viewer_id, primary)),
                TerminalEvent::Replay { data } => replay.extend(data),
                // 回放为空时不会走到这里；否则说明后面已经是实时输出。
                _ => break,
            }
        }
        assert_eq!(attached, Some((id.clone(), 2, false)));
        assert!(
            String::from_utf8_lossy(&replay).contains("nova-attach-probe"),
            "历史输出必须回放给新视图"
        );

        // 主视图解绑：次级自动晋升，PTY 绝不能被杀。
        session.detach_viewer(1);
        let mut promoted = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !promoted && std::time::Instant::now() < deadline {
            if let Ok(event) = rx2.recv_timeout(std::time::Duration::from_millis(200)) {
                if let TerminalEvent::Role { primary } = event {
                    promoted = primary;
                }
            }
        }
        assert!(promoted, "次级视图必须收到 Role{{primary: true}}");
        assert!(!session.is_closed(), "解绑视图不得关闭 PTY");
        session.write_bytes(b"echo nova-after-detach\r").unwrap();
        recv_text(&session, &rx2, "nova-after-detach", std::time::Duration::from_secs(20));

        manager.close(&id).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            match rx2.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(TerminalEvent::Exit { .. }) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }

    #[test]
    fn secondary_viewer_failures_and_channel_detach_never_kill_the_pty() {
        let (manager, id, rx) = spawn_shell(None);
        let session = manager.get(&id).unwrap();
        let (tx2, _rx2) = std::sync::mpsc::channel();
        let (failing, _) = session
            .attach(
                &id,
                Some(4242),
                true,
                Box::new(move |event| match event {
                    // 写失败只该摘掉这个视图本身。
                    TerminalEvent::Data { .. } => Err("boom".into()),
                    other => tx2.send(other).map_err(|e| e.to_string()),
                }),
            )
            .unwrap();
        session.write_bytes(b"echo nova-survivor\r").unwrap();
        recv_text(&session, &rx, "nova-survivor", std::time::Duration::from_secs(20));
        assert!(!session.is_closed(), "次级视图写失败绝不能杀 PTY");
        {
            let hub = session.output.lock().unwrap();
            assert!(
                hub.subscribers.iter().all(|sub| sub.viewer_id != failing),
                "写失败的次级视图必须被摘除"
            );
        }

        // Starlink 客户端断开：只解绑它那些合成 channel。
        let (tx3, _rx3) = std::sync::mpsc::channel();
        let (detached, _) = session
            .attach(
                &id,
                Some(7777),
                true,
                Box::new(move |event| tx3.send(event).map_err(|e| e.to_string())),
            )
            .unwrap();
        manager.detach_by_channel_ids(&[7777]);
        {
            let hub = session.output.lock().unwrap();
            assert!(hub.subscribers.iter().all(|sub| sub.viewer_id != detached));
            assert_eq!(hub.subscribers.len(), 1, "只应剩下主视图");
        }
        assert!(!session.is_closed());

        manager.close(&id).unwrap();
        let _ = collect_events(&manager, &id, &rx);
    }

    #[test]
    fn attaching_a_local_viewer_replaces_the_stale_local_view_and_stays_primary() {
        let (manager, id, _rx) = spawn_shell(None);
        let session = manager.get(&id).unwrap();
        assert_eq!(session.output.lock().unwrap().subscribers[0].viewer_id, 1);
        let (tx2, _rx2) = std::sync::mpsc::channel();
        let (viewer_id, primary) = session
            .attach(
                &id,
                Some(11),
                false,
                Box::new(move |event| tx2.send(event).map_err(|e| e.to_string())),
            )
            .unwrap();
        assert_eq!(viewer_id, 2);
        assert!(primary, "旧本机僵尸视图必须先被顶掉，新本机视图直接是主视图");
        let hub = session.output.lock().unwrap();
        assert_eq!(hub.subscribers.len(), 1);
        assert_eq!(hub.subscribers[0].viewer_id, 2);
        assert!(!hub.subscribers[0].is_remote);
        drop(hub);
        manager.close(&id).unwrap();
    }

    #[test]
    fn detach_local_viewers_promotes_remote_viewer_and_keeps_the_pty() {
        let (manager, id, _rx) = spawn_shell(None);
        let session = manager.get(&id).unwrap();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let (remote, primary) = session
            .attach(
                &id,
                Some(4242),
                true,
                Box::new(move |event| tx2.send(event).map_err(|e| e.to_string())),
            )
            .unwrap();
        assert!(!primary, "本机视图还在时远端视图只能是次级");
        manager.detach_local_viewers();
        {
            let hub = session.output.lock().unwrap();
            assert_eq!(hub.subscribers.len(), 1);
            assert_eq!(hub.subscribers[0].viewer_id, remote);
            assert!(hub.subscribers[0].is_remote);
        }
        assert!(!session.is_closed(), "解绑本机视图不得关闭 PTY");
        let mut promoted = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !promoted && std::time::Instant::now() < deadline {
            if let Ok(TerminalEvent::Role { primary }) =
                rx2.recv_timeout(std::time::Duration::from_millis(200))
            {
                promoted = primary;
            }
        }
        assert!(promoted, "剩余的远端视图必须收到 Role{{primary: true}}");
        manager.close(&id).unwrap();
    }

    #[test]
    fn replay_trim_keeps_utf8_boundaries_and_attach_ends_with_parser_reset() {
        const RESET: &[u8] = b"\x1b\\\x1b[?2026l\x1b[0m";
        let mut replay = VecDeque::new();
        replay.extend([0xE4, 0xB8, 0xAD]); // “中” 的三个字节
        replay.extend(std::iter::repeat(0x41u8).take(REPLAY_BUFFER_BYTES - 1));
        // 总长 = REPLAY_BUFFER_BYTES + 2：drain(..2) 后队首恰好是残缺的 0xAD
        trim_replay(&mut replay);
        assert_eq!(replay.len(), REPLAY_BUFFER_BYTES - 1);
        assert_eq!(replay.front(), Some(&0x41), "截断后必须越过残缺的 UTF-8 续字节");

        let (manager, id, rx) = spawn_shell(None);
        let session = manager.get(&id).unwrap();
        session.write_bytes(b"echo nova-replay-reset\r").unwrap();
        recv_text(&session, &rx, "nova-replay-reset", std::time::Duration::from_secs(20));
        let (tx2, rx2) = std::sync::mpsc::channel();
        session
            .attach(
                &id,
                Some(9),
                true,
                Box::new(move |event| tx2.send(event).map_err(|e| e.to_string())),
            )
            .unwrap();
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !frames.iter().any(|frame| frame.as_slice() == RESET) {
            if std::time::Instant::now() >= deadline {
                break;
            }
            if let Ok(TerminalEvent::Replay { data }) =
                rx2.recv_timeout(std::time::Duration::from_millis(200))
            {
                frames.push(data);
            }
        }
        assert_eq!(
            frames.last().map(Vec::as_slice),
            Some(RESET),
            "回放末尾必须是解析器复位序列"
        );
        manager.close(&id).unwrap();
    }

    #[test]
    fn starlink_resume_requires_the_saved_binding_and_never_runs_custom_commands() {
        use crate::settings::TerminalMenuMode::*;
        let mut thread = crate::threads::Thread::new(
            ".".into(), crate::threads::AgentKind::Lyra, None, None, None, false,
        );
        thread.terminal_thread = true;
        thread.terminal_config = Some(crate::threads::TerminalSessionConfig::default());
        assert!(check_resume_binding(&thread, Command, None).is_ok());
        thread.terminal_config.as_mut().unwrap().init_command = "do-not-run".into();
        assert!(check_resume_binding(&thread, Command, None).is_err());
        thread.terminal_config = Some(crate::threads::TerminalSessionConfig {
            args: vec!["-c".into(), "do-not-run".into()], ..Default::default()
        });
        assert!(check_resume_binding(&thread, Command, None).is_err());
        for mode in [Antigravity, Codex, Devin] {
            thread.terminal_config = Some(crate::threads::TerminalSessionConfig {
                mode, agy_account_id: Some("a".into()), codex_account_id: Some("c".into()),
                ..Default::default()
            });
            thread.agy_conversation_id = None;
            thread.codex_session_id = None;
            thread.devin_session_id = None;
            assert!(check_resume_binding(&thread, mode, None).is_err());
            match mode {
                Antigravity => thread.agy_conversation_id = Some("saved".into()),
                Codex => thread.codex_session_id = Some("saved".into()),
                Devin => thread.devin_session_id = Some("saved".into()),
                Command => unreachable!(),
            }
            assert!(check_resume_binding(&thread, mode, Some("saved")).is_ok());
            assert!(check_resume_binding(&thread, mode, Some("other")).is_err());
            assert!(check_resume_binding(&thread, Command, None).is_err());
            thread.roaming_role = Some("guest".into());
            assert!(check_resume_binding(&thread, mode, Some("saved")).is_err());
            thread.roaming_role = None;
            if matches!(mode, Antigravity | Codex) {
                let cfg = thread.terminal_config.as_mut().unwrap();
                cfg.agy_account_id = None;
                cfg.codex_account_id = None;
                assert!(check_resume_binding(&thread, mode, Some("saved")).is_err());
            }
        }
    }

    #[test]
    fn find_live_session_for_thread_skips_exited_sessions() {
        let (manager, id, rx) = spawn_shell(Some("thread-find".into()));
        let (found_id, found) = manager
            .find_live_session_for_thread("thread-find")
            .expect("应复用运行中的会话");
        assert_eq!(found_id, id);
        assert!(Arc::ptr_eq(&found, &manager.get(&id).unwrap()));
        assert!(manager.find_live_session_for_thread("thread-other").is_none());
        manager.close(&id).unwrap();
        assert!(
            manager.find_live_session_for_thread("thread-find").is_none(),
            "已关闭的会话不可复用"
        );
        let _ = collect_events(&manager, &id, &rx);
    }

    #[test]
    fn closing_a_running_terminal_releases_the_process_and_reader() {
        let dir = tempfile::tempdir().unwrap();
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let manager = TerminalManager::default();
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        start(
            manager.clone(),
            id.clone(),
            None,
            shell_command(shell, &[], dir.path()).unwrap(),
            size(80, 24).unwrap(),
            move |event| tx.send(event).map_err(|e| e.to_string()),
        )
        .unwrap();
        let session = manager.get(&id).unwrap();
        session
            .master
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .resize(size(100, 30).unwrap())
            .unwrap();
        manager.close(&id).unwrap();
        let _ = collect_events(&manager, &id, &rx);
        assert!(session.output.lock().unwrap().reaped);
        assert!(manager.get(&id).is_err());
    }
    #[test]
    fn closing_all_during_startup_releases_every_reader() {
        let dir = tempfile::tempdir().unwrap();
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        for _ in 0..8 {
            let manager = TerminalManager::default();
            let id = uuid::Uuid::new_v4().to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            start(
                manager.clone(),
                id.clone(),
                None,
                shell_command(shell, &[], dir.path()).unwrap(),
                size(80, 24).unwrap(),
                move |event| tx.send(event).map_err(|e| e.to_string()),
            )
            .unwrap();
            let session = manager.get(&id).unwrap();
            manager.close_all();
            let _ = collect_events(&manager, &id, &rx);
            assert!(session.output.lock().unwrap().reaped);
            assert!(manager.get(&id).is_err());
        }
    }

    #[test]
    fn agy_apply_automation_mcp_env_sets_url_and_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = shell_command(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }, &[], dir.path()).unwrap();
        let endpoint = crate::automation_mcp::AutomationMcpDiscovery {
            url: "http://127.0.0.1:45678/mcp".into(),
            port: 45678,
            token: "secret-tok".into(),
            pid: 123,
        };
        apply_automation_mcp_env(&mut command, &endpoint);
        assert_eq!(
            command.get_env(crate::automation_mcp::ENV_MCP_AUTOMATION_URL),
            Some(std::ffi::OsStr::new("http://127.0.0.1:45678/mcp"))
        );
        assert_eq!(
            command.get_env(crate::automation_mcp::ENV_MCP_AUTOMATION_TOKEN),
            Some(std::ffi::OsStr::new("secret-tok"))
        );
    }

    #[test]
    fn devin_3000_14_phase_sequence() {
        use AgyAgentPhase::*;
        let mut current = None;
        for (line, expected) in [
            ("INFO toolbox::tools::mcp::config: output_channel=log", None),
            ("INFO scrollback_repl: REPL ready; starting event loop", Some(Idle)),
            ("INFO session_db_call:session_db_job: chisel_agent::session_db: Saved 2 message nodes for session greeting", Some(Working)),
            ("INFO chisel_core::translator: Permission decision for tool read: prompting user", Some(Reviewing)),
            ("INFO session_db_call:session_db_job: chisel_agent::session_db: Saved 1 message nodes for session greeting", None),
            ("INFO chisel_core::translator: User approved tool permission: read", Some(ToolUse)),
            ("INFO chisel_agent::session_export: Exported conversation to /cli/transcripts/greeting.json", Some(Idle)),
            ("INFO toolbox::tools::mcp: output_channel=log", None),
            ("INFO session_db_call: chisel_agent::session_db: close time.busy=5ms", None),
            ("INFO session_db_call:session_db_job: chisel_agent::session_db: Saved 1 message nodes for session greeting", Some(Working)),
        ] {
            let (_, next) = parse_devin_log_line(line, current);
            assert_eq!(next, expected, "{line}");
            current = next.or(current);
        }
    }

    #[test]
    fn devin_terminal_overrides_inherited_proxies() {
        let mut command = CommandBuilder::new("devin");
        command.env("https_proxy", "http://example.invalid");
        apply_terminal_env(&mut command, Some(TerminalCliKind::Devin));
        for (key, value) in crate::path_env::DEVIN_DIRECT_ENV {
            assert_eq!(command.get_env(key), Some(std::ffi::OsStr::new(value)));
        }
    }

    #[test]
    fn devin_command_rewriting_log_parsing_and_transcript_turns() {
        let parse_devin_log_line = |line: &str| super::parse_devin_log_line(line, None);
        assert_eq!(
            rewrite_devin_init_command("devin", "devin", Some("stirring-girdle")).as_deref(),
            Some("devin --resume stirring-girdle")
        );
        assert_eq!(
            rewrite_devin_init_command("devin --model opus", "devin", None).as_deref(),
            Some("devin --model opus")
        );
        assert_eq!(
            rewrite_devin_init_command("devin --resume already", "devin", Some("stirring-girdle")).as_deref(),
            Some("devin --resume already")
        );
        assert_eq!(
            rewrite_devin_init_command("devin models list --format json", "devin", Some("stirring-girdle")),
            None
        );
        assert_eq!(
            rewrite_devin_init_command("devin -p \"hello\"", "devin", None),
            None
        );

        let args = devin_command_args(true, Some("swe-2-1-max"), Some("stirring-girdle"));
        assert_eq!(
            args.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>(),
            vec![
                "--permission-mode",
                "dangerous",
                "--respect-workspace-trust",
                "false",
                "--model",
                "swe-2-1-max",
                "--resume",
                "stirring-girdle",
            ]
        );

        assert_eq!(devin_log_file_pid("devin_20261128-101708_10784.log"), Some(10784));
        assert_eq!(devin_log_file_pid("other.log"), None);

        assert_eq!(
            parse_devin_log_line("2026-11-28T02:17:08Z INFO scrollback_repl: time_to_first_prompt_ms=1395 REPL ready; starting event loop"),
            (None, Some(AgyAgentPhase::Idle))
        );
        assert_eq!(
            parse_devin_log_line(r#"2026-11-28T02:17:37Z INFO run_acp_server:acp_bridge_dispatch{method="session/prompt" queue_wait_ms=0}:prompt:session_db_call: close"#),
            (None, Some(AgyAgentPhase::Working))
        );
        assert_eq!(
            parse_devin_log_line("2026-11-28T02:17:37Z INFO run_acp_server: chisel_agent::session_db: Created new session: stirring-girdle"),
            (Some("stirring-girdle".into()), None)
        );
        assert_eq!(
            parse_devin_log_line("2026-11-28T02:17:49Z INFO run_acp_server: chisel_core::translator: Permission decision for tool webfetch: prompting user (decision=None, perm_level=Normal)"),
            (None, Some(AgyAgentPhase::Reviewing))
        );
        assert_eq!(
            parse_devin_log_line("2026-11-28T02:17:55Z INFO run_acp_server: chisel_core::translator: Permission decision for tool read: auto-decided Some(Allow) by cog"),
            (None, Some(AgyAgentPhase::ToolUse))
        );
        assert_eq!(
            parse_devin_log_line(r#"2026-11-28T02:19:59Z INFO run_acp_server:acp_bridge_dispatch{method="session/prompt" queue_wait_ms=0}: chisel_agent::acp_server: close time.busy=4.61ms"#),
            (None, Some(AgyAgentPhase::Idle))
        );
        assert_eq!(
            parse_devin_log_line(r#"2026-11-28T02:19:59Z INFO chisel_agent::session_export: Exported conversation to /devin/cli/transcripts/stirring-girdle.json"#),
            (Some("stirring-girdle".into()), Some(AgyAgentPhase::Idle))
        );
        assert_eq!(
            parse_devin_log_line(r#"2026-11-28T02:19:59Z INFO chisel_agent::acp_server: ACP: saved session stirring-girdle"#),
            (Some("stirring-girdle".into()), Some(AgyAgentPhase::Idle))
        );

        let dir = tempfile::tempdir().unwrap();
        let transcripts = dir.path().join("transcripts");
        std::fs::create_dir_all(&transcripts).unwrap();
        let sample = serde_json::json!({
            "schema_version": "ATIF-v1.7",
            "session_id": "stirring-girdle",
            "agent": { "name": "devin", "model_name": "SWE-2.1 Max" },
            "steps": [
                { "step_id": 1, "source": "system", "timestamp": "2026-11-28T02:17:08Z", "message": "System prompt" },
                { "step_id": 2, "source": "user", "timestamp": "2026-11-28T02:17:37Z", "message": "分析一下仓库" },
                {
                    "step_id": 3,
                    "source": "agent",
                    "timestamp": "2026-11-28T02:17:40Z",
                    "model_name": "swe-2-1-max",
                    "message": "我先确认一下目标。",
                    "tool_calls": [{
                        "tool_call_id": "call_1",
                        "function_name": "ask_user_question",
                        "arguments": {
                            "questions": [{
                                "question": "要检查哪部分？",
                                "multiSelect": false,
                                "options": [{ "label": "Rust 后端" }, { "label": "前端 UI" }]
                            }]
                        }
                    }],
                    "observation": {
                        "results": [{
                            "source_call_id": "call_1",
                            "content": "A1: Rust 后端"
                        }]
                    }
                },
                {
                    "step_id": 4,
                    "source": "agent",
                    "timestamp": "2026-11-28T02:18:10Z",
                    "model_name": "swe-2-1-max",
                    "message": "已完成 Rust 后端检查。"
                }
            ]
        });
        std::fs::write(
            transcripts.join("stirring-girdle.json"),
            serde_json::to_vec(&sample).unwrap(),
        )
        .unwrap();
        let turns = read_devin_turns(dir.path(), "stirring-girdle");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].prompt, "分析一下仓库");
        assert_eq!(turns[0].response.as_deref(), Some("已完成 Rust 后端检查。"));
        assert_eq!(turns[0].model.as_deref(), Some("swe-2-1-max"));
        assert_eq!(turns[0].asks.len(), 1);
        assert_eq!(turns[0].asks[0].status, AgyAskStatus::Answered);
        assert_eq!(turns[0].asks[0].questions[0].answers, vec!["Rust 后端"]);
    }

    #[test]
    fn cli_turns_search_cache_matches_full_reader_and_skips_aux() {
        let root = tempfile::tempdir().unwrap();
        let account_id = uuid::Uuid::new_v4().to_string();
        let cli_dir = terminal_cli_dir(&terminal_account_home(root.path(), &account_id).unwrap());
        let cid1 = uuid::Uuid::new_v4().to_string();
        let cid2 = uuid::Uuid::new_v4().to_string();

        let logs_dir = cli_dir
            .join("brain")
            .join(&cid1)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::write(
            logs_dir.join("transcript_full.jsonl"),
            concat!(
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-26T06:00:00Z\",\"content\":\"<USER_REQUEST>\\n排查 webhook 签名失败\\n</USER_REQUEST>\"}\n",
                "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:01Z\",\"thinking\":\"secret-thinking-token\",\"content\":\"正在读取\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
                "{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"created_at\":\"2026-11-26T06:00:02Z\",\"content\":\"secret-tool-output-token\"}\n",
                "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:03Z\",\"model\":\"gemini-4\",\"content\":\"定位到 webhook 时间戳容差问题\"}\n",
                "{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T06:00:06Z\",\"model\":\"gemini-4\",\"content\":\"已修复签名校验逻辑\"}\n"
            ),
        )
        .unwrap();
        let pending_ts = parse_rfc3339_ms(Some("2026-11-26T06:05:00Z"));
        std::fs::write(
            cli_dir.join("history.jsonl"),
            format!(
                concat!(
                    "{{\"display\":\"排查 webhook 签名失败\",\"timestamp\":{t0},\"conversationId\":\"{cid1}\"}}\n",
                    "{{\"display\":\"再补一个单测\",\"timestamp\":{t1},\"conversationId\":\"{cid1}\"}}\n",
                    "{{\"display\":\"第二条仅 history 会话的提问\",\"timestamp\":{t1},\"conversationId\":\"{cid2}\"}}\n"
                ),
                t0 = parse_rfc3339_ms(Some("2026-11-26T06:00:00Z")),
                t1 = pending_ts,
                cid1 = cid1,
                cid2 = cid2,
            ),
        )
        .unwrap();

        let make_agy_thread = |cid: String| {
            let mut t = crate::threads::Thread::new(
                ".".into(),
                crate::threads::AgentKind::Lyra,
                None,
                None,
                None,
                false,
            );
            t.terminal_thread = true;
            t.terminal_config = Some(crate::threads::TerminalSessionConfig {
                mode: crate::settings::TerminalMenuMode::Antigravity,
                agy_account_id: Some(account_id.clone()),
                ..Default::default()
            });
            t.agy_conversation_id = Some(cid);
            t
        };

        let t1 = make_agy_thread(cid1);
        let t2 = make_agy_thread(cid2);

        let full_turns = agy_turns_for_thread_ref(root.path(), &t1);
        let mut cache = CliTurnsSearchCache::default();
        let cached_turns = cache.turns_for_thread(root.path(), &t1);

        assert_eq!(cached_turns.len(), full_turns.len());
        for (a, b) in cached_turns.iter().zip(full_turns.iter()) {
            assert_eq!(a.index, b.index);
            assert_eq!(a.prompt, b.prompt);
            assert_eq!(a.prompt_timestamp, b.prompt_timestamp);
            assert_eq!(a.response, b.response);
            assert_eq!(a.responses, b.responses);
        }

        let webhook_hit = crate::threads::search_cli_thread(&t1, &cached_turns, "webhook", 5).unwrap();
        assert_eq!(webhook_hit.total, 2);
        assert_eq!(
            webhook_hit.hits.iter().map(|h| h.item_id).collect::<Vec<_>>(),
            vec![
                crate::threads::cli_turn_user_item_id(1),
                crate::threads::cli_turn_response_item_id(1, 0),
            ]
        );
        let pending_hit = crate::threads::search_cli_thread(&t1, &cached_turns, "单测", 5).unwrap();
        assert_eq!(pending_hit.hits[0].item_id, crate::threads::cli_turn_user_item_id(2));
        assert!(crate::threads::search_cli_thread(&t1, &cached_turns, "secret-thinking-token", 5).is_none());
        assert!(crate::threads::search_cli_thread(&t1, &cached_turns, "secret-tool-output-token", 5).is_none());

        // Second conversation under the same account reuses cached history.jsonl.
        let t2_turns = cache.turns_for_thread(root.path(), &t2);
        let t2_hit = crate::threads::search_cli_thread(&t2, &t2_turns, "仅 history", 5).unwrap();
        assert_eq!(t2_hit.hits[0].item_id, crate::threads::cli_turn_user_item_id(1));
    }

    #[test]
    fn agy_handoff_markdown_sanitizes_profile_and_secrets_and_collects_artifacts() {
        let root = tempfile::tempdir().unwrap();
        let src_acc = uuid::Uuid::new_v4().to_string();
        let dst_acc = uuid::Uuid::new_v4().to_string();
        let cid = uuid::Uuid::new_v4().to_string();
        let home = terminal_account_home(root.path(), &src_acc).unwrap();
        let cli_dir = terminal_cli_dir(&home);
        let brain_dir = cli_dir.join("brain").join(&cid);
        std::fs::create_dir_all(brain_dir.join(".system_generated")).unwrap();
        std::fs::write(brain_dir.join("implementation_plan.md"), "# 计划\n完成换号接力").unwrap();
        std::fs::write(brain_dir.join("implementation_plan.md.resolved.0"), "old backup").unwrap();
        std::fs::write(brain_dir.join(".hidden.md"), "hidden").unwrap();
        std::fs::write(brain_dir.join("notes.txt"), "not markdown").unwrap();

        let artifacts = collect_agy_brain_artifacts(&cli_dir, &cid);
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].0, "implementation_plan.md");

        let leaked_path = home.join(".gemini").join("antigravity-cli").join("brain");
        let turns = vec![
            AgyTurn {
                index: 1,
                prompt: format!(
                    "读取 {} 并处理 Authorization: Bearer ya29.secret_token_value_123456",
                    leaked_path.display()
                ),
                images: Vec::new(),
                prompt_timestamp: 1000,
                response: Some("已完成第一步分析".into()),
                response_timestamp: Some(2000),
                model: None,
                responses: vec![AgyTurnResponse {
                    step_index: 2,
                    text: "已完成第一步分析".into(),
                    timestamp: Some(2000),
                    model: None,
                }],
                asks: vec![AgyAskBlock {
                    id: "ask-1".into(),
                    step_index: 1,
                    preamble: None,
                    questions: vec![AgyAskQuestion {
                        question: "选哪种方案？".into(),
                        options: vec!["方案1".into(), "方案2".into()],
                        is_multi_select: false,
                        answers: vec!["方案2".into()],
                        skipped: false,
                    }],
                    status: AgyAskStatus::Answered,
                    raw_answer: None,
                    timestamp: Some(1500),
                }],
                background_tasks: Vec::new(),
                ..Default::default()
            },
            AgyTurn {
                index: 2,
                prompt: "继续写单测".into(),
                prompt_timestamp: 3000,
                ..Default::default()
            },
        ];

        let md = render_agy_handoff_markdown(
            "修复登录流程",
            "D:/repo",
            &turns,
            &artifacts,
            Some("## main\n M src/auth.rs"),
            Some("优先补齐回归测试"),
            root.path(),
            Some(&src_acc),
        );
        assert!(md.contains("优先补齐回归测试"));
        assert!(md.contains("M src/auth.rs"));
        assert!(md.contains("implementation_plan.md"));
        assert!(md.contains("问：选哪种方案？ -> 答：方案2"));
        assert!(md.contains("上一账号在本轮尚未完成回复或已中断"));
        assert!(!md.contains(&src_acc), "source account id must be redacted");
        assert!(!md.contains("ya29.secret_token_value_123456"), "oauth token must be redacted");
        assert!(md.contains("<previous-account-profile>"));

        let written = write_handoff_markdown_file(root.path(), "thread-new", &md).unwrap();
        assert!(written.is_file());
        let prompt = build_agy_handoff_prompt(&written, Some("优先\t补测试\n并验证"), true);
        assert!(!prompt.trim_start().starts_with('/'));
        assert!(!prompt.contains('\t'));
        assert!(prompt.contains("补充要求：优先 补测试 并验证"));

        assert_eq!(handoff_thread_title("修复登录"), "修复登录 · 接力");
        assert_eq!(handoff_thread_title("修复登录 · 接力"), "修复登录 · 接力");
        assert_eq!(handoff_thread_title("   "), "Antigravity · 接力");

        let src_cfg = crate::threads::TerminalSessionConfig {
            menu_item_id: Some("menu-agy".into()),
            mode: crate::settings::TerminalMenuMode::Antigravity,
            bypass_permissions: false,
            model: "gemini-3".into(),
            agy_account_id: Some(src_acc),
            codex_account_id: None,
            unlock_region: true,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        };
        let next_cfg = build_handoff_terminal_config(Some(&src_cfg), dst_acc.clone());
        assert_eq!(next_cfg.menu_item_id.as_deref(), Some("menu-agy"));
        assert_eq!(next_cfg.mode, crate::settings::TerminalMenuMode::Antigravity);
        assert!(!next_cfg.bypass_permissions);
        assert_eq!(next_cfg.model, "gemini-3");
        assert!(next_cfg.unlock_region);
        assert_eq!(next_cfg.agy_account_id.as_deref(), Some(dst_acc.as_str()));
    }

    #[test]
    fn agy_handoff_markdown_preserves_full_artifacts_and_turns_without_truncation() {
        let root = tempfile::tempdir().unwrap();
        let src_acc = uuid::Uuid::new_v4().to_string();
        let cid = uuid::Uuid::new_v4().to_string();
        let home = terminal_account_home(root.path(), &src_acc).unwrap();
        let cli_dir = terminal_cli_dir(&home);
        let brain_dir = cli_dir.join("brain").join(&cid);
        std::fs::create_dir_all(&brain_dir).unwrap();

        let long_artifact_body = format!("{}尾部标记-ARTIFACT-END", "计划内容".repeat(6_000));
        assert!(long_artifact_body.len() > 16 * 1024);
        assert!(long_artifact_body.chars().count() > 4_000);
        for i in 1..=5 {
            let content = if i == 1 {
                long_artifact_body.clone()
            } else {
                format!("第 {i} 份产物完整内容")
            };
            std::fs::write(brain_dir.join(format!("doc_{i}.md")), content).unwrap();
        }

        let artifacts = collect_agy_brain_artifacts(&cli_dir, &cid);
        assert_eq!(artifacts.len(), 5);
        assert!(artifacts.iter().any(|(_, text)| text.ends_with("尾部标记-ARTIFACT-END")));

        let turns: Vec<AgyTurn> = (1..=8)
            .map(|i| {
                let prompt = format!("第{i}轮提问: {}PROMPT-END-{i}", "问".repeat(3_000));
                let response = format!("第{i}轮回答: {}RESP-END-{i}", "答".repeat(4_500));
                AgyTurn {
                    index: i,
                    prompt,
                    images: Vec::new(),
                    prompt_timestamp: i as i64 * 1000,
                    response: Some(response.clone()),
                    response_timestamp: Some(i as i64 * 1000 + 500),
                    model: None,
                    responses: vec![AgyTurnResponse {
                        step_index: 1,
                        text: response,
                        timestamp: Some(i as i64 * 1000 + 500),
                        model: None,
                    }],
                    asks: Vec::new(),
                    background_tasks: Vec::new(),
                    ..Default::default()
                }
            })
            .collect();

        let md = render_agy_handoff_markdown(
            "超长会话接力",
            "D:/repo",
            &turns,
            &artifacts,
            None,
            None,
            root.path(),
            Some(&src_acc),
        );
        assert!(!md.contains("内容过长已截断"));
        assert!(!md.contains("中间省略"));
        assert!(md.contains("尾部标记-ARTIFACT-END"));
        for i in 1..=5 {
            assert!(md.contains(&format!("### doc_{i}.md")));
        }
        for i in 1..=8 {
            assert!(md.contains(&format!("PROMPT-END-{i}")));
            assert!(md.contains(&format!("RESP-END-{i}")));
        }
    }

    #[test]
    fn watcher_backoff_and_devin_log_discovery_throttle_when_idle() {
        assert_eq!(
            watcher_poll_interval(true, 0),
            std::time::Duration::from_millis(WATCHER_ACTIVE_POLL_MS)
        );
        assert_eq!(
            watcher_poll_interval(true, WATCHER_IDLE_BACKOFF_TICKS + 10),
            std::time::Duration::from_millis(WATCHER_ACTIVE_POLL_MS)
        );
        assert_eq!(
            watcher_poll_interval(false, WATCHER_IDLE_BACKOFF_TICKS - 1),
            std::time::Duration::from_millis(WATCHER_ACTIVE_POLL_MS)
        );
        assert_eq!(
            watcher_poll_interval(false, WATCHER_IDLE_BACKOFF_TICKS),
            std::time::Duration::from_millis(WATCHER_IDLE_POLL_MS)
        );

        let t0 = std::time::Instant::now();
        assert!(should_discover_devin_logs(0, false, None, t0));
        assert!(!should_discover_devin_logs(
            0,
            false,
            Some(t0),
            t0 + std::time::Duration::from_millis(500)
        ));
        assert!(should_discover_devin_logs(
            0,
            false,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_EMPTY_SECS)
        ));
        // 仅发现 1 份日志（父 REPL 日志）时仍保持 1s 快速发现，避免遗漏子 ACP 日志 30s 盲区
        assert!(should_discover_devin_logs(
            1,
            false,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_EMPTY_SECS)
        ));
        assert!(!should_discover_devin_logs(
            2,
            true,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_TRACKED_SECS - 1)
        ));
        assert!(should_discover_devin_logs(
            2,
            true,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_TRACKED_SECS)
        ));
        assert!(!should_discover_devin_logs(
            2,
            false,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_IDLE_SECS - 1)
        ));
        assert!(should_discover_devin_logs(
            2,
            false,
            Some(t0),
            t0 + std::time::Duration::from_secs(DEVIN_LOG_DISCOVER_IDLE_SECS)
        ));
    }

    #[test]
    fn terminal_commander_uses_pasted_files_only_for_their_own_turn() {
        let mut input = TerminalInputImages::default();
        let mut turn = AgyTurn {
            index: 1,
            prompt: "look".into(),
            images: vec!["untrusted/transcript.png".into()],
            ..Default::default()
        };
        input.observe(&turn);
        assert!(input.current.is_empty());
        input.pending = vec!["one.png".into(), "two.webp".into()];
        input.observe(&turn); // A late update from the previous turn.
        turn.index = 2;
        input.observe(&turn);
        assert_eq!(input.current, ["one.png", "two.webp"]);
        turn.index = 3;
        turn.prompt = "[后台委派已完成]\n目标：规划器".into();
        turn.images.clear();
        input.observe(&turn);
        assert_eq!(input.current, ["one.png", "two.webp"]);
        turn.index = 4;
        turn.prompt = "quote [Nova 委派 old]".into();
        input.observe(&turn);
        assert!(input.current.is_empty());
        assert!(!turn.prompt_after_images().starts_with("[Nova 委派 "));
        turn.index = 5;
        turn.prompt = "[图片]\n[Image #2] [Nova 委派 current]".into();
        input.pending = vec!["new.png".into()];
        input.observe(&turn);
        assert_eq!(input.current, ["new.png"]);
        assert_eq!(turn.prompt_after_images(), "[Nova 委派 current]");
    }

    // Exercise actual PTY delivery with a local byte sink. Simulate the CLI's
    // structured watcher independently so stale/manual replies cannot pass.
    #[cfg(unix)]
    #[tokio::test]
    async fn advisor_runs_two_roles_in_one_pty_and_matches_only_current_turn() {
        use crate::settings::TerminalMenuMode;
        use tokio::time::{sleep, timeout, Duration};
        let manager = TerminalManager::default();
        for (kind, mode) in [
            (TerminalCliKind::Codex, TerminalMenuMode::Codex),
            (TerminalCliKind::Devin, TerminalMenuMode::Devin),
            (TerminalCliKind::Antigravity, TerminalMenuMode::Antigravity),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("received");
            let mut command = CommandBuilder::new("sh");
            command.args(["-c", "stty raw -echo && exec cat > received"]);
            command.cwd(dir.path());
            let id = uuid::Uuid::new_v4().to_string();
            let tid = kind.as_str();
            start_with_kind(
                manager.clone(), id.clone(), Some(tid.into()), Some(kind), false, command,
                size(100, 36).unwrap(), None, false, |_| Ok(()),
            ).unwrap();
            manager.detach_viewer(&id, 1).unwrap();
            let session = manager.get(&id).unwrap();
            let phase = |p| { manager.set_session_agy_phase(&id, tid, kind, p, None); };
            phase(AgyAgentPhase::Idle);
            let mut turns = Vec::new();
            let mut offset = 0;
            let inputs: Vec<crate::threads::PromptImage> = ["first shot.png", "second.webp"]
                .into_iter().map(|name| {
                    let path = dir.path().join(name);
                    std::fs::write(&path, b"mock image").unwrap();
                    crate::threads::PromptImage {
                        name: name.into(),
                        mime_type: crate::lyra::prompt::image_media_type(name).unwrap().into(),
                        uri: Some(reqwest::Url::from_file_path(path).unwrap().into()),
                        data: None,
                        size: None,
                    }
                }).collect();
            for (prompt, expected) in [("规划", "the plan"), ("验证", "the verdict")] {
                let planning = prompt == "规划";
                let native = planning && kind != TerminalCliKind::Devin;
                let images = if planning { inputs.clone() } else { vec![] };
                let driver = crate::orchestrator::run_on_pty(&manager, tid, mode, prompt, images, || false);
                let watcher = async {
                    let input = loop {
                        let bytes = std::fs::read(&log).unwrap_or_default();
                        // ESC + CR is a soft newline, not the final submit.
                        if bytes.len() > offset && bytes.ends_with(b"\r") && !bytes.ends_with(b"\x1b\r") {
                            let text = String::from_utf8_lossy(&bytes[offset..]).into_owned();
                            if text.contains(prompt) {
                                offset = bytes.len();
                                break text;
                            }
                        }
                        sleep(Duration::from_millis(20)).await;
                    };
                    assert_eq!(input.starts_with("\x1b[200~"), native || kind == TerminalCliKind::Codex);
                    let start = input.find("[Nova 委派 ").unwrap();
                    if planning {
                        let a = input.find("first shot.png").unwrap_or_else(|| panic!("{kind:?} {input:?}"));
                        let b = input.find("second.webp").unwrap_or_else(|| panic!("{kind:?} {input:?}"));
                        assert!(a < b);
                        assert_eq!(b < start, native);
                        assert_eq!(input.matches("first shot.png").count(), 1);
                        assert_eq!(input.matches("second.webp").count(), 1);
                        assert_eq!(input.contains("附件文件"), !native);
                    } else {
                        assert!(!input.contains("first shot.png") && !input.contains("second.webp"));
                    }
                    let tag = &input[start..=start + input[start..].find(']').unwrap()];
                    phase(AgyAgentPhase::Working);
                    session.observe_turns(&turns);
                    let marker = if native && kind == TerminalCliKind::Codex { "[Image #1][Image #2]\n" } else { "" };
                    turns.push(AgyTurn { prompt: format!("{marker}{tag}\n{prompt}"),
                        response: Some(expected.into()), ..Default::default() });
                    turns.push(AgyTurn { prompt: "manual".into(), response: Some("wrong".into()), ..Default::default() });
                    session.observe_turns(&turns);
                    phase(AgyAgentPhase::Idle);
                };
                let (result, _) = timeout(Duration::from_secs(5), async {
                    tokio::join!(driver, watcher)
                }).await.unwrap();
                assert_eq!(result.unwrap(), expected);
                assert!(Arc::ptr_eq(&session, &manager.get(&id).unwrap()));
                assert!(session.reply.lock().unwrap().upgrade().is_none());
            }
            assert!(crate::orchestrator::run_on_pty(&manager, tid, mode, "skip", inputs.clone(), || true).await.is_err());
            std::fs::remove_file(dir.path().join("second.webp")).unwrap();
            let error = crate::orchestrator::run_on_pty(&manager, tid, mode, "missing", inputs, || false)
                .await.unwrap_err();
            assert!(error.contains("无法读取本轮截图"));
            assert_eq!(std::fs::read(&log).unwrap().len(), offset);
            manager.close_all();
        }
    }

    #[test]
    fn runtime_snapshot_tracks_cli_running_and_task_count() {
        let manager = TerminalManager::default();
        let (tx, _rx) = std::sync::mpsc::channel();
        let cwd = std::env::temp_dir();
        let command = {
            #[cfg(windows)]
            {
                let mut cmd = CommandBuilder::new("cmd.exe");
                cmd.args(["/Q", "/K", "prompt $G"]);
                cmd.cwd(&cwd);
                cmd
            }
            #[cfg(not(windows))]
            {
                let mut cmd = CommandBuilder::new("sh");
                cmd.cwd(&cwd);
                cmd
            }
        };
        let sid = uuid::Uuid::new_v4().to_string();
        start_with_kind(
            manager.clone(),
            sid.clone(),
            Some("thread-snap".into()),
            Some(TerminalCliKind::Antigravity),
            false,
            command,
            size(80, 24).unwrap(),
            None,
            false,
            move |ev| tx.send(ev).map_err(|e| e.to_string()),
        )
        .unwrap();

        let snap_idle = manager.runtime_snapshot(&HashSet::new());
        let entry = snap_idle.iter().find(|s| s.id == sid).expect("session in snapshot");
        assert_eq!(entry.thread_id.as_deref(), Some("thread-snap"));
        assert_eq!(entry.cli_kind.as_deref(), Some("antigravity"));
        assert!(!entry.running);
        assert_eq!(entry.task_count, 0);

        manager.set_session_agy_phase(
            &sid,
            "thread-snap",
            TerminalCliKind::Antigravity,
            AgyAgentPhase::Working,
            Some(2),
        );
        let snap_busy = manager.runtime_snapshot(&HashSet::new());
        let entry_busy = snap_busy.iter().find(|s| s.id == sid).expect("session in snapshot");
        assert!(entry_busy.running);
        assert_eq!(entry_busy.phase.as_deref(), Some("working"));
        assert_eq!(entry_busy.task_count, 2);

        manager.close_all();
    }

    #[test]
    fn agy_startup_model_gate_holds_idle_until_model_override_propagates_or_times_out() {
        let t0 = std::time::Instant::now();
        let mut gate = AgyStartupModelGate::new(true, t0);
        assert!(gate.is_holding_idle(t0));

        // 模拟真实冷启动：先跳过 fetchAvailableModels，--model 暂时识别失败，紧接着打印 CLI ready
        gate.observe_log(
            "I1201 16:11:13.481 71 model_configs.go:234] Auth mode is unspecified, skipping fetchAvailableModels and returning empty response\n\
             E1201 16:11:13.534 1 common.go:384] failed to apply model override: failed to resolve model: model gemini-4-neon-high is not recognized as a known model or custom model in settings\n\
             CLI ready for user input\n",
        );
        assert_eq!(gate.filter_phase(AgyAgentPhase::Idle, t0 + std::time::Duration::from_millis(120)), None);
        assert!(!gate.release_deferred_idle(t0 + std::time::Duration::from_secs(5)));

        // 网络抖动时收到 fetchAvailableModels Trace 但紧接着 Failed to resolve model flag：仍不能放行
        gate.observe_log(
            "I1201 16:11:53.266 92 http_helpers.go:787] URL: https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels Trace: 0xa2af5203\n\
             W1201 16:11:53.355 92 model_config_manager.go:97] Failed to resolve model flag gemini-4-neon-high: model gemini-4-neon-high is not recognized\n",
        );
        assert!(gate.is_holding_idle(t0 + std::time::Duration::from_secs(10)));
        assert!(!gate.release_deferred_idle(t0 + std::time::Duration::from_secs(10)));

        // 真正同步到后端模型后立即放行暂缓的 Idle
        gate.observe_log(
            "I1201 16:13:56.184 1173 model_config_manager.go:375] Propagating selected model override to backend: label=\"Gemini 4 Neon (High)\"\n",
        );
        assert!(!gate.is_holding_idle(t0 + std::time::Duration::from_secs(11)));
        assert!(gate.release_deferred_idle(t0 + std::time::Duration::from_secs(11)));
        assert!(!gate.release_deferred_idle(t0 + std::time::Duration::from_secs(11)));

        // 未传 --model 但日志出现 skipping fetchAvailableModels 时，也等待 fetchAvailableModels Trace
        let mut default_gate = AgyStartupModelGate::new(false, t0);
        assert!(!default_gate.is_holding_idle(t0));
        default_gate.observe_log("Auth mode is unspecified, skipping fetchAvailableModels\n");
        assert!(default_gate.is_holding_idle(t0 + std::time::Duration::from_secs(1)));
        assert_eq!(default_gate.filter_phase(AgyAgentPhase::Idle, t0 + std::time::Duration::from_secs(1)), None);
        default_gate.observe_log("URL: https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels Trace: 0x123\n");
        assert!(default_gate.release_deferred_idle(t0 + std::time::Duration::from_secs(2)));

        // 离线或持续失败时，超过兜底超时自动放行，不永久卡死
        let mut timeout_gate = AgyStartupModelGate::new(true, t0);
        assert_eq!(timeout_gate.filter_phase(AgyAgentPhase::Idle, t0 + std::time::Duration::from_secs(1)), None);
        assert!(!timeout_gate.release_deferred_idle(
            t0 + std::time::Duration::from_secs(AGY_MODEL_READY_MAX_WAIT_SECS - 1)
        ));
        assert!(timeout_gate.release_deferred_idle(
            t0 + std::time::Duration::from_secs(AGY_MODEL_READY_MAX_WAIT_SECS)
        ));

        // 若期间用户已直接发消息进入 Working，立即放行并解除门控
        let mut direct_gate = AgyStartupModelGate::new(true, t0);
        assert_eq!(direct_gate.filter_phase(AgyAgentPhase::Idle, t0), None);
        assert_eq!(
            direct_gate.filter_phase(AgyAgentPhase::Working, t0 + std::time::Duration::from_secs(1)),
            Some(AgyAgentPhase::Working)
        );
        assert!(!direct_gate.is_holding_idle(t0 + std::time::Duration::from_secs(1)));
    }

    #[test]
    fn parse_agy_state_snapshot_tracks_swarm_subagents_and_excludes_aux_monitor() {
        let swarm_running = parse_agy_state_snapshot(
            r#"{
                "agent_state": "idle",
                "model": { "id": "Gemini 4 Neon (XHigh)", "display_name": "Gemini 4 Neon (XHigh)", "effort": "xhigh" },
                "subagents": [
                    { "name": "worker", "role": "You are this swarm's stall monitor. Load the swarm_monitor skill and follow it.", "status": "running" },
                    { "name": "worker", "role": "你是前端渲染审计员", "status": "running" },
                    { "name": "worker", "role": "你是交互体验审计员", "status": "completed" },
                    { "name": "worker", "role": "你是后端性能审计员", "status": "running" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(swarm_running.phase, Some(AgyAgentPhase::ToolUse));
        assert_eq!(swarm_running.subagent_count, 2);
        assert!(!swarm_running.coordinator_busy);
        assert!(swarm_running.has_swarm_subagent);
        assert_eq!(
            swarm_running.model_label.as_deref(),
            Some("Gemini 4 Neon (XHigh)")
        );

        // 仅 stall monitor 定时唤醒检查时，不应让已完成会话反复抖动成运行中
        let monitor_only = parse_agy_state_snapshot(
            r#"{
                "agent_state": "idle",
                "subagents": [
                    { "name": "worker", "role": "You are this swarm's stall monitor. Load the swarm_monitor skill and follow it.", "status": "running" },
                    { "name": "worker", "role": "你是前端渲染审计员", "status": "completed" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(monitor_only.phase, Some(AgyAgentPhase::Idle));
        assert_eq!(monitor_only.subagent_count, 0);
        assert!(!monitor_only.coordinator_busy);
        assert!(monitor_only.has_swarm_subagent);

        // 普通非蜂群子代理（如 research）同样计入运行态
        let plain_subagent = parse_agy_state_snapshot(
            r#"{
                "agent_state": "idle",
                "subagents": [
                    { "name": "research", "role": "Codebase Researcher", "status": "running" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(plain_subagent.phase, Some(AgyAgentPhase::ToolUse));
        assert_eq!(plain_subagent.subagent_count, 1);
        assert!(!plain_subagent.has_swarm_subagent);
    }

    #[test]
    fn read_agy_swarm_state_reads_members_plan_and_board_and_reconciles_settlement() {
        let dir = tempfile::tempdir().unwrap();
        let cli_dir = dir.path();
        let conv_id = "f2747f20-ef95-4ec0-a4e7-3053fff41019";
        let swarm_dir = agy_swarm_dir(cli_dir, conv_id);
        std::fs::create_dir_all(&swarm_dir).unwrap();
        std::fs::write(
            swarm_dir.join("swarm.json"),
            r#"{"version":1,"backend":"local","swarm_id":"f2747f20-ef95-4ec0-a4e7-3053fff41019"}"#,
        )
        .unwrap();
        std::fs::write(
            swarm_dir.join("members.json"),
            r#"{
                "title": "Vega 交互与响应性能优化排查",
                "members": {
                    "coordinator": { "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "model": "gemini-4-neon-xhigh" },
                    "monitor": { "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "model": "gemini-4-neon-xhigh" },
                    "ui-render": { "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false, "model": "gemini-4-neon-xhigh" },
                    "ux-flow": { "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "model": "gemini-4-neon-xhigh" },
                    "old-worker": { "role": "worker", "phase": "STOPPED", "wake_mode": "mentions", "killed": true, "model": "gemini-4-neon-xhigh" }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            swarm_dir.join("plan.json"),
            r#"{
                "goal": { "title": "Audit Vega speed", "line": "Pinpoint frontend and API bottlenecks." },
                "tasks": {
                    "ui-render": "Audit Vue rendering and bundle",
                    "ux-flow": "Audit interaction friction"
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            swarm_dir.join("board.jsonl"),
            "{\"seq\":1,\"agent\":\"coordinator\",\"text\":\"@ui-render start\",\"time\":\"2026-12-04 17:57:32\",\"kind\":\"brief\"}\n\
             {\"seq\":5,\"agent\":\"ux-flow\",\"text\":\"@coordinator [done] 交互审计完成\\n详见报告\",\"time\":\"2026-12-04 18:02:54\"}\n",
        )
        .unwrap();

        let live = read_agy_swarm_state(cli_dir, conv_id, true, Some(1)).unwrap();
        assert_eq!(live.title.as_deref(), Some("Vega 交互与响应性能优化排查"));
        assert_eq!(live.goal_title.as_deref(), Some("Audit Vega speed"));
        assert_eq!(live.post_count, 2);
        assert_eq!(live.active_workers, 1);
        assert_eq!(live.total_workers, 2); // ui-render + ux-flow (excludes coordinator, monitor, killed)
        let ui = live.members.iter().find(|m| m.name == "ui-render").unwrap();
        assert_eq!(ui.state, "working");
        assert_eq!(ui.task.as_deref(), Some("Audit Vue rendering and bundle"));
        let ux = live.members.iter().find(|m| m.name == "ux-flow").unwrap();
        assert_eq!(ux.state, "waiting");
        assert_eq!(ux.last_post_seq, Some(5));
        let mon = live.members.iter().find(|m| m.name == "monitor").unwrap();
        assert!(mon.is_aux);
        let latest = live.latest_post.as_ref().unwrap();
        assert_eq!(latest.seq, 5);
        assert_eq!(latest.agent, "ux-flow");
        assert!(latest.summary.contains("交互审计完成"));

        // live_subagent_count == Some(0) 收敛残留 working 成员为 waiting
        let settled = read_agy_swarm_state(cli_dir, conv_id, true, Some(0)).unwrap();
        assert_eq!(settled.active_workers, 0);
        assert_eq!(
            settled.members.iter().find(|m| m.name == "ui-render").unwrap().state,
            "waiting"
        );

        // 非活跃会话（历史回看 / 进程退出）将残留 working 与 waiting 成员均收敛为 stopped
        let offline = read_agy_swarm_state(cli_dir, conv_id, false, None).unwrap();
        assert_eq!(offline.active_workers, 0);
        assert_eq!(
            offline.members.iter().find(|m| m.name == "ui-render").unwrap().state,
            "stopped"
        );
        assert_eq!(
            offline.members.iter().find(|m| m.name == "ux-flow").unwrap().state,
            "stopped"
        );
    }

    #[test]
    fn is_agy_slash_ui_command_distinguishes_swarm_tasks_from_ui_commands() {
        assert!(!is_agy_slash_ui_command("普通提问"));
        assert!(!is_agy_slash_ui_command("/swarm 看下目前交互 操作速度 界面响应速度 上都有什么可以优化的"));
        assert!(!is_agy_slash_ui_command("/plan 重构终端适配层"));
        assert!(is_agy_slash_ui_command("/swarm"));
        assert!(is_agy_slash_ui_command("/swarm board"));
        assert!(is_agy_slash_ui_command("/swarm status"));
        assert!(is_agy_slash_ui_command("/swarm dismiss"));
        assert!(is_agy_slash_ui_command("/model"));
        assert!(is_agy_slash_ui_command("/model gemini-4-neon-xhigh"));
        assert!(is_agy_slash_ui_command("/agents"));
        assert!(is_agy_slash_ui_command("/agents list"));
        assert!(is_agy_slash_ui_command("/artifact"));
        assert!(is_agy_slash_ui_command("/artifact open"));
        assert!(is_agy_slash_ui_command("/diff --stat"));
        assert!(is_agy_slash_ui_command("/config mode"));
        assert!(is_agy_slash_ui_command("/changelog recent"));
        assert!(is_agy_slash_ui_command("/tasks"));
        assert!(is_agy_slash_ui_command("/clear"));
    }

    #[test]
    fn parse_and_resolve_agy_reviewing_distinguishes_artifacts_from_blocking_prompts() {
        // 1. Finished swarm with unreviewed artifact (AGY >= 1.5.20) settles to Idle, not Reviewing.
        let artifact_done = parse_agy_state_snapshot(
            r#"{
                "agent_state": "reviewing",
                "artifact_count": 1,
                "subagents": [
                    { "name": "worker", "role": "Swarm Worker (openviking-researcher)", "status": "completed" },
                    { "name": "worker", "role": "Swarm Worker (monitor)", "status": "completed" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(artifact_done.raw_state, Some(AgyRawAgentState::Reviewing));
        assert_eq!(artifact_done.artifact_count, 1);
        assert_eq!(artifact_done.phase, Some(AgyAgentPhase::Idle));
        assert!(!artifact_done.coordinator_busy);
        assert_eq!(artifact_done.subagent_count, 0);
        assert!(artifact_done.has_swarm_subagent);
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, AgyWatcherContext::default()),
            Some((AgyAgentPhase::Idle, false))
        );

        // 2. Artifact reviewing + active non-aux swarm worker -> parked ToolUse (coordinator_busy = false).
        let artifact_with_worker = parse_agy_state_snapshot(
            r#"{
                "agent_state": "reviewing",
                "artifact_count": 1,
                "subagents": [
                    { "name": "worker", "role": "Swarm Worker (monitor)", "status": "running" },
                    { "name": "worker", "role": "Swarm Worker (narrator-1)", "status": "running" },
                    { "name": "worker", "role": "Swarm Worker (integration-architect)", "status": "running" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(artifact_with_worker.subagent_count, 1);
        assert_eq!(artifact_with_worker.phase, Some(AgyAgentPhase::ToolUse));
        assert!(!artifact_with_worker.coordinator_busy);
        assert_eq!(
            resolve_agy_effective_state(&artifact_with_worker, AgyWatcherContext::default()),
            Some((AgyAgentPhase::ToolUse, false))
        );

        // 3. Resumed aux-only monitor/narrator running must stay Idle (excluded from subagent_count).
        let resumed_monitor_only = parse_agy_state_snapshot(
            r#"{
                "agent_state": "reviewing",
                "artifact_count": 1,
                "subagents": [
                    { "name": "worker", "role": "Swarm Worker (monitor)", "status": "running" },
                    { "name": "worker", "role": "Swarm Worker (narrator)", "status": "running" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(resumed_monitor_only.subagent_count, 0);
        assert_eq!(resumed_monitor_only.phase, Some(AgyAgentPhase::Idle));
        assert!(!resumed_monitor_only.coordinator_busy);

        // 4. Genuine reviewing without artifacts stays Reviewing.
        let no_artifact_reviewing =
            parse_agy_state_snapshot(r#"{"agent_state":"reviewing"}"#).unwrap();
        assert_eq!(no_artifact_reviewing.phase, Some(AgyAgentPhase::Reviewing));
        assert!(no_artifact_reviewing.coordinator_busy);
        assert_eq!(
            resolve_agy_effective_state(&no_artifact_reviewing, AgyWatcherContext::default()),
            Some((AgyAgentPhase::Reviewing, true))
        );

        // 5. Reviewing with artifacts + active ask_question (log or transcript) promotes to Reviewing,
        //    then settles to Idle once ask completes/cancels.
        let mut ctx = AgyWatcherContext::default();
        observe_agy_log_context("Surfacing ask_question at step 136\n", &mut ctx);
        assert!(ctx.active_ask_from_log);
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, ctx),
            Some((AgyAgentPhase::Reviewing, true))
        );
        observe_agy_log_context("AskQuestion response for conversation abc step 136\n", &mut ctx);
        assert!(!ctx.active_ask_from_log);
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, ctx),
            Some((AgyAgentPhase::Idle, false))
        );
        ctx.has_pending_ask_in_turns = true;
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, ctx),
            Some((AgyAgentPhase::Reviewing, true))
        );
        ctx.has_pending_ask_in_turns = false;

        // 6. Reviewing with artifacts + mid-turn unfinished tool call (permission prompt) promotes to Reviewing,
        //    and settles to Idle once tool completes or turn is cancelled or cold-resumed inactive.
        ctx.has_inflight_tool_call = true;
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, ctx),
            Some((AgyAgentPhase::Reviewing, true))
        );
        observe_agy_log_context(
            "Cancelling in-progress response for conversation 48265fac\n",
            &mut ctx,
        );
        assert!(ctx.turn_cancelled);
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, ctx),
            Some((AgyAgentPhase::Idle, false))
        );

        // 7. Cold resume with active=false keeps artifact reviewing as Idle (even if transcript still has stale pending ask or tool call).
        let mut resumed_ctx = AgyWatcherContext {
            has_inflight_tool_call: true,
            has_pending_ask_in_turns: true,
            ..Default::default()
        };
        observe_agy_log_context(
            "I1207 09:29:54.985 server.go:3631] GetConversationDetail: found conversation e066911d (active=false)\n",
            &mut resumed_ctx,
        );
        assert!(resumed_ctx.resumed_inactive);
        let (phase, busy) = resolve_agy_effective_state(&artifact_done, resumed_ctx).unwrap();
        assert_eq!((phase, busy), (AgyAgentPhase::Idle, false));
        // Esc-cancelled turn also ignores stale transcript pending ask until a fresh ask is surfaced.
        let cancelled_with_stale_ask = AgyWatcherContext {
            turn_cancelled: true,
            has_pending_ask_in_turns: true,
            ..Default::default()
        };
        // Verify TerminalManager propagates turn_cancelled on Idle and clears it on next Working turn.
        let mgr = TerminalManager::default();
        let (_, _, _, running_state) = mgr.set_session_agy_state(
            "pty-1",
            "thread-1",
            TerminalCliKind::Antigravity,
            AgyAgentPhase::Working,
            AgyLiveStateUpdate {
                coordinator_busy: Some(true),
                ..Default::default()
            },
        );
        assert!(!running_state.turn_cancelled);
        let (was_running, now_running, changed, idle_cancelled) = mgr.set_session_agy_state(
            "pty-1",
            "thread-1",
            TerminalCliKind::Antigravity,
            AgyAgentPhase::Idle,
            AgyLiveStateUpdate {
                coordinator_busy: Some(false),
                turn_cancelled: Some(true),
                ..Default::default()
            },
        );
        assert!(was_running && !now_running && changed);
        assert!(idle_cancelled.turn_cancelled);
        let (_, _, _, resumed_working) = mgr.set_session_agy_state(
            "pty-1",
            "thread-1",
            TerminalCliKind::Antigravity,
            AgyAgentPhase::Working,
            AgyLiveStateUpdate::default(),
        );
        assert!(!resumed_working.turn_cancelled);
        assert_eq!(
            resolve_agy_effective_state(&artifact_done, cancelled_with_stale_ask),
            Some((AgyAgentPhase::Idle, false))
        );
        let t0 = std::time::Instant::now();
        let mut gate = AgyStartupModelGate::new(true, t0);
        assert_eq!(gate.filter_phase(phase, t0), None);
        gate.observe_log("Propagating selected model override to backend: label=\"Gemini 4 Neon (XHigh)\"\n");
        assert!(gate.release_deferred_idle(t0 + std::time::Duration::from_secs(1)));

        // 8. Cancelling in-progress response signals Idle from log parser.
        assert_eq!(
            extract_agy_log_phase_signal(
                "I1203 19:51:55.748 conversation_manager.go:2194] Cancelling in-progress response for conversation 48265fac\n",
                true
            ),
            Some(AgyAgentPhase::Idle)
        );
    }

    #[test]
    fn ask_question_arguments_fallback_history_guard_and_inflight_tool_signals() {
        // parse_ask_question_tool_call accepts `arguments` (object and JSON string) as fallback for `args`.
        let tc_obj = serde_json::json!({
            "name": "ask_question",
            "arguments": {
                "questions": [{ "question": "Pick one?", "options": ["A", "B"] }]
            }
        });
        let q_obj = parse_ask_question_tool_call(&tc_obj).expect("arguments object");
        assert_eq!(q_obj.len(), 1);
        assert_eq!(q_obj[0].question, "Pick one?");
        assert_eq!(q_obj[0].options, vec!["A", "B"]);

        let tc_str = serde_json::json!({
            "name": "default_api:ask_question",
            "arguments": "{\"questions\":[{\"question\":\"Multi?\",\"options\":[\"X\"],\"isMultiSelect\":true}]}"
        });
        let q_str = parse_ask_question_tool_call(&tc_str).expect("arguments JSON string");
        assert_eq!(q_str.len(), 1);
        assert!(q_str[0].is_multi_select);

        // Transcript inflight tool tracking & pending ask history guard.
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let lines = [
            serde_json::json!({
                "step_index": 1,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-07T01:00:00Z",
                "content": "<USER_REQUEST>帮我决定方案</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:02Z",
                "content": "",
                "tool_calls": [{
                    "name": "ask_question",
                    "arguments": {
                        "questions": [{ "question": "选哪个？", "options": ["方案1", "方案2"] }]
                    }
                }]
            }),
        ];
        std::fs::write(
            &transcript,
            lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();

        let (turns, inflight) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert!(!inflight, "ask_question is tracked via pending ask, not non-ask tool calls");
        assert!(turns_have_active_pending_ask(&turns));

        // merge_agy_transcript_and_history must not append trailing synthetic history turns after an active pending ask.
        let history = vec![
            AgyUserPrompt { index: 1, text: "帮我决定方案".into(), timestamp: 1_796_605_200_000 },
            AgyUserPrompt { index: 2, text: "尾部排队输入".into(), timestamp: 1_796_605_210_000 },
        ];
        let merged = merge_agy_transcript_and_history(turns.clone(), history.clone());
        assert_eq!(merged.len(), 1);
        assert!(turns_have_active_pending_ask(&merged));

        // If the turn already has a later response superseding a stale Pending ask, newer history user turns MUST still merge.
        let mut superseded = turns;
        superseded[0].responses.push(AgyTurnResponse {
            step_index: 5,
            text: "已继续完成".into(),
            timestamp: Some(1_796_605_205_000),
            model: None,
        });
        superseded[0].response = Some("已继续完成".into());
        assert!(!turns_have_active_pending_ask(&superseded));
        let merged_after_resp = merge_agy_transcript_and_history(superseded, history);
        assert_eq!(merged_after_resp.len(), 2);
        assert_eq!(merged_after_resp[1].prompt, "尾部排队输入");

        // Parallel non-ask tool (e.g. update_steps) in the same PLANNER_RESPONSE as a 1-question ask_question:
        // its adjacent GENERIC "OK" output must NOT falsely mark ask_question Answered("OK");
        // only the subsequent ask_question result resolves the ask, and later post-ask tools/responses remain intact.
        let parallel_ask_lines = [
            lines[0].clone(),
            serde_json::json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:02Z",
                "tool_calls": [
                    { "name": "update_steps", "args": { "steps": "[]" } },
                    {
                        "name": "ask_question",
                        "args": {
                            "questions": [{ "question": "要改哪里？", "options": ["改 Nova 客户端", "改 Vega"] }]
                        }
                    }
                ]
            }),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:03Z",
                "content": "Created At: 2026-12-07T09:00:03+08:00\nCompleted At: 2026-12-07T09:00:03+08:00\nOK"
            }),
        ];
        std::fs::write(
            &transcript,
            parallel_ask_lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let (parallel_pending, parallel_inflight) =
            read_agy_transcript_turns_with_signals(&transcript, true);
        assert!(!parallel_inflight);
        assert_eq!(parallel_pending[0].asks[0].status, AgyAskStatus::Pending);
        assert!(parallel_pending[0].asks[0].questions[0].answers.is_empty());

        let parallel_resolved_lines = [
            parallel_ask_lines[0].clone(),
            parallel_ask_lines[1].clone(),
            parallel_ask_lines[2].clone(),
            serde_json::json!({
                "step_index": 4,
                "source": "SYSTEM",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:10Z",
                "content": "A1: 改 Nova 客户端"
            }),
            serde_json::json!({
                "step_index": 5,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:15Z",
                "content": "开始修改 Nova 客户端代码",
                "tool_calls": [{ "name": "read_file", "args": { "Path": "D:/code/nova-client-master/src/App.tsx" } }]
            }),
            serde_json::json!({
                "step_index": 6,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:16Z",
                "content": "Showing lines 1-20 of 20"
            }),
            serde_json::json!({
                "step_index": 7,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-07T01:00:20Z",
                "content": "已完成提示词折叠适配。"
            }),
        ];
        std::fs::write(
            &transcript,
            parallel_resolved_lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let (parallel_done, _) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert_eq!(parallel_done[0].asks[0].status, AgyAskStatus::Answered);
        assert_eq!(parallel_done[0].asks[0].questions[0].answers, vec!["改 Nova 客户端"]);
        assert!(parallel_done[0].process_items.iter().any(|p| p.step_index == 5 && p.item_type == "note"));
        assert!(parallel_done[0].process_items.iter().any(|p| p.step_index == 5 && p.item_type == "tool"));
        assert_eq!(parallel_done[0].response.as_deref(), Some("已完成提示词折叠适配。"));

        // Coordinator parked on swarm_wait (or default_api:swarm_wait) with artifact_count >= 1
        // must NOT mark inflight_tool_call = true, so state resolves to parked ToolUse rather than Reviewing.
        let swarm_parked_lines = [
            lines[0].clone(),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "",
                "tool_calls": [
                    { "name": "post_message", "args": { "text": "@worker go" } },
                    { "name": "default_api:swarm_wait", "args": { "since": 1 } }
                ]
            }),
            serde_json::json!({
                "step_index": 4,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": "{\"status\":\"posted\",\"seq\":2}"
            }),
        ];
        std::fs::write(
            &transcript,
            swarm_parked_lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let (_, inflight_swarm_parked) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert!(!inflight_swarm_parked, "swarm_wait must not count as an inflight permission-blocked tool");
        let artifact_parked_snap = parse_agy_state_snapshot(
            r#"{
                "agent_state": "reviewing",
                "artifact_count": 1,
                "subagents": [
                    { "name": "worker", "role": "Swarm Worker (researcher)", "status": "running" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(
            resolve_agy_effective_state(
                &artifact_parked_snap,
                AgyWatcherContext {
                    has_inflight_tool_call: inflight_swarm_parked,
                    ..Default::default()
                }
            ),
            Some((AgyAgentPhase::ToolUse, false))
        );

        // Non-ask tool call marks inflight until its GENERIC step finishes.
        let tool_waiting = [
            lines[0].clone(),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "",
                "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "rm -rf foo" } }]
            }),
        ];
        std::fs::write(
            &transcript,
            tool_waiting.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let (_, inflight_wait) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert!(inflight_wait);

        let tool_done = [
            tool_waiting[0].clone(),
            tool_waiting[1].clone(),
            serde_json::json!({
                "step_index": 4,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": "Created file ok"
            }),
        ];
        std::fs::write(
            &transcript,
            tool_done.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let (_, inflight_done) = read_agy_transcript_turns_with_signals(&transcript, true);
        assert!(!inflight_done);
    }

    #[test]
    fn agy_native_image_partition_and_prompt_formatting_handle_all_modes() {
        for ok in [
            "C:\\Users\\油彬\\shot.PNG",
            "/tmp/a.jpg",
            "/tmp/b.jpeg",
            "/tmp/c.gif",
            "/tmp/d.webp",
            "/tmp/e.bmp",
            "/tmp/f.tif",
            "/tmp/g.tiff",
            "/tmp/h.svg",
        ] {
            assert!(is_agy_native_image_path(ok), "expected image: {ok}");
        }
        for bad in [
            "",
            "C:\\docs\\spec.pdf",
            "C:\\code\\main.rs",
            "C:\\no_ext",
            "C:\\bad\n.png",
            "C:\\bad\r.png",
            "C:\\bad\x1b.png",
        ] {
            assert!(!is_agy_native_image_path(bad), "expected non-image: {bad:?}");
        }

        let (native, fallback) = partition_agy_attachment_paths(&[
            "C:\\a\\1.png".into(),
            "C:\\a\\doc.pdf".into(),
            "C:\\a\\1.png".into(),
            "C:\\a\\2.webp".into(),
            "C:\\a\\note.txt".into(),
        ]);
        assert_eq!(native, vec!["C:\\a\\1.png", "C:\\a\\2.webp"]);
        assert_eq!(fallback, vec!["C:\\a\\doc.pdf", "C:\\a\\note.txt"]);

        assert_eq!(
            format_agy_prompt_after_image_paste("帮我看图", 2, &[], true),
            "帮我看图"
        );
        assert_eq!(
            format_agy_prompt_after_image_paste("  ", 1, &[], true),
            DEFAULT_AGY_IMAGE_ONLY_PROMPT
        );
        assert_eq!(
            format_agy_prompt_after_image_paste("", 1, &[], false),
            ""
        );
        assert_eq!(
            format_agy_prompt_after_image_paste("帮我看图", 1, &["C:\\a\\doc.pdf".into()], true),
            "帮我看图\n\n附件文件：\n- C:\\a\\doc.pdf"
        );
        assert_eq!(
            format_agy_prompt_after_image_paste("", 0, &["C:\\a\\1.png".into()], true),
            "请查看以下附件文件：\n- C:\\a\\1.png"
        );

        let frame = build_bracketed_paste_path_frame("/tmp/my shot.png").unwrap();
        assert_eq!(frame, b"\x1b[200~/tmp/my shot.png\x1b[201~");
        assert!(build_bracketed_paste_path_frame("/tmp/bad\x1b[201~x.png").is_none());
        assert!(build_bracketed_paste_path_frame("/tmp/bad\n.png").is_none());
    }

    #[test]
    fn apply_terminal_env_sets_nova_term_program_and_devin_wire_log() {
        let mut devin_cmd = CommandBuilder::new("devin");
        apply_terminal_env(&mut devin_cmd, Some(TerminalCliKind::Devin));
        assert_eq!(devin_cmd.get_env("TERM_PROGRAM"), Some(std::ffi::OsStr::new("Nova")));
        assert_eq!(
            devin_cmd.get_env("TERM_PROGRAM_VERSION"),
            Some(std::ffi::OsStr::new(env!("CARGO_PKG_VERSION")))
        );
        for (key, value) in crate::path_env::DEVIN_DIRECT_ENV {
            assert_eq!(devin_cmd.get_env(key), Some(std::ffi::OsStr::new(value)));
        }

        let mut shell_cmd = CommandBuilder::new("pwsh");
        apply_terminal_env(&mut shell_cmd, None);
        assert_eq!(shell_cmd.get_env("TERM_PROGRAM"), Some(std::ffi::OsStr::new("Nova")));

        let cwd = tempfile::tempdir().unwrap();
        let wire_path = cwd.path().join("session.wire.jsonl");
        let built = devin_command(
            Path::new("devin"),
            cwd.path(),
            true,
            Some("swe-2-flash"),
            None,
            Some(&wire_path),
        )
        .unwrap();
        assert_eq!(
            built.get_env(DEVIN_WIRE_LOG_ENV_VAR),
            Some(wire_path.as_os_str())
        );
        assert_eq!(built.get_env("TERM_PROGRAM"), Some(std::ffi::OsStr::new("Nova")));
    }

    #[test]
    fn devin_wire_tracker_handles_lifecycle_streaming_ask_steer_cancel_error_and_switch() {
        let mut tracker = DevinWireTracker::new(None);

        // 1. 冷启动：收到 config_option_update + available_commands_update，会话尚未落盘
        let d1 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","category":"model","currentValue":"swe-2-flash-medium","options":[{"label":"SWE","options":[{"value":"swe-2-flash-medium","name":"SWE-2 Flash Medium"}]}]}]}}"#,
        );
        assert!(d1.model_changed);
        assert_eq!(tracker.model_label.as_deref(), Some("SWE-2 Flash Medium"));
        assert_eq!(tracker.persisted_session_id(), None);
        assert_eq!(d1.phase, None);

        let d2 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"shortcuts"}]}}"#,
        );
        assert_eq!(d2.phase, Some(AgyAgentPhase::Idle));
        assert_eq!(tracker.persisted_session_id(), None, "空闲会话不应提前落盘持久化 sessionId");

        // 2. 用户发消息 -> 进入 Working 并标记会话已持久化
        let d3 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"只看最近一个commit就可以了"},"_meta":{"cognition.ai/clientMessageId":"u1","cognition.ai/timestamp":"2026-12-09T09:00:00Z"}}}"#,
        );
        assert_eq!(d3.phase, Some(AgyAgentPhase::Working));
        assert!(d3.turns_changed);
        assert_eq!(tracker.persisted_session_id(), Some("tabby-trilby"));
        assert_eq!(tracker.turns.len(), 1);
        assert_eq!(tracker.turns[0].prompt, "只看最近一个commit就可以了");

        // 3. 工具调用 -> 权限审批 -> 批准继续 -> ask_user_question -> 回答恢复
        let d_tool = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"tool_call","toolCallId":"tc-1","title":"bash","status":"pending"}}"#,
        );
        assert_eq!(d_tool.phase, Some(AgyAgentPhase::ToolUse));

        let d_perm = tracker.ingest_line(
            r#"{"method":"session/request_permission","params":{"toolCall":{"toolCallId":"tc-1"},"options":["allow","deny"]}}"#,
        );
        assert_eq!(d_perm.phase, Some(AgyAgentPhase::Reviewing));

        let d_run = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-1","title":"bash","status":"in_progress"}}"#,
        );
        assert_eq!(d_run.phase, Some(AgyAgentPhase::ToolUse));

        let d_ask = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"tool_call","toolCallId":"tc-ask","title":"ask_user_question","status":"pending","rawInput":{"questions":[{"question":"要包含合并提交吗？","options":["包含","排除"]}]}}}"#,
        );
        assert_eq!(d_ask.phase, Some(AgyAgentPhase::Reviewing));
        assert!(d_ask.turns_changed);
        assert_eq!(tracker.turns[0].asks.len(), 1);
        assert_eq!(tracker.turns[0].asks[0].status, AgyAskStatus::Pending);

        let d_ask_done = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-ask","title":"ask_user_question","status":"completed","rawOutput":{"type":"text","text":"User answered: 排除"}}}"#,
        );
        assert_eq!(d_ask_done.phase, Some(AgyAgentPhase::Working));
        assert_eq!(tracker.turns[0].asks[0].status, AgyAskStatus::Answered);

        // 4. 流式回复（保留 chunk 前导空格）+ 回合中引导（Steer）+ 双击 Esc 取消
        let d_c1 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hello"},"_meta":{"cognition.ai/streamingMessageId":"m1"}}}"#,
        );
        assert!(d_c1.turns_changed);
        let d_c2 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":" world"},"_meta":{"cognition.ai/streamingMessageId":"m1"}}}"#,
        );
        assert!(d_c2.turns_changed);
        assert_eq!(tracker.turns[0].response.as_deref(), Some("Hello world"));

        let d_steer = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"只要标题和哈希"},"_meta":{"cognition.ai/clientMessageId":"u2"}}}"#,
        );
        assert!(d_steer.turns_changed);
        assert_eq!(tracker.turns.len(), 2);

        let d_cancel = tracker.ingest_line(
            r#"{"cause":"cancelled","stats":{"modelLabel":"SWE-2 Flash Medium"}}"#,
        );
        assert_eq!(d_cancel.phase, Some(AgyAgentPhase::Idle));
        assert!(d_cancel.turn_stopped);
        assert_eq!(tracker.turns.len(), 2, "取消回合后世界线记录不应丢失");

        // 5. 标题同步与额度耗尽错误态（且后续 daemon idle 不覆盖 Error）
        let d_t1 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"session_info_update","title":"只看最近一个commit就可以了"}}"#,
        );
        assert_eq!(d_t1.title.as_deref(), Some("只看最近一个commit就可以了"));
        let d_t2 = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"session_info_update","title":"Inspect Latest Commit"}}"#,
        );
        assert_eq!(d_t2.title.as_deref(), Some("Inspect Latest Commit"));
        assert_eq!(tracker.title_updates, 2);

        let _ = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"session_info_update","_meta":{"cognition.ai/daemon/sessionStatus":{"held":true,"state":"working"}}}}"#,
        );
        let d_err = tracker.ingest_line(
            r#"{"cause":"quota_exhausted","stats":{"modelLabel":"SWE-2.1 Max"}}"#,
        );
        assert_eq!(d_err.phase, Some(AgyAgentPhase::Error));
        assert!(d_err.model_changed);
        assert_eq!(tracker.model_label.as_deref(), Some("SWE-2.1 Max"));

        let d_trailing_idle = tracker.ingest_line(
            r#"{"sessionId":"tabby-trilby","update":{"sessionUpdate":"session_info_update","_meta":{"cognition.ai/daemon/sessionStatus":{"held":false,"state":"idle"}}}}"#,
        );
        assert_eq!(d_trailing_idle.phase, None);
        assert_eq!(tracker.phase, Some(AgyAgentPhase::Error));

        // 6. 会话内 /new 切换到新 sessionId 时重置状态与世界线
        let d_switch = tracker.ingest_line(
            r#"{"sessionId":"fresh-session","update":{"sessionUpdate":"config_option_update","configOptions":[]}}"#,
        );
        assert!(d_switch.session_reset);
        assert!(tracker.turns.is_empty());
        assert_eq!(tracker.persisted_session_id(), None);
        assert!(!tracker.session_ready);
    }

    #[test]
    fn devin_wire_tracker_resume_replay_hydrates_turns_without_false_working() {
        let mut tracker = DevinWireTracker::new(Some("resumed-sid".into()));
        let d1 = tracker.ingest_line(
            r#"{"sessionId":"resumed-sid","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","currentValue":"swe-2-1","options":[{"value":"swe-2-1","name":"SWE-2.1"}]}]}}"#,
        );
        assert!(d1.model_changed);
        assert_eq!(tracker.persisted_session_id(), Some("resumed-sid"));

        // available_commands_update 到达前的历史回放只恢复 turns，不能误触发 Working
        let d2 = tracker.ingest_line(
            r#"{"sessionId":"resumed-sid","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"历史问题"},"_meta":{"cognition.ai/eventId":"e1","cognition.ai/timestamp":"2026-12-08T10:00:00Z"}}}"#,
        );
        assert_eq!(d2.phase, None);
        assert!(d2.turns_changed);

        let d3 = tracker.ingest_line(
            r#"{"sessionId":"resumed-sid","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"历史回复"},"_meta":{"cognition.ai/eventId":"e2","cognition.ai/timestamp":"2026-12-08T10:00:05Z"}}}"#,
        );
        assert_eq!(d3.phase, None);
        assert_eq!(tracker.turns.len(), 1);
        assert_eq!(tracker.turns[0].response.as_deref(), Some("历史回复"));

        let d4 = tracker.ingest_line(
            r#"{"sessionId":"resumed-sid","update":{"sessionUpdate":"available_commands_update","availableCommands":[]}}"#,
        );
        assert_eq!(d4.phase, Some(AgyAgentPhase::Idle));
    }

    #[test]
    fn devin_3000_16_log_fallback_patterns() {
        assert_eq!(
            parse_devin_log_line(
                "2026-12-09T09:12:31Z INFO chisel_acp_client: ACP agent child spawned and initialized",
                None
            ),
            (None, Some(AgyAgentPhase::Idle))
        );
        assert_eq!(
            parse_devin_log_line(
                "2026-12-09T09:12:40Z INFO chisel_core::translator: ask_user_question: eliciting answers from user",
                Some(AgyAgentPhase::Working)
            ),
            (None, Some(AgyAgentPhase::Reviewing))
        );
        assert_eq!(
            parse_devin_log_line(
                "2026-12-09T09:12:42Z INFO chisel_core::translator: Permission decision for tool exec: auto-approved by bypass mode",
                Some(AgyAgentPhase::Working)
            ),
            (None, Some(AgyAgentPhase::ToolUse))
        );
        assert_eq!(
            parse_devin_log_line(
                "2026-12-09T09:12:43Z INFO chisel_core::translator: Permission decision for tool list_dir: hidden tool auto-approved",
                Some(AgyAgentPhase::Working)
            ),
            (None, Some(AgyAgentPhase::ToolUse))
        );
        assert_eq!(
            parse_devin_log_line(
                "2026-12-09T09:12:45Z INFO chisel_core::translator: User rejected tool permission: exec",
                Some(AgyAgentPhase::Reviewing)
            ),
            (None, Some(AgyAgentPhase::Working))
        );
    }

    #[test]
    fn agy_quota_exhausted_error_overrides_background_task_and_recovers_cleanly() {
        let err_line = "E1209 17:20:45.087077   95543 errorreport.go:282] agent executor error: generating and executing: transport error (ResourceExhausted, HTTP 429): Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits.\n";
        let mut ctx = AgyWatcherContext::default();
        observe_agy_log_context(err_line, &mut ctx);
        assert!(ctx.turn_errored);
        assert_eq!(
            extract_agy_log_phase_signal(err_line, true),
            Some(AgyAgentPhase::Error)
        );

        // 即使仍有后台常驻任务（如 vite dev server，task_count=1），额度耗尽后也必须进入 Error 而非永久卡在 ToolUse
        let idle_with_bg_task = parse_agy_state_snapshot(
            r#"{"agent_state":"idle","task_count":1,"subagents":[]}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_agy_effective_state(&idle_with_bg_task, ctx),
            Some((AgyAgentPhase::Error, false))
        );

        // 带未审阅产物的 reviewing 快照同样应收敛到 Error
        let reviewing_artifact_bg = parse_agy_state_snapshot(
            r#"{"agent_state":"reviewing","artifact_count":2,"task_count":1,"subagents":[]}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_agy_effective_state(&reviewing_artifact_bg, ctx),
            Some((AgyAgentPhase::Error, false))
        );

        // 若仍有活跃子代理在跑，暂保持 ToolUse，子代理全部结束后再收敛为 Error
        let with_active_subagent = parse_agy_state_snapshot(
            r#"{"agent_state":"idle","task_count":1,"subagents":[{"name":"research","role":"Codebase Researcher","status":"running"}]}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_agy_effective_state(&with_active_subagent, ctx),
            Some((AgyAgentPhase::ToolUse, false))
        );

        // 若同一段日志中后续已有 streamGenerateContent 成功响应（如仅子代理报错但主代理恢复），不误判为 Error
        let recovered_chunk = format!(
            "{err_line}I1209 17:20:50.100 100 http_helpers.go:816] URL: https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse Trace: 0x1 ResponseID: req_ok\n"
        );
        assert_eq!(
            extract_agy_log_phase_signal(&recovered_chunk, true),
            Some(AgyAgentPhase::Working)
        );
        observe_agy_log_context(&recovered_chunk, &mut ctx);
        assert!(!ctx.turn_errored);
        assert_eq!(
            resolve_agy_effective_state(&idle_with_bg_task, ctx),
            Some((AgyAgentPhase::ToolUse, false))
        );

        // 再次报错后，用户切换模型并发出新消息时也清除错误态
        observe_agy_log_context(err_line, &mut ctx);
        assert!(ctx.turn_errored);
        observe_agy_log_context(
            "I1209 17:25:00.000 100 server.go:1] Forwarding user message to conversation bb0f16c2-aeb0-48ae-a77f-94b70b3975c7\n",
            &mut ctx,
        );
        assert!(!ctx.turn_errored);
    }

    #[test]
    fn reconcile_agy_turns_with_live_task_count_trims_stale_timers_and_oldest_tasks() {
        let make_task = |id: &str, short_id: &str, cmd: &str, started_at: i64| AgyBackgroundTask {
            id: id.to_string(),
            short_id: short_id.to_string(),
            command: cmd.to_string(),
            running: true,
            started_at: Some(started_at),
            status: Some("running".to_string()),
        };
        let mut turns = vec![
            AgyTurn {
                index: 1,
                prompt: "启动预览".into(),
                images: Vec::new(),
                prompt_timestamp: 1_000,
                response: None,
                response_timestamp: None,
                model: None,
                responses: Vec::new(),
                asks: Vec::new(),
                background_tasks: vec![
                    make_task("c/task-52", "52", "Timer: 20s, Prompt: check build", 1_000),
                    make_task("c/task-146", "146", "npx.cmd vite --config old", 2_000),
                ],
                ..Default::default()
            },
            AgyTurn {
                index: 2,
                prompt: "重启预览".into(),
                prompt_timestamp: 3_000,
                background_tasks: vec![make_task(
                    "c/task-161",
                    "161",
                    "npx.cmd vite --config web",
                    5_000,
                )],
                ..Default::default()
            },
        ];

        // live_task_count = None 时保持原状
        reconcile_agy_turns_with_live_task_count(&mut turns, None);
        assert!(turns[0].background_tasks[0].running);
        assert!(turns[0].background_tasks[1].running);
        assert!(turns[1].background_tasks[0].running);

        // live_task_count = Some(1) 时优先结算过期计时器与较旧的 vite，仅保留最新的 #161
        reconcile_agy_turns_with_live_task_count(&mut turns, Some(1));
        assert!(!turns[0].background_tasks[0].running);
        assert_eq!(turns[0].background_tasks[0].status.as_deref(), Some("completed"));
        assert!(!turns[0].background_tasks[1].running);
        assert_eq!(turns[0].background_tasks[1].status.as_deref(), Some("completed"));
        assert!(turns[1].background_tasks[0].running);
        assert_eq!(turns[1].background_tasks[0].status.as_deref(), Some("running"));

        // 即使一次性计时器启动时间较晚，超出 live_task_count 时仍优先被结算
        let mut timer_later = vec![AgyTurn {
            index: 1,
            prompt: "测试".into(),
            images: Vec::new(),
            prompt_timestamp: 1_000,
            response: None,
            response_timestamp: None,
            model: None,
            responses: Vec::new(),
            asks: Vec::new(),
            background_tasks: vec![
                make_task("c/task-1", "1", "npm run dev", 1_000),
                make_task("c/task-2", "2", "Timer: 10s, Prompt: ping", 9_000),
            ],
            ..Default::default()
        }];
        reconcile_agy_turns_with_live_task_count(&mut timer_later, Some(1));
        assert!(timer_later[0].background_tasks[0].running);
        assert!(!timer_later[0].background_tasks[1].running);
    }

    #[test]
    fn agy_prompt_editor_consumes_staged_prompt_preserving_prefix_and_rejects_second_run() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("jetski-prompt-123.txt");
        let stage = dir.path().join("session.prompt.stage");
        let ack = dir.path().join("session.prompt.ack");

        // 无暂存文件时视为用户手动触发，不修改目标文件。
        std::fs::write(&target, "existing draft").unwrap();
        assert!(!try_consume_staged_agy_prompt(&target, &stage, Some(&ack)).unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "existing draft");
        assert!(!ack.exists());

        // 有新鲜暂存文件时原子认领、保留已有草稿前缀并落盘 ack。
        std::fs::write(&target, "PREFIX_DRAFT ").unwrap();
        std::fs::write(&stage, "第一行\n第二行\n第三行").unwrap();
        assert!(try_consume_staged_agy_prompt(&target, &stage, Some(&ack)).unwrap());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "PREFIX_DRAFT 第一行\n第二行\n第三行"
        );
        assert!(ack.exists());
        assert_eq!(
            std::fs::read_to_string(&ack).unwrap().trim().parse::<u32>().unwrap(),
            std::process::id()
        );
        assert!(!stage.exists());

        // 同一暂存不会二次消费。
        assert!(!try_consume_staged_agy_prompt(&target, &stage, Some(&ack)).unwrap());
    }

    #[test]
    fn agy_prompt_abort_marker_suppresses_late_editor_once() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("s.prompt.stage");
        let abort = agy_prompt_abort_path(&stage);
        assert!(!consume_fresh_agy_prompt_abort(&stage));

        std::fs::write(&abort, b"abort").unwrap();
        assert!(consume_fresh_agy_prompt_abort(&stage));
        assert!(!abort.exists());
        assert!(!consume_fresh_agy_prompt_abort(&stage));
    }

    #[test]
    fn resolve_fallback_editor_parses_quoted_command_and_skips_self_recursion() {
        let (prog, args) =
            resolve_fallback_editor(Some(r#""C:\Program Files\Code\code.exe" --wait -n"#));
        assert_eq!(prog, r#"C:\Program Files\Code\code.exe"#);
        assert_eq!(args, vec!["--wait", "-n"]);

        // 包含自身 --agy-prompt-editor 标记时必须回退默认编辑器，防止无限递归。
        let (fallback, fallback_args) =
            resolve_fallback_editor(Some(r#""D:\Nova\nova.exe" --agy-prompt-editor"#));
        assert_eq!(fallback, if cfg!(windows) { "notepad.exe" } else { "vi" });
        assert!(fallback_args.is_empty());
    }

    #[test]
    fn agy_has_custom_editor_or_vim_setting_detects_editor_and_vim_modes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!agy_has_custom_editor_or_vim_setting(None));
        assert!(!agy_has_custom_editor_or_vim_setting(Some(dir.path())));

        std::fs::write(dir.path().join("settings.json"), r#"{"altScreenMode":"always"}"#).unwrap();
        assert!(!agy_has_custom_editor_or_vim_setting(Some(dir.path())));

        std::fs::write(dir.path().join("settings.json"), r#"{"editor":"code --wait"}"#).unwrap();
        assert!(agy_has_custom_editor_or_vim_setting(Some(dir.path())));

        std::fs::write(dir.path().join("settings.json"), r#"{"vimMode":true}"#).unwrap();
        assert!(agy_has_custom_editor_or_vim_setting(Some(dir.path())));

        std::fs::write(dir.path().join("settings.json"), r#"{"editorMode":"VIM"}"#).unwrap();
        assert!(agy_has_custom_editor_or_vim_setting(Some(dir.path())));
    }

    #[test]
    fn should_use_agy_prompt_editor_and_fast_multiline_chunks_respect_thresholds_and_utf8() {
        assert!(!should_use_agy_prompt_editor(""));
        assert!(!should_use_agy_prompt_editor("简短单行提问"));
        assert!(!should_use_agy_prompt_editor("第一行\n第二行"));
        assert!(should_use_agy_prompt_editor("第一行\n第二行\n第三行"));
        assert!(should_use_agy_prompt_editor(&"a".repeat(AGY_PROMPT_EDITOR_MIN_BYTES)));

        let chunks = encode_soft_multiline_chunks_fast("你好世界\r\n第二行\r第三行", 7);
        assert_eq!(
            chunks.iter().filter(|c| c.as_slice() == [0x1b, 0x0d]).count(),
            2
        );
        for chunk in &chunks {
            assert!(chunk.len() <= 7);
            if chunk.as_slice() != [0x1b, 0x0d] {
                assert!(std::str::from_utf8(chunk).is_ok());
            }
        }
        let flat: Vec<u8> = chunks.into_iter().flatten().collect();
        assert_eq!(
            String::from_utf8(flat).unwrap(),
            "你好世界\x1b\r第二行\x1b\r第三行"
        );
    }

    #[test]
    fn sanitize_and_bracketed_paste_chunks_preserve_utf8_and_strip_control_bytes() {
        assert_eq!(
            sanitize_terminal_prompt_text("a\x1b[31mb\x00\x03\x08\x15\x7fc\td\r\ne"),
            "a[31mbc\td\ne"
        );
        // 确认多字节中文字符不会被切碎，且首尾 bracketed paste 标记完整无拆断。
        let text = "中文测试🚀第一行\n第二行\x1b[32m绿色";
        let chunks = encode_bracketed_paste_chunks(text, 7);
        assert!(chunks.len() > 2);
        for chunk in &chunks {
            assert!(std::str::from_utf8(chunk).is_ok(), "chunk must stay valid UTF-8");
        }
        let flat: Vec<u8> = chunks.into_iter().flatten().collect();
        assert_eq!(
            String::from_utf8(flat).unwrap(),
            "\x1b[200~中文测试🚀第一行\n第二行[32m绿色\x1b[201~"
        );
    }

    #[test]
    fn classify_terminal_write_bytes_and_effective_submit_mode() {
        assert_eq!(classify_terminal_write_bytes(b"\x1b"), TerminalWriteByteKind::BareEsc);
        assert_eq!(classify_terminal_write_bytes(b"\x1b[I"), TerminalWriteByteKind::FocusReport);
        assert_eq!(classify_terminal_write_bytes(b"\x1b[O"), TerminalWriteByteKind::FocusReport);
        assert_eq!(classify_terminal_write_bytes(b"\x1b[12;40R"), TerminalWriteByteKind::ControlReply);
        assert_eq!(
            classify_terminal_write_bytes(b"\x1b]11;rgb:1414/1818/2121\x1b\\"),
            TerminalWriteByteKind::ControlReply
        );
        assert_eq!(classify_terminal_write_bytes(b"\x1b[?1;2c"), TerminalWriteByteKind::ControlReply);
        assert_eq!(classify_terminal_write_bytes(b"\x1b[A"), TerminalWriteByteKind::Other);
        assert_eq!(classify_terminal_write_bytes("你好".as_bytes()), TerminalWriteByteKind::Other);

        // Antigravity 空闲或蜂群停泊态下 Steer 自动降级为 Enter；运行中保持 Steer。
        assert_eq!(
            resolve_effective_submit_mode(TerminalPromptSubmitMode::Steer, true, Some(false)),
            TerminalPromptSubmitMode::Enter
        );
        assert_eq!(
            resolve_effective_submit_mode(TerminalPromptSubmitMode::Steer, true, Some(true)),
            TerminalPromptSubmitMode::Steer
        );
        assert_eq!(
            resolve_effective_submit_mode(TerminalPromptSubmitMode::Steer, true, None),
            TerminalPromptSubmitMode::Steer
        );
        assert_eq!(
            resolve_effective_submit_mode(TerminalPromptSubmitMode::Enter, true, Some(false)),
            TerminalPromptSubmitMode::Enter
        );
    }

    #[test]
    fn ensure_attachment_extension_normalizes_mobile_image_names_for_native_paste() {
        assert_eq!(ensure_attachment_extension("1000012345", "image/jpeg"), "1000012345.jpg");
        assert_eq!(ensure_attachment_extension("IMG.2026.12.20", "image/png"), "IMG.2026.12.20.png");
        assert_eq!(ensure_attachment_extension("photo.jfif", "image/jpeg"), "photo.jpg");
        assert_eq!(ensure_attachment_extension("IMG_001.HEIC", "image/jpeg"), "IMG_001.jpg");
        assert_eq!(ensure_attachment_extension("clipboard.svg+xml", "image/svg+xml"), "clipboard.svg");
        assert_eq!(ensure_attachment_extension("keep.jpeg", "image/jpeg"), "keep.jpeg");
        assert_eq!(ensure_attachment_extension("report.v2", "application/pdf"), "report.v2");
        assert_eq!(ensure_attachment_extension("report", "application/pdf"), "report.pdf");
    }

    #[test]
    fn save_remote_terminal_attachments_prefers_data_and_sniffs_image_magic_bytes() {
        use base64::Engine as _;
        let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01];
        let jpg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let dir = tempfile::tempdir().unwrap();
        let decoy = dir.path().join("decoy.txt");
        std::fs::write(&decoy, b"not an image").unwrap();
        let decoy_uri = format!(
            "file:///{}",
            decoy.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        );

        let saved = save_remote_terminal_attachments(vec![
            crate::threads::PromptImage {
                name: "IMG.2026.12.20".into(),
                mime_type: "application/octet-stream".into(),
                data: Some(base64::engine::general_purpose::STANDARD.encode(png)),
                uri: Some(decoy_uri),
                size: Some(png.len() as u64),
            },
            crate::threads::PromptImage {
                name: "1000012345".into(),
                mime_type: "".into(),
                data: Some(base64::engine::general_purpose::STANDARD.encode(jpg)),
                uri: None,
                size: Some(jpg.len() as u64),
            },
        ])
        .unwrap();

        assert_eq!(saved.len(), 2);
        assert!(is_agy_native_image_path(&saved[0]), "expected native PNG path, got {}", saved[0]);
        assert!(saved[0].ends_with("IMG.2026.12.20.png"));
        assert_eq!(std::fs::read(&saved[0]).unwrap(), png);
        assert!(is_agy_native_image_path(&saved[1]), "expected native JPG path, got {}", saved[1]);
        assert!(saved[1].ends_with("1000012345.jpg"));
        assert_eq!(std::fs::read(&saved[1]).unwrap(), jpg);

        for p in saved {
            if let Some(parent) = std::path::Path::new(&p).parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }
}
