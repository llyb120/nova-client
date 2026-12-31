mod visual_guard;
#[cfg(windows)]
mod agent_glow;
mod acp;
mod agent_config;
mod antigravity;
mod backend_migration;
mod jianlai;
mod jianlai_tools;
mod jianpu;
mod orchestrator;
mod vault;
mod layout;
mod tool_experience;
mod clipboard;
mod context_service;
mod gitwt;
mod vega_git;
mod vega;
mod http_stream;
pub mod image_generation;
mod browser;
pub mod automation_mcp;
mod automation_schema;
mod lyra;
mod lyra_complete;
mod model_cache;
mod meteor;
mod nova_tools_native;
mod nova_control;
mod path_env;
mod personal_bot;
mod bot_history;
mod bot_probe;
mod relay;
mod relay_socket;
mod remote;
mod schedule;
mod server;
pub(crate) mod settings;
mod signature;
mod skills;
mod sleep_inhibitor;
mod starlink;
mod storage;
mod sys_notify;
mod team_skills;
mod threads;
mod history_native;
mod thread_storage;
mod session_diagnostics;
mod time_machine;
mod updater;
mod usage;
mod workspace_files;
mod workspace_terminal;
#[cfg(windows)]
mod window_chrome;
#[cfg(windows)]
mod windows_shell_shim;

/// 临时会话目录的统一父目录名（前端据此识别并显示「临时会话」）
pub const SCRATCH_MARK: &str = "Nova-scratch";
/// Native global shortcut event for creating a new session.
const EV_NEW_SESSION_SHORTCUT: &str = "session-shortcut:new-session";
const EV_OPEN_UNREAD_SHORTCUT: &str = "session-shortcut:open-unread";
/// Native global double-Alt event for waking Nova and opening the session search modal.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const EV_OPEN_SEARCH_SHORTCUT: &str = "session-shortcut:open-search";

pub use path_env::init_process_path;
pub use server::configure_from_args as configure_server_mode;
pub use server::maybe_run_management_command as maybe_run_server_command;

use antigravity::AntigravityRuntime;
use relay::{RelayManager, Share};
use lyra::runtime::LyraRuntime;
use serde_json::{json, Value};
use settings::Settings;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Listener, Manager, State};
use threads::{
    now_ms, render_stage_context, session_cleanup_is_expired, AgentKind, Item, ProjectStore,
    PromptImage, RoamingStore, Thread, ThreadMeta, ThreadStore, ThreadTrashStore, Worktree,
    WorktreeRecord, WorktreeStore,
};

pub struct AppState {
    pub store: Mutex<ThreadStore>,
    /// token 用量台账（usage.json）：按实际请求增量累计，会话删除后仍保留。
    pub usage: Arc<Mutex<usage::UsageLedger>>,
    /// 自动清理会话的延迟删除回收站（thread-trash.json）。
    pub thread_trash: Mutex<ThreadTrashStore>,
    pub projects: Mutex<ProjectStore>,
    pub settings: Mutex<Settings>,
    /// 应用启动时读取的 Windows shell shim 开关；运行中改设置只会在下次重启时生效。
    pub windows_shell_shim_enabled: bool,
    pub backend_migration_errors: Vec<String>,
    pub roaming: Mutex<RoamingStore>,
    /// 已创建的 git worktree 记录（独立持久化，供设置面板手动清理）
    pub worktrees: Mutex<WorktreeStore>,
    /// Native resident tool service shared by external MCP clients. Lyra bypasses the
    /// socket and calls the same in-process engine directly.
    _context_service: context_service::ContextService,
    /// Lyra Rust 原生 agent 后端（进程内运行，不经 Node bridge）。
    pub lyra: Arc<LyraRuntime>,
    /// Google Antigravity CLI（`agy acp`）后端。
    pub antigravity: Arc<AntigravityRuntime>,
    /// Codex CLI 终端多账号、配额与模型目录管理器。
    pub codex_accounts: Arc<workspace_terminal::codex::accounts::CodexAccountManager>,
    pub terminals: workspace_terminal::TerminalManager,
    pub automation_mcp: Arc<automation_mcp::AutomationMcpManager>,
    pub relay: Arc<RelayManager>,
    pub config_dir: PathBuf,
    /// 用户最近一次操作的时间戳（ms）。前端把鼠标/键盘等交互节流上报到这里，
    /// 静默升级据此判断是否「一段时间没有操作」。
    pub last_activity_ms: Mutex<i64>,
    /// 前端当前打开的会话 id（None = 停在主页）。升级重启前写入恢复标记，重启后据此恢复显示。
    pub active_thread: Mutex<Option<String>>,
    /// 分屏中所有当前可见的会话 id 集合（含焦点列），用于并发推送实时流式更新。
    pub visible_threads: Mutex<HashSet<String>>,
    starlink_host: Arc<starlink::StarlinkHost>,
    /// 后端可用性检测结果（agent_kind → 是否可用）。
    pub backend_availability: Mutex<HashMap<String, bool>>,
    /// 编辑历史消息后正在后台 restore/fork、等待自动重发的会话。
    pub pending_prompt_restores: Mutex<HashSet<String>>,
    /// 仓库世界线的创建/恢复互斥；同一进程内禁止两个恢复事务交叉写文件。
    pub time_machine_lock: Mutex<()>,
    /// 有会话运行时阻止系统因空闲自动休眠；最后一个会话结束后自动释放。
    pub sleep_inhibitor: sleep_inhibitor::SleepInhibitor,
}

impl AppState {
    /// 判断指定会话当前是否在前台（焦点列或任意可见分屏列）展示，用于门控实时 `acp:update` 推送。
    pub fn is_thread_visible(&self, thread_id: &str) -> bool {
        if self.active_thread.lock().unwrap().as_deref() == Some(thread_id) {
            return true;
        }
        self.visible_threads.lock().unwrap().contains(thread_id)
            || self.starlink_host.is_thread_active_on_any_client(thread_id)
    }

    /// 某后端在设置里是否启用（关闭的后端不参与标题/分享等自动路由）。
    pub fn agent_enabled(&self, kind: &AgentKind) -> bool {
        let s = self.settings.lock().unwrap();
        match kind {
            AgentKind::Lyra => s.lyra_enabled,
            AgentKind::Antigravity => false, // 旧聊天后端不可重新启用；终端目录单独获取
            _ => false,
        }
    }

    /// 场景里按顺序可用的模型（跳过无效或已关闭的后端）；模型空串 = 后端默认模型。
    pub fn scene_models(&self, scene: settings::Scene) -> Vec<(AgentKind, String)> {
        if self.settings.lock().unwrap().simple_mode {
            return lyra_complete::load_config(&self.config_dir).ok()
                .and_then(|cfg| lyra::presets::server_scene_models(&cfg))
                .and_then(|scenes| scenes["lightweight"].as_str().map(|id| (AgentKind::Lyra, id.to_owned())))
                .into_iter().collect();
        }
        let targets = self.settings.lock().unwrap().scene_models.get(scene).to_vec();
        targets
            .into_iter()
            .filter_map(|t| AgentKind::from_str(t.agent_kind.trim()).map(|kind| (kind, t.model.trim().to_string())))
            .filter(|(kind, _)| self.agent_enabled(kind))
            .collect()
    }

    /// 自动模式里请求失败的模型自动排到场景末尾并落盘，通知前端同步（避免设置页回写旧顺序）。
    pub fn demote_scene_model(&self, app: &tauri::AppHandle, scene: settings::Scene, model: &str) {
        let scenes = {
            let mut settings = self.settings.lock().unwrap();
            if !settings.scene_models.demote(scene, model) {
                return;
            }
            settings.save(&self.config_dir);
            settings.scene_models.clone()
        };
        let _ = app.emit("settings:scene-models", scenes);
    }

    pub fn scene_model(&self, scene: settings::Scene) -> Result<(AgentKind, String), String> {
        self.scene_models(scene).into_iter().next().ok_or_else(|| {
            format!("「{}」场景没有可用模型，请在设置 → 场景模型中配置", scene.label())
        })
    }

    /// 轻量化场景里第一个指定了模型的 Lyra 项（Lyra 进程内辅助调用只认 Lyra 模型）。
    pub fn lyra_lightweight_model(&self) -> Option<String> {
        self.scene_models(settings::Scene::Lightweight)
            .into_iter()
            .find(|(kind, model)| *kind == AgentKind::Lyra && !model.is_empty())
            .map(|(_, model)| model)
    }

    /// 统一的会话标题生成入口：优先路由到设置里的轻量级模型。
    /// 未配置轻量级模型时只为 Lyra 会话使用默认模型，不启动旧后端。
    pub fn generate_title(
        &self,
        origin: &AgentKind,
        thread_id: String,
        prompt: String,
        fallback: String,
    ) {
        let (agent_raw, model) = self
            .scene_model(settings::Scene::Lightweight)
            .map(|(kind, model)| (kind.as_str().to_string(), model))
            .unwrap_or_default();
        if AgentKind::from_str(&agent_raw) == Some(AgentKind::Lyra)
            && self.agent_enabled(&AgentKind::Lyra)
        {
            self.lyra
                .generate_title_async(thread_id, prompt, fallback, model);
            return;
        }
        if agent_raw.is_empty()
            && origin == &AgentKind::Lyra
            && self.agent_enabled(&AgentKind::Lyra)
        {
            self.lyra
                .generate_title_async(thread_id, prompt, fallback, String::new());
            return;
        }
    }
}

pub(crate) fn is_running(state: &AppState, thread: &Thread) -> bool {
    if state
        .pending_prompt_restores
        .lock()
        .unwrap()
        .contains(&thread.id)
    {
        return true;
    }
    if thread.is_roaming_guest() {
        return state.relay.is_guest_running(&thread.id);
    }
    if thread.terminal_thread {
        return state.terminals.is_thread_running(&thread.id);
    }
    match thread.agent_kind {
        AgentKind::Lyra => state.lyra.is_running(&thread.id),
        _ => false,
    }
}

/// Historic lightweight/coding markers are inert. Keep the saved model and
/// conversation, including any in-flight history, without replaying a prompt.
fn explicit_desktop(thread: &Thread) -> bool {
    thread.auto_scene.as_deref().and_then(settings::Scene::parse) == Some(settings::Scene::Computer)
}

#[test]
fn retired_auto_threads_keep_history_and_model_without_routing() {
    let mut t = Thread::new(".".into(), AgentKind::Lyra, Some("local/chosen".into()), None, None, false);
    t.push_user("already dispatched".into(), vec![]);
    for scene in ["lightweight", "coding", "computer"] {
        t.auto_scene = Some(scene.into());
        let restored: Thread = serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        assert_eq!(explicit_desktop(&restored), scene == "computer");
        assert_eq!(restored.id, t.id);
        assert_eq!(restored.items.len(), 1);
        assert_eq!(restored.model, t.model);
    }
}

/// 工具调用方 → 会话：MCP 后端的 owner 为 `thread:<id>`；Lyra 的 owner 是以会话 id 结尾的归档目录。
pub(crate) fn owner_thread(state: &AppState, owner: &str) -> Option<String> {
    if let Some(id) = owner.strip_prefix("thread:") {
        return Some(id.into());
    }
    let session = Path::new(owner).file_name()?.to_str()?;
    let store = state.store.lock().unwrap();
    store.threads.iter().find(|t| t.acp_session_id.as_deref() == Some(session)).map(|t| t.id.clone())
}

pub(crate) fn running_by_id(state: &AppState, thread_id: &str) -> bool {
    let store = state.store.lock().unwrap();
    let Some(thread) = store.get(thread_id) else {
        return false;
    };
    is_running(state, thread)
}

fn is_starrable_thread(thread: &Thread) -> bool {
    thread.roaming_role.is_none()
}

fn is_normal_thread_for_auto_cleanup(thread: &Thread) -> bool {
    // 漫游会话（host 替别人执行 / guest 收看别人执行）与普通会话一样参与自动清理。
    // 仍豁免：经验训练会话和星标会话。运行中的会话由调用方另行排除。
    !thread.experience_thread && !thread.starred
}

fn is_hidden_auto_thread_expired(thread: &Thread, now: i64, hours: u32) -> bool {
    thread.employee_thread && thread_is_expired(thread.updated_at, now, hours)
}

fn thread_is_expired(updated_at: i64, now: i64, hours: u32) -> bool {
    session_cleanup_is_expired(updated_at, now, hours)
}

fn run_session_auto_cleanup(app: &tauri::AppHandle) -> usize {
    let state = app.state::<AppState>();
    let (enabled, hours) = {
        let settings = state.settings.lock().unwrap();
        (settings.session_auto_cleanup_enabled, settings.session_auto_cleanup_hours)
    };
    // 训练/世代演进功能已移除：遗留会话无法再执行，与自动清理开关无关，直接永久删除（含子会话）。
    let legacy: Vec<String> = state.store.lock().unwrap().threads.iter()
        .filter(|thread| thread.experience_thread).map(|thread| thread.id.clone()).collect();
    if !legacy.is_empty() {
        let deletable = collect_deletable_thread_ids(&state, legacy, false);
        remove_threads(app, &state, deletable);
    }
    let now = now_ms();
    // 隐藏后台会话（已移除的旧数字员工会话）：用户看不到也不会手动删，不受自动清理开关限制，
    // 按同一保留时长永久删除；运行中的会话由 collect_deletable_thread_ids 排除。
    let hidden: Vec<String> = state.store.lock().unwrap().threads.iter()
        .filter(|thread| is_hidden_auto_thread_expired(thread, now, hours))
        .map(|thread| thread.id.clone()).collect();
    if !hidden.is_empty() {
        let deletable = collect_deletable_thread_ids(&state, hidden, false);
        remove_threads(app, &state, deletable);
    }
    let permanently_removed = if enabled {
        state.thread_trash.lock().unwrap().purge_expired(now, hours)
    } else {
        Vec::new()
    };
    let (retained_session_ids, retained_thread_ids) = {
        let store = state.store.lock().unwrap();
        let trash = state.thread_trash.lock().unwrap();
        let sessions: HashSet<String> = store.threads.iter().filter_map(|thread| thread.acp_session_id.clone()).chain(trash.session_ids()).collect();
        let threads: HashSet<String> = store.threads.iter().map(|thread| thread.id.clone()).chain(trash.thread_ids()).chain(store.indexed_ids()).collect();
        (sessions, threads)
    };
    cleanup_lyra_session_files(
        &state.config_dir,
        &permanently_removed,
        &retained_session_ids,
    );
    // 不属于任何存活/回收站会话的衍生数据是垃圾，与「自动清理会话」开关无关，始终对账回收。
    sweep_derived_files(&state.config_dir, &retained_session_ids, &retained_thread_ids, now);
    state.store.lock().unwrap().cleanup_unused_scratch_dirs(
        &permanently_removed,
        &state.thread_trash.lock().unwrap(),
    );
    if !enabled {
        return 0;
    }
    let thread_ids = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|thread| {
                is_normal_thread_for_auto_cleanup(thread)
                    && thread_is_expired(thread.updated_at, now, hours)
            })
            .map(|thread| thread.id.clone())
            .collect()
    };
    let deletable = collect_deletable_thread_ids(&state, thread_ids, true);
    let threads:Vec<Thread>={
        let store=state.store.lock().unwrap();
        let Some(rows)=deletable.iter().map(|id|store.get(id).cloned()).collect::<Option<Vec<_>>>() else{return 0;};
        rows
    };
    if threads.is_empty() {
        return 0;
    }
    if let Err(error) = state
        .thread_trash
        .lock()
        .unwrap()
        .move_to_trash(threads, now)
    {
        eprintln!("[session-cleanup] 移入回收站失败：{error}");
        return 0;
    }
    remove_threads(app, &state, deletable).len()
}

static SESSION_CLEANUP_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub(crate) struct SessionCleanupGuard;

impl SessionCleanupGuard {
    pub(crate) fn try_acquire() -> Option<Self> {
        SESSION_CLEANUP_IN_FLIGHT
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        SESSION_CLEANUP_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// 清理含回收站整体重写、世界线 GC 与 session 文件扫描等重同步 IO，首次开启时可能积压
/// 大量过期会话：必须在后台 blocking 线程执行，且并发只允许一个实例（重复触发直接跳过）。
fn spawn_session_auto_cleanup(app: tauri::AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(_guard) = SessionCleanupGuard::try_acquire() else {
            return;
        };
        run_session_auto_cleanup(&app);
    });
}

/// 是否有任意会话正在运行（本地后端、漫游 guest、被别人漫游的 host 均算）。
/// 静默升级的前置条件之一：没有任何会话在跑才允许自动替换重启。
pub(crate) fn any_session_running(state: &AppState) -> bool {
    let store = state.store.lock().unwrap();
    store.threads.iter().any(|t| is_running(state, t))
}

pub(crate) async fn shutdown_agent_processes(state: &AppState) {
    state.automation_mcp.shutdown();
    state.lyra.shutdown();
    state.antigravity.shutdown();
}

#[tauri::command]
fn get_automation_mcp_status(state: tauri::State<'_, AppState>) -> automation_mcp::AutomationMcpStatus {
    let settings = state.settings.lock().unwrap().clone();
    state.automation_mcp.status(&settings)
}

