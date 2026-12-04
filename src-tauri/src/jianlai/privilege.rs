//! Windows privilege (UAC/UIPI), interactive session (lockscreen/Secure Desktop/RDP),
//! direct Win32 HWND queries (avoiding `Window::all()`), and zero-cost `WindowFromPoint` checks.
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    },
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
        TokenElevation, TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    },
    System::{
        RemoteDesktop::{
            WTSActive, WTSConnectState, WTSFreeMemory, WTSQuerySessionInformationW,
            WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
        },
        StationsAndDesktops::{CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::{
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            GetAncestor, GetClassNameW, GetWindow, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow,
            IsWindowVisible, WindowFromPoint, GA_ROOT, GW_OWNER,
        },
    },
};

const DESKTOP_READOBJECTS: u32 = 0x0001;
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
const SECURITY_MANDATORY_HIGH_RID: u32 = 0x3000;

/// Direct Win32 metadata for a single HWND without enumerating all desktop windows.
#[derive(Clone, Debug)]
pub(super) struct WinInfo {
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub class: String,
    pub rect: (i32, i32, u32, u32),
    pub minimized: bool,
}

fn process_integrity_rid(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &mut needed);
        let result = if needed > 0 {
            let mut buf = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TokenIntegrityLevel,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) != 0
            {
                let label = &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>());
                let sid = label.Label.Sid;
                if !sid.is_null() {
                    let count = *GetSidSubAuthorityCount(sid);
                    if count > 0 {
                        Some(*GetSidSubAuthority(sid, (count - 1) as u32))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        CloseHandle(token);
        result
    }
}

fn process_is_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        );
        CloseHandle(token);
        (ok != 0).then_some(elev.TokenIsElevated != 0)
    }
}

fn self_integrity_rid() -> u32 {
    unsafe { process_integrity_rid(GetCurrentProcess()).unwrap_or(SECURITY_MANDATORY_MEDIUM_RID) }
}

fn self_is_elevated() -> bool {
    unsafe { process_is_elevated(GetCurrentProcess()).unwrap_or(false) }
}

/// Checks if the current interactive Windows session is usable (not locked, not on UAC Secure Desktop,
/// and not a disconnected RDP session).
pub(super) fn check_session_ready() -> Result<(), String> {
    unsafe {
        // 1. Check RDP / WTS connect state first.
        let mut buf: *mut u16 = null_mut();
        let mut bytes: u32 = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut buf,
            &mut bytes,
        ) != 0
            && !buf.is_null()
        {
            let state = *(buf as *const i32);
            WTSFreeMemory(buf.cast());
            if state != WTSActive {
                return Err(format!(
                    "当前 Windows 会话未处于活动交互态（可能已锁屏或 RDP 已断开，state={state}），无法执行桌面自动化；请先解锁或恢复远程桌面连接"
                ));
            }
        }

        // 2. Check active input desktop: fails on UAC Secure Desktop / Winlogon lockscreen,
        // or returns a non-"Default" desktop name (e.g. "Winlogon", "Screen-saver").
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            return Err(
                "当前桌面不可交互（可能已锁屏或正显示 UAC 管理员授权安全桌面），系统禁止自动化注入输入；请先由用户手动解锁或处理 UAC 弹窗"
                    .into(),
            );
        }
        let mut name_buf = [0u16; 128];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desk.cast(),
            UOI_NAME,
            name_buf.as_mut_ptr().cast(),
            (name_buf.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desk);
        if ok != 0 {
            let len = name_buf.iter().position(|&c| c == 0).unwrap_or(name_buf.len());
            let name = String::from_utf16_lossy(&name_buf[..len]);
            if !name.eq_ignore_ascii_case("Default") {
                return Err(format!(
                    "当前处于非默认桌面「{name}」（锁屏/屏保/UAC安全桌面），无法操作桌面；请先由用户解锁并返回普通桌面"
                ));
            }
        }
    }
    Ok(())
}

/// Pure comparison logic for unit-testing UIPI elevation detection.
pub(super) fn check_integrity_order(
    self_rid: u32,
    self_elev: bool,
    target_rid: Option<u32>,
    target_elev: Option<bool>,
    access_denied: bool,
) -> Result<(), String> {
    if let Some(trid) = target_rid {
        if trid > self_rid {
            return Err(
                "目标窗口运行在更高权限（管理员/提权进程），受 Windows UIPI 隔离限制无法注入键鼠或激活；请以管理员身份运行 Nova，或由用户手动操作该窗口"
                    .into(),
            );
        }
    }
    if target_elev == Some(true) && !self_elev && target_rid.unwrap_or(SECURITY_MANDATORY_HIGH_RID) >= SECURITY_MANDATORY_HIGH_RID {
        return Err(
            "目标窗口以管理员权限运行，受 Windows UIPI 限制当前 Nova 无法向其输入；请以管理员身份运行 Nova，或改由用户手动操作"
                .into(),
        );
    }
    if access_denied && !self_elev && self_rid < SECURITY_MANDATORY_HIGH_RID {
        return Err(
            "目标窗口属于受保护或管理员提权进程（OpenProcess/OpenProcessToken 被拒绝），受 Windows UIPI 限制无法注入输入；请以管理员身份运行 Nova，或由用户手动操作"
                .into(),
        );
    }
    Ok(())
}

