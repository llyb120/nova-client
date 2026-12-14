//! Window enumeration, closed-window diagnostics, foreground & occlusion queries,
//! browser native overlay scanning & handoff hints, activation, popup matching, and app rules.

use super::*;
use xcap::{Monitor, Window};

/// Pure geometry predicate checking whether physical screen point `(sx, sy)` lands inside a browser
/// window's client viewport strictly below top browser chrome (`sy > win_top + (110 * dpi_scale)`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_point_in_browser_client_area(
    sx: i32,
    sy: i32,
    win_rect: (i32, i32, u32, u32),
    dpi_scale: f64,
) -> bool {
    let (wx, wy, ww, wh) = win_rect;
    if ww == 0 || wh == 0 {
        return false;
    }
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.75, 4.0)
    } else {
        1.0
    };
    let top_chrome_px = (110.0 * scale).round() as i64;
    let sx64 = sx as i64;
    let sy64 = sy as i64;
    let wx0 = wx as i64;
    let wy0 = wy as i64;
    let wx1 = wx0 + ww as i64;
    let wy1 = wy0 + wh as i64;
    sx64 >= wx0 && sx64 < wx1 && sy64 > wy0 + top_chrome_px && sy64 < wy1
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_native_browser_dialog_class(class: &str) -> bool {
    class == "#32770" || class == "#32768" || class == "Credential Dialog Xaml Host"
}

#[cfg(windows)]
pub(super) fn window_dpi_scale(hwnd: u32) -> f64 {
    if hwnd == 0 {
        return 1.0;
    }
    let raw = unsafe {
        windows_sys::Win32::UI::HiDpi::GetDpiForWindow(
            hwnd as usize as windows_sys::Win32::Foundation::HWND,
        )
    };
    if raw > 0 {
        (raw as f64 / 96.0).clamp(0.75, 4.0)
    } else {
        1.0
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

/// Drops phantom empty `Chrome_WidgetWin_*` shells (`title == ""` and `controls == []`)
/// while retaining real dialogs (`#32770`, `Credential Dialog Xaml Host`) and genuine Chrome bubbles
/// that carry a non-empty title or interactive controls.
pub(super) fn filter_browser_native_overlays(overlays: Vec<Value>) -> Vec<Value> {
    overlays
        .into_iter()
        .filter(|ov| {
            let class = ov["class"].as_str().unwrap_or_default();
            let title = ov["title"].as_str().unwrap_or_default();
            let kind = ov["kind"].as_str().unwrap_or_default();
            let controls_empty = ov["controls"].as_array().is_none_or(Vec::is_empty);
            if matches!(kind, "file_or_print_dialog" | "security_dialog") || class == "#32770" {
                return true;
            }
            !(class.starts_with("Chrome_WidgetWin_") && title.trim().is_empty() && controls_empty)
        })
        .collect()
}

/// R3 Chrome × Jianlai Co-Op 跨模块导出：2–6ms 剪枝 `UIA_Document` 扫描 Chromium 原生权限/WebAuthn/密码/下载气泡、
/// `#32770` 文件/打印框与 `Credential Dialog Xaml Host`，直接返回窗口矩形与可交互控件中心物理像素坐标。
pub fn scan_browser_native_overlays(browser_pid: Option<u32>) -> Vec<Value> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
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
        let _dpi = RestoreDpi(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        });
        filter_browser_native_overlays(uia::scan_browser_overlays(browser_pid))
    }
    #[cfg(not(windows))]
    {
        let _ = browser_pid;
        Vec::new()
    }
}

/// R3 Chrome × Jianlai Co-Op 跨模块导出：`<0.2ms` Win32 读取 `Chrome_RenderWidgetHostHWND`
/// 在 Per-Monitor DPI v2 下的物理屏幕矩形 `[sx, sy, pw, ph, dpi]`，供跨栈文件拖拽与坐标映射使用。
pub fn browser_render_widget_screen_rect(
    browser_pid: Option<u32>,
    title_hint: Option<&str>,
) -> Option<[i32; 5]> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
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
        let _dpi = RestoreDpi(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        });
        privilege::browser_render_widget_screen_rect(browser_pid, title_hint)
    }
    #[cfg(not(windows))]
    {
        let _ = (browser_pid, title_hint);
        None
    }
}

/// Pure helper deciding whether a post-action foreground transition from `pre_wid` to `fg_wid`
/// represents closing/accepting a dialog/popup back onto a main browser window that `browser_*` can serve.
/// Never emits reverse handoff when the browser extension is disconnected or on restricted internal
/// pages (`chrome://extensions`, `edge://extensions`, `about:`, Web Store) where only Jianlai works!
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn build_reverse_browser_handoff(
    pre_wid: Option<u32>,
    pre_was_dialog_or_non_browser: bool,
    pre_still_open: bool,
    fg_wid: u32,
    fg_pid: u32,
    fg_is_main_browser: bool,
    ext_connected: bool,
    fg_is_restricted_page: bool,
    fg_app: &str,
    fg_title: &str,
) -> Option<Value> {
    let pre = pre_wid?;
    if pre == fg_wid || !fg_is_main_browser || !ext_connected || fg_is_restricted_page {
        return None;
    }
    if !pre_was_dialog_or_non_browser && pre_still_open {
        return None;
    }
    Some(json!({
        "target": "browser",
        "reason": "dialog_closed_to_browser",
        "windowId": fg_wid,
        "pid": fg_pid,
        "app": fg_app,
        "title": fg_title,
        "nextTool": "browser_view",
    }))
}

