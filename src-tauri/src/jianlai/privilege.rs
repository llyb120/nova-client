//! Windows privilege (UAC/UIPI), interactive session (lockscreen/Secure Desktop/RDP),
//! direct Win32 HWND queries (PE FileDescription + exe_stem, UWP CoreWindow resolution),
//! zero-cost `WindowFromPoint` checks, Chinese IME English guard, and Electron AX wake-up.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ptr::null_mut,
    sync::{LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    },
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
        TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    },
    Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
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
        Input::{
            Ime::{ImmGetDefaultIMEWnd, IMC_SETCONVERSIONMODE},
            KeyboardAndMouse::IsWindowEnabled,
        },
        WindowsAndMessaging::{
            FindWindowExW, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow,
            GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
            IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, SendMessageTimeoutW,
            WindowFromPoint, GA_ROOT, GW_OWNER, OBJID_CLIENT, SMTO_ABORTIFHUNG, WM_GETOBJECT,
            WM_IME_CONTROL,
        },
    },
};

const DESKTOP_READOBJECTS: u32 = 0x0001;
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
const SECURITY_MANDATORY_HIGH_RID: u32 = 0x3000;
const SESSION_READY_TTL: Duration = Duration::from_millis(250);
const ELECTRON_WAKE_TTL: Duration = Duration::from_secs(10);
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IME_CMODE_NATIVE: usize = 0x0001;

/// Direct Win32 metadata for a single HWND without enumerating all desktop windows.
#[derive(Clone, Debug)]
pub(super) struct WinInfo {
    pub pid: u32,
    /// PE `FileDescription` / `ProductName` (matches `xcap::Window::app_name()`), falling back to `exe_stem`.
    pub app: String,
    /// Executable filename stem without `.exe` (e.g. `WXWork`, `EXCEL`, `cmd`).
    pub exe_stem: String,
    pub title: String,
    pub class: String,
    pub rect: (i32, i32, u32, u32),
    pub minimized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalPasteKind {
    None,
    /// Classic Windows console (`ConsoleWindowClass` / `cmd.exe` / `conhost.exe`): try `Ctrl+V` first!
    ClassicConsole,
    /// Modern terminals (`Windows Terminal`, `mintty`, `alacritty`, etc.): try `Ctrl+Shift+V` first, then `Ctrl+V`.
    ModernTerminal,
}

fn process_integrity_rid(process: HANDLE) -> (Option<u32>, bool) {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return (None, GetLastError() == ERROR_ACCESS_DENIED);
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &mut needed);
        let mut denied = false;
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
                denied = GetLastError() == ERROR_ACCESS_DENIED;
                None
            }
        } else {
            denied = GetLastError() == ERROR_ACCESS_DENIED;
            None
        };
        CloseHandle(token);
        (result, denied)
    }
}

fn process_is_elevated(process: HANDLE) -> (Option<bool>, bool) {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return (None, GetLastError() == ERROR_ACCESS_DENIED);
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
        // Capture GetLastError() BEFORE CloseHandle() can clobber the thread's last-error slot.
        let denied = ok == 0 && GetLastError() == ERROR_ACCESS_DENIED;
        CloseHandle(token);
        ((ok != 0).then_some(elev.TokenIsElevated != 0), denied)
    }
}

fn self_integrity_rid() -> u32 {
    static SELF_RID: OnceLock<u32> = OnceLock::new();
    *SELF_RID.get_or_init(|| unsafe {
        process_integrity_rid(GetCurrentProcess())
            .0
            .unwrap_or(SECURITY_MANDATORY_MEDIUM_RID)
    })
}

fn self_is_elevated() -> bool {
    static SELF_ELEV: OnceLock<bool> = OnceLock::new();
    *SELF_ELEV.get_or_init(|| unsafe {
        process_is_elevated(GetCurrentProcess()).0.unwrap_or(false)
    })
}