/// Checks if Nova can legally send input to `target_hwnd` (checks session readiness + UIPI elevation).
pub(super) fn check_window_writable(target_hwnd: u32) -> Result<(), String> {
    check_session_ready()?;
    let hwnd = target_hwnd as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return Ok(());
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 || pid == std::process::id() {
        return Ok(());
    }
    check_pid_writable(pid)
}

/// Checks if Nova can send input to `pid` without hitting Windows UIPI silent drop.
pub(super) fn check_pid_writable(pid: u32) -> Result<(), String> {
    if pid == 0 || pid == std::process::id() {
        return Ok(());
    }
    let self_rid = self_integrity_rid();
    let self_elev = self_is_elevated();
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            let err = GetLastError();
            return check_integrity_order(
                self_rid,
                self_elev,
                None,
                None,
                err == ERROR_ACCESS_DENIED,
            );
        }
        let target_rid = process_integrity_rid(proc);
        let target_elev = process_is_elevated(proc);
        let denied = target_rid.is_none() && target_elev.is_none() && GetLastError() == ERROR_ACCESS_DENIED;
        CloseHandle(proc);
        check_integrity_order(self_rid, self_elev, target_rid, target_elev, denied)
    }
}

/// Checks if `hwnd` is cloaked by DWM (e.g., on another Virtual Desktop or suspended UWP app).
pub(super) fn is_window_cloaked(hwnd: u32) -> bool {
    let h = hwnd as usize as HWND;
    if h.is_null() {
        return false;
    }
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4) == 0
            && cloaked != 0
    }
}

/// Checks if `hwnd` is currently hung (unresponsive to messages).
pub(super) fn is_window_hung(hwnd: u32) -> bool {
    let h = hwnd as usize as HWND;
    !h.is_null() && unsafe { IsHungAppWindow(h) != 0 }
}

/// Returns whether `fg_hwnd` belongs to the same owning app/modal chain as `target_hwnd`.
/// Used so `activate(windowId)` accepts a same-PID owned modal dialog popped over `target_hwnd`.
pub(super) fn is_same_window_or_owned_modal(target_hwnd: u32, target_pid: u32, fg_hwnd: u32, fg_pid: u32) -> bool {
    if fg_hwnd == target_hwnd && fg_pid == target_pid {
        return true;
    }
    if fg_pid != target_pid || fg_hwnd == 0 || target_hwnd == 0 {
        return false;
    }
    unsafe {
        let fg = fg_hwnd as usize as HWND;
        let target = target_hwnd as usize as HWND;
        // Walk GW_OWNER chain (up to 8 levels) to see if `fg` is owned by `target`.
        let mut cur = fg;
        for _ in 0..8 {
            let owner = GetWindow(cur, GW_OWNER);
            if owner.is_null() {
                break;
            }
            if owner == target {
                return true;
            }
            cur = owner;
        }
        // Or `target` itself is disabled (modal dialog active in same process).
        IsWindowEnabled(target) == 0
    }
}

/// Reads process image stem (app name) directly via `QueryFullProcessImageNameW`.
pub(super) fn process_app_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(proc);
        if ok == 0 || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file_name = std::path::Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&path);
        // Strip `.exe` to match xcap's `app_name()` conventions while staying recognizable.
        let stem = file_name
            .strip_suffix(".exe")
            .or_else(|| file_name.strip_suffix(".EXE"))
            .unwrap_or(file_name);
        (!stem.is_empty()).then(|| stem.to_string())
    }
}

/// Direct Win32 HWND lookup without enumerating all windows via `Window::all()`.
pub(super) fn window_info(hwnd_u32: u32) -> Option<WinInfo> {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    unsafe {
        let mut pid = 0u32;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == 0 {
            return None;
        }
        let title_len = GetWindowTextLengthW(hwnd);
        let title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len as usize) + 1];
            let read = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if read > 0 {
                String::from_utf16_lossy(&buf[..read as usize])
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let mut class_buf = [0u16; 128];
        let clen = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
        let class = if clen > 0 {
            String::from_utf16_lossy(&class_buf[..clen as usize])
        } else {
            String::new()
        };
        let mut rect = RECT::default();
        let has_rect = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        ) == 0
            || GetWindowRect(hwnd, &mut rect) != 0;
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
        let app = process_app_name(pid).unwrap_or_else(|| class.clone());
        let minimized = IsIconic(hwnd) != 0;
        Some(WinInfo {
            pid,
            app,
            title,
            class,
            rect: bounds,
            minimized,
        })
    }
}