#[tauri::command]
fn regenerate_automation_mcp_token(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> automation_mcp::AutomationMcpStatus {
    let next_token = uuid::Uuid::new_v4().to_string();
    let settings = {
        let mut s = state.settings.lock().unwrap();
        s.automation_mcp_token = next_token;
        s.save(&state.config_dir);
        s.clone()
    };
    state.automation_mcp.sync_from_settings(&settings);
    let _ = app.emit("settings:changed", settings.clone());
    state.automation_mcp.status(&settings)
}

fn agent_kind_for_thread(state: &AppState, thread_id: &str) -> Result<AgentKind, String> {
    let store = state.store.lock().unwrap();
    store
        .get(thread_id)
        .map(|t| t.agent_kind.clone())
        .ok_or_else(|| "线程不存在".into())
}

#[cfg(test)]
mod session_auto_cleanup_tests {
    use super::{
        cleanup_lyra_session_files,
        is_hidden_auto_thread_expired, is_normal_thread_for_auto_cleanup, is_starrable_thread, now_ms,
        sweep_orphan_lyra_session_files, thread_is_expired, tree_contains_starred_thread,
        AgentKind, Thread,
    };
    use std::collections::HashSet;

    #[test]
    fn thread_is_expired_only_after_the_configured_retention() {
        const HOUR_MS: i64 = 60 * 60 * 1000;
        let now = 10 * HOUR_MS;

        assert!(!thread_is_expired(now - 3 * HOUR_MS, now, 3));
        assert!(thread_is_expired(now - 3 * HOUR_MS - 1, now, 3));
        assert!(thread_is_expired(now - HOUR_MS - 1, now, 0));
    }

    #[test]
    fn thread_expiration_does_not_count_weekends() {
        use chrono::TimeZone;

        let friday = chrono::Local
            .with_ymd_and_hms(2026, 7, 17, 17, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let monday = chrono::Local
            .with_ymd_and_hms(2026, 7, 20, 9, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let tuesday = chrono::Local
            .with_ymd_and_hms(2026, 7, 21, 17, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();

        assert!(!thread_is_expired(friday, monday, 48));
        assert!(!thread_is_expired(friday, tuesday, 48));
        assert!(thread_is_expired(friday, tuesday + 1, 48));
    }

    #[test]
    fn special_threads_are_not_auto_cleanup_candidates() {
        let mut thread = Thread::new(String::new(), AgentKind::Lyra, None, None, None, false);
        assert!(is_normal_thread_for_auto_cleanup(&thread));

        thread.ephemeral = true;
        assert!(is_normal_thread_for_auto_cleanup(&thread));
        thread.starred = true;
        assert!(!is_normal_thread_for_auto_cleanup(&thread));
        thread.starred = false;
        thread.ephemeral = false;
        thread.experience_thread = true;
        assert!(!is_normal_thread_for_auto_cleanup(&thread));
        thread.experience_thread = false;
        let now = now_ms();
        thread.updated_at = now - 30 * 24 * 60 * 60 * 1000;
        assert!(!is_hidden_auto_thread_expired(&thread, now, 24));
        thread.employee_thread = true;
        assert!(is_hidden_auto_thread_expired(&thread, now, 24));
        thread.updated_at = now;
        assert!(!is_hidden_auto_thread_expired(&thread, now, 24));
        thread.employee_thread = false;
        // 漫游会话（两种角色）不豁免自动清理
        thread.roaming_role = Some("host".into());
        assert!(is_normal_thread_for_auto_cleanup(&thread));
        thread.roaming_role = Some("guest".into());
        assert!(is_normal_thread_for_auto_cleanup(&thread));
    }

    #[test]
    fn automation_session_uses_normal_cleanup_even_when_hidden() {
        let mut thread = Thread::new(String::new(), AgentKind::Lyra, None, Some("build".into()), None, false);
        thread.automation_scope = Some("chrome".into());
        let now = now_ms();
        thread.updated_at = now - 30 * 24 * 60 * 60 * 1000;
        assert!(!thread.visible_in_history(false));
        assert!(!is_hidden_auto_thread_expired(&thread, now, 24));
        assert!(is_normal_thread_for_auto_cleanup(&thread));
        thread.starred = true;
        assert!(!is_normal_thread_for_auto_cleanup(&thread));
    }

    #[test]
    fn roaming_guest_threads_cannot_be_starred() {
        let mut thread = Thread::new(String::new(), AgentKind::Lyra, None, None, None, false);
        assert!(is_starrable_thread(&thread));

        thread.roaming_role = Some("guest".into());
        assert!(!is_starrable_thread(&thread));
    }

    #[test]
    fn starred_descendant_protects_its_tree() {
        let tree = vec!["parent".to_string(), "child".to_string()];
        let starred = HashSet::from(["child".to_string()]);

        assert!(tree_contains_starred_thread(&tree, &starred));
    }

    #[test]
    fn removing_lyra_thread_cleans_its_session_files_only() {
        let data_dir = std::env::temp_dir().join(format!(
            "nova-lyra-session-cleanup-{}",
            uuid::Uuid::new_v4()
        ));
        let sessions = data_dir.join("alkaid").join("sessions");
        let tool_results = data_dir.join("alkaid").join("tool-results");
        std::fs::create_dir_all(tool_results.join("session-a")).unwrap();
        std::fs::create_dir_all(tool_results.join("session-b")).unwrap();
        for name in [
            "session-a.json",
            "session-a.slim.json",
            "session-a.pending.json",
            "session-a.pending.pending.tmp",
            "session-a.errors.jsonl",
            "session-b.json",
        ] {
            std::fs::create_dir_all(&sessions).unwrap();
            std::fs::write(sessions.join(name), "{}").unwrap();
        }
        let mut removed = Thread::new(String::new(), AgentKind::Lyra, None, None, None, false);
        removed.acp_session_id = Some("session-a".into());

        cleanup_lyra_session_files(
            &data_dir,
            std::slice::from_ref(&removed),
            &HashSet::from(["session-a".into()]),
        );
        assert!(sessions.join("session-a.json").exists());
        assert!(tool_results.join("session-a").exists());

        cleanup_lyra_session_files(&data_dir, &[removed], &HashSet::new());
        assert!(!sessions.join("session-a.json").exists());
        assert!(!sessions.join("session-a.slim.json").exists());
        assert!(!sessions.join("session-a.pending.json").exists());
        assert!(!sessions.join("session-a.pending.pending.tmp").exists());
        assert!(!sessions.join("session-a.errors.jsonl").exists());
        assert!(!tool_results.join("session-a").exists());
        assert!(sessions.join("session-b.json").exists());
        assert!(tool_results.join("session-b").exists());
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn auto_cleanup_sweeps_expired_orphan_lyra_session_files() {
        let data_dir = std::env::temp_dir().join(format!(
            "nova-lyra-session-sweep-{}",
            uuid::Uuid::new_v4()
        ));
        let sessions = data_dir.join("alkaid").join("sessions");
        let tool_results = data_dir.join("alkaid").join("tool-results");
        std::fs::create_dir_all(tool_results.join("lyra-orphan")).unwrap();
        std::fs::create_dir_all(tool_results.join("lyra-kept")).unwrap();
        for name in [
            "lyra-orphan.json",
            "lyra-orphan.slim.json",
            "lyra-orphan.pending.json",
            "lyra-orphan.pending.pending.tmp",
            "lyra-orphan.errors.jsonl",
            "lyra-kept.slim.json",
        ] {
            std::fs::create_dir_all(&sessions).unwrap();
            std::fs::write(sessions.join(name), "{}").unwrap();
        }
        let retained = HashSet::from(["lyra-kept".to_string()]);
        // 文件刚写入、mtime 未过期：孤儿也保留（刚启动的会话还没来得及回写 session id）。
        let now = now_ms();
        sweep_orphan_lyra_session_files(&data_dir, &retained, now, 1);
        assert!(sessions.join("lyra-orphan.json").exists());
        assert!(tool_results.join("lyra-orphan").exists());
        // 把 now 推到 8 天后：无论周几运行都跨过足够工作日，同一批文件全部过期。
        let later = now + 8 * 24 * 60 * 60 * 1000;
        sweep_orphan_lyra_session_files(&data_dir, &retained, later, 1);
        assert!(!sessions.join("lyra-orphan.json").exists());
        assert!(!sessions.join("lyra-orphan.slim.json").exists());
        assert!(!sessions.join("lyra-orphan.pending.json").exists());
        assert!(!sessions.join("lyra-orphan.pending.pending.tmp").exists());
        assert!(!sessions.join("lyra-orphan.errors.jsonl").exists());
        assert!(!tool_results.join("lyra-orphan").exists());
        assert!(sessions.join("lyra-kept.slim.json").exists());
        assert!(tool_results.join("lyra-kept").exists());
        std::fs::remove_dir_all(data_dir).unwrap();
    }
}

#[cfg(windows)]
fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn spawn_single_instance_focus_listener(app: &tauri::AppHandle) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    const FOCUS_EVENT: &str = "Local\\NovaDesktopFocusEvent";
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;

    let app = app.clone();
    std::thread::spawn(move || {
        let name = wide_null(FOCUS_EVENT);
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if event.is_null() {
            return;
        }
        loop {
            let wait = unsafe { WaitForSingleObject(event, INFINITE) };
            if wait != WAIT_OBJECT_0 {
                break;
            }
            if let Some(win) = app
                .get_window("main")
                .or_else(|| app.windows().into_values().next())
            {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }
        unsafe {
            CloseHandle(event);
        }
    });
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_global_session_shortcuts(app: &tauri::AppHandle) {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

    if server::is_headless() {
        return;
    }
    if let Err(error) = app.global_shortcut().unregister_all() {
        eprintln!("[shortcut] 清理全局快捷键失败：{error}");
    }

    let mut seen = HashSet::new();
    let state = app.state::<AppState>();
    // 剑谱：按一次开始录制、再按一次停止；不拉起 Nova 窗口，免得挡住要演示的应用。
    let jianpu = normalize_global_shortcut(&state.settings.lock().unwrap().jianpu_shortcut);
    if !jianpu.is_empty() && seen.insert(jianpu.to_ascii_lowercase()) {
        match jianpu.parse::<tauri_plugin_global_shortcut::Shortcut>() {
            Ok(shortcut) => if let Err(error) = app.global_shortcut().on_shortcut(shortcut, |_, _, event| {
                if event.state == ShortcutState::Pressed && !meteor::shortcut_recording() {
                    std::thread::spawn(jianpu::toggle_notify);
                }
            }) { eprintln!("[shortcut] 注册剑谱快捷键失败（{jianpu}）：{error}"); },
            Err(_) => eprintln!("[shortcut] 忽略无法注册的剑谱快捷键：{jianpu}"),
        }
    }
    let shortcuts = {
        let settings = state.settings.lock().unwrap();
        settings
            .session_shortcuts
            .iter()
            .filter(|shortcut| matches!(shortcut.action.as_str(), "newSession" | "openUnread"))
            .filter_map(|shortcut| {
                let keys = normalize_global_shortcut(&shortcut.keys);
                if keys.is_empty() || !seen.insert(keys.to_ascii_lowercase()) {
                    return None;
                }
                let parsed = match keys.parse::<tauri_plugin_global_shortcut::Shortcut>() {
                    Ok(value) => value,
                    Err(_) => {
                        eprintln!("[shortcut] 忽略无法注册的快捷键：{}", shortcut.keys);
                        return None;
                    }
                };
                Some((parsed, shortcut.action.clone()))
            })
            .collect::<Vec<_>>()
    };

    if shortcuts.is_empty() {
        return;
    }
    for (shortcut, action) in shortcuts {
        let label = shortcut.to_string();
        if let Err(error) = app
            .global_shortcut()
            .on_shortcut(shortcut, move |app, _shortcut, event| {
                if event.state == ShortcutState::Pressed {
                    // A global shortcut is often used while Nova is behind another window or
                    // minimized. Bring it back before delivering the event so the user can see
                    // the newly opened session page.
                    if let Some(window) = app
                        .get_window("main")
                        .or_else(|| app.windows().into_values().next())
                    {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                    let name = if action == "openUnread" {
                        EV_OPEN_UNREAD_SHORTCUT
                    } else {
                        EV_NEW_SESSION_SHORTCUT
                    };
                    let _ = app.emit(name, ());
                }
            })
        {
            eprintln!("[shortcut] 注册全局快捷键失败（{label}）：{error}");
        } else {
            eprintln!("[shortcut] 已注册全局快捷键：{label}");
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn normalize_global_shortcut(keys: &str) -> String {
    keys.split('+')
        .map(|part| {
            if part.trim().eq_ignore_ascii_case("meta") {
                "Super".to_string()
            } else {
                part.trim().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// 后端可用性检测完成事件：payload = { availability: { lyra: bool, codex: bool, ... } }
pub const EV_BACKENDS: &str = "backends:availability";

/// 发布各后端 CLI 可用性（Lyra 内置始终可用；Antigravity/Devin/Codex 仅按 PATH 解析，零成本不拉起进程）。
fn spawn_backend_availability_check(app: tauri::AppHandle) {
    let (agy_program, devin_program, codex_program) = {
        let state = app.state::<AppState>();
        let s = state.settings.lock().unwrap();
        let agy_trimmed = s.antigravity_path.trim();
        let agy = if agy_trimmed.is_empty() {
            "agy".to_string()
        } else {
            agy_trimmed.to_string()
        };
        let devin_trimmed = s.devin_path.trim();
        let devin = if devin_trimmed.is_empty() {
            "devin".to_string()
        } else {
            devin_trimmed.to_string()
        };
        (agy, devin, s.codex_cli_path.clone())
    };
    let agy_available = acp::resolve_program_on_path(&agy_program).is_some();
    let devin_available = acp::resolve_program_on_path(&devin_program).is_some();
    let codex_available = workspace_terminal::codex::resolve_program(&codex_program).is_ok();
    let result = HashMap::from([
        ("lyra".to_string(), true),
        ("antigravity".to_string(), agy_available),
        ("devin".to_string(), devin_available),
        ("codex".to_string(), codex_available),
    ]);
    *app.state::<AppState>().backend_availability.lock().unwrap() = result.clone();
    let _ = app.emit(EV_BACKENDS, json!({ "availability": result }));
}

/// 有终端菜单项开启「解除地区限制」时后台预生成 agy 补丁副本（原二进制不改动）。
/// 按源文件 (len, mtime) 指纹复用副本：已就绪时近乎零成本；agy 更新后自动生成新副本。
fn spawn_antigravity_unlock_patch(app: &tauri::AppHandle) {
    let (enabled, configured) = {
        let state = app.state::<AppState>();
        let s = state.settings.lock().unwrap();
        let enabled = s
            .terminal_menu_items
            .iter()
            .any(|item| item.unlock_region);
        (enabled, s.antigravity_path.clone())
    };
    if !enabled {
        return;
    }
    let cache_root = nova_data_dir(app).join("agy-unlocked");
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        match antigravity::unlock::prepare_configured_copy(&configured, &cache_root) {
            Ok(prepared) if prepared.state == antigravity::unlock::PatchState::PatchedNow => {
                let _ = app.emit(
                    acp::EV_LOG,
                    format!(
                        "[Antigravity] 已生成解除地区限制副本（{}）：{}",
                        prepared.path.display(),
                        prepared.details.join(", ")
                    ),
                );
            }
            Err(error) => {
                let _ = app.emit(
                    acp::EV_LOG,
                    format!("[Antigravity] 地区限制副本预生成失败：{error}"),
                );
            }
            _ => {}
        }
    });
}

/// 前端拉取后端可用性（启动早期事件可能已错过，用它兜底同步一次）。
/// 空 map = 尚未检测完成，前端此时先按「全部可用」显示，避免闪烁。
#[tauri::command]
fn get_backend_availability(state: State<'_, AppState>) -> HashMap<String, bool> {
    state.backend_availability.lock().unwrap().clone()
}

#[tauri::command]
fn list_threads(state: State<'_, AppState>) -> Vec<ThreadMeta> {
    thread_metas(&state)
}

/// 全部会话的 token 用量：总量 + 按天 + 按模型。`days` 为只算最近几天（含今天），
/// 不传或 null 表示全部。
/// 先把各会话还没入账的轮次增量并入台账再读累计值——会话之后被删除也不影响已花的量。
/// 异步命令：要等会话存储锁并遍历全部轮次，别卡住界面线程。
/// （异步命令带引用参数时必须返回 Result，这里的失败分支实际不会走到。）
#[tauri::command]
async fn usage_stats(state: State<'_, AppState>, days: Option<u32>) -> Result<usage::UsageStats, String> {
    let ids=state.store.lock().unwrap().threads.iter().map(|t|t.id.clone()).collect::<Vec<_>>();
    for id in ids {
        let turn_projection=state.store.lock().unwrap().usage_thread(&id);
        if let Some(row)=turn_projection{state.usage.lock().unwrap().account(&row);}
        tokio::task::yield_now().await;
    }
    let mut ledger=state.usage.lock().unwrap();
    let stats=ledger.stats(days);ledger.flush();Ok(stats)
}

/// 当前会话各轮用量的官方价合计。对不上价目就返回空，前端不把缺口显示成 $0。
#[tauri::command]
fn price_session(state: State<'_, AppState>, model: String, parts: Vec<usage::PricePart>) -> Option<f64> {
    if parts.len() > 4096 { return None; }
    state.usage.lock().unwrap_or_else(|error| error.into_inner()).price_parts(&model, &parts)
}

/// 按更新时间倒序返回命中会话及每个会话的前几条命中摘要；异步命令避免在主线程扫描全部历史。
#[tauri::command]
async fn search_threads(state: State<'_, AppState>, query: String) -> Result<Vec<threads::ThreadSearch>, String> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    enum Candidate {
        Hit(threads::ThreadSearch),
        Cli(threads::Thread),
    }
    let show_mcp = state.settings.lock().unwrap().show_automation_mcp_sessions;
    let config_dir = state.config_dir.clone();
    let candidates: Vec<Candidate> = {
        let store = state.store.lock().unwrap();
        let indexed=store.indexed_candidates(&query);
        let mut threads_sorted: Vec<&threads::Thread> = store.threads.iter()
            .filter(|t| !t.experience_thread && !t.employee_thread && t.visible_in_history(show_mcp))
            .collect();
        threads_sorted.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let mut out = Vec::new();
        let mut ready_hits = 0usize;
        for t in threads_sorted {
            if workspace_terminal::is_cli_terminal_thread(t) {
                out.push(Candidate::Cli(t.clone()));
            } else if indexed.as_ref().is_none_or(|ids|ids.contains(&t.id)) {
                if let Some(hit)=store.history_search(&t.id,&query,5){
                    out.push(Candidate::Hit(hit));ready_hits+=1;
                    if ready_hits>=50{break;}
                }
            }
        }
        out
    };
    tokio::task::spawn_blocking(move || {
        let mut cache = workspace_terminal::CliTurnsSearchCache::default();
        let mut results = Vec::new();
        for candidate in candidates {
            if results.len() >= 50 {
                break;
            }
            match candidate {
                Candidate::Hit(hit) => results.push(hit),
                Candidate::Cli(thread) => {
                    let turns = cache.turns_for_thread(&config_dir, &thread);
                    if let Some(hit) = threads::search_cli_thread(&thread, &turns, &query, 5) {
                        results.push(hit);
                    }
                }
            }
        }
        results
    })
    .await
    .map_err(|e| format!("搜索会话失败: {e}"))
}

fn thread_metas(state: &AppState) -> Vec<ThreadMeta> {
    // 会话自身没带 worktree 标注、但 cwd 正好是某条已知 worktree 工作目录时
    // （在项目选择器里直接选中 worktree 目录开的会话等），
    // 按 worktree 记录表现场补齐标注，避免左侧列表把 uuid 目录名当分组标题展示。
    let wt_by_path: HashMap<String, Worktree> = {
        let worktrees = state.worktrees.lock().unwrap();
        worktrees
            .worktrees
            .iter()
            .map(|w| {
                (
                    w.path.clone(),
                    Worktree {
                        repo: w.repo.clone(),
                        path: w.path.clone(),
                        branch: w.branch.clone(),
                    },
                )
            })
            .collect()
    };
    let show_mcp = state.settings.lock().unwrap().show_automation_mcp_sessions;
    let store = state.store.lock().unwrap();
    let mut metas: Vec<ThreadMeta> = store
        .threads
        .iter()
        .filter(|t| t.visible_in_history(show_mcp))
        .map(|t| ThreadMeta {
            id: t.id.clone(),
            title: t.title.clone(),
            cwd: t.cwd.clone(),
            agent_kind: t.agent_kind.clone(),
            model: t.model.clone(),
            created_at: t.created_at,
            updated_at: t.updated_at,
            running: is_running(&state, t),
            ephemeral: t.ephemeral,
            starred: t.starred,
            unread_turns: t.unread_turns,
            roaming_role: t.roaming_role.clone(),
            roaming_peer_name: t.roaming_peer_name.clone(),
            worktree: t
                .worktree
                .clone()
                .or_else(|| wt_by_path.get(&t.cwd).cloned()),
            experience_thread: t.experience_thread,
            employee_thread: t.employee_thread,
            subagent: t.subagent,
            terminal_thread: t.terminal_thread,
            terminal_config: t.terminal_config.clone(),
            agy_conversation_id: t.agy_conversation_id.clone(),
            devin_session_id: t.devin_session_id.clone(),
            codex_session_id: t.codex_session_id.clone(),
            parent_thread_id: t.parent_thread_id.clone(),
            stage_source_thread_id: t.stage_source_thread_id.clone(),
            auto_scene: t.auto_scene.clone(),
            personal_work: t.bot_work.is_some(),
            scheduled_task_id: t.scheduled_task_id.clone(),
            scheduled_task_name: t.scheduled_task_name.clone(),
            team_skills: t.team_skills.clone(),
        })
        .collect();
    metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    metas
}

#[tauri::command]
fn load_threads(state: State<'_, AppState>) -> (Vec<ThreadMeta>, Vec<Thread>) {
    let metas = thread_metas(&state);
    let store = state.store.lock().unwrap();
    let threads=metas.iter().filter_map(|m|store.get(&m.id).cloned()).collect();
    (metas, threads)
}

#[tauri::command]
fn get_thread(state: State<'_, AppState>, thread_id: String) -> Result<Thread, String> {
    let store = state.store.lock().unwrap();
    store
        .get(&thread_id)
        .cloned()
        .ok_or_else(|| "线程不存在".into())
}

#[tauri::command]
async fn get_thread_view(app:tauri::AppHandle,state:State<'_,AppState>,thread_id:String)->Result<Value,String>{
    {
        let store=state.store.lock().unwrap();
        store.get_metadata(&thread_id).filter(|t|!t.bot_brain).ok_or("会话不存在")?;
    }
    let assets=state.config_dir.join("thread-assets");
    tauri::async_runtime::spawn_blocking(move||{
        let state=app.state::<AppState>();
        let mut store=state.store.lock().unwrap();
        if let Some(page)=store.history_page(&thread_id,None)?{
            let metadata=store.owned_metadata(&thread_id).ok_or("会话不存在")?;
            drop(store);
            let mut view=serde_json::to_value(metadata).map_err(|e|e.to_string())?;
            let page=serde_json::to_value(page).map_err(|e|e.to_string())?;
            for (field,value) in page.as_object().ok_or("历史页无效")?{view[field]=value.clone();}
            Ok(view)
        }else{
            let thread=store.get(&thread_id).cloned().ok_or("会话不存在")?;
            drop(store);thread_storage::view(thread,&assets)
        }
    }).await.map_err(|e|e.to_string())?
}
#[tauri::command]
async fn get_thread_history_page(app:tauri::AppHandle,thread_id:String,before:i64,revision:String,direction:Option<String>)
    ->Result<nova_history_store::Page,String>{
    tauri::async_runtime::spawn_blocking(move||{
        if revision.len()>96{return Err(nova_history_store::STALE.into());}
        let state=app.state::<AppState>();let store=state.store.lock().unwrap();
        let cursor=nova_history_store::Cursor{before,revision};
        let page=match direction.as_deref(){
            None|Some("before")=>store.history_page(&thread_id,Some(cursor)),
            Some("after")=>store.history_page_after(&thread_id,cursor),
            _=>Err("无效历史翻页方向".into()),
        }?;
        page.ok_or_else(||nova_history_store::STALE.into())
    }).await.map_err(|e|e.to_string())?
}
#[tauri::command]
async fn get_thread_history_at(app:tauri::AppHandle,thread_id:String,item_id:u64)->Result<Option<nova_history_store::Page>,String>{
    tauri::async_runtime::spawn_blocking(move||{
        let state=app.state::<AppState>();let store=state.store.lock().unwrap();
        store.history_at(&thread_id,item_id)
    }).await.map_err(|e|e.to_string())?
}
#[tauri::command]
async fn get_thread_items(app:tauri::AppHandle,thread_id:String,mut item_ids:Vec<u64>)->Result<Vec<Value>,String>{
    if item_ids.len()>256{return Err("一次最多读取 256 条历史记录".into());}
    item_ids.sort_unstable();item_ids.dedup();
    tauri::async_runtime::spawn_blocking(move||{
        let state=app.state::<AppState>();
        let items=state.store.lock().unwrap().history_items(&thread_id,&item_ids)?;
        let assets=state.config_dir.join("thread-assets");
        items.into_iter().map(|item|thread_storage::view_item(item,&assets)).collect()
    }).await.map_err(|e|e.to_string())?
}

#[tauri::command]
async fn inspect_thread_context(state: State<'_, AppState>, thread_id: String) -> Result<Value, String> {
    // 要读整个会话文件再重算 token，放到阻塞线程里跑，不要占着 IPC 线程让界面一起卡。
    let thread = state.store.lock().unwrap().get(&thread_id).cloned();
    let (acp, project_memory_enabled) = {
        let settings = state.settings.lock().unwrap();
        (settings.context_compaction == settings::ContextCompaction::Acp, settings.project_memory_enabled)
    };
    let root = state.config_dir.join("alkaid").join("sessions");
    tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let empty = |reason: &str| json!({
            "emptyReason": reason,
            "systemPrompt": "",
            "prefix": [],
            "workspace": [],
        });
        let Some(thread) = thread else {
            return Ok(empty("还没有打开会话。"));
        };
        let Some(session_id) = thread.acp_session_id.clone() else {
            return Ok(empty("当前会话还没有模型上下文。"));
        };
        if !valid_lyra_session_id(&session_id) {
            return Err("会话 ID 无效".into());
        }
        let mut ctx = lyra::context::ContextWindow::load_for_inspect(&root, &session_id);
        if project_memory_enabled { ctx.load_project_memory(); }
        if acp { ctx.enable_acp(); }
        let messages = lyra::rollout::load_messages(&root, &session_id);
        let inspect = ctx.inspect(&messages);
        if inspect.system_prompt.is_empty() && inspect.prefix.is_empty() && inspect.workspace.is_empty() && inspect.project_memory.is_none() {
            return Ok(empty("当前会话还没有模型上下文。"));
        }
        serde_json::to_value(inspect).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn inspect_project_memory(state: State<'_, AppState>, thread_id: String) -> Result<Value, String> {
    if !state.settings.lock().unwrap().project_memory_enabled {
        return Ok(json!({"emptyReason":"项目记忆已关闭。", "frozen":[], "shallow":[], "shallowEntries":[]}));
    }
    // 快照可能带几十万 token 的代码区，反序列化同样不能占 IPC 线程。
    let thread = state.store.lock().unwrap().get(&thread_id).cloned();
    let store_dir = state.config_dir.join("alkaid").join("project-memory");
    tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let empty = |reason: &str| lyra::memory::ProjectMemoryInspect {
            empty_reason: Some(reason.to_string()),
            ..lyra::memory::ProjectMemoryInspect::default()
        };
        let Some(thread) = thread else {
            return serde_json::to_value(empty("还没有打开会话。")).map_err(|e| e.to_string());
        };
        if thread.cwd.trim().is_empty() {
            return serde_json::to_value(empty("当前会话没有工作目录。")).map_err(|e| e.to_string());
        }
        serde_json::to_value(lyra::memory::inspect_project(&store_dir, Path::new(&thread.cwd)))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 项目选择器里的一条最近项目。worktree 非空表示该目录其实是某次会话创建的
/// git worktree（目录名是随机 uuid），前端据此显示「仓库名 ⎇ 分支」而不是 uuid。
#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProjectEntry {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<ProjectWorktreeInfo>,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProjectWorktreeInfo {
    repo: String,
    branch: String,
}

fn local_project_entries(state: &AppState) -> Vec<ProjectEntry> {
    // 会话用过的目录也并入列表（此前由前端合并，挪到后端统一做标注/过滤）。
    // guest 漫游会话的 cwd 指向对方机器，不能当本地项目。
    let (guest_cwds, thread_cwds): (HashSet<String>, Vec<String>) = {
        let store = state.store.lock().unwrap();
        let guests = store
            .threads
            .iter()
            .filter(|t| t.is_roaming_guest())
            .map(|t| t.cwd.clone())
            .collect();
        let cwds = store
            .threads
            .iter()
            .filter(|t| !t.is_roaming_guest())
            .map(|t| t.cwd.clone())
            .filter(|c| !c.is_empty() && !c.contains(SCRATCH_MARK))
            .collect();
        (guests, cwds)
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut paths: Vec<String> = Vec::new();
    {
        let projects = state.projects.lock().unwrap();
        for p in projects.projects.iter() {
            if !guest_cwds.contains(p) && seen.insert(project_path_key(p)) {
                paths.push(p.clone());
            }
        }
    }
    for c in thread_cwds {
        if seen.insert(project_path_key(&c)) {
            paths.push(c);
        }
    }
    // worktree 标注：目录被删（remove_worktree / 手动清理）后 is_dir 过滤，项目条目随之消失
    let wt_by_path: HashMap<String, ProjectWorktreeInfo> = {
        let worktrees = state.worktrees.lock().unwrap();
        worktrees
            .worktrees
            .iter()
            .map(|w| {
                (
                    w.path.clone(),
                    ProjectWorktreeInfo {
                        repo: w.repo.clone(),
                        branch: w.branch.clone(),
                    },
                )
            })
            .collect()
    };
    paths
        .into_iter()
        .filter(|p| std::path::Path::new(p).is_dir())
        .map(|p| {
            let worktree = wt_by_path.get(&p).cloned();
            ProjectEntry { path: p, worktree }
        })
        .collect()
}

#[tauri::command]
fn list_projects(state: State<'_, AppState>) -> Vec<ProjectEntry> {
    local_project_entries(state.inner())
}

pub(crate) fn project_path_key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.trim().replace('/', "\\").trim_start_matches(r"\\?\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn match_existing_project_folders(projects: Vec<String>, folders: Vec<String>) -> Vec<String> {
    let projects: HashMap<String, String> = projects
        .into_iter()
        .map(|path| (project_path_key(&path), path))
        .collect();
    let mut seen = HashSet::new();
    folders
        .into_iter()
        .filter_map(|folder| {
            let key = project_path_key(folder.trim());
            if key.is_empty() || !seen.insert(key.clone()) {
                return None;
            }
            projects.get(&key).cloned()
        })
        .collect()
}

pub(crate) fn restrict_roaming_folders_to_projects(
    state: &AppState,
    folders: Vec<String>,
) -> Vec<String> {
    let projects = local_project_entries(state)
        .into_iter()
        .map(|project| project.path)
        .collect();
    match_existing_project_folders(projects, folders)
}

pub(crate) fn current_roaming_project_folders(state: &AppState) -> Vec<String> {
    let current = state.roaming.lock().unwrap().folders.clone();
    let folders = restrict_roaming_folders_to_projects(state, current.clone());
    if folders != current {
        let mut roaming = state.roaming.lock().unwrap();
        if roaming.folders == current {
            roaming.folders = folders.clone();
            roaming.save();
        }
    }
    folders
}

#[cfg(test)]
mod roaming_folder_selection_tests {
    use super::match_existing_project_folders;

    #[test]
    fn roaming_folders_only_keep_existing_projects() {
        let projects = vec!["/projects/alpha".to_string(), "/projects/beta".to_string()];
        let folders = vec![
            " /projects/alpha ".to_string(),
            "/tmp/arbitrary".to_string(),
            "/projects/alpha".to_string(),
        ];

        assert_eq!(
            match_existing_project_folders(projects, folders),
            vec!["/projects/alpha".to_string()]
        );
    }
}

#[tauri::command]
fn remove_project(app: tauri::AppHandle, state: State<'_, AppState>, cwd: String) {
    state.projects.lock().unwrap().remove(&cwd);
    state.relay.publish_folders();
    let _ = app.emit("projects:changed", json!({}));
}

fn clean_frontmatter_value(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn frontmatter_value(contents: &str, key: &str) -> Option<String> {
    let mut lines = contents.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            let value = clean_frontmatter_value(v);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn collect_skill_files(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let skill = dir.join("SKILL.md");
    if skill.is_file() {
        files.push(skill);
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name != ".system" {
            continue;
        }
        collect_skill_files(&path, depth - 1, files);
    }
}

fn list_skill_commands(
    roots: Vec<PathBuf>,
    fallback_description: &str,
    name_prefix: &str,
    input_prefix: &str,
) -> Vec<Value> {
    let mut files = Vec::new();
    for root in roots {
        collect_skill_files(&root, 4, &mut files);
    }

    let mut skills: HashMap<String, Value> = HashMap::new();
    for file in files {
        let Ok(contents) = std::fs::read_to_string(&file) else {
            continue;
        };
        let fallback = file
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let name = frontmatter_value(&contents, "name").unwrap_or(fallback);
        if name.is_empty() {
            continue;
        }
        let description = frontmatter_value(&contents, "description")
            .unwrap_or_else(|| fallback_description.to_string());
        let command_name = format!("{name_prefix}{name}");
        skills.entry(command_name.clone()).or_insert_with(|| {
            json!({
                "name": command_name,
                "description": description,
                "kind": "skill",
                "input": format!("{input_prefix}{name} ")
            })
        });
    }

    let mut values: Vec<_> = skills.into_values().collect();
    values.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });
    values
}

fn list_lyra_skill_commands(config_dir: &Path) -> Vec<Value> {
    list_skill_commands(
        vec![config_dir.join("alkaid").join("skills")],
        "Lyra skill",
        "skill:",
        "/skill:",
    )
}

#[cfg(test)]
mod slash_skill_command_tests {
    use super::*;

    #[test]
    fn lyra_skills_use_pi_slash_command_syntax() {
        let root = std::env::temp_dir().join(format!("nova-lyra-slash-{}", uuid::Uuid::new_v4()));
        let skill_dir = root.join("alkaid").join("skills").join("review");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\n",
        )
        .unwrap();

        let commands = list_lyra_skill_commands(&root);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0]["name"], "skill:review");
        assert_eq!(commands[0]["input"], "/skill:review ");
        assert_eq!(commands[0]["kind"], "skill");
        let _ = std::fs::remove_dir_all(root);
    }
}

/// worktree 工作目录的根：优先设置里的自定义路径，为空则回退应用数据目录下的 worktrees/。
fn worktree_base(state: &AppState) -> PathBuf {
    let custom = state
        .settings
        .lock()
        .unwrap()
        .worktree_dir
        .trim()
        .to_string();
    if custom.is_empty() {
        state.config_dir.join("worktrees")
    } else {
        PathBuf::from(custom)
    }
}

/// 校验 worktree 的分支参数（branch=新分支名，可空；base=基于的分支/提交）：
/// - branch 非空：走新建分支路径，需通过 git 合法性校验且不与已有分支冲突；
/// - branch 空：直接检出 base 指定的已有分支（不新建），base 必填且不能已被其它工作树检出。
/// 通过后返回 owned_branch（分支是否由 Nova 新建）。
fn precheck_worktree_branch(repo: &str, branch: &str, base: &str) -> Result<bool, String> {
    if branch.is_empty() {
        if base.is_empty() {
            return Err("请填写新分支名，或选择要直接使用的分支".into());
        }
        if let Some(at) = gitwt::branch_checked_out(repo, base) {
            return Err(format!(
                "分支「{base}」已在 {at} 检出，git 不允许同一分支同时检出到两个工作目录。请换一个分支或填写新分支名。"
            ));
        }
        return Ok(false);
    }
    if !gitwt::valid_branch(branch) {
        return Err(format!("分支名不合法：{branch}"));
    }
    if let Some(msg) = gitwt::branch_conflict(repo, branch) {
        return Err(msg);
    }
    Ok(true)
}

/// 同一仓库和分支已有 Nova 管理的 worktree 时直接复用，避免再次 `git worktree add`。
/// 分支已被 git 检出到链接工作树但 Nova 未登记（如外部手动 `git worktree add`）时，
/// 静默登记该工作目录并复用；检出目录是主工作区或已不存在时返回 None，由调用方报错。
/// 返回 (worktree, 是否为本次新登记)。
fn reuse_worktree(
    state: &AppState,
    repo: &str,
    branch: &str,
    thread_id: Option<String>,
    roaming: bool,
) -> Option<(Worktree, bool)> {
    if branch.is_empty() {
        return None;
    }
    let checked_out = gitwt::branch_checked_out(repo, branch)?;
    let mut store = state.worktrees.lock().unwrap();
    let record = store.worktrees.iter_mut().find(|record| {
        (record.repo == repo || Path::new(&record.path) == Path::new(repo))
            && record.branch == branch
            && Path::new(&record.path).is_dir()
            && Path::new(&record.path) == Path::new(&checked_out)
    });
    if let Some(record) = record {
        record.thread_id = thread_id;
        record.roaming = roaming;
        let worktree = Worktree {
            repo: record.repo.clone(),
            path: record.path.clone(),
            branch: record.branch.clone(),
        };
        store.save();
        return Some((worktree, false));
    }
    // 未登记：静默接管已存在的链接工作树（主工作区不接管）
    if Path::new(&checked_out) == Path::new(repo) || !Path::new(&checked_out).is_dir() {
        return None;
    }
    let worktree = Worktree {
        repo: repo.to_string(),
        path: checked_out.clone(),
        branch: branch.to_string(),
    };
    store.add(WorktreeRecord {
        id: uuid::Uuid::new_v4().to_string(),
        repo: repo.to_string(),
        path: checked_out,
        branch: branch.to_string(),
        thread_id,
        roaming,
        owned_branch: false,
        created_at: now_ms(),
    });
    Some((worktree, true))
}

/// 为 dir 所在 git 仓库创建一个 worktree 并登记到 WorktreeStore：
/// branch 非空 = 基于 base（空则 HEAD）新建分支；branch 空 = 直接检出 base 所选分支。
/// 返回 worktree 信息（含工作目录 path）；roaming=true 表示漫游 host 侧代建。
pub fn create_worktree_for(
    state: &AppState,
    dir: &str,
    branch: Option<&str>,
    base_branch: Option<&str>,
    thread_id: Option<String>,
    roaming: bool,
) -> Result<Worktree, String> {
    if !gitwt::is_repo(dir) {
        return Err(format!("不是 git 仓库，无法创建 worktree：{dir}"));
    }
    // worktree 操作统一从主工作区发起；若 dir 本身是目标链接 worktree，后续复用逻辑会直接采用它。
    let repo = gitwt::project_root(dir)?;
    let branch = branch.map(|s| s.trim()).unwrap_or("").to_string();
    // 基于哪个分支/提交创建（空 = 当前 HEAD，仅新建分支时允许为空）
    let base_branch = base_branch.map(|s| s.trim()).unwrap_or("").to_string();
    let requested_branch = if branch.is_empty() {
        &base_branch
    } else {
        &branch
    };
    if let Some((worktree, _adopted)) =
        reuse_worktree(state, &repo, requested_branch, thread_id.clone(), roaming)
    {
        return Ok(worktree);
    }
    let owned_branch = precheck_worktree_branch(&repo, &branch, &base_branch)?;
    // 展示/记录用的分支名：新建用新分支，直接检出用所选分支
    let display_branch = if owned_branch {
        branch.clone()
    } else {
        base_branch.clone()
    };
    let id = uuid::Uuid::new_v4().to_string();
    let root = worktree_base(state);
    std::fs::create_dir_all(&root).map_err(|e| format!("创建 worktree 根目录失败：{e}"))?;
    // 用 uuid 作目录名：分支名可能含「/」不适合直接做目录名
    let path_str = root.join(&id).to_string_lossy().to_string();
    gitwt::add(&repo, &path_str, &branch, &base_branch)?;
    state.worktrees.lock().unwrap().add(WorktreeRecord {
        id,
        repo: repo.clone(),
        path: path_str.clone(),
        branch: display_branch.clone(),
        thread_id,
        roaming,
        owned_branch,
        created_at: now_ms(),
    });
    Ok(Worktree {
        repo,
        path: path_str,
        branch: display_branch,
    })
}

#[tauri::command]
async fn reconnect_antigravity_account(webview: tauri::Webview, state: State<'_, AppState>, login: bool) -> Result<serde_json::Value, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.reconnect_account(login).await
}

#[tauri::command]
async fn list_antigravity_accounts(
    state: State<'_, AppState>,
) -> Result<antigravity::AntigravityAccountsSnapshot, String> {
    state.antigravity.list_accounts()
}

#[tauri::command]
async fn get_antigravity_quota(
    state: State<'_, AppState>,
    force: Option<bool>,
    account_id: Option<String>,
) -> Result<antigravity::AntigravityQuotaSnapshot, String> {
    let account_id = account_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    state
        .antigravity
        .get_quota_for_account(force.unwrap_or(false), account_id)
        .await
}

#[tauri::command]
async fn switch_antigravity_account(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<antigravity::runtime::AccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.switch_account(&account_id).await
}

#[tauri::command]
async fn login_antigravity_account(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    target_account_id: Option<String>,
) -> Result<antigravity::runtime::AccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .antigravity
        .login_account(target_account_id.as_deref())
        .await
}

#[tauri::command]
async fn sync_antigravity_account(
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<antigravity::runtime::AccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.sync_active_account().await
}

#[tauri::command]
async fn rename_antigravity_account(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
    label: String,
) -> Result<antigravity::AntigravityAccountsSnapshot, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.rename_account(&account_id, &label)
}

#[tauri::command]
async fn delete_antigravity_account(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<antigravity::AntigravityAccountsSnapshot, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.delete_account(&account_id)
}

#[tauri::command]
async fn export_antigravity_accounts(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
    path: String,
) -> Result<antigravity::AntigravityAccountsExportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .antigravity
        .export_accounts(&account_ids, std::path::Path::new(&path))
        .await
}

#[tauri::command]
async fn import_antigravity_accounts(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    path: String,
) -> Result<antigravity::AntigravityAccountsImportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .antigravity
        .import_accounts(std::path::Path::new(&path))
        .await
}

/// 导出账号为 JSON 文本：Starlink 下由 A 机负责写成自己的文件。
#[tauri::command]
async fn export_antigravity_accounts_content(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
) -> Result<antigravity::AntigravityAccountsContent, String> {
    workspace_terminal::require_main(&webview)?;
    let (result, content) = state.antigravity.export_accounts_content(&account_ids).await?;
    Ok(antigravity::AntigravityAccountsContent { result, content })
}

/// 从 JSON 文本导入（内容由 A 机从它自己的文件读出）。
#[tauri::command]
async fn import_antigravity_accounts_content(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    content: String,
) -> Result<antigravity::AntigravityAccountsImportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state.antigravity.import_accounts_content(&content).await
}

// ===== Codex CLI 多账号与实时配额管理 =====

#[tauri::command]
async fn list_codex_accounts(
    state: State<'_, AppState>,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsSnapshot, String> {
    state.codex_accounts.list_accounts()
}

#[tauri::command]
async fn get_codex_quota(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    force: Option<bool>,
    account_id: Option<String>,
) -> Result<workspace_terminal::codex::quota::CodexQuotaSnapshot, String> {
    let account_id = account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if !force.unwrap_or(false) {
        if let Some(cached) = state
            .codex_accounts
            .cached_quota(account_id.as_deref(), now_ms())
        {
            return Ok(cached);
        }
    }
    let configured_path = state.settings.lock().unwrap().codex_cli_path.clone();
    let program = workspace_terminal::codex::resolve_program(&configured_path)?;
    let codex_home = if let Some(ref acc_id) = account_id {
        let mgr = state.codex_accounts.clone();
        let id_owned = acc_id.clone();
        let home = tauri::async_runtime::spawn_blocking(move || {
            mgr.prepare_terminal_account_home(&id_owned)
        })
        .await
        .map_err(|e| e.to_string())??;
        Some(home)
    } else {
        None
    };
    let snap = workspace_terminal::codex::quota::fetch_codex_quota(
        &program,
        codex_home.as_deref(),
        account_id,
    )
    .await?;
    state
        .codex_accounts
        .ingest_quota_snapshot(snap.clone(), Some(&app));
    Ok(snap)
}

#[tauri::command]
async fn switch_codex_account(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    let mgr = state.codex_accounts.clone();
    tauri::async_runtime::spawn_blocking(move || mgr.switch_account(&account_id, Some(&app)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn login_codex_account(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    target_account_id: Option<String>,
) -> Result<workspace_terminal::codex::accounts::CodexAccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    let configured_path = state.settings.lock().unwrap().codex_cli_path.clone();
    let program = workspace_terminal::codex::resolve_program(&configured_path)?;
    state
        .codex_accounts
        .login_account(program, target_account_id, Some(app))
        .await
}

#[tauri::command]
async fn sync_codex_account(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<workspace_terminal::codex::accounts::CodexAccountSwitchOutcome, String> {
    workspace_terminal::require_main(&webview)?;
    let mgr = state.codex_accounts.clone();
    tauri::async_runtime::spawn_blocking(move || mgr.sync_active_account(Some(&app)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn rename_codex_account(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
    label: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsSnapshot, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .codex_accounts
        .rename_account(&account_id, &label, Some(&app))
}

#[tauri::command]
async fn delete_codex_account(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsSnapshot, String> {
    workspace_terminal::require_main(&webview)?;
    state.codex_accounts.delete_account(&account_id, Some(&app))
}

#[tauri::command]
async fn export_codex_accounts(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
    path: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsExportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .codex_accounts
        .export_accounts(&account_ids, std::path::Path::new(&path))
}

#[tauri::command]
async fn import_codex_accounts(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    path: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsImportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .codex_accounts
        .import_accounts(std::path::Path::new(&path), Some(&app))
}

#[tauri::command]
async fn export_codex_accounts_content(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsContent, String> {
    workspace_terminal::require_main(&webview)?;
    let (result, content) = state.codex_accounts.export_accounts_content(&account_ids)?;
    Ok(workspace_terminal::codex::accounts::CodexAccountsContent { result, content })
}

#[tauri::command]
async fn import_codex_accounts_content(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    content: String,
) -> Result<workspace_terminal::codex::accounts::CodexAccountsImportResult, String> {
    workspace_terminal::require_main(&webview)?;
    state
        .codex_accounts
        .import_accounts_content(&content, Some(&app))
}

#[tauri::command]
async fn create_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    cwd: String,
    agent_kind: Option<AgentKind>,
    model: Option<String>,
    mode: Option<String>,
    reasoning_effort: Option<String>,
    ephemeral: Option<bool>,
    worktree: Option<bool>,
    worktree_branch: Option<String>,
    worktree_base: Option<String>,
    parent_thread_id: Option<String>,
    auto_scene: Option<String>,
    bot_link: Option<personal_bot::SessionLink>,
    bot_brain: Option<bool>,
) -> Result<Thread, String> {
    let dir = std::path::Path::new(&cwd);
    if !dir.is_dir() {
        return Err(format!("目录不存在：{cwd}"));
    }
    // 未显式指定模式时落到设置中的默认会话模式
    let default_mode = {
        let s = state.settings.lock().unwrap();
        s.default_mode.clone()
    };
    if let Some(kind) = agent_kind.as_ref() {
        kind.ensure_not_retired_agy_chat()?;
    }
    let simple = state.settings.lock().unwrap().simple_mode;
    let (agent_kind, model, reasoning_effort) = if simple {
        let (kind, selected) = state.scene_model(settings::Scene::Lightweight)?;
        (kind, Some(selected), None)
    } else { (agent_kind.unwrap_or(AgentKind::Lyra), model, reasoning_effort) };
    if !agent_kind.is_supported() {
        return Err("该后端已移除，请选择其他后端".into());
    }
    let mut thread = Thread::new(
        cwd.clone(),
        agent_kind,
        model.filter(|s| !s.is_empty()),
        mode.filter(|s| !s.is_empty())
            .or(Some(default_mode).filter(|s| !s.is_empty())),
        reasoning_effort.filter(|s| !s.is_empty()),
        ephemeral.unwrap_or(false),
    );
    thread.parent_thread_id = parent_thread_id.filter(|id| !id.trim().is_empty());
    thread.bot_brain = bot_brain.unwrap_or(false);
    if !simple {
        if let Some(value) = auto_scene.as_deref().filter(|v| !v.trim().is_empty()) {
            if settings::Scene::parse(value) != Some(settings::Scene::Computer) {
                return Err("旧自动模式已停用，请手动选择模型或使用个人 Bot".into());
            }
            thread.auto_scene = Some("computer".into());
        }
    }
    if let Some(link) = &bot_link {
        link.identify(&mut thread)?;
        personal_bot::validate_chat(&state, &thread)?;
    }
    let branch = worktree_branch.as_deref().unwrap_or("").trim();
    let base = worktree_base.as_deref().unwrap_or("").trim();
    let worktree_requested = worktree.unwrap_or(false);
    if worktree_requested && !gitwt::is_repo(&cwd) {
        return Err(format!("不是 git 仓库，无法创建 worktree：{cwd}"));
    }
    let use_current = worktree_requested && gitwt::uses_current_checkout(&cwd, branch, base);
    if use_current {
        thread.push_system(
            format!("当前工作目录已在分支 {base}，直接使用，不创建 worktree"),
            "info",
        );
    }
    // 大仓库 `git worktree add` 很慢：会话先落库返回，就绪后再切换 cwd 并补发首条提示词。
    if worktree_requested && !use_current {
        let repo = gitwt::project_root(&cwd)?;
        let branch = branch.to_owned();
        let base = base.to_owned();
        let requested_branch = if branch.is_empty() { &base } else { &branch };
        if let Some((worktree, adopted)) = reuse_worktree(
            state.inner(),
            &repo,
            requested_branch,
            Some(thread.id.clone()),
            false,
        ) {
            thread.cwd = worktree.path.clone();
            thread.worktree = Some(worktree);
            thread.push_system(
                if adopted {
                    format!("已静默添加现有工作目录并切换：{}，开始执行", thread.cwd)
                } else {
                    "已复用现有 git worktree，开始执行".to_string()
                },
                "info",
            );
            {
                let mut store = state.store.lock().unwrap();
                personal_bot::insert_session(&mut store, &mut thread, bot_link.as_ref())?;
            }
            if !repo.contains(SCRATCH_MARK) {
                state.projects.lock().unwrap().touch(&repo);
                state.relay.publish_folders();
            }
            let _ = app.emit(acp::EV_THREADS, json!({}));
            return Ok(thread);
        }
        let owned_branch = precheck_worktree_branch(&repo, &branch, &base)?;
        let display_branch = if owned_branch {
            branch.clone()
        } else {
            base.clone()
        };
        let wt_id = uuid::Uuid::new_v4().to_string();
        let root = crate::worktree_base(state.inner());
        std::fs::create_dir_all(&root).map_err(|e| format!("创建 worktree 根目录失败：{e}"))?;
        let path_str = root.join(&wt_id).to_string_lossy().to_string();

        // 会话先落库返回：cwd 暂用源仓库（有效目录），worktree 记录最终路径。
        thread.worktree = Some(Worktree {
            repo: repo.clone(),
            path: path_str.clone(),
            branch: display_branch.clone(),
        });
        thread.push_system(
            if owned_branch {
                format!("⏳ 正在后台创建 git worktree（新分支 {display_branch}）…")
            } else {
                format!("⏳ 正在后台创建 git worktree（直接使用分支 {display_branch}）…")
            },
            "info",
        );
        let thread_id = thread.id.clone();
        {
            let mut store = state.store.lock().unwrap();
            personal_bot::insert_session(&mut store, &mut thread, bot_link.as_ref())?;
        }
        if !repo.contains(SCRATCH_MARK) {
            state.projects.lock().unwrap().touch(&repo);
            state.relay.publish_folders();
        }
        let _ = app.emit(acp::EV_THREADS, json!({}));

        // 后台执行耗时的 git worktree add，完成/失败回写会话并通知前端
        let app_bg = app.clone();
        std::thread::spawn(move || {
            let state = app_bg.state::<AppState>();
            match gitwt::add(&repo, &path_str, &branch, &base) {
                Ok(()) => {
                    state.worktrees.lock().unwrap().add(WorktreeRecord {
                        id: wt_id,
                        repo: repo.clone(),
                        path: path_str.clone(),
                        branch: display_branch.clone(),
                        thread_id: Some(thread_id.clone()),
                        roaming: false,
                        owned_branch,
                        created_at: now_ms(),
                    });
                    let item = {
                        let mut store = state.store.lock().unwrap();
                        let it = store.get_mut(&thread_id).map(|t| {
                            t.cwd = path_str.clone();
                            t.push_system("✅ worktree 就绪，开始执行".into(), "info")
                        });
                        store.save();
                        it
                    };
                    if let Some(it) = item {
                        let _ = app_bg.emit(
                            acp::EV_UPDATE,
                            json!({ "threadId": thread_id, "op": { "t": "upsert", "item": it } }),
                        );
                    }
                    let _ = app_bg.emit("acp:worktree-ready", json!({ "threadId": thread_id }));
                }
                Err(e) => {
                    let item = {
                        let mut store = state.store.lock().unwrap();
                        let it = store.get_mut(&thread_id).map(|t| {
                            // 失败：清 worktree 标记、cwd 回退到源仓库，避免指向不存在目录
                            t.worktree = None;
                            t.cwd = repo.clone();
                            t.push_system(format!("❌ 创建 worktree 失败：{e}"), "error")
                        });
                        store.save();
                        it
                    };
                    if let Some(it) = item {
                        let _ = app_bg.emit(
                            acp::EV_UPDATE,
                            json!({ "threadId": thread_id, "op": { "t": "upsert", "item": it } }),
                        );
                    }
                    let _ = app_bg.emit(
                        "acp:worktree-failed",
                        json!({ "threadId": thread_id, "error": e }),
                    );
                }
            }
            let _ = app_bg.emit(acp::EV_THREADS, json!({}));
        });

        return Ok(thread);
    }

    // 普通会话：直接落库；host 的 Stage 同步建立独立漫游路由。
    state.relay.inherit_roaming_stage(&mut thread)?;
    let project_dir = thread.cwd.clone();
    {
        let mut store = state.store.lock().unwrap();
        personal_bot::insert_session(&mut store, &mut thread, bot_link.as_ref())?;
    }
    state.relay.publish_roaming_stage(&thread);
    // 临时会话与 Bot 隐藏大脑会话不进入最近项目列表或侧栏
    if !thread.bot_brain {
        if !project_dir.contains(SCRATCH_MARK) {
            state.projects.lock().unwrap().touch(&project_dir);
            // 项目列表变化后同步广播，供在线用户漫游选择
            state.relay.publish_folders();
        }
        let _ = app.emit(acp::EV_THREADS, json!({}));
    }
    Ok(thread)
}

#[tauri::command]
async fn create_terminal_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    cwd: String,
    title: Option<String>,
    terminal_config: Option<threads::TerminalSessionConfig>,
    bot_link: Option<personal_bot::SessionLink>,
) -> Result<Thread, String> {
    let dir = std::path::Path::new(&cwd);
    if !dir.is_dir() {
        return Err(format!("目录不存在：{cwd}"));
    }
    let mut thread = Thread::new(cwd, AgentKind::Lyra, None, None, None, false);
    if let Some(link) = &bot_link {
        link.identify(&mut thread)?;
        personal_bot::validate_preset(&state.settings.lock().unwrap(), terminal_config.as_ref())?;
    }
    thread.terminal_thread = true;
    thread.terminal_config = terminal_config.map(|cfg| {
        let menu_item_id = cfg
            .menu_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if cfg.mode == settings::TerminalMenuMode::Antigravity {
            let agy_account_id = cfg
                .agy_account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            threads::TerminalSessionConfig {
                menu_item_id,
                mode: settings::TerminalMenuMode::Antigravity,
                bypass_permissions: cfg.bypass_permissions,
                model: cfg.model.trim().to_string(),
                agy_account_id,
                codex_account_id: None,
                unlock_region: cfg.unlock_region,
                init_command: String::new(),
                shell: String::new(),
                args: Vec::new(),
            }
        } else if cfg.mode == settings::TerminalMenuMode::Codex {
            let codex_account_id = cfg
                .codex_account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            threads::TerminalSessionConfig {
                menu_item_id,
                mode: settings::TerminalMenuMode::Codex,
                bypass_permissions: cfg.bypass_permissions,
                model: cfg.model.trim().to_string(),
                agy_account_id: None,
                codex_account_id,
                unlock_region: false,
                init_command: String::new(),
                shell: String::new(),
                args: Vec::new(),
            }
        } else if cfg.mode == settings::TerminalMenuMode::Devin {
            threads::TerminalSessionConfig {
                menu_item_id,
                mode: settings::TerminalMenuMode::Devin,
                bypass_permissions: cfg.bypass_permissions,
                model: cfg.model.trim().to_string(),
                agy_account_id: None,
                codex_account_id: None,
                unlock_region: false,
                init_command: String::new(),
                shell: String::new(),
                args: Vec::new(),
            }
        } else {
            threads::TerminalSessionConfig {
                menu_item_id,
                mode: settings::TerminalMenuMode::Command,
                bypass_permissions: cfg.bypass_permissions,
                model: String::new(),
                agy_account_id: None,
                codex_account_id: None,
                unlock_region: cfg.unlock_region,
                init_command: cfg.init_command.replace("\r\n", "\n"),
                shell: cfg.shell.trim().to_string(),
                args: cfg.args.into_iter().filter(|a| !a.is_empty()).collect(),
            }
        }
    });
    let is_antigravity_mode = thread
        .terminal_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == settings::TerminalMenuMode::Antigravity);
    let is_devin_mode = thread
        .terminal_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == settings::TerminalMenuMode::Devin);
    let is_codex_mode = thread
        .terminal_config
        .as_ref()
        .is_some_and(|cfg| cfg.mode == settings::TerminalMenuMode::Codex);
    if let Some(config) = thread.terminal_config.as_mut().filter(|cfg| cfg.mode == settings::TerminalMenuMode::Antigravity) {
        if let Some(chosen_id) = config.agy_account_id.clone() {
            if bot_link.is_some() {
                let antigravity = state.antigravity.clone();
                let verified = tauri::async_runtime::spawn_blocking(move || {
                    antigravity.list_accounts().map(|snap| {
                        snap.accounts.iter().any(|acc| acc.id == chosen_id)
                            || snap.active_account_id.as_deref() == Some(chosen_id.as_str())
                    })
                }).await.map_err(|e| e.to_string())??;
                if !verified {
                    return Err("所选 Antigravity 账号不可用，请重新确认账号后再试".into());
                }
            }
        } else {
            let antigravity = state.antigravity.clone();
            config.agy_account_id = Some(tauri::async_runtime::spawn_blocking(move || {
                antigravity.current_terminal_account_id()
            }).await.map_err(|e| e.to_string())??);
        }
    }
    if let Some(config) = thread.terminal_config.as_mut().filter(|cfg| cfg.mode == settings::TerminalMenuMode::Codex) {
        if config.codex_account_id.is_none() {
            let codex_accounts = state.codex_accounts.clone();
            let app_clone = app.clone();
            if let Ok(Ok(Some(acc_id))) = tauri::async_runtime::spawn_blocking(move || {
                codex_accounts.resolve_or_sync_current_terminal_account(Some(&app_clone))
            })
            .await
            {
                config.codex_account_id = Some(acc_id);
            }
        }
    }
    thread.title = match title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => custom.to_string(),
        None if is_antigravity_mode => "Antigravity".to_string(),
        None if is_devin_mode => "Devin".to_string(),
        None if is_codex_mode => "Codex".to_string(),
        None => {
            let init_cmd = thread
                .terminal_config
                .as_ref()
                .map(|cfg| cfg.init_command.clone())
                .unwrap_or_else(|| state.settings.lock().unwrap().terminal_init_command.clone());
            let first_line = init_cmd
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("");
            if first_line.is_empty() {
                "终端".to_string()
            } else {
                let mut truncated: String = first_line.chars().take(24).collect();
                if first_line.chars().count() > 24 {
                    truncated.push('…');
                }
                format!("终端 · {truncated}")
            }
        }
    };
    {
        let worktrees = state.worktrees.lock().unwrap();
        if let Some(wt) = worktrees.worktrees.iter().find(|w| w.path == thread.cwd) {
            thread.worktree = Some(Worktree {
                repo: wt.repo.clone(),
                path: wt.path.clone(),
                branch: wt.branch.clone(),
            });
        }
    }
    let project_dir = thread
        .worktree
        .as_ref()
        .map(|wt| wt.repo.clone())
        .unwrap_or_else(|| thread.cwd.clone());
    {
        let mut store = state.store.lock().unwrap();
        personal_bot::insert_session(&mut store, &mut thread, bot_link.as_ref())?;
    }
    if !project_dir.contains(SCRATCH_MARK) {
        state.projects.lock().unwrap().touch(&project_dir);
        state.relay.publish_folders();
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(thread)
}

#[tauri::command]
fn create_stage_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    source_thread_id: String,
    inherit_source_model: bool,
) -> Result<Thread, String> {
    let (cwd, source_id, source_agent_kind, source_model, source_worktree, source_is_terminal) = {
        let store = state.store.lock().unwrap();
        let source = store.get(&source_thread_id).ok_or("源会话不存在")?;
        (
            source.cwd.clone(),
            source.id.clone(),
            source.agent_kind.clone(),
            source.model.clone(),
            source.worktree.clone(),
            source.terminal_thread,
        )
    };
    let (agent_kind, model) = if inherit_source_model && !source_is_terminal {
        (source_agent_kind, source_model)
    } else {
        // Stage 只用轻量化场景的模型；终端源会话无真实 AI 模型配置时同样回退到轻量化场景。
        let (kind, model) = state.scene_model(settings::Scene::Lightweight)?;
        (kind, Some(model).filter(|m| !m.is_empty()))
    };
    if !state.agent_enabled(&agent_kind) {
        return Err(format!("Stage 模型后端 {} 已关闭", agent_kind.label()));
    }
    let mut thread = Thread::new(cwd, agent_kind, model, Some("build".into()), None, false);
    // 源会话在 worktree 中执行时，新会话沿用同一 worktree（cwd 已指向其工作目录），
    // 补齐标注以便前端显示分支标记并正确归属 worktree 分组。
    thread.worktree = source_worktree;
    thread.parent_thread_id = Some(source_id.clone());
    thread.stage_source_thread_id = Some(source_id);
    thread.title = "[Stage] 新会话".into();
    state.relay.inherit_roaming_stage(&mut thread)?;
    {
        let mut store = state.store.lock().unwrap();
        store.threads.push(thread.clone());
        store.save();
    }
    state.relay.publish_roaming_stage(&thread);
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(thread)
}

/// 为「不使用项目」的会话新建一个空的临时目录
#[tauri::command]
fn scratch_dir() -> Result<String, String> {
    let name = format!(
        "{}-{}",
        chrono::Local::now().format("%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..4]
    );
    let dir = std::env::temp_dir().join(SCRATCH_MARK).join(name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
fn directory_exists(path: String) -> bool {
    Path::new(path.trim()).is_dir()
}

/// 资源管理器复制的文件绝对路径。Ctrl+Shift+V 粘贴路径用；WebView2 的 JS 剪贴板通常拿不到。
#[tauri::command]
fn clipboard_file_paths() -> Vec<String> {
    clipboard::file_paths()
}

/// 读取系统剪贴板中的位图截图（CF_DIB/CF_DIBV5 转 PNG），作为 WebView2 粘贴事件的兜底。
#[tauri::command]
fn clipboard_image() -> Option<PromptImage> {
    let bytes = clipboard::image_png()?;
    use base64::Engine as _;
    let size = bytes.len() as u64;
    Some(PromptImage {
        name: "粘贴的图片.png".into(),
        mime_type: "image/png".into(),
        data: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        uri: None,
        size: Some(size),
    })
}

/// 判断目录是否 git 仓库：前端据此决定「在 worktree 中执行」开关是否可用。
/// git 探测涉及进程启动和磁盘访问，必须离开 Tauri 命令线程，避免选择项目时卡住界面。
#[tauri::command]
async fn is_git_repo(path: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || gitwt::is_repo(&path))
        .await
        .unwrap_or(false)
}

/// worktree「基于分支」下拉的数据：当前分支 + 本地分支列表
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BranchList {
    current: String,
    branches: Vec<String>,
}

/// 列出目录所在 git 仓库的本地分支 + 当前分支（本地会话的「基于分支」下拉用）
#[tauri::command]
fn list_branches(path: String) -> Result<BranchList, String> {
    let branches = gitwt::list_branches(&path)?;
    let current = gitwt::current_branch(&path);
    Ok(BranchList { current, branches })
}

/// guest：请求对端某目录的本地分支列表（漫游会话的「基于分支」下拉，用对方仓库分支）。
/// 结果经 relay:peer-branches 事件异步回传前端。
#[tauri::command]
fn request_peer_branches(state: State<'_, AppState>, peer_token: String, folder: String) {
    state.relay.request_peer_branches(peer_token, folder);
}

/// 列出所有已创建的 worktree 记录（设置面板手动管理用）
#[tauri::command]
fn list_worktrees(state: State<'_, AppState>) -> Vec<WorktreeRecord> {
    let mut list = state.worktrees.lock().unwrap().list();
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    list
}

/// 移除一条 worktree：删除工作目录（best-effort），可选连同分支一起删，最后清掉记录。
/// git 操作 best-effort：目录可能已被手动删/移动，不阻断记录清理。
/// 属于该工作目录的会话历史一并删除（目录都没了，留着只会指向不存在的路径）；
/// 有会话正在运行时拒绝移除，避免拔掉正在执行的 agent 的工作目录。
#[tauri::command]
fn remove_worktree(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    delete_branch: bool,
) -> Result<(), String> {
    let rec = state
        .worktrees
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or("worktree 记录不存在")?;
    // 归属判定：会话工作目录就是该 worktree 目录，或会话的 worktree 标注指向它
    let doomed: Vec<String> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|t| {
                t.cwd == rec.path || t.worktree.as_ref().is_some_and(|w| w.path == rec.path)
            })
            .map(|t| t.id.clone())
            .collect()
    };
    if doomed.iter().any(|tid| running_by_id(&state, tid)) {
        return Err("该 worktree 关联的会话正在运行，请先停止再移除".into());
    }
    let _ = gitwt::remove(&rec.repo, &rec.path);
    // 直接检出用户已有分支的 worktree（owned_branch=false）不删分支：那不是 Nova 建的
    if delete_branch && rec.owned_branch {
        let _ = gitwt::delete_branch(&rec.repo, &rec.branch);
    }
    state.worktrees.lock().unwrap().remove(&id);
    if !doomed.is_empty() {
        remove_threads(&app, &state, doomed);
    }
    // worktree 目录没了，项目列表里对应条目也要跟着消失（可能曾被当项目选择过）
    state.projects.lock().unwrap().remove(&rec.path);
    state.relay.publish_folders();
    let _ = app.emit("projects:changed", json!({}));
    let _ = app.emit("worktrees:changed", json!({}));
    Ok(())
}

/// worktree 会话：把该会话的分支合并到目标分支。
/// 合并在「检出了目标分支的工作树」里执行（目标未被任何工作树检出时，先在主仓库检出它）。
/// 干净合并直接完成；出现冲突时**不回滚**，把冲突现场交给该会话的 AI 解决并完成合并提交。
/// 返回 "merged"（已合并）或 "conflict"（有冲突，已交给 AI 处理）。
#[tauri::command]
async fn merge_worktree_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    target_branch: String,
) -> Result<String, String> {
    let target = target_branch.trim().to_string();
    if target.is_empty() {
        return Err("请选择目标分支".into());
    }
    let (wt, agent_kind, is_guest) = {
        let store = state.store.lock().unwrap();
        let t = store.get(&thread_id).ok_or("会话不存在")?;
        (
            t.worktree.clone().ok_or("该会话没有关联 worktree")?,
            t.agent_kind.clone(),
            t.is_roaming_guest(),
        )
    };
    agent_kind.ensure_not_retired_agy_chat()?;
    if is_guest || wt.path.is_empty() {
        return Err("漫游会话的 worktree 在对方机器上，无法在本机合并".into());
    }
    if running_by_id(&state, &thread_id) {
        return Err("会话正在运行，请先等它完成或手动停止，再合并".into());
    }
    if target == wt.branch {
        return Err("目标分支不能是 worktree 自己的分支".into());
    }
    // worktree 里有未提交改动 → 这些改动不会进入合并，先提醒用户处理，避免「合并了却少东西」。
    if !gitwt::is_clean(&wt.path)? {
        return Err(format!(
            "worktree 中还有未提交的改动（分支 {}）。请先让会话里的 AI 提交这些改动，再合并。",
            wt.branch
        ));
    }
    // 合并须在检出了目标分支的工作树里执行：已检出的直接用；未检出的在主仓库切过去（需干净）。
    let merge_dir = match gitwt::branch_checked_out(&wt.repo, &target) {
        Some(dir) => {
            if !gitwt::is_clean(&dir)? {
                return Err(format!(
                    "目标分支「{target}」检出在 {dir}，但该工作树有未提交改动。请先提交或暂存，再合并。"
                ));
            }
            dir
        }
        None => {
            if !gitwt::is_clean(&wt.repo)? {
                return Err(format!(
                    "需要先在主仓库检出目标分支「{target}」，但主工作区有未提交改动。请先提交或暂存，再合并。"
                ));
            }
            gitwt::checkout(&wt.repo, &target)?;
            wt.repo.clone()
        }
    };
    // git merge 可能较慢（大仓库），放到阻塞线程池执行
    let merge_dir2 = merge_dir.clone();
    let branch = wt.branch.clone();
    let merge_result =
        tauri::async_runtime::spawn_blocking(move || gitwt::merge(&merge_dir2, &branch))
            .await
            .map_err(|e| format!("合并任务异常：{e}"))?;
    match merge_result {
        Ok(()) => {
            let item = {
                let mut store = state.store.lock().unwrap();
                let it = store.get_mut(&thread_id).map(|t| {
                    t.push_system(
                        format!("✅ 已将分支 {} 合并到 {target}（{merge_dir}）", wt.branch),
                        "info",
                    )
                });
                store.save();
                it
            };
            if let Some(item) = item {
                let _ = app.emit(
                    acp::EV_UPDATE,
                    json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
                );
            }
            Ok("merged".into())
        }
        Err(e) => {
            if !gitwt::has_conflicts(&merge_dir) {
                // 非冲突性失败（如网络/对象损坏）：确保不留半截合并现场
                gitwt::merge_abort(&merge_dir);
                return Err(format!("合并失败：{e}"));
            }
            // 有冲突：保留现场，交给该会话的 AI 解决并完成合并提交。
            let prompt = format!(
                "我刚在目录 {merge_dir} 执行了 `git merge {}`（把你这个 worktree 的分支合并到 {target}），出现了合并冲突，合并尚未提交。请你解决全部冲突并完成这次合并：\n\
                 1. 用 `git -C \"{merge_dir}\" status` 与 `git -C \"{merge_dir}\" diff` 查看冲突文件与两边改动；\n\
                 2. 逐个冲突文件结合两边改动的意图正确合并（不要无脑取单边，除非确认另一边的改动已无意义）；\n\
                 3. 解决后在该目录 `git add` 全部冲突文件并 `git commit` 完成合并（用默认合并提交信息即可）；\n\
                 4. 最后简要汇报每处冲突你是如何取舍的。\n\
                 注意：不要 rebase、不要强制推送、不要改动与本次冲突无关的内容。",
                wt.branch
            );
            match agent_kind {
                AgentKind::Lyra => {
                    let mgr = state.lyra.clone();
                    tauri::async_runtime::spawn(async move {
                        mgr.run_prompt(thread_id, prompt, vec![]).await;
                    });
                }
                _ => {
                    return Err("此会话的后端已移除，请先切换后端再处理合并冲突".into());
                }
            }
            Ok("conflict".into())
        }
    }
}

/// 检查更新：返回 { current, latest, hasUpdate, staged, size }
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<Value, String> {
    updater::check(&app).await
}

/// 静默下载并暂存更新（进度走 update:progress 事件），不替换、不重启。
/// 已暂存同版本则直接返回 ready，避免重复下载。
#[tauri::command]
async fn download_staged_update(app: tauri::AppHandle) -> Result<Value, String> {
    updater::download_and_stage(app).await
}

/// 应用已暂存的更新：替换 exe 并重启
#[tauri::command]
async fn apply_staged_update(
    app: tauri::AppHandle,
    open_bot_ids: Option<Vec<String>>,
) -> Result<(), String> {
    updater::apply_staged(app, open_bot_ids).await
}

/// 前端上报用户活动：记录最近操作时间、焦点会话与当前分屏中所有可见会话，
/// 供静默升级判定空闲、恢复会话以及多列分屏并发流式推送使用。
#[tauri::command]
fn report_activity(
    state: State<'_, AppState>,
    thread_id: Option<String>,
    visible_thread_ids: Option<Vec<String>>,
) {
    *state.last_activity_ms.lock().unwrap() = now_ms();
    {
        let mut visible = state.visible_threads.lock().unwrap();
        visible.clear();
        if let Some(ids) = visible_thread_ids {
            for id in ids {
                if !id.is_empty() {
                    visible.insert(id);
                }
            }
        }
        if let Some(ref tid) = thread_id {
            if !tid.is_empty() {
                visible.insert(tid.clone());
            }
        }
    }
    *state.active_thread.lock().unwrap() = thread_id;
}

/// 前端在可靠主题已经写入 DOM 后调用；窗口此前始终隐藏，避免启动时露出默认底色。
#[tauri::command]
fn show_main_window(app: tauri::AppHandle) {
    updater::restore_window_on_launch(&app);
}

/// 同步原生窗口（WM_ERASEBKGND / 类画刷 / DWM）与 WebView2 的背景色，避免改变窗口尺寸或最大化/还原时露出白色默认底色闪烁。
#[tauri::command]
fn set_window_background_color(app: tauri::AppHandle, r: u8, g: u8, b: u8) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_background_color(Some(tauri::window::Color(r, g, b, 255)));
        #[cfg(windows)]
        window_chrome::update_background_color(&win, r, g, b);
    }
}

/// 最小化主窗口：Windows 上走原生 `WM_SYSCOMMAND(SC_MINIMIZE)` 绕过 tao `apply_diff` 的闪动与二次 ShowWindow。
#[tauri::command]
fn minimize_window(window: tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(windows)]
    {
        window_chrome::minimize(&window)
    }
    #[cfg(not(windows))]
    {
        window.minimize().map_err(|e| e.to_string())
    }
}

/// 切换主窗口最大化/还原：Windows 上走原生 `WM_SYSCOMMAND` 绕过 tao `apply_diff` 的白屏闪动。
#[tauri::command]
async fn toggle_window_maximize(window: tauri::WebviewWindow) -> Result<bool, String> {
    #[cfg(windows)]
    {
        window_chrome::toggle_maximize(window).await
    }
    #[cfg(not(windows))]
    {
        let next = !window.is_maximized().map_err(|e| e.to_string())?;
        if next {
            window.maximize().map_err(|e| e.to_string())?;
        } else {
            window.unmaximize().map_err(|e| e.to_string())?;
        }
        window.is_maximized().map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
fn pack_screen_point_lparam(x: i32, y: i32) -> isize {
    (((y as i16 as u16 as u32) << 16) | (x as i16 as u16 as u32)) as usize as isize
}

#[cfg(windows)]
unsafe fn release_window_mouse_capture(
    hwnd: windows_sys::Win32::Foundation::HWND,
    pt: windows_sys::Win32::Foundation::POINT,
) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetGUIThreadInfo, GetWindowThreadProcessId, WindowFromPoint, GA_ROOT,
        GUITHREADINFO,
    };

    let _ = ReleaseCapture();
    let cursor_hwnd = WindowFromPoint(pt);
    if cursor_hwnd.is_null() || GetAncestor(cursor_hwnd, GA_ROOT) != hwnd {
        return;
    }
    let my_tid = GetCurrentThreadId();
    let child_tid = GetWindowThreadProcessId(cursor_hwnd, std::ptr::null_mut());
    if child_tid == 0 || child_tid == my_tid {
        return;
    }
    let mut gui: GUITHREADINFO = std::mem::zeroed();
    gui.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    if GetGUIThreadInfo(child_tid, &mut gui) != 0
        && !gui.hwndCapture.is_null()
        && AttachThreadInput(my_tid, child_tid, 1) != 0
    {
        let _ = ReleaseCapture();
        let _ = AttachThreadInput(my_tid, child_tid, 0);
    }
}

#[cfg(windows)]
unsafe fn win_start_window_drag(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, IsIconic, IsWindow, PostMessageW,
        SendMessageW, SetForegroundWindow, HTCAPTION, SM_SWAPBUTTON, WM_CANCELMODE,
        WM_NCLBUTTONDOWN,
    };

    if hwnd.is_null() || IsWindow(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return false;
    }
    let primary_vk = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
        VK_RBUTTON
    } else {
        VK_LBUTTON
    } as i32;
    if (GetAsyncKeyState(primary_vk) as u16 & 0x8000) == 0 {
        return false;
    }
    let mut pt = POINT { x: 0, y: 0 };
    if GetCursorPos(&mut pt) == 0 {
        return false;
    }
    let _ = SendMessageW(hwnd, WM_CANCELMODE, 0, 0);
    release_window_mouse_capture(hwnd, pt);
    if GetForegroundWindow() != hwnd {
        let _ = SetForegroundWindow(hwnd);
    }
    PostMessageW(
        hwnd,
        WM_NCLBUTTONDOWN,
        HTCAPTION as usize,
        pack_screen_point_lparam(pt.x, pt.y),
    ) != 0
}

#[cfg(all(test, windows))]
#[test]
fn pack_screen_point_lparam_preserves_signed_coordinates() {
    for (x, y) in [(0, 0), (1280, 24), (-1920, -1080), (-1, 500)] {
        let packed = pack_screen_point_lparam(x, y) as u32;
        let unpacked_x = (packed & 0xFFFF) as u16 as i16 as i32;
        let unpacked_y = ((packed >> 16) & 0xFFFF) as u16 as i16 as i32;
        assert_eq!((unpacked_x, unpacked_y), (x, y));
    }
}

/// 开始原生窗口拖动：绕过 tao 把栈地址当 lParam 传入、ReleaseCapture 失败中止与子窗口捕获残留的问题。
#[tauri::command]
fn start_window_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(windows)]
    {
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        window
            .run_on_main_thread(move || unsafe {
                win_start_window_drag(hwnd as windows_sys::Win32::Foundation::HWND);
            })
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        window.start_dragging().map_err(|e| e.to_string())
    }
}

