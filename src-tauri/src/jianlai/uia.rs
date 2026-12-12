//! Fast batch-cached Windows UIAutomation observer + Semantic Direct Action engine (`WinBgEngine`) + Reactive Cache:
//! - Persistent PMv2-DPI MTA worker with `sync_channel(1)` + ready handshake + `IsHungAppWindow` fast-fail
//! - Self-healing leaked-worker counter via `Arc<AtomicUsize>` + exit `Drop` guard + 25ms cancellable waits
//! - Single-pass cached `HasKeyboardFocus` extraction + Win11 `PopupWindowSiteBridge` discovery
//! - R3 M1: `TREE_CACHE` keyed on `(win_sig, focus_ver, structure_seq, prop_seq, manual_epoch)` via `ReactiveUiBus`
//! - R3 M4 (`WinBgEngine`): Zero-cursor/zero-focus Semantic Direct Action (`Invoke`, `Value::SetValue`,
//!   `Toggle`, `SelectionItem`, `Scroll`, `ExpandCollapse`, auto-`ScrollItem::ScrollIntoView`, and
//!   `LegacyIAccessible::DoDefaultAction`), password-safe `SetValue`, HWND/PID/RuntimeId verification,
//!   1-RPC `not_offscreen` virtualized list batching, and 2–6ms `UIA_Document`-pruned browser overlay scanner.
#![allow(non_upper_case_globals)]
use serde_json::{json, Value};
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
            Variant::{VARIANT, VT_ARRAY, VT_BSTR, VT_I4},
        },
        UI::Accessibility::*,
    },
};

const DEFAULT_DEADLINE: Duration = Duration::from_millis(750);
const FAST_DEADLINE: Duration = Duration::from_millis(150);
const BROWSER_DOC_FAST_DEADLINE: Duration = Duration::from_millis(380);
const BROWSER_DOC_VISIT_LIMIT: usize = 1800;
const DOC_TRAILING_PORTAL_COUNT: usize = 6;
const FOCUS_DEADLINE: Duration = Duration::from_millis(85);
const SEMANTIC_DEADLINE: Duration = Duration::from_millis(260);
const WORKER_READY_TIMEOUT: Duration = Duration::from_millis(300);
/// An idle `nova-uia` worker retires after this long, releasing its COM apartment and
/// `FocusChanged` handler until the next query needs it.
const WORKER_IDLE_TTL: Duration = Duration::from_secs(45);
const VISIT_LIMIT: usize = 900;
const FAST_VISIT_LIMIT: usize = 480;
const FAST_MAX_DEPTH: usize = 9;
const FAST_REPETITIVE_SIBLING_CAP: usize = 24;
const MAX_LEAKED_WORKERS: usize = 4;
const TREE_CACHE_TTL: Duration = Duration::from_millis(1500);
const TREE_CACHE_MAX_ENTRIES: usize = 12;

/// Bitflags for cached UIA Pattern availability (fetched in 0 extra RPCs during batch walk).
pub(super) const PAT_INVOKE: u8 = 1 << 0;
pub(super) const PAT_VALUE: u8 = 1 << 1;
pub(super) const PAT_TOGGLE: u8 = 1 << 2;
pub(super) const PAT_SELECT: u8 = 1 << 3;
pub(super) const PAT_SCROLL: u8 = 1 << 4;
pub(super) const PAT_EXPAND: u8 = 1 << 5;
pub(super) const PAT_SCROLL_ITEM: u8 = 1 << 6;
pub(super) const PAT_LEGACY_IA: u8 = 1 << 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FocusedInfo {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub editable: bool,
    pub is_top_level_window: bool,
    #[allow(dead_code)]
    pub runtime_id: Vec<i32>,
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
    /// Optional column sort state (`"ascending"` | `"descending"`) on `HeaderItem` / `columnheader`.
    pub sort: Option<&'static str>,
    pub in_overlay: bool,
    /// Actual owning top-level HWND & PID (tracks popup menu HWND/PID accurately, `J10.2`).
    pub owner_hwnd: u32,
    pub owner_pid: u32,
    /// Cached UIA RuntimeId (`Vec<i32>`) for fast O(1)/bounded re-lookup in Semantic Direct Action.
    pub runtime_id: Vec<i32>,
    /// Bitmask of `PAT_*` availability cached during the batch traversal.
    pub patterns: u8,
    /// Plain `Button` (not `SplitButton`, no `PAT_EXPAND`, no `aria-haspopup` / `aria-expanded="true"`).
    pub is_plain_button: bool,
}

#[derive(Clone, Debug)]
pub(super) struct OverlayInfo {
    pub window_id: Option<u32>,
    pub kind: &'static str,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub surface_rect: (i32, i32, i32, i32),
    pub has_confirm: bool,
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

/// Request descriptor for Semantic Direct Action (`WinBgEngine` + foreground `mode="auto"|"semantic"`).
#[derive(Clone, Debug)]
pub(super) struct SemanticTarget {
    pub hwnd: u32,
    pub pid: Option<u32>,
    pub runtime_id: Vec<i32>,
    pub name: String,
    pub automation_id: String,
    pub screen_pt: (i32, i32),
    pub patterns: u8,
    /// `false` in `background: true` so `ElementFromPoint` NEVER probes an occluding foreground window!
    pub allow_point_probe: bool,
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
    Applied {
        method: &'static str,
        detail: String,
        /// `true` when state mutation was synchronously verified via UIA property readback (`J5.1`).
        verified: bool,
    },
    Fallback(String),
}

// ─────────────── Event-driven (`ReactiveUiBus` + `FocusChanged`) + TTL UIA tree cache ───────────────

static FOCUS_EVENT_VERSION: AtomicU64 = AtomicU64::new(1);
static MANUAL_CACHE_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, PartialEq, Eq, Hash)]
struct TreeCacheKey {
    hwnd: u32,
    focused_popup_hwnd: Option<u32>,
    depth: usize,
    max_items: usize,
    filter: Option<String>,
    interactive_only: bool,
    prune_web_document: bool,
}

#[derive(Clone)]
struct CachedTree {
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    bus_seqs: (u64, u64),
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

fn current_window_sig(hwnd: u32) -> Option<(i32, i32, u32, u32, u64)> {
    use std::hash::{Hash, Hasher};
    let info = super::privilege::window_info_fast(hwnd)?;
    if info.minimized {
        return None;
    }
    let wrect = (
        info.rect.0,
        info.rect.1,
        info.rect.2 as i32,
        info.rect.3 as i32,
    );
    let mut h = std::collections::hash_map::DefaultHasher::new();
    info.title.hash(&mut h);
    for (ph, _, _, prect) in discover_popup_hwnds(hwnd, wrect) {
        (ph, prect, super::reactive_bus::hwnd_seqs(ph)).hash(&mut h);
        for (rh, _, rrect) in super::privilege::discover_hosted_render_hwnds(ph, info.pid, prect) {
            (rh, rrect, super::reactive_bus::hwnd_seqs(rh)).hash(&mut h);
        }
    }
    for (rh, _, rrect) in super::privilege::discover_hosted_render_hwnds(hwnd, info.pid, wrect) {
        (rh, rrect, super::reactive_bus::hwnd_seqs(rh)).hash(&mut h);
    }
    Some((
        info.rect.0,
        info.rect.1,
        info.rect.2,
        info.rect.3,
        h.finish(),
    ))
}

fn cache_entry_valid(
    entry: &CachedTree,
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    bus_seqs: (u64, u64),
    manual_epoch: u64,
    now: Instant,
) -> bool {
    entry.win_sig == win_sig
        && entry.focus_ver == focus_ver
        && entry.bus_seqs == bus_seqs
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
    start_query(
        hwnd,
        depth,
        max_items,
        filter,
        DEFAULT_DEADLINE,
        VISIT_LIMIT,
        false,
    )?
    .wait()
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn collect_fast(
    hwnd: u32,
    max_items: usize,
    filter: Option<&str>,
) -> Result<Report, String> {
    start_fast(hwnd, max_items, filter)?.wait()
}

pub(super) fn start_fast(
    hwnd: u32,
    max_items: usize,
    filter: Option<&str>,
) -> Result<PendingQuery, String> {
    start_fast_with_popup(hwnd, None, max_items, filter)
}

pub(super) fn start_fast_with_popup(
    hwnd: u32,
    focused_popup: Option<super::privilege::ActivePopupWindow>,
    max_items: usize,
    filter: Option<&str>,
) -> Result<PendingQuery, String> {
    start_query_with_doc_mode(
        hwnd,
        focused_popup,
        FAST_MAX_DEPTH,
        max_items,
        filter,
        FAST_DEADLINE,
        FAST_VISIT_LIMIT,
        true,
        false,
    )
}

type Tools = (
    IUIAutomation2,
    IUIAutomationCacheRequest,
    IUIAutomationTreeWalker,
    IUIAutomationCondition,
    IUIAutomationCondition, // `not_offscreen_control_cond` for 1-RPC virtualized list batching (`J7.1`)
    Option<IUIAutomationFocusChangedEventHandler>,
);
type Job = Box<dyn FnOnce(&Tools) + Send>;

struct WorkerSlot {
    sender: Option<mpsc::SyncSender<Job>>,
    in_flight_done: Option<Arc<AtomicBool>>,
    in_flight_until: Option<Instant>,
    leaked_workers: Option<Arc<AtomicUsize>>,
    /// Identity of the worker currently owned by `sender`, so a retired worker never clears a
    /// successor's slot.
    worker_id: u64,
}

static WORKER: Mutex<WorkerSlot> = Mutex::new(WorkerSlot {
    sender: None,
    in_flight_done: None,
    in_flight_until: None,
    leaked_workers: None,
    worker_id: 0,
});

static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);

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
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    Some(n.saturating_sub(1))
                });
        }
    }
}

struct WorkerHandle {
    sender: mpsc::SyncSender<Job>,
    detached_flag: Arc<AtomicBool>,
}

static WORKER_DETACHED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Spawns a fresh `nova-uia` worker and installs it into `slot`. The bumped id makes any straggler
/// stand down at its idle timeout instead of clearing the new worker's slot.
fn restart_worker(slot: &mut WorkerSlot, leaked: &Arc<AtomicUsize>) -> Result<(), String> {
    // Forget the old worker's flag before spawning: a failed spawn must not leave a stale one.
    *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let worker_id = NEXT_WORKER_ID.fetch_add(1, Ordering::AcqRel);
    let handle = spawn_worker(worker_id, Arc::clone(leaked))?;
    slot.worker_id = worker_id;
    slot.sender = Some(handle.sender);
    *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
    Ok(())
}

fn spawn_worker(worker_id: u64, leaked: Arc<AtomicUsize>) -> Result<WorkerHandle, String> {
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
                    loop {
                        let job = match jobs.recv_timeout(WORKER_IDLE_TTL) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // Idle: release the COM apartment and the FocusChanged handler, but
                                // only when no job raced in after the receive timed out.
                                let mut slot = lock_worker();
                                match jobs.try_recv() {
                                    Ok(job) => {
                                        drop(slot);
                                        job(&tools);
                                        continue;
                                    }
                                    Err(mpsc::TryRecvError::Disconnected) => break,
                                    Err(mpsc::TryRecvError::Empty) => {}
                                }
                                if slot.worker_id == worker_id {
                                    slot.sender = None;
                                    slot.in_flight_done = None;
                                    slot.in_flight_until = None;
                                    *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) =
                                        None;
                                }
                                drop(slot);
                                // Anything captured before the worker went away is stale now.
                                FOCUS_EVENT_VERSION.fetch_add(1, Ordering::Release);
                                invalidate_cache();
                                break;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        };
                        job(&tools);
                    }
                    if let Some(ref handler) = tools.5 {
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
        Err(_) => Ok(WorkerHandle {
            sender: send,
            detached_flag,
        }),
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
        restart_worker(&mut slot, &leaked)?;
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
                restart_worker(&mut slot, &leaked)?;
                if slot.sender.as_ref().unwrap().try_send(rejected_job).is_ok() {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    return Ok(done);
                }
            }
            Err("UIA 查询线程正忙（可能被无响应应用短暂阻塞）".into())
        }
        Err(mpsc::TrySendError::Disconnected(rejected_job)) => {
            restart_worker(&mut slot, &leaked)?;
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
        self.wait_before(None)
    }
    pub(super) fn wait_before(self, deadline: Option<Instant>) -> Result<Report, String> {
        const POST_CAPTURE_GRACE: Duration = Duration::from_millis(80);
        match self {
            PendingQuery::Cached(rep) => Ok(rep),
            PendingQuery::Async(rx, until) => {
                match rx.try_recv() {
                    Ok(res) => return res,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("UIA 查询通道已关闭".into());
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let eff_until = until.max(Instant::now() + POST_CAPTURE_GRACE);
                let eff_until = deadline.map_or(eff_until, |end| eff_until.min(end));
                loop {
                    if super::is_cancelled() {
                        return Err(super::CANCELLED.into());
                    }
                    if let Ok(res) = rx.try_recv() {
                        return res;
                    }
                    let rem = eff_until.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return if let Ok(res) = rx.try_recv() {
                            res
                        } else {
                            Err("UIA 查询超时未完成".into())
                        };
                    }
                    match rx.recv_timeout(rem.min(Duration::from_millis(25))) {
                        Ok(res) => return res,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err("UIA 查询通道已关闭".into())
                        }
                    }
                }
            }
        }
    }
}