/// Pure helper emitting a concise hint when desktop `activate` or `act` observes a main Chromium
/// browser foreground window whose live `ext_ws` controllability is `Some(true)` (e.g. the Chrome
/// extension reconnected mid-session during a Jianlai fallback).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn build_browser_handoff_hint(
    is_main_browser: bool,
    controllable: Option<bool>,
    app: &str,
) -> Option<String> {
    if !is_main_browser || controllable != Some(true) {
        return None;
    }
    let name = app.trim();
    let browser = if name.is_empty() { "浏览器" } else { name };
    Some(format!(
        "{browser} 扩展已在线；如用户未要求仅用桌面操作，也可使用 browser_view / browser_act。"
    ))
}

#[cfg(windows)]
pub(super) fn browser_handoff_hint_for_window(fg_wid: u32) -> Option<String> {
    let fg_info = privilege::window_info_fast(fg_wid)?;
    let is_main_browser = privilege::is_browser_exe_stem(&fg_info.exe_stem)
        && fg_info.class.starts_with("Chrome_WidgetWin_")
        && fg_info.rect.2 > 600
        && fg_info.rect.3 > 400;
    if !is_main_browser {
        return None;
    }
    let controllable =
        crate::browser::ext_ws::is_browser_window_controllable(&fg_info.exe_stem, &fg_info.title);
    build_browser_handoff_hint(is_main_browser, controllable, &fg_info.app)
}

#[cfg(windows)]
pub(super) fn browser_handoff_hint_for_owner_window(owner: &str, fg_wid: u32) -> Option<String> {
    let hint = browser_handoff_hint_for_window(fg_wid)?;
    should_emit_browser_handoff_hint_once(owner, fg_wid, Instant::now()).then_some(hint)
}

pub(super) fn window_surface(w: &Window) -> Result<Surface> {
    let id = w.id().map_err(err)?;
    #[cfg(windows)]
    {
        let info = privilege::window_info_fast(id).ok_or_else(|| closed_window_error(Some(id)))?;
        Ok(Surface {
            id,
            pid: Some(info.pid),
            x: info.rect.0,
            y: info.rect.1,
            width: info.rect.2,
            height: info.rect.3,
        })
    }
    #[cfg(not(windows))]
    Ok(Surface {
        id,
        pid: Some(w.pid().map_err(err)?),
        x: w.x().map_err(err)?,
        y: w.y().map_err(err)?,
        width: w.width().map_err(err)?,
        height: w.height().map_err(err)?,
    })
}
pub(super) fn monitor_surface(m: &Monitor) -> Result<Surface> {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiveWindowRow {
    pub(super) window_id: u32,
    pub(super) app: String,
    pub(super) title: String,
    pub(super) focused: bool,
    pub(super) minimized: bool,
}

pub(super) fn format_closed_window_error(
    prefix: &str,
    stale_window_id: Option<u32>,
    live: &[LiveWindowRow],
) -> String {
    let clean = |s: &str, max_chars: usize| -> String {
        let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '"' { ' ' } else { c }).collect();
        let trimmed = flat.trim();
        let mut out: String = trimmed.chars().take(max_chars).collect();
        if trimmed.chars().count() > max_chars {
            out.push('…');
        }
        out
    };
    let head = match stale_window_id.filter(|&id| id != 0) {
        Some(wid) => format!("{prefix}（windowId={wid} 已不存在）"),
        None => prefix.to_string(),
    };
    if live.is_empty() {
        return format!("{head}；当前打开窗口：[]，请先确认目标应用已打开");
    }
    let rows: Vec<String> = live
        .iter()
        .take(8)
        .map(|w| {
            format!(
                "{{windowId:{}, app:\"{}\", title:\"{}\", focused:{}, minimized:{}}}",
                w.window_id,
                clean(&w.app, 28),
                clean(&w.title, 44),
                w.focused,
                w.minimized
            )
        })
        .collect();
    format!(
        "{head}；当前打开窗口：[{}]，请直接改用上述最新 windowId",
        rows.join(", ")
    )
}

pub(super) fn collect_live_window_rows_fast(max_entries: usize) -> Vec<LiveWindowRow> {
    #[cfg(windows)]
    {
        privilege::fast_open_windows_summary(max_entries)
            .into_iter()
            .map(|w| LiveWindowRow {
                window_id: w.window_id,
                app: w.app,
                title: w.title,
                focused: w.focused,
                minimized: w.minimized,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Window::all()
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|w| {
                Some(LiveWindowRow {
                    window_id: w.id().ok()?,
                    app: w.app_name().ok()?,
                    title: w.title().ok()?,
                    focused: w.is_focused().unwrap_or(false),
                    minimized: w.is_minimized().unwrap_or(false),
                })
            })
            .take(max_entries)
            .collect()
    }
}

pub(super) fn closed_window_error_with_prefix(prefix: &str, stale_window_id: Option<u32>) -> String {
    let live = collect_live_window_rows_fast(8);
    format_closed_window_error(prefix, stale_window_id, &live)
}

pub(super) fn closed_window_error(stale_window_id: Option<u32>) -> String {
    closed_window_error_with_prefix("程序窗口已关闭", stale_window_id)
}

#[cfg(windows)]
pub(super) fn ensure_window_exists(wid: u32) -> Result<()> {
    let hwnd = wid as usize as windows_sys::Win32::Foundation::HWND;
    if hwnd.is_null() || unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd) } == 0
    {
        wgc::evict_window(wid);
        return Err(closed_window_error(Some(wid)));
    }
    Ok(())
}

