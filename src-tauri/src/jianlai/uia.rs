//! Fast batch-cached Windows UIAutomation observer (`IUIAutomationCacheRequest`).
//! Uses a persistent PMv2-DPI STA/MTA worker reusing COM objects, top-level popup HWND discovery,
//! and iterative BFS with repetitive-list throttling so deep controls stay fast and reachable.
#![allow(non_upper_case_globals)]
use std::{
    collections::VecDeque,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, BSTR},
    Win32::{
        Foundation::HWND as UiaHwnd,
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Variant::VARIANT,
        },
        UI::Accessibility::*,
    },
};

const DEFAULT_DEADLINE: Duration = Duration::from_millis(750);
const FAST_DEADLINE: Duration = Duration::from_millis(150);
const FOCUS_DEADLINE: Duration = Duration::from_millis(85);
const VISIT_LIMIT: usize = 900;
const FAST_VISIT_LIMIT: usize = 480;
const FAST_MAX_DEPTH: usize = 9;
const FAST_REPETITIVE_SIBLING_CAP: usize = 24;
const MAX_LEAKED_WORKERS: usize = 4;

#[derive(Clone, Debug)]
pub(super) struct FocusedInfo {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub editable: bool,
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

pub(super) struct Report {
    pub items: Vec<Item>,
    pub overlay: Option<OverlayInfo>,
    pub scroll: Option<ScrollInfo>,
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
);
type Job = Box<dyn FnOnce(&Tools) + Send>;

struct WorkerSlot {
    sender: Option<mpsc::SyncSender<Job>>,
    in_flight_done: Option<Arc<AtomicBool>>,
    in_flight_until: Option<Instant>,
    leaked_workers: usize,
}

static WORKER: Mutex<WorkerSlot> = Mutex::new(WorkerSlot {
    sender: None,
    in_flight_done: None,
    in_flight_until: None,
    leaked_workers: 0,
});

fn lock_worker() -> std::sync::MutexGuard<'static, WorkerSlot> {
    WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

fn spawn_worker() -> Result<mpsc::SyncSender<Job>, String> {
    let (send, jobs) = mpsc::sync_channel::<Job>(0);
    std::thread::Builder::new()
        .name("nova-uia".into())
        .spawn(move || unsafe {
            use windows_sys::Win32::UI::HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            };
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                return;
            }
            if let Ok(tools) = make_tools() {
                for job in jobs {
                    job(&tools);
                }
            }
            CoUninitialize();
        })
        .map_err(|e| format!("启动 UIA 线程失败：{e}"))?;
    Ok(send)
}

