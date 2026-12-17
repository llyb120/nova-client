//! Windows 原生主窗口防闪烁与无边框最小化/最大化/还原优化。
//!
//! 解决 Tauri 2（tao + wry/WebView2）在 Windows `decorations: false` 下的闪白与残影问题：
//! 1. tao 的 `set_maximized` / `set_minimized` 在 `ShowWindow` 后还会额外调用 `SetWindowLongW` +
//!    `SetWindowPos(SWP_FRAMECHANGED)` + 第二次 `ShowWindow`，导致 DWM 闪白/重刷；
//!    改用原生 `WM_SYSCOMMAND(SC_MINIMIZE / SC_MAXIMIZE / SC_RESTORE)` 直接执行。
//! 2. 为主窗口补齐并守护 `WS_CLIPCHILDREN`，使父窗口 `WM_ERASEBKGND` 不会覆盖 WebView2 子窗口区域。
//! 3. 同步主窗口与 `WRY_WEBVIEW` 容器的主题色 `HBRUSH`（`GCLP_HBRBACKGROUND` + `WM_ERASEBKGND`）与
//!    DWM 深浅色模式，并在 `WM_SIZE` 同步调整 `WRY_WEBVIEW` 尺寸（不使用 `SWP_NOREDRAW` / `WM_NCPAINT`
//!    吞消息，避免最小化还原或最大化时露出未重绘的脏表面背景）。

mod drag;

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HBRUSH, HDC};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetClientRect, GetWindow, GetWindowLongPtrW, IsWindow, IsZoomed, PostMessageW,
    SendMessageW, SetClassLongPtrW, SetWindowLongPtrW, SetWindowPos, GCLP_HBRBACKGROUND, GWL_STYLE,
    GW_CHILD, GW_HWNDNEXT, SC_KEYMENU, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SIZE_MINIMIZED,
    STYLESTRUCT, SWP_NOACTIVATE, SWP_NOZORDER, WINDOWPOS, WM_CANCELMODE, WM_DESTROY,
    WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_MOVING, WM_SIZE, WM_STYLECHANGING,
    WM_SYSCOMMAND, WM_WINDOWPOSCHANGED, WS_CLIPCHILDREN,
};

const MAIN_SUBCLASS_ID: usize = 0x4E4F_5641; // "NOVA"
const CONTAINER_SUBCLASS_ID: usize = 0x4E4F_5642; // "NOVB"
/// 启动初始底色（与 `tauri.conf.json` 的 `#07090e` 一致，COLORREF 为 0x00BBGGRR）。
const INITIAL_BG_COLORREF: u32 = rgb_to_colorref(0x07, 0x09, 0x0e);

static BG_COLORREF: AtomicU32 = AtomicU32::new(INITIAL_BG_COLORREF);
/// 仅在 Win32 主 UI 线程读写；保存当前绑定到主窗口与 `WRY_WEBVIEW` 类背景的实色画刷。
static BG_BRUSH: AtomicIsize = AtomicIsize::new(0);
static CONTAINER_SUBCLASSED_HWND: AtomicIsize = AtomicIsize::new(0);

