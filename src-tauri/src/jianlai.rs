//! 剑来: native desktop input and screenshot observations. No browser automation.
use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use xcap::{Monitor, Window};

mod background;
#[cfg(windows)]
mod dxgi;
mod nova_regions;
#[cfg(windows)]
mod ocr;
#[cfg(windows)]
mod privilege;
#[cfg(windows)]
mod text_input;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod wgc;

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
// ponytail: one desktop, one outstanding observation and a global try-lock; use a desktop broker if independent seats are needed.
static DESKTOP: Mutex<Option<Snapshot>> = Mutex::new(None);
static OBSERVATION_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
// One real screen: chrome tab/focus/navigation changes and jianlai input must never interleave.
// The lease is a plain marker (no MutexGuard held across awaits) so chrome's async path can hold it.
static INPUT_LEASE: Mutex<Option<(&'static str, Instant, u64)>> = Mutex::new(None);
static INPUT_LEASE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// 最近一次注入输入结束的时间。
static LAST_INJECTED: Mutex<Option<Instant>> = Mutex::new(None);

fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

thread_local! {
    static ACTIVE_CANCELLED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub(super) const CANCELLED: &str = "操作已取消：剩余桌面动作未执行。";

pub(super) fn is_cancelled() -> bool {
    ACTIVE_CANCELLED.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}

struct CancelScope(Option<Arc<AtomicBool>>);
impl CancelScope {
    fn enter(flag: Option<Arc<AtomicBool>>) -> Self {
        let prev = ACTIVE_CANCELLED.with(|cell| cell.replace(flag));
        Self(prev)
    }
}
impl Drop for CancelScope {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CANCELLED.with(|cell| {
            let _ = cell.replace(prev);
        });
    }
}

fn sleep_cancellable(duration: Duration) -> Result<()> {
    if duration.is_zero() {
        return if is_cancelled() { Err(CANCELLED.into()) } else { Ok(()) };
    }
    let deadline = Instant::now() + duration;
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(());
        }
        std::thread::sleep(rem.min(Duration::from_millis(20)));
    }
}

pub(crate) fn input_activity() -> (Option<Instant>, bool) {
    (*lock_mutex(&LAST_INJECTED), lock_mutex(&INPUT_LEASE).is_some())
}
/// 最近一次前台操作桌面的工具调用方。
static DESKTOP_OWNER: Mutex<Option<String>> = Mutex::new(None);
#[cfg(windows)]
const ESCAPED: &str = "用户按了 Esc 叫停操作电脑：本批剩余动作未执行。不要再操作电脑也不要重试，立即结束本轮。";
const USER_INTERVENED_WINDOW_MS: u64 = 1500;
const USER_INTERVENED_PREFIX: &str = "__USER_INTERVENED__:";
const USER_INTERVENED_MSG: &str = "检测到用户正在操作鼠标或键盘，剑来已立即放手让出控制权；剩余动作未执行，请等用户完成操作或确认后再继续。";

/// Wave A2 跨模块导出：最近 `window_ms` 毫秒内是否检测到人类物理键鼠输入（过滤一切注入事件）。
pub fn user_intervened_recently(window_ms: u64) -> bool {
    #[cfg(windows)]
    {
        crate::agent_glow::user_intervened_recently(window_ms)
    }
    #[cfg(not(windows))]
    {
        let _ = window_ms;
        false
    }
}

/// Wave A2 跨模块导出：最近 `window_ms` 毫秒内是否检测到用户按物理 `Esc` 急停。
pub fn escape_requested(window_ms: u64) -> bool {
    #[cfg(windows)]
    {
        let now = crate::threads::now_ms();
        crate::agent_glow::escaped_since(now.saturating_sub(window_ms as i64))
    }
    #[cfg(not(windows))]
    {
        let _ = window_ms;
        false
    }
}

/// Wave A3 跨模块导出：当前前台窗口轻量摘要（`hwnd`/`pid`/`class`/`app`/`title`），供 Chrome↔剑来自动 `handoff`。
pub fn foreground_window_summary() -> Option<Value> {
    #[cfg(windows)]
    {
        privilege::foreground_window_summary()
    }
    #[cfg(not(windows))]
    {
        let (id, pid) = real_foreground().ok().flatten()?;
        let (app, title) = window_label(id).unwrap_or_default();
        Some(json!({
            "hwnd": id,
            "pid": pid,
            "class": "",
            "app": app,
            "title": title,
        }))
    }
}

fn check_user_intervened() -> Result<()> {
    if !background::active() && user_intervened_recently(USER_INTERVENED_WINDOW_MS) {
        return Err(format!("{USER_INTERVENED_PREFIX}{USER_INTERVENED_MSG}"));
    }
    Ok(())
}

pub(crate) fn desktop_owner() -> Option<String> { lock_mutex(&DESKTOP_OWNER).clone() }
/// 光效亮着时用户亲手按 Esc（由光效的键盘钩子调用）：停掉正在用桌面的会话。
/// 不只靠调用方标识（非自动模式的 MCP 会话映射不到会话）：正在调剑来的会话一并叫停。
#[cfg(windows)]
pub(crate) fn user_escaped(app: tauri::AppHandle) {
    use tauri::Manager;
    let owner = lock_mutex(&DESKTOP_OWNER).clone();
    let state = app.state::<crate::AppState>();
    let mut threads: Vec<String> = owner.as_deref().and_then(|o| crate::owner_thread(&state, o)).into_iter().collect();
    {
        let store = state.store.lock().unwrap();
        for t in store.threads.iter().filter(|t| crate::is_running(&state, t)) {
            let calling = t.items.iter().rev().take_while(|i| !matches!(i, crate::threads::Item::User { .. })).any(|i| matches!(i,
                crate::threads::Item::Tool { call, .. } if matches!(call.status.as_str(), "pending" | "in_progress") && call.title.to_lowercase().contains("jianlai")));
            if calling && !threads.contains(&t.id) {
                threads.push(t.id.clone());
            }
        }
    }
    tauri::async_runtime::spawn(async move {
        for thread in threads {
            let _ = crate::cancel_turn(app.clone(), app.state::<crate::AppState>(), thread, None, None).await;
        }
    });
}


#[derive(Debug)]
pub(crate) struct InputLease(u64);
impl Drop for InputLease {
    fn drop(&mut self) {
        let mut lease = lock_mutex(&INPUT_LEASE);
        if let Some((tool, _, id)) = *lease {
            if id != self.0 { return; }
            *lease = None;
            *lock_mutex(&LAST_INJECTED) = Some(Instant::now());
            #[cfg(windows)]
            if tool == "jianlai" { crate::agent_glow::release(); }
            let _ = tool;
        }
    }
}
/// Claim the desktop for one tool call. A concurrent claim by the other tool fails fast with a
/// clear reason instead of racing keystrokes against a tab switch; cancellation/unwinding releases the lease through Drop.
pub(crate) fn lease_input(tool: &'static str) -> Result<InputLease> {
    lease_input_cancellable(tool, Duration::ZERO, None)
}