fn dispatch_worker_job(job: Job, until: Instant) -> Result<Arc<AtomicBool>, String> {
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);
    let wrapped: Job = Box::new(move |tools| {
        job(tools);
        done_flag.store(true, Ordering::Release);
    });
    let mut slot = lock_worker();
    // If previous job timed out and its thread is still blocked in a hung COM provider,
    // detach the hung worker and spawn a fresh thread (bounded by MAX_LEAKED_WORKERS).
    let prev_hung = slot
        .in_flight_done
        .as_ref()
        .is_some_and(|d| !d.load(Ordering::Acquire))
        && slot
            .in_flight_until
            .is_some_and(|deadline| Instant::now() > deadline);
    if prev_hung && slot.leaked_workers < MAX_LEAKED_WORKERS {
        slot.sender = None;
        slot.in_flight_done = None;
        slot.in_flight_until = None;
        slot.leaked_workers += 1;
    }
    if slot.sender.is_none() {
        slot.sender = Some(spawn_worker()?);
    }
    match slot.sender.as_ref().unwrap().try_send(wrapped) {
        Ok(()) => {
            slot.in_flight_done = Some(Arc::clone(&done));
            slot.in_flight_until = Some(until);
            Ok(done)
        }
        Err(mpsc::TrySendError::Full(rejected_job)) => {
            // If stalled past deadline, detach and retry once on a fresh worker.
            let expired = slot
                .in_flight_until
                .is_some_and(|deadline| Instant::now() > deadline);
            if expired && slot.leaked_workers < MAX_LEAKED_WORKERS {
                slot.leaked_workers += 1;
                slot.sender = Some(spawn_worker()?);
                if slot.sender.as_ref().unwrap().try_send(rejected_job).is_ok() {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    return Ok(done);
                }
            }
            Err("UIA 查询线程正忙（可能被无响应应用短暂阻塞）".into())
        }
        Err(mpsc::TrySendError::Disconnected(rejected_job)) => {
            slot.sender = Some(spawn_worker()?);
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

pub(super) struct PendingQuery(mpsc::Receiver<Result<Report, String>>, Instant);
impl PendingQuery {
    pub(super) fn wait(self) -> Result<Report, String> {
        let timeout = self.1.saturating_duration_since(Instant::now());
        self.0
            .recv_timeout(timeout)
            .map_err(|e| format!("UIA 查询超时未完成：{e}"))?
    }
}

/// Reads the currently focused UIA element (role, name, value, editable, rect) for post-action delta.
pub(super) fn focused_element() -> Option<FocusedInfo> {
    let until = Instant::now() + FOCUS_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |(automation, cache, _, _)| {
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

unsafe fn query_focused(
    automation: &IUIAutomation2,
    cache: &IUIAutomationCacheRequest,
) -> Option<FocusedInfo> {
    let _ = automation.SetConnectionTimeout(FOCUS_DEADLINE.as_millis() as u32);
    let _ = automation.SetTransactionTimeout(FOCUS_DEADLINE.as_millis() as u32);
    let node = automation.GetFocusedElementBuildCache(cache).ok()?;
    let kind = node.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
    let role = node.CachedLocalizedControlType().map(|v| v.to_string()).unwrap_or_default();
    let mut name = node.CachedName().map(|v| v.to_string().trim().to_string()).unwrap_or_default();
    if name.is_empty() {
        if let Some(help) = node.GetCachedPropertyValue(UIA_HelpTextPropertyId).ok().and_then(|v| var_str(&v)) {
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
        && matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId);
    let value = node
        .GetCachedPropertyValue(UIA_ValueValuePropertyId)
        .ok()
        .and_then(|v| var_str(&v))
        .map(|s| if is_pwd { "***".to_string() } else { s });
    Some(FocusedInfo {
        role,
        name: name.chars().take(100).collect(),
        value,
        editable,
    })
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
    let filter = filter.map(str::to_owned);
    let until = Instant::now() + deadline + Duration::from_millis(120);
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        let remaining = until.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let _ = tx.send(query(
                tools,
                hwnd,
                depth,
                max_items,
                filter.as_deref(),
                deadline.min(remaining),
                visit_limit,
                interactive_only,
            ));
        }
    });
    dispatch_worker_job(job, until)?;
    Ok(PendingQuery(rx, until))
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
/// Lists, trees, tables, grids, documents, and comboboxes are deliberately excluded so huge
/// virtualized lists (e.g. 5000+ rows) always stay on the bounded walker + `break` path.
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
    )
}

/// Container types whose own `IsOffscreen=true` must NOT blindly prune visible descendants
/// (common in Electron/Chromium, Qt, WPF, WeChat wrapper panes/groups/documents).
fn is_container_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    is_non_list_container(kind)
        || matches!(
            kind,
            UIA_CustomControlTypeId
                | UIA_DocumentControlTypeId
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
    let (al, at, ar, ab) = (a.0 - pad, a.1 - pad, a.0.saturating_add(a.2) + pad, a.1.saturating_add(a.3) + pad);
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
    // Only prune an offscreen container if it has a concrete bounding box completely outside `win_rect`.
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
    ["confirm", "apply", "ok", "okay", "save", "done", "submit", "确定", "确认", "应用", "保存", "完成", "提交"]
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

/// Discovers top-level popup menus (`#32768`, `ComboLBox`), owned tool windows, and popup dialogs
/// strictly above `target_hwnd` in Win32 Z-order.
fn discover_popup_hwnds(target_hwnd: u32, win_rect: (i32, i32, i32, i32)) -> Vec<(u32, &'static str, (i32, i32, i32, i32))> {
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
                let excluded = GetWindowDisplayAffinity(cur, &mut affinity) != 0 && affinity == WDA_EXCLUDEFROMCAPTURE;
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
                    ) >= 0 || GetWindowRect(cur, &mut rect) != 0;
                    if has_rect {
                        let w = rect.right.saturating_sub(rect.left);
                        let h = rect.bottom.saturating_sub(rect.top);
                        if w >= 40 && h >= 24 {
                            let is_sys_menu = class == "#32768" || class == "ComboLBox";
                            let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                            let owned = GetWindow(cur, GW_OWNER) == target;
                            let area = (w as i64) * (h as i64);
                            let same_proc_popup = pid == target_pid
                                && (owned || (style & WS_POPUP) != 0 || (win_area > 0 && area < win_area * 92 / 100));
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
        UIA_IsInvokePatternAvailablePropertyId,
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
    Ok((automation, cache, walker, control_cond))
}

#[allow(clippy::too_many_arguments)]
fn query(
    (automation, cache, walker, control_cond): &Tools,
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
        if root.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false) {
            return Err("窗口当前不可见（已最小化或被隐藏），先让它显示在桌面上再观察".into());
        }
        let win_rect = root
            .CachedBoundingRectangle()
            .ok()
            .map(|r| (r.left, r.top, r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top)))
            .unwrap_or((0, 0, 0, 0));

        let filter_low = filter.map(str::to_lowercase);
        let mut report = Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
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
                report.overlay = Some(OverlayInfo { kind, rect: ov_rect, has_confirm, outside_point });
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

        let kind = node.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let rect_opt = node.CachedBoundingRectangle().ok().and_then(|r| {
            let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
            (w > 0 && h > 0).then_some((r.left, r.top, w, h))
        });
        let is_offscreen = node.CachedIsOffscreen().map(|v| v.as_bool()).unwrap_or(false);
        if should_prune_offscreen_node(is_offscreen, kind, rect_opt, win_rect) {
            continue;
        }

        // Detect open child menus or modal dialogs inside the window.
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

        // Detect primary vertically scrollable region via cached ScrollPattern properties.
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
        // Fast path: for non-list structural containers, batch-fetch direct children in 1 COM RPC.
        // Lists/trees/tables/grids/documents stay on the bounded walker + break path.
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

        // Bounded walker path for lists/trees/tables/documents or when FindAllBuildCache fails.
        let mut child = match relative_cached(walker, cache, &node, true) {
            Some(child) => child,
            None => {
                // Transient child failure must not abort the rest of the BFS queue.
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
                    // Break immediately so 200+ item lists do not burn the 150ms deadline walking discarded siblings.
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
    let automation_id = node.CachedAutomationId().map(|v| v.to_string().trim().to_string()).unwrap_or_default();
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
    let invokable = node
        .GetCachedPropertyValue(UIA_IsInvokePatternAvailablePropertyId)
        .ok()
        .and_then(|v| var_bool(&v))
        .unwrap_or(false);
    let interactive = is_interactive_kind(kind) || invokable;
    let icon_sized = rect.2 >= 10 && rect.3 >= 10 && rect.2 <= 120 && rect.3 <= 120;

    if interactive_only {
        if !interactive && scroll.is_none() && !(focusable && !name.is_empty()) {
            return None;
        }
        // Keep editable inputs, scrollable regions, and icon-sized clickable/invokable controls
        // (common for toolbar/chat icons without Name/AutomationId).
        if name.is_empty() && automation_id.is_empty()
            && !matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId)
            && scroll.is_none()
            && !(icon_sized && (invokable || matches!(kind, UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId | UIA_HyperlinkControlTypeId | UIA_CheckBoxControlTypeId | UIA_RadioButtonControlTypeId)))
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

    let role = node.CachedLocalizedControlType().map(|v| v.to_string()).unwrap_or_default();
    if let Some(filter) = filter {
        if ![&name, &automation_id, &role].iter().any(|v| v.to_lowercase().contains(filter)) {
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
        && matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId);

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
    call(walker.as_raw(), node.as_raw(), cache.as_raw(), &mut raw).ok().ok()?;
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
    fn repetitive_siblings_break_at_cap_and_non_list_containers_exclude_lists() {
        assert!(is_non_list_container(UIA_WindowControlTypeId));
        assert!(is_non_list_container(UIA_PaneControlTypeId));
        assert!(is_non_list_container(UIA_ToolBarControlTypeId));
        assert!(is_non_list_container(UIA_MenuControlTypeId));
        assert!(!is_non_list_container(UIA_ListControlTypeId));
        assert!(!is_non_list_container(UIA_TableControlTypeId));
        assert!(!is_non_list_container(UIA_TreeControlTypeId));
        assert!(!is_non_list_container(UIA_DataGridControlTypeId));

        let mut count = 0;
        for _ in 0..FAST_REPETITIVE_SIBLING_CAP {
            assert!(!should_break_repetitive_siblings(true, false, UIA_ListItemControlTypeId, &mut count));
        }
        assert!(should_break_repetitive_siblings(true, false, UIA_ListItemControlTypeId, &mut count));
        // With explicit filter or full non-interactive mode, never break early.
        let mut filtered = 0;
        for _ in 0..50 {
            assert!(!should_break_repetitive_siblings(true, true, UIA_ListItemControlTypeId, &mut filtered));
        }
    }

    #[test]
    fn offscreen_containers_inside_window_are_not_pruned_while_leaves_are() {
        let win = (0, 0, 1200, 800);
        // Leaf button marked offscreen -> pruned.
        assert!(should_prune_offscreen_node(true, UIA_ButtonControlTypeId, Some((100, 100, 80, 30)), win));
        // Container Pane marked offscreen inside window -> NOT pruned (descendants may be visible).
        assert!(!should_prune_offscreen_node(true, UIA_PaneControlTypeId, Some((0, 0, 1200, 800)), win));
        assert!(!should_prune_offscreen_node(true, UIA_GroupControlTypeId, None, win));
        // Container completely far outside window bounds -> pruned.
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
