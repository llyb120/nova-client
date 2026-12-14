//! Cross-module compatibility helpers shared between Jianlai (Cua Driver runtime),
//! `browser::engine` (Chrome × Jianlai co-op), `agent_glow` / `jianpu` (Esc stop & recording UI),
//! `meteor`, and `lyra::turn` (physical desktop mutex).

use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;

const CANCELLED: &str = "已取消";
#[cfg(windows)]
const ESCAPED: &str = "用户按了 Esc 叫停操作电脑：本次动作未执行。不要再操作电脑也不要重试，立即结束本轮。";

static INPUT_LEASE: Mutex<Option<(&'static str, Instant, u64)>> = Mutex::new(None);
static INPUT_LEASE_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static LAST_INJECTED: Mutex<Option<Instant>> = Mutex::new(None);
static DESKTOP_OWNER: Mutex<Option<String>> = Mutex::new(None);

fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Lyra 的 owner 就是会话的 `alkaid/tool-results/<session>` 目录：截图落在其下，随会话删除一并清理。
/// 其它客户端（MCP 进程随机 owner）无法对应到会话，落全局目录，由自动清理按修改时间回收。
pub(crate) fn shot_folder(owner: &str, kind: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let path = Path::new(owner);
    let name = |p: Option<&Path>| p.and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_owned);
    if path.is_absolute()
        && name(Some(path)).is_some_and(|id| crate::valid_lyra_session_id(&id))
        && name(path.parent()).as_deref() == Some("tool-results")
        && name(path.parent().and_then(|p| p.parent())).as_deref() == Some("alkaid")
    {
        return path.join(kind);
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    owner.hash(&mut hash);
    crate::lyra::config::nova_root()
        .join(kind)
        .join(format!("{:016x}", hash.finish()))
}

pub(crate) fn input_activity() -> (Option<Instant>, bool) {
    (*lock_mutex(&LAST_INJECTED), lock_mutex(&INPUT_LEASE).is_some())
}

pub(crate) fn desktop_owner() -> Option<String> {
    lock_mutex(&DESKTOP_OWNER).clone()
}

pub(crate) fn set_desktop_owner(owner: Option<String>) {
    *lock_mutex(&DESKTOP_OWNER) = owner;
}

/// Kept as a clean cross-module hook for `browser::engine` / `lyra::tools` when browser takes over.
pub(crate) fn clear_direct_browser_engagement(_owner: &str) {}

/// No-op compatibility hook: Cua Driver uses native OS accessibility trees + multimodal screenshots.
#[allow(dead_code)]
pub(crate) fn warm_up_ocr() {}

/// 最近 `window_ms` 毫秒内是否检测到人类物理键鼠输入（过滤一切注入事件）。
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

/// 最近 `window_ms` 毫秒内是否检测到用户按物理 `Esc` 急停。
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

/// 用户按物理 `Esc` 急停时由 `agent_glow` 低级键盘钩子回调：中止正在操作桌面的会话。
#[cfg(windows)]
pub(crate) fn user_escaped(app: tauri::AppHandle) {
    use tauri::Manager;
    let owner = lock_mutex(&DESKTOP_OWNER).clone();
    let state = app.state::<crate::AppState>();
    let mut threads: Vec<String> = owner
        .as_deref()
        .and_then(|o| crate::owner_thread(&state, o))
        .into_iter()
        .collect();
    {
        let store = state.store.lock().unwrap();
        for t in store.threads.iter().filter(|t| crate::is_running(&state, t)) {
            let calling = t
                .items
                .iter()
                .rev()
                .take_while(|i| !matches!(i, crate::threads::Item::User { .. }))
                .any(|i| {
                    matches!(
                        i,
                        crate::threads::Item::Tool { call, .. }
                            if matches!(call.status.as_str(), "pending" | "in_progress")
                                && (crate::jianlai_tools::is_tool(&call.title)
                                    || call.title.to_lowercase().contains("jianlai"))
                    )
                });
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
            if id != self.0 {
                return;
            }
            *lease = None;
            *lock_mutex(&LAST_INJECTED) = Some(Instant::now());
            #[cfg(windows)]
            if tool == "jianlai" {
                crate::agent_glow::release();
            }
            let _ = tool;
        }
    }
}

#[allow(dead_code)]
pub(crate) fn lease_input(tool: &'static str) -> Result<InputLease> {
    lease_input_cancellable(tool, Duration::ZERO, None)
}

/// Fine-grained foreground physical desktop lease with bounded wait and immediate cancellation.
pub(crate) fn lease_input_cancellable(
    tool: &'static str,
    max_wait: Duration,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<InputLease> {
    let deadline = Instant::now() + max_wait;
    loop {
        if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(CANCELLED.into());
        }
        if tool == "jianlai" && crate::jianpu::recording() {
            return Err("剑谱录制中，桌面正由用户演示，本次未执行；等用户停止录制（Alt+R）后再调用".into());
        }
        #[cfg(windows)]
        if tool == "jianlai" && escape_requested(5000) {
            return Err(ESCAPED.into());
        }
        {
            let mut lease = lock_mutex(&INPUT_LEASE);
            if lease.is_none() {
                let id = INPUT_LEASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                *lease = Some((tool, Instant::now(), id));
                #[cfg(windows)]
                if tool == "jianlai" {
                    crate::agent_glow::hold();
                }
                return Ok(InputLease(id));
            }
            if max_wait.is_zero() || Instant::now() >= deadline {
                let (holder, since, _) = lease.unwrap();
                return Err(format!(
                    "{holder} 正在操作桌面/浏览器（已 {}ms），本次未执行；等待其结果返回后再调用，不要并行调用前台 chrome 与桌面操作",
                    since.elapsed().as_millis()
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Canonical process-wide physical desktop turn gate shared across Lyra / MCP / foreground desktop / real Chrome.
pub(crate) fn physical_desktop_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Async physical desktop input lease helper with bounded wait and cancellation propagation.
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

// ───────────────────── Pointer SDF (shared by agent_glow & 剑谱) ─────────────────────

pub(crate) const POINTER_TIP: f32 = 5.5;
const TIP_GLOW: f32 = 5.2;
pub(crate) const CURSOR_GLOW: f32 = 0.58;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MARKER_GLOW: f32 = 0.18;

pub(crate) fn polygon_sd(poly: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let (mut inside, mut d) = (false, f32::MAX);
    for i in 0..poly.len() {
        let ((ax, ay), (bx, by)) = (poly[i], poly[(i + 1) % poly.len()]);
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
        let (ex, ey) = (bx - ax, by - ay);
        let t = (((x - ax) * ex + (y - ay) * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        d = d.min((x - ax - t * ex).hypot(y - ay - t * ey));
    }
    if inside { -d } else { d }
}

fn sword_shape(x: f32, y: f32) -> (f32, (f32, f32, f32)) {
    let (dx, dy) = (x - POINTER_TIP, y - POINTER_TIP);
    const BODY: [(f32, f32); 4] = [(0.0, 0.0), (2.2, 22.8), (8.5, 16.0), (19.0, 14.2)];
    let d_body = polygon_sd(&BODY, dx, dy);
    let len = dx.hypot(dy);
    let t = (len / 22.5).clamp(0.0, 1.0);
    let spine_len = 8.5f32.hypot(16.0);
    let side = (dx * 16.0 - dy * 8.5) / spine_len;
    let lerp = |a: f32, b: f32, k: f32| a + (b - a) * k;
    let mut color = if side <= 0.0 {
        (lerp(30.0, 6.0, t), lerp(37.0, 8.0, t), lerp(56.0, 15.0, t))
    } else {
        let base_r = lerp(60.0, 11.0, t);
        let base_g = lerp(75.0, 16.0, t);
        let base_b = lerp(104.0, 29.0, t);
        let sheen = (1.0 - t).powf(1.35) * 0.44;
        (lerp(base_r, 56.0, sheen), lerp(base_g, 189.0, sheen), lerp(base_b, 248.0, sheen))
    };
    let ridge = (1.0 - (side.abs() / 0.62)).clamp(0.0, 1.0) * (1.0 - t * 0.35);
    if ridge > 0.0 {
        let s = ridge * 0.85;
        color = (
            lerp(color.0, lerp(240.0, 99.0, t), s),
            lerp(color.1, lerp(249.0, 179.0, t), s),
            lerp(color.2, lerp(255.0, 248.0, t), s),
        );
    }
    let edge_len = 19.0f32.hypot(14.2);
    let edge_d = ((dx * 14.2 - dy * 19.0) / edge_len).abs();
    if side > 0.0 && edge_d < 0.75 && d_body > -1.1 {
        let rim_s = (1.0 - edge_d / 0.75) * (1.0 - t * 0.5) * 0.42;
        color = (lerp(color.0, 224.0, rim_s), lerp(color.1, 242.0, rim_s), lerp(color.2, 254.0, rim_s));
    }
    (d_body, color)
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn pointer_pixels(size: i32, glow: f32) -> Vec<u32> {
    paint_pointer(size, sword_shape, (255.0, 255.0, 255.0), (56.0, 189.0, 248.0, glow))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn paint_pointer(
    size: i32,
    shape: fn(f32, f32) -> (f32, (f32, f32, f32)),
    outline: (f32, f32, f32),
    glow: (f32, f32, f32, f32),
) -> Vec<u32> {
    const SS: i32 = 4;
    const RIM: f32 = 1.25;
    let unit = 32.0 / size as f32;
    let mut pixels = vec![0u32; (size * size) as usize];
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0f32; 4];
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
                        let (ds, _) = shape(x - 0.85, y - 1.55);
                        let shadow_a = if ds <= RIM + 2.4 {
                            let u = ((ds - RIM).max(0.0) / 2.4).clamp(0.0, 1.0);
                            0.34 * (1.0 - u) * (1.0 - u)
                        } else {
                            0.0
                        };
                        let r2 = ((x - POINTER_TIP).powi(2) + (y - POINTER_TIP).powi(2)) / (TIP_GLOW * TIP_GLOW);
                        let glow_a = glow.3 * (1.0 - r2).max(0.0).powf(2.0);
                        let out_a = glow_a + shadow_a * (1.0 - glow_a);
                        if out_a <= 1e-4 {
                            (0.0, 0.0, 0.0, 0.0)
                        } else {
                            let cr = (glow.0 * glow_a + 15.0 * shadow_a * (1.0 - glow_a)) / out_a;
                            let cg = (glow.1 * glow_a + 23.0 * shadow_a * (1.0 - glow_a)) / out_a;
                            let cb = (glow.2 * glow_a + 42.0 * shadow_a * (1.0 - glow_a)) / out_a;
                            (cr, cg, cb, out_a)
                        }
                    };
                    acc[0] += r * a;
                    acc[1] += g * a;
                    acc[2] += b * a;
                    acc[3] += a;
                }
            }
            let a = acc[3] / (SS * SS) as f32;
            if a <= 0.0 {
                continue;
            }
            let c = |v: f32| (v / acc[3]).round().clamp(0.0, 255.0) as u32;
            pixels[(py * size + px) as usize] =
                ((a * 255.0).round() as u32) << 24 | c(acc[0]) << 16 | c(acc[1]) << 8 | c(acc[2]);
        }
    }
    pixels
}

// ───────────────────── Window & Chrome Co-Op Inspection ─────────────────────

#[cfg(windows)]
mod win_inspect {
    use serde_json::{json, Value};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND, POINT, RECT},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::ClientToScreen,
        },
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::{
            HiDpi::{
                GetDpiForWindow, SetThreadDpiAwarenessContext,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            WindowsAndMessaging::{
                FindWindowExW, GetClassNameW, GetClientRect, GetForegroundWindow, GetTopWindow,
                GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
                GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE,
                GWL_STYLE, GW_HWNDNEXT, GW_OWNER, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    };

    struct RestoreDpi(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreDpi {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }

    pub(super) struct WinInfo {
        pub pid: u32,
        pub app: String,
        pub exe_stem: String,
        pub title: String,
        pub class: String,
        pub rect: (i32, i32, u32, u32),
    }

    fn read_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }

    fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked = 0u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                4,
            ) == 0
                && cloaked != 0
        }
    }

    fn exe_stem_for_pid(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(handle) };
        if ok == 0 || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
    }

    pub(super) fn is_browser_exe_stem(exe_stem: &str) -> bool {
        matches!(
            exe_stem.trim().to_ascii_lowercase().as_str(),
            "chrome" | "msedge" | "brave" | "firefox" | "arc" | "vivaldi" | "opera" | "chromium"
        )
    }

    fn resolve_uwp_app_pid(hwnd: HWND, host_pid: u32, class: &str) -> Option<u32> {
        if !class.eq_ignore_ascii_case("ApplicationFrameWindow") {
            return None;
        }
        struct Ctx {
            host_pid: u32,
            found: Option<u32>,
        }
        unsafe extern "system" fn cb(child: HWND, lparam: isize) -> i32 {
            let ctx = &mut *(lparam as *mut Ctx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(child, &mut pid);
            if pid != 0 && pid != ctx.host_pid {
                ctx.found = Some(pid);
                return 0;
            }
            1
        }
        let mut ctx = Ctx {
            host_pid,
            found: None,
        };
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::EnumChildWindows(
                hwnd,
                Some(cb),
                (&mut ctx as *mut Ctx) as isize,
            );
        }
        ctx.found
    }

    pub(super) fn window_info_fast(hwnd_u32: u32) -> Option<WinInfo> {
        let hwnd = hwnd_u32 as usize as HWND;
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return None;
        }
        let mut host_pid = 0u32;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut host_pid) } == 0 || host_pid == 0 {
            return None;
        }
        let title_len = unsafe { GetWindowTextLengthW(hwnd) };
        let title = if title_len > 0 {
            let mut buf = vec![0u16; title_len as usize + 1];
            let read = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if read > 0 {
                String::from_utf16_lossy(&buf[..read as usize])
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let class = read_class(hwnd);
        let pid = resolve_uwp_app_pid(hwnd, host_pid, &class).unwrap_or(host_pid);
        let mut rect = RECT::default();
        let has_rect = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut rect as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            ) == 0
                || GetWindowRect(hwnd, &mut rect) != 0
        };
        let bounds = if has_rect {
            (
                rect.left,
                rect.top,
                rect.right.saturating_sub(rect.left).max(0) as u32,
                rect.bottom.saturating_sub(rect.top).max(0) as u32,
            )
        } else {
            (0, 0, 0, 0)
        };
        let exe_stem = exe_stem_for_pid(pid)
            .or_else(|| (pid != host_pid).then(|| exe_stem_for_pid(host_pid)).flatten())
            .unwrap_or_else(|| class.clone());
        let app = match exe_stem.to_ascii_lowercase().as_str() {
            "chrome" => "Google Chrome".to_string(),
            "msedge" => "Microsoft Edge".to_string(),
            "brave" => "Brave Browser".to_string(),
            "firefox" => "Mozilla Firefox".to_string(),
            _ => exe_stem.clone(),
        };
        Some(WinInfo {
            pid,
            app,
            exe_stem,
            title,
            class,
            rect: bounds,
        })
    }

    pub(super) fn foreground_window_summary() -> Option<Value> {
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return None;
        }
        let hwnd = fg as usize as u32;
        let info = window_info_fast(hwnd)?;
        Some(json!({
            "hwnd": hwnd,
            "pid": info.pid,
            "class": info.class,
            "app": info.app,
            "exe": info.exe_stem,
            "title": info.title,
        }))
    }

    unsafe fn find_best_render_widget_rect(parent: HWND, depth: usize) -> Option<(HWND, RECT)> {
        if depth > 3 || parent.is_null() {
            return None;
        }
        let mut best: Option<(HWND, RECT, i64)> = None;
        let mut child = FindWindowExW(parent, null_mut(), null(), null());
        let mut visited = 0usize;
        while !child.is_null() && visited < 32 {
            visited += 1;
            if IsWindowVisible(child) != 0 {
                let cls = read_class(child);
                if cls == "Chrome_RenderWidgetHostHWND" {
                    let mut r = RECT::default();
                    if GetWindowRect(child, &mut r) != 0 {
                        let w = r.right as i64 - r.left as i64;
                        let h = r.bottom as i64 - r.top as i64;
                        let area = w.saturating_mul(h);
                        if w > 32 && h > 32 && best.as_ref().is_none_or(|(_, _, a)| area > *a) {
                            best = Some((child, r, area));
                        }
                    }
                } else if let Some((sub_h, sub_r)) = find_best_render_widget_rect(child, depth + 1) {
                    let area = (sub_r.right as i64 - sub_r.left as i64)
                        .max(0)
                        .saturating_mul((sub_r.bottom as i64 - sub_r.top as i64).max(0));
                    if best.as_ref().is_none_or(|(_, _, a)| area > *a) {
                        best = Some((sub_h, sub_r, area));
                    }
                }
            }
            child = FindWindowExW(parent, child, null(), null());
        }
        best.map(|(h, r, _)| (h, r))
    }

    pub(super) fn browser_render_widget_screen_rect(
        browser_pid: Option<u32>,
        title_hint: Option<&str>,
    ) -> Option<[i32; 5]> {
        let hint_low = title_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let _dpi = RestoreDpi(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        });
        unsafe {
            let fg = GetForegroundWindow();
            let mut cur = GetTopWindow(null_mut());
            let mut best: Option<(i32, HWND)> = None;
            for z in 0..128i32 {
                if cur.is_null() {
                    break;
                }
                if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 && !is_cloaked(cur) {
                    let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                    if (ex & WS_EX_TOOLWINDOW) == 0 {
                        if let Some(info) = window_info_fast(cur as usize as u32) {
                            let pid_ok = match browser_pid {
                                Some(want) => info.pid == want,
                                None => is_browser_exe_stem(&info.exe_stem),
                            };
                            if pid_ok
                                && info.class.starts_with("Chrome_WidgetWin_")
                                && info.rect.2 >= 200
                                && info.rect.3 >= 160
                            {
                                let mut score = 1000 - z;
                                if cur == fg {
                                    score += 5000;
                                }
                                if let Some(ref h) = hint_low {
                                    if info.title.to_lowercase().contains(h) {
                                        score += 10_000;
                                    }
                                }
                                if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                                    best = Some((score, cur));
                                }
                            }
                        }
                    }
                }
                cur = GetWindow(cur, GW_HWNDNEXT);
            }
            let (_, win_hwnd) = best?;
            let dpi_raw = GetDpiForWindow(win_hwnd);
            let dpi = if dpi_raw > 0 { dpi_raw as i32 } else { 96 };
            if let Some((rw_hwnd, r)) = find_best_render_widget_rect(win_hwnd, 0) {
                let rw_dpi = GetDpiForWindow(rw_hwnd);
                let eff_dpi = if rw_dpi > 0 { rw_dpi as i32 } else { dpi };
                return Some([
                    r.left,
                    r.top,
                    r.right.saturating_sub(r.left).max(1),
                    r.bottom.saturating_sub(r.top).max(1),
                    eff_dpi,
                ]);
            }
            let mut cr = RECT::default();
            if GetClientRect(win_hwnd, &mut cr) != 0 && cr.right > cr.left && cr.bottom > cr.top {
                let mut origin = POINT { x: 0, y: 0 };
                if ClientToScreen(win_hwnd, &mut origin) != 0 {
                    let top_chrome = (87 * dpi + 48) / 96;
                    let cw = cr.right.saturating_sub(cr.left);
                    let ch = cr.bottom.saturating_sub(cr.top);
                    if ch > top_chrome.saturating_add(48) {
                        return Some([origin.x, origin.y.saturating_add(top_chrome), cw, ch.saturating_sub(top_chrome), dpi]);
                    }
                }
            }
            None
        }
    }

    pub(super) fn scan_browser_native_overlays(browser_pid: Option<u32>) -> Vec<Value> {
        let _dpi = RestoreDpi(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        });
        let mut candidates: Vec<(u32, u32, String, String, &'static str, [i32; 4])> = Vec::new();
        unsafe {
            let fg = GetForegroundWindow();
            let mut cur = GetTopWindow(null_mut());
            for _ in 0..96 {
                if cur.is_null() || candidates.len() >= 6 {
                    break;
                }
                let hwnd_u32 = cur as usize as u32;
                if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 && !is_cloaked(cur) {
                    let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                    let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                    if (ex & WS_EX_TRANSPARENT) == 0 && hwnd_u32 != 0 {
                        if let Some(info) = window_info_fast(hwnd_u32) {
                            if info.pid != std::process::id() && info.rect.2 >= 48 && info.rect.3 >= 28 {
                                let owner_hwnd = GetWindow(cur, GW_OWNER);
                                let owner_info = (!owner_hwnd.is_null())
                                    .then(|| window_info_fast(owner_hwnd as usize as u32))
                                    .flatten();
                                let belongs = match browser_pid {
                                    Some(bp) => info.pid == bp || owner_info.as_ref().is_some_and(|o| o.pid == bp),
                                    None => {
                                        is_browser_exe_stem(&info.exe_stem)
                                            || owner_info.as_ref().is_some_and(|o| is_browser_exe_stem(&o.exe_stem))
                                    }
                                };
                                let kind_opt = if info.class == "Credential Dialog Xaml Host"
                                    && (cur == fg || browser_pid.is_none() || !owner_hwnd.is_null())
                                {
                                    Some("security_dialog")
                                } else if info.class == "#32770"
                                    && (belongs || (browser_pid.is_none() && cur == fg))
                                {
                                    Some("file_or_print_dialog")
                                } else if matches!(
                                    info.class.as_str(),
                                    "#32768"
                                        | "Xaml_WindowedPopupClass"
                                        | "Microsoft.UI.Content.PopupWindowSiteBridge"
                                ) && (belongs || cur == fg)
                                {
                                    Some("native_menu")
                                } else if belongs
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
                                        [info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32],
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
            if class.starts_with("Chrome_WidgetWin_") && title.trim().is_empty() {
                continue;
            }
            out.push(json!({
                "windowId": hwnd,
                "pid": pid,
                "class": class,
                "title": title,
                "kind": kind,
                "screenRect": rect,
                "controls": [],
            }));
        }
        out
    }
}

/// 跨模块导出：当前前台窗口轻量摘要（`hwnd`/`pid`/`class`/`app`/`title`），供 Chrome↔剑来自动 `handoff`。
pub fn foreground_window_summary() -> Option<Value> {
    #[cfg(windows)]
    {
        win_inspect::foreground_window_summary()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 跨模块导出：扫描 Chromium 原生权限/认证气泡、`#32770` 文件/打印框与安全弹窗。
pub fn scan_browser_native_overlays(browser_pid: Option<u32>) -> Vec<Value> {
    #[cfg(windows)]
    {
        win_inspect::scan_browser_native_overlays(browser_pid)
    }
    #[cfg(not(windows))]
    {
        let _ = browser_pid;
        Vec::new()
    }
}

/// 跨模块导出：`<0.2ms` Win32 读取 `Chrome_RenderWidgetHostHWND` 物理屏幕矩形 `[sx, sy, pw, ph, dpi]`。
pub fn browser_render_widget_screen_rect(
    browser_pid: Option<u32>,
    title_hint: Option<&str>,
) -> Option<[i32; 5]> {
    #[cfg(windows)]
    {
        win_inspect::browser_render_widget_screen_rect(browser_pid, title_hint)
    }
    #[cfg(not(windows))]
    {
        let _ = (browser_pid, title_hint);
        None
    }
}

/// 返回指定窗口 ID 的 `(app, title)` 标签（供 Meteor 等跨模块使用）。
pub(crate) fn window_label(id: u32) -> Option<(String, String)> {
    #[cfg(windows)]
    {
        let info = win_inspect::window_info_fast(id)?;
        Some((info.app, info.title))
    }
    #[cfg(not(windows))]
    {
        let w = xcap::Window::all()
            .ok()?
            .into_iter()
            .find(|w| w.id().ok() == Some(id))?;
        Some((w.app_name().ok()?, w.title().unwrap_or_default()))
    }
}
