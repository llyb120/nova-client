//! Windows 原生主窗口防闪烁与无边框最大化/还原优化。
//!
//! 解决 Tauri 2（tao + wry/WebView2）在 Windows `decorations: false` 下最大化/还原闪白屏的根因：
//! 1. tao 的 `set_maximized` 在 `ShowWindow` 后还会额外调用 `SetWindowLongW` + `SetWindowPos(SWP_FRAMECHANGED)`
//!    + 第二次 `ShowWindow`，导致 DWM 丢弃过渡帧并整窗闪白；改用原生 `WM_SYSCOMMAND(SC_MAXIMIZE/SC_RESTORE)` 绕过。
//! 2. tao 主窗口缺少 `WS_CLIPCHILDREN` 且与 `WRY_WEBVIEW` 容器类均带 `CS_HREDRAW | CS_VREDRAW`，导致每次
//!    缩放/还原都会整窗失效并重擦背景；补齐 `WS_CLIPCHILDREN`、移除重绘类标志并在 `WM_STYLECHANGING` 持续守护。
//! 3. `WRY_WEBVIEW` 容器窗口无背景画刷、不处理 `WM_ERASEBKGND`，且 wry 在 `WM_SIZE` 用 `SWP_ASYNCWINDOWPOS`
//!    异步滞后调整容器尺寸；改在主窗口 `WM_SIZE` 同步预调容器尺寸，并为两层窗口同步主题色 `HBRUSH` 与 `WM_ERASEBKGND`。
//! 4. 无边框窗口保留 `WS_CAPTION`（供 Aero Snap）时，拦截 `WM_NCPAINT` 防止经典白色标题栏闪现，并同步 DWM 深浅色与标题栏色。

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HBRUSH, HDC};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassLongPtrW, GetClassNameW, GetClientRect, GetWindow, GetWindowLongPtrW, IsWindow,
    IsZoomed, SendMessageW, SetClassLongPtrW, SetWindowLongPtrW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, GCLP_HBRBACKGROUND, GCL_STYLE, GWL_STYLE, GW_CHILD, GW_HWNDNEXT, SC_MAXIMIZE,
    SC_RESTORE, SIZE_MINIMIZED, STYLESTRUCT, SWP_NOACTIVATE, SWP_NOREDRAW, SWP_NOZORDER,
    WM_DESTROY, WM_ERASEBKGND, WM_NCPAINT, WM_SIZE, WM_STYLECHANGING, WM_SYSCOMMAND,
    WS_CLIPCHILDREN,
};

const MAIN_SUBCLASS_ID: usize = 0x4E4F_5641; // "NOVA"
const CONTAINER_SUBCLASS_ID: usize = 0x4E4F_5642; // "NOVB"
const DWMWA_CAPTION_COLOR_ATTR: u32 = 35;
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
            // "WRY_WEBVIEW"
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

unsafe fn strip_class_redraw_flags(hwnd: HWND) {
    let style = GetClassLongPtrW(hwnd, GCL_STYLE);
    let cleaned = style & !((CS_HREDRAW | CS_VREDRAW) as usize);
    if cleaned != style {
        SetClassLongPtrW(hwnd, GCL_STYLE, cleaned as isize);
    }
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
        strip_class_redraw_flags(child);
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
    match msg {
        WM_STYLECHANGING if wparam == GWL_STYLE as usize => {
            let styles = lparam as *mut STYLESTRUCT;
            if !styles.is_null() {
                (*styles).styleNew |= WS_CLIPCHILDREN;
            }
        }
        WM_ERASEBKGND => return paint_background(hwnd, wparam as HDC),
        // 主窗口为无边框自定义标题栏（decorations: false），抑制经典非客户区重绘避免白条闪现。
        WM_NCPAINT => return 0,
        WM_SIZE if wparam != SIZE_MINIMIZED as usize => {
            let width = (lparam as u32 & 0xFFFF) as i32;
            let height = ((lparam as u32 >> 16) & 0xFFFF) as i32;
            if width > 0 && height > 0 {
                if let Some(child) = ensure_container_hardened(hwnd) {
                    // 在 wry 的 parent_subclass_proc 调用 SetBounds + SWP_ASYNCWINDOWPOS 之前，
                    // 先同步调整容器窗口尺寸并加 SWP_NOREDRAW，消除多帧滞后与白底露缝。
                    let _ = SetWindowPos(
                        child,
                        std::ptr::null_mut(),
                        0,
                        0,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW,
                    );
                }
            }
        }
        WM_DESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(main_subclass_proc), uid_subclass);
            let child = CONTAINER_SUBCLASSED_HWND.swap(0, Ordering::SeqCst) as HWND;
            if !child.is_null() && IsWindow(child) != 0 {
                SetClassLongPtrW(child, GCLP_HBRBACKGROUND, 0);
            }
            let old = BG_BRUSH.swap(0, Ordering::SeqCst) as HBRUSH;
            if !old.is_null() {
                // 先清掉类画刷引用再释放旧画刷，防止销毁期间悬空指针。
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
    let caption_color = rgb_to_colorref(r, g, b);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR_ATTR,
        &caption_color as *const COLORREF as *const c_void,
        std::mem::size_of::<COLORREF>() as u32,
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
        strip_class_redraw_flags(hwnd);
        let brush = current_brush();
        apply_brush_to_window_class(hwnd, brush);
        let _ = ensure_container_hardened(hwnd);
        let _ = SetWindowSubclass(hwnd, Some(main_subclass_proc), MAIN_SUBCLASS_ID, 0);
        sync_dwm_appearance(hwnd, 0x07, 0x09, 0x0e);
    });
}

/// 同步原生类画刷、子容器画刷与 DWM 标题栏底色，确保与前端当前主题的 `--bg` 保持一致。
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

#[cfg(test)]
mod tests {
    use super::*;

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