fn recv_cancellable_until<T>(rx: &mpsc::Receiver<Option<T>>, until: Instant, step_ms: u64) -> Option<T> {
    loop {
        if super::is_cancelled() {
            return None;
        }
        if let Ok(val) = rx.try_recv() {
            return val;
        }
        let rem = until.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return rx.try_recv().ok().flatten();
        }
        match rx.recv_timeout(rem.min(Duration::from_millis(step_ms))) {
            Ok(val) => return val,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// Reads the currently focused UIA element (fallback only when no post-action UIA report ran).
pub(super) fn focused_element() -> Option<FocusedInfo> {
    let until = Instant::now() + FOCUS_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |(automation, cache, _, _, _, _)| {
        if Instant::now() < until {
            let _ = tx.send(unsafe { query_focused(automation, cache) });
        }
    });
    dispatch_worker_job(job, until).ok()?;
    recv_cancellable_until(&rx, until, 25)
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
        // Distinguish a genuine empty edit from an unsupported UIA property.
        // Keep whitespace for the input readback comparison.
        .filter(|v| v.Anonymous.Anonymous.vt == VT_BSTR)
        .and_then(|v| BSTR::try_from(&v).ok())
        .map(|s| if is_pwd { "***".to_string() } else { s.to_string().chars().take(240).collect() });
    let is_top_level_window = kind == UIA_WindowControlTypeId
        || role.eq_ignore_ascii_case("window")
        || role == "窗口";
    FocusedInfo {
        role,
        name: name.chars().take(100).collect(),
        value,
        editable,
        is_top_level_window,
        runtime_id: node.GetCachedPropertyValue(UIA_RuntimeIdPropertyId).ok().map(|v| var_runtime_id(&v)).unwrap_or_default(),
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

/// Computes a non-zero fingerprint for a focused `UIA_Document` (`(name, value/URL)`), or `0`
/// when focus is not on a document. Used to invalidate `RENDER_COLD_PROBED` immediately whenever
/// an existing popup mounts or navigates an embedded WebView (e.g. clicking 🔍 -> `SearchEmotion`).
pub(super) fn focused_document_signature(focused: Option<&FocusedInfo>) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some(f) = focused else {
        return 0;
    };
    let is_doc = f.role == "文档" || f.role.eq_ignore_ascii_case("document");
    if !is_doc {
        return 0;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    f.name.hash(&mut h);
    f.value.hash(&mut h);
    let sig = h.finish();
    if sig == 0 {
        1
    } else {
        sig
    }
}

/// Pure policy deciding whether `walk_bfs` should prune `UIA_DocumentControlTypeId` on a browser HWND.
/// We ONLY prune web documents when:
/// 1) `exe_stem` is a browser executable (excluding Firefox, which never loads Nova Chrome Extension), AND
/// 2) Nova's browser extension is actively connected IN THAT SPECIFIC BROWSER (`is_browser_exe_connected`), AND
/// 3) The current window title / URL is NOT an extension-restricted internal or Web Store page
///    (`chrome://extensions`, `edge://extensions`, `chrome://settings`, `about:`, Web Store, etc.).
pub(super) fn should_prune_browser_document(exe_stem: &str, title_or_url: &str) -> bool {
    let norm = crate::browser::ext_ws::normalize_exe_stem(exe_stem);
    if !super::privilege::is_browser_exe_stem(&norm) || norm == "firefox" {
        return false;
    }
    crate::browser::ext_ws::is_browser_window_controllable(&norm, title_or_url).unwrap_or_else(
        || {
            should_prune_browser_document_with(
                &norm,
                title_or_url,
                crate::browser::ext_ws::is_browser_exe_connected,
            )
        },
    )
}

pub(super) fn should_prune_browser_document_for_hwnd(
    hwnd: u32,
    exe_stem: &str,
    title_or_url: &str,
) -> bool {
    if hwnd != 0 && super::is_browser_hwnd_engaged_in_context(hwnd) {
        return false;
    }
    should_prune_browser_document(exe_stem, title_or_url)
}

pub(super) fn should_prune_browser_document_with<F>(
    exe_stem: &str,
    title_or_url: &str,
    is_exe_connected: F,
) -> bool
where
    F: FnOnce(&str) -> bool,
{
    let norm = crate::browser::ext_ws::normalize_exe_stem(exe_stem);
    super::privilege::is_browser_exe_stem(&norm)
        && norm != "firefox"
        && is_exe_connected(&norm)
        && !super::privilege::is_extension_restricted_browser_page(title_or_url)
}

/// Tracks deferred `UIA_DocumentControlTypeId` subtrees while `prune_web_document` is tentatively
/// `true` during level-order BFS. In Chromium's Views tree, `ContentsWebView -> WebView -> Document`
/// (depth 4–5) can be visited BEFORE `TopContainerView -> ToolbarView -> LocationBarView -> Omnibox`
/// (`UIA_EditControlTypeId`, depth 5–6). Buffering skipped documents and replaying them onto the BFS
/// queue as soon as Omnibox reveals a restricted URL (`chrome://flags`, `chrome://inspect`,
/// `chrome-extension://...`, etc.) makes WebUI unlocking 100% order-independent!
struct DocPruneState<T> {
    prune_web_document: bool,
    allow_unlock: bool,
    deferred_docs: Vec<(T, usize)>,
}

impl<T> DocPruneState<T> {
    fn new(prune_web_document: bool, allow_unlock: bool) -> Self {
        Self {
            prune_web_document,
            allow_unlock: prune_web_document && allow_unlock,
            deferred_docs: Vec::new(),
        }
    }

    #[inline]
    fn can_unlock(&self) -> bool {
        self.prune_web_document && self.allow_unlock
    }

    /// Returns `true` when `doc` should be skipped right now (deferring up to 8 documents if unlockable).
    fn should_defer_or_prune_doc(&mut self, doc: T, level: usize) -> bool {
        if !self.prune_web_document {
            return false;
        }
        if self.allow_unlock && self.deferred_docs.len() < 8 {
            self.deferred_docs.push((doc, level));
        }
        true
    }

    /// Flips `prune_web_document = false` and drains any buffered `(doc, level)` pairs for BFS replay.
    fn unlock(&mut self) -> Vec<(T, usize)> {
        if !self.can_unlock() {
            return Vec::new();
        }
        self.prune_web_document = false;
        self.allow_unlock = false;
        std::mem::take(&mut self.deferred_docs)
    }
}

pub(super) fn start_query(
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
) -> Result<PendingQuery, String> {
    start_query_with_doc_mode(
        hwnd,
        None,
        depth,
        max_items,
        filter,
        deadline,
        visit_limit,
        interactive_only,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn start_query_with_doc_mode(
    hwnd: u32,
    focused_popup: Option<super::privilege::ActivePopupWindow>,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
    force_prune_web_document: bool,
) -> Result<PendingQuery, String> {
    if hwnd == 0 {
        return Err("无效窗口句柄".into());
    }
    if super::privilege::is_window_hung(hwnd) {
        return Err("目标窗口当前无响应（挂起），跳过 UIA 控件树查询".into());
    }
    let win_info = super::privilege::window_info_fast(hwnd);
    let is_browser = win_info
        .as_ref()
        .is_some_and(|info| super::privilege::is_browser_exe_stem(&info.exe_stem));
    let prune_web_document = if force_prune_web_document {
        is_browser
    } else {
        let (exe_stem, title) = win_info
            .as_ref()
            .map(|i| (i.exe_stem.as_str(), i.title.as_str()))
            .unwrap_or_default();
        should_prune_browser_document_for_hwnd(hwnd, exe_stem, title)
    };
    // Chromium WebUI (`chrome://extensions` Shadow DOM) and rich SPA/DataGrid trees nest `UIA_Document`
    // at depth 5–6 and controls/checkboxes at depth 12–17: widen depth & budget when walking browser DOM!
    let (eff_depth, eff_visit_limit, eff_deadline) = if is_browser && !prune_web_document {
        (
            depth.max(18),
            visit_limit.max(BROWSER_DOC_VISIT_LIMIT),
            deadline.max(BROWSER_DOC_FAST_DEADLINE),
        )
    } else {
        (depth, visit_limit, deadline)
    };

    let filter_owned = filter.map(str::to_owned);
    let cache_key = TreeCacheKey {
        hwnd,
        focused_popup_hwnd: focused_popup.map(|p| p.window_id),
        depth: eff_depth,
        max_items,
        filter: filter_owned.clone(),
        interactive_only,
        prune_web_document,
    };
    let win_sig = current_window_sig(hwnd);
    let focus_ver = FOCUS_EVENT_VERSION.load(Ordering::Acquire);
    let bus_seqs = super::reactive_bus::hwnd_seqs(hwnd);
    let manual_epoch = MANUAL_CACHE_EPOCH.load(Ordering::Acquire);
    if let Some(sig) = win_sig {
        let cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = cache.get(&cache_key) {
            if cache_entry_valid(entry, sig, focus_ver, bus_seqs, manual_epoch, Instant::now()) {
                let mut reused = entry.report.clone();
                reused.elapsed_ms = 0;
                return Ok(PendingQuery::Cached(reused));
            }
        }
    }

    // Wake lazy Electron / Chromium / embedded WebView accessibility trees (`allow_browser = !prune_web_document`
    // so non-extension-controlled apps, popups, `chrome://extensions`, and unconnected browsers expose DOM controls!).
    let _ = super::privilege::wake_hosted_render_surfaces(hwnd, !prune_web_document, false);

    let allow_doc_unlock = is_browser && !force_prune_web_document;
    let until_pad = if !prune_web_document || allow_doc_unlock {
        Duration::from_millis(240)
    } else {
        Duration::from_millis(120)
    };
    let until = Instant::now() + eff_deadline + until_pad;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        let remaining = until.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let res = query(
                tools,
                hwnd,
                focused_popup,
                eff_depth,
                max_items,
                filter_owned.as_deref(),
                eff_deadline.min(remaining),
                remaining,
                eff_visit_limit,
                interactive_only,
                prune_web_document,
                allow_doc_unlock,
            );
            if let (Ok(ref rep), Some(sig)) = (&res, win_sig) {
                if rep.truncated_by != Some("queryFailed") {
                    let mut cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
                    if cache.len() >= TREE_CACHE_MAX_ENTRIES {
                        if let Some((oldest_k, _)) =
                            cache.iter().min_by_key(|(_, v)| v.cached_at)
                        {
                            let k = oldest_k.clone();
                            cache.remove(&k);
                        }
                    }
                    cache.insert(
                        cache_key,
                        CachedTree {
                            win_sig: sig,
                            focus_ver,
                            bus_seqs,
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

// ───────────────────── Semantic Direct Action Engine (`WinBgEngine` + Foreground) ─────────────────────

/// Pure planner deciding whether a semantic UIA pattern can handle `op` on a control with `patterns`.
/// When `patterns == 0` AND `allow_coord_search` is true (e.g. `background: true` coordinate click),
/// the worker still probes inside `target.hwnd` before reporting `control_lacks_semantic_pattern`.
pub(super) fn semantic_pattern_supported(patterns: u8, op: &SemanticOp) -> bool {
    match op {
        SemanticOp::Click => {
            (patterns & (PAT_INVOKE | PAT_TOGGLE | PAT_SELECT | PAT_EXPAND | PAT_LEGACY_IA)) != 0
        }
        SemanticOp::Toggle => (patterns & (PAT_TOGGLE | PAT_LEGACY_IA)) != 0,
        SemanticOp::Select => (patterns & (PAT_SELECT | PAT_LEGACY_IA)) != 0,
        SemanticOp::SetValue { .. } => (patterns & PAT_VALUE) != 0,
        SemanticOp::Scroll { .. } => (patterns & PAT_SCROLL) != 0,
    }
}

/// Attempts a 260ms-bounded UIA Semantic Direct Action with readback verification.
/// Never moves the cursor, never steals focus, never touches the clipboard.
pub(super) fn perform_semantic_action(
    target: SemanticTarget,
    op: SemanticOp,
) -> SemanticOutcome {
    perform_semantic_action_ex(target, op, false)
}

pub(super) fn perform_semantic_action_ex(
    target: SemanticTarget,
    op: SemanticOp,
    search_by_coord_if_unbound: bool,
) -> SemanticOutcome {
    if !search_by_coord_if_unbound && !semantic_pattern_supported(target.patterns, &op) {
        return SemanticOutcome::Fallback("control_lacks_semantic_pattern".into());
    }
    if target.hwnd != 0 && super::privilege::is_window_hung(target.hwnd) {
        return SemanticOutcome::Fallback("目标窗口无响应（挂起）".into());
    }
    invalidate_cache();
    let until = Instant::now() + SEMANTIC_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        if Instant::now() >= until {
            let _ = tx.send(SemanticOutcome::Fallback("语义动作排程超时".into()));
            return;
        }
        let outcome =
            unsafe { execute_semantic_on_worker(tools, &target, &op, search_by_coord_if_unbound, until) };
        let _ = tx.send(outcome);
    });
    if let Err(e) = dispatch_worker_job(job, until) {
        return SemanticOutcome::Fallback(e);
    }
    loop {
        if super::is_cancelled() {
            return SemanticOutcome::Fallback(super::CANCELLED.into());
        }
        let rem = until.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return SemanticOutcome::Fallback("UIA 语义直调超时（260ms）".into());
        }
        match rx.recv_timeout(rem.min(Duration::from_millis(25))) {
            Ok(outcome) => return outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return SemanticOutcome::Fallback("UIA 语义通道断开".into())
            }
        }
    }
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
    if ub < lb || (ub as i64 - lb as i64) > 64 {
        return Vec::new();
    }
    let len = (ub as i64 - lb as i64 + 1) as usize;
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

/// Pure identity predicate verifying an `ElementFromPoint` candidate against `SemanticTarget` (`J2.2`):
/// 1) Rejects foreign windows (`pid != target.pid` and `root_hwnd != target.hwnd`);
/// 2) Rejects distinct non-empty `RuntimeId`s so duplicate-named `"确定"`/`"删除"` rows NEVER collide!
pub(super) fn point_element_matches_target(
    target: &SemanticTarget,
    el_root_hwnd: u32,
    el_pid: u32,
    el_runtime_id: &[i32],
    el_automation_id: &str,
    el_name: &str,
) -> bool {
    if target.hwnd != 0 && el_root_hwnd != 0 && el_root_hwnd != target.hwnd {
        let same_pid = target.pid.is_some_and(|p| p != 0 && p == el_pid);
        if !same_pid {
            return false;
        }
    } else if let Some(tp) = target.pid.filter(|&p| p != 0) {
        if el_pid != 0 && el_pid != tp {
            return false;
        }
    }
    if !target.runtime_id.is_empty() && !el_runtime_id.is_empty() {
        return el_runtime_id == target.runtime_id.as_slice();
    }
    let raw_target_name = strip_contextual_in_suffix(&target.name);
    (!target.automation_id.is_empty() && el_automation_id == target.automation_id)
        || (!target.name.is_empty()
            && (el_name.trim() == target.name || el_name.trim() == raw_target_name))
}

pub(super) fn strip_contextual_in_suffix(name: &str) -> &str {
    if let Some((head, tail)) = name.rsplit_once(" (in: ") {
        if tail.ends_with(')') && !head.trim().is_empty() {
            return head.trim();
        }
    }
    name.trim()
}

pub(super) fn normalize_line_endings(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

unsafe fn locate_semantic_element(
    (automation, cache, walker, control_cond, _, _): &Tools,
    target: &SemanticTarget,
    search_by_coord_if_unbound: bool,
    op: &SemanticOp,
    until: Instant,
) -> Option<(IUIAutomationElement, u8)> {
    // 1. Fast foreground point probe (`~1-3ms`), strictly skipped in `background: true` (`!allow_point_probe`)
    //    and guarded against cross-window & duplicate-name `RuntimeId` collisions (`J2.2`).
    if target.allow_point_probe {
        if let Ok(mut el) = automation.ElementFromPoint(POINT {
            x: target.screen_pt.0,
            y: target.screen_pt.1,
        }) {
            let el_pid = el.CurrentProcessId().unwrap_or(0).max(0) as u32;
            let el_hwnd = el
                .CurrentNativeWindowHandle()
                .ok()
                .map(|h| {
                    let raw = h.0 as windows_sys::Win32::Foundation::HWND;
                    if raw.is_null() {
                        0
                    } else {
                        let r = windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(
                            raw,
                            windows_sys::Win32::UI::WindowsAndMessaging::GA_ROOT,
                        );
                        (if r.is_null() { raw } else { r }) as usize as u32
                    }
                })
                .unwrap_or(0);
            for _ in 0..3 {
                let rid = element_runtime_id(&el);
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let aid = el
                    .CurrentAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                if point_element_matches_target(target, el_hwnd, el_pid, &rid, &aid, &name) {
                    return Some((el, target.patterns));
                }
                match walker.GetParentElement(&el) {
                    Ok(parent) => el = parent,
                    Err(_) => break,
                }
            }
        }
    }

    if Instant::now() >= until || target.hwnd == 0 {
        return None;
    }

    // 2. Occlusion-resistant / `background: true` lookup inside `target.hwnd` AND its owned popups!
    let mut candidate_roots: Vec<u32> = Vec::with_capacity(4);
    if let Some(info) = super::privilege::window_info_fast(target.hwnd) {
        for (pop_h, _, _, _) in discover_popup_hwnds(
            target.hwnd,
            (
                info.rect.0,
                info.rect.1,
                info.rect.2 as i32,
                info.rect.3 as i32,
            ),
        ) {
            if !candidate_roots.contains(&pop_h) {
                candidate_roots.push(pop_h);
            }
        }
    }
    if !candidate_roots.contains(&target.hwnd) {
        candidate_roots.push(target.hwnd);
    }

    for root_hwnd in candidate_roots {
        let Ok(root) = automation.ElementFromHandleBuildCache(UiaHwnd(root_hwnd as usize as _), cache)
        else {
            continue;
        };
        if !target.automation_id.is_empty() {
            let val = VARIANT::from(target.automation_id.as_str());
            if let Ok(cond) = automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &val) {
                if let Ok(found) = root.FindFirstBuildCache(TreeScope_Descendants, &cond, cache) {
                    if target.runtime_id.is_empty()
                        || element_runtime_id(&found) == target.runtime_id
                    {
                        let pats = target.patterns | read_cached_patterns(&found);
                        return Some((found, pats));
                    }
                }
            }
        }

        // Bounded BFS inside `root` for RuntimeId match, Name match, or background coordinate hit-test.
        let mut queue = VecDeque::new();
        queue.push_back((root, 0usize));
        let mut visited = 0usize;
        let mut best_coord_hit: Option<(IUIAutomationElement, u8, i64, usize)> = None;
        while let Some((node, depth)) = queue.pop_front() {
            visited += 1;
            if visited > 520 || Instant::now() >= until {
                break;
            }
            if depth > 0 {
                let pats = read_cached_patterns(&node);
                if !target.runtime_id.is_empty() {
                    let rid = node
                        .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
                        .ok()
                        .map(|v| var_runtime_id(&v))
                        .unwrap_or_default();
                    if rid == target.runtime_id {
                        return Some((node, target.patterns | pats));
                    }
                } else if !target.name.is_empty() {
                    let cname = node
                        .CachedName()
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    if cname.trim() == target.name && semantic_pattern_supported(pats, op) {
                        return Some((node, pats));
                    }
                } else if search_by_coord_if_unbound && semantic_pattern_supported(pats, op) {
                    if let Ok(r) = node.CachedBoundingRectangle() {
                        let (px, py) = target.screen_pt;
                        let w = r.right as i64 - r.left as i64;
                        let h = r.bottom as i64 - r.top as i64;
                        if w >= 4
                            && h >= 4
                            && px >= r.left
                            && px < r.right
                            && py >= r.top
                            && py < r.bottom
                        {
                            let area = w * h;
                            let better = best_coord_hit
                                .as_ref()
                                .is_none_or(|(_, _, ba, bd)| depth > *bd || area < *ba);
                            if better {
                                best_coord_hit = Some((node.clone(), pats, area, depth));
                            }
                        }
                    }
                }
            }
            if depth >= 15 {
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
        if let Some((hit_el, hit_pats, _, _)) = best_coord_hit {
            return Some((hit_el, hit_pats));
        }
    }
    None
}

unsafe fn execute_semantic_on_worker(
    tools: &Tools,
    target: &SemanticTarget,
    op: &SemanticOp,
    search_by_coord_if_unbound: bool,
    until: Instant,
) -> SemanticOutcome {
    let automation = &tools.0;
    let _ = automation.SetConnectionTimeout(180);
    let _ = automation.SetTransactionTimeout(180);

    let Some((el, eff_patterns)) =
        locate_semantic_element(tools, target, search_by_coord_if_unbound, op, until)
    else {
        return SemanticOutcome::Fallback(if search_by_coord_if_unbound {
            "control_lacks_semantic_pattern".into()
        } else {
            "未定位到目标 UIA 控件节点".into()
        });
    };
    if !semantic_pattern_supported(eff_patterns, op) {
        return SemanticOutcome::Fallback("control_lacks_semantic_pattern".into());
    }
    if el.CurrentIsEnabled().map(|b| !b.as_bool()).unwrap_or(false) {
        return SemanticOutcome::Fallback("目标控件处于禁用状态".into());
    }

    // R3 M4: Auto-scroll offscreen virtualized UIA items into view before actuating!
    if el.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
        if let Ok(si) =
            el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
        {
            let _ = si.ScrollIntoView();
        }
    }

    match op {
        SemanticOp::Toggle => {
            if let Ok(pat) =
                el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            {
                let before = pat.CurrentToggleState().ok();
                if let Err(e) = pat.Toggle() {
                    return SemanticOutcome::Fallback(format!("TogglePattern 调用失败：{e}"));
                }
                let mut after = pat.CurrentToggleState().ok();
                if before.is_some() && after == before {
                    for _ in 0..3 {
                        if Instant::now() >= until {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                        after = pat.CurrentToggleState().ok();
                        if after != before {
                            break;
                        }
                    }
                }
                let verified = before.is_none_or(|b| after != Some(b));
                // Once `pat.Toggle()` returned `Ok(())`, NEVER fall back to physical click
                // (which would toggle an async WebUI `<cr-toggle>` a second time back to OFF!).
                return SemanticOutcome::Applied {
                    method: "uia:TogglePattern",
                    detail: format!("toggleState={after:?}"),
                    verified,
                };
            }
            if (eff_patterns & PAT_LEGACY_IA) != 0 {
                if let Ok(leg) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                    UIA_LegacyIAccessiblePatternId,
                ) {
                    if leg.DoDefaultAction().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:LegacyIAccessible",
                            detail: "defaultAction".into(),
                            verified: false,
                        };
                    }
                }
            }
            SemanticOutcome::Fallback("control_lacks_semantic_pattern".into())
        }
        SemanticOp::Select => {
            if let Ok(pat) = el
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            {
                if let Err(e) = pat.Select() {
                    return SemanticOutcome::Fallback(format!(
                        "SelectionItemPattern 调用失败：{e}"
                    ));
                }
                let selected = pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false);
                if !selected {
                    return SemanticOutcome::Fallback("SelectionItemPattern 回读未选中".into());
                }
                return SemanticOutcome::Applied {
                    method: "uia:SelectionItemPattern",
                    detail: "selected=true".into(),
                    verified: true,
                };
            }
            if (eff_patterns & PAT_LEGACY_IA) != 0 {
                if let Ok(leg) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                    UIA_LegacyIAccessiblePatternId,
                ) {
                    if leg.DoDefaultAction().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:LegacyIAccessible",
                            detail: "defaultAction".into(),
                            verified: false,
                        };
                    }
                }
            }
            SemanticOutcome::Fallback("control_lacks_semantic_pattern".into())
        }
        SemanticOp::SetValue { text, clear } => {
            // J2.1: NEVER call ValuePattern::SetValue on password controls (`CurrentValue` masks/errors,
            // which previously caused physical fallback to paste a duplicate password!).
            if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                return SemanticOutcome::Fallback("密码输入框禁用 ValuePattern 直写".into());
            }
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            else {
                return SemanticOutcome::Fallback("control_lacks_semantic_pattern".into());
            };
            if pat.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                return SemanticOutcome::Fallback("ValuePattern 为只读".into());
            }
            let existing = pat
                .CurrentValue()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let desired = if *clear || existing.is_empty() {
                text.clone()
            } else {
                format!("{existing}{text}")
            };
            if let Err(e) = pat.SetValue(&BSTR::from(desired.as_str())) {
                return SemanticOutcome::Fallback(format!("ValuePattern::SetValue 失败：{e}"));
            }
            let readback = pat
                .CurrentValue()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let norm_read = normalize_line_endings(&readback);
            let norm_want = normalize_line_endings(&desired);
            if norm_read == norm_want {
                return SemanticOutcome::Applied {
                    method: "uia:ValuePattern",
                    detail: format!("len={}", desired.chars().count()),
                    verified: true,
                };
            }
            // If `SetValue` genuinely mutated the field (e.g. numeric formatting "100" -> "100.00" or maxLength),
            // do NOT return Fallback with the mutated text still inside (which would double-paste on `clear=false`)!
            if readback != existing && !text.is_empty() && norm_read.contains(normalize_line_endings(text).trim()) {
                return SemanticOutcome::Applied {
                    method: "uia:ValuePattern",
                    detail: format!("formatted_len={}", readback.chars().count()),
                    verified: true,
                };
            }
            if readback != existing {
                let _ = pat.SetValue(&BSTR::from(existing.as_str()));
            }
            SemanticOutcome::Fallback("ValuePattern 回读值不匹配（可能为假支持控件）".into())
        }
        SemanticOp::Scroll { delta, horizontal } => {
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
            else {
                return SemanticOutcome::Fallback("control_lacks_semantic_pattern".into());
            };
            let before = if *horizontal {
                pat.CurrentHorizontalScrollPercent().ok()
            } else {
                pat.CurrentVerticalScrollPercent().ok()
            };
            let steps = delta.unsigned_abs().clamp(1, 10);
            let amt = if *delta > 0 {
                if steps >= 5 {
                    ScrollAmount_LargeIncrement
                } else {
                    ScrollAmount_SmallIncrement
                }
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
                verified: true,
            }
        }
        SemanticOp::Click => {
            let kind = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
            // 1. CheckBox OR ARIA toggle-button (`<cr-toggle>` exposes `UIA_ButtonControlTypeId` + `PAT_TOGGLE` without `PAT_INVOKE`) -> TogglePattern
            if (eff_patterns & PAT_TOGGLE) != 0
                && (kind == UIA_CheckBoxControlTypeId || (eff_patterns & PAT_INVOKE) == 0)
            {
                if let Ok(pat) =
                    el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                {
                    let before = pat.CurrentToggleState().ok();
                    if pat.Toggle().is_ok() {
                        let mut after = pat.CurrentToggleState().ok();
                        if before.is_some() && after == before {
                            for _ in 0..3 {
                                if Instant::now() >= until {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(15));
                                after = pat.CurrentToggleState().ok();
                                if after != before {
                                    break;
                                }
                            }
                        }
                        let verified = before.is_none_or(|b| after != Some(b));
                        return SemanticOutcome::Applied {
                            method: "uia:TogglePattern",
                            detail: format!("toggleState={after:?}"),
                            verified,
                        };
                    }
                }
            }
            // 2. RadioButton / TabItem (and ListItem / TreeItem without Invoke, `J2.3`) -> SelectionItemPattern
            let select_preferred = matches!(
                kind,
                UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId
            ) || (matches!(
                kind,
                UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId
            ) && (eff_patterns & PAT_INVOKE) == 0);
            if select_preferred && (eff_patterns & PAT_SELECT) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                ) {
                    if pat.Select().is_ok()
                        && pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false)
                    {
                        return SemanticOutcome::Applied {
                            method: "uia:SelectionItemPattern",
                            detail: "selected=true".into(),
                            verified: true,
                        };
                    }
                }
            }
            // 3. InvokePattern
            if (eff_patterns & PAT_INVOKE) != 0 {
                if let Ok(pat) =
                    el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                {
                    if pat.Invoke().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:InvokePattern",
                            detail: "invoked".into(),
                            verified: false,
                        };
                    }
                }
            }
            // 4. SelectionItemPattern fallback for ListItem/TreeItem/DataItem when Invoke was absent or failed
            if (eff_patterns & PAT_SELECT) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                ) {
                    if pat.Select().is_ok()
                        && pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false)
                    {
                        return SemanticOutcome::Applied {
                            method: "uia:SelectionItemPattern",
                            detail: "selected=true".into(),
                            verified: true,
                        };
                    }
                }
            }
            // 5. ExpandCollapsePattern
            if (eff_patterns & PAT_EXPAND) != 0 {
                if let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                ) {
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
                                verified: true,
                            };
                        }
                    }
                }
            }
            // 6. LegacyIAccessible::DoDefaultAction for Win32/MSAA controls (`M4 WinBgEngine`)
            if (eff_patterns & PAT_LEGACY_IA) != 0 {
                if let Ok(leg) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                    UIA_LegacyIAccessiblePatternId,
                ) {
                    let def = leg
                        .CurrentDefaultAction()
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    if !def.trim().is_empty() && leg.DoDefaultAction().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:LegacyIAccessible",
                            detail: format!("defaultAction={}", def.trim()),
                            verified: false,
                        };
                    }
                }
            }
            SemanticOutcome::Fallback("control_lacks_semantic_pattern".into())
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
            | UIA_HeaderItemControlTypeId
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

fn is_non_list_container(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_WindowControlTypeId
            | UIA_PaneControlTypeId
            | UIA_DocumentControlTypeId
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

/// Virtualized list/tree/table/grid containers safe for 1-RPC `not_offscreen_cond` batching (`J7.1`).
fn is_virtualized_list_container(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_ListControlTypeId
            | UIA_TreeControlTypeId
            | UIA_TableControlTypeId
            | UIA_DataGridControlTypeId
            | UIA_ComboBoxControlTypeId
    )
}

fn is_container_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    is_non_list_container(kind)
        || is_virtualized_list_container(kind)
        || matches!(kind, UIA_DocumentControlTypeId | UIA_SplitButtonControlTypeId)
}

/// Pure leaf UIA control types that never host interactive child controls — skip serial child RPCs.
/// `CheckBox`/`RadioButton` are skipped only when their own `UIA_Name` is non-empty so custom
/// `<div role="checkbox"><span>...</span></div>` with empty `Name` still descends into children.
fn is_leaf_control_kind(kind: UIA_CONTROLTYPE_ID, name_empty: bool) -> bool {
    matches!(
        kind,
        UIA_ImageControlTypeId
            | UIA_SeparatorControlTypeId
            | UIA_ThumbControlTypeId
            | UIA_ProgressBarControlTypeId
            | UIA_SliderControlTypeId
            | UIA_ScrollBarControlTypeId
    ) || (!name_empty
        && matches!(kind, UIA_CheckBoxControlTypeId | UIA_RadioButtonControlTypeId))
}

/// Structural portal-priority order for direct children of `UIA_Document` (`<body>`):
/// visits the trailing `DOC_TRAILING_PORTAL_COUNT` siblings (reverse order, keeping child `0` last
/// when `len >= 2`) before main body siblings so portaled dropdowns/popovers/dialogs mounted at the
/// end of `<body>` are never starved by a large primary app root. Zero wordlists.
pub(super) fn document_child_visit_order(len: usize) -> Vec<usize> {
    if len < 2 {
        return (0..len).collect();
    }
    let split = len.saturating_sub(DOC_TRAILING_PORTAL_COUNT).max(1);
    (split..len).rev().chain(0..split).collect()
}

fn rects_intersect_expanded(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32), pad: i32) -> bool {
    if a.2 <= 0 || a.3 <= 0 || b.2 <= 0 || b.3 <= 0 {
        return true;
    }
    let pad = pad as i64;
    let (al, at, ar, ab) = (
        a.0 as i64 - pad,
        a.1 as i64 - pad,
        a.0 as i64 + a.2 as i64 + pad,
        a.1 as i64 + a.3 as i64 + pad,
    );
    let (bl, bt, br, bb) = (
        b.0 as i64,
        b.1 as i64,
        b.0 as i64 + b.2 as i64,
        b.1 as i64 + b.3 as i64,
    );
    al < br && ar > bl && at < bb && ab > bt
}