/// 读取并清除「升级重启前正在查看的会话」标记，返回需要自动恢复打开的会话 id。
/// 普通启动返回 null；仅升级（手动/静默）重启后才会返回上次的会话。
#[tauri::command]
fn take_restore_thread(app: tauri::AppHandle) -> Option<String> {
    updater::take_restore_thread(&app)
}

/// 读取并清除「升级重启前打开的本机 Bot」标记。
/// 普通启动返回 null；桌面端升级重启返回上次打开的 Bot ID 列表（空数组表示更新前已关闭）。
#[tauri::command]
fn take_restore_bots(app: tauri::AppHandle) -> Option<Vec<String>> {
    updater::take_restore_bots(&app)
}

/// 前端启动时查询待签身份；无专属身份返回 null。每次启动（含升级重启）都签。
#[tauri::command]
fn signature_pending(app: tauri::AppHandle) -> Option<signature::SignatureIdentity> {
    let state = app.state::<AppState>();
    let settings = state.settings.lock().unwrap();
    signature::identity_for_token(&settings.relay_token)
}

fn expand_thread_tree_ids(state: &AppState, roots: &[String]) -> Vec<String> {
    let store = state.store.lock().unwrap();
    let mut seen: HashSet<String> = roots.iter().cloned().collect();
    let mut changed = true;
    while changed {
        changed = false;
        for t in &store.threads {
            if let Some(parent) = &t.parent_thread_id {
                if seen.contains(parent) && seen.insert(t.id.clone()) {
                    changed = true;
                }
            }
        }
    }
    seen.into_iter().collect()
}

