//! Fast batch-cached Windows UIAutomation observer + Semantic Direct Action engine + Event-Driven Cache.
//! - Persistent PMv2-DPI MTA worker with `sync_channel(1)` + ready handshake (zero cold-start busy race)
//! - Self-healing leaked-worker counter via `Arc<AtomicUsize>` + exit `Drop` guard
//! - Single-pass cached `HasKeyboardFocus` extraction (eliminates 85ms serial `focused_element()` stall)
//! - Electron `WM_GETOBJECT` lazy accessibility wake-up & `UIA_CustomControlTypeId` fast child batching
//! - Wave B1: 250ms-bounded Semantic Direct Action (`Invoke`, `Value::SetValue`, `Toggle`, `SelectionItem`,
//!   `Scroll`, `ExpandCollapse`) with readback verification & seamless fallback to physical input
//! - Wave C2: Lightweight `FocusChanged` event version + window-signature TTL cache for 0ms static re-reads.
#![allow(non_upper_case_globals)]
use std::{
    collections::{HashMap, VecDeque},
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, BSTR},
    Win32::{
        Foundation::{HWND as UiaHwnd, POINT},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
                SafeArrayUnaccessData,
            },
            Variant::{VARIANT, VT_ARRAY, VT_I4},
        },
        UI::Accessibility::*,
    },
};

const DEFAULT_DEADLINE: Duration = Duration::from_millis(750);
const FAST_DEADLINE: Duration = Duration::from_millis(150);
const FOCUS_DEADLINE: Duration = Duration::from_millis(85);
const SEMANTIC_DEADLINE: Duration = Duration::from_millis(250);
const WORKER_READY_TIMEOUT: Duration = Duration::from_millis(300);
const VISIT_LIMIT: usize = 900;
const FAST_VISIT_LIMIT: usize = 480;
const FAST_MAX_DEPTH: usize = 9;
const FAST_REPETITIVE_SIBLING_CAP: usize = 24;
const MAX_LEAKED_WORKERS: usize = 4;
const TREE_CACHE_TTL: Duration = Duration::from_millis(1200);
const TREE_CACHE_MAX_ENTRIES: usize = 8;

