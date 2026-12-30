//! Simplified In-Session Delegation Runtime (`会话内指挥协作者`).
//!
//! Manages per-session delegation configs, presets, live delegation activities,
//! commander brief generation & ACP revision deduplication, and the `nova_delegate`
//! tool engine shared by Antigravity CLI/ACP (via `automation_mcp`) and Lyra (native tool).

use super::advisor_images::{AdvisorImages, ImageTurn};
use super::terminal_advisors as cli;
use super::store::{
    clear_session_config_in_file, delete_preset_in_file, get_sticky_thread_in_file,
    list_sticky_threads_for_commander, load_file, prune_sticky_for_session_config_in_file,
    recover_stale_activities, remove_sticky_for_driven_thread_in_file,
    reset_sticky_threads_in_file, save_file, save_preset_in_file, set_session_config_in_file,
    set_sticky_thread_in_file, upsert_and_prune_activity, FILE_NAME,
};
use super::types::{
    AdvisorRole, DelegateBriefPayload, DelegatePreset, DelegatePresetInput, DelegateRunnerKind,
    DelegateSnapshot, DelegateStageOwner, DelegateTarget, DelegateTargetMode, DelegationActivity,
    DelegationStatus, SessionDelegateConfig, SessionDelegateConfigInput, SessionDelegatesFile,
    EV_DELEGATE_ACTIVITY, EV_DELEGATE_CHANGED,
};
use crate::acp::EV_THREADS;
use crate::lyra::runtime::PromptRunOptions;
use crate::lyra::tools::Tool;
use crate::threads::{now_ms, AgentKind, Item};
use crate::AppState;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};

const DEFAULT_RUN_WAIT_SEC: u64 = 60;
const DEFAULT_STATUS_WAIT_SEC: u64 = 60;
const MAX_WAIT_SEC: u64 = 600;
const MAX_MCP_WAIT_SEC: u64 = 120;
const PROGRESS_POLL_INTERVAL: Duration = Duration::from_secs(1);
const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(250);
const CALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(500);
const CALLBACK_SLOW_POLL_INTERVAL: Duration = Duration::from_secs(5);
const CALLBACK_WAITER_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);
const CALLBACK_WAITER_SETTLE_POLL: Duration = Duration::from_millis(25);
const CALLBACK_POST_DELIVERY_SETTLE_TIMEOUT: Duration = Duration::from_millis(1500);
const CALLBACK_POST_DELIVERY_POLL: Duration = Duration::from_millis(50);
const MAX_RETURNED_OUTPUT_CHARS: usize = 48_000;
const MAX_CALLBACK_OUTPUT_CHARS: usize = 2_000;
const MAX_SUMMARY_CHARS: usize = 1_200;
const MAX_PREVIEW_CHARS: usize = 240;
const DEFAULT_LIST_SESSIONS_LIMIT: usize = 30;
const MAX_LIST_SESSIONS_LIMIT: usize = 100;

pub const DELEGATE_REVOCATION_NOTICE: &str = "[会话内指挥模式已关闭] 请立即停止跨会话委派，后续所有阶段与任务均由当前会话独立完成，不再自动调用 nova_delegate。";
pub const DELEGATE_DISABLED_BLOCK_ERROR: &str =
    "当前会话未开启「指挥会话」模式，禁止调用 nova_delegate 委派其他模型或自由发挥。请直接在当前会话独立完成任务，不要再尝试调用 nova_delegate（如需跨模型指挥，需由用户在 Nova 界面主动开启「指挥会话」）。";
pub const DELEGATE_GET_CONFIG_DISABLED_MESSAGE: &str =
    "当前会话未开启「指挥会话」，严禁调用 nova_delegate 委派任务，请直接由当前会话独立完成。";
pub(crate) const SELF_PLANNING_TARGET_OVERRIDE_NOTE: &str =
    "严格按主模型给出的方案与步骤执行，不要自行重新规划。";

static GLOBAL_APP: OnceLock<AppHandle> = OnceLock::new();
// A closed then re-opened track must never match a still-pending callback from the old track.
static NEXT_RUN_GENERATION: AtomicU64 = AtomicU64::new(1);
static LYRA_SESSION_CONFIGS: OnceLock<RwLock<HashMap<String, SessionDelegateConfig>>> =
    OnceLock::new();
static LYRA_FROZEN_TOOL_THREADS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static LYRA_BRIEF_REVISIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static LYRA_ADVISOR_SCOPE_EPOCHS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static ADVISOR_SCOPE_NAMESPACE: OnceLock<String> = OnceLock::new();

fn lyra_advisor_scope_epochs() -> &'static Mutex<HashMap<String, u64>> {
    LYRA_ADVISOR_SCOPE_EPOCHS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn bump_lyra_advisor_scope(owner: &str) {
    lyra_advisor_scope_epochs().lock().unwrap().insert(owner.to_owned(), NEXT_RUN_GENERATION.fetch_add(1, Ordering::Relaxed));
}

fn lyra_session_configs() -> &'static RwLock<HashMap<String, SessionDelegateConfig>> {
    LYRA_SESSION_CONFIGS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn lyra_frozen_tool_threads() -> &'static Mutex<HashSet<String>> {
    LYRA_FROZEN_TOOL_THREADS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn lyra_brief_revisions() -> &'static Mutex<HashMap<String, u64>> {
    LYRA_BRIEF_REVISIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn sync_lyra_session_configs_all(sessions: &HashMap<String, SessionDelegateConfig>) {
    if let Ok(mut guard) = lyra_session_configs().write() {
        for owner in guard.keys() { bump_lyra_advisor_scope(owner); }
        guard.clear();
        for (tid, cfg) in sessions {
            bump_lyra_advisor_scope(tid);
            if cfg.enabled {
                guard.insert(tid.clone(), cfg.clone());
            }
        }
    }
}

pub(crate) fn sync_lyra_session_config(config: &SessionDelegateConfig) {
    if let Ok(mut guard) = lyra_session_configs().write() {
        bump_lyra_advisor_scope(&config.thread_id);
        if config.enabled {
            guard.insert(config.thread_id.clone(), config.clone());
        } else {
            guard.remove(&config.thread_id);
        }
    }
}

pub(crate) fn remove_lyra_session_config(thread_id: &str) {
    if let Ok(mut guard) = lyra_session_configs().write() {
        bump_lyra_advisor_scope(thread_id.trim());
        guard.remove(thread_id.trim());
    }
}

fn get_lyra_session_config(thread_id: &str) -> Option<SessionDelegateConfig> {
    let tid = thread_id.trim();
    if tid.is_empty() {
        return None;
    }
    if let Some(rt) = GLOBAL_APP
        .get()
        .and_then(|app| app.try_state::<Arc<OrchestratorRuntime>>())
    {
        return rt.get_session_config(tid);
    }
    lyra_session_configs()
        .read()
        .ok()
        .and_then(|map| map.get(tid).cloned())
}

/// Only the real, enabled advisor configuration, never a model-supplied target.
pub(crate) fn advisor_config(thread_id: &str) -> Option<SessionDelegateConfig> {
    get_lyra_session_config(thread_id).filter(|cfg| {
        cfg.thread_id == thread_id && cfg.enabled && cfg.uses_advisors()
    })
}

/// A bound advisor's running worker is a trusted host-selected read-only role.
/// This is never inferred from the model's tool arguments or chosen role name.
pub(crate) fn is_bound_advisor_worker(thread_id:&str)->bool{
    GLOBAL_APP.get().and_then(|app|app.try_state::<Arc<OrchestratorRuntime>>()).is_some_and(|rt|{
        rt.sessions.lock().ok().and_then(|sessions|sessions.get(thread_id).map(|track|
            track.bound_advisor.is_some()&&track.signal_tx.borrow().running)).unwrap_or(false)
    })
}

/// Current authoritative advisor scope, including worker binding identity.
/// A process-local random namespace intentionally invalidates checkpoints
/// from previous processes: a historical sticky transcript is not a receipt.
pub(crate) fn advisor_scope_snapshot(thread_id: &str) -> Option<(SessionDelegateConfig, String)> {
    if let Some(rt) = GLOBAL_APP.get().and_then(|app| app.try_state::<Arc<OrchestratorRuntime>>()) {
        let scope = rt.advisor_scope_state(thread_id)?;
        let stamp = scope.stamp();
        return Some((scope.config, stamp));
    }
    // The synchronized registry is also used by native loopback fixtures
    // without Tauri. No worker is claimed bound in this fallback.
    let configs = lyra_session_configs().read().ok()?;
    let config = configs.get(thread_id)?.clone();
    if config.thread_id != thread_id || !config.enabled || !config.uses_advisors() { return None; }
    let epoch = lyra_advisor_scope_epochs().lock().ok()?.get(thread_id).copied().unwrap_or(0);
    let scope = AdvisorScopeState { bindings: advisor_bindings(&config, None), config, epoch };
    let stamp = scope.stamp();
    Some((scope.config, stamp))
}

#[cfg(test)]
pub(crate) fn test_reset_advisor_scope(thread_id: &str) {
    // Same lock order as the synthetic/synchronized registry snapshot;
    // configuration itself stays byte-for-byte unchanged.
    if let Ok(_guard) = lyra_session_configs().write() { bump_lyra_advisor_scope(thread_id); }
}

/// Hard backend gate shared by every internal Nova thread (Antigravity CLI, Antigravity ACP,
/// and Lyra): whenever `commander_thread_id` is bound to a Nova thread and that thread has NOT
/// enabled 「指挥会话」 (`session_config` absent or `enabled == false`), hard-block `"run"`
/// (including empty/omitted action), `"list_models"`, and `"list_sessions"`.
///
/// Read-only inspection and cleanup actions (`"get_config"`, `"status"`, `"read"`, `"cancel"`,
/// `"close"`) remain permitted so existing sessions can still be checked or stopped.
/// External non-Nova MCP callers (`commander_thread_id` absent/empty) are unaffected.
pub(crate) fn should_block_unenabled_thread_delegate_call(
    commander_thread_id: Option<&str>,
    session_config: Option<&SessionDelegateConfig>,
    action: &str,
) -> bool {
    let has_commander_thread = commander_thread_id
        .map(str::trim)
        .is_some_and(|tid| !tid.is_empty());
    if !has_commander_thread {
        return false;
    }
    if session_config.is_some_and(|cfg| cfg.enabled) {
        return false;
    }
    let effective_action = match action.trim() {
        "" => "run",
        other => other,
    };
    matches!(effective_action, "run" | "list_models" | "list_sessions")
}

/// Pre-dispatch guard for native Lyra `nova_delegate` calls: enforces the exact same unified
/// opt-in gate as `OrchestratorRuntime::handle_call` (blocking `"run"`, omitted/empty action,
/// `"list_models"`, and `"list_sessions"` whenever the resolved thread does not have an enabled
/// `SessionDelegateConfig`, while permitting `"get_config"`, `"status"`, `"read"`, `"cancel"`,
/// and `"close"`).
pub(crate) fn should_block_disabled_lyra_delegate_call(
    thread_id: &str,
    arguments: &Value,
) -> bool {
    let commander_thread_id = resolve_commander_thread_id(arguments, None, Some(thread_id));
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("run");
    let session_config = commander_thread_id
        .as_deref()
        .and_then(get_lyra_session_config);
    should_block_unenabled_thread_delegate_call(
        commander_thread_id.as_deref(),
        session_config.as_ref(),
        action,
    )
}

/// Prunes in-memory Lyra tool-freeze, brief-revision, and ACP brief tracking state for deleted threads.
pub fn cleanup_deleted_threads(thread_ids: &[String]) {
    let normalized: Vec<&str> = thread_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if normalized.is_empty() {
        return;
    }
    if let Ok(mut frozen) = lyra_frozen_tool_threads().lock() {
        for tid in &normalized {
            frozen.remove(*tid);
        }
    }
    if let Ok(mut revs) = lyra_brief_revisions().lock() {
        for tid in &normalized {
            revs.remove(*tid);
        }
    }
    if let Some(rt) = GLOBAL_APP
        .get()
        .and_then(|app| app.try_state::<Arc<OrchestratorRuntime>>())
    {
        for tid in &normalized {
            rt.acp_briefs.clear_thread(tid);
        }
    }
}

/// Returns the stable context token injected into Antigravity ACP sessions
/// so mid-session config edits take effect immediately with zero restart.
pub fn thread_context_token(thread_id: &str) -> String {
    format!("thread:{}", thread_id.trim())
}

/// Multiple PTYs may resume the same thread. Carry the origin in the MCP transport context.
pub(crate) fn terminal_context_token(thread_id: &str, pty_id: &str) -> String {
    format!("pty:{pty_id}:{}", thread_id.trim())
}

fn terminal_context(token: &str) -> Option<(&str, &str)> {
    let (pty, thread) = token.trim().strip_prefix("pty:")?.split_once(':')?;
    (!pty.is_empty() && !thread.is_empty()).then_some((pty, thread))
}