/// Returns the monitor bounds `(x, y, width, height)` hosting `hwnd` directly via Win32 `MonitorFromWindow`.
pub(super) fn window_monitor_rect(hwnd_u32: u32) -> Option<(i32, i32, u32, u32)> {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return None;
        }
        let r = info.rcMonitor;
        Some((
            r.left,
            r.top,
            r.right.saturating_sub(r.left).max(0) as u32,
            r.bottom.saturating_sub(r.top).max(0) as u32,
        ))
    }
}

/// Zero-capture Win32 `WindowFromPoint` top-level window identity `(root_hwnd, pid)`.
pub(super) fn top_window_at_point(x: i32, y: i32) -> Option<(u32, u32)> {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_null() {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let target = if root.is_null() { hwnd } else { root };
        if IsWindowVisible(target) == 0 {
            return None;
        }
        let mut pid = 0u32;
        if GetWindowThreadProcessId(target, &mut pid) == 0 || pid == 0 {
            return None;
        }
        Some((target as usize as u32, pid))
    }
}

/// Checks if the window at `(x, y)` is writable (not elevated above Nova) and returns its root `(hwnd, pid)`.
/// Also checks whether an unexpected Nova-owned window sits directly under the click point.
pub(super) fn check_point_target(x: i32, y: i32, expected_pid: Option<u32>) -> Result<(), String> {
    check_session_ready()?;
    let Some((hwnd, pid)) = top_window_at_point(x, y) else {
        return Ok(());
    };
    check_pid_writable(pid)?;
    // If the caller bound a specific control ID from a known target PID, detect if an unrelated
    // foreign popup/toast suddenly appeared right over that control between capture and click.
    if let Some(exp_pid) = expected_pid {
        if exp_pid != 0 && pid != exp_pid && pid != std::process::id() {
            // Allow system popup menus (`#32768`, `ComboLBox`) and Shell menus owned by explorer.
            let class = window_info(hwnd).map(|w| w.class).unwrap_or_default();
            let is_sys_popup = class == "#32768" || class == "ComboLBox";
            if !is_sys_popup {
                let info = window_info(hwnd);
                let label = info
                    .map(|w| {
                        if w.title.is_empty() { w.app } else { format!("{}（{}）", w.app, w.title) }
                    })
                    .unwrap_or_else(|| format!("PID {pid}"));
                return Err(format!(
                    "落点 ({x},{y}) 当前已被其它窗口「{label}」遮挡，未按下鼠标；请根据最新截图确认目标后再操作"
                ));
            }
        }
    }
    Ok(())
}

/// Detects whether `hwnd` belongs to a console/terminal window that expects `Ctrl+Shift+V` or
/// direct Unicode input instead of `Ctrl+V`.
pub(super) fn is_terminal_window(hwnd_u32: u32) -> bool {
    let Some(info) = window_info(hwnd_u32) else {
        return false;
    };
    let cls = info.class.to_ascii_lowercase();
    let app = info.app.to_ascii_lowercase();
    cls == "cascadia_hosting_window_class"
        || cls == "consolewindowclass"
        || cls == "mintty"
        || app == "windowsterminal"
        || app == "cmd"
        || app == "powershell"
        || app == "pwsh"
        || app == "conhost"
        || app == "mintty"
        || app == "alacritty"
        || app == "wezterm-gui"
        || app == "kitty"
        || app == "hyper"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_order_blocks_higher_privilege_targets_and_allows_equal_or_lower() {
        // Medium -> Medium: OK
        assert!(check_integrity_order(0x2000, false, Some(0x2000), Some(false), false).is_ok());
        // High -> Medium: OK
        assert!(check_integrity_order(0x3000, true, Some(0x2000), Some(false), false).is_ok());
        // High -> High: OK
        assert!(check_integrity_order(0x3000, true, Some(0x3000), Some(true), false).is_ok());
        // Medium -> High: blocked with UIPI guidance
        let err = check_integrity_order(0x2000, false, Some(0x3000), Some(true), false).unwrap_err();
        assert!(err.contains("UIPI") && err.contains("管理员"), "{err}");
        // Medium -> System: blocked
        assert!(check_integrity_order(0x2000, false, Some(0x4000), Some(true), false).is_err());
        // Medium -> ACCESS_DENIED: blocked
        let denied = check_integrity_order(0x2000, false, None, None, true).unwrap_err();
        assert!(denied.contains("UIPI"), "{denied}");
        // High -> ACCESS_DENIED (e.g. PPL): allowed to proceed or handle normally without false non-admin message
        assert!(check_integrity_order(0x3000, true, None, None, true).is_ok());
    }
}