/// Fine-grained physical desktop lock with optional bounded wait and cancellation propagation.
/// Exported for Wave 2 unified orchestration (Lyra / MCP / Chrome / Jianlai) to share one lock layer.
pub(crate) fn lease_input_cancellable(
    tool: &'static str,
    max_wait: Duration,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<InputLease> {
    let deadline = Instant::now() + max_wait;
    loop {
        if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) || is_cancelled() {
            return Err(CANCELLED.into());
        }
        // 用户正在演示剑谱：剑来的输入会混进录制，也会和用户抢鼠标。
        if tool == "jianlai" && crate::jianpu::recording() {
            return Err("剑谱录制中，桌面正由用户演示，本次未执行；等用户停止录制（Alt+R 或 Butterfly 面板）后再调用".into());
        }
        // 用户刚按 Esc 叫停：取消落地前模型的重试也不执行。
        #[cfg(windows)]
        if crate::agent_glow::escaped_since(crate::threads::now_ms() - 5000) {
            return Err(ESCAPED.into());
        }
        {
            let mut lease = lock_mutex(&INPUT_LEASE);
            if lease.is_none() {
                let id = INPUT_LEASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                *lease = Some((tool, Instant::now(), id));
                // 整批输入期间保持桌面光效，即使调用方不是 Nova 会话（看不到回合状态）。
                #[cfg(windows)]
                if tool == "jianlai" { crate::agent_glow::hold(); }
                return Ok(InputLease(id));
            }
            if max_wait.is_zero() || Instant::now() >= deadline {
                let (holder, since, _) = lease.unwrap();
                return Err(format!(
                    "{holder} 正在操作桌面/浏览器（已 {}ms），本次未执行；等待其结果返回后再调用，不要并行调用 chrome 与 jianlai",
                    since.elapsed().as_millis()
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Canonical process-wide physical desktop turn gate shared across Lyra / MCP / Jianlai / real Chrome.
/// Lock hierarchy (strictly acyclic, never re-entrant):
/// `physical_desktop_lock()` (outer async turn gate) -> `DESKTOP` (snapshot state) -> `INPUT_LEASE` (foreground input).
/// Headless browser and read-only/background desktop queries bypass this gate completely.
pub(crate) fn physical_desktop_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Async physical desktop input lease helper with bounded wait and immediate cancellation exit.
/// Used by foreground real-Chrome mutations and external callers to serialize physical input cleanly
/// without conflicting with `physical_desktop_lock()`.
pub(crate) async fn acquire_physical_desktop_lock(
    tool: &'static str,
    timeout: Duration,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<InputLease> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(CANCELLED.into());
        }
        match lease_input_cancellable(tool, Duration::ZERO, cancelled.as_ref()) {
            Ok(lease) => return Ok(lease),
            Err(e) if e.contains("正在操作桌面/浏览器") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(e),
        }
    }
}
#[cfg(test)]
pub(crate) fn tool_definition() -> Value {
    serde_json::from_str(include_str!("../../scripts/jianlai-tool.json")).unwrap()
}

#[derive(Clone, Debug, PartialEq)]
struct Surface {
    id: u32,
    pid: Option<u32>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}
#[derive(Clone)]
struct Shot {
    image_id: String,
    surface: Surface,
    pixels: (u32, u32),
    source_pixels: (u32, u32),
    region: Option<Region>,
    overlay: Option<crate::taskbar_status::Rect>,
    /// Only visible desktop pixels contain the taskbar; PrintWindow/WGC/private seats do not.
    desktop_capture: bool,
    /// Set when captured via WGC (`crop: true`): `check_target` validates window geometry instead of `Monitor::all()`.
    wgc_window: Option<u32>,
    /// Hosting monitor ID so `wait`/`act` feedback never passes a window HWND as `monitor_id`.
    host_monitor_id: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Region { x: u32, y: u32, width: u32, height: u32 }
impl Region {
    fn validate(self, pixels: (u32, u32)) -> Result<()> {
        if self.width == 0 || self.height == 0
            || self.x.checked_add(self.width).is_none_or(|v| v > pixels.0)
            || self.y.checked_add(self.height).is_none_or(|v| v > pixels.1) {
            return Err("region超出所选图片范围；regionSpace=image用图内像素，source用originalWidth/originalHeight原始像素".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
struct SemanticMeta {
    #[cfg_attr(not(windows), allow(dead_code))]
    hwnd: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    runtime_id: Vec<i32>,
    #[cfg_attr(not(windows), allow(dead_code))]
    name: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    automation_id: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    patterns: u8,
}

#[derive(Clone, Debug)]
struct ControlTarget {
    id: u32,
    image_id: String,
    x: i32,
    y: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    screen_x: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    screen_y: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    target_pid: Option<u32>,
    rect: [u32; 4],
    #[cfg_attr(not(windows), allow(dead_code))]
    semantic: Option<SemanticMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ElementSummary {
    key: String,
    label: String,
    state: String,
}

#[derive(Clone)]
struct RawResizeCache {
    stream: String,
    raw: Arc<xcap::image::RgbaImage>,
    target_dims: (u32, u32),
    region: Option<Region>,
    resized: xcap::image::RgbaImage,
}

struct Snapshot {
    id: String,
    owner: String,
    taken: Instant,
    window: Option<u32>,
    max_edge: u32,
    foreground: Option<(u32, u32)>,
    shots: Vec<Shot>,
    invalidated: Option<String>,
    /// 后台截图：act 必须同样带 background，两种模式的快照互不通用。
    background: bool,
    /// What the model actually received per image, so unchanged repeats are not resent.
    delivered: Vec<Delivered>,
    /// Auto-collected UIA controls mapped to screenshot pixel coords for O(1) `id` targeting in act/zoom.
    controls: Vec<ControlTarget>,
    /// Safe blank outside point `(image_id, x, y)` when a native popup/menu/dialog is open.
    overlay_outside: Option<(String, i32, i32)>,
    /// Primary scrollable region center `(image_id, x, y)` for `scroll` without explicit coords.
    primary_scroll: Option<(String, i32, i32)>,
    /// Zero-resize short-circuit cache keyed by `Arc::ptr_eq` on raw DXGI frames.
    raw_resize_cache: Vec<RawResizeCache>,
    /// Last structured elements per HWND for compact Wave B2 `elementsDiff` (`+added/-removed/~changed`).
    last_elements_sig: Option<(u32, Vec<ElementSummary>)>,
    /// Cached focused element from the single UIA pass (avoids extra 85ms serial `focused_element()` query).
    #[cfg(windows)]
    last_focused: Option<uia::FocusedInfo>,
}

use crate::visual_guard::{changed_tiles, Delivered};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    operation: String,
    window_id: Option<u32>,
    monitor_id: Option<u32>,
    region: Option<Region>,
    region_space: Option<String>,
    snapshot_id: Option<String>,
    image_id: Option<String>,
    feedback: Option<String>,
    actions: Option<Vec<Action>>,
    max_edge: Option<u32>,
    image_path: Option<String>,
    notes: Option<String>,
    query: Option<String>,
    observe: Option<bool>,
    background: Option<bool>,
    /// 控件观察与视图标注：x/y 是图片像素点；controls 控制截图时是否附带快速 UIA 编号；zoomId 按控件编号局部放大。
    x: Option<i32>,
    y: Option<i32>,
    depth: Option<u32>,
    max_items: Option<usize>,
    filter: Option<String>,
    controls: Option<bool>,
    zoom_id: Option<u32>,
    /// Optional tight window crop (uses Windows Graphics Capture when available, falling back to monitor crop).
    crop: Option<bool>,
    /// act 的坐标空间：image（默认，图片像素）/ screen（屏幕物理像素，UIA 控件矩形可直接用）。
    coordinate_space: Option<String>,
}

fn bind_input_snapshot<'a>(requested: &mut Option<String>, snapshot: Option<&'a Snapshot>, owner: &str, background: bool) -> Option<&'a Snapshot> {
    let current = snapshot.filter(|snap| snap.owner == owner && snap.background == background
        && snap.invalidated.is_none() && snap.taken.elapsed() <= Duration::from_secs(180));
    if requested.as_deref().is_none_or(|id| id.trim().is_empty()) {
        *requested = current.map(|snap| snap.id.clone());
    }
    current
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Action {
    action: String,
    id: Option<u32>,
    to_id: Option<u32>,
    x: Option<i32>,
    y: Option<i32>,
    to_x: Option<i32>,
    to_y: Option<i32>,
    button: Option<String>,
    text: Option<String>,
    key: Option<String>,
    delta: Option<i32>,
    axis: Option<String>,
    ms: Option<u64>,
    glide: Option<bool>,
    clear: Option<bool>,
    submit: Option<bool>,
    /// Wave B1: `"auto"` (default, semantic UIA first + fallback), `"semantic"`, or `"physical"`.
    mode: Option<String>,
    /// Wave A3 `wait_until`: `"control_appear" | "control_disappear" | "window_title" | "screen_change"`.
    condition: Option<String>,
    /// Wave A3 `wait_until`: timeout in ms (500..=60000, default 15000).
    timeout_ms: Option<u64>,
    /// Wave A3 `wait_until`: poll interval in ms (100..=2000, default 250).
    poll_ms: Option<u64>,
    #[serde(skip)]
    exact_screen: Option<(i32, i32)>,
    #[serde(skip)]
    exact_to_screen: Option<(i32, i32)>,
    #[serde(skip)]
    target_pid: Option<u32>,
    #[serde(skip)]
    semantic_target: Option<SemanticMeta>,
}

fn window_surface(w: &Window) -> Result<Surface> {
    Ok(Surface {
        id: w.id().map_err(err)?,
        pid: Some(w.pid().map_err(err)?),
        x: w.x().map_err(err)?,
        y: w.y().map_err(err)?,
        width: w.width().map_err(err)?,
        height: w.height().map_err(err)?,
    })
}
fn monitor_surface(m: &Monitor) -> Result<Surface> {
    // XCap exposes Linux monitor geometry in logical coordinates; X11 input uses physical pixels.
    let scale = if cfg!(target_os = "linux") {
        m.scale_factor().map_err(err)? as f64
    } else {
        1.0
    };
    if !scale.is_finite() || scale <= 0.0 {
        return Err("无效屏幕缩放比例".into());
    }
    Ok(Surface {
        id: m.id().map_err(err)?,
        pid: None,
        x: (m.x().map_err(err)? as f64 * scale).round() as i32,
        y: (m.y().map_err(err)? as f64 * scale).round() as i32,
        width: (m.width().map_err(err)? as f64 * scale).round() as u32,
        height: (m.height().map_err(err)? as f64 * scale).round() as u32,
    })
}
struct CapturedFrame {
    image: Arc<xcap::image::RgbaImage>,
    /// `true` for genuinely fresh GPU/GDI captures; `false` when DXGI reused `last_frame` on `NoUpdate`.
    fresh: bool,
    /// Optional DXGI hardware dirty rectangles in monitor-local coordinates `(l, t, r, b)`.
    #[cfg_attr(not(windows), allow(dead_code))]
    dirty_rects: Option<Vec<(i32, i32, i32, i32)>>,
}

/// Desktop Duplication on Windows (zero-copy `Arc` + freshness + hardware dirty rects);
/// falls back to `xcap` (GDI) when DXGI cannot serve this monitor.
fn capture_monitor_meta(m: &Monitor) -> Result<CapturedFrame> {
    #[cfg(windows)]
    if let Ok(s) = monitor_surface(m) {
        match dxgi::try_grab_with_meta(s.x, s.y, s.width, s.height) {
            Ok(Some(out)) => {
                return Ok(CapturedFrame {
                    image: out.image,
                    fresh: out.fresh,
                    dirty_rects: out.dirty_rects,
                });
            }
            Ok(None) => {}
            Err(error) => eprintln!("[jianlai] DXGI截图失败，改用xcap：{error}"),
        }
        let image = Arc::new(m.capture_image().map_err(err)?);
        dxgi::seed_cache(s.x, s.y, s.width, s.height, &image);
        return Ok(CapturedFrame {
            image,
            fresh: true,
            dirty_rects: None,
        });
    }
    Ok(CapturedFrame {
        image: Arc::new(m.capture_image().map_err(err)?),
        fresh: true,
        dirty_rects: None,
    })
}

fn window(id: u32) -> Result<Window> {
    Window::all()
        .map_err(err)?
        .into_iter()
        .find(|w| w.id().ok() == Some(id))
        .ok_or_else(|| "程序窗口已关闭，请重新 windows".into())
}
/// 窗口的应用名（PE FileDescription，与 xcap::Window::app_name 一致）与标题。
pub(crate) fn window_label(id: u32) -> Option<(String, String)> {
    #[cfg(windows)]
    {
        let info = privilege::window_info(id)?;
        return Some((info.app, info.title));
    }
    #[cfg(not(windows))]
    {
        let w = window(id).ok()?;
        Some((w.app_name().ok()?, w.title().unwrap_or_default()))
    }
}

/// 返回统一的双键应用匹配列表（`[FileDescription, exe_stem, exe_stem.exe]`）及标题，
/// 确保 `app_rules` 与 `tool_experience` 跨历史中文名/英文进程名 100% 命中。
fn window_label_keys(id: u32) -> Option<(String, Vec<String>, String)> {
    #[cfg(windows)]
    {
        let info = privilege::window_info(id)?;
        let keys = privilege::app_match_keys(&info.app, &info.exe_stem);
        return Some((info.app, keys, info.title));
    }
    #[cfg(not(windows))]
    {
        let (app, title) = window_label(id)?;
        let keys = vec![app.clone()];
        Some((app, keys, title))
    }
}
/// 后台模式没有「前台」可比较：恒为 None，使所有前台一致性校验自然成立。
fn foreground() -> Result<Option<(u32, u32)>> {
    if background::active() { return Ok(None); }
    real_foreground()
}
#[cfg(windows)]
fn real_foreground() -> Result<Option<(u32, u32)>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // Read only: switching windows remains a mouse/keyboard operation.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() { return Ok(None); }
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 {
        return Err("无法读取前台窗口身份".into());
    }
    Ok(Some((hwnd as usize as u32, pid)))
}
#[cfg(not(windows))]
fn real_foreground() -> Result<Option<(u32, u32)>> {
    for w in Window::all().map_err(err)? {
        if w.is_focused().map_err(err)? {
            return Ok(Some((w.id().map_err(err)?, w.pid().map_err(err)?)));
        }
    }
    Ok(None)
}
fn windows() -> Result<Value> {
    let mut rows = Vec::new();
    for w in Window::all().map_err(err)? {
        let id = w.id().map_err(err)?;
        #[cfg(windows)]
        if privilege::is_window_cloaked(id) {
            continue;
        }
        rows.push(
            json!({"windowId":id,"pid":w.pid().map_err(err)?,
            "monitorId":w.current_monitor().and_then(|m| m.id()).ok(),
            "width":w.width().ok(),"height":w.height().ok(),
            "app":w.app_name().map_err(err)?,"title":w.title().map_err(err)?,
            "focused":w.is_focused().map_err(err)?,"minimized":w.is_minimized().map_err(err)?}),
        );
    }
    Ok(json!({"windows":rows}))
}
/// Lyra 的 owner 就是会话的 `alkaid/tool-results/<session>` 目录：截图落在其下，随会话删除一并清理。
/// 其它客户端（MCP 进程随机 owner）无法对应到会话，落全局目录，由自动清理按修改时间回收。
pub(crate) fn shot_folder(owner: &str, kind: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let path = std::path::Path::new(owner);
    let name = |p: Option<&std::path::Path>| p.and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_owned);
    if path.is_absolute()
        && name(Some(path)).is_some_and(|id| crate::valid_lyra_session_id(&id))
        && name(path.parent()).as_deref() == Some("tool-results")
        && name(path.parent().and_then(|p| p.parent())).as_deref() == Some("alkaid")
    {
        return path.join(kind);
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    owner.hash(&mut hash);
    crate::lyra::config::nova_root().join(kind).join(format!("{:016x}", hash.finish()))
}

fn cursor_position() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
            return Some((p.x, p.y));
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        background::mac_cursor_position()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

fn mark_cursor(image: &mut xcap::image::RgbaImage, surface: &Surface, source: (u32, u32), region: Option<Region>, position: (i32, i32)) -> Option<(u32, u32)> {
    if surface.width == 0 || surface.height == 0 || source.0 == 0 || source.1 == 0 { return None; }
    let r = region.unwrap_or(Region { x:0, y:0, width:source.0, height:source.1 });
    if r.validate(source).is_err() { return None; }
    let x = (position.0 as i128 - surface.x as i128) * source.0 as i128 - r.x as i128 * surface.width as i128;
    let y = (position.1 as i128 - surface.y as i128) * source.1 as i128 - r.y as i128 * surface.height as i128;
    let width = r.width as i128 * surface.width as i128;
    let height = r.height as i128 * surface.height as i128;
    if x < 0 || y < 0 || x >= width || y >= height { return None; }
    // Map the desktop pixel's centre (like point()), so a click at image (x,y) is marked at (x,y), not one pixel up-left.
    let to_image = |v: i128, pixel: u32, size: i128, edge: u32| ((2 * v + pixel as i128) * edge as i128 / (2 * size)).min(edge as i128 - 1) as i32;
    let (x, y) = (to_image(x, source.0, width, image.width()), to_image(y, source.1, height, image.height()));
    // 与系统指针同款的剑（系统截图本就不含真实指针），剑尖即热点；光晕在反馈图里刻意很淡，
    // 压住的内容仍然可读，不干扰模型对目标的判断。
    static MARKER_PIXELS: std::sync::LazyLock<Vec<u32>> = std::sync::LazyLock::new(|| pointer_pixels(32, MARKER_GLOW));
    let hot = POINTER_TIP as i32;
    for (i, &c) in MARKER_PIXELS.iter().enumerate() {
        let a = (c >> 24) as f32 / 255.0;
        let (px, py) = (x + i as i32 % 32 - hot, y + i as i32 / 32 - hot);
        if a == 0.0 || px < 0 || py < 0 || px >= image.width() as i32 || py >= image.height() as i32 { continue; }
        let dst = image.get_pixel_mut(px as u32, py as u32);
        for (k, shift) in [16, 8, 0].into_iter().enumerate() {
            dst.0[k] = (((c >> shift) & 255) as f32 * a + dst.0[k] as f32 * (1.0 - a)).round() as u8;
        }
    }
    Some((x as u32, y as u32))
}

/// 指针尖端（热点）在 32 单位坐标系中的位置：留出紧凑白边与微光晕，主体铺满画布更锐利。
pub(crate) const POINTER_TIP: f32 = 5.5;
/// 尖端精致微光晕半径（紧贴热点，清晰不糊背景）。
const TIP_GLOW: f32 = 5.2;
/// 真实系统指针上的光晕浓度：精致天蓝微光，在亮/暗屏幕上都能一眼捕捉热点。
pub(crate) const CURSOR_GLOW: f32 = 0.58;
/// 反馈截图里的光晕浓度：轻提示，不遮挡模型要读的内容。
pub(crate) const MARKER_GLOW: f32 = 0.18;

/// Signed distance to a polygon (negative inside).
pub(crate) fn polygon_sd(poly: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let (mut inside, mut d) = (false, f32::MAX);
    for i in 0..poly.len() {
        let ((ax, ay), (bx, by)) = (poly[i], poly[(i + 1) % poly.len()]);
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax { inside = !inside; }
        let (ex, ey) = (bx - ax, by - ay);
        let t = (((x - ax) * ex + (y - ay) * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        d = d.min((x - ax - t * ex).hypot(y - ay - t * ey));
    }
    if inside { -d } else { d }
}

/// 剑来曜石星刃指针（Obsidian Cyber-Blade Pointer）：
/// 极简锐利暗黑隐形翼箭刃：左面深邃哑光曜石炭黑、右面拉丝钛灰泛极光天青微泽、
/// 中脊一线高能冰蓝金属棱光，辅以细锐纯白外描边与克制悬空投影，无多余装饰。
/// 尖端 (POINTER_TIP, POINTER_TIP) 即精确热点。
fn sword(x: f32, y: f32) -> (f32, (f32, f32, f32)) {
    let (dx, dy) = (x - POINTER_TIP, y - POINTER_TIP);
    // 极简修长隐形箭刃：左缘微倾 5.4°、中脊 27°、右翼利落收锋
    const BODY: [(f32, f32); 4] = [(0.0, 0.0), (2.2, 22.8), (8.5, 16.0), (19.0, 14.2)];
    let d_body = polygon_sd(&BODY, dx, dy);

    // 沿尖端 (0,0) -> 内凹脊点 (8.5, 16.0) 分割双面立体材质
    let len = dx.hypot(dy);
    let t = (len / 22.5).clamp(0.0, 1.0);
    let spine_len = 8.5f32.hypot(16.0);
    let side = (dx * 16.0 - dy * 8.5) / spine_len;
    let lerp = |a: f32, b: f32, k: f32| a + (b - a) * k;

    let mut color = if side <= 0.0 {
        // 左翼：深邃哑光曜石炭黑 (#1e2538 -> #06080f)
        (lerp(30.0, 6.0, t), lerp(37.0, 8.0, t), lerp(56.0, 15.0, t))
    } else {
        // 右翼：拉丝钛灰金属渐暗 + 尖端极光天青反光 (#3c4b68 -> #0b101d + #38bdf8 sheen)
        let base_r = lerp(60.0, 11.0, t);
        let base_g = lerp(75.0, 16.0, t);
        let base_b = lerp(104.0, 29.0, t);
        let sheen = (1.0 - t).powf(1.35) * 0.44;
        (lerp(base_r, 56.0, sheen), lerp(base_g, 189.0, sheen), lerp(base_b, 248.0, sheen))
    };

    // 中脊高能冰蓝光锋：从尖端纯白冰青渐隐入凹口靛光
    let ridge = (1.0 - (side.abs() / 0.62)).clamp(0.0, 1.0) * (1.0 - t * 0.35);
    if ridge > 0.0 {
        let s = ridge * 0.85;
        let rr = lerp(240.0, 99.0, t);
        let rg = lerp(249.0, 179.0, t);
        let rb = lerp(255.0, 248.0, t);
        color = (lerp(color.0, rr, s), lerp(color.1, rg, s), lerp(color.2, rb, s));
    }

    // 上右刃缘极细金属切角反光
    let edge_len = 19.0f32.hypot(14.2);
    let edge_d = ((dx * 14.2 - dy * 19.0) / edge_len).abs();
    if side > 0.0 && edge_d < 0.75 && d_body > -1.1 {
        let rim_s = (1.0 - edge_d / 0.75) * (1.0 - t * 0.5) * 0.42;
        color = (lerp(color.0, 224.0, rim_s), lerp(color.1, 242.0, rim_s), lerp(color.2, 254.0, rim_s));
    }

    (d_body, color)
}

/// Anti-aliased sculpted Nova pointer: pure-white crisp rim + soft ambient shadow + refined tip glow.
/// `glow` is the tip halo's peak alpha. Straight-alpha 0xAARRGGBB.
pub(crate) fn pointer_pixels(size: i32, glow: f32) -> Vec<u32> {
    paint_pointer(size, sword, (255.0, 255.0, 255.0), (56.0, 189.0, 248.0, glow))
}

/// Anti-aliased pointer from a signed-distance `shape` with crisp outline, soft ambient drop shadow,
/// and refined radial glow centred on the hotspot. Shared by Jianlai and 剑谱 recording cursor.
pub(crate) fn paint_pointer(size: i32, shape: fn(f32, f32) -> (f32, (f32, f32, f32)), outline: (f32, f32, f32), glow: (f32, f32, f32, f32)) -> Vec<u32> {
    const SS: i32 = 4;
    const RIM: f32 = 1.25;
    let unit = 32.0 / size as f32;
    let mut pixels = vec![0u32; (size * size) as usize];
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0f32; 4]; // premultiplied r,g,b,a
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) * unit;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * unit;
                    let (d, (r, g, b)) = shape(x, y);
                    let (r, g, b, a) = if d <= 0.0 {
                        (r, g, b, 1.0)
                    } else if d <= RIM {
                        (outline.0, outline.1, outline.2, 1.0)
                    } else {
                        // 底层柔和投影（偏移 +0.8, +1.5），让纯白外描边在纯白网页上也有立体浮起感
                        let (ds, _) = shape(x - 0.85, y - 1.55);
                        let shadow_a = if ds <= RIM + 2.4 {
                            let u = ((ds - RIM).max(0.0) / 2.4).clamp(0.0, 1.0);
                            0.34 * (1.0 - u) * (1.0 - u)
                        } else {
                            0.0
                        };
                        // 尖端紧致天蓝微光
                        let r2 = ((x - POINTER_TIP).powi(2) + (y - POINTER_TIP).powi(2)) / (TIP_GLOW * TIP_GLOW);
                        let glow_a = glow.3 * (1.0 - r2).max(0.0).powf(2.0);
                        // Alpha-composite glow over shadow
                        let out_a = glow_a + shadow_a * (1.0 - glow_a);
                        if out_a <= 1e-4 {
                            (0.0, 0.0, 0.0, 0.0)
                        } else {
                            let sr = 15.0;
                            let sg = 23.0;
                            let sb = 42.0;
                            let cr = (glow.0 * glow_a + sr * shadow_a * (1.0 - glow_a)) / out_a;
                            let cg = (glow.1 * glow_a + sg * shadow_a * (1.0 - glow_a)) / out_a;
                            let cb = (glow.2 * glow_a + sb * shadow_a * (1.0 - glow_a)) / out_a;
                            (cr, cg, cb, out_a)
                        }
                    };
                    acc[0] += r * a; acc[1] += g * a; acc[2] += b * a; acc[3] += a;
                }
            }
            let a = acc[3] / (SS * SS) as f32;
            if a <= 0.0 { continue; }
            let c = |v: f32| (v / acc[3]).round().clamp(0.0, 255.0) as u32;
            pixels[(py * size + px) as usize] = ((a * 255.0).round() as u32) << 24 | c(acc[0]) << 16 | c(acc[1]) << 8 | c(acc[2]);
        }
    }
    pixels
}

fn overlay_bounds(desktop_capture: bool) -> Option<crate::taskbar_status::Rect> {
    desktop_capture.then(crate::taskbar_status::bounds).flatten()
}

fn overlay_on_surface(surface: &Surface, bounds: Option<crate::taskbar_status::Rect>) -> Option<crate::taskbar_status::Rect> {
    bounds.filter(|r| (r.left as i64) < surface.x as i64 + surface.width as i64 && r.right as i64 > surface.x as i64
        && (r.top as i64) < surface.y as i64 + surface.height as i64 && r.bottom as i64 > surface.y as i64)
}

fn overlay_region(surface: &Surface, pixels: (u32, u32), bounds: Option<crate::taskbar_status::Rect>) -> Option<crate::visual_guard::PixelRect> {
    let r = bounds?;
    if surface.width == 0 || surface.height == 0 || pixels.0 == 0 || pixels.1 == 0
        || r.left >= r.right || r.top >= r.bottom { return None; }
    let axis = |start: i32, end: i32, origin: i32, size: u32, pixels: u32| {
        let start = (start as i64 - origin as i64).clamp(0, size as i64) as u64 * pixels as u64;
        let end = (end as i64 - origin as i64).clamp(0, size as i64) as u64 * pixels as u64;
        // Round inward: never exempt pixels partly outside the overlay at fractional scales.
        (start.div_ceil(size as u64) as u32, (end / size as u64) as u32)
    };
    let (left, right) = axis(r.left, r.right, surface.x, surface.width, pixels.0);
    let (top, bottom) = axis(r.top, r.bottom, surface.y, surface.height, pixels.1);
    (left < right && top < bottom).then_some(crate::visual_guard::PixelRect { left, top, right, bottom })
}

const SETTLE_INTERVALS: [Duration; 3] = [
    Duration::from_millis(120),
    Duration::from_millis(140),
    Duration::from_millis(160),
];
const SETTLE_MAX_SAMPLES: usize = 4;
const SETTLE_NOISE_TILES: usize = 2;

/// Non-generic resize helper that dispatches inside `image` crate (`opt-level = 3` in Cargo.toml),
/// avoiding 40× NovaDev slowdown caused by monomorphizing generic `imageops::resize` in `opt-level = 0`.
fn resize_rgba_fast(img: xcap::image::RgbaImage, width: u32, height: u32) -> xcap::image::RgbaImage {
    xcap::image::DynamicImage::ImageRgba8(img)
        .resize_exact(width, height, xcap::image::imageops::FilterType::Triangle)
        .into_rgba8()
}

/// Computes compact structured control diff (`+added / -removed / ~changed`) across consecutive
/// observations of the same window (Wave B2). Returns `None` when identical or baseline is empty.
fn compute_elements_diff(prev: &[ElementSummary], curr: &[ElementSummary]) -> Option<String> {
    if prev.is_empty() || prev == curr {
        return None;
    }
    let mut prev_map: std::collections::HashMap<&str, &ElementSummary> =
        std::collections::HashMap::with_capacity(prev.len());
    for item in prev {
        prev_map.entry(item.key.as_str()).or_insert(item);
    }
    let mut curr_map: std::collections::HashMap<&str, &ElementSummary> =
        std::collections::HashMap::with_capacity(curr.len());
    for item in curr {
        curr_map.entry(item.key.as_str()).or_insert(item);
    }
    let mut lines = Vec::new();
    for item in curr {
        match prev_map.get(item.key.as_str()) {
            None => lines.push(format!("+ {}", item.label)),
            Some(old) if old.state != item.state => {
                lines.push(format!("~ {} ({} -> {})", item.label, old.state, item.state));
            }
            _ => {}
        }
        if lines.len() >= 24 {
            break;
        }
    }
    if lines.len() < 24 {
        for item in prev {
            if !curr_map.contains_key(item.key.as_str()) {
                lines.push(format!("- {}", item.label));
                if lines.len() >= 24 {
                    break;
                }
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn count_controls_in_rect(controls: &[ControlTarget], rect: [u32; 4]) -> usize {
    let [rx, ry, rw, rh] = rect;
    let rr = rx.saturating_add(rw);
    let rb = ry.saturating_add(rh);
    controls
        .iter()
        .filter(|c| {
            let cx = c.x.max(0) as u32;
            let cy = c.y.max(0) as u32;
            cx >= rx && cx < rr && cy >= ry && cy < rb
        })
        .count()
}

fn union_pixel_rect(
    a: Option<crate::visual_guard::PixelRect>,
    b: Option<crate::visual_guard::PixelRect>,
) -> Option<crate::visual_guard::PixelRect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(crate::visual_guard::PixelRect {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        }),
        (a, b) => a.or(b),
    }
}

/// Capture once; animations and loading indicators are for the model to interpret, not a wait gate.
fn sample_image(
    grab: impl FnOnce() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)> {
    let started = Instant::now();
    let relevant_overlay = || desktop_surface.and_then(|s| overlay_on_surface(s, overlay_bounds(true)));
    let overlay = relevant_overlay();
    let frame = grab()?;
    let overlay = overlay.filter(|bounds| Some(*bounds) == relevant_overlay());
    let report = json!({"status":"not_checked","samples":1,"elapsedMs":started.elapsed().as_millis()});
    Ok((frame.image, report, overlay))
}

/// Progressive post-action settle sampling (`120 -> 140 -> 160ms`) with anti-premature-exit protection
/// (#49 P0-1) and DXGI hardware dirty-rect awareness:
/// - Never treats Sample 1 unchanged vs `pre_action_raw` + Sample 2 `DXGI NoUpdate (Arc::ptr_eq)` as
///   already settled on the first round — requires at least Sample 3 to catch async app redraws (WeCom/Electron).
fn sample_settled_progressive_checked<F>(
    mut grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    intervals: &[Duration],
    max_samples: usize,
    mut sleep_fn: F,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    F: FnMut(Duration) -> Result<()>,
{
    let started = Instant::now();
    let max_samples = max_samples.max(2);
    let relevant_overlay = || desktop_surface.and_then(|s| overlay_on_surface(s, overlay_bounds(true)));
    let mut grab_one = || {
        let overlay = relevant_overlay();
        let frame = grab()?;
        let overlay = overlay.filter(|bounds| Some(*bounds) == relevant_overlay());
        Ok::<_, String>((frame, overlay))
    };

    let (mut prev, mut prev_overlay) = grab_one()?;
    let sample1_unchanged_vs_pre = pre_action_raw.is_some_and(|baseline| {
        if Arc::ptr_eq(&prev.image, baseline) {
            true
        } else {
            let exclude = desktop_surface.and_then(|s| overlay_region(s, prev.image.dimensions(), prev_overlay));
            changed_tiles(baseline, &prev.image, exclude)
                .map(|tiles| tiles.into_iter().filter(|&c| c).count() <= SETTLE_NOISE_TILES)
                .unwrap_or(false)
        }
    });

    let mut last_changed = 0usize;
    for sample in 2..=max_samples {
        let interval = intervals
            .get(sample - 2)
            .copied()
            .or_else(|| intervals.last().copied())
            .unwrap_or(Duration::from_millis(140));
        sleep_fn(interval)?;
        let (curr, curr_overlay) = grab_one()?;
        let no_update_reuse = !curr.fresh || Arc::ptr_eq(&prev.image, &curr.image);
        let changed = if Arc::ptr_eq(&prev.image, &curr.image) {
            0
        } else {
            let exclude = desktop_surface.and_then(|s| {
                let r1 = overlay_region(s, prev.image.dimensions(), prev_overlay);
                let r2 = overlay_region(s, curr.image.dimensions(), curr_overlay);
                union_pixel_rect(r1, r2)
            });
            // Hardware DXGI dirty-rect fast path: if hardware reports clearly active redraws
            // (> SETTLE_NOISE_TILES), skip expensive CPU tile scan immediately.
            #[cfg(windows)]
            let hw_tiles = curr.dirty_rects.as_deref().map(|rects| {
                let (w, h) = curr.image.dimensions();
                dxgi::dirty_rects_tile_estimate(rects, w, h, exclude)
            });
            #[cfg(not(windows))]
            let hw_tiles: Option<usize> = None;

            if let Some(hw) = hw_tiles.filter(|&n| n > SETTLE_NOISE_TILES) {
                hw
            } else {
                changed_tiles(&prev.image, &curr.image, exclude)
                    .map(|tiles| tiles.into_iter().filter(|&c| c).count())
                    .unwrap_or(usize::MAX)
            }
        };
        last_changed = changed;
        prev = curr;
        prev_overlay = curr_overlay;

        // #49 P0-1 guard: if Sample 1 barely differed from pre-action baseline AND Sample 2 returned
        // DXGI NoUpdate (`Arc::ptr_eq`), do NOT early-exit on Sample 2 — confirm with at least Sample 3!
        let suspect_premature = sample == 2
            && max_samples >= 3
            && changed <= SETTLE_NOISE_TILES
            && sample1_unchanged_vs_pre
            && no_update_reuse;
        if changed <= SETTLE_NOISE_TILES && !suspect_premature {
            let report = json!({
                "status": "settled",
                "samples": sample,
                "elapsedMs": started.elapsed().as_millis(),
                "changedTiles": changed,
            });
            return Ok((prev.image, report, prev_overlay));
        }
    }
    let report = json!({
        "status": "timed_out",
        "samples": max_samples,
        "elapsedMs": started.elapsed().as_millis(),
        "changedTiles": last_changed,
    });
    Ok((prev.image, report, prev_overlay))
}

#[cfg(test)]
fn sample_settled_with(
    mut grab: impl FnMut() -> Result<xcap::image::RgbaImage>,
    desktop_surface: Option<&Surface>,
    interval: Duration,
    max_samples: usize,
    mut sleep_fn: impl FnMut(Duration),
) -> Result<(xcap::image::RgbaImage, Value, Option<crate::taskbar_status::Rect>)> {
    let (img, report, overlay) = sample_settled_progressive_checked(
        || {
            Ok(CapturedFrame {
                image: Arc::new(grab()?),
                fresh: true,
                dirty_rects: None,
            })
        },
        desktop_surface,
        None,
        &[interval],
        max_samples,
        |d| {
            sleep_fn(d);
            Ok(())
        },
    )?;
    Ok((Arc::try_unwrap(img).unwrap_or_else(|arc| (*arc).clone()), report, overlay))
}

fn sample_frame(
    grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    settle: bool,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)> {
    if settle {
        sample_settled_progressive_checked(
            grab,
            desktop_surface,
            pre_action_raw,
            &SETTLE_INTERVALS,
            SETTLE_MAX_SAMPLES,
            sleep_cancellable,
        )
    } else {
        sample_image(grab, desktop_surface)
    }
}

#[derive(Clone, Copy)]
struct CaptureOpts<'a> {
    controls: bool,
    filter: Option<&'a str>,
    max_items: Option<usize>,
    settle: bool,
    allow_fg_change: bool,
    crop_to_window: bool,
    /// Only explicit `jianlai_view` (or cropped window views) may run client-body OCR fallback;
    /// NEVER enabled on `activate`, `act` feedback, or `windows(observe)` hot paths (#49 P0-3).
    allow_ocr: bool,
}

impl Default for CaptureOpts<'_> {
    fn default() -> Self {
        Self {
            controls: true,
            filter: None,
            max_items: None,
            settle: false,
            allow_fg_change: false,
            crop_to_window: false,
            allow_ocr: false,
        }
    }
}

#[cfg(windows)]
fn uia_target_hwnd(requested_window: Option<u32>, before: Option<(u32, u32)>) -> Option<u32> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowThreadProcessId, IsWindow, GA_ROOT,
    };
    let candidate = requested_window.or_else(|| before.map(|(hwnd, _)| hwnd))?;
    let hwnd = candidate as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(root, &mut pid) };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    Some(root as usize as u32)
}

#[cfg(windows)]
fn foreign_occluders_above(target_hwnd: u32) -> Vec<(i32, i32, i32, i32)> {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::{
            GetTopWindow, GetWindow, GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_HWNDNEXT,
            WDA_EXCLUDEFROMCAPTURE, WS_EX_TRANSPARENT,
        },
    };
    let target = target_hwnd as usize as HWND;
    if target.is_null() {
        return Vec::new();
    }
    let mut target_pid = 0u32;
    let mut out = Vec::new();
    unsafe {
        if GetWindowThreadProcessId(target, &mut target_pid) == 0 || target_pid == 0 {
            return out;
        }
        let mut cur = GetTopWindow(std::ptr::null_mut());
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
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(cur, &mut pid);
                    if pid != 0 && pid != target_pid && pid != std::process::id() {
                        let mut rect = RECT::default();
                        let has_rect = DwmGetWindowAttribute(
                            cur,
                            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                            &mut rect as *mut _ as _,
                            std::mem::size_of::<RECT>() as u32,
                        ) == 0
                            || GetWindowRect(cur, &mut rect) != 0;
                        if has_rect && rect.right - rect.left > 8 && rect.bottom - rect.top > 8 {
                            out.push((rect.left, rect.top, rect.right, rect.bottom));
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn map_screen_rect_to_shot(shot: &Shot, rect: (i32, i32, i32, i32)) -> Option<[u32; 4]> {
    let (x, y, width, height) = rect;
    let (left, top) = (shot.surface.x, shot.surface.y);
    let (right, bottom) = (
        left.saturating_add(shot.surface.width as i32),
        top.saturating_add(shot.surface.height as i32),
    );
    let (x0, y0) = (x.max(left), y.max(top));
    let (x1, y1) = (x.saturating_add(width).min(right), y.saturating_add(height).min(bottom));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (ix0, iy0) = source_to_image(shot, screen_to_source(shot, x0, y0));
    let (ix1, iy1) = source_to_image(shot, screen_to_source(shot, x1, y1));
    let ix = ix0.round().clamp(0.0, shot.pixels.0 as f64) as u32;
    let iy = iy0.round().clamp(0.0, shot.pixels.1 as f64) as u32;
    let ir = ix1.round().clamp(0.0, shot.pixels.0 as f64) as u32;
    let ib = iy1.round().clamp(0.0, shot.pixels.1 as f64) as u32;
    let iw = ir.saturating_sub(ix);
    let ih = ib.saturating_sub(iy);
    (iw >= 4 && ih >= 4).then_some([ix, iy, iw, ih])
}

#[cfg_attr(not(windows), allow(dead_code))]
fn map_screen_pt_to_shot(shot: &Shot, pt: (i32, i32)) -> Option<(i32, i32)> {
    let (sx, sy) = pt;
    let (left, top) = (shot.surface.x, shot.surface.y);
    let (right, bottom) = (
        left.saturating_add(shot.surface.width as i32),
        top.saturating_add(shot.surface.height as i32),
    );
    if sx < left || sy < top || sx >= right || sy >= bottom {
        return None;
    }
    let (ix, iy) = source_to_image(shot, screen_to_source(shot, sx, sy));
    if ix < 0.0 || iy < 0.0 || ix >= shot.pixels.0 as f64 || iy >= shot.pixels.1 as f64 {
        return None;
    }
    Some((ix.round() as i32, iy.round() as i32))
}

fn capture(owner: &str, window_id: Option<u32>, monitor_id: Option<u32>, region: Option<Region>, max_edge: u32, opts: CaptureOpts<'_>, state: &mut Option<Snapshot>) -> Result<Value> {
    let _activity = crate::taskbar_status::activity("截取画面");
    let started = Instant::now();
    let mut capture_ms = 0;
    let mut resize_ms = 0;
    let mut encode_ms = 0;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut uia_ms = 0u128;
    let bg = background::active();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_variables))]
    let requested_window = window_id;
    #[cfg(windows)]
    if !bg {
        privilege::check_session_ready()?;
    }
    // Ordinary desktop observations use visible monitor pixels unless `crop_to_window` is explicitly requested.
    // On Windows, locate the window's monitor via Win32 `MonitorFromWindow` instead of `Window::all()`.
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut effective_region = region;
    #[cfg(windows)]
    let mut wgc_capture: Option<(Surface, Arc<xcap::image::RgbaImage>)> = None;
    #[cfg(windows)]
    if !bg && opts.crop_to_window && region.is_none() {
        if let Some(wid) = window_id {
            if let Some(info) = privilege::window_info(wid) {
                if info.minimized {
                    return Err("窗口已最小化，请先激活或恢复窗口后再截图".into());
                }
                if info.rect.2 > 0 && info.rect.3 > 0 {
                    if let Ok(img) = wgc::capture_window(wid) {
                        wgc_capture = Some((
                            Surface {
                                id: wid,
                                pid: Some(info.pid),
                                x: info.rect.0,
                                y: info.rect.1,
                                width: info.rect.2,
                                height: info.rect.3,
                            },
                            Arc::new(img),
                        ));
                    }
                }
            }
        }
    }

    let (window_id, monitor_id) = if bg {
        (window_id, monitor_id)
    } else {
        #[cfg(windows)]
        let resolved_mon = match window_id {
            Some(id) => {
                if let Some((mx, my, mw, mh)) = privilege::window_monitor_rect(id) {
                    let monitors = Monitor::all().map_err(err)?;
                    let matched = monitors.iter().find_map(|m| {
                        let s = monitor_surface(m).ok()?;
                        (s.x == mx && s.y == my && s.width == mw && s.height == mh).then_some(s.id)
                    });
                    if opts.crop_to_window && wgc_capture.is_none() && effective_region.is_none() {
                        if let Some(info) = privilege::window_info(id) {
                            let rx = (info.rect.0 - mx).clamp(0, mw as i32) as u32;
                            let ry = (info.rect.1 - my).clamp(0, mh as i32) as u32;
                            let r_right = (info.rect.0.saturating_add(info.rect.2 as i32) - mx).clamp(0, mw as i32) as u32;
                            let r_bottom = (info.rect.1.saturating_add(info.rect.3 as i32) - my).clamp(0, mh as i32) as u32;
                            let rw = r_right.saturating_sub(rx);
                            let rh = r_bottom.saturating_sub(ry);
                            if rw >= 16 && rh >= 16 {
                                effective_region = Some(Region { x: rx, y: ry, width: rw, height: rh });
                            }
                        }
                    }
                    matched.or(monitor_id)
                } else {
                    Some(window(id)?.current_monitor().map_err(err)?.id().map_err(err)?)
                }
            }
            None => monitor_id,
        };
        #[cfg(not(windows))]
        let resolved_mon = match window_id {
            Some(id) => Some(window(id)?.current_monitor().map_err(err)?.id().map_err(err)?),
            None => monitor_id,
        };
        (None, resolved_mon)
    };
    let region = effective_region;
    let prev_snap = state
        .as_ref()
        .filter(|s| s.owner == owner && s.background == bg && s.taken.elapsed() <= Duration::from_secs(180));
    let previous = prev_snap.map(|s| s.delivered.clone()).unwrap_or_default();
    let prev_raw_cache = prev_snap.map(|s| s.raw_resize_cache.clone()).unwrap_or_default();
    let prev_elements_sig = prev_snap.and_then(|s| s.last_elements_sig.clone());
    let mut delivered: Vec<Delivered> = Vec::new();
    let mut next_raw_cache: Vec<RawResizeCache> = Vec::new();

    if bg { background::check_scope(window_id.is_some())?; }
    let id = uuid::Uuid::new_v4().to_string();
    let sequence = OBSERVATION_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let folder = shot_folder(owner, "desktop-shots");
    std::fs::create_dir_all(&folder).map_err(err)?;
    let mut before = foreground()?;
    let cursor_before = cursor_position();
    let nova_bounds = if !bg && region.is_none() { nova_regions::visible() } else { Vec::new() };

    #[cfg(windows)]
    let mut uia_target = (!bg && opts.controls && !opts.settle)
        .then(|| uia_target_hwnd(requested_window, before))
        .flatten();
    #[cfg(windows)]
    let mut uia_warning: Option<String> = None;
    #[cfg(windows)]
    let mut uia_pending = uia_target.and_then(|hwnd| {
        match uia::start_fast(hwnd, opts.max_items.unwrap_or(70), opts.filter) {
            Ok(p) => Some(p),
            Err(e) => {
                uia_warning = Some(e);
                None
            }
        }
    });
    #[cfg(windows)]
    let mut uia_report: Option<uia::Report> = None;
    #[cfg(windows)]
    let mut foreign_occluders: Vec<(i32, i32, i32, i32)> = Vec::new();
    #[cfg(windows)]
    let mut uia_target_pid: Option<u32> = uia_target.and_then(|h| privilege::window_info(h).map(|w| w.pid));

    let mut shots = Vec::new();
    let mut images = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut controls_out: Vec<ControlTarget> = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut elements_lines: Vec<String> = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut elements_summary: Vec<ElementSummary> = Vec::new();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_outside: Option<(String, i32, i32)> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_json: Option<Value> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut primary_scroll: Option<(String, i32, i32)> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut scroll_hint: Option<String> = None;
    #[cfg(any(windows, target_os = "macos"))]
    let mut next_control_id: u32 = 1;
    let host_mon_for_wgc = monitor_id;

    let mut save = |surface: Surface, image_arc: Arc<xcap::image::RgbaImage>, stability: Value, overlay, desktop_capture, current_fg: Option<(u32, u32)>, is_wgc: bool| -> Result<()> {
        #[cfg(windows)]
        if !bg && opts.controls && uia_pending.is_none() && uia_report.is_none() && uia_warning.is_none() {
            uia_target = uia_target_hwnd(requested_window, current_fg);
            uia_target_pid = uia_target.and_then(|h| privilege::window_info(h).map(|w| w.pid));
            uia_pending = uia_target.and_then(|hwnd| {
                match uia::start_fast(hwnd, opts.max_items.unwrap_or(70), opts.filter) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        uia_warning = Some(e);
                        None
                    }
                }
            });
        }
        let captured_at = chrono::Utc::now().to_rfc3339();
        if surface.width == 0 || surface.height == 0 || image_arc.width() == 0 || image_arc.height() == 0 {
            return Err("截图范围为空".into());
        }
        let mut image_id = format!(
            "{}-{}",
            if window_id.is_some() || is_wgc {
                "window"
            } else {
                "monitor"
            },
            surface.id
        );
        if let Some(r) = region {
            image_id.push_str(&format!("-region-{}-{}-{}-{}", r.x, r.y, r.width, r.height));
        }
        let original_pixels = image_arc.dimensions();
        let ignored_bounds = if desktop_capture && region.is_none() {
            nova_regions::stable(&nova_bounds, &nova_regions::visible())
        } else { Vec::new() };
        let resize_started = Instant::now();
        let (crop_w, crop_h) = match region {
            Some(r) => {
                r.validate(original_pixels)?;
                (r.width, r.height)
            }
            None => original_pixels,
        };
        let long = crop_w.max(crop_h) as f64;
        let requested_scale = if max_edge > 0 && (region.is_some() || long > max_edge as f64) {
            max_edge as f64 / long
        } else {
            1.0
        };
        let scale = requested_scale.min(crate::lyra::bridge::vision_scale(crop_w as f64, crop_h as f64));
        let target_dims = if scale != 1.0 {
            (
                (crop_w as f64 * scale).round().max(1.0) as u32,
                (crop_h as f64 * scale).round().max(1.0) as u32,
            )
        } else {
            (crop_w, crop_h)
        };
        // #49 P0-2: Static-frame `Arc::ptr_eq` zero-resize short-circuit + non-generic O3 `resize_rgba_fast`!
        let cached_hit = prev_raw_cache.iter().find(|c| {
            c.stream == image_id
                && Arc::ptr_eq(&c.raw, &image_arc)
                && c.target_dims == target_dims
                && c.region == region
        });
        let mut image = if let Some(hit) = cached_hit {
            hit.resized.clone()
        } else if let Some(r) = region {
            let cropped = xcap::image::imageops::crop_imm(image_arc.as_ref(), r.x, r.y, r.width, r.height).to_image();
            if scale != 1.0 {
                resize_rgba_fast(cropped, target_dims.0, target_dims.1)
            } else {
                cropped
            }
        } else if scale != 1.0 {
            resize_rgba_fast((*image_arc).clone(), target_dims.0, target_dims.1)
        } else {
            (*image_arc).clone()
        };
        if region.is_none() && !is_wgc {
            next_raw_cache.push(RawResizeCache {
                stream: image_id.clone(),
                raw: Arc::clone(&image_arc),
                target_dims,
                region,
                resized: image.clone(),
            });
        }
        let ignored: Vec<_> = ignored_bounds
            .into_iter()
            .filter_map(|r| overlay_region(&surface, image.dimensions(), Some(r)))
            .collect();
        let padded_ignored = nova_regions::expand_scaled_regions(&ignored, original_pixels, image.dimensions());
        let plain = if !padded_ignored.is_empty() {
            nova_regions::comparison_pixels(&image, &padded_ignored)
        } else {
            image.clone()
        };
        resize_ms += resize_started.elapsed().as_millis();
        let shot = Shot {
            image_id: image_id.clone(),
            surface: surface.clone(),
            pixels: image.dimensions(),
            source_pixels: original_pixels,
            region,
            overlay,
            desktop_capture,
            wgc_window: is_wgc.then_some(surface.id),
            host_monitor_id: if is_wgc {
                host_mon_for_wgc
            } else if window_id.is_none() {
                Some(surface.id)
            } else {
                None
            },
        };

        // Stamp crisp offline [1][2] SoM badges ONLY on `image` (never on `plain` or the live screen).
        #[cfg(windows)]
        let som_sig = {
            if let Some(pending) = uia_pending.take() {
                let uia_started = Instant::now();
                match pending.wait() {
                    Ok(rep) => uia_report = Some(rep),
                    Err(e) => { uia_warning.get_or_insert(e); }
                }
                foreign_occluders = if is_wgc {
                    Vec::new()
                } else {
                    uia_target.map(foreign_occluders_above).unwrap_or_default()
                };
                uia_ms += uia_started.elapsed().as_millis();
            }
            let in_ignored = |cx: u32, cy: u32| {
                ignored.iter().any(|r| cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom)
            };
            let in_foreign = |px: i32, py: i32| {
                foreign_occluders.iter().any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
            };
            let mut som_boxes = Vec::new();
            let controls_before = controls_out.len();
            if let Some(ref report) = uia_report {
                let (vis_l, vis_t, vis_r, vis_b) = match shot.region {
                    Some(r) if shot.source_pixels.0 > 0 && shot.source_pixels.1 > 0 => {
                        let sx = shot.surface.width as f64 / shot.source_pixels.0 as f64;
                        let sy = shot.surface.height as f64 / shot.source_pixels.1 as f64;
                        (
                            shot.surface.x + (r.x as f64 * sx).round() as i32,
                            shot.surface.y + (r.y as f64 * sy).round() as i32,
                            shot.surface.x + ((r.x + r.width) as f64 * sx).round() as i32,
                            shot.surface.y + ((r.y + r.height) as f64 * sy).round() as i32,
                        )
                    }
                    _ => (
                        shot.surface.x,
                        shot.surface.y,
                        shot.surface.x.saturating_add(shot.surface.width as i32),
                        shot.surface.y.saturating_add(shot.surface.height as i32),
                    ),
                };
                for item in &report.items {
                    let (sx0, sy0) = (vis_l.max(item.rect.0), vis_t.max(item.rect.1));
                    let (sx1, sy1) = (
                        vis_r.min(item.rect.0.saturating_add(item.rect.2)),
                        vis_b.min(item.rect.1.saturating_add(item.rect.3)),
                    );
                    if sx1 <= sx0 || sy1 <= sy0 { continue; }
                    let (screen_x, screen_y) = ((sx0 + sx1) / 2, (sy0 + sy1) / 2);
                    if in_foreign(screen_x, screen_y) { continue; }
                    let Some(rect) = map_screen_rect_to_shot(&shot, item.rect) else { continue; };
                    let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
                    if in_ignored(cx, cy) { continue; }
                    let cid = next_control_id;
                    next_control_id += 1;
                    let semantic = uia_target.map(|hwnd| SemanticMeta {
                        hwnd,
                        runtime_id: item.runtime_id.clone(),
                        name: item.name.clone(),
                        automation_id: item.automation_id.clone(),
                        patterns: item.patterns,
                    });
                    controls_out.push(ControlTarget {
                        id: cid,
                        image_id: shot.image_id.clone(),
                        x: cx as i32,
                        y: cy as i32,
                        screen_x,
                        screen_y,
                        target_pid: uia_target_pid,
                        rect,
                        semantic,
                    });
                    som_boxes.push(crate::browser::annotate::SomBox {
                        id: cid,
                        rect: [rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64],
                    });
                    let mut line = format!("[{cid}] {}", item.role);
                    if !item.name.is_empty() {
                        line.push_str(&format!(" \"{}\"", item.name.replace('\n', " ").replace('"', "'")));
                    }
                    let mut state_bits = String::new();
                    if let Some(val) = item.value.as_deref().filter(|v| !v.is_empty() && *v != item.name) {
                        let safe_val = val.replace('\n', " ").replace('"', "'");
                        line.push_str(&format!(" val=\"{safe_val}\""));
                        state_bits.push_str(&format!("val={safe_val};"));
                    }
                    if let Some(ch) = item.checked {
                        line.push_str(if ch { " [checked]" } else { " [unchecked]" });
                        state_bits.push_str(if ch { "checked;" } else { "unchecked;" });
                    }
                    if item.disabled {
                        line.push_str(" [disabled]");
                        state_bits.push_str("disabled;");
                    }
                    if item.editable { line.push_str(" [editable]"); }
                    if let Some((pct, view)) = item.scroll {
                        if view < 96.0 {
                            let dir = if pct < 98.0 { "↓more" } else { "bottom" };
                            line.push_str(&format!(" scroll={pct:.0}%({dir})"));
                        }
                    }
                    if item.in_overlay { line.push_str(" [overlay]"); }
                    line.push_str(&format!(" @({cx},{cy})"));
                    elements_lines.push(line);
                    elements_summary.push(ElementSummary {
                        key: format!("{}|{}|{}", item.role, item.automation_id, item.name),
                        label: format!("[{cid}] {} \"{}\"", item.role, item.name.replace('\n', " ")),
                        state: state_bits,
                    });
                }
                if overlay_json.is_none() {
                    if let Some(ref ov) = report.overlay {
                        if let Some(ov_rect) = map_screen_rect_to_shot(&shot, ov.rect) {
                            let out_pt = ov.outside_point
                                .filter(|&(ox, oy)| !in_foreign(ox, oy))
                                .and_then(|pt| map_screen_pt_to_shot(&shot, pt))
                                .filter(|&(px, py)| !in_ignored(px as u32, py as u32));
                            if let Some((px, py)) = out_pt {
                                overlay_outside = Some((shot.image_id.clone(), px, py));
                            }
                            let hint = if ov.has_confirm {
                                "检测到打开的弹层/对话框且内含确认按钮；选完请点击弹层内确认按钮，或按需用 action=\"dismiss\" 关闭。"
                            } else {
                                "检测到打开的弹层/菜单且无确认按钮；选完后请用 action=\"dismiss\" 或点击 outsidePoint 空白处关闭使其生效。"
                            };
                            overlay_json = Some(json!({
                                "kind": ov.kind,
                                "imageId": shot.image_id,
                                "rect": ov_rect,
                                "hasConfirm": ov.has_confirm,
                                "outsidePoint": out_pt.map(|(x, y)| json!({"x": x, "y": y})),
                                "hint": hint,
                            }));
                        }
                    }
                }
                if primary_scroll.is_none() {
                    if let Some(ref sc) = report.scroll {
                        if let Some(sc_rect) = map_screen_rect_to_shot(&shot, sc.rect) {
                            let (scx, scy) = ((sc_rect[0] + sc_rect[2] / 2) as i32, (sc_rect[1] + sc_rect[3] / 2) as i32);
                            primary_scroll = Some((shot.image_id.clone(), scx, scy));
                            scroll_hint = Some(format!(
                                "主内容区仍有下方内容（已滚 {:.0}%，当前可视约 {:.0}%），可直接用 action=\"scroll\"（可省略 id/x/y，delta 正数向下，如 6）查看下方更多内容。",
                                sc.percent, sc.view_size
                            ));
                        }
                    }
                }
            }
            // #49 P0-3 + #46 P1: NEVER run full-screen sync OCR on `activate`/`act` feedback hot paths!
            // Run tightly budgeted (<=180ms) OCR ONLY on explicit `jianlai_view` / cropped window views,
            // cropped strictly to the target window's client body (excluding top 44px titlebar) when
            // client-body UIA controls < 3.
            if opts.allow_ocr && opts.controls && !bg && opts.filter.is_none() {
                let client_rect = uia_target
                    .and_then(privilege::window_info)
                    .and_then(|info| {
                        map_screen_rect_to_shot(
                            &shot,
                            (info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32),
                        )
                    })
                    .and_then(|[wx, wy, ww, wh]| {
                        let titlebar_h = (44.0 * shot.pixels.1 as f64 / shot.surface.height.max(1) as f64).round() as u32;
                        let cy = wy.saturating_add(titlebar_h).min(shot.pixels.1);
                        let ch = wh.saturating_sub(titlebar_h);
                        (ww >= 48 && ch >= 48).then_some([wx, cy, ww, ch])
                    });
                if let Some(crect) = client_rect {
                    let body_uia = count_controls_in_rect(&controls_out[controls_before..], crect);
                    if body_uia < 3 {
                        let [cx0, cy0, cw, ch] = crect;
                        let cropped = xcap::image::imageops::crop_imm(&image, cx0, cy0, cw, ch).to_image();
                        let max_ocr_edge = 960u32;
                        let (ocr_img, ox_scale, oy_scale) = if cw.max(ch) > max_ocr_edge {
                            let s = max_ocr_edge as f64 / cw.max(ch) as f64;
                            let nw = (cw as f64 * s).round().max(16.0) as u32;
                            let nh = (ch as f64 * s).round().max(16.0) as u32;
                            (resize_rgba_fast(cropped, nw, nh), cw as f64 / nw as f64, ch as f64 / nh as f64)
                        } else {
                            (cropped, 1.0, 1.0)
                        };
                        let ocr_items = ocr::recognize_controls_budgeted(
                            &ocr_img,
                            opts.max_items.unwrap_or(36).min(36),
                            ocr::DEFAULT_OCR_TIMEOUT,
                        );
                        for item in ocr_items {
                            let rx = cx0 + (item.rect[0] as f64 * ox_scale).round() as u32;
                            let ry = cy0 + (item.rect[1] as f64 * oy_scale).round() as u32;
                            let rw = ((item.rect[2] as f64 * ox_scale).round() as u32).min(image.width().saturating_sub(rx));
                            let rh = ((item.rect[3] as f64 * oy_scale).round() as u32).min(image.height().saturating_sub(ry));
                            if rw < 6 || rh < 6 { continue; }
                            let rect = [rx, ry, rw, rh];
                            let (cx, cy) = (rx + rw / 2, ry + rh / 2);
                            if in_ignored(cx, cy) { continue; }
                            let Ok((screen_x, screen_y)) = point(&shot, Some(cx as i32), Some(cy as i32)) else { continue; };
                            if in_foreign(screen_x, screen_y) { continue; }
                            let cid = next_control_id;
                            next_control_id += 1;
                            controls_out.push(ControlTarget {
                                id: cid,
                                image_id: shot.image_id.clone(),
                                x: cx as i32,
                                y: cy as i32,
                                screen_x,
                                screen_y,
                                target_pid: None,
                                rect,
                                semantic: None,
                            });
                            som_boxes.push(crate::browser::annotate::SomBox {
                                id: cid,
                                rect: [rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64],
                            });
                            let safe_text = item.text.replace('\n', " ").replace('"', "'");
                            elements_lines.push(format!("[{cid}] ocr \"{safe_text}\" @({cx},{cy})"));
                        }
                    }
                }
            }
            let (w, h) = image.dimensions();
            if !som_boxes.is_empty() {
                crate::browser::annotate::draw_som_raw(
                    image.as_mut(), w, h, &som_boxes, (0.0, 0.0, w as f64, h as f64),
                );
                Some(crate::browser::annotate::som_signature(&som_boxes, w, h, (0.0, 0.0, w as f64, h as f64)))
            } else {
                None
            }
        };
        #[cfg(target_os = "macos")]
        let som_sig: Option<u64> = {
            let mut som_boxes = Vec::new();
            if !bg && opts.controls {
                let target_pid = requested_window
                    .and_then(|wid| window(wid).ok().and_then(|w| w.pid().ok()))
                    .or_else(|| current_fg.map(|(_, pid)| pid));
                if let Some(pid) = target_pid {
                    if let Ok(ax_items) = background::mac_collect_ax(pid, 8, opts.max_items.unwrap_or(60), opts.filter) {
                        for item in ax_items {
                            let Some(rect) = map_screen_rect_to_shot(&shot, item.rect) else { continue; };
                            let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
                            let cid = next_control_id;
                            next_control_id += 1;
                            controls_out.push(ControlTarget {
                                id: cid,
                                image_id: shot.image_id.clone(),
                                x: cx as i32,
                                y: cy as i32,
                                screen_x: item.rect.0 + item.rect.2 / 2,
                                screen_y: item.rect.1 + item.rect.3 / 2,
                                target_pid: Some(pid),
                                rect,
                                semantic: None,
                            });
                            som_boxes.push(crate::browser::annotate::SomBox {
                                id: cid,
                                rect: [rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64],
                            });
                            let mut line = format!("[{cid}] {}", item.role);
                            if !item.name.is_empty() {
                                line.push_str(&format!(" \"{}\"", item.name.replace('\n', " ").replace('"', "'")));
                            }
                            if item.disabled { line.push_str(" [disabled]"); }
                            if item.editable { line.push_str(" [editable]"); }
                            line.push_str(&format!(" @({cx},{cy})"));
                            elements_lines.push(line);
                            elements_summary.push(ElementSummary {
                                key: format!("{}||{}", item.role, item.name),
                                label: format!("[{cid}] {} \"{}\"", item.role, item.name.replace('\n', " ")),
                                state: if item.disabled { "disabled;".into() } else { String::new() },
                            });
                        }
                    }
                }
            }
            let (w, h) = image.dimensions();
            if !som_boxes.is_empty() {
                crate::browser::annotate::draw_som_raw(
                    image.as_mut(), w, h, &som_boxes, (0.0, 0.0, w as f64, h as f64),
                );
                Some(crate::browser::annotate::som_signature(&som_boxes, w, h, (0.0, 0.0, w as f64, h as f64)))
            } else {
                None
            }
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let som_sig: Option<u64> = None;

        let cursor = cursor_before.filter(|p| Some(*p) == cursor_position())
            .filter(|_| window_id.is_none() || current_fg.map(|f| f.0) == window_id)
            .and_then(|p| mark_cursor(&mut image, &surface, original_pixels, region, p));
        let encode_started = Instant::now();
        let mut entry = json!({"imageId":image_id,"width":image.width(),"height":image.height(),
            "pixelWidth":image.width(),"pixelHeight":image.height(),
            "snapshotId":id,"capturedAt":captured_at,"stability":stability,
            "originalWidth":original_pixels.0,"originalHeight":original_pixels.1,
            "cursor":cursor.map(|(x,y)| json!({"x":x,"y":y,"marker":"sword-tip","source":"system-pointer"})),
            "region":region.map(|r| json!({"x":r.x,"y":r.y,"width":r.width,"height":r.height})),
            "desktopBounds":{"x":surface.x,"y":surface.y,"width":surface.width,"height":surface.height}});
        entry["monitorId"] = json!((window_id.is_none() && !is_wgc).then_some(surface.id));
        if is_wgc {
            entry["captureSource"] = json!("wgc");
            entry["windowId"] = json!(surface.id);
        }
        if region.is_some() {
            entry["zoomNotice"] = json!(format!(
                "ZOOM CROP {}x{} — coordinates ONLY within 0..{}, 0..{}",
                image.width(), image.height(), image.width(), image.height()
            ));
        }
        if !ignored.is_empty() { entry["ignoredRegions"] = json!(ignored); }
        let stream = (region.is_none() && opts.filter.is_none() && !is_wgc).then(|| image_id.clone());
        let prior = previous.iter().find(|p| Some(&p.stream) == stream.as_ref());
        let frame = crate::visual_guard::deliver_frame_jpeg_with_sig(&mut entry, prior, stream, plain,
            Some(&image), folder.join(format!("{id}-{image_id}.jpg")), som_sig)?;
        delivered.extend(frame);
        encode_ms += encode_started.elapsed().as_millis();
        images.push(entry);
        shots.push(shot);
        Ok(())
    };
    #[cfg(windows)]
    let wgc_used = if let Some((surface, wgc_img)) = wgc_capture {
        let stability = json!({"status":"not_checked","samples":1,"elapsedMs":0});
        save(surface, wgc_img, stability, None, false, before, true)?;
        true
    } else {
        false
    };
    #[cfg(not(windows))]
    let wgc_used = false;

    if wgc_used {
        // Already captured via WGC window capture above.
    } else if let Some(wid) = window_id {
        let w = window(wid)?;
        if w.is_minimized().map_err(err)? {
            return Err("窗口已最小化，请先通过桌面恢复窗口".into());
        }
        let surface = window_surface(&w)?;
        let capture_started = Instant::now();
        let (image, stability, overlay) = sample_frame(
            || {
                Ok(CapturedFrame {
                    image: Arc::new(w.capture_image().map_err(err)?),
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            None,
            opts.settle,
        )?;
        capture_ms += capture_started.elapsed().as_millis();
        if window_surface(&w)? != surface {
            return Err("截图期间窗口移动，请重新截图".into());
        }
        save(surface, image, stability, overlay, false, before, false)?;
    } else if bg {
        let surface = background::seat_surface()?;
        let capture_started = Instant::now();
        let (image, stability, overlay) = sample_frame(
            || {
                Ok(CapturedFrame {
                    image: Arc::new(background::seat_grab()?),
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            None,
            opts.settle,
        )?;
        capture_ms += capture_started.elapsed().as_millis();
        save(surface, image, stability, overlay, false, before, false)?;
    } else {
        let monitors = Monitor::all().map_err(err)?;
        if monitors.is_empty() || monitors.len() > 16 {
            return Err("需要1至16个可截图显示器".into());
        }
        for m in monitors {
            let surface = monitor_surface(&m)?;
            if monitor_id.is_some_and(|id| id != surface.id) { continue; }
            let mon_stream = format!("monitor-{}", surface.id);
            let pre_action_raw = prev_raw_cache
                .iter()
                .find(|c| c.stream == mon_stream && c.region.is_none())
                .map(|c| &c.raw);
            let capture_started = Instant::now();
            let mut settled_fg = before;
            let (image, stability, overlay) = sample_frame(
                || {
                    let fg_start = foreground()?;
                    if (!opts.settle && !opts.allow_fg_change && fg_start != before) || monitor_surface(&m)? != surface {
                        return Err("取样期间屏幕或焦点改变，请重新截图".into());
                    }
                    let frame = capture_monitor_meta(&m)?;
                    let fg_end = foreground()?;
                    if !opts.allow_fg_change && fg_end != fg_start {
                        return Err("取样期间屏幕或焦点改变，请重新截图".into());
                    }
                    settled_fg = fg_end;
                    Ok(frame)
                },
                Some(&surface),
                pre_action_raw,
                opts.settle,
            )?;
            if opts.settle || opts.allow_fg_change {
                before = settled_fg;
            }
            capture_ms += capture_started.elapsed().as_millis();
            save(surface, image, stability, overlay, true, before, false)?;
        }
        if shots.is_empty() { return Err("显示器不存在，请重新截图".into()); }
    }
    let mut fg_changed_during_capture = false;
    let fg_after = foreground()?;
    if fg_after != before {
        if opts.allow_fg_change || opts.settle {
            fg_changed_during_capture = true;
            before = fg_after;
        } else {
            return Err("截图期间焦点改变，请重新截图".into());
        }
    }
    for p in previous { if !delivered.iter().any(|d| d.stream == p.stream) { delivered.push(p); } }
    for r in prev_raw_cache { if !next_raw_cache.iter().any(|c| c.stream == r.stream) { next_raw_cache.push(r); } }

    let obs_hwnd = requested_window.or_else(|| before.map(|(h, _)| h));
    let elements_diff = match (obs_hwnd, prev_elements_sig.as_ref()) {
        (Some(cur_h), Some((prev_h, prev_list))) if *prev_h == cur_h && !elements_summary.is_empty() => {
            compute_elements_diff(prev_list, &elements_summary)
        }
        _ => None,
    };
    let next_elements_sig = match obs_hwnd {
        Some(cur_h) if !elements_summary.is_empty() => Some((cur_h, elements_summary)),
        _ => prev_elements_sig,
    };
    #[cfg(windows)]
    let last_focused = uia_report.as_ref().and_then(|r| r.focused.clone());

    let control_count = controls_out.len();
    *state = Some(Snapshot {
        id: id.clone(),
        owner: owner.into(),
        taken: Instant::now(),
        window: window_id,
        max_edge,
        foreground: before,
        shots,
        invalidated: None,
        background: bg,
        delivered,
        controls: controls_out,
        overlay_outside,
        primary_scroll,
        raw_resize_cache: next_raw_cache,
        last_elements_sig: next_elements_sig,
        #[cfg(windows)]
        last_focused,
    });
    let mut out = json!({"snapshotId":id,"observationSequence":sequence,"historical":false,"windowId":window_id,"images":images,"coordinateSpace":"image-pixels","expiresInMs":180000,"background":bg,
            "foreground":before,"maxEdge":max_edge,
            "timingsMs":{"capture":capture_ms,"uia":uia_ms,"resize":resize_ms,"encodeAndSave":encode_ms,
                "other":started.elapsed().as_millis().saturating_sub(capture_ms + uia_ms + resize_ms + encode_ms),
                "total":started.elapsed().as_millis()}});
    if fg_changed_during_capture {
        out["foregroundChangedDuringCapture"] = json!(true);
    }
    #[cfg(windows)]
    if let Some(warn) = uia_warning {
        out["uiaWarning"] = json!(warn);
    }
    if !elements_lines.is_empty() {
        out["elements"] = json!(elements_lines.join("\n"));
        out["elementCount"] = json!(control_count);
    }
    if let Some(diff) = elements_diff {
        out["elementsDiff"] = json!(diff);
    }
    if let Some(ov) = overlay_json {
        out["overlay"] = ov;
    }
    if let Some(hint) = scroll_hint {
        out["scrollHint"] = json!(hint);
    }
    Ok(out)
}

fn action_shot<'a>(shots: &'a [Shot], image_id: Option<&str>) -> Result<&'a Shot> {
    if let Some(id) = image_id {
        if let Some(shot) = shots.iter().find(|s| s.image_id == id) { return Ok(shot); }
    } else if let [only] = shots {
        return Ok(only);
    }
    // Coordinates are per image: list each id with its pixel size/region so the caller can re-map x,y instead of guessing.
    let list = shots.iter().map(|s| format!("{}（{}x{}{}）", s.image_id, s.pixels.0, s.pixels.1,
        s.region.map(|r| format!("，原始区域x{} y{} {}x{}", r.x, r.y, r.width, r.height)).unwrap_or_default())).collect::<Vec<_>>().join(", ");
    Err(format!("imageId缺失或不属于此截图；可用imageId：{list}。x/y须按所选图片的像素坐标重算；沿用当前snapshotId并修正imageId，无需重新截图"))
}

fn point(shot: &Shot, x: Option<i32>, y: Option<i32>) -> Result<(i32, i32)> {
    let (x, y) = (x.ok_or("缺少x坐标")?, y.ok_or("缺少y坐标")?);
    let (pw, ph) = shot.pixels;
    if x < 0 || y < 0 || x as u32 >= pw || y as u32 >= ph || pw == 0 || ph == 0
        || shot.source_pixels.0 == 0 || shot.source_pixels.1 == 0 {
        return Err("坐标超出原始截图范围".into());
    }
    let (x, y) = (x as i128, y as i128);
    let s = &shot.surface;
    let r = shot.region.unwrap_or(Region { x:0, y:0, width:shot.source_pixels.0, height:shot.source_pixels.1 });
    // Aim at the image pixel's centre (x+0.5): flooring the corner biases clicks up-left on downscaled shots.
    let px = s.x as i128 + (2 * r.x as i128 * pw as i128 + (2 * x + 1) * r.width as i128)
        * s.width as i128 / (2 * pw as i128 * shot.source_pixels.0 as i128);
    let py = s.y as i128 + (2 * r.y as i128 * ph as i128 + (2 * y + 1) * r.height as i128)
        * s.height as i128 / (2 * ph as i128 * shot.source_pixels.1 as i128);
    Ok((
        i32::try_from(px).map_err(err)?,
        i32::try_from(py).map_err(err)?,
    ))
}
/// act 的坐标空间：图片像素（默认，需一张观察）或屏幕物理像素（UIA 控件矩形，免截图）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Space {
    Image,
    Screen,
}

fn resolve_point(
    shot: Option<&Shot>,
    space: Space,
    x: Option<i32>,
    y: Option<i32>,
) -> Result<(i32, i32)> {
    match space {
        // 屏幕空间允许负坐标（多显示器在左/上）；范围由调用方按当前显示器布局另行校验。
        Space::Screen => Ok((x.ok_or("缺少x坐标")?, y.ok_or("缺少y坐标")?)),
        Space::Image => point(shot.ok_or("坐标动作需要截图")?, x, y),
    }
}

fn action_activity(a: &Action) -> &'static str {
    match a.action.as_str() {
        "click" | "double_click" | "toggle" | "select" => "点击控件",
        "type" => "输入内容",
        "press" => "发送按键",
        "scroll" => "滚动页面",
        "drag" => "拖动控件",
        "dismiss" => "关闭弹层",
        "wait" | "wait_until" => "等待界面",
        "move" => "移动指针",
        _ => "操作桌面",
    }
}

/// Splits a key combination string on `+` while preserving literal `+` as a key token
/// (e.g. `"Ctrl++"` -> `["Ctrl", "+"]`, `"Ctrl+Shift++"` -> `["Ctrl", "Shift", "+"]`, `"+"` -> `["+"]`).
fn split_key_combo(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            if i == start {
                // Leading `+` or `+` right after another `+` is a literal `+` key token.
                parts.push("+");
                i += 1;
                start = i;
                continue;
            }
            parts.push(&raw[start..i]);
            i += 1;
            start = i;
            // Trailing `+` (e.g. "Ctrl++") means the main key is literal `+`.
            if i == bytes.len() {
                parts.push("+");
                break;
            }
            continue;
        }
        i += 1;
    }
    if start < bytes.len() {
        parts.push(&raw[start..]);
    }
    parts
}