#[tauri::command]
fn delete_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<(), String> {
    let delete_ids = expand_thread_tree_ids(&state, std::slice::from_ref(&thread_id));
    if delete_ids.iter().any(|id| running_by_id(&state, id)) {
        return Err("会话树中有运行中的会话，请先停止".into());
    }
    remove_threads(&app, &state, delete_ids);
    Ok(())
}

fn tree_contains_starred_thread(tree: &[String], starred_thread_ids: &HashSet<String>) -> bool {
    tree.iter().any(|id| starred_thread_ids.contains(id))
}

/// 过滤掉运行中的会话树，按需保留含星标节点的完整树，返回可安全移除的完整树 id 集合。
fn collect_deletable_thread_ids(
    state: &AppState,
    thread_ids: Vec<String>,
    preserve_starred: bool,
) -> Vec<String> {
    let starred_thread_ids: HashSet<String> = if preserve_starred {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|thread| thread.starred)
            .map(|thread| thread.id.clone())
            .collect()
    } else {
        HashSet::new()
    };
    let roots: Vec<String> = thread_ids
        .into_iter()
        .filter(|id| !running_by_id(&state, id))
        .collect();
    let mut delete_set: HashSet<String> = HashSet::new();
    for root in roots {
        if delete_set.contains(&root) {
            continue;
        }
        let tree = expand_thread_tree_ids(&state, std::slice::from_ref(&root));
        if tree.iter().any(|id| running_by_id(&state, id)) {
            continue;
        }
        if preserve_starred && tree_contains_starred_thread(&tree, &starred_thread_ids) {
            continue;
        }
        delete_set.extend(tree);
    }
    delete_set.into_iter().collect()
}

pub(crate) fn valid_lyra_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

pub(crate) fn cleanup_lyra_session_files(
    data_dir: &Path,
    removed: &[Thread],
    retained_session_ids: &HashSet<String>,
) {
    let session_root = data_dir.join("alkaid").join("sessions");
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    let session_ids: HashSet<&str> = removed
        .iter()
        .filter(|thread| thread.agent_kind == AgentKind::Lyra)
        .filter_map(|thread| thread.acp_session_id.as_deref())
        .filter(|id| valid_lyra_session_id(id) && !retained_session_ids.contains(*id))
        .collect();
    for id in session_ids {
        for file_name in [
            format!("{id}.json"),
            format!("{id}.slim.json"),
            format!("{id}.pending.json"),
            format!("{id}.pending.pending.tmp"),
            format!("{id}.jsonl"),
            format!("{id}.context.json"),
            format!("{id}.context.json.tmp"),
            format!("{id}.errors.jsonl"),
        ] {
            let path = session_root.join(file_name);
            if let Err(error) = std::fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "[threads] 清理 Lyra session 文件 {} 失败：{error}",
                        path.display()
                    );
                }
            }
        }
        let tool_results = tool_results_root.join(id);
        if let Err(error) = std::fs::remove_dir_all(&tool_results) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "[threads] 清理 Lyra session 工具结果 {} 失败：{error}",
                    tool_results.display()
                );
            }
        }
    }
}

/// 从 session 文件名还原 session id；只识别 Lyra 自己写的几类文件（含中断轨迹
/// checkpoint 的原子写入临时文件），其余（logs/ 目录、未知文件）一律不动。
pub(crate) fn lyra_session_file_id(name: &str) -> Option<&str> {
    [
        ".pending.pending.tmp",
        ".slim.json",
        ".pending.json",
        ".context.json.tmp",
        ".context.json",
        ".errors.jsonl",
        ".jsonl",
        ".json",
    ]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .filter(|id| valid_lyra_session_id(id))
}

pub(crate) fn file_is_expired(path: &Path, now: i64, hours: u32) -> bool {
    let modified_ms = path
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok());
    modified_ms.is_some_and(|ms| session_cleanup_is_expired(ms, now, hours))
}

/// 已移除功能留在数据目录里的文件（当前代码不再读写）：旧 bridge/上下文服务、浏览器录制、Cursor 记忆等。
fn remove_legacy_data(dir: &Path) {
    for name in ["browser-records", "browser-plans", "browser-runtime", "cursor-slim-memory", "alkaid/context-learning"] {
        let _ = std::fs::remove_dir_all(dir.join(name));
    }
    const FILES: [&str; 10] = [
        "alkaid-bridge.mjs", "claude-bridge.mjs", "codebuddy-bridge.cjs", "codex-bridge.mjs", "cursor-bridge.mjs",
        "opencode-bridge.cjs", "nova-context-service.mjs", "nova-tools-napi.node", "nova-tools-napi.no-index.backup.node", "photon_rs_bg.wasm",
    ];
    for path in std::fs::read_dir(dir.join("runtime")).into_iter().flatten().flatten().map(|entry| entry.path()) {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        if FILES.contains(&name) || (name.starts_with("context-service-") && name.ends_with(".ready")) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// 衍生文件对账：定向清理只覆盖「本次删除」的会话，退出时丢弃的临时会话、崩溃和旧版本遗留靠这里收尾。
/// 无法对应到会话的缓存按闲置时间回收，删掉后按需重建。
fn sweep_derived_files(data_dir: &Path, sessions: &HashSet<String>, threads: &HashSet<String>, now: i64) {
    const GRACE_HOURS: u32 = 24;
    const WEEK: u32 = 24 * 7;
    // 整份世界线索引要完整解析：启动时跑一次，之后每天至多一次。
    static LAST_SWEEP: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let last = LAST_SWEEP.load(Ordering::Relaxed);
    if last != 0 && now - last < i64::from(GRACE_HOURS) * 3_600_000 {
        return;
    }
    LAST_SWEEP.store(now, Ordering::Relaxed);
    sweep_orphan_lyra_session_files(data_dir, sessions, now, GRACE_HOURS);
    time_machine::retain_threads_data(data_dir, threads);
    // Lyra 的截图在其 tool-results 下随会话删除；其它客户端及旧版平铺的截图无法对应到会话。
    sweep_expired_entries(&data_dir.join("browser-shots"), now, WEEK);
    sweep_expired_entries(&data_dir.join("desktop-shots"), now, WEEK);
    // Legacy：回收已移除 Devin 后端遗留的连接启动目录；仍被占用时删除失败并跳过。
    sweep_expired_entries(&data_dir.join("runtime").join("devin-mcp"), now, WEEK);
    // 代码索引按工作目录建立，临时目录/worktree 会话删除后不再使用；常用仓库被回收只是下次重建。
    sweep_expired_entries(&data_dir.join("codemap-v3-native"), now, WEEK);
}

/// 删除长期未修改的直接子项；目录要求自身及其直接子项都已过期。
pub(crate) fn sweep_expired_entries(dir: &Path, now: i64, hours: u32) {
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
        let expired = file_is_expired(&path, now, hours)
            && (!path.is_dir() || std::fs::read_dir(&path).into_iter().flatten().flatten().all(|entry| file_is_expired(&entry.path(), now, hours)));
        if !expired {
            continue;
        }
        let removed = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        if let Err(error) = removed {
            eprintln!("[cleanup] 清理过期文件 {} 失败：{error}", path.display());
        }
    }
}

/// 自动清理兜底：上面的定向清理只覆盖「本次被删会话」的文件；历史版本残留、进程崩溃
/// 留下的孤儿 session 文件（会话记录早已不存在）靠这里扫掉。刚启动、session id 尚未
/// 回写到会话记录的新文件按修改时间豁免（与过期判定同口径），避免误删活跃 session。
fn sweep_orphan_lyra_session_files(
    data_dir: &Path,
    retained_session_ids: &HashSet<String>,
    now: i64,
    hours: u32,
) {
    let sessions_root = data_dir.join("alkaid").join("sessions");
    if let Ok(entries) = std::fs::read_dir(&sessions_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(lyra_session_file_id)
            else {
                continue;
            };
            if retained_session_ids.contains(id) || !file_is_expired(&path, now, hours) {
                continue;
            }
            if let Err(error) = std::fs::remove_file(&path) {
                eprintln!(
                    "[threads] 清理孤儿 Lyra session 文件 {} 失败：{error}",
                    path.display()
                );
            }
        }
    }
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    if let Ok(entries) = std::fs::read_dir(&tool_results_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !valid_lyra_session_id(id)
                || retained_session_ids.contains(id)
                || !file_is_expired(&path, now, hours)
            {
                continue;
            }
            if let Err(error) = std::fs::remove_dir_all(&path) {
                eprintln!(
                    "[threads] 清理孤儿 Lyra 工具结果 {} 失败：{error}",
                    path.display()
                );
            }
        }
    }
}

/// 从正常会话存储移除，并清理关联的运行时与 Lyra session；返回完整会话快照供回收站持久化。
fn remove_threads(app: &tauri::AppHandle, state: &AppState, deletable: Vec<String>) -> Vec<Thread> {
    let (removed, retained_session_ids)={
        let mut store=state.store.lock().unwrap();
        if deletable.iter().any(|id|store.get_metadata(id).is_some()&&store.get_mut(id).is_none()){
            eprintln!("[threads] 无法读取将被删除的历史，未清理源文件");
            return vec![];
        }
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut store.threads)
            .into_iter()
            .partition(|thread| deletable.contains(&thread.id));
        let retained_session_ids: Vec<_> = kept
            .iter()
            .filter_map(|thread| thread.acp_session_id.clone())
            .collect();
        store.threads = kept;
        store.save();
        // 删掉的会话里可能还有没入账的轮次（如漫游导入的），先并入再用量不会缩水。
        let mut usage = state.usage.lock().unwrap();
        for thread in &removed {
            usage.account(thread);
        }
        (removed, retained_session_ids)
    };
    for row in &removed{state.relay.notify_host_thread_deleted(&row.id);}
    // 落盘放在 store 锁外，别让台账 IO 卡住会话热路径。
    state.usage.lock().unwrap().flush();
    for thread in &removed {
        let id = &thread.id;
        state.lyra.forget_session_of_thread(id);
        state.antigravity.forget_session_of_thread(id);
    }
    let removed_ids: Vec<String> = removed.iter().map(|t| t.id.clone()).collect();
    orchestrator::cleanup_deleted_threads(&removed_ids);
    // 会话删掉后它自己的无头浏览器标签和交互式终端进程也没人看了，随会话回收。
    let terminals = app.state::<workspace_terminal::TerminalManager>();
    for thread in &removed {
        browser::release_thread(app, &thread.id);
        terminals.close_for_thread(&thread.id);
    }
    // 自动清理的普通会话仍保留在回收站一个周期，session 要等彻底过期再删；
    // 手动删除、worktree 删除及训练会话清理则没有回收站，立即清理。
    let (trashed_session_ids, trashed_thread_ids): (HashSet<String>, HashSet<String>) = {
        let trash = state.thread_trash.lock().unwrap();
        (
            trash.session_ids().into_iter().collect(),
            trash.thread_ids().into_iter().collect(),
        )
    };
    let retained_session_ids = retained_session_ids
        .into_iter()
        .chain(trashed_session_ids)
        .collect();
    cleanup_lyra_session_files(&state.config_dir, &removed, &retained_session_ids);
    // 不进回收站的删除：世界线数据与 scratch 工作目录随会话一起删掉。
    // 进回收站的留给彻底清除那一步，与 session 文件同一节奏。
    let permanent_ids: HashSet<String> = removed
        .iter()
        .filter(|thread| !trashed_thread_ids.contains(&thread.id))
        .map(|thread| thread.id.clone())
        .collect();
    time_machine::remove_threads_data(&state.config_dir, &permanent_ids);
    state.store.lock().unwrap().cleanup_unused_scratch_dirs(
        &removed,
        &state.thread_trash.lock().unwrap(),
    );
    let _ = app.emit(acp::EV_THREADS, json!({}));
    removed
}