pub(super) fn window(id: u32) -> Result<Window> {
    Window::all()
        .map_err(err)?
        .into_iter()
        .find(|w| w.id().ok() == Some(id))
        .ok_or_else(|| closed_window_error(Some(id)))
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

/// 返回统一的双键应用匹配列表（`[FileDescription, exe_stem, exe_stem.exe]`）、进程名 `exe_stem` 及标题，
/// 确保 `app_rules` 与 `tool_experience` 跨历史中文名/英文进程名 100% 命中，并支持按浏览器可执行文件判定扩展连接。
pub(super) fn window_label_keys(id: u32) -> Option<(String, String, Vec<String>, String)> {
    #[cfg(windows)]
    {
        let info = privilege::window_info(id)?;
        let keys = privilege::app_match_keys(&info.app, &info.exe_stem);
        return Some((info.app, info.exe_stem, keys, info.title));
    }
    #[cfg(not(windows))]
    {
        let (app, title) = window_label(id)?;
        let keys = vec![app.clone()];
        Some((app.clone(), app, keys, title))
    }
}
/// 后台模式没有「前台」可比较：恒为 None，使所有前台一致性校验自然成立。
pub(super) fn foreground() -> Result<Option<(u32, u32)>> {
    if background::active() { return Ok(None); }
    real_foreground()
}
#[cfg(windows)]
pub(super) fn real_foreground() -> Result<Option<(u32, u32)>> {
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
pub(super) fn real_foreground() -> Result<Option<(u32, u32)>> {
    for w in Window::all().map_err(err)? {
        if w.is_focused().map_err(err)? {
            return Ok(Some((w.id().map_err(err)?, w.pid().map_err(err)?)));
        }
    }
    Ok(None)
}
pub(super) fn windows() -> Result<Value> {
    let mut rows = Vec::new();
    for w in Window::all().map_err(err)? {
        let id = w.id().map_err(err)?;
        #[cfg(windows)]
        if privilege::is_window_cloaked(id) || privilege::is_self_hud_overlay(id) {
            continue;
        }
        #[cfg(windows)]
        let (width_val, height_val) = match privilege::window_info_fast(id) {
            Some(info) => (Some(info.rect.2), Some(info.rect.3)),
            None => (None, None),
        };
        #[cfg(not(windows))]
        let (width_val, height_val) = (w.width().ok(), w.height().ok());
        rows.push(
            json!({"windowId":id,"pid":w.pid().map_err(err)?,
            "monitorId":w.current_monitor().and_then(|m| m.id()).ok(),
            "width":width_val,"height":height_val,
            "app":w.app_name().map_err(err)?,"title":w.title().map_err(err)?,
            "focused":w.is_focused().map_err(err)?,"minimized":w.is_minimized().map_err(err)?}),
        );
    }
    Ok(json!({"windows":rows}))
}

pub(super) fn window_app_matches_query(w: &Value, q_lower: &str) -> bool {
    let Some(app) = w["app"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let leaf = app.rsplit(['\\', '/']).next().unwrap_or(app);
    leaf.to_lowercase().contains(q_lower)
}

/// True when `hwnd_u32` is an owned popup, floating bubble, tool window, or menu/dialog
/// belonging to a host window rather than an independent top-level main window.
/// Unowned `WS_POPUP` windows are delegated to `privilege::is_popup_or_menu_window` so frameless
/// primary/fullscreen `WS_POPUP` app windows are never misclassified as auxiliary (zero raw px magic numbers).
#[cfg(windows)]
pub(super) fn is_auxiliary_window(hwnd_u32: u32) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowLongW, IsWindow, IsWindowVisible, GWL_EXSTYLE, GW_OWNER,
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return false;
    }
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
    let has_visible_owner = !owner.is_null()
        && owner != hwnd
        && unsafe { IsWindowVisible(owner) != 0 }
        && !privilege::is_window_cloaked(owner as usize as u32);
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
    let is_tool_or_noactivate = ((ex_style & WS_EX_TOOLWINDOW) != 0
        && (ex_style & WS_EX_APPWINDOW) == 0)
        || (ex_style & WS_EX_NOACTIVATE) != 0;
    if has_visible_owner || is_tool_or_noactivate {
        return true;
    }
    privilege::is_popup_or_menu_window(hwnd_u32).is_some()
}

/// Pure resolver for `jianlai_windows(query=..., observe=true)`.
/// 1. Single usable match -> returns its `windowId`.
/// 2. Multiple usable matches -> if a subset matches by application name (`w["app"]`), narrow
///    to that subset (a unique app match wins immediately over document-title collisions).
/// 3. If >1 candidate still remains and ALL share the exact same non-zero `pid`, filter out
///    owned/popup/auxiliary windows via `is_auxiliary(window_id)`: if **exactly 1** unowned
///    primary window remains, return it; if 0 or >=2 peer primary windows remain (or PIDs differ),
///    return `None` without guessing.
pub(super) fn pick_observe_window_target<F>(
    usable: &[&Value],
    q_lower: &str,
    mut is_auxiliary: F,
) -> Option<u32>
where
    F: FnMut(u32) -> bool,
{
    let wid_of = |w: &Value| w["windowId"].as_u64().and_then(|id| u32::try_from(id).ok());
    match usable {
        [] => None,
        [one] => wid_of(one),
        many => {
            let app_matched: Vec<&Value> = many
                .iter()
                .copied()
                .filter(|w| window_app_matches_query(w, q_lower))
                .collect();
            let pool: &[&Value] = if app_matched.len() == 1 {
                return wid_of(app_matched[0]);
            } else if !app_matched.is_empty() {
                &app_matched
            } else {
                many
            };
            let first_pid = pool.first()?.get("pid")?.as_u64().filter(|&p| p != 0)?;
            if !pool
                .iter()
                .all(|w| w.get("pid").and_then(Value::as_u64) == Some(first_pid))
            {
                return None;
            }
            let mut primaries = pool.iter().filter_map(|w| {
                let id = wid_of(w)?;
                (!is_auxiliary(id)).then_some(id)
            });
            let primary = primaries.next()?;
            primaries.next().is_none().then_some(primary)
        }
    }
}

/// Resolves the single unambiguous target `windowId` for `windows(query=..., observe=true)`.
pub(super) fn resolve_windows_query_target(usable: &[&Value], q_lower: &str) -> Option<u32> {
    #[cfg(windows)]
    {
        pick_observe_window_target(usable, q_lower, is_auxiliary_window)
    }
    #[cfg(not(windows))]
    {
        pick_observe_window_target(usable, q_lower, |_| false)
    }
}

#[cfg(windows)]
#[inline]
pub(super) fn is_hwnd_visible_uncloaked(hwnd_u32: u32) -> bool {
    let h = hwnd_u32 as usize as windows_sys::Win32::Foundation::HWND;
    !h.is_null()
        && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) != 0 }
        && !privilege::is_window_cloaked(hwnd_u32)
}