#[cfg(windows)]
fn windows_shifted_punctuation_vk(token: &str) -> Option<u32> {
    Some(match token {
        "!" => 0x31, // Shift+1
        "@" => 0x32, // Shift+2
        "#" => 0x33, // Shift+3
        "$" => 0x34, // Shift+4
        "%" => 0x35, // Shift+5
        "^" => 0x36, // Shift+6
        "&" => 0x37, // Shift+7
        "*" => 0x38, // Shift+8
        "(" => 0x39, // Shift+9
        ")" => 0x30, // Shift+0
        "_" => 0xBD, // Shift+VK_OEM_MINUS
        "{" => 0xDB, // Shift+VK_OEM_4
        "}" => 0xDD, // Shift+VK_OEM_6
        "|" => 0xDC, // Shift+VK_OEM_5
        ":" => 0xBA, // Shift+VK_OEM_1
        "\"" => 0xDE, // Shift+VK_OEM_7
        "<" => 0xBC, // Shift+VK_OEM_COMMA
        ">" => 0xBE, // Shift+VK_OEM_PERIOD
        "?" => 0xBF, // Shift+VK_OEM_2
        "~" => 0xC0, // Shift+VK_OEM_3
        _ => return None,
    })
}

fn keys(raw: &str) -> Result<Vec<Key>> {
    let tokens = split_key_combo(raw);
    if tokens.is_empty() {
        return Err("按键不能为空".into());
    }
    let mut result = Vec::with_capacity(tokens.len() + 1);
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut needs_extra_shift = false;
    for s in tokens {
        let low = s.to_ascii_lowercase();
        let key = match low.as_str() {
            "ctrl" | "control" => Key::Control,
            "alt" | "option" => Key::Alt,
            "shift" => Key::Shift,
            "meta" | "super" | "cmd" | "win" => Key::Meta,
            "enter" | "return" => Key::Return,
            "tab" => Key::Tab,
            "escape" | "esc" => Key::Escape,
            "space" => Key::Space,
            "backspace" => Key::Backspace,
            "delete" => Key::Delete,
            "left" | "arrowleft" => Key::LeftArrow,
            "right" | "arrowright" => Key::RightArrow,
            "up" | "arrowup" => Key::UpArrow,
            "down" | "arrowdown" => Key::DownArrow,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "f1" => Key::F1,
            "f2" => Key::F2,
            "f3" => Key::F3,
            "f4" => Key::F4,
            "f5" => Key::F5,
            "f6" => Key::F6,
            "f7" => Key::F7,
            "f8" => Key::F8,
            "f9" => Key::F9,
            "f10" => Key::F10,
            "f11" => Key::F11,
            "f12" => Key::F12,
            // Windows physical OEM, shifted punctuation & special virtual keys (bypasses Enigo 0.6 VkKeyScanExW bug).
            #[cfg(windows)]
            "-" | "minus" => Key::Other(0xBD), // VK_OEM_MINUS
            #[cfg(windows)]
            "=" | "equal" | "+" | "plus" => Key::Other(0xBB), // VK_OEM_PLUS
            #[cfg(windows)]
            "," | "comma" => Key::Other(0xBC), // VK_OEM_COMMA
            #[cfg(windows)]
            "." | "period" => Key::Other(0xBE), // VK_OEM_PERIOD
            #[cfg(windows)]
            "/" | "slash" => Key::Other(0xBF), // VK_OEM_2
            #[cfg(windows)]
            "`" | "backquote" | "grave" => Key::Other(0xC0), // VK_OEM_3
            #[cfg(windows)]
            "[" | "bracketleft" => Key::Other(0xDB), // VK_OEM_4
            #[cfg(windows)]
            "\\" | "backslash" => Key::Other(0xDC), // VK_OEM_5
            #[cfg(windows)]
            "]" | "bracketright" => Key::Other(0xDD), // VK_OEM_6
            #[cfg(windows)]
            "'" | "quote" => Key::Other(0xDE), // VK_OEM_7
            #[cfg(windows)]
            ";" | "semicolon" => Key::Other(0xBA), // VK_OEM_1
            #[cfg(windows)]
            "insert" => Key::Other(0x2D), // VK_INSERT
            #[cfg(windows)]
            "printscreen" | "prtsc" => Key::Other(0x2C), // VK_SNAPSHOT
            #[cfg(windows)]
            "pause" => Key::Other(0x13), // VK_PAUSE
            #[cfg(windows)]
            "capslock" => Key::Other(0x14), // VK_CAPITAL
            #[cfg(windows)]
            "numlock" => Key::Other(0x90), // VK_NUMLOCK
            #[cfg(windows)]
            "menu" | "apps" | "contextmenu" => Key::Other(0x5D), // VK_APPS
            #[cfg(windows)]
            _ if windows_shifted_punctuation_vk(s).is_some() => {
                needs_extra_shift = true;
                Key::Other(windows_shifted_punctuation_vk(s).unwrap())
            }
            #[cfg(windows)]
            _ if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                Key::Other(s.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            // macOS: map ALL printable keys to physical ANSI CGKeyCodes (`Key::Other`) to completely
            // bypass `enigo` Carbon `TISCopyCurrentKeyboardInputSource` SIGTRAP on Tokio blocking threads!
            #[cfg(target_os = "macos")]
            _ => match background::mac_key_code(&low) {
                Some((shift, code)) => {
                    if shift {
                        needs_extra_shift = true;
                    }
                    Key::Other(code as u32)
                }
                None => return Err(format!("不支持的按键：{s}")),
            },
            #[cfg(not(any(windows, target_os = "macos")))]
            "plus" => Key::Unicode('+'),
            #[cfg(not(any(windows, target_os = "macos")))]
            "minus" => Key::Unicode('-'),
            #[cfg(not(any(windows, target_os = "macos")))]
            "equal" => Key::Unicode('='),
            #[cfg(not(target_os = "macos"))]
            _ if s.chars().count() == 1 => Key::Unicode(s.chars().next().unwrap()),
            #[cfg(not(target_os = "macos"))]
            _ => return Err(format!("不支持的按键：{s}")),
        };
        result.push(key);
    }
    if needs_extra_shift && !result.contains(&Key::Shift) {
        // Insert Shift before the final main key so press/release ordering matches physical combos.
        let pos = result.len().saturating_sub(1);
        result.insert(pos, Key::Shift);
    }
    if result.len() > 4 {
        return Err("组合键最多4键".into());
    }
    Ok(result)
}

fn validate(a: &Action, shot: Option<&Shot>) -> Result<()> {
    validate_in(a, shot, Space::Image)
}

fn validate_in(a: &Action, shot: Option<&Shot>, space: Space) -> Result<()> {
    if !matches!(
        a.action.as_str(),
        "click"
            | "double_click"
            | "move"
            | "drag"
            | "type"
            | "press"
            | "scroll"
            | "dismiss"
            | "wait"
            | "wait_until"
            | "toggle"
            | "select"
    ) {
        return Err("未知剑来动作；可用：click/double_click/move/drag/type/press/scroll/dismiss/wait/wait_until/toggle/select，按键用press+key".into());
    }
    if a.button
        .as_deref()
        .is_some_and(|b| !matches!(b, "left" | "right" | "middle"))
        || a.axis
            .as_deref()
            .is_some_and(|v| !matches!(v, "vertical" | "horizontal"))
    {
        return Err("button仅允许left/right/middle；axis仅允许vertical/horizontal".into());
    }
    if a.mode
        .as_deref()
        .is_some_and(|m| !matches!(m, "auto" | "semantic" | "physical"))
    {
        return Err("mode仅允许auto/semantic/physical".into());
    }
    if a.mode.is_some()
        && !matches!(a.action.as_str(), "click" | "type" | "toggle" | "select" | "scroll")
    {
        return Err("mode仅用于click/type/toggle/select/scroll".into());
    }
    if a.glide.is_some()
        && !matches!(
            a.action.as_str(),
            "click" | "double_click" | "move" | "drag" | "type" | "dismiss" | "toggle" | "select"
        )
    {
        return Err("glide仅用于click/double_click/move/drag/type/dismiss/toggle/select".into());
    }
    if (a.clear.is_some() || a.submit.is_some()) && a.action != "type" {
        return Err("clear/submit仅用于type".into());
    }
    if (a.condition.is_some() || a.timeout_ms.is_some() || a.poll_ms.is_some()) && a.action != "wait_until" {
        return Err("condition/timeoutMs/pollMs仅用于wait_until".into());
    }
    if a.ms.unwrap_or(0) > 10000 {
        return Err(format!("ms={}，允许范围为 0–10000", a.ms.unwrap()));
    }
    if a.action == "wait_until" {
        let cond = a.condition.as_deref().ok_or("wait_until 缺少 condition")?;
        if !matches!(cond, "control_appear" | "control_disappear" | "window_title" | "screen_change") {
            return Err(format!("wait_until 无效 condition={cond}；允许 control_appear/control_disappear/window_title/screen_change"));
        }
        if matches!(cond, "control_appear" | "control_disappear" | "window_title")
            && a.text.as_deref().map(str::trim).is_none_or(str::is_empty)
        {
            return Err(format!("wait_until({cond}) 需要非空 text 匹配关键词"));
        }
        if let Some(t) = a.timeout_ms {
            if !(500..=60000).contains(&t) {
                return Err(format!("timeoutMs={t}，允许范围为 500–60000"));
            }
        }
        if let Some(p) = a.poll_ms {
            if !(100..=2000).contains(&p) {
                return Err(format!("pollMs={p}，允许范围为 100–2000"));
            }
        }
        return Ok(());
    }
    if matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    ) {
        resolve_point(shot, space, a.x, a.y)?;
    }
    if matches!(a.action.as_str(), "type" | "dismiss") && (a.x.is_some() || a.y.is_some()) {
        resolve_point(shot, space, a.x, a.y)?;
    }
    if a.action == "drag" {
        resolve_point(shot, space, a.to_x, a.to_y)?;
    }
    if a.action == "press" {
        keys(a.key.as_deref().ok_or("press 缺少key")?)?;
    }
    if a.action == "type" {
        let text = a.text.as_deref().ok_or("type 缺少text")?;
        if text.chars().count() > 10000 || text.contains('\0') {
            return Err("文本过长或含NUL".into());
        }
    }
    if a.action == "scroll" && !(-100..=100).contains(&a.delta.ok_or("scroll 缺少delta")?) {
        return Err("滚动刻度必须在-100至100之间".into());
    }
    Ok(())
}

/// Resolve snapshot-bound `id`/`toId`, `scroll` default target, and `dismiss` outside point into concrete coordinates.
fn resolve_actions(raw: &[Action], snap: &Snapshot, shot: &Shot, bg: bool) -> Result<Vec<Action>> {
    let find_ctrl = |index: usize, field: &str, cid: u32| -> Result<&ControlTarget> {
        let found = snap.controls.iter().find(|c| c.id == cid && c.image_id == shot.image_id)
            .or_else(|| (snap.shots.len() == 1).then(|| snap.controls.iter().find(|c| c.id == cid)).flatten());
        if let Some(ctrl) = found {
            return Ok(ctrl);
        }
        if let Some(other) = snap.controls.iter().find(|c| c.id == cid) {
            return Err(format!(
                "actions[{index}].控件 {field}={cid} 属于 {}，请传 imageId=\"{}\" 或改用当前图坐标",
                other.image_id, other.image_id
            ));
        }
        Err(format!("actions[{index}].控件编号 {field}={cid} 不在最新截图的控件清单中，请核对最新 elements 或直接传 x/y"))
    };
    let mut out = Vec::with_capacity(raw.len());
    for (index, orig) in raw.iter().enumerate() {
        let mut a = orig.clone();
        if let Some(cid) = a.id {
            if !matches!(
                a.action.as_str(),
                "click" | "double_click" | "move" | "drag" | "type" | "scroll" | "toggle" | "select"
            ) {
                return Err(format!("actions[{index}].id 仅用于 click/double_click/move/drag/type/scroll/toggle/select"));
            }
            let ctrl = find_ctrl(index, "id", cid)?;
            a.x = Some(ctrl.x);
            a.y = Some(ctrl.y);
            a.exact_screen = Some((ctrl.screen_x, ctrl.screen_y));
            a.target_pid = ctrl.target_pid;
            a.semantic_target = ctrl.semantic.clone();
        }
        if let Some(tid) = a.to_id {
            if a.action != "drag" {
                return Err(format!("actions[{index}].toId 仅用于 drag"));
            }
            let ctrl = find_ctrl(index, "toId", tid)?;
            a.to_x = Some(ctrl.x);
            a.to_y = Some(ctrl.y);
            a.exact_to_screen = Some((ctrl.screen_x, ctrl.screen_y));
        }
        if a.action == "scroll" && a.x.is_none() && a.y.is_none() {
            let (sx, sy) = snap.primary_scroll.as_ref()
                .filter(|(img, _, _)| img == &shot.image_id)
                .map(|(_, x, y)| (*x, *y))
                .unwrap_or(((shot.pixels.0 / 2) as i32, (shot.pixels.1 / 2) as i32));
            a.x = Some(sx);
            a.y = Some(sy);
        }
        if bg && matches!(a.action.as_str(), "toggle" | "select") {
            a.action = "click".into();
        }
        if a.action == "dismiss" {
            if a.x.is_none() && a.y.is_none() {
                if let Some((_, ox, oy)) = snap.overlay_outside.as_ref().filter(|(img, _, _)| img == &shot.image_id) {
                    a.x = Some(*ox);
                    a.y = Some(*oy);
                }
            }
            if bg {
                if a.x.is_some() && a.y.is_some() {
                    a.action = "click".into();
                } else {
                    a.action = "press".into();
                    a.key = Some("Escape".into());
                }
            }
        }
        out.push(a);
    }
    Ok(out)
}
fn source_point(shot: &Shot, x: f64, y: f64) -> (f64, f64) {
    let r=shot.region.unwrap_or(Region{x:0,y:0,width:shot.source_pixels.0,height:shot.source_pixels.1});
    (r.x as f64+x as f64*r.width as f64/shot.pixels.0 as f64,
     r.y as f64+y as f64*r.height as f64/shot.pixels.1 as f64)
}
fn image_region(shot: &Shot, region: Region) -> Result<Region> {
    region.validate(shot.pixels)?;
    let (x,y)=source_point(shot,region.x as f64,region.y as f64);
    let (right,bottom)=source_point(shot,(region.x+region.width) as f64,(region.y+region.height) as f64);
    let crop=Region{x:x.floor() as u32,y:y.floor() as u32,width:right.ceil() as u32-x.floor() as u32,height:bottom.ceil() as u32-y.floor() as u32};
    crop.validate(shot.source_pixels)?;
    Ok(crop)
}
fn check_overlay(shot: &Shot, action: &Action, current: Option<crate::taskbar_status::Rect>) -> Result<Option<crate::visual_guard::PixelRect>> {
    let current = overlay_on_surface(&shot.surface, current);
    if guarded_pointer(action) {
        let start = action.exact_screen.map(Ok).unwrap_or_else(|| point(shot, action.x, action.y))?;
        let end = if action.action == "drag" {
            action.exact_to_screen.map(Ok).unwrap_or_else(|| point(shot, action.to_x, action.to_y))?
        } else {
            start
        };
        if [shot.overlay, current].into_iter().flatten().any(|r|
            [start, end].iter().any(|&(x,y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)) {
            return Err("工具不能点击或拖动任务栏状态提示，请选择提示区域之外的目标".into());
        }
    }
    Ok((shot.overlay == current).then(|| overlay_region(&shot.surface, shot.source_pixels, current)).flatten())
}

// Scroll is excluded: it never lands on the taskbar status strip in a harmful way and is reversible.
fn guarded_pointer(action: &Action) -> bool {
    matches!(action.action.as_str(), "click" | "double_click" | "drag" | "toggle" | "select")
        || (matches!(action.action.as_str(), "type" | "dismiss") && action.x.is_some() && action.y.is_some())
}
fn pointer_matches(expected:(i32,i32),actual:(i32,i32)) -> bool {
    // Allow native rounding (e.g. a late SendInput normalization), not a wrong monitor or DPI mapping.
    (expected.0 as i64-actual.0 as i64).abs()<=2 && (expected.1 as i64-actual.1 as i64).abs()<=2
}
fn check_target(snap: &Snapshot, shot: &Shot, a: &Action) -> Result<()> {
    if snap.taken.elapsed() > Duration::from_secs(180) {
        return Err("截图已过期".into());
    }
    if (a.action == "type" && a.x.is_none()) || a.action == "press" || (a.action == "dismiss" && a.x.is_none()) {
        regain(snap.foreground)?;
    }
    let bg = background::active();
    let overlay = overlay_on_surface(&shot.surface, overlay_bounds(shot.desktop_capture));
    check_overlay(shot, a, overlay)?;
    #[cfg(windows)]
    if !bg {
        if guarded_pointer(a) {
            let (sx, sy) = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?;
            privilege::check_point_target(sx, sy, a.target_pid)?;
        } else if let Some((fg_hwnd, _)) = snap.foreground {
            privilege::check_window_writable(fg_hwnd)?;
        } else {
            privilege::check_session_ready()?;
        }
    }
    if let Some(wgc_wid) = shot.wgc_window {
        // #46 B1: Validate WGC-cropped window geometry directly against Win32 window state instead of `Monitor::all()`.
        #[cfg(windows)]
        {
            let Some(info) = privilege::window_info(wgc_wid) else {
                wgc::evict_window(wgc_wid);
                return Err("目标窗口已关闭，请重新截图".into());
            };
            if info.minimized
                || (info.rect.0, info.rect.1, info.rect.2, info.rect.3)
                    != (shot.surface.x, shot.surface.y, shot.surface.width, shot.surface.height)
            {
                wgc::evict_window(wgc_wid);
                return Err("目标窗口已最小化、移动或尺寸改变，请重新截图".into());
            }
        }
        #[cfg(not(windows))]
        {
            let _ = wgc_wid;
        }
    } else if let Some(id) = snap.window {
        if !bg { return Err("旧窗口快照不再用于桌面输入，请重新截屏".into()); }
        let w = window(id)?;
        if w.is_minimized().map_err(err)? || window_surface(&w)? != shot.surface {
            return Err("后台窗口已最小化、移动或尺寸改变，请重新截图".into());
        }
    } else if bg {
        let seat = background::seat_surface()?;
        if snap.shots.iter().any(|s| s.surface != seat) {
            return Err("座席已重启或尺寸改变，请重新截图".into());
        }
    } else {
        let monitors = Monitor::all().map_err(err)?;
        let current = monitors
            .iter()
            .map(monitor_surface)
            .collect::<Result<Vec<_>>>()?;
        if snap.shots.iter().any(|s| s.wgc_window.is_none() && !current.contains(&s.surface)) {
            return Err("显示器布局已改变，请重新截图".into());
        }
    }
    if overlay != overlay_on_surface(&shot.surface, overlay_bounds(shot.desktop_capture)) { return Err("落点校验期间任务栏状态条范围改变，请重新截图".into()); }
    Ok(())
}

fn action_delay(actions: &[Action], index: usize) -> Duration {
    let redundant = matches!(actions[index].action.as_str(), "wait" | "wait_until" | "move")
        || actions.get(index + 1).is_some_and(|a| matches!(a.action.as_str(), "wait" | "wait_until"));
    let reacts = index + 1 == actions.len()
        || matches!(actions[index].action.as_str(), "click" | "double_click" | "type" | "scroll" | "dismiss" | "toggle" | "select");
    Duration::from_millis(if redundant { 0 } else if reacts { 150 } else { 50 })
}

/// #49 P0-1 fix: NEVER zero out the trailing reaction pause before post-action settle sampling.
/// Interactive steps always keep at least 130ms reaction time so Sample 1 never fires at `t ≈ 0ms`
/// before the target desktop app has begun repainting.
fn action_delay_for_batch(actions: &[Action], index: usize, will_settle_after: bool) -> Duration {
    if will_settle_after && index + 1 == actions.len() {
        if matches!(actions[index].action.as_str(), "wait" | "wait_until" | "move") {
            return Duration::ZERO;
        }
        return Duration::from_millis(130);
    }
    action_delay(actions, index)
}

// 只概括已完成的输入；notes 是调用方的意图，不是业务成功证明。
fn executed_notice(actions: &[Action], completed: usize, notes: Option<&str>) -> Option<String> {
    let done: Vec<String> = actions.iter().take(completed).filter_map(|a| Some(match a.action.as_str() {
        "click" | "double_click" | "move" | "toggle" | "select" => format!("{}({},{})", a.action, a.x?, a.y?),
        "drag" => format!("drag({},{}→{},{})", a.x?, a.y?, a.to_x?, a.to_y?),
        "type" => format!("type({}字符)", a.text.as_deref()?.chars().count()),
        "press" => format!("press({})", a.key.as_deref()?),
        "scroll" => format!("scroll({},{})", a.axis.as_deref().unwrap_or("vertical"), a.delta?),
        "dismiss" => match (a.x, a.y) {
            (Some(x), Some(y)) => format!("dismiss({x},{y})"),
            _ => "dismiss(Escape)".into(),
        },
        "wait_until" => format!("wait_until({})", a.condition.as_deref().unwrap_or("?")),
        _ => return None,
    })).collect();
    if done.is_empty() { return None; }
    let mut notice = format!("本批已执行：{}。", done.join("、"));
    if let Some(intent) = notes.map(str::trim).filter(|n| !n.is_empty()) {
        notice.push_str(&format!("你为这次操作写的意图：{intent}"));
    }
    Some(notice)
}

fn scroll_frame_index(actions: &[Action], index: usize, feedback: Option<&str>) -> Option<usize> {
    if feedback == Some("none") || actions.get(index + 1).is_some_and(|a| a.action == "wait")
        || !actions[index + 1..].iter().any(|a| a.action != "wait") { return None; }
    // Honour explicit waits before the intermediate frame, but label it with the originating scroll.
    actions[..=index].iter().rposition(|a| a.action != "wait").filter(|&i| actions[i].action == "scroll")
}
/// Desktop pixel -> SendInput VIRTUALDESK normalized value; ceil so floor(n*size/65536) lands on the pixel.
#[cfg_attr(not(windows), allow(dead_code))]
fn virtual_desk_coordinate(p: i32, origin: i32, size: i32) -> i32 {
    if size <= 0 { return 0; }
    ((p as i64 - origin as i64) * 65536 + size as i64 - 1).div_euclid(size as i64).clamp(0, 65535) as i32
}
/// `input_event`: glide/drag path points must be real input (hover, drag thresholds, hooks, raw input).
fn move_pointer(_enigo: &mut Enigo, x: i32, y: i32, input_event: bool) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
        if input_event {
            // Enigo 0.6 normalizes to the primary display only (no VIRTUALDESK), which misses other monitors.
            let mut input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            input.Anonymous.mi = MOUSEINPUT {
                dx: virtual_desk_coordinate(x, GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN)),
                dy: virtual_desk_coordinate(y, GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)),
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ..Default::default()
            };
            if SendInput(1, &input, size_of::<INPUT>() as i32) != 1 {
                return Err(err(std::io::Error::last_os_error()));
            }
        }
        // Exact landing in desktop coordinates (incl. negative monitors), immune to normalization rounding.
        if SetCursorPos(x, y) == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        // Mixed-DPI multi-monitor transitions can misplace the cursor by monitor scale on the first call; nudge once.
        let mut landed = windows_sys::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut landed) != 0 && ((landed.x - x).abs() > 1 || (landed.y - y).abs() > 1) {
            let _ = SetCursorPos(x, y);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    _enigo.move_mouse(x, y, enigo::Coordinate::Abs).map_err(err)
}
/// Wave B3 mixed-DPI endpoint landing: positions cursor synchronously via `SetCursorPos`
/// (with mixed-DPI nudge) and emits a zero-delta relative `MOUSEEVENTF_MOVE` hover pulse so
/// async `ABSOLUTE | VIRTUALDESK` quantization can NEVER overwrite the settled endpoint.
fn finalize_pointer_landing(_enigo: &mut Enigo, x: i32, y: i32) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
        if SetCursorPos(x, y) == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        let mut landed = windows_sys::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut landed) != 0 && ((landed.x - x).abs() > 1 || (landed.y - y).abs() > 1) {
            let _ = SetCursorPos(x, y);
        }
        let mut hover = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
        hover.Anonymous.mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            dwFlags: MOUSEEVENTF_MOVE,
            ..Default::default()
        };
        let _ = SendInput(1, &hover, size_of::<INPUT>() as i32);
        Ok(())
    }
    #[cfg(not(windows))]
    _enigo.move_mouse(x, y, enigo::Coordinate::Abs).map_err(err)
}