/// 批量删除会话；运行中的自动跳过，返回实际删除数量。
fn delete_threads_impl(
    app: &tauri::AppHandle,
    state: &AppState,
    thread_ids: Vec<String>,
    preserve_starred: bool,
) -> usize {
    let deletable = collect_deletable_thread_ids(state, thread_ids, preserve_starred);
    remove_threads(app, state, deletable).len()
}

#[tauri::command]
fn delete_threads(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_ids: Vec<String>,
) -> Result<usize, String> {
    Ok(delete_threads_impl(&app, &state, thread_ids, false))
}

/// 项目侧栏的一键清理：运行中及星标会话（含其所在树）均保留。
#[tauri::command]
fn delete_project_threads(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_ids: Vec<String>,
) -> Result<usize, String> {
    Ok(delete_threads_impl(&app, &state, thread_ids, true))
}

/// 用配置的编辑器打开文件（可带行号）。
/// 临时会话只开文件；正式项目连同项目目录一起打开（vscode 系用 --goto，zed 用 path:line）。
#[tauri::command]
fn open_in_editor(
    state: State<'_, AppState>,
    thread_id: String,
    path: String,
    line: Option<u32>,
) -> Result<(), String> {
    let cwd = {
        let store = state.store.lock().unwrap();
        store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
    };
    let editor = {
        let s = state.settings.lock().unwrap();
        s.editor.trim().to_string()
    };
    if editor.is_empty() {
        return Err("未配置编辑器，请在设置中填写（如 cursor / code / zed）".into());
    }
    #[cfg(windows)]
    let path = explorer_path(&path);
    // 相对路径按线程工作目录解析
    let abs = {
        let p = std::path::Path::new(&path);
        if p.is_absolute() {
            path.clone()
        } else {
            std::path::Path::new(&cwd)
                .join(p)
                .to_string_lossy()
                .to_string()
        }
    };
    if !std::path::Path::new(&abs).exists() {
        return Err(format!("文件不存在：{abs}"));
    }
    let scratch = cwd.contains(SCRATCH_MARK);
    let in_project = dunce::canonicalize(&abs)
        .ok()
        .zip(dunce::canonicalize(&cwd).ok())
        .is_some_and(|(file, project)| file.starts_with(project));
    let loc = match line {
        Some(l) => format!("{abs}:{l}"),
        None => abs.clone(),
    };
    let mut args: Vec<String> = Vec::new();
    if editor.to_lowercase().contains("zed") {
        if !scratch && in_project {
            args.push(cwd.clone());
        }
        args.push(loc);
    } else {
        // vscode / cursor / windsurf 同源，支持 --goto file:line
        if !scratch && in_project {
            args.push(cwd.clone());
        }
        args.push("--goto".into());
        args.push(loc);
    }
    // Windows 下编辑器 CLI 多为 .cmd 垫片，必须经 cmd 启动
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("cmd");
        cmd.arg("/C").arg(&editor).args(&args);
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd.spawn().map_err(|e| format!("启动编辑器失败：{e}"))?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(&editor)
            .args(&args)
            .spawn()
            .map_err(|e| format!("启动编辑器失败：{e}"))?;
    }
    Ok(())
}

fn open_path_default(abs: &std::path::Path) -> Result<(), String> {
    let abs = dunce::simplified(abs);
    if !abs.is_file() {
        return Err(format!("文件不存在：{}", abs.to_string_lossy()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler").arg(abs);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn().map_err(|e| format!("打开文件失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg(abs)
        .spawn()
        .map_err(|e| format!("打开文件失败：{e}"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open")
        .arg(abs)
        .spawn()
        .map_err(|e| format!("打开文件失败：{e}"))?;
    Ok(())
}

/// 用系统默认程序打开线程工作目录中的文件，图片通常由图片查看器或浏览器处理。
#[tauri::command]
fn open_file_default(
    state: State<'_, AppState>,
    thread_id: String,
    path: String,
) -> Result<(), String> {
    let cwd = {
        let store = state.store.lock().unwrap();
        store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
    };
    let path = std::path::PathBuf::from(path);
    let abs = if path.is_absolute() {
        path
    } else {
        std::path::Path::new(&cwd).join(path)
    };
    open_path_default(&abs)
}

/// 按扩展名猜测附件 MIME 类型。
fn guess_attachment_mime_type(name: &str) -> String {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "html" => "text/html",
        "css" => "text/css",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

/// 读取本地文件并转换为内嵌（base64）附件，供输入框「添加附件」选择任意文件。
#[tauri::command]
fn read_local_attachment(path: String) -> Result<PromptImage, String> {
    const MAX_SIZE: u64 = 20 * 1024 * 1024;
    let abs = std::path::PathBuf::from(&path);
    let meta = std::fs::metadata(&abs).map_err(|error| format!("读取文件失败：{error}"))?;
    if !meta.is_file() {
        return Err("只能选择文件作为附件".into());
    }
    if meta.len() > MAX_SIZE {
        return Err("附件过大：单个附件不能超过 20MB".into());
    }
    let bytes = std::fs::read(&abs).map_err(|error| format!("读取文件失败：{error}"))?;
    let raw_name = abs
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("attachment")
        .to_string();
    let mut mime_type = guess_attachment_mime_type(&raw_name);
    if mime_type == "application/octet-stream" {
        if let Some(sniffed) = workspace_terminal::sniff_image_mime(&bytes) {
            mime_type = sniffed.to_string();
        }
    }
    let name = if mime_type.starts_with("image/") {
        workspace_terminal::ensure_attachment_extension(&raw_name, &mime_type)
    } else {
        raw_name
    };
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(PromptImage {
        mime_type,
        name,
        data: Some(data),
        uri: None,
        size: Some(meta.len()),
    })
}

/// 撤销目标：一个文件回滚到本轮编辑前的内容
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertChange {
    pub path: String,
    /// 编辑前内容；None 表示文件原本不存在（撤销 = 删除）
    pub old_text: Option<String>,
    /// 期望的当前内容（最后一次编辑后的结果），用于冲突检测
    pub new_text: String,
}

/// 撤销一批文件改动（codex 风格撤销）。
/// 只有当前磁盘内容与编辑后内容一致才回滚，避免覆盖用户/后续轮次的修改。
#[tauri::command]
fn revert_file_changes(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    changes: Vec<RevertChange>,
) -> Result<Value, String> {
    let cwd = {
        let store = state.store.lock().unwrap();
        store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
    };
    let norm = |s: &str| s.replace("\r\n", "\n");
    let mut reverted: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for ch in &changes {
        let p = std::path::Path::new(&ch.path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::path::Path::new(&cwd).join(p)
        };
        let name = ch.path.clone();
        let current = std::fs::read_to_string(&abs).unwrap_or_default();
        // 行尾差异不算冲突（diff 文本与磁盘 CRLF/LF 可能不一致）
        if current != ch.new_text && norm(&current) != norm(&ch.new_text) {
            conflicts.push(name);
            continue;
        }
        let result = match &ch.old_text {
            None => std::fs::remove_file(&abs),
            Some(text) => std::fs::write(&abs, text),
        };
        match result {
            Ok(()) => reverted.push(name),
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    // 结果落一条系统消息，对话里可见
    {
        let mut msg = format!("已撤销 {} 个文件的改动", reverted.len());
        if !conflicts.is_empty() {
            msg.push_str(&format!(
                "；{} 个文件因已被后续修改跳过：{}",
                conflicts.len(),
                conflicts.join("、")
            ));
        }
        if !errors.is_empty() {
            msg.push_str(&format!("；失败：{}", errors.join("、")));
        }
        let level = if conflicts.is_empty() && errors.is_empty() {
            "info"
        } else {
            "warn"
        };
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(&thread_id) {
            let item = thread.push_system(msg, level);
            store.save();
            let _ = app.emit(
                acp::EV_UPDATE,
                json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
            );
        }
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(json!({ "reverted": reverted, "conflicts": conflicts, "errors": errors }))
}

/// Explorer 不接受 Rust canonicalize 返回的扩展路径前缀。
#[cfg(windows)]
fn explorer_path(path: &str) -> String {
    let path = path.replace('/', "\\");
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_string()
    }
}

#[cfg(all(test, windows))]
#[test]
fn explorer_paths_use_shell_compatible_separators() {
    assert_eq!(explorer_path("C:/Users/测试/修复包 0.1.4.zip"), r"C:\Users\测试\修复包 0.1.4.zip");
    assert_eq!(explorer_path(r"\\?\C:\work\file.zip"), r"C:\work\file.zip");
    assert_eq!(explorer_path(r"\\?\UNC\server\share\file.zip"), r"\\server\share\file.zip");
    assert_eq!(explorer_path("//server/share/file.zip"), r"\\server\share\file.zip");
}

/// 在资源管理器 / Finder 中打开目录，或在目录中选中文件
#[tauri::command]
fn open_in_explorer(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let path = explorer_path(&path);
    let path = std::path::PathBuf::from(path);
    #[cfg(windows)]
    {
        if path.is_dir() {
            std::process::Command::new("explorer")
                .arg(&path)
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        if path.is_file() {
            use std::os::windows::process::CommandExt;
            // Explorer 要求 /select, 在引号外，不能让 Command 把整个参数一起加引号。
            std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", path.to_string_lossy()))
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            std::process::Command::new("explorer")
                .arg(parent)
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        return Err(format!("路径不存在：{}", path.to_string_lossy()));
    }
    #[cfg(target_os = "macos")]
    {
        if path.is_file() {
            std::process::Command::new("open")
                .args(["-R", &path.to_string_lossy()])
                .spawn()
                .map_err(|e| format!("打开 Finder 失败：{e}"))?;
            return Ok(());
        }
        let target = if path.is_dir() {
            path.as_path()
        } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            parent
        } else {
            return Err(format!("路径不存在：{}", path.to_string_lossy()));
        };
        std::process::Command::new("open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("打开 Finder 失败：{e}"))?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            path.as_path()
        } else if path.is_file() {
            path.parent().unwrap_or(path.as_path())
        } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            parent
        } else {
            return Err(format!("路径不存在：{}", path.to_string_lossy()));
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败：{e}"))?;
        Ok(())
    }
}

/// 在终端中打开目录：Windows 优先 Windows Terminal；macOS 用 Terminal.app
#[tauri::command]
fn open_in_terminal(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let path = explorer_path(&path);
    if !std::path::Path::new(&path).is_dir() {
        return Err(format!("目录不存在：{path}"));
    }
    #[cfg(windows)]
    {
        if std::process::Command::new("wt.exe")
            .args(["-d", &path])
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "cmd", "/K", "cd", "/d", &path]);
        // 外层 cmd 不要弹出自己的控制台窗口，只留 start 打开的那个
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.spawn().map_err(|e| format!("打开终端失败：{e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        // AppleScript：在目标目录开新 Terminal 窗口并激活
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "tell application \"Terminal\" to do script \"cd \\\"{escaped}\\\" && clear\"\ntell application \"Terminal\" to activate"
        );
        std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn()
            .map_err(|e| format!("打开终端失败：{e}"))?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for term in ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"] {
            let mut cmd = std::process::Command::new(term);
            if term == "gnome-terminal" {
                cmd.args(["--working-directory", &path]);
            } else {
                cmd.current_dir(&path);
            }
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        Err("未找到可用终端".into())
    }
}

/// 用系统默认浏览器打开外部链接，避免 WebView 被导航到外部页面
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let url = url.trim().to_string();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("只支持打开 http/https 链接".into());
    }
    if url.chars().any(|c| c.is_control()) {
        return Err("链接包含非法字符".into());
    }

    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", &url]);
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd.spawn().map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn set_prompt_queue_pending(thread_id: String, pending: bool) {
    sys_notify::set_prompt_queue_pending(&thread_id, pending);
}

#[tauri::command]
fn notify_fire_done(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    success: bool,
) -> Result<(), String> {
    let title = {
        let store = state.store.lock().unwrap();
        let thread = store.get(&thread_id).ok_or("线程不存在")?;
        if !thread.title.starts_with("[Fire]") {
            return Err("不是 Fire 会话".into());
        }
        thread.title.clone()
    };
    let body = if success {
        "Fire 目标已完成，点击查看结果"
    } else {
        "Fire 已结束，但目标仍未通过验收"
    };
    sys_notify::notify_thread_done_unfiltered(&app, &thread_id, &title, body, acp::EV_NOTIFY_OPEN);
    Ok(())
}

#[tauri::command]
fn create_time_machine_checkpoint(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<time_machine::TimelineView, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    let thread = {
        let store = state.store.lock().unwrap();
        let thread = store.get(&thread_id).ok_or("会话不存在")?;
        if is_running(&state, thread) {
            return Err("请等待当前会话执行结束后再创建时间点".into());
        }
        thread.clone()
    };
    let capture_workspace = state.settings.lock().unwrap().checkpoint_enabled;
    time_machine::create_checkpoint(&state.config_dir, &thread, capture_workspace)
}

#[tauri::command]
fn get_time_machine_timeline(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Option<time_machine::TimelineView>, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    time_machine::get_timeline(&state.config_dir, &thread_id)
}

#[tauri::command]
fn get_time_machine_training_digest(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<time_machine::TrainingDigest, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    time_machine::timeline_training_digest(&state.config_dir, &thread_id)
}

#[tauri::command]
fn set_time_machine_checkpoint_outcome(
    state: State<'_, AppState>,
    thread_id: String,
    checkpoint_id: String,
    outcome: Option<String>,
) -> Result<time_machine::TimelineView, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    time_machine::set_checkpoint_outcome(&state.config_dir, &thread_id, &checkpoint_id, outcome)
}

#[tauri::command]
fn get_time_machine_checkpoint_preview(
    state: State<'_, AppState>,
    thread_id: String,
    checkpoint_id: String,
) -> Result<Thread, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    time_machine::checkpoint_preview(&state.config_dir, &thread_id, &checkpoint_id)
}

#[tauri::command]
fn restore_time_machine_checkpoint(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    checkpoint_id: String,
) -> Result<time_machine::RestoreResult, String> {
    let _guard = state.time_machine_lock.lock().unwrap();
    let current = {
        let store = state.store.lock().unwrap();
        let thread = store.get(&thread_id).ok_or("会话不存在")?;
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        if is_running(&state, thread) {
            return Err("请等待当前会话执行结束后再跳转".into());
        }
        thread.clone()
    };
    // 漫游 guest 的工作目录在对端；本机只恢复会话镜像，文件时间点由 host 管理。
    let restore_files =
        state.settings.lock().unwrap().checkpoint_enabled && !current.is_roaming_guest();
    let (thread, result) = time_machine::restore_checkpoint(
        &state.config_dir,
        &checkpoint_id,
        &current,
        restore_files,
    )?;
    {
        let mut store = state.store.lock().unwrap();
        if current.is_roaming_guest() {
            let existing = store.get_mut(&current.id).ok_or("漫游会话不存在")?;
            *existing = thread;
        } else {
            store.threads.push(thread);
        }
        store.save();
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(result)
}

#[tauri::command]
fn delete_time_machine_context(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    prompts: Vec<time_machine::PromptSummary>,
) -> Result<time_machine::RestoreResult, String> {
    if prompts.is_empty() {
        return Err("没有可删除的上下文节点".into());
    }
    if running_by_id(&state, &thread_id) {
        return Err("会话正在运行，请先停止".into());
    }
    let _guard = state.time_machine_lock.lock().unwrap();
    let capture_workspace = state.settings.lock().unwrap().checkpoint_enabled;
    let (agent_kind, timeline) = {
        let mut store = state.store.lock().unwrap();
        let current = store.get(&thread_id).ok_or("会话不存在")?;
        if current.is_roaming_guest() {
            return Err("漫游会话暂不支持手动删除上下文".into());
        }
        current.agent_kind.ensure_not_retired_agy_chat()?;
        let mut edited = current.clone();
        if time_machine::remove_prompt_turns(&mut edited, &prompts) == 0 {
            return Err("所选上下文节点已不存在，请刷新世界线后重试".into());
        }
        edited.acp_session_id = None;
        edited.handoff_from = edited
            .items
            .iter()
            .any(|item| matches!(item, Item::User { .. }))
            .then(|| edited.agent_kind.clone());
        if !edited
            .items
            .iter()
            .any(|item| matches!(item, Item::User { .. }))
        {
            edited.title = "新会话".into();
        }
        let timeline = time_machine::rewrite_after_context_edit(
            &state.config_dir,
            &edited,
            &prompts,
            capture_workspace,
        )?;
        let agent_kind = edited.agent_kind.clone();
        *store.get_mut(&thread_id).ok_or("会话不存在")? = edited;
        store.save();
        (agent_kind, timeline)
    };

    // Lyra / Antigravity 下一轮从编辑后的 transcript 重建；旧后端历史不触发任何运行时。
    match agent_kind {
        AgentKind::Lyra => state.lyra.forget_session_of_thread(&thread_id),
        AgentKind::Antigravity => state.antigravity.forget_session_of_thread(&thread_id),
        _ => {}
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(time_machine::RestoreResult {
        thread_id,
        timeline,
    })
}

#[tauri::command]
fn fork_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    title: String,
) -> Result<Thread, String> {
    let thread = state.store.lock().unwrap().fork_thread(&thread_id, &title)?;
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(thread)
}

#[tauri::command]
fn rename_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    title: String,
) -> Result<(), String> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("标题不能为空".into());
    }
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        thread.title = title;
        thread.title_locked = true;
        store.save();
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(())
}

/// 为阶段会话按任务生成标题；生成失败时保留现有标题。
#[tauri::command]
fn generate_thread_title(state: State<'_, AppState>, thread_id: String, prompt: String) {
    let (agent_kind, fallback) = {
        let store = state.store.lock().unwrap();
        let Some(thread) = store.get(&thread_id) else {
            return;
        };
        (thread.agent_kind.clone(), thread.title.clone())
    };
    if fallback.trim().is_empty() || prompt.trim().is_empty() {
        return;
    }
    state.generate_title(&agent_kind, thread_id, prompt, fallback);
}

#[tauri::command]
fn set_thread_model(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    model: Option<String>,
) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode { return Err("简易模式的模型由中转站管理".into()); }
    let agent_kind;
    let is_guest;
    let was_running;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        // 运行中的 provider/bridge 仍在使用旧模型。此时只保存新选择，让它从
        // 下一轮请求生效；不能 forget 当前 session，否则会杀掉正在输出的进程。
        was_running = is_running(&state, thread);
        let model = model.filter(|s| !s.is_empty());

        thread.model = model;
        agent_kind = thread.agent_kind.clone();
        is_guest = thread.is_roaming_guest();
        store.save();
    }
    if is_guest {
        state.relay.guest_sync_config(&thread_id);
    } else if !was_running && agent_kind == AgentKind::Lyra {
        state.lyra.forget_session_of_thread(&thread_id);
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(())
}

#[tauri::command]
fn set_thread_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    mode: Option<String>,
) -> Result<(), String> {
    let is_guest;
    let saved;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        thread.mode = mode.filter(|s| !s.is_empty());
        is_guest = thread.is_roaming_guest();
        saved = thread.mode.clone();
        store.save();
    }
    if is_guest {
        state.relay.guest_sync_config(&thread_id);
    }
    let _ = app.emit("thread:meta-changed", json!({ "threadId": thread_id, "mode": saved }));
    Ok(())
}

#[tauri::command]
fn set_thread_reasoning_effort(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode { return Err("简易模式的模型档位由中转站管理".into()); }
    let saved;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        thread.reasoning_effort = reasoning_effort.filter(|s| !s.is_empty());
        saved = thread.reasoning_effort.clone();
        store.save();
    }
    let _ = app.emit("thread:meta-changed", json!({ "threadId": thread_id, "reasoningEffort": saved }));
    Ok(())
}

/// 未读点由前端在轮次收尾时计数；计数必须随会话落盘，否则重启后未读会消失。
#[tauri::command]
fn set_thread_unread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    unread: u32,
) -> Result<(), String> {
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        if thread.unread_turns == unread {
            return Ok(());
        }
        thread.unread_turns = unread;
    }
    state.store.lock().unwrap().save_thread(&thread_id);
    let _ = app.emit("thread:meta-changed", json!({ "threadId": thread_id, "unreadTurns": unread }));
    Ok(())
}

#[tauri::command]
fn set_thread_starred(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    starred: bool,
) -> Result<(), String> {
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        if !is_starrable_thread(thread) {
            return Err("仅普通会话支持星标".into());
        }
        thread.starred = starred;
        store.save();
    }
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(())
}

/// 切换会话使用的 agent，同时设置该 agent 下的模型/模式/思考强度。
/// 跨 agent 切换会作废旧的 remote session（两个 agent 的会话相互独立、上下文不互通），
/// 新 agent 从空上下文重新开始；UI 历史保留供参考。运行中/漫游会话禁止切换。
#[tauri::command]
fn set_thread_agent(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    agent_kind: AgentKind,
    model: Option<String>,
    mode: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode { return Err("简易模式的模型由中转站管理".into()); }
    if !agent_kind.is_supported() {
        return Err("该模型尚未迁移到可用后端，请选择 Lyra".into());
    }
    // 同后端切模型允许在运行中进行：set_thread_model 会保留当前运行，
    // 新模型从下一轮生效。跨后端切换涉及运行路由迁移，仍需等待当前轮结束。
    if running_by_id(&state, &thread_id) {
        let current_kind = {
            let store = state.store.lock().unwrap();
            store
                .get(&thread_id)
                .ok_or("线程不存在")?
                .agent_kind
                .clone()
        };
        if current_kind != agent_kind {
            return Err("会话正在运行，请等待当前轮结束后再切换后端".into());
        }
        return set_thread_model(app, state, thread_id, model);
    }
    let changed;
    let old_kind: AgentKind;
    let switched_item;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        if thread.is_roaming_guest() {
            return Err("漫游会话暂不支持切换 agent".into());
        }
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        old_kind = thread.agent_kind.clone();
        changed = old_kind != agent_kind;
        let model = model.filter(|s| !s.is_empty());

        thread.agent_kind = agent_kind.clone();
        thread.model = model;
        thread.mode = mode.filter(|s| !s.is_empty());
        thread.reasoning_effort = reasoning_effort.filter(|s| !s.is_empty());
        switched_item = if changed {
            // 旧 remote session 属于旧 agent，作废；下次发消息时新 agent 重新建会话
            thread.acp_session_id = None;
            // 标记上下文接力：仅当已有历史时才有意义（无历史时 take 会返回 None）
            thread.handoff_from = if thread.items.is_empty() {
                None
            } else {
                Some(old_kind.clone())
            };
            let label = agent_kind.label();
            let note = if thread.handoff_from.is_some() {
                format!(
                    "已切换到 {label}。下一条消息会把此前的对话上下文一并交给 {label}，便于无缝接续。"
                )
            } else {
                format!("已切换到 {label}，后续消息将由 {label} 处理。")
            };
            Some(thread.push_system(note, "info"))
        } else {
            None
        };
        thread.updated_at = now_ms();
        store.save();
    }
    if changed {
        // 旧 remote session 只属于切换前的后端。不能清理目标后端：独占连接
        // 的 manager 会异步杀掉 thread_id 对应连接，若紧接着发送首条接力消息，可能误杀
        // 刚创建的新连接并导致 session not found。
        match old_kind {
            AgentKind::Lyra => state.lyra.forget_session_of_thread(&thread_id),
            AgentKind::Antigravity => state.antigravity.forget_session_of_thread(&thread_id),
            _ => {}
        }
        if let Some(item) = switched_item {
            let _ = app.emit(
                acp::EV_UPDATE,
                json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
            );
        }
        let _ = app.emit(acp::EV_THREADS, json!({}));
    }
    Ok(())
}

/// 自动迁移未完成的旧会话：用户在模型选择器中选择 Lyra 模型后改绑，历史保留并在下一轮接力。
#[tauri::command]
fn bind_thread_to_lyra(app: tauri::AppHandle, state: State<'_, AppState>, thread_id: String, model: String) -> Result<(), String> {
    let item = {
        let mut store = state.store.lock().unwrap();
        let item = backend_migration::bind_thread(store.get_mut(&thread_id).ok_or("线程不存在")?, &model)?;
        store.save_thread(&thread_id);
        item
    };
    let _ = app.emit(acp::EV_UPDATE, json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }));
    let _ = app.emit(acp::EV_THREADS, json!({}));
    Ok(())
}