/// Bitflags for cached UIA Pattern availability (fetched in 0 extra RPCs during batch walk).
pub(super) const PAT_INVOKE: u8 = 1 << 0;
pub(super) const PAT_VALUE: u8 = 1 << 1;
pub(super) const PAT_TOGGLE: u8 = 1 << 2;
pub(super) const PAT_SELECT: u8 = 1 << 3;
pub(super) const PAT_SCROLL: u8 = 1 << 4;
pub(super) const PAT_EXPAND: u8 = 1 << 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FocusedInfo {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub editable: bool,
    pub is_top_level_window: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Item {
    pub kind: UIA_CONTROLTYPE_ID,
    pub role: String,
    pub name: String,
    pub automation_id: String,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub depth: usize,
    pub disabled: bool,
    pub editable: bool,
    pub checked: Option<bool>,
    pub value: Option<String>,
    /// `(vertical_scroll_percent 0..=100, vertical_view_size_percent 0..=100)` when vertically scrollable.
    pub scroll: Option<(f64, f64)>,
    pub in_overlay: bool,
    /// Cached UIA RuntimeId (`Vec<i32>`) for fast O(1)/bounded re-lookup in Semantic Direct Action.
    pub runtime_id: Vec<i32>,
    /// Bitmask of `PAT_*` availability cached during the batch traversal.
    pub patterns: u8,
}

#[derive(Clone, Debug)]
pub(super) struct OverlayInfo {
    pub kind: &'static str,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub has_confirm: bool,
    /// Safe blank point inside the parent window outside `rect`, in physical screen pixels.
    pub outside_point: Option<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub(super) struct ScrollInfo {
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub percent: f64,
    pub view_size: f64,
}

#[derive(Clone, Debug)]
pub(super) struct Report {
    pub items: Vec<Item>,
    pub overlay: Option<OverlayInfo>,
    pub scroll: Option<ScrollInfo>,
    /// Cached focused element discovered during the same BFS walk (zero extra RPCs).
    pub focused: Option<FocusedInfo>,
    pub truncated: bool,
    /// First truncation reason: `deadline` / `visitLimit` / `itemLimit` / `queryFailed`.
    pub truncated_by: Option<&'static str>,
    pub visited: usize,
    pub elapsed_ms: u128,
}

impl Report {
    fn mark_truncated(&mut self, reason: &'static str) {
        self.truncated = true;
        self.truncated_by.get_or_insert(reason);
    }
}

/// Request descriptor for Wave B1 Semantic Direct Action.
#[derive(Clone, Debug)]
pub(super) struct SemanticTarget {
    pub hwnd: u32,
    pub runtime_id: Vec<i32>,
    pub name: String,
    pub automation_id: String,
    pub screen_pt: (i32, i32),
    pub patterns: u8,
}

#[derive(Clone, Debug)]
pub(super) enum SemanticOp {
    Click,
    Toggle,
    Select,
    SetValue { text: String, clear: bool },
    Scroll { delta: i32, horizontal: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SemanticOutcome {
    Applied { method: &'static str, detail: String },
    Fallback(String),
}

// ───────────────────── Wave C2: Event-driven + TTL UIA tree cache ─────────────────────

static FOCUS_EVENT_VERSION: AtomicU64 = AtomicU64::new(1);
static MANUAL_CACHE_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, PartialEq, Eq, Hash)]
struct TreeCacheKey {
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<String>,
    interactive_only: bool,
}

#[derive(Clone)]
struct CachedTree {
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    manual_epoch: u64,
    cached_at: Instant,
    report: Report,
}

static TREE_CACHE: LazyLock<Mutex<HashMap<TreeCacheKey, CachedTree>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Invalidates cached UIA trees immediately after any desktop action or window activation.
pub(super) fn invalidate_cache() {
    MANUAL_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn title_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn current_window_sig(hwnd: u32) -> Option<(i32, i32, u32, u32, u64)> {
    let info = super::privilege::window_info(hwnd)?;
    if info.minimized {
        return None;
    }
    Some((
        info.rect.0,
        info.rect.1,
        info.rect.2,
        info.rect.3,
        title_hash(&info.title),
    ))
}

fn cache_entry_valid(
    entry: &CachedTree,
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    manual_epoch: u64,
    now: Instant,
) -> bool {
    entry.win_sig == win_sig
        && entry.focus_ver == focus_ver
        && entry.manual_epoch == manual_epoch
        && now.saturating_duration_since(entry.cached_at) < TREE_CACHE_TTL
}

#[windows::core::implement(IUIAutomationFocusChangedEventHandler)]
struct FocusVersionHandler;

impl IUIAutomationFocusChangedEventHandler_Impl for FocusVersionHandler_Impl {
    fn HandleFocusChangedEvent(
        &self,
        _sender: windows::core::Ref<'_, IUIAutomationElement>,
    ) -> windows::core::Result<()> {
        FOCUS_EVENT_VERSION.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

/// Full explicit control-tree query (`jianlai_view(screenshot: false)` or custom depth/filter).
pub(super) fn collect(
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
) -> Result<Report, String> {
    start_query(hwnd, depth, max_items, filter, DEFAULT_DEADLINE, VISIT_LIMIT, false)?.wait()
}

/// Fast bounded control-tree query attached automatically to screenshots for `[1][2]` SoM badges.
/// Hard-capped at 150ms so slow/self-drawn apps never stall screenshot delivery.
#[cfg(test)]
pub(super) fn collect_fast(hwnd: u32, max_items: usize, filter: Option<&str>) -> Result<Report, String> {
    start_fast(hwnd, max_items, filter)?.wait()
}

pub(super) fn start_fast(hwnd: u32, max_items: usize, filter: Option<&str>) -> Result<PendingQuery, String> {
    start_query(hwnd, FAST_MAX_DEPTH, max_items, filter, FAST_DEADLINE, FAST_VISIT_LIMIT, true)
}

type Tools = (
    IUIAutomation2,
    IUIAutomationCacheRequest,
    IUIAutomationTreeWalker,
    IUIAutomationCondition,
    Option<IUIAutomationFocusChangedEventHandler>,
);
type Job = Box<dyn FnOnce(&Tools) + Send>;

struct WorkerSlot {
    sender: Option<mpsc::SyncSender<Job>>,
    in_flight_done: Option<Arc<AtomicBool>>,
    in_flight_until: Option<Instant>,
    /// Tracks active detached workers; decremented automatically via `DetachedGuard::drop` when threads finish.
    leaked_workers: Option<Arc<AtomicUsize>>,
}

static WORKER: Mutex<WorkerSlot> = Mutex::new(WorkerSlot {
    sender: None,
    in_flight_done: None,
    in_flight_until: None,
    leaked_workers: None,
});

fn leaked_counter(slot: &mut WorkerSlot) -> Arc<AtomicUsize> {
    slot.leaked_workers
        .get_or_insert_with(|| Arc::new(AtomicUsize::new(0)))
        .clone()
}

fn lock_worker() -> std::sync::MutexGuard<'static, WorkerSlot> {
    WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

struct DetachedGuard {
    detached: Arc<AtomicBool>,
    leaked: Arc<AtomicUsize>,
}

impl Drop for DetachedGuard {
    fn drop(&mut self) {
        if self.detached.load(Ordering::Acquire) {
            let _ = self
                .leaked
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
        }
    }
}

struct WorkerHandle {
    sender: mpsc::SyncSender<Job>,
    detached_flag: Arc<AtomicBool>,
}

static WORKER_DETACHED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn spawn_worker(leaked: Arc<AtomicUsize>) -> Result<WorkerHandle, String> {
    // Capacity 1 + ready handshake eliminates the `sync_channel(0)` first-call busy race!
    let (send, jobs) = mpsc::sync_channel::<Job>(1);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let detached_flag = Arc::new(AtomicBool::new(false));
    let thread_detached = Arc::clone(&detached_flag);
    std::thread::Builder::new()
        .name("nova-uia".into())
        .spawn(move || unsafe {
            let _guard = DetachedGuard {
                detached: thread_detached,
                leaked,
            };
            use windows_sys::Win32::UI::HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            };
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                let _ = ready_tx.send(Err("UIA COM 初始化失败".into()));
                return;
            }
            match make_tools() {
                Ok(tools) => {
                    let _ = ready_tx.send(Ok(()));
                    for job in jobs {
                        job(&tools);
                    }
                    if let Some(ref handler) = tools.4 {
                        let _ = tools.0.RemoveFocusChangedEventHandler(handler);
                    }
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            CoUninitialize();
        })
        .map_err(|e| format!("启动 UIA 线程失败：{e}"))?;

    match ready_rx.recv_timeout(WORKER_READY_TIMEOUT) {
        Ok(Ok(())) => Ok(WorkerHandle {
            sender: send,
            detached_flag,
        }),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            // Initialization still in progress; cap=1 channel can safely queue the first job immediately.
            Ok(WorkerHandle {
                sender: send,
                detached_flag,
            })
        }
    }
}

fn mark_current_worker_detached(leaked: &Arc<AtomicUsize>) {
    let mut det = WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(flag) = det.take() {
        if !flag.swap(true, Ordering::AcqRel) {
            leaked.fetch_add(1, Ordering::AcqRel);
        }
    }
}

fn dispatch_worker_job(job: Job, until: Instant) -> Result<Arc<AtomicBool>, String> {
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);
    let wrapped: Job = Box::new(move |tools| {
        job(tools);
        done_flag.store(true, Ordering::Release);
    });
    let mut slot = lock_worker();
    let leaked = leaked_counter(&mut slot);

    let prev_hung = slot
        .in_flight_done
        .as_ref()
        .is_some_and(|d| !d.load(Ordering::Acquire))
        && slot
            .in_flight_until
            .is_some_and(|deadline| Instant::now() > deadline);
    if prev_hung && leaked.load(Ordering::Acquire) < MAX_LEAKED_WORKERS {
        slot.sender = None;
        slot.in_flight_done = None;
        slot.in_flight_until = None;
        mark_current_worker_detached(&leaked);
    }
    if slot.sender.is_none() {
        let handle = spawn_worker(Arc::clone(&leaked))?;
        *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
        slot.sender = Some(handle.sender);
    }
    match slot.sender.as_ref().unwrap().try_send(wrapped) {
        Ok(()) => {
            slot.in_flight_done = Some(Arc::clone(&done));
            slot.in_flight_until = Some(until);
            Ok(done)
        }
        Err(mpsc::TrySendError::Full(rejected_job)) => {
            let expired = slot
                .in_flight_until
                .is_some_and(|deadline| Instant::now() > deadline);
            if expired && leaked.load(Ordering::Acquire) < MAX_LEAKED_WORKERS {
                mark_current_worker_detached(&leaked);
                let handle = spawn_worker(Arc::clone(&leaked))?;
                *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
                slot.sender = Some(handle.sender);
                if slot.sender.as_ref().unwrap().try_send(rejected_job).is_ok() {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    return Ok(done);
                }
            }
            Err("UIA 查询线程正忙（可能被无响应应用短暂阻塞）".into())
        }
        Err(mpsc::TrySendError::Disconnected(rejected_job)) => {
            *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = None;
            let handle = spawn_worker(Arc::clone(&leaked))?;
            *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
            slot.sender = Some(handle.sender);
            match slot.sender.as_ref().unwrap().try_send(rejected_job) {
                Ok(()) => {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    Ok(done)
                }
                Err(_) => {
                    slot.sender = None;
                    Err("UIA 线程已退出".into())
                }
            }
        }
    }
}

pub(super) enum PendingQuery {
    Cached(Report),
    Async(mpsc::Receiver<Result<Report, String>>, Instant),
}

impl PendingQuery {
    pub(super) fn wait(self) -> Result<Report, String> {
        match self {
            PendingQuery::Cached(rep) => Ok(rep),
            PendingQuery::Async(rx, until) => {
                let timeout = until.saturating_duration_since(Instant::now());
                rx.recv_timeout(timeout)
                    .map_err(|e| format!("UIA 查询超时未完成：{e}"))?
            }
        }
    }
}

/// Reads the currently focused UIA element (fallback only when no post-action UIA report ran).
pub(super) fn focused_element() -> Option<FocusedInfo> {
    let until = Instant::now() + FOCUS_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |(automation, cache, _, _, _)| {
        if Instant::now() >= until {
            return;
        }
        let info = unsafe { query_focused(automation, cache) };
        let _ = tx.send(info);
    });
    if dispatch_worker_job(job, until).is_err() {
        return None;
    }
    rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

unsafe fn focused_info_from_cached(node: &IUIAutomationElement) -> FocusedInfo {
    let kind = node.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
    let role = node
        .CachedLocalizedControlType()
        .map(|v| v.to_string())
        .unwrap_or_default();
    let mut name = node
        .CachedName()
        .map(|v| v.to_string().trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Some(help) = node
            .GetCachedPropertyValue(UIA_HelpTextPropertyId)
            .ok()
            .and_then(|v| var_str(&v))
        {
            name = help;
        }
    }
    let enabled = node.CachedIsEnabled().map(|v| v.as_bool()).unwrap_or(true);
    let is_pwd = node.CachedIsPassword().map(|v| v.as_bool()).unwrap_or(false);
    let read_only = node
        .GetCachedPropertyValue(UIA_ValueIsReadOnlyPropertyId)
        .ok()
        .and_then(|v| var_bool(&v))
        .unwrap_or(false);
    let editable = enabled
        && !read_only
        && matches!(
            kind,
            UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId
        );
    let value = node
        .GetCachedPropertyValue(UIA_ValueValuePropertyId)
        .ok()
        .and_then(|v| var_str(&v))
        .map(|s| if is_pwd { "***".to_string() } else { s });
    let is_top_level_window = kind == UIA_WindowControlTypeId
        || role.eq_ignore_ascii_case("window")
        || role == "窗口";
    FocusedInfo {
        role,
        name: name.chars().take(100).collect(),
        value,
        editable,
        is_top_level_window,
    }
}

unsafe fn query_focused(
    automation: &IUIAutomation2,
    cache: &IUIAutomationCacheRequest,
) -> Option<FocusedInfo> {
    let _ = automation.SetConnectionTimeout(FOCUS_DEADLINE.as_millis() as u32);
    let _ = automation.SetTransactionTimeout(FOCUS_DEADLINE.as_millis() as u32);
    let node = automation.GetFocusedElementBuildCache(cache).ok()?;
    Some(focused_info_from_cached(&node))
}

fn start_query(
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
) -> Result<PendingQuery, String> {
    let filter_owned = filter.map(str::to_owned);
    let cache_key = TreeCacheKey {
        hwnd,
        depth,
        max_items,
        filter: filter_owned.clone(),
        interactive_only,
    };
    let win_sig = current_window_sig(hwnd);
    let focus_ver = FOCUS_EVENT_VERSION.load(Ordering::Acquire);
    let manual_epoch = MANUAL_CACHE_EPOCH.load(Ordering::Acquire);
    if let Some(sig) = win_sig {
        let cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = cache.get(&cache_key) {
            if cache_entry_valid(entry, sig, focus_ver, manual_epoch, Instant::now()) {
                let mut reused = entry.report.clone();
                reused.elapsed_ms = 0;
                return Ok(PendingQuery::Cached(reused));
            }
        }
    }

    // Wake lazy Chromium / Electron accessibility trees once per window before querying UIA.
    super::privilege::wake_electron_accessibility(hwnd);

    let until = Instant::now() + deadline + Duration::from_millis(120);
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        let remaining = until.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let res = query(
                tools,
                hwnd,
                depth,
                max_items,
                filter_owned.as_deref(),
                deadline.min(remaining),
                visit_limit,
                interactive_only,
            );
            if let (Ok(ref rep), Some(sig)) = (&res, win_sig) {
                // Only cache healthy non-empty / non-failed reports.
                if rep.truncated_by != Some("queryFailed") {
                    let mut cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
                    if cache.len() >= TREE_CACHE_MAX_ENTRIES {
                        cache.clear();
                    }
                    cache.insert(
                        cache_key,
                        CachedTree {
                            win_sig: sig,
                            focus_ver,
                            manual_epoch,
                            cached_at: Instant::now(),
                            report: rep.clone(),
                        },
                    );
                }
            }
            let _ = tx.send(res);
        }
    });
    dispatch_worker_job(job, until)?;
    Ok(PendingQuery::Async(rx, until))
}

// ───────────────────── Wave B1: Semantic Direct Action Engine ─────────────────────

/// Pure planner deciding whether a semantic UIA pattern can handle `op` on a control with `patterns`.
pub(super) fn semantic_pattern_supported(patterns: u8, op: &SemanticOp) -> bool {
    match op {
        SemanticOp::Click => (patterns & (PAT_INVOKE | PAT_TOGGLE | PAT_SELECT | PAT_EXPAND)) != 0,
        SemanticOp::Toggle => (patterns & PAT_TOGGLE) != 0,
        SemanticOp::Select => (patterns & PAT_SELECT) != 0,
        SemanticOp::SetValue { .. } => (patterns & PAT_VALUE) != 0,
        SemanticOp::Scroll { .. } => (patterns & PAT_SCROLL) != 0,
    }
}

/// Attempts a 250ms-bounded UIA Semantic Direct Action with readback verification.
/// Never moves the cursor, never steals focus, never touches the clipboard.
/// Returns `SemanticOutcome::Fallback(reason)` whenever the control does not truly support the
/// pattern or readback verification shows no state change, so `mode="auto"` falls back seamlessly.
pub(super) fn perform_semantic_action(
    target: SemanticTarget,
    op: SemanticOp,
) -> SemanticOutcome {
    if !semantic_pattern_supported(target.patterns, &op) {
        return SemanticOutcome::Fallback("控件未声明对应 UIA Pattern".into());
    }
    invalidate_cache();
    let until = Instant::now() + SEMANTIC_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        if Instant::now() >= until {
            let _ = tx.send(SemanticOutcome::Fallback("语义动作排程超时".into()));
            return;
        }
        let outcome = unsafe { execute_semantic_on_worker(tools, &target, &op, until) };
        let _ = tx.send(outcome);
    });
    if let Err(e) = dispatch_worker_job(job, until) {
        return SemanticOutcome::Fallback(e);
    }
    rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| SemanticOutcome::Fallback("UIA 语义直调超时（250ms）".into()))
}