fn click_button(enigo: &mut Enigo, button: Button) -> Result<()> {
    // Keep the native down/up pair together on the successful fast path.
    // A failed reply can still mean partial input: release, but never replay.
    if let Err(error) = enigo.button(button, Direction::Click) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    Ok(())
}
/// Human-like Fitts's Law pointer duration (55..=210ms); intermediate batch steps use a crisp
/// adaptive short glide (30..=50ms) so the Obsidian Cyber-Blade motion stays visible without stalling batches.
fn glide_ms(from: (i32, i32), to: (i32, i32)) -> f64 {
    let d = ((to.0 - from.0) as f64).hypot((to.1 - from.1) as f64);
    if d < 1.0 {
        return 55.0;
    }
    (60.0 + 30.0 * (1.0 + d / 28.0).log2()).clamp(55.0, 210.0)
}

fn glide_ms_adaptive(from: (i32, i32), to: (i32, i32), short_batch_step: bool) -> f64 {
    if short_batch_step {
        let d = ((to.0 - from.0) as f64).hypot((to.1 - from.1) as f64);
        (30.0 + 4.0 * (1.0 + d / 60.0).log2()).clamp(30.0, 50.0)
    } else {
        glide_ms(from, to)
    }
}
/// Flash-Hogan asymmetric minimum-jerk + asymmetric cubic Bezier curve.
fn glide_at(from: (i32, i32), to: (i32, i32), bend: f64, t: f64) -> (i32, i32) {
    let u = t.clamp(0.0, 1.0);
    if u <= 0.0 { return from; }
    if u >= 1.0 { return to; }
    let (fx, fy, dx, dy) = (from.0 as f64, from.1 as f64, (to.0 - from.0) as f64, (to.1 - from.1) as f64);
    // Asymmetric Flash-Hogan minimum-jerk: brisk launch, smooth precision landing.
    let w = u.powf(0.86);
    let s = w * w * w * (10.0 - 15.0 * w + 6.0 * w * w);
    let r = 1.0 - s;
    // Asymmetric cubic Bezier control points (peak arc early, straighten gently near target).
    let (c1x, c1y) = (fx + dx * 0.30 - dy * bend * 1.12, fy + dy * 0.30 + dx * bend * 1.12);
    let (c2x, c2y) = (fx + dx * 0.74 - dy * bend * 0.42, fy + dy * 0.74 + dx * bend * 0.42);
    let x = r * r * r * fx + 3.0 * r * r * s * c1x + 3.0 * r * s * s * c2x + s * s * s * to.0 as f64;
    let y = r * r * r * fy + 3.0 * r * r * s * c1y + 3.0 * r * s * s * c2y + s * s * s * to.1 as f64;
    (x.round() as i32, y.round() as i32)
}
#[cfg(windows)]
fn bring_to_front(id: u32) -> Result<()> {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
        IsHungAppWindow, IsIconic, SetForegroundWindow, ShowWindowAsync, ASFW_ANY, SW_RESTORE,
    };
    check_user_intervened()?;
    let hwnd = id as usize as windows_sys::Win32::Foundation::HWND;
    if privilege::is_window_hung(id) {
        return Err("目标窗口当前无响应（挂起），已停止激活以免卡死；请先在桌面恢复或重启该应用".into());
    }
    if privilege::is_window_cloaked(id) {
        return Err("目标窗口位于其它虚拟桌面或已挂起（DWMWA_CLOAKED），无法直接激活；请先切回对应桌面".into());
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) == 0 {
            let fg_hwnd = GetForegroundWindow();
            let fg_hung = !fg_hwnd.is_null() && IsHungAppWindow(fg_hwnd) != 0;
            let fg = if !fg_hwnd.is_null() && !fg_hung {
                GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
            } else {
                0
            };
            let me = GetCurrentThreadId();
            if fg != 0 && fg != me && AttachThreadInput(me, fg, 1) != 0 {
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
                AttachThreadInput(me, fg, 0);
            } else {
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
            }
        }
    }
    Ok(())
}
/// Keyboard focus is a safety check, never permission to activate a window behind the screenshot.
pub(super) fn regain(expected: Option<(u32, u32)>) -> Result<()> {
    if foreground()? == expected { return Ok(()); }
    Err("输入焦点已改变，已停止按键/文字输入；请根据新截图继续，不自动切回窗口".into())
}
fn glide(enigo: &mut Enigo, from: (i32, i32), to: (i32, i32), short_batch_step: bool) -> Result<()> {
    use rand_core::{OsRng, RngCore};
    check_user_intervened()?;
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let dist = dx.hypot(dy);
    if dist < 2.0 {
        return finalize_pointer_landing(enigo, to.0, to.1);
    }
    let rand01 = || OsRng.next_u32() as f64 / u32::MAX as f64;
    let sign = if rand01() < 0.5 { -1.0 } else { 1.0 };
    let scale = (dist / 120.0).clamp(0.35, 1.0);
    let bend = sign * (0.035 + rand01() * 0.075) * scale;
    let total_ms = glide_ms_adaptive(from, to, short_batch_step);
    let started = Instant::now();
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        // Wave A2: 8ms physical human input graceful yield!
        check_user_intervened()?;
        let t = (started.elapsed().as_secs_f64() * 1000.0 / total_ms).min(1.0);
        if t >= 1.0 { break; }
        let (x, y) = glide_at(from, to, bend, t);
        move_pointer(enigo, x, y, true)?;
        std::thread::sleep(Duration::from_millis(8));
    }
    check_user_intervened()?;
    // Wave B3: synchronous mixed-DPI endpoint landing + zero-delta hover pulse.
    finalize_pointer_landing(enigo, to.0, to.1)?;
    if dist > 40.0 && !short_batch_step {
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

fn send_keys(enigo: &mut Enigo, raw: &str) -> Result<()> {
    #[cfg(windows)]
    let _ime_guard = {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        for attempt in 0..8 {
            let held = [0x11, 0x10, 0x12, 0x5B, 0x5C]
                .iter()
                .any(|key| unsafe { GetAsyncKeyState(*key) } < 0);
            if !held {
                break;
            }
            if is_cancelled() {
                return Err(CANCELLED.into());
            }
            if attempt == 7 {
                return Err("Ctrl/Shift/Alt/Win仍被按下，请松开后再发送按键".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Wave B3: Temporarily switch Chinese IME to English alphanumeric mode so shortcuts/hotkeys
        // are never swallowed or converted into IME composition candidates.
        privilege::ImeEnglishGuard::acquire()
    };
    let ks = keys(raw)?;
    let pressed = ks.iter().try_for_each(|k| enigo.key(*k, Direction::Press).map_err(err));
    let mut release_error = None;
    for k in ks.iter().rev() {
        if let Err(e) = enigo.key(*k, Direction::Release) {
            release_error = Some(err(e));
        }
    }
    pressed?;
    if let Some(e) = release_error {
        return Err(e);
    }
    Ok(())
}

#[cfg(windows)]
fn wait_for_focus_ready(max_wait: Duration, expected_hwnd: Option<u32>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    let deadline = Instant::now() + max_wait;
    loop {
        if is_cancelled() {
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        let fg_matches = expected_hwnd.is_none_or(|exp| {
            let fg_u32 = fg as usize as u32;
            fg_u32 == exp || {
                let mut pid = 0u32;
                let mut exp_pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(fg, &mut pid);
                    GetWindowThreadProcessId(exp as usize as _, &mut exp_pid);
                }
                pid != 0 && pid == exp_pid
            }
        });
        let thread = unsafe { GetWindowThreadProcessId(fg, std::ptr::null_mut()) };
        let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if fg_matches && thread != 0 && unsafe { GetGUIThreadInfo(thread, &mut info) } != 0 && !info.hwndFocus.is_null() {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wave B1: attempts UIA Semantic Direct Action for standard Windows controls before falling back
/// to physical mouse/keyboard input. Returns:
/// - `Ok(Some(method))`: action applied & verified via UIA pattern (0 mouse movement, 0 clipboard touch)
/// - `Ok(None)`: not applicable or fell back cleanly under `mode="auto"`
/// - `Err(msg)`: explicit failure under `mode="semantic"`
#[cfg(windows)]
fn try_semantic_action(a: &Action) -> Result<Option<(&'static str, String)>> {
    let mode = a.mode.as_deref().unwrap_or("auto");
    if mode == "physical" || background::active() {
        return Ok(None);
    }
    let Some(meta) = a.semantic_target.as_ref() else {
        if mode == "semantic" {
            return Err("mode=semantic 需要绑定带 UIA 节点的控件编号 id".into());
        }
        return Ok(None);
    };
    let Some((sx, sy)) = a.exact_screen else {
        return Ok(None);
    };
    let op = match a.action.as_str() {
        "click" if a.button.as_deref().unwrap_or("left") == "left" => uia::SemanticOp::Click,
        "toggle" => uia::SemanticOp::Toggle,
        "select" => uia::SemanticOp::Select,
        "type" if a.submit != Some(true) => uia::SemanticOp::SetValue {
            text: a.text.clone().unwrap_or_default(),
            clear: a.clear == Some(true),
        },
        "scroll" => uia::SemanticOp::Scroll {
            delta: a.delta.unwrap_or(0),
            horizontal: a.axis.as_deref() == Some("horizontal"),
        },
        _ => {
            if mode == "semantic" {
                return Err(format!("动作 {}（或带 submit/right-click）不支持纯语义直调，请改用 mode=auto 或 physical", a.action));
            }
            return Ok(None);
        }
    };
    let target = uia::SemanticTarget {
        hwnd: meta.hwnd,
        runtime_id: meta.runtime_id.clone(),
        name: meta.name.clone(),
        automation_id: meta.automation_id.clone(),
        screen_pt: (sx, sy),
        patterns: meta.patterns,
    };
    match uia::perform_semantic_action(target, op) {
        uia::SemanticOutcome::Applied { method, detail } => Ok(Some((method, detail))),
        uia::SemanticOutcome::Fallback(reason) => {
            if mode == "semantic" {
                Err(format!("UIA 语义直调未生效（mode=semantic 不回退物理输入）：{reason}"))
            } else {
                Ok(None)
            }
        }
    }
}

/// Wave A3: Cancellable conditional wait (`wait_until`) up to 60s for window title,
/// control appear/disappear, or screen pixel change.
fn execute_wait_until(
    a: &Action,
    baseline_shot: Option<&Shot>,
    baseline_raw: Option<&Arc<xcap::image::RgbaImage>>,
    target_hwnd: Option<u32>,
) -> Result<Value> {
    let cond = a.condition.as_deref().ok_or("wait_until 缺少 condition")?;
    let needle = a.text.as_deref().unwrap_or("").trim().to_lowercase();
    let timeout = Duration::from_millis(a.timeout_ms.unwrap_or(15000).clamp(500, 60000));
    let poll = Duration::from_millis(a.poll_ms.unwrap_or(250).clamp(100, 2000));
    let started = Instant::now();
    let deadline = started + timeout;

    // Capture a fresh baseline for `screen_change` if caller did not pass a raw monitor baseline.
    let mut screen_base: Option<(Monitor, Arc<xcap::image::RgbaImage>)> = None;
    if cond == "screen_change" {
        let wanted_mon = baseline_shot.and_then(|s| s.host_monitor_id.or(Some(s.surface.id)));
        if let Ok(monitors) = Monitor::all() {
            let mon = wanted_mon
                .and_then(|id| monitors.iter().find(|m| m.id().ok() == Some(id)).cloned())
                .or_else(|| monitors.into_iter().next());
            if let Some(m) = mon {
                let base = match baseline_raw {
                    Some(raw) => Arc::clone(raw),
                    None => capture_monitor_meta(&m)?.image,
                };
                screen_base = Some((m, base));
            }
        }
    }

    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        check_user_intervened()?;
        let matched = match cond {
            "window_title" => {
                let fg_match = foreground()
                    .ok()
                    .flatten()
                    .and_then(|(h, _)| window_label(h))
                    .is_some_and(|(app, title)| {
                        title.to_lowercase().contains(&needle) || app.to_lowercase().contains(&needle)
                    });
                fg_match
                    || Window::all().ok().is_some_and(|all| {
                        all.into_iter().any(|w| {
                            w.is_minimized().ok() == Some(false)
                                && (w.title().ok().is_some_and(|t| t.to_lowercase().contains(&needle))
                                    || w.app_name().ok().is_some_and(|a| a.to_lowercase().contains(&needle)))
                        })
                    })
            }
            "control_appear" | "control_disappear" => {
                #[cfg(windows)]
                let has_ctrl = {
                    uia::invalidate_cache();
                    let hwnd = target_hwnd.or_else(|| foreground().ok().flatten().map(|(h, _)| h));
                    hwnd.and_then(|h| uia::start_fast(h, 80, Some(&needle)).ok())
                        .and_then(|p| p.wait().ok())
                        .is_some_and(|rep| !rep.items.is_empty())
                };
                #[cfg(target_os = "macos")]
                let has_ctrl = {
                    let pid = foreground().ok().flatten().map(|(_, p)| p);
                    pid.and_then(|p| background::mac_collect_ax(p, 6, 80, Some(&needle)).ok())
                        .is_some_and(|items| !items.is_empty())
                };
                #[cfg(not(any(windows, target_os = "macos")))]
                let has_ctrl = false;
                if cond == "control_appear" { has_ctrl } else { !has_ctrl }
            }
            "screen_change" => {
                if let Some((ref mon, ref base)) = screen_base {
                    capture_monitor_meta(mon).ok().is_some_and(|cur| {
                        !Arc::ptr_eq(base, &cur.image)
                            && changed_tiles(base, &cur.image, None)
                                .is_some_and(|tiles| tiles.into_iter().filter(|&c| c).count() > SETTLE_NOISE_TILES)
                    })
                } else {
                    false
                }
            }
            _ => false,
        };
        if matched {
            return Ok(json!({
                "matched": true,
                "condition": cond,
                "elapsedMs": started.elapsed().as_millis(),
            }));
        }
        if Instant::now() >= deadline {
            return Err(format!("wait_until({cond}) 在 {}ms 内未满足条件", timeout.as_millis()));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        sleep_cancellable(poll.min(rem))?;
    }
}

fn input(
    enigo: &mut Enigo,
    shot: &Shot,
    a: &Action,
    snap: &mut Snapshot,
    short_glide: bool,
    #[cfg(windows)] batch: &mut text_input::BatchClipboard,
) -> Result<(Option<(u32, u32)>, Option<(&'static str, String)>)> {
    if a.action == "wait_until" {
        let fg_hwnd = snap.foreground.map(|(h, _)| h);
        let base_raw = snap
            .raw_resize_cache
            .iter()
            .find(|c| c.stream == shot.image_id)
            .map(|c| &c.raw);
        let _ = execute_wait_until(a, Some(shot), base_raw, fg_hwnd)?;
        return Ok((None, None));
    }
    check_user_intervened()?;
    // Wave B1: Try fast UIA Semantic Direct Action first when `mode` is `"auto"` (default) or `"semantic"`.
    #[cfg(windows)]
    if let Some((method, detail)) = try_semantic_action(a)? {
        return Ok((None, Some((method, detail))));
    }

    let mut expected_foreground = snap.foreground;
    let _activity = crate::taskbar_status::activity(action_activity(a));
    let button = match a.button.as_deref() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    };
    let has_pointer = matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    ) || (matches!(a.action.as_str(), "type" | "dismiss") && a.x.is_some() && a.y.is_some());
    #[cfg_attr(not(windows), allow(unused_variables, unused_assignments))]
    let mut pointer_target_screen: Option<(i32, i32)> = None;
    let mut clicked_window: Option<(u32, u32)> = None;
    if has_pointer {
        let (x, y) = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?;
        pointer_target_screen = Some((x, y));
        #[cfg(windows)]
        if matches!(a.action.as_str(), "click" | "double_click" | "toggle" | "select") {
            clicked_window = privilege::top_window_at_point(x, y);
        }
        if a.glide.unwrap_or(a.action != "scroll") {
            glide(enigo, enigo.location().map_err(err)?, (x, y), short_glide)?;
        } else {
            finalize_pointer_landing(enigo, x, y)?;
        }
        let actual = enigo.location().map_err(err)?;
        if !pointer_matches((x, y), actual) {
            return Err(format!("系统鼠标落点与请求不符（请求{x},{y}，实际{},{}），未按下按钮；请根据新图继续", actual.0, actual.1));
        }
    }
    if guarded_pointer(a) { check_target(snap, shot, a)?; }
    if (a.action == "type" && a.x.is_none()) || a.action == "press" || (a.action == "dismiss" && a.x.is_none()) {
        regain(expected_foreground)?;
    }
    if !matches!(a.action.as_str(), "wait" | "wait_until") {
        check_overlay(shot, a, overlay_bounds(shot.desktop_capture))?;
    }
    match a.action.as_str() {
        "click" | "toggle" | "select" => click_button(enigo, button)?,
        "double_click" => {
            click_button(enigo, button)?;
            sleep_cancellable(Duration::from_millis(70))?;
            check_target(snap, shot, a)?;
            click_button(enigo, button)?;
        }
        "drag" => {
            let (x, y) = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?;
            let (tx, ty) = a.exact_to_screen.map(Ok).unwrap_or_else(|| point(shot, a.to_x, a.to_y))?;
            if let Err(error) = enigo.button(button, Direction::Press) {
                let _ = enigo.button(button, Direction::Release);
                return Err(err(error));
            }
            let _ = sleep_cancellable(Duration::from_millis(25));
            let moved = if a.glide.unwrap_or(true) {
                glide(enigo, (x, y), (tx, ty), false)
            } else {
                (1..=14).try_for_each(|i| {
                    if is_cancelled() { return Err(CANCELLED.into()); }
                    check_user_intervened()?;
                    let u = i as f64 / 14.0;
                    let s = u * u * (3.0 - 2.0 * u);
                    move_pointer(
                        enigo,
                        (x as f64 + (tx - x) as f64 * s).round() as i32,
                        (y as f64 + (ty - y) as f64 * s).round() as i32,
                        true,
                    )?;
                    std::thread::sleep(Duration::from_millis(12));
                    Ok::<_, String>(())
                })
            };
            let _ = sleep_cancellable(Duration::from_millis(20));
            let released = enigo.button(button, Direction::Release).map_err(err);
            moved?;
            released?;
        }
        "type" => {
            #[cfg(windows)]
            batch.wait_grace()?;
            if a.x.is_some() && a.y.is_some() {
                #[cfg(windows)]
                let clicked_hwnd = pointer_target_screen
                    .and_then(|(sx, sy)| privilege::top_window_at_point(sx, sy).map(|(h, _)| h));
                click_button(enigo, Button::Left)?;
                sleep_cancellable(Duration::from_millis(35))?;
                #[cfg(windows)]
                wait_for_focus_ready(Duration::from_millis(75), clicked_hwnd);
                expected_foreground = foreground()?;
                snap.foreground = expected_foreground;
            }
            if a.clear == Some(true) {
                let select_all = if cfg!(target_os = "macos") { "Meta+A" } else { "Ctrl+A" };
                send_keys(enigo, select_all)?;
                sleep_cancellable(Duration::from_millis(18))?;
                send_keys(enigo, "Backspace")?;
                sleep_cancellable(Duration::from_millis(18))?;
            }
            #[cfg(windows)]
            batch.paste(enigo, a.text.as_deref().unwrap(), expected_foreground)?;
            #[cfg(target_os = "macos")]
            background::mac_paste_text(enigo, a.text.as_deref().unwrap())?;
            #[cfg(not(any(windows, target_os = "macos")))]
            enigo.text(a.text.as_deref().unwrap()).map_err(err)?;
            if a.submit == Some(true) {
                #[cfg(windows)]
                batch.wait_grace()?;
                sleep_cancellable(Duration::from_millis(25))?;
                send_keys(enigo, "Enter")?;
            }
        }
        "press" => send_keys(enigo, a.key.as_deref().unwrap())?,
        "dismiss" => {
            if a.x.is_some() && a.y.is_some() {
                click_button(enigo, Button::Left)?;
            } else {
                send_keys(enigo, "Escape")?;
            }
        }
        "scroll" => {
            let axis = if a.axis.as_deref() == Some("horizontal") { Axis::Horizontal } else { Axis::Vertical };
            let delta = a.delta.unwrap();
            for i in 0..delta.unsigned_abs() {
                if is_cancelled() { return Err(CANCELLED.into()); }
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(8));
                }
                enigo.scroll(delta.signum(), axis).map_err(err)?;
            }
        }
        "wait" => sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250)))?,
        "move" => (),
        _ => unreachable!(),
    }
    Ok((clicked_window, None))
}

/// 屏幕物理像素输入的纯前置校验：不碰桌面，便于单测。
/// 这种模式没有观察基准，所以只做指针动作；键盘焦点校验必须先有一张观察。
fn screen_precheck(request: &Request, actions: &[Action]) -> Result<()> {
    if request.background == Some(true) {
        return Err("屏幕坐标只支持普通桌面：后台输入要用快照绑定窗口".into());
    }
    if request.image_id.is_some() {
        return Err("屏幕坐标不使用 imageId；改用图片坐标或去掉它".into());
    }
    if request.snapshot_id.is_some() {
        return Err("屏幕坐标不使用 snapshotId；本模式不需要观察".into());
    }
    for (index, a) in actions.iter().enumerate() {
        if a.id.is_some() {
            return Err(format!("actions[{index}].屏幕坐标不支持控件 id；先用 jianlai_view 截图再用图片坐标或直接传 screen x/y"));
        }
        if matches!(a.action.as_str(), "type" | "press" | "dismiss") {
            return Err(format!(
                "actions[{index}].屏幕坐标只做指针动作；type/press/dismiss 需要一张观察，先 jianlai_view 再用图片坐标"
            ));
        }
        validate_in(a, None, Space::Screen).map_err(|e| format!("actions[{index}].{e}"))?;
    }
    Ok(())
}

fn finalize_status_and_error(
    failure: Option<String>,
    attempted: bool,
) -> (&'static str, Option<String>) {
    match failure {
        None => ("executed", None),
        Some(err_msg) => {
            if let Some(stripped) = err_msg.strip_prefix(USER_INTERVENED_PREFIX) {
                ("user_intervened", Some(stripped.to_string()))
            } else if attempted {
                ("needs_review", Some(err_msg))
            } else {
                ("not_executed", Some(err_msg))
            }
        }
    }
}

/// 屏幕坐标的单步执行：与 input() 的指针分支同一套真实输入与落点读回校验，只是没有图片基准。
fn screen_input(enigo: &mut Enigo, a: &Action, short_glide: bool) -> Result<()> {
    if a.action == "wait_until" {
        let _ = execute_wait_until(a, None, None, None)?;
        return Ok(());
    }
    check_user_intervened()?;
    let _activity = crate::taskbar_status::activity(action_activity(a));
    let button = match a.button.as_deref() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    };
    let pointer = matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    );
    let mut at = (0, 0);
    if pointer {
        let (x, y) = resolve_point(None, Space::Screen, a.x, a.y)?;
        at = (x, y);
        #[cfg(windows)]
        if guarded_pointer(a) {
            privilege::check_point_target(x, y, None)?;
        }
        if a.glide.unwrap_or(a.action != "scroll") {
            glide(enigo, enigo.location().map_err(err)?, (x, y), short_glide)?;
        } else {
            finalize_pointer_landing(enigo, x, y)?;
        }
        let actual = enigo.location().map_err(err)?;
        if !pointer_matches((x, y), actual) {
            return Err(format!(
                "系统鼠标落点与请求不符（请求{x},{y}，实际{},{}），未按下按钮；请重新读取控件矩形",
                actual.0, actual.1
            ));
        }
    }
    match a.action.as_str() {
        "click" | "toggle" | "select" => click_button(enigo, button)?,
        "double_click" => {
            click_button(enigo, button)?;
            sleep_cancellable(Duration::from_millis(70))?;
            click_button(enigo, button)?;
        }
        "drag" => {
            let (x, y) = at;
            let (tx, ty) = resolve_point(None, Space::Screen, a.to_x, a.to_y)?;
            if let Err(error) = enigo.button(button, Direction::Press) {
                let _ = enigo.button(button, Direction::Release);
                return Err(err(error));
            }
            let _ = sleep_cancellable(Duration::from_millis(25));
            let moved = if a.glide.unwrap_or(true) {
                glide(enigo, (x, y), (tx, ty), false)
            } else {
                (1..=14).try_for_each(|i| {
                    if is_cancelled() { return Err(CANCELLED.into()); }
                    check_user_intervened()?;
                    let u = i as f64 / 14.0;
                    let s = u * u * (3.0 - 2.0 * u);
                    move_pointer(
                        enigo,
                        (x as f64 + (tx - x) as f64 * s).round() as i32,
                        (y as f64 + (ty - y) as f64 * s).round() as i32,
                        true,
                    )?;
                    std::thread::sleep(Duration::from_millis(12));
                    Ok::<_, String>(())
                })
            };
            let _ = sleep_cancellable(Duration::from_millis(20));
            let released = enigo.button(button, Direction::Release).map_err(err);
            moved?;
            released?;
        }
        "scroll" => {
            let axis = if a.axis.as_deref() == Some("horizontal") { Axis::Horizontal } else { Axis::Vertical };
            let delta = a.delta.unwrap_or(0);
            for i in 0..delta.unsigned_abs() {
                if is_cancelled() { return Err(CANCELLED.into()); }
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(8));
                }
                enigo.scroll(delta.signum(), axis).map_err(err)?;
            }
        }
        "wait" => sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250)))?,
        _ => (),
    }
    Ok(())
}