#[tauri::command]
async fn get_devin_terminal_models(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<Value, String> {
    let devin_path = state.settings.lock().unwrap().devin_path.clone();
    workspace_terminal::devin::terminal_model_options(&devin_path, refresh.unwrap_or(false)).await
}

#[tauri::command]
async fn get_codex_terminal_models(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<Value, String> {
    let force = refresh.unwrap_or(false);
    if !force {
        if let Some(cached) = state.codex_accounts.cached_models() {
            return Ok(cached);
        }
        if let Some(home) = state.codex_accounts.base_codex_home() {
            if let Some(from_disk) =
                workspace_terminal::codex::quota::read_codex_models_from_cache(&home)
            {
                state.codex_accounts.set_cached_models(from_disk.clone());
                return Ok(from_disk);
            }
        }
    }
    let configured_path = state.settings.lock().unwrap().codex_cli_path.clone();
    let program = workspace_terminal::codex::resolve_program(&configured_path)?;
    match workspace_terminal::codex::quota::fetch_codex_models_live(&program, None).await {
        Ok(opts) => {
            state.codex_accounts.set_cached_models(opts.clone());
            Ok(opts)
        }
        Err(err) => {
            if let Some(home) = state.codex_accounts.base_codex_home() {
                if let Some(from_disk) =
                    workspace_terminal::codex::quota::read_codex_models_from_cache(&home)
                {
                    state.codex_accounts.set_cached_models(from_disk.clone());
                    return Ok(from_disk);
                }
            }
            Err(err)
        }
    }
}

#[tauri::command]
async fn get_model_options(
    state: State<'_, AppState>,
    agent_kind: Option<AgentKind>,
    refresh: Option<bool>,
) -> Result<Option<Value>, String> {
    let agent_kind = agent_kind.unwrap_or(AgentKind::Lyra);
    if agent_kind != AgentKind::Antigravity && !state.agent_enabled(&agent_kind) {
        return Err(format!("{} 后端已关闭", agent_kind.label()));
    }
    match agent_kind {
        AgentKind::Lyra => state.lyra.ensure_model_options().await.map(Some),
        AgentKind::Antigravity if refresh == Some(true) => state.antigravity.refresh_model_options().await.map(Some),
        AgentKind::Antigravity => state.antigravity.ensure_model_options().await.map(Some),
        _ => Err("该后端已移除，请选择可用后端".into()),
    }
}

/// 手动刷新 Lyra 本地配置（`~/.nova/alkaid/config.jsonc`）：清空模型列表缓存、
/// 杀掉预热实例，并由后台重拉模型列表推给前端。用于设置页「刷新配置」按钮；
/// 不打断正在运行的会话（每轮请求本就会重读配置）。
#[tauri::command]
fn refresh_lyra_config(state: State<'_, AppState>) {
    state.lyra.notify_config_changed();
}

/// 设置页图形化编辑：读取 config.jsonc（不存在时返回空配置）。
#[tauri::command]
fn get_lyra_config() -> Result<Value, String> {
    lyra::presets::saved_config(&lyra::config::nova_root())
}

#[tauri::command]
fn get_lyra_catalogs(providers: Value) -> Result<Value, String> {
    lyra::presets::saved_catalogs(&lyra::config::nova_root(), &providers)
}

/// 设置页的自适应 provider 预设列表。
#[tauri::command]
fn get_lyra_presets() -> Value {
    lyra::presets::list()
}

/// 本地登录型 provider（CodeBuddy）是否已可用；不可用时返回原因。
#[tauri::command]
fn lyra_login_status(preset: String) -> Value {
    match lyra::presets::login_status(&preset, &lyra::config::nova_root()) {
        Ok(()) => json!({ "ok": true }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

#[tauri::command]
async fn lyra_login_start(preset: String, site: String) -> Result<Value, String> {
    lyra::presets::login_start(&preset, &site).await
}

#[tauri::command]
async fn lyra_login_poll(state: State<'_, AppState>, preset: String, site: String, login_state: String, pasted: Option<String>) -> Result<bool, String> {
    let done = lyra::presets::login_poll(&preset, &site, &login_state, pasted.as_deref(), &lyra::config::nova_root()).await?;
    if done { state.lyra.notify_config_changed(); }
    Ok(done)
}

/// Native AGY Provider account controls, deliberately not the old ACP terminal account commands.
fn ensure_agy_provider_settings(state: &AppState) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode {
        return Err("简易模式下无法管理本机 AGY Provider".into());
    }
    Ok(())
}


/// Local, explicit diagnostic lookup. It is not part of ordinary chat/export
/// and accepts a thread identity instead of an arbitrary filesystem path.
#[tauri::command]
async fn nova_recent_provider_responses(
    webview: tauri::Webview, state: State<'_, AppState>, thread_id:String, request_id:Option<String>,
) -> Result<Value,String>{
    workspace_terminal::require_main(&webview)?;
    let session=state.store.lock().map_err(|_|"Session unavailable")?.get(&thread_id)
        .and_then(|t|t.acp_session_id.clone()).filter(|id|crate::valid_lyra_session_id(id))
        .ok_or("Session unavailable")?;
    let root=state.config_dir.clone();
    tauri::async_runtime::spawn_blocking(move||{
        match request_id {
            Some(request)=>lyra::raw_provider::read_exact(&root,&session,&request),
            None=>lyra::raw_provider::list_exact(&root,&session),
        }
    }).await.map_err(|_|"Recent provider responses unavailable")?
}

#[tauri::command]
fn nova_agy_provider_accounts(state: State<'_, AppState>) -> Result<Vec<Value>, String> {
    ensure_agy_provider_settings(&state)?;
    lyra::agy_acp_provider::settings_accounts(&lyra::config::nova_root())
}

#[tauri::command]
async fn nova_agy_provider_auth_status(webview: tauri::Webview, state: State<'_, AppState>, options: Value) -> Result<bool, String> {
    workspace_terminal::require_main(&webview)?;
    ensure_agy_provider_settings(&state)?;
    let options = lyra::config::agy_provider_options(&json!({"api":"agy-acp","options":options}))?;
    let root=lyra::config::nova_root();
    let terminal=state.antigravity.clone();
    lyra::agy_acp_provider::prepare_explicit_cli_profile(&root,&options,move |id| terminal.prepare_terminal_account_home(id)).await?;
    lyra::agy_acp_provider::auth_status(&root, &options).await
}

/// 设置页「获取模型」：按编辑中的 provider（可未保存）立即拉取模型列表写入缓存并返回。
#[tauri::command]
async fn fetch_lyra_models(webview: tauri::Webview, state: State<'_, AppState>, id: String, provider: Value) -> Result<Value, String> {
    if lyra::config::is_agy_provider(&provider) {
        workspace_terminal::require_main(&webview)?;
        ensure_agy_provider_settings(&state)?;
        let options=lyra::config::agy_provider_options(&provider)?;
        let terminal=state.antigravity.clone();
        lyra::agy_acp_provider::prepare_explicit_cli_profile(&lyra::config::nova_root(),&options,move |id| terminal.prepare_terminal_account_home(id)).await?;
    }
    let http = lyra::provider::http_client();
    let root = lyra::config::nova_root();
    let (persisted, models) = lyra::presets::fetch_for_settings(&http, &root, &id, &provider).await?;
    if persisted { state.lyra.notify_config_changed(); }
    Ok(models)
}

/// 写回 config.jsonc 并立即重载。手写的 JSONC（含注释）首次被覆盖前备份为 config.jsonc.bak。
#[tauri::command]
fn save_lyra_config(app: tauri::AppHandle, state: State<'_, AppState>, mut config: Value) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode { return Err("简易模式下无法修改 Provider 配置".into()); }
    if !config.get("provider").is_some_and(Value::is_object) {
        return Err("Lyra 配置缺少 provider".into());
    }
    lyra::mcp::validate_config(&config)?;
    lyra::config::validate_context_rules(&config)?;
    lyra::config::validate_agy_providers(&config, &lyra::config::nova_root())?;
    lyra::presets::preserve_saved_caps_on_save(&lyra::config::nova_root(),&mut config)?;
    let dir = lyra::config::nova_root().join("alkaid");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 Lyra 配置目录失败：{e}"))?;
    let path = dir.join("config.jsonc");
    if let Ok(text) = std::fs::read_to_string(&path) {
        if serde_json::from_str::<Value>(&text).is_err() {
            std::fs::write(dir.join("config.jsonc.bak"), text)
                .map_err(|e| format!("备份 Lyra 配置失败：{e}"))?;
        }
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    let tmp = dir.join("config.jsonc.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("写入 Lyra 配置失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("写入 Lyra 配置失败：{e}"))?;
    state.lyra.notify_config_changed();
    let _ = app.emit("lyra:config-changed", json!({}));
    Ok(())
}

fn mcp_probe_root(state: &AppState) -> PathBuf {
    let nova = lyra::config::nova_root();
    if nova.is_dir() {
        return nova;
    }
    if state.config_dir.is_dir() {
        return state.config_dir.clone();
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let dir = PathBuf::from(home);
        if dir.is_dir() {
            return dir;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir())
}

/// 设置页「测试连接」：验证并探测单个 MCP 服务器（支持未保存与停用草稿），探测后立即清理连接与子进程。
#[tauri::command]
async fn test_lyra_mcp_server(
    state: State<'_, AppState>,
    name: String,
    server: Value,
) -> Result<crate::lyra::mcp::McpServerProbeResult, String> {
    let simple_mode = state.settings.lock().unwrap().simple_mode;
    if simple_mode {
        return Err("精简模式下无法测试 MCP 服务器".into());
    }
    let root = mcp_probe_root(&state);
    Ok(lyra::mcp::probe_server(&name, &server, &root, true).await)
}

/// 设置页「检测全部」：并发探测多个 MCP 服务器（未传入 servers 时从 config.jsonc 读取）；已停用项不启动进程。
#[tauri::command]
async fn probe_lyra_mcp_servers(
    state: State<'_, AppState>,
    servers: Option<Value>,
) -> Result<Vec<crate::lyra::mcp::McpServerProbeResult>, String> {
    let simple_mode = state.settings.lock().unwrap().simple_mode;
    if simple_mode {
        return Err("精简模式下无法检测 MCP 服务器".into());
    }
    let root = mcp_probe_root(&state);
    let raw_servers = match servers {
        Some(value) if !value.is_null() => value,
        _ => {
            let path = state.config_dir.join("alkaid").join("config.jsonc");
            let config = match std::fs::read_to_string(&path) {
                Ok(text) => lyra_complete::parse_jsonc(&text)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Vec::new());
                }
                Err(error) => return Err(format!("读取 Lyra 配置失败：{error}")),
            };
            match config
                .get("mcpServers")
                .filter(|v| !v.is_null())
                .or_else(|| config.get("mcp").filter(|v| !v.is_null()))
                .cloned()
            {
                Some(value) => value,
                None => return Ok(Vec::new()),
            }
        }
    };
    Ok(lyra::mcp::probe_servers(&raw_servers, &root).await)
}

#[tauri::command]
async fn get_slash_commands(
    state: State<'_, AppState>,
    agent_kind: Option<AgentKind>,
) -> Result<Vec<Value>, String> {
    let agent_kind = agent_kind.unwrap_or(AgentKind::Lyra);
    if !state.agent_enabled(&agent_kind) {
        return Ok(Vec::new());
    }
    match agent_kind {
        AgentKind::Lyra => {
            let mut commands = list_lyra_skill_commands(&state.config_dir);
            // 团队 skill 只作为 `/team:<name>` 候选项出现，不会自动注入任何 prompt。
            let settings = state.settings.lock().unwrap();
            commands.extend(team_skills::list_team_skill_commands(
                &state.config_dir,
                &settings,
            ));
            Ok(commands)
        }
        _ => Ok(Vec::new()),
    }
}

#[tauri::command]
fn list_skills(state: State<'_, AppState>) -> Vec<skills::SkillInfo> {
    skills::list_skills(&state.config_dir)
}

#[tauri::command]
fn get_skills_dir(state: State<'_, AppState>) -> String {
    skills::ensure_skills_dir(&state.config_dir)
        .to_string_lossy()
        .to_string()
}

#[tauri::command]
fn install_skill(app: tauri::AppHandle, state: State<'_, AppState>, path: String) -> Result<skills::SkillInfo, String> {
    let info = skills::install_skill_path(&state.config_dir, Path::new(&path))?;
    let _ = app.emit("skills:changed", json!({}));
    Ok(info)
}

#[tauri::command]
fn install_skill_zip_bytes(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    _file_name: String,
    data_base64: String,
) -> Result<skills::SkillInfo, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .map_err(|e| format!("skill 压缩包解码失败：{e}"))?;
    let info = skills::install_skill_zip_bytes(&state.config_dir, &bytes)?;
    let _ = app.emit("skills:changed", json!({}));
    Ok(info)
}

#[tauri::command]
fn remove_skill(app: tauri::AppHandle, state: State<'_, AppState>, name: String) -> Result<(), String> {
    skills::remove_skill(&state.config_dir, &name)?;
    let _ = app.emit("skills:changed", json!({}));
    Ok(())
}

#[tauri::command]
fn sync_skills(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    skills::sync_skills_to_backends(&state.config_dir)?;
    let _ = app.emit("skills:changed", json!({}));
    Ok(())
}

#[tauri::command]
fn list_team_skills(state: State<'_, AppState>) -> Vec<team_skills::TeamSkillInfo> {
    team_skills::cached_skills(&state.config_dir, &state.settings.lock().unwrap())
}

#[tauri::command]
async fn sync_team_skills(
    app: tauri::AppHandle,
) -> Result<Vec<team_skills::TeamSkillInfo>, String> {
    team_skills::sync_from_relay(&app).await
}

#[tauri::command]
async fn get_team_skill(
    app: tauri::AppHandle,
    name: String,
) -> Result<team_skills::TeamSkillDetail, String> {
    team_skills::get_skill_detail(&app, &name).await
}

#[tauri::command]
async fn publish_team_skill(
    app: tauri::AppHandle,
    name: String,
    description: String,
    content: String,
    files: Option<Vec<team_skills::TeamSkillFile>>,
) -> Result<team_skills::TeamSkillInfo, String> {
    team_skills::publish_skill(&app, &name, &description, &content, files.unwrap_or_default())
        .await
}

#[tauri::command]
async fn publish_team_skill_path(
    app: tauri::AppHandle,
    path: String,
) -> Result<team_skills::TeamSkillInfo, String> {
    team_skills::publish_skill_from_path(&app, Path::new(&path)).await
}

#[tauri::command]
async fn publish_team_skill_zip_bytes(
    app: tauri::AppHandle,
    _file_name: String,
    data_base64: String,
) -> Result<team_skills::TeamSkillInfo, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .map_err(|error| format!("团队 skill 压缩包解码失败：{error}"))?;
    team_skills::publish_skill_from_zip_bytes(&app, &bytes).await
}

#[tauri::command]
async fn remove_team_skill(app: tauri::AppHandle, name: String) -> Result<(), String> {
    team_skills::remove_skill(&app, &name).await
}

/// 从指定会话移除一条已追加的团队 skill（只影响该会话，服务端缓存不动）。
#[tauri::command]
fn remove_thread_team_skill(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    name: String,
) -> Result<Vec<String>, String> {
    let names = {
        let mut store = state.store.lock().unwrap();
        let names = {
            let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
            thread.remove_team_skill(&name);
            thread.team_skills.clone()
        };
        store.save_thread(&thread_id);
        names
    };
    let _ = app.emit(
        "thread:meta-changed",
        json!({ "threadId": thread_id, "teamSkills": names }),
    );
    Ok(names)
}

#[tauri::command]
fn send_prompt(
    app: tauri::AppHandle,
    thread_id: String,
    text: String,
    images: Option<Vec<PromptImage>>,
    display_text: Option<String>,
    hidden_context: Option<String>,
) -> Result<(), String> {
    lyra::session::resume_for_thread(&thread_id);
    dispatch_scene_prompt(
        &app,
        thread_id,
        text,
        images.unwrap_or_default(),
        display_text,
        hidden_context,
    )
}

pub(crate) fn dispatch_prompt(
    app: &tauri::AppHandle,
    thread_id: String,
    text: String,
    images: Vec<PromptImage>,
) -> Result<(), String> {
    // 用户的新一轮输入才重新开放分身调度；场景转交/恢复不自作主张。
    lyra::session::resume_for_thread(&thread_id);
    dispatch_scene_prompt(app, thread_id, text, images, None, None)
}

/// A generation-bound callback is host data, never a fresh user grant.
pub(crate) fn dispatch_advisor_host_callback(app:&tauri::AppHandle,thread_id:String,text:String)->Result<(),String>{
    let state=app.state::<AppState>();
    {
        let store=state.store.lock().unwrap();
        let t=store.get(&thread_id).ok_or("线程不存在")?;
        if t.subagent||t.terminal_thread||t.agent_kind!=AgentKind::Lyra||t.is_roaming_guest(){
            return Err("该会话不能接收本地宿主回调".into());
        }
    }
    let mgr=state.lyra.clone();
    tauri::async_runtime::spawn(async move{mgr.advisor_host_callback(thread_id,text).await;});
    Ok(())
}

/// 调度中的场景任务不能像用户的新消息一样，重新开放已停止的调度器。
fn dispatch_scene_prompt(
    app: &tauri::AppHandle,
    thread_id: String,
    text: String,
    images: Vec<PromptImage>,
    display_text: Option<String>,
    hidden_context: Option<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let text = text.trim().to_string();
    if text.is_empty() && images.is_empty() {
        return Err("内容不能为空".into());
    }
    let (agent_kind, is_guest) = {
        let store = state.store.lock().unwrap();
        let t = store.get(&thread_id).ok_or("线程不存在")?;
        if t.subagent {
            return Err("分身 执行记录只读，请回主会话调度".into());
        }
        if t.terminal_thread {
            return Err("终端会话不支持发送 AI 消息".into());
        }
        t.agent_kind.ensure_not_retired_agy_chat()?;
        if !t.agent_kind.is_supported() {
            return Err("此会话的后端已移除，请先切换到可用后端".into());
        }
        (t.agent_kind.clone(), t.is_roaming_guest())
    };
    // 内置 /fire：任意入口（IPC、远程、后台重发、worktree 补发若未在前端拦截等）
    // 都交前端编排，禁止把字面量丢给模型；分身 必须在路由前拒绝。
    if remote::route_fire_command(app, &thread_id, &text, &images)? {
        return Ok(());
    }
    // Stage 引用不是一次性快照：每次投递都从源会话最新 items 重建。
    enum StageSourceData {
        None,
        Rendered(String),
        CliThread(Thread),
    }
    let stage_source_data = {
        let store = state.store.lock().unwrap();
        let source_id = store
            .get(&thread_id)
            .filter(|thread| !thread.vega_verification)
            .and_then(|thread| thread.stage_source_thread_id.clone());
        if let Some(source_id) = source_id {
            let source = store.get(&source_id).ok_or("Stage 引用的源会话不存在")?;
            if workspace_terminal::is_cli_terminal_thread(source) {
                StageSourceData::CliThread(source.clone())
            } else {
                StageSourceData::Rendered(render_stage_context(source))
            }
        } else {
            StageSourceData::None
        }
    };
    // 读取 CLI 历史文件涉及磁盘 IO，必须在释放 `state.store` 锁后执行。
    let stage_context = match stage_source_data {
        StageSourceData::None => None,
        StageSourceData::Rendered(rendered) => Some(rendered),
        StageSourceData::CliThread(source) => {
            let turns = workspace_terminal::agy_turns_for_thread_ref(&state.config_dir, &source);
            Some(threads::render_cli_stage_context(&turns))
        }
    };
    let hidden_context = hidden_context
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let display_text = display_text
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    {
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(&thread_id) {
            let stage_context = [stage_context, vega::context(thread), hidden_context]
                .into_iter().flatten().reduce(|a, b| format!("{a}\n\n{b}"));
            thread.pending_stage_context = stage_context;
        }
    }
    // 漫游 guest：本机不执行，转发到对端 host
    if is_guest {
        return state.relay.guest_send_prompt(&thread_id, text, images);
    }
    match agent_kind {
        AgentKind::Lyra => {
            let mgr = state.lyra.clone();
            if mgr.is_running(&thread_id) {
                tauri::async_runtime::spawn(async move {
                    mgr.steer_prompt(thread_id, text, images).await;
                });
            } else if display_text.is_some() {
                tauri::async_runtime::spawn(async move {
                    mgr.run_prompt_with_options(
                        thread_id,
                        text,
                        images,
                        lyra::runtime::PromptRunOptions {
                            display_text,
                            ..Default::default()
                        },
                    )
                    .await;
                });
            } else {
                tauri::async_runtime::spawn(async move {
                    mgr.run_prompt(thread_id, text, images).await;
                });
            }
        }
        _ => return Err("此会话的后端已移除，请先切换到可用后端".into()),
    }
    Ok(())
}

/// 从指定用户消息处截断会话（该消息及其之后的内容全部删除）。支持历史分叉的后端
/// 优先从远端对应位置 fork；失败或不支持时，下一条 prompt 才走文本上下文接力。
#[tauri::command]
fn truncate_thread(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    item_id: u64,
    text: Option<String>,
    images: Option<Vec<PromptImage>>,
) -> Result<(), String> {
    if running_by_id(&state, &thread_id) {
        return Err("会话正在运行，请先停止".into());
    }
    // 与手动恢复保持相同的锁顺序，保证编辑分叉和恢复不会交叉写时间线或项目文件。
    let _time_machine_guard = state.time_machine_lock.lock().unwrap();
    let capture_workspace = state.settings.lock().unwrap().checkpoint_enabled;
    let (is_guest, agent_kind) = {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        thread.agent_kind.ensure_not_retired_agy_chat()?;
        if !thread.agent_kind.is_supported() {
            return Err("此会话的后端已移除，请先切换到可用后端再编辑重发".into());
        }
        let idx = thread
            .items
            .iter()
            .position(|i| i.id() == item_id && matches!(i, Item::User { .. }))
            .ok_or("该消息不存在或不是用户消息")?;
        if !thread.title.starts_with("[Fire]") {
            time_machine::record_edit_fork(&state.config_dir, thread, item_id, capture_workspace)?;
        }
        let is_guest = thread.is_roaming_guest();
        let agent_kind = thread.agent_kind.clone();
        thread.items.truncate(idx);
        thread.plan = None;
        thread.acp_session_id = None;
        // 下一轮从编辑后的历史重建上下文，不再启动旧后端执行原生 fork。
        thread.handoff_from = (!thread.items.is_empty()).then(|| thread.agent_kind.clone());
        // 截断到开头时重置标题，让编辑后的首条消息重新生成标题
        if idx == 0 {
            thread.title = "新会话".into();
        }
        thread.updated_at = now_ms();
        store.save();
        (is_guest, agent_kind)
    };
    if agent_kind == AgentKind::Antigravity {
        state.antigravity.forget_session_of_thread(&thread_id);
    }
    // guest 的真实 agent 会话在 host。释放本地 store 锁后再查路由，避免重入锁；
    // 顺序队列保证 truncate 消息先于稍后自动发送的 prompt 到达。
    if is_guest {
        state.relay.guest_truncate(&thread_id, item_id)?;
    }

    let _ = app.emit(acp::EV_THREADS, json!({}));
    let images = images.unwrap_or_default();
    let prompt_text = text.unwrap_or_default().trim().to_string();
    let prompt = (!prompt_text.is_empty() || !images.is_empty()).then_some(prompt_text);
    if prompt.is_some() {
        state
            .pending_prompt_restores
            .lock()
            .unwrap()
            .insert(thread_id.clone());
        state.sleep_inhibitor.set_running(&thread_id, true);
        let _ = app.emit(
            acp::EV_TURN,
            json!({ "threadId": thread_id, "running": true, "stopReason": null }),
        );
    }
    let background_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let should_send = prompt.is_some()
            && background_app
                .state::<AppState>()
                .pending_prompt_restores
                .lock()
                .unwrap()
                .remove(&thread_id);
        if prompt.is_some() {
            background_app
                .state::<AppState>()
                .sleep_inhibitor
                .set_running(&thread_id, false);
        }
        if should_send {
            let prompt = prompt.unwrap_or_default();
            // 恢复完成后与 Composer 共用前端命令展开及模式设置入口。
            let result = if server::is_headless() {
                dispatch_prompt(&background_app, thread_id.clone(), prompt, images)
            } else {
                background_app.emit(
                    remote::EV_REMOTE_PROMPT_DISPATCH,
                    json!({ "threadId": thread_id, "text": prompt, "images": images, "restored": true }),
                ).map_err(|error| error.to_string())
            };
            if let Err(error) = result {
                let state = background_app.state::<AppState>();
                let mut store = state.store.lock().unwrap();
                if let Some(thread) = store.get_mut(&thread_id) {
                    let item = thread.push_system(format!("编辑后重新发送失败：{error}"), "error");
                    let _ = background_app.emit(
                        acp::EV_UPDATE,
                        json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
                    );
                }
                store.save();
                let _ = background_app.emit(
                    acp::EV_TURN,
                    json!({ "threadId": thread_id, "running": false, "stopReason": "error" }),
                );
            }
        }
    });
    Ok(())
}

/// 仅联动自动场景转交链，不把手动 Stage、普通分支或其他自动任务一起停止。
fn auto_cancel_thread_ids(threads: &[Thread], thread_id: &str) -> Vec<String> {
    let automatic: HashMap<&str, &Thread> = threads.iter()
        .filter(|t| t.auto_scene.is_some() && !t.subagent)
        .map(|t| (t.id.as_str(), t)).collect();
    let Some(mut root) = automatic.get(thread_id).map(|t| t.id.as_str()) else {
        return vec![thread_id.to_string()];
    };
    let mut ancestors = HashSet::from([root]);
    while let Some(parent) = automatic[root].stage_source_thread_id.as_deref().filter(|p| automatic.contains_key(p)) {
        if !ancestors.insert(parent) { break; }
        root = parent;
    }
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for thread in threads.iter().filter(|t| automatic.contains_key(t.id.as_str())) {
        if let Some(parent) = thread.stage_source_thread_id.as_deref() {
            children.entry(parent).or_default().push(&thread.id);
        }
    }
    // 先封住上游，再停止下游，防止下游刚接受的任务把已停止的调度器重新打开。
    let mut ids = vec![root];
    let mut seen = HashSet::from([root]);
    let mut index = 0;
    while index < ids.len() {
        if let Some(descendants) = children.get(ids[index]) {
            for &id in descendants {
                if seen.insert(id) { ids.push(id); }
            }
        }
        index += 1;
    }
    ids.into_iter().map(str::to_string).collect()
}

#[test]
fn auto_cancel_covers_only_the_connected_scene_chain() {
    fn thread(id: &str, source: Option<&str>, automatic: bool) -> Thread {
        let mut t = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        t.id = id.into();
        t.stage_source_thread_id = source.map(str::to_string);
        t.parent_thread_id = source.map(str::to_string);
        t.auto_scene = automatic.then(|| "coding".into());
        t
    }
    let mut threads = vec![
        thread("main", None, true),
        thread("code", Some("main"), true),
        thread("computer", Some("code"), true),
        thread("sibling", Some("main"), true),
        thread("manual", Some("main"), false),
        thread("other", None, true),
        thread("readonly", Some("main"), true),
    ];
    threads[6].subagent = true;
    let expected: HashSet<_> = ["main", "code", "computer", "sibling"].map(str::to_string).into();
    for id in ["main", "code", "computer", "sibling"] {
        assert_eq!(auto_cancel_thread_ids(&threads, id)[0], "main");
        assert_eq!(auto_cancel_thread_ids(&threads, id).into_iter().collect::<HashSet<_>>(), expected);
    }
    assert_eq!(auto_cancel_thread_ids(&threads, "manual"), ["manual"]);
    assert_eq!(auto_cancel_thread_ids(&threads, "other"), ["other"]);
    threads.reverse();
    let ordered = auto_cancel_thread_ids(&threads, "computer");
    assert_eq!(ordered[0], "main");
    assert!(ordered.iter().position(|id| id == "code") < ordered.iter().position(|id| id == "computer"));
    threads.reverse();
    // 损坏的父子循环不能使停止操作卡死。
    threads[0].stage_source_thread_id = Some("computer".into());
    assert_eq!(auto_cancel_thread_ids(&threads, "code").into_iter().collect::<HashSet<_>>(), expected);
}

fn background_task_session(state: &AppState, thread_id: &str) -> Result<String, String> {
    let store = state.store.lock().unwrap();
    let thread = store.get(thread_id).ok_or("线程不存在")?;
    if thread.is_roaming_guest() { return Err("漫游会话的后台任务需要在执行端停止".into()); }
    if thread.subagent || thread.agent_kind != AgentKind::Lyra { return Err("该会话无法停止后台任务".into()); }
    thread.acp_session_id.clone().ok_or_else(|| "会话尚未就绪".into())
}

#[tauri::command]
async fn watch_background_task(
    state: State<'_, AppState>,
    thread_id: String,
    job_id: u64,
) -> Result<lyra::tools::BackgroundExit, String> {
    let session = background_task_session(&state, &thread_id)?;
    lyra::tools::watch_bash_job(&session, job_id).await
}

#[tauri::command]
async fn cancel_background_task(
    state: State<'_, AppState>,
    thread_id: String,
    job_id: u64,
) -> Result<lyra::tools::BackgroundExit, String> {
    let session = background_task_session(&state, &thread_id)?;
    lyra::tools::cancel_bash_job(&session, job_id).await
}