unsafe fn element_runtime_id(el: &IUIAutomationElement) -> Vec<i32> {
    let Ok(psa) = el.GetRuntimeId() else {
        return Vec::new();
    };
    if psa.is_null() {
        return Vec::new();
    }
    let out = read_i32_safearray(psa);
    let _ = SafeArrayDestroy(psa);
    out
}

unsafe fn read_i32_safearray(psa: *const windows::Win32::System::Com::SAFEARRAY) -> Vec<i32> {
    if psa.is_null() {
        return Vec::new();
    }
    let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) else {
        return Vec::new();
    };
    if ub < lb || (ub - lb) > 64 {
        return Vec::new();
    }
    let len = (ub - lb + 1) as usize;
    let mut data: *mut std::ffi::c_void = null_mut();
    if SafeArrayAccessData(psa, &mut data).is_err() || data.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts(data.cast::<i32>(), len);
    let vec = slice.to_vec();
    let _ = SafeArrayUnaccessData(psa);
    vec
}

unsafe fn var_runtime_id(v: &VARIANT) -> Vec<i32> {
    let vt = v.Anonymous.Anonymous.vt.0;
    if vt == (VT_ARRAY.0 | VT_I4.0) {
        let psa = v.Anonymous.Anonymous.Anonymous.parray;
        read_i32_safearray(psa)
    } else {
        Vec::new()
    }
}

unsafe fn locate_semantic_element(
    (automation, cache, walker, control_cond, _): &Tools,
    target: &SemanticTarget,
    until: Instant,
) -> Option<IUIAutomationElement> {
    let matches_target = |el: &IUIAutomationElement| -> bool {
        if !target.runtime_id.is_empty() && element_runtime_id(el) == target.runtime_id {
            return true;
        }
        let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
        let aid = el.CurrentAutomationId().map(|b| b.to_string()).unwrap_or_default();
        (!target.automation_id.is_empty() && aid == target.automation_id)
            || (!target.name.is_empty() && name.trim() == target.name)
    };

    // Fast path (~1-3ms): probe element directly under screen_pt (and up to 2 parents).
    if let Ok(mut el) = automation.ElementFromPoint(POINT {
        x: target.screen_pt.0,
        y: target.screen_pt.1,
    }) {
        for _ in 0..3 {
            if matches_target(&el) {
                return Some(el);
            }
            match walker.GetParentElement(&el) {
                Ok(parent) => el = parent,
                Err(_) => break,
            }
        }
    }

    if Instant::now() >= until || target.hwnd == 0 {
        return None;
    }

    // Occlusion-resistant path: locate inside `target.hwnd` by AutomationId, Name, or bounded RuntimeId walk.
    let root = automation
        .ElementFromHandle(UiaHwnd(target.hwnd as usize as _))
        .ok()?;
    if !target.automation_id.is_empty() {
        let val = VARIANT::from(target.automation_id.as_str());
        if let Ok(cond) = automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &val) {
            if let Ok(found) = root.FindFirst(TreeScope_Descendants, &cond) {
                if target.runtime_id.is_empty() || element_runtime_id(&found) == target.runtime_id {
                    return Some(found);
                }
            }
        }
    }
    if !target.runtime_id.is_empty() {
        let mut queue = VecDeque::new();
        queue.push_back((root, 0usize));
        let mut visited = 0usize;
        while let Some((node, depth)) = queue.pop_front() {
            visited += 1;
            if visited > 220 || Instant::now() >= until {
                break;
            }
            if depth > 0 {
                let rid = node
                    .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
                    .ok()
                    .map(|v| var_runtime_id(&v))
                    .unwrap_or_default();
                if rid == target.runtime_id {
                    return Some(node);
                }
            }
            if depth >= 8 {
                continue;
            }
            if let Ok(children) = node.FindAllBuildCache(TreeScope_Children, control_cond, cache) {
                let len = children.Length().unwrap_or(0).clamp(0, 64);
                for idx in 0..len {
                    if let Ok(child) = children.GetElement(idx) {
                        queue.push_back((child, depth + 1));
                    }
                }
            }
        }
    }
    None
}