/// act 的屏幕坐标模式：不需要快照，直接按屏幕物理像素输入（UIA 控件矩形就是这个坐标系）。
fn act_on_screen(request: &Request, actions: &[Action]) -> Result<Value> {
    screen_precheck(request, actions)?;
    let monitors = Monitor::all().map_err(err)?;
    let surfaces = monitors.iter().map(monitor_surface).collect::<Result<Vec<_>>>()?;
    let inside = |(x, y): (i32, i32)| {
        surfaces.iter().any(|s| {
            x >= s.x
                && y >= s.y
                && x < s.x.saturating_add(s.width as i32)
                && y < s.y.saturating_add(s.height as i32)
        })
    };
    for (index, a) in actions.iter().enumerate() {
        let targets = if a.action == "drag" { vec![(a.x, a.y), (a.to_x, a.to_y)] } else { vec![(a.x, a.y)] };
        for (x, y) in targets {
            if x.is_none() && y.is_none() {
                continue;
            }
            let at = resolve_point(None, Space::Screen, x, y).map_err(|e| format!("actions[{index}].{e}"))?;
            if !inside(at) {
                return Err(format!("actions[{index}].({},{}) 不在任何显示器内", at.0, at.1));
            }
        }
    }
    let _lease = lease_input_cancellable("jianlai", Duration::from_secs(5), None)?;
    let mut enigo = Enigo::new(&Settings::default()).map_err(err)?;
    let mut completed = 0;
    let mut failure = None;
    let mut attempted = false;
    #[cfg(windows)]
    let batch_started = crate::threads::now_ms();
    for (index, a) in actions.iter().enumerate() {
        if is_cancelled() {
            failure = Some(CANCELLED.to_string());
            break;
        }
        #[cfg(windows)]
        if crate::agent_glow::escaped_since(batch_started) {
            failure = Some(ESCAPED.to_string());
            break;
        }
        if let Err(e) = check_user_intervened() {
            failure = Some(e);
            break;
        }
        if guarded_pointer(a) {
            let start = resolve_point(None, Space::Screen, a.x, a.y)?;
            let end = if a.action == "drag" {
                resolve_point(None, Space::Screen, a.to_x, a.to_y)?
            } else {
                start
            };
            if overlay_bounds(true).is_some_and(|r| {
                [start, end]
                    .iter()
                    .any(|&(x, y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            }) {
                failure = Some("工具不能点击或拖动任务栏状态提示，请选择提示区域之外的目标".into());
                break;
            }
        }
        attempted |= !matches!(a.action.as_str(), "wait" | "wait_until");
        let short_glide = actions.len() > 1 && index > 0;
        if let Err(e) = screen_input(&mut enigo, a, short_glide) {
            failure = Some(e);
            break;
        }
        #[cfg(windows)]
        uia::invalidate_cache();
        completed += 1;
        if let Err(e) = sleep_cancellable(action_delay(actions, index)) {
            failure = Some(e);
            break;
        }
    }
    let (status, error_out) = finalize_status_and_error(failure, attempted);
    let mut result = json!({
        "status": status,
        "completedActions": completed, "inputAttempted": attempted, "error": error_out,
        "coordinateSpace": "screen-pixels", "notes": request.notes,
        "note": "屏幕坐标输入没有反馈图：需要确认画面时再截图，不要重放已执行动作。",
    });
    if let Some(notice) = executed_notice(actions, completed, request.notes.as_deref()) {
        result["executedNotice"] = json!(notice);
    }
    Ok(result)
}

/// macOS 后台：把动作按进程投递给窗口所属应用；坐标是屏幕全局点，不移动真实光标。
fn post_background(shot: &Shot, a: &Action) -> Result<()> {
    let pid = shot.surface.pid.ok_or("后台窗口缺少pid")? as i32;
    let pointer = matches!(a.action.as_str(), "click" | "double_click" | "move" | "drag" | "scroll");
    let at = if pointer { point(shot, a.x, a.y)? } else { (0, 0) };
    let to = if a.action == "drag" { point(shot, a.to_x, a.to_y)? } else { at };
    background::post(pid, shot.surface.id, at, to, a)
}

pub(crate) const COMPLETION_GUIDANCE: &str = "主动截图只采一帧，交互动作后反馈会做短窗口收敛采样（≤4帧、忽略光标等局部微动），避免拍到应用切换中的过渡帧；若目标仍在较慢加载中由模型显式wait后再观察。速度优先：用最新截图（含动作自动反馈）核对用户要求的结果；证据已满足目标就立即汇报并结束，禁止再截图、查状态、等待或二次确认；verification=unverified不要求额外检查。仅有明确未完成证据时才做一次针对性复查；没有新信息就如实报告未确认项，不轮询、不重放输入。";

/// `source_point` 的逆：屏幕物理像素 → 该 shot 的原始像素。
#[cfg_attr(not(windows), allow(dead_code))]
fn screen_to_source(shot: &Shot, sx: i32, sy: i32) -> (f64, f64) {
    let s = &shot.surface;
    (
        (sx as f64 - s.x as f64) * shot.source_pixels.0 as f64 / s.width.max(1) as f64,
        (sy as f64 - s.y as f64) * shot.source_pixels.1 as f64 / s.height.max(1) as f64,
    )
}
/// 原始像素 → 图片像素；越界由调用方夹到图片范围，`source_point` 是它的逆。
#[cfg_attr(not(windows), allow(dead_code))]
fn source_to_image(shot: &Shot, o: (f64, f64)) -> (f64, f64) {
    let r = shot.region.unwrap_or(Region { x: 0, y: 0, width: shot.source_pixels.0, height: shot.source_pixels.1 });
    (
        (o.0 - r.x as f64) * shot.pixels.0 as f64 / r.width.max(1) as f64,
        (o.1 - r.y as f64) * shot.pixels.1 as f64 / r.height.max(1) as f64,
    )
}

/// 控件观察：只读系统控件树，把控件矩形换算成当前快照的图片像素；不产生新图、不发送输入。
/// 没有可用快照时仍然读树（坐标退回屏幕物理像素）：先问结构再决定要不要截图。
#[cfg(windows)]
fn elements(request: &Request, state: &Option<Snapshot>, owner: &str, background: bool) -> Result<Value> {
    if background {
        return Err("控件观察（UIAutomation）只支持 Windows 普通桌面；后台模式仍按截图定位".into());
    }
    // invalidated 只说明图片旧了，控件树是刚读的：几何（surface/region/pixels）不变，图片像素仍指同一块屏幕。
    let snap = state.as_ref().filter(|snap| snap.owner == owner && !snap.background
        && snap.taken.elapsed() <= Duration::from_secs(180));
    let Some(snap) = snap else {
        let window = target_window(None, request.window_id, request.x, request.y, None)?;
        return controls(window, None, request);
    };
    let shot = action_shot(&snap.shots, request.image_id.as_deref())?;
    let window = target_window(Some(shot), request.window_id, request.x, request.y, snap.foreground.map(|(hwnd, _)| hwnd))?;
    controls(window, Some((&snap.id, shot)), request)
}

/// 控件矩形按调用方要用的坐标系输出：有图就是该图的图片像素（可直接点），没有就是屏幕物理像素。
#[cfg(windows)]
fn controls(window: u32, image: Option<(&str, &Shot)>, request: &Request) -> Result<Value> {
    let report = uia::collect(window, request.depth.unwrap_or(3) as usize, request.max_items.unwrap_or(40), request.filter.as_deref())?;
    let occluders = foreign_occluders_above(window);
    let in_foreign = |px: i32, py: i32| {
        occluders.iter().any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
    };
    let clamp = |v: f64, limit: u32| v.round().clamp(0.0, limit as f64) as i64;
    let mut items = Vec::new();
    for item in report.items {
        let (x, y, width, height) = item.rect;
        let (scx, scy) = (x.saturating_add(width / 2), y.saturating_add(height / 2));
        if in_foreign(scx, scy) {
            continue;
        }
        let rect = match image {
            Some((_, shot)) => {
                // 只报告这张图里真的看得见的范围：屏幕外和被遮挡的控件不能按它点击。
                let (left, top) = (shot.surface.x, shot.surface.y);
                let (right, bottom) = (left.saturating_add(shot.surface.width as i32), top.saturating_add(shot.surface.height as i32));
                let (x0, y0) = (x.max(left), y.max(top));
                let (x1, y1) = (x.saturating_add(width).min(right), y.saturating_add(height).min(bottom));
                if x1 <= x0 || y1 <= y0 { continue; }
                let (ix0, iy0) = source_to_image(shot, screen_to_source(shot, x0, y0));
                let (ix1, iy1) = source_to_image(shot, screen_to_source(shot, x1, y1));
                let (ix, iy) = (clamp(ix0, shot.pixels.0), clamp(iy0, shot.pixels.1));
                let iw = clamp(ix1, shot.pixels.0).saturating_sub(ix);
                let ih = clamp(iy1, shot.pixels.1).saturating_sub(iy);
                if iw == 0 || ih == 0 { continue; }
                (ix, iy, iw, ih)
            }
            None => (x as i64, y as i64, width as i64, height as i64),
        };
        let (ix, iy, iw, ih) = rect;
        let mut row = json!({
            "role": item.role, "kind": item.kind.0, "name": item.name, "automationId": item.automation_id,
            "x": ix, "y": iy, "width": iw, "height": ih,
            "center": { "x": ix + iw / 2, "y": iy + ih / 2 },
            "screen": { "x": x, "y": y, "width": width, "height": height }, "depth": item.depth,
        });
        if item.disabled { row["disabled"] = json!(true); }
        if item.editable { row["editable"] = json!(true); }
        if let Some(ch) = item.checked { row["checked"] = json!(ch); }
        if let Some(val) = item.value { row["value"] = json!(val); }
        if let Some((pct, view)) = item.scroll { row["scroll"] = json!({"percent": pct.round(), "viewSize": view.round()}); }
        if item.in_overlay { row["inOverlay"] = json!(true); }
        items.push(row);
    }
    let (app, title) = window_label(window).unzip();
    let empty = items.is_empty();
    let mut result = json!({
        "windowId": window, "app": app, "title": title,
        "items": items, "truncated": report.truncated, "truncatedBy": report.truncated_by,
        "visited": report.visited, "elapsedMs": report.elapsed_ms,
    });
    if let Some(ov) = report.overlay {
        let out_pt = match (image, ov.outside_point) {
            (Some((_, shot)), Some(pt)) => map_screen_pt_to_shot(shot, pt),
            (None, Some(pt)) => Some(pt),
            _ => None,
        };
        result["overlay"] = json!({
            "kind": ov.kind, "hasConfirm": ov.has_confirm,
            "outsidePoint": out_pt.map(|(x, y)| json!({"x": x, "y": y})),
        });
    }
    if let Some(sc) = report.scroll {
        result["scrollHint"] = json!(format!(
            "主内容区仍有下方内容（已滚 {:.0}%，可视约 {:.0}%），可用 scroll(delta 正数向下) 查看更多。",
            sc.percent, sc.view_size
        ));
    }
    let truncation = "truncatedBy 说明触到哪个上限：itemLimit 用 filter 或加大 maxItems，visitLimit/deadline 用 windowId 或 x/y 缩小目标，queryFailed 表示有子树读取失败、列表不完整。";
    match image {
        Some((snapshot_id, shot)) => {
            result["snapshotId"] = json!(snapshot_id);
            result["imageId"] = json!(shot.image_id);
            result["coordinateSpace"] = json!("image-pixels");
            result["note"] = json!(format!("坐标是 imageId 图片像素，可直接作为 jianlai_act 的 x/y；沿用这张快照、不产生新图，点击不激活窗口；窗口被移动或布局改变后图片像素失效，先 jianlai_view 重新观察。{truncation}"));
        }
        None => {
            result["snapshotId"] = Value::Null;
            result["imageId"] = Value::Null;
            result["coordinateSpace"] = json!("screen-pixels");
            result["note"] = json!(format!("没有可用快照：x/y/width/height/center 是屏幕物理像素，可传 coordinateSpace=screen 直接指针操作，或先 jianlai_windows(observe=true) / jianlai_view 截图后用图片坐标与编号 id 操作。{truncation}"));
        }
    }
    if empty {
        result["hint"] = json!("没有带名称的可见控件：加大 depth、去掉 filter，或该界面是自绘/未开辅助功能（Chrome/Electron 常只到文档层），改用截图定位");
    }
    Ok(result)
}

#[cfg(target_os = "macos")]
fn elements(request: &Request, state: &Option<Snapshot>, owner: &str, background: bool) -> Result<Value> {
    if background {
        return Err("控件观察（AXUIElement）仅支持普通桌面；后台模式仍按截图定位".into());
    }
    let snap = state.as_ref().filter(|snap| snap.owner == owner && !snap.background
        && snap.taken.elapsed() <= Duration::from_secs(180));
    let image = match snap {
        Some(s) => Some((s.id.as_str(), action_shot(&s.shots, request.image_id.as_deref())?)),
        None => None,
    };
    let (wid, pid, app, title) = if let Some(id) = request.window_id {
        let w = window(id)?;
        (id, w.pid().map_err(err)?, w.app_name().ok(), w.title().ok())
    } else if let Some((id, pid)) = snap.and_then(|s| s.foreground).or_else(|| real_foreground().ok().flatten()) {
        let (app, title) = window_label(id).unzip();
        (id, pid, app, title)
    } else {
        return Err("未找到可观察的目标窗口".into());
    };
    let ax_items = background::mac_collect_ax(
        pid,
        request.depth.unwrap_or(5) as usize,
        request.max_items.unwrap_or(40),
        request.filter.as_deref(),
    )?;
    let mut items = Vec::new();
    for item in ax_items {
        let (x, y, w, h) = item.rect;
        let (ix, iy, iw, ih) = match image {
            Some((_, shot)) => {
                let Some(r) = map_screen_rect_to_shot(shot, item.rect) else { continue; };
                (r[0] as i64, r[1] as i64, r[2] as i64, r[3] as i64)
            }
            None => (x as i64, y as i64, w as i64, h as i64),
        };
        let mut row = json!({
            "role": item.role, "name": item.name,
            "x": ix, "y": iy, "width": iw, "height": ih,
            "center": { "x": ix + iw / 2, "y": iy + ih / 2 },
            "screen": { "x": x, "y": y, "width": w, "height": h }, "depth": item.depth,
        });
        if item.disabled { row["disabled"] = json!(true); }
        if item.editable { row["editable"] = json!(true); }
        if let Some(val) = item.value { row["value"] = json!(val); }
        items.push(row);
    }
    Ok(json!({
        "windowId": wid, "app": app, "title": title, "items": items,
        "snapshotId": image.map(|(sid, _)| sid),
        "imageId": image.map(|(_, s)| s.image_id.as_str()),
        "coordinateSpace": if image.is_some() { "image-pixels" } else { "screen-pixels" },
    }))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn elements(_: &Request, _: &Option<Snapshot>, _: &str, _: bool) -> Result<Value> {
    Err("控件观察目前支持 Windows (UIAutomation) 与 macOS (AXUIElement)；其它平台仍按截图定位".into())
}

/// 控件观察的目标窗口：给了图片像素点就取该点最上层窗口；否则用截图时记录的前台窗口
/// （比实时前台更贴合这张图的坐标空间），没有记录才退回当前前台。
#[cfg(windows)]
/// 观察对象优先级：windowId > x/y 所在窗口 > 快照记录的前台窗口 > 实时前台。
/// shot 仅给 x/y 时需要（x/y 是图片像素）；没有快照时仍可按 windowId 或前台观察。
fn target_window(shot: Option<&Shot>, window_id: Option<u32>, x: Option<i32>, y: Option<i32>, observed: Option<u32>) -> Result<u32> {
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, IsWindow, WindowFromPoint, GA_ROOT,
    };
    let window = if let Some(id) = window_id {
        let hwnd = id as usize as HWND;
        if unsafe { IsWindow(hwnd) } == 0 {
            return Err("windowId 已失效：先用 jianlai_windows 重新确认窗口".into());
        }
        unsafe { GetAncestor(hwnd, GA_ROOT) }
    } else {
        match (x, y) {
            (Some(x), Some(y)) => {
                let shot = shot.ok_or("x/y 是图片像素坐标，需要本会话有一次可用截图")?;
                let (sx, sy) = point(shot, Some(x), Some(y))?;
                unsafe { GetAncestor(WindowFromPoint(POINT { x: sx, y: sy }), GA_ROOT) }
            }
            _ => observed
                .map(|id| id as usize as windows_sys::Win32::Foundation::HWND)
                .unwrap_or_else(|| unsafe { GetForegroundWindow() }),
        }
    };
    if window.is_null() {
        return Err("该位置没有可观察的窗口；先截图确认目标在桌面上可见".into());
    }
    // 自己的窗口要从消息循环取控件树，与调用方互相等待：直接拒绝而不是冒死锁风险。
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    if pid == std::process::id() {
        return Err("不能观察 Nova 自身的窗口；请对目标应用截图后再用 elements".into());
    }
    Ok(window as usize as u32)
}

fn run(owner: String, mut args: Value) -> Result<Value> {
    // Some clients omit the operation while supplying a complete action batch. Normalize the
    // unambiguous shape only; an explicitly supplied operation is never overridden.
    if args.get("operation").is_none() && args["actions"].is_array() {
        args["operation"] = json!("act");
    }
    let is_act = args["operation"] == "act";
    let operation = args["operation"].clone();
    let based_on = args["snapshotId"].clone();
    let notes = args.get("notes").cloned();
    let result = run_inner(owner, args);
    let mut result = match result {
        Err(e) if is_act => json!({"status":"not_executed","completedActions":0,
            "error":format!("{e}；本批次尚未执行")}),
        other => other?,
    };
    result["source"] = json!("jianlai");
    result["operation"] = operation;
    if is_act {
        result["basedOnSnapshotId"] = based_on;
        result["verification"] = json!("unverified");
        if result["status"] == "not_executed" { result["inputAttempted"] = json!(false); }
    }
    if let Some(notes) = notes.filter(|v| v.as_str().is_some_and(|s| s.chars().count() <= 12000)) {
        result["notes"] = notes;
    }
    Ok(result)
}

fn run_inner(owner: String, mut args: Value) -> Result<Value> {
    // One physical coordinate plane for enumeration, capture, cursor readback and SendInput.
    // Blocking-pool threads may inherit a different DPI context; restore it on every exit.
    #[cfg(windows)]
    let _dpi = {
        use windows_sys::Win32::UI::HiDpi::*;
        struct RestoreDpi(DPI_AWARENESS_CONTEXT);
        impl Drop for RestoreDpi {
            fn drop(&mut self) { unsafe { SetThreadDpiAwarenessContext(self.0); } }
        }
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() { return Err(format!("无法进入物理像素坐标模式：{}", std::io::Error::last_os_error())); }
        RestoreDpi(previous)
    };
    // Read-only requests often inherit unrelated optional fields from a prior action.
    // Keep the actual observation parameters strict, especially crop coordinates.
    let operation = args["operation"].as_str().unwrap_or_default().to_owned();
    if matches!(operation.as_str(), "windows" | "screenshot") {
        if let Some(map) = args.as_object_mut() {
            map.retain(|key, _| matches!(key.as_str(), "operation" | "windowId" | "maxEdge" | "background" | "notes")
                || if operation == "windows" { matches!(key.as_str(), "query" | "observe") }
                else { matches!(key.as_str(), "monitorId" | "region" | "regionSpace" | "snapshotId" | "imageId" | "controls" | "filter" | "maxItems" | "zoomId" | "crop") });
        }
    }
    let is_act = args["operation"] == "act";
    let mut request: Request = match serde_json::from_value(args) {
        Ok(request) => request,
        Err(e) if is_act => return Ok(json!({"status":"not_executed","completedActions":0,
            "error":format!("参数无效：{e}；本批次尚未执行。动作项只接受 action/id/toId/x/y/toX/toY/button/text/clear/submit/key/delta/axis/ms/glide/mode/condition/timeoutMs/pollMs，action 取 click/double_click/move/drag/scroll/type/press/dismiss/wait/wait_until/toggle/select")})),
        Err(e) => return Err(err(e)),
    };
    let max_edge = request.max_edge.unwrap_or(1600);
    if request.region.is_some() && request.operation != "screenshot" {return Err("region仅用于screenshot".into());}
    if request.zoom_id.is_some() && request.operation != "screenshot" {return Err("zoomId仅用于screenshot".into());}
    if request.controls.is_some() && request.operation != "screenshot" {return Err("controls仅用于screenshot".into());}
    if request.crop.is_some() && request.operation != "screenshot" {return Err("crop仅用于screenshot".into());}
    if request.crop == Some(true) && request.window_id.is_none() {return Err("crop=true 需要搭配 windowId".into());}
    if request.region_space.as_deref().is_some_and(|s|!matches!(s,"source"|"image")) {return Err("regionSpace必须是source或image".into());}
    if request.region_space.as_deref()==Some("image") && request.region.is_none() {return Err("regionSpace=image需要region及最新snapshotId/imageId".into());}
    if request.monitor_id.is_some() && request.operation != "screenshot" {
        return Err("monitorId仅用于screenshot；act由imageId选择屏幕".into());
    }
    if max_edge != 0 && !(640..=3840).contains(&max_edge) {
        return Err("maxEdge允许0（原分辨率）或640–3840；本批次尚未执行".into());
    }
    if request.notes.as_ref().is_some_and(|s| s.chars().count() > 12000) {
        return Err("notes最多12000字符；本批次尚未执行".into());
    }
    if request
        .feedback
        .as_deref()
        .is_some_and(|s| !matches!(s, "screenshot" | "desktop" | "elements" | "none"))
    {
        return Err("无效feedback".into());
    }
    if (request.query.is_some() || request.observe.is_some()) && request.operation != "windows" {
        return Err("query/observe仅用于windows".into());
    }
    if request.background.is_some() && !matches!(request.operation.as_str(), "windows" | "screenshot" | "act") {
        return Err("background仅用于windows/screenshot/act".into());
    }
    if request.operation != "elements" && (request.x.is_some() || request.y.is_some() || request.depth.is_some()) {
        return Err("x/y/depth 仅用于纯控件树观察（screenshot=false）".into());
    }
    if !matches!(request.operation.as_str(), "elements" | "screenshot") && (request.max_items.is_some() || request.filter.is_some()) {
        return Err("maxItems/filter 仅用于观察操作".into());
    }
    if matches!(request.operation.as_str(), "elements" | "screenshot") {
        if let Some(m) = request.max_items {
            if !(1..=120).contains(&m) {
                return Err("maxItems 允许 1–120".into());
            }
        }
        if request.filter.as_ref().is_some_and(|f| f.chars().count() > 60) {
            return Err("filter 最多 60 字符".into());
        }
    }
    if request.operation == "elements" {
        // 后台模式已在上面按 operation 白名单拒掉（background 只允许 windows/screenshot/act）。
        if request.window_id.is_some() && (request.x.is_some() || request.y.is_some()) {
            return Err("elements 的 windowId 与 x/y 只能二选一：windowId 观察该窗口，x/y 观察该点最上层窗口".into());
        }
        if request.x.is_some() != request.y.is_some() {
            return Err("elements 的 x/y 需同时给出（图片像素），或都省略以观察截图时的前台窗口".into());
        }
        if request.x.is_some_and(|v| v < 0) || request.y.is_some_and(|v| v < 0) {
            return Err("elements 的 x/y 是图片像素，不能为负".into());
        }
        if !(1..=12).contains(&request.depth.unwrap_or(3)) {
            return Err("depth 允许 1–12，默认 3".into());
        }
    }
    if request.coordinate_space.is_some() && request.operation != "act" {
        return Err("coordinateSpace 仅用于 act".into());
    }
    if request.background == Some(true) && request.monitor_id.is_some() {
        return Err("后台模式不使用monitorId：macOS用windowId，Linux座席只有一个桌面".into());
    }
    // 先于桌面锁进入：Linux 首次会拉起座席（最多 2 秒），不应占着锁。
    let bg = request.background == Some(true);
    let _background = background::enter(bg)?;
    let mut state = DESKTOP
        .try_lock()
        .map_err(|_| "剑来正在操作桌面，请勿并行调用")?;
    let _activity = crate::taskbar_status::activity(match request.operation.as_str() {
        "windows" => "观察窗口",
        "screenshot" => "截取画面",
        "act" => "操作桌面",
        "activate" => "切换窗口",
        "elements" => "观察控件",
        _ => "查看桌面记录",
    });
    match request.operation.as_str() {
        "windows" => {
            // One round-trip start: list windows and, on request, observe the bound target immediately.
            // 座席没有窗口管理器；xcap 的窗口枚举读的是用户自己的显示，后台下不能碰。
            let mut result = if bg && cfg!(target_os = "linux") { json!({"windows":[]}) } else { windows()? };
            if bg { result["background"] = background::info()?; }
            let all = result["windows"].as_array().cloned().unwrap_or_default();
            let mut target = request.window_id;
            if let Some(q) = request.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                let q = q.to_lowercase();
                let matched: Vec<Value> = all.iter().filter(|w| ["app", "title"].iter()
                    .any(|k| w[*k].as_str().is_some_and(|s| s.to_lowercase().contains(&q)))).cloned().collect();
                let usable: Vec<&Value> = matched.iter().filter(|w| w["minimized"] != true
                    && w["width"].as_u64().unwrap_or(0) > 32 && w["height"].as_u64().unwrap_or(0) > 32).collect();
                result["totalWindows"] = json!(all.len());
                result["query"] = json!(q);
                match usable.as_slice() {
                    [one] if target.is_none() => target = one["windowId"].as_u64().map(|id| id as u32),
                    [] => result["next"] = json!("没有可见窗口匹配query（最小化窗口需先在桌面恢复）；核对完整列表或换关键词"),
                    _ if target.is_none() => result["next"] = json!("query匹配到多个窗口，请指定windowId后再screenshot/windows(observe)"),
                    _ => (),
                }
                result["windows"] = json!(matched);
            }
            if request.observe == Some(true) && (target.is_some() || request.query.as_deref().is_none_or(|q| q.trim().is_empty())) {
                // No target means all monitors; a target only selects its monitor in ordinary mode.
                let window_id = target;
                match capture(&owner, window_id, None, None, max_edge, CaptureOpts::default(), &mut state) {
                    Ok(observed) => {
                        result.as_object_mut().unwrap().extend(observed.as_object().unwrap().clone());
                        result["observedWindowId"] = json!(window_id);
                        if let Some(id) = window_id.filter(|_| !bg) {
                            let focused = result["foreground"][0].as_u64() == Some(id as u64);
                            result["observedWindowFocused"] = json!(focused);
                            if !focused { result["nextCall"] = json!({"operation":"activate","windowId":id}); }
                        }
                        result["observedBy"] = json!(if target.is_some() {"query/windowId"} else if bg {"background"} else {"desktop"});
                    }
                    Err(e) => result["observationError"] = json!(e),
                }
            }
            Ok(result)
        }
        "activate" => {
            let id = request.window_id.ok_or("activate需要windows返回的windowId（不是pid）")?;
            let _lease = lease_input_cancellable("jianlai", Duration::from_secs(5), None)?;
            #[cfg(windows)]
            {
                if let Err(e) = check_user_intervened() {
                    let msg = e.strip_prefix(USER_INTERVENED_PREFIX).unwrap_or(&e).to_string();
                    return Ok(json!({"status":"user_intervened","activated":false,"error":msg}));
                }
                privilege::check_window_writable(id)?;
                let target_pid = privilege::window_info(id)
                    .map(|info| info.pid)
                    .ok_or_else(|| "程序窗口已关闭，请重新 windows".to_string())?;
                if let Some(snap) = state.as_mut() { snap.invalidated = Some("窗口已激活".into()); }
                uia::invalidate_cache();
                if let Err(e) = bring_to_front(id) {
                    if let Some(msg) = e.strip_prefix(USER_INTERVENED_PREFIX) {
                        return Ok(json!({"status":"user_intervened","activated":false,"error":msg}));
                    }
                    return Err(e);
                }
                let poll_deadline = Instant::now() + Duration::from_millis(360);
                let mut activated_fg = None;
                loop {
                    if let Some((fg_hwnd, fg_pid)) = foreground()? {
                        if privilege::is_same_window_or_owned_modal(id, target_pid, fg_hwnd, fg_pid) {
                            activated_fg = Some((fg_hwnd, fg_pid));
                            break;
                        }
                    }
                    if Instant::now() >= poll_deadline {
                        break;
                    }
                    sleep_cancellable(Duration::from_millis(15))?;
                }
                if activated_fg.is_none() {
                    return Err("系统未允许激活该窗口；请观察当前桌面，不要重复激活或发送按键".into());
                }
                let mut result = capture(
                    &owner,
                    Some(id),
                    None,
                    None,
                    max_edge,
                    CaptureOpts { settle: true, allow_fg_change: true, allow_ocr: false, ..CaptureOpts::default() },
                    &mut state,
                )?;
                result["activated"] = json!(true);
                Ok(result)
            }
            #[cfg(target_os = "macos")]
            {
                let target = window(id)?;
                let pid = target.pid().map_err(err)?;
                let title = target.title().unwrap_or_default();
                if let Some(snap) = state.as_mut() { snap.invalidated = Some("窗口已激活".into()); }
                background::mac_activate_window(pid, &title)?;
                let poll_deadline = Instant::now() + Duration::from_millis(300);
                let mut activated = false;
                loop {
                    if real_foreground().ok().flatten().is_some_and(|(_, fg_pid)| fg_pid == pid) {
                        activated = true;
                        break;
                    }
                    if Instant::now() >= poll_deadline {
                        break;
                    }
                    sleep_cancellable(Duration::from_millis(20))?;
                }
                if !activated {
                    return Err("macOS 未能确认目标窗口已切至前台；请确认辅助功能权限并观察当前桌面".into());
                }
                let mut result = capture(
                    &owner,
                    Some(id),
                    None,
                    None,
                    max_edge,
                    CaptureOpts { settle: true, allow_fg_change: true, allow_ocr: false, ..CaptureOpts::default() },
                    &mut state,
                )?;
                result["activated"] = json!(true);
                Ok(result)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = id;
                Err("activate当前支持Windows与macOS，请通过桌面可见入口切窗".into())
            }
        }
        "screenshot" => {
            if request.window_id.is_some() && request.monitor_id.is_some() {
                return Err("windowId和monitorId不能同时用于截图".into());
            }
            let (wid, mid, region, zoom_crop_window) = if let Some(cid) = request.zoom_id {
                let snap = state.as_ref().filter(|s| s.owner == owner
                    && request.snapshot_id.as_ref().is_none_or(|id| id == &s.id)
                    && s.taken.elapsed() <= Duration::from_secs(180))
                    .ok_or("局部放大依据的快照已失效，请先重新 jianlai_view")?;
                if snap.background != bg {
                    return Err("局部放大依据的快照与本次 background 模式不一致，请重新观察".into());
                }
                let ctrl = snap.controls.iter().find(|c| c.id == cid
                    && request.image_id.as_deref().is_none_or(|img| img == c.image_id))
                    .ok_or_else(|| format!("控件编号 id={cid} 不在当前快照中，请核对最新 elements"))?;
                let shot = snap.shots.iter().find(|s| s.image_id == ctrl.image_id)
                    .ok_or("控件所属图片已失效")?;
                let action: Action = serde_json::from_value(json!({"action":"move","x":0,"y":0})).map_err(err)?;
                check_target(snap, shot, &action)?;
                let [rx, ry, rw, rh] = ctrl.rect;
                let pad = 48u32;
                let x0 = rx.saturating_sub(pad);
                let y0 = ry.saturating_sub(pad);
                let x1 = rx.saturating_add(rw).saturating_add(pad).min(shot.pixels.0);
                let y1 = ry.saturating_add(rh).saturating_add(pad).min(shot.pixels.1);
                let crop = Region { x: x0, y: y0, width: x1.saturating_sub(x0).max(1), height: y1.saturating_sub(y0).max(1) };
                if let Some(wgc_wid) = shot.wgc_window {
                    // Translate WGC-window-local crop into host monitor coordinates cleanly.
                    let mon_id = shot.host_monitor_id;
                    (Some(wgc_wid), mon_id, None, true)
                } else {
                    (snap.window, snap.window.is_none().then_some(shot.host_monitor_id.unwrap_or(shot.surface.id)), Some(image_region(shot, crop)?), false)
                }
            } else if request.region_space.as_deref() == Some("image") {
                let snap = state.as_ref().filter(|s| s.owner == owner && Some(&s.id) == request.snapshot_id.as_ref() && s.taken.elapsed() <= Duration::from_secs(180)).ok_or("局部截图依据已失效，请先重新截图")?;
                if snap.background != bg { return Err("局部截图依据的快照与本次background模式不一致，请重新截图".into()); }
                let shot = snap.shots.iter().find(|s| Some(&s.image_id) == request.image_id.as_ref()).ok_or("imageId不属于最新截图")?;
                let action: Action = serde_json::from_value(json!({"action":"move","x":0,"y":0})).map_err(err)?;
                check_target(snap, shot, &action)?;
                if request.window_id.is_some_and(|id| Some(id) != snap.window && Some(id) != shot.wgc_window)
                    || request.monitor_id.is_some_and(|id| snap.window.is_some() || shot.wgc_window.is_some() || id != shot.surface.id)
                {
                    return Err("局部截图目标与snapshotId/imageId不一致".into());
                }
                let target_region = image_region(shot, request.region.unwrap())?;
                if shot.wgc_window.is_some() {
                    // Map WGC window-local source crop onto the hosting monitor surface.
                    #[cfg(windows)]
                    let mapped = shot.wgc_window.and_then(|wid| {
                        let (mx, my, mw, mh) = privilege::window_monitor_rect(wid)?;
                        let rx = (shot.surface.x - mx + target_region.x as i32).clamp(0, mw as i32) as u32;
                        let ry = (shot.surface.y - my + target_region.y as i32).clamp(0, mh as i32) as u32;
                        let rw = target_region.width.min(mw.saturating_sub(rx));
                        let rh = target_region.height.min(mh.saturating_sub(ry));
                        (rw > 0 && rh > 0).then_some(Region { x: rx, y: ry, width: rw, height: rh })
                    });
                    #[cfg(not(windows))]
                    let mapped: Option<Region> = None;
                    (None, shot.host_monitor_id, mapped.or(Some(target_region)), false)
                } else {
                    (snap.window, snap.window.is_none().then_some(shot.host_monitor_id.unwrap_or(shot.surface.id)), Some(target_region), false)
                }
            } else {
                if request.region.is_some() && request.window_id.is_none() && request.monitor_id.is_none() { return Err("原始像素region需要windowId或monitorId".into()); }
                (request.window_id, request.monitor_id, request.region, request.crop == Some(true))
            };
            let opts = CaptureOpts {
                controls: request.controls.unwrap_or(true),
                filter: request.filter.as_deref(),
                max_items: request.max_items,
                settle: false,
                allow_fg_change: false,
                crop_to_window: zoom_crop_window,
                allow_ocr: true,
            };
            let mut result = capture(&owner, wid, mid, region, max_edge, opts, &mut state)?;
            result["notes"] = json!(request.notes);
            Ok(result)
        }
        "recall" => {
            let path = dunce::canonicalize(request.image_path.ok_or("recall缺少imagePath")?).map_err(err)?;
            let folder = dunce::canonicalize(shot_folder(&owner, "desktop-shots")).map_err(err)?;
            if !path.starts_with(folder) || !matches!(path.extension().and_then(|s| s.to_str()), Some("webp" | "jpg" | "png")) {
                return Err("只能回看本会话的桌面截图".into());
            }
            Ok(json!({"images":[{"path":path}],"historical":true}))
        }
        "elements" => elements(&request, &state, &owner, bg),
        "act" => {
            let actions = request.actions.as_deref().ok_or("缺少actions")?;
            if actions.is_empty() || actions.len() > 16 {
                return Err("每次需要1至16个动作".into());
            }
            match request.coordinate_space.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None | Some("image") => {}
                Some("screen") => return act_on_screen(&request, actions),
                Some(other) => return Err(format!("coordinateSpace 只允许 image 或 screen，收到 {other}")),
            }
            if actions.iter().all(|a| matches!(a.action.as_str(), "wait" | "wait_until")) {
                let snap = state.as_ref();
                if snap.is_some_and(|s| s.owner != owner || s.background != bg) {
                    return Err("等待观察不能使用其它会话或不同background模式的快照，请先重新截图".into());
                }
                if snap.is_some_and(|s| s.window.is_some() && request.window_id.is_some() && s.window != request.window_id) {
                    return Err("windowId与截图不符".into());
                }
                for (index, a) in actions.iter().enumerate() {
                    validate(a, None).map_err(|e| format!("actions[{index}].{e}"))?;
                }
                let bound_shot = snap.and_then(|s| {
                    action_shot(&s.shots, request.image_id.as_deref())
                        .ok()
                        .or_else(|| s.shots.first().filter(|first| s.shots.iter().all(|x| x.surface.id == first.surface.id)))
                        .cloned()
                });
                let base_raw = snap.and_then(|s| {
                    bound_shot
                        .as_ref()
                        .and_then(|sh| s.raw_resize_cache.iter().find(|c| c.stream == sh.image_id))
                        .map(|c| Arc::clone(&c.raw))
                });
                let fg_hwnd = request.window_id.or_else(|| snap.and_then(|s| s.foreground.map(|(h, _)| h)));
                let window_id = request.window_id.or_else(|| snap.and_then(|s| s.window));
                let max_edge = request.max_edge.or_else(|| snap.map(|s| s.max_edge)).unwrap_or(1600);
                let mut wait_reports = Vec::new();
                let mut completed_waits = 0usize;
                let mut wait_failure: Option<String> = None;
                for a in actions {
                    if a.action == "wait" {
                        if let Err(e) = sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250))) {
                            wait_failure = Some(e);
                            break;
                        }
                    } else {
                        match execute_wait_until(a, bound_shot.as_ref(), base_raw.as_ref(), fg_hwnd) {
                            Ok(rep) => wait_reports.push(rep),
                            Err(e) => {
                                wait_failure = Some(e);
                                break;
                            }
                        }
                    }
                    completed_waits += 1;
                }
                let (status, error_out) = finalize_status_and_error(wait_failure, false);
                let mut result = json!({
                    "status": status,
                    "completedActions": completed_waits,
                    "inputAttempted": false,
                    "error": error_out,
                });
                if !wait_reports.is_empty() {
                    result["waitUntil"] = json!(wait_reports);
                }
                if request.feedback.as_deref() == Some("elements") && status == "executed" {
                    attach_elements_feedback(&owner, fg_hwnd, &mut state, &mut result);
                } else if request.feedback.as_deref() != Some("none") {
                    let desktop = request.feedback.as_deref() == Some("desktop");
                    let wgc_wid = if bg || desktop { None } else { bound_shot.as_ref().and_then(|s| s.wgc_window) };
                    let monitor_id = if bg || desktop || wgc_wid.is_some() {
                        None
                    } else {
                        bound_shot.as_ref().and_then(|s| s.host_monitor_id.or(Some(s.surface.id)))
                    };
                    let cap_window = if bg { window_id } else { wgc_wid };
                    let opts = CaptureOpts {
                        crop_to_window: wgc_wid.is_some(),
                        ..CaptureOpts::default()
                    };
                    match capture(&owner, cap_window, monitor_id, None, max_edge, opts, &mut state) {
                        Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
                        Err(e) => result["observationError"] = json!(e),
                    }
                }
                return Ok(result);
            }
            // 座席是 Xvfb（X11），与用户会话是否 Wayland 无关。
            if !bg && cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
                return Err(
                    "剑来 Linux 输入当前仅支持 X11；Wayland 不会静默使用 XWayland 操作".into(),
                );
            }
            let current = bind_input_snapshot(&mut request.snapshot_id, state.as_ref(), &owner, bg);
            let missing_snapshot = request.snapshot_id.is_none();
            if missing_snapshot || current.is_some_and(|snap| Some(&snap.id) != request.snapshot_id.as_ref()) {
                // Reject, never replay. Keep the latest usable observation instead of rotating IDs/images
                // on every parameter error; check_target still validates it before any subsequent input.
                let mut result = json!({"status":"not_executed","completedActions":0,"inputAttempted":false});
                if missing_snapshot {
                    result["required"] = json!(["observation"]);
                    result["errorCode"] = json!("observation_required");
                    result["error"] = json!("没有本会话同模式的可用观察；本批次未执行。先观察目标画面再决策，不需要补填 snapshotId。");
                } else {
                    result["required"] = json!(["snapshotId"]);
                    result["errorCode"] = json!("stale_snapshot_id");
                    result["error"] = json!("旧snapshotId不可用于输入；最新快照仍可用，未执行、未重新截图。请核对最新图及completedActions，不要重放已执行动作。");
                }
                if let Some(snap) = current {
                    result["snapshotId"] = json!(snap.id);
                    result["snapshotPreserved"] = json!(true);
                    result["imageIds"] = json!(snap.shots.iter().map(|shot| &shot.image_id).collect::<Vec<_>>());
                    result["nextArguments"] = json!({"operation":"act","snapshotId":snap.id});
                    if snap.shots.len() == 1 { result["nextArguments"]["imageId"] = json!(snap.shots[0].image_id); }
                    result["next"] = json!("使用已有最新图片和 nextArguments 修正参数，重新决策剩余 actions；不要重放已执行动作。若上下文中已看不到该图，先用 recall 回看或重新 screenshot，不要凭记忆操作。");
                } else {
                    result["next"] = json!("当前没有本会话未失效的同模式观察；先 windows(observe:true) 或 screenshot 看目标画面，再决策剩余动作。snapshotId 可省略。");
                }
                return Ok(result);
            }
            if state.is_none() {
                let mut result = json!({"status":"not_executed","completedActions":0,"error":"没有可用快照，附当前观察；基于新图重新决策"});
                observe(&owner, request.window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                return Ok(result);
            }
            let snap = state.as_ref().unwrap();
            if snap.owner != owner {
                return Err("快照无效或已过期，请重新截图；不能重放动作".into());
            }
            if Some(&snap.id) != request.snapshot_id.as_ref() {
                let window_id = snap.window;
                let max_edge = snap.max_edge;
                let mut result = json!({"status":"not_executed","completedActions":0,
                    "error":"旧snapshotId已失效，附当前观察；请基于新图重新决策，不自动重放"});
                observe(&owner, window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                return Ok(result);
            }
            if let Some(reason) = snap.invalidated.clone() {
                let window_id = snap.window;
                let max_edge = snap.max_edge;
                let mut result = json!({"status":"not_executed","completedActions":0,
                    "error":format!("快照在截图后被其它工具改变的画面作废：{reason}；附当前观察，请基于新图重新决策")});
                observe(&owner, window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                return Ok(result);
            }
            if snap.background != bg {
                // 绝不让「想后台」的请求落到真实输入上，反过来也一样。
                return Err(if bg { "当前快照是前台截图；后台 act 需要先用 background:true 截图，本次不会改用真实输入" }
                    else { "当前快照是后台截图；act 也必须带 background:true，本次不会改用真实输入" }.into());
            }
            // 后台不注入真实输入：不占输入闸门（不挡用户的 Chrome），也不能记为「刚注入」掩盖用户的真实操作。
            let _lease = if bg { None } else { Some(lease_input_cancellable("jianlai", Duration::from_secs(5), None)?) };
            if snap.window.is_some() && request.window_id.is_some() && request.window_id != snap.window {
                return Err("windowId与截图不符".into());
            }
            let shot = action_shot(&snap.shots, request.image_id.as_deref())?.clone();
            let actions = match resolve_actions(actions, snap, &shot, bg) {
                Ok(resolved) => resolved,
                Err(e) => return Ok(json!({"status":"not_executed","completedActions":0,
                    "error":format!("{e}；本批次尚未执行")})),
            };
            for (index, a) in actions.iter().enumerate() {
                if let Err(e) = validate(a, Some(&shot)).and_then(|_| if bg { background::validate(a) } else { Ok(()) }) {
                    return Ok(json!({"status":"not_executed","completedActions":0,
                        "error":format!("actions[{index}].{e}；本批次尚未执行")}));
                }
            }
            let max_edge = request.max_edge.unwrap_or(snap.max_edge);
            // #46 B1: Use `host_monitor_id` / `wgc_window` for feedback instead of passing a window HWND as `monitor_id`.
            let feedback_wgc = if bg { None } else { shot.wgc_window };
            let feedback_window = if bg {
                snap.window
            } else {
                feedback_wgc.or(request.window_id).or(snap.window)
            };
            let monitor_id = if snap.window.is_some() || feedback_wgc.is_some() {
                None
            } else {
                shot.host_monitor_id.or(Some(shot.surface.id))
            };
            let direct = bg && cfg!(target_os = "macos");
            let mut enigo = if direct { None } else {
                Some(Enigo::new(&if bg { background::seat_settings()? } else { Settings::default() }).map_err(err)?)
            };
            let foreground_before = if direct { real_foreground().ok().flatten() } else { None };
            // Consume before the first OS event; all later failures are explicitly non-retryable.
            let mut snap = state.take().unwrap();
            let pre_fg = snap.foreground;
            let pre_seen = snap
                .delivered
                .iter()
                .find(|d| d.stream == shot.image_id)
                .map(|d| Arc::clone(&d.seen));
            let will_settle_feedback = !matches!(request.feedback.as_deref(), Some("none" | "elements"))
                && should_settle_after(&actions, actions.len());
            let mut completed = 0;
            let mut failure = None;
            #[cfg(windows)]
            let batch_started = crate::threads::now_ms();
            let mut attempted = false;
            let mut clipboard = crate::clipboard::sequence();
            #[cfg(windows)]
            let mut batch = text_input::BatchClipboard::new();
            let mut copied_before_paste = None;
            let mut frames = Vec::new();
            let mut semantic_applied: Vec<Value> = Vec::new();
            let mut scroll_scratch: Option<Snapshot> = None;
            for (index, a) in actions.iter().enumerate() {
                if is_cancelled() {
                    failure = Some(CANCELLED.to_string());
                    break;
                }
                #[cfg(windows)]
                if !bg && crate::agent_glow::escaped_since(batch_started) {
                    failure = Some(ESCAPED.to_string());
                    break;
                }
                if !bg {
                    if let Err(e) = check_user_intervened() {
                        failure = Some(e);
                        break;
                    }
                }
                #[cfg(windows)]
                if !matches!(a.action.as_str(), "type" | "wait" | "wait_until" | "move") && batch.active() {
                    if let Err(e) = batch.finish() {
                        failure = Some(e);
                        break;
                    }
                    clipboard = crate::clipboard::sequence();
                }
                if !matches!(a.action.as_str(), "wait" | "wait_until") {
                    if let Err(e) = check_target(&snap, &shot, a) {
                        failure = Some(e);
                        break;
                    }
                }
                let clipboard_paste = cfg!(windows) && a.action == "type" && a.text.as_deref().is_some_and(|text| !text.is_empty());
                let capture_prior_clipboard = clipboard_paste && {
                    #[cfg(windows)] { !batch.active() }
                    #[cfg(not(windows))] { false }
                };
                if capture_prior_clipboard {
                    if let Some(copied) = crate::clipboard::copied_since(clipboard) { copied_before_paste = Some(copied); }
                }
                attempted |= !matches!(a.action.as_str(), "wait" | "wait_until");
                let short_glide = actions.len() > 1 && index > 0;
                let sent = match enigo.as_mut() {
                    Some(enigo) => input(enigo, &shot, a, &mut snap, short_glide, #[cfg(windows)] &mut batch),
                    None => post_background(&shot, a).map(|()| (None, None)),
                };
                if clipboard_paste { clipboard = crate::clipboard::sequence(); }
                let (clicked_window, semantic_info) = match sent {
                    Ok(pair) => pair,
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                };
                if let Some((method, detail)) = semantic_info {
                    semantic_applied.push(json!({
                        "index": index,
                        "action": a.action,
                        "id": a.id,
                        "method": method,
                        "detail": detail,
                    }));
                }
                #[cfg(windows)]
                uia::invalidate_cache();
                completed += 1;
                let delay = action_delay_for_batch(&actions, index, will_settle_feedback);
                if let Err(e) = sleep_cancellable(delay) {
                    failure = Some(e);
                    break;
                }
                if let Some(scroll_index) = scroll_frame_index(&actions, index, request.feedback.as_deref()) {
                    let mut frame = json!({});
                    observe_with_opts(
                        &owner,
                        feedback_window,
                        monitor_id,
                        request.feedback.as_deref() == Some("desktop"),
                        max_edge,
                        CaptureOpts {
                            controls: false,
                            settle: false,
                            allow_fg_change: true,
                            crop_to_window: feedback_wgc.is_some(),
                            allow_ocr: false,
                            ..CaptureOpts::default()
                        },
                        &mut scroll_scratch,
                        &mut frame,
                    );
                    for mut image in frame["images"].as_array().cloned().unwrap_or_default() {
                        image["frame"] = json!(scroll_index);
                        frames.push(image);
                    }
                }
                if actions.get(index + 1).is_some_and(|next| matches!(next.action.as_str(), "wait" | "wait_until")) {
                    continue;
                }
                match foreground() {
                    Ok(f) => {
                        let has_bare_keyboard_next = actions[index + 1..].iter().any(|next| {
                            next.action == "press" || (next.action == "type" && next.x.is_none())
                        });
                        // #46 P1 fix: If this step intentionally clicked a target window in the same batch
                        // (e.g. `[click(input), press(Ctrl+A)]`), accept the foreground switch to that clicked window!
                        let intentional_click_focus = matches!(
                            a.action.as_str(),
                            "click" | "double_click" | "toggle" | "select"
                        ) && match (clicked_window, f) {
                            (Some((ch, cp)), Some((fh, fp))) => ch == fh || (cp != 0 && cp == fp),
                            _ => false,
                        };
                        if f != snap.foreground && has_bare_keyboard_next && !intentional_click_focus {
                            failure = Some("动作后输入焦点改变，已停止后续按键/文字输入；请根据新截图继续，不要重放整批".into());
                            break;
                        }
                        snap.foreground = f;
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            #[cfg(windows)]
            if batch.active() {
                if let Err(e) = batch.finish() {
                    failure.get_or_insert(e);
                }
                clipboard = crate::clipboard::sequence();
            }
            snap.invalidated = Some("动作已执行，请先观察新画面，不重放输入".into());
            *state = Some(snap);
            let (status, error_out) = finalize_status_and_error(failure, attempted);
            let has_failure = status != "executed";
            let mut result = json!({
                "status": status,
                "completedActions": completed,
                "inputAttempted": attempted,
                "error": error_out,
                "notes": request.notes,
            });
            if !semantic_applied.is_empty() {
                result["semanticActions"] = json!(semantic_applied);
            }
            if let Some(notice) = executed_notice(&actions, completed, request.notes.as_deref()) {
                result["executedNotice"] = json!(notice);
            }
            if !has_failure && request.feedback.as_deref() == Some("elements") {
                // Wave B2 Text-First feedback: skip screenshot capture/encode and return structured controls + diff.
                let target_hwnd = state.as_ref().and_then(|s| s.foreground.map(|(h, _)| h));
                attach_elements_feedback(&owner, target_hwnd, &mut state, &mut result);
            } else if status != "user_intervened" && (has_failure || request.feedback.as_deref() != Some("none")) {
                observe_with_opts(
                    &owner,
                    feedback_window,
                    monitor_id,
                    request.feedback.as_deref() == Some("desktop"),
                    max_edge,
                    CaptureOpts {
                        settle: should_settle_after(&actions, completed),
                        allow_fg_change: true,
                        crop_to_window: feedback_wgc.is_some() && request.feedback.as_deref() != Some("desktop"),
                        allow_ocr: false,
                        ..CaptureOpts::default()
                    },
                    &mut state,
                    &mut result,
                );
            }
            let after_fg = state.as_ref().and_then(|s| s.foreground).or_else(|| foreground().ok().flatten());
            let after_seen = state
                .as_ref()
                .and_then(|s| s.delivered.iter().find(|d| d.stream == shot.image_id))
                .map(|d| Arc::clone(&d.seen));
            // #46 P1 + #49 P2-1: Reuse cached `HasKeyboardFocus` from the UIA pass (0ms, no 85ms serial stall!),
            // falling back to `uia::focused_element()` only when no UIA pass ran, and denoise DirectUI top-level windows.
            #[cfg(windows)]
            let focus_json = if !bg && completed > 0 && status != "user_intervened" {
                let cached = state.as_ref().and_then(|s| s.last_focused.clone());
                let focused = cached.or_else(|| {
                    (request.feedback.as_deref() == Some("none")).then(uia::focused_element).flatten()
                });
                focused.map(|f| format_focus_delta(&f))
            } else {
                None
            };
            #[cfg(not(windows))]
            let focus_json: Option<Value> = None;
            result["delta"] = compute_post_action_delta(
                pre_fg,
                after_fg,
                pre_seen.as_deref(),
                after_seen.as_deref(),
                focus_json,
            );
            if direct {
                if let Some(changed) = background::foreground_notice(foreground_before, real_foreground().ok().flatten()) {
                    result["foregroundChanged"] = changed;
                }
            }
            if let Some(copied) = crate::clipboard::copied_since(clipboard).or(copied_before_paste) { result["clipboard"] = copied; }
            if !frames.is_empty() {
                frames.extend(result["images"].as_array().cloned().unwrap_or_default());
                result["images"] = json!(frames);
            }
            Ok(result)
        }
        _ => Err("未知剑来操作；可用：windows/screenshot/act/activate/recall/run/experience_search/experience_save/experience_feedback，切窗用activate+windowId".into()),
    }
}
fn compute_post_action_delta(
    pre_fg: Option<(u32, u32)>,
    after_fg: Option<(u32, u32)>,
    pre_seen: Option<&xcap::image::RgbaImage>,
    after_seen: Option<&xcap::image::RgbaImage>,
    focus: Option<Value>,
) -> Value {
    let window_changed = pre_fg != after_fg;
    let mut changed_count = 0usize;
    let mut changed_region: Option<[u32; 4]> = None;
    let mut pixels_changed = false;
    if let (Some(before), Some(after)) = (pre_seen, after_seen) {
        if let Some(tiles) = changed_tiles(before, after, None) {
            let (w, h) = after.dimensions();
            let cols = w.div_ceil(32) as usize;
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
            for (idx, changed) in tiles.iter().enumerate() {
                if *changed {
                    changed_count += 1;
                    let col = (idx % cols) as u32;
                    let row = (idx / cols) as u32;
                    x0 = x0.min(col * 32);
                    y0 = y0.min(row * 32);
                    x1 = x1.max(((col + 1) * 32).min(w));
                    y1 = y1.max(((row + 1) * 32).min(h));
                }
            }
            if changed_count > 0 && x1 > x0 && y1 > y0 {
                pixels_changed = true;
                changed_region = Some([x0, y0, x1 - x0, y1 - y0]);
            }
        } else {
            // Dimensions changed between frames -> treat as visual change.
            pixels_changed = true;
        }
    }
    let mut delta = json!({
        "changed": pixels_changed || window_changed,
        "changedTiles": changed_count,
        "windowChanged": window_changed,
    });
    if let Some(region) = changed_region {
        delta["changedRegion"] = json!(region);
    }
    if let Some(f) = focus {
        delta["focus"] = f;
    }
    delta
}

/// #49 P2-1: Denoises DirectUI top-level window focus (`role="窗口"/"window"` && `!editable`)
/// so models are never misled into thinking clicking inside WeCom/WeChat/Qt canvas failed to focus.
#[cfg(windows)]
fn format_focus_delta(f: &uia::FocusedInfo) -> Value {
    if f.is_top_level_window && !f.editable {
        return json!({
            "role": f.role,
            "name": f.name,
            "directUiTopLevel": true,
            "note": "自绘顶层窗口，无法通过 UIA 判断内部子输入区焦点",
        });
    }
    let mut obj = json!({
        "role": f.role,
        "name": f.name,
        "editable": f.editable,
    });
    if let Some(ref val) = f.value {
        obj["value"] = json!(val);
    }
    obj
}

/// Wave B2 Text-First `feedback: "elements"`: skips screenshot capture/encode and returns fresh
/// structured UIA/AX controls + compact `elementsDiff` + overlay/scroll hints directly.
fn attach_elements_feedback(
    owner: &str,
    target_hwnd: Option<u32>,
    state: &mut Option<Snapshot>,
    result: &mut Value,
) {
    let _ = owner;
    #[cfg(windows)]
    {
        let hwnd = target_hwnd.or_else(|| foreground().ok().flatten().map(|(h, _)| h));
        let Some(hwnd) = hwnd else { return };
        let Ok(report) = uia::start_fast(hwnd, 70, None).and_then(|p| p.wait()) else {
            return;
        };
        let mut lines = Vec::new();
        let mut summaries = Vec::new();
        for (i, item) in report.items.iter().enumerate() {
            let cid = i + 1;
            let (cx, cy) = (item.rect.0 + item.rect.2 / 2, item.rect.1 + item.rect.3 / 2);
            let mut line = format!("[{cid}] {}", item.role);
            if !item.name.is_empty() {
                line.push_str(&format!(" \"{}\"", item.name.replace('\n', " ").replace('"', "'")));
            }
            let mut state_bits = String::new();
            if let Some(val) = item.value.as_deref().filter(|v| !v.is_empty() && *v != item.name) {
                let sv = val.replace('\n', " ").replace('"', "'");
                line.push_str(&format!(" val=\"{sv}\""));
                state_bits.push_str(&format!("val={sv};"));
            }
            if let Some(ch) = item.checked {
                line.push_str(if ch { " [checked]" } else { " [unchecked]" });
                state_bits.push_str(if ch { "checked;" } else { "unchecked;" });
            }
            if item.disabled {
                line.push_str(" [disabled]");
                state_bits.push_str("disabled;");
            }
            if item.editable { line.push_str(" [editable]"); }
            if item.in_overlay { line.push_str(" [overlay]"); }
            line.push_str(&format!(" screen=({cx},{cy})"));
            lines.push(line);
            summaries.push(ElementSummary {
                key: format!("{}|{}|{}", item.role, item.automation_id, item.name),
                label: format!("[{cid}] {} \"{}\"", item.role, item.name.replace('\n', " ")),
                state: state_bits,
            });
        }
        let diff = state
            .as_ref()
            .and_then(|s| s.last_elements_sig.as_ref())
            .filter(|(prev_h, _)| *prev_h == hwnd)
            .and_then(|(_, prev)| compute_elements_diff(prev, &summaries));
        if let Some(snap) = state.as_mut() {
            if !summaries.is_empty() {
                snap.last_elements_sig = Some((hwnd, summaries));
            }
            snap.last_focused = report.focused.clone();
        }
        if !lines.is_empty() {
            result["elements"] = json!(lines.join("\n"));
            result["elementCount"] = json!(lines.len());
        }
        if let Some(d) = diff {
            result["elementsDiff"] = json!(d);
        }
        if let Some(ov) = report.overlay {
            result["overlay"] = json!({"kind": ov.kind, "hasConfirm": ov.has_confirm});
        }
        if let Some(sc) = report.scroll {
            result["scrollHint"] = json!(format!(
                "主内容区仍有下方内容（已滚 {:.0}%，可视约 {:.0}%），可用 scroll 查看更多。",
                sc.percent, sc.view_size
            ));
        }
        result["feedbackMode"] = json!("elements");
    }
    #[cfg(target_os = "macos")]
    {
        let _ = state;
        let pid = target_hwnd
            .and_then(|id| window(id).ok().and_then(|w| w.pid().ok()))
            .or_else(|| real_foreground().ok().flatten().map(|(_, p)| p));
        if let Some(pid) = pid {
            if let Ok(ax_items) = background::mac_collect_ax(pid, 6, 60, None) {
                let lines: Vec<String> = ax_items
                    .iter()
                    .enumerate()
                    .map(|(i, it)| format!("[{}] {} \"{}\"", i + 1, it.role, it.name))
                    .collect();
                if !lines.is_empty() {
                    result["elements"] = json!(lines.join("\n"));
                    result["elementCount"] = json!(lines.len());
                }
                result["feedbackMode"] = json!("elements");
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (target_hwnd, state, result);
    }
}

fn should_settle_after(actions: &[Action], completed: usize) -> bool {
    actions.iter().take(completed).any(|a| {
        matches!(a.action.as_str(), "click" | "double_click" | "press" | "dismiss" | "type" | "toggle" | "select")
    })
}

// Feedback stays on the input image's monitor (or WGC cropped window), never on whichever popup gained focus.
fn observe(owner: &str, previous_window: Option<u32>, monitor_id: Option<u32>, desktop: bool, max_edge: u32, state: &mut Option<Snapshot>, result: &mut Value) {
    observe_with_opts(
        owner,
        previous_window,
        monitor_id,
        desktop,
        max_edge,
        CaptureOpts { settle: false, allow_fg_change: true, allow_ocr: false, ..CaptureOpts::default() },
        state,
        result,
    );
}

fn observe_with_opts(
    owner: &str,
    previous_window: Option<u32>,
    monitor_id: Option<u32>,
    desktop: bool,
    max_edge: u32,
    opts: CaptureOpts<'_>,
    state: &mut Option<Snapshot>,
    result: &mut Value,
) {
    if background::active() {
        match capture(owner, previous_window, None, None, max_edge, opts, state) {
            Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
            Err(e) => result["observationError"] = json!(e),
        }
        return;
    }
    let (cap_win, cap_mon) = if desktop {
        (None, None)
    } else if opts.crop_to_window && previous_window.is_some() {
        (previous_window, None)
    } else {
        (None, monitor_id)
    };
    let observation = capture(owner, cap_win, cap_mon, None, max_edge, opts, state);
    match observation {
        Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
        Err(e) => result["observationError"] = json!(e),
    }
}

fn has_target(args: &Value) -> bool {
    args["actions"].as_array().into_iter().flatten().chain(std::iter::once(&args["action"])).any(|a| a["target"].is_string())
}

pub(crate) async fn execute(root: &Path, args: &Value, owner: &str) -> Result<Value> {
    execute_cancellable(root, args, owner, None).await
}

/// Cancellation-aware desktop automation entrypoint for Wave 2 orchestration (Lyra / MCP).
/// Keeps `execute()` 100% backward compatible while propagating cancellation into waits,
/// glide motion, batch action loops, settle sampling, and clipboard waits.
pub(crate) async fn execute_cancellable(
    root: &Path,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value> {
    if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(CANCELLED.into());
    }
    let args = tolerate_slips(args);
    // 观察只给已点亮的光效续期；真正点亮在拿到输入闸门时（act/activate）。
    // 后台模式不碰用户的指针与前台，经验读写不操作桌面，都不续期。
    #[cfg(windows)]
    if args["background"] != json!(true) && !crate::tool_experience::is_operation(&args) {
        crate::agent_glow::touch();
    }
    if args["background"] != json!(true) && !crate::tool_experience::is_operation(&args) {
        // 记下是谁在用桌面：用户按 Esc 时停的就是它。
        *lock_mutex(&DESKTOP_OWNER) = Some(owner.to_string());
    }
    execute_inner(root, &args, owner, cancelled).await
}

/// look/vision are unused but still tolerated, and a lone `action` (chrome's shape, often reused by
/// weaker models such as DeepSeek) becomes a one-item batch; the desktop request schema stays strict.
fn tolerate_slips(args: &Value) -> Value {
    let mut inner = args.clone();
    if let Some(map) = inner.as_object_mut() {
        map.remove("look"); map.remove("vision");
        if !map.contains_key("actions") && map.get("action").is_some_and(Value::is_object) {
            let action = map.remove("action").unwrap();
            map.insert("actions".into(), json!([action]));
        }
        if let Some(actions) = map.get_mut("actions").and_then(Value::as_array_mut) {
            for action in actions { normalize_action(action); }
        }
    }
    inner
}

/// 弱模型（Devin 等）反复搞错的动作形状：动作名写在 `type` 上、拿 text/key 当动作名、
/// 坐标写成字符串或小数。这些写法没有歧义，归一后直接执行比退回让模型重试更快也更稳；
/// 其余字段仍走严格 schema，真正说不清的形状照旧报错。
fn normalize_action(action: &mut Value) {
    let Some(map) = action.as_object_mut() else { return };
    if !map.contains_key("action") {
        if let Some(kind) = map.remove("op").or_else(|| map.remove("type")).filter(Value::is_string) {
            map.insert("action".into(), kind);
        }
    }
    for (from, to) in [("keys", "key"), ("value", "text"), ("content", "text"), ("to_x", "toX"), ("to_y", "toY"),
        ("duration", "ms"), ("durationMs", "ms"), ("duration_ms", "ms"),
        ("timeout", "timeoutMs"), ("timeout_ms", "timeoutMs"), ("poll", "pollMs"), ("poll_ms", "pollMs")] {
        if !map.contains_key(to) { if let Some(v) = map.remove(from) { map.insert(to.into(), v); } }
    }
    for key in ["id", "x", "y", "toX", "toY", "delta", "ms", "timeoutMs", "pollMs"] {
        let fixed = match map.get(key) {
            Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
            Some(v) => v.as_f64().filter(|f| f.fract() != 0.0),
            None => None,
        };
        if let Some(v) = fixed { map.insert(key.into(), json!(v.round() as i64)); }
    }
    let canonical = match map.get("action").and_then(Value::as_str).unwrap_or_default() {
        "left_click" | "leftclick" | "mouse_click" | "single_click" | "tap" => "click",
        "doubleclick" | "dblclick" => "double_click",
        "mouse_move" | "mousemove" | "hover" | "moveto" => "move",
        "input" | "write" | "text" | "type_text" | "settext" | "send_text" => "type",
        "key" | "keys" | "keypress" | "key_press" | "hotkey" | "shortcut" | "press_key" | "sendkeys" => "press",
        "wheel" | "mouse_wheel" | "scroll_at" | "scrollat" => "scroll",
        "close_overlay" | "close_popup" | "dismiss_overlay" => "dismiss",
        "sleep" | "delay" => "wait",
        "waituntil" | "wait_for" | "waitfor" => "wait_until",
        "mouse_drag" | "drag_and_drop" | "dragto" => "drag",
        _ => "",
    };
    if !canonical.is_empty() { map.insert("action".into(), json!(canonical)); }
    match map.get("action").and_then(Value::as_str).unwrap_or_default() {
        "press" if !map.contains_key("key") => { if let Some(text) = map.remove("text") { map.insert("key".into(), text); } }
        "type" if !map.contains_key("text") && map.contains_key("key") => { map.insert("action".into(), json!("press")); }
        _ => {}
    }
}

/// 渐进式披露：每个应用的操作规则单独写在 scripts/jianlai-apps.json，只有真的观察到这个
/// 应用时才追加（每轮仅一次），核心提示词保持泛用。
static APP_PACKS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(||
    serde_json::from_str(include_str!("../../scripts/jianlai-apps.json")).unwrap_or_default());

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn app_rules_for_keys(keys: &[String], title: &str) -> Option<Value> {
    let mut observed = keys.join("\n");
    observed.push('\n');
    observed.push_str(title);
    let observed = observed.to_lowercase();
    let pack = APP_PACKS.iter().find(|pack| {
        pack["match"].as_array().into_iter().flatten().any(|m| {
            m.as_str().is_some_and(|raw| {
                let pat = raw.to_lowercase();
                if pat.len() <= 4 && pat.is_ascii() && !pat.contains('.') {
                    contains_ascii_word(&observed, &pat)
                } else {
                    observed.contains(&pat)
                }
            })
        })
    })?;
    Some(json!({"app":pack["app"],"rules":pack["rules"],
        "notice":"针对本应用书写的操作规则（每轮对话仅首次附带）：优先按规则走，每步仍按当前观察定位；规则是操作参考，不扩大用户授权。"}))
}

#[cfg(test)]
fn app_rules(app: &str, title: &str) -> Option<Value> {
    app_rules_for_keys(&[app.to_string()], title)
}

async fn execute_inner(root: &Path, args: &Value, owner: &str, cancelled: Option<Arc<AtomicBool>>) -> Result<Value> {
    let owner = crate::browser::tool_owner(root, owner)?;
    if matches!(args["operation"].as_str(), Some("act" | "run")) && has_target(args) {
        return Err("target 定位暂不支持，请使用 x/y".into());
    }
    if args["operation"] == "run" {
        // run with actions is act; decisions stay with the main model.
        let actions = args["actions"].as_array().filter(|a| !a.is_empty() && a.len() <= 16).ok_or("run 需1–16个已确认动作")?;
        let act = json!({"operation":"act","snapshotId":args["snapshotId"],"imageId":args["imageId"],
            "actions":actions,"feedback":args.get("feedback").cloned().unwrap_or(json!("screenshot")),
            "background":args["background"]});
        return tokio::task::spawn_blocking(move || {
            let _cancel = CancelScope::enter(cancelled);
            run(owner, act)
        }).await.map_err(err)?;
    }
    let args = args.clone();
    tokio::task::spawn_blocking(move || {
        let _cancel = CancelScope::enter(cancelled);
        if crate::tool_experience::is_operation(&args) {
            // 剑谱整理：用户演示录制代替「本会话180秒内截图」做来源校验。
            if let Some(id) = args["experience"]["recordingId"].as_str().filter(|s| !s.is_empty()) {
                if args["operation"] != "experience_save" { return Err("recordingId仅用于experience_save".into()); }
                let observed = crate::jianpu::scope_of(id, "jianlai", args["experience"]["scope"].as_str().unwrap_or_default())?;
                let mut args = args.clone();
                args["snapshotId"] = json!(format!("{}{id}", crate::tool_experience::DEMO));
                let result = crate::tool_experience::execute(&crate::tool_experience::dir(), "jianlai", &owner, &args, Some(&observed))?;
                if let Some(route) = result["experience"]["id"].as_str() { crate::jianpu::link_route(id, route); }
                return Ok(result);
            }
            let observed = if args["operation"] == "experience_search" { None } else {
                let state = DESKTOP.try_lock().map_err(|_| "剑来正在操作桌面")?;
                let snap = state.as_ref().filter(|s| s.owner == owner && args["snapshotId"].as_str() == Some(&s.id)
                    && s.taken.elapsed() <= Duration::from_secs(180)).ok_or("保存/反馈经验前需本会话最新截图（180秒内）")?;
                let id = snap.window.or(snap.foreground.map(|(id, _)| id)).ok_or("请截目标应用窗口后记录经验")?;
                let app_name = window_label(id)
                    .map(|(app, _)| app)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| window(id).ok().and_then(|w| w.app_name().ok()))
                    .ok_or("无法读取目标应用名，请先重新观察窗口")?;
                Some(crate::tool_experience::scope("jianlai", &app_name)?)
            };
            if args["operation"] == "experience_save" {
                return crate::tool_experience::execute_async(&crate::tool_experience::dir(), "jianlai", &owner, &args, observed.as_deref());
            }
            return crate::tool_experience::execute(&crate::tool_experience::dir(), "jianlai", &owner, &args, observed.as_deref());
        }
        let entering = matches!(args["operation"].as_str(), Some("windows" | "screenshot" | "activate"));
        let mut result = run(owner.clone(), args)?;
        // #46 B3: Unified dual-key lookup across PE FileDescription + exe_stem + exe_stem.exe.
        let id = result["windowId"].as_u64().or(result["foreground"][0].as_u64());
        if let Some((app, keys, title)) = id.filter(|_| entering).and_then(|id| window_label_keys(id as u32)) {
            let exp_dir = crate::tool_experience::dir();
            if let Some(hint) = keys
                .iter()
                .find_map(|k| crate::tool_experience::hint(&exp_dir, "jianlai", &owner, k))
            {
                result["experienceHint"] = hint;
            }
            if let Some(rules) = app_rules_for_keys(&keys, &title)
                .filter(|_| crate::tool_experience::once_per_turn(&owner, &format!("app-rules\n{app}")))
            {
                result["appRules"] = rules;
            }
        }
        Ok(result)
    })
        .await
        .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_rects_round_trip_to_the_image_pixels_they_will_click() {
        // 负坐标屏 + 裁剪 + 缩放：UIA 矩形按屏幕像素给出，换算回来必须落在同一格附近。
        let shot = Shot {
            image_id: "monitor-0-region".into(),
            surface: Surface { id: 0, pid: None, x: -1920, y: 120, width: 1920, height: 1080 },
            pixels: (1600, 900),
            source_pixels: (1920, 1080),
            region: Some(Region { x: 100, y: 50, width: 800, height: 600 }),
            overlay: None,
            desktop_capture: true,
            wgc_window: None,
            host_monitor_id: Some(0),
        };
        for (x, y) in [(0_i32, 0_i32), (1, 1), (799, 599), (400, 300)] {
            // point() 瞄准像素中心，反算回来允许一个像素内的整数截断。
            let screen = point(&shot, Some(x), Some(y)).expect("in range");
            let back = source_to_image(&shot, screen_to_source(&shot, screen.0, screen.1));
            assert!((back.0 - x as f64).abs() <= 1.0 && (back.1 - y as f64).abs() <= 1.0, "pixel {x},{y} -> {back:?}");
        }
        // 裁剪区左上角正好是图片 (0,0)，差一个 region 偏移就会被这里抓住。
        let (x0, y0) = source_to_image(&shot, screen_to_source(&shot, -1920 + 100, 120 + 50));
        assert!(x0.abs() < 1e-6 && y0.abs() < 1e-6, "{x0},{y0}");
    }
    #[test]
    fn lyra_shots_live_under_session_tool_results_and_others_stay_global() {
        let session = std::env::temp_dir().join("alkaid").join("tool-results").join("abc-1");
        assert_eq!(shot_folder(&session.to_string_lossy(), "browser-shots"), session.join("browser-shots"));
        for owner in ["3f2a-uuid".into(), session.join("..").to_string_lossy().into_owned(), session.with_file_name("a b").to_string_lossy().into_owned()] {
            assert!(!shot_folder(&owner, "desktop-shots").starts_with(session.parent().unwrap()), "{owner}");
        }
    }
    #[cfg(windows)]
    #[test]
    fn desktop_requests_restore_the_callers_dpi_context_on_error() {
        use windows_sys::Win32::UI::HiDpi::*;
        unsafe {
            let original = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
            assert!(!original.is_null());
            let before = GetThreadDpiAwarenessContext();
            // Rejected before capture or input: safe to run without touching the desktop.
            let result = run_inner("dpi-test".into(),json!({"operation":"screenshot","maxEdge":1}));
            let restored = AreDpiAwarenessContextsEqual(before,GetThreadDpiAwarenessContext());
            SetThreadDpiAwarenessContext(original);
            assert!(result.unwrap_err().contains("maxEdge"));
            assert_ne!(restored,0,"blocking-pool callers must not inherit our physical coordinate scope");
        }
    }

    #[test]
    fn nova_refreshes_do_not_force_new_desktop_frames() {
        use xcap::image::{Rgba, RgbaImage};
        use crate::visual_guard::PixelRect;
        let dir = tempfile::tempdir().unwrap();
        let page = RgbaImage::from_pixel(640, 480, Rgba([255, 255, 255, 255]));
        let ignored = [PixelRect { left:0, top:0, right:96, bottom:480 },
            PixelRect { left:560, top:400, right:640, bottom:480 }];
        let deliver = |id: &str, prior: Option<&Delivered>, image: &RgbaImage, regions: &[PixelRect]| {
            let mut entry = json!({"imageId":"monitor-1","snapshotId":id,"ignoredRegions":regions});
            let frame = crate::visual_guard::deliver_frame(&mut entry, prior, Some("monitor-1".into()),
                nova_regions::comparison_pixels(image, regions), Some(image), dir.path().join(format!("{id}.webp"))).unwrap();
            (entry, frame.unwrap())
        };
        let (_, base) = deliver("key", None, &page, &ignored);
        let saved = xcap::image::open(&base.path).unwrap().to_rgba8();
        assert_eq!(saved, page, "actual screenshot must not be blacked out or lose pixels");
        let mut refresh = page.clone();
        refresh.put_pixel(48, 32, Rgba([0,0,0,255]));
        refresh.put_pixel(608, 448, Rgba([0,0,0,255]));
        let (same, _) = deliver("refresh", Some(&base), &refresh, &ignored);
        assert_eq!(same["unchanged"], true);
        refresh.put_pixel(320, 240, Rgba([0,0,0,255]));
        let (target, next) = deliver("target", Some(&base), &refresh, &ignored);
        assert!(target["unchanged"].is_null() && next.path != base.path);
        // Moving/removing an exclusion must expose the real scene, not preserve stale hidden pixels.
        let (revealed, _) = deliver("revealed", Some(&next), &refresh, &[]);
        assert!(revealed["unchanged"].is_null());
    }

    #[test]
    fn monitor_frames_keep_independent_bases() {
        use xcap::image::{Rgba, RgbaImage};
        let dir = tempfile::tempdir().unwrap();
        let page = RgbaImage::from_pixel(320, 320, Rgba([255,255,255,255]));
        let shot = Shot { image_id:"monitor-1".into(), surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
            pixels:(320,320), source_pixels:(3840,2160), region:None, overlay:None, desktop_capture:true, wgc_window:None, host_monitor_id:Some(1) };
        let other = Shot { image_id:"monitor-2".into(), surface:Surface{id:2,x:0,y:0,..shot.surface.clone()}, ..shot.clone() };
        let deliver = |shot: &Shot, prior: Option<&Delivered>, name: &str, pixels: &RgbaImage| {
            let mut entry = json!({"imageId":shot.image_id,"snapshotId":name,
                "desktopBounds":{"x":shot.surface.x,"y":shot.surface.y,"width":shot.surface.width,"height":shot.surface.height},
                "originalWidth":shot.source_pixels.0,"originalHeight":shot.source_pixels.1});
            let frame = crate::visual_guard::deliver_frame(&mut entry,prior,Some(shot.image_id.clone()),pixels.clone(),None,dir.path().join(format!("{name}.webp"))).unwrap();
            (entry, frame.unwrap())
        };
        let (_, first) = deliver(&shot,None,"first",&page);
        let (_, second) = deliver(&other,None,"second",&page);
        let (entry, _) = deliver(&shot,Some(&first),"same",&page);
        assert_eq!(entry["unchanged"], true);
        let (entry, _) = deliver(&other,Some(&second),"same-other",&page);
        assert_eq!(entry["unchanged"], true);
        let (entry, _) = deliver(&other,Some(&first),"wrong-stream",&page);
        assert!(entry["unchanged"].is_null());
        // Layout/native scale changes must reset the basis even if delivered dimensions are identical.
        for moved in [Shot{surface:Surface{x:10,..shot.surface.clone()},..shot.clone()},
            Shot{source_pixels:(1920,1080),..shot.clone()}] {
            let (entry,_) = deliver(&moved,Some(&first),"new-basis",&page);
            assert!(entry["unchanged"].is_null());
        }
        // Full-image coordinates map through a fractional scale and negative monitor origin.
        assert_eq!(point(&shot,Some(150),Some(150)).unwrap(),(-1017,407));
        assert!(point(&shot,Some(320),Some(0)).is_err());
        assert!(point(&shot,Some(-1),Some(0)).is_err());
        assert!(action_shot(&[shot.clone(),other.clone()],None).is_err());
        assert_eq!(action_shot(&[shot.clone(),other],Some("monitor-1")).unwrap().image_id,"monitor-1");
    }
    #[test]
    fn lone_action_becomes_a_one_item_batch() {
        let click = json!({"action":"click","x":1,"y":2});
        let args = tolerate_slips(&json!({"operation":"act","snapshotId":"s","action":click,"look":true}));
        assert_eq!(args, json!({"operation":"act","snapshotId":"s","actions":[click]}));
        assert!(serde_json::from_value::<Request>(args).is_ok());
        // Ambiguous shapes stay untouched so the strict schema still reports them.
        let both = json!({"operation":"act","action":click,"actions":[]});
        assert_eq!(tolerate_slips(&both), both);
    }
    #[test]
    fn weak_model_action_shapes_are_normalized_instead_of_bounced() {
        let args = tolerate_slips(&json!({"operation":"act","snapshotId":"s","actions":[
            {"type":"left_click","x":"12","y":34.6},
            {"action":"text","value":"hi"},
            {"action":"key","text":"Enter"},
            {"action":"sleep","duration":200}]}));
        assert_eq!(args["actions"], json!([
            {"action":"click","x":12,"y":35},
            {"action":"type","text":"hi"},
            {"action":"press","key":"Enter"},
            {"action":"wait","ms":200}]));
        assert!(serde_json::from_value::<Request>(args).is_ok());
    }
    #[test]
    fn app_rules_only_follow_the_observed_app() {
        let pack = app_rules("Excel.exe", "销售表 - Excel").expect("表格类规则");
        assert!(pack["rules"].as_array().unwrap().iter().any(|r| r.as_str().unwrap_or_default().contains("名称框")));
        let chat = app_rules("WXWork.exe", "企业微信").expect("聊天类规则");
        assert!(chat["rules"].as_array().unwrap().iter().any(|r| r.as_str().unwrap_or_default().contains("不要传 submit=true")));
        assert!(app_rules("explorer.exe", "文档").is_some());
        assert!(app_rules("SomeInternalTool.exe", "面板").is_none(), "没写规则的应用不追加提示词");
    }
    #[test]
    fn target_actions_map_through_the_guarded_point() {
        assert!(has_target(&json!({"actions":[{"action":"press","key":"Enter"},{"action":"click","target":"v2"}]})));
        assert!(has_target(&json!({"action":{"action":"click","target":"搜索框"}})));
        assert!(!has_target(&json!({"actions":[{"action":"click","x":1,"y":2}]})));
        // Image pixel (800,400) → desktop surface, through the same region/DPI mapping as x/y input.
        let shot = Shot { image_id:"crop".into(), surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
            pixels:(1600,800),source_pixels:(3840,2160),region:Some(Region{x:200,y:100,width:800,height:400}),overlay:None,desktop_capture:false,wgc_window:None,host_monitor_id:Some(1) };
        assert_eq!(point(&shot, Some(800), Some(400)).unwrap(), (-1620,50));
    }    #[test]
    fn local_image_regions_and_actual_pointer_validation() {
        let shot=Shot {image_id:"crop".into(),surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
            pixels:(400,200),source_pixels:(3840,2160),region:Some(Region{x:200,y:100,width:800,height:400}),overlay:None,desktop_capture:false,wgc_window:None,host_monitor_id:Some(1)};
        let region=image_region(&shot,Region{x:50,y:25,width:100,height:50}).unwrap();
        assert_eq!((region.x,region.y,region.width,region.height),(300,150,200,100));
        assert!(image_region(&shot,Region{x:399,y:0,width:2,height:1}).is_err());
        assert!(pointer_matches((-1920,-100),(-1919,-99)));
        assert!(pointer_matches((-1920,-100),(-1918,-98)));
        assert!(!pointer_matches((-1920,-100),(-1917,-100)));
        assert!(!pointer_matches((2250,55),(2250,58)));
        // VIRTUALDESK mapping: Windows floors n*size/65536; edges and negative origins must land exactly.
        for (origin, size) in [(-1920, 4480), (0, 1920), (-3840, 11520)] {
            for p in [origin, origin + 1, origin + size / 2, origin + size - 1] {
                let n = virtual_desk_coordinate(p, origin, size) as i64;
                assert_eq!(origin as i64 + n * size as i64 / 65536, p as i64);
            }
        }
        assert_eq!(virtual_desk_coordinate(-5000, -1920, 4480), 0);
        assert!(!pointer_matches((2250,55),(2054,188))); // Reported multi-monitor miss is not rounding.
        assert!(!pointer_matches((i32::MIN,0),(i32::MAX,0)));
        let bad=run("test".into(),json!({"operation":"act","regionSpace":"unknown"})).unwrap();
        assert_eq!(bad["status"],"not_executed");
    }
    #[test]
    fn observation_samples_once_even_with_animation_or_delayed_content() {
        use xcap::image::{Rgba, RgbaImage};
        let old = RgbaImage::from_pixel(100, 100, Rgba([255, 255, 255, 255]));
        let new = RgbaImage::from_pixel(100, 100, Rgba([0, 0, 0, 255]));
        let mut caret = old.clone();
        caret.put_pixel(40, 5, Rgba([0, 0, 0, 255]));
        assert_eq!(changed_tiles(&old, &caret, None).unwrap().iter().filter(|c| **c).count(), 1);
        assert!(changed_tiles(&old, &caret, None).unwrap()[1]);
        assert!(changed_tiles(&old, &RgbaImage::new(101, 100), None).is_none());

        // Single-frame observation must not chase either a blinking caret or a full-screen animation.
        for moving in [&caret, &new] {
            let mut calls = 0;
            for expected in [&old, moving, &old, moving] {
                let before = calls;
                let (frame, report, overlay) = sample_image(|| {
                    calls += 1;
                    Ok(CapturedFrame {
                        image: Arc::new(if calls % 2 == 1 { old.clone() } else { moving.clone() }),
                        fresh: true,
                        dirty_rects: None,
                    })
                }, None).unwrap();
                assert_eq!(calls, before + 1);
                assert_eq!(frame.as_ref(), expected);
                assert_eq!(report["samples"], 1);
                assert_eq!(report["status"], "not_checked");
                assert!(report.get("ignoredMotion").is_none());
                assert!(overlay.is_none());
            }
        }
        // Delayed content is not polled implicitly; return the current frame without claiming readiness.
        let (frame, _, _) = sample_image(|| Ok(CapturedFrame { image: Arc::new(old), fresh: true, dirty_rects: None }), None).unwrap();
        assert_ne!(frame.as_ref(), &new);
        assert!(matches!(sample_image(|| Err("capture failed".into()), None), Err(e) if e == "capture failed"));
        let result = run("validation".into(), json!({"operation":"act", "snapshotId":"old", "unexpected":true, "notes":"unverified notes"})).unwrap();
        assert_eq!(result["operation"], "act");
        assert_eq!(result["basedOnSnapshotId"], "old");
        assert_eq!(result["verification"], "unverified");
        assert!(result.get("verificationNotice").is_none());
        assert_eq!(result["status"], "not_executed");
        assert_eq!(result["completedActions"], 0);
        assert_eq!(result["inputAttempted"], false);
        assert!(result["error"].is_string());
        assert_eq!(result["notes"], "unverified notes");
    }
    #[test]
    fn post_action_settle_waits_for_async_ui_switch_and_bounds_video_motion() {
        use xcap::image::{Rgba, RgbaImage};
        let transition = RgbaImage::from_pixel(128, 128, Rgba([255, 255, 255, 255]));
        let switched = RgbaImage::from_pixel(128, 128, Rgba([20, 20, 20, 255]));
        let mut caret = switched.clone();
        caret.put_pixel(40, 5, Rgba([255, 255, 255, 255]));

        // 1) Async UI transition: frame 1 is half-rendered, frame 2 switches, frame 3 stabilizes.
        let mut seq = [transition.clone(), switched.clone(), switched.clone()].into_iter();
        let mut sleeps = 0;
        let (frame, report, _) = sample_settled_with(
            || Ok(seq.next().unwrap()),
            None,
            Duration::from_millis(140),
            4,
            |_| sleeps += 1,
        ).unwrap();
        assert_eq!(frame, switched);
        assert_eq!(report["status"], "settled");
        assert_eq!(report["samples"], 3);
        assert_eq!(sleeps, 2);

        // 2) Blinking caret (<=2 changed tiles) settles on the second sample without extra waiting.
        let mut caret_seq = [switched.clone(), caret.clone()].into_iter();
        let (frame, report, _) = sample_settled_with(
            || Ok(caret_seq.next().unwrap()),
            None,
            Duration::from_millis(140),
            4,
            |_| {},
        ).unwrap();
        assert_eq!(frame, caret);
        assert_eq!(report["status"], "settled");
        assert_eq!(report["samples"], 2);
        assert_eq!(report["changedTiles"], 1);

        // 3) Full-screen continuous motion stops at max_samples with timed_out and returns latest frame.
        let mut ticks = 0usize;
        let (frame, report, _) = sample_settled_with(
            || {
                ticks += 1;
                Ok(if ticks % 2 == 1 { transition.clone() } else { switched.clone() })
            },
            None,
            Duration::from_millis(140),
            4,
            |_| {},
        ).unwrap();
        assert_eq!(ticks, 4);
        assert_eq!(frame, switched);
        assert_eq!(report["status"], "timed_out");
        assert_eq!(report["samples"], 4);

        // 4) Action gating: interactive UI actions settle; pure move/wait/scroll stay single-frame.
        let parse = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();
        assert!(should_settle_after(&parse(json!([{"action":"click","x":1,"y":1}])), 1));
        assert!(should_settle_after(&parse(json!([{"action":"type","text":"hi"}])), 1));
        assert!(should_settle_after(&parse(json!([{"action":"press","key":"Enter"}])), 1));
        assert!(!should_settle_after(&parse(json!([{"action":"move","x":1,"y":1},{"action":"wait","ms":50},{"action":"scroll","delta":3}])), 3));
        assert!(!should_settle_after(&parse(json!([{"action":"click","x":1,"y":1}])), 0));
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a real desktop: cargo test --lib elements_reports_screen_pixels_without_a_snapshot -- --ignored"]
    fn elements_reports_screen_pixels_without_a_snapshot() {
        // 没有快照也要能读控件树：坐标原样是屏幕物理像素，不做图片换算。
        let own = std::process::id();
        let target = xcap::Window::all().ok().and_then(|all| {
            all.into_iter().find(|w| {
                w.pid().ok() != Some(own) && w.is_minimized().ok() == Some(false) && w.width().ok().unwrap_or(0) > 200
            })
        });
        let Some(window) = target else {
            eprintln!("skipped: 没有其它可见窗口可观察");
            return;
        };
        let request: Request = serde_json::from_value(json!({"operation":"elements","maxItems":5})).unwrap();
        let value = controls(window.id().unwrap(), None, &request).expect("controls");
        assert_eq!(value["coordinateSpace"], "screen-pixels");
        assert!(value["snapshotId"].is_null() && value["imageId"].is_null());
        for item in value["items"].as_array().unwrap().iter() {
            let (x, y) = (item["x"].as_i64().unwrap(), item["y"].as_i64().unwrap());
            let (w, h) = (item["width"].as_i64().unwrap(), item["height"].as_i64().unwrap());
            assert!(w > 0 && h > 0, "{item}");
            assert_eq!(item["center"]["x"].as_i64().unwrap(), x + w / 2);
            assert_eq!(item["center"]["y"].as_i64().unwrap(), y + h / 2);
        }
        eprintln!(
            "windowId={} items={} first={:?}",
            window.id().unwrap(),
            value["items"].as_array().unwrap().len(),
            value["items"].as_array().unwrap().first().map(|item| item["name"].clone())
        );
    }

    #[test]
    fn screen_space_skips_the_shot_and_keeps_keyboard_out() {
        let request = |v: Value| serde_json::from_value::<Request>(v).unwrap();
        let actions = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();
        // 屏幕空间允许负坐标（多显示器在左/上），图片空间仍必须有图。
        assert_eq!(resolve_point(None, Space::Screen, Some(-1200), Some(40)).unwrap(), (-1200, 40));
        assert!(resolve_point(None, Space::Image, Some(10), Some(10)).is_err());
        // 屏幕模式只做指针动作：键盘/文字的焦点校验必须先有一张观察。
        for batch in [json!([{"action":"type","text":"x"}]), json!([{"action":"press","key":"Enter"}])] {
            let err = screen_precheck(&request(json!({"operation":"act"})), &actions(batch)).unwrap_err();
            assert!(err.contains("type/press"), "{err}");
        }
        // 不需要也不接受观察/后台模式参数。
        let click = actions(json!([{"action":"click","x":1,"y":2}]));
        for extra in [json!({"background":true}), json!({"imageId":"i"}), json!({"snapshotId":"s"})] {
            let mut args = json!({"operation":"act"});
            for (key, value) in extra.as_object().unwrap() { args[key.as_str()] = value.clone(); }
            assert!(screen_precheck(&request(args), &click).is_err(), "{extra}");
        }
        assert!(screen_precheck(&request(json!({"operation":"act"})), &click).is_ok());
        // 坐标缺失仍按动作校验：scroll 需要定位点，drag 需要终点。
        assert!(screen_precheck(&request(json!({"operation":"act"})), &actions(json!([{"action":"scroll","delta":1}]))).is_err());
        assert!(screen_precheck(&request(json!({"operation":"act"})), &actions(json!([{"action":"drag","x":1,"y":2}]))).is_err());
    }

    #[test]
    fn taskbar_overlay_updates_only_exempt_unchanged_geometry() {
        use xcap::image::{Rgba, RgbaImage};
        use crate::taskbar_status::Rect;
        let original = RgbaImage::from_pixel(200, 200, Rgba([20,20,20,255]));
        let bounds = Rect { left:-50, top:-30, right:-20, bottom:30 };
        let shot = Shot { image_id:"crop".into(), surface:Surface{id:1,pid:None,x:-100,y:-50,width:100,height:100},
            pixels:(100,100), source_pixels:(200,200), region:Some(Region{x:40,y:40,width:100,height:100}),
            overlay:Some(bounds), desktop_capture:true, wgc_window:None, host_monitor_id:Some(1) };
        let exclude = overlay_region(&shot.surface, shot.source_pixels, shot.overlay).unwrap();
        assert_eq!(exclude, crate::visual_guard::PixelRect { left:100, top:40, right:160, bottom:160 });
        let mut updated = original.clone();
        for y in exclude.top..exclude.bottom { for x in exclude.left..exclude.right {
            updated.put_pixel(x,y,Rgba([220,220,220,255]));
        } }
        let action:Action = serde_json::from_value(json!({"action":"click","x":56,"y":60})).unwrap();
        assert_eq!(point(&shot,action.x,action.y).unwrap(),(-52,0));
        let still = |a: &RgbaImage, b: &RgbaImage, ex| !changed_tiles(a, b, ex).unwrap().contains(&true);
        assert!(still(&original,&updated,Some(exclude)));
        assert!(!still(&original,&updated,None));
        // Comparisons never mask or alter the pixels returned to the model.
        assert_eq!(updated.get_pixel(100,100).0,[220,220,220,255]);
        for current in [None, Some(Rect{left:-49,..bounds}), Some(Rect{right:-19,..bounds}),
            Some(Rect{top:-29,..bounds}), Some(Rect{bottom:31,..bounds})] {
            assert!(check_overlay(&shot,&action,current).unwrap().is_none());
        }
        let absent = Shot { overlay:None, ..shot.clone() };
        assert!(check_overlay(&absent,&action,Some(bounds)).unwrap().is_none());
        for value in [json!({"action":"click","x":60,"y":60}),
            json!({"action":"drag","x":56,"y":60,"toX":60,"toY":60})] {
            let inside:Action = serde_json::from_value(value).unwrap();
            assert!(check_overlay(&shot,&inside,Some(bounds)).is_err());
        }
        for y in 96..105 { for x in 92..100 { updated.put_pixel(x,y,Rgba([200,0,0,255])); } }
        assert!(!still(&original,&updated,Some(exclude)));
        let other_monitor = Surface { x:0,y:0,..shot.surface.clone() };
        assert!(overlay_region(&other_monitor,shot.source_pixels,Some(bounds)).is_none());
        let other_shot = Shot { surface:other_monitor, overlay:None, ..shot.clone() };
        assert!(check_overlay(&other_shot,&action,Some(bounds)).is_ok());
        let fractional = Surface { x:0,y:0,width:3,height:3,..shot.surface.clone() };
        assert!(overlay_region(&fractional,(2,2),Some(Rect{left:1,top:1,right:2,bottom:2})).is_none());
        assert!(overlay_region(&shot.surface,shot.source_pixels,None).is_none());
    }
    #[test]
    fn cursor_marker_tracks_actual_position_in_scaled_regions() {
        let surface = Surface { id:1, pid:None, x:-1920, y:-100, width:1920, height:1080 };
        let region = Region { x:200, y:100, width:800, height:400 };
        let original = xcap::image::RgbaImage::from_pixel(400, 200, xcap::image::Rgba([255,255,255,255]));
        let mut image = original.clone();
        assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1620,50)), Some((200,100)));
        let tip = image.get_pixel(200,100).0;
        assert!(tip[0] < 250 && tip != [255,255,255,255], "剑尖落在热点上: {tip:?}");
        let blade = image.get_pixel(208,107).0;
        assert!(blade[2] > blade[0] && blade[0] < 120 && blade != [255,255,255,255], "剑身自剑尖向右下延伸（曜石冷青）: {blade:?}");
        assert_eq!(image.get_pixel(190,90), original.get_pixel(190,90), "光晕之外不改动原图");
        assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1820,-50)), Some((0,0)));
        let unchanged = image.clone();
        assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1821,-50)), None);
        assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1420,-50)), None);
        assert_eq!(image, unchanged);
        // Round trip with a 1920→1600 downscale: image (485,151) clicks desktop (582,181) and is marked back there.
        let full = Surface { id:1, pid:None, x:0, y:0, width:1920, height:1080 };
        let mut shot = xcap::image::RgbaImage::new(1600, 900);
        assert_eq!(mark_cursor(&mut shot, &full, (1920,1080), None, (582,181)), Some((485,151)));
    }
    // Deterministic screenshot pipeline benchmark; no desktop input or live capture.
    #[test]
    #[ignore]
    fn screenshot_pipeline_benchmark() {
        let source = xcap::image::RgbaImage::from_fn(1920, 1080, |x, y| {
            let v = if (x / 120 + y / 24) % 2 == 0 { 245 } else { 45 };
            xcap::image::Rgba([v, v, v, 255])
        });
        let expected = xcap::image::imageops::resize(&source, 1600, 900, xcap::image::imageops::FilterType::Triangle);
        for _ in 0..3 {
            let started = Instant::now();
            let resized = xcap::image::DynamicImage::ImageRgba8(source.clone())
                .resize_exact(1600, 900, xcap::image::imageops::FilterType::Triangle).into_rgba8();
            let resize_ms = started.elapsed().as_millis();
            assert_eq!(resized, expected);
            let started = Instant::now();
            let encoded = crate::visual_guard::encode_webp(&resized).unwrap();
            let encode_ms = started.elapsed().as_millis();
            assert_eq!(xcap::image::load_from_memory(&encoded).unwrap().to_rgba8(), resized);
            eprintln!("screenshot pipeline (lossless WebP): resize={resize_ms}ms encode={encode_ms}ms bytes={}", encoded.len());
        }
    }
    #[cfg(windows)]
    #[test]
    fn windows_shortcuts() {
        for letter in b'a'..=b'z' {
            let lower = keys(&format!("Ctrl+{}", letter as char)).unwrap();
            let upper = keys(&format!("Ctrl+{}", letter.to_ascii_uppercase() as char)).unwrap();
            assert_eq!(lower, upper);
            assert_eq!(upper, vec![Key::Control, Key::Other(letter.to_ascii_uppercase() as u32)]);
        }
        assert_eq!(keys("Ctrl+Shift+S").unwrap(), vec![Key::Control, Key::Shift, Key::Other(0x53)]);
        assert_eq!(keys("Win+1").unwrap(), vec![Key::Meta, Key::Other(0x31)]);
        // Windows OEM punctuation shortcuts + literal `+` combos must map to physical VK codes, not Key::Unicode.
        assert_eq!(keys("Ctrl+-").unwrap(), vec![Key::Control, Key::Other(0xBD)]);
        assert_eq!(keys("Ctrl+=").unwrap(), vec![Key::Control, Key::Other(0xBB)]);
        assert_eq!(keys("Ctrl++").unwrap(), vec![Key::Control, Key::Other(0xBB)]);
        assert_eq!(keys("Ctrl+Shift++").unwrap(), vec![Key::Control, Key::Shift, Key::Other(0xBB)]);
        assert_eq!(keys("Ctrl+/").unwrap(), vec![Key::Control, Key::Other(0xBF)]);
        assert_eq!(keys("Ctrl+,").unwrap(), vec![Key::Control, Key::Other(0xBC)]);
        assert_eq!(keys("Ctrl+.").unwrap(), vec![Key::Control, Key::Other(0xBE)]);
        assert_eq!(keys("Ctrl+[").unwrap(), vec![Key::Control, Key::Other(0xDB)]);
        assert_eq!(keys("Ctrl+]").unwrap(), vec![Key::Control, Key::Other(0xDD)]);
        assert_eq!(keys("Ctrl+;").unwrap(), vec![Key::Control, Key::Other(0xBA)]);
        assert_eq!(keys("Ctrl+`").unwrap(), vec![Key::Control, Key::Other(0xC0)]);
        assert_eq!(keys("Insert").unwrap(), vec![Key::Other(0x2D)]);
        assert_eq!(keys("PrintScreen").unwrap(), vec![Key::Other(0x2C)]);
    }

    #[test]
    fn split_key_combo_handles_literal_plus_and_trailing_plus() {
        assert_eq!(split_key_combo("Ctrl+C"), vec!["Ctrl", "C"]);
        assert_eq!(split_key_combo("Ctrl++"), vec!["Ctrl", "+"]);
        assert_eq!(split_key_combo("Ctrl+Shift++"), vec!["Ctrl", "Shift", "+"]);
        assert_eq!(split_key_combo("+"), vec!["+"]);
    }

    #[test]
    fn adaptive_glide_batch_delay_dedup_delta_and_cancellation() {
        // Adaptive glide: intermediate batch steps stay within 30..=50ms.
        let short_ms = glide_ms_adaptive((0, 0), (1600, 900), true);
        assert!((30.0..=50.0).contains(&short_ms), "short_ms={short_ms}");
        assert!(glide_ms_adaptive((0, 0), (1600, 900), false) > 100.0);

        // #49 P0-1: Trailing reaction delay is preserved (130ms, never 0ms) so Sample 1 never grabs t≈0ms.
        let batch: Vec<Action> = serde_json::from_value(json!([
            {"action": "click", "x": 10, "y": 10},
            {"action": "click", "x": 20, "y": 20}
        ])).unwrap();
        assert_eq!(action_delay_for_batch(&batch, 0, true), Duration::from_millis(150));
        assert_eq!(action_delay_for_batch(&batch, 1, true), Duration::from_millis(130));
        assert_eq!(action_delay_for_batch(&batch, 1, false), Duration::from_millis(150));

        // Structured delta computes changed region and windowChanged cleanly.
        use xcap::image::{Rgba, RgbaImage};
        let a = RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255]));
        let mut b = a.clone();
        b.put_pixel(40, 70, Rgba([10, 10, 10, 255]));
        let d_same = compute_post_action_delta(Some((1, 10)), Some((1, 10)), Some(&a), Some(&a), None);
        assert_eq!(d_same["changed"], false);
        assert_eq!(d_same["changedTiles"], 0);
        assert!(d_same.get("changedRegion").is_none());

        let d_diff = compute_post_action_delta(
            Some((1, 10)),
            Some((2, 20)),
            Some(&a),
            Some(&b),
            Some(json!({"role": "edit", "name": "Search", "value": "hi", "editable": true})),
        );
        assert_eq!(d_diff["changed"], true);
        assert_eq!(d_diff["changedTiles"], 1);
        assert_eq!(d_diff["windowChanged"], true);
        assert_eq!(d_diff["changedRegion"], json!([32, 64, 32, 32]));
        assert_eq!(d_diff["focus"]["value"], "hi");

        // Cancellation propagates immediately to sleep_cancellable and lease_input_cancellable.
        let flag = Arc::new(AtomicBool::new(true));
        {
            let _scope = CancelScope::enter(Some(Arc::clone(&flag)));
            assert!(is_cancelled());
            let err = sleep_cancellable(Duration::from_secs(5)).unwrap_err();
            assert!(err.contains("取消"), "{err}");
        }
        assert!(!is_cancelled());
        let lease_err = lease_input_cancellable("jianlai", Duration::from_secs(1), Some(&flag)).unwrap_err();
        assert!(lease_err.contains("取消"), "{lease_err}");
    }
    #[test]
    fn glide_ends_exactly_and_stays_bounded() {
        for (from, to, bend) in [((0, 0), (800, 300), 0.1), ((500, 500), (10, 20), -0.1), ((7, 7), (7, 7), 0.05)] {
            assert_eq!(glide_at(from, to, bend, 0.0), from);
            assert_eq!(glide_at(from, to, bend, 1.0), to);
            let ms = glide_ms(from, to);
            assert!((55.0..=210.0).contains(&ms));
            let d = |p: (i32, i32)| ((to.0 - p.0) as f64).hypot((to.1 - p.1) as f64);
            let path: Vec<_> = (0..=50).map(|i| glide_at(from, to, bend, i as f64 / 50.0)).collect();
            // Approaches the target without overshooting or wandering back.
            assert!(path.windows(2).all(|w| d(w[1]) <= d(w[0]) + 1.0), "{from:?}->{to:?}");
        }
        assert!(glide_ms((0, 0), (2000, 0)) > glide_ms((0, 0), (50, 0)));
    }

    #[test]
    fn waits_are_not_paid_twice() {
        let actions: Vec<Action> = serde_json::from_value(json!([
            {"action":"click","x":10,"y":10}, {"action":"wait","ms":400},
            {"action":"type","text":"test"}, {"action":"wait","ms":500},
            {"action":"move","x":20,"y":20}, {"action":"click","x":20,"y":20},
            {"action":"type","text":"next"}
        ])).unwrap();
        let delays: Vec<_> = (0..actions.len()).map(|i| action_delay(&actions, i).as_millis()).collect();
        assert_eq!(delays, [0, 0, 0, 0, 0, 150, 150]);
        let chained: Vec<Action> = serde_json::from_value(json!([
            {"action":"click","x":10,"y":10}, {"action":"type","text":"a"},
            {"action":"press","key":"Enter"}, {"action":"press","key":"Tab"}
        ])).unwrap();
        let delays: Vec<_> = (0..chained.len()).map(|i| action_delay(&chained, i).as_millis()).collect();
        assert_eq!(delays, [150, 150, 50, 150]);
        for action in ["click", "double_click", "drag", "type", "press", "scroll", "dismiss", "wait", "move"] {
            let batch: Vec<Action> = serde_json::from_value(json!([{ "action": action }])).unwrap();
            assert_eq!(action_delay(&batch, 0).as_millis(), if matches!(action, "move" | "wait") { 0 } else { 150 }, "{action}");
        }
        let explicit: Vec<Action> = serde_json::from_value(json!([{"action":"press","key":"Ctrl+C"},{"action":"wait","ms":400}])).unwrap();
        assert_eq!(action_delay(&explicit, 0), Duration::ZERO);
        assert_eq!(action_delay(&explicit, 1), Duration::ZERO);
        assert!(run("validation".into(), json!({"operation":"screenshot","windowId":1,"monitorId":2})).is_err());
        // Consecutive scrolls at one point must not be blocked by the pre-batch pixel guard.
        let scroll: Action = serde_json::from_value(json!({"action":"scroll","x":1,"y":1,"delta":3})).unwrap();
        assert!(!guarded_pointer(&scroll) && guarded_pointer(&actions[0]));
        assert_eq!(action_delay(&[scroll, chained.into_iter().next().unwrap()], 0).as_millis(), 150);
    }
    #[test]
    fn executed_notice_reports_only_completed_inputs_and_intent() {
        let actions: Vec<Action> = serde_json::from_value(json!([
            {"action":"click","x":649,"y":341}, {"action":"wait","ms":200},
            {"action":"press","key":"Enter"}])).unwrap();
        assert_eq!(executed_notice(&actions, 2, Some("发送搜索结果里的表情")).as_deref(),
            Some("本批已执行：click(649,341)。你为这次操作写的意图：发送搜索结果里的表情"));
        assert_eq!(executed_notice(&actions, 1, None).as_deref(), Some("本批已执行：click(649,341)。"));
        assert_eq!(executed_notice(&actions, 3, Some(" ")).as_deref(),
            Some("本批已执行：click(649,341)、press(Enter)。"));
        assert!(executed_notice(&actions, 0, Some("发送")).is_none());
        assert!(executed_notice(&actions[1..2], 1, None).is_none());
        let others: Vec<Action> = serde_json::from_value(json!([
            {"action":"drag","x":1,"y":2,"toX":3,"toY":4},
            {"action":"scroll","x":5,"y":6,"delta":-2,"axis":"horizontal"},
            {"action":"type","text":"你好🦀"}])).unwrap();
        assert_eq!(executed_notice(&others, 3, None).as_deref(),
            Some("本批已执行：drag(1,2→3,4)、scroll(horizontal,-2)、type(3字符)。"));
    }

    #[test]
    fn scroll_frames_respect_feedback_and_skip_trailing_waits() {
        let actions: Vec<Action> = serde_json::from_value(json!([
            {"action":"scroll","x":1,"y":1,"delta":3}, {"action":"wait","ms":400},
            {"action":"scroll","x":1,"y":1,"delta":3}, {"action":"wait","ms":400}
        ])).unwrap();
        for feedback in [None, Some("screenshot"), Some("desktop")] {
            let frames: Vec<_> = (0..actions.len()).filter_map(|i| scroll_frame_index(&actions, i, feedback).map(|s| (i, s))).collect();
            assert_eq!(frames, [(1, 0)]); // Capture after wait; last scroll is covered by the final feedback.
        }
        assert!((0..actions.len()).all(|i| scroll_frame_index(&actions, i, Some("none")).is_none()));
        assert!(scroll_frame_index(&actions[..1], 0, None).is_none());
        let consecutive: Vec<Action> = serde_json::from_value(json!([
            {"action":"scroll"}, {"action":"scroll"}, {"action":"wait"}, {"action":"wait"}, {"action":"press"}
        ])).unwrap();
        let frames: Vec<_> = (0..consecutive.len()).filter_map(|i| scroll_frame_index(&consecutive, i, None).map(|s| (i, s))).collect();
        assert_eq!(frames, [(0, 0), (3, 1)]);
    }

    #[test]
    fn coordinates_keys_and_validation() {
        let shot = Shot { overlay:None, desktop_capture:false,
            wgc_window: None,
            host_monitor_id: Some(1),
            image_id: "test".into(),
            surface: Surface {
                id: 1,
                pid: None,
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
            pixels: (3840, 2160),
            source_pixels: (3840, 2160), region: None,
        };
        let shots = vec![shot.clone()];
        assert_eq!(action_shot(&shots, None).unwrap().image_id, "test");
        assert!(action_shot(&shots, Some("wrong")).is_err());
        assert!(action_shot(&[shot.clone(), shot.clone()], None).is_err());
        assert!(action_shot(&shots, Some("test")).is_ok());
        assert_eq!(point(&shot, Some(1920), Some(1080)).unwrap(), (-960, 540));
        assert!(point(&shot, Some(3840), Some(0)).is_err());
        assert!(point(&shot, Some(-1), Some(0)).is_err());
        assert!(point(&shot, None, Some(0)).is_err());
        let scaled = Shot { pixels: (960, 540), ..shot.clone() };
        assert_eq!(point(&scaled, Some(480), Some(270)).unwrap(), (-959, 541));
        assert_eq!(point(&scaled, Some(959), Some(539)).unwrap(), (-1, 1079));
        let desktop = Shot { surface: Surface { x:0, y:0, ..shot.surface.clone() }, pixels:(1600,900), ..shot.clone() };
        // The reported click was on the toolbar in the source image, not a DPI offset.
        assert_eq!(point(&desktop, Some(860), Some(520)).unwrap(), (1032, 624));
        let region = Region { x:200, y:100, width:800, height:400 };
        region.validate(shot.source_pixels).unwrap();
        let cropped = Shot { region:Some(region), pixels:(400,200), ..shot.clone() };
        assert_eq!(point(&cropped, Some(0), Some(0)).unwrap(), (-1820,50));
        assert_eq!(point(&cropped, Some(200), Some(100)).unwrap(), (-1620,150));
        assert!(point(&cropped, Some(400), Some(0)).is_err());
        assert_eq!(cropped.surface, shot.surface); // Geometry checks still cover the whole window.
        assert!(Region { x:u32::MAX, ..region }.validate(shot.source_pixels).is_err());
        assert!(Region { width:0, ..region }.validate(shot.source_pixels).is_err());
        assert!(Region { y:2100, ..region }.validate(shot.source_pixels).is_err());
        let wait: Action = serde_json::from_value(json!({"action":"wait","ms":15000})).unwrap();
        assert_eq!(validate(&wait, Some(&shot)).unwrap_err(), "ms=15000，允许范围为 0–10000");
        assert!(validate(&serde_json::from_value(json!({"action":"wait","ms":10000})).unwrap(), None).is_ok());
        assert!(validate(&serde_json::from_value(json!({"action":"dismiss"})).unwrap(), Some(&shot)).is_ok());
        assert!(validate(&serde_json::from_value(json!({"action":"type","x":10,"y":10,"text":"hi","clear":true,"submit":true})).unwrap(), Some(&shot)).is_ok());
        assert!(validate(&serde_json::from_value(json!({"action":"drag","x":1,"y":1,"toX":2,"toY":2,"glide":true})).unwrap(), Some(&shot)).is_ok());
        assert_eq!(keys("Ctrl+Shift+S").unwrap().len(), 3);
        assert!(keys("Ctrl+unknown").is_err());
        assert!(keys("Ctrl+Shift+Alt+Meta+S").is_err());
        for value in [
            json!({"action":"scroll","x":1,"y":1,"delta":101}),
            json!({"action":"wait","ms":10001}),
            json!({"action":"drag","x":1,"y":1}),
            json!({"action":"scroll","x":1,"y":1,"delta":1,"glide":true}),
            json!({"action":"click","x":1,"y":1,"clear":true}),
        ] {
            assert!(validate(&serde_json::from_value(value).unwrap(), Some(&shot)).is_err());
        }
    }
    #[test]
    fn resolve_actions_maps_control_ids_primary_scroll_and_overlay_dismiss() {
        let shot = Shot {
            image_id: "monitor-1".into(),
            surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 1920, height: 1080 },
            pixels: (1600, 900),
            source_pixels: (1920, 1080),
            region: None,
            overlay: None,
            desktop_capture: true,
            wgc_window: None,
            host_monitor_id: Some(1),
        };
        let snap = Snapshot {
            id: "s".into(),
            owner: "o".into(),
            taken: Instant::now(),
            window: None,
            max_edge: 1600,
            foreground: None,
            shots: vec![shot.clone()],
            invalidated: None,
            background: false,
            delivered: vec![],
            controls: vec![
                ControlTarget {
                    id: 3, image_id: "monitor-1".into(), x: 420, y: 260,
                    screen_x: 504, screen_y: 312,
                    target_pid: Some(1234),
                    rect: [380, 240, 80, 40],
                    semantic: None,
                },
                ControlTarget {
                    id: 7, image_id: "monitor-1".into(), x: 640, y: 360,
                    screen_x: 768, screen_y: 432,
                    target_pid: Some(1234),
                    rect: [600, 340, 80, 40],
                    semantic: None,
                },
            ],
            overlay_outside: Some(("monitor-1".into(), 120, 80)),
            primary_scroll: Some(("monitor-1".into(), 800, 500)),
            raw_resize_cache: vec![],
            last_elements_sig: None,
            #[cfg(windows)]
            last_focused: None,
        };
        let raw: Vec<Action> = serde_json::from_value(json!([
            {"action":"type","id":3,"text":"hello","clear":true,"submit":true},
            {"action":"scroll","delta":6},
            {"action":"dismiss"},
            {"action":"drag","id":3,"toId":7}
        ])).unwrap();
        let resolved = resolve_actions(&raw, &snap, &shot, false).unwrap();
        assert_eq!((resolved[0].x, resolved[0].y), (Some(420), Some(260)));
        assert_eq!(resolved[0].exact_screen, Some((504, 312)));
        assert_eq!(resolved[0].target_pid, Some(1234));
        assert_eq!((resolved[1].x, resolved[1].y), (Some(800), Some(500)));
        assert_eq!((resolved[2].x, resolved[2].y), (Some(120), Some(80)));
        assert_eq!((resolved[3].x, resolved[3].y), (Some(420), Some(260)));
        assert_eq!((resolved[3].to_x, resolved[3].to_y), (Some(640), Some(360)));
        assert_eq!(resolved[3].exact_to_screen, Some((768, 432)));
        for a in &resolved { assert!(validate(a, Some(&shot)).is_ok()); }
        // Unknown id fails clearly before input.
        let bad: Vec<Action> = serde_json::from_value(json!([{"action":"click","id":99}])).unwrap();
        assert!(resolve_actions(&bad, &snap, &shot, false).unwrap_err().contains("id=99"));
        // Background mode converts dismiss cleanly into click/press for backend compatibility.
        let bg_res = resolve_actions(&raw[2..3], &snap, &shot, true).unwrap();
        assert_eq!(bg_res[0].action, "click");
        assert_eq!((bg_res[0].x, bg_res[0].y), (Some(120), Some(80)));
    }

    #[test]
    fn som_sig_invalidates_unchanged_jpeg_delivery_on_static_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let plain = xcap::image::RgbaImage::from_pixel(160, 120, xcap::image::Rgba([240, 240, 240, 255]));
        let mut entry1 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
        let f1 = crate::visual_guard::deliver_frame_jpeg_with_sig(
            &mut entry1, None, Some("monitor-1".into()), plain.clone(), None, dir.path().join("f1.jpg"), Some(101),
        ).unwrap().unwrap();
        assert!(entry1["unchanged"].is_null());

        let mut entry2 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
        let f2 = crate::visual_guard::deliver_frame_jpeg_with_sig(
            &mut entry2, Some(&f1), Some("monitor-1".into()), plain.clone(), None, dir.path().join("f2.jpg"), Some(101),
        ).unwrap().unwrap();
        assert_eq!(entry2["unchanged"], true);
        assert_eq!(entry2["path"], entry1["path"]);

        let mut entry3 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
        let _f3 = crate::visual_guard::deliver_frame_jpeg_with_sig(
            &mut entry3, Some(&f2), Some("monitor-1".into()), plain, None, dir.path().join("f3.jpg"), Some(202),
        ).unwrap().unwrap();
        assert!(entry3["unchanged"].is_null(), "changed SoM signature must invalidate unchanged-frame cache");
        assert_ne!(entry3["path"], entry1["path"]);
    }
    #[test]
    fn read_only_requests_ignore_unrelated_fields_but_validate_observation_parameters() {
        let windows = run("validation".into(), json!({"operation":"windows","maxEdge":1,
            "actions":"not an array","region":"not a region","snapshotId":123})).unwrap_err();
        assert!(windows.contains("maxEdge"), "unrelated action/crop fields must not block windows: {windows}");
        let screenshot = run("validation".into(), json!({"operation":"screenshot","actions":"not an array",
            "observe":[],"query":{},"regionSpace":"invalid"})).unwrap_err();
        assert!(screenshot.contains("regionSpace"));
        let crop = run("validation".into(), json!({"operation":"screenshot","region":{"x":-1,"y":0,"width":1,"height":1}})).unwrap_err();
        assert!(crop.contains("u32"), "crop coordinates must still be validated: {crop}");
    }

    #[test]
    fn omitted_snapshot_binds_only_the_owned_live_mode_without_refreshing_it() {
        let mut snap = Snapshot {id:"current".into(),owner:"owner".into(),taken:Instant::now(),window:None,max_edge:1600,
            foreground:None,shots:vec![],invalidated:None,background:false,delivered:vec![],
            controls:vec![],overlay_outside:None,primary_scroll:None,raw_resize_cache:vec![],last_elements_sig:None,
            #[cfg(windows)] last_focused:None};
        let taken = snap.taken;
        for mut id in [None,Some(String::new()),Some("  ".into())] {
            assert!(bind_input_snapshot(&mut id,Some(&snap),"owner",false).is_some());
            assert_eq!(id.as_deref(),Some("current")); assert_eq!(snap.taken,taken);
        }
        let mut explicit = Some("old".into());
        assert!(bind_input_snapshot(&mut explicit,Some(&snap),"owner",false).is_some());
        assert_eq!(explicit.as_deref(),Some("old"),"an explicit different basis is never silently replaced");
        for (owner,background,invalidated,expired) in [("other",false,false,false),("owner",true,false,false),
            ("owner",false,true,false),("owner",false,false,true)] {
            snap.invalidated=invalidated.then(||"consumed".into());
            snap.taken=if expired {taken-Duration::from_secs(181)} else {taken};
            let mut id=None;
            assert!(bind_input_snapshot(&mut id,Some(&snap),owner,background).is_none()); assert!(id.is_none());
        }
        let mut id=None; assert!(bind_input_snapshot(&mut id,None,"owner",false).is_none());
    }

    #[test]
    fn invalid_wait_rejects_whole_batch_before_input() {
        let shot = Shot { overlay:None, desktop_capture:false, image_id:"monitor-1".into(),
            surface:Surface {id:1,pid:None,x:0,y:0,width:100,height:100}, pixels:(100,100), source_pixels:(100,100), region:None,
            wgc_window:None, host_monitor_id:Some(1) };
        *DESKTOP.lock().unwrap() = Some(Snapshot {id:"validation".into(),owner:"validation".into(),
            taken:Instant::now(),window:None,max_edge:1600,foreground:None,shots:vec![shot],invalidated:None,background:false,delivered:vec![],
            controls:vec![],overlay_outside:None,primary_scroll:None,raw_resize_cache:vec![],last_elements_sig:None,
            #[cfg(windows)] last_focused:None});
        let foreign = run("other-owner".into(), json!({"operation":"act","snapshotId":"old"})).unwrap();
        assert_eq!(foreign["completedActions"], 0);
        assert!(foreign.get("images").is_none());
        assert_eq!(DESKTOP.lock().unwrap().as_ref().unwrap().id, "validation");
        let original_taken = DESKTOP.lock().unwrap().as_ref().unwrap().taken;
        for request in [
            json!({"operation":"act","imageId":"monitor-1","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
            json!({"operation":"act","snapshotId":"","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
            json!({"actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
        ] {
            // Invalid wait proves the omitted ID reached batch validation without injecting real input.
            let result = run("validation".into(), request).unwrap();
            assert!(result["error"].as_str().unwrap().contains("actions[1].ms=15000"));
            assert_eq!(result["status"], "not_executed");
            assert_eq!(result["completedActions"], 0);
            assert!(result.get("images").is_none(), "binding the current observation must not generate a new screenshot");
            let state = DESKTOP.lock().unwrap();
            assert_eq!(state.as_ref().unwrap().id, "validation");
            assert_eq!(state.as_ref().unwrap().taken, original_taken);
        }
        for _ in 0..3 {
            let result = run("validation".into(), json!({"operation":"act","snapshotId":"old",
                "actions":[{"action":"click","x":1,"y":1}]})).unwrap();
            assert_eq!(result["errorCode"], "stale_snapshot_id");
            assert_eq!(result["status"], "not_executed");
            assert_eq!(result["completedActions"], 0);
            assert_eq!(result["snapshotPreserved"], true);
            assert_eq!(result["nextArguments"], json!({"operation":"act","snapshotId":"validation","imageId":"monitor-1"}));
            assert!(result.get("images").is_none(), "stale IDs must not churn screenshots");
            let state = DESKTOP.lock().unwrap();
            assert_eq!(state.as_ref().unwrap().id, "validation");
            assert_eq!(state.as_ref().unwrap().taken, original_taken);
        }
        for (owner, invalidated, expired, background) in [("other-owner", false, false, false),
            ("validation", true, false, false), ("validation", false, true, false), ("validation", false, false, true)] {
            {
                let mut state = DESKTOP.lock().unwrap();
                let snap = state.as_mut().unwrap();
                snap.invalidated = invalidated.then(|| "changed by browser".into());
                snap.taken = if expired { original_taken - Duration::from_secs(181) } else { original_taken };
                snap.background = background;
            }
            let result = run(owner.into(), json!({"operation":"act","actions":[{"action":"click","x":1,"y":1}]})).unwrap();
            assert_eq!(result["errorCode"], "observation_required");
            assert_eq!(result["inputAttempted"], false);
            assert_eq!(result["completedActions"], 0);
            assert!(result.get("snapshotId").is_none());
            assert!(result.get("nextArguments").is_none());
        }
        {
            let mut state = DESKTOP.lock().unwrap();
            let snap = state.as_mut().unwrap();
            snap.invalidated = None; snap.taken = original_taken; snap.background = false;
        }
        // Reproduce the user's FIRST call: correct snapshotId but omitted operation. An invalid
        // wait prevents real input while proving it reaches the shared act validation path.
        let result = run("validation".into(), json!({"snapshotId":"validation",
            "imageId":"monitor-1","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]})).unwrap();
        assert_eq!(result["operation"], "act");
        assert_eq!(result["status"], "not_executed");
        assert_eq!(result["completedActions"], 0);
        assert!(result["error"].as_str().unwrap().contains("actions[1].ms=15000"));
        let mut actions = vec![json!({"action":"wait","ms":0});16];
        actions[15] = json!({"action":"wait","ms":15000});
        let result = run("validation".into(), json!({"operation":"act","snapshotId":"validation",
            "imageId":"monitor-1","actions":actions})).unwrap();
        assert_eq!(result["completedActions"], 0);
        assert!(result["error"].as_str().unwrap().contains("actions[15].ms=15000"));
        actions.push(json!({"action":"wait","ms":0}));
        let result = run("validation".into(), json!({"operation":"act","snapshotId":"validation",
            "imageId":"monitor-1","actions":actions})).unwrap();
        assert_eq!(result["status"], "not_executed");
        assert_eq!(result["completedActions"], 0);
        assert!(result["error"].as_str().unwrap().contains("1至16"));
        // Pure waits use no input lease or native input API, do not consume the image, and
        // accept absent/old IDs even after cropping, expiry or browser invalidation.
        {
            let mut state = DESKTOP.lock().unwrap();
            let snap = state.as_mut().unwrap();
            snap.invalidated = Some("changed by browser".into());
            snap.taken = original_taken - Duration::from_secs(181);
        }
        let _input_busy = lease_input("wait-test").unwrap();
        for snapshot_id in [Value::Null, json!("before-crop")] {
            let result = run("validation".into(), json!({"operation":"act","snapshotId":snapshot_id,
                "imageId":"before-crop","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
            assert_eq!(result["status"], "executed");
            assert_eq!(result["inputAttempted"], false);
            assert_eq!(result["completedActions"], 1);
            assert_eq!(DESKTOP.lock().unwrap().as_ref().unwrap().id, "validation");
        }
        let foreign = run("other-owner".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
        assert_eq!(foreign["status"], "not_executed");
        DESKTOP.lock().unwrap().as_mut().unwrap().background = true;
        let wrong_mode = run("validation".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
        assert_eq!(wrong_mode["status"], "not_executed");
        assert!(DESKTOP.lock().unwrap().take().is_some());
        let wait = run("validation".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
        assert_eq!(wait["status"], "executed");
        assert!(DESKTOP.lock().unwrap().is_none());
        let invalid = run("validation".into(), json!({"operation":"act","actions":[{"action":"wait","ms":-1}]})).unwrap();
        assert_eq!(invalid["status"], "not_executed");
    }

    #[test]
    fn jjj_settle_prevents_premature_exit_on_dxgi_no_update_and_preserves_trailing_delay() {
        use xcap::image::{Rgba, RgbaImage};
        assert_eq!(
            SETTLE_INTERVALS,
            [Duration::from_millis(120), Duration::from_millis(140), Duration::from_millis(160)]
        );
        let move_only: Vec<Action> = serde_json::from_value(json!([{"action":"move","x":1,"y":1}])).unwrap();
        assert_eq!(action_delay_for_batch(&move_only, 0, true), Duration::ZERO);
        let press_only: Vec<Action> = serde_json::from_value(json!([{"action":"press","key":"Enter"}])).unwrap();
        assert_eq!(action_delay_for_batch(&press_only, 0, true), Duration::from_millis(130));

        // Simulate jjj.zip failure mode:
        // Pre-action frame == frame_old; Sample 1 still sees frame_old; Sample 2 hits DXGI NoUpdate
        // (Arc::ptr_eq, fresh=false); Sample 3 catches the async chat switch (frame_switched); Sample 4 confirms it.
        let frame_old = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255])));
        let frame_switched = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([30, 60, 120, 255])));
        let mut seq = vec![
            CapturedFrame { image: Arc::clone(&frame_old), fresh: true, dirty_rects: None },
            CapturedFrame { image: Arc::clone(&frame_old), fresh: false, dirty_rects: None },
            CapturedFrame { image: Arc::clone(&frame_switched), fresh: true, dirty_rects: Some(vec![(0, 0, 128, 128)]) },
            CapturedFrame { image: Arc::clone(&frame_switched), fresh: false, dirty_rects: None },
        ].into_iter();
        let mut slept = Vec::new();
        let (final_img, report, _) = sample_settled_progressive_checked(
            || Ok(seq.next().unwrap()),
            None,
            Some(&frame_old),
            &SETTLE_INTERVALS,
            SETTLE_MAX_SAMPLES,
            |d| { slept.push(d); Ok(()) },
        ).unwrap();
        assert_eq!(final_img.as_ref(), frame_switched.as_ref(), "must not prematurely exit on Sample 2 DXGI NoUpdate");
        assert_eq!(report["status"], "settled");
        assert_eq!(report["samples"], 4);
        assert_eq!(slept, SETTLE_INTERVALS);
    }

    #[test]
    fn resize_rgba_fast_matches_imageops_triangle_exact() {
        let src = xcap::image::RgbaImage::from_fn(640, 360, |x, y| {
            xcap::image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255])
        });
        let expected = xcap::image::imageops::resize(&src, 320, 180, xcap::image::imageops::FilterType::Triangle);
        let fast = resize_rgba_fast(src, 320, 180);
        assert_eq!(fast.dimensions(), (320, 180));
        assert_eq!(fast, expected);
    }

    #[test]
    fn wgc_crop_requires_window_id_and_drag_overlay_checks_exact_to_screen() {
        let err = run("validation".into(), json!({"operation":"screenshot","crop":true})).unwrap_err();
        assert!(err.contains("windowId"), "crop:true without windowId must fail clearly: {err}");

        use crate::taskbar_status::Rect;
        let bounds = Rect { left: 500, top: 400, right: 600, bottom: 500 };
        let shot = Shot {
            image_id: "window-42".into(),
            surface: Surface { id: 42, pid: Some(99), x: 0, y: 0, width: 1000, height: 800 },
            pixels: (1000, 800),
            source_pixels: (1000, 800),
            region: None,
            overlay: Some(bounds),
            desktop_capture: true,
            wgc_window: Some(42),
            host_monitor_id: Some(7),
        };
        let mut drag: Action = serde_json::from_value(json!({"action":"drag","x":100,"y":100,"toX":200,"toY":200})).unwrap();
        drag.exact_to_screen = Some((550, 450));
        assert!(check_overlay(&shot, &drag, Some(bounds)).is_err(), "exact_to_screen inside taskbar overlay must be blocked");
    }

    #[cfg(windows)]
    #[test]
    fn windows_shifted_punctuation_shortcuts_map_to_shift_plus_vk() {
        for (combo, expected_vk) in [
            ("?", 0xBF_u32),
            (":", 0xBA),
            ("@", 0x32),
            ("!", 0x31),
            ("_", 0xBD),
            ("(", 0x39),
            (")", 0x30),
            ("Ctrl+?", 0xBF),
            ("Ctrl+Shift+?", 0xBF),
        ] {
            let seq = keys(combo).expect(combo);
            assert!(seq.contains(&Key::Shift), "{combo} -> {seq:?}");
            assert_eq!(seq.iter().filter(|k| **k == Key::Shift).count(), 1, "no duplicate Shift for {combo}: {seq:?}");
            assert_eq!(seq.last(), Some(&Key::Other(expected_vk)), "{combo} -> {seq:?}");
            assert!(!seq.iter().any(|k| matches!(k, Key::Unicode(_))), "never Key::Unicode: {seq:?}");
        }
    }

    #[test]
    fn dual_key_app_rules_match_pe_description_and_exe_stem() {
        let wecom = app_rules_for_keys(&["企业微信".into(), "WXWork".into(), "WXWork.exe".into()], "企业微信")
            .expect("wecom rules");
        assert_eq!(wecom["app"], "聊天类（微信/企业微信/QQ/钉钉/飞书）");
        let excel = app_rules_for_keys(&["Microsoft Excel".into(), "EXCEL".into(), "EXCEL.exe".into()], "工作簿1")
            .expect("excel rules");
        assert_eq!(excel["app"], "表格类（Excel/WPS 表格/腾讯文档/飞书表格）");
        let vscode = app_rules_for_keys(&["Visual Studio Code".into(), "Code".into(), "Code.exe".into()], "main.rs")
            .expect("vscode rules");
        assert_eq!(vscode["app"], "IDE / 代码编辑器（VSCode/Cursor/JetBrains IDEA）");
        let settings = app_rules_for_keys(&["设置".into(), "SystemSettings".into()], "系统")
            .expect("settings rules");
        assert_eq!(settings["app"], "系统设置（Windows 设置 / macOS 系统设置）");
        // Short ASCII tokens (`et`, `tim`, `code`) must respect word boundaries and not falsely match substrings.
        assert!(app_rules_for_keys(&["RuntimeMonitor".into(), "BarcodeApp".into()], "Internet").is_none());
        assert!(app_rules_for_keys(&["UnknownCustomApp".into(), "custom".into()], "面板").is_none());
    }

    #[test]
    fn user_intervened_status_and_recent_physical_input_detection() {
        let (st, msg) = finalize_status_and_error(
            Some(format!("{USER_INTERVENED_PREFIX}{USER_INTERVENED_MSG}")),
            true,
        );
        assert_eq!(st, "user_intervened");
        assert_eq!(msg.as_deref(), Some(USER_INTERVENED_MSG));
        let (st2, _) = finalize_status_and_error(Some("plain error".into()), true);
        assert_eq!(st2, "needs_review");
        let (st3, _) = finalize_status_and_error(Some("plain error".into()), false);
        assert_eq!(st3, "not_executed");

        #[cfg(windows)]
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            crate::agent_glow::set_last_physical_user_ms_for_test(now);
            assert!(user_intervened_recently(1500));
            crate::agent_glow::set_last_physical_user_ms_for_test(now - 5000);
            assert!(!user_intervened_recently(1500));
            crate::agent_glow::set_last_physical_user_ms_for_test(0);
            assert!(!user_intervened_recently(1500));
        }
    }

    #[test]
    fn wait_until_and_semantic_actions_validation_and_normalization() {
        let mut raw = json!({"action":"waituntil","condition":"window_title","text":"微信","timeoutMs":8000});
        normalize_action(&mut raw);
        assert_eq!(raw["action"], "wait_until");
        let a: Action = serde_json::from_value(raw).unwrap();
        assert!(validate(&a, None).is_ok());

        for valid in [
            json!({"action":"wait_until","condition":"control_appear","text":"发送","timeoutMs":60000,"pollMs":250}),
            json!({"action":"wait_until","condition":"control_disappear","text":"加载中","timeoutMs":5000}),
            json!({"action":"wait_until","condition":"screen_change","timeoutMs":3000}),
        ] {
            let act: Action = serde_json::from_value(valid).unwrap();
            assert!(validate(&act, None).is_ok(), "{act:?}");
        }
        for bad in [
            json!({"action":"wait_until","condition":"window_title","timeoutMs":5000}),
            json!({"action":"wait_until","condition":"unknown","timeoutMs":5000}),
            json!({"action":"wait_until","condition":"screen_change","timeoutMs":60001}),
            json!({"action":"wait_until","condition":"screen_change","timeoutMs":100}),
            json!({"action":"click","x":1,"y":1,"mode":"invalid"}),
        ] {
            let act: Action = serde_json::from_value(bad.clone()).unwrap();
            assert!(validate(&act, None).is_err(), "must reject {bad}");
        }
        let shot = Shot {
            image_id: "m".into(),
            surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 200, height: 200 },
            pixels: (200, 200),
            source_pixels: (200, 200),
            region: None,
            overlay: None,
            desktop_capture: true,
            wgc_window: None,
            host_monitor_id: Some(1),
        };
        for valid_sem in [
            json!({"action":"toggle","x":10,"y":10,"mode":"auto"}),
            json!({"action":"select","x":10,"y":10,"mode":"semantic"}),
            json!({"action":"click","x":10,"y":10,"mode":"physical"}),
        ] {
            let act: Action = serde_json::from_value(valid_sem).unwrap();
            assert!(validate(&act, Some(&shot)).is_ok());
        }
    }

    #[test]
    fn elements_diff_tracks_added_removed_and_changed() {
        let prev = vec![
            ElementSummary { key: "btn:send".into(), label: "button \"发送\"".into(), state: "enabled".into() },
            ElementSummary { key: "chk:mute".into(), label: "checkbox \"静音\"".into(), state: "unchecked".into() },
            ElementSummary { key: "tab:old".into(), label: "tab \"旧页\"".into(), state: "selected".into() },
        ];
        assert!(compute_elements_diff(&[], &prev).is_none());
        assert!(compute_elements_diff(&prev, &prev).is_none());
        let curr = vec![
            ElementSummary { key: "btn:send".into(), label: "button \"发送\"".into(), state: "enabled".into() },
            ElementSummary { key: "chk:mute".into(), label: "checkbox \"静音\"".into(), state: "checked".into() },
            ElementSummary { key: "tab:new".into(), label: "tab \"新页\"".into(), state: "selected".into() },
        ];
        let diff = compute_elements_diff(&prev, &curr).expect("diff");
        assert!(diff.contains("~ checkbox \"静音\" (unchecked -> checked)"), "{diff}");
        assert!(diff.contains("+ tab \"新页\""), "{diff}");
        assert!(diff.contains("- tab \"旧页\""), "{diff}");
    }

    #[test]
    fn client_body_control_count_and_directui_focus_denoising() {
        let mk = |id, x, y| ControlTarget {
            id,
            image_id: "m".into(),
            x,
            y,
            screen_x: x,
            screen_y: y,
            target_pid: None,
            rect: [x as u32, y as u32, 20, 20],
            semantic: None,
        };
        // 3 titlebar buttons (y=12) + 1 body button (y=200)
        let controls = vec![mk(1, 900, 12), mk(2, 940, 12), mk(3, 980, 12), mk(4, 200, 200)];
        let client_body_rect = [0, 44, 1000, 756];
        assert_eq!(count_controls_in_rect(&controls, client_body_rect), 1);

        #[cfg(windows)]
        {
            let top = uia::FocusedInfo {
                role: "窗口".into(),
                name: "企业微信".into(),
                value: None,
                editable: false,
                is_top_level_window: true,
            };
            let d_top = format_focus_delta(&top);
            assert_eq!(d_top["directUiTopLevel"], true);
            assert!(d_top.get("editable").is_none());

            let edit = uia::FocusedInfo {
                role: "edit".into(),
                name: "搜索".into(),
                value: Some("张三".into()),
                editable: true,
                is_top_level_window: false,
            };
            let d_edit = format_focus_delta(&edit);
            assert_eq!(d_edit["editable"], true);
            assert_eq!(d_edit["value"], "张三");
            assert!(d_edit.get("directUiTopLevel").is_none());
        }
    }

    #[test]
    fn foreground_window_summary_returns_well_formed_json_if_available() {
        if let Some(summary) = foreground_window_summary() {
            assert!(summary["hwnd"].is_u64());
            assert!(summary["pid"].is_u64());
            assert!(summary["class"].is_string());
            assert!(summary["app"].is_string());
            assert!(summary["title"].is_string());
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Moves the pointer across all monitors; use an idle test desktop"]
    fn pointer_reaches_each_monitor() {
        use windows_sys::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        // The app runs Per-Monitor V2 (tao); a bare test process would see virtualized coordinates instead.
        assert!(!unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.is_null());
        let mut enigo = Enigo::new(&Settings::default()).unwrap();
        let before = enigo.location().unwrap();
        let checked = (|| -> Result<()> {
            for monitor in Monitor::all().map_err(err)? {
                let s = monitor_surface(&monitor)?;
                for (dx, dy) in [(0, 0), (s.width / 2, s.height / 2), (s.width - 1, s.height - 1)] {
                    for input_event in [false, true] {
                        let expected = (s.x + dx as i32, s.y + dy as i32);
                        move_pointer(&mut enigo, expected.0, expected.1, input_event)?;
                        std::thread::sleep(Duration::from_millis(20)); // let a queued SendInput land first
                        let actual = enigo.location().map_err(err)?;
                        if !pointer_matches(expected, actual) {
                            return Err(format!("monitor {} input_event={input_event}: expected {expected:?}, actual {actual:?}", s.id));
                        }
                    }
                }
            }
            Ok(())
        })();
        let restored = move_pointer(&mut enigo, before.0, before.1, false);
        checked.unwrap();
        restored.unwrap();
    }

    // Opt-in real desktop smoke test: captures and moves only the pointer; never clicks/types into user applications.
    #[test]
    #[ignore]
    fn desktop_smoke() {
        #[cfg(windows)]
        {
            let before = foreground().unwrap();
            let expected = Window::all().unwrap().into_iter()
                .find(|w| w.is_focused().unwrap_or(false))
                .map(|w| (w.id().unwrap(), w.pid().unwrap()));
            let after = foreground().unwrap();
            // Shell surfaces may be focused but excluded by XCap's application-window filter.
            if expected.is_some() && before == after { assert_eq!(after, expected); }
        }
        // A departed target must yield an actionable desktop, not its old window image.
        let mut observation = json!({});
        let mut snapshot = None;
        observe("test", Some(u32::MAX), None, true, 1600, &mut snapshot, &mut observation);
        assert!(observation["windowId"].is_null());
        assert!(snapshot.is_some(), "{observation}");
        assert!(snapshot.unwrap().window.is_none());
        let mut focused_result = json!({});
        let mut focused_snapshot = None;
        observe("test", None, None, false, 1600, &mut focused_snapshot, &mut focused_result);
        assert!(focused_snapshot.is_some(), "{focused_result}");
        if let Some(id) = focused_result["windowId"].as_u64() {
            assert_eq!(focused_result["foreground"][0], id);
            let cropped = run("test".into(), json!({"operation":"screenshot","windowId":id,
                "maxEdge":0,"region":{"x":0,"y":0,"width":32,"height":32}})).unwrap();
            assert_eq!(cropped["images"][0]["width"], 32);
            assert_eq!(cropped["images"][0]["height"], 32);
            let _ = std::fs::remove_file(cropped["images"][0]["path"].as_str().unwrap());
        }
        let shot = run("test".into(), json!({"operation":"screenshot"})).unwrap();
        assert!(!shot["images"].as_array().unwrap().is_empty());
        let args = json!({"operation":"act","snapshotId":shot["snapshotId"],"imageId":shot["images"][0]["imageId"],"feedback":"desktop","actions":[{"action":"move","x":10,"y":10}]});
        let result = run("test".into(), args.clone()).unwrap();
        assert_eq!(result["status"], "executed");
        assert_eq!(result["images"].as_array().unwrap().iter().filter(|i| i["deltaOf"].is_null()).count(), shot["images"].as_array().unwrap().len());
        assert_eq!(result["images"][0]["imageId"], shot["images"][0]["imageId"]);
        #[cfg(windows)]
        {
            let cursor = &result["images"][0]["cursor"];
            assert!((cursor["x"].as_i64().expect("stationary system cursor") - 10).abs() <= 1);
            assert!((cursor["y"].as_i64().unwrap() - 10).abs() <= 1);
        }
        eprintln!("single-screen feedback timings: {}", result["timingsMs"]);
        let stale = run("test".into(), args).unwrap();
        assert_eq!(stale["status"], "not_executed");
        assert_eq!(stale["completedActions"], 0);
        assert!(stale.get("images").is_none());
        assert_eq!(stale["snapshotId"], result["snapshotId"]);
        assert_eq!(stale["snapshotPreserved"], true);
        // Simulate a stale foreground identity without actually changing the user's focus.
        DESKTOP.lock().unwrap().as_mut().unwrap().foreground = Some((u32::MAX, u32::MAX));
        let recovered = run("test".into(), json!({"operation":"act","snapshotId":result["snapshotId"],
            "imageId":result["images"][0]["imageId"],"feedback":"none",
            "actions":[{"action":"press","key":"Tab"}]})).unwrap();
        assert_eq!(recovered["status"], "not_executed");
        assert_eq!(recovered["completedActions"], 0);
        assert_ne!(recovered["snapshotId"], result["snapshotId"]);
        assert!(!recovered["images"].as_array().unwrap().is_empty());
        if let Ok(id) = std::env::var("NOVA_JIANLAI_TEST_WINDOW") {
            // Only target an explicitly supplied disposable test window; never type into an arbitrary desktop app.
            let id: u32 = id.parse().unwrap();
            let frame = run(
                "test".into(),
                json!({"operation":"screenshot","windowId":id}),
            )
            .unwrap();
            let input = run(
                "test".into(),
                json!({"operation":"act","snapshotId":frame["snapshotId"],
                "imageId":frame["images"][0]["imageId"],"actions":[{"action":"click","x":40,"y":40},
                    {"action":"type","text":"jianlai"},{"action":"press","key":"Enter"}]}),
            )
            .unwrap();
            assert_eq!(input["status"], "executed", "{input}");
            assert_eq!(input["completedActions"], 3);
            assert!(input["images"].as_array().is_some());
            for result in [frame, input] {
                for img in result["images"].as_array().unwrap() {
                    let _ = std::fs::remove_file(img["path"].as_str().unwrap());
                }
            }
        }
        for result in [observation, focused_result, shot, result, stale, recovered] {
            for img in result["images"].as_array().into_iter().flatten() {
                let _ = std::fs::remove_file(img["path"].as_str().unwrap());
            }
        }
    }
}