#[tauri::command]
async fn cancel_turn(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    thread_id: String,
    _stop_reason: Option<String>,
    _delete_work: Option<bool>,
) -> Result<(), String> {
    let ids = {
        let store = state.store.lock().unwrap();
        // 旧分身 执行记录由调度器取消；调度器已移除，这类记录已无法通过取消处理。
        if store.get(&thread_id).is_some_and(|t| t.subagent) {
            return Err("分身 执行记录只读，无法取消".into());
        }
        auto_cancel_thread_ids(&store.threads, &thread_id)
    };
    // 不持有 store 锁：取消与场景链只读会话树。
    let _ = auto_cancel_thread_ids(&state.store.lock().unwrap().threads, &thread_id);
    let targets: Vec<_> = ids.into_iter()
        .filter(|id| id == &thread_id || running_by_id(&state, id)).collect();
    let results = futures_util::future::join_all(targets.into_iter()
        .map(|id| cancel_single_turn(&app, &state, id))).await;
    // 一个后端停止失败也不能阻止其他后端收到停止请求。
    results.into_iter().collect()
}

async fn cancel_single_turn(
    app: &tauri::AppHandle,
    state: &AppState,
    thread_id: String,
) -> Result<(), String> {
    if state
        .pending_prompt_restores
        .lock()
        .unwrap()
        .remove(&thread_id)
    {
        state.sleep_inhibitor.set_running(&thread_id, false);
        let _ = app.emit(
            acp::EV_TURN,
            json!({ "threadId": thread_id, "running": false, "stopReason": "cancelled" }),
        );
        return Ok(());
    }
    let is_guest = {
        let store = state.store.lock().unwrap();
        store
            .get(&thread_id)
            .is_some_and(|t| t.is_roaming_guest())
    };
    if is_guest {
        return state.relay.guest_cancel(&thread_id);
    }
    let kind = agent_kind_for_thread(&state, &thread_id)?;
    match kind {
        AgentKind::Lyra => state.lyra.cancel(&thread_id).await,
        _ => {}
    }
    Ok(())
}

#[tauri::command]
async fn respond_permission(
    state: State<'_, AppState>,
    request_key: String,
    option_id: String,
) -> Result<(), String> {
    if request_key.starts_with("agy-elicit-") {
        return Err("旧 Antigravity ACP 权限请求已失效".into());
    }
    // 漫游 guest 的权限请求：回传给对端 host
    if state
        .relay
        .guest_respond_permission(&request_key, &option_id)
    {
        return Ok(());
    }
    if state.lyra.has_pending_permission(&request_key) {
        return state.lyra.respond_permission(&request_key, &option_id).await;
    }
    Err("未知或已移除后端的权限请求".into())
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn refresh_environment_variables(app: tauri::AppHandle) -> Result<usize, String> {
    let count = path_env::refresh_process_environment()?;
    // 新 PATH 可能让之前没找到的 CLI 变得可解析，顺带重新检测后端可用性
    spawn_backend_availability_check(app);
    Ok(count)
}

#[tauri::command]
fn get_global_agent_instructions(
    state: State<'_, AppState>,
) -> agent_config::GlobalAgentInstructions {
    agent_config::get_global_instructions(&state.config_dir)
}

#[tauri::command]
fn set_global_agent_instructions(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    content: String,
    enabled_agent_kinds: Vec<String>,
    triggers: Option<Vec<agent_config::PromptTrigger>>,
) -> Result<agent_config::GlobalAgentInstructions, String> {
    let result = agent_config::set_global_instructions(
        &state.config_dir,
        &content,
        &enabled_agent_kinds,
        &triggers.unwrap_or_default(),
    )?;
    let _ = app.emit("instructions:changed", &result);
    Ok(result)
}

#[tauri::command]
async fn set_settings(
    app: tauri::AppHandle,
    _state: State<'_, AppState>,
    settings: Settings,
) -> Result<(), String> {
    apply_runtime_settings(&app, settings, true, false).await
}

/// 只含界面偏好的部分更新：切主题、拖侧栏、收藏模型、无头浏览器/自动模式开关走这里。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPreferencesPatch {
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    workspace_layout: Option<settings::WorkspaceLayoutPrefs>,
    #[serde(default)]
    model_favorites: Option<Vec<String>>,
    #[serde(default)]
    headless_browser_enabled: Option<bool>,
}

/// 轻量原子更新界面偏好。
///
/// 刻意不复用 `apply_runtime_settings`：那会跑 meteor validate、全局热键重注册，
/// 并与设置弹层正在提交的整份 Settings 争抢，导致刚切的主题被旧快照盖回去。
#[tauri::command]
fn patch_ui_preferences(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    patch: UiPreferencesPatch,
) -> Result<Settings, String> {
    let mut headless_changed: Option<bool> = None;
    let mut changed = false;
    let updated = {
        let mut s = state.settings.lock().unwrap();
        if let Some(theme) = patch.theme.filter(|theme| !theme.trim().is_empty()) {
            if s.theme != theme {
                s.theme = theme;
                changed = true;
            }
        }
        if let Some(layout) = patch.workspace_layout {
            let layout = layout.normalized();
            if s.workspace_layout.as_ref() != Some(&layout) {
                s.workspace_layout = Some(layout);
                changed = true;
            }
        }
        if let Some(favorites) = patch.model_favorites {
            // 去空去重，避免前端重复收藏把 settings.json 越写越长。
            let mut seen = HashSet::new();
            let favorites: Vec<String> = favorites
                .into_iter()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty() && seen.insert(id.clone()))
                .collect();
            if s.model_favorites != favorites {
                s.model_favorites = favorites;
                changed = true;
            }
        }
        if let Some(enabled) = patch.headless_browser_enabled {
            if s.headless_browser_enabled != enabled {
                s.headless_browser_enabled = enabled;
                changed = true;
                headless_changed = Some(enabled);
            }
        }
        if changed {
            s.save(&state.config_dir);
        }
        s.clone()
    };
    // 无头开关要让浏览器运行时立即跟上（开/关都算）。
    if let Some(enabled) = headless_changed {
        browser::apply_headless(&app, enabled);
    }
    // 只有真的改了才广播：避免前端因为回声反复处理。
    if changed {
        let _ = app.emit("settings:changed", &updated);
    }
    Ok(updated)
}

/// Apply settings to the live runtime. The headless file watcher uses the same restart rules as
/// the desktop settings command, but does not write the file back after loading it.
async fn apply_runtime_settings(
    app: &tauri::AppHandle,
    mut settings: Settings,
    persist: bool,
    restart_all_agents: bool,
) -> Result<(), String> {
    meteor::validate(&settings)?;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if !settings.jianpu_shortcut.trim().is_empty() {
        normalize_global_shortcut(&settings.jianpu_shortcut).parse::<tauri_plugin_global_shortcut::Shortcut>()
            .map_err(|e| format!("剑谱快捷键无效：{e}"))?;
    }
    let state = app.state::<AppState>();
    let validate_scenes = {
        let old = state.settings.lock().unwrap();
        if persist {
            // Retired data is read-only. Old clients may omit it or carry a
            // stale snapshot; it must not replace either live selection.
            settings.auto_mode = old.auto_mode;
            settings.scene_models.coding.clone_from(&old.scene_models.coding);
        }
        settings.simple_mode && (!old.simple_mode || settings.scene_models != old.scene_models)
    };
    if validate_scenes {
        let scenes = lyra::presets::server_scene_models(&lyra_complete::load_config(&state.config_dir)?)
            .ok_or("中转站尚未指定可用模型")?;
        if !settings::Scene::CONFIGURABLE.iter().all(|scene| matches!(settings.scene_models.get(*scene), [target] if target.agent_kind == "lyra" && scenes["lightweight"].as_str() == Some(target.model.as_str()))) {
            return Err("简易模式的场景模型由中转站管理".into());
        }
    }
    settings.session_auto_cleanup_hours = settings.session_auto_cleanup_hours.max(1);
    // 旧 Antigravity ACP 对话已退休；兼容旧设置始终关闭。保留终端 CLI 路径、账号切换、模型探测与配额。
    settings.antigravity_enabled = false;
    if settings.automation_mcp_enabled && settings.automation_mcp_token.trim().is_empty() {
        settings.automation_mcp_token = uuid::Uuid::new_v4().to_string();
    }
    // 只有 agent 启动配置变化才需要重启进程；编辑器等本地偏好直接生效
    let (restart_lyra, restart_antigravity, antigravity_path_changed, restart_relay, refresh_relay_models, headless, mcp_visibility_changed, sync_automation_mcp, team_skills_changed, team_skills_sync, saved_settings) = {
        let mut s = state.settings.lock().unwrap();
        // 自定义环境变量：先应用（新启动的 agent 子进程继承），再做后续比较。
        settings.apply_custom_env_vars(&s.custom_env_vars);
        let custom_env_changed = s.custom_env_vars != settings.custom_env_vars;
        let context_runtime_changed = s.context_retrieval_mode != settings.context_retrieval_mode;

        let auto_change_project_changed =
            s.auto_change_project_enabled != settings.auto_change_project_enabled;
        if context_runtime_changed {
            settings.apply_context_retrieval_environment();
        }
        let devin_path_changed = s.devin_path != settings.devin_path;
        let codex_cli_path_changed = s.codex_cli_path != settings.codex_cli_path;
        let restart_lyra = restart_all_agents
            || context_runtime_changed
            || auto_change_project_changed
            || custom_env_changed
            || s.lyra_enabled != settings.lyra_enabled
            || s.workbuddy_path != settings.workbuddy_path;
        let antigravity_path_changed = s.antigravity_path != settings.antigravity_path;
        let restart_antigravity = restart_all_agents
            || custom_env_changed
            || s.antigravity_enabled != settings.antigravity_enabled
            || antigravity_path_changed;
        let relay_endpoint_changed = s.relay_server != settings.relay_server
            || s.relay_token != settings.relay_token;
        let restart_relay = relay_endpoint_changed
            || s.relay_groups != settings.relay_groups;
        let headless = (s.headless_browser_enabled != settings.headless_browser_enabled)
            .then_some(settings.headless_browser_enabled);
        let simple_mode_changed = s.simple_mode != settings.simple_mode;
        let mcp_visibility_changed = s.show_automation_mcp_sessions != settings.show_automation_mcp_sessions;
        let refresh_relay_models = !restart_lyra
            && settings.lyra_enabled
            && (relay_endpoint_changed || (simple_mode_changed && settings.simple_mode));
        let automation_mcp_changed = s.automation_mcp_enabled != settings.automation_mcp_enabled
            || s.automation_mcp_port != settings.automation_mcp_port
            || s.automation_mcp_token != settings.automation_mcp_token;
        let sync_automation_mcp = automation_mcp_changed.then(|| settings.clone());
        let starlink_endpoint_changed = s.starlink_host_enabled != settings.starlink_host_enabled
            || s.relay_server != settings.relay_server
            || s.relay_token != settings.relay_token;
        // 团队 Skills 开关或中转站配置变了：刷新斜杠候选与设置页；刚打开开关时顺手同步一次。
        let team_skills_changed = s.team_skills_enabled != settings.team_skills_enabled
            || s.relay_server != settings.relay_server
            || s.relay_token != settings.relay_token
            || s.relay_groups != settings.relay_groups;
        let team_skills_sync = settings.team_skills_enabled && !s.team_skills_enabled;
        *s = settings;
        if persist {
            s.save(&state.config_dir);
        }
        // 锁内克隆：锁外广播，避免监听方（含 Starlink 转发）回读时死锁。
        let saved = s.clone();
        if starlink_endpoint_changed {
            // 开关/token/地址变了：唤醒 host supervisor 立即断开重连或停掉。
            app.state::<starlink::StarlinkState>().host.notify_config_changed();
        }
        (restart_lyra, restart_antigravity, antigravity_path_changed || devin_path_changed || codex_cli_path_changed, restart_relay, refresh_relay_models, headless, mcp_visibility_changed, sync_automation_mcp, team_skills_changed, team_skills_sync, saved)
    };
    // 设置是跨机同步的一部分：本机前端和所有已接入的 Starlink 客户端都靠这个事件刷新。
    let _ = app.emit("settings:changed", &saved_settings);
    if team_skills_changed {
        let _ = app.emit(team_skills::EV_TEAM_SKILLS_CHANGED, json!({}));
    }
    if team_skills_sync {
        team_skills::sync_from_relay_quiet(app.clone());
    }
    if mcp_visibility_changed {
        let _ = app.emit(acp::EV_THREADS, json!({}));
    }
    if let Some(next_settings) = sync_automation_mcp {
        state.automation_mcp.sync_from_settings(&next_settings);
    }
    if let Some(enabled) = headless {
        browser::apply_headless(app, enabled);
    }
    if restart_lyra {
        state.lyra.shutdown();
        state.lyra.refresh_model_options_soon();
    } else if refresh_relay_models {
        state.lyra.notify_config_changed();
    }
    if restart_antigravity {
        state.antigravity.restart();
    }
    if antigravity_path_changed {
        spawn_backend_availability_check(app.clone());
    }
    spawn_antigravity_unlock_patch(app);
    if restart_relay {
        state.relay.restart();
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    sync_global_session_shortcuts(app);
    meteor::sync(app);
    spawn_session_auto_cleanup(app.clone());
    Ok(())
}

/// Management commands run in a short-lived process. Watch their commit marker and reconcile the
/// three persisted server inputs into the already-running headless process.
fn start_headless_config_watcher(app: tauri::AppHandle) {
    if !server::is_headless() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        // 从空基线开始，避免管理命令恰好在 setup 与 watcher 启动之间提交而被漏掉。
        // 已存在的旧 marker 最多导致启动后做一次无害的重复校准。
        let mut marker = String::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let next = server::reload_marker();
            if next == marker {
                continue;
            }
            marker = next;

            let environment_changed = server::sync_server_environment();
            let dir = app.state::<AppState>().config_dir.clone();
            app.state::<starlink::StarlinkState>().host.reload_pairing(&dir);
            let mut settings = Settings::load(&dir);
            server::apply_settings(&mut settings);
            if let Err(error) =
                apply_runtime_settings(&app, settings, false, environment_changed).await
            {
                eprintln!("[nova-server] failed to reload settings: {error}");
            }

            let loaded = ProjectStore::load(&dir);
            let changed = {
                let state = app.state::<AppState>();
                let mut projects = state.projects.lock().unwrap();
                if projects.projects == loaded.projects {
                    false
                } else {
                    *projects = loaded;
                    true
                }
            };
            if changed {
                let state = app.state::<AppState>();
                let projects = state.projects.lock().unwrap().projects.clone();
                server::replace_configured_projects(&projects);
                let _ = app.emit("projects:changed", json!({}));
                eprintln!("[nova-server] project whitelist reloaded");
            }
        }
    });
}

// ===== 团队分享 / 漫游 =====

#[tauri::command]
fn get_relay_status(state: State<'_, AppState>) -> Value {
    state.relay.status()
}

/// 验证中转站连通性（用界面上当前填写的 server+token+groups，未保存也能测）
#[tauri::command]
async fn verify_relay(
    server: String,
    token: String,
    groups: Option<String>,
) -> Result<i64, String> {
    relay::probe_relay(&server, &token, &groups.unwrap_or_default()).await
}

#[tauri::command]
fn get_relay_peers(state: State<'_, AppState>) -> Value {
    state.relay.peers()
}

#[tauri::command]
fn get_relay_inbox(state: State<'_, AppState>) -> Vec<Share> {
    state.relay.inbox_list()
}

/// 把某个会话分享给指定的人
#[tauri::command]
fn share_thread(state: State<'_, AppState>, thread_id: String, to: String) -> Result<(), String> {
    state.relay.share_thread(&thread_id, &to)
}

/// 高级分享：用所选后端 + 模型（默认轻量化场景）按提示词处理会话，跑完自动分享结果
#[tauri::command]
fn advanced_share(
    state: State<'_, AppState>,
    thread_id: String,
    to: String,
    prompt: String,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Thread, String> {
    state.relay.advanced_share(
        &thread_id,
        to,
        prompt,
        agent.unwrap_or_default(),
        model.unwrap_or_default(),
    )
}

/// 接收一条分享，在指定目录新建本地会话，返回新会话 id
#[tauri::command]
fn accept_share(
    state: State<'_, AppState>,
    id: String,
    cwd: String,
    ephemeral: Option<bool>,
) -> Result<String, String> {
    state
        .relay
        .accept_share(&id, &cwd, ephemeral.unwrap_or(false))
}

#[tauri::command]
fn decline_share(state: State<'_, AppState>, id: String) {
    state.relay.decline_share(&id);
}

#[tauri::command]
fn list_roaming_folders(state: State<'_, AppState>) -> Vec<String> {
    current_roaming_project_folders(state.inner())
}

#[tauri::command]
fn is_folder_roaming(state: State<'_, AppState>, cwd: String) -> bool {
    current_roaming_project_folders(state.inner())
        .iter()
        .any(|folder| project_path_key(folder) == project_path_key(&cwd))
}

/// 切换某目录是否允许漫游，返回切换后的状态
#[tauri::command]
fn set_folder_roaming(app: tauri::AppHandle, state: State<'_, AppState>, cwd: String, allowed: bool) -> bool {
    let cwd = if allowed {
        let Some(cwd) = restrict_roaming_folders_to_projects(state.inner(), vec![cwd])
            .into_iter()
            .next()
        else {
            return false;
        };
        cwd
    } else {
        cwd
    };
    {
        let mut roaming = state.roaming.lock().unwrap();
        roaming.set(&cwd, allowed);
    }
    state.relay.publish_folders();
    let _ = app.emit("roaming:changed", current_roaming_project_folders(state.inner()));
    allowed
}

/// 批量替换允许漫游目录，设置页一次保存后只广播一遍。
#[tauri::command]
fn set_roaming_folders(app: tauri::AppHandle, state: State<'_, AppState>, folders: Vec<String>) -> Vec<String> {
    let normalized = restrict_roaming_folders_to_projects(state.inner(), folders);
    {
        let mut roaming = state.roaming.lock().unwrap();
        roaming.folders = normalized.clone();
        roaming.save();
    }
    state.relay.publish_folders();
    let _ = app.emit("roaming:changed", current_roaming_project_folders(state.inner()));
    normalized
}

/// guest：在对端的目录上新建漫游会话
#[tauri::command]
async fn create_roaming_thread(
    state: State<'_, AppState>,
    peer_token: String,
    peer_name: String,
    folder: String,
    agent_kind: Option<AgentKind>,
    model: Option<String>,
    mode: Option<String>,
    first_prompt: Option<String>,
    worktree: Option<bool>,
    worktree_branch: Option<String>,
    worktree_base: Option<String>,
    bot_link: Option<personal_bot::SessionLink>,
) -> Result<Thread, String> {
    let relay = state.relay.clone();
    let default_mode = {
        let s = state.settings.lock().unwrap();
        s.default_mode.clone()
    };
    let mode = mode
        .filter(|s| !s.is_empty())
        .or(Some(default_mode).filter(|s| !s.is_empty()));
    relay
        .create_roaming_thread(
            peer_token,
            peer_name,
            folder,
            agent_kind.unwrap_or(AgentKind::Lyra),
            model.filter(|s| !s.is_empty()),
            mode,
            first_prompt.filter(|s| !s.trim().is_empty()),
            worktree.unwrap_or(false),
            worktree_branch.filter(|s| !s.trim().is_empty()),
            worktree_base.filter(|s| !s.trim().is_empty()),
            bot_link,
        )
        .await
}

/// guest：召回漫游会话——请求 host 把完整会话快照 Flow 回来，
/// 收到后在收件箱选择本地项目接收成本地会话
#[tauri::command]
fn recall_roaming_thread(state: State<'_, AppState>, thread_id: String) -> Result<(), String> {
    state.relay.recall_roaming_thread(&thread_id)
}

/// guest：请求对端（host）已启用后端的可选模型/模式列表，
/// 漫游时用对方的模型列表而非本机的（结果经 relay:peer-models 事件回传前端）
#[tauri::command]
fn request_peer_models(state: State<'_, AppState>, peer_token: String) {
    state.relay.request_peer_models(peer_token);
}

/// host：对收到的漫游请求作出应答（接受/拒绝）
#[tauri::command]
fn respond_roam_request(
    state: State<'_, AppState>,
    req_id: String,
    accept: bool,
    prompt: Option<String>,
    folder: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    worktree: Option<bool>,
    worktree_branch: Option<String>,
    worktree_base: Option<String>,
    duration_minutes: Option<u64>,
) -> Result<(), String> {
    state.relay.respond_roam_request(
        &req_id,
        accept,
        prompt,
        folder,
        model,
        mode,
        worktree,
        worktree_branch,
        worktree_base,
        duration_minutes,
    )
}

/// 强制重启所有 agent 进程；会话上下文在下次发消息时自动恢复。
#[tauri::command]
async fn restart_agents(state: State<'_, AppState>) -> Result<(), String> {
    state.lyra.shutdown();
    state.antigravity.shutdown();
    Ok(())
}

#[tauri::command]
async fn migrate_model_selections(state: State<'_, AppState>, targets: Vec<Value>) -> Result<Vec<Value>, String> {
    if targets.len() > 256 { return Err("一次最多迁移 256 个模型选择".into()); }
    let env = backend_migration::env(&state.settings.lock().unwrap());
    let result = backend_migration::selections(&state.config_dir, &env, &targets)?;
    state.lyra.notify_config_changed();
    Ok(result)
}

#[tauri::command]
async fn get_status(state: State<'_, AppState>) -> Result<Value, String> {
    let connected = state.agent_enabled(&AgentKind::Lyra)
        || state.agent_enabled(&AgentKind::Antigravity);
    Ok(json!({ "connected": connected, "agent": {"name": "lyra", "title": "Lyra"},
        "migrationWarnings": state.backend_migration_errors }))
}

#[tauri::command]
fn get_logs() -> Vec<String> {
    Vec::new()
}

/// 注册 Tauri 事件监听：本机 agent 产生的 update/turn/permission 事件，
/// 若属于「被别人漫游」的会话，则原样转发给对应 guest。
/// Browser acts of a turn become an auto-recorded route when the turn ends normally
/// (see tool_experience::finish_turn); cancelled or failed turns only drop their trail.
fn register_experience_trails(app: &tauri::AppHandle) {
    let handle = app.clone();
    app.listen(acp::EV_TURN, move |e| {
        let Ok(v) = serde_json::from_str::<Value>(e.payload()) else { return };
        let Some(tid) = v["threadId"].as_str().map(str::to_owned) else { return };
        if v["running"].as_bool().unwrap_or(false) { return; }
        let keep = matches!(v["stopReason"].as_str(), Some("end_turn" | "max_turn_requests"));
        let (session_id, cwd) = handle
            .state::<AppState>()
            .store
            .lock()
            .unwrap()
            .get(&tid)
            .map(|t| (t.acp_session_id.clone(), Some(t.cwd.clone())))
            .unwrap_or((None, None));
        tauri::async_runtime::spawn_blocking(move || {
            let suffix = cwd.and_then(|c| dunce::canonicalize(c).ok()).map(|c| format!(":{}", c.display()));
            tool_experience::finish_turn(
                &tool_experience::dir(),
                |o| tool_experience::owner_matches(o, &tid, session_id.as_deref(), suffix.as_deref()),
                keep,
            );
        });
    });
}

fn register_roaming_forwarders(app: &tauri::AppHandle, relay: Arc<RelayManager>) {
    let r = relay.clone();
    app.listen(acp::EV_UPDATE, move |e| {
        if let Ok(v) = serde_json::from_str::<Value>(e.payload()) {
            if let Some(tid) = v["threadId"].as_str() {
                if r.is_hosted(tid) {
                    r.forward_local_update(tid, &v["op"]);
                }
            }
        }
    });

    let r = relay.clone();
    app.listen(acp::EV_TURN, move |e| {
        if let Ok(v) = serde_json::from_str::<Value>(e.payload()) {
            if let Some(tid) = v["threadId"].as_str() {
                let running = v["running"].as_bool().unwrap_or(false);
                if r.is_hosted(tid) {
                    r.forward_local_turn(tid, running, &v["stopReason"]);
                }
                // 高级分享：处理线程跑完，自动把结果分享出去
                if !running && r.is_advanced(tid) {
                    if let Some(to) = r.finish_advanced_if_any(tid) {
                        r.log_line(format!("[relay] 高级分享已发送给 {to}"));
                    }
                }
            }
        }
    });

    let r = relay.clone();
    app.listen(acp::EV_PERMISSION, move |e| {
        if let Ok(v) = serde_json::from_str::<Value>(e.payload()) {
            if let Some(tid) = v["threadId"].as_str() {
                if r.is_hosted(tid) {
                    r.forward_local_permission(tid, &v);
                }
            }
        }
    });

    let r = relay.clone();
    app.listen(acp::EV_PERMISSION_RESOLVED, move |e| {
        if let Ok(v) = serde_json::from_str::<Value>(e.payload()) {
            if let Some(key) = v["requestKey"].as_str() {
                r.forward_local_permission_resolved(key);
            }
        }
    });

    // host 生成 AI 标题后，同步给 guest，让漫游会话标题与本机一致
    let r = relay.clone();
    app.listen(acp::EV_TITLE_GENERATED, move |e| {
        if let Ok(v) = serde_json::from_str::<Value>(e.payload()) {
            if let Some(tid) = v["threadId"].as_str() {
                if r.is_hosted(tid) {
                    r.forward_local_title(tid);
                }
            }
        }
    });
}

pub const fn nova_data_dir_name() -> &'static str {
    data_dir_name(cfg!(debug_assertions))
}

const fn data_dir_name(debug: bool) -> &'static str {
    if debug {
        ".novadev"
    } else {
        ".nova"
    }
}

#[cfg(test)]
mod data_dir_tests {
    #[test]
    fn build_profiles_use_separate_data_directories() {
        assert_eq!(super::data_dir_name(true), ".novadev");
        assert_eq!(super::data_dir_name(false), ".nova");
    }
}