unsafe fn execute_semantic_on_worker(
    tools: &Tools,
    target: &SemanticTarget,
    op: &SemanticOp,
    until: Instant,
) -> SemanticOutcome {
    let automation = &tools.0;
    let _ = automation.SetConnectionTimeout(180);
    let _ = automation.SetTransactionTimeout(180);

    let Some(el) = locate_semantic_element(tools, target, until) else {
        return SemanticOutcome::Fallback("未定位到目标 UIA 控件节点".into());
    };
    if el.CurrentIsEnabled().map(|b| !b.as_bool()).unwrap_or(false) {
        return SemanticOutcome::Fallback("目标控件处于禁用状态".into());
    }

    match op {
        SemanticOp::Toggle => {
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) else {
                return SemanticOutcome::Fallback("控件不支持 TogglePattern".into());
            };
            let before = pat.CurrentToggleState().ok();
            if let Err(e) = pat.Toggle() {
                return SemanticOutcome::Fallback(format!("TogglePattern 调用失败：{e}"));
            }
            let after = pat.CurrentToggleState().ok();
            if before.is_some() && after == before {
                return SemanticOutcome::Fallback("TogglePattern 回读状态未变化".into());
            }
            SemanticOutcome::Applied {
                method: "uia:TogglePattern",
                detail: format!("toggleState={after:?}"),
            }
        }
        SemanticOp::Select => {
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) else {
                return SemanticOutcome::Fallback("控件不支持 SelectionItemPattern".into());
            };
            if let Err(e) = pat.Select() {
                return SemanticOutcome::Fallback(format!("SelectionItemPattern 调用失败：{e}"));
            }
            let selected = pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false);
            if !selected {
                return SemanticOutcome::Fallback("SelectionItemPattern 回读未选中".into());
            }
            SemanticOutcome::Applied {
                method: "uia:SelectionItemPattern",
                detail: "selected=true".into(),
            }
        }
        SemanticOp::SetValue { text, clear } => {
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) else {
                return SemanticOutcome::Fallback("控件不支持 ValuePattern".into());
            };
            if pat.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                return SemanticOutcome::Fallback("ValuePattern 为只读".into());
            }
            let existing = pat.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
            let desired = if *clear || existing.is_empty() {
                text.clone()
            } else {
                format!("{existing}{text}")
            };
            if let Err(e) = pat.SetValue(&BSTR::from(desired.as_str())) {
                return SemanticOutcome::Fallback(format!("ValuePattern::SetValue 失败：{e}"));
            }
            let readback = pat.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
            if readback != desired {
                return SemanticOutcome::Fallback("ValuePattern 回读值不匹配（可能为假支持控件）".into());
            }
            SemanticOutcome::Applied {
                method: "uia:ValuePattern",
                detail: format!("len={}", desired.chars().count()),
            }
        }
        SemanticOp::Scroll { delta, horizontal } => {
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) else {
                return SemanticOutcome::Fallback("控件不支持 ScrollPattern".into());
            };
            let before = if *horizontal {
                pat.CurrentHorizontalScrollPercent().ok()
            } else {
                pat.CurrentVerticalScrollPercent().ok()
            };
            let steps = delta.unsigned_abs().clamp(1, 10);
            let amt = if *delta > 0 {
                if steps >= 5 { ScrollAmount_LargeIncrement } else { ScrollAmount_SmallIncrement }
            } else if steps >= 5 {
                ScrollAmount_LargeDecrement
            } else {
                ScrollAmount_SmallDecrement
            };
            let repeat = if steps >= 5 { (steps / 5).max(1) } else { steps };
            let (h_amt, v_amt) = if *horizontal {
                (amt, ScrollAmount_NoAmount)
            } else {
                (ScrollAmount_NoAmount, amt)
            };
            for _ in 0..repeat {
                if let Err(e) = pat.Scroll(h_amt, v_amt) {
                    return SemanticOutcome::Fallback(format!("ScrollPattern 调用失败：{e}"));
                }
            }
            let after = if *horizontal {
                pat.CurrentHorizontalScrollPercent().ok()
            } else {
                pat.CurrentVerticalScrollPercent().ok()
            };
            if let (Some(b), Some(a)) = (before, after) {
                if (a - b).abs() < 0.05 && a > 0.5 && a < 99.5 {
                    return SemanticOutcome::Fallback("ScrollPattern 回读滚动百分比未变化".into());
                }
            }
            SemanticOutcome::Applied {
                method: "uia:ScrollPattern",
                detail: format!("percent={after:?}"),
            }
        }
        SemanticOp::Click => {
            // Priority: Toggle (for CheckBox) -> Select (for Radio/Tab/ListItem) -> Invoke -> ExpandCollapse.
            let kind = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
            if kind == UIA_CheckBoxControlTypeId && (target.patterns & PAT_TOGGLE) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                    let before = pat.CurrentToggleState().ok();
                    if pat.Toggle().is_ok() {
                        let after = pat.CurrentToggleState().ok();
                        if before.is_none() || after != before {
                            return SemanticOutcome::Applied {
                                method: "uia:TogglePattern",
                                detail: format!("toggleState={after:?}"),
                            };
                        }
                    }
                }
            }
            if matches!(kind, UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId)
                && (target.patterns & PAT_SELECT) != 0
            {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                    if pat.Select().is_ok() && pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false) {
                        return SemanticOutcome::Applied {
                            method: "uia:SelectionItemPattern",
                            detail: "selected=true".into(),
                        };
                    }
                }
            }
            if (target.patterns & PAT_INVOKE) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                    if pat.Invoke().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:InvokePattern",
                            detail: "invoked".into(),
                        };
                    }
                }
            }
            if (target.patterns & PAT_EXPAND) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                    let before = pat.CurrentExpandCollapseState().ok();
                    let call = if before == Some(ExpandCollapseState_Expanded) {
                        pat.Collapse()
                    } else {
                        pat.Expand()
                    };
                    if call.is_ok() {
                        let after = pat.CurrentExpandCollapseState().ok();
                        if before.is_none() || after != before {
                            return SemanticOutcome::Applied {
                                method: "uia:ExpandCollapsePattern",
                                detail: format!("state={after:?}"),
                            };
                        }
                    }
                }
            }
            SemanticOutcome::Fallback("UIA 语义点击未生效，回退物理鼠标点击".into())
        }
    }
}

fn is_interactive_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_ButtonControlTypeId
            | UIA_EditControlTypeId
            | UIA_ComboBoxControlTypeId
            | UIA_CheckBoxControlTypeId
            | UIA_RadioButtonControlTypeId
            | UIA_HyperlinkControlTypeId
            | UIA_MenuItemControlTypeId
            | UIA_TabItemControlTypeId
            | UIA_ListItemControlTypeId
            | UIA_TreeItemControlTypeId
            | UIA_DataItemControlTypeId
            | UIA_SplitButtonControlTypeId
            | UIA_SliderControlTypeId
            | UIA_SpinnerControlTypeId
            | UIA_CalendarControlTypeId
    )
}

fn is_repetitive_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId
    )
}

/// Non-list structural containers safe for single-RPC `FindAllBuildCache(TreeScope_Children)`.
/// Includes `UIA_CustomControlTypeId` (heavily used by Electron/Qt/WeChat wrappers) while excluding
/// virtualized lists, trees, tables, grids, documents, and comboboxes.
fn is_non_list_container(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_WindowControlTypeId
            | UIA_PaneControlTypeId
            | UIA_ToolBarControlTypeId
            | UIA_MenuControlTypeId
            | UIA_MenuBarControlTypeId
            | UIA_TabControlTypeId
            | UIA_HeaderControlTypeId
            | UIA_GroupControlTypeId
            | UIA_TitleBarControlTypeId
            | UIA_StatusBarControlTypeId
            | UIA_CustomControlTypeId
    )
}