fn should_prune_offscreen_node(
    is_offscreen: bool,
    kind: UIA_CONTROLTYPE_ID,
    rect_opt: Option<(i32, i32, i32, i32)>,
    win_rect: (i32, i32, i32, i32),
) -> bool {
    if !is_offscreen {
        // J7.1: Leaf list/data items scrolled completely outside `win_rect` in Electron/Chromium/WPF
        // often keep `IsOffscreen == false`; prune non-container leaves far outside `win_rect`!
        if !is_container_kind(kind) {
            if let Some(rect) = rect_opt {
                if !rects_intersect_expanded(win_rect, rect, 24) {
                    return true;
                }
            }
        }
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

/// Only counts `repetitive_siblings` for items intersecting the visible window (`in_viewport == true`),
/// so off-viewport items scrolled above the header never burn the 24-item cap (`J7.1`).
fn should_break_repetitive_siblings(
    interactive_only: bool,
    has_filter: bool,
    in_viewport: bool,
    child_kind: UIA_CONTROLTYPE_ID,
    repetitive_siblings: &mut usize,
) -> bool {
    if interactive_only && !has_filter && in_viewport && is_repetitive_kind(child_kind) {
        *repetitive_siblings += 1;
        *repetitive_siblings > FAST_REPETITIVE_SIBLING_CAP
    } else {
        false
    }
}

pub(super) fn is_confirm_name(name: &str) -> bool {
    let norm = normalize_ws_lower(name);
    let len = norm.chars().count();
    if len == 0 || len > 24 {
        return false;
    }
    let words: Vec<&str> = norm
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if !words.is_empty() {
        return (words.len() == 1
            && matches!(
                words[0],
                "confirm" | "apply" | "ok" | "okay" | "save" | "done" | "submit"
            ))
            || matches!(norm.as_str(), "save changes" | "apply changes");
    }
    len <= 4 && matches!(norm.as_str(), "确定" | "确认" | "应用" | "保存" | "完成" | "提交")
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

fn var_str_max(v: &VARIANT, max_chars: usize) -> Option<String> {
    let s = BSTR::try_from(v).ok()?.to_string();
    let t = s.trim();
    (!t.is_empty()).then(|| t.chars().take(max_chars).collect())
}

fn var_str(v: &VARIANT) -> Option<String> {
    var_str_max(v, 80)
}

const IN_WINDOW_OVERLAY_TOL_PX: i32 = 8;

fn rect_contains_expanded(
    outer: (i32, i32, i32, i32),
    inner: (i32, i32, i32, i32),
    tol: i32,
) -> bool {
    if outer.2 <= 0 || outer.3 <= 0 || inner.2 < 0 || inner.3 < 0 {
        return false;
    }
    let t = i64::from(tol.max(0));
    let cx = i64::from(inner.0).saturating_add(i64::from(inner.2) / 2);
    let cy = i64::from(inner.1).saturating_add(i64::from(inner.3) / 2);
    let ol = i64::from(outer.0);
    let ot = i64::from(outer.1);
    let or_ = ol.saturating_add(i64::from(outer.2));
    let ob = ot.saturating_add(i64::from(outer.3));
    cx >= ol.saturating_sub(t)
        && cx <= or_.saturating_add(t)
        && cy >= ot.saturating_sub(t)
        && cy <= ob.saturating_add(t)
}

fn finalize_overlay_items(
    items: &mut [Item],
    ov_wid: Option<u32>,
    ov_rect: (i32, i32, i32, i32),
) -> bool {
    let mut has_confirm = false;
    let already_tagged = ov_wid.is_none() && items.iter().any(|i| i.in_overlay);
    for item in items {
        let in_ov = if already_tagged {
            item.in_overlay && rect_contains_expanded(ov_rect, item.rect, IN_WINDOW_OVERLAY_TOL_PX)
        } else {
            item.in_overlay || rect_contains(ov_rect, item.rect)
        };
        if ov_wid.is_none() {
            item.in_overlay = in_ov;
        } else if in_ov {
            item.in_overlay = true;
        }
        if in_ov
            && !item.disabled
            && matches!(
                item.kind,
                UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId
            )
            && is_confirm_name(&item.name)
        {
            has_confirm = true;
        }
    }
    has_confirm
}

fn rect_contains(outer: (i32, i32, i32, i32), inner: (i32, i32, i32, i32)) -> bool {
    if outer.2 < 0 || outer.3 < 0 || inner.2 < 0 || inner.3 < 0 {
        return false;
    }
    let cx = inner.0 as i64 + (inner.2 as i64) / 2;
    let cy = inner.1 as i64 + (inner.3 as i64) / 2;
    let ol = outer.0 as i64;
    let ot = outer.1 as i64;
    cx >= ol && cx <= ol + outer.2 as i64 && cy >= ot && cy <= ot + outer.3 as i64
}

fn near_duplicate_item(existing: &Item, candidate: &Item) -> bool {
    if !existing.runtime_id.is_empty()
        && existing.runtime_id == candidate.runtime_id
        && existing.owner_hwnd == candidate.owner_hwnd
    {
        return true;
    }
    let (al, at, aw, ah) = existing.rect;
    let (bl, bt, bw, bh) = candidate.rect;
    let (ar, ab) = (al as i64 + aw as i64, at as i64 + ah as i64);
    let (br, bb) = (bl as i64 + bw as i64, bt as i64 + bh as i64);
    let close = (al as i64 - bl as i64).abs() <= 3
        && (at as i64 - bt as i64).abs() <= 3
        && (ar - br).abs() <= 3
        && (ab - bb).abs() <= 3;
    close && (existing.name == candidate.name || candidate.name.is_empty())
}

#[inline]
pub(super) fn intersect_rect(
    a: (i32, i32, i32, i32),
    b: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    if a.2 <= 0 || a.3 <= 0 {
        return b;
    }
    if b.2 <= 0 || b.3 <= 0 {
        return a;
    }
    let x0 = (a.0 as i64).max(b.0 as i64);
    let y0 = (a.1 as i64).max(b.1 as i64);
    let x1 = (a.0 as i64 + a.2 as i64).min(b.0 as i64 + b.2 as i64);
    let y1 = (a.1 as i64 + a.3 as i64).min(b.1 as i64 + b.3 as i64);
    (
        x0 as i32,
        y0 as i32,
        (x1 - x0).clamp(0, i32::MAX as i64) as i32,
        (y1 - y0).clamp(0, i32::MAX as i64) as i32,
    )
}

/// Clips an element's screen rect to `clip` (owning window/popup + enclosing `UIA_Document`),
/// dropping scrolled-offscreen elements whose visible clipped rect is `< 4x4 px`.
#[inline]
pub(super) fn clip_uia_item_rect(
    raw: (i32, i32, i32, i32),
    clip: (i32, i32, i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    if raw.2 < 4 || raw.3 < 4 {
        return None;
    }
    if clip.2 <= 0 || clip.3 <= 0 {
        return Some(raw);
    }
    let x0 = (raw.0 as i64).max(clip.0 as i64);
    let y0 = (raw.1 as i64).max(clip.1 as i64);
    let x1 = (raw.0 as i64 + raw.2 as i64).min(clip.0 as i64 + clip.2 as i64);
    let y1 = (raw.1 as i64 + raw.3 as i64).min(clip.1 as i64 + clip.3 as i64);
    let w = x1 - x0;
    let h = y1 - y0;
    (w >= 4 && h >= 4).then_some((
        x0 as i32,
        y0 as i32,
        w.min(i32::MAX as i64) as i32,
        h.min(i32::MAX as i64) as i32,
    ))
}

fn is_interactive_aria_role(aria_role: &str) -> bool {
    matches!(
        aria_role,
        "button"
            | "combobox"
            | "switch"
            | "tab"
            | "option"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "checkbox"
            | "radio"
            | "treeitem"
            | "link"
            | "spinbutton"
            | "slider"
            | "searchbox"
            | "textbox"
    )
}

pub(super) fn is_item_interactive(item: &Item) -> bool {
    !item.disabled
        && (is_interactive_kind(item.kind)
            || item.editable
            || (item.patterns
                & (PAT_INVOKE | PAT_LEGACY_IA | PAT_EXPAND | PAT_TOGGLE | PAT_SELECT))
                != 0)
}

pub(super) fn should_reject_nameless_container(
    kind: UIA_CONTROLTYPE_ID,
    name: &str,
    has_scroll: bool,
    rect: (i32, i32, i32, i32),
) -> bool {
    matches!(
        kind,
        UIA_GroupControlTypeId | UIA_PaneControlTypeId | UIA_CustomControlTypeId
    ) && name.trim().is_empty()
        && !has_scroll
        && (rect.2 > 96 || rect.3 > 96)
}

pub(super) fn synthesize_label_from_parts<S: AsRef<str>>(
    parts: &[S],
    max_parts: usize,
    max_chars: usize,
) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    let mut prev = String::new();
    for raw in parts {
        if used >= max_parts {
            break;
        }
        let collapsed: String = raw.as_ref().split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() || collapsed.eq_ignore_ascii_case(&prev) {
            continue;
        }
        if !out.is_empty() {
            if out.chars().count() + 1 >= max_chars {
                break;
            }
            out.push(' ');
        }
        let rem = max_chars.saturating_sub(out.chars().count());
        if rem == 0 {
            break;
        }
        let chunk: String = collapsed.chars().take(rem).collect();
        out.push_str(&chunk);
        prev = collapsed;
        used += 1;
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out
}

pub(super) fn is_generic_close_or_clear_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains(" (in: ") {
        return false;
    }
    matches!(
        trimmed.to_lowercase().as_str(),
        "close"
            | "dismiss"
            | "clear"
            | "remove"
            | "关闭"
            | "清除"
            | "删除"
            | "×"
            | "✕"
            | "✖"
    )
}

fn normalize_ws_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn vertical_overlap_px(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i32 {
    if a.3 <= 0 || b.3 <= 0 {
        return 0;
    }
    let y0 = (a.1 as i64).max(b.1 as i64);
    let y1 = (a.1 as i64 + a.3 as i64).min(b.1 as i64 + b.3 as i64);
    (y1 - y0).clamp(0, i32::MAX as i64) as i32
}

/// Appends `(in: <edit_name>)` or `(in: <chip_text>)` onto compact (`<= 72x72` physical px, i.e.
/// `<= 36x36` CSS px up to 200% DPI) generic `close|dismiss|clear|remove|关闭|清除|删除|×` controls (`J3`),
/// preventing models from mistaking tag/chip removal `×` buttons or input clear buttons for modal close buttons.
pub(super) fn contextualize_compact_close_items(items: &mut [Item]) {
    let n = items.len();
    if n < 2 {
        return;
    }
    let mut updates: Vec<(usize, String)> = Vec::new();
    for i in 0..n {
        let close_it = &items[i];
        if close_it.rect.2 > 72
            || close_it.rect.3 > 72
            || !is_generic_close_or_clear_name(&close_it.name)
        {
            continue;
        }
        // 1. Inside an `editable` `Edit` / `ComboBox`:
        let edit_ctx = items
            .iter()
            .enumerate()
            .filter(|&(j, ed)| {
                j != i
                    && ed.editable
                    && matches!(ed.kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId)
                    && rect_contains(ed.rect, close_it.rect)
            })
            .min_by_key(|(_, ed)| (ed.rect.2.max(0) as i64) * (ed.rect.3.max(0) as i64))
            .and_then(|(_, ed)| {
                let candidate = if !ed.name.trim().is_empty()
                    && !is_generic_close_or_clear_name(&ed.name)
                {
                    ed.name.trim()
                } else if let Some(val) = ed
                    .value
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty() && *v != "***")
                {
                    val
                } else if !ed.automation_id.trim().is_empty() {
                    ed.automation_id.trim()
                } else {
                    ""
                };
                (!candidate.is_empty()).then(|| candidate.chars().take(40).collect::<String>())
            });
        if let Some(ctx) = edit_ctx {
            updates.push((i, format!("{} (in: {ctx})", close_it.name.trim())));
            continue;
        }

        // 2. Inside or right-adjacent (`<= 32px` physical gap, `>= 50%` vertical overlap) to a compact chip/tag
        //    (`h <= 96, w <= 640` physical px, short label `<= 40` chars):
        let mut best_chip: Option<(i64, i64, String)> = None;
        for (j, cand) in items.iter().enumerate() {
            if j == i || cand.rect.2 <= 0 || cand.rect.3 <= 0 || cand.rect.2 > 640 || cand.rect.3 > 96 {
                continue;
            }
            let raw_label = strip_contextual_in_suffix(&cand.name);
            let char_len = raw_label.chars().count();
            if char_len == 0 || char_len > 40 || is_generic_close_or_clear_name(raw_label) {
                continue;
            }
            let inside = rect_contains(cand.rect, close_it.rect)
                && ((cand.rect.2 as i64) * (cand.rect.3 as i64)
                    > (close_it.rect.2.max(0) as i64) * (close_it.rect.3.max(0) as i64));
            let v_ov = vertical_overlap_px(cand.rect, close_it.rect) as i64;
            let min_h = close_it.rect.3.min(cand.rect.3).max(1) as i64;
            let gap = close_it.rect.0 as i64 - (cand.rect.0 as i64 + cand.rect.2 as i64);
            let right_adj = v_ov * 2 >= min_h && (-16..=32).contains(&gap);
            if inside || right_adj {
                let dist_score = if inside { 0 } else { gap.abs().saturating_add(1) };
                let area = (cand.rect.2.max(1) as i64) * (cand.rect.3.max(1) as i64);
                let better = match &best_chip {
                    None => true,
                    Some((bd, ba, _)) => (dist_score, area) < (*bd, *ba),
                };
                if better {
                    best_chip = Some((dist_score, area, raw_label.to_string()));
                }
            }
        }
        if let Some((_, _, chip_text)) = best_chip {
            updates.push((i, format!("{} (in: {chip_text})", close_it.name.trim())));
        }
    }
    for (idx, new_name) in updates {
        items[idx].name = new_name;
    }
}

pub(super) fn is_docked_nav_bar(
    rect: (i32, i32, i32, i32),
    ref_rect: (i32, i32, i32, i32),
) -> bool {
    if rect.2 <= 0 || rect.3 <= 0 || ref_rect.2 <= 0 || ref_rect.3 <= 0 {
        return false;
    }
    let (rx, ry, rw, rh) = (rect.0 as i64, rect.1 as i64, rect.2 as i64, rect.3 as i64);
    let (fx, fy, fw, fh) = (ref_rect.0 as i64, ref_rect.1 as i64, ref_rect.2 as i64, ref_rect.3 as i64);
    let edge_tol_x = (fw * 3 / 100).max(32);
    let left_rail = (rx - fx).abs() <= edge_tol_x && rh * 100 >= fh * 60 && rw * 100 <= fw * 32;
    let right_rail = ((fx + fw) - (rx + rw)).abs() <= edge_tol_x
        && rh * 100 >= fh * 60
        && rw * 100 <= fw * 32;
    let max_bar_h = (fh * 16 / 100).max(112);
    let top_bar = (ry - fy).abs() <= (fh * 10 / 100).max(72) && rw * 100 >= fw * 70 && rh <= max_bar_h;
    let bottom_bar = ((fy + fh) - (ry + rh)).abs() <= (fh * 8 / 100).max(56)
        && rw * 100 >= fw * 70
        && rh <= max_bar_h;
    left_rail || right_rail || top_bar || bottom_bar
}

pub(super) fn classify_in_window_overlay_node(
    kind: UIA_CONTROLTYPE_ID,
    aria_role: &str,
    is_dialog: bool,
    rect: (i32, i32, i32, i32),
    win_rect: (i32, i32, i32, i32),
    doc_or_win_rect: (i32, i32, i32, i32),
) -> Option<(&'static str, u8)> {
    let role_low = aria_role.trim().to_ascii_lowercase();
    if kind == UIA_ToolTipControlTypeId || role_low == "tooltip" {
        return None;
    }
    if rect.2 < 80 || rect.3 < 48 {
        return None;
    }
    let win_area = (win_rect.2.max(0) as i64) * (win_rect.3.max(0) as i64);
    let area = (rect.2.max(0) as i64) * (rect.3.max(0) as i64);
    if win_area > 0 && area >= win_area * 90 / 100 {
        return None;
    }
    if kind == UIA_MenuControlTypeId || role_low == "menu" {
        if is_docked_nav_bar(rect, doc_or_win_rect) {
            return None;
        }
        return Some(("menu", 3));
    }
    if role_low == "listbox" {
        if is_docked_nav_bar(rect, doc_or_win_rect)
            || (win_area > 0 && area >= win_area * 75 / 100)
        {
            return None;
        }
        return Some(("listbox", 3));
    }
    if is_dialog
        || matches!(role_low.as_str(), "dialog" | "alertdialog")
        || kind == UIA_WindowControlTypeId
    {
        return Some(("dialog", 2));
    }
    None
}

fn rect_overlap_area(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let inter = intersect_rect(a, b);
    (inter.2.max(0) as i64) * (inter.3.max(0) as i64)
}

/// Selects a floating portal popover (`80x48 <= rect < 75%` of `win_rect`, outside `<main>`'s
/// subtree while overlapping `<main>` / primary body area, enclosing `>= 2` interactive items).
/// Excludes items inside docked bars and rejects oversized `portal-root` union wrappers (`> 35%` of
/// `win_rect` and `>= 2x` a tighter valid popover's area) so tight popovers always win!
#[cfg(test)]
fn select_floating_portal_overlay(win: Rect, doc: Rect, anchor: Rect, candidates: &[Rect], items: &[Item]) -> Option<Rect> {
    floating_portal_bounds(win, doc, anchor, candidates, items).map(|(content, _)| content)
}

type Rect = (i32, i32, i32, i32);
fn floating_portal_bounds(
    win_rect: (i32, i32, i32, i32),
    doc_or_win_rect: (i32, i32, i32, i32),
    anchor_rect: (i32, i32, i32, i32),
    candidates: &[(i32, i32, i32, i32)],
    items: &[Item],
) -> Option<(Rect, Rect)> {
    let win_area = (win_rect.2.max(0) as i64) * (win_rect.3.max(0) as i64);
    if anchor_rect.2 <= 0 || anchor_rect.3 <= 0 {
        return None;
    }
    let is_docked = |r: (i32, i32, i32, i32)| {
        is_docked_nav_bar(r, win_rect)
            || is_docked_nav_bar(r, doc_or_win_rect)
            || is_docked_nav_bar(r, anchor_rect)
    };
    let docked_bars: Vec<(i32, i32, i32, i32)> =
        candidates.iter().copied().filter(|&r| is_docked(r)).collect();
    let mut valid = Vec::new();
    for &cand in candidates {
        if cand.2 < 80 || cand.3 < 48 || is_docked(cand) {
            continue;
        }
        let area = (cand.2 as i64) * (cand.3 as i64);
        if area <= 0 || (win_area > 0 && area >= win_area * 75 / 100) {
            continue;
        }
        // Must genuinely float over `<main>` / primary document body (`>= 25%` of portal area).
        if rect_overlap_area(cand, anchor_rect) * 4 < area {
            continue;
        }
        let mut count = 0usize;
        let mut strong_controls = 0usize;
        let mut button_count = 0usize;
        let mut action_bounds = None;
        let (mut ux0, mut uy0, mut ux1, mut uy1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
        for it in items {
            if is_item_interactive(it)
                && rect_contains(cand, it.rect)
                && !docked_bars.iter().any(|&bar| rect_contains(bar, it.rect))
            {
                count += 1;
                if matches!(
                    it.kind,
                    UIA_ListItemControlTypeId
                        | UIA_MenuItemControlTypeId
                        | UIA_TreeItemControlTypeId
                        | UIA_DataItemControlTypeId
                        | UIA_CheckBoxControlTypeId
                        | UIA_RadioButtonControlTypeId
                        | UIA_EditControlTypeId
                        | UIA_ComboBoxControlTypeId
                        | UIA_TabItemControlTypeId
                        | UIA_HyperlinkControlTypeId
                        | UIA_SliderControlTypeId
                        | UIA_SpinnerControlTypeId
                ) || it.editable
                    || it.checked.is_some()
                    || (it.patterns & (PAT_TOGGLE | PAT_SELECT | PAT_EXPAND)) != 0
                {
                    strong_controls += 1;
                } else if matches!(
                    it.kind,
                    UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId
                ) {
                    button_count += 1;
                }
                // Generic tooltip groups can expose LegacyIAccessible without being menu actions.
                if is_interactive_kind(it.kind) || it.editable || it.checked.is_some()
                    || it.patterns & (PAT_SELECT | PAT_TOGGLE | PAT_EXPAND) != 0
                {
                    let r = intersect_rect(it.rect, cand);
                    let edge = (r.0, r.1, r.0.saturating_add(r.2), r.1.saturating_add(r.3));
                    let (l, t, r, b): (i32, i32, i32, i32) = action_bounds.unwrap_or(edge);
                    action_bounds = Some((l.min(edge.0), t.min(edge.1), r.max(edge.2), b.max(edge.3)));
                }
                let ix0 = it.rect.0 as i64;
                let iy0 = it.rect.1 as i64;
                ux0 = ux0.min(ix0);
                uy0 = uy0.min(iy0);
                ux1 = ux1.max(ix0.saturating_add(it.rect.2.max(0) as i64));
                uy1 = uy1.max(iy0.saturating_add(it.rect.3.max(0) as i64));
            }
        }
        // Reject passive tooltips/toasts containing only images/groups (+ at most one close button).
        if count < 2 || (strong_controls == 0 && button_count < 2) {
            continue;
        }
        // Guard against full-viewport transparent portal union wrappers whose children only occupy tiny corners.
        if win_area > 0 && area > win_area * 45 / 100 {
            let bbox_area = (ux1 - ux0).max(0).saturating_mul((uy1 - uy0).max(0));
            if bbox_area.saturating_mul(5) < area {
                continue;
            }
        }
        let mut bounds = cand;
        let mut surface = cand;
        let rect_area = |r: &Rect| i64::from(r.2.max(0)) * i64::from(r.3.max(0));
        if let Some((l, t, r, b)) = action_bounds {
            let actions = (l, t, r.saturating_sub(l), b.saturating_sub(t));
            // A detached portal/tooltip is not padding. Prefer the tightest enclosing UIA subtree;
            // without one, only the actionable content itself is labeled as bounds while keeping `cand` as surface.
            let row_span = actions.2.min(actions.3);
            if let Some(peer) = items.iter().find(|it| rect_contains(cand, it.rect)
                && !rects_intersect_expanded(actions, it.rect, row_span.min(it.rect.2).min(it.rect.3))
                && !it.name.is_empty()) {
                let tightest_sub = candidates.iter().copied().filter(|&sub| sub != cand && !is_docked(sub)
                    && intersect_rect(sub, cand) == sub && intersect_rect(sub, actions) == actions
                    && rect_overlap_area(sub, peer.rect) == 0)
                    .min_by_key(rect_area);
                bounds = tightest_sub.unwrap_or(actions);
                surface = tightest_sub.unwrap_or(cand);
            }
        }
        valid.push((count, rect_area(&bounds), bounds, surface));
    }
    valid
        .iter()
        .copied()
        .filter(|&(c_out, a_out, r_out, _)| {
            // 1) Always prefer a strictly tighter valid inner candidate (`a_out >= a_in * 1.6`,
            //    `c_in * 10 >= c_out * 7`) even when `a_out <= 35%` of `win_area`, preventing oversized
            //    portal wrappers from enclosing nearby main-page buttons like `"Save Filter Setting"`.
            // Never prefer a union wrapper to two distinct, independently interactive panels.
            let inner = |r| r != r_out && intersect_rect(r, r_out) == r;
            if valid.iter().any(|&(_, _, left, _)| inner(left) && valid.iter().any(|&(_, _, right, _)|
                inner(right) && rect_overlap_area(left, right) == 0)) { return false; }
            let has_tighter_inner = valid.iter().any(|&(c_in, a_in, r_in, _)| {
                a_out > a_in
                    && a_out.saturating_mul(10) >= a_in.saturating_mul(16)
                    && c_in.saturating_mul(10) >= c_out.saturating_mul(7)
                    && rect_contains(r_out, r_in)
            });
            if has_tighter_inner {
                return false;
            }
            // 2) Reject oversized `portal-root` union wrappers (`> 35%` of window) when a strictly tighter
            //    valid popover (`<= 50%` of wrapper area) inside it already accounts for `>= 50%` of its items!
            !(win_area > 0
                && a_out > win_area * 35 / 100
                && valid.iter().any(|&(c_in, a_in, r_in, _)| {
                    a_out >= a_in.saturating_mul(2) && c_in.saturating_mul(2) >= c_out && rect_contains(r_out, r_in)
                }))
        })
        .max_by_key(|&(c, a, _, surface)| (c, std::cmp::Reverse(a), std::cmp::Reverse(i64::from(surface.2) * i64::from(surface.3))))
        .map(|(_, _, content, surface)| (content, surface))
}

fn interactive_dedup_role_rank(kind: UIA_CONTROLTYPE_ID, role: &str) -> u8 {
    if matches!(
        kind,
        UIA_HyperlinkControlTypeId
            | UIA_ButtonControlTypeId
            | UIA_SplitButtonControlTypeId
            | UIA_CheckBoxControlTypeId
            | UIA_RadioButtonControlTypeId
            | UIA_EditControlTypeId
            | UIA_ComboBoxControlTypeId
            | UIA_TabItemControlTypeId
            | UIA_MenuItemControlTypeId
            | UIA_HeaderItemControlTypeId
    ) {
        return 3;
    }
    if matches!(
        kind,
        UIA_ListItemControlTypeId
            | UIA_DataItemControlTypeId
            | UIA_TreeItemControlTypeId
            | UIA_GroupControlTypeId
            | UIA_CustomControlTypeId
            | UIA_TextControlTypeId
    ) {
        return 1;
    }
    let rl = role.trim().to_lowercase();
    if matches!(
        rl.as_str(),
        "链接" | "超链接" | "link" | "hyperlink" | "按钮" | "拆分按钮" | "button"
    ) {
        3
    } else if matches!(
        rl.as_str(),
        "项" | "列表项目" | "列表项" | "数据项" | "树项目" | "组" | "文本" | "listitem" | "dataitem"
    ) {
        1
    } else {
        2
    }
}

/// Deduplicates same-center (`<= 6px` physical `|dx| <= 6 && |dy| <= 6`) generic `项` / `列表项目` / `组` / `文本`
/// wrappers against stronger interactive controls (`链接` / `按钮`, etc.) sharing the same normalized name or prefix.
pub(super) fn dedup_same_center_role_pairs(items: &mut Vec<Item>) {
    if items.len() < 2 {
        return;
    }
    let n = items.len();
    let norms: Vec<String> = items.iter().map(|it| normalize_ws_lower(&it.name)).collect();
    let ranks: Vec<u8> = items
        .iter()
        .map(|it| interactive_dedup_role_rank(it.kind, &it.role))
        .collect();
    let centers: Vec<(i64, i64)> = items
        .iter()
        .map(|it| {
            (
                it.rect.0 as i64 + (it.rect.2.max(0) as i64) / 2,
                it.rect.1 as i64 + (it.rect.3.max(0) as i64) / 2,
            )
        })
        .collect();

    let mut keep = vec![true; n];
    let mut promote_checked: Vec<(usize, Option<bool>)> = Vec::new();
    for i in 0..n {
        if !keep[i] || norms[i].is_empty() {
            continue;
        }
        for j in (i + 1)..n {
            if !keep[j] || norms[j].is_empty() || items[i].in_overlay != items[j].in_overlay {
                continue;
            }
            if centers[i].0.abs_diff(centers[j].0) > 6 || centers[i].1.abs_diff(centers[j].1) > 6 {
                continue;
            }
            let same_or_prefix = norms[i] == norms[j]
                || (norms[i].len() >= 3 && norms[j].starts_with(&norms[i]))
                || (norms[j].len() >= 3 && norms[i].starts_with(&norms[j]));
            if !same_or_prefix {
                continue;
            }
            let (ri, rj) = (ranks[i], ranks[j]);
            if ri == 1 && rj == 3 {
                if items[j].checked.is_none() && items[i].checked.is_some() {
                    promote_checked.push((j, items[i].checked));
                }
                keep[i] = false;
                break;
            } else if rj == 1 && ri == 3 {
                if items[i].checked.is_none() && items[j].checked.is_some() {
                    promote_checked.push((i, items[j].checked));
                }
                keep[j] = false;
            }
        }
    }
    for (idx, ch) in promote_checked {
        if items[idx].checked.is_none() {
            items[idx].checked = ch;
        }
    }
    let mut k = 0usize;
    items.retain(|_| {
        let take = keep[k];
        k += 1;
        take
    });
}

/// Suppresses:
/// 1) Nameless wrapper `UIA_GroupControlTypeId` (`组`) containers spanning `> 50%` of their enclosing
///    `UIA_Document` / popup / window area when finer-grained child items exist inside them, OR
///    nameless stateless `组` boxes overlapping (`rect_contains` or `>= 50%` min-area overlap) named
///    non-container sibling text/links/controls (e.g. table cell wrappers over `"Netflix"` / `"Roblox"`);
/// 2) `ListItem` / `TreeItem` / `Group` wrappers enclosing `>= 2` strictly smaller interactive
///    descendants whose labels are contained in the wrapper's concatenated `name` (`J3`, e.g. nested `<li>` nav trees);
/// 3) Same-center (`<= 6px`) `项` / `列表项目` vs `链接` duplicates sharing the same normalized prefix/name.
pub(super) fn prune_wrapper_group_items(items: &mut Vec<Item>, fallback_area: i64) {
    if items.len() < 2 {
        return;
    }
    let n = items.len();
    let mut keep = vec![true; n];
    for i in 0..n {
        let g = &items[i];
        let g_area = (g.rect.2.max(0) as i64) * (g.rect.3.max(0) as i64);
        if g_area <= 0 {
            continue;
        }
        if g.kind == UIA_GroupControlTypeId && g.name.trim().is_empty() {
            let enclosing_doc_area = items
                .iter()
                .enumerate()
                .filter(|&(j, d)| {
                    j != i
                        && d.kind == UIA_DocumentControlTypeId
                        && (d.owner_hwnd == g.owner_hwnd || rect_contains(d.rect, g.rect))
                })
                .map(|(_, d)| (d.rect.2.max(0) as i64) * (d.rect.3.max(0) as i64))
                .filter(|&a| a > 0)
                .min();
            let ref_area = enclosing_doc_area.unwrap_or(fallback_area);
            if ref_area > 0 && g_area * 2 > ref_area {
                let has_finer_child = items.iter().enumerate().any(|(j, c)| {
                    j != i
                        && c.kind != UIA_GroupControlTypeId
                        && ((c.rect.2.max(0) as i64) * (c.rect.3.max(0) as i64)) < g_area
                        && rect_contains(g.rect, c.rect)
                });
                if has_finer_child {
                    keep[i] = false;
                    continue;
                }
            }
            let stateless = g.patterns == 0
                && !g.editable
                && g.checked.is_none()
                && g.value.as_deref().is_none_or(|v| v.trim().is_empty())
                && g.scroll.is_none();
            if stateless {
                let overlaps_named_sibling = items.iter().enumerate().any(|(j, c)| {
                    if j == i
                        || c.in_overlay != g.in_overlay
                        || c.name.trim().is_empty()
                        || is_container_kind(c.kind)
                    {
                        return false;
                    }
                    let c_area = (c.rect.2.max(0) as i64) * (c.rect.3.max(0) as i64);
                    if c_area <= 0 {
                        return false;
                    }
                    if rect_contains(g.rect, c.rect) && c_area <= g_area {
                        return true;
                    }
                    let min_a = g_area.min(c_area);
                    rect_overlap_area(g.rect, c.rect).saturating_mul(2) >= min_a
                });
                if overlaps_named_sibling {
                    keep[i] = false;
                }
            }
            continue;
        }
        if matches!(
            g.kind,
            UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_GroupControlTypeId
        ) && !g.name.trim().is_empty()
        {
            let g_norm = normalize_ws_lower(&g.name);
            let mut matched_descendants = 0usize;
            for (j, c) in items.iter().enumerate() {
                if j == i || !is_item_interactive(c) {
                    continue;
                }
                let c_area = (c.rect.2.max(0) as i64) * (c.rect.3.max(0) as i64);
                if c_area <= 0 || c_area >= g_area || !rect_contains(g.rect, c.rect) {
                    continue;
                }
                let c_norm = normalize_ws_lower(&c.name);
                if !c_norm.is_empty() && g_norm.contains(&c_norm) {
                    matched_descendants += 1;
                    if matched_descendants >= 2 {
                        break;
                    }
                }
            }
            if matched_descendants >= 2 {
                keep[i] = false;
            }
        }
    }
    let mut idx = 0usize;
    items.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
    dedup_same_center_role_pairs(items);
}

/// Promotes the outermost enclosing same-PID popup to index `0` whenever a nested inner popup /
/// hosted WebView HWND (`>= 80%` contained inside an outer *popup*, e.g. `5178498` inside `6164484`)
/// appeared higher in Z-order, while NEVER coalescing a popup into `main_hwnd` (or any window
/// `>= 92%` of `main_rect`), and preserving all nested HWNDs so their UIA subtrees still merge!
pub(super) fn coalesce_popup_order_for_main(
    candidates: &mut Vec<(u32, u32, &'static str, (i32, i32, i32, i32))>,
    main_hwnd: u32,
    main_rect: (i32, i32, i32, i32),
) {
    let main_area = (main_rect.2.max(0) as i64) * (main_rect.3.max(0) as i64);
    candidates.retain(|&(h, _, _, r)| {
        if main_hwnd != 0 && h == main_hwnd {
            return false;
        }
        if main_area > 0 {
            let area = (r.2.max(0) as i64) * (r.3.max(0) as i64);
            if area * 100 >= main_area * 92 {
                return false;
            }
        }
        true
    });
    coalesce_popup_order(candidates);
}

/// Promotes the outermost enclosing same-PID popup to index `0` whenever a nested inner popup /
/// hosted WebView HWND (`>= 80%` contained inside an outer popup, e.g. `5178498` inside `6164484`)
/// appeared higher in Z-order, while preserving all nested HWNDs in the slice so their UIA subtrees
/// are still walked and merged into `[overlay]`.
pub(super) fn coalesce_popup_order(
    candidates: &mut Vec<(u32, u32, &'static str, (i32, i32, i32, i32))>,
) {
    if candidates.len() < 2 {
        return;
    }
    let mut best_idx = 0usize;
    loop {
        let cur = candidates[best_idx];
        let mut next_outer: Option<(usize, i64)> = None;
        for (j, cand) in candidates.iter().enumerate() {
            if j == best_idx || cand.1 != cur.1 {
                continue;
            }
            if super::privilege::is_inner_rect_mostly_contained(cand.3, cur.3) {
                let area = (cand.3 .2 as i64) * (cand.3 .3 as i64);
                if next_outer.is_none_or(|(_, ba)| area > ba) {
                    next_outer = Some((j, area));
                }
            }
        }
        if let Some((outer_idx, _)) = next_outer {
            best_idx = outer_idx;
        } else {
            break;
        }
    }
    if best_idx != 0 {
        let outer = candidates.remove(best_idx);
        candidates.insert(0, outer);
    }
}

/// Returns `true` when `(kind, patterns)` is a passive blank surface safe for click-outside dismissal.
pub(super) fn is_blank_surface_control(kind: UIA_CONTROLTYPE_ID, patterns: u8) -> bool {
    const INTERACTIVE_PATS: u8 = PAT_INVOKE | PAT_TOGGLE | PAT_SELECT | PAT_EXPAND | PAT_VALUE;
    // A browser's event-delegating root (`Document`/`Window`/`Pane`) exposes `Invoke` on the whole page, so
    // counting it as interaction would make every coordinate probe non-blank. Only real state changes block.
    let blocking = if matches!(kind, UIA_DocumentControlTypeId | UIA_WindowControlTypeId | UIA_PaneControlTypeId) {
        INTERACTIVE_PATS & !PAT_INVOKE
    } else {
        INTERACTIVE_PATS
    };
    (patterns & blocking) == 0
        && !is_interactive_kind(kind)
        && !matches!(kind, UIA_ScrollBarControlTypeId | UIA_ThumbControlTypeId)
        && matches!(
            kind,
            UIA_DocumentControlTypeId | UIA_PaneControlTypeId | UIA_GroupControlTypeId
                | UIA_CustomControlTypeId | UIA_WindowControlTypeId | UIA_TextControlTypeId
        )
}

unsafe fn hwnd_root_u32(raw: windows_sys::Win32::Foundation::HWND) -> u32 {
    if raw.is_null() { return 0; }
    let r = windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(
        raw, windows_sys::Win32::UI::WindowsAndMessaging::GA_ROOT,
    );
    (if r.is_null() { raw } else { r }) as usize as u32
}

unsafe fn is_cached_el_blank_surface(
    walker: &IUIAutomationTreeWalker, cache: &IUIAutomationCacheRequest, el: &IUIAutomationElement,
    host_rect: Option<(i32, i32, i32, i32)>,
) -> bool {
    let mut cur = el.clone();
    for hop in 0..=3 {
        let kind = cur.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        if !is_blank_surface_control(kind, read_cached_patterns(&cur))
            && !is_layout_root_at(&cur, kind, host_rect)
        {
            return false;
        }
        if hop == 3 || matches!(kind, UIA_DocumentControlTypeId | UIA_WindowControlTypeId | UIA_PaneControlTypeId) {
            return true;
        }
        let Some(parent) = parent_cached(walker, cache, &cur) else { return true; };
        cur = parent;
    }
    true
}

fn is_layout_root_interactive_aria_role(aria_role: &str) -> bool {
    matches!(
        aria_role.trim().to_ascii_lowercase().as_str(),
        "button"
            | "link"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "option"
            | "tab"
            | "checkbox"
            | "radio"
            | "switch"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "listbox"
            | "slider"
            | "spinbutton"
            | "treeitem"
            | "gridcell"
            | "row"
            | "columnheader"
            | "rowheader"
    )
}

/// Pure predicate for `is_layout_root_at`: accepts a nameless, non-interactive passive
/// `Group`/`Custom` container spanning at least 10% of the host window (catching toolbar/section/
/// backdrop wrappers that inherit `PAT_INVOKE` via React/Vue/AntD root delegation) while still
/// rejecting named wrappers, interactive ARIA roles, and real stateful UIA patterns.
pub(super) fn is_passive_layout_root_props(
    is_group_or_custom: bool,
    patterns: u8,
    name: &str,
    aria_role: &str,
    rect: (i32, i32, i32, i32),
    host_rect: (i32, i32, i32, i32),
) -> bool {
    if !is_group_or_custom {
        return false;
    }
    if patterns & (PAT_TOGGLE | PAT_SELECT | PAT_EXPAND | PAT_VALUE) != 0 {
        return false;
    }
    if !name.trim().is_empty() || is_layout_root_interactive_aria_role(aria_role) {
        return false;
    }
    let (_, _, rw, rh) = rect;
    let (_, _, hw, hh) = host_rect;
    if rw <= 0 || rh <= 0 || hw <= 0 || hh <= 0 {
        return false;
    }
    let area = i64::from(rw) * i64::from(rh);
    let host_area = i64::from(hw) * i64::from(hh);
    area.saturating_mul(100) >= host_area.saturating_mul(10)
}

/// A nameless passive `Group`/`Custom` (`<div id="root">`, section wrapper, click-away backdrop,
/// `>= 10%` of host window) inherits `Invoke` from event delegation, yet is blank floor to a user.
/// Named wrappers, interactive ARIA roles, and real state patterns still block.
unsafe fn is_layout_root_at(el: &IUIAutomationElement, kind: UIA_CONTROLTYPE_ID, host_rect: Option<(i32, i32, i32, i32)>) -> bool {
    let Some(host_r) = host_rect else { return false; };
    let Ok(r) = el.CachedBoundingRectangle() else { return false; };
    let name = el.CachedName().map(|n| n.to_string()).unwrap_or_default();
    let aria_role = el
        .GetCachedPropertyValue(UIA_AriaRolePropertyId)
        .ok()
        .and_then(|v| var_str(&v))
        .unwrap_or_default();
    is_passive_layout_root_props(
        matches!(kind, UIA_GroupControlTypeId | UIA_CustomControlTypeId),
        read_cached_patterns(el),
        &name,
        &aria_role,
        (
            r.left,
            r.top,
            r.right.saturating_sub(r.left),
            r.bottom.saturating_sub(r.top),
        ),
        host_r,
    )
}

#[cfg(test)]
pub(super) fn point_outside_rect((x, y): (i32, i32), r: (i32, i32, i32, i32)) -> bool {
    r.2 > 0 && r.3 > 0 && (x < r.0 || y < r.1 || i64::from(x) >= i64::from(r.0) + i64::from(r.2)
        || i64::from(y) >= i64::from(r.1) + i64::from(r.3))
}

fn plain_button(kind: UIA_CONTROLTYPE_ID, patterns: u8, aria: &str) -> bool {
    kind == UIA_ButtonControlTypeId && patterns & PAT_EXPAND == 0 && !aria_props_is_popup_trigger(aria)
}

fn aria_properties(value: Option<&VARIANT>) -> String {
    value.and_then(|v| BSTR::try_from(v).ok()).map(|s| s.to_string()).unwrap_or_default()
}

fn passive_button_content(kind: UIA_CONTROLTYPE_ID, patterns: u8, aria: &str) -> bool {
    // Chromium inherits `Invoke` from the enclosing `<button>` onto its `<span>`/image/text content, so
    // `Invoke` alone must not stop the climb: the caller still requires a real plain button (or the
    // expected identity) before reporting a hit, which is what keeps standalone clickable `<div>`s out.
    matches!(kind, UIA_TextControlTypeId | UIA_ImageControlTypeId | UIA_GroupControlTypeId | UIA_CustomControlTypeId)
        && patterns & (PAT_VALUE | PAT_TOGGLE | PAT_SELECT | PAT_EXPAND | PAT_SCROLL) == 0
        && !aria_props_is_popup_trigger(aria)
}

/// Same control, new `RuntimeId`: a React re-render remounts the node without changing what it is.
fn same_control_remounted(m: &super::SemanticMeta, rid: &[i32], name: &str, role: &str, auto_id: &str) -> bool {
    if m.runtime_id.is_empty() || rid == m.runtime_id.as_slice() { return false; }
    if !m.automation_id.is_empty() && auto_id == m.automation_id { return true; }
    !m.name.is_empty()
        && super::normalize_control_name_ws(strip_contextual_in_suffix(name))
            == super::normalize_control_name_ws(strip_contextual_in_suffix(&m.name))
        && compact_role(role) == compact_role(&m.role)
}

fn compact_role(raw: &str) -> String {
    raw.trim().to_lowercase().chars().filter(|c| !c.is_whitespace() && *c != '_' && *c != '-').collect()
}

fn same_hit_host(host: u32, top: u32, native: Option<u32>) -> bool {
    host != 0 && top == host && native.is_none_or(|h| h == host)
}

// With an expected identity this is a single point probe, not another control-tree walk.
// The second half of the tuple is a zero-extra-RPC diagnostic of what the probe actually saw.
#[allow(dead_code)]
pub(super) fn pointer_hit(host: u32, (x, y): (i32, i32), expected: Option<&super::SemanticMeta>)
    -> Result<(Option<(Vec<i32>, String, bool)>, String), &'static str> {
    let expected = expected.cloned();
    let hops = if expected.is_some() { 5 } else { 3 };
    let (tx, rx) = mpsc::channel();
    let until = Instant::now() + Duration::from_millis(70);
    let job: Job = Box::new(move |(automation, cache, walker, _, _, _)| {
        let mut diag = String::new();
        let hit = (|| unsafe {
            let top = windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint(windows_sys::Win32::Foundation::POINT { x, y });
            let top = hwnd_root_u32(top);
            if !same_hit_host(host, top, None) {
                diag = format!("top={top}!=host={host}");
                return None;
            }
            let mut cur = match automation.ElementFromPointBuildCache(POINT { x, y }, cache) {
                Ok(el) => el,
                Err(_) => { diag = format!("efp_err@{x},{y}"); return None; }
            };
            for hop in 0..=hops {
                let native = cur.CurrentNativeWindowHandle().ok()
                    .and_then(|nh| (!nh.0.is_null()).then(|| hwnd_root_u32(nh.0 as _)));
                if !same_hit_host(host, top, native) {
                    diag = format!("h{hop}:native={native:?}!=host={host}");
                    return None;
                }
                let kind = match cur.CachedControlType() { Ok(k) => k, Err(_) => { diag = format!("h{hop}:kind_err"); return None; } };
                let patterns = read_cached_patterns(&cur);
                let props = aria_properties(cur.GetCachedPropertyValue(UIA_AriaPropertiesPropertyId).ok().as_ref());
                // Cached runtime id: one IPC-free read per hop instead of a live cross-process call.
                let rid = cur
                    .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
                    .ok()
                    .map(|v| var_runtime_id(&v))
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| element_runtime_id(&cur));
                let name = cur.CachedName().map(|s| s.to_string()).unwrap_or_default();
                if let Some(m) = expected.as_ref() {
                    let auto_id = cur.CachedAutomationId().map(|v| v.to_string()).unwrap_or_default();
                    let role = cur.CachedLocalizedControlType().map(|v| v.to_string()).unwrap_or_default();
                    if (!m.runtime_id.is_empty() && rid == m.runtime_id)
                        || (!m.automation_id.is_empty() && auto_id == m.automation_id)
                        || (!m.name.is_empty()
                            && super::normalize_control_name_ws(&name) == super::normalize_control_name_ws(strip_contextual_in_suffix(&m.name))
                            && compact_role(&role) == compact_role(&m.role))
                        || same_control_remounted(m, &rid, &name, &role, &auto_id)
                    {
                        // Providers returning `NotSupported`/`E_FAIL` must never be read as disabled.
                        return Some((rid, name, cur.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true)));
                    }
                } else if plain_button(kind, patterns, &props) {
                    return Some((rid, name, cur.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true)));
                }
                // Report the first hop's real identity, not the expectation we failed to meet.
                if hop == 0 {
                    diag = format!("h0:k{}/p{patterns:02x}/{name}", kind.0);
                }
                if hop == hops || !passive_button_content(kind, patterns, &props) { break; }
                cur = match parent_cached(walker, cache, &cur) { Some(p) => p, None => break };
            }
            if diag.is_empty() { diag = format!("no_identity_in_{hops}_hops"); }
            None
        })();
        let _ = tx.send(Some((hit, diag)));
    });
    dispatch_worker_job(job, until).map_err(|_| "probe_timeout")?;
    recv_cancellable_until(&rx, until, 15).ok_or("probe_timeout")
}

/// Batches `ElementFromPointBuildCache` blank-surface probes on the PMv2 UIA worker (`<=120ms`, `<=12` pts).
pub(super) fn find_safe_outside_point(root_hwnd: u32, candidates: &[(i32, i32)]) -> Option<(i32, i32)> {
    if root_hwnd == 0 || candidates.is_empty() { return None; }
    let pts: Vec<(i32, i32)> = candidates.iter().copied().take(12).collect();
    let until = Instant::now() + Duration::from_millis(120);
    // One cached host rect for the whole probe batch: layout-root sizing needs it and re-reading it per
    // candidate point would cost an extra cross-process call each time.
    let host_rect = super::privilege::window_info_fast(root_hwnd).map(|w| w.rect);
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |(automation, cache, walker, _, _, _)| {
        let found = pts.into_iter().take_while(|_| Instant::now() < until).find(|&(sx, sy)| unsafe {
            is_cached_blank_at(automation, cache, walker, root_hwnd, sx, sy, host_rect)
        });
        let _ = tx.send(found);
    });
    dispatch_worker_job(job, until).ok()?;
    recv_cancellable_until(&rx, until, 15)
}

unsafe fn is_cached_blank_at(
    automation: &IUIAutomation2, cache: &IUIAutomationCacheRequest, walker: &IUIAutomationTreeWalker,
    host: u32, x: i32, y: i32, host_rect: Option<(i32, i32, u32, u32)>,
) -> bool {
    if host == 0 || super::privilege::top_window_at_point(x, y).map(|(h, _)| h) != Some(host) {
        return false;
    }
    let Ok(el) = automation.ElementFromPointBuildCache(POINT {x,y}, cache) else { return false; };
    let native = el.CachedNativeWindowHandle().ok().and_then(|h| (!h.0.is_null()).then(|| hwnd_root_u32(h.0 as _)));
    same_hit_host(host, host, native)
        && is_cached_el_blank_surface(walker, cache, &el, host_rect.map(|(x, y, w, h)| (x, y, w as i32, h as i32)))
}

/// Returns `true` if screen point `pt` falls within any positive-sized rect expanded by `pad` px.
pub(super) fn point_excluded_by_rects(
    pt: (i32, i32),
    rects: &[(i32, i32, i32, i32)],
    pad: i64,
) -> bool {
    let (x, y) = (i64::from(pt.0), i64::from(pt.1));
    rects.iter().any(|&(rx, ry, rw, rh)| {
        if rw <= 0 || rh <= 0 {
            return false;
        }
        let (l, t, w, h) = (i64::from(rx), i64::from(ry), i64::from(rw), i64::from(rh));
        x >= l.saturating_sub(pad)
            && x <= l.saturating_add(w).saturating_add(pad)
            && y >= t.saturating_sub(pad)
            && y <= t.saturating_add(h).saturating_add(pad)
    })
}

#[cfg(test)]
pub(super) fn compute_outside_point_candidates(
    win_rect: (i32, i32, i32, i32),
    ov_rect: (i32, i32, i32, i32),
    items: &[Item],
) -> Vec<(i32, i32)> {
    let control_rects: Vec<(i32, i32, i32, i32)> = items.iter().map(|it| it.rect).collect();
    compute_outside_point_candidates_excluding_rects(win_rect, ov_rect, &[], &control_rects)
}

/// Generates candidate blank click-away points strictly outside `ov_rect` and `extra_excluded_rects`
/// (`6px` pad) and avoiding `control_rects` (`4px` pad), staying strictly below top window chrome.
/// Interleaves near-overlay margins with far viewport gutters/edges so dense toolbars or tables beside
/// a popover never fill the probe prefix before clean outer margins are tried.
pub(super) fn compute_outside_point_candidates_excluding_rects(
    win_rect: (i32, i32, i32, i32),
    ov_rect: (i32, i32, i32, i32),
    extra_excluded_rects: &[(i32, i32, i32, i32)],
    control_rects: &[(i32, i32, i32, i32)],
) -> Vec<(i32, i32)> {
    if win_rect.2 <= 0 || win_rect.3 <= 0 || ov_rect.2 < 0 || ov_rect.3 < 0 {
        return Vec::new();
    }
    let (wl, wt, ww, wh) = (
        win_rect.0 as i64,
        win_rect.1 as i64,
        win_rect.2 as i64,
        win_rect.3 as i64,
    );
    let (wr, wb) = (wl.saturating_add(ww), wt.saturating_add(wh));
    let (ol, ot, ow, oh) = (
        ov_rect.0 as i64,
        ov_rect.1 as i64,
        ov_rect.2 as i64,
        ov_rect.3 as i64,
    );
    let (or, ob) = (ol.saturating_add(ow), ot.saturating_add(oh));
    // Stay strictly below title/tab/toolbar top chrome so `dismiss` never clicks Back/tabs/Close.
    let safe_top = if wh >= 480 {
        (wh.saturating_mul(13) / 100).clamp(112, 240)
    } else {
        (wh / 4).max(48).min(wh.saturating_sub(16).max(0))
    };
    let min_y = wt.saturating_add(safe_top);
    let corner_y = min_y.saturating_add(12);
    let candidates = [
        // Interleave near-overlay margins with far viewport gutters/edges within the first 12 slots.
        (ol.saturating_sub(28), ot.saturating_add(oh / 2)),
        (wr.saturating_sub(24), ot.saturating_add(oh / 2)),
        (or.saturating_add(28), ot.saturating_add(oh / 2)),
        (wl.saturating_add(20), ot.saturating_add(oh / 2)),
        (ol.saturating_add(ow / 2), ob.saturating_add(28)),
        (wr.saturating_sub(24), wb.saturating_sub(80)),
        (ol.saturating_sub(56), ot.saturating_add(oh.saturating_mul(3) / 4)),
        (wl.saturating_add(ww / 2), wb.saturating_sub(36)),
        (or.saturating_add(56), ot.saturating_add(oh.saturating_mul(3) / 4)),
        (wl.saturating_add(12), wb.saturating_sub(140)),
        (ol.saturating_add(ow / 4), ob.saturating_add(44)),
        (wr.saturating_sub(12), wb.saturating_sub(140)),
        (ol.saturating_add(ow.saturating_mul(3) / 4), ob.saturating_add(44)),
        (wr.saturating_sub(48), wb.saturating_sub(36)),
        (wl.saturating_add(24), wb.saturating_sub(36)),
        (wl.saturating_add(ww / 2), wb.saturating_sub(96)),
        (ol.saturating_sub(28), ot.saturating_add((oh / 4).min(40))),
        (wr.saturating_sub(24), corner_y),
        (or.saturating_add(28), ot.saturating_add((oh / 4).min(40))),
        (wl.saturating_add(24), corner_y),
        (ol.saturating_add(ow / 2), ot.saturating_sub(28)),
        (wl.saturating_add(ww / 3), corner_y),
    ];
    let mut out = Vec::with_capacity(candidates.len());
    for (x, y) in candidates {
        if x < wl.saturating_add(8)
            || x > wr.saturating_sub(8)
            || y < min_y
            || y > wb.saturating_sub(8)
        {
            continue;
        }
        if x >= ol.saturating_sub(6)
            && x <= or.saturating_add(6)
            && y >= ot.saturating_sub(6)
            && y <= ob.saturating_add(6)
        {
            continue;
        }
        let (Ok(xi), Ok(yi)) = (i32::try_from(x), i32::try_from(y)) else {
            continue;
        };
        let pt = (xi, yi);
        if point_excluded_by_rects(pt, extra_excluded_rects, 6)
            || point_excluded_by_rects(pt, control_rects, 4)
        {
            continue;
        }
        if !out.contains(&pt) {
            out.push(pt);
        }
    }
    out
}

#[cfg(test)]
fn compute_outside_point(
    win_rect: (i32, i32, i32, i32),
    ov_rect: (i32, i32, i32, i32),
    items: &[Item],
) -> Option<(i32, i32)> {
    compute_outside_point_candidates(win_rect, ov_rect, items)
        .into_iter()
        .next()
}

/// Discovers top-level popup menus (`#32768`, `ComboLBox`, `Xaml_WindowedPopupClass`,
/// `Microsoft.UI.Content.PopupWindowSiteBridge`, `PopupHost`, `DropDown`, `*Popup*`, `*ToolSaveBits*`),
/// owned tool windows, focused `<75%` same-PID flyouts, and popup dialogs above `target_hwnd` in
/// Win32 Z-order (`J10.2`), walking up to 1024 total HWNDs so invisible Windows 11 system/IME/cloaked
/// topmost windows never hide active popups.
pub(super) fn discover_popup_hwnds(
    target_hwnd: u32,
    win_rect: (i32, i32, i32, i32),
) -> Vec<(u32, u32, &'static str, (i32, i32, i32, i32))> {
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
    let parent_main_rect = (win_rect.2 > 0 && win_rect.3 > 0)
        .then_some((win_rect.0, win_rect.1, win_rect.2 as u32, win_rect.3 as u32));
    let target_mon = super::privilege::window_monitor_rect(target_hwnd);
    let mut out = Vec::new();
    unsafe {
        if GetWindowThreadProcessId(target, &mut target_pid) == 0 || target_pid == 0 {
            return out;
        }
        let fg = GetForegroundWindow();
        let mut inspect_candidate = |cur: HWND| {
            let cur_u32 = cur as usize as u32;
            if cur.is_null()
                || cur == target
                || out.iter().any(|&(h, _, _, _)| h == cur_u32)
                || IsWindowVisible(cur) == 0
                || IsIconic(cur) != 0
            {
                return;
            }
            let mut cloaked = 0u32;
            let _ =
                DwmGetWindowAttribute(cur, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
            let mut affinity = 0u32;
            let excluded = GetWindowDisplayAffinity(cur, &mut affinity) != 0
                && affinity == WDA_EXCLUDEFROMCAPTURE;
            let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
            if cloaked != 0 || excluded || (ex & WS_EX_TRANSPARENT) != 0 {
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(cur, &mut pid);
            if pid == 0 || pid == std::process::id() {
                return;
            }
            let mut class_buf = [0u16; 128];
            let clen = GetClassNameW(cur, class_buf.as_mut_ptr(), class_buf.len() as i32);
            let class = if clen > 0 {
                String::from_utf16_lossy(&class_buf[..clen as usize])
            } else {
                String::new()
            };
            let is_sys_menu = matches!(
                class.as_str(),
                "#32768"
                    | "ComboLBox"
                    | "Xaml_WindowedPopupClass"
                    | "Microsoft.UI.Content.PopupWindowSiteBridge"
                    | "PopupHost"
                    | "DropDown"
            );
            if !is_sys_menu && pid != target_pid {
                return;
            }
            let mut rect = RECT::default();
            let has_rect = DwmGetWindowAttribute(
                cur,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                &mut rect as *mut _ as _,
                std::mem::size_of::<RECT>() as u32,
            ) == 0
                || GetWindowRect(cur, &mut rect) != 0;
            if !has_rect {
                return;
            }
            let w = rect.right.saturating_sub(rect.left);
            let h = rect.bottom.saturating_sub(rect.top);
            if w < 40 || h < 24 {
                return;
            }
            let style = GetWindowLongW(cur, GWL_STYLE) as u32;
            let mut has_owner = false;
            {
                let mut ow = GetWindow(cur, GW_OWNER);
                for _ in 0..6 {
                    if ow.is_null() || ow == cur {
                        break;
                    }
                    if ow == target {
                        has_owner = true;
                        break;
                    }
                    let mut opid = 0u32;
                    GetWindowThreadProcessId(ow, &mut opid);
                    if opid == target_pid {
                        has_owner = true;
                        break;
                    }
                    let next = GetWindow(ow, GW_OWNER);
                    if next == ow {
                        break;
                    }
                    ow = next;
                }
            }
            let title_empty = GetWindowTextLengthW(cur) == 0;
            let mon = super::privilege::window_monitor_rect(cur_u32).or(target_mon);
            let kind = super::privilege::classify_popup_overlay_candidate_with_focus(
                &class,
                style,
                ex,
                has_owner,
                cur == fg,
                title_empty,
                (rect.left, rect.top, w as u32, h as u32),
                parent_main_rect,
                mon,
            );
            if let Some(kind) = kind {
                out.push((cur_u32, pid, kind, (rect.left, rect.top, w, h)));
            }
        };

        let mut cur = GetTopWindow(null_mut());
        let mut walked = 0usize;
        let mut visible_seen = 0usize;
        while !cur.is_null() && cur != target && walked < 1024 && visible_seen < 96 {
            walked += 1;
            if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
                visible_seen += 1;
                inspect_candidate(cur);
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
        // Always inspect the real Win32 foreground window even if transient Z-order placed it beyond the scan.
        if !fg.is_null() && fg != target {
            inspect_candidate(fg);
        }
    }
    coalesce_popup_order_for_main(&mut out, target_hwnd, win_rect);
    out
}

/// Fast Win32 Z-order check returning whether `target_hwnd` currently has any open popup menu,
/// flyout (`#32768`, `*Popup*`, `PopupWindowSiteBridge`), or same-PID popup/owned dialog above it.
pub(super) fn has_open_popup_hwnd(target_hwnd: u32) -> bool {
    let win_rect = super::privilege::window_info_fast(target_hwnd)
        .map(|i| (i.rect.0, i.rect.1, i.rect.2 as i32, i.rect.3 as i32))
        .unwrap_or((0, 0, 0, 0));
    !discover_popup_hwnds(target_hwnd, win_rect).is_empty()
}

/// Counts non-overlay controls inside the main client body (below standard ~44px caption bar on full windows).
pub(super) fn count_body_uia_items(items: &[Item], win_rect: (i32, i32, i32, i32)) -> usize {
    let body_top = if win_rect.3 > 160 {
        win_rect.1.saturating_add(44)
    } else {
        win_rect.1
    };
    items
        .iter()
        .filter(|it| !it.in_overlay && (it.rect.1 + it.rect.3 / 2) >= body_top)
        .count()
}

/// Filters out phantom empty `Chrome_WidgetWin_*` helper/shadow windows (`title == ""` and
/// `controls.is_empty()`) while keeping genuine dialogs (`#32770`, `Credential Dialog Xaml Host`),
/// native menus, and real Chrome permission/password/download bubbles with a title or controls.
pub(super) fn should_keep_browser_native_overlay(
    class: &str,
    title: &str,
    kind: &str,
    controls: &[Value],
) -> bool {
    if matches!(kind, "file_or_print_dialog" | "security_dialog") || class == "#32770" {
        return true;
    }
    if class.starts_with("Chrome_WidgetWin_") && title.trim().is_empty() && controls.is_empty() {
        return false;
    }
    true
}

/// 2–6ms `UIA_Document`-pruned scan of native browser dialogs/bubbles (`#32770`, `Credential Dialog Xaml Host`,
/// Chromium permission/WebAuthn/download/password `Chrome_WidgetWin_*` popups, `#32768` menus) for Chrome × Jianlai Co-Op.
pub(super) fn scan_browser_overlays(browser_pid: Option<u32>) -> Vec<Value> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetForegroundWindow, GetTopWindow, GetWindow, GetWindowLongW, IsIconic,
            IsWindowVisible, GWL_EXSTYLE, GWL_STYLE, GW_HWNDNEXT, GW_OWNER, WS_EX_TOOLWINDOW,
            WS_EX_TRANSPARENT, WS_POPUP,
        },
    };
    let mut candidates: Vec<(u32, u32, String, String, &'static str, [i32; 4])> = Vec::new();
    unsafe {
        let fg = GetForegroundWindow();
        let mut cur = GetTopWindow(null_mut());
        for _ in 0..96 {
            if cur.is_null() || candidates.len() >= 6 {
                break;
            }
            let hwnd_u32 = cur as usize as u32;
            if IsWindowVisible(cur) != 0
                && IsIconic(cur) == 0
                && !super::privilege::is_window_cloaked(hwnd_u32)
            {
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                if (ex & WS_EX_TRANSPARENT) == 0 && hwnd_u32 != 0 {
                    if let Some(info) = super::privilege::window_info_fast(hwnd_u32) {
                        if info.pid != std::process::id()
                            && info.rect.2 >= 48
                            && info.rect.3 >= 28
                        {
                            let owner_hwnd: HWND = GetWindow(cur, GW_OWNER);
                            let owner_info = (!owner_hwnd.is_null())
                                .then(|| super::privilege::window_info_fast(owner_hwnd as usize as u32))
                                .flatten();
                            let belongs_to_browser = match browser_pid {
                                Some(bp) => {
                                    info.pid == bp
                                        || owner_info.as_ref().is_some_and(|o| o.pid == bp)
                                }
                                None => {
                                    super::privilege::is_browser_exe_stem(&info.exe_stem)
                                        || owner_info.as_ref().is_some_and(|o| {
                                            super::privilege::is_browser_exe_stem(&o.exe_stem)
                                        })
                                }
                            };
                            let kind_opt: Option<&'static str> = if info.class
                                == "Credential Dialog Xaml Host"
                                && (cur == fg || browser_pid.is_none() || !owner_hwnd.is_null())
                            {
                                Some("security_dialog")
                            } else if info.class == "#32770"
                                && (belongs_to_browser || (browser_pid.is_none() && cur == fg))
                            {
                                Some("file_or_print_dialog")
                            } else if matches!(
                                info.class.as_str(),
                                "#32768"
                                    | "Xaml_WindowedPopupClass"
                                    | "Microsoft.UI.Content.PopupWindowSiteBridge"
                            ) && (belongs_to_browser || cur == fg)
                            {
                                Some("native_menu")
                            } else if belongs_to_browser
                                && info.class.starts_with("Chrome_WidgetWin_")
                                && (!owner_hwnd.is_null()
                                    || (style & WS_POPUP) != 0
                                    || (ex & WS_EX_TOOLWINDOW) != 0)
                                && (info.rect.2 <= 900 || info.rect.3 <= 760)
                            {
                                Some("browser_bubble")
                            } else {
                                None
                            };
                            if let Some(kind) = kind_opt {
                                candidates.push((
                                    hwnd_u32,
                                    info.pid,
                                    info.class,
                                    info.title,
                                    kind,
                                    [
                                        info.rect.0,
                                        info.rect.1,
                                        info.rect.2 as i32,
                                        info.rect.3 as i32,
                                    ],
                                ));
                            }
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }

    let mut out = Vec::with_capacity(candidates.len());
    for (hwnd, pid, class, title, kind, rect) in candidates {
        let controls: Vec<Value> = start_query_with_doc_mode(
            hwnd,
            None,
            6,
            32,
            None,
            Duration::from_millis(65),
            180,
            true,
            true,
        )
        .and_then(|p| p.wait())
        .map(|rep| {
            rep.items
                .into_iter()
                .map(|it| {
                    let cx = it.rect.0 + it.rect.2 / 2;
                    let cy = it.rect.1 + it.rect.3 / 2;
                    json!({
                        "name": it.name,
                        "role": it.role,
                        "automationId": it.automation_id,
                        "screen": [cx, cy],
                    })
                })
                .collect()
        })
        .unwrap_or_default();
        if !should_keep_browser_native_overlay(&class, &title, kind, &controls) {
            continue;
        }
        out.push(json!({
            "windowId": hwnd,
            "pid": pid,
            "class": class,
            "title": title,
            "kind": kind,
            "screenRect": rect,
            "controls": controls,
        }));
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
        UIA_IsScrollItemPatternAvailablePropertyId,
        UIA_IsLegacyIAccessiblePatternAvailablePropertyId,
        UIA_LegacyIAccessibleDefaultActionPropertyId,
        UIA_ValueValuePropertyId,
        UIA_ValueIsReadOnlyPropertyId,
        UIA_ToggleToggleStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_ScrollVerticallyScrollablePropertyId,
        UIA_ScrollVerticalScrollPercentPropertyId,
        UIA_ScrollVerticalViewSizePropertyId,
        UIA_ExpandCollapseExpandCollapseStatePropertyId,
        UIA_AriaRolePropertyId,
        UIA_AriaPropertiesPropertyId,
        UIA_ItemStatusPropertyId,
        UIA_IsDialogPropertyId,
        UIA_NativeWindowHandlePropertyId,
    ] {
        let _ = cache.AddProperty(prop);
    }

    let walker = automation.ControlViewWalker().map_err(|e| e.to_string())?;
    let control_cond = automation
        .ControlViewCondition()
        .map_err(|e| e.to_string())?;
    let false_var = VARIANT::from(false);
    let not_offscreen_prop = automation
        .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false_var)
        .map_err(|e| e.to_string())?;
    let not_offscreen_cond = automation
        .CreateAndCondition(&control_cond, &not_offscreen_prop)
        .unwrap_or_else(|_| control_cond.clone());

    let handler: IUIAutomationFocusChangedEventHandler = FocusVersionHandler.into();
    let registered = automation
        .AddFocusChangedEventHandler(None, &handler)
        .ok()
        .map(|()| handler);

    Ok((
        automation,
        cache,
        walker,
        control_cond,
        not_offscreen_cond,
        registered,
    ))
}

#[allow(clippy::too_many_arguments)]
fn query(
    (automation, cache, walker, control_cond, not_offscreen_cond, _): &Tools,
    hwnd: u32,
    focused_popup: Option<super::privilege::ActivePopupWindow>,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    max_deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
    prune_web_document: bool,
    allow_doc_unlock: bool,
) -> Result<Report, String> {
    let started = Instant::now();
    unsafe {
        let sys_hwnd = hwnd as usize as windows_sys::Win32::Foundation::HWND;
        if windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(sys_hwnd) != 0
            || windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(sys_hwnd) == 0
        {
            return Err("窗口当前不可见（已最小化或被隐藏），先让它显示在桌面上再观察".into());
        }
        let mut main_pid = 0u32;
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
            sys_hwnd,
            &mut main_pid,
        );

        let timeout_ms = if interactive_only {
            deadline.as_millis().clamp(70, 140) as u32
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
        let mut best_overlay: Option<(Option<u32>, &'static str, Rect, Rect)> = None;
        let mut best_scroll: Option<(ScrollInfo, i64)> = None;
        let mut popup_rects: Vec<(i32, i32, i32, i32)> = Vec::new();
        let mut walked_hwnds: Vec<u32> = Vec::with_capacity(8);

        let self_popup = super::privilege::is_popup_or_menu_window(hwnd).or_else(|| {
            focused_popup.filter(|fp| fp.window_id == hwnd)
        });
        if let Some(sp) = self_popup {
            best_overlay = Some((Some(sp.window_id), sp.kind, sp.rect, sp.rect));
        }

        let mut popup_list = discover_popup_hwnds(hwnd, win_rect);
        if let Some(fp) = focused_popup {
            if fp.window_id != hwnd && !popup_list.iter().any(|p| p.0 == fp.window_id) {
                popup_list.insert(0, (fp.window_id, fp.pid, fp.kind, fp.rect));
            }
        }
        if let Some(sp) = self_popup {
            if sp.window_id != hwnd && !popup_list.iter().any(|p| p.0 == sp.window_id) {
                popup_list.insert(0, (sp.window_id, sp.pid, sp.kind, sp.rect));
            }
        }
        coalesce_popup_order_for_main(&mut popup_list, hwnd, win_rect);

        // 1. Walk top-level popup menus / dialogs above `hwnd` first (`J10.2`: preserves `pop_hwnd`/`pop_pid`,
        //    coalesces nested child popups onto the outermost popup, wakes & merges embedded WebView subtrees,
        //    and records `pop_rect` + `best_overlay` even for 100% self-drawn popups with 0 UIA items!).
        let live_fg_hwnd = {
            let raw = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if raw.is_null() { 0 } else { raw as usize as u32 }
        };
        for (pop_hwnd, pop_pid, pop_kind, pop_rect) in popup_list {
            if pop_hwnd == hwnd {
                continue;
            }
            popup_rects.push(pop_rect);
            if best_overlay.is_none() {
                best_overlay = Some((Some(pop_hwnd), pop_kind, pop_rect, pop_rect));
            }
            if walked_hwnds.contains(&pop_hwnd) {
                continue;
            }
            // Share budget proportionally for unfocused non-modal secondary popups (any app) so
            // passive bubbles/toasts never starve `main_hwnd`, while focused interactive popups
            // (menus, extension popups, dialogs) keep the full budget. Always keep `truncated` truthful.
            let pop_is_focused = live_fg_hwnd == pop_hwnd
                || focused_popup.is_some_and(|fp| fp.window_id == pop_hwnd)
                || self_popup.is_some_and(|sp| sp.window_id == pop_hwnd);
            let unfocused_secondary = !pop_is_focused && pop_kind != "dialog";
            let pop_max_items = if unfocused_secondary {
                let rem_items = max_items.saturating_sub(report.items.len());
                report.items.len().saturating_add((rem_items / 2).max(16)).min(max_items)
            } else {
                max_items
            };
            let pop_deadline = if unfocused_secondary {
                let elapsed = started.elapsed();
                let rem = deadline.saturating_sub(elapsed);
                elapsed.saturating_add(rem / 2).min(deadline)
            } else {
                deadline
            };
            let pop_visit_limit = if unfocused_secondary {
                (visit_limit / 2).max(120)
            } else {
                visit_limit.max(600)
            };
            let (_, pop_renders) =
                super::privilege::wake_hosted_render_surfaces(pop_hwnd, !prune_web_document, false);
            let before_len = report.items.len();
            walked_hwnds.push(pop_hwnd);
            if let Ok(pop_root) =
                automation.ElementFromHandleBuildCache(UiaHwnd(pop_hwnd as _), cache)
            {
                walk_bfs(
                    walker,
                    control_cond,
                    not_offscreen_cond,
                    cache,
                    &pop_root,
                    pop_hwnd,
                    pop_pid,
                    depth.max(12),
                    pop_max_items,
                    filter_low.as_deref(),
                    started,
                    pop_deadline,
                    max_deadline,
                    pop_visit_limit,
                    interactive_only,
                    false,
                    false,
                    pop_rect,
                    &[],
                    &mut None,
                    &mut best_scroll,
                    &mut report,
                );
            }
            if !prune_web_document && !pop_renders.is_empty() {
                if report.focused.is_none() && started.elapsed() + Duration::from_millis(45) < max_deadline {
                    if let Some(foc) = query_focused(automation, cache) {
                        report.focused = Some(foc);
                    }
                }
                let pop_doc_sig = focused_document_signature(report.focused.as_ref());
                let mut active_renders: Vec<(u32, u32, (i32, i32, i32, i32), bool, (u64, u64))> =
                    Vec::new();
                for &(rh, rpid, rrect) in &pop_renders {
                    let is_wv = super::privilege::is_webview_render_hwnd(rh);
                    let bus_seqs = super::reactive_bus::hwnd_seqs(rh);
                    let (skip_walk, allow_cold_retry) =
                        super::privilege::inspect_render_surface_probe_state_with_context(
                            rh,
                            is_wv,
                            pop_doc_sig,
                            bus_seqs,
                        );
                    if !skip_walk {
                        active_renders.push((rh, rpid, rrect, allow_cold_retry, bus_seqs));
                    }
                }
                if !active_renders.is_empty() {
                    let any_cold_retry = active_renders.iter().any(|r| r.3);
                    let render_deadline = deadline
                        .max(started.elapsed() + Duration::from_millis(120))
                        .min(max_deadline);
                    let max_passes = if any_cold_retry { 2 } else { 1 };
                    let mut per_hwnd_found = vec![0usize; active_renders.len()];
                    for pass in 0..max_passes {
                        let mut render_found = 0usize;
                        for (idx, &(rh, rpid, rrect, allow_retry, _)) in
                            active_renders.iter().enumerate()
                        {
                            if pass == 1 && !allow_retry {
                                continue;
                            }
                            if report.items.len() >= max_items || started.elapsed() > render_deadline
                            {
                                break;
                            }
                            if pass == 0 {
                                walked_hwnds.push(rh);
                            }
                            let clip_r = intersect_rect(pop_rect, rrect);
                            let pre_r = report.items.len();
                            if let Ok(r_root) =
                                automation.ElementFromHandleBuildCache(UiaHwnd(rh as _), cache)
                            {
                                walk_bfs(
                                    walker,
                                    control_cond,
                                    not_offscreen_cond,
                                    cache,
                                    &r_root,
                                    rh,
                                    rpid,
                                    depth.max(18),
                                    pop_max_items,
                                    filter_low.as_deref(),
                                    started,
                                    if unfocused_secondary { render_deadline.min(pop_deadline) } else { render_deadline },
                                    max_deadline,
                                    if unfocused_secondary { pop_visit_limit } else { visit_limit.max(1400) },
                                    interactive_only,
                                    false,
                                    false,
                                    clip_r,
                                    &[],
                                    &mut None,
                                    &mut best_scroll,
                                    &mut report,
                                );
                            }
                            let delta = report.items.len().saturating_sub(pre_r);
                            per_hwnd_found[idx] += delta;
                            render_found += delta;
                        }
                        if render_found > 0
                            || pass + 1 >= max_passes
                            || filter_low.is_some()
                            || started.elapsed() + Duration::from_millis(55) >= max_deadline
                        {
                            break;
                        }
                        let _ =
                            super::privilege::wake_hosted_render_surfaces(pop_hwnd, true, true);
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    let final_doc_sig = focused_document_signature(report.focused.as_ref()).max(pop_doc_sig);
                    for (idx, &(rh, _, _, allow_retry, bus_seqs)) in active_renders.iter().enumerate() {
                        if allow_retry || per_hwnd_found[idx] > 0 {
                            super::privilege::record_render_surface_probe_result_with_context(
                                rh,
                                per_hwnd_found[idx] > 0,
                                final_doc_sig,
                                bus_seqs,
                            );
                        }
                    }
                }
            }
            if report.items.len() > before_len {
                for item in &mut report.items[before_len..] {
                    item.in_overlay = true;
                }
            }
            if report.items.len() >= max_items || started.elapsed() > deadline {
                break;
            }
        }

        // 2. Walk main window control tree via iterative BFS (+ any hosted render/WebView HWNDs).
        if report.items.len() < max_items && started.elapsed() <= deadline {
            let popup_items_len = report.items.len();
            let popup_visited = report.visited;
            let main_clip = self_popup
                .filter(|sp| sp.window_id != hwnd)
                .map(|sp| intersect_rect(sp.rect, win_rect))
                .unwrap_or(win_rect);
            let main_occluders: &[(i32, i32, i32, i32)] = if self_popup.is_some() {
                &[]
            } else {
                &popup_rects
            };
            walked_hwnds.push(hwnd);
            walk_bfs(
                walker,
                control_cond,
                not_offscreen_cond,
                cache,
                &root,
                hwnd,
                main_pid,
                if !prune_web_document {
                    depth.max(12)
                } else {
                    depth
                },
                max_items,
                filter_low.as_deref(),
                started,
                deadline,
                max_deadline,
                visit_limit,
                interactive_only,
                prune_web_document,
                allow_doc_unlock,
                main_clip,
                main_occluders,
                &mut best_overlay,
                &mut best_scroll,
                &mut report,
            );
            // Universal sparse-tree fallback: if initial UIA pass yielded `body_uia < 3` on a non-pruned
            // window (e.g. a single-HWND custom DirectUI/Skia window without a known framework class or
            // child HWND), trigger a bounded 35ms `WM_GETOBJECT(OBJID_CLIENT)` wake (cached in `WOKEN` so
            // steady state is 0ms!) and re-walk once when newly woken.
            let body_uia = count_body_uia_items(&report.items, win_rect);
            if !prune_web_document
                && filter_low.is_none()
                && body_uia < 3
                && started.elapsed() + Duration::from_millis(45) < max_deadline
                && super::privilege::wake_window_accessibility(
                    hwnd,
                    !prune_web_document,
                    Some(body_uia),
                )
            {
                if started.elapsed() + Duration::from_millis(25) < max_deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                if let Ok(fresh_root) =
                    automation.ElementFromHandleBuildCache(UiaHwnd(hwnd as _), cache)
                {
                    let retry_deadline = deadline
                        .max(started.elapsed() + Duration::from_millis(85))
                        .min(max_deadline);
                    report.items.truncate(popup_items_len);
                    report.visited = popup_visited;
                    report.truncated = false;
                    report.truncated_by = None;
                    walk_bfs(
                        walker,
                        control_cond,
                        not_offscreen_cond,
                        cache,
                        &fresh_root,
                        hwnd,
                        main_pid,
                        depth.max(12),
                        max_items,
                        filter_low.as_deref(),
                        started,
                        retry_deadline,
                        max_deadline,
                        visit_limit.saturating_add(240),
                        interactive_only,
                        prune_web_document,
                        allow_doc_unlock,
                        main_clip,
                        main_occluders,
                        &mut best_overlay,
                        &mut best_scroll,
                        &mut report,
                    );
                }
            }

            // Merge child / overlapping hosted render HWNDs (WebView2, CEF, XWeb, `Chrome_RenderWidgetHostHWND`)
            // whenever `!prune_web_document` and the parent walk hasn't already surfaced their DOM controls!
            // Uses `inspect_render_surface_probe_state` (`10s` TTL) so non-WebView DirectUI render HWNDs
            // (e.g. `MMUIRenderSubWindowHW`) never repeatedly stall on cold-AX sleep/re-walk every frame.
            if !prune_web_document && report.items.len() < max_items {
                let (_, main_renders) =
                    super::privilege::wake_hosted_render_surfaces(hwnd, true, false);
                let main_doc_sig = focused_document_signature(report.focused.as_ref());
                let pending_renders: Vec<(u32, u32, (i32, i32, i32, i32), bool, (u64, u64))> =
                    main_renders
                        .into_iter()
                        .filter_map(|(rh, rpid, rrect)| {
                            if walked_hwnds.contains(&rh)
                                || report
                                    .items
                                    .iter()
                                    .filter(|it| rect_contains(rrect, it.rect))
                                    .count()
                                    >= 2
                            {
                                return None;
                            }
                            let is_wv = super::privilege::is_webview_render_hwnd(rh);
                            let bus_seqs = super::reactive_bus::hwnd_seqs(rh);
                            let (skip_walk, allow_cold_retry) =
                                super::privilege::inspect_render_surface_probe_state_with_context(
                                    rh,
                                    is_wv,
                                    main_doc_sig,
                                    bus_seqs,
                                );
                            (!skip_walk).then_some((rh, rpid, rrect, allow_cold_retry, bus_seqs))
                        })
                        .collect();
                if !pending_renders.is_empty() {
                    let any_cold_retry = pending_renders.iter().any(|r| r.3);
                    let max_passes = if any_cold_retry { 2 } else { 1 };
                    let render_deadline = deadline
                        .max(started.elapsed() + Duration::from_millis(120))
                        .min(max_deadline);
                    let mut per_hwnd_found = vec![0usize; pending_renders.len()];
                    for pass in 0..max_passes {
                        let mut added = 0usize;
                        for (idx, &(rh, rpid, rrect, allow_retry, _)) in
                            pending_renders.iter().enumerate()
                        {
                            if pass == 1 && !allow_retry {
                                continue;
                            }
                            if report.items.len() >= max_items || started.elapsed() > render_deadline
                            {
                                break;
                            }
                            let clip_r = intersect_rect(main_clip, rrect);
                            let pre_r = report.items.len();
                            if let Ok(r_root) =
                                automation.ElementFromHandleBuildCache(UiaHwnd(rh as _), cache)
                            {
                                walk_bfs(
                                    walker,
                                    control_cond,
                                    not_offscreen_cond,
                                    cache,
                                    &r_root,
                                    rh,
                                    rpid,
                                    depth.max(18),
                                    max_items,
                                    filter_low.as_deref(),
                                    started,
                                    render_deadline,
                                    max_deadline,
                                    visit_limit.max(1400),
                                    interactive_only,
                                    false,
                                    false,
                                    clip_r,
                                    main_occluders,
                                    &mut best_overlay,
                                    &mut best_scroll,
                                    &mut report,
                                );
                            }
                            let delta = report.items.len().saturating_sub(pre_r);
                            per_hwnd_found[idx] += delta;
                            added += delta;
                        }
                        if added > 0
                            || pass + 1 >= max_passes
                            || filter_low.is_some()
                            || started.elapsed() + Duration::from_millis(55) >= max_deadline
                        {
                            break;
                        }
                        let _ = super::privilege::wake_hosted_render_surfaces(hwnd, true, true);
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    let final_doc_sig = focused_document_signature(report.focused.as_ref()).max(main_doc_sig);
                    for (idx, &(rh, _, _, allow_retry, bus_seqs)) in pending_renders.iter().enumerate() {
                        if allow_retry || per_hwnd_found[idx] > 0 {
                            super::privilege::record_render_surface_probe_result_with_context(
                                rh,
                                per_hwnd_found[idx] > 0,
                                final_doc_sig,
                                bus_seqs,
                            );
                        }
                    }
                }
            }
            if self_popup.is_some() && report.items.len() > popup_items_len {
                for item in &mut report.items[popup_items_len..] {
                    item.in_overlay = true;
                }
            }
        }

        let fallback_area = best_overlay
            .map(|(_, _, r, _)| (r.2.max(0) as i64) * (r.3.max(0) as i64))
            .filter(|&a| a > 0)
            .unwrap_or((win_rect.2.max(0) as i64) * (win_rect.3.max(0) as i64));
        prune_wrapper_group_items(&mut report.items, fallback_area);
        contextualize_compact_close_items(&mut report.items);

        // 3. Prioritize overlay controls first and compute outsidePoint strictly outside the outer popup's raw rect.
        //    When an in-window web/UIA overlay (`ov_wid.is_none()`) already tagged its own DOM/portal subtree items
        //    (`already_tagged`), NEVER promote occluded main-page background controls via `rect_contains`!
        if let Some((ov_wid, kind, ov_rect, surface_rect)) = best_overlay {
            let has_confirm = finalize_overlay_items(&mut report.items, ov_wid, ov_rect);
            if ov_wid.is_some() || report.items.iter().any(|i| i.in_overlay) {
                report.items.sort_by_key(|i| !i.in_overlay);
                // No blank-point probe here: it would touch the occluding foreground window in background mode
                // and every caller (capture/act/elements) re-probes the real surface rect on demand.
                report.overlay = Some(OverlayInfo {
                    window_id: ov_wid.or(Some(hwnd)),
                    kind,
                    rect: ov_rect,
                    surface_rect,
                    has_confirm,
                });
            }
        }
        report.scroll = best_scroll.map(|(s, _)| s);
        report.elapsed_ms = started.elapsed().as_millis();
        Ok(report)
    }
}

const CTX_IN_DOC: u8 = 1 << 0;
const CTX_IN_MAIN_LANDMARK: u8 = 1 << 1;
const CTX_IN_PRIMARY_ROOT: u8 = 1 << 2;
const CTX_IN_LANDMARK_CHROME: u8 = 1 << 3;
const CTX_DOC_TRAILING_PORTAL: u8 = 1 << 4;

#[allow(clippy::too_many_arguments)]
unsafe fn walk_bfs(
    walker: &IUIAutomationTreeWalker,
    control_cond: &IUIAutomationCondition,
    not_offscreen_cond: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    root: &IUIAutomationElement,
    owner_hwnd: u32,
    owner_pid: u32,
    max_depth: usize,
    max_items: usize,
    filter: Option<&str>,
    started: Instant,
    deadline: Duration,
    max_deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
    prune_web_document: bool,
    allow_doc_unlock: bool,
    win_rect: (i32, i32, i32, i32),
    occluding_popups: &[(i32, i32, i32, i32)],
    best_overlay: &mut Option<(Option<u32>, &'static str, Rect, Rect)>,
    best_scroll: &mut Option<(ScrollInfo, i64)>,
    report: &mut Report,
) {
    let mut queue: VecDeque<(IUIAutomationElement, usize, (i32, i32, i32, i32), u8, u16)> =
        VecDeque::new();
    queue.push_back((root.clone(), 0usize, win_rect, 0u8, 0u16));
    let mut doc_state: DocPruneState<(IUIAutomationElement, (i32, i32, i32, i32))> =
        DocPruneState::new(prune_web_document, allow_doc_unlock);
    let mut eff_max_depth = max_depth;
    let mut eff_visit_limit = visit_limit;
    let mut eff_deadline = deadline;
    let mut retried_cold_doc = false;

    let mut best_sem_ov_prio: u8 = if best_overlay.is_some() { 4 } else { 0 };
    let mut next_sem_ov_token: u16 = 0;
    let mut winning_sem_ov_token: u16 = 0;
    let mut doc_rect: Option<(i32, i32, i32, i32)> = None;
    let mut main_landmark_rect: Option<(i32, i32, i32, i32)> = None;
    let mut primary_root_rect: Option<(i32, i32, i32, i32)> = None;
    let mut portal_candidates: Vec<((i32, i32, i32, i32), bool, bool)> = Vec::new();
    let items_base = report.items.len();
    let mut item_ctx_flags: Vec<(u8, u16)> = Vec::new();

    let check_restricted_doc_unlock = |el: &IUIAutomationElement, k: UIA_CONTROLTYPE_ID| -> bool {
        if !matches!(k, UIA_EditControlTypeId | UIA_DocumentControlTypeId) {
            return false;
        }
        if let Some(val) = unsafe {
            el.GetCachedPropertyValue(UIA_ValueValuePropertyId)
                .ok()
                .and_then(|v| var_str(&v))
        } {
            if super::privilege::is_extension_restricted_browser_page(&val) {
                return true;
            }
        }
        if k == UIA_DocumentControlTypeId {
            if let Ok(cname) = unsafe { el.CachedName() } {
                if super::privilege::is_extension_restricted_browser_page(&cname.to_string()) {
                    return true;
                }
            }
        }
        false
    };

    let apply_doc_unlock =
        |doc_state: &mut DocPruneState<(IUIAutomationElement, (i32, i32, i32, i32))>,
         eff_max_depth: &mut usize,
         eff_visit_limit: &mut usize,
         eff_deadline: &mut Duration,
         queue: &mut VecDeque<(IUIAutomationElement, usize, (i32, i32, i32, i32), u8, u16)>| {
            let replayed = doc_state.unlock();
            *eff_max_depth = (*eff_max_depth).max(18);
            *eff_visit_limit = (*eff_visit_limit).max(BROWSER_DOC_VISIT_LIMIT);
            *eff_deadline = (*eff_deadline).max(BROWSER_DOC_FAST_DEADLINE.min(max_deadline));
            let _ = super::privilege::wake_hosted_render_surfaces(owner_hwnd, true, false);
            for ((el, cr), lvl) in replayed {
                queue.push_back((el, lvl, cr, CTX_IN_DOC, 0u16));
            }
        };

    'bfs: while let Some((node, level, cur_clip, ctx_flags, sem_ov_tok)) = queue.pop_front() {
        report.visited += 1;
        if report.visited > eff_visit_limit {
            report.mark_truncated("visitLimit");
            break 'bfs;
        }
        if started.elapsed() > eff_deadline {
            report.mark_truncated("deadline");
            break 'bfs;
        }

        if node
            .CachedHasKeyboardFocus()
            .map(|b| b.as_bool())
            .unwrap_or(false)
        {
            let info = focused_info_from_cached(&node);
            if report.focused.is_none() || (!info.is_top_level_window && level > 0) {
                report.focused = Some(info);
            }
        }

        let kind = node.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        if doc_state.can_unlock() && check_restricted_doc_unlock(&node, kind) {
            apply_doc_unlock(
                &mut doc_state,
                &mut eff_max_depth,
                &mut eff_visit_limit,
                &mut eff_deadline,
                &mut queue,
            );
        }
        // J7.2: Prune web document DOM ONLY when `browser_*` can actually serve the page!
        // While `doc_state.can_unlock()` is true, buffer skipped documents in `deferred_docs` so
        // if Omnibox (`UIA_Edit`) reveals a restricted URL at a deeper BFS level, we replay them!
        if level > 0
            && kind == UIA_DocumentControlTypeId
            && doc_state.should_defer_or_prune_doc((node.clone(), cur_clip), level)
        {
            continue;
        }

        let raw_rect_opt = node.CachedBoundingRectangle().ok().and_then(|r| {
            let (w, h) = (
                r.right.saturating_sub(r.left),
                r.bottom.saturating_sub(r.top),
            );
            (w > 0 && h > 0).then_some((r.left, r.top, w, h))
        });
        let is_offscreen = node.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false);
        if should_prune_offscreen_node(is_offscreen, kind, raw_rect_opt, cur_clip) {
            continue;
        }
        let clipped_rect_opt = if level == 0 {
            raw_rect_opt
        } else {
            raw_rect_opt.and_then(|r| clip_uia_item_rect(r, cur_clip))
        };
        if level > 0 && raw_rect_opt.is_some() && clipped_rect_opt.is_none() && !is_container_kind(kind)
        {
            continue;
        }

        let aria_role = node
            .GetCachedPropertyValue(UIA_AriaRolePropertyId)
            .ok()
            .and_then(|v| var_str(&v))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let is_dialog = node
            .GetCachedPropertyValue(UIA_IsDialogPropertyId)
            .ok()
            .and_then(|v| var_bool(&v))
            .unwrap_or(false);

        let mut next_ctx = ctx_flags;
        if matches!(
            aria_role.as_str(),
            "navigation" | "banner" | "contentinfo" | "complementary"
        ) {
            next_ctx |= CTX_IN_LANDMARK_CHROME;
        }
        if kind == UIA_DocumentControlTypeId {
            next_ctx |= CTX_IN_DOC;
            if let Some(cr) = clipped_rect_opt {
                let area = (cr.2 as i64) * (cr.3 as i64);
                let prev_a = doc_rect
                    .map(|d| (d.2 as i64) * (d.3 as i64))
                    .unwrap_or(0);
                if area > prev_a {
                    doc_rect = Some(cr);
                }
            }
        }
        if aria_role == "main" {
            next_ctx |= CTX_IN_MAIN_LANDMARK;
            if let Some(cr) = clipped_rect_opt {
                if cr.2 >= 200 && cr.3 >= 140 {
                    let area = (cr.2 as i64) * (cr.3 as i64);
                    let prev_a = main_landmark_rect
                        .map(|m| (m.2 as i64) * (m.3 as i64))
                        .unwrap_or(0);
                    if area > prev_a {
                        main_landmark_rect = Some(cr);
                    }
                }
            }
        } else if (ctx_flags & CTX_IN_DOC) != 0
            && (ctx_flags & (CTX_IN_PRIMARY_ROOT | CTX_DOC_TRAILING_PORTAL)) == 0
            && primary_root_rect.is_none()
            && is_container_kind(kind)
            && kind != UIA_DocumentControlTypeId
        {
            if let (Some(cr), Some(dr)) = (clipped_rect_opt, doc_rect) {
                let ca = (cr.2 as i64) * (cr.3 as i64);
                let da = (dr.2 as i64) * (dr.3 as i64);
                if da > 0 && ca * 100 >= da * 65 {
                    primary_root_rect = Some(cr);
                    next_ctx |= CTX_IN_PRIMARY_ROOT;
                }
            }
        }

        // J4: Exclude `AriaRole == "tooltip"` / `UIA_ToolTip` from `overlay`, and detect both
        // semantic web/UIA overlays (`IsDialog`, `listbox|menu|dialog|alertdialog`) AND floating
        // portal popovers mounted outside `<main>`'s subtree!
        let mut next_sem_ov_tok = sem_ov_tok;
        if level > 0 && !is_offscreen {
            if let Some(rect) = clipped_rect_opt {
                let ref_r = doc_rect.unwrap_or(win_rect);
                if let Some((ov_kind, prio)) = classify_in_window_overlay_node(
                    kind, &aria_role, is_dialog, rect, win_rect, ref_r,
                ) {
                    if prio >= best_sem_ov_prio {
                        *best_overlay = Some((None, ov_kind, rect, rect));
                        best_sem_ov_prio = prio;
                        next_sem_ov_token = next_sem_ov_token.saturating_add(1);
                        winning_sem_ov_token = next_sem_ov_token;
                        next_sem_ov_tok = next_sem_ov_token;
                    }
                } else if (next_ctx & CTX_IN_DOC) != 0
                    && matches!(
                        kind,
                        UIA_GroupControlTypeId
                            | UIA_PaneControlTypeId
                            | UIA_CustomControlTypeId
                            | UIA_ListControlTypeId
                            | UIA_TableControlTypeId
                            | UIA_DataGridControlTypeId
                    )
                    && !matches!(
                        aria_role.as_str(),
                        "tooltip"
                            | "main"
                            | "navigation"
                            | "banner"
                            | "contentinfo"
                            | "complementary"
                            | "region"
                            | "status"
                            | "log"
                    )
                    && rect.2 >= 80
                    && rect.3 >= 48
                    && portal_candidates.len() < 48
                {
                    portal_candidates.push((
                        rect,
                        (next_ctx & CTX_IN_MAIN_LANDMARK) != 0,
                        (next_ctx & CTX_IN_PRIMARY_ROOT) != 0,
                    ));
                }
            }
        }

        let scroll_state = read_scroll(&node);
        if !is_offscreen {
            if let (Some((pct, view_size)), Some(rect)) = (scroll_state, clipped_rect_opt) {
                let area = (rect.2 as i64) * (rect.3 as i64);
                if rect.2 >= 180 && rect.3 >= 140 && view_size < 96.0 && pct < 98.5 {
                    if best_scroll.as_ref().is_none_or(|(_, best_a)| area > *best_a) {
                        *best_scroll = Some((
                            ScrollInfo {
                                rect,
                                percent: pct,
                                view_size,
                            },
                            area,
                        ));
                    }
                }
            }
        }

        if level > 0 && !is_offscreen {
            if let Some(item) = describe(
                walker,
                control_cond,
                cache,
                &node,
                kind,
                &aria_role,
                clipped_rect_opt,
                scroll_state,
                level,
                owner_hwnd,
                owner_pid,
                filter,
                interactive_only,
                (next_ctx & CTX_IN_DOC) != 0,
            ) {
                let occluded_by_popup = occluding_popups
                    .iter()
                    .any(|&pr| rect_contains(pr, item.rect));
                if !occluded_by_popup
                    && !report.items.iter().any(|ex| near_duplicate_item(ex, &item))
                {
                    report.items.push(item);
                    item_ctx_flags.push((next_ctx, next_sem_ov_tok));
                    if report.items.len() >= max_items {
                        report.mark_truncated("itemLimit");
                        break 'bfs;
                    }
                }
            }
        }

        if level >= eff_max_depth {
            continue;
        }

        let next_clip = match clipped_rect_opt {
            Some(cr)
                if level > 0
                    && matches!(kind, UIA_DocumentControlTypeId | UIA_WindowControlTypeId) =>
            {
                intersect_rect(cur_clip, cr)
            }
            _ => cur_clip,
        };

        let mut repetitive_siblings = 0usize;
        // J7.1: Batch BOTH structural containers (`control_cond`) AND virtualized lists (`not_offscreen_cond`)
        // in 1 single cross-process RPC instead of 200+ serial `GetNextSibling` RPCs!
        let batch_cond = if is_non_list_container(kind) {
            Some(control_cond)
        } else if is_virtualized_list_container(kind) {
            Some(not_offscreen_cond)
        } else {
            None
        };
        if let Some(cond) = batch_cond {
            if let Ok(mut children) = node.FindAllBuildCache(TreeScope_Children, cond, cache) {
                let mut len = children.Length().unwrap_or(0).max(0);
                // Cold Chromium `WM_GETOBJECT` wake may finish populating `UIA_Document` 20–35ms asynchronously.
                if len == 0
                    && !retried_cold_doc
                    && !doc_state.prune_web_document
                    && kind == UIA_DocumentControlTypeId
                    && started.elapsed() + Duration::from_millis(50) < eff_deadline
                {
                    retried_cold_doc = true;
                    std::thread::sleep(Duration::from_millis(35));
                    if let Ok(re_children) = node.FindAllBuildCache(TreeScope_Children, cond, cache)
                    {
                        len = re_children.Length().unwrap_or(0).max(0);
                        children = re_children;
                    }
                }
                let doc_order = (kind == UIA_DocumentControlTypeId && len >= 2)
                    .then(|| document_child_visit_order(len as usize));
                // Preserve DOM-order `primary_root_rect` selection when trailing `<body>` portal
                // siblings are visited ahead of child `0`, so a full-viewport fixed backdrop
                // wrapper never steals `CTX_IN_PRIMARY_ROOT` from the primary app root.
                let doc_trailing_cutoff: Option<i32> = if doc_order.is_some()
                    && primary_root_rect.is_none()
                {
                    let first_large = doc_rect.and_then(|dr| {
                        let da = (dr.2 as i64).saturating_mul(dr.3 as i64);
                        (da > 0).then(|| {
                            (0..len).find(|&i| {
                                let Ok(el) = children.GetElement(i) else { return false };
                                let ck = el.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
                                if !is_container_kind(ck) || ck == UIA_DocumentControlTypeId {
                                    return false;
                                }
                                if el.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false) {
                                    return false;
                                }
                                el.CachedBoundingRectangle()
                                    .ok()
                                    .and_then(|r| {
                                        let w = r.right.saturating_sub(r.left);
                                        let h = r.bottom.saturating_sub(r.top);
                                        (w > 0 && h > 0)
                                            .then_some((r.left, r.top, w, h))
                                            .and_then(|rect| clip_uia_item_rect(rect, next_clip))
                                    })
                                    .is_some_and(|cr| {
                                        let ca = (cr.2 as i64).saturating_mul(cr.3 as i64);
                                        ca.saturating_mul(100) >= da.saturating_mul(65)
                                    })
                            })
                        })
                        .flatten()
                    });
                    Some(first_large.map_or_else(
                        || (len as usize).saturating_sub(DOC_TRAILING_PORTAL_COUNT).max(1) as i32,
                        |p| p.saturating_add(1),
                    ))
                } else {
                    None
                };
                for step_i in 0..(len as usize) {
                    let idx = doc_order.as_ref().map_or(step_i, |o| o[step_i]) as i32;
                    if started.elapsed() > eff_deadline {
                        report.mark_truncated("deadline");
                        break 'bfs;
                    }
                    let Ok(element) = children.GetElement(idx) else {
                        report.mark_truncated("queryFailed");
                        continue;
                    };
                    let child_kind = element.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
                    if doc_state.can_unlock() && check_restricted_doc_unlock(&element, child_kind) {
                        apply_doc_unlock(
                            &mut doc_state,
                            &mut eff_max_depth,
                            &mut eff_visit_limit,
                            &mut eff_deadline,
                            &mut queue,
                        );
                    }
                    let child_rect = element.CachedBoundingRectangle().ok().and_then(|r| {
                        let (w, h) = (
                            r.right.saturating_sub(r.left),
                            r.bottom.saturating_sub(r.top),
                        );
                        (w > 0 && h > 0).then_some((r.left, r.top, w, h))
                    });
                    let child_offscreen = element
                        .CachedIsOffscreen()
                        .map(|v| v.as_bool())
                        .unwrap_or(false);
                    if should_prune_offscreen_node(
                        child_offscreen,
                        child_kind,
                        child_rect,
                        next_clip,
                    ) {
                        continue;
                    }
                    if child_rect.is_some()
                        && child_rect.and_then(|r| clip_uia_item_rect(r, next_clip)).is_none()
                        && !is_container_kind(child_kind)
                    {
                        continue;
                    }
                    if child_kind == UIA_DocumentControlTypeId
                        && doc_state.should_defer_or_prune_doc((element.clone(), next_clip), level + 1)
                    {
                        continue;
                    }
                    let in_viewport =
                        child_rect.is_none_or(|r| clip_uia_item_rect(r, next_clip).is_some());
                    if should_break_repetitive_siblings(
                        interactive_only,
                        filter.is_some(),
                        in_viewport,
                        child_kind,
                        &mut repetitive_siblings,
                    ) {
                        break;
                    }
                    let child_ctx = if doc_trailing_cutoff.is_some_and(|cut| idx >= cut) {
                        next_ctx | CTX_DOC_TRAILING_PORTAL
                    } else {
                        next_ctx
                    };
                    queue.push_back((element, level + 1, next_clip, child_ctx, next_sem_ov_tok));
                }
                continue;
            }
        }

        let leaf_name_empty = matches!(
            kind,
            UIA_CheckBoxControlTypeId | UIA_RadioButtonControlTypeId
        ) && node
            .CachedName()
            .map(|v| v.to_string().trim().is_empty())
            .unwrap_or(true);
        if is_leaf_control_kind(kind, leaf_name_empty) {
            continue;
        }
        let mut child = match relative_cached(walker, cache, &node, true) {
            Some(child) => child,
            None => {
                report.mark_truncated("queryFailed");
                continue;
            }
        };
        while let Some(element) = child {
            if started.elapsed() > eff_deadline {
                report.mark_truncated("deadline");
                break 'bfs;
            }
            let child_kind = element.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
            let child_rect = element.CachedBoundingRectangle().ok().and_then(|r| {
                let (w, h) = (
                    r.right.saturating_sub(r.left),
                    r.bottom.saturating_sub(r.top),
                );
                (w > 0 && h > 0).then_some((r.left, r.top, w, h))
            });
            let child_offscreen = element
                .CachedIsOffscreen()
                .map(|v| v.as_bool())
                .unwrap_or(false);
            if doc_state.can_unlock() && check_restricted_doc_unlock(&element, child_kind) {
                apply_doc_unlock(
                    &mut doc_state,
                    &mut eff_max_depth,
                    &mut eff_visit_limit,
                    &mut eff_deadline,
                    &mut queue,
                );
            }
            let prune_offscreen =
                should_prune_offscreen_node(child_offscreen, child_kind, child_rect, next_clip)
                    || (child_rect.is_some()
                        && child_rect.and_then(|r| clip_uia_item_rect(r, next_clip)).is_none()
                        && !is_container_kind(child_kind));
            let defer_doc = !prune_offscreen
                && child_kind == UIA_DocumentControlTypeId
                && doc_state.should_defer_or_prune_doc((element.clone(), next_clip), level + 1);
            let prune = prune_offscreen || defer_doc;
            if !prune {
                let in_viewport =
                    child_rect.is_none_or(|r| clip_uia_item_rect(r, next_clip).is_some());
                if should_break_repetitive_siblings(
                    interactive_only,
                    filter.is_some(),
                    in_viewport,
                    child_kind,
                    &mut repetitive_siblings,
                ) {
                    break;
                }
                let next_sibling = relative_cached(walker, cache, &element, false);
                queue.push_back((element, level + 1, next_clip, next_ctx, next_sem_ov_tok));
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

    if winning_sem_ov_token != 0 {
        for (it, &(_, tok)) in report.items[items_base..].iter_mut().zip(item_ctx_flags.iter()) {
            if tok == winning_sem_ov_token {
                it.in_overlay = true;
            }
        }
    } else if best_overlay.map_or(true, |(_, _, r, _)| {
        // HiDPI: the same one-row strip is ~68 physical px on a 2x display, so the bar scales with the window.
        let min_h = (win_rect.3 / 12).clamp(48, 120);
        r.2 < 80 || r.3 < min_h
    }) && !portal_candidates.is_empty() {
        // A single-row strip (e.g. one tag row of a dropdown that UIA reports first) is not the panel the user
        // is choosing from, so the enclosing floating portal still gets to claim it.
        let doc_or_win = doc_rect.unwrap_or(win_rect);
        let scoped_items = &report.items[items_base..];
        let (portal_selection, main_mask) = if let Some(mr) = main_landmark_rect {
            let outside_main: Vec<(i32, i32, i32, i32)> = portal_candidates
                .iter()
                .filter_map(|&(r, in_m, _)| (!in_m).then_some(r))
                .collect();
            let mask = CTX_IN_MAIN_LANDMARK | CTX_IN_LANDMARK_CHROME;
            let outside_items: Vec<Item> = scoped_items
                .iter()
                .zip(item_ctx_flags.iter())
                .filter(|&(_, &(flags, _))| (flags & mask) == 0)
                .map(|(it, _)| it.clone())
                .collect();
            (
                floating_portal_bounds(win_rect, doc_or_win, mr, &outside_main, &outside_items),
                mask,
            )
        } else if let Some(pr) = primary_root_rect {
            let outside_root: Vec<(i32, i32, i32, i32)> = portal_candidates
                .iter()
                .filter_map(|&(r, _, in_r)| (!in_r).then_some(r))
                .collect();
            let mask = CTX_IN_PRIMARY_ROOT | CTX_IN_LANDMARK_CHROME;
            let outside_items: Vec<Item> = scoped_items
                .iter()
                .zip(item_ctx_flags.iter())
                .filter(|&(_, &(flags, _))| (flags & mask) == 0)
                .map(|(it, _)| it.clone())
                .collect();
            (
                floating_portal_bounds(win_rect, doc_or_win, pr, &outside_root, &outside_items),
                mask,
            )
        } else {
            (None, 0)
        };
        if let Some((prect, surface)) = portal_selection {
            *best_overlay = Some((None, "popover", prect, surface));
            for (it, &(flags, _)) in report.items[items_base..].iter_mut().zip(item_ctx_flags.iter()) {
                if (flags & main_mask) == 0 && rect_contains(prect, it.rect) {
                    it.in_overlay = true;
                }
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
    if has(UIA_IsInvokePatternAvailablePropertyId) {
        mask |= PAT_INVOKE;
    }
    if has(UIA_IsValuePatternAvailablePropertyId) {
        mask |= PAT_VALUE;
    }
    if has(UIA_IsTogglePatternAvailablePropertyId) {
        mask |= PAT_TOGGLE;
    }
    if has(UIA_IsSelectionItemPatternAvailablePropertyId) {
        mask |= PAT_SELECT;
    }
    if has(UIA_IsScrollPatternAvailablePropertyId) {
        mask |= PAT_SCROLL;
    }
    if has(UIA_IsExpandCollapsePatternAvailablePropertyId) {
        mask |= PAT_EXPAND;
    }
    if has(UIA_IsScrollItemPatternAvailablePropertyId) {
        mask |= PAT_SCROLL_ITEM;
    }
    // Only advertise `PAT_LEGACY_IA` when `LegacyIAccessible.DefaultAction` is non-empty,
    // so inert MSAA panes/labels never pretend to support semantic click!
    if has(UIA_IsLegacyIAccessiblePatternAvailablePropertyId) {
        let has_default_act = node
            .GetCachedPropertyValue(UIA_LegacyIAccessibleDefaultActionPropertyId)
            .ok()
            .and_then(|v| var_str(&v))
            .is_some();
        if has_default_act {
            mask |= PAT_LEGACY_IA;
        }
    }
    mask
}

unsafe fn synthesize_compact_child_label(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    let mut child = relative_cached(walker, cache, node, true).flatten();
    let mut visited_siblings = 0usize;
    while let Some(el) = child {
        visited_siblings += 1;
        if visited_siblings > 6 || parts.len() >= 4 {
            break;
        }
        let cname = el
            .CachedName()
            .map(|v| v.to_string().trim().to_string())
            .unwrap_or_default();
        if !cname.is_empty() && !is_generic_close_or_clear_name(&cname) {
            parts.push(cname);
        } else {
            let ckind = el.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
            if matches!(
                ckind,
                UIA_GroupControlTypeId | UIA_CustomControlTypeId | UIA_PaneControlTypeId
            ) {
                let mut gchild = relative_cached(walker, cache, &el, true).flatten();
                let mut g_seen = 0usize;
                while let Some(gel) = gchild {
                    g_seen += 1;
                    if g_seen > 4 || parts.len() >= 4 {
                        break;
                    }
                    let gname = gel
                        .CachedName()
                        .map(|v| v.to_string().trim().to_string())
                        .unwrap_or_default();
                    if !gname.is_empty() && !is_generic_close_or_clear_name(&gname) {
                        parts.push(gname);
                    }
                    gchild = relative_cached(walker, cache, &gel, false).flatten();
                }
            }
        }
        child = relative_cached(walker, cache, &el, false).flatten();
    }
    synthesize_label_from_parts(&parts, 4, 80)
}

unsafe fn contextualize_close_from_uia_neighbors(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
    close_rect: (i32, i32, i32, i32),
) -> Option<String> {
    // 1. Check immediate UIA previous sibling (e.g. `<span class="chip-content">United States</span>`
    //    `UIA_TextControlTypeId` right beside `<span aria-label="close">×</span>` when `interactive_only` skipped `Text`).
    if let Some(prev) = prev_sibling_cached(walker, cache, node) {
        let pname = prev
            .CachedName()
            .map(|v| v.to_string().trim().to_string())
            .unwrap_or_default();
        let clean = strip_contextual_in_suffix(&pname);
        let char_len = clean.chars().count();
        if char_len > 0 && char_len <= 40 && !is_generic_close_or_clear_name(clean) {
            if let Ok(pr) = prev.CachedBoundingRectangle() {
                let pw = pr.right.saturating_sub(pr.left);
                let ph = pr.bottom.saturating_sub(pr.top);
                // Allow up to 2.25x DPI scale on physical coordinates (`<= 96px` height, `<= 640px` width, `<= 32px` gap).
                if pw > 0 && pw <= 640 && ph > 0 && ph <= 96 {
                    let prect = (pr.left, pr.top, pw, ph);
                    let v_ov = vertical_overlap_px(prect, close_rect) as i64;
                    let min_h = close_rect.3.min(ph).max(1) as i64;
                    let gap = close_rect.0 as i64 - (prect.0 as i64 + pw as i64);
                    if v_ov * 2 >= min_h && (-16..=32).contains(&gap) {
                        return Some(clean.to_string());
                    }
                }
            }
        }
    }
    // 2. Check immediate UIA parent (editable `Edit`/`ComboBox` or compact chip wrapper with `Name`/`Value`).
    if let Some(parent) = parent_cached(walker, cache, node) {
        let pkind = parent.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let pname = parent
            .CachedName()
            .map(|v| v.to_string().trim().to_string())
            .unwrap_or_default();
        if matches!(pkind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId) {
            let read_only = parent
                .GetCachedPropertyValue(UIA_ValueIsReadOnlyPropertyId)
                .ok()
                .and_then(|v| var_bool(&v))
                .unwrap_or(false);
            if !read_only {
                if !pname.is_empty() && !is_generic_close_or_clear_name(&pname) {
                    return Some(pname.chars().take(40).collect());
                }
                if let Some(pval) = parent
                    .GetCachedPropertyValue(UIA_ValueValuePropertyId)
                    .ok()
                    .and_then(|v| var_str(&v))
                    .filter(|s| s != "***" && !is_generic_close_or_clear_name(s))
                {
                    return Some(pval.chars().take(40).collect());
                }
            }
        }
        let clean = strip_contextual_in_suffix(&pname);
        let char_len = clean.chars().count();
        if char_len > 0 && char_len <= 40 && !is_generic_close_or_clear_name(clean) {
            if let Ok(pr) = parent.CachedBoundingRectangle() {
                let pw = pr.right.saturating_sub(pr.left);
                let ph = pr.bottom.saturating_sub(pr.top);
                if pw > 0 && pw <= 480 && ph > 0 && ph <= 88 {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

/// Parses `UIA_AriaPropertiesPropertyId` (e.g. `"sort=descending;readonly=true"`) or `ItemStatus`
/// into `Some("ascending")` | `Some("descending")`.
pub(super) fn parse_aria_sort_direction(aria_props: &str, item_status: &str) -> Option<&'static str> {
    for part in aria_props.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        if matches!(key.as_str(), "sort" | "aria-sort") {
            match v.trim().to_ascii_lowercase().as_str() {
                "ascending" | "asc" => return Some("ascending"),
                "descending" | "desc" => return Some("descending"),
                "none" | "other" => return None,
                _ => {}
            }
        }
    }
    let st = item_status.trim().to_ascii_lowercase();
    if !st.is_empty() {
        for part in st.split([';', ',']) {
            let p = part.trim();
            if matches!(p, "sort=ascending" | "aria-sort=ascending" | "sorted ascending") {
                return Some("ascending");
            }
            if matches!(p, "sort=descending" | "aria-sort=descending" | "sorted descending") {
                return Some("descending");
            }
        }
    }
    None
}

pub(super) fn aria_props_is_popup_trigger(aria_props: &str) -> bool {
    aria_props.split(';').filter_map(|p| p.split_once('=')).any(|(k, v)| {
        let (key, val) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
        (matches!(key.as_str(), "haspopup" | "aria-haspopup") && !val.is_empty() && val != "false")
            || (matches!(key.as_str(), "expanded" | "aria-expanded") && val == "true")
    })
}

/// Returns `"ascending"` / `"descending"` only for unambiguous literal `↑` / `↓` glyph text.
pub(super) fn literal_sort_arrow(text: &str) -> Option<&'static str> {
    if text.contains('⇅') || text.contains('↕') {
        return None;
    }
    match (text.contains('↑'), text.contains('↓')) {
        (true, false) => Some("ascending"),
        (false, true) => Some("descending"),
        _ => None,
    }
}

unsafe fn detect_header_child_sort_direction(
    control_cond: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
) -> Option<&'static str> {
    let Ok(children) = node.FindAllBuildCache(TreeScope_Children, control_cond, cache) else {
        return None;
    };
    let len = children.Length().unwrap_or(0).clamp(0, 6);
    let (mut asc, mut desc) = (false, false);
    for idx in 0..len {
        let Ok(el) = children.GetElement(idx) else {
            break;
        };
        if !el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
            if let Ok(n) = el.CachedName() {
                match literal_sort_arrow(&n.to_string()) {
                    Some("ascending") => asc = true,
                    Some("descending") => desc = true,
                    _ => {}
                }
            }
        }
    }
    match (asc, desc) {
        (true, false) => Some("ascending"),
        (false, true) => Some("descending"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn describe(
    walker: &IUIAutomationTreeWalker,
    control_cond: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
    kind: UIA_CONTROLTYPE_ID,
    aria_role: &str,
    rect_opt: Option<(i32, i32, i32, i32)>,
    raw_scroll: Option<(f64, f64)>,
    depth: usize,
    owner_hwnd: u32,
    owner_pid: u32,
    filter: Option<&str>,
    interactive_only: bool,
    in_doc: bool,
) -> Option<Item> {
    let rect = rect_opt?;
    if rect.2 < 4 || rect.3 < 4 {
        return None;
    }
    if interactive_only && (kind == UIA_ToolTipControlTypeId || aria_role == "tooltip") {
        return None;
    }
    // Suppress bogus `scroll` percentages on tiny `< 120x100` physical-px widgets (e.g. 60x60 floating avatars).
    let scroll = raw_scroll.filter(|_| rect.2 >= 120 && rect.3 >= 100);
    let mut name = node
        .CachedName()
        .map(|v| v.to_string().trim().to_string())
        .unwrap_or_default();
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
    let focusable = node
        .CachedIsKeyboardFocusable()
        .map(|v| v.as_bool())
        .unwrap_or(false);
    let is_pwd = node.CachedIsPassword().map(|v| v.as_bool()).unwrap_or(false);
    let mut patterns = read_cached_patterns(node);
    if is_pwd {
        // J2.1: Never advertise ValuePattern on password fields (`CurrentValue` masks/errors).
        patterns &= !PAT_VALUE;
    }
    // J3: Treat `(patterns & (PAT_EXPAND | PAT_TOGGLE | PAT_SELECT)) != 0` as interactive alongside
    // `PAT_INVOKE | PAT_LEGACY_IA` so custom ARIA/AntD/Electron selects/tabs/switches surface cleanly!
    let _ = in_doc;
    let pattern_interactive =
        (patterns & (PAT_INVOKE | PAT_LEGACY_IA | PAT_EXPAND | PAT_TOGGLE | PAT_SELECT)) != 0;
    let interactive =
        is_interactive_kind(kind) || pattern_interactive || is_interactive_aria_role(aria_role);
    let icon_sized = rect.2 >= 8 && rect.3 >= 8 && rect.2 <= 120 && rect.3 <= 120;

    // J3: Synthesize label from immediate child `Text`/`Name` nodes (up to 4 children, `<= 80` chars)
    // for compact interactive `Group`/`Custom`/`ComboBox`/`Button`/`ListItem` (`w <= 960, h <= 144` physical px).
    if name.is_empty()
        && (interactive || focusable)
        && rect.2 <= 960
        && rect.3 <= 144
        && matches!(
            kind,
            UIA_GroupControlTypeId
                | UIA_CustomControlTypeId
                | UIA_ComboBoxControlTypeId
                | UIA_ButtonControlTypeId
                | UIA_ListItemControlTypeId
                | UIA_DataItemControlTypeId
                | UIA_HeaderItemControlTypeId
        )
    {
        name = synthesize_compact_child_label(walker, cache, node);
    }

    // J3: Reject nameless `Group`/`Pane`/`Custom` (`name.is_empty() && scroll.is_none()`) larger than
    // `96x96` even when `!automation_id.is_empty()` (eliminating giant portal wrappers like `[29] 组 1125x582`).
    if should_reject_nameless_container(kind, &name, scroll.is_some(), rect) {
        return None;
    }

    if interactive_only {
        if !interactive && scroll.is_none() && !(focusable && !name.is_empty()) {
            return None;
        }
        if name.is_empty()
            && automation_id.is_empty()
            && !matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId)
            && scroll.is_none()
            && !(icon_sized
                && (pattern_interactive
                    || is_interactive_aria_role(aria_role)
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
        && !(icon_sized && pattern_interactive)
    {
        return None;
    }

    // J3: Contextualize compact close/clear/dismiss/× controls directly from UIA neighbors when present.
    if rect.2 <= 72 && rect.3 <= 72 && is_generic_close_or_clear_name(&name) {
        if let Some(ctx) = contextualize_close_from_uia_neighbors(walker, cache, node, rect) {
            name = format!("{} (in: {ctx})", name.trim());
        }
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
            .and_then(|v| var_str_max(&v, 240))
            .map(|s| if is_pwd { "***".to_string() } else { s })
    } else {
        None
    };

    let sort = if kind == UIA_HeaderItemControlTypeId
        || matches!(aria_role, "columnheader" | "rowheader")
    {
        let cached_aria_props = node
            .GetCachedPropertyValue(UIA_AriaPropertiesPropertyId)
            .ok()
            .and_then(|v| var_str(&v))
            .unwrap_or_default();
        let item_status = node
            .GetCachedPropertyValue(UIA_ItemStatusPropertyId)
            .ok()
            .and_then(|v| var_str(&v))
            .unwrap_or_default();
        parse_aria_sort_direction(&cached_aria_props, &item_status)
            .or_else(|| literal_sort_arrow(&name))
            .or_else(|| detect_header_child_sort_direction(control_cond, cache, node))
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

    let is_plain_button = kind == UIA_ButtonControlTypeId && plain_button(kind, patterns,
        &aria_properties(node.GetCachedPropertyValue(UIA_AriaPropertiesPropertyId).ok().as_ref()));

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
        sort,
        in_overlay: false,
        owner_hwnd,
        owner_pid,
        runtime_id,
        patterns,
        is_plain_button,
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

unsafe fn prev_sibling_cached(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
) -> Option<IUIAutomationElement> {
    let mut raw = null_mut();
    (walker.vtable().GetPreviousSiblingElementBuildCache)(
        walker.as_raw(),
        node.as_raw(),
        cache.as_raw(),
        &mut raw,
    )
    .ok()
    .ok()?;
    (!raw.is_null()).then(|| IUIAutomationElement::from_raw(raw))
}

unsafe fn parent_cached(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    node: &IUIAutomationElement,
) -> Option<IUIAutomationElement> {
    let mut raw = null_mut();
    (walker.vtable().GetParentElementBuildCache)(
        walker.as_raw(),
        node.as_raw(),
        cache.as_raw(),
        &mut raw,
    )
    .ok()
    .ok()?;
    (!raw.is_null()).then(|| IUIAutomationElement::from_raw(raw))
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
            if !flag.swap(true, Ordering::AcqRel) {
                leaked.fetch_add(1, Ordering::AcqRel);
            }
            assert_eq!(leaked.load(Ordering::Acquire), 1);
        }
        assert_eq!(
            leaked.load(Ordering::Acquire),
            0,
            "counter must recover when hung worker exits"
        );
    }

    #[test]
    fn semantic_pattern_gating_legacy_iaccessible_and_identity_guards() {
        assert!(semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_LEGACY_IA, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Toggle));
        assert!(!semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Toggle));
        assert!(semantic_pattern_supported(
            PAT_VALUE,
            &SemanticOp::SetValue {
                text: "hi".into(),
                clear: true
            }
        ));
        assert!(semantic_pattern_supported(PAT_SELECT, &SemanticOp::Select));

        // J2.2: `point_element_matches_target` rejects cross-window hits and duplicate-name RuntimeId mismatches!
        let target = SemanticTarget {
            hwnd: 100,
            pid: Some(500),
            runtime_id: vec![42, 1001],
            name: "确定".into(),
            automation_id: String::new(),
            screen_pt: (200, 200),
            patterns: PAT_INVOKE,
            allow_point_probe: true,
        };
        assert!(point_element_matches_target(
            &target,
            100,
            500,
            &[42, 1001],
            "",
            "确定"
        ));
        assert!(
            !point_element_matches_target(&target, 999, 888, &[42, 1001], "", "确定"),
            "foreign foreground window must never match"
        );
        assert!(
            !point_element_matches_target(&target, 100, 500, &[42, 2002], "", "确定"),
            "different RuntimeId with same name ('确定'/'删除') must never match"
        );

        assert_eq!(normalize_line_endings("a\r\nb\rc"), "a\nb\nc");

        let outcome = perform_semantic_action(
            SemanticTarget {
                hwnd: 0,
                pid: None,
                runtime_id: vec![],
                name: "Canvas".into(),
                automation_id: String::new(),
                screen_pt: (0, 0),
                patterns: 0,
                allow_point_probe: false,
            },
            SemanticOp::Click,
        );
        assert_eq!(
            outcome,
            SemanticOutcome::Fallback("control_lacks_semantic_pattern".into())
        );
    }

    #[test]
    fn versioned_tree_cache_invalidates_on_focus_bus_epoch_window_or_ttl() {
        let t0 = Instant::now();
        let entry = CachedTree {
            win_sig: (0, 0, 1000, 700, 42),
            focus_ver: 5,
            bus_seqs: (10, 20),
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
        assert!(cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            (10, 20),
            10,
            t0 + Duration::from_millis(200)
        ));
        // ReactiveUiBus non-focus property/structure mutation invalidates cache in 0ms (`M1`).
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            (10, 21),
            10,
            t0 + Duration::from_millis(20)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            6,
            (10, 20),
            10,
            t0 + Duration::from_millis(50)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            (10, 20),
            10,
            t0 + TREE_CACHE_TTL
        ));
    }

    #[test]
    fn scrolled_list_off_viewport_items_do_not_exhaust_repetitive_cap() {
        let mut count = 0;
        // 100 scrolled-above off-viewport items (`in_viewport = false`) must NOT increment `count` (`J7.1`).
        for _ in 0..100 {
            assert!(!should_break_repetitive_siblings(
                true,
                false,
                false,
                UIA_ListItemControlTypeId,
                &mut count
            ));
        }
        assert_eq!(count, 0);
        // Only visible items (`in_viewport = true`) count toward `FAST_REPETITIVE_SIBLING_CAP`.
        for _ in 0..FAST_REPETITIVE_SIBLING_CAP {
            assert!(!should_break_repetitive_siblings(
                true,
                false,
                true,
                UIA_ListItemControlTypeId,
                &mut count
            ));
        }
        assert!(should_break_repetitive_siblings(
            true,
            false,
            true,
            UIA_ListItemControlTypeId,
            &mut count
        ));

        let win = (0, 0, 1200, 800);
        // Off-viewport leaf item with `IsOffscreen == false` (Electron/Chromium scrollable div) is pruned!
        assert!(should_prune_offscreen_node(
            false,
            UIA_ListItemControlTypeId,
            Some((10, -400, 300, 32)),
            win
        ));
        assert!(!should_prune_offscreen_node(
            false,
            UIA_ListItemControlTypeId,
            Some((10, 120, 300, 32)),
            win
        ));
    }

    #[test]
    fn offscreen_containers_inside_window_are_not_pruned_while_leaves_are() {
        let win = (0, 0, 1200, 800);
        assert!(should_prune_offscreen_node(
            true,
            UIA_ButtonControlTypeId,
            Some((100, 100, 80, 30)),
            win
        ));
        assert!(!should_prune_offscreen_node(
            true,
            UIA_PaneControlTypeId,
            Some((0, 0, 1200, 800)),
            win
        ));
        assert!(!should_prune_offscreen_node(
            true,
            UIA_GroupControlTypeId,
            None,
            win
        ));
        assert!(should_prune_offscreen_node(
            true,
            UIA_PaneControlTypeId,
            Some((2500, 0, 400, 400)),
            win
        ));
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
    fn session_733072b5_browser_document_pruning_preserves_chrome_extensions_and_unconnected_browsers() {
        // 1. When Nova Chrome extension is NOT connected (`install_test_connected_uas(&[])`), NEVER prune `UIA_Document`!
        {
            let _none = crate::browser::ext_ws::install_test_connected_uas(&[]);
            assert!(!should_prune_browser_document("chrome", "GitHub - Google Chrome"));
            assert!(!should_prune_browser_document("chrome", "扩展程序 - Google Chrome"));
            assert!(!should_prune_browser_document("msedge", "GitHub - Microsoft Edge"));
        }

        let _chrome_only = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36",
        ]);

        // 2. Even when Chrome is connected, internal browser WebUI & Web Store pages MUST NOT prune `UIA_Document`!
        for restricted in [
            "扩展程序 - Google Chrome",
            "扩展程序 - Nova Chrome - Google Chrome",
            "Extensions - Google Chrome",
            "Extensions - Microsoft\u{200b} Edge",
            "设置 - Google Chrome",
            "Settings - Privacy - Brave",
            "新标签页 - Google Chrome",
            "New Tab - Google Chrome",
            "chrome://extensions/?id=mdicifjlbgnkkdkcbfdnebeghhlamjbm",
            "edge://extensions",
            "about:blank",
            "https://chromewebstore.google.com/detail/nova/mdicifjlbgnkkdkcbfdnebeghhlamjbm",
            "Nova - Chrome 应用商店 - Google Chrome",
        ] {
            assert!(
                !should_prune_browser_document("chrome", restricted),
                "restricted browser page `{restricted}` must keep UIA_Document enabled"
            );
        }

        // 3. Ordinary web pages on the CONNECTED browser (`chrome`) DO prune `UIA_Document` so `browser_*` handles DOM
        //    and `jianlai` toolbar/dialog UIA stays 2–6ms (including pages that merely mention 'settings' in content).
        for normal_web in [
            "GitHub - Pull Requests - Google Chrome",
            "Account Settings Guide | Acme Docs - Google Chrome",
            "How to build Chrome Extensions | Blog - Google Chrome",
        ] {
            assert!(
                should_prune_browser_document("chrome", normal_web),
                "normal connected Chrome web page `{normal_web}` should prune UIA_Document"
            );
            assert!(should_prune_browser_document("chrome.exe", normal_web));
        }

        // 4. Session `4d8f1869`: While ONLY `chrome.exe` is connected, operating `msedge.exe`, `brave.exe`, or
        //    `firefox.exe` MUST NOT prune `UIA_Document` so Edge/Brave/Firefox web forms expose `[id]` controls!
        assert!(!should_prune_browser_document("msedge", "New Issue · GitHub - Microsoft Edge"));
        assert!(!should_prune_browser_document("msedge.exe", "New Issue · GitHub - Microsoft Edge"));
        assert!(!should_prune_browser_document("brave", "New Issue · GitHub - Brave"));
        assert!(!should_prune_browser_document("firefox", "New Issue · GitHub — Mozilla Firefox"));

        // 5. Non-browser Electron apps never prune `UIA_Document`, and `UIA_Document` batches children in 1 RPC.
        assert!(!should_prune_browser_document("Code", "index.ts - Visual Studio Code"));
        assert!(is_non_list_container(UIA_DocumentControlTypeId));

        // 6. Conversely, if the extension is connected in Edge (`Edg/`), Edge normal pages prune while unconnected Chrome keeps DOM!
        drop(_chrome_only);
        let _edge_only = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        ]);
        assert!(should_prune_browser_document("msedge", "How to build Chrome Extensions | Blog - Microsoft Edge"));
        assert!(!should_prune_browser_document("msedge", "Extensions - Microsoft\u{200b} Edge"));
        assert!(!should_prune_browser_document("chrome", "GitHub - Pull Requests - Google Chrome"));
        assert!(!should_prune_browser_document("firefox", "GitHub — Mozilla Firefox"));
    }

    #[test]
    fn session_733072b5_deferred_docs_replay_when_omnibox_unlocks_deeper_than_document() {
        let _chrome_only = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36",
        ]);
        // Case 1: Connected browser on `chrome://flags` (`title = "Experiments - Google Chrome"`).
        // `should_prune_browser_document` initially returns `true` before walking the tree, and in Chromium's
        // Views hierarchy `UIA_Document` (depth 4) is visited BEFORE `OmniboxViewViews` (`UIA_Edit`, depth 6).
        let initial_prune = should_prune_browser_document("chrome", "Experiments - Google Chrome");
        assert!(initial_prune);
        let mut state = DocPruneState::new(initial_prune, true);
        assert!(state.can_unlock());

        // Depth 4: `UIA_Document` is encountered first -> deferred rather than dropped forever!
        assert!(state.should_defer_or_prune_doc("chrome-flags-doc", 4));

        // Depth 6: Omnibox `UIA_Edit` exposes `Value.Value = "chrome://flags"` -> unlocks and replays deferred doc!
        assert!(super::super::privilege::is_extension_restricted_browser_page("chrome://flags"));
        assert!(super::super::privilege::is_extension_restricted_browser_page(
            "chrome-extension://mdicifjlbgnkkdkcbfdnebeghhlamjbm/options.html"
        ));
        let replayed = state.unlock();
        assert_eq!(replayed, vec![("chrome-flags-doc", 4)]);
        assert!(!state.prune_web_document);
        assert!(!state.can_unlock());
        // Replayed document and any nested WebUI sub-documents now pass through unpruned.
        assert!(!state.should_defer_or_prune_doc("chrome-flags-doc", 4));
        assert!(!state.should_defer_or_prune_doc("nested-webui-frame", 8));

        // Case 2: Ordinary web page (`https://github.com/pulls`) never calls `unlock()`, keeping `UIA_Document` pruned.
        let mut normal_web = DocPruneState::new(true, true);
        assert!(normal_web.should_defer_or_prune_doc("github-doc", 4));
        assert!(!super::super::privilege::is_extension_restricted_browser_page("https://github.com/pulls"));
        assert!(normal_web.prune_web_document);

        // Case 3: `SceneBus` `scan_browser_overlays` (`force_prune_web_document = true` -> `allow_unlock = false`)
        // never buffers or unlocks `UIA_Document`, keeping background overlay scans 2–6ms.
        let mut scene_bus = DocPruneState::new(true, false);
        assert!(!scene_bus.can_unlock());
        assert!(scene_bus.should_defer_or_prune_doc("chrome-doc", 4));
        assert!(scene_bus.unlock().is_empty());
        assert!(scene_bus.prune_web_document);
    }

    #[test]
    fn count_body_uia_items_ignores_caption_bar_on_main_windows_and_keeps_small_popups() {
        let mk = |y: i32, h: i32, in_overlay: bool| Item {
            kind: UIA_ButtonControlTypeId,
            role: "button".into(),
            name: "btn".into(),
            automation_id: String::new(),
            rect: (100, y, 32, h),
            depth: 2,
            disabled: false,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay,
            owner_hwnd: 1,
            owner_pid: 2,
            runtime_id: vec![],
            patterns: PAT_INVOKE,
            is_plain_button: true,
        };
        // Un-awakened main window (`win_rect.3 == 800 > 160`) with only 3 Win32 caption buttons (`y = 8..38`)
        // yields `body_uia == 0 < 3`, triggering reactive `WM_GETOBJECT(OBJID_CLIENT)` wake!
        let caption_only = vec![mk(8, 30, false), mk(8, 30, false), mk(8, 30, false)];
        assert_eq!(count_body_uia_items(&caption_only, (0, 0, 1200, 800)), 0);

        // Once client-body controls (`y >= 44`) are exposed, `body_uia >= 3`.
        let with_body = vec![
            mk(8, 30, false),
            mk(120, 32, false),
            mk(180, 32, false),
            mk(240, 32, false),
            mk(300, 32, true), // overlay items excluded from main body count
        ];
        assert_eq!(count_body_uia_items(&with_body, (0, 0, 1200, 800)), 3);

        // Compact frameless popups (`win_rect.3 <= 160`) count controls from `win_rect.1`.
        assert_eq!(count_body_uia_items(&caption_only, (0, 0, 240, 120)), 3);
    }

    #[test]
    fn live_active_tabs_controllability_guides_browser_document_pruning_with_clean_fallback() {
        let chrome_ua =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36";
        let _guard = crate::browser::ext_ws::install_test_active_tabs(&[(
            chrome_ua,
            serde_json::json!([
                { "windowId": 1, "focused": true, "title": "Settings", "url": "https://webapp.example.com/settings", "controllable": true },
                { "windowId": 2, "focused": false, "title": "拡張機能", "url": "chrome://extensions/", "controllable": false },
                { "windowId": 3, "focused": false, "title": "Experiments", "url": "chrome://flags/", "controllable": false },
                { "windowId": 4, "focused": false, "title": "Q4 Report.pdf", "url": "https://acme.com/Q4%20Report.pdf", "controllable": false }
            ]),
        )]);

        // Non-English WebUI, chrome://flags, and PDF viewer keep `UIA_Document` enabled immediately via live `activeTabs`.
        assert!(!should_prune_browser_document("chrome", "拡張機能 - Google Chrome"));
        assert!(!should_prune_browser_document("chrome", "Experiments - Google Chrome"));
        assert!(!should_prune_browser_document("chrome", "Q4 Report.pdf - Google Chrome"));
        // Real HTTPS web app titled `"Settings"` IS controllable (`url = https://webapp.example.com/settings`), so prune!
        assert!(should_prune_browser_document("chrome", "Settings - Google Chrome"));
        // Brand-new window title not yet in `activeTabs` (`None`) falls back cleanly to title heuristic.
        assert!(should_prune_browser_document("chrome", "Brand New Page - Google Chrome"));
        assert!(!should_prune_browser_document("chrome", "设置 - Google Chrome"));
    }

    #[test]
    fn popup_coalescing_viewport_clipping_and_wrapper_group_pruning_for_e5946092() {
        // 1. Outer-popup coalescing: when inner WebView `5178498` (`[172, 232, 437, 327]`) is discovered
        //    ahead of outer popup `6164484` (`[149, 143, 484, 485]`), `6164484` is promoted to index `0`
        //    so `overlay.windowId == 6164484` and `outsidePoint` lands strictly OUTSIDE `6164484` (never at `(159,251)` inside it)!
        let mut popups = vec![
            (5178498u32, 23428u32, "popup", (172, 232, 437, 327)),
            (6164484u32, 23428u32, "popup", (149, 143, 484, 485)),
        ];
        coalesce_popup_order(&mut popups);
        assert_eq!(popups[0].0, 6164484);
        assert_eq!(popups[1].0, 5178498);

        let main_win = (80, 51, 830, 604);
        let outer_ov = popups[0].3;
        let out_pt = compute_outside_point(main_win, outer_ov, &[]).expect("outside point");
        assert!(
            out_pt.0 < outer_ov.0
                || out_pt.0 >= outer_ov.0 + outer_ov.2
                || out_pt.1 < outer_ov.1
                || out_pt.1 >= outer_ov.1 + outer_ov.3,
            "outsidePoint {out_pt:?} must lie strictly outside outer popup {outer_ov:?}"
        );

        // 2. Viewport & `UIA_Document` clipping: unclipped WebView `组` `(172, 232, 437, 616)` (`y_end = 848`)
        //    clips cleanly to `(172, 232, 437, 327)` (`y_end = 559`), and scrolled-offscreen items (`< 4x4`) are dropped!
        let doc_clip = (172, 232, 437, 327);
        let eff_clip = intersect_rect(outer_ov, doc_clip);
        assert_eq!(
            clip_uia_item_rect((172, 232, 437, 616), eff_clip),
            Some(doc_clip)
        );
        assert_eq!(
            clip_uia_item_rect((180, 580, 76, 76), eff_clip),
            None
        );
        assert_eq!(
            clip_uia_item_rect((180, 557, 76, 30), eff_clip),
            None
        );

        // 3. Giant nameless `UIA_GroupControlTypeId` (`组`) spanning `> 50%` of popup/document area is suppressed
        //    when finer-grained child items (`选项`, `按钮`, etc.) exist inside it, while named/childless groups stay!
        let mk_item = |kind: UIA_CONTROLTYPE_ID, role: &str, name: &str, rect: (i32, i32, i32, i32)| Item {
            kind,
            role: role.into(),
            name: name.into(),
            automation_id: String::new(),
            rect,
            depth: 3,
            disabled: false,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: true,
            owner_hwnd: 5178498,
            owner_pid: 23428,
            runtime_id: vec![],
            patterns: PAT_INVOKE,
            is_plain_button: kind == UIA_ButtonControlTypeId,
        };
        let mut items = vec![
            mk_item(UIA_EditControlTypeId, "编辑", "搜索表情", (184, 180, 400, 32)),
            mk_item(UIA_GroupControlTypeId, "组", "", (172, 232, 437, 327)),
            mk_item(UIA_ListItemControlTypeId, "选项", "打工人", (184, 240, 76, 76)),
            mk_item(UIA_ListItemControlTypeId, "选项", "打卡", (270, 240, 76, 76)),
            mk_item(UIA_GroupControlTypeId, "组", "热门分类", (172, 232, 437, 327)),
        ];
        prune_wrapper_group_items(&mut items, (outer_ov.2 as i64) * (outer_ov.3 as i64));
        assert_eq!(items.len(), 4);
        assert!(
            !items.iter().any(|it| it.kind == UIA_GroupControlTypeId && it.name.is_empty()),
            "nameless wrapper Group must be pruned when finer child items exist: {items:?}"
        );
        assert!(items.iter().any(|it| it.name == "打工人"));
        assert!(items.iter().any(|it| it.name == "热门分类"));

        // 4. `coalesce_popup_order_for_main` MUST coalesce inner WebView (`5178498`) into outer popup (`6164484`)
        //    and MUST NEVER coalesce any popup into the main application window (`855782`)!
        let mut with_main = vec![
            (5178498u32, 23428u32, "popup", (172, 232, 437, 327)),
            (6164484u32, 23428u32, "popup", (149, 143, 484, 485)),
            (855782u32, 23428u32, "popup", (80, 51, 830, 604)),
        ];
        coalesce_popup_order_for_main(&mut with_main, 855782, (80, 51, 830, 604));
        assert_eq!(with_main.len(), 2);
        assert_eq!(with_main[0].0, 6164484);
        assert_eq!(with_main[1].0, 5178498);
        assert!(!with_main.iter().any(|p| p.0 == 855782));

        // Focused 0-UIA popup (`4853338`) above main window (`855782`) stays preserved at index 0!
        let mut focused_only = vec![
            (4853338u32, 23428u32, "popup", (149, 143, 484, 485)),
            (855782u32, 23428u32, "popup", (80, 51, 830, 604)),
        ];
        coalesce_popup_order_for_main(&mut focused_only, 855782, (80, 51, 830, 604));
        assert_eq!(focused_only.len(), 1);
        assert_eq!(focused_only[0].0, 4853338);

        // 5. `focused_document_signature` detects UIA_Document mounting & URL transitions:
        assert_eq!(focused_document_signature(None), 0);
        let pane_focus = FocusedInfo {
            role: "窗格".into(),
            runtime_id: vec![],
            name: "Weixin".into(),
            value: None,
            editable: false,
            is_top_level_window: false,
        };
        assert_eq!(focused_document_signature(Some(&pane_focus)), 0);
        let search_doc = FocusedInfo {
            role: "文档".into(),
            runtime_id: vec![],
            name: "表情搜索".into(),
            value: Some("weixin://resourceid/SearchEmotion/app.html?scene=153".into()),
            editable: false,
            is_top_level_window: false,
        };
        let sig1 = focused_document_signature(Some(&search_doc));
        assert_ne!(sig1, 0);
        let search_doc_v2 = FocusedInfo {
            value: Some("weixin://resourceid/SearchEmotion/app.html?scene=154".into()),
            ..search_doc
        };
        let sig2 = focused_document_signature(Some(&search_doc_v2));
        assert_ne!(sig2, 0);
        assert_ne!(sig1, sig2);
    }

    #[test]
    fn j3_j4_custom_controls_wrapper_pruning_contextual_close_and_web_popover_overlays() {
        // 1. J3: Child label synthesis & nameless container rejection (`> 96x96` rejected even with `automation_id`,
        //    while compact `<= 96x96`, named, or scrollable containers are preserved).
        assert_eq!(
            synthesize_label_from_parts(&["Region", "  Global ", "Global"], 4, 80),
            "Region Global"
        );
        assert_eq!(
            synthesize_label_from_parts(&["Metrics", "Digital Revenue($)", "YoY", "+12%", "Extra"], 4, 80),
            "Metrics Digital Revenue($) YoY +12%"
        );
        assert!(should_reject_nameless_container(
            UIA_GroupControlTypeId,
            "",
            false,
            (0, 0, 1125, 582)
        ));
        assert!(!should_reject_nameless_container(
            UIA_GroupControlTypeId,
            "Region Global",
            false,
            (980, 250, 220, 32)
        ));
        assert!(!should_reject_nameless_container(
            UIA_GroupControlTypeId,
            "",
            true,
            (0, 0, 1125, 582)
        ));
        assert!(!should_reject_nameless_container(
            UIA_CustomControlTypeId,
            "",
            false,
            (1290, 748, 24, 24)
        ));

        let mk = |kind: UIA_CONTROLTYPE_ID,
                  role: &str,
                  name: &str,
                  rect: (i32, i32, i32, i32),
                  editable: bool,
                  patterns: u8| Item {
            kind,
            role: role.into(),
            name: name.into(),
            automation_id: "id-any".into(),
            rect,
            depth: 4,
            disabled: false,
            editable,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: false,
            owner_hwnd: 100,
            owner_pid: 200,
            runtime_id: vec![],
            patterns,
            is_plain_button: kind == UIA_ButtonControlTypeId && (patterns & PAT_EXPAND) == 0,
        };

        // 2. J3: Concatenated wrapper `ListItem` enclosing `>= 2` smaller interactive descendants is pruned,
        //    while leaf links and single-item rows remain intact!
        let mut nav_items = vec![
            mk(
                UIA_ListItemControlTypeId,
                "列表项",
                "Market Insights Top Games Steam Charts",
                (16, 180, 210, 120),
                false,
                PAT_SELECT,
            ),
            mk(
                UIA_HyperlinkControlTypeId,
                "超链接",
                "Top Games",
                (28, 220, 180, 32),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_HyperlinkControlTypeId,
                "超链接",
                "Steam Charts",
                (28, 258, 180, 32),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_ListItemControlTypeId,
                "列表项",
                "Settings",
                (16, 320, 210, 36),
                false,
                PAT_INVOKE,
            ),
        ];
        prune_wrapper_group_items(&mut nav_items, 1200 * 800);
        assert_eq!(nav_items.len(), 3);
        assert!(!nav_items
            .iter()
            .any(|i| i.name == "Market Insights Top Games Steam Charts"));
        assert!(nav_items.iter().any(|i| i.name == "Top Games"));
        assert!(nav_items.iter().any(|i| i.name == "Steam Charts"));
        assert!(nav_items.iter().any(|i| i.name == "Settings"));

        // 3. J3: Contextual `close`/`clear`/`×` labels inside `Edit` and adjacent to compact chips (`<= 14px` gap).
        let mut close_items = vec![
            mk(
                UIA_EditControlTypeId,
                "编辑",
                "Search region",
                (900, 300, 260, 34),
                true,
                PAT_VALUE,
            ),
            mk(
                UIA_ButtonControlTypeId,
                "按钮",
                "clear",
                (1132, 308, 18, 18),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_TextControlTypeId,
                "文本",
                "United States",
                (790, 316, 84, 24),
                false,
                0,
            ),
            mk(
                UIA_ImageControlTypeId,
                "图形",
                "close",
                (880, 320, 16, 16),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_ButtonControlTypeId,
                "按钮",
                "Close Dialog",
                (1200, 120, 96, 32),
                false,
                PAT_INVOKE,
            ),
        ];
        contextualize_compact_close_items(&mut close_items);
        assert_eq!(close_items[1].name, "clear (in: Search region)");
        assert_eq!(close_items[3].name, "close (in: United States)");
        assert_eq!(close_items[4].name, "Close Dialog");
        let sem_target = SemanticTarget {
            hwnd: 100,
            pid: Some(200),
            runtime_id: vec![],
            name: close_items[3].name.clone(),
            automation_id: String::new(),
            screen_pt: (888, 328),
            patterns: PAT_INVOKE,
            allow_point_probe: true,
        };
        assert!(point_element_matches_target(
            &sem_target,
            100,
            200,
            &[],
            "",
            "close"
        ));

        // 4. J4: Overlay classification excludes `tooltip` & docked sidebar `menu`, detects `listbox`/`dialog`,
        //    and selects tight floating portal popovers (`420x360`) over giant `portal-root` (`1125x582`) wrappers!
        let win_r = (0, 0, 1400, 820);
        assert_eq!(
            classify_in_window_overlay_node(
                UIA_GroupControlTypeId,
                "tooltip",
                true,
                (580, 290, 220, 64),
                win_r,
                win_r
            ),
            None,
            "passive hover tooltips must never be classified as overlay"
        );
        assert_eq!(
            classify_in_window_overlay_node(
                UIA_MenuControlTypeId,
                "menu",
                false,
                (0, 60, 230, 740),
                win_r,
                win_r
            ),
            None,
            "docked left navigation rail with role=menu must not trigger overlay"
        );
        assert_eq!(
            classify_in_window_overlay_node(
                UIA_ListControlTypeId,
                "listbox",
                false,
                (580, 295, 160, 128),
                win_r,
                win_r
            ),
            Some(("listbox", 3))
        );
        assert_eq!(
            classify_in_window_overlay_node(
                UIA_GroupControlTypeId,
                "",
                true,
                (420, 180, 520, 380),
                win_r,
                win_r
            ),
            Some(("dialog", 2))
        );

        let doc_r = (0, 88, 1400, 732);
        let main_r = (240, 88, 1160, 732);
        let portal_candidates = vec![
            (240, 100, 1125, 582), // giant portal-root union wrapper
            (0, 88, 1400, 76),     // fixed top <div class="navbar"> inside document (must be excluded as docked bar!)
            (880, 296, 420, 360),  // actual Region Global popover
            (1120, 710, 250, 88),  // passive bottom-right toast with only 1 close button
        ];
        let portal_items = vec![
            mk(
                UIA_HyperlinkControlTypeId,
                "超链接",
                "Home",
                (32, 108, 80, 32),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_ButtonControlTypeId,
                "按钮",
                "Account",
                (1280, 108, 88, 32),
                false,
                PAT_INVOKE,
            ),
            mk(
                UIA_EditControlTypeId,
                "编辑",
                "Search",
                (896, 312, 380, 32),
                true,
                PAT_VALUE,
            ),
            mk(
                UIA_CheckBoxControlTypeId,
                "复选框",
                "Select All",
                (896, 356, 120, 24),
                false,
                PAT_TOGGLE,
            ),
            mk(
                UIA_CheckBoxControlTypeId,
                "复选框",
                "United States",
                (896, 392, 160, 24),
                false,
                PAT_TOGGLE,
            ),
            mk(
                UIA_ButtonControlTypeId,
                "按钮",
                "close",
                (1340, 720, 20, 20),
                false,
                PAT_INVOKE,
            ),
        ];
        assert_eq!(
            select_floating_portal_overlay(win_r, doc_r, main_r, &portal_candidates, &portal_items),
            Some((880, 296, 420, 360))
        );
        // When only the fixed top navbar + passive 1-button toast exist (no popover open), returns `None`!
        assert_eq!(
            select_floating_portal_overlay(
                win_r,
                doc_r,
                main_r,
                &[(0, 88, 1400, 76), (1120, 710, 250, 88)],
                &portal_items
            ),
            None
        );
    }

    #[test]
    fn uia_rect_helpers_never_overflow_on_extreme_or_inverted_coords() {
        // Offscreen i32::MIN element with vis_l > 0 and i32::MAX element on negative monitor
        assert_eq!(clip_uia_item_rect((i32::MIN, i32::MIN, 120, 40), (16, 16, 1920, 1080)), None);
        assert_eq!(clip_uia_item_rect((i32::MAX, i32::MAX, 120, 40), (-1920, -1080, 1920, 1080)), None);
        assert_eq!(clip_uia_item_rect((100, 100, -40, -20), (0, 0, 1920, 1080)), None);
        assert_eq!(
            clip_uia_item_rect((-8, -8, 1936, 1056), (0, 0, 1920, 1040)),
            Some((0, 0, 1920, 1040))
        );
        let ir = intersect_rect((i32::MIN, i32::MIN, 50, 50), (20, 20, 800, 600));
        assert_eq!((ir.2, ir.3), (0, 0));
        assert_eq!(vertical_overlap_px((0, i32::MIN, 40, 20), (0, 100, 40, 20)), 0);
        assert_eq!(vertical_overlap_px((0, i32::MAX, 40, 20), (0, -100, 40, 20)), 0);
        assert!(!rects_intersect_expanded((i32::MIN, i32::MIN, 100, 100), (0, 0, 100, 100), 24));
        assert!(!is_docked_nav_bar((i32::MIN, i32::MIN, i32::MAX, i32::MAX), (0, 0, 1920, 1080)));
        assert!(!is_docked_nav_bar((0, 0, -10, -10), (0, 0, 1920, 1080)));

        let mut items = vec![
            Item {
                kind: UIA_TextControlTypeId,
                role: "文本".into(),
                name: "Tag".into(),
                automation_id: String::new(),
                rect: (i32::MIN, 0, 80, 24),
                depth: 1,
                disabled: false,
                editable: false,
                checked: None,
                value: None,
                scroll: None,
                sort: None,
                in_overlay: false,
                owner_hwnd: 1,
                owner_pid: 1,
                runtime_id: vec![],
                patterns: 0,
                is_plain_button: false,
            },
            Item {
                kind: UIA_ButtonControlTypeId,
                role: "按钮".into(),
                name: "close".into(),
                automation_id: String::new(),
                rect: (i32::MAX - 10, 0, 16, 16),
                depth: 1,
                disabled: false,
                editable: false,
                checked: None,
                value: None,
                scroll: None,
                sort: None,
                in_overlay: false,
                owner_hwnd: 1,
                owner_pid: 1,
                runtime_id: vec![],
                patterns: PAT_INVOKE,
                is_plain_button: true,
            },
        ];
        contextualize_compact_close_items(&mut items);
        assert_eq!(items[1].name, "close");
        assert!(!near_duplicate_item(&items[0], &items[1]));
        let _ = select_floating_portal_overlay(
            (i32::MIN, -8, i32::MAX, 1080),
            (0, 0, 1920, 1080),
            (0, 0, 1920, 1080),
            &[(i32::MIN, i32::MIN, 400, 300), (100, 100, -50, -50)],
            &items,
        );
        let _ = compute_outside_point((i32::MIN, i32::MIN, 800, 600), (i32::MIN, i32::MIN, 200, 150), &items);
        let _ = compute_outside_point((i32::MAX - 500, i32::MAX - 400, 500, 400), (i32::MAX - 300, i32::MAX - 200, 200, 150), &items);
        assert_eq!(compute_outside_point((0, 0, -100, -100), (10, 10, 50, 50), &[]), None);
    }

    #[test]
    fn pending_query_wait_returns_completed_report_after_deadline_and_grants_post_capture_grace() {
        let mk_report = |visited: usize, elapsed_ms: u128| Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited,
            elapsed_ms,
        };

        // 1. Report finished while `sample_frame` + `resize` ran past `until`: `wait()` MUST return `Ok`
        //    via `try_recv()` before checking `rem.is_zero()`, never discarding completed UIA results!
        let (tx_done, rx_done) = mpsc::channel();
        tx_done.send(Ok(mk_report(32, 24))).unwrap();
        let expired_until = Instant::now()
            .checked_sub(Duration::from_millis(450))
            .unwrap_or_else(Instant::now);
        let rep = PendingQuery::Async(rx_done, expired_until)
            .wait()
            .expect("already-completed UIA report must not be discarded when until has expired");
        assert_eq!(rep.visited, 32);
        assert_eq!(rep.elapsed_ms, 24);

        // 2. Worker still finishing right after slow capture: 80ms post-capture grace rescues fast completion.
        let (tx_grace, rx_grace) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            let _ = tx_grace.send(Ok(mk_report(19, 41)));
        });
        let grace_until = Instant::now()
            .checked_sub(Duration::from_millis(200))
            .unwrap_or_else(Instant::now);
        let rep_grace = PendingQuery::Async(rx_grace, grace_until)
            .wait()
            .expect("post-capture 80ms grace should allow in-flight fast UIA worker to complete");
        assert_eq!(rep_grace.visited, 19);
        assert_eq!(rep_grace.elapsed_ms, 41);

        // 3. Truly hung query still times out cleanly right after post-capture grace.
        let (_tx_hung, rx_hung) = mpsc::channel::<Result<Report, String>>();
        let t0 = Instant::now();
        let hung_until = Instant::now()
            .checked_sub(Duration::from_millis(300))
            .unwrap_or_else(Instant::now);
        let err = PendingQuery::Async(rx_hung, hung_until)
            .wait()
            .unwrap_err();
        assert_eq!(err, "UIA 查询超时未完成");
        assert!(t0.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn coordinate_predismiss_climbs_only_passive_button_content() {
        let empty = VARIANT::default();
        for value in [None, Some(&empty), Some(&VARIANT::from(false))] {
            assert!(plain_button(UIA_ButtonControlTypeId, 0, &aria_properties(value)));
        }
        for kind in [UIA_TextControlTypeId, UIA_ImageControlTypeId, UIA_GroupControlTypeId, UIA_CustomControlTypeId] {
            for pat in [0, PAT_LEGACY_IA, PAT_SCROLL_ITEM, PAT_SCROLL_ITEM | PAT_LEGACY_IA] {
                assert!(passive_button_content(kind, pat, ""));
            }
            // Chromium hands `Invoke` down to the `<span>`/text inside a `<button>`; the climb must survive it
            // and still only report a real plain button (or the expected identity) once it gets there.
            assert!(passive_button_content(kind, PAT_INVOKE, ""));
            assert!(passive_button_content(kind, PAT_INVOKE | PAT_LEGACY_IA, ""));
            for pat in [PAT_EXPAND, PAT_VALUE, PAT_SELECT, PAT_TOGGLE, PAT_SCROLL] {
                assert!(!passive_button_content(kind, pat, ""));
            }
            assert!(!passive_button_content(kind, 0, "haspopup=menu"));
        }
        for kind in [UIA_ButtonControlTypeId, UIA_SplitButtonControlTypeId, UIA_HyperlinkControlTypeId,
            UIA_TabItemControlTypeId, UIA_MenuItemControlTypeId, UIA_ListItemControlTypeId, UIA_ComboBoxControlTypeId,
            UIA_CheckBoxControlTypeId, UIA_RadioButtonControlTypeId, UIA_EditControlTypeId,
            UIA_DocumentControlTypeId, UIA_PaneControlTypeId, UIA_WindowControlTypeId] {
            assert!(!passive_button_content(kind, 0, ""));
            assert!(!passive_button_content(kind, PAT_INVOKE, ""), "only Text/Image/Group/Custom are climbable content");
        }
    }

    #[test]
    fn browser_root_invoke_is_still_a_blank_surface() {
        // A React/Chromium document root exposes `Invoke` for the whole page: dismissing by clicking it is safe
        // unless the node itself carries a real state mutation pattern.
        for kind in [UIA_DocumentControlTypeId, UIA_PaneControlTypeId, UIA_WindowControlTypeId] {
            assert!(is_blank_surface_control(kind, PAT_INVOKE));
            for pat in [PAT_TOGGLE, PAT_SELECT, PAT_EXPAND, PAT_VALUE] {
                assert!(!is_blank_surface_control(kind, pat), "{pat} must still block dismissing on {kind:?}");
            }
        }
        // Content nodes keep the strict rule here; only a nameless page-sized layout root is cleared for
        // click-away (`is_layout_root_at`), because a small or named Group may be a real clickable card.
        for kind in [UIA_GroupControlTypeId, UIA_CustomControlTypeId, UIA_TextControlTypeId] {
            assert!(!is_blank_surface_control(kind, PAT_INVOKE));
        }
        let _ = is_layout_root_at;
    }

    #[test]
    fn remounted_identity_rebinds_only_for_the_same_control() {
        let mut m: crate::jianlai::SemanticMeta = crate::jianlai::SemanticMeta {
            hwnd: 1, runtime_id: vec![42, 7], role: "按钮".into(), name: "Confirm".into(),
            automation_id: String::new(), patterns: PAT_INVOKE, in_overlay: false, disabled: false, checked: None, sort: None, is_plain_button: true,
        };
        // Same name + same role under a fresh runtime id is the same button after a re-render.
        assert!(same_control_remounted(&m, &[42, 99], "Confirm", "按钮", ""));
        assert!(same_control_remounted(&m, &[42, 99], "Confirm (in: filter)", "按钮", ""));
        // A different label or role is a different control, never silently re-bound.
        assert!(!same_control_remounted(&m, &[42, 99], "Cancel", "按钮", ""));
        assert!(!same_control_remounted(&m, &[42, 99], "Confirm", "链接", ""));
        // An identical runtime id needs no re-bind, and an identity-less mark can never be re-asserted.
        assert!(!same_control_remounted(&m, &[42, 7], "Confirm", "按钮", ""));
        m.runtime_id.clear();
        assert!(!same_control_remounted(&m, &[42, 99], "Confirm", "按钮", ""));
        // A shared automationId is stable across remounts even when the label is regenerated.
        m.runtime_id = vec![42, 7];
        m.automation_id = "confirm-btn".into();
        assert!(same_control_remounted(&m, &[9, 9], "Confirm now", "按钮", "confirm-btn"));
    }

    #[test]
    fn coordinate_predismiss_requires_an_outer_plain_button_in_the_same_host() {
        assert!(same_hit_host(1, 1, None) && same_hit_host(1, 1, Some(1)));
        assert!(!same_hit_host(1, 2, None) && !same_hit_host(1, 1, Some(2)));
        let overlay = (100, 20, 40, 60);
        assert!(point_outside_rect((99, 40), overlay));
        assert!(!point_outside_rect((100, 40), overlay));
        assert!(plain_button(UIA_ButtonControlTypeId, PAT_INVOKE, ""));
        assert!(!plain_button(UIA_GroupControlTypeId, PAT_INVOKE, ""));
        assert!(!plain_button(UIA_SplitButtonControlTypeId, PAT_INVOKE, ""));
        assert!(!plain_button(UIA_ButtonControlTypeId, PAT_EXPAND, ""));
        for aria in ["haspopup=menu", "aria-expanded=true"] {
            assert!(!plain_button(UIA_ButtonControlTypeId, PAT_INVOKE, aria));
        }
    }

    #[test]
    fn uia_confirm_portal_prune_outside_point_sort_and_skip_click() {
        for pos in ["Confirm", "OK", "Okay", "Apply", "Save", "Save changes", "Done", "Submit", "确定", "确认", "应用", "保存", "完成", "提交"] {
            assert!(is_confirm_name(pos), "`{pos}` should match confirm");
        }
        for neg in ["Save Filter Setting", "Save Preset", "Save as template", "Save draft", "Bookmark", "Cancel", "Reset", "保存筛选", "保存预设", "另存为", "取消"] {
            assert!(!is_confirm_name(neg), "`{neg}` should not match confirm");
        }

        let mk = |kind: UIA_CONTROLTYPE_ID, role: &str, name: &str, rect: (i32, i32, i32, i32), patterns: u8| Item {
            kind,
            role: role.into(),
            name: name.into(),
            automation_id: String::new(),
            rect,
            depth: 5,
            disabled: false,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: false,
            owner_hwnd: 920184,
            owner_pid: 8108,
            runtime_id: vec![],
            patterns,
            is_plain_button: kind == UIA_ButtonControlTypeId && (patterns & PAT_EXPAND) == 0,
        };

        // Tighter inner portal wins; passive tooltip (only Group + Image or single close button) is rejected.
        let win = (0, 0, 2880, 1704);
        let doc = (0, 176, 2880, 1528);
        let main = (360, 176, 2520, 1528);
        let outer = (387, 296, 964, 507);
        let tight = (728, 287, 623, 402);
        let mut portal_items = vec![mk(UIA_ButtonControlTypeId, "按钮", "Export", (440, 320, 160, 32), PAT_INVOKE)];
        for k in 0..8i32 {
            portal_items.push(mk(UIA_CheckBoxControlTypeId, "复选框", &format!("Opt {k}"), (760, 320 + k * 36, 180, 28), PAT_TOGGLE));
        }
        assert_eq!(select_floating_portal_overlay(win, doc, main, &[outer, tight], &portal_items), Some(tight));

        let tooltip_rect = (1930, 1440, 900, 180);
        let tooltip_items = vec![
            mk(UIA_GroupControlTypeId, "组", "badge", (2680, 1460, 48, 48), PAT_LEGACY_IA),
            mk(UIA_ImageControlTypeId, "图形", "icon", (2760, 1460, 32, 32), PAT_LEGACY_IA),
        ];
        assert_eq!(select_floating_portal_overlay(win, doc, main, &[tooltip_rect], &tooltip_items), None);

        // Independent sort menu and help bubble, including a provider exposing only their wrapper.
        let wrapper = (387, 276, 965, 161);
        let menu = (1167, 335, 185, 102);
        let mut panels = vec![mk(UIA_GroupControlTypeId, "group", "help", (387, 276, 423, 64), PAT_LEGACY_IA)];
        for y in [365, 399] { panels.push(mk(UIA_ListItemControlTypeId, "item", "", (1167, y, 180, 34), PAT_SELECT)); }
        panels.push(mk(UIA_TextControlTypeId, "text", "heading", (1170, 338, 110, 23), 0));
        for candidates in [&[wrapper, menu][..], &[wrapper][..], &[menu][..]] {
            let picked = select_floating_portal_overlay(win, doc, main, candidates, &panels).unwrap();
            assert!(point_outside_rect((920, 381), picked)); // background OCR between portals
            assert!(!point_outside_rect((1250, 381), picked));
            if candidates.contains(&menu) { assert_eq!(picked, menu); }
        }

        let (content, surface) = floating_portal_bounds(win, doc, main, &[wrapper], &panels).unwrap();
        assert_ne!(content, surface);
        assert_eq!(surface, wrapper);
        assert!(!compute_outside_point_candidates(win, surface, &panels).is_empty());
        assert!(compute_outside_point_candidates(win, surface, &panels).into_iter().all(|p| point_outside_rect(p, surface)));
        let mut dual = panels.clone();
        let other_menu = (387, 276, 250, 110);
        for y in [280, 320] { dual.push(mk(UIA_MenuItemControlTypeId, "item", "", (400, y, 170, 30), PAT_INVOKE)); }
        let picked = select_floating_portal_overlay(win, doc, main, &[wrapper, menu, other_menu], &dual).unwrap();
        assert!([menu, other_menu].contains(&picked) && point_outside_rect((920, 381), picked));

        // `prune_wrapper_group_items`: drops `patterns == 0` nameless wrapper, keeps clickable `patterns != 0` group.
        let mut items = vec![
            mk(UIA_ListItemControlTypeId, "列表项目", "Nav", (40, 670, 160, 32), PAT_SELECT),
            mk(UIA_HyperlinkControlTypeId, "链接", "Nav", (48, 672, 144, 28), PAT_INVOKE),
            mk(UIA_GroupControlTypeId, "组", "", (412, 580, 48, 40), 0),
            mk(UIA_GroupControlTypeId, "组", "", (412, 580, 120, 40), PAT_INVOKE),
            mk(UIA_TextControlTypeId, "文本", "Badge", (410, 584, 96, 32), 0),
        ];
        prune_wrapper_group_items(&mut items, 2880 * 1704);
        assert_eq!(items.len(), 3, "expected link + clickable group + text: {items:?}");
        assert_eq!(items[0].kind, UIA_HyperlinkControlTypeId);
        assert_eq!(items[1].kind, UIA_GroupControlTypeId);
        assert_eq!(items[1].patterns, PAT_INVOKE);
        assert_eq!(items[2].name, "Badge");

        // `compute_outside_point` stays strictly below top chrome even when left/right/bottom are blocked.
        let ov_wide = (8, 220, 1264, 492);
        if let Some((_, y)) = compute_outside_point((0, 0, 1280, 720), ov_wide, &[]) {
            assert!(y >= 112, "outsidePoint y={y} must stay below browser top chrome");
        }
        let pt_hi = compute_outside_point((0, 0, 2880, 1704), (10, 240, 2860, 900), &[]).unwrap();
        assert!(pt_hi.1 >= 220, "HiDPI outsidePoint y={} must stay below top chrome", pt_hi.1);

        // Standard `aria-sort` + literal `↑`/`↓` only.
        assert_eq!(parse_aria_sort_direction("readonly=true;sort=descending", ""), Some("descending"));
        assert_eq!(parse_aria_sort_direction("aria-sort=ascending", ""), Some("ascending"));
        assert_eq!(parse_aria_sort_direction("sort=none", ""), None);
        assert_eq!(literal_sort_arrow("Downloads ↑"), Some("ascending"));
        assert_eq!(literal_sort_arrow("↓"), Some("descending"));
        assert_eq!(literal_sort_arrow("⇅"), None);
        assert_eq!(literal_sort_arrow("caret-up"), None);

        // Structural portal-priority order for `UIA_Document` (`<body>`): trailing direct children
        // (floating portals/dropdowns) are visited first in reverse order before primary root `0`.
        assert_eq!(document_child_visit_order(0), Vec::<usize>::new());
        assert_eq!(document_child_visit_order(1), vec![0]);
        assert_eq!(document_child_visit_order(2), vec![1, 0]);
        assert_eq!(document_child_visit_order(4), vec![3, 2, 1, 0]);
        assert_eq!(document_child_visit_order(10), vec![9, 8, 7, 6, 5, 4, 0, 1, 2, 3]);
        for n in 0..=100 {
            let order = document_child_visit_order(n);
            assert_eq!(order.len(), n, "length mismatch for n={n}");
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..n).collect::<Vec<_>>(), "duplicate/OOB index for n={n}");
            if n >= 2 {
                assert_eq!(order[0], n.saturating_sub(1), "last sibling must visit first for n={n}");
            }
        }
        assert!(is_leaf_control_kind(UIA_ImageControlTypeId, true));
        assert!(is_leaf_control_kind(UIA_SeparatorControlTypeId, true));
        assert!(is_leaf_control_kind(UIA_CheckBoxControlTypeId, false));
        assert!(!is_leaf_control_kind(UIA_CheckBoxControlTypeId, true));
        assert!(is_leaf_control_kind(UIA_RadioButtonControlTypeId, false));
        assert!(!is_leaf_control_kind(UIA_RadioButtonControlTypeId, true));
        assert!(!is_leaf_control_kind(UIA_ButtonControlTypeId, false));
        assert!(!is_leaf_control_kind(UIA_EditControlTypeId, false));
        assert!(!is_leaf_control_kind(UIA_TabItemControlTypeId, false));
        assert!(!is_leaf_control_kind(UIA_DocumentControlTypeId, false));

        // Bound in-window `in_overlay` tags to winning `ov_rect` (+8px border/shadow tol), clearing
        // unrelated sibling portals/widgets outside `ov_rect` while never promoting occluded bg controls.
        let ov_rect = (300, 260, 420, 320);
        let mut ov_items = vec![
            { let mut it = mk(UIA_CheckBoxControlTypeId, "复选框", "US (col1)", (320, 300, 140, 28), PAT_TOGGLE); it.in_overlay = true; it },
            { let mut it = mk(UIA_CheckBoxControlTypeId, "复选框", "NY (col2)", (540, 300, 140, 28), PAT_TOGGLE); it.in_overlay = true; it },
            { let mut it = mk(UIA_ButtonControlTypeId, "按钮", "EdgeChip", (718, 290, 16, 20), PAT_INVOKE); it.in_overlay = true; it },
            { let mut it = mk(UIA_ButtonControlTypeId, "按钮", "Confirm", (1280, 680, 34, 22), PAT_INVOKE); it.in_overlay = true; it },
            { let mut it = mk(UIA_TextControlTypeId, "文本", "DAU", (120, 500, 40, 18), 0); it.in_overlay = true; it },
            mk(UIA_ButtonControlTypeId, "按钮", "OccludedBg", (360, 340, 100, 28), PAT_INVOKE),
        ];
        assert!(!finalize_overlay_items(&mut ov_items, None, ov_rect));
        assert!(ov_items[0].in_overlay, "col1 option inside ov_rect stays tagged");
        assert!(ov_items[1].in_overlay, "col2 cascader option inside ov_rect stays tagged");
        assert!(ov_items[2].in_overlay, "center +6px within 8px tolerance stays tagged");
        assert!(!ov_items[3].in_overlay, "unrelated sibling outside ov_rect must be cleared");
        assert!(!ov_items[4].in_overlay, "chart text outside ov_rect must be cleared");
        assert!(!ov_items[5].in_overlay, "occluded background item must never be promoted");

        // Separate popup HWND (`ov_wid.is_some()`) retains explicit tags untouched; extreme coords never overflow.
        let mut sep = vec![{ let mut it = mk(UIA_ButtonControlTypeId, "按钮", "PopBtn", (1280, 680, 34, 22), PAT_INVOKE); it.in_overlay = true; it }];
        assert!(!finalize_overlay_items(&mut sep, Some(555), ov_rect));
        assert!(sep[0].in_overlay);
        assert!(!rect_contains_expanded((i32::MIN, i32::MIN, 100, 100), (i32::MAX, i32::MAX, 20, 20), 8));
        assert!(!rect_contains_expanded((100, 100, 0, 50), (100, 100, 10, 10), 8));
    }

    #[test]
    fn blank_surface_classification_and_aria_popup_trigger() {
        for passive in [
            UIA_DocumentControlTypeId,
            UIA_PaneControlTypeId,
            UIA_GroupControlTypeId,
            UIA_CustomControlTypeId,
            UIA_WindowControlTypeId,
            UIA_TextControlTypeId,
        ] {
            assert!(is_blank_surface_control(passive, 0));
            assert!(is_blank_surface_control(passive, PAT_SCROLL | PAT_SCROLL_ITEM));
            // Browser roots expose `Invoke` page-wide; content nodes must stay strict (see the test below).
            if matches!(passive, UIA_DocumentControlTypeId | UIA_PaneControlTypeId | UIA_WindowControlTypeId) {
                assert!(is_blank_surface_control(passive, PAT_INVOKE));
            } else {
                assert!(!is_blank_surface_control(passive, PAT_INVOKE));
            }
            for pat in [PAT_TOGGLE, PAT_SELECT, PAT_EXPAND, PAT_VALUE] {
                assert!(!is_blank_surface_control(passive, pat));
            }
        }
        for interactive in [
            UIA_ButtonControlTypeId,
            UIA_SplitButtonControlTypeId,
            UIA_HyperlinkControlTypeId,
            UIA_MenuItemControlTypeId,
            UIA_ListItemControlTypeId,
            UIA_TabItemControlTypeId,
            UIA_EditControlTypeId,
            UIA_ComboBoxControlTypeId,
            UIA_CheckBoxControlTypeId,
            UIA_RadioButtonControlTypeId,
            UIA_TreeItemControlTypeId,
            UIA_DataItemControlTypeId,
            UIA_HeaderItemControlTypeId,
            UIA_SliderControlTypeId,
            UIA_SpinnerControlTypeId,
            UIA_ScrollBarControlTypeId,
            UIA_ThumbControlTypeId,
        ] {
            assert!(!is_blank_surface_control(interactive, 0));
        }
        assert!(aria_props_is_popup_trigger("haspopup=listbox"));
        assert!(aria_props_is_popup_trigger("aria-haspopup=menu;readonly=false"));
        assert!(aria_props_is_popup_trigger("expanded=true"));
        assert!(!aria_props_is_popup_trigger("haspopup=false;expanded=false"));
        assert!(!aria_props_is_popup_trigger("disabled=true"));

        let cands = compute_outside_point_candidates((0, 0, 1440, 900), (400, 260, 420, 320), &[]);
        assert!(cands.len() >= 6);
        assert_eq!(cands.first().copied(), compute_outside_point((0, 0, 1440, 900), (400, 260, 420, 320), &[]));
        // First candidate prefers vertical mid side margin away from the top tab bar.
        assert!(cands[0].1 >= 380);
    }
}