#[cfg(windows)]
pub(super) fn resolve_visible_uia_root(candidate: u32, allow_iconic: bool) -> Option<u32> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GA_ROOT,
    };
    let hwnd = candidate as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.is_null() {
        return None;
    }
    let root_u32 = root as usize as u32;
    if unsafe { IsWindowVisible(root) } == 0
        || (!allow_iconic && unsafe { IsIconic(root) } != 0)
        || privilege::is_window_cloaked(root_u32)
    {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(root, &mut pid) };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    Some(root_u32)
}

#[cfg(windows)]
pub(super) fn resolve_uia_target_and_popup(
    requested_window: Option<u32>,
    before: Option<(u32, u32)>,
) -> (Option<u32>, Option<privilege::ActivePopupWindow>) {
    let allow_iconic = background::active();
    let fg_root = before.and_then(|(h, _)| resolve_visible_uia_root(h, allow_iconic));
    let fg_popup = (!allow_iconic)
        .then(|| fg_root.and_then(privilege::is_popup_or_menu_window))
        .flatten();
    if let Some(w) = requested_window.and_then(|w| resolve_visible_uia_root(w, allow_iconic)) {
        let matched_popup = fg_popup.filter(|p| {
            p.window_id == w
                || p.parent_hwnd == Some(w)
                || privilege::window_info_fast(w).is_some_and(|wi| wi.pid == p.pid)
        });
        return (Some(w), matched_popup);
    }
    let Some(fg_root) = fg_root else {
        return (None, None);
    };
    // When observing the foreground desktop without an explicit `windowId`, if `GetForegroundWindow()`
    // is an active popup or nested WebView popup (e.g. `4853338`, `6164484`, or `5178498` above main
    // window `855782`), anchor `uia_target` on the visible parent main window for context while ALWAYS
    // preserving `fg_popup` so `overlay` is emitted even for 0-UIA self-drawn Qt/DirectUI popups!
    if let Some(pop) = fg_popup {
        if let Some(parent_main) = pop
            .parent_hwnd
            .and_then(|ph| resolve_visible_uia_root(ph, false))
        {
            return (Some(parent_main), Some(pop));
        }
        return (Some(pop.window_id), Some(pop));
    }
    (Some(fg_root), None)
}

#[cfg(windows)]
#[allow(dead_code)]
pub(super) fn uia_target_hwnd(requested_window: Option<u32>, before: Option<(u32, u32)>) -> Option<u32> {
    resolve_uia_target_and_popup(requested_window, before).0
}

#[cfg(windows)]
pub(super) fn foreign_occluders_above(target_hwnd: u32) -> Vec<(i32, i32, i32, i32)> {
    foreign_occluders_above_with_context(target_hwnd, None, &[])
}