/// Container types whose own `IsOffscreen=true` must NOT blindly prune visible descendants
/// (common in Electron/Chromium, Qt, WPF, WeChat wrapper panes/groups/documents).
fn is_container_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    is_non_list_container(kind)
        || matches!(
            kind,
            UIA_DocumentControlTypeId
                | UIA_ListControlTypeId
                | UIA_TreeControlTypeId
                | UIA_TableControlTypeId
                | UIA_DataGridControlTypeId
                | UIA_ComboBoxControlTypeId
                | UIA_SplitButtonControlTypeId
        )
}

fn rects_intersect_expanded(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32), pad: i32) -> bool {
    if a.2 <= 0 || a.3 <= 0 || b.2 <= 0 || b.3 <= 0 {
        return true;
    }
    let (al, at, ar, ab) = (
        a.0 - pad,
        a.1 - pad,
        a.0.saturating_add(a.2) + pad,
        a.1.saturating_add(a.3) + pad,
    );
    let (bl, bt, br, bb) = (b.0, b.1, b.0.saturating_add(b.2), b.1.saturating_add(b.3));
    al < br && ar > bl && at < bb && ab > bt
}

fn should_prune_offscreen_node(
    is_offscreen: bool,
    kind: UIA_CONTROLTYPE_ID,
    rect_opt: Option<(i32, i32, i32, i32)>,
    win_rect: (i32, i32, i32, i32),
) -> bool {
    if !is_offscreen {
        return false;
    }
    if !is_container_kind(kind) {
        return true;
    }
    match rect_opt {
        Some(rect) => !rects_intersect_expanded(win_rect, rect, 32),
        None => false,
    }
}

fn should_break_repetitive_siblings(
    interactive_only: bool,
    has_filter: bool,
    child_kind: UIA_CONTROLTYPE_ID,
    repetitive_siblings: &mut usize,
) -> bool {
    if interactive_only && !has_filter && is_repetitive_kind(child_kind) {
        *repetitive_siblings += 1;
        *repetitive_siblings > FAST_REPETITIVE_SIBLING_CAP
    } else {
        false
    }
}

fn is_confirm_name(name: &str) -> bool {
    let low = name.to_lowercase();
    [
        "confirm", "apply", "ok", "okay", "save", "done", "submit", "确定", "确认", "应用", "保存",
        "完成", "提交",
    ]
    .iter()
    .any(|k| low == *k || low.contains(k))
}

fn var_bool(v: &VARIANT) -> Option<bool> {
    bool::try_from(v).ok()
}

fn var_i32(v: &VARIANT) -> Option<i32> {
    i32::try_from(v).ok()
}

fn var_f64(v: &VARIANT) -> Option<f64> {
    f64::try_from(v).ok()
}

fn var_str(v: &VARIANT) -> Option<String> {
    let s = BSTR::try_from(v).ok()?.to_string();
    let t = s.trim();
    (!t.is_empty()).then(|| t.chars().take(80).collect())
}

fn rect_contains(outer: (i32, i32, i32, i32), inner: (i32, i32, i32, i32)) -> bool {
    let cx = inner.0 + inner.2 / 2;
    let cy = inner.1 + inner.3 / 2;
    cx >= outer.0 && cx <= outer.0 + outer.2 && cy >= outer.1 && cy <= outer.1 + outer.3
}

fn near_duplicate_item(existing: &Item, candidate: &Item) -> bool {
    let (al, at, aw, ah) = existing.rect;
    let (bl, bt, bw, bh) = candidate.rect;
    let (ar, ab) = (al + aw, at + ah);
    let (br, bb) = (bl + bw, bt + bh);
    let close = (al - bl).abs() <= 3
        && (at - bt).abs() <= 3
        && (ar - br).abs() <= 3
        && (ab - bb).abs() <= 3;
    close && (existing.name == candidate.name || candidate.name.is_empty())
}

fn compute_outside_point(
    win_rect: (i32, i32, i32, i32),
    ov_rect: (i32, i32, i32, i32),
    items: &[Item],
) -> Option<(i32, i32)> {
    let (wl, wt, ww, wh) = win_rect;
    let (wr, wb) = (wl + ww, wt + wh);
    let (ol, ot, ow, oh) = ov_rect;
    let (or, ob) = (ol + ow, ot + oh);
    let candidates = [
        (ol - 28, ot + (oh / 4).min(40)),
        (ol - 28, ot + oh / 2),
        (or + 28, ot + (oh / 4).min(40)),
        (ol + ow / 2, ot - 28),
        (ol + ow / 2, ob + 28),
        (wl + 24, wt + 44),
        (wr - 24, wt + 44),
    ];
    for (x, y) in candidates {
        if x < wl + 8 || x > wr - 8 || y < wt + 36 || y > wb - 8 {
            continue;
        }
        if x >= ol - 6 && x <= or + 6 && y >= ot - 6 && y <= ob + 6 {
            continue;
        }
        let hits_control = items.iter().any(|it| {
            let (l, t, w, h) = it.rect;
            x >= l - 4 && x <= l + w + 4 && y >= t - 4 && y <= t + h + 4
        });
        if !hits_control {
            return Some((x, y));
        }
    }
    None
}