/// 全应用统一数据目录：开发构建使用 `~/.novadev`，正式构建使用 `~/.nova`。
/// 相比 Tauri 默认的 `%APPDATA%/<identifier>`，它跨项目、跨安装位置、跨版本都稳定，
/// 便于用户直接找到；worktree、CLI 工具、会话、记忆等都放在这里。
pub fn nova_data_dir(app: &tauri::AppHandle) -> PathBuf {
    if let Some(dir) = server::data_dir_override() {
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    let name = nova_data_dir_name();
    let dir = app
        .path()
        .home_dir()
        .map(|h| h.join(name))
        // 极端情况下取不到主目录：回退到旧的 app_data_dir，保证永不 panic。
        .unwrap_or_else(|_| {
            app.path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(name))
        });
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Antigravity CLI 终端状态接收子模式（`nova --agy-state-sink`）：
/// 读取 stdin 状态 JSON 写入环境变量指定的文件并立即退出，绝不启动 GUI/WebView。
pub fn maybe_run_agy_state_sink() -> bool {
    workspace_terminal::maybe_run_agy_state_sink()
}

/// Antigravity CLI 外部编辑器快速提示词注入子模式（`nova --agy-prompt-editor <file>`）：
/// 命中 Nova 暂存的长提示词时直接合并写入临时文件并退出，否则透明透传原编辑器。
pub fn maybe_run_agy_prompt_editor() -> bool {
    workspace_terminal::maybe_run_agy_prompt_editor()
}

/// 旧 AGY 聊天 ACP 工具桥入口已退休。识别过期参数并立即拒绝，避免误启动 GUI；
/// 终端与其他 CLI 的通用 `--mcp-automation` 路径仍独立保留。
pub fn maybe_run_antigravity_mcp_bridge() -> bool {
    if std::env::args().any(|arg| arg == antigravity::sidecar::MCP_BRIDGE_CLI_FLAG) {
        eprintln!("旧 Antigravity ACP 工具桥已退休");
        std::process::exit(2);
    }
    false
}

/// 外部自动化 stdio MCP 桥接子模式（`nova --mcp-automation`）：
/// 命中则跳过 GUI/WebView 与单实例锁，通过本机回环 HTTP 将意图转发给主进程。
pub fn maybe_run_automation_mcp_bridge() -> bool {
    automation_mcp::maybe_run_cli()
}

/// Lyra agent 原生入口（`nova lyra`）：命中则执行 stdio bridge 协议并退出，不启动 GUI。
pub fn maybe_run_lyra() -> bool {
    lyra::maybe_run()
}

/// 自更新内部 helper 入口：命中则替换旧 exe 并退出，不启动 GUI。
pub fn maybe_run_update_helper() -> bool {
    updater::maybe_run_apply_helper()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    // 开发构建与正式构建共用同一 identifier 时会争抢同一个 WebView2 用户数据目录：
    // 同一 UDF 下 EnvironmentOptions 不同的实例无法共存，后启动者创建 webview 会报
    // 0x80010108。把开发构建的应用目录整体隔离到独立标识下，两者可同时运行。
    #[cfg(debug_assertions)]
    {
        let identifier = context.config().identifier.clone();
        context.config_mut().identifier = format!("{identifier}.dev");
    }

    let terminals = workspace_terminal::TerminalManager::default();
    // Starlink：A 机（client）拦截 invoke 转发到 B 机；B 机（host）用 channel_interceptor
    // 把远端 channel 推回去，并用 starlink-asset 协议回传目标机图片。
    let starlink_state = starlink::StarlinkState::new();
    let builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init())
        .manage(terminals.clone())
        .manage(starlink_state.clone())
        .channel_interceptor({
            let host = starlink_state.host.clone();
            move |_webview, callback, index, body| host.intercept_channel(callback, index, body)
        })
        .register_asynchronous_uri_scheme_protocol("starlink-asset", {
            let client = starlink_state.client.clone();
            move |_context, request, responder| {
                let path = starlink::decode_asset_path(request.uri().path());
                // 闭包是 Fn（会被多次调用），每次请求都要单独持有一份 Arc。
                let client = client.clone();
                tauri::async_runtime::spawn(async move {
                    responder.respond(client.handle_asset_protocol(path).await);
                });
            }
        });
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());

    // Nova 不消费 tao 的 DeviceEvent。避免前台拖动时 UI 线程为每个原始鼠标包
    // 额外处理 WM_INPUT 和内部重绘。仅在 setup 前设置，Meteor 随后自行注册键盘。
    #[cfg(windows)]
    let builder = builder.device_event_filter(tauri::DeviceEventFilter::Always);

    builder
        .setup(move |app| {
            #[cfg(windows)]
            spawn_single_instance_focus_listener(app.handle());

            // 数据目录必须最先确定，后续窗口还原/更新都要读取其中的 marker。
            let dir = nova_data_dir(app.handle());
            nova_tools_native::context::set_data_root(dir.clone());
            if let Err(error) = agent_config::sync_global_instructions(&dir) {
                eprintln!("[agent-config] 启动同步失败：{error}");
            }
            // 旧版额度租借若异常退出可能残留明文凭证目录，启动时顺手删除。
            let _ = std::fs::remove_dir_all(std::env::temp_dir().join("Nova-borrowed-credentials"));

            // 清理上次自更新留下的旧 exe
            updater::cleanup_old();

            // GUI 窗口保持隐藏，等前端应用可靠主题后通过 show_main_window 显示；
            // headless 模式没有前端，只记录启动状态。
            if server::is_headless() {
                eprintln!("[nova-server] headless runtime started");
            }

            // 不再在启动时强制替换重启。若本地已有暂存好的新版本：前端会显示「可更新」角标，
            // 后端的空闲提示定时器会在没有任务时弹窗让用户选择是否现在更新（用户主导）。

            let mut store = ThreadStore::load_runtime(dir.clone())?;
            let thread_trash = ThreadTrashStore::load(&dir);
            let mut projects = ProjectStore::load(&dir);
            // 迁移：项目列表为空时从既有会话提取目录
            if projects.projects.is_empty() && !store.threads.is_empty() {
                let mut sorted: Vec<_> = store.threads.iter().collect();
                sorted.sort_by_key(|t| t.updated_at);
                for t in sorted {
                    if std::path::Path::new(&t.cwd).is_dir() {
                        projects.touch(&t.cwd);
                    }
                }
            }
            let mut settings = Settings::load(&dir);
            let backend_migration_errors = backend_migration::migrate(&dir, &mut store, &mut settings)
                .unwrap_or_else(|error| vec![format!("后端自动迁移失败，原配置已保留：{error}")]);
            server::apply_settings(&mut settings);
            if server::is_headless()
                && (settings.relay_server.trim().is_empty()
                    || settings.relay_token.trim().is_empty())
            {
                return Err(
                    "Nova server 需要 relay server 和 token（命令行参数、环境变量或 settings.json）"
                        .into(),
                );
            }
            let configured_projects = server::configured_projects();
            if !configured_projects.is_empty() {
                // 显式白名单覆盖历史最近项目，防止服务器复用旧数据目录时意外暴露其他路径。
                projects.projects.clear();
            }
            for project in configured_projects {
                if project.is_dir() {
                    projects.touch(&project.to_string_lossy());
                } else {
                    eprintln!(
                        "[nova-server] ignored missing project: {}",
                        project.display()
                    );
                }
            }
            let windows_shell_shim_enabled = settings.windows_shell_shim_enabled;
            // 集中 skills → 各后端全局目录的软链接/联接（启动时先同步一次）
            let _ = skills::sync_skills_to_backends(&dir);
            let roaming = RoamingStore::load(&dir);
            let worktrees = WorktreeStore::load(&dir);
            settings.apply_context_retrieval_environment();
            settings.apply_custom_env_vars(&std::collections::HashMap::new());
            // 查询时按需 mmap 加载索引；启动不遍历历史项目/worktree，也不为闲置仓库启动索引轮询。
            let context_service =
                context_service::ContextService::start(&dir).unwrap_or_else(|error| {
                    eprintln!("[fast-context] native context service disabled: {error}");
                    context_service::ContextService::disabled()
                });
            let lyra = LyraRuntime::new(app.handle().clone());
            let antigravity = AntigravityRuntime::new(app.handle().clone());
            // Lyra 进程内运行时：会话/技能/配置目录锚定到当前 profile 的数据根
            // （debug 构建不回退到 release 的 ~/.nova）。
            lyra::set_nova_root(dir.clone());
            lyra::raw_provider::start(&dir);
            let automation_mcp = automation_mcp::AutomationMcpManager::new(app.handle().clone(), dir.clone());
            if settings.automation_mcp_enabled && settings.automation_mcp_token.trim().is_empty() {
                settings.automation_mcp_token = uuid::Uuid::new_v4().to_string();
                settings.save(&dir);
            }
            let initial_automation_settings = settings.clone();
            let relay = RelayManager::new(app.handle().clone(), dir.clone());

            // 先补齐旧轮次；按模型 ID 重算旧金额一次，没有新版价表则等待首次同步。
            let mut usage = usage::UsageLedger::load(&dir);
            usage.reprice_history();
            usage.flush();
            let usage = Arc::new(Mutex::new(usage));
            usage::start(usage.clone());

            app.manage(AppState {
                store: Mutex::new(store),
                usage,
                thread_trash: Mutex::new(thread_trash),
                projects: Mutex::new(projects),
                settings: Mutex::new(settings),
                windows_shell_shim_enabled,
                backend_migration_errors,
                roaming: Mutex::new(roaming),
                worktrees: Mutex::new(worktrees),
                _context_service: context_service,
                lyra,
                antigravity,
                codex_accounts: Arc::new(
                    workspace_terminal::codex::accounts::CodexAccountManager::new(dir.clone()),
                ),
                terminals,
                automation_mcp: automation_mcp.clone(),
                relay: relay.clone(),
                config_dir: dir.clone(),
                // 启动即视为一次活动，避免刚开机就触发静默升级
                last_activity_ms: Mutex::new(now_ms()),
                active_thread: Mutex::new(None),
                visible_threads: Mutex::new(HashSet::new()),
                starlink_host: app.state::<starlink::StarlinkState>().host.clone(),
                backend_availability: Mutex::new(HashMap::new()),
                pending_prompt_restores: Mutex::new(HashSet::new()),
                time_machine_lock: Mutex::new(()),
                sleep_inhibitor: sleep_inhibitor::SleepInhibitor::new(),
            });
            automation_mcp.sync_from_settings(&initial_automation_settings);
            browser::init(app.handle());
            meteor::start(app.handle());
            // nova_control（团队/个人 Skill 自操作）需要 AppHandle 才能读写中转站与个人 skills 目录。
            nova_control::init(app.handle().clone());

            #[cfg(windows)]
            {
                if let Some(win) = app.get_webview_window("main") {
                    window_chrome::install(&win);
                }
                agent_glow::init(app.handle());
            }
            jianpu::init(app.handle());

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            sync_global_session_shortcuts(app.handle());
            spawn_session_auto_cleanup(app.handle().clone());
            let cleanup_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tokio::time::{sleep, Duration};
                loop {
                    sleep(Duration::from_secs(60 * 60)).await;
                    spawn_session_auto_cleanup(cleanup_app.clone());
                }
            });

            // Tool API 已移除，清理旧版本遗留的失效连接信息。
            let _ = std::fs::remove_file(dir.join("tool-api.json"));
            let legacy_dir = dir.clone();
            tauri::async_runtime::spawn_blocking(move || remove_legacy_data(&legacy_dir));

            // 启动后并发检测各后端 CLI 可用性（只解析 PATH，零成本），
            // 前端据结果只显示真正可用的后端
            spawn_backend_availability_check(app.handle().clone());
            spawn_antigravity_unlock_patch(app.handle());

            // 模型列表：先从 ~/.nova/model-options/ 灌入内存，前端 get_model_options 几乎瞬时返回；
            // 再对默认（首个已启用）后端主动 fetch，不等前端 bootstrap 排队。
            {
                let state = app.state::<AppState>();
                let dir = state.config_dir.clone();
                if let Some(v) = model_cache::load(&dir, AgentKind::Lyra.as_str()) {
                    state.lyra.seed_model_options(v);
                }
                if let Some(v) = model_cache::load(&dir, AgentKind::Antigravity.as_str()) {
                    state.antigravity.seed_model_options(v);
                }
                // Lyra 进程内拉取零成本，启动时静默刷新，
                // 避免首次打开模型选择器才生成 ~/.nova/model-options/lyra.json。
                if state.agent_enabled(&AgentKind::Lyra) {
                    state.lyra.spawn_revalidate_model_options();
                }
            }

            let history_plan=app.state::<AppState>().store.lock().unwrap().take_history_inventory();
            if let Some((root,work))=history_plan{
                let owner=app.handle().clone();
                tauri::async_runtime::spawn_blocking(move||{
                    match work.run(&root){
                        Ok(rows)=>owner.state::<AppState>().store.lock().unwrap().promote_history(rows),
                        Err(err)=>eprintln!("[threads] 历史导入暂未结束，保留旧数据，重启可续：{err}"),
                    }
                });
            }

            // 会话后台落盘器：普通更新仅克隆并写入脏会话；删除等结构变化才做全量快照。
            // ThreadStore 锁内不再执行 JSON 序列化，工具完成事件不会被大历史阻塞。
            {
                let save_notify = {
                    let state = app.state::<AppState>();
                    let store = state.store.lock().unwrap();
                    store.save_notify_handle()
                };
                let flush_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        // notify_one 在无等待者时会存 permit，启动前的 save 也不会丢
                        save_notify.notified().await;
                        // 防抖窗口：聚合流式期间密集的 save 请求
                        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                        let snapshot = {
                            let state = flush_app.state::<AppState>();
                            let mut store = state.store.lock().unwrap();
                            store.take_persist_snapshot()
                        };
                        if let Some(mut snapshot) = snapshot {
                            let result = tauri::async_runtime::spawn_blocking(move || {
                                let result = ThreadStore::write_persist_snapshot(&mut snapshot);
                                (snapshot, result)
                            })
                            .await;
                            match result {
                                Ok((_, Ok(()))) => {}
                                Ok((snapshot, Err(error))) => {
                                    eprintln!("[threads] 后台保存会话失败：{error}");
                                    let state = flush_app.state::<AppState>();
                                    state
                                        .store
                                        .lock()
                                        .unwrap()
                                        .retry_persist_snapshot(&snapshot);
                                }
                                Err(error) => {
                                    // worker panic 时 snapshot 已随任务丢失，保守退回全量持久化。
                                    eprintln!("[threads] 后台保存 worker 失败：{error}");
                                    let state = flush_app.state::<AppState>();
                                    state.store.lock().unwrap().save();
                                }
                            }
                        }
                    }
                });
            }

            // 漫游 host：把本机被漫游会话的更新/轮次/权限事件转发给 guest
            register_experience_trails(app.handle());
            register_roaming_forwarders(app.handle(), relay.clone());
            // 连接中转站（未配置 token 时内部直接返回）
            relay.restart();
            // Starlink 本机 host：开关打开且配了团队 token 时连中转站等远端接入。
            starlink::start_host(app.handle().clone());
            layout::start(app.handle().clone());
            schedule::start(app.handle());
            orchestrator::start(app.handle());
            // `Nova server config/project ...` 由独立管理进程写盘；运行实例监听提交标记，
            // 无需重启即可同步设置、环境变量与项目白名单。
            start_headless_config_watcher(app.handle().clone());

            // 自动更新：桌面端和无头模式都由后端 tokio 定时检测并静默下载暂存（每 10 分钟）。
            // 放后端而非前端 setInterval：WebView 计时器在窗口最小化/隐藏时会被严重节流甚至暂停；
            // 无头模式则根本没有前端。桌面端下载就绪后额外发事件显示可更新角标。
            let update_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tokio::time::{sleep, Duration};
                sleep(Duration::from_secs(3)).await; // 稍等，避开启动高峰（拉会话/连中转站）
                loop {
                    if let Ok(info) = updater::check(&update_app).await {
                        if info["hasUpdate"].as_bool().unwrap_or(false) {
                            if info["staged"].as_bool().unwrap_or(false) {
                                if !server::is_headless() {
                                    // 已暂存好（上次会话或本次刚下完）：通知桌面端显示角标
                                    let _ = update_app.emit(updater::EV_AVAILABLE, info);
                                }
                            } else if let Ok(res) =
                                updater::download_and_stage(update_app.clone()).await
                            {
                                if res["ready"].as_bool().unwrap_or(false) && !server::is_headless()
                                {
                                    if let Ok(info2) = updater::check(&update_app).await {
                                        let _ = update_app.emit(updater::EV_AVAILABLE, info2);
                                    }
                                }
                            }
                        }
                    }
                    sleep(Duration::from_secs(10 * 60)).await;
                }
            });

            // 已暂存新版本且当前空闲（没有会话运行）时：桌面端弹窗确认；
            // 无头模式没有可交互前端，因此满足同样条件后直接应用并重启。桌面端每版本只提示一次。
            let prompt_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tokio::time::{sleep, Duration};
                let mut prompted: Option<String> = None;
                sleep(Duration::from_secs(60)).await;
                loop {
                    if let Some(ver) = updater::staged_upgrade_version(&prompt_app) {
                        let idle = {
                            let state = prompt_app.state::<AppState>();
                            !any_session_running(&state)
                        };
                        if idle {
                            if server::is_headless() {
                                eprintln!("[nova-server] 空闲，正在自动更新至 {ver}");
                                if let Err(error) = updater::apply_staged(prompt_app.clone(), None).await
                                {
                                    eprintln!("[nova-server] 自动更新失败：{error}");
                                }
                            } else if prompted.as_deref() != Some(ver.as_str()) {
                                if let Ok(info) = updater::check(&prompt_app).await {
                                    // 在线检查可能刚发现比暂存包更高的版本。只有暂存包仍是
                                    // 当前最新版时才提示，绝不把中间版本伪装成最新版应用。
                                    let is_same_staged = info["staged"].as_bool().unwrap_or(false)
                                        && info["latest"].as_str() == Some(ver.as_str());
                                    if is_same_staged {
                                        let _ = prompt_app.emit(updater::EV_PROMPT, info);
                                        prompted = Some(ver);
                                    }
                                }
                            }
                        }
                    }
                    sleep(Duration::from_secs(60)).await;
                }
            });
            Ok(())
        })
        .invoke_handler({
            let client = starlink_state.client.clone();
            // Starlink 激活时先把 main webview 的 invoke 转发给目标机；未命中再交回本机命令表。
            let handler: Box<dyn Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync> =
                Box::new(tauri::generate_handler![
            meteor::meteor_open,
            meteor::meteor_context,
            meteor::meteor_submit,
            meteor::meteor_paste,
            meteor::meteor_cancel,
            meteor::meteor_set_shortcut_recording,
            layout::layout_cmd,
            vault::vault_list,
            vault::vault_save,
            vault::vault_delete,
            schedule::schedule_list,
            schedule::schedule_create,
            schedule::schedule_update,
            schedule::schedule_delete,
            schedule::schedule_toggle,
            schedule::schedule_run_now,
            schedule::schedule_list_runs,
            schedule::schedule_occurrences,
            schedule::schedule_preview_next,
            orchestrator::delegate_snapshot,
            orchestrator::delegate_set_session_config,
            orchestrator::delegate_clear_session_config,
            orchestrator::delegate_save_preset,
            orchestrator::delegate_delete_preset,
            orchestrator::delegate_cancel_activity,
            orchestrator::delegate_build_brief,
            orchestrator::delegate_reset_target_session,
            workspace_terminal::terminal_create,
            workspace_terminal::terminal_write,
            workspace_terminal::terminal_write_prompt,
            workspace_terminal::switch_agy_terminal_model,
            workspace_terminal::terminal_resize,
            workspace_terminal::terminal_ack,
            workspace_terminal::terminal_attach,
            workspace_terminal::terminal_detach,
            workspace_terminal::terminal_redraw,
            workspace_terminal::terminal_close,
            workspace_terminal::terminal_runtime_snapshot,
            workspace_terminal::get_agy_terminal_prompts,
            workspace_terminal::get_agy_terminal_turns,
            workspace_terminal::get_agy_terminal_swarm,
            workspace_terminal::get_terminal_cli_phase,
            workspace_terminal::get_terminal_cli_state,
            workspace_terminal::save_terminal_attachments,
            workspace_terminal::terminal_paste_agy_images,
            workspace_terminal::handoff_agy_terminal_thread,
            workspace_terminal::codex::handoff_codex_terminal_thread,
            workspace_terminal::codex::submit_codex_terminal_ask,
            workspace_terminal::codex::skip_codex_terminal_ask,
            browser::chrome_browser_ui,
            browser::chrome_dependency_status,
            browser::headless_browser_view,
            browser::headless_browser_open,
            browser::headless_browser_control,
            browser::headless_browser_new_tab,
            browser::headless_browser_close_tab,
            tool_experience::knowledge_graph,
            jianpu::jianpu_toggle,
            jianpu::jianpu_status,
            jianpu::jianpu_list,
            jianpu::jianpu_get,
            jianpu::jianpu_image,
            jianpu::jianpu_delete,
            jianpu::jianpu_learn,
            image_generation::image_command_context,
            list_threads,
            usage_stats,
            price_session,
            search_threads,
            load_threads,
            get_thread,
            session_diagnostics::export_thread_diagnostics,
            nova_recent_provider_responses,
            get_thread_view,
            get_thread_history_page,
            get_thread_history_at,
            get_thread_items,
            inspect_thread_context,
            inspect_project_memory,
            list_projects,
            remove_project,
            scratch_dir,
            check_update,
            download_staged_update,
            apply_staged_update,
            report_activity,
            show_main_window,
            set_window_background_color,
            minimize_window,
            toggle_window_maximize,
            start_window_drag,
            updater::get_window_layout,
            updater::set_window_layout,
            take_restore_thread,
            take_restore_bots,
            signature_pending,
            reconnect_antigravity_account,
            list_antigravity_accounts,
            get_antigravity_quota,
            switch_antigravity_account,
            login_antigravity_account,
            sync_antigravity_account,
            rename_antigravity_account,
            delete_antigravity_account,
            export_antigravity_accounts,
            import_antigravity_accounts,
            list_codex_accounts,
            get_codex_quota,
            switch_codex_account,
            login_codex_account,
            sync_codex_account,
            rename_codex_account,
            delete_codex_account,
            export_codex_accounts,
            import_codex_accounts,
            create_thread,
            personal_bot::personal_bot_lightweight,
            personal_bot::bot_drive_listing,
            bot_history::personal_bot_store,
            personal_bot::claim_bot_input,
            personal_bot::bot_work_status,
            personal_bot::bot_brain_turn,
            personal_bot::bot_inspect_session,
            personal_bot::bot_mark_brain_thread,
            personal_bot::bot_rollback_brain_turn,
            personal_bot::personal_bot_summarize,
            create_terminal_thread,
            create_stage_thread,
            vega::vega_action,
            delete_thread,
            delete_threads,
            delete_project_threads,
            open_in_editor,
            open_file_default,
            workspace_files::list_workspace_directory,
            workspace_files::preview_workspace_file,
            workspace_files::workspace_git_status,
            workspace_files::workspace_git_diff,
            workspace_files::workspace_git_image,
            workspace_files::save_workspace_file,
            workspace_files::search_workspace_files,
            read_local_attachment,
            revert_file_changes,
            open_in_explorer,
            open_in_terminal,
            open_url,
            create_time_machine_checkpoint,
            get_time_machine_timeline,
            get_time_machine_training_digest,
            set_time_machine_checkpoint_outcome,
            get_time_machine_checkpoint_preview,
            restore_time_machine_checkpoint,
            delete_time_machine_context,
            fork_thread,
            rename_thread,
            notify_fire_done,
            set_prompt_queue_pending,
            set_thread_model,
            set_thread_mode,
            set_thread_reasoning_effort,
            set_thread_starred,
            set_thread_unread,
            set_thread_agent,
            bind_thread_to_lyra,
            get_devin_terminal_models,
            get_codex_terminal_models,
            get_model_options,
            refresh_lyra_config,
            get_lyra_config,
            get_lyra_catalogs,
            get_lyra_presets,
            fetch_lyra_models,
            lyra_login_status,
            lyra_login_start,
            lyra_login_poll,
            nova_agy_provider_accounts,
            nova_agy_provider_auth_status,
            save_lyra_config,
            test_lyra_mcp_server,
            probe_lyra_mcp_servers,
            get_slash_commands,
            send_prompt,
            truncate_thread,
            cancel_turn,
            watch_background_task,
            cancel_background_task,
            respond_permission,
            get_settings,
            set_settings,
            refresh_environment_variables,
            get_global_agent_instructions,
            set_global_agent_instructions,
            get_backend_availability,
            restart_agents,
            get_status,
            migrate_model_selections,
            get_logs,
            get_relay_status,
            verify_relay,
            get_relay_peers,
            get_relay_inbox,
            share_thread,
            advanced_share,
            generate_thread_title,
            accept_share,
            decline_share,
            list_roaming_folders,
            is_folder_roaming,
            set_folder_roaming,
            set_roaming_folders,
            create_roaming_thread,
            recall_roaming_thread,
            request_peer_models,
            respond_roam_request,
            directory_exists,
            clipboard_file_paths,
            clipboard_image,
            is_git_repo,
            list_branches,
            request_peer_branches,
            list_worktrees,
            remove_worktree,
            merge_worktree_thread,
            list_skills,
            get_skills_dir,
            install_skill,
            remove_skill,
            sync_skills,
            list_team_skills,
            sync_team_skills,
            get_team_skill,
            publish_team_skill,
            publish_team_skill_path,
            publish_team_skill_zip_bytes,
            remove_team_skill,
            remove_thread_team_skill,
            get_automation_mcp_status,
            regenerate_automation_mcp_token,
            starlink::starlink_status,
            starlink::starlink_publish_window_tabs,
            starlink::bots::starlink_claim_bot,
            starlink::bots::starlink_finish_bot,
            starlink::starlink_claim_tab_edit,
            starlink::starlink_finish_tab_edit,
            starlink::get_host_window_tabs,
            starlink::starlink_connect,
            starlink::starlink_disconnect,
            starlink::starlink_set_host_enabled,
            starlink::starlink_pairing_code,
            starlink::starlink_subscribe,
            starlink::starlink_unsubscribe,
            starlink::starlink_emit,
            starlink::starlink_browse_dir,
            starlink::starlink_read_local_file,
            starlink::starlink_write_local_file,
            install_skill_zip_bytes,
            patch_ui_preferences,
            export_antigravity_accounts_content,
            import_antigravity_accounts_content,
            export_codex_accounts_content,
            import_codex_accounts_content,
            session_diagnostics::export_thread_diagnostics_bytes,
            storage::scan_storage,
            storage::clean_storage
        ]);
            move |invoke: tauri::ipc::Invoke<tauri::Wry>| match client.maybe_forward_invoke(invoke) {
                Ok(()) => true,
                Err(invoke) => handler(invoke),
            }
        })
        .build(context)
        .expect("Nova 启动失败")
        .run(|app, event| {
            if let tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }), .. }
                | tauri::RunEvent::WebviewEvent { label, event: tauri::WebviewEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }), .. } = &event {
                if label == "main" { workspace_files::allow_dropped_files(paths); }
            }
            #[cfg(windows)]
            if let tauri::RunEvent::WindowEvent { label, event, .. } = &event {
                if label == "main" {
                    match event {
                        tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => updater::remember_window_layout(app, false),
                        tauri::WindowEvent::CloseRequested { .. } => updater::remember_window_layout(app, true),
                        _ => {}
                    }
                }
            }
            if let tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. } = &event {
                if label == "main" {
                    app.state::<workspace_terminal::TerminalManager>().close_all();
                    // A hidden Meteor window would otherwise keep a closed instance alive,
                    // still owning the Meteor shortcut and dev-priority marker.
                    app.exit(0);
                }
            }
            if let tauri::RunEvent::Exit = event {
                browser::stop_headless(app);
                // 先保存录制并卸载钩子，再恢复指针。
                jianpu::exit();
                #[cfg(windows)]
                agent_glow::exit();
                app.state::<workspace_terminal::TerminalManager>().close_all();
                let state = app.state::<AppState>();
                // 临时会话随程序关闭一并删除，并清理其临时工作目录。
                // save 已改为后台节流、每会话独立落盘；退出时必须无条件同步 save_now，
                // 把 flusher 尚未来得及写的脏数据一并落盘。
                let removed = {
                    let mut store = state.store.lock().unwrap();
                    let removed = store.purge_ephemeral();
                    store.save_now();
                    removed
                };
                state.store.lock().unwrap().cleanup_unused_scratch_dirs(
                    &removed,
                    &state.thread_trash.lock().unwrap(),
                );
                // 退出时杀掉全部后端进程（连同其子进程树）。
                tauri::async_runtime::block_on(shutdown_agent_processes(&state));
            }
        });
}