static SESSION_READY_OK_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Checks if the current interactive Windows session is usable (not locked, not on UAC Secure Desktop,
/// and not a disconnected RDP session). Positive checks are cached for 250ms to cut per-action overhead;
/// errors are never cached so unlocking recovers immediately.
pub(super) fn check_session_ready() -> Result<(), String> {
    {
        let guard = SESSION_READY_OK_AT.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_some_and(|t| t.elapsed() < SESSION_READY_TTL) {
            return Ok(());
        }
    }
    let res = check_session_ready_uncached();
    if res.is_ok() {
        let mut guard = SESSION_READY_OK_AT.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(Instant::now());
    } else {
        let mut guard = SESSION_READY_OK_AT.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
    res
}

fn check_session_ready_uncached() -> Result<(), String> {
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

/// Pure comparison logic for unit-testing UIPI elevation & PPL/SYSTEM detection.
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
    if target_elev == Some(true)
        && !self_elev
        && target_rid.unwrap_or(SECURITY_MANDATORY_HIGH_RID) >= SECURITY_MANDATORY_HIGH_RID
    {
        return Err(
            "目标窗口以管理员权限运行，受 Windows UIPI 限制当前 Nova 无法向其输入；请以管理员身份运行 Nova，或改由用户手动操作"
                .into(),
        );
    }
    if access_denied {
        if self_elev || self_rid >= SECURITY_MANDATORY_HIGH_RID {
            return Err(
                "目标窗口属于系统受保护进程（PPL/SYSTEM），即使以管理员运行 Nova 也受系统保护限制无法访问其令牌或注入输入；请改由用户手动操作"
                    .into(),
            );
        }
        return Err(
            "目标窗口属于受保护或管理员提权进程（OpenProcess/OpenProcessToken 被拒绝），受 Windows UIPI 限制无法注入输入；请以管理员身份运行 Nova，或由用户手动操作"
                .into(),
        );
    }
    Ok(())
}

/// Resolves real UWP app PID hosted inside `ApplicationFrameWindow` via child `Windows.UI.Core.CoreWindow`.
fn resolve_uwp_child_pid(hwnd: HWND, host_pid: u32, class: &str) -> u32 {
    if class != "ApplicationFrameWindow" {
        return host_pid;
    }
    let core_cls: Vec<u16> = "Windows.UI.Core.CoreWindow\0".encode_utf16().collect();
    unsafe {
        let mut child = FindWindowExW(hwnd, null_mut(), core_cls.as_ptr(), null_mut());
        for _ in 0..8 {
            if child.is_null() {
                break;
            }
            let mut cpid = 0u32;
            GetWindowThreadProcessId(child, &mut cpid);
            if cpid != 0 && cpid != host_pid {
                return cpid;
            }
            child = FindWindowExW(hwnd, child, core_cls.as_ptr(), null_mut());
        }
    }
    host_pid
}

fn read_window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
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
    let class = read_window_class(hwnd);
    let effective_pid = resolve_uwp_child_pid(hwnd, pid, &class);
    check_pid_writable(effective_pid)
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
        let (target_rid, rid_denied) = process_integrity_rid(proc);
        let (target_elev, elev_denied) = process_is_elevated(proc);
        CloseHandle(proc);
        let denied = target_rid.is_none() && target_elev.is_none() && (rid_denied || elev_denied);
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
pub(super) fn is_same_window_or_owned_modal(
    target_hwnd: u32,
    target_pid: u32,
    fg_hwnd: u32,
    fg_pid: u32,
) -> bool {
    if fg_hwnd == target_hwnd && fg_pid == target_pid {
        return true;
    }
    if fg_pid != target_pid || fg_hwnd == 0 || target_hwnd == 0 {
        return false;
    }
    unsafe {
        let fg = fg_hwnd as usize as HWND;
        let target = target_hwnd as usize as HWND;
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
        IsWindowEnabled(target) == 0
    }
}

/// Reads PE version string (`FileDescription` -> `ProductName` -> ...), matching `xcap::Window::app_name()`.
fn read_pe_description(path: &str) -> Option<String> {
    static PE_DESC_CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    {
        let cache = PE_DESC_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(cached) = cache.get(path) {
            return cached.clone();
        }
    }
    let computed = unsafe { read_pe_description_uncached(path) };
    let mut cache = PE_DESC_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(path.to_string(), computed.clone());
    computed
}

unsafe fn read_pe_description_uncached(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut handle = 0u32;
    let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    if GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
        return None;
    }
    let mut trans_ptr: *mut std::ffi::c_void = null_mut();
    let mut trans_len = 0u32;
    let trans_key: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
    let mut lang_pages: Vec<(u16, u16)> = Vec::new();
    if VerQueryValueW(
        data.as_ptr().cast(),
        trans_key.as_ptr(),
        &mut trans_ptr,
        &mut trans_len,
    ) != 0
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let count = (trans_len as usize) / 4;
        let pairs = std::slice::from_raw_parts(trans_ptr.cast::<[u16; 2]>(), count);
        for &[lang, cp] in pairs {
            lang_pages.push((lang, cp));
        }
    }
    if lang_pages.is_empty() {
        lang_pages.push((0x0409, 0x04B0));
        lang_pages.push((0x0804, 0x04B0));
    }
    for key in [
        "FileDescription",
        "ProductName",
        "ProductShortName",
        "InternalName",
        "OriginalFilename",
    ] {
        for &(lang, cp) in &lang_pages {
            let sub = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}\0");
            let sub_w: Vec<u16> = sub.encode_utf16().collect();
            let mut val_ptr: *mut std::ffi::c_void = null_mut();
            let mut val_len = 0u32;
            if VerQueryValueW(
                data.as_ptr().cast(),
                sub_w.as_ptr(),
                &mut val_ptr,
                &mut val_len,
            ) != 0
                && !val_ptr.is_null()
                && val_len > 0
            {
                let slice = std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize);
                let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let text = String::from_utf16_lossy(&slice[..end]).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Reads both PE `FileDescription` (matching `xcap::Window::app_name()`) and exe stem for `pid`.
pub(super) fn process_app_labels(pid: u32) -> Option<(String, String)> {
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
        let stem = file_name
            .strip_suffix(".exe")
            .or_else(|| file_name.strip_suffix(".EXE"))
            .unwrap_or(file_name)
            .to_string();
        if stem.is_empty() {
            return None;
        }
        let desc = read_pe_description(&path).unwrap_or_else(|| stem.clone());
        Some((desc, stem))
    }
}

/// Builds deduplicated dual-key match list (`[FileDescription, exe_stem, exe_stem.exe]`) so
/// `app_rules` and `tool_experience` match seamlessly across PE descriptions and process names.
pub(super) fn app_match_keys(app: &str, exe_stem: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push_unique = |candidate: String| {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return;
        }
        if !keys.iter().any(|k: &String| k.eq_ignore_ascii_case(trimmed)) {
            keys.push(trimmed.to_string());
        }
    };
    push_unique(app.to_string());
    if !exe_stem.is_empty() {
        let clean_stem = exe_stem
            .strip_suffix(".exe")
            .or_else(|| exe_stem.strip_suffix(".EXE"))
            .unwrap_or(exe_stem);
        push_unique(clean_stem.to_string());
        push_unique(format!("{clean_stem}.exe"));
    }
    keys
}