/// Discovers top-level popup menus (`#32768`, `ComboLBox`, `Xaml_WindowedPopupClass`), owned tool windows,
/// and popup dialogs strictly above `target_hwnd` in Win32 Z-order.
fn discover_popup_hwnds(
    target_hwnd: u32,
    win_rect: (i32, i32, i32, i32),
) -> Vec<(u32, &'static str, (i32, i32, i32, i32))> {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::*,
    };
    let target = target_hwnd as usize as HWND;
    if target.is_null() {
        return Vec::new();
    }
    let mut target_pid = 0u32;
    let win_area = (win_rect.2.max(0) as i64) * (win_rect.3.max(0) as i64);
    let mut out = Vec::new();
    unsafe {
        if GetWindowThreadProcessId(target, &mut target_pid) == 0 || target_pid == 0 {
            return out;
        }
        let mut cur = GetTopWindow(null_mut());
        for _ in 0..64 {
            if cur.is_null() || cur == target {
                break;
            }
            if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
                let mut cloaked = 0u32;
                let _ = DwmGetWindowAttribute(cur, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
                let mut affinity = 0u32;
                let excluded = GetWindowDisplayAffinity(cur, &mut affinity) != 0
                    && affinity == WDA_EXCLUDEFROMCAPTURE;
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                if cloaked == 0 && !excluded && (ex & WS_EX_TRANSPARENT) == 0 {
                    let mut class_buf = [0u16; 64];
                    let clen = GetClassNameW(cur, class_buf.as_mut_ptr(), class_buf.len() as i32);
                    let class = if clen > 0 {
                        String::from_utf16_lossy(&class_buf[..clen as usize])
                    } else {
                        String::new()
                    };
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(cur, &mut pid);
                    let mut rect = RECT::default();
                    let has_rect = DwmGetWindowAttribute(
                        cur,
                        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                        &mut rect as *mut _ as _,
                        std::mem::size_of::<RECT>() as u32,
                    ) >= 0
                        || GetWindowRect(cur, &mut rect) != 0;
                    if has_rect {
                        let w = rect.right.saturating_sub(rect.left);
                        let h = rect.bottom.saturating_sub(rect.top);
                        if w >= 40 && h >= 24 {
                            let is_sys_menu = matches!(
                                class.as_str(),
                                "#32768" | "ComboLBox" | "Xaml_WindowedPopupClass" | "PopupHost"
                            );
                            let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                            let owned = GetWindow(cur, GW_OWNER) == target;
                            let area = (w as i64) * (h as i64);
                            let same_proc_popup = pid == target_pid
                                && (owned
                                    || (style & WS_POPUP) != 0
                                    || (win_area > 0 && area < win_area * 92 / 100));
                            if is_sys_menu || same_proc_popup {
                                let kind = if is_sys_menu || class.to_ascii_lowercase().contains("menu") {
                                    "menu"
                                } else {
                                    "dialog"
                                };
                                out.push((cur as usize as u32, kind, (rect.left, rect.top, w, h)));
                            }
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }
    out
}

unsafe fn make_tools() -> Result<Tools, String> {
    let automation: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| format!("UIAutomation 不可用：{e}"))?;

    let cache = automation.CreateCacheRequest().map_err(|e| e.to_string())?;
    for prop in [
        UIA_NamePropertyId,
        UIA_AutomationIdPropertyId,
        UIA_HelpTextPropertyId,
        UIA_ControlTypePropertyId,
        UIA_LocalizedControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsPasswordPropertyId,
        UIA_IsKeyboardFocusablePropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_RuntimeIdPropertyId,
        UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId,
        UIA_IsTogglePatternAvailablePropertyId,
        UIA_IsSelectionItemPatternAvailablePropertyId,
        UIA_IsScrollPatternAvailablePropertyId,
        UIA_IsExpandCollapsePatternAvailablePropertyId,
        UIA_ValueValuePropertyId,
        UIA_ValueIsReadOnlyPropertyId,
        UIA_ToggleToggleStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_ScrollVerticallyScrollablePropertyId,
        UIA_ScrollVerticalScrollPercentPropertyId,
        UIA_ScrollVerticalViewSizePropertyId,
    ] {
        let _ = cache.AddProperty(prop);
    }

    let walker = automation.ControlViewWalker().map_err(|e| e.to_string())?;
    let control_cond = automation.ControlViewCondition().map_err(|e| e.to_string())?;

    // Wave C2: attach lightweight FocusChanged event handler to bump FOCUS_EVENT_VERSION automatically.
    let handler: IUIAutomationFocusChangedEventHandler = FocusVersionHandler.into();
    let registered = automation
        .AddFocusChangedEventHandler(None, &handler)
        .ok()
        .map(|()| handler);

    Ok((automation, cache, walker, control_cond, registered))
}

#[allow(clippy::too_many_arguments)]
fn query(
    (automation, cache, walker, control_cond, _): &Tools,
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
) -> Result<Report, String> {
    let started = Instant::now();
    unsafe {
        // Check Win32 visibility/iconic state instead of `root.CachedIsOffscreen()` which falsely
        // reports true on some multi-monitor/borderless/DirectUI windows.
        let sys_hwnd = hwnd as usize as windows_sys::Win32::Foundation::HWND;
        if windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(sys_hwnd) != 0
            || windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(sys_hwnd) == 0
        {
            return Err("窗口当前不可见（已最小化或被隐藏），先让它显示在桌面上再观察".into());
        }

        let timeout_ms = if interactive_only {
            deadline.as_millis().clamp(90, 140) as u32
        } else {
            deadline.as_millis().clamp(120, 320) as u32
        };
        let _ = automation.SetConnectionTimeout(timeout_ms);
        let _ = automation.SetTransactionTimeout(timeout_ms);

        let root = automation
            .ElementFromHandleBuildCache(UiaHwnd(hwnd as _), cache)
            .map_err(|e| format!("读不到该窗口的控件树：{e}"))?;
        let win_rect = root
            .CachedBoundingRectangle()
            .ok()
            .map(|r| {
                (
                    r.left,
                    r.top,
                    r.right.saturating_sub(r.left),
                    r.bottom.saturating_sub(r.top),
                )
            })
            .unwrap_or((0, 0, 0, 0));

        let filter_low = filter.map(str::to_lowercase);
        let mut report = Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited: 0,
            elapsed_ms: 0,
        };
        let mut best_overlay: Option<(&'static str, (i32, i32, i32, i32))> = None;
        let mut best_scroll: Option<(ScrollInfo, i64)> = None;
        let mut popup_rects: Vec<(i32, i32, i32, i32)> = Vec::new();

        // 1. Walk top-level popup menus / dialogs above `hwnd` first.
        for (pop_hwnd, pop_kind, pop_rect) in discover_popup_hwnds(hwnd, win_rect) {
            if let Ok(pop_root) = automation.ElementFromHandleBuildCache(UiaHwnd(pop_hwnd as _), cache) {
                let before_len = report.items.len();
                walk_bfs(
                    walker,
                    control_cond,
                    cache,
                    &pop_root,
                    depth.max(4),
                    max_items,
                    filter_low.as_deref(),
                    started,
                    deadline,
                    visit_limit,
                    interactive_only,
                    pop_rect,
                    &[],
                    &mut None,
                    &mut best_scroll,
                    &mut report,
                );
                if report.items.len() > before_len {
                    for item in &mut report.items[before_len..] {
                        item.in_overlay = true;
                    }
                    popup_rects.push(pop_rect);
                    if best_overlay.is_none() {
                        best_overlay = Some((pop_kind, pop_rect));
                    }
                }
            }
            if report.items.len() >= max_items || started.elapsed() > deadline {
                break;
            }
        }

        // 2. Walk main window control tree via iterative BFS.
        if report.items.len() < max_items && started.elapsed() <= deadline {
            walk_bfs(
                walker,
                control_cond,
                cache,
                &root,
                depth,
                max_items,
                filter_low.as_deref(),
                started,
                deadline,
                visit_limit,
                interactive_only,
                win_rect,
                &popup_rects,
                &mut best_overlay,
                &mut best_scroll,
                &mut report,
            );
        }

        // 3. Prioritize overlay controls first and compute outsidePoint.
        if let Some((kind, ov_rect)) = best_overlay {
            let mut has_confirm = false;
            for item in &mut report.items {
                if item.in_overlay || rect_contains(ov_rect, item.rect) {
                    item.in_overlay = true;
                    if !item.disabled
                        && matches!(item.kind, UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId)
                        && is_confirm_name(&item.name)
                    {
                        has_confirm = true;
                    }
                }
            }
            if report.items.iter().any(|i| i.in_overlay) {
                report.items.sort_by_key(|i| !i.in_overlay);
                let outside_point = compute_outside_point(win_rect, ov_rect, &report.items);
                report.overlay = Some(OverlayInfo {
                    kind,
                    rect: ov_rect,
                    has_confirm,
                    outside_point,
                });
            }
        }
        report.scroll = best_scroll.map(|(s, _)| s);
        report.elapsed_ms = started.elapsed().as_millis();
        Ok(report)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_bfs(
    walker: &IUIAutomationTreeWalker,
    control_cond: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    root: &IUIAutomationElement,
    max_depth: usize,
    max_items: usize,
    filter: Option<&str>,
    started: Instant,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
    win_rect: (i32, i32, i32, i32),
    occluding_popups: &[(i32, i32, i32, i32)],
    best_overlay: &mut Option<(&'static str, (i32, i32, i32, i32))>,
    best_scroll: &mut Option<(ScrollInfo, i64)>,
    report: &mut Report,
) {
    let mut queue = VecDeque::new();
    queue.push_back((root.clone(), 0usize));

    while let Some((node, level)) = queue.pop_front() {
        report.visited += 1;
        if report.visited > visit_limit {
            report.mark_truncated("visitLimit");
            return;
        }
        if started.elapsed() > deadline {
            report.mark_truncated("deadline");
            return;
        }

        // Capture cached `HasKeyboardFocus` in 0 extra RPCs, preferring deeper leaf controls over root window.
        if node.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false) {
            let info = focused_info_from_cached(&node);
            if report.focused.is_none() || (!info.is_top_level_window && level > 0) {
                report.focused = Some(info);
            }
        }

        let kind = node.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let rect_opt = node.CachedBoundingRectangle().ok().and_then(|r| {
            let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
            (w > 0 && h > 0).then_some((r.left, r.top, w, h))
        });
        let is_offscreen = node.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false);
        if should_prune_offscreen_node(is_offscreen, kind, rect_opt, win_rect) {
            continue;
        }

        if level > 0 && !is_offscreen {
            if let Some(rect) = rect_opt {
                let win_area = (win_rect.2 as i64) * (win_rect.3 as i64);
                let area = (rect.2 as i64) * (rect.3 as i64);
                if rect.2 >= 80 && rect.3 >= 48 && (win_area == 0 || area < win_area * 90 / 100) {
                    if kind == UIA_MenuControlTypeId {
                        *best_overlay = Some(("menu", rect));
                    } else if kind == UIA_WindowControlTypeId && best_overlay.is_none() {
                        *best_overlay = Some(("dialog", rect));
                    }
                }
            }
        }

        let scroll_state = read_scroll(&node);
        if !is_offscreen {
            if let (Some((pct, view_size)), Some(rect)) = (scroll_state, rect_opt) {
                let area = (rect.2 as i64) * (rect.3 as i64);
                if rect.2 >= 180 && rect.3 >= 140 && view_size < 96.0 && pct < 98.5 {
                    if best_scroll.as_ref().is_none_or(|(_, best_a)| area > *best_a) {
                        *best_scroll = Some((ScrollInfo { rect, percent: pct, view_size }, area));
                    }
                }
            }
        }

        if level > 0 && !is_offscreen {
            if let Some(item) = describe(&node, kind, rect_opt, scroll_state, level, filter, interactive_only) {
                let occluded_by_popup = occluding_popups.iter().any(|&pr| rect_contains(pr, item.rect));
                if !occluded_by_popup && !report.items.iter().any(|ex| near_duplicate_item(ex, &item)) {
                    report.items.push(item);
                    if report.items.len() >= max_items {
                        report.mark_truncated("itemLimit");
                        return;
                    }
                }
            }
        }

        if level >= max_depth {
            continue;
        }

        let mut repetitive_siblings = 0usize;
        if is_non_list_container(kind) {
            if let Ok(children) = node.FindAllBuildCache(TreeScope_Children, control_cond, cache) {
                let len = children.Length().unwrap_or(0).max(0);
                for idx in 0..len {
                    if started.elapsed() > deadline {
                        report.mark_truncated("deadline");
                        return;
                    }
                    let Ok(element) = children.GetElement(idx) else {
                        report.mark_truncated("queryFailed");
                        continue;
                    };
                    let child_kind = element.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
                    let child_rect = element.CachedBoundingRectangle().ok().and_then(|r| {
                        let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
                        (w > 0 && h > 0).then_some((r.left, r.top, w, h))
                    });
                    let child_offscreen = element.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false);
                    if should_prune_offscreen_node(child_offscreen, child_kind, child_rect, win_rect) {
                        continue;
                    }
                    if should_break_repetitive_siblings(
                        interactive_only,
                        filter.is_some(),
                        child_kind,
                        &mut repetitive_siblings,
                    ) {
                        break;
                    }
                    queue.push_back((element, level + 1));
                }
                continue;
            }
        }

        let mut child = match relative_cached(walker, cache, &node, true) {
            Some(child) => child,
            None => {
                report.mark_truncated("queryFailed");
                continue;
            }
        };
        while let Some(element) = child {
            if started.elapsed() > deadline {
                report.mark_truncated("deadline");
                return;
            }
            let child_kind = element.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
            let child_rect = element.CachedBoundingRectangle().ok().and_then(|r| {
                let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
                (w > 0 && h > 0).then_some((r.left, r.top, w, h))
            });
            let child_offscreen = element.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false);
            let prune = should_prune_offscreen_node(child_offscreen, child_kind, child_rect, win_rect);
            if !prune {
                if should_break_repetitive_siblings(
                    interactive_only,
                    filter.is_some(),
                    child_kind,
                    &mut repetitive_siblings,
                ) {
                    break;
                }
                let next_sibling = relative_cached(walker, cache, &element, false);
                queue.push_back((element, level + 1));
                child = match next_sibling {
                    Some(next) => next,
                    None => {
                        report.mark_truncated("queryFailed");
                        break;
                    }
                };
            } else {
                child = match relative_cached(walker, cache, &element, false) {
                    Some(next) => next,
                    None => {
                        report.mark_truncated("queryFailed");
                        break;
                    }
                };
            }
        }
    }
}

unsafe fn read_scroll(node: &IUIAutomationElement) -> Option<(f64, f64)> {
    let scrollable = node
        .GetCachedPropertyValue(UIA_ScrollVerticallyScrollablePropertyId)
        .ok()
        .and_then(|v| var_bool(&v))
        .unwrap_or(false);
    if !scrollable {
        return None;
    }
    let pct = node
        .GetCachedPropertyValue(UIA_ScrollVerticalScrollPercentPropertyId)
        .ok()
        .and_then(|v| var_f64(&v))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let view = node
        .GetCachedPropertyValue(UIA_ScrollVerticalViewSizePropertyId)
        .ok()
        .and_then(|v| var_f64(&v))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(100.0);
    Some((pct.clamp(0.0, 100.0), view.clamp(1.0, 100.0)))
}

unsafe fn read_cached_patterns(node: &IUIAutomationElement) -> u8 {
    let has = |prop: UIA_PROPERTY_ID| -> bool {
        node.GetCachedPropertyValue(prop)
            .ok()
            .and_then(|v| var_bool(&v))
            .unwrap_or(false)
    };
    let mut mask = 0u8;
    if has(UIA_IsInvokePatternAvailablePropertyId) { mask |= PAT_INVOKE; }
    if has(UIA_IsValuePatternAvailablePropertyId) { mask |= PAT_VALUE; }
    if has(UIA_IsTogglePatternAvailablePropertyId) { mask |= PAT_TOGGLE; }
    if has(UIA_IsSelectionItemPatternAvailablePropertyId) { mask |= PAT_SELECT; }
    if has(UIA_IsScrollPatternAvailablePropertyId) { mask |= PAT_SCROLL; }
    if has(UIA_IsExpandCollapsePatternAvailablePropertyId) { mask |= PAT_EXPAND; }
    mask
}

unsafe fn describe(
    node: &IUIAutomationElement,
    kind: UIA_CONTROLTYPE_ID,
    rect_opt: Option<(i32, i32, i32, i32)>,
    scroll: Option<(f64, f64)>,
    depth: usize,
    filter: Option<&str>,
    interactive_only: bool,
) -> Option<Item> {
    let rect = rect_opt?;
    if rect.2 < 4 || rect.3 < 4 {
        return None;
    }
    let mut name = node.CachedName().map(|v| v.to_string().trim().to_string()).unwrap_or_default();
    let automation_id = node
        .CachedAutomationId()
        .map(|v| v.to_string().trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Some(help) = node
            .GetCachedPropertyValue(UIA_HelpTextPropertyId)
            .ok()
            .and_then(|v| var_str(&v))
        {
            name = help;
        }
    }
    let focusable = node.CachedIsKeyboardFocusable().map(|v| v.as_bool()).unwrap_or(false);
    let patterns = read_cached_patterns(node);
    let invokable = (patterns & PAT_INVOKE) != 0;
    let interactive = is_interactive_kind(kind) || invokable;
    let icon_sized = rect.2 >= 10 && rect.3 >= 10 && rect.2 <= 120 && rect.3 <= 120;

    if interactive_only {
        if !interactive && scroll.is_none() && !(focusable && !name.is_empty()) {
            return None;
        }
        if name.is_empty()
            && automation_id.is_empty()
            && !matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId)
            && scroll.is_none()
            && !(icon_sized
                && (invokable
                    || matches!(
                        kind,
                        UIA_ButtonControlTypeId
                            | UIA_SplitButtonControlTypeId
                            | UIA_HyperlinkControlTypeId
                            | UIA_CheckBoxControlTypeId
                            | UIA_RadioButtonControlTypeId
                    )))
        {
            return None;
        }
    } else if name.is_empty()
        && automation_id.is_empty()
        && scroll.is_none()
        && !(icon_sized && invokable)
    {
        return None;
    }

    let role = node
        .CachedLocalizedControlType()
        .map(|v| v.to_string())
        .unwrap_or_default();
    if let Some(filter) = filter {
        if ![&name, &automation_id, &role]
            .iter()
            .any(|v| v.to_lowercase().contains(filter))
        {
            return None;
        }
    }

    let enabled = node.CachedIsEnabled().map(|v| v.as_bool()).unwrap_or(true);
    let disabled = !enabled;
    let is_pwd = node.CachedIsPassword().map(|v| v.as_bool()).unwrap_or(false);
    let read_only = node
        .GetCachedPropertyValue(UIA_ValueIsReadOnlyPropertyId)
        .ok()
        .and_then(|v| var_bool(&v))
        .unwrap_or(false);
    let editable = enabled
        && !read_only
        && matches!(
            kind,
            UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId
        );

    let value = if matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId) {
        node.GetCachedPropertyValue(UIA_ValueValuePropertyId)
            .ok()
            .and_then(|v| var_str(&v))
            .map(|s| if is_pwd { "***".to_string() } else { s })
    } else {
        None
    };

    let toggle = node
        .GetCachedPropertyValue(UIA_ToggleToggleStatePropertyId)
        .ok()
        .and_then(|v| var_i32(&v))
        .and_then(|s| match s {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        });
    let selected = node
        .GetCachedPropertyValue(UIA_SelectionItemIsSelectedPropertyId)
        .ok()
        .and_then(|v| var_bool(&v))
        .filter(|&b| b);
    let checked = toggle.or(selected);
    let runtime_id = node
        .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
        .ok()
        .map(|v| var_runtime_id(&v))
        .unwrap_or_default();

    Some(Item {
        kind,
        role,
        name: name.chars().take(100).collect(),
        automation_id,
        rect,
        depth,
        disabled,
        editable,
        checked,
        value,
        scroll,
        in_overlay: false,
        runtime_id,
        patterns,
    })
}