#[inline]
const fn rgb_to_colorref(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[inline]
const fn is_dark_rgb(r: u8, g: u8, b: u8) -> bool {
    // ITU-R BT.601 感知亮度（0..255）
    ((r as u32) * 299 + (g as u32) * 587 + (b as u32) * 114) < 128_000
}

unsafe fn find_wry_container_child(parent: HWND) -> Option<HWND> {
    let mut child = GetWindow(parent, GW_CHILD);
    let mut buf = [0u16; 32];
    while !child.is_null() {
        let len = GetClassNameW(child, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let name = &buf[..len as usize];
            const TARGET: &[u16] = &[
                b'W' as u16,
                b'R' as u16,
                b'Y' as u16,
                b'_' as u16,
                b'W' as u16,
                b'E' as u16,
                b'B' as u16,
                b'V' as u16,
                b'I' as u16,
                b'E' as u16,
                b'W' as u16,
            ];
            if name == TARGET {
                return Some(child);
            }
        }
        child = GetWindow(child, GW_HWNDNEXT);
    }
    None
}

unsafe fn ensure_brush_for_color(color: COLORREF) -> HBRUSH {
    let prev_color = BG_COLORREF.swap(color, Ordering::SeqCst);
    let existing = BG_BRUSH.load(Ordering::SeqCst) as HBRUSH;
    if !existing.is_null() && prev_color == color {
        return existing;
    }
    let next = CreateSolidBrush(color);
    if next.is_null() {
        return existing;
    }
    BG_BRUSH.store(next as isize, Ordering::SeqCst);
    next
}

unsafe fn current_brush() -> HBRUSH {
    let existing = BG_BRUSH.load(Ordering::SeqCst) as HBRUSH;
    if !existing.is_null() {
        return existing;
    }
    ensure_brush_for_color(BG_COLORREF.load(Ordering::SeqCst))
}

unsafe fn apply_brush_to_window_class(hwnd: HWND, brush: HBRUSH) {
    if !hwnd.is_null() && !brush.is_null() {
        SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
    }
}

unsafe fn ensure_container_hardened(parent: HWND) -> Option<HWND> {
    let child = find_wry_container_child(parent)?;
    let child_key = child as isize;
    if CONTAINER_SUBCLASSED_HWND.load(Ordering::SeqCst) != child_key {
        let style = GetWindowLongPtrW(child, GWL_STYLE);
        if (style & WS_CLIPCHILDREN as isize) == 0 {
            SetWindowLongPtrW(child, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
        }
        apply_brush_to_window_class(child, current_brush());
        let _ = SetWindowSubclass(child, Some(container_subclass_proc), CONTAINER_SUBCLASS_ID, 0);
        CONTAINER_SUBCLASSED_HWND.store(child_key, Ordering::SeqCst);
    }
    Some(child)
}

unsafe fn paint_background(hwnd: HWND, hdc: HDC) -> LRESULT {
    let brush = current_brush();
    if !brush.is_null() {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetClientRect(hwnd, &mut rc) != 0 {
            FillRect(hdc, &rc, brush);
        }
    }
    1
}

unsafe extern "system" fn container_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _ref_data: usize,
) -> LRESULT {
    match msg {
        WM_SYSCOMMAND if (wparam & 0xFFF0) == SC_KEYMENU as usize && lparam == 0 => {
            // 无边框窗口没有 Win32 菜单栏；拦截裸 Alt 弹起触发的 SC_KEYMENU（保留 Alt+Space 等 lparam != 0 的系统菜单），
            // 避免窗口进入隐形菜单焦点状态吞掉后续按键或打断双击 Alt+Alt。
            return 0;
        }
        WM_ERASEBKGND => return paint_background(hwnd, wparam as HDC),
        WM_DESTROY => {
            if CONTAINER_SUBCLASSED_HWND.load(Ordering::SeqCst) == hwnd as isize {
                CONTAINER_SUBCLASSED_HWND.store(0, Ordering::SeqCst);
            }
            let _ = RemoveWindowSubclass(hwnd, Some(container_subclass_proc), uid_subclass);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn main_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _ref_data: usize,
) -> LRESULT {
    // 仅 main 安装此子类。窗口消息在所属线程串行处理，调用系统过程时允许重入。
    thread_local! {
        static DRAG: drag::Drag = const { drag::Drag::new() };
    }
    match msg {
        WM_ENTERSIZEMOVE => DRAG.with(drag::Drag::enter),
        WM_MOVING => DRAG.with(drag::Drag::moving),
        WM_WINDOWPOSCHANGED if lparam != 0 => {
            // 此时系统已移动 HWND。让 tao 只分发最终的 Moved，避免每个中间点
            // 都在拖动循环里触发 Tauri 事件分发和窗口布局保存调度。
            if DRAG.with(|drag| drag.defer(&*(lparam as *const WINDOWPOS))) {
                return 0;
            }
        }
        WM_EXITSIZEMOVE | WM_CANCELMODE => {
            if let Some(mut last) = DRAG.with(drag::Drag::finish) {
                // 只补通知，不调用 SetWindowPos。同步发送保证栈上副本在处理期间有效。
                SendMessageW(
                    hwnd,
                    WM_WINDOWPOSCHANGED,
                    0,
                    (&mut last as *mut WINDOWPOS) as LPARAM,
                );
            }
        }
        WM_STYLECHANGING if wparam == GWL_STYLE as usize => {
            let styles = lparam as *mut STYLESTRUCT;
            if !styles.is_null() {
                (*styles).styleNew |= WS_CLIPCHILDREN;
            }
        }
        WM_SYSCOMMAND if (wparam & 0xFFF0) == SC_KEYMENU as usize && lparam == 0 => {
            // 无边框窗口没有 Win32 菜单栏；拦截裸 Alt 弹起触发的 SC_KEYMENU（保留 Alt+Space 等 lparam != 0 的系统菜单），
            // 避免窗口进入隐形菜单焦点状态吞掉后续按键或打断双击 Alt+Alt。
            return 0;
        }
        WM_ERASEBKGND => return paint_background(hwnd, wparam as HDC),
        WM_SIZE if wparam != SIZE_MINIMIZED as usize => {
            let width = (lparam as u32 & 0xFFFF) as i32;
            let height = ((lparam as u32 >> 16) & 0xFFFF) as i32;
            if width > 0 && height > 0 {
                if let Some(child) = ensure_container_hardened(hwnd) {
                    // 在 wry 调用 SetBounds + SWP_ASYNCWINDOWPOS 之前同步对齐容器尺寸，
                    // 允许正常重绘（不加 SWP_NOREDRAW）以避免最小化还原时出现脏表面残影。
                    let _ = SetWindowPos(
                        child,
                        std::ptr::null_mut(),
                        0,
                        0,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
        }
        WM_DESTROY => {
            DRAG.with(drag::Drag::finish);
            let _ = RemoveWindowSubclass(hwnd, Some(main_subclass_proc), uid_subclass);
            let child = CONTAINER_SUBCLASSED_HWND.swap(0, Ordering::SeqCst) as HWND;
            if !child.is_null() && IsWindow(child) != 0 {
                SetClassLongPtrW(child, GCLP_HBRBACKGROUND, 0);
            }
            let old = BG_BRUSH.swap(0, Ordering::SeqCst) as HBRUSH;
            if !old.is_null() {
                SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, 0);
                let _ = DeleteObject(old as _);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe fn sync_dwm_appearance(hwnd: HWND, r: u8, g: u8, b: u8) {
    let dark: i32 = if is_dark_rgb(r, g, b) { 1 } else { 0 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
        &dark as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    );
}

/// 在应用启动阶段加固主窗口与 WebView2 容器的原生绘制策略（仅在主 UI 线程调用）。
pub fn install(window: &tauri::WebviewWindow) {
    let Ok(raw_hwnd) = window.hwnd() else {
        return;
    };
    let hwnd_val = raw_hwnd.0 as isize;
    let _ = window.run_on_main_thread(move || unsafe {
        let hwnd = hwnd_val as HWND;
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if (style & WS_CLIPCHILDREN as isize) == 0 {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
        }
        let brush = current_brush();
        apply_brush_to_window_class(hwnd, brush);
        let _ = ensure_container_hardened(hwnd);
        let _ = SetWindowSubclass(hwnd, Some(main_subclass_proc), MAIN_SUBCLASS_ID, 0);
        sync_dwm_appearance(hwnd, 0x07, 0x09, 0x0e);
    });
}

/// 同步原生类画刷、子容器画刷与 DWM 深浅色模式，确保与前端当前主题的 `--bg` 保持一致。
pub fn update_background_color(window: &tauri::WebviewWindow, r: u8, g: u8, b: u8) {
    let Ok(raw_hwnd) = window.hwnd() else {
        return;
    };
    let hwnd_val = raw_hwnd.0 as isize;
    let color = rgb_to_colorref(r, g, b);
    let _ = window.run_on_main_thread(move || unsafe {
        let hwnd = hwnd_val as HWND;
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return;
        }
        let prev_brush = BG_BRUSH.load(Ordering::SeqCst) as HBRUSH;
        let next_brush = ensure_brush_for_color(color);
        apply_brush_to_window_class(hwnd, next_brush);
        if let Some(child) = ensure_container_hardened(hwnd) {
            apply_brush_to_window_class(child, next_brush);
        }
        if !prev_brush.is_null() && prev_brush != next_brush {
            let _ = DeleteObject(prev_brush as _);
        }
        sync_dwm_appearance(hwnd, r, g, b);
    });
}

/// 原生切换最大化/还原：直接发 `WM_SYSCOMMAND(SC_MAXIMIZE/SC_RESTORE)`，
/// 绕过 tao `apply_diff` 的 `SetWindowLongW + SWP_FRAMECHANGED + 二次 ShowWindow` 闪烁链路。
pub async fn toggle_maximize(window: tauri::WebviewWindow) -> Result<bool, String> {
    let hwnd_val = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    window
        .run_on_main_thread(move || unsafe {
            let hwnd = hwnd_val as HWND;
            if hwnd.is_null() || IsWindow(hwnd) == 0 {
                let _ = tx.send(false);
                return;
            }
            let cmd = if IsZoomed(hwnd) != 0 {
                SC_RESTORE
            } else {
                SC_MAXIMIZE
            };
            let _ = SendMessageW(hwnd, WM_SYSCOMMAND, cmd as WPARAM, 0);
            let _ = tx.send(IsZoomed(hwnd) != 0);
        })
        .map_err(|e| e.to_string())?;
    rx.await.map_err(|e| e.to_string())
}

/// 原生最小化：直接投递 `WM_SYSCOMMAND(SC_MINIMIZE)`，绕过 tao `apply_diff` 的重刷与二次 `ShowWindow`。
pub fn minimize(window: &tauri::WebviewWindow) -> Result<(), String> {
    let hwnd_val = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    window
        .run_on_main_thread(move || unsafe {
            let hwnd = hwnd_val as HWND;
            if !hwnd.is_null() && IsWindow(hwnd) != 0 {
                let _ = PostMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as WPARAM, 0);
            }
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_window_moves_immediately_and_notifies_once_on_exit_or_cancel() {
        use std::cell::Cell;
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowRect, SWP_NOSIZE, WM_MOVE, WS_POPUP,
        };

        thread_local! {
            static MOVES: Cell<u32> = const { Cell::new(0) };
        }
        unsafe extern "system" fn count_moves(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
            _: usize,
            _: usize,
        ) -> LRESULT {
            if msg == WM_MOVE {
                MOVES.set(MOVES.get() + 1);
            }
            DefSubclassProc(hwnd, msg, wp, lp)
        }

        // 隐藏的真实 HWND。用 SetWindowPos 产生系统通知，不碰用户的光标或前台窗口。
        let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                160,
                120,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            assert_ne!(SetWindowSubclass(hwnd, Some(count_moves), 1, 0), 0);
            assert_ne!(
                SetWindowSubclass(hwnd, Some(main_subclass_proc), MAIN_SUBCLASS_ID, 0),
                0
            );
            let flags = SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER;
            for end in [WM_EXITSIZEMOVE, WM_CANCELMODE] {
                MOVES.set(0);
                SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0);
                for x in 1..=100 {
                    let mut rect = RECT {
                        left: x,
                        top: 20,
                        right: x + 160,
                        bottom: 140,
                    };
                    SendMessageW(hwnd, WM_MOVING, 0, (&mut rect as *mut RECT) as LPARAM);
                    assert_ne!(SetWindowPos(hwnd, null_mut(), x, 20, 0, 0, flags), 0);
                    assert_ne!(GetWindowRect(hwnd, &mut rect), 0);
                    assert_eq!(rect.left, x);
                }
                assert_eq!(MOVES.get(), 0);
                SendMessageW(hwnd, end, 0, 0);
                assert_eq!(MOVES.get(), 1);
                assert_ne!(SetWindowPos(hwnd, null_mut(), 200, 20, 0, 0, flags), 0);
                assert_eq!(MOVES.get(), 2);
            }
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn rgb_to_colorref_packs_bgr_order() {
        assert_eq!(rgb_to_colorref(0x12, 0x34, 0x56), 0x0056_3412);
        assert_eq!(INITIAL_BG_COLORREF, 0x000e_0907);
    }

    #[test]
    fn luminance_classifies_dark_and_light_themes() {
        assert!(is_dark_rgb(0x12, 0x15, 0x1b));
        assert!(is_dark_rgb(0x08, 0x10, 0x1d));
        assert!(!is_dark_rgb(0xf4, 0xf5, 0xfa));
        assert!(!is_dark_rgb(0xf6, 0xf8, 0xfc));
    }
}