#[cfg(windows)]
pub(super) fn foreign_occluders_above_with_context(
    target_hwnd: u32,
    active_popup_rect: Option<(i32, i32, i32, i32)>,
    trusted_hwnds: &[u32],
) -> Vec<(i32, i32, i32, i32)> {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::{
            GetClassNameW, GetTopWindow, GetWindow, GetWindowDisplayAffinity, GetWindowLongW,
            GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE,
            GWL_STYLE, GW_HWNDNEXT, WDA_EXCLUDEFROMCAPTURE, WS_CAPTION, WS_EX_TRANSPARENT,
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
        let self_pid = std::process::id();
        let mut cur = GetTopWindow(std::ptr::null_mut());
        let mut walked = 0usize;
        let mut visible_seen = 0usize;
        while !cur.is_null() && cur != target && walked < 1024 && visible_seen < 96 {
            walked += 1;
            if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
                visible_seen += 1;
                let mut cloaked = 0u32;
                let _ = DwmGetWindowAttribute(cur, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
                let mut affinity = 0u32;
                let excluded = GetWindowDisplayAffinity(cur, &mut affinity) != 0 && affinity == WDA_EXCLUDEFROMCAPTURE;
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                if cloaked == 0 && !excluded && (ex & WS_EX_TRANSPARENT) == 0 {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(cur, &mut pid);
                    if pid != 0 && pid != target_pid && pid != self_pid {
                        let cur_u32 = cur as usize as u32;
                        let owned_by_host =
                            privilege::is_window_owned_by_host(cur_u32, target_hwnd, target_pid);
                        let in_trusted = trusted_hwnds.contains(&cur_u32);
                        let mut rect = RECT::default();
                        let has_rect = DwmGetWindowAttribute(
                            cur,
                            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                            &mut rect as *mut _ as _,
                            std::mem::size_of::<RECT>() as u32,
                        ) == 0
                            || GetWindowRect(cur, &mut rect) != 0;
                        let rect_w = rect.right as i64 - rect.left as i64;
                        let rect_h = rect.bottom as i64 - rect.top as i64;
                        if has_rect && rect_w > 8 && rect_h > 8 {
                            let frameless_hosted_in_popup = active_popup_rect.is_some_and(|prect| {
                                let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                                if (style & WS_CAPTION) == WS_CAPTION {
                                    return false;
                                }
                                let mut class_buf = [0u16; 96];
                                let clen = GetClassNameW(
                                    cur,
                                    class_buf.as_mut_ptr(),
                                    class_buf.len() as i32,
                                );
                                let cls = if clen > 0 {
                                    String::from_utf16_lossy(&class_buf[..clen as usize])
                                } else {
                                    String::new()
                                };
                                let crect = (
                                    rect.left,
                                    rect.top,
                                    rect_w.clamp(0, i32::MAX as i64) as i32,
                                    rect_h.clamp(0, i32::MAX as i64) as i32,
                                );
                                privilege::is_hosted_render_class(&cls)
                                    && privilege::is_inner_rect_mostly_contained(prect, crect)
                            });
                            if privilege::is_foreign_occluder_window(
                                pid,
                                target_pid,
                                self_pid,
                                owned_by_host,
                                in_trusted,
                                frameless_hosted_in_popup,
                            ) {
                                out.push((rect.left, rect.top, rect.right, rect.bottom));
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

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const ACTIVATE_TRAY_HIDDEN_ERR: &str =
    "目标窗口已隐藏到系统托盘且无法直接显示（如按 Esc 隐藏了微信），请用快捷键（如微信 Ctrl+Alt+W）或点击托盘图标恢复窗口";
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const ACTIVATE_DENIED_ERR: &str =
    "系统未允许激活该窗口；请观察当前桌面，不要重复激活或发送按键";

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn window_restore_commands(was_iconic: bool, was_hidden: bool) -> &'static [i32] {
    // Win32 ShowWindow commands: SW_SHOWNORMAL = 1, SW_SHOW = 5, SW_RESTORE = 9.
    const RESTORE_ONLY: &[i32] = &[9];
    const SHOW_AND_NORMAL: &[i32] = &[5, 1];
    const SHOW_AND_RESTORE: &[i32] = &[5, 9];
    match (was_hidden, was_iconic) {
        (true, true) => SHOW_AND_RESTORE,
        (true, false) => SHOW_AND_NORMAL,
        (false, true) => RESTORE_ONLY,
        (false, false) => &[],
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn is_activate_satisfied(target_visible: bool, fg_matched: bool) -> bool {
    target_visible && fg_matched
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn activate_failure_message(target_visible: bool) -> &'static str {
    if !target_visible {
        ACTIVATE_TRAY_HIDDEN_ERR
    } else {
        ACTIVATE_DENIED_ERR
    }
}

#[cfg(windows)]
pub(super) fn bring_to_front(id: u32) -> Result<bool> {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
        IsHungAppWindow, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindowAsync, ASFW_ANY,
    };
    check_user_intervened()?;
    let hwnd = id as usize as windows_sys::Win32::Foundation::HWND;
    if privilege::is_window_hung(id) {
        return Err("目标窗口当前无响应（挂起），已停止激活以免卡死；请先在桌面恢复或重启该应用".into());
    }
    if privilege::is_window_cloaked(id) {
        return Err("目标窗口位于其它虚拟桌面或已挂起（DWMWA_CLOAKED），无法直接激活；请先切回对应桌面".into());
    }
    let (was_iconic, was_hidden) = unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let was_iconic = IsIconic(hwnd) != 0;
        let was_hidden = IsWindowVisible(hwnd) == 0;
        for &cmd in window_restore_commands(was_iconic, was_hidden) {
            ShowWindowAsync(hwnd, cmd);
        }
        (was_iconic, was_hidden)
    };
    let was_restored = was_iconic || was_hidden;
    // Wait up to 180ms for `SW_SHOW`/`SW_SHOWNORMAL`/`SW_RESTORE` to surface & un-minimize
    // (`IsWindowVisible != 0 && IsIconic == 0`) BEFORE `SetForegroundWindow` so tray-hidden (`SW_HIDE`)
    // or iconic windows never stay invisible or 160x28 stub!
    if was_restored {
        let restore_deadline = Instant::now() + Duration::from_millis(180);
        while unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 }
            && Instant::now() < restore_deadline
        {
            check_user_intervened()?;
            sleep_cancellable(Duration::from_millis(12))?;
        }
        sleep_cancellable(Duration::from_millis(15))?;
    }
    unsafe {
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
    Ok(was_restored)
}
/// Keyboard focus is a safety check, never permission to activate a window behind the screenshot.
pub(super) fn regain(expected: Option<(u32, u32)>) -> Result<()> {
    if foreground()? == expected { return Ok(()); }
    Err("输入焦点已改变，已停止按键/文字输入；请根据新截图继续，不自动切回窗口".into())
}

/// 控件观察的目标窗口：给了图片像素点就取该点最上层窗口；否则用截图时记录的前台窗口
/// （比实时前台更贴合这张图的坐标空间），没有记录才退回当前前台。
#[cfg(windows)]
/// 观察对象优先级：windowId > x/y 所在窗口 > 快照记录的前台窗口 > 实时前台。
/// shot 仅给 x/y 时需要（x/y 是图片像素）；没有快照时仍可按 windowId 或前台观察。
pub(super) fn target_window(shot: Option<&Shot>, window_id: Option<u32>, x: Option<i32>, y: Option<i32>, observed: Option<u32>) -> Result<u32> {
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, IsWindow, WindowFromPoint, GA_ROOT,
    };
    let window = if let Some(id) = window_id {
        let hwnd = id as usize as HWND;
        if unsafe { IsWindow(hwnd) } == 0 {
            return Err(closed_window_error(Some(id)));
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

/// Decides whether `jianlai_view(windowId=...)` should auto-enable single-HWND WGC cropping.
///
/// Rule:
/// - Explicit `crop: Some(c)` is always respected.
/// - Background mode (`bg == true`) returns `false` because background capture handles WGC directly.
/// - When `fg_hwnd == Some(wid)` or `fg_is_owned_popup` is `true` (a focused same-PID popup/menu/dialog
///   or cross-PID hosted popup belonging to `wid` — never a regular sibling top-level window of the same
///   app), `wid` is treated as foreground-active so single-HWND WGC does not drop the focused popup,
///   unless a genuinely foreign window overlaps `wid` above it in Z-order (`has_foreign_occluders`,
///   computed via `foreign_occluders_above_with_context` with the owned popup excluded).
/// - Otherwise (foreign foreground, regular same-app sibling window foreground, or no foreground window),
///   returns `true` so callers get an unobstructed window view (pass explicit `crop: false` to keep
///   full desktop pixels regardless).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn should_auto_crop_window_view(
    explicit_crop: Option<bool>,
    target_wid: Option<u32>,
    bg: bool,
    fg_hwnd: Option<u32>,
    fg_is_owned_popup: bool,
    has_foreign_occluders: bool,
) -> bool {
    match explicit_crop {
        Some(c) => c,
        None => {
            !bg && target_wid.is_some_and(|wid| {
                let target_active =
                    fg_hwnd == Some(wid) || (fg_hwnd.is_some() && fg_is_owned_popup);
                !target_active || has_foreign_occluders
            })
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn occluders_intersect_window_rect(
    occluders: &[(i32, i32, i32, i32)],
    win_rect: Option<(i32, i32, u32, u32)>,
) -> bool {
    match win_rect {
        Some((wx, wy, ww, wh)) if ww > 0 && wh > 0 => {
            let wr = wx.saturating_add(ww.min(i32::MAX as u32) as i32);
            let wb = wy.saturating_add(wh.min(i32::MAX as u32) as i32);
            occluders.iter().any(|&(ol, ot, or_, ob)| {
                ol < or_ && ot < ob && ol < wr && or_ > wx && ot < wb && ob > wy
            })
        }
        _ => !occluders.is_empty(),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_popup_matched_to_target_window(
    target_wid: u32,
    target_rect: Option<(i32, i32, u32, u32)>,
    popup_rect: (i32, i32, i32, i32),
    popup_parent_hwnd: Option<u32>,
    popup_parent_rect: Option<(i32, i32, i32, i32)>,
    owned_by_other_parent: bool,
) -> bool {
    let Some(parent_hwnd) = popup_parent_hwnd else {
        return true;
    };
    if parent_hwnd == target_wid {
        return true;
    }
    if owned_by_other_parent {
        return false;
    }
    // For ownerless toolkits, `is_popup_or_menu_window` anchors to the largest same-PID window
    // across all monitors. Only associate with `target_wid` when the popup overlaps `target_wid`
    // and does NOT overlap that sibling main window.
    let overlaps = |a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)| {
        if a.2 <= 0 || a.3 <= 0 || b.2 <= 0 || b.3 <= 0 {
            return false;
        }
        let ar = a.0.saturating_add(a.2);
        let ab = a.1.saturating_add(a.3);
        let br = b.0.saturating_add(b.2);
        let bb = b.1.saturating_add(b.3);
        a.0 < br && ar > b.0 && a.1 < bb && ab > b.1
    };
    let overlaps_target = target_rect.is_some_and(|(x, y, w, h)| {
        w > 0
            && h > 0
            && overlaps(
                popup_rect,
                (
                    x,
                    y,
                    w.min(i32::MAX as u32) as i32,
                    h.min(i32::MAX as u32) as i32,
                ),
            )
    });
    let overlaps_other = popup_parent_rect.is_some_and(|pr| overlaps(popup_rect, pr));
    overlaps_target && !overlaps_other
}

/// Checks whether the current foreground window (`fg_pair`) is an owned child popup/menu/dialog or
/// cross-PID hosted popup belonging to `wid` (never a regular sibling top-level window of the same
/// app). Returns `(popup_rect, trusted_hwnds)` for `foreign_occluders_above_with_context`.
#[cfg(windows)]
pub(super) fn resolve_owned_foreground_popup_for_view(
    wid: u32,
    fg_pair: Option<(u32, u32)>,
    host_info: Option<&privilege::WinInfo>,
) -> Option<(Option<(i32, i32, i32, i32)>, Vec<u32>)> {
    let (fg_raw, fg_pid) = fg_pair?;
    if fg_raw == wid {
        return None;
    }
    let fg_root = resolve_visible_uia_root(fg_raw, false)?;
    if fg_root == wid {
        return Some((None, vec![fg_raw]));
    }
    let host_pid = host_info.map(|i| i.pid).unwrap_or(0);
    let fg_info = privilege::window_info_fast(fg_root);
    let effective_fg_pid = fg_info.as_ref().map(|i| i.pid).unwrap_or(fg_pid);
    let same_pid = host_pid != 0 && (effective_fg_pid == host_pid || fg_pid == host_pid);

    // Direct owner chain reaching `wid` itself covers both same-PID owned modals/popups and
    // cross-PID hosted popups without falsely matching a sibling top-level window owned by a
    // hidden same-PID app root.
    let direct_owner = privilege::is_window_owned_by_host(fg_root, wid, 0);
    // Cross-PID helper popups (e.g. WebView2 / embedded frames) may be owned by an intermediate
    // popup in `host_pid`; `!same_pid` ensures same-PID sibling windows never match this branch.
    let cross_pid_owned =
        !same_pid && host_pid != 0 && privilege::is_window_owned_by_host(fg_root, wid, host_pid);

    if !same_pid && !direct_owner && !cross_pid_owned {
        return None;
    }

    let (_, matched_popup) = resolve_uia_target_and_popup(Some(wid), fg_pair);
    let is_same_pid_popup = matched_popup.is_some_and(|pop| {
        let owned_by_other_parent = pop
            .parent_hwnd
            .is_some_and(|ph| ph != wid && privilege::is_window_owned_by_host(fg_root, ph, 0));
        is_popup_matched_to_target_window(
            wid,
            host_info.map(|i| i.rect),
            pop.rect,
            pop.parent_hwnd,
            pop.parent_rect,
            owned_by_other_parent,
        )
    });

    if !direct_owner && !cross_pid_owned && !is_same_pid_popup {
        return None;
    }

    let mut trusted_hwnds = vec![fg_raw];
    if fg_root != fg_raw {
        trusted_hwnds.push(fg_root);
    }
    if let Some(pop) = matched_popup {
        if !trusted_hwnds.contains(&pop.window_id) {
            trusted_hwnds.push(pop.window_id);
        }
    }
    let fg_popup_rect = matched_popup.map(|p| p.rect).or_else(|| {
        fg_info
            .as_ref()
            .filter(|i| i.rect.2 > 0 && i.rect.3 > 0)
            .map(|i| {
                (
                    i.rect.0,
                    i.rect.1,
                    i.rect.2.min(i32::MAX as u32) as i32,
                    i.rect.3.min(i32::MAX as u32) as i32,
                )
            })
    });
    Some((fg_popup_rect, trusted_hwnds))
}

/// 渐进式披露：每个应用的操作规则单独写在 scripts/jianlai-apps.json，只有真的观察到这个
/// 应用时才追加（每轮仅一次），核心提示词保持泛用。
pub(super) static APP_PACKS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(||
    serde_json::from_str(include_str!("../../../scripts/jianlai-apps.json")).unwrap_or_default());

pub(super) fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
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

pub(super) fn canonical_browser_exe_stem(s: &str) -> Option<&'static str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let leaf = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let low = leaf.to_ascii_lowercase();
    let stem = low.strip_suffix(".exe").unwrap_or(&low).trim();
    match stem {
        "chrome" | "google chrome" => Some("chrome"),
        "msedge" | "microsoft edge" => Some("msedge"),
        "brave" | "brave browser" => Some("brave"),
        "firefox" | "mozilla firefox" => Some("firefox"),
        "opera" => Some("opera"),
        "vivaldi" => Some("vivaldi"),
        "arc" => Some("arc"),
        "chromium" => Some("chromium"),
        _ => None,
    }
}

/// True if a browser window title or Omnibox/Document URL indicates an internal browser WebUI
/// or extension store page where Chromium blocks `chrome.debugger` / content-script `browser_*` tools
/// (`chrome://extensions`, `edge://extensions`, `chrome://settings`, `about:`, Web Store, etc.).
pub(super) fn is_restricted_browser_page(title_or_url: &str) -> bool {
    let t = title_or_url.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_lowercase();
    for prefix in [
        "chrome://",
        "edge://",
        "brave://",
        "vivaldi://",
        "opera://",
        "arc://",
        "chromium://",
        "about:",
        "view-source:",
        "chrome-extension://",
        "moz-extension://",
        "extension://",
        "devtools://",
    ] {
        if low.starts_with(prefix) || low.contains(prefix) {
            return true;
        }
    }
    if low.contains("chromewebstore.google.com")
        || low.contains("chrome.google.com/webstore")
        || low.contains("microsoftedge.microsoft.com/addons")
    {
        return true;
    }
    // Strip trailing ` - Google Chrome` / ` - Microsoft Edge` / ` - Brave` suffix to check exact/prefix WebUI titles
    // without false-matching arbitrary web pages that merely mention words like "settings" in an article title.
    let page_title = [
        " - google chrome",
        " - microsoft\u{200b} edge",
        " - microsoft edge",
        " - brave",
        " - chromium",
        " - vivaldi",
        " - opera",
        " — mozilla firefox",
        " - mozilla firefox",
    ]
    .iter()
    .find_map(|suf| low.strip_suffix(suf))
    .unwrap_or(low.as_str())
    .trim();

    matches!(
        page_title,
        "扩展程序"
            | "extensions"
            | "设置"
            | "settings"
            | "下载内容"
            | "downloads"
            | "书签"
            | "bookmarks"
            | "历史记录"
            | "history"
            | "密码"
            | "passwords"
            | "新标签页"
            | "new tab"
            | "无标题"
            | "untitled"
    ) || page_title.starts_with("扩展程序 - ")
        || page_title.starts_with("extensions - ")
        || page_title.starts_with("设置 - ")
        || page_title.starts_with("settings - ")
        || page_title.contains("chrome 应用商店")
        || page_title.contains("chrome web store")
        || page_title.contains("microsoft edge 加载项")
        || page_title.contains("microsoft edge add-ons")
}

pub(super) fn is_browser_surface_controllable(exe_stem: &str, title_or_url: &str) -> bool {
    let Some(stem) = canonical_browser_exe_stem(exe_stem) else {
        return false;
    };
    if stem == "firefox" {
        return false;
    }
    crate::browser::ext_ws::is_browser_window_controllable(stem, title_or_url).unwrap_or_else(
        || {
            crate::browser::ext_ws::is_browser_exe_connected(stem)
                && !is_restricted_browser_page(title_or_url)
        },
    )
}

pub(super) fn is_native_browser_file_dialog_title(title: &str) -> bool {
    matches!(
        title.trim().to_lowercase().as_str(),
        "打开" | "另存为" | "文件选择" | "选择文件" | "open" | "save as" | "file upload"
    )
}

pub(super) fn app_rules_for_window_with<F>(
    keys: &[String],
    exe_stem: &str,
    title: &str,
    mut is_surface_controllable: F,
) -> Option<Value>
where
    F: FnMut(&str, &str) -> bool,
{
    let mut observed = keys.join("\n");
    observed.push('\n');
    observed.push_str(title);
    let observed = observed.to_lowercase();
    let browser_stem = canonical_browser_exe_stem(exe_stem)
        .or_else(|| keys.iter().find_map(|k| canonical_browser_exe_stem(k)));
    let pack = APP_PACKS.iter().find(|pack| {
        if pack["requiresBrowserExtension"] == true {
            let Some(stem) = browser_stem else {
                return false;
            };
            if stem == "firefox" || !is_surface_controllable(stem, title) {
                return false;
            }
        } else if browser_stem.is_some() {
            // Browser executables (`chrome`, `msedge`, `brave`, `firefox`, etc.) must not match
            // desktop chat/terminal/IDE/SystemSettings packs just because a web tab's title mentions
            // `"微信"`, `"vscode"`, `"terminal"`, or `"设置"`; only native OS file-chooser dialogs
            // (`"打开"` / `"另存为"`) owned by the browser PID match the file-dialog pack.
            let is_file_dialog_pack = pack["app"]
                .as_str()
                .is_some_and(|a| a.contains("文件对话框"));
            if !is_file_dialog_pack || !is_native_browser_file_dialog_title(title) {
                return false;
            }
        }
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

pub(super) fn app_rules_for_window(keys: &[String], exe_stem: &str, title: &str) -> Option<Value> {
    app_rules_for_window_with(keys, exe_stem, title, is_browser_surface_controllable)
}

#[cfg(test)]
pub(super) fn app_rules_for_keys(keys: &[String], title: &str) -> Option<Value> {
    app_rules_for_window(keys, "", title)
}

#[cfg(test)]
pub(super) fn app_rules(app: &str, title: &str) -> Option<Value> {
    app_rules_for_window(&[app.to_string()], app, title)
}

pub(super) fn format_post_activate_capture_error(capture_err: &str, had_prior_snapshot: bool) -> String {
    if had_prior_snapshot {
        format!(
            "窗口已激活，但激活后截图失败（{capture_err}）；先前快照已失效，请先重新调用 jianlai_view 获取新截图后再操作。"
        )
    } else {
        format!(
            "窗口已激活，但激活后截图失败（{capture_err}）；请重新调用 jianlai_view 获取新截图后再操作。"
        )
    }
}