unsafe fn relative_cached(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
    first: bool,
) -> Option<Option<IUIAutomationElement>> {
    let mut raw = null_mut();
    let call = if first {
        walker.vtable().GetFirstChildElementBuildCache
    } else {
        walker.vtable().GetNextSiblingElementBuildCache
    };
    call(walker.as_raw(), node.as_raw(), cache.as_raw(), &mut raw)
        .ok()
        .ok()?;
    Some((!raw.is_null()).then(|| IUIAutomationElement::from_raw(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_the_first_reason() {
        let mut report = Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited: 0,
            elapsed_ms: 0,
        };
        report.mark_truncated("itemLimit");
        report.mark_truncated("deadline");
        assert!(report.truncated);
        assert_eq!(report.truncated_by, Some("itemLimit"));
    }

    #[test]
    fn detached_worker_guard_decrements_leaked_counter_on_exit() {
        let leaked = Arc::new(AtomicUsize::new(0));
        let flag = Arc::new(AtomicBool::new(false));
        {
            let _guard = DetachedGuard {
                detached: Arc::clone(&flag),
                leaked: Arc::clone(&leaked),
            };
            // Simulate detaching a hung worker.
            if !flag.swap(true, Ordering::AcqRel) {
                leaked.fetch_add(1, Ordering::AcqRel);
            }
            assert_eq!(leaked.load(Ordering::Acquire), 1);
        }
        assert_eq!(leaked.load(Ordering::Acquire), 0, "counter must recover when hung worker exits");
    }

    #[test]
    fn semantic_pattern_gating_and_fallback_work_deterministically() {
        assert!(semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Toggle));
        assert!(!semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Toggle));
        assert!(semantic_pattern_supported(PAT_VALUE, &SemanticOp::SetValue { text: "hi".into(), clear: true }));
        assert!(!semantic_pattern_supported(PAT_INVOKE, &SemanticOp::SetValue { text: "hi".into(), clear: true }));
        assert!(semantic_pattern_supported(PAT_SELECT, &SemanticOp::Select));
        assert!(semantic_pattern_supported(PAT_SCROLL, &SemanticOp::Scroll { delta: 4, horizontal: false }));

        // Unsupported pattern falls back cleanly without blocking or panicking.
        let outcome = perform_semantic_action(
            SemanticTarget {
                hwnd: 0,
                runtime_id: vec![],
                name: "Canvas".into(),
                automation_id: String::new(),
                screen_pt: (0, 0),
                patterns: 0,
            },
            SemanticOp::Click,
        );
        assert!(matches!(outcome, SemanticOutcome::Fallback(_)));
    }

    #[test]
    fn versioned_tree_cache_invalidates_on_focus_epoch_window_or_ttl() {
        let t0 = Instant::now();
        let entry = CachedTree {
            win_sig: (0, 0, 1000, 700, 42),
            focus_ver: 5,
            manual_epoch: 10,
            cached_at: t0,
            report: Report {
                items: Vec::new(),
                overlay: None,
                scroll: None,
                focused: None,
                truncated: false,
                truncated_by: None,
                visited: 5,
                elapsed_ms: 12,
            },
        };
        assert!(cache_entry_valid(&entry, (0, 0, 1000, 700, 42), 5, 10, t0 + Duration::from_millis(200)));
        assert!(!cache_entry_valid(&entry, (10, 0, 1000, 700, 42), 5, 10, t0 + Duration::from_millis(50)));
        assert!(!cache_entry_valid(&entry, (0, 0, 1000, 700, 99), 5, 10, t0 + Duration::from_millis(50)));
        assert!(!cache_entry_valid(&entry, (0, 0, 1000, 700, 42), 6, 10, t0 + Duration::from_millis(50)));
        assert!(!cache_entry_valid(&entry, (0, 0, 1000, 700, 42), 5, 11, t0 + Duration::from_millis(50)));
        assert!(!cache_entry_valid(&entry, (0, 0, 1000, 700, 42), 5, 10, t0 + TREE_CACHE_TTL));
    }

    #[test]
    fn repetitive_siblings_break_at_cap_and_non_list_containers_exclude_lists() {
        assert!(is_non_list_container(UIA_WindowControlTypeId));
        assert!(is_non_list_container(UIA_PaneControlTypeId));
        assert!(is_non_list_container(UIA_ToolBarControlTypeId));
        assert!(is_non_list_container(UIA_MenuControlTypeId));
        assert!(is_non_list_container(UIA_CustomControlTypeId));
        assert!(!is_non_list_container(UIA_ListControlTypeId));
        assert!(!is_non_list_container(UIA_TableControlTypeId));
        assert!(!is_non_list_container(UIA_TreeControlTypeId));
        assert!(!is_non_list_container(UIA_DataGridControlTypeId));

        let mut count = 0;
        for _ in 0..FAST_REPETITIVE_SIBLING_CAP {
            assert!(!should_break_repetitive_siblings(true, false, UIA_ListItemControlTypeId, &mut count));
        }
        assert!(should_break_repetitive_siblings(true, false, UIA_ListItemControlTypeId, &mut count));
        let mut filtered = 0;
        for _ in 0..50 {
            assert!(!should_break_repetitive_siblings(true, true, UIA_ListItemControlTypeId, &mut filtered));
        }
    }

    #[test]
    fn offscreen_containers_inside_window_are_not_pruned_while_leaves_are() {
        let win = (0, 0, 1200, 800);
        assert!(should_prune_offscreen_node(true, UIA_ButtonControlTypeId, Some((100, 100, 80, 30)), win));
        assert!(!should_prune_offscreen_node(true, UIA_PaneControlTypeId, Some((0, 0, 1200, 800)), win));
        assert!(!should_prune_offscreen_node(true, UIA_GroupControlTypeId, None, win));
        assert!(should_prune_offscreen_node(true, UIA_PaneControlTypeId, Some((2500, 0, 400, 400)), win));
    }

    #[test]
    fn outside_point_avoids_overlay_and_existing_controls() {
        let win = (0, 0, 1200, 800);
        let ov = (400, 200, 300, 220);
        let pt = compute_outside_point(win, ov, &[]).expect("safe outside point");
        assert!(pt.0 < ov.0 || pt.0 > ov.0 + ov.2 || pt.1 < ov.1 || pt.1 > ov.1 + ov.3);
        assert!(pt.0 >= win.0 && pt.0 <= win.0 + win.2 && pt.1 >= win.1 && pt.1 <= win.1 + win.3);
    }

    #[test]
    #[ignore = "needs a real desktop: cargo test --lib uia_reads_a_real_window -- --ignored"]
    fn uia_reads_a_real_window() {
        let own = std::process::id();
        let target = xcap::Window::all().ok().and_then(|all| {
            all.into_iter().find(|w| {
                w.pid().ok() != Some(own)
                    && w.is_minimized().ok() == Some(false)
                    && w.width().ok().unwrap_or(0) > 200
                    && w.height().ok().unwrap_or(0) > 200
            })
        });
        let Some(window) = target else { return };
        let report = collect_fast(window.id().unwrap(), 60, None).expect("fast UIA query");
        assert!(report.visited > 1, "only the root was reachable");
        assert!(report.elapsed_ms < 1000, "query took {} ms", report.elapsed_ms);
    }
}