pub(crate) fn parse_thread_context_token(token: &str) -> Option<String> {
    if let Some((_, thread)) = terminal_context(token) {
        return Some(thread.to_owned());
    }
    let rest = token.trim().strip_prefix("thread:")?.trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Resolves `commander_thread_id` with clear priority:
/// 1. Explicit `args["context_token"]` (`"thread:<id>"`)
/// 2. Explicit `args["commander_thread_id"]` (`"thread:<id>"` or raw `<id>`)
/// 3. `context_token_header` (`"thread:<id>"`)
/// 4. Direct `thread_id` (passed by native Lyra tool execution)
pub(crate) fn resolve_commander_thread_id(
    arguments: &Value,
    context_token_header: Option<&str>,
    direct_thread_id: Option<&str>,
) -> Option<String> {
    if let Some(raw) = arguments.get("context_token").and_then(Value::as_str) {
        if let Some(tid) = parse_thread_context_token(raw) {
            return Some(tid);
        }
    }
    if let Some(raw) = arguments
        .get("commander_thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(tid) = parse_thread_context_token(raw) {
            return Some(tid);
        }
        return Some(raw.to_string());
    }
    if let Some(raw) = context_token_header {
        if let Some(tid) = parse_thread_context_token(raw) {
            return Some(tid);
        }
    }
    direct_thread_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[derive(Default)]
pub(crate) struct AcpBriefTracker {
    injected_revisions: Mutex<HashMap<String, u64>>,
}

impl AcpBriefTracker {
    pub(crate) fn prefix_if_needed(
        &self,
        thread_id: &str,
        config: Option<&SessionDelegateConfig>,
        active_threads: &HashMap<String, String>,
    ) -> Option<(Option<u64>, Option<u64>, String)> {
        let tid = thread_id.trim();
        if tid.is_empty() {
            return None;
        }
        let mut guard = self.injected_revisions.lock().unwrap();
        let prev_rev = guard.get(tid).copied();
        let payload = build_brief_payload_for_config(config, active_threads, prev_rev)?;
        let applied_rev = if payload.enabled {
            guard.insert(tid.to_string(), payload.revision);
            Some(payload.revision)
        } else {
            guard.remove(tid);
            None
        };
        Some((prev_rev, applied_rev, payload.brief))
    }

    pub(crate) fn rollback(
        &self,
        thread_id: &str,
        expected_applied_rev: Option<u64>,
        prev_rev: Option<u64>,
    ) {
        let tid = thread_id.trim();
        if tid.is_empty() {
            return;
        }
        let mut guard = self.injected_revisions.lock().unwrap();
        if guard.get(tid).copied() != expected_applied_rev {
            return;
        }
        match prev_rev {
            Some(rev) if rev > 0 => {
                guard.insert(tid.to_string(), rev);
            }
            _ => {
                guard.remove(tid);
            }
        }
    }

    pub(crate) fn clear_thread(&self, thread_id: &str) {
        self.injected_revisions
            .lock()
            .unwrap()
            .remove(thread_id.trim());
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RunSignal {
    generation: u64,
    running: bool,
    cancelled: bool,
    launch_error: Option<String>,
    // CLI outputs live in the native transcript, not in Thread.items.
    cli_output: Option<Arc<str>>,
}

/// The host adapter is intentionally not a JSON tool or an action_status reply.
#[derive(Clone, Debug)]
pub(crate) struct BoundAdvisorReceipt {
    pub display: Option<AdvisorDisplayBinding>,
    pub role: AdvisorRole,
    pub config_revision: u64,
    pub commander_thread_id: String,
    pub session_id: String,
    pub generation: u64,
    pub status: DelegationStatus,
    pub output: String,
    pub scope_stamp: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct AdvisorBinding {
    key: String,
    session_id: Option<String>,
    present: bool,
}

struct AdvisorScopeState {
    config: SessionDelegateConfig,
    epoch: u64,
    bindings: Vec<AdvisorBinding>,
}

impl AdvisorScopeState {
    fn stamp(&self) -> String {
        let namespace = ADVISOR_SCOPE_NAMESPACE.get_or_init(|| uuid::Uuid::new_v4().to_string());
        self.stamp_in(namespace)
    }

    fn stamp_in(&self, namespace: &str) -> String {
        // Never expose model/account or worker identities in the opaque stamp.
        let bytes = serde_json::to_vec(&(namespace, &self.config, self.epoch, &self.bindings))
            .expect("serialize advisor scope");
        format!("{:x}", Sha256::digest(bytes))
    }
}

fn bound_runner_allowed(runner: DelegateRunnerKind) -> bool {
    runner == DelegateRunnerKind::Lyra
}

fn advisor_bindings(config: &SessionDelegateConfig, file: Option<&SessionDelegatesFile>) -> Vec<AdvisorBinding> {
    let unique: BTreeMap<_, _> = config.targets.iter().filter(|target| target.advisor_role.is_some()).map(|target| {
        let key=target.session_key();
        let session_id=file.and_then(|file| get_sticky_thread_in_file(file, &config.thread_id, &key));
        (key.clone(), AdvisorBinding {key, session_id, present:false})
    }).collect();
    unique.into_values().collect()
}

fn advisor_bindings_follow_launch(before: &[AdvisorBinding], after: &[AdvisorBinding], key: &str, session: &str) -> bool {
    before.len() == after.len() && before.iter().zip(after).all(|(old,new)| {
        old.key == new.key && if old.key == key {
            // Only our role's first/missing binding can be established here.
            // A valid prior worker and every unrelated role must stay the same.
            new.present && new.session_id.as_deref() == Some(session)
                && (!old.present || old.session_id == new.session_id)
        } else { old == new }
    }) && after.iter().any(|binding| binding.key == key)
}

#[derive(Clone, PartialEq, Eq)]
struct BoundAdvisorLaunch {
    session_id: String,
    generation: u64,
    start_item_id: u64,
    worker: String,
    scope_stamp: String,
}

/// Captured while the original worker's completion is still under the thread-store lock.
#[derive(Clone, Debug)]
pub(crate) struct AdvisorDisplayBinding {
    start: u64,
    user_id: u64,
    user_ts: i64,
    user_sha256: String,
    turn_id: u64,
    turn_ts: i64,
    turn_instance_id: String,
}

#[derive(Clone, Debug)]
struct BoundAdvisorConclusion {
    output: String,
    display: Option<AdvisorDisplayBinding>,
}

struct BoundAdvisorRun {
    request_id: String,
    config: SessionDelegateConfig,
    epoch: u64,
    initial_scope_stamp: String,
    bindings: Vec<AdvisorBinding>,
    role: AdvisorRole,
    target: DelegateTarget,
    cancelled: Arc<AtomicBool>,
    revoked: AtomicBool,
    cancel_sent: AtomicBool,
    launch: Mutex<Option<BoundAdvisorLaunch>>,
    prompt: Mutex<Option<String>>,
    // The captured conclusion is from the exact launched turn, never a later
    // lookup of the worker's historical transcript or a partial report.
    result: Mutex<Option<Result<BoundAdvisorConclusion, String>>>,
}

struct BoundAdvisorCallGuard {
    run: Arc<BoundAdvisorRun>,
    completed: bool,
}
impl Drop for BoundAdvisorCallGuard {
    fn drop(&mut self) {
        if !self.completed { self.run.revoked.store(true, Ordering::SeqCst); }
    }
}

impl BoundAdvisorRun {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || self.revoked.load(Ordering::SeqCst)
    }
}

fn bound_track_matches(track: &DelegatedSessionTrack, run: &Arc<BoundAdvisorRun>, launch: &BoundAdvisorLaunch) -> bool {
    track.bound_advisor.as_ref().is_some_and(|current| Arc::ptr_eq(current, run))
        && run.launch.lock().unwrap().as_ref() == Some(launch)
        && track.generation == launch.generation
        && track.last_start_item_id == launch.start_item_id
        && track.commander_thread_id == run.config.thread_id
        && track.target_alias == launch.worker
        && launch.worker == run.target.alias
        && run.target.advisor_role == Some(run.role)
        && track.agent_kind == runner_to_agent_kind(run.target.runner)
        && track.model == run.target.display_model()
        && track.signal_tx.borrow().generation == launch.generation
}

fn bound_cancel_matches(track: &DelegatedSessionTrack, request: Option<&str>, generation: Option<u64>, activity: Option<&str>) -> bool {
    track.bound_advisor.as_ref().is_none_or(|run|
        request.is_none_or(|id| id == run.request_id)
            && generation.is_none_or(|g| g == track.generation)
            && activity.is_none_or(|id| id == track.activity_id))
}

fn bound_complete(
    run: &BoundAdvisorRun, launch: &BoundAdvisorLaunch, signal: &RunSignal,
) -> Result<Option<BoundAdvisorReceipt>, String> {
    if run.is_cancelled() || signal.cancelled || signal.generation != launch.generation
        || run.launch.lock().unwrap().as_ref() != Some(launch) {
        return Err("规划/验证请求已取消或不属于当前执行".into());
    }
    if signal.launch_error.is_some() { return Err("规划/验证当前执行失败".into()); }
    if signal.running { return Ok(None); }
    let result = run.result.lock().unwrap().clone().ok_or("规划/验证缺少当前执行的完成回执")?;
    let BoundAdvisorConclusion { output, display } = result?;
    if output.trim().is_empty() { return Err("规划/验证当前执行没有结论".into()); }
    Ok(Some(BoundAdvisorReceipt {
        display,
        role: run.role, config_revision: run.config.revision,
        commander_thread_id: run.config.thread_id.clone(), session_id: launch.session_id.clone(),
        generation: launch.generation, status: DelegationStatus::Completed, output,
        scope_stamp: launch.scope_stamp.clone(),
    }))
}

/// Native UI history must contain the exact accepted request and one normal
/// terminal boundary. Earlier partial assistant text is not a conclusion.
fn bound_lyra_conclusion(items: &[Item], start_item_id: u64, prompt: &str) -> Result<BoundAdvisorConclusion, String> {
    let mut user = None;
    let mut display = None;
    let mut done = false;
    let mut output = Vec::new();
    for item in items.iter().filter(|item| item.id() > start_item_id) {
        match item {
            Item::User { id, ts, text, .. } => {
                if user.is_some() || done || text != prompt { return Err("规划/验证收到不同或追加的用户请求".into()); }
                user = Some((*id, *ts));
            }
            Item::System { level, .. } if level == "error" => return Err("规划/验证出现执行错误".into()),
            Item::Tool { .. } if user.is_some() && !done => output.clear(),
            Item::Assistant { printed_tool: Some(_), .. } if user.is_some() && !done => output.clear(),
            Item::Assistant { text, .. } if user.is_some() && !done => {
                if !text.trim().is_empty() { output.push(text.trim()); }
            }
            Item::Turn { id, ts, stop_reason, turn_instance_id, .. } => {
                let Some((user_id, user_ts)) = user else {
                    return Err("规划/验证没有正常完成当前请求".into());
                };
                if done || stop_reason != "end_turn" {
                    return Err("规划/验证没有正常完成当前请求".into());
                }
                display = turn_instance_id.as_ref().filter(|instance| !instance.is_empty()).map(|instance| AdvisorDisplayBinding {
                    start: start_item_id, user_id, user_ts,
                    user_sha256: format!("{:x}", Sha256::digest(prompt.as_bytes())),
                    turn_id: *id, turn_ts: *ts, turn_instance_id: instance.clone(),
                });
                done = true;
            }
            _ => {}
        }
    }
    if user.is_none() || !done || output.is_empty() { return Err("规划/验证当前执行没有完整结论".into()); }
    Ok(BoundAdvisorConclusion { output: output.join("\n\n"), display })
}

/// The captured output remains the only protocol source. Independently locate the
/// original completed occurrence, never an edited/reused ID or the latest sticky turn.
fn mark_advisor_reply(items: &mut [Item], binding: &AdvisorDisplayBinding, role: AdvisorRole, output: &str) -> Option<(usize,Item)> {
    if output.is_empty() || output.len() > 16*1024 { return None; }
    let start = binding.start;
    let first = if start == 0 { 0 } else { items.iter().rposition(|i| i.id()==start)?+1 };
    let mut user = false;
    let mut ids = Vec::new();
    let mut joined = String::new();
    let mut oversized = false;
    let mut end = None;
    for (n,i) in items.iter().enumerate().skip(first) {
        match i {
            Item::User {id,ts,text,..} if !user && *id==binding.user_id && *ts==binding.user_ts
                && format!("{:x}",Sha256::digest(text.as_bytes()))==binding.user_sha256 => user=true,
            Item::User {..} => return None,
            Item::System {level,..} if level=="error" => return None,
            Item::Tool {..} | Item::Assistant {printed_tool:Some(_),..} => {ids.clear();joined.clear();oversized=false;},
            Item::Assistant {id,text,..} if user && !text.trim().is_empty() => {
                // The original captured output may only be a small terminal suffix.
                if !oversized {
                    if !joined.is_empty() { joined.push_str("\n\n"); }
                    if joined.len()+text.trim().len()<=16*1024 {joined.push_str(text.trim());ids.push(*id);}
                    else {oversized=true;ids.clear();}
                }
            }
            Item::Turn {id,ts,stop_reason,turn_instance_id,..} if user && stop_reason=="end_turn"
                && *id==binding.turn_id && *ts==binding.turn_ts
                && turn_instance_id.as_deref()==Some(binding.turn_instance_id.as_str()) => {end=Some(n);break;},
            Item::Turn {..} => return None,
            _=>{}
        }
    }
    let n=end?;
    if oversized || ids.is_empty() || joined!=output {return None;}
    let Item::Turn {advisor_reply,..}=&mut items[n] else{return None;};
    let marker=crate::threads::AdvisorReplyPresentation{role,item_ids:ids,source_sha256:format!("{:x}",Sha256::digest(output.as_bytes())),turn_instance_id:binding.turn_instance_id.clone()};
    if advisor_reply.as_ref()==Some(&marker) {return None;}
    *advisor_reply=Some(marker);
    Some((n,items[n].clone()))
}

pub(crate) fn present_accepted_advisor(session: String, binding: AdvisorDisplayBinding, role: AdvisorRole, output: String) {
    let Some(app)=GLOBAL_APP.get().cloned() else{return;};
    // UI diagnostics must never block the main turn, add a model request or alter acceptance.
    tauri::async_runtime::spawn_blocking(move || {
        let item={
            let state=app.state::<AppState>();
            let Ok(mut store)=state.store.lock() else{return;};
            let Some(thread)=store.get_mut(&session) else{return;};
            let Some((index,item))=mark_advisor_reply(&mut thread.items,&binding,role,&output) else{return;};
            store.save_thread_from(&session,index);
            item
        };
        let _=app.emit(crate::acp::EV_UPDATE, json!({"threadId":session,"op":{"t":"upsert","item":item,"presentationOnly":true}}));
    });
}

fn bound_config_matches(config: Option<&SessionDelegateConfig>, epoch: u64, run: &BoundAdvisorRun) -> bool {
    config == Some(&run.config) && epoch == run.epoch
}

fn bound_lyra_active(items: &[Item], start_item_id: u64, prompt: &str) -> bool {
    let mut found = false;
    for item in items.iter().filter(|item| item.id() > start_item_id) {
        match item {
            Item::User { text, .. } if !found && text == prompt => found = true,
            Item::User { .. } | Item::Turn { .. } => return false,
            _ => {}
        }
    }
    found
}

struct DelegatedSessionTrack {
    agent_kind: AgentKind,
    model: String,
    target_alias: String,
    target_name: String,
    commander_thread_id: String,
    activity_id: String,
    activity_started_at: i64,
    last_start_item_id: u64,
    last_started_at: Instant,
    turns: u32,
    generation: u64,
    background: bool,
    notify_on_complete: bool,
    result_delivered: bool,
    active_waiters: usize,
    last_role_note: Option<String>,
    last_self_planning: bool,
    last_image_turn: Option<ImageTurn>,
    bound_advisor: Option<Arc<BoundAdvisorRun>>,
    signal_tx: watch::Sender<RunSignal>,
}

struct ActiveWaiterGuard {
    rt: Arc<OrchestratorRuntime>,
    thread_id: String,
}

impl ActiveWaiterGuard {
    fn acquire(rt: &Arc<OrchestratorRuntime>, thread_id: &str) -> Self {
        if let Some(track) = rt.sessions.lock().unwrap().get_mut(thread_id) {
            track.active_waiters = track.active_waiters.saturating_add(1);
        }
        Self::from_acquired(rt, thread_id)
    }

    fn from_acquired(rt: &Arc<OrchestratorRuntime>, thread_id: &str) -> Self {
        Self {
            rt: rt.clone(),
            thread_id: thread_id.to_string(),
        }
    }
}

impl Drop for ActiveWaiterGuard {
    fn drop(&mut self) {
        if let Some(track) = self.rt.sessions.lock().unwrap().get_mut(&self.thread_id) {
            track.active_waiters = track.active_waiters.saturating_sub(1);
        }
    }
}

/// Resolves `(wait_sec, background, notify_on_complete)` for `action="run"`.
/// - `background: true` forces `wait_sec = 0` and defaults `notify_on_complete = true`.
/// - `wait_sec` is clamped to `0..=max_wait_sec` (`120` over MCP, `600` for native Lyra).
pub(crate) fn resolve_run_wait_and_notify(
    arguments: &Value,
    max_wait_sec: u64,
) -> (u64, bool, bool) {
    let background = arguments
        .get("background")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_notify = arguments
        .get("notify_on_complete")
        .and_then(Value::as_bool);
    let notify_on_complete = explicit_notify.unwrap_or(background);
    let wait_sec = if background {
        0
    } else {
        arguments
            .get("wait_sec")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_RUN_WAIT_SEC)
            .min(max_wait_sec)
    };
    (wait_sec, background, notify_on_complete)
}

/// Walks `parent_thread_id` up to the existing chain root (with cycle guard) so newly
/// delegated child sessions attach to the task-chain root rather than an intermediate `/stage`.
pub(crate) fn resolve_chain_root_id(
    threads: &[crate::threads::Thread],
    start_id: &str,
) -> String {
    let mut current = start_id.trim().to_string();
    let mut visited = HashSet::new();
    while !current.is_empty() && visited.insert(current.clone()) {
        let next_parent = threads
            .iter()
            .find(|t| t.id == current)
            .and_then(|t| t.parent_thread_id.as_deref())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        match next_parent {
            Some(parent) if threads.iter().any(|t| t.id == parent) => {
                current = parent;
            }
            _ => break,
        }
    }
    current
}

pub(crate) fn is_retryable_callback_busy_error(err: &str) -> bool {
    err.contains("仍在运行") || err.contains("正在运行")
}

pub(crate) fn format_running_next_action(session_id: &str, auto_notify: bool) -> String {
    if auto_notify {
        format!(
            "任务已在后台运行并开启完成自动回调；你现在可以结束本轮等待自动通知，或随时调用 nova_delegate(action=\"status\", session_id=\"{session_id}\", wait_sec=60) 查询进度。切勿重复调用 action=run。"
        )
    } else {
        format!(
            "任务仍在后台安全运行（未被取消）。请调用 nova_delegate(action=\"status\", session_id=\"{session_id}\", wait_sec=60) 继续等待直至完成，切勿将其视为失败或重复调用 action=run。"
        )
    }
}

pub(crate) fn build_callback_config_update_notice(
    started_config_revision: u64,
    current_config: Option<&SessionDelegateConfig>,
    active_threads: &HashMap<String, String>,
) -> Option<String> {
    match current_config {
        Some(cfg) if cfg.enabled => {
            if cfg.revision == started_config_revision {
                return None;
            }
            if let Some(reminder) = build_compact_stage_reminder(cfg) {
                let mut notice = format!(
                    "[指挥配置已在后台任务运行期间更新 · 第 {} 版]\n{reminder}",
                    cfg.revision
                );
                if let Some(rule) = build_stage_enforcement_rule(cfg) {
                    notice.push('\n');
                    notice.push_str(&rule);
                }
                Some(notice)
            } else {
                Some(build_commander_brief(cfg, active_threads, true))
            }
        }
        _ => {
            if started_config_revision > 0 {
                Some(DELEGATE_REVOCATION_NOTICE.to_string())
            } else {
                None
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn format_background_completion_callback(
    target_name: &str,
    target_alias: &str,
    session_id: &str,
    status: DelegationStatus,
    turns: u32,
    output: &str,
    error: Option<&str>,
    config_update_notice: Option<&str>,
) -> String {
    let status_label = match status {
        DelegationStatus::Completed => "completed（已完成）",
        DelegationStatus::Failed => "failed（执行失败）",
        DelegationStatus::Cancelled => "cancelled（已取消）",
        DelegationStatus::Running => "running（运行中）",
    };
    let target_label = if !target_name.trim().is_empty()
        && !target_alias.trim().is_empty()
        && !target_name.trim().eq_ignore_ascii_case(target_alias.trim())
    {
        format!("{}（{}）", target_name.trim(), target_alias.trim())
    } else if !target_name.trim().is_empty() {
        target_name.trim().to_string()
    } else {
        target_alias.trim().to_string()
    };

    let mut lines = vec![
        "[后台委派已完成]".to_string(),
        format!(
            "目标：{target_label} | session_id：{session_id} | 状态：{status_label} | 轮次：{turns}"
        ),
    ];

    if let Some(err) = error.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("错误：{}", truncate_tail(err, 600)));
    }

    let trimmed_output = output.trim();
    if !trimmed_output.is_empty() {
        let total_chars = trimmed_output.chars().count();
        if total_chars > MAX_CALLBACK_OUTPUT_CHARS {
            let clipped = truncate_tail(trimmed_output, MAX_CALLBACK_OUTPUT_CHARS);
            lines.push(format!(
                "结果摘要：\n{clipped}\n（输出已截断，完整内容请调用 nova_delegate(action=\"read\", session_id=\"{session_id}\") 查看）"
            ));
        } else {
            lines.push(format!("结果摘要：\n{trimmed_output}"));
        }
    } else if error.is_none() {
        lines.push(format!(
            "结果摘要：（未返回额外文本，可调用 nova_delegate(action=\"read\", session_id=\"{session_id}\") 查看详情）"
        ));
    }

    if let Some(notice) = config_update_notice.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(notice.to_string());
    }

    lines.push("请验收上述后台委派结果并决定下一步。".to_string());
    lines.join("\n")
}

#[derive(Default)]
struct InFlightDelegateTracker {
    request_to_thread: HashMap<String, String>,
    pre_cancelled: HashSet<String>,
    cancelled_threads: HashSet<String>,
}

impl InFlightDelegateTracker {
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

pub struct OrchestratorRuntime {
    app: AppHandle,
    path: PathBuf,
    data: Mutex<SessionDelegatesFile>,
    /// Live / recent delegated session state indexed by target `thread_id`.
    sessions: Mutex<HashMap<String, DelegatedSessionTrack>>,
    /// Serialize only advisor lookup + registration, never the model call or wait.
    advisor_launch: AsyncMutex<()>,
    // Independent epoch invalidates even a clear/recreate with the same revision.
    advisor_epochs: Mutex<HashMap<String, u64>>,
    /// Request-level cancellation tracking.
    in_flight: Mutex<InFlightDelegateTracker>,
    /// Tracks last injected brief revision per Antigravity ACP thread.
    acp_briefs: AcpBriefTracker,
    /// Per-commander serialization lock so concurrent background callbacks deliver one turn at a time.
    commander_callback_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl OrchestratorRuntime {
    fn update<T>(
        &self,
        change: impl FnOnce(&mut SessionDelegatesFile) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = self.data.lock().map_err(|e| e.to_string())?;
        let mut next = guard.clone();
        let out = change(&mut next)?;
        save_file(&self.path, &next)?;
        *guard = next;
        Ok(out)
    }

    fn read<T>(&self, reader: impl FnOnce(&SessionDelegatesFile) -> T) -> Result<T, String> {
        let guard = self.data.lock().map_err(|e| e.to_string())?;
        Ok(reader(&guard))
    }

    fn emit_changed(&self, reason: &str) {
        let _ = self
            .app
            .emit(EV_DELEGATE_CHANGED, json!({ "reason": reason }));
    }

    fn emit_activity(&self, activity: &DelegationActivity) {
        let _ = self.app.emit(EV_DELEGATE_ACTIVITY, activity);
    }

    fn record_activity(&self, activity: DelegationActivity, reason: &str) {
        let saved = self
            .update(|file| {
                upsert_and_prune_activity(file, activity.clone());
                Ok(activity.clone())
            })
            .unwrap_or(activity);
        self.emit_activity(&saved);
        self.emit_changed(reason);
    }

    pub fn snapshot(&self) -> Result<DelegateSnapshot, String> {
        let mut snap = self.read(|file| DelegateSnapshot {
            sessions: file.sessions.clone(),
            presets: file.presets.clone(),
            activities: file.activities.clone(),
            sticky_threads: file.sticky_threads.clone(),
        })?;
        if !snap.sticky_threads.is_empty() {
            let state = self.app.state::<AppState>();
            let store = state.store.lock().unwrap();
            snap.sticky_threads.retain(|_, tid| {
                store.get(tid).is_some_and(|th| {
                    (!th.terminal_thread || cli::managed_child(th))
                        && !th.subagent
                        && !th.employee_thread
                        && !th.experience_thread
                        && th.agent_kind.is_supported()
                })
            });
        }
        Ok(snap)
    }

    pub fn get_session_config(&self, thread_id: &str) -> Option<SessionDelegateConfig> {
        self.data
            .lock()
            .ok()
            .and_then(|file| file.sessions.get(thread_id.trim()).cloned())
    }

    fn bump_advisor_epoch(&self, owner: &str) {
        self.advisor_epochs.lock().unwrap().insert(owner.to_owned(), NEXT_RUN_GENERATION.fetch_add(1, Ordering::Relaxed));
    }

    fn advisor_scope_state(&self, owner: &str) -> Option<AdvisorScopeState> {
        // Config, epoch and raw sticky identities are captured under the same
        // runtime data lock. Actual current thread existence participates too.
        let scope = self.read(|file| {
            let config=file.sessions.get(owner)?.clone();
            if config.thread_id != owner || !config.enabled || !config.uses_advisors() { return None; }
            let epoch=self.advisor_epochs.lock().unwrap().get(owner).copied().unwrap_or(0);
            Some(AdvisorScopeState {bindings:advisor_bindings(&config, Some(file)),config,epoch})
        }).ok()?;
        let mut scope=scope?;
        let state=self.app.state::<AppState>();
        let store=state.store.lock().unwrap();
        if store.get_metadata(owner).is_none() { return None; }
        for binding in &mut scope.bindings {
            binding.present=binding.session_id.as_deref().is_some_and(|id| store.get_metadata(id).is_some());
        }
        Some(scope)
    }

    fn bound_request(
        &self, owner: &str, revision: u64, expected_scope: &str, role: AdvisorRole, cancelled: Arc<AtomicBool>,
    ) -> Result<Arc<BoundAdvisorRun>, String> {
        let scope=self.advisor_scope_state(owner).filter(|scope| scope.config.revision==revision && scope.stamp()==expected_scope)
            .ok_or("当前规划/验证授权或工作会话已变化，请重新对齐")?;
        let initial_scope_stamp=scope.stamp();
        let AdvisorScopeState {config,epoch,bindings}=scope;
        let mut matching = config.targets.iter().filter(|target| target.advisor_role == Some(role));
        let target = matching.next().cloned().filter(|target| target.mode == DelegateTargetMode::Model
            && target.reuse_session).ok_or("当前会话未配置该规划/验证角色")?;
        if matching.next().is_some() || cancelled.load(Ordering::SeqCst) {
            return Err("规划/验证角色不唯一或请求已取消".into());
        }
        if !bound_runner_allowed(target.runner) {
            // Configured terminal runners use their existing bypass_permissions
            // contract; this mandatory host path may never silently use it.
            return Err("自动规划/验证仅支持受限只读 Lyra。当前配置的终端/旧 ACP 不具备可证明的只读能力，请选择 Lyra 规划器或验证器。".into());
        }
        let state = self.app.state::<AppState>();
        if !state.store.lock().unwrap().get_metadata(owner).is_some() {
            return Err("规划/验证所属会话不存在".into());
        }
        Ok(Arc::new(BoundAdvisorRun {
            request_id: uuid::Uuid::new_v4().to_string(), config, epoch, initial_scope_stamp, bindings, role, target,
            cancelled, revoked: AtomicBool::new(false), cancel_sent: AtomicBool::new(false), launch: Mutex::new(None),
            prompt: Mutex::new(None), result: Mutex::new(None),
        }))
    }

    fn bound_authorization_current(&self, run: &BoundAdvisorRun) -> bool {
        self.read(|file| {
            let epoch = self.advisor_epochs.lock().unwrap().get(&run.config.thread_id).copied().unwrap_or(0);
            bound_config_matches(file.sessions.get(&run.config.thread_id), epoch, run)
        }).unwrap_or(false)
    }

    fn bound_execution_current(&self, run: &BoundAdvisorRun) -> bool {
        let launch=run.launch.lock().unwrap().clone();
        launch.is_some_and(|launch| self.advisor_scope_state(&run.config.thread_id)
            .is_some_and(|scope| scope.stamp()==launch.scope_stamp))
    }

    fn bound_current_signal(&self, run: &Arc<BoundAdvisorRun>, launch: &BoundAdvisorLaunch) -> Result<RunSignal, String> {
        if run.is_cancelled() || !self.bound_execution_current(run)
            || self.get_sticky_thread(&run.config.thread_id, &run.target.session_key()).as_deref() != Some(launch.session_id.as_str())
        { return Err("规划/验证授权、请求或绑定会话已变化".into()); }
        let signal = {
            let tracks = self.sessions.lock().unwrap();
            let track = tracks.get(&launch.session_id).filter(|track| bound_track_matches(track, run, launch))
                .ok_or("规划/验证当前执行已不存在或已被替换")?;
            let signal = track.signal_tx.borrow().clone();
            signal
        };
        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let owner_present = store.get_metadata(&run.config.thread_id).is_some();
        let worker_present = store.get_metadata(&launch.session_id).is_some_and(|thread| {
            bound_runner_allowed(run.target.runner) && thread.agent_kind == AgentKind::Lyra
                && !thread.subagent && !thread.employee_thread && !thread.experience_thread && !thread.terminal_thread
                && thread.model.as_deref() == Some(run.target.model.as_str())
                && thread.mode.as_deref() == Some("plan")
        });
        if !owner_present || !worker_present || launch.session_id == run.config.thread_id {
            return Err("规划/验证所属会话或工作模型已变化".into());
        }
        Ok(signal)
    }

    fn bound_worker_has_current_native_request(&self, run: &Arc<BoundAdvisorRun>, launch: &BoundAdvisorLaunch) -> bool {
        if !self.sessions.lock().unwrap().get(&launch.session_id).is_some_and(|track|
            bound_track_matches(track, run, launch) && track.signal_tx.borrow().running) { return false; }
        let Some(prompt) = run.prompt.lock().unwrap().clone() else { return false; };
        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        store.get(&launch.session_id).is_some_and(|thread|
            bound_lyra_active(&thread.items, launch.start_item_id, &prompt))
    }

    // A public cancellation remains compatible, but cannot leave a bound
    // completion usable even if its terminal notification races cancellation.
    fn bound_cancel_scope_matches(&self, thread_id: &str, request: Option<&str>, generation: Option<u64>, activity: Option<&str>) -> bool {
        self.sessions.lock().unwrap().get(thread_id).is_none_or(|track|
            bound_cancel_matches(track, request, generation, activity))
    }

    // Hold both short state locks so a stale public request ID cannot mark the
    // newer bound worker cancelled. Legacy unbound requests keep their behavior.
    fn cancel_tracked_request(&self, request_id: &str) -> Option<String> {
        let tracks = self.sessions.lock().unwrap();
        let mut in_flight = self.in_flight.lock().unwrap();
        if let Some(tid) = in_flight.request_to_thread.get(request_id) {
            if tracks.get(tid).is_some_and(|track|
                !bound_cancel_matches(track, Some(request_id), None, None)) { return None; }
        }
        in_flight.cancel(request_id)
    }

    fn revoke_bound_for_thread(&self, thread_id: &str) {
        if let Some(run) = self.sessions.lock().unwrap().get(thread_id)
            .filter(|track| track.signal_tx.borrow().running).and_then(|track| track.bound_advisor.as_ref()) {
            run.revoked.store(true, Ordering::SeqCst);
        }
    }

    // Only cancel the exact still-running registered generation. Never use the
    // public historical status/cancel path if the sticky worker has been reused.
    async fn stop_bound_request(&self, run: &Arc<BoundAdvisorRun>, launch: &BoundAdvisorLaunch) {
        run.revoked.store(true, Ordering::SeqCst);
        let _guard = self.advisor_launch.lock().await;
        let current_running = self.sessions.lock().unwrap().get(&launch.session_id)
            .is_some_and(|track| bound_track_matches(track, run, launch) && track.signal_tx.borrow().running);
        if current_running {
            self.in_flight.lock().unwrap().mark_thread_cancelled(&launch.session_id);
            if run.target.runner.cli_mode().is_none() && self.bound_worker_has_current_native_request(run, launch)
                && !run.cancel_sent.swap(true, Ordering::SeqCst) {
                let state = self.app.state::<AppState>();
                cancel_thread_by_kind(&state, &launch.session_id, &runner_to_agent_kind(run.target.runner)).await;
            }
        }
    }

    async fn wait_bound_request(
        &self, run: &Arc<BoundAdvisorRun>, launch: &BoundAdvisorLaunch,
        on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) -> Result<BoundAdvisorReceipt, String> {
        let deadline = Instant::now() + Duration::from_secs(MAX_WAIT_SEC);
        let mut rx = {
            let tracks = self.sessions.lock().unwrap();
            tracks.get(&launch.session_id).filter(|track| bound_track_matches(track, run, launch))
                .map(|track| track.signal_tx.subscribe()).ok_or("规划/验证当前执行已不存在")?
        };
        let mut last_progress = Instant::now();
        loop {
            let step = self.bound_current_signal(run, launch)
                .and_then(|signal| bound_complete(run, launch, &signal));
            match step {
                Ok(Some(receipt)) => {
                    // A role, authority or generation switch must not race a
                    // completed old response into the current host phase.
                    match self.bound_current_signal(run, launch) {
                        Ok(signal) if !signal.running && !signal.cancelled && signal.launch_error.is_none() => return Ok(receipt),
                        _ => {
                            self.stop_bound_request(run, launch).await;
                            return Err("规划/验证最终确认时当前执行已变化".into());
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    self.stop_bound_request(run, launch).await;
                    return Err(error);
                }
            }
            if Instant::now() >= deadline {
                self.stop_bound_request(run, launch).await;
                return Err("规划/验证等待超时，当前请求未完成".into());
            }
            if last_progress.elapsed() >= PROGRESS_HEARTBEAT_INTERVAL {
                if let Some(cb) = &on_progress { cb("正在等待当前规划/验证结论…".into()); }
                last_progress = Instant::now();
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() { self.stop_bound_request(run, launch).await; return Err("规划/验证当前执行已关闭".into()); }
                }
                _ = tokio::time::sleep(CANCEL_POLL_INTERVAL) => {}
            }
        }
    }

    pub fn set_session_config(
        &self,
        input: SessionDelegateConfigInput,
    ) -> Result<SessionDelegateConfig, String> {
        let saved = self.update(|file| {
            let cfg = set_session_config_in_file(file, input, now_ms())?;
            prune_sticky_for_session_config_in_file(file, &cfg);
            self.bump_advisor_epoch(&cfg.thread_id);
            Ok(cfg)
        })?;
        sync_lyra_session_config(&saved);
        self.emit_changed("session_config_updated");
        Ok(saved)
    }

    pub fn clear_session_config(&self, thread_id: &str) -> Result<(), String> {
        let tid = thread_id.trim();
        if tid.is_empty() {
            return Ok(());
        }
        self.update(|file| {
            clear_session_config_in_file(file, tid);
            self.bump_advisor_epoch(tid);
            Ok(())
        })?;
        remove_lyra_session_config(tid);
        self.emit_changed("session_config_cleared");
        Ok(())
    }

    pub fn reset_target_session(
        &self,
        commander_thread_id: &str,
        target_alias: Option<&str>,
    ) -> Result<(), String> {
        let tid = commander_thread_id.trim();
        if tid.is_empty() {
            return Err("会话 ID 不能为空".into());
        }
        let alias = target_alias.map(str::trim).filter(|s| !s.is_empty());
        self.update(|file| {
            reset_sticky_threads_in_file(file, tid, alias);
            self.bump_advisor_epoch(tid);
            Ok(())
        })?;
        self.emit_changed("sticky_session_reset");
        Ok(())
    }

    fn get_sticky_thread(&self, commander_thread_id: &str, alias_or_model: &str) -> Option<String> {
        self.data
            .lock()
            .ok()
            .and_then(|file| get_sticky_thread_in_file(&file, commander_thread_id, alias_or_model))
    }

    fn set_sticky_thread(
        &self,
        commander_thread_id: &str,
        alias_or_model: &str,
        driven_thread_id: &str,
    ) -> Result<(), String> {
        self.update(|file| {
            set_sticky_thread_in_file(file, commander_thread_id, alias_or_model, driven_thread_id);
            Ok(())
        })
    }

    pub fn save_preset(&self, input: DelegatePresetInput) -> Result<DelegatePreset, String> {
        let saved = self.update(|file| save_preset_in_file(file, input, now_ms()))?;
        self.emit_changed("preset_saved");
        Ok(saved)
    }

    pub fn delete_preset(&self, preset_id: &str) -> Result<(), String> {
        self.update(|file| delete_preset_in_file(file, preset_id))?;
        self.emit_changed("preset_deleted");
        Ok(())
    }

    pub fn build_brief_payload(
        &self,
        thread_id: &str,
        last_sent_revision: Option<u64>,
    ) -> Option<DelegateBriefPayload> {
        let cfg = self.get_session_config(thread_id);
        let active = if cfg.as_ref().is_some_and(|c| c.enabled) {
            self.active_sticky_threads_for(thread_id)
        } else {
            HashMap::new()
        };
        build_brief_payload_for_config(cfg.as_ref(), &active, last_sent_revision)
    }

    pub fn active_sticky_threads_for(&self, commander_thread_id: &str) -> HashMap<String, String> {
        let candidates = self
            .data
            .lock()
            .ok()
            .map(|file| list_sticky_threads_for_commander(&file, commander_thread_id))
            .unwrap_or_default();
        if candidates.is_empty() {
            return HashMap::new();
        }
        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        candidates
            .into_iter()
            .filter(|(_, tid)| {
                store.get(tid).is_some_and(|th| {
                    (!th.terminal_thread || cli::managed_child(th))
                        && !th.subagent
                        && !th.employee_thread
                        && !th.experience_thread
                        && th.agent_kind.is_supported()
                })
            })
            .collect()
    }

    pub async fn cancel_activity(&self, activity_id: &str) -> Result<(), String> {
        let target_activity = self.read(|file| {
            file.activities
                .iter()
                .find(|a| a.id == activity_id)
                .cloned()
        })?;
        let Some(activity) = target_activity else {
            return Err(format!("委派活动不存在：{activity_id}"));
        };
        if !activity.status.is_active() {
            return Ok(());
        }

        let tid = activity.thread_id.clone();
        if !self.bound_cancel_scope_matches(&tid, None, None, Some(activity_id)) { return Ok(()); }
        self.revoke_bound_for_thread(&tid);
        self.in_flight.lock().unwrap().mark_thread_cancelled(&tid);
        self.mark_result_delivered(&tid, None);

        let kind = {
            let map = self.sessions.lock().unwrap();
            map.get(&tid).map(|t| t.agent_kind.clone())
        }
        .or_else(|| {
            let state = self.app.state::<AppState>();
            let store = state.store.lock().unwrap();
            store.get(&tid).map(|t| t.agent_kind.clone())
        })
        .or_else(|| AgentKind::from_str(&activity.agent_kind));

        if let Some(kind) = kind {
            let state = self.app.state::<AppState>();
            cancel_thread_by_kind(&state, &tid, &kind).await;
        }

        let still_tracked_running = {
            let map = self.sessions.lock().unwrap();
            map.get(&tid)
                .is_some_and(|track| track.signal_tx.borrow().running)
        };
        if !still_tracked_running {
            let now = now_ms();
            let updated = self.update(|file| {
                if let Some(act) = file.activities.iter_mut().find(|a| a.id == activity_id) {
                    if act.status.is_active() {
                        act.status = DelegationStatus::Cancelled;
                        act.updated_at = now;
                        act.finished_at = Some(now);
                        return Ok(Some(act.clone()));
                    }
                }
                Ok(None)
            })?;
            if let Some(act) = updated {
                self.emit_activity(&act);
                self.emit_changed("activity_cancelled");
            }
        }
        Ok(())
    }

    pub async fn cancel_by_request_id(&self, client_request_id: &str) {
        let maybe_tid = self.cancel_tracked_request(client_request_id);
        let Some(tid) = maybe_tid else {
            return;
        };
        self.revoke_bound_for_thread(&tid);
        self.mark_result_delivered(&tid, None);
        let kind = {
            let map = self.sessions.lock().unwrap();
            map.get(&tid).map(|t| t.agent_kind.clone())
        }
        .or_else(|| {
            let state = self.app.state::<AppState>();
            let store = state.store.lock().unwrap();
            store.get(&tid).map(|t| t.agent_kind.clone())
        });
        if let Some(kind) = kind {
            let state = self.app.state::<AppState>();
            cancel_thread_by_kind(&state, &tid, &kind).await;
        }
    }

    fn mark_result_delivered(&self, thread_id: &str, expected_generation: Option<u64>) {
        let mut map = self.sessions.lock().unwrap();
        if let Some(track) = map.get_mut(thread_id) {
            if expected_generation.is_none_or(|g| track.generation == g) {
                track.result_delivered = true;
            }
        }
    }

    fn can_still_notify(&self, thread_id: &str, generation: u64) -> bool {
        let map = self.sessions.lock().unwrap();
        map.get(thread_id).is_some_and(|t| {
            t.generation == generation && t.notify_on_complete && !t.result_delivered
        })
    }

    fn has_active_waiters(&self, thread_id: &str, generation: u64) -> bool {
        let map = self.sessions.lock().unwrap();
        map.get(thread_id)
            .is_some_and(|t| t.generation == generation && t.active_waiters > 0)
    }

    fn claim_callback_delivery(&self, thread_id: &str, generation: u64) -> bool {
        let mut map = self.sessions.lock().unwrap();
        if let Some(track) = map.get_mut(thread_id) {
            if track.generation == generation
                && track.notify_on_complete
                && !track.result_delivered
            {
                track.result_delivered = true;
                return true;
            }
        }
        false
    }

    fn release_callback_delivery(&self, thread_id: &str, generation: u64) {
        if self.in_flight.lock().unwrap().is_thread_cancelled(thread_id) {
            return;
        }
        let mut map = self.sessions.lock().unwrap();
        if let Some(track) = map.get_mut(thread_id) {
            if track.generation == generation && track.notify_on_complete {
                track.result_delivered = false;
            }
        }
    }

    fn commander_callback_lock(&self, commander_thread_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.commander_callback_locks.lock().unwrap();
        if map.len() > 64 {
            map.retain(|k, lock| k == commander_thread_id || Arc::strong_count(lock) > 1);
        }
        map.entry(commander_thread_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_call(
        self: &Arc<Self>,
        arguments: Value,
        context_token_header: Option<String>,
        direct_thread_id: Option<String>,
        client_request_id: Option<String>,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        cancelled: Option<Arc<AtomicBool>>,
        max_wait_sec: u64,
    ) -> Result<Value, String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("run");

        let commander_thread_id = resolve_commander_thread_id(
            &arguments,
            context_token_header.as_deref(),
            direct_thread_id.as_deref(),
        );
        let session_config = commander_thread_id
            .as_deref()
            .and_then(|tid| self.get_session_config(tid));

        if should_block_unenabled_thread_delegate_call(
            commander_thread_id.as_deref(),
            session_config.as_ref(),
            action,
        ) {
            return Err(DELEGATE_DISABLED_BLOCK_ERROR.to_string());
        }

        match action {
            "get_config" => Ok(self.action_get_config(
                commander_thread_id.as_deref(),
                session_config.as_ref(),
            )),
            "list_models" => Ok(self.action_list_models(
                commander_thread_id.as_deref(),
                session_config.as_ref(),
            )),
            "list_sessions" => {
                Ok(self.action_list_sessions(&arguments, commander_thread_id.as_deref()))
            }
            "run" => {
                let mut arguments = arguments;
                let commander_pty = context_token_header.as_deref().and_then(terminal_context)
                    .filter(|(_, tid)| Some(*tid) == commander_thread_id.as_deref())
                    .map(|(pty, _)| pty.to_owned());
                let mut images = None;
                if let Some(cfg) = session_config
                    .as_ref()
                    .filter(|c| c.enabled && c.uses_advisors())
                {
                    super::advisors::prepare_run(&mut arguments, cfg)?;
                    // A model-supplied commander ID cannot authorize attachment access.
                    let origin = direct_thread_id.as_deref().map(str::to_owned).or_else(|| {
                        context_token_header.as_deref().and_then(parse_thread_context_token)
                    });
                    if origin.as_deref() == Some(cfg.thread_id.as_str()) {
                        images = AdvisorImages::snapshot(
                            &self.app.state::<AppState>(), &cfg.thread_id, commander_pty.as_deref(),
                        );
                    }
                }
                self.action_run(
                    &arguments,
                    images,
                    commander_thread_id.as_deref(),
                    session_config.as_ref(),
                    commander_pty,
                    client_request_id.as_deref(),
                    progress_tx,
                    cancelled,
                    max_wait_sec,
                    None,
                )
                .await
            }
            "status" => {
                self.action_status(&arguments, progress_tx, cancelled, max_wait_sec)
                    .await
            }
            "read" => self.action_read(&arguments),
            "cancel" => self.action_cancel(&arguments).await,
            "close" => self.action_close(&arguments).await,
            other => Err(format!(
                "不支持的 action：{other}（可选 get_config / list_models / list_sessions / run / status / read / cancel / close）"
            )),
        }
    }

    fn action_get_config(
        &self,
        commander_thread_id: Option<&str>,
        session_config: Option<&SessionDelegateConfig>,
    ) -> Value {
        let active_sticky = commander_thread_id
            .map(|tid| self.active_sticky_threads_for(tid))
            .unwrap_or_default();
        format_get_config_payload(commander_thread_id, session_config, &active_sticky)
    }

    fn action_list_models(
        &self,
        commander_thread_id: Option<&str>,
        session_config: Option<&SessionDelegateConfig>,
    ) -> Value {
        let state = self.app.state::<AppState>();
        let lyra_enabled = state.agent_enabled(&AgentKind::Lyra);
        let agy_enabled = state.agent_enabled(&AgentKind::Antigravity);
        let lyra_models = if lyra_enabled {
            collect_model_choices(&state, AgentKind::Lyra)
        } else {
            Vec::new()
        };
        let agy_models = if agy_enabled {
            collect_model_choices(&state, AgentKind::Antigravity)
        } else {
            Vec::new()
        };

        let mut enabled_backends = Vec::new();
        if lyra_enabled {
            enabled_backends.push("lyra");
        }
        if agy_enabled {
            enabled_backends.push("antigravity");
        }

        let mut payload = json!({
            "enabled_backends": enabled_backends,
            "models": {
                "lyra": lyra_models.iter().map(|m| json!({ "id": m.value, "name": m.name })).collect::<Vec<_>>(),
                "antigravity": agy_models.iter().map(|m| json!({ "id": m.value, "name": m.name })).collect::<Vec<_>>(),
            }
        });

        if let Some(cfg) = session_config.filter(|c| c.enabled) {
            let active_sticky = commander_thread_id
                .map(|tid| self.active_sticky_threads_for(tid))
                .unwrap_or_default();
            let self_planning = has_self_planning_stage(cfg);
            let targets: Vec<Value> = cfg
                .targets
                .iter()
                .map(|t| format_target_json(t, &active_sticky, self_planning))
                .collect();
            payload["configured_targets"] = Value::Array(targets);
            payload["commander_thread_id"] = json!(cfg.thread_id);
        }
        payload
    }

    fn action_list_sessions(
        &self,
        arguments: &Value,
        commander_thread_id: Option<&str>,
    ) -> Value {
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_LIST_SESSIONS_LIMIT as u64)
            .clamp(1, MAX_LIST_SESSIONS_LIMIT as u64) as usize;
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let state = self.app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let mut candidates: Vec<Value> = store
            .threads
            .iter()
            .filter(|t| {
                !t.terminal_thread
                    && !t.subagent
                    && !t.employee_thread
                    && !t.experience_thread
                    && t.agent_kind.is_supported()
                    && commander_thread_id != Some(t.id.as_str())
            })
            .filter(|t| {
                let Some(ref q) = query else {
                    return true;
                };
                t.title.to_ascii_lowercase().contains(q)
                    || t.cwd.to_ascii_lowercase().contains(q)
                    || t.model
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
            })
            .map(|t| {
                let running = crate::is_running(&state, t);
                let user_turns = t
                    .items
                    .iter()
                    .filter(|item| matches!(item, Item::User { .. }))
                    .count();
                json!({
                    "session_id": t.id,
                    "thread_id": t.id,
                    "title": t.title,
                    "agent_kind": t.agent_kind.as_str(),
                    "model": t.model.clone().unwrap_or_default(),
                    "cwd": t.cwd,
                    "running": running,
                    "turns": user_turns,
                    "updated_at": t.updated_at,
                })
            })
            .collect();

        candidates.sort_by(|a, b| {
            let ta = a["updated_at"].as_i64().unwrap_or(0);
            let tb = b["updated_at"].as_i64().unwrap_or(0);
            tb.cmp(&ta)
        });
        let total = candidates.len();
        candidates.truncate(limit);

        json!({
            "sessions": candidates,
            "total": total,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn action_run(
        self: &Arc<Self>,
        arguments: &Value,
        images: Option<AdvisorImages>,
        commander_thread_id: Option<&str>,
        session_config: Option<&SessionDelegateConfig>,
        commander_pty: Option<String>,
        client_request_id: Option<&str>,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        cancelled: Option<Arc<AtomicBool>>,
        max_wait_sec: u64,
        bound: Option<Arc<BoundAdvisorRun>>,
    ) -> Result<Value, String> {
        let raw_prompt = arguments
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if raw_prompt.is_empty() {
            return Err("action=run 时必须提供非空的 prompt".into());
        }

        if let Some(req_id) = client_request_id.filter(|s| !s.is_empty()) {
            if self.in_flight.lock().unwrap().consume_pre_cancelled(req_id) {
                return Ok(json!({
                    "status": "cancelled",
                    "turns": 0,
                    "tool_steps": 0,
                    "recent_steps": [],
                    "summary": "委派任务在启动前已被取消。",
                    "output": "",
                }));
            }
        }

        let worker_arg = arguments
            .get("worker")
            .or_else(|| arguments.get("target"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let agent_kind_arg = arguments
            .get("agent_kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let model_arg = arguments
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effort_arg = arguments
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let explicit_session_id = extract_session_id_arg(arguments);
        let cwd_arg = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let title_arg = arguments
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let system_prompt_arg = arguments
            .get("system_prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (wait_sec, background, notify_on_complete) =
            resolve_run_wait_and_notify(arguments, max_wait_sec);
        let new_session = arguments
            .get("new_session")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let active_config = session_config.filter(|c| c.enabled);

        // 1. Resolve target from active SessionDelegateConfig:
        //    - Explicit `worker` alias -> match in `config.targets`
        //    - Omitted `worker`, `model`, and `session_id` -> default to primary target `config.targets[0]`
        let matched_target: Option<&DelegateTarget> = if let Some(alias) = worker_arg {
            let cfg = active_config.ok_or_else(|| {
                "当前会话未启用指挥配置，无法按 worker 别名调用；请直接传入 model / session_id，或先在当前会话中启用指挥配置".to_string()
            })?;
            let found = cfg
                .targets
                .iter()
                .find(|t| t.alias.eq_ignore_ascii_case(alias) || t.name.eq_ignore_ascii_case(alias));
            match found {
                Some(t) => Some(t),
                None => {
                    let available: Vec<&str> =
                        cfg.targets.iter().map(|t| t.alias.as_str()).collect();
                    return Err(format!(
                        "未找到目标「{alias}」。当前会话已配置目标：[{}]",
                        available.join(", ")
                    ));
                }
            }
        } else if model_arg.is_none() && explicit_session_id.is_none() {
            match (agent_kind_arg, active_config.and_then(|c| c.targets.first())) {
                (None, Some(primary)) => Some(primary),
                (Some(raw_kind), Some(primary)) if primary.mode == DelegateTargetMode::Model => {
                    if parse_delegate_agent_kind(raw_kind)
                        .map(|k| k == runner_to_agent_kind(primary.runner))
                        .unwrap_or(false)
                    {
                        Some(primary)
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };

        let state = self.app.state::<AppState>();

        if matched_target.is_some_and(|t| t.runner == DelegateRunnerKind::AntigravityAcp) {
            return Err("旧 Antigravity ACP 委派配置已停用，请重新选择新 AGY provider 或终端 CLI".into());
        }
        let advising = matched_target.is_some_and(|t| t.advisor_role.is_some());
        let cli_config = matched_target.filter(|t| t.runner.cli_mode().is_some())
            .map(|t| t.cli_config(&state.settings.lock().unwrap().terminal_menu_items))
            .transpose()?;
        let cli_mode = cli_config.as_ref().map(|cfg| cfg.mode);
        let is_cli = cli_mode.is_some();
        let advisor_launch = if advising {
            if state.settings.lock().unwrap().simple_mode {
                return Err("简易模式由中转站统一选模，请先在设置中关闭简易模式".into());
            }
            Some(self.advisor_launch.lock().await)
        } else {
            None
        };

        if let Some(run) = &bound {
            if run.is_cancelled() || !self.bound_authorization_current(run)
                || self.advisor_scope_state(&run.config.thread_id).is_none_or(|scope| scope.stamp()!=run.initial_scope_stamp)
                || commander_thread_id != Some(run.config.thread_id.as_str())
                || matched_target != Some(&run.target)
                || client_request_id != Some(run.request_id.as_str())
            { return Err("规划/验证授权或目标已变化".into()); }
        }

        // 2. Resolve whether to drive an explicit/configured existing thread, continue a persisted
        //    sticky thread (default unless `reuse_session == false` or `new_session == true`),
        //    or create a fresh child thread.
        let mut pre_resolved_model_plan: Option<(AgentKind, Option<String>, bool, Option<String>)> =
            None;
        let existing_target_tid: Option<String> = if let Some(sid) = explicit_session_id {
            Some(sid)
        } else if let Some(t) =
            matched_target.filter(|t| t.mode == DelegateTargetMode::ExistingThread)
        {
            let tid = t.target_thread_id.trim();
            if tid.is_empty() {
                return Err(format!(
                    "目标「{}」配置为已有会话模式，但未指定目标会话 ID",
                    t.alias
                ));
            }
            Some(tid.to_string())
        } else {
            // Model target (configured or standalone): resolve backend & model up front so
            // sticky continuation works consistently across turns and restarts.
            let target_kind = if let Some(raw_kind) = agent_kind_arg {
                parse_delegate_agent_kind(raw_kind)?
            } else if let Some(t) = matched_target {
                runner_to_agent_kind(t.runner)
            } else {
                AgentKind::Lyra
            };
            if !is_cli { target_kind.ensure_not_retired_agy_chat()?; }
            if !is_cli && !state.agent_enabled(&target_kind) {
                return Err(format!(
                    "目标后端「{}」未在 Nova 设置中启用，请先在设置中开启",
                    target_kind.label()
                ));
            }
            let raw_model_query = model_arg
                .or_else(|| {
                    matched_target
                        .map(|t| t.model.as_str())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("");
            let resolved_model = if is_cli {
                matched_target.map(DelegateTarget::display_model)
            } else if advising {
                // Advisors always come from a model picker. Never fuzzy-match a different model.
                Some(raw_model_query.to_string())
            } else {
                resolve_target_model(&state, &target_kind, raw_model_query)?
            };

            let (should_persist_sticky, sticky_key) = match matched_target {
                Some(t) => (t.reuse_session, Some(t.session_key())),
                None => {
                    let key = resolved_model
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(target_kind.as_str())
                        .to_ascii_lowercase();
                    (true, Some(key))
                }
            };

            let sticky_hit = if should_persist_sticky && !new_session {
                if let (Some(cmd_tid), Some(ref skey)) = (commander_thread_id, &sticky_key) {
                    self.get_sticky_thread(cmd_tid, skey).filter(|tid| {
                        if tid == cmd_tid {
                            return false;
                        }
                        let store = state.store.lock().unwrap();
                        store.get(tid).is_some_and(|th| {
                            cli_config.as_ref().map_or(!th.terminal_thread, |cfg| cli::matches_session(th, cfg))
                                && !th.subagent
                                && !th.employee_thread
                                && !th.experience_thread
                                && th.agent_kind == target_kind
                        })
                    })
                } else {
                    None
                }
            } else {
                None
            };

            pre_resolved_model_plan = Some((
                target_kind,
                resolved_model,
                should_persist_sticky,
                sticky_key,
            ));
            sticky_hit
        };

        if let Some(run) = &bound {
            let key=run.target.session_key();
            if run.bindings.iter().find(|binding| binding.key==key).is_some_and(|binding|
                binding.present && binding.session_id.as_deref()!=existing_target_tid.as_deref())
            {
                // The existing worker was part of the accepted scope. Do not
                // create a replacement or overwrite the sticky mapping.
                return Err("已有规划/验证工作会话不再匹配，请重新对齐".into());
            }
        }

        // Guard against self-targeting in all paths.
        if let (Some(cmd_tid), Some(ref tgt_tid)) = (commander_thread_id, &existing_target_tid) {
            if cmd_tid == tgt_tid {
                return Err(
                    "不能指挥当前会话自身（会造成自我死锁），请选择其他已有会话或按模型新建子会话"
                        .into(),
                );
            }
        }

        let resolved_effort = effort_arg.or_else(|| {
            matched_target
                .map(|t| t.reasoning_effort.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        let cmd_tid_str = commander_thread_id.unwrap_or("").to_string();
        let notify_on_complete = notify_on_complete && !cmd_tid_str.is_empty();

        let is_new_session;
        let (
            thread_id,
            effective_kind,
            effective_model,
            target_alias,
            target_name,
            start_item_id,
            generation,
            signal_tx,
            mut signal_rx,
            turns,
            activity_id,
            activity_started_at,
        ) = if let Some(existing_tid) = existing_target_tid {
            is_new_session = false;
            // Inspect thread kind & title before preparing so we resolve optional model override
            // against the thread's actual backend without clobbering existing_thread models.
            let (thread_kind, thread_title, thread_model) = {
                let store = state.store.lock().unwrap();
                let th = store
                    .get(&existing_tid)
                    .ok_or_else(|| format!("指定的目标会话不存在：{existing_tid}"))?;
                (th.agent_kind.clone(), th.title.clone(), th.model.clone())
            };
            if !thread_kind.is_supported() {
                return Err("该会话后端不可用".into());
            }
            if !is_cli && !state.agent_enabled(&thread_kind) {
                return Err(format!(
                    "目标后端「{}」未在 Nova 设置中启用，请先在设置中开启",
                    thread_kind.label()
                ));
            }
            let model_override = if let Some((_, pre_model, _, _)) = pre_resolved_model_plan.take()
            {
                pre_model
            } else if let Some(m_query) = model_arg {
                resolve_target_model(&state, &thread_kind, m_query)?
            } else if let Some(t) = matched_target.filter(|t| {
                t.mode == DelegateTargetMode::Model
                    && runner_to_agent_kind(t.runner) == thread_kind
            }) {
                if !t.model.trim().is_empty() {
                    resolve_target_model(&state, &thread_kind, &t.model)?
                } else {
                    None
                }
            } else {
                None
            };

            let provisional_alias = matched_target.map(|t| t.alias.clone()).unwrap_or_else(|| {
                short_model_label(
                    model_override.as_deref().or(thread_model.as_deref()),
                    &thread_kind,
                )
            });
            let provisional_name = matched_target
                .map(|t| {
                    if !t.name.is_empty() {
                        t.name.clone()
                    } else if !thread_title.is_empty() {
                        thread_title.clone()
                    } else {
                        t.alias.clone()
                    }
                })
                .unwrap_or_else(|| {
                    if !thread_title.is_empty() {
                        thread_title
                    } else {
                        provisional_alias.clone()
                    }
                });

            // Don't let a terminal viewer launch a PTY with stale permissions
            // while we refresh the saved advisor configuration.
            let _create_guard = if is_cli {
                Some(state.terminals.lock_thread_create(&existing_tid).await)
            } else {
                None
            };
            self.prepare_existing_session(
                &existing_tid,
                model_override.as_deref(),
                resolved_effort.as_deref(),
                advising,
                cli_config.as_ref(),
                &provisional_alias,
                &provisional_name,
                &cmd_tid_str,
                background,
                notify_on_complete,
            )?
        } else {
            is_new_session = true;
            let (target_kind, resolved_model, should_persist_sticky, sticky_key) =
                pre_resolved_model_plan.take().ok_or("缺少新建委派会话的模型配置")?;

            let alias = matched_target
                .map(|t| t.alias.clone())
                .unwrap_or_else(|| short_model_label(resolved_model.as_deref(), &target_kind));
            let name = matched_target
                .map(|t| {
                    if !t.name.is_empty() {
                        t.name.clone()
                    } else {
                        t.alias.clone()
                    }
                })
                .unwrap_or_else(|| alias.clone());

            let effective_cwd = if let Some(dir) = cwd_arg {
                if !Path::new(&dir).is_dir() {
                    return Err(format!("指定的工作目录不存在：{dir}"));
                }
                dir
            } else if let Some(cmd_cwd) = commander_thread_id.and_then(|cmd_tid| {
                let store = state.store.lock().unwrap();
                store
                    .get(cmd_tid)
                    .map(|t| t.cwd.clone())
                    .filter(|d| !d.is_empty() && Path::new(d).is_dir())
            }) {
                cmd_cwd
            } else {
                crate::remote::make_scratch_dir()?
            };

            let parent_thread_id = commander_thread_id.map(|cmd_tid| {
                let store = state.store.lock().unwrap();
                resolve_chain_root_id(&store.threads, cmd_tid)
            });

            let title_role = if active_config.is_some_and(SessionDelegateConfig::shared_advisor_session) {
                "规划与验证"
            } else {
                &name
            };
            let display_title = match title_arg {
                Some(custom) if custom.starts_with('[') => custom,
                Some(custom) => format!("[指挥·{title_role}] {custom}"),
                None => format!("[指挥·{title_role}] {}", summarize_title(&raw_prompt)),
            };
            let created = if let Some(cfg) = cli_config {
                crate::create_terminal_thread(
                    self.app.clone(), self.app.state(), effective_cwd,
                    Some(display_title.clone()), Some(cfg), None,
                ).await?
            } else {
                crate::create_thread(
                    self.app.clone(),
                    self.app.state(),
                    effective_cwd,
                    Some(target_kind.clone()),
                    resolved_model.clone(),
                    Some(if advising && target_kind == AgentKind::Lyra {
                        "plan".into()
                    } else {
                        "build".into()
                    }),
                    resolved_effort.clone(),
                    Some(false),
                    Some(false),
                    None,
                    None,
                    parent_thread_id.clone(),
                    None,
                    None,
                    None,
                )
                .await?
            };
            let tid = created.id.clone();
            {
                let mut store = state.store.lock().unwrap();
                if let Some(t) = store.get_mut(&tid) {
                    t.title = display_title;
                    t.title_locked = true;
                    if is_cli {
                        t.parent_thread_id = parent_thread_id;
                    }
                    store.save_thread(&tid);
                }
            }
            let _ = self.app.emit(EV_THREADS, json!({}));

            if should_persist_sticky {
                if let (Some(cmd_tid), Some(ref skey)) = (commander_thread_id, &sticky_key) {
                    self.set_sticky_thread(cmd_tid, skey, &tid)?;
                }
            }

            let eff_model = resolved_model.clone().unwrap_or_default();
            let act_id = uuid::Uuid::new_v4().to_string();
            let act_started = now_ms();
            let generation = NEXT_RUN_GENERATION.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = watch::channel(RunSignal {
                generation,
                running: true,
                cancelled: false,
                launch_error: None,
                cli_output: is_cli.then(|| Arc::from("")),
            });
            self.sessions.lock().unwrap().insert(
                tid.clone(),
                DelegatedSessionTrack {
                    agent_kind: target_kind.clone(),
                    model: eff_model.clone(),
                    target_alias: alias.clone(),
                    target_name: name.clone(),
                    commander_thread_id: cmd_tid_str.clone(),
                    activity_id: act_id.clone(),
                    activity_started_at: act_started,
                    last_start_item_id: 0,
                    last_started_at: Instant::now(),
                    turns: 1,
                    generation,
                    background,
                    notify_on_complete,
                    result_delivered: false,
                    active_waiters: 0,
                    last_role_note: None,
                    last_self_planning: false,
                    last_image_turn: None,
                    bound_advisor: None,
                    signal_tx: tx.clone(),
                },
            );
            (
                tid,
                target_kind,
                eff_model,
                alias,
                name,
                0,
                generation,
                tx,
                rx,
                1u32,
                act_id,
                act_started,
            )
        };

        if let Some(run) = &bound {
            let scope=self.advisor_scope_state(&run.config.thread_id);
            if run.is_cancelled() || !self.bound_authorization_current(run)
                || effective_kind != runner_to_agent_kind(run.target.runner)
                || effective_model != run.target.display_model()
                || target_alias != run.target.alias
                || scope.as_ref().is_none_or(|scope| !bound_config_matches(Some(&scope.config),scope.epoch,run)
                    || !advisor_bindings_follow_launch(&run.bindings,&scope.bindings,&run.target.session_key(),&thread_id))
            {
                signal_tx.send_replace(RunSignal { generation, running:false, cancelled:true, launch_error:None, cli_output:None });
                return Err("规划/验证工作会话或授权已变化，未启动".into());
            }
            let launch = BoundAdvisorLaunch { session_id: thread_id.clone(), generation, start_item_id,
                worker: target_alias.clone(), scope_stamp:scope.unwrap().stamp() };
            let mut tracks = self.sessions.lock().unwrap();
            let track = tracks.get_mut(&thread_id).filter(|track| track.generation == generation)
                .ok_or("规划/验证工作会话已变化，未启动")?;
            track.bound_advisor = Some(run.clone());
            *run.launch.lock().unwrap() = Some(launch);
        }
        drop(advisor_launch);
        let agent_label = if is_cli { "terminal_cli" } else { effective_kind.as_str() };

        // 3. Register in-flight request (honors pre-cancel race).
        if let Some(req_id) = client_request_id.filter(|s| !s.is_empty()) {
            let allowed = self.in_flight.lock().unwrap().register(req_id, &thread_id);
            if !allowed {
                signal_tx.send_replace(RunSignal {
                    generation,
                    running: false,
                    cancelled: true,
                    launch_error: None,
                    cli_output: is_cli.then(|| Arc::from("")),
                });
                return Ok(json!({
                    "session_id": thread_id,
                    "thread_id": thread_id,
                    "worker": target_alias,
                    "agent_kind": agent_label,
                    "model": effective_model,
                    "turns": turns,
                    "status": "cancelled",
                    "tool_steps": 0,
                    "recent_steps": [],
                    "summary": "委派任务在启动前已被取消。",
                    "output": "",
                }));
            }
        } else {
            self.in_flight
                .lock()
                .unwrap()
                .clear_thread_cancelled(&thread_id);
        }

        // 4. Persist live DelegationActivity & notify frontend.
        let turn_started_ms = now_ms();
        let prompt_preview = truncate_preview(&raw_prompt, MAX_PREVIEW_CHARS);
        self.record_activity(
            DelegationActivity {
                id: activity_id.clone(),
                commander_thread_id: cmd_tid_str.clone(),
                target_alias: target_alias.clone(),
                target_name: target_name.clone(),
                agent_kind: agent_label.to_string(),
                model: effective_model.clone(),
                thread_id: thread_id.clone(),
                status: DelegationStatus::Running,
                turns,
                prompt_preview: prompt_preview.clone(),
                output_preview: String::new(),
                error: None,
                started_at: activity_started_at,
                updated_at: turn_started_ms,
                finished_at: None,
            },
            "activity_started",
        );

        // 5. Compose prompt with target role_note (first turn OR mid-session分工/角色变更 on sticky
        //    reused sessions) and optional system_prompt.
        let current_self_planning = !advising && active_config.is_some_and(has_self_planning_stage);
        let current_role_note = matched_target
            .map(|t| effective_target_role_note(t, current_self_planning))
            .filter(|s| !s.is_empty());
        let (prev_role_note, prev_self_planning, last_image_turn) = {
            let mut map = self.sessions.lock().unwrap();
            if let Some(track) = map.get_mut(&thread_id) {
                let prev = (track.last_role_note.clone(), track.last_self_planning, track.last_image_turn);
                track.last_role_note = current_role_note.clone();
                track.last_self_planning = current_self_planning;
                prev
            } else {
                (None, false, None)
            }
        };
        let (image_turn, images) = AdvisorImages::for_delivery(images, last_image_turn);
        let mut prefix_blocks = Vec::new();
        if let Some(role_block) = build_target_role_prompt_block(
            &target_name,
            is_new_session || turns == 1,
            prev_role_note.as_deref(),
            prev_self_planning,
            current_role_note.as_deref(),
            current_self_planning,
        ) {
            prefix_blocks.push(role_block);
        }
        if let Some(sys) = system_prompt_arg {
            prefix_blocks.push(format!("[附加指令]\n{sys}"));
        }
        let final_prompt = if prefix_blocks.is_empty() {
            raw_prompt.clone()
        } else {
            format!("{}\n\n[委派任务]\n{raw_prompt}", prefix_blocks.join("\n\n"))
        };

        // 6. Acquire active-waiter guard BEFORE spawning so an immediately failing/finishing
        //    worker always waits for this caller's `build_session_report` + `mark_result_delivered`.
        let _waiter_guard = ActiveWaiterGuard::acquire(self, &thread_id);

        // Spawn background execution.
        let rt_bg = self.clone();
        let app_bg = self.app.clone();
        let tid_bg = thread_id.clone();
        let kind_bg = effective_kind.clone();
        let req_id_bg = client_request_id.map(str::to_string);
        let act_id_bg = activity_id.clone();
        let cmd_tid_bg = cmd_tid_str.clone();
        let alias_bg = target_alias.clone();
        let name_bg = target_name.clone();
        let model_bg = effective_model.clone();
        let prompt_preview_bg = prompt_preview;
        let started_config_revision = active_config.map(|c| c.revision).unwrap_or(0);
        let bound_bg = bound.clone();
        let bound_prompt = bound.as_ref().map(|run| {
            *run.prompt.lock().unwrap() = Some(final_prompt.clone());
            final_prompt.clone()
        });

        tauri::async_runtime::spawn(async move {
            let cancelled_before_start = rt_bg
                .in_flight
                .lock()
                .unwrap()
                .is_thread_cancelled(&tid_bg)
                || bound_bg.as_ref().is_some_and(|run| run.is_cancelled() || !rt_bg.bound_execution_current(run));

            let mut launch_error: Option<String> = None;
            let mut cli_output: Option<Arc<str>> = is_cli.then(|| Arc::from(""));
            if let Some(mode) = cli_mode.filter(|_| !cancelled_before_start) {
                let cancelled = || rt_bg.in_flight.lock().unwrap().is_thread_cancelled(&tid_bg)
                    || bound_bg.as_ref().is_some_and(|run| run.is_cancelled() || !rt_bg.bound_execution_current(run));
                match cli::run(&app_bg, &tid_bg, mode, &final_prompt, images, cancelled).await {
                    Ok(text) => cli_output = Some(Arc::from(text)),
                    Err(err) if !cancelled() => launch_error = Some(err),
                    Err(_) => {}
                }
            } else if !cancelled_before_start {
                let state = app_bg.state::<AppState>();
                match kind_bg {
                    AgentKind::Lyra => {
                        let lyra = state.lyra.clone();
                        let opts = PromptRunOptions::default();
                        let request = lyra.clone().run_prompt_with_options(tid_bg.clone(), final_prompt, images, opts);
                        if let Some(run) = &bound_bg {
                            tokio::pin!(request);
                            loop {
                                tokio::select! {
                                    _ = &mut request => break,
                                    _ = tokio::time::sleep(CANCEL_POLL_INTERVAL) => {
                                        if run.is_cancelled() || !rt_bg.bound_execution_current(run) {
                                            let launch = run.launch.lock().unwrap().clone();
                                            if launch.as_ref().is_some_and(|launch| rt_bg.bound_worker_has_current_native_request(run, launch))
                                                && !run.cancel_sent.swap(true, Ordering::SeqCst) {
                                                lyra.cancel(&tid_bg).await;
                                            }
                                        }
                                    }
                                }
                            }
                        } else { request.await; }
                    }
                    _ => {
                        launch_error = Some("目标后端不受支持".into());
                    }
                }
            }

            let cancelled_flag = cancelled_before_start
                || rt_bg
                    .in_flight
                    .lock()
                    .unwrap()
                    .is_thread_cancelled(&tid_bg)
                || bound_bg.as_ref().is_some_and(|run| run.is_cancelled() || !rt_bg.bound_execution_current(run));

            let outcome = inspect_thread_turn(&app_bg, &tid_bg, start_item_id, cli_output.as_deref());
            let (mut status, mut err_opt, mut change_reason) = if cancelled_flag
                || outcome.stop_reason.as_deref() == Some("cancelled")
            {
                (DelegationStatus::Cancelled, None, "activity_cancelled")
            } else if let Some(err) = launch_error.clone().or(outcome.error.clone()) {
                (DelegationStatus::Failed, Some(err), "activity_failed")
            } else if outcome.stop_reason.as_deref() == Some("error") {
                (
                    DelegationStatus::Failed,
                    Some("委派执行出错".into()),
                    "activity_failed",
                )
            } else {
                (DelegationStatus::Completed, None, "activity_completed")
            };

            if let Some(run) = &bound_bg {
                let result = if cancelled_flag || status != DelegationStatus::Completed {
                    Err("规划/验证当前执行未正常完成".into())
                } else if is_cli {
                    Err("自动规划/验证不能使用未经证明只读的终端执行回执".into())
                } else {
                    let state = app_bg.state::<AppState>();
                    let store = state.store.lock().unwrap();
                    store.get(&tid_bg).ok_or_else(|| "规划/验证工作会话已不存在".to_string())
                        .and_then(|thread| bound_lyra_conclusion(&thread.items, start_item_id, bound_prompt.as_deref().unwrap_or("")))
                };
                // The UI activity should not call a missing/partial receipt
                // completed either. This branch is private to the bound adapter.
                if let Err(error) = &result {
                    if status == DelegationStatus::Completed {
                        status = DelegationStatus::Failed;
                        change_reason = "activity_failed";
                        err_opt = Some(error.clone());
                    }
                }
                *run.result.lock().unwrap() = Some(result);
            }

            // Mark only successful deliveries before waking a follow-up. A shared
            // verifier already has the planner's images, but failed turns may retry.
            if status == DelegationStatus::Completed && image_turn.is_some() {
                if let Some(track) = rt_bg.sessions.lock().unwrap().get_mut(&tid_bg)
                    .filter(|track| track.generation == generation)
                {
                    track.last_image_turn = image_turn;
                }
            }
            let mut finished_signal = RunSignal {
                generation,
                running: false,
                cancelled: cancelled_flag,
                launch_error,
                cli_output,
            };
            if bound_bg.is_none() { signal_tx.send_replace(finished_signal.clone()); }

            let finished = now_ms();
            let err_for_cb = err_opt.clone();
            rt_bg.record_activity(
                DelegationActivity {
                    id: act_id_bg,
                    commander_thread_id: cmd_tid_bg.clone(),
                    target_alias: alias_bg.clone(),
                    target_name: name_bg.clone(),
                    agent_kind: if is_cli { "terminal_cli" } else { kind_bg.as_str() }.to_string(),
                    model: model_bg,
                    thread_id: tid_bg.clone(),
                    status,
                    turns,
                    prompt_preview: prompt_preview_bg,
                    output_preview: truncate_preview(&outcome.output, MAX_PREVIEW_CHARS),
                    error: err_opt,
                    started_at: activity_started_at,
                    updated_at: finished,
                    finished_at: Some(finished),
                },
                change_reason,
            );

            if let Some(req_id) = req_id_bg {
                rt_bg
                    .in_flight
                    .lock()
                    .unwrap()
                    .unregister(&req_id, Some(&tid_bg));
            } else {
                rt_bg
                    .in_flight
                    .lock()
                    .unwrap()
                    .clear_thread_cancelled(&tid_bg);
            }

            // A bound result wakes its next host phase only after this run has
            // finalized its activity and removed its own request cancellation
            // entry. A same-model verifier may immediately reuse this worker.
            if let Some(run) = &bound_bg {
                finished_signal.cancelled |= run.is_cancelled() || !rt_bg.bound_execution_current(run);
                signal_tx.send_replace(finished_signal);
            }

            if !cmd_tid_bg.is_empty() && rt_bg.can_still_notify(&tid_bg, generation) {
                let callback_payload = BackgroundCallbackPayload {
                    commander_pty,
                    target_name: name_bg,
                    target_alias: alias_bg,
                    status,
                    turns,
                    output: outcome.output,
                    error: err_for_cb,
                    started_config_revision,
                };
                let rt_cb = rt_bg.clone();
                let app_cb = app_bg.clone();
                let tid_cb = tid_bg.clone();
                tauri::async_runtime::spawn(async move {
                    deliver_background_completion_callback(
                        rt_cb,
                        app_cb,
                        cmd_tid_bg,
                        tid_cb,
                        generation,
                        callback_payload,
                    )
                    .await;
                });
            }
        });

        // Bound callers wait on the exact registered generation, not on a
        // public report (which intentionally has a legacy history fallback).
        if bound.is_some() { return Ok(json!({"status":"running"})); }

        // 7. Await completion up to wait_sec (0 = immediate background return),
        //    streaming progress updates and honoring cancellation.
        let was_cancelled = if wait_sec > 0 {
            self.wait_for_session_turn(
                &thread_id,
                &effective_kind,
                start_item_id,
                generation,
                &mut signal_rx,
                Duration::from_secs(wait_sec),
                progress_tx,
                cancelled,
            )
            .await
        } else {
            false
        };

        if was_cancelled {
            self.mark_result_delivered(&thread_id, Some(generation));
            return Ok(json!({
                "session_id": thread_id,
                "thread_id": thread_id,
                "worker": target_alias,
                "agent_kind": agent_label,
                "model": effective_model,
                "turns": turns,
                "background": background,
                "notify_on_complete": notify_on_complete,
                "status": "cancelled",
                "elapsed_ms": now_ms().saturating_sub(turn_started_ms).max(0),
                "tool_steps": 0,
                "recent_steps": [],
                "summary": "委派任务已被取消。",
                "output": "",
            }));
        }

        let sig = signal_rx.borrow().clone();
        let sig_running = sig.generation >= generation && sig.running;
        let (sig_cancelled, sig_launch_error) = if sig.generation >= generation && !sig.running {
            (sig.cancelled, sig.launch_error)
        } else {
            (false, None)
        };

        let mut report = self.build_session_report(
            &thread_id,
            &target_alias,
            &effective_kind,
            &effective_model,
            turns,
            start_item_id,
            turn_started_ms,
            sig_running,
            sig_cancelled,
            sig_launch_error,
            sig.cli_output.as_deref(),
            background,
            notify_on_complete,
        );
        if let Some(reminder) = active_config.and_then(build_compact_stage_reminder) {
            report["stage_reminder"] = json!(reminder);
        }
        if report.get("status").and_then(Value::as_str) != Some("running") {
            self.mark_result_delivered(&thread_id, Some(generation));
        }
        Ok(report)
    }

    async fn action_status(
        self: &Arc<Self>,
        arguments: &Value,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        cancelled: Option<Arc<AtomicBool>>,
        max_wait_sec: u64,
    ) -> Result<Value, String> {
        let session_id = extract_session_id_arg(arguments)
            .ok_or_else(|| "action=status 时必须提供 session_id".to_string())?;
        let wait_sec = arguments
            .get("wait_sec")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_STATUS_WAIT_SEC)
            .min(max_wait_sec);

        let track_info = {
            let mut map = self.sessions.lock().unwrap();
            map.get_mut(&session_id).map(|t| {
                t.active_waiters = t.active_waiters.saturating_add(1);
                (
                    ActiveWaiterGuard::from_acquired(self, &session_id),
                    t.agent_kind.clone(),
                    t.model.clone(),
                    t.target_alias.clone(),
                    t.turns,
                    t.last_start_item_id,
                    t.generation,
                    t.background,
                    t.notify_on_complete,
                    t.signal_tx.subscribe(),
                    t.last_started_at.elapsed().as_millis() as i64,
                )
            })
        };

        if let Some((
            _waiter_guard,
            kind,
            model,
            alias,
            turns,
            start_item_id,
            generation,
            background,
            notify_on_complete,
            mut signal_rx,
            elapsed,
        )) = track_info
        {
            if wait_sec > 0 {
                let _ = self
                    .wait_for_session_turn(
                        &session_id,
                        &kind,
                        start_item_id,
                        generation,
                        &mut signal_rx,
                        Duration::from_secs(wait_sec),
                        progress_tx,
                        cancelled,
                    )
                    .await;
            }
            let sig = signal_rx.borrow().clone();
            let sig_running = sig.generation >= generation && sig.running;
            let (sig_cancelled, sig_launch_error) = if sig.generation >= generation && !sig.running
            {
                (sig.cancelled, sig.launch_error)
            } else {
                (false, None)
            };
            let report = self.build_session_report(
                &session_id,
                &alias,
                &kind,
                &model,
                turns,
                start_item_id,
                now_ms().saturating_sub(elapsed),
                sig_running,
                sig_cancelled,
                sig_launch_error,
                sig.cli_output.as_deref(),
                background,
                notify_on_complete,
            );
            if report.get("status").and_then(Value::as_str) != Some("running") {
                self.mark_result_delivered(&session_id, Some(generation));
            }
            return Ok(report);
        }

        // Fallback: session might exist in ThreadStore from before restart or created outside delegate.
        let state = self.app.state::<AppState>();
        let (kind, model, turns) = {
            let store = state.store.lock().unwrap();
            let thread = store
                .get(&session_id)
                .ok_or_else(|| format!("委派会话不存在：{session_id}"))?;
            if cli::managed_child(thread) {
                let cfg = thread.terminal_config.as_ref().unwrap();
                let model = cfg.model.clone();
                let running = crate::is_running(&state, thread);
                drop(store);
                let turns = cli::history(&state, &session_id);
                let output = turns.last().and_then(crate::workspace_terminal::AgyTurn::conclusion).unwrap_or_default();
                return Ok(self.build_session_report(
                    &session_id, "", &AgentKind::Lyra, &model, turns.len() as u32, 0, now_ms(),
                    running, false, None, Some(output), false, false,
                ));
            }
            let user_turns = thread
                .items
                .iter()
                .filter(|item| matches!(item, Item::User { .. }))
                .count() as u32;
            (
                thread.agent_kind.clone(),
                thread.model.clone().unwrap_or_default(),
                user_turns,
            )
        };
        let alias = short_model_label(Some(&model), &kind);
        Ok(self.build_session_report(
            &session_id,
            &alias,
            &kind,
            &model,
            turns,
            0,
            now_ms(),
            false,
            false,
            None,
            None,
            false,
            false,
        ))
    }

    fn action_read(&self, arguments: &Value) -> Result<Value, String> {
        let session_id = extract_session_id_arg(arguments)
            .ok_or_else(|| "action=read 时必须提供 session_id".to_string())?;
        let max_chars = arguments
            .get("max_chars")
            .and_then(Value::as_u64)
            .unwrap_or(16_000)
            .clamp(500, 100_000) as usize;
        let last_turns = arguments
            .get("last_turns")
            .and_then(Value::as_u64)
            .unwrap_or(3)
            .clamp(1, 20) as usize;

        let state = self.app.state::<AppState>();
        let (
            running,
            title,
            agent_kind_str,
            model,
            turns_returned,
            total_turns,
            latest_output,
            combined,
        ) = {
            let store = state.store.lock().unwrap();
            let thread = store
                .get(&session_id)
                .ok_or_else(|| format!("会话不存在：{session_id}"))?;
            let running = crate::is_running(&state, thread);

            if cli::managed_child(thread) {
                let title = thread.title.clone();
                let model = thread.terminal_config.as_ref().map(|c| c.model.clone());
                drop(store);
                let turns = cli::history(&state, &session_id);
                let selected = &turns[turns.len().saturating_sub(last_turns)..];
                let text = selected.iter().map(|turn| format!("[User]\n{}\n[Assistant]\n{}",
                    turn.prompt, crate::workspace_terminal::AgyTurn::conclusion(turn).unwrap_or_default())).collect::<Vec<_>>().join("\n\n");
                let running = running || self.sessions.lock().unwrap().get(&session_id)
                    .is_some_and(|t| t.signal_tx.borrow().running);
                if !running { self.mark_result_delivered(&session_id, None); }
                return Ok(json!({
                    "session_id": session_id, "thread_id": session_id, "running": running,
                    "title": title, "model": model, "agent_kind": "terminal_cli",
                    "turns_returned": selected.len(), "total_turns": turns.len(),
                    "latest_output": truncate_tail(selected.last().and_then(crate::workspace_terminal::AgyTurn::conclusion).unwrap_or_default(), max_chars),
                    "content": truncate_tail(&text, max_chars),
                }));
            }
            // Group items into turns starting at each Item::User.
            let mut turns: Vec<(String, Vec<String>, usize, Vec<String>)> = Vec::new();
            for item in &thread.items {
                match item {
                    Item::User { text, .. } => {
                        turns.push((text.clone(), Vec::new(), 0, Vec::new()));
                    }
                    Item::Assistant { text, .. } if !text.trim().is_empty() => {
                        if turns.is_empty() {
                            turns.push((String::new(), Vec::new(), 0, Vec::new()));
                        }
                        turns.last_mut().unwrap().1.push(text.trim().to_string());
                    }
                    Item::Tool { .. } => {
                        if let Some(t) = turns.last_mut() {
                            t.2 += 1;
                        }
                    }
                    Item::System { text, level, .. }
                        if level == "error" && !text.trim().is_empty() =>
                    {
                        if let Some(t) = turns.last_mut() {
                            t.3.push(text.trim().to_string());
                        }
                    }
                    _ => {}
                }
            }
            let total_turns = turns.len();
            let start_idx = total_turns.saturating_sub(last_turns);
            let selected = &turns[start_idx..];

            let mut sections = Vec::new();
            for (offset, (user, assistants, tool_count, errors)) in selected.iter().enumerate() {
                let turn_no = start_idx + offset + 1;
                let mut block = format!("=== Turn {turn_no} ===\n");
                if !user.is_empty() {
                    block.push_str(&format!("[User]\n{}\n\n", truncate_tail(user, 2000)));
                }
                if *tool_count > 0 {
                    block.push_str(&format!("[Tools executed: {tool_count}]\n"));
                }
                if !assistants.is_empty() {
                    block.push_str(&format!("[Assistant]\n{}\n", assistants.join("\n\n")));
                }
                if !errors.is_empty() {
                    block.push_str(&format!("[Errors]\n{}\n", errors.join("\n")));
                }
                sections.push(block);
            }
            let combined = truncate_tail(&sections.join("\n"), max_chars);
            let latest_output = turns
                .last()
                .map(|(_, assistants, _, _)| assistants.join("\n\n"))
                .unwrap_or_default();
            (
                running,
                thread.title.clone(),
                thread.agent_kind.as_str().to_string(),
                thread.model.clone().unwrap_or_default(),
                selected.len(),
                total_turns,
                latest_output,
                combined,
            )
        };

        if !running {
            self.mark_result_delivered(&session_id, None);
        }

        Ok(json!({
            "session_id": session_id,
            "thread_id": session_id,
            "running": running,
            "title": title,
            "agent_kind": agent_kind_str,
            "model": model,
            "turns_returned": turns_returned,
            "total_turns": total_turns,
            "latest_output": truncate_tail(&latest_output, max_chars),
            "content": combined,
        }))
    }

    async fn action_cancel(&self, arguments: &Value) -> Result<Value, String> {
        let session_id = extract_session_id_arg(arguments);
        let client_req_id = arguments
            .get("client_request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let tid = match (session_id, client_req_id.as_deref()) {
            (Some(sid), req_id) => {
                if !self.bound_cancel_scope_matches(&sid, req_id, None, None) {
                    return Err("取消请求不属于当前规划/验证执行".into());
                }
                sid
            }
            (None, Some(req_id)) => match self.cancel_tracked_request(req_id) {
                Some(tid) => tid,
                None => {
                    return Ok(json!({
                        "status": "cancelled",
                        "summary": "已登记取消请求，将在任务启动前中止。",
                    }));
                }
            },
            (None, None) => {
                return Err("action=cancel 时必须提供 session_id 或 client_request_id".into());
            }
        };

        self.revoke_bound_for_thread(&tid);
        self.in_flight.lock().unwrap().mark_thread_cancelled(&tid);
        self.mark_result_delivered(&tid, None);
        let state = self.app.state::<AppState>();
        let kind = {
            let store = state.store.lock().unwrap();
            store
                .get(&tid)
                .map(|t| t.agent_kind.clone())
                .ok_or_else(|| format!("委派会话不存在：{tid}"))?
        };
        cancel_thread_by_kind(&state, &tid, &kind).await;

        Ok(json!({
            "session_id": tid,
            "thread_id": tid,
            "status": "cancelled",
            "summary": "已请求中断委派任务。",
        }))
    }

    async fn action_close(&self, arguments: &Value) -> Result<Value, String> {
        let session_id = extract_session_id_arg(arguments)
            .ok_or_else(|| "action=close 时必须提供 session_id".to_string())?;

        self.revoke_bound_for_thread(&session_id);
        self.in_flight
            .lock()
            .unwrap()
            .mark_thread_cancelled(&session_id);
        self.mark_result_delivered(&session_id, None);

        let state = self.app.state::<AppState>();
        let kind = {
            let store = state.store.lock().unwrap();
            store.get(&session_id).filter(|t| !t.terminal_thread).map(|t| t.agent_kind.clone())
        };
        if let Some(kind) = kind {
            cancel_thread_by_kind(&state, &session_id, &kind).await;
            match kind {
                AgentKind::Lyra => state.lyra.forget_session_of_thread(&session_id),
                AgentKind::Antigravity => state.antigravity.forget_session_of_thread(&session_id),
                _ => {}
            }
        }
        self.sessions.lock().unwrap().remove(&session_id);
        let removed_sticky = self
            .update(|file| Ok(remove_sticky_for_driven_thread_in_file(file, &session_id)))
            .unwrap_or(0);
        if removed_sticky > 0 {
            self.emit_changed("sticky_session_closed");
        }

        Ok(json!({
            "session_id": session_id,
            "thread_id": session_id,
            "status": "closed",
            "summary": "已关闭委派会话跟踪（Nova 会话记录仍保留供查看）。",
        }))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn prepare_existing_session(
        &self,
        thread_id: &str,
        requested_model: Option<&str>,
        requested_effort: Option<&str>,
        advising: bool,
        cli_config: Option<&crate::threads::TerminalSessionConfig>,
        target_alias: &str,
        target_name: &str,
        commander_thread_id: &str,
        background: bool,
        notify_on_complete: bool,
    ) -> Result<
        (
            String,
            AgentKind,
            String,
            String,
            String,
            u64,
            u64,
            watch::Sender<RunSignal>,
            watch::Receiver<RunSignal>,
            u32,
            String,
            i64,
        ),
        String,
    > {
        let state = self.app.state::<AppState>();
        // A just-registered advisor may not yet be running in the backend. Reject a
        // concurrent call before it can change the first turn's model or effort.
        if advising && self.sessions.lock().unwrap().get(thread_id)
            .is_some_and(|track| track.signal_tx.borrow().running)
        {
            return Err(format!("该目标会话正在执行中（session_id={thread_id}），请用 action=status 等待完成"));
        }
        let (kind, effective_model, last_item_id, currently_running) = {
            let mut store = state.store.lock().unwrap();
            let thread = store
                .get_mut(thread_id)
                .ok_or_else(|| format!("指定的目标会话不存在：{thread_id}"))?;
            if cli_config.is_none() && thread.terminal_thread {
                return Err(
                    "不能通过 nova_delegate 直接驱动终端会话，请省略 session_id 新建 AI 子会话或选择普通对话会话".into(),
                );
            }
            if thread.subagent || thread.employee_thread || thread.experience_thread {
                return Err("不能向只读分身或后台隐藏会话发送委派任务".into());
            }
            if !thread.agent_kind.is_supported() {
                return Err("该会话后端不可用".into());
            }
            let running = crate::is_running(&state, thread);
            if running {
                return Err(format!(
                    "该目标会话当前正在执行中（session_id={thread_id}），请先用该 session_id 调用 action=status 等待完成，或调用 action=cancel 取消"
                ));
            }
            let last_id = thread.items.last().map(Item::id).unwrap_or(0);
            let kind = thread.agent_kind.clone();
            let model = if let Some(cfg) = cli_config {
                let live = state.terminals.has_live_session_for_thread(thread_id);
                if cli::sync_permissions(thread, cfg, live)? {
                    store.save_thread(thread_id);
                    drop(store);
                    let _ = self.app.emit(EV_THREADS, json!({}));
                }
                requested_model.unwrap_or_default().to_owned()
            } else {
                if let Some(m) = requested_model.filter(|s| !s.is_empty()) {
                    if thread.model.as_deref() != Some(m) {
                        thread.model = Some(m.to_string());
                    }
                }
                if advising {
                    if thread.agent_kind == AgentKind::Lyra {
                        thread.mode = Some("plan".into());
                    }
                    thread.reasoning_effort = requested_effort.map(str::to_string);
                } else if let Some(e) = requested_effort.filter(|s| !s.is_empty()) {
                    thread.reasoning_effort = Some(e.to_string());
                }
                let model = thread.model.clone().unwrap_or_default();
                store.save_thread(thread_id);
                model
            };
            (kind, model, last_id, running)
        };

        let mut map = self.sessions.lock().unwrap();
        if currently_running
            || map
                .get(thread_id)
                .is_some_and(|e| e.signal_tx.borrow().running)
        {
            return Err(format!(
                "该目标会话当前正在执行中（session_id={thread_id}），请先用该 session_id 调用 action=status 等待完成，或调用 action=cancel 取消"
            ));
        }

        let now = now_ms();
        let entry = map.entry(thread_id.to_string()).or_insert_with(|| {
            let (tx, _) = watch::channel(RunSignal::default());
            DelegatedSessionTrack {
                agent_kind: kind.clone(),
                model: effective_model.clone(),
                target_alias: target_alias.to_string(),
                target_name: target_name.to_string(),
                commander_thread_id: commander_thread_id.to_string(),
                activity_id: uuid::Uuid::new_v4().to_string(),
                activity_started_at: now,
                last_start_item_id: last_item_id,
                last_started_at: Instant::now(),
                turns: 0,
                generation: 0,
                background,
                notify_on_complete,
                result_delivered: false,
                active_waiters: 0,
                last_role_note: None,
                last_self_planning: false,
                last_image_turn: None,
                bound_advisor: None,
                signal_tx: tx,
            }
        });
        entry.agent_kind = kind.clone();
        entry.model = effective_model.clone();
        entry.target_alias = target_alias.to_string();
        entry.target_name = target_name.to_string();
        if entry.commander_thread_id != commander_thread_id {
            entry.commander_thread_id = commander_thread_id.to_string();
            entry.activity_id = uuid::Uuid::new_v4().to_string();
            entry.turns = 0;
            entry.last_role_note = None;
            entry.last_self_planning = false;
            entry.last_image_turn = None;
        }
        entry.activity_started_at = now;
        entry.last_start_item_id = last_item_id;
        entry.last_started_at = Instant::now();
        entry.turns += 1;
        entry.generation = NEXT_RUN_GENERATION.fetch_add(1, Ordering::Relaxed);
        entry.background = background;
        entry.notify_on_complete = notify_on_complete;
        entry.result_delivered = false;
        entry.bound_advisor = None; // no old receipt can bind a fresh generation
        let gen = entry.generation;
        entry.signal_tx.send_replace(RunSignal {
            generation: gen,
            running: true,
            cancelled: false,
            launch_error: None,
            cli_output: cli_config.map(|_| Arc::from("")),
        });

        Ok((
            thread_id.to_string(),
            kind,
            effective_model,
            target_alias.to_string(),
            target_name.to_string(),
            last_item_id,
            gen,
            entry.signal_tx.clone(),
            entry.signal_tx.subscribe(),
            entry.turns,
            entry.activity_id.clone(),
            entry.activity_started_at,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn wait_for_session_turn(
        &self,
        thread_id: &str,
        kind: &AgentKind,
        start_item_id: u64,
        generation: u64,
        signal_rx: &mut watch::Receiver<RunSignal>,
        wait_deadline: Duration,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> bool {
        let start_wait = Instant::now();
        let mut last_progress_sig: (usize, String) = (0, String::new());
        let mut last_heartbeat = Instant::now();

        loop {
            if cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                if !self.bound_cancel_scope_matches(thread_id, None, Some(generation), None) { return true; }
                self.revoke_bound_for_thread(thread_id);
                self.in_flight
                    .lock()
                    .unwrap()
                    .mark_thread_cancelled(thread_id);
                let state = self.app.state::<AppState>();
                cancel_thread_by_kind(&state, thread_id, kind).await;
                return true;
            }

            let sig = signal_rx.borrow_and_update().clone();
            if sig.generation >= generation && !sig.running {
                return false;
            }

            let remaining = wait_deadline.saturating_sub(start_wait.elapsed());
            if remaining.is_zero() {
                return false;
            }

            let tick = if cancelled.is_some() {
                remaining.min(CANCEL_POLL_INTERVAL)
            } else if progress_tx.is_some() {
                remaining.min(PROGRESS_POLL_INTERVAL)
            } else {
                remaining
            };

            tokio::select! {
                changed = signal_rx.changed() => {
                    if changed.is_err() {
                        return false;
                    }
                }
                _ = tokio::time::sleep(tick) => {
                    if let Some(tx) = &progress_tx {
                        let (steps, latest) = current_step_progress(&self.app, thread_id, start_item_id);
                        let next_sig = (steps, latest.clone());
                        if next_sig != last_progress_sig && steps > 0 {
                            last_progress_sig = next_sig;
                            last_heartbeat = Instant::now();
                            let msg = if latest.is_empty() {
                                format!("委派会话已完成 {steps} 步操作…")
                            } else {
                                format!("[{steps}步] {latest}")
                            };
                            let _ = tx.send(msg);
                        } else if last_heartbeat.elapsed() >= PROGRESS_HEARTBEAT_INTERVAL {
                            last_heartbeat = Instant::now();
                            let _ = tx.send(format!("委派会话正在执行（已执行 {steps} 步）…"));
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_session_report(
        &self,
        thread_id: &str,
        worker_alias: &str,
        kind: &AgentKind,
        model: &str,
        turns: u32,
        start_item_id: u64,
        started_ms: i64,
        sig_running: bool,
        sig_cancelled: bool,
        sig_launch_error: Option<String>,
        cli_output: Option<&str>,
        background: bool,
        notify_on_complete: bool,
    ) -> Value {
        let state = self.app.state::<AppState>();
        let running = sig_running
            || (cli_output.is_none() && match kind {
                AgentKind::Lyra => state.lyra.is_running(thread_id),
                _ => false,
            });
        let inspected = inspect_thread_turn(&self.app, thread_id, start_item_id, cli_output);
        let elapsed_ms = now_ms().saturating_sub(started_ms).max(0);

        let (status, summary, error_opt) = if let Some(err) = sig_launch_error {
            ("failed", err.clone(), Some(err))
        } else if sig_cancelled {
            (
                "cancelled",
                if inspected.output.is_empty() {
                    "委派任务已被取消。".to_string()
                } else {
                    truncate_tail(&inspected.output, MAX_SUMMARY_CHARS)
                },
                None,
            )
        } else if running {
            let s = if !inspected.output.is_empty() {
                format!(
                    "后台执行中（已执行 {} 步，尚未完成）。阶段性输出：{}",
                    inspected.tool_steps,
                    truncate_tail(&inspected.output, MAX_SUMMARY_CHARS)
                )
            } else if notify_on_complete {
                format!(
                    "后台执行中（已执行 {} 步）：任务已转入后台运行，完成后将自动回调通知当前会话；也可随时用 session_id 调用 action=status 查询。",
                    inspected.tool_steps
                )
            } else {
                format!(
                    "后台执行中（已执行 {} 步，尚未完成），请用同一 session_id 调用 nova_delegate(action=\"status\", session_id=\"{thread_id}\", wait_sec=60) 继续等待。",
                    inspected.tool_steps
                )
            };
            ("running", s, None)
        } else if inspected.stop_reason.as_deref() == Some("cancelled") {
            (
                "cancelled",
                if inspected.output.is_empty() {
                    "委派任务已被取消。".to_string()
                } else {
                    truncate_tail(&inspected.output, MAX_SUMMARY_CHARS)
                },
                None,
            )
        } else if inspected.stop_reason.as_deref() == Some("error") || inspected.error.is_some() {
            let err = inspected
                .error
                .clone()
                .or_else(|| {
                    (!inspected.output.is_empty())
                        .then(|| truncate_tail(&inspected.output, MAX_SUMMARY_CHARS))
                })
                .unwrap_or_else(|| "委派会话执行失败".into());
            ("failed", err.clone(), Some(err))
        } else {
            let s = if inspected.output.is_empty() {
                "委派任务已结束（未返回额外文本）。".to_string()
            } else {
                truncate_tail(&inspected.output, MAX_SUMMARY_CHARS)
            };
            ("completed", s, None)
        };

        let output = if inspected.output.chars().count() > MAX_RETURNED_OUTPUT_CHARS {
            let clipped = truncate_tail(&inspected.output, MAX_RETURNED_OUTPUT_CHARS);
            format!(
                "{clipped}\n\n[输出过长已截断，可调用 nova_delegate(action=\"read\", session_id=\"{thread_id}\") 查看更多]"
            )
        } else {
            inspected.output
        };

        let mut payload = json!({
            "status": status,
            "session_id": thread_id,
            "thread_id": thread_id,
            "worker": worker_alias,
            "agent_kind": if cli_output.is_some() { "terminal_cli" } else { kind.as_str() },
            "model": model,
            "turns": turns,
            "background": background,
            "notify_on_complete": notify_on_complete,
            "elapsed_ms": elapsed_ms,
            "tool_steps": inspected.tool_steps,
            "recent_steps": inspected.recent_steps,
            "summary": summary,
            "output": output,
        });
        if status == "running" {
            payload["next_action"] =
                json!(format_running_next_action(thread_id, notify_on_complete));
        }
        if let Some(err) = error_opt {
            payload["error"] = json!(err);
        }
        payload
    }
}

struct BackgroundCallbackPayload {
    commander_pty: Option<String>,
    target_name: String,
    target_alias: String,
    status: DelegationStatus,
    turns: u32,
    output: String,
    error: Option<String>,
    started_config_revision: u64,
}

/// Waits for the commander session to become idle while this generation is pending, atomically
/// claims `result_delivered = true` (skipping if already read via `status`/`read`), and delivers
/// the `[后台委派已完成]` notification cleanly to either a live CLI PTY or a normal AI thread.
async fn deliver_background_completion_callback(
    rt: Arc<OrchestratorRuntime>,
    app: AppHandle,
    commander_thread_id: String,
    driven_thread_id: String,
    generation: u64,
    payload: BackgroundCallbackPayload,
) {
    // Give any active synchronous `action_run` / `action_status` waiter a brief window to read
    // the terminal status and mark `result_delivered = true`, preventing duplicate callbacks.
    let settle_start = Instant::now();
    while rt.has_active_waiters(&driven_thread_id, generation)
        && settle_start.elapsed() < CALLBACK_WAITER_SETTLE_TIMEOUT
    {
        tokio::time::sleep(CALLBACK_WAITER_SETTLE_POLL).await;
    }

    enum DeliveryTarget {
        LiveTerminal(String, Arc<crate::workspace_terminal::Session>),
        AiThread,
    }

    enum CommanderKind {
        Missing,
        Unsupported,
        Terminal,
        Ai { ready: bool },
    }

    let cmd_lock = rt.commander_callback_lock(&commander_thread_id);
    let start = Instant::now();
    loop {
        if !rt.can_still_notify(&driven_thread_id, generation) {
            return;
        }
        // A busy commander or a reclaimed CLI tab can take minutes to become ready again.
        let retry_interval = if start.elapsed() < Duration::from_secs(120) {
            CALLBACK_POLL_INTERVAL
        } else {
            CALLBACK_SLOW_POLL_INTERVAL
        };
        let cmd_guard = cmd_lock.lock().await;

        if !rt.can_still_notify(&driven_thread_id, generation) {
            return;
        }

        let state = app.state::<AppState>();
        let commander_kind = {
            let store = state.store.lock().unwrap();
            match store.get(&commander_thread_id) {
                None => CommanderKind::Missing,
                Some(commander) if commander.terminal_thread => CommanderKind::Terminal,
                Some(commander) if commander.subagent || !commander.agent_kind.is_supported() => {
                    CommanderKind::Unsupported
                }
                Some(commander) => CommanderKind::Ai {
                    ready: !crate::is_running(&state, commander),
                },
            }
        };
        let probe = match commander_kind {
            CommanderKind::Missing => {
                eprintln!(
                    "[orchestrator] 后台委派回调跳过：指挥会话已不存在 ({commander_thread_id})"
                );
                return;
            }
            CommanderKind::Unsupported => {
                eprintln!(
                    "[orchestrator] 后台委派回调跳过：指挥会话不支持接收消息 ({commander_thread_id})"
                );
                return;
            }
            CommanderKind::Terminal => {
                state.terminals.idle_callback_pty(&commander_thread_id, payload.commander_pty.as_deref())
                    .map(|(id, session)| DeliveryTarget::LiveTerminal(id, session))
            }
            CommanderKind::Ai { ready } => ready.then_some(DeliveryTarget::AiThread),
        };

        let Some(target) = probe else {
            drop(cmd_guard);
            tokio::time::sleep(retry_interval).await;
            continue;
        };

        let live_config = rt.get_session_config(&commander_thread_id);
        let active_threads = if live_config.as_ref().is_some_and(|c| c.enabled) {
            rt.active_sticky_threads_for(&commander_thread_id)
        } else {
            HashMap::new()
        };
        let config_update_notice = build_callback_config_update_notice(
            payload.started_config_revision,
            live_config.as_ref(),
            &active_threads,
        );
        let message = format_background_completion_callback(
            &payload.target_name,
            &payload.target_alias,
            &driven_thread_id,
            payload.status,
            payload.turns,
            &payload.output,
            payload.error.as_deref(),
            config_update_notice.as_deref(),
        );

        match target {
            DeliveryTarget::LiveTerminal(pty_id, session) => {
                match crate::remote::remote_terminal_ask::write_callback_to_pty(
                    &state.terminals,
                    &commander_thread_id,
                    &pty_id,
                    &session,
                    &message,
                    &[],
                    || rt.claim_callback_delivery(&driven_thread_id, generation),
                ).await {
                    Ok(false) => {
                        drop(cmd_guard);
                        tokio::time::sleep(retry_interval).await;
                        continue;
                    }
                    Ok(true) => {
                        // Hold `cmd_guard` briefly until the PTY transitions off `Idle` so a second
                        // queued callback waits for this turn instead of writing concurrently.
                        let handoff_start = Instant::now();
                        while handoff_start.elapsed() < CALLBACK_POST_DELIVERY_SETTLE_TIMEOUT {
                            if !state.terminals.pty_is_idle(&pty_id) {
                                break;
                            }
                            tokio::time::sleep(CALLBACK_POST_DELIVERY_POLL).await;
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[orchestrator] 后台委派回调写入 CLI 终端失败 ({commander_thread_id}): {err}"
                        );
                    }
                }
                return;
            }
            DeliveryTarget::AiThread => {
                if !rt.claim_callback_delivery(&driven_thread_id, generation) {
                    return;
                }
                match crate::dispatch_advisor_host_callback(&app,commander_thread_id.clone(),message.clone()) {
                    Ok(()) => {
                        // Hold `cmd_guard` briefly until the AI runtime registers the new run
                        // so a second queued callback waits for this turn to finish cleanly.
                        let handoff_start = Instant::now();
                        while handoff_start.elapsed() < CALLBACK_POST_DELIVERY_SETTLE_TIMEOUT {
                            let is_busy = {
                                let state = app.state::<AppState>();
                                let store = state.store.lock().unwrap();
                                store
                                    .get(&commander_thread_id)
                                    .is_none_or(|t| crate::is_running(&state, t))
                            };
                            if is_busy {
                                break;
                            }
                            tokio::time::sleep(CALLBACK_POST_DELIVERY_POLL).await;
                        }
                        return;
                    }
                    Err(err) if is_retryable_callback_busy_error(&err) => {
                        rt.release_callback_delivery(&driven_thread_id, generation);
                        drop(cmd_guard);
                        tokio::time::sleep(retry_interval).await;
                        continue;
                    }
                    Err(err) => {
                        eprintln!(
                            "[orchestrator] 后台委派回调投递 AI 会话失败 ({commander_thread_id}): {err}"
                        );
                        return;
                    }
                }
            }
        }
    }
}

pub fn runtime(app: &AppHandle) -> Result<Arc<OrchestratorRuntime>, String> {
    static INIT: Mutex<()> = Mutex::new(());
    let _init = INIT.lock().map_err(|e| e.to_string())?;
    if let Some(rt) = app.try_state::<Arc<OrchestratorRuntime>>() {
        return Ok(rt.inner().clone());
    }

    let _ = GLOBAL_APP.set(app.clone());

    let path = app.state::<AppState>().config_dir.join(FILE_NAME);
    let mut file = load_file(&path)?;
    let recovered = recover_stale_activities(&mut file, now_ms());
    if !recovered.is_empty() {
        save_file(&path, &file)?;
    }
    sync_lyra_session_configs_all(&file.sessions);

    let rt = Arc::new(OrchestratorRuntime {
        app: app.clone(),
        path,
        data: Mutex::new(file),
        sessions: Mutex::new(HashMap::new()),
        advisor_launch: AsyncMutex::new(()),
        advisor_epochs: Mutex::new(HashMap::new()),
        in_flight: Mutex::new(InFlightDelegateTracker::default()),
        acp_briefs: AcpBriefTracker::default(),
        commander_callback_locks: Mutex::new(HashMap::new()),
    });
    app.manage(rt.clone());
    Ok(rt)
}

pub fn start(app: &AppHandle) {
    if let Err(error) = runtime(app) {
        eprintln!("[orchestrator] 启动会话指挥运行时失败：{error}");
    }
}

/// For `AgentKind::Antigravity` ACP chat threads: if `thread_id` needs an initial commander brief,
/// a config-revision update brief, or a one-shot revocation notice after disable/clear, records
/// the new revision and returns `(prev_revision, applied_revision, prefix)` so callers can CAS-roll back on failure.
pub fn acp_prompt_prefix_if_needed(
    app: &AppHandle,
    thread_id: &str,
) -> Option<(Option<u64>, Option<u64>, String)> {
    let rt = app.try_state::<Arc<OrchestratorRuntime>>()?;
    let config = rt.get_session_config(thread_id);
    let active_threads = if config.as_ref().is_some_and(|c| c.enabled) {
        rt.active_sticky_threads_for(thread_id)
    } else {
        HashMap::new()
    };
    rt.acp_briefs
        .prefix_if_needed(thread_id, config.as_ref(), &active_threads)
}

/// Atomically restores `prev_rev` when an ACP turn fails, errors, or is cancelled,
/// ONLY if the tracked revision still matches `expected_applied_rev` (CAS preemption guard).
pub fn acp_rollback_brief(
    app: &AppHandle,
    thread_id: &str,
    expected_applied_rev: Option<u64>,
    prev_rev: Option<u64>,
) {
    if let Some(rt) = app.try_state::<Arc<OrchestratorRuntime>>() {
        rt.acp_briefs
            .rollback(thread_id, expected_applied_rev, prev_rev);
    }
}

/// Clears tracked ACP brief state whenever a brand-new ACP session is created so the new
/// session immediately receives the current commander brief on its first turn.
pub fn acp_clear_brief(app: &AppHandle, thread_id: &str) {
    if let Some(rt) = app.try_state::<Arc<OrchestratorRuntime>>() {
        rt.acp_briefs.clear_thread(thread_id);
    }
}

fn is_planning_stage_text(name: &str, note: &str) -> bool {
    let combined = format!("{name} {note}");
    let lower = combined.to_ascii_lowercase();
    combined.contains("规划")
        || combined.contains("方案")
        || combined.contains("设计")
        || lower.contains("plan")
}

pub(crate) fn has_self_planning_stage(config: &SessionDelegateConfig) -> bool {
    config.stages.iter().any(|s| {
        s.owner == DelegateStageOwner::SelfSession && is_planning_stage_text(&s.name, &s.note)
    })
}

pub(crate) fn effective_target_role_note(target: &DelegateTarget, self_planning: bool) -> String {
    // Saved advisor presets may contain the built-in wording from an older release.
    if let Some(role) = target.advisor_role {
        return role.instructions().into();
    }
    let trimmed = target.role_note.trim();
    if self_planning && trimmed.contains("自主规划") {
        SELF_PLANNING_TARGET_OVERRIDE_NOTE.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn build_target_role_prompt_block(
    target_name: &str,
    is_first_turn: bool,
    prev_role_note: Option<&str>,
    prev_self_planning: bool,
    current_role_note: Option<&str>,
    current_self_planning: bool,
) -> Option<String> {
    let normalized_curr = current_role_note.map(str::trim).filter(|s| !s.is_empty());
    let has_no_replan_guard = |s: &str| {
        s.contains("不要自行重新规划")
            || s.contains("不要擅自重新规划")
            || s.contains("不要擅自另起炉灶")
    };
    if is_first_turn {
        let mut lines = Vec::new();
        if let Some(role) = normalized_curr {
            lines.push(role.to_string());
        }
        if current_self_planning && !lines.iter().any(|l| has_no_replan_guard(l)) {
            lines.push(SELF_PLANNING_TARGET_OVERRIDE_NOTE.to_string());
        }
        if lines.is_empty() {
            None
        } else {
            Some(format!("[角色说明 · {target_name}]\n{}", lines.join("\n")))
        }
    } else {
        let normalized_prev = prev_role_note.map(str::trim).filter(|s| !s.is_empty());
        let role_changed = normalized_curr != normalized_prev;
        let switched_to_self_planning = !prev_self_planning && current_self_planning;
        if !role_changed && !switched_to_self_planning {
            return None;
        }
        let mut lines = Vec::new();
        if let Some(role) = normalized_curr {
            lines.push(role.to_string());
        }
        if current_self_planning && !lines.iter().any(|l| has_no_replan_guard(l)) {
            lines.push(
                "最新分工已改为由主模型负责规划方案；请立即停止自主规划，严格按主模型给出的方案与步骤执行。"
                    .to_string(),
            );
        } else if lines.is_empty() && role_changed {
            lines.push("协作分工已更新，请严格按主模型下方给出的最新指令执行。".to_string());
        }
        if lines.is_empty() {
            None
        } else {
            Some(format!(
                "[协作分工已更新 · {target_name}]\n{}",
                lines.join("\n")
            ))
        }
    }
}

pub(crate) fn stage_owner_label(owner: DelegateStageOwner) -> &'static str {
    match owner {
        DelegateStageOwner::SelfSession => "主模型（当前会话）亲自负责，严禁委派给目标",
        DelegateStageOwner::Target => "交给目标协作者执行",
    }
}

pub(crate) fn build_stage_enforcement_rule(config: &SessionDelegateConfig) -> Option<String> {
    if config.uses_advisors() {
        return Some(config.advisor_rule());
    }
    if !config
        .stages
        .iter()
        .any(|s| s.owner == DelegateStageOwner::SelfSession)
    {
        return None;
    }

    let leading_self: Vec<String> = config
        .stages
        .iter()
        .enumerate()
        .take_while(|(_, s)| s.owner == DelegateStageOwner::SelfSession)
        .map(|(idx, s)| format!("第 {} 阶段「{}」", idx + 1, s.name))
        .collect();

    let constraint = if !leading_self.is_empty() {
        format!(
            "硬性分工约束：标注 [主模型/当前会话亲自负责] 的阶段（如 {}）必须先由你自己亲自调研、分析与规划并产出完整明确的结果/方案，再将你的方案与执行指令通过 nova_delegate 交给目标模型执行后续阶段；严禁跳过你自己负责的阶段、严禁把原始需求直接甩给目标模型去规划或代做！",
            leading_self.join("、")
        )
    } else {
        let self_stages: Vec<String> = config
            .stages
            .iter()
            .enumerate()
            .filter(|(_, s)| s.owner == DelegateStageOwner::SelfSession)
            .map(|(idx, s)| format!("第 {} 阶段「{}」", idx + 1, s.name))
            .collect();
        format!(
            "硬性分工约束：标注 [主模型/当前会话亲自负责] 的阶段（{}）必须先由你自己亲自调研、分析与规划并产出完整明确的结果/方案，再将你的方案与执行指令通过 nova_delegate 交给目标模型执行后续阶段；严禁跳过你自己负责的阶段、严禁把原始需求直接甩给目标模型去规划或代做！",
            self_stages.join("、")
        )
    };
    Some(format!(
        "{constraint}\n若目标角色说明与上述阶段分工存在冲突，一律以阶段分工为准。"
    ))
}

pub(crate) fn build_compact_stage_reminder(config: &SessionDelegateConfig) -> Option<String> {
    if !config.enabled
        || !config
            .stages
            .iter()
            .any(|s| s.owner == DelegateStageOwner::SelfSession)
    {
        return None;
    }
    let primary_alias = config
        .targets
        .first()
        .map(|t| t.alias.as_str())
        .unwrap_or("目标");
    let summary = config
        .stages
        .iter()
        .enumerate()
        .map(|(idx, s)| match s.owner {
            DelegateStageOwner::SelfSession => {
                format!("{}.[主模型亲自负责]{}", idx + 1, s.name)
            }
            DelegateStageOwner::Target => {
                let who = if s.target_alias.trim().is_empty() {
                    primary_alias
                } else {
                    s.target_alias.trim()
                };
                format!("{}.[驱动{}执行]{}", idx + 1, who, s.name)
            }
        })
        .collect::<Vec<_>>()
        .join(" → ");
    Some(format!(
        "当前分工（第 {} 版）：{summary}。标注[主模型亲自负责]的阶段必须由当前会话亲自完成，严禁委派给目标。",
        config.revision
    ))
}

fn format_target_json(
    target: &DelegateTarget,
    active_sticky: &HashMap<String, String>,
    self_planning: bool,
) -> Value {
    let bound_tid = match target.mode {
        DelegateTargetMode::ExistingThread => {
            (!target.target_thread_id.is_empty()).then(|| target.target_thread_id.clone())
        }
        DelegateTargetMode::Model => active_sticky.get(&target.session_key()).cloned(),
    };
    json!({
        "id": target.id,
        "alias": target.alias,
        "advisor_role": target.advisor_role,
        "name": target.name,
        "mode": target.mode,
        "runner": target.runner.as_str(),
        "model": target.model,
        "reasoning_effort": target.reasoning_effort,
        "target_thread_id": target.target_thread_id,
        "role_note": effective_target_role_note(target, self_planning),
        "reuse_session": target.reuse_session,
        "session_id": bound_tid,
        "thread_id": bound_tid,
    })
}

pub(crate) fn format_get_config_payload(
    commander_thread_id: Option<&str>,
    session_config: Option<&SessionDelegateConfig>,
    active_sticky: &HashMap<String, String>,
) -> Value {
    let Some(cfg) = session_config else {
        let is_nova_thread = commander_thread_id
            .map(str::trim)
            .is_some_and(|tid| !tid.is_empty());
        if is_nova_thread {
            return json!({
                "commander_thread_id": commander_thread_id,
                "enabled": false,
                "allowed": false,
                "message": DELEGATE_GET_CONFIG_DISABLED_MESSAGE,
                "targets": [],
                "stages": [],
                "stage_enforcement_rule": DELEGATE_GET_CONFIG_DISABLED_MESSAGE,
            });
        }
        return json!({
            "commander_thread_id": commander_thread_id,
            "enabled": false,
            "allowed": true,
            "targets": [],
            "stages": [],
            "stage_enforcement_rule": "当前会话未启用跨会话指挥配置。",
        });
    };
    let self_planning = has_self_planning_stage(cfg);
    let targets: Vec<Value> = cfg
        .targets
        .iter()
        .map(|t| format_target_json(t, active_sticky, self_planning))
        .collect();
    let stages: Vec<Value> = cfg
        .stages
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "owner": s.owner,
                "owner_label": stage_owner_label(s.owner),
                "target_alias": s.target_alias,
                "note": s.note,
            })
        })
        .collect();
    let stage_enforcement_rule = if !cfg.enabled {
        DELEGATE_GET_CONFIG_DISABLED_MESSAGE.to_string()
    } else {
        build_stage_enforcement_rule(cfg).unwrap_or_else(|| {
            if cfg.stages.is_empty() {
                "当前未配置固定阶段分工，可按任务需要灵活调用 nova_delegate 并验收结果。".to_string()
            } else {
                "请严格按各阶段归属协作执行，结果须由当前会话检查验收。若目标角色说明与阶段分工存在冲突，一律以阶段分工为准。".to_string()
            }
        })
    };
    let mut payload = json!({
        "commander_thread_id": cfg.thread_id,
        "enabled": cfg.enabled,
        "allowed": cfg.enabled,
        "revision": cfg.revision,
        "updated_at": cfg.updated_at,
        "targets": targets,
        "stages": stages,
        "stage_enforcement_rule": stage_enforcement_rule,
    });
    if cfg.enabled {
        payload["brief"] = json!(build_commander_brief(cfg, active_sticky, cfg.revision > 1));
    } else {
        payload["message"] = json!(DELEGATE_GET_CONFIG_DISABLED_MESSAGE);
    }
    payload
}

pub(crate) fn build_brief_payload_for_config(
    config: Option<&SessionDelegateConfig>,
    active_threads: &HashMap<String, String>,
    last_sent_revision: Option<u64>,
) -> Option<DelegateBriefPayload> {
    match config {
        Some(cfg) if cfg.enabled => {
            if last_sent_revision == Some(cfg.revision) {
                return None;
            }
            let is_update = last_sent_revision.is_some() || cfg.revision > 1;
            let mut brief = build_commander_brief(cfg, active_threads, is_update);
            // Terminal and ACP commanders do not receive Lyra's stable system prompt.
            if last_sent_revision.is_none() {
                brief.push('\n');
                brief.push_str(crate::lyra::prompt::SIMPLE_CODE_RULES);
            }
            Some(DelegateBriefPayload {
                revision: cfg.revision,
                enabled: true,
                brief,
            })
        }
        _ => {
            if last_sent_revision.is_some_and(|rev| rev > 0) {
                Some(DelegateBriefPayload {
                    revision: 0,
                    enabled: false,
                    brief: DELEGATE_REVOCATION_NOTICE.to_string(),
                })
            } else {
                None
            }
        }
    }
}

/// Builds a concise, unambiguous Chinese commander brief that puts mandatory stage ownership
/// FIRST (with hard guardrails forbidding delegation of `SelfSession` stages), sanitizes any
/// conflicting `"自主规划"` target role notes when the main model owns planning, lists targets
/// with session-continuation rules, and concludes with `nova_delegate` usage.
pub fn build_commander_brief(
    config: &SessionDelegateConfig,
    active_threads: &HashMap<String, String>,
    is_update: bool,
) -> String {
    let mut lines = Vec::with_capacity(10 + config.targets.len() + config.stages.len());

    if is_update {
        lines.push(format!(
            "[会话内指挥配置已更新 · 第 {} 版] 请立即以本条最新分工为准，完全覆盖此前对话中所有旧的阶段约定与协作方式。",
            config.revision
        ));
    }

    if config.uses_advisors() {
        lines.push(format!("[会话内指挥协作者] {}", config.advisor_rule()));
        for target in &config.targets {
            let bound = active_threads.get(&target.session_key())
                .map(|id| format!("，已绑定 {id}")).unwrap_or_default();
            lines.push(format!("- {}（{}{}）：`nova_delegate(action=\"run\", worker=\"{}\", prompt=\"本轮任务和必要证据\")`",
                target.name, target.display_model(), bound, target.alias));
        }
        lines.push("每轮只按 worker 调用，不传 model、session_id 或 new_session。同一模型自动续聊同一会话，切换角色时保留上下文。返回 running 时用 action=status 和返回的 session_id 等待完成，勿重复发起。".into());
        return lines.join("\n");
    }

    if config.stages.is_empty() {
        lines.push(
            "[会话内指挥协作者] 当前会话已开启跨会话指挥：你可调用 `nova_delegate` 驱动其他 Nova 会话执行子任务，拿到结果后由你验收并决定下一步。"
                .to_string(),
        );
    } else {
        lines.push(
            "[会话内指挥协作者] 当前会话已开启跨会话指挥：请严格遵守下方阶段分工，仅在归属目标的阶段调用 `nova_delegate` 驱动目标 Nova 会话，拿到结果后由你验收并决定下一步。"
                .to_string(),
        );
    }

    let self_planning = has_self_planning_stage(config);

    // 1. Put mandatory stage ownership FIRST (before target list and tool examples).
    if !config.stages.is_empty() {
        let primary_alias = config
            .targets
            .first()
            .map(|t| t.alias.as_str())
            .unwrap_or("目标");
        lines.push("【强制阶段分工】（请严格按归属与顺序执行）：".to_string());
        for (idx, s) in config.stages.iter().enumerate() {
            let owner_tag = match s.owner {
                DelegateStageOwner::SelfSession => {
                    "[主模型/当前会话亲自负责 — 严禁委派给目标]".to_string()
                }
                DelegateStageOwner::Target => {
                    let who = if s.target_alias.trim().is_empty() {
                        primary_alias
                    } else {
                        s.target_alias.trim()
                    };
                    format!("[驱动 {who} 执行]")
                }
            };
            if s.note.trim().is_empty() {
                lines.push(format!("{}. {owner_tag} {}", idx + 1, s.name));
            } else {
                lines.push(format!(
                    "{}. {owner_tag} {} — {}",
                    idx + 1,
                    s.name,
                    truncate_preview(&s.note, 100)
                ));
            }
        }
        if let Some(rule) = build_stage_enforcement_rule(config) {
            lines.push(rule);
        } else {
            lines.push("若目标角色说明与上述阶段分工存在冲突，一律以阶段分工为准。".to_string());
        }
    }

    // 2. Configured targets (sanitizing conflicting `"自主规划"` notes when main model plans).
    if config.targets.is_empty() {
        lines.push(
            "可指挥目标：未预设固定目标（可先调 `nova_delegate(action=\"list_models\")` 或 `list_sessions` 选择模型或已有会话；同一目标多次调用默认续聊原会话，仅需全新会话时传 `new_session=true`）。"
                .to_string(),
        );
    } else {
        lines.push("可指挥目标：".to_string());
        for t in &config.targets {
            let effective_role = effective_target_role_note(t, self_planning);
            let role_suffix = if effective_role.is_empty() {
                String::new()
            } else {
                format!(" — {}", truncate_preview(&effective_role, 100))
            };
            let line = match t.mode {
                DelegateTargetMode::ExistingThread => {
                    format!(
                        "- `{}`（{}）：已有会话 `{}`｜续聊原会话（多次调用持续在此原会话接着聊，不要重复开新会话）{}",
                        t.alias, t.name, t.target_thread_id, role_suffix
                    )
                }
                DelegateTargetMode::Model => {
                    let model_desc = if t.model.is_empty() {
                        "默认模型".to_string()
                    } else if t.reasoning_effort.is_empty() {
                        t.model.clone()
                    } else {
                        format!("{} ({})", t.model, t.reasoning_effort)
                    };
                    let continuation = if t.reuse_session {
                        match active_threads.get(&t.alias.to_ascii_lowercase()) {
                            Some(sid) => format!(
                                "续聊原会话（已绑定 `{sid}`，多次调用自动在原会话接着聊，不要重复开新会话）"
                            ),
                            None => "续聊原会话（多次调用自动在原会话接着聊，不要重复开新会话）"
                                .to_string(),
                        }
                    } else {
                        "每次新建会话（每次委派独立开一个新子会话）".to_string()
                    };
                    format!(
                        "- `{}`（{}）：模型 `{}`（{}）｜{}{}",
                        t.alias,
                        t.name,
                        model_desc,
                        t.runner.as_str(),
                        continuation,
                        role_suffix
                    )
                }
            };
            lines.push(line);
        }
    }

    // 3. Tool call usage & background callback guidance.
    if let Some(first) = config.targets.first() {
        let cont_hint = if first.mode == DelegateTargetMode::ExistingThread || first.reuse_session {
            "多次调用默认自动续聊原会话保留上下文（仅明确需要全新空白会话时才传 `new_session=true`）"
        } else {
            "该目标默认每次新建子会话（如需针对某次结果追问，可显式传其 `session_id`）"
        };
        lines.push(format!(
            "使用方式：完成你自己负责的阶段后，再调用 `nova_delegate(action=\"run\", worker=\"{}\", prompt=\"清晰方案/任务与验收标准\")`（省略 `worker` 默认驱动 `{}`）；{cont_hint}；检查返回的 `output` 后由你决策下一步；也支持 `get_config` / `list_sessions` / `list_models` / `status` / `read`。",
            first.alias, first.alias
        ));
    } else {
        lines.push(
            "使用方式：完成你自己负责的阶段后，再调用 `nova_delegate(action=\"run\", model=\"...\", prompt=\"清晰方案/任务与验收标准\")` 或指定 `session_id` 驱动目标会话；同一目标默认续聊原会话（仅明确需要全新空白会话时传 `new_session=true`）；检查返回的 `output` 后由你决策下一步；也支持 `get_config` / `list_sessions` / `list_models` / `status` / `read`。"
                .to_string(),
        );
    }
    lines.push(
        "长耗时任务与后台回调：默认 `wait_sec=60`（MCP 上限 120s，安全低于客户端 180s 超时）；若返回 `status=\"running\"` 表示任务正在后台安全执行（不会被取消），请用返回的 `session_id` 调用 `nova_delegate(action=\"status\", session_id=\"...\", wait_sec=60)` 继续等待（切勿重跑）；耗时较长的任务推荐直接传 `background=true`，会立即返回 `session_id` 并在后台完成后自动向当前会话推送完成回调通知。"
            .to_string(),
    );

    lines.join("\n")
}

// ============================================================================
// Inspection, Model Resolution & Text Helpers
// ============================================================================

struct ThreadTurnInspection {
    output: String,
    error: Option<String>,
    stop_reason: Option<String>,
    tool_steps: usize,
    recent_steps: Vec<Value>,
}

fn inspect_thread_turn(
    app: &AppHandle,
    thread_id: &str,
    start_item_id: u64,
    cli_output: Option<&str>,
) -> ThreadTurnInspection {
    if let Some(text) = cli_output {
        return ThreadTurnInspection {
            output: text.to_owned(), error: None, stop_reason: None, tool_steps: 0, recent_steps: Vec::new(),
        };
    }
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    let Some(thread) = store.get(thread_id) else {
        return ThreadTurnInspection {
            output: String::new(),
            error: Some(format!("会话已不存在：{thread_id}")),
            stop_reason: Some("error".into()),
            tool_steps: 0,
            recent_steps: Vec::new(),
        };
    };

    let mut assistant_parts: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut turn_stop: Option<String> = None;
    let mut all_steps: Vec<Value> = Vec::new();

    for item in thread.items.iter().filter(|i| i.id() > start_item_id) {
        match item {
            Item::Assistant { text, .. } if !text.trim().is_empty() => {
                assistant_parts.push(text.trim().to_string());
            }
            Item::System { text, level, .. } if level == "error" && !text.trim().is_empty() => {
                last_error = Some(text.trim().to_string());
            }
            Item::Tool { call, .. } => {
                all_steps.push(json!({
                    "tool": call.title,
                    "status": call.status,
                }));
            }
            Item::Turn { stop_reason, .. } => {
                turn_stop = Some(stop_reason.clone());
            }
            _ => {}
        }
    }

    let tool_steps = all_steps.len();
    let keep_from = all_steps.len().saturating_sub(6);
    let recent_steps = all_steps.split_off(keep_from);
    let output = assistant_parts.join("\n\n");

    ThreadTurnInspection {
        output,
        error: last_error,
        stop_reason: turn_stop,
        tool_steps,
        recent_steps,
    }
}

fn current_step_progress(app: &AppHandle, thread_id: &str, start_item_id: u64) -> (usize, String) {
    let state = app.state::<AppState>();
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

async fn cancel_thread_by_kind(state: &AppState, thread_id: &str, kind: &AgentKind) {
    // The CLI driver observes the in-flight cancellation and interrupts its own PTY.
    if state.store.lock().unwrap().get(thread_id).is_some_and(|t| t.terminal_thread) {
        return;
    }
    match kind {
        AgentKind::Lyra => state.lyra.cancel(thread_id).await,
        _ => {}
    }
}

fn extract_session_id_arg(arguments: &Value) -> Option<String> {
    arguments
        .get("session_id")
        .or_else(|| arguments.get("thread_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn runner_to_agent_kind(runner: DelegateRunnerKind) -> AgentKind {
    match runner {
        // Like create_terminal_thread, use Lyra as the storage kind for terminal
        // threads. Only cli::run drives their PTY, never the Lyra backend.
        DelegateRunnerKind::Lyra | DelegateRunnerKind::CodexCli
        | DelegateRunnerKind::AntigravityCli | DelegateRunnerKind::DevinCli => AgentKind::Lyra,
        DelegateRunnerKind::AntigravityAcp => AgentKind::Antigravity,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub value: String,
    pub name: String,
}

pub(crate) fn collect_model_choices(state: &AppState, kind: AgentKind) -> Vec<ModelChoice> {
    let raw = match kind {
        AgentKind::Lyra => state
            .lyra
            .get_model_options()
            .or_else(|| crate::model_cache::load(&state.config_dir, "lyra")),
        AgentKind::Antigravity => state
            .antigravity
            .get_model_options()
            .or_else(|| crate::model_cache::load(&state.config_dir, "antigravity")),
        _ => None,
    };
    raw.as_ref()
        .map(extract_model_choices_from_options)
        .unwrap_or_default()
}

pub fn extract_model_choices_from_options(options_val: &Value) -> Vec<ModelChoice> {
    let mut out = Vec::new();
    let Some(configs) = options_val.get("configOptions").and_then(Value::as_array) else {
        return out;
    };
    for cfg in configs {
        if cfg.get("id").and_then(Value::as_str) != Some("model") {
            continue;
        }
        if let Some(opts) = cfg.get("options").and_then(Value::as_array) {
            for opt in opts {
                let Some(value) = opt.get("value").and_then(Value::as_str) else {
                    continue;
                };
                if value.trim().is_empty() {
                    continue;
                }
                let name = opt
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(value)
                    .to_string();
                out.push(ModelChoice {
                    value: value.to_string(),
                    name,
                });
            }
        }
    }
    out
}

pub fn parse_delegate_agent_kind(raw: &str) -> Result<AgentKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "lyra" | "alkaid" => Ok(AgentKind::Lyra),
        "antigravity" | "antigravity_acp" | "agy" => Ok(AgentKind::Antigravity), // 保留来源解析，非终端执行随后硬拒绝
        other => Err(format!(
            "不支持的 agent_kind：{other}（可选 lyra）"
        )),
    }
}

/// Smart fuzzy model resolution:
/// - Empty query -> `Ok(None)` (backend default)
/// - Exact `value` or display `name` match
/// - Slug match (e.g. `"gpt-5.4"` -> `"local-codex/gpt-5.4"`)
/// - Multi-token fuzzy match (e.g. `"gpt"` or `"gpt-5.4 high"` -> best matching option)
/// - Explicit `provider/model` passthrough when cache is empty or unlisted
pub fn fuzzy_resolve_model(query: &str, choices: &[ModelChoice]) -> Result<Option<String>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let q_lower = trimmed.to_ascii_lowercase();

    // 1. Exact value match
    if let Some(c) = choices
        .iter()
        .find(|c| c.value.eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(c.value.clone()));
    }

    // 2. Exact display name match
    if let Some(c) = choices
        .iter()
        .find(|c| c.name.trim().eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(c.value.clone()));
    }

    // 3. Scored fuzzy match across value & name
    let tokens: Vec<&str> = q_lower
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | ':' | ','))
        .filter(|t| !t.is_empty())
        .collect();

    let mut best: Option<(i32, usize, &ModelChoice)> = None;
    for (idx, choice) in choices.iter().enumerate() {
        let val_lower = choice.value.to_ascii_lowercase();
        let name_lower = choice.name.to_ascii_lowercase();
        let without_variant = val_lower.split("/variant/").next().unwrap_or(&val_lower);
        let slug = without_variant
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or(without_variant);

        let mut score = 0i32;
        if slug == q_lower || without_variant == q_lower {
            score = 1000;
            if !val_lower.contains("/variant/") {
                score += 40;
            }
        } else if val_lower.ends_with(&format!("/{q_lower}")) {
            score = 900;
        } else if slug.starts_with(&q_lower) {
            score = 750;
            if !val_lower.contains("/variant/") {
                score += 20;
            }
        } else if !tokens.is_empty()
            && tokens
                .iter()
                .all(|t| val_lower.contains(t) || name_lower.contains(t))
        {
            score = 500 + (tokens.len() as i32 * 20);
            if tokens.iter().all(|t| val_lower.contains(t)) {
                score += 50;
            }
            if !val_lower.contains("/variant/") && !q_lower.contains("variant") {
                score += 15;
            }
        }

        if score > 0 {
            if q_lower.starts_with("gpt")
                && (val_lower.starts_with("local-codex/") || val_lower.starts_with("openai/"))
            {
                score += 30;
            }
            let is_better = match best {
                None => true,
                Some((best_score, best_idx, best_choice)) => {
                    score > best_score
                        || (score == best_score && choice.value.len() < best_choice.value.len())
                        || (score == best_score
                            && choice.value.len() == best_choice.value.len()
                            && idx < best_idx)
                }
            };
            if is_better {
                best = Some((score, idx, choice));
            }
        }
    }

    if let Some((_, _, choice)) = best {
        return Ok(Some(choice.value.clone()));
    }

    // 4. Explicit provider/model passthrough (or empty model cache)
    if trimmed.contains('/') || choices.is_empty() {
        return Ok(Some(trimmed.to_string()));
    }

    let sample: Vec<&str> = choices.iter().take(8).map(|c| c.value.as_str()).collect();
    Err(format!(
        "未在可用模型中找到与「{trimmed}」匹配的模型（可先调 action=list_models 查看）。部分可用模型：{}",
        sample.join(", ")
    ))
}

fn resolve_target_model(
    state: &AppState,
    kind: &AgentKind,
    query: &str,
) -> Result<Option<String>, String> {
    let choices = collect_model_choices(state, kind.clone());
    fuzzy_resolve_model(query, &choices)
}

fn short_model_label(model: Option<&str>, kind: &AgentKind) -> String {
    let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return kind.label().to_string();
    };
    let base = m.split("/variant/").next().unwrap_or(m);
    base.rsplit('/').next().unwrap_or(base).to_string()
}

fn summarize_title(prompt: &str) -> String {
    let single_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in single_line.chars().enumerate() {
        if i >= 24 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "委派任务".into()
    } else {
        out
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in single_line.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn truncate_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let skip = total - max_chars;
    let tail: String = text.chars().skip(skip).collect();
    format!("…（前略 {skip} 字）\n{tail}")
}

// ============================================================================
// Public Contract Entrypoints (MCP + Lyra native tool)
// ============================================================================

pub fn lyra_delegate_tool_definition() -> Tool {
    Tool {
        name: "nova_delegate",
        description: "【仅在当前 Nova 会话已开启「指挥会话」且收到 [会话内指挥协作者] 配置简报时才允许调用；未开启或收到 [会话内指挥模式已关闭] 时严禁调用或自由发挥，必须由当前会话独立完成】在当前会话内指挥并驱动 Nova 中的其他模型会话（如 GPT/Codex、Claude、DeepSeek 或 Antigravity ACP）或已有会话执行子任务并回收结果。调用前必须严格遵守当前会话配置的阶段分工（stages 归属，可通过 action=get_config 查看）：标注为主模型/当前会话亲自负责（owner=self）的阶段（如方案规划、架构设计或验收）必须由你自己亲自完成，严禁委派给目标模型代做；仅将归属目标（owner=target）的阶段连同你的明确方案与指令交给目标执行。支持省略 worker 自动使用当前会话主目标，也可直接传 model 或 session_id。".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["get_config", "list_models", "list_sessions", "run", "status", "read", "cancel", "close"],
                    "default": "run",
                    "description": "操作类型：get_config=查看当前会话指挥配置、强制阶段分工归属与已绑定会话，list_models=查看可用模型，list_sessions=列出可驱动的已有 Nova 会话，run=驱动目标模型或已有会话执行任务并等待结果，status=查询/继续等待运行中会话，read=读取会话最近轮次正文，cancel=中止执行，close=关闭跟踪"
                },
                "worker": {
                    "type": "string",
                    "description": "目标别名。规划与验证模式按本轮职责指定 planner 或 verifier，由主模型实现，自动续聊，无需传 model 或 session_id。其他模式可省略以使用主目标。"
                },
                "agent_kind": {
                    "type": "string",
                    "enum": ["lyra", "antigravity"],
                    "description": "自由委派时的目标后端（默认 lyra；GPT/Codex/Claude/DeepSeek 等均在 lyra 下）"
                },
                "model": {
                    "type": "string",
                    "description": "目标模型 ID 或模糊名称（如 local-codex/gpt-5.4 或 gpt-5.4）；省略则用目标配置或后端默认模型"
                },
                "reasoning_effort": {
                    "type": "string",
                    "description": "可选思考强度（如 low / medium / high）"
                },
                "session_id": {
                    "type": "string",
                    "description": "可选会话 ID：run 时传入可直接驱动已有 Nova 会话或续聊；status/read/cancel/close 时必填"
                },
                "new_session": {
                    "type": "boolean",
                    "default": false,
                    "description": "默认 false，自动续聊同一个目标会话保留上下文；规划器和验证器始终续聊，其他目标需要全新会话时才设为 true"
                },
                "cwd": {
                    "type": "string",
                    "description": "可选工作目录绝对路径（默认继承当前会话工作目录）"
                },
                "title": {
                    "type": "string",
                    "description": "可选新建子会话标题"
                },
                "prompt": {
                    "type": "string",
                    "description": "派发给目标会话的清晰任务指令、主模型已确认的方案/约束与验收标准（action=run 时必填；严禁把主模型亲自负责的规划阶段直接甩给目标）"
                },
                "system_prompt": {
                    "type": "string",
                    "description": "可选附加角色/系统指令"
                },
                "wait_sec": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 600,
                    "default": 60,
                    "description": "最多等待秒数（run 与 status 均默认 60，上限 600；传 0 表示立即后台发起不阻塞，返回 status=running 后可用 session_id 调 action=status 继续等待）"
                },
                "background": {
                    "type": "boolean",
                    "default": false,
                    "description": "可选（action=run）：设为 true 等价于 wait_sec=0 且 notify_on_complete=true，立即返回 session_id 与 status=running，任务完成后自动回调通知当前会话"
                },
                "notify_on_complete": {
                    "type": "boolean",
                    "description": "可选（action=run）：后台任务完成且当前会话空闲时是否自动推送完成回调消息（background=true 时默认 true，同步等待默认 false；已通过 status/read 读取终态则自动跳过）"
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 500,
                    "maximum": 100000,
                    "default": 16000,
                    "description": "action=read 返回的最大字符数"
                },
                "last_turns": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "default": 3,
                    "description": "action=read 返回的最近轮次数"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
                    "description": "action=list_sessions 返回的最大会话数"
                },
                "query": {
                    "type": "string",
                    "description": "action=list_sessions 的可选标题/目录/模型筛选关键词"
                },
                "context_token": {
                    "type": "string",
                    "description": "可选会话上下文令牌（格式 thread:<id>，通常自动绑定）"
                }
            }
        }),
    }
}

/// Returns `nova_delegate` tool + dynamic-prompt commander brief when `thread_id` has an enabled
/// `SessionDelegateConfig`.
///
/// Once a thread has enabled delegation at least once, `thread_id` is frozen in
/// `LYRA_FROZEN_TOOL_THREADS` so disabling (and re-enabling) mid-session keeps the byte-identical
/// `nova_delegate` tool schema in the cached LLM prefix (zero KV prefix-cache invalidation):
/// - Never-enabled thread -> `(vec![], String::new())` (zero extra tokens for normal chats).
/// - Currently enabled -> freezes `thread_id`, updates `LYRA_BRIEF_REVISIONS`, returns tool + brief.
/// - Frozen & now disabled/cleared -> keeps the frozen tool definition, emits a one-shot
///   `DELEGATE_REVOCATION_NOTICE` in `dynamic_prompt` on the first turn after disable, then
///   `String::new()` on subsequent disabled turns.
pub fn lyra_tools_for(thread_id: &str) -> (Vec<Tool>, String) {
    let tid = thread_id.trim();
    if tid.is_empty() {
        return (Vec::new(), String::new());
    }
    let config = lyra_session_configs()
        .read()
        .ok()
        .and_then(|map| map.get(tid).cloned())
        .filter(|cfg| cfg.enabled);

    let mut frozen_guard = lyra_frozen_tool_threads().lock().unwrap();
    let mut rev_guard = lyra_brief_revisions().lock().unwrap();
    let prev_rev = rev_guard.get(tid).copied();
    let was_frozen = frozen_guard.contains(tid);

    let Some(config) = config else {
        if prev_rev.is_some_and(|r| r > 0) {
            rev_guard.remove(tid);
            let tools = if was_frozen {
                vec![lyra_delegate_tool_definition()]
            } else {
                Vec::new()
            };
            return (tools, format!("\n\n{DELEGATE_REVOCATION_NOTICE}"));
        }
        if was_frozen {
            return (vec![lyra_delegate_tool_definition()], String::new());
        }
        return (Vec::new(), String::new());
    };

    frozen_guard.insert(tid.to_string());
    let is_update = prev_rev.is_some_and(|r| r != config.revision)
        || config.revision > 1
        || (was_frozen && prev_rev.is_none());
    rev_guard.insert(tid.to_string(), config.revision);
    drop(rev_guard);
    drop(frozen_guard);

    let active_threads = GLOBAL_APP
        .get()
        .and_then(|app| app.try_state::<Arc<OrchestratorRuntime>>())
        .map(|rt| rt.active_sticky_threads_for(tid))
        .unwrap_or_default();
    let brief = build_commander_brief(&config, &active_threads, is_update);
    (vec![lyra_delegate_tool_definition()], format!("\n\n{brief}"))
}

/// Native Lyra tool dispatcher invoked from `lyra/turn.rs::call_tool`.
pub async fn execute_lyra_delegate(
    thread_id: &str,
    args: Value,
    cancelled: Arc<AtomicBool>,
    on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Result<String, String> {
    if should_block_disabled_lyra_delegate_call(thread_id, &args) {
        return Err(DELEGATE_DISABLED_BLOCK_ERROR.to_string());
    }
    let app = GLOBAL_APP
        .get()
        .ok_or_else(|| "会话指挥运行时尚未初始化".to_string())?;
    let rt = runtime(app)?;

    let (progress_tx, progress_task) = if let Some(cb) = on_progress {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let handle = tauri::async_runtime::spawn(async move {
            while let Some(msg) = rx.recv().await {
                cb(msg);
            }
        });
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    let result = rt
        .handle_call(
            args,
            None,
            Some(thread_id.to_string()),
            None,
            progress_tx,
            Some(cancelled),
            MAX_WAIT_SEC,
        )
        .await;

    if let Some(handle) = progress_task {
        handle.abort();
    }

    result.map(|v| serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()))
}

/// A trusted Lyra host phase may request only the configured role on its own
/// thread. No model-provided worker, account, session, request, or generation
/// enters this adapter. The ordinary public delegate tool remains unchanged.
pub(crate) async fn execute_bound_advisor(
    thread_id: &str,
    config_revision: u64,
    expected_scope: &str,
    role: AdvisorRole,
    prompt: String,
    media: Vec<crate::threads::PromptImage>,
    cancelled: Arc<AtomicBool>,
    on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Result<BoundAdvisorReceipt, String> {
    if prompt.trim().is_empty() { return Err("规划/验证请求不能为空".into()); }
    let app = GLOBAL_APP.get().ok_or("会话指挥运行时尚未初始化")?;
    let rt = runtime(app)?;
    let run = rt.bound_request(thread_id, config_revision, expected_scope, role, cancelled.clone())?;
    let mut guard = BoundAdvisorCallGuard {run:run.clone(),completed:false};
    let args = json!({"worker":&run.target.alias, "prompt":prompt, "wait_sec":0, "background":false, "notify_on_complete":false});
    let images=AdvisorImages::scoped(media);
    // Use the ordinary launch/role/sticky/permission machinery; only the receipt
    // path differs. No fallback to action_status and no automatic relaunch.
    let started = rt.action_run(
        &args, images, Some(thread_id), Some(&run.config), None,
        Some(&run.request_id), None, Some(cancelled), MAX_WAIT_SEC, Some(run.clone()),
    ).await;
    let launch = run.launch.lock().unwrap().clone();
    let result = match (started, launch) {
        (Ok(_), Some(launch)) => rt.wait_bound_request(&run, &launch, on_progress).await,
        (Err(error), Some(launch)) => { rt.stop_bound_request(&run, &launch).await; Err(error) }
        (Err(error), None) => Err(error),
        (Ok(_), None) => Err("规划/验证没有启动当前工作请求".into()),
    };
    if result.is_ok() {
        guard.completed = true;
        // Private reply is consumed exactly once; sticky conversation history
        // remains intact for the next configured role.
        let _ = run.result.lock().unwrap().take();
        let _ = run.prompt.lock().unwrap().take();
    }
    result
}

/// MCP tool dispatcher invoked from `automation_mcp.rs`.
pub async fn handle_mcp_delegate_call(
    app: &AppHandle,
    arguments: Value,
    context_token_header: Option<String>,
    client_request_id: Option<String>,
    progress_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<Value, String> {
    let rt = runtime(app)?;
    rt.handle_call(
        arguments,
        context_token_header,
        None,
        client_request_id,
        progress_tx,
        None,
        MAX_MCP_WAIT_SEC,
    )
    .await
}

/// Cancels an in-flight `nova_delegate` MCP request by `client_request_id`.
pub async fn cancel_mcp_delegate_request(app: &AppHandle, client_request_id: &str) {
    if let Ok(rt) = runtime(app) {
        rt.cancel_by_request_id(client_request_id).await;
    }
}


// Test-only real history shapes and actual store-normalized advisor roles.
// These exercise the exact helper predicates in the production adapter; they
// are not a live Tauri/provider integration or a claim of commercial latency.
#[cfg(test)]
mod bound_advisor_tests {
    use super::*;

    fn configured(role: AdvisorRole) -> Arc<BoundAdvisorRun> {
        let mut file = SessionDelegatesFile::default();
        let input = serde_json::from_value(json!({
            "threadId":"owner", "enabled":true, "targets":[
                {"advisorRole":"planner","model":"local/strong"},
                {"advisorRole":"verifier","model":"local/strong"}
            ]
        })).unwrap();
        let config = set_session_config_in_file(&mut file, input, 1).unwrap();
        let target = config.targets.iter().find(|target| target.advisor_role == Some(role)).unwrap().clone();
        Arc::new(BoundAdvisorRun {
            request_id: uuid::Uuid::new_v4().to_string(), bindings:advisor_bindings(&config,None),
            initial_scope_stamp:"scope-before".into(), config, epoch: 19, role, target,
            cancelled: Arc::new(AtomicBool::new(false)), revoked: AtomicBool::new(false), cancel_sent: AtomicBool::new(false),
            launch: Mutex::new(None), prompt: Mutex::new(None), result: Mutex::new(None),
        })
    }
    fn fixture(run: &Arc<BoundAdvisorRun>, gen: u64) -> (BoundAdvisorLaunch, DelegatedSessionTrack) {
        let launch = BoundAdvisorLaunch {
            session_id:"worker-thread".into(), generation:gen, start_item_id:10,
            worker:run.target.alias.clone(), scope_stamp:format!("scope-{gen}"),
        };
        *run.launch.lock().unwrap() = Some(launch.clone());
        let (tx, _) = watch::channel(RunSignal{ generation:gen, running:true, ..Default::default() });
        let track = DelegatedSessionTrack {
            agent_kind:AgentKind::Lyra, model:run.target.display_model(), target_alias:run.target.alias.clone(),
            target_name:run.target.name.clone(), commander_thread_id:run.config.thread_id.clone(),
            activity_id:"activity".into(), activity_started_at:1, last_start_item_id:10,
            last_started_at:Instant::now(), turns:1, generation:gen, background:false,
            notify_on_complete:false, result_delivered:false, active_waiters:0, last_role_note:None,
            last_self_planning:false, last_image_turn:None, bound_advisor:Some(run.clone()), signal_tx:tx,
        };
        (launch, track)
    }

    #[test]
    fn bound_advisor_rejects_wrong_role_owner_config_revision_request_and_generation() {
        let planner = configured(AdvisorRole::Planner);
        let verifier = configured(AdvisorRole::Verifier);
        assert_eq!(planner.target.session_key(), verifier.target.session_key());
        let (first, mut track) = fixture(&planner, 23);
        assert!(bound_track_matches(&track, &planner, &first));
        let mut wrong_thread=first.clone();
        wrong_thread.session_id="foreign-worker".into();
        assert!(!bound_track_matches(&track, &planner, &wrong_thread));
        let mut wrong_role=first.clone();
        wrong_role.worker="verifier".into();
        assert!(!bound_track_matches(&track, &planner, &wrong_role));
        let other_request = configured(AdvisorRole::Planner);
        // A different request is rejected even with otherwise identical scope.
        assert_ne!(planner.request_id, other_request.request_id);
        assert!(!bound_track_matches(&track, &other_request, &first));
        assert!(!bound_track_matches(&track, &verifier, &first));
        track.commander_thread_id = "other-owner".into();
        assert!(!bound_track_matches(&track, &planner, &first));
        track.commander_thread_id = planner.config.thread_id.clone();
        track.last_start_item_id += 1;
        assert!(!bound_track_matches(&track, &planner, &first));
        track.last_start_item_id = first.start_item_id;
        track.model = "wrong-model".into();
        assert!(!bound_track_matches(&track, &planner, &first));
        track.model = planner.target.display_model();
        assert!(bound_track_matches(&track, &planner, &first));

        let mut cfg = planner.config.clone();
        assert!(bound_config_matches(Some(&cfg), 19, &planner));
        assert!(!bound_config_matches(Some(&cfg), 20, &planner)); // clear/recreate ABA
        assert!(!bound_config_matches(None, 19, &planner)); // revoked
        cfg.revision += 1;
        assert!(!bound_config_matches(Some(&cfg), 19, &planner));
        cfg = planner.config.clone();
        cfg.targets[0].model = "substituted".into();
        assert!(!bound_config_matches(Some(&cfg), 19, &planner));

        // Same-model planner and verifier intentionally share one UI worker,
        // but their requests and terminal generations are never interchangeable.
        let (next, next_track) = fixture(&verifier, 24);
        assert_eq!(first.session_id,next.session_id);
        assert!(!bound_track_matches(&next_track, &planner, &first));
        assert!(!bound_track_matches(&next_track, &verifier, &first));
        assert!(bound_track_matches(&next_track, &verifier, &next));
        assert!(bound_cancel_matches(&next_track, Some(&verifier.request_id), Some(24), Some("activity")));
        assert!(!bound_cancel_matches(&next_track, Some(&planner.request_id), None, None));
        assert!(!bound_cancel_matches(&next_track, None, Some(23), None));
        assert!(!bound_cancel_matches(&next_track, None, None, Some("wrong-activity")));
        track.signal_tx.send_replace(RunSignal {generation:24, running:false, ..Default::default()});
        assert!(!bound_track_matches(&track,&planner,&first));
    }

    #[test]
    fn bound_advisor_only_returns_current_completed_nonempty_receipt() {
        let run = configured(AdvisorRole::Verifier);
        let (launch, _) = fixture(&run, 44);
        let mut signal = RunSignal{generation:44,running:true,..Default::default()};
        *run.result.lock().unwrap() = Some(Ok(BoundAdvisorConclusion {output:"partial, not yet accepted".into(),display:None}));
        assert!(bound_complete(&run,&launch,&signal).unwrap().is_none());
        signal.running=false;
        *run.result.lock().unwrap() = None;
        assert!(bound_complete(&run,&launch,&signal).is_err());
        *run.result.lock().unwrap() = Some(Ok(BoundAdvisorConclusion {output:"  ".into(),display:None}));
        assert!(bound_complete(&run,&launch,&signal).is_err());
        *run.result.lock().unwrap() = Some(Err("denied".into()));
        assert!(bound_complete(&run,&launch,&signal).is_err());
        *run.result.lock().unwrap() = Some(Ok(BoundAdvisorConclusion {output:"actual verification result".into(),display:None}));
        let done=bound_complete(&run,&launch,&signal).unwrap().unwrap();
        assert_eq!(done.role,AdvisorRole::Verifier);
        assert_eq!(done.config_revision,run.config.revision);
        assert_eq!(done.commander_thread_id,"owner");
        assert_eq!(done.session_id,"worker-thread");
        assert_eq!(done.generation,44);
        assert_eq!(done.status,DelegationStatus::Completed);
        assert_eq!(done.scope_stamp,launch.scope_stamp);
        assert_eq!(done.output,"actual verification result");
        signal.cancelled=true;
        assert!(bound_complete(&run,&launch,&signal).is_err());
        signal.cancelled=false;signal.generation=45;
        assert!(bound_complete(&run,&launch,&signal).is_err());
        signal.generation=44;signal.launch_error=Some("provider failure".into());
        assert!(bound_complete(&run,&launch,&signal).is_err());
        signal.launch_error=None;run.cancelled.store(true,Ordering::SeqCst);
        assert!(bound_complete(&run,&launch,&signal).is_err());
        run.cancelled.store(false,Ordering::SeqCst);run.revoked.store(true,Ordering::SeqCst);
        assert!(bound_complete(&run,&launch,&signal).is_err());
    }

    #[test]
    fn bound_advisor_abandoned_future_revokes_only_its_own_request() {
        let planner = configured(AdvisorRole::Planner);
        let verifier = configured(AdvisorRole::Verifier);
        drop(BoundAdvisorCallGuard {run:planner.clone(),completed:false});
        assert!(planner.is_cancelled());
        assert!(!verifier.is_cancelled());
        drop(BoundAdvisorCallGuard {run:verifier.clone(),completed:true});
        assert!(!verifier.is_cancelled());
    }

    fn item(v: Value) -> Item { serde_json::from_value(v).unwrap() }
    fn user(id:u64,text:&str) -> Item { item(json!({"type":"user","id":id,"ts":1,"text":text})) }
    fn assistant(id:u64,text:&str) -> Item { item(json!({"type":"assistant","id":id,"ts":1,"text":text})) }
    fn terminal(id:u64,stop:&str) -> Item { item(json!({"type":"turn","id":id,"ts":1,"durationMs":1,"stopReason":stop,"turnInstanceId":uuid::Uuid::new_v4().to_string()})) }
    fn tool(id:u64) -> Item { item(json!({"type":"tool","id":id,"ts":1,"toolCallId":"native","title":"read source","status":"completed"})) }

    #[test]
    fn accepted_advisor_display_binds_exact_completed_segment_and_survives_reload() {
        let a=r#"{"plan":"first","#;let b=r#""acceptance":["check"]}"#;
        let raw=format!("{a}\n\n{b}");
        let mut rows=vec![user(1,"earlier"),assistant(2,"past"),terminal(3,"end_turn"),
            user(4,"native request"),assistant(5,"draft"),tool(6),assistant(7,a),assistant(8,b),terminal(9,"end_turn"),
            user(10,"later turn on same worker"),assistant(11,&raw),terminal(12,"end_turn")];
        let binding=bound_lyra_conclusion(&rows[..9],3,"native request").unwrap().display.unwrap();
        assert!(mark_advisor_reply(&mut rows,&binding,AdvisorRole::Planner,"wrong").is_none());
        let (index,row)=mark_advisor_reply(&mut rows,&binding,AdvisorRole::Planner,&raw).unwrap();
        assert_eq!(index,8);assert_eq!(row.id(),9);
        let restored:Item=serde_json::from_value(serde_json::to_value(&row).unwrap()).unwrap();
        let result=serde_json::to_value(restored).unwrap();
        assert_eq!(result["advisorReply"]["itemIds"],json!([7,8]));
        assert_eq!(result["advisorReply"]["role"],"planner");
        assert_eq!(result["advisorReply"]["sourceSha256"],format!("{:x}",Sha256::digest(raw.as_bytes())));
        assert!(serde_json::to_value(rows.last().unwrap()).unwrap().get("advisorReply").is_none());
        assert!(mark_advisor_reply(&mut rows,&binding,AdvisorRole::Planner,&raw).is_none(),"idempotent");
        // Metadata does not replace protocol contents, and corrupt optional metadata cannot lose a turn.
        let mut invalid=result;invalid["advisorReply"]=json!("unrecognized");
        let bad:Item=serde_json::from_value(invalid).unwrap();
        assert!(serde_json::to_value(bad).unwrap().get("advisorReply").is_none());
        for stop in ["cancelled","needs_confirmation","error"] {
            let mut r=rows[..9].to_vec();
            if let Item::Turn {stop_reason,advisor_reply,..}=&mut r[8] {
                *stop_reason=stop.into();*advisor_reply=None;
            }
            assert!(mark_advisor_reply(&mut r,&binding,AdvisorRole::Planner,&raw).is_none());
        }
        let mut r=rows[..8].to_vec();
        assert!(mark_advisor_reply(&mut r,&binding,AdvisorRole::Planner,&raw).is_none());
    }

    #[test]
    fn accepted_advisor_rejects_reused_ids_even_same_prompt_json_and_timestamps() {
        let raw = r#"{"plan":"same output","acceptance":["check"]}"#;
        let prompt = "native old request";
        let mut thread = crate::threads::Thread::new("/synthetic".into(), AgentKind::Lyra, None, None, None, false);
        thread.items = vec![user(1,"earlier"), assistant(2,"past"), terminal(3,"end_turn"), user(4,prompt), assistant(5,raw)];
        thread.push_turn(1,None,"end_turn",false);
        let first = bound_lyra_conclusion(&thread.items,3,prompt).unwrap();
        let binding = first.display.unwrap();
        assert_eq!(binding.turn_id,6);
        assert_eq!(first.output,raw);
        // As truncate_thread does, retain prefix and allocate the next IDs again.
        thread.items.truncate(3);
        thread.items.push(user(4,"ordinary new request: print JSON verbatim"));
        thread.items.push(assistant(5,raw));
        thread.push_turn(1,None,"end_turn",false);
        // Even same-ms end_turn identity must not collide.
        if let Item::Turn {ts,..} = &mut thread.items[5] { *ts=binding.turn_ts; }
        assert!(bound_lyra_conclusion(&thread.items,3,prompt).is_err());
        assert!(mark_advisor_reply(&mut thread.items,&binding,AdvisorRole::Planner,&first.output).is_none());
        thread.items[3]=user(4,prompt);
        let new=bound_lyra_conclusion(&thread.items,3,prompt).unwrap().display.unwrap();
        assert_eq!(new.user_ts,binding.user_ts);
        assert_eq!(new.turn_ts,binding.turn_ts);
        assert_ne!(new.turn_instance_id,binding.turn_instance_id);
        assert!(mark_advisor_reply(&mut thread.items,&binding,AdvisorRole::Planner,&first.output).is_none());
        // Same occurrence may be formatted after a legitimate next turn begins.
        thread.items.push(user(7,"next actual turn"));
        assert!(mark_advisor_reply(&mut thread.items,&new,AdvisorRole::Planner,raw).is_some());
        assert_eq!(serde_json::to_value(&thread.items[5]).unwrap()["advisorReply"]["turnInstanceId"],new.turn_instance_id);
    }

    #[test]
    fn bound_advisor_exact_native_history_uses_accepted_prompt_and_terminal_not_old_or_partial_text() {
        let mut rows=vec![user(1,"old task"),assistant(2,"old answer"),terminal(3,"end_turn"),
            user(11,"current plan"),assistant(12,"partial plan"),tool(13)];
        assert!(bound_lyra_active(&rows,10,"current plan"));
        assert!(!bound_lyra_active(&rows,10,"wrong prompt"));
        assert!(bound_lyra_conclusion(&rows,10,"current plan").is_err());
        rows.push(terminal(14,"end_turn"));
        assert!(bound_lyra_conclusion(&rows,10,"current plan").is_err()); // partial earlier tool prefix
        rows.pop();
        rows.push(assistant(14,"current full plan"));
        rows.push(terminal(15,"needs_confirmation"));
        assert!(bound_lyra_conclusion(&rows,10,"current plan").is_err());
        rows.pop();
        rows.push(terminal(15,"end_turn"));
        assert_eq!(bound_lyra_conclusion(&rows,10,"current plan").unwrap().output,"current full plan");
        assert!(!bound_lyra_active(&rows,10,"current plan"));
        rows.push(user(16,"different manual turn"));
        rows.push(assistant(17,"wrong new answer"));
        rows.push(terminal(18,"end_turn"));
        assert!(bound_lyra_conclusion(&rows,10,"current plan").is_err());
        assert!(bound_lyra_conclusion(&rows,18,"current plan").is_err()); // no historical fallback
        let denied=vec![user(11,"current plan"),assistant(12,"partial"),
            item(json!({"type":"system","id":13,"ts":1,"level":"error","text":"failed"})),
            terminal(14,"end_turn")];
        assert!(bound_lyra_conclusion(&denied,10,"current plan").is_err());
        let cancelled=vec![user(11,"current plan"),assistant(12,"partial"),terminal(13,"cancelled")];
        assert!(bound_lyra_conclusion(&cancelled,10,"current plan").is_err());
    }

    #[test]
    fn bound_advisor_scope_stamp_invalidates_same_revision_reset_and_process_identity() {
        let owner=format!("scope-fixture-{}",uuid::Uuid::new_v4());
        let mut file=SessionDelegatesFile::default();
        let cfg=set_session_config_in_file(&mut file,serde_json::from_value(json!({
            "threadId":owner,"enabled":true,"targets":[{"advisorRole":"planner","model":"local/strong"}]
        })).unwrap(),11).unwrap();
        sync_lyra_session_config(&cfg);
        let (before,first)=advisor_scope_snapshot(&owner).unwrap();
        assert_eq!(before,cfg);
        assert_eq!(advisor_scope_snapshot(&owner).unwrap().1,first);
        test_reset_advisor_scope(&owner);
        let (after,reset)=advisor_scope_snapshot(&owner).unwrap();
        assert_eq!(before,after);
        assert_eq!(before.revision,after.revision);
        assert_ne!(first,reset,"sticky reset without revision increment must invalidate host checkpoint");
        let scope=AdvisorScopeState {bindings:advisor_bindings(&cfg,None),config:cfg.clone(),epoch:19};
        assert_ne!(scope.stamp_in("previous-process"),scope.stamp_in("current-process"));
        // An absent/recreated config with the original revision cannot reuse
        // the old scope; the process namespace is initialized once lazily.
        remove_lyra_session_config(&owner);
        assert!(advisor_scope_snapshot(&owner).is_none());
        sync_lyra_session_config(&cfg);
        assert_ne!(advisor_scope_snapshot(&owner).unwrap().1,reset);
        remove_lyra_session_config(&owner);
    }

    #[test]
    fn bound_advisor_scope_allows_own_first_or_missing_binding_only() {
        let a=AdvisorBinding{key:"planner".into(),session_id:None,present:false};
        let b=AdvisorBinding{key:"verifier".into(),session_id:Some("existing-verifier".into()),present:true};
        let before=vec![a.clone(),b.clone()];
        let mut new=a.clone();new.session_id=Some("planner-thread".into());new.present=true;
        let after=vec![new.clone(),b.clone()];
        assert!(advisor_bindings_follow_launch(&before,&after,"planner","planner-thread"));
        let mut wrong=b.clone();wrong.session_id=Some("other-verifier".into());
        assert!(!advisor_bindings_follow_launch(&before,&[new.clone(),wrong],"planner","planner-thread"));
        assert!(!advisor_bindings_follow_launch(&before,&after,"planner","foreign-worker"));
        let mut replaced=new.clone();replaced.session_id=Some("replacement".into());
        assert!(!advisor_bindings_follow_launch(&after,&[replaced.clone(),b.clone()],"planner","replacement"));
        let mut missing=new.clone();missing.present=false;
        assert!(advisor_bindings_follow_launch(&[missing,b.clone()],&[replaced,b],"planner","replacement"));
        // Prior planner/verifier variants share one session_key. It is one
        // binding, not two divergent role-specific worker sessions.
        let planner=configured(AdvisorRole::Planner);
        assert_eq!(advisor_bindings(&planner.config,None).len(),1);
    }

    #[test]
    fn bound_advisor_mandatory_host_path_rejects_unproven_readonly_runners() {
        assert!(bound_runner_allowed(DelegateRunnerKind::Lyra));
        for runner in [DelegateRunnerKind::AntigravityAcp, DelegateRunnerKind::CodexCli,
            DelegateRunnerKind::AntigravityCli, DelegateRunnerKind::DevinCli] {
            assert!(!bound_runner_allowed(runner));
        }
    }
}