/// Direct Win32 HWND lookup without enumerating all windows via `Window::all()`.
pub(super) fn window_info(hwnd_u32: u32) -> Option<WinInfo> {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    unsafe {
        let mut host_pid = 0u32;
        if GetWindowThreadProcessId(hwnd, &mut host_pid) == 0 || host_pid == 0 {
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
        let class = read_window_class(hwnd);
        let pid = resolve_uwp_child_pid(hwnd, host_pid, &class);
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
        let (app, exe_stem) = process_app_labels(pid)
            .or_else(|| (pid != host_pid).then(|| process_app_labels(host_pid)).flatten())
            .unwrap_or_else(|| (class.clone(), class.clone()));
        let minimized = IsIconic(hwnd) != 0;
        Some(WinInfo {
            pid,
            app,
            exe_stem,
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

pub(super) fn is_allowed_popup_class(class: &str) -> bool {
    matches!(
        class,
        "#32768"
            | "ComboLBox"
            | "Xaml_WindowedPopupClass"
            | "Windows.UI.Core.CoreWindow"
            | "Chrome_WidgetWin_2"
            | "PopupHost"
            | "Qt5QWindowPopupDropShadowSaveBits"
            | "Qt6QWindowPopupDropShadowSaveBits"
            | "tooltips_class32"
    )
}

/// Checks if the window at `(x, y)` is writable (not elevated above Nova) and returns `Ok(())`.
/// Deduplicates `window_info` lookup and allows native system/UWP/XAML/Chrome/Qt popup menus.
pub(super) fn check_point_target(x: i32, y: i32, expected_pid: Option<u32>) -> Result<(), String> {
    check_session_ready()?;
    let Some((hwnd, host_pid)) = top_window_at_point(x, y) else {
        return Ok(());
    };
    let info = window_info(hwnd);
    let effective_pid = info.as_ref().map(|w| w.pid).unwrap_or(host_pid);
    check_pid_writable(effective_pid)?;
    if let Some(exp_pid) = expected_pid {
        if exp_pid != 0
            && host_pid != exp_pid
            && effective_pid != exp_pid
            && effective_pid != std::process::id()
        {
            let class = info.as_ref().map(|w| w.class.as_str()).unwrap_or("");
            if !is_allowed_popup_class(class) {
                let label = info
                    .map(|w| {
                        if w.title.is_empty() {
                            w.app
                        } else {
                            format!("{}（{}）", w.app, w.title)
                        }
                    })
                    .unwrap_or_else(|| format!("PID {effective_pid}"));
                return Err(format!(
                    "落点 ({x},{y}) 当前已被其它窗口「{label}」遮挡，未按下鼠标；请根据最新截图确认目标后再操作"
                ));
            }
        }
    }
    Ok(())
}

/// Classifies terminal windows so `ConsoleWindowClass` (`cmd.exe`) tries `Ctrl+V` first (saving 850ms)
/// while modern terminals (`Windows Terminal`, `mintty`, `alacritty`, etc.) try `Ctrl+Shift+V` first.
pub(super) fn classify_terminal_paste(class: &str, exe_stem: &str) -> TerminalPasteKind {
    let cls = class.to_ascii_lowercase();
    let exe = exe_stem.to_ascii_lowercase();
    if cls == "consolewindowclass" || matches!(exe.as_str(), "cmd" | "conhost") {
        TerminalPasteKind::ClassicConsole
    } else if cls == "cascadia_hosting_window_class"
        || cls == "mintty"
        || matches!(
            exe.as_str(),
            "windowsterminal" | "powershell" | "pwsh" | "mintty" | "alacritty" | "wezterm-gui" | "kitty" | "hyper"
        )
    {
        TerminalPasteKind::ModernTerminal
    } else {
        TerminalPasteKind::None
    }
}

pub(super) fn terminal_paste_kind(hwnd_u32: u32) -> TerminalPasteKind {
    let Some(info) = window_info(hwnd_u32) else {
        return TerminalPasteKind::None;
    };
    classify_terminal_paste(&info.class, &info.exe_stem)
}

/// RAII guard that temporarily switches a Chinese/CJK IME from native conversion mode to
/// English alphanumeric mode before sending keyboard shortcuts, then restores the user's mode on drop.
pub(super) struct ImeEnglishGuard {
    ime_hwnd: HWND,
    prev_mode: usize,
}

impl ImeEnglishGuard {
    pub(super) fn acquire() -> Option<Self> {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            let ime = ImmGetDefaultIMEWnd(fg);
            if ime.is_null() {
                return None;
            }
            let mut mode: usize = 0;
            let ok = SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                IMC_GETCONVERSIONMODE,
                0,
                SMTO_ABORTIFHUNG,
                40,
                &mut mode,
            );
            if ok == 0 || (mode & IME_CMODE_NATIVE) == 0 {
                return None;
            }
            let english = mode & !IME_CMODE_NATIVE;
            let mut res: usize = 0;
            if SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                IMC_SETCONVERSIONMODE as usize,
                english as isize,
                SMTO_ABORTIFHUNG,
                40,
                &mut res,
            ) == 0
            {
                return None;
            }
            Some(Self {
                ime_hwnd: ime,
                prev_mode: mode,
            })
        }
    }
}

impl Drop for ImeEnglishGuard {
    fn drop(&mut self) {
        unsafe {
            let mut res: usize = 0;
            let _ = SendMessageTimeoutW(
                self.ime_hwnd,
                WM_IME_CONTROL,
                IMC_SETCONVERSIONMODE as usize,
                self.prev_mode as isize,
                SMTO_ABORTIFHUNG,
                40,
                &mut res,
            );
        }
    }
}

/// Triggers lazy accessibility tree initialization on Electron / Chromium desktop apps
/// (VSCode, Feishu, DingTalk, Notion, Slack, etc.) via bounded `WM_GETOBJECT(OBJID_CLIENT)`.
/// Cached per HWND for 10s so each window is woken at most once per window lifecycle.
pub(super) fn wake_electron_accessibility(hwnd_u32: u32) {
    static WOKEN: LazyLock<Mutex<HashMap<u32, Instant>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return;
    }
    let class = read_window_class(hwnd);
    if !class.starts_with("Chrome_WidgetWin_") {
        return;
    }
    {
        let cache = WOKEN.lock().unwrap_or_else(|p| p.into_inner());
        if cache.get(&hwnd_u32).is_some_and(|t| t.elapsed() < ELECTRON_WAKE_TTL) {
            return;
        }
    }
    unsafe {
        let render_cls: Vec<u16> = "Chrome_RenderWidgetHostHWND\0".encode_utf16().collect();
        let child = FindWindowExW(hwnd, null_mut(), render_cls.as_ptr(), null_mut());
        let target = if child.is_null() { hwnd } else { child };
        let mut res: usize = 0;
        let _ = SendMessageTimeoutW(
            target,
            WM_GETOBJECT,
            0,
            OBJID_CLIENT as isize,
            SMTO_ABORTIFHUNG,
            60,
            &mut res,
        );
    }
    let mut cache = WOKEN.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 64 {
        cache.retain(|_, t| t.elapsed() < ELECTRON_WAKE_TTL);
    }
    cache.insert(hwnd_u32, Instant::now());
}

/// Lightweight foreground window summary (`hwnd`/`pid`/`class`/`app`/`exe`/`title`) for Chrome↔Jianlai handoff.
#[allow(dead_code)]
pub(super) fn foreground_window_summary() -> Option<Value> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return None;
    }
    let hwnd = fg as usize as u32;
    let info = window_info(hwnd)?;
    Some(json!({
        "hwnd": hwnd,
        "pid": info.pid,
        "class": info.class,
        "app": info.app,
        "exe": info.exe_stem,
        "title": info.title,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_order_blocks_higher_privilege_and_ppl_targets() {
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
        // Medium -> ACCESS_DENIED: blocked with UIPI
        let denied = check_integrity_order(0x2000, false, None, None, true).unwrap_err();
        assert!(denied.contains("UIPI"), "{denied}");
        // High -> ACCESS_DENIED (PPL / SYSTEM protected process): explicitly reports PPL/SYSTEM block
        let ppl = check_integrity_order(0x3000, true, None, None, true).unwrap_err();
        assert!(ppl.contains("PPL") && ppl.contains("系统受保护"), "{ppl}");
    }

    #[test]
    fn dual_key_app_match_and_terminal_paste_classification_are_accurate() {
        assert_eq!(
            app_match_keys("企业微信", "WXWork"),
            vec!["企业微信".to_string(), "WXWork".to_string(), "WXWork.exe".to_string()]
        );
        assert_eq!(
            app_match_keys("Microsoft Excel", "EXCEL.exe"),
            vec!["Microsoft Excel".to_string(), "EXCEL".to_string(), "EXCEL.exe".to_string()]
        );
        assert_eq!(
            app_match_keys("cmd", "cmd"),
            vec!["cmd".to_string(), "cmd.exe".to_string()]
        );

        assert_eq!(
            classify_terminal_paste("ConsoleWindowClass", "cmd"),
            TerminalPasteKind::ClassicConsole
        );
        assert_eq!(
            classify_terminal_paste("CASCADIA_HOSTING_WINDOW_CLASS", "WindowsTerminal"),
            TerminalPasteKind::ModernTerminal
        );
        assert_eq!(
            classify_terminal_paste("Chrome_WidgetWin_1", "chrome"),
            TerminalPasteKind::None
        );

        assert!(is_allowed_popup_class("#32768"));
        assert!(is_allowed_popup_class("Xaml_WindowedPopupClass"));
        assert!(is_allowed_popup_class("Windows.UI.Core.CoreWindow"));
        assert!(is_allowed_popup_class("Qt6QWindowPopupDropShadowSaveBits"));
        assert!(!is_allowed_popup_class("WeChatMainWndForPC"));
    }
}
