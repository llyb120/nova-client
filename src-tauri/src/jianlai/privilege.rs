//! Windows privilege (UAC/UIPI), interactive session (lockscreen/Secure Desktop/RDP),
//! direct Win32 HWND queries (PE FileDescription + exe_stem, UWP CoreWindow resolution),
//! zero-cost `WindowFromPoint` + Nova self-PID protection, physical virtual-screen union bounds,
//! browser `Chrome_RenderWidgetHostHWND` screen rect, Chinese IME English guard, and Electron AX wake-up.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ptr::{null, null_mut},
    sync::{LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows_sys::{
    core::BOOL,
    Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, POINT, RECT,
    },
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{
            ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR,
            MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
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
        HiDpi::{
            GetDpiForWindow, SetThreadDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        Input::{
            Ime::{ImmGetDefaultIMEWnd, IMC_SETCONVERSIONMODE},
            KeyboardAndMouse::IsWindowEnabled,
        },
        WindowsAndMessaging::{
            EnumChildWindows, FindWindowExW, GetAncestor, GetClassNameW, GetClientRect,
            GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetTopWindow, GetWindow,
            GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow,
            IsWindowVisible, SendMessageTimeoutW, WindowFromPoint, GA_ROOT, GA_ROOTOWNER,
            GUITHREADINFO,
            GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GWL_EXSTYLE, GWL_STYLE,
            GW_HWNDNEXT, GW_OWNER, OBJID_CLIENT, SMTO_ABORTIFHUNG, SM_CMONITORS,
            SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
            WDA_EXCLUDEFROMCAPTURE, WM_GETOBJECT, WM_IME_CONTROL, WS_CAPTION, WS_EX_TOOLWINDOW,
            WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
    },
};

const DESKTOP_READOBJECTS: u32 = 0x0001;
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
const SECURITY_MANDATORY_HIGH_RID: u32 = 0x3000;
const SESSION_READY_TTL: Duration = Duration::from_millis(250);
const ACCESSIBILITY_WAKE_TTL: Duration = Duration::from_secs(10);
const ACCESSIBILITY_WAKE_TIMEOUT_MS: u32 = 35;
const VIRTUAL_BOUNDS_TTL: Duration = Duration::from_millis(500);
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

static PE_DESC_CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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
pub(super) fn resolve_uwp_child_pid(hwnd: HWND, host_pid: u32, class: &str) -> u32 {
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

pub(super) fn read_window_class(hwnd: HWND) -> String {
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
    if pid == 0 {
        return Ok(());
    }
    if pid == std::process::id() {
        return Err("安全拦截：不能将 Nova 自身界面窗口作为自动化输入目标".into());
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
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            4,
        ) == 0
            && cloaked != 0
    }
}

/// Checks if `hwnd` is currently hung (unresponsive to messages).
pub(super) fn is_window_hung(hwnd: u32) -> bool {
    let h = hwnd as usize as HWND;
    !h.is_null() && unsafe { IsHungAppWindow(h) != 0 }
}

/// Returns whether `fg_hwnd` belongs to the same owning app/modal chain as `target_hwnd`.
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
    {
        let cache = PE_DESC_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(cached) = cache.get(path) {
            return cached.clone();
        }
    }
    let computed = unsafe { read_pe_description_uncached(path) };
    let mut cache = PE_DESC_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 128 {
        if let Some(first_k) = cache.keys().next().cloned() {
            cache.remove(&first_k);
        }
    }
    cache.insert(path.to_string(), computed.clone());
    computed
}

/// Zero-disk PE cache lookup for Tokio async worker threads (`J9.3`).
fn read_pe_description_cached_only(path: &str) -> Option<String> {
    PE_DESC_CACHE.try_lock().ok()?.get(path).cloned().flatten()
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

fn process_image_path_and_stem(pid: u32) -> Option<(String, String)> {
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
        Some((path, stem))
    }
}

/// Reads both PE `FileDescription` (matching `xcap::Window::app_name()`) and exe stem for `pid`.
pub(super) fn process_app_labels(pid: u32) -> Option<(String, String)> {
    let (path, stem) = process_image_path_and_stem(pid)?;
    let desc = read_pe_description(&path).unwrap_or_else(|| stem.clone());
    Some((desc, stem))
}

/// Non-blocking zero-disk process label lookup for async worker threads (`J9.3`).
pub(super) fn process_app_labels_fast(pid: u32) -> Option<(String, String)> {
    let (path, stem) = process_image_path_and_stem(pid)?;
    let desc = read_pe_description_cached_only(&path).unwrap_or_else(|| stem.clone());
    Some((desc, stem))
}

/// True if `exe_stem` is a web browser process whose web content belongs to `browser_*` tools.
pub(super) fn is_browser_exe_stem(exe_stem: &str) -> bool {
    matches!(
        exe_stem.trim().to_ascii_lowercase().as_str(),
        "chrome" | "msedge" | "brave" | "firefox" | "arc" | "vivaldi" | "opera" | "chromium"
    )
}

/// True if a browser window title or Omnibox/Document URL indicates an internal browser WebUI
/// or extension store page where Chromium blocks `chrome.debugger` / content-script `browser_*` tools
/// (`chrome://extensions`, `edge://extensions`, `chrome://settings`, `about:`, Web Store, etc.).
/// On these pages (and whenever the Nova browser extension is disconnected), Jianlai MUST wake
/// Chromium accessibility and traverse `UIA_DocumentControlTypeId` so `[id]` badges work!
pub(super) fn is_extension_restricted_browser_page(text: &str) -> bool {
    let t = text.trim();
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

/// Builds deduplicated dual-key match list (`[FileDescription, exe_stem, exe_stem.exe]`).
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

fn window_info_impl(hwnd_u32: u32, allow_disk_pe: bool) -> Option<WinInfo> {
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
        let label_fn = if allow_disk_pe {
            process_app_labels
        } else {
            process_app_labels_fast
        };
        let (app, exe_stem) = label_fn(pid)
            .or_else(|| (pid != host_pid).then(|| label_fn(host_pid)).flatten())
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

/// Direct Win32 HWND lookup without enumerating all windows via `Window::all()`.
pub(super) fn window_info(hwnd_u32: u32) -> Option<WinInfo> {
    window_info_impl(hwnd_u32, true)
}

/// Zero-disk Win32 HWND lookup safe for Tokio async threads (`J9.3`).
pub(super) fn window_info_fast(hwnd_u32: u32) -> Option<WinInfo> {
    window_info_impl(hwnd_u32, false)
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

/// Computes unvirtualized physical virtual-desktop union bounds `(left, top, width, height)`
/// across all monitors via `EnumDisplayMonitors` under Per-Monitor DPI v2 (`J10.3`).
/// Eliminates mixed-DPI `GetSystemMetrics(SM_*VIRTUALSCREEN)` primary-DPI scaling jumps during `glide`/`drag`.
pub(super) fn physical_virtual_screen_bounds() -> (i32, i32, i32, i32) {
    static CACHED: Mutex<Option<(Instant, i32, (i32, i32, i32, i32))>> = Mutex::new(None);
    let mon_count = unsafe { GetSystemMetrics(SM_CMONITORS) };
    {
        let guard = CACHED.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, cnt, bounds)) = *guard {
            if cnt == mon_count && at.elapsed() < VIRTUAL_BOUNDS_TTL {
                return bounds;
            }
        }
    }
    unsafe extern "system" fn collect_mon(
        hmon: HMONITOR,
        _hdc: HDC,
        _clip: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let acc = &mut *(data as *mut Vec<(i32, i32, i32, i32)>);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            let r = info.rcMonitor;
            if r.right > r.left && r.bottom > r.top {
                acc.push((r.left, r.top, r.right, r.bottom));
            }
        }
        1
    }
    let computed = unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut rects: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(4);
        let _ = EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect_mon),
            (&mut rects as *mut Vec<(i32, i32, i32, i32)>) as LPARAM,
        );
        if !prev.is_null() {
            SetThreadDpiAwarenessContext(prev);
        }
        if let (Some(l), Some(t), Some(r), Some(b)) = (
            rects.iter().map(|m| m.0).min(),
            rects.iter().map(|m| m.1).min(),
            rects.iter().map(|m| m.2).max(),
            rects.iter().map(|m| m.3).max(),
        ) {
            (l, t, r.saturating_sub(l).max(1), b.saturating_sub(t).max(1))
        } else {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        }
    };
    let mut guard = CACHED.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some((Instant::now(), mon_count, computed));
    computed
}

/// True when `hwnd` is genuinely click-through (`WS_EX_TRANSPARENT`).
/// `WDA_EXCLUDEFROMCAPTURE` alone only hides a window from screenshots (e.g. password managers,
/// DRM, banking/privacy dialogs) — it still receives pointer input and MUST NOT be skipped.
pub(super) fn is_click_through_window(hwnd: u32) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { (GetWindowLongW(hwnd as usize as HWND, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT) != 0 }
}

/// True when `hwnd` belongs to Nova itself and is a non-interactive click-through HUD overlay
/// (`WS_EX_TRANSPARENT`, e.g. `agent_glow`). Solid capture-excluded Nova windows return `false`.
pub(super) fn is_self_hud_overlay(hwnd: u32) -> bool {
    if hwnd == 0 || !is_click_through_window(hwnd) {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd as usize as HWND, &mut pid);
        pid == std::process::id()
    }
}

/// Zero-capture Win32 `WindowFromPoint` top-level window identity `(root_hwnd, pid)`,
/// skipping click-through (`WS_EX_TRANSPARENT`) overlays and cloaked UWP/other-desktop windows.
pub(super) fn top_window_at_point(x: i32, y: i32) -> Option<(u32, u32)> {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_null() {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let mut target = if root.is_null() { hwnd } else { root };
        let mut walked = 0usize;
        while !target.is_null() && walked < 64 {
            walked += 1;
            let target_u32 = target as usize as u32;
            if IsWindowVisible(target) != 0
                && IsIconic(target) == 0
                && !is_window_cloaked(target_u32)
                && !is_click_through_window(target_u32)
            {
                let mut r = RECT::default();
                let contains = if walked == 1 {
                    true
                } else {
                    GetWindowRect(target, &mut r) != 0
                        && x >= r.left
                        && x < r.right
                        && y >= r.top
                        && y < r.bottom
                };
                if contains {
                    let mut pid = 0u32;
                    if GetWindowThreadProcessId(target, &mut pid) != 0 && pid != 0 {
                        return Some((target_u32, pid));
                    }
                }
            }
            target = GetWindow(target, GW_HWNDNEXT);
        }
        None
    }
}

pub(super) fn is_explicit_popup_or_menu_class(class: &str) -> bool {
    matches!(
        class,
        "#32768"
            | "ComboLBox"
            | "Xaml_WindowedPopupClass"
            | "Microsoft.UI.Content.PopupWindowSiteBridge"
            | "Chrome_WidgetWin_2"
            | "PopupHost"
            | "DropDown"
            | "Qt5QWindowPopupDropShadowSaveBits"
            | "Qt6QWindowPopupDropShadowSaveBits"
    ) || class.contains("Popup")
        || class.contains("ToolSaveBits")
        || class.contains("DropDown")
}

pub(super) fn is_allowed_popup_class(class: &str) -> bool {
    is_explicit_popup_or_menu_class(class)
        || matches!(class, "Windows.UI.Core.CoreWindow" | "tooltips_class32")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActivePopupWindow {
    pub window_id: u32,
    pub pid: u32,
    pub kind: &'static str,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    /// Parent/underlying main window HWND, when present.
    pub parent_hwnd: Option<u32>,
    /// Parent/underlying main window physical rect `(left, top, width, height)`, when present.
    pub parent_rect: Option<(i32, i32, i32, i32)>,
}

/// Returns `true` when `inner` has `>= 80%` of its area overlapping/contained inside `outer`
/// and `outer` has strictly larger area (or equal area when `outer` is the enclosing card).
#[inline]
pub(super) fn is_inner_rect_mostly_contained(
    outer: (i32, i32, i32, i32),
    inner: (i32, i32, i32, i32),
) -> bool {
    let inner_area = (inner.2.max(0) as i64) * (inner.3.max(0) as i64);
    let outer_area = (outer.2.max(0) as i64) * (outer.3.max(0) as i64);
    if inner_area <= 0 || outer_area <= inner_area {
        return false;
    }
    let il = outer.0.max(inner.0) as i64;
    let it = outer.1.max(inner.1) as i64;
    let ir = outer.0.saturating_add(outer.2).min(inner.0.saturating_add(inner.2)) as i64;
    let ib = outer.1.saturating_add(outer.3).min(inner.1.saturating_add(inner.3)) as i64;
    if ir <= il || ib <= it {
        return false;
    }
    let inter = (ir - il) * (ib - it);
    inter * 100 >= inner_area * 80
}

#[inline]
fn rects_overlap_i32(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    if a.2 <= 0 || a.3 <= 0 || b.2 <= 0 || b.3 <= 0 {
        return false;
    }
    let al = a.0 as i64;
    let at = a.1 as i64;
    let ar = al + a.2 as i64;
    let ab = at + a.3 as i64;
    let bl = b.0 as i64;
    let bt = b.1 as i64;
    let br = bl + b.2 as i64;
    let bb = bt + b.3 as i64;
    al < br && ar > bl && at < bb && ab > bt
}

/// Pure classifier deciding whether a visible top-level window is an active popup/menu/flyout
/// overlay (`#32768`, `ComboLBox`, `*Popup*`, `*ToolSaveBits*`, `PopupWindowSiteBridge`, or a
/// same-PID popup/owned window covering `< 75%` of its parent main window).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn classify_popup_overlay_candidate(
    class: &str,
    style: u32,
    ex_style: u32,
    has_owner: bool,
    rect: (i32, i32, u32, u32),
    parent_main_rect: Option<(i32, i32, u32, u32)>,
    monitor_rect: Option<(i32, i32, u32, u32)>,
) -> Option<&'static str> {
    classify_popup_overlay_candidate_with_focus(
        class,
        style,
        ex_style,
        has_owner,
        false,
        false,
        rect,
        parent_main_rect,
        monitor_rect,
    )
}

/// Extended pure classifier that also recognizes a focused frameless/untitled smaller same-PID
/// popup/flyout (`< 75%` of its visible sibling/owner main window and overlapping it), even when
/// a custom Qt/DirectUI toolkit omits `WS_POPUP`, `WS_EX_TOOLWINDOW`, and `GW_OWNER`.
#[allow(clippy::too_many_arguments)]
pub(super) fn classify_popup_overlay_candidate_with_focus(
    class: &str,
    style: u32,
    ex_style: u32,
    has_owner: bool,
    is_foreground: bool,
    title_empty: bool,
    rect: (i32, i32, u32, u32),
    parent_main_rect: Option<(i32, i32, u32, u32)>,
    monitor_rect: Option<(i32, i32, u32, u32)>,
) -> Option<&'static str> {
    if rect.2 < 40 || rect.3 < 24 || class == "tooltips_class32" {
        return None;
    }
    let pop_area = (rect.2 as i64) * (rect.3 as i64);
    if let Some((_, _, mw, mh)) = monitor_rect {
        let mon_area = (mw as i64) * (mh as i64);
        // Never classify fullscreen / maximized borderless main windows as popup overlays.
        if mon_area > 0 && pop_area * 100 >= mon_area * 75 {
            return None;
        }
    }
    if is_explicit_popup_or_menu_class(class) {
        if let Some((_, _, pw, ph)) = parent_main_rect {
            let parent_area = (pw as i64) * (ph as i64);
            if parent_area > 0 && pop_area * 100 >= parent_area * 92 {
                return None;
            }
        }
        return Some(
            if matches!(class, "#32768" | "ComboLBox" | "DropDown")
                || class.to_ascii_lowercase().contains("menu")
            {
                "menu"
            } else {
                "popup"
            },
        );
    }
    if let Some((px, py, pw, ph)) = parent_main_rect {
        let parent_area = (pw as i64) * (ph as i64);
        let style_or_owner_popup = has_owner
            || (style & WS_POPUP) != 0
            || (ex_style & WS_EX_TOOLWINDOW) != 0
            || class == "#32770"
            || class.to_ascii_lowercase().contains("menu");
        let focused_smaller_flyout = is_foreground
            && (title_empty || (style & WS_CAPTION) != WS_CAPTION)
            && rects_overlap_i32(
                (rect.0, rect.1, rect.2 as i32, rect.3 as i32),
                (px, py, pw as i32, ph as i32),
            );
        if parent_area > 0
            && pop_area * 100 < parent_area * 75
            && (style_or_owner_popup || focused_smaller_flyout)
        {
            return Some(if class == "#32770" {
                "dialog"
            } else if class.to_ascii_lowercase().contains("menu") {
                "menu"
            } else {
                "popup"
            });
        }
    }
    None
}

/// Inspects whether `hwnd_u32` is an active visible popup / flyout / menu window, resolving its
/// physical rect and underlying same-PID main window rect (if any) in `< 0.1ms`.
pub(super) fn is_popup_or_menu_window(hwnd_u32: u32) -> Option<ActivePopupWindow> {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() {
        return None;
    }
    unsafe {
        if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        if is_window_cloaked(hwnd_u32) {
            return None;
        }
        let mut affinity = 0u32;
        if GetWindowDisplayAffinity(hwnd, &mut affinity) != 0 && affinity == WDA_EXCLUDEFROMCAPTURE {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TRANSPARENT) != 0 {
            return None;
        }
        let info = window_info_fast(hwnd_u32)?;
        if info.pid == 0 || info.pid == std::process::id() || info.minimized {
            return None;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let owner = GetWindow(hwnd, GW_OWNER);
        let owner_u32 = (!owner.is_null() && owner != hwnd).then_some(owner as usize as u32);
        let mut parent_main_hwnd: Option<u32> = None;
        let mut parent_main_rect: Option<(i32, i32, u32, u32)> = None;
        // Walk owner chain first to find the root same-PID main window (even across `5178498 -> 6164484 -> 857060`).
        {
            let mut cur_ow = owner;
            for _ in 0..6 {
                if cur_ow.is_null() || cur_ow == hwnd {
                    break;
                }
                let ow_u32 = cur_ow as usize as u32;
                if !is_window_cloaked(ow_u32) {
                    if let Some(oi) = window_info_fast(ow_u32) {
                        if oi.pid == info.pid
                            && !oi.minimized
                            && !is_explicit_popup_or_menu_class(&oi.class)
                            && oi.rect.2 >= 120
                            && oi.rect.3 >= 120
                        {
                            let area = (oi.rect.2 as i64) * (oi.rect.3 as i64);
                            let cur_best = parent_main_rect
                                .map(|r| (r.2 as i64) * (r.3 as i64))
                                .unwrap_or(0);
                            if area >= cur_best {
                                parent_main_hwnd = Some(ow_u32);
                                parent_main_rect = Some(oi.rect);
                            }
                        }
                    }
                }
                let next_ow = GetWindow(cur_ow, GW_OWNER);
                if next_ow == cur_ow {
                    break;
                }
                cur_ow = next_ow;
            }
        }

        // Scan visible uncloaked top-level windows of the same PID to:
        // 1) Resolve largest underlying main window when `GW_OWNER` was null or pointed only to an intermediate popup;
        // 2) Coalesce nested inner popups/hosted WebViews (e.g. `5178498` inside `6164484`) up to the outermost popup!
        // Walk up to 1024 total HWNDs (capping visible inspections at 128) so invisible Windows 11
        // topmost/IME/cloaked system windows never truncate the Z-order scan before normal windows.
        let fg_hwnd = GetForegroundWindow();
        let mut same_pid_windows: Vec<(u32, WinInfo, u32, u32, bool, bool)> = Vec::new();
        {
            let mut cur = GetTopWindow(null_mut());
            let mut best_main_area = parent_main_rect
                .map(|r| (r.2 as i64) * (r.3 as i64))
                .unwrap_or(0);
            let mut walked = 0usize;
            let mut visible_seen = 0usize;
            while !cur.is_null() && walked < 1024 && visible_seen < 128 {
                walked += 1;
                if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
                    let cu32 = cur as usize as u32;
                    if !is_window_cloaked(cu32) {
                        visible_seen += 1;
                        let mut cpid = 0u32;
                        GetWindowThreadProcessId(cur, &mut cpid);
                        if cpid == info.pid {
                            let cex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                            let mut caff = 0u32;
                            let cexcluded = GetWindowDisplayAffinity(cur, &mut caff) != 0
                                && caff == WDA_EXCLUDEFROMCAPTURE;
                            if (cex & WS_EX_TRANSPARENT) == 0 && !cexcluded {
                                if let Some(ci) = window_info_fast(cu32) {
                                    if !ci.minimized {
                                        let cstyle = GetWindowLongW(cur, GWL_STYLE) as u32;
                                        let cow = GetWindow(cur, GW_OWNER);
                                        let chas_owner = !cow.is_null() && cow != cur;
                                        if cu32 != hwnd_u32
                                            && !is_explicit_popup_or_menu_class(&ci.class)
                                            && ci.rect.2 >= 120
                                            && ci.rect.3 >= 120
                                        {
                                            let area = (ci.rect.2 as i64) * (ci.rect.3 as i64);
                                            if area > best_main_area {
                                                best_main_area = area;
                                                parent_main_hwnd = Some(cu32);
                                                parent_main_rect = Some(ci.rect);
                                            }
                                        }
                                        same_pid_windows.push((
                                            cu32,
                                            ci,
                                            cstyle,
                                            cex,
                                            chas_owner,
                                            cur == fg_hwnd,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                cur = GetWindow(cur, GW_HWNDNEXT);
            }
        }
        if parent_main_hwnd == Some(hwnd_u32) {
            parent_main_hwnd = None;
            parent_main_rect = None;
        }

        let mon_rect = window_monitor_rect(hwnd_u32);
        let self_rect = (
            info.rect.0,
            info.rect.1,
            info.rect.2 as i32,
            info.rect.3 as i32,
        );
        let parent_main_area = parent_main_rect
            .map(|r| (r.2 as i64) * (r.3 as i64))
            .unwrap_or(0);

        // Check if `hwnd_u32` is nested (`>= 80%` contained) inside an outer same-PID *popup* candidate
        // (NEVER coalescing into `parent_main_hwnd` or any window `>= 92%` of the main window area!).
        let mut best_outer: Option<(u32, &'static str, (i32, i32, i32, i32), i64)> = None;
        for (cu32, ci, cstyle, cex, chas_owner, cis_fg) in &same_pid_windows {
            if *cu32 == hwnd_u32 || Some(*cu32) == parent_main_hwnd {
                continue;
            }
            let crect = (ci.rect.0, ci.rect.1, ci.rect.2 as i32, ci.rect.3 as i32);
            let carea = (crect.2 as i64) * (crect.3 as i64);
            if parent_main_area > 0 && carea * 100 >= parent_main_area * 92 {
                continue;
            }
            if !is_inner_rect_mostly_contained(crect, self_rect) {
                continue;
            }
            let cmon = window_monitor_rect(*cu32).or(mon_rect);
            if let Some(ckind) = classify_popup_overlay_candidate_with_focus(
                &ci.class,
                *cstyle,
                *cex,
                *chas_owner,
                *cis_fg,
                ci.title.trim().is_empty(),
                ci.rect,
                parent_main_rect,
                cmon,
            ) {
                if best_outer.as_ref().is_none_or(|b| carea > b.3) {
                    best_outer = Some((*cu32, ckind, crect, carea));
                }
            }
        }
        if let Some((outer_wid, outer_kind, outer_rect, _)) = best_outer {
            return Some(ActivePopupWindow {
                window_id: outer_wid,
                pid: info.pid,
                kind: outer_kind,
                rect: outer_rect,
                parent_hwnd: parent_main_hwnd,
                parent_rect: parent_main_rect.map(|r| (r.0, r.1, r.2 as i32, r.3 as i32)),
            });
        }

        let kind = classify_popup_overlay_candidate_with_focus(
            &info.class,
            style,
            ex,
            owner_u32.is_some(),
            hwnd == fg_hwnd,
            info.title.trim().is_empty(),
            info.rect,
            parent_main_rect,
            mon_rect,
        )?;
        Some(ActivePopupWindow {
            window_id: hwnd_u32,
            pid: info.pid,
            kind,
            rect: self_rect,
            parent_hwnd: parent_main_hwnd,
            parent_rect: parent_main_rect.map(|r| (r.0, r.1, r.2 as i32, r.3 as i32)),
        })
    }
}

/// Pure point-target policy check for unit testing Nova self-PID protection + foreign occlusion (`J4.1`).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn evaluate_point_target_policy(
    x: i32,
    y: i32,
    self_pid: u32,
    host_pid: u32,
    effective_pid: u32,
    is_capture_excluded_or_transparent: bool,
    expected_pid: Option<u32>,
    class: &str,
    label: &str,
) -> Result<(), String> {
    evaluate_point_target_policy_with_owner(
        x,
        y,
        self_pid,
        host_pid,
        effective_pid,
        is_capture_excluded_or_transparent,
        expected_pid,
        false,
        class,
        label,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_point_target_policy_with_owner(
    x: i32,
    y: i32,
    self_pid: u32,
    host_pid: u32,
    effective_pid: u32,
    is_capture_excluded_or_transparent: bool,
    expected_pid: Option<u32>,
    owned_by_expected_pid: bool,
    class: &str,
    label: &str,
) -> Result<(), String> {
    if (host_pid == self_pid || effective_pid == self_pid) && !is_capture_excluded_or_transparent {
        return Err(format!(
            "安全拦截：落点 ({x},{y}) 位于 Nova 客户端自身界面，禁止点击或拖拽到 Nova 窗口以免中断任务"
        ));
    }
    if let Some(exp_pid) = expected_pid {
        if exp_pid != 0
            && host_pid != exp_pid
            && effective_pid != exp_pid
            && !owned_by_expected_pid
            && !is_allowed_popup_class(class)
        {
            return Err(format!(
                "落点 ({x},{y}) 当前已被其它窗口「{label}」遮挡，未按下鼠标；请根据最新截图确认目标后再操作"
            ));
        }
    }
    Ok(())
}

/// Checks if the window at `(x, y)` is safe & writable:
/// 1) Strictly blocks Nova's own non-transparent UI windows (`J4.1`);
/// 2) Checks UIPI elevation (`check_pid_writable`);
/// 3) Checks foreign-window occlusion when `expected_pid` is specified, allowing cross-PID hosted
///    WebViews / dialogs owned by `expected_pid` (e.g. `WeChatAppEx` / `WebView2` / `CEF` inside a popup).
pub(super) fn check_point_target(x: i32, y: i32, expected_pid: Option<u32>) -> Result<(), String> {
    check_point_target_with_display(x, y, None, expected_pid)
}

/// Same policy checks as `check_point_target`, but formats any blocked coordinate error using
/// `display_xy` (e.g. `image-pixels`) when provided so physical DPI coordinates never leak to callers.
pub(super) fn check_point_target_with_display(
    x: i32,
    y: i32,
    display_xy: Option<(i32, i32)>,
    expected_pid: Option<u32>,
) -> Result<(), String> {
    check_session_ready()?;
    let Some((hwnd, host_pid)) = top_window_at_point(x, y) else {
        return Ok(());
    };
    let is_overlay = is_click_through_window(hwnd);
    let info = window_info_fast(hwnd);
    let effective_pid = info.as_ref().map(|w| w.pid).unwrap_or(host_pid);
    let class = info.as_ref().map(|w| w.class.clone()).unwrap_or_default();
    let label = info
        .map(|w| {
            if w.title.is_empty() {
                w.app
            } else {
                format!("{}（{}）", w.app, w.title)
            }
        })
        .unwrap_or_else(|| format!("PID {effective_pid}"));
    let owned_by_expected_pid = expected_pid
        .filter(|&p| p != 0 && p != host_pid && p != effective_pid)
        .is_some_and(|exp_pid| is_window_owned_by_host(hwnd, 0, exp_pid));
    let (dx, dy) = display_xy.unwrap_or((x, y));
    evaluate_point_target_policy_with_owner(
        dx,
        dy,
        std::process::id(),
        host_pid,
        effective_pid,
        is_overlay,
        expected_pid,
        owned_by_expected_pid,
        &class,
        &label,
    )?;
    check_pid_writable(effective_pid)?;
    Ok(())
}

/// Classifies terminal windows so `ConsoleWindowClass` (`cmd.exe`) tries `Ctrl+V` first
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
            "windowsterminal"
                | "powershell"
                | "pwsh"
                | "mintty"
                | "alacritty"
                | "wezterm-gui"
                | "kitty"
                | "hyper"
        )
    {
        TerminalPasteKind::ModernTerminal
    } else {
        TerminalPasteKind::None
    }
}

pub(super) fn terminal_paste_kind(hwnd_u32: u32) -> TerminalPasteKind {
    let Some(info) = window_info_fast(hwnd_u32) else {
        return TerminalPasteKind::None;
    };
    classify_terminal_paste(&info.class, &info.exe_stem)
}

/// Returns whether target `hwnd_u32` belongs to an async multi-read DirectUI client (WeCom/WeChat/Feishu/DingTalk/QQ)
/// that requires the longer 320ms `PASTE_GRACE` before restoring the user's clipboard (`J5.3`).
pub(super) fn needs_async_paste_grace(hwnd_u32: u32) -> bool {
    let Some(info) = window_info_fast(hwnd_u32) else {
        return false;
    };
    matches!(
        info.exe_stem.to_ascii_lowercase().as_str(),
        "wxwork" | "wechat" | "weixin" | "feishu" | "lark" | "dingtalk" | "qq" | "tim"
    )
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

/// Triggers lazy accessibility tree initialization via bounded 35ms `WM_GETOBJECT(OBJID_CLIENT)`.
/// Skips web browsers whose active window is already served by `ext_ws` unless `allow_browser` is true.
#[allow(dead_code)]
pub(super) fn wake_electron_accessibility(hwnd_u32: u32) {
    wake_chromium_accessibility(hwnd_u32, false);
}

#[inline]
fn woken_cache_key(hwnd_u32: u32, target_hwnd: usize) -> (u32, usize) {
    (hwnd_u32, target_hwnd)
}

fn should_wake_chromium_target(
    cache: &HashMap<(u32, usize), Instant>,
    hwnd_u32: u32,
    target_hwnd: usize,
    now: Instant,
) -> bool {
    cache
        .get(&woken_cache_key(hwnd_u32, target_hwnd))
        .is_none_or(|&t| now.saturating_duration_since(t) >= ACCESSIBILITY_WAKE_TTL)
}

/// Framework-level UI surface classes that lazily initialize MSAA/UIA trees until `WM_GETOBJECT(OBJID_CLIENT)`.
/// Strictly framework-agnostic (zero per-app executable name whitelists).
pub(super) fn is_lazy_accessibility_framework_class(class: &str) -> bool {
    let cls = class.trim();
    cls.starts_with("Chrome_WidgetWin_")
        || cls == "Chrome_RenderWidgetHostHWND"
        || cls == "Intermediate D3D Window"
        || cls.starts_with("Qt")
        || cls == "QWidget"
        || cls == "CefBrowserWindow"
        || cls == "CEF-OSC-WIDGET"
        || cls == "FLUTTER_RUNNER_WIN32_WINDOW"
        || cls == "FLUTTERVIEW"
        || cls == "DirectUIHWND"
        || cls == "DUIViewWndClassName"
        || cls.starts_with("HwndWrapper[")
        || cls.starts_with("Avalonia")
        || cls == "SDL_app"
        || cls == "SunAwtFrame"
        || cls.starts_with("GlassWndClass")
}

/// True when a window hosts a large visible child render HWND covering `>= 25%` of its client area.
#[inline]
pub(super) fn has_large_render_child_area(client_area: i64, render_child_area: i64) -> bool {
    client_area > 0 && render_child_area > 0 && render_child_area * 4 >= client_area
}

/// Universal framework-agnostic accessibility wake eligibility:
/// 1) Never probes hung windows (`is_hung == true`);
/// 2) Never probes browser windows already controlled by `ext_ws` (`!allow_browser && is_browser_exe_stem`);
/// 3) Wakes if the window matches a known Chromium/Qt/CEF/WebView2/Flutter/DirectUI framework class,
///    OR hosts a visible child render HWND `>= 25%` of client area (`EnumChildWindows`),
///    OR yielded `body_uia < 3` on the initial UIA pass (`initial_body_uia`).
pub(super) fn should_wake_accessibility_window(
    class: &str,
    exe_stem: &str,
    allow_browser: bool,
    is_hung: bool,
    client_area: i64,
    render_child_area: i64,
    initial_body_uia: Option<usize>,
) -> bool {
    if is_hung {
        return false;
    }
    if !allow_browser && is_browser_exe_stem(exe_stem) {
        return false;
    }
    is_lazy_accessibility_framework_class(class)
        || has_large_render_child_area(client_area, render_child_area)
        || initial_body_uia.is_some_and(|n| n < 3)
}

pub(super) fn accessibility_render_child_priority(cls: &str) -> u8 {
    if cls == "Chrome_RenderWidgetHostHWND"
        || cls == "FLUTTERVIEW"
        || cls == "Intermediate D3D Window"
        || cls.contains("RenderWidget")
        || cls.contains("RenderSubWindow")
    {
        2
    } else if cls == "CefBrowserWindow"
        || cls == "CEF-OSC-WIDGET"
        || cls == "DirectUIHWND"
        || (cls.starts_with("Qt") && cls.contains("QWindow"))
    {
        1
    } else {
        0
    }
}

pub(super) fn wake_chromium_accessibility(hwnd_u32: u32, allow_browser: bool) {
    let _ = wake_window_accessibility(hwnd_u32, allow_browser, None);
}

/// Sends a bounded 35ms `SMTO_ABORTIFHUNG` `WM_GETOBJECT(OBJID_CLIENT)` to both the best/largest
/// visible render child HWND and the root `hwnd`, cached per `(hwnd, render_child)` TTL (`0ms` steady state).
/// Returns `true` iff a fresh wake message was actually dispatched (not skipped or already cached in `WOKEN`).
pub(super) fn wake_window_accessibility(
    hwnd_u32: u32,
    allow_browser: bool,
    initial_body_uia: Option<usize>,
) -> bool {
    static WOKEN: LazyLock<Mutex<HashMap<(u32, usize), Instant>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 || is_window_hung(hwnd_u32) {
        return false;
    }
    let Some(info) = window_info_fast(hwnd_u32) else {
        return false;
    };
    if !allow_browser && is_browser_exe_stem(&info.exe_stem) {
        return false;
    }
    let (client_area, max_child_area, render_child) =
        unsafe { inspect_accessibility_render_surface(hwnd) };
    if !should_wake_accessibility_window(
        &info.class,
        &info.exe_stem,
        allow_browser,
        false,
        client_area,
        max_child_area,
        initial_body_uia,
    ) {
        return false;
    }
    let target = render_child.unwrap_or(hwnd);
    let cache_key = woken_cache_key(hwnd_u32, target as usize);
    {
        let cache = WOKEN.lock().unwrap_or_else(|p| p.into_inner());
        if !should_wake_chromium_target(&cache, hwnd_u32, target as usize, Instant::now()) {
            return false;
        }
    }
    unsafe {
        let mut res: usize = 0;
        let _ = SendMessageTimeoutW(
            target,
            WM_GETOBJECT,
            0,
            OBJID_CLIENT as isize,
            SMTO_ABORTIFHUNG,
            ACCESSIBILITY_WAKE_TIMEOUT_MS,
            &mut res,
        );
        if target != hwnd {
            let _ = SendMessageTimeoutW(
                hwnd,
                WM_GETOBJECT,
                0,
                OBJID_CLIENT as isize,
                SMTO_ABORTIFHUNG,
                ACCESSIBILITY_WAKE_TIMEOUT_MS,
                &mut res,
            );
        }
    }
    let mut cache = WOKEN.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 96 {
        cache.retain(|_, t| t.elapsed() < ACCESSIBILITY_WAKE_TTL);
    }
    cache.insert(cache_key, Instant::now());
    true
}

/// True when `cls` is an embedded WebView / browser / GPU render widget class that exposes
/// its `UIA_Document` / interactive subtree upon receiving `WM_GETOBJECT(OBJID_CLIENT)`.
pub(super) fn is_hosted_render_class(cls: &str) -> bool {
    let c = cls.trim();
    c == "Chrome_RenderWidgetHostHWND"
        || c == "Chrome_WidgetWin_0"
        || c == "Chrome_WidgetWin_1"
        || c == "CefBrowserWindow"
        || c == "CEF-OSC-WIDGET"
        || c == "Intermediate D3D Window"
        || c == "FLUTTERVIEW"
        || c == "DirectUIHWND"
        || c.contains("WebView")
        || c.contains("RenderWidget")
        || c.contains("RenderSubWindow")
        || c.contains("XWeb")
}

/// True when `cls` is a real browser/WebView/CEF/XWeb/Chromium render surface whose DOM can load
/// asynchronously after an initially empty probe (unlike pure DirectUI canvases such as
/// `MMUIRenderSubWindowHW`, which stay empty and safe to fast-skip within the 10s probe TTL).
pub(super) fn is_webview_render_class(cls: &str) -> bool {
    let c = cls.trim();
    c == "Chrome_RenderWidgetHostHWND"
        || c == "Chrome_WidgetWin_0"
        || c == "Chrome_WidgetWin_1"
        || c == "CefBrowserWindow"
        || c == "CEF-OSC-WIDGET"
        || c == "Internet Explorer_Server"
        || c.contains("WebView")
        || c.contains("RenderWidget")
        || c.contains("XWeb")
}

/// Returns whether `hwnd_u32` is a real WebView/Chromium/CEF/XWeb render class (`<0.02ms`).
pub(super) fn is_webview_render_hwnd(hwnd_u32: u32) -> bool {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() {
        return false;
    }
    let cls = read_window_class(hwnd);
    is_webview_render_class(&cls)
}

/// True when a child or hosted render surface covers `>= 12%` of the host window/popup area.
#[inline]
pub(super) fn has_hosted_render_area_12pct(host_area: i64, surface_area: i64) -> bool {
    host_area > 0 && surface_area > 0 && surface_area * 100 >= host_area * 12
}

unsafe fn owner_chain_reaches_host(cur: HWND, host_hwnd: HWND, host_pid: u32) -> bool {
    let mut ow = GetWindow(cur, GW_OWNER);
    for _ in 0..6 {
        if ow.is_null() {
            break;
        }
        if !host_hwnd.is_null() && ow == host_hwnd {
            return true;
        }
        let mut opid = 0u32;
        GetWindowThreadProcessId(ow, &mut opid);
        if opid != 0 && host_pid != 0 && opid == host_pid {
            return true;
        }
        let next = GetWindow(ow, GW_OWNER);
        if next == ow {
            break;
        }
        ow = next;
    }
    let root_ow = GetAncestor(cur, GA_ROOTOWNER);
    if !root_ow.is_null() && root_ow != cur {
        if !host_hwnd.is_null() && root_ow == host_hwnd {
            return true;
        }
        let mut rpid = 0u32;
        GetWindowThreadProcessId(root_ow, &mut rpid);
        if rpid != 0 && host_pid != 0 && rpid == host_pid {
            return true;
        }
    }
    false
}

/// Returns `true` when `hwnd_u32` (even from a helper process such as `WeChatAppEx.exe` or
/// `msedgewebview2.exe`) has a `GW_OWNER` / `GA_ROOTOWNER` chain reaching `host_hwnd_u32` or `host_pid`.
pub(super) fn is_window_owned_by_host(hwnd_u32: u32, host_hwnd_u32: u32, host_pid: u32) -> bool {
    let cur = hwnd_u32 as usize as HWND;
    if cur.is_null() || (host_hwnd_u32 == 0 && host_pid == 0) {
        return false;
    }
    let host = host_hwnd_u32 as usize as HWND;
    unsafe { owner_chain_reaches_host(cur, host, host_pid) }
}

/// Pure policy deciding whether a visible top-level window above `target_hwnd` is an unrelated
/// foreign occluder vs part of the target app's own process / owned modal / hosted WebView popup.
#[inline]
pub(super) fn is_foreign_occluder_window(
    cur_pid: u32,
    target_pid: u32,
    self_pid: u32,
    owned_by_host: bool,
    in_trusted_hwnds: bool,
    frameless_hosted_in_popup: bool,
) -> bool {
    cur_pid != 0
        && cur_pid != target_pid
        && cur_pid != self_pid
        && !owned_by_host
        && !in_trusted_hwnds
        && !frameless_hosted_in_popup
}

struct ChildRenderCollector {
    host_rect: (i32, i32, i32, i32),
    host_area: i64,
    fallback_pid: u32,
    visited: usize,
    limit: usize,
    base_prio: u8,
    out: Vec<(u32, u32, (i32, i32, i32, i32), u8, i64)>,
}

unsafe extern "system" fn collect_render_children_proc(child: HWND, lparam: LPARAM) -> BOOL {
    let acc = &mut *(lparam as *mut ChildRenderCollector);
    acc.visited += 1;
    if acc.visited > acc.limit {
        return 0;
    }
    if IsWindowVisible(child) == 0 || IsHungAppWindow(child) != 0 {
        return 1;
    }
    let mut r = RECT::default();
    if GetWindowRect(child, &mut r) == 0 {
        return 1;
    }
    let w = r.right.saturating_sub(r.left);
    let h = r.bottom.saturating_sub(r.top);
    if w < 36 || h < 24 {
        return 1;
    }
    let il = r.left.max(acc.host_rect.0) as i64;
    let it = r.top.max(acc.host_rect.1) as i64;
    let ir = r.right.min(acc.host_rect.0.saturating_add(acc.host_rect.2)) as i64;
    let ib = r.bottom.min(acc.host_rect.1.saturating_add(acc.host_rect.3)) as i64;
    let inter = (ir - il).max(0) * (ib - it).max(0);
    if inter <= 0 {
        return 1;
    }
    let cls = read_window_class(child);
    let cls_prio = accessibility_render_child_priority(&cls);
    let is_render = is_hosted_render_class(&cls) || cls_prio > 0;
    if is_render || has_hosted_render_area_12pct(acc.host_area, inter) {
        let mut cpid = 0u32;
        GetWindowThreadProcessId(child, &mut cpid);
        let eff_pid = if cpid != 0 { cpid } else { acc.fallback_pid };
        let prio = acc.base_prio.saturating_add(cls_prio.max(u8::from(is_render)));
        acc.out.push((
            child as usize as u32,
            eff_pid,
            (r.left, r.top, w, h),
            prio,
            inter,
        ));
    }
    1
}

/// Enumerates all visible child render HWNDs (`EnumChildWindows`) AND same-PID / owned overlapping
/// hosted top-level HWNDs (`>= 80%` contained inside `host_rect` and `>= 12%` of `host_rect` area,
/// such as WeChat's hosted WebView `5178498` inside popup `6164484`, WebView2, or CEF subwindows).
pub(super) fn discover_hosted_render_hwnds(
    host_hwnd_u32: u32,
    host_pid: u32,
    host_rect: (i32, i32, i32, i32),
) -> Vec<(u32, u32, (i32, i32, i32, i32))> {
    let host_hwnd = host_hwnd_u32 as usize as HWND;
    if host_hwnd.is_null() || host_rect.2 <= 0 || host_rect.3 <= 0 {
        return Vec::new();
    }
    let host_area = (host_rect.2 as i64) * (host_rect.3 as i64);
    let self_pid = std::process::id();
    let mut collector = ChildRenderCollector {
        host_rect,
        host_area,
        fallback_pid: host_pid,
        visited: 0,
        limit: 128,
        base_prio: 1,
        out: Vec::with_capacity(8),
    };
    unsafe {
        let _ = EnumChildWindows(
            host_hwnd,
            Some(collect_render_children_proc),
            (&mut collector as *mut ChildRenderCollector) as LPARAM,
        );

        let mut cur = GetTopWindow(null_mut());
        let mut walked = 0usize;
        let mut visible_seen = 0usize;
        while !cur.is_null() && walked < 1024 && visible_seen < 96 {
            walked += 1;
            let cur_u32 = cur as usize as u32;
            if cur_u32 != host_hwnd_u32
                && IsWindowVisible(cur) != 0
                && IsIconic(cur) == 0
                && IsHungAppWindow(cur) == 0
                && !is_window_cloaked(cur_u32)
            {
                visible_seen += 1;
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                let mut aff = 0u32;
                let excluded =
                    GetWindowDisplayAffinity(cur, &mut aff) != 0 && aff == WDA_EXCLUDEFROMCAPTURE;
                if (ex & WS_EX_TRANSPARENT) == 0 && !excluded {
                    let mut cpid = 0u32;
                    GetWindowThreadProcessId(cur, &mut cpid);
                    if cpid != 0
                        && cpid != self_pid
                        && (cpid == host_pid || owner_chain_reaches_host(cur, host_hwnd, host_pid))
                    {
                        let mut r = RECT::default();
                        let has_r = DwmGetWindowAttribute(
                            cur,
                            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                            (&mut r as *mut RECT).cast(),
                            std::mem::size_of::<RECT>() as u32,
                        ) == 0
                            || GetWindowRect(cur, &mut r) != 0;
                        if has_r {
                            let w = r.right.saturating_sub(r.left);
                            let h = r.bottom.saturating_sub(r.top);
                            let crect = (r.left, r.top, w, h);
                            if w >= 40
                                && h >= 24
                                && is_inner_rect_mostly_contained(host_rect, crect)
                            {
                                let il = r.left.max(host_rect.0) as i64;
                                let it = r.top.max(host_rect.1) as i64;
                                let ir = r.right.min(host_rect.0.saturating_add(host_rect.2)) as i64;
                                let ib =
                                    r.bottom.min(host_rect.1.saturating_add(host_rect.3)) as i64;
                                let inter = (ir - il).max(0) * (ib - it).max(0);
                                let cls = read_window_class(cur);
                                let is_render = is_hosted_render_class(&cls);
                                if is_render || has_hosted_render_area_12pct(host_area, inter) {
                                    collector.out.push((
                                        cur_u32,
                                        cpid,
                                        crect,
                                        3 + u8::from(is_render),
                                        inter,
                                    ));
                                    let mut nested = ChildRenderCollector {
                                        host_rect: crect,
                                        host_area: (w as i64) * (h as i64),
                                        fallback_pid: cpid,
                                        visited: 0,
                                        limit: 64,
                                        base_prio: 4,
                                        out: Vec::new(),
                                    };
                                    let _ = EnumChildWindows(
                                        cur,
                                        Some(collect_render_children_proc),
                                        (&mut nested as *mut ChildRenderCollector) as LPARAM,
                                    );
                                    collector.out.extend(nested.out);
                                }
                            }
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }

    collector
        .out
        .sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.4.cmp(&a.4)));
    let mut deduped = Vec::with_capacity(6);
    for (rh, rpid, rrect, _, _) in collector.out {
        if rh != host_hwnd_u32 && !deduped.iter().any(|&(eh, _, _)| eh == rh) {
            deduped.push((rh, rpid, rrect));
            if deduped.len() >= 6 {
                break;
            }
        }
    }
    deduped
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RenderProbeEntry {
    pub probed_at: Instant,
    pub yielded_items: bool,
    pub doc_sig: u64,
    pub bus_seqs: (u64, u64),
}

/// Pure TTL policy for cold-AX probing of discovered render/WebView child HWNDs (`10s` TTL):
/// - First encounter (or expired): `(skip_walk = false, allow_cold_retry = true)` so newly opened
///   WebViews (`5178498`, WebView2, CEF) get immediate wake + one-time retry;
/// - Focused `UIA_Document`/URL changed since prior probe (`entry.doc_sig != focused_doc_sig`):
///   `(skip_walk = false, allow_cold_retry = true)` so a popup transitioning from empty DirectUI
///   to a newly mounted embedded WebView (e.g. clicking 🔍 inside `986342` to load `SearchEmotion`)
///   is NEVER suppressed by an earlier empty probe!
/// - Previously probed & yielded UIA items: `(skip_walk = false, allow_cold_retry = false)` so live
///   WebViews stay fast with zero sleep/rewake stalls;
/// - Real WebView/Chromium/CEF/XWeb render class or active `UIA_Document` that yielded 0 items
///   (e.g. blank search view before typing): NEVER blacklisted for 10s (`skip_walk = false`); re-enables
///   cold retry whenever `bus_seqs` mutates;
/// - Non-WebView DirectUI empty canvas (`MMUIRenderSubWindowHW`, no `UIA_Document`, unchanged):
///   `(skip_walk = true, allow_cold_retry = false)` so steady-state frames spend `0ms` on it!
pub(super) fn render_surface_probe_policy_ex(
    cache: &HashMap<u32, RenderProbeEntry>,
    render_hwnd: u32,
    is_webview_class: bool,
    focused_doc_sig: u64,
    bus_seqs: (u64, u64),
    now: Instant,
    ttl: Duration,
) -> (bool, bool) {
    match cache.get(&render_hwnd) {
        Some(entry) if now.saturating_duration_since(entry.probed_at) < ttl => {
            if entry.doc_sig != focused_doc_sig {
                (false, true)
            } else if entry.yielded_items {
                (false, false)
            } else if is_webview_class || focused_doc_sig != 0 {
                (false, entry.bus_seqs != bus_seqs)
            } else {
                (true, false)
            }
        }
        _ => (false, true),
    }
}

#[cfg(test)]
pub(super) fn render_surface_probe_policy(
    cache: &HashMap<u32, (Instant, bool)>,
    render_hwnd: u32,
    now: Instant,
    ttl: Duration,
) -> (bool, bool) {
    let adapted: HashMap<u32, RenderProbeEntry> = cache
        .iter()
        .map(|(&k, &(probed_at, yielded_items))| {
            (
                k,
                RenderProbeEntry {
                    probed_at,
                    yielded_items,
                    doc_sig: 0,
                    bus_seqs: (0, 0),
                },
            )
        })
        .collect();
    render_surface_probe_policy_ex(&adapted, render_hwnd, false, 0, (0, 0), now, ttl)
}

static RENDER_COLD_PROBED: LazyLock<Mutex<HashMap<u32, RenderProbeEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns `(skip_walk, allow_cold_retry)` for `render_hwnd` using a bounded `10s` TTL cache
/// aware of WebView class identity, focused `UIA_Document`/URL changes, and WinEvent bus mutations.
pub(super) fn inspect_render_surface_probe_state_with_context(
    render_hwnd: u32,
    is_webview_class: bool,
    focused_doc_sig: u64,
    bus_seqs: (u64, u64),
) -> (bool, bool) {
    let cache = RENDER_COLD_PROBED
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    render_surface_probe_policy_ex(
        &cache,
        render_hwnd,
        is_webview_class,
        focused_doc_sig,
        bus_seqs,
        Instant::now(),
        ACCESSIBILITY_WAKE_TTL,
    )
}

/// Records whether cold-AX probing `render_hwnd` yielded any UIA items alongside its `doc_sig`
/// and `bus_seqs` fingerprint (bounded to 128 entries).
pub(super) fn record_render_surface_probe_result_with_context(
    render_hwnd: u32,
    yielded_items: bool,
    doc_sig: u64,
    bus_seqs: (u64, u64),
) {
    if render_hwnd == 0 {
        return;
    }
    let mut cache = RENDER_COLD_PROBED
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 128 {
        cache.retain(|_, e| e.probed_at.elapsed() < ACCESSIBILITY_WAKE_TTL);
    }
    cache.insert(
        render_hwnd,
        RenderProbeEntry {
            probed_at: Instant::now(),
            yielded_items,
            doc_sig,
            bus_seqs,
        },
    );
}

/// Wakes `host_hwnd_u32` AND all discovered child/overlapping hosted render HWNDs via bounded 35ms
/// `SendMessageTimeoutW(WM_GETOBJECT, 0, OBJID_CLIENT)`, returning `(any_fresh_wake, render_surfaces)`.
/// Tracks already-woken render HWNDs with a bounded `10s` TTL so non-WebView DirectUI HWNDs
/// (`MMUIRenderSubWindowHW`) never repeatedly stall on every frame, while true WebView surfaces
/// remain eligible for waking whenever newly mounted or force-rewoken.
pub(super) fn wake_hosted_render_surfaces(
    host_hwnd_u32: u32,
    allow_browser: bool,
    force_rewake: bool,
) -> (bool, Vec<(u32, u32, (i32, i32, i32, i32))>) {
    static RENDER_WOKEN: LazyLock<Mutex<HashMap<u32, Instant>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let hwnd = host_hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 || is_window_hung(host_hwnd_u32) {
        return (false, Vec::new());
    }
    let Some(info) = window_info_fast(host_hwnd_u32) else {
        return (false, Vec::new());
    };
    if !allow_browser && is_browser_exe_stem(&info.exe_stem) {
        return (false, Vec::new());
    }
    let host_rect = (
        info.rect.0,
        info.rect.1,
        info.rect.2 as i32,
        info.rect.3 as i32,
    );
    let surfaces = discover_hosted_render_hwnds(host_hwnd_u32, info.pid, host_rect);
    let mut any_woken = wake_window_accessibility(host_hwnd_u32, allow_browser, None);
    let now = Instant::now();
    for &(rh, _, _) in &surfaces {
        let is_webview = is_webview_render_hwnd(rh);
        let bus_seqs = super::reactive_bus::hwnd_seqs(rh);
        let (skip_known_empty, _) =
            inspect_render_surface_probe_state_with_context(rh, is_webview, 0, bus_seqs);
        let should_send = if skip_known_empty && !force_rewake {
            false
        } else if force_rewake {
            true
        } else {
            let cache = RENDER_WOKEN.lock().unwrap_or_else(|p| p.into_inner());
            cache
                .get(&rh)
                .is_none_or(|&t| now.saturating_duration_since(t) >= ACCESSIBILITY_WAKE_TTL)
        };
        if !should_send {
            continue;
        }
        let r_sys = rh as usize as HWND;
        if r_sys.is_null() || is_window_hung(rh) {
            continue;
        }
        unsafe {
            let mut res: usize = 0;
            let _ = SendMessageTimeoutW(
                r_sys,
                WM_GETOBJECT,
                0,
                OBJID_CLIENT as isize,
                SMTO_ABORTIFHUNG,
                ACCESSIBILITY_WAKE_TIMEOUT_MS,
                &mut res,
            );
        }
        let mut cache = RENDER_WOKEN.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= 128 {
            cache.retain(|_, t| t.elapsed() < ACCESSIBILITY_WAKE_TTL);
        }
        cache.insert(rh, Instant::now());
        any_woken = true;
    }
    (any_woken, surfaces)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiveWindowSummary {
    pub window_id: u32,
    pub app: String,
    pub title: String,
    pub focused: bool,
    pub minimized: bool,
}

/// `<0.5ms` zero-disk Win32 top-level window enumeration for stale-`windowId` error recovery hints.
pub(super) fn fast_open_windows_summary(max_entries: usize) -> Vec<LiveWindowSummary> {
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_APPWINDOW;
    if max_entries == 0 {
        return Vec::new();
    }
    let self_pid = std::process::id();
    let mut out = Vec::with_capacity(max_entries.min(12));
    unsafe {
        let fg = GetForegroundWindow();
        let mut cur = GetTopWindow(null_mut());
        let mut walked = 0usize;
        while !cur.is_null() && walked < 2048 && out.len() < max_entries.saturating_mul(2) {
            walked += 1;
            let wid = cur as usize as u32;
            if IsWindowVisible(cur) != 0 && !is_window_cloaked(wid) {
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                let is_tool = (ex & WS_EX_TOOLWINDOW) != 0 && (ex & WS_EX_APPWINDOW) == 0;
                if !is_tool && (ex & WS_EX_TRANSPARENT) == 0 {
                    if let Some(info) = window_info_fast(wid) {
                        let usable_size = info.minimized || (info.rect.2 > 32 && info.rect.3 > 32);
                        let is_shell_bg = matches!(
                            info.class.as_str(),
                            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                        );
                        if info.pid != self_pid
                            && !is_shell_bg
                            && usable_size
                            && !info.title.trim().is_empty()
                        {
                            out.push(LiveWindowSummary {
                                window_id: wid,
                                app: info.app,
                                title: info.title,
                                focused: cur == fg,
                                minimized: info.minimized,
                            });
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }
    out.sort_by_key(|w| (!w.focused, w.minimized));
    out.truncate(max_entries);
    out
}

/// Pure policy deciding whether bare `dismiss` (no explicit `x/y`) should send `VK_ESCAPE`
/// vs safely no-op when no menu/popup/dialog/overlay is open.
pub(super) fn should_send_escape_for_bare_dismiss(
    has_active_menu_mode: bool,
    fg_is_popup_or_dialog: bool,
    has_open_popup_hwnd: bool,
    snap_had_overlay: bool,
) -> bool {
    has_active_menu_mode || fg_is_popup_or_dialog || has_open_popup_hwnd || snap_had_overlay
}

/// Fast (`<0.05ms`) Win32 inspection of `(has_active_menu_mode, fg_is_popup_or_dialog)` for `hwnd_u32`.
pub(super) fn window_menu_and_popup_state(hwnd_u32: u32) -> (bool, bool) {
    let hwnd = hwnd_u32 as usize as HWND;
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return (false, false);
    }
    unsafe {
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(hwnd, &mut pid);
        let mut has_menu_mode = false;
        if tid != 0 {
            let mut gti: GUITHREADINFO = std::mem::zeroed();
            gti.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(tid, &mut gti) != 0 {
                has_menu_mode = (gti.flags
                    & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE))
                    != 0
                    || !gti.hwndMenuOwner.is_null();
            }
        }
        let cls = read_window_class(hwnd);
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let owner = GetWindow(hwnd, GW_OWNER);
        let has_real_owner = !owner.is_null() && owner != hwnd && IsWindowVisible(owner) != 0 && {
            let mut r = RECT::default();
            GetWindowRect(owner, &mut r) != 0
                && (r.right as i64 - r.left as i64) >= 64
                && (r.bottom as i64 - r.top as i64) >= 64
        };
        let is_popup_cls = is_allowed_popup_class(&cls)
            || cls == "#32770"
            || cls == "Credential Dialog Xaml Host"
            || cls.contains("Popup")
            || cls.contains("DropDown")
            || cls.to_ascii_lowercase().contains("menu");
        let is_popup_tool = (style & WS_POPUP) != 0 && (ex & WS_EX_TOOLWINDOW) != 0;
        (has_menu_mode, is_popup_cls || has_real_owner || is_popup_tool)
    }
}

/// Zero-disk foreground window summary (`hwnd`/`pid`/`class`/`app`/`exe`/`title`) safe for async threads (`J9.3`).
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

struct RenderSurfaceScan {
    root_rect: RECT,
    client_area: i64,
    visited: usize,
    max_child_area: i64,
    best_child: Option<(HWND, u8, i64)>,
}

/// Inspects `root_hwnd`'s client area and visible child HWNDs via `EnumChildWindows` (bounded to 96 children).
/// Returns `(client_area, max_child_area, best_render_child)` so ANY framework hosting a large render
/// child surface (`>= 25%` of client area) or known render widget class is discovered universally.
unsafe fn inspect_accessibility_render_surface(root_hwnd: HWND) -> (i64, i64, Option<HWND>) {
    if root_hwnd.is_null() {
        return (0, 0, None);
    }
    let mut root_rect = RECT::default();
    let _ = GetWindowRect(root_hwnd, &mut root_rect);
    let mut cr = RECT::default();
    let client_area = if GetClientRect(root_hwnd, &mut cr) != 0
        && cr.right > cr.left
        && cr.bottom > cr.top
    {
        (cr.right as i64 - cr.left as i64).saturating_mul(cr.bottom as i64 - cr.top as i64)
    } else {
        (root_rect.right as i64 - root_rect.left as i64)
            .max(0)
            .saturating_mul((root_rect.bottom as i64 - root_rect.top as i64).max(0))
    };

    unsafe extern "system" fn enum_child_proc(child: HWND, lparam: LPARAM) -> BOOL {
        let scan = &mut *(lparam as *mut RenderSurfaceScan);
        scan.visited += 1;
        if scan.visited > 96 {
            return 0;
        }
        if IsWindowVisible(child) == 0 || IsHungAppWindow(child) != 0 {
            return 1;
        }
        let mut r = RECT::default();
        if GetWindowRect(child, &mut r) == 0 {
            return 1;
        }
        let raw_w = r.right as i64 - r.left as i64;
        let raw_h = r.bottom as i64 - r.top as i64;
        if raw_w <= 32 || raw_h <= 32 {
            return 1;
        }
        let area = if scan.root_rect.right > scan.root_rect.left
            && scan.root_rect.bottom > scan.root_rect.top
        {
            let il = r.left.max(scan.root_rect.left) as i64;
            let it = r.top.max(scan.root_rect.top) as i64;
            let ir = r.right.min(scan.root_rect.right) as i64;
            let ib = r.bottom.min(scan.root_rect.bottom) as i64;
            (ir - il).max(0) * (ib - it).max(0)
        } else {
            raw_w * raw_h
        };
        if area <= 0 {
            return 1;
        }
        if area > scan.max_child_area {
            scan.max_child_area = area;
        }
        let cls = read_window_class(child);
        let prio = accessibility_render_child_priority(&cls);
        if prio > 0 || has_large_render_child_area(scan.client_area, area) {
            // Prefer higher framework leaf priority first, then larger area; on equal `(prio, area)`,
            // `>=` selects the deeper/inner child surface enumerated after its wrapper container!
            let replace = scan
                .best_child
                .as_ref()
                .is_none_or(|(_, bp, ba)| (prio, area) >= (*bp, *ba));
            if replace {
                scan.best_child = Some((child, prio, area));
            }
        }
        1
    }

    let mut scan = RenderSurfaceScan {
        root_rect,
        client_area,
        visited: 0,
        max_child_area: 0,
        best_child: None,
    };
    let _ = EnumChildWindows(
        root_hwnd,
        Some(enum_child_proc),
        (&mut scan as *mut RenderSurfaceScan) as LPARAM,
    );
    (
        scan.client_area,
        scan.max_child_area,
        scan.best_child.map(|(h, _, _)| h),
    )
}

/// Strictly matches `Chrome_RenderWidgetHostHWND` for browser viewport screen rectangle calculation.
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
            let cls = read_window_class(child);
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

/// `<0.2ms` Win32 Per-Monitor DPI v2 lookup of Chrome's viewport screen rectangle `[sx, sy, pw, ph, dpi]`.
/// Prioritizes `Chrome_RenderWidgetHostHWND` when materialized, with DPI-scaled client-rect fallback for Aura.
pub(super) fn browser_render_widget_screen_rect(
    browser_pid: Option<u32>,
    title_hint: Option<&str>,
) -> Option<[i32; 5]> {
    let hint_low = title_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    unsafe {
        let prev_dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = (|| -> Option<[i32; 5]> {
            let fg = GetForegroundWindow();
            let mut cur = GetTopWindow(null_mut());
            let mut best: Option<(i32, HWND)> = None;
            for z in 0..128i32 {
                if cur.is_null() {
                    break;
                }
                if IsWindowVisible(cur) != 0
                    && IsIconic(cur) == 0
                    && !is_window_cloaked(cur as usize as u32)
                {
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
            // Windowless Aura fallback: map client rect to physical screen coordinates and subtract top chrome (~87 DIP).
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
                    return Some([origin.x, origin.y, cw, ch, dpi]);
                }
            }
            None
        })();
        if !prev_dpi.is_null() {
            SetThreadDpiAwarenessContext(prev_dpi);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_order_blocks_higher_privilege_and_ppl_targets() {
        assert!(check_integrity_order(0x2000, false, Some(0x2000), Some(false), false).is_ok());
        assert!(check_integrity_order(0x3000, true, Some(0x2000), Some(false), false).is_ok());
        assert!(check_integrity_order(0x3000, true, Some(0x3000), Some(true), false).is_ok());
        let err =
            check_integrity_order(0x2000, false, Some(0x3000), Some(true), false).unwrap_err();
        assert!(err.contains("UIPI") && err.contains("管理员"), "{err}");
        assert!(check_integrity_order(0x2000, false, Some(0x4000), Some(true), false).is_err());
        let denied = check_integrity_order(0x2000, false, None, None, true).unwrap_err();
        assert!(denied.contains("UIPI"), "{denied}");
        let ppl = check_integrity_order(0x3000, true, None, None, true).unwrap_err();
        assert!(ppl.contains("PPL") && ppl.contains("系统受保护"), "{ppl}");
    }

    #[test]
    fn point_target_policy_strictly_blocks_nova_self_pid_and_foreign_occluders() {
        // Clicking Nova's own main window (even without expected_pid!) must be blocked (`J4.1`).
        let self_err = evaluate_point_target_policy(
            120,
            80,
            4242,
            4242,
            4242,
            false,
            None,
            "Chrome_WidgetWin_1",
            "Nova",
        )
        .unwrap_err();
        assert!(self_err.contains("Nova"), "{self_err}");

        // Transparent/capture-excluded overlay (agent-glow) is never treated as a self-UI block.
        assert!(evaluate_point_target_policy(
            120,
            80,
            4242,
            4242,
            4242,
            true,
            None,
            "Chrome_WidgetWin_1",
            "agent-glow",
        )
        .is_ok());

        // Win11 WinUI 3 `PopupWindowSiteBridge` is whitelisted as a native flyout (`J10.2`).
        assert!(evaluate_point_target_policy(
            300,
            200,
            4242,
            9000,
            9000,
            false,
            Some(8000),
            "Microsoft.UI.Content.PopupWindowSiteBridge",
            "Menu",
        )
        .is_ok());

        // Unrelated foreign window occluding target PID is blocked.
        let occ = evaluate_point_target_policy(
            300,
            200,
            4242,
            9999,
            9999,
            false,
            Some(8000),
            "WeChatMainWndForPC",
            "微信",
        )
        .unwrap_err();
        assert!(occ.contains("遮挡"), "{occ}");
    }

    #[test]
    fn dual_key_app_match_browser_stem_and_physical_bounds_work() {
        assert_eq!(
            app_match_keys("企业微信", "WXWork"),
            vec![
                "企业微信".to_string(),
                "WXWork".to_string(),
                "WXWork.exe".to_string()
            ]
        );
        assert!(is_browser_exe_stem("chrome") && is_browser_exe_stem("msedge"));
        assert!(!is_browser_exe_stem("Code") && !is_browser_exe_stem("WXWork"));
        assert!(is_allowed_popup_class(
            "Microsoft.UI.Content.PopupWindowSiteBridge"
        ));

        let (_vx, _vy, vw, vh) = physical_virtual_screen_bounds();
        assert!(vw > 0 && vh > 0);
    }

    #[test]
    fn session_733072b5_woken_cache_key_re_wakes_on_cross_process_render_widget_swap() {
        let t0 = Instant::now();
        let mut cache: HashMap<(u32, usize), Instant> = HashMap::new();
        // L25 (`05:00:42.9`): top-level Chrome `134876` on `"新标签页 - Google Chrome"` wakes child `0x20550`
        // (and also cover startup case where no render child existed yet so `target == 134876`).
        cache.insert(woken_cache_key(134876, 134876), t0);
        cache.insert(woken_cache_key(134876, 0x20550), t0);

        let t_8_6s = t0 + Duration::from_millis(8600);
        // Same render widget within 10s TTL stays cached.
        assert!(!should_wake_chromium_target(&cache, 134876, 0x20550, t_8_6s));
        // L27 (`05:00:51.5`, 8.6s < 10s!): cross-process navigation to `chrome://extensions`
        // spawns a new `Chrome_RenderWidgetHostHWND` (`0x30880`) under the same top-level `134876` — MUST wake!
        assert!(should_wake_chromium_target(&cache, 134876, 0x30880, t_8_6s));
        // After TTL >= 10s, even the same render widget wakes again if needed.
        assert!(should_wake_chromium_target(
            &cache,
            134876,
            0x20550,
            t0 + ACCESSIBILITY_WAKE_TTL
        ));
    }

    #[test]
    fn universal_render_surface_wake_replaces_per_app_whitelists_and_guards_browsers() {
        // 1. Known lazy AX UI frameworks wake on pre-pass (`initial_body_uia = None`) regardless of app exe name.
        for (cls, exe) in [
            ("Chrome_WidgetWin_1", "Code"),
            ("Qt51514QWindowIcon", "AnyQtClient"),
            ("CefBrowserWindow", "AnyCefHost"),
            ("FLUTTER_RUNNER_WIN32_WINDOW", "AnyFlutterApp"),
            ("DirectUIHWND", "AnyDirectUIApp"),
            ("HwndWrapper[MyWpfApp;;1234]", "MyWpfApp"),
        ] {
            assert!(
                should_wake_accessibility_window(cls, exe, false, false, 800_000, 0, None),
                "framework class `{cls}` must be eligible without per-app exe whitelist"
            );
        }

        // 2. Arbitrary unknown host class with a large visible child render HWND (`>= 25%` of client area)
        //    wakes universally without needing any class or exe whitelist!
        assert!(should_wake_accessibility_window(
            "CustomProprietaryMainWnd",
            "unknown_client",
            false,
            false,
            1000 * 800,
            500 * 400, // exactly 25% of client area
            None,
        ));
        assert!(!should_wake_accessibility_window(
            "CustomProprietaryMainWnd",
            "unknown_client",
            false,
            false,
            1000 * 800,
            499 * 400, // < 25% of client area and initial_body_uia = None
            None,
        ));

        // 3. Single-HWND custom DirectUI / Skia canvas window with 0 child HWNDs wakes reactively
        //    when the initial UIA pass yields `body_uia < 3`, and stays quiet when `body_uia >= 3`.
        assert!(should_wake_accessibility_window(
            "CustomSingleHwndCanvas",
            "custom_canvas",
            false,
            false,
            1000 * 800,
            0,
            Some(0),
        ));
        assert!(should_wake_accessibility_window(
            "CustomSingleHwndCanvas",
            "custom_canvas",
            false,
            false,
            1000 * 800,
            0,
            Some(2),
        ));
        assert!(!should_wake_accessibility_window(
            "CabinetWClass",
            "explorer",
            false,
            false,
            1000 * 800,
            100 * 100,
            Some(12),
        ));

        // 4. Hung windows NEVER block on `WM_GETOBJECT`, and connected browsers (`allow_browser = false`)
        //    stay strictly excluded even with `Chrome_WidgetWin_1`, large child surface, or `body_uia == 0`.
        assert!(!should_wake_accessibility_window(
            "Chrome_WidgetWin_1",
            "Code",
            false,
            true,
            800_000,
            700_000,
            Some(0),
        ));
        assert!(!should_wake_accessibility_window(
            "Chrome_WidgetWin_1",
            "chrome",
            false,
            false,
            800_000,
            700_000,
            Some(0),
        ));
        assert!(should_wake_accessibility_window(
            "Chrome_WidgetWin_1",
            "chrome",
            true,
            false,
            800_000,
            700_000,
            None,
        ));

        // 5. Render child priority: leaf surfaces outrank wrapper surfaces; bare dismiss guard protects clean main windows.
        assert_eq!(
            accessibility_render_child_priority("Chrome_RenderWidgetHostHWND"),
            2
        );
        assert_eq!(
            accessibility_render_child_priority("MMUIRenderSubWindowHW"),
            2
        );
        assert_eq!(accessibility_render_child_priority("FLUTTERVIEW"), 2);
        assert_eq!(accessibility_render_child_priority("CefBrowserWindow"), 1);
        assert_eq!(
            accessibility_render_child_priority("Qt51514QWindowIcon"),
            1
        );
        assert_eq!(
            accessibility_render_child_priority("Qt652QWindowOwnDCIcon"),
            1
        );
        assert_eq!(
            accessibility_render_child_priority("Chrome_WidgetWin_1"),
            0
        );
        assert_eq!(accessibility_render_child_priority("Static"), 0);

        assert!(is_allowed_popup_class("Qt51514QWindowPopupDropShadowSaveBits"));
        assert!(is_allowed_popup_class("Qt51514QWindowToolSaveBits"));
        assert!(!is_allowed_popup_class("Qt51514QWindowIcon"));

        let mon = Some((0, 0, 2880, 1800));
        let main_wx = Some((169, 108, 1758, 1279));
        // WeChat Qt5 emoji flyout (`ToolSaveBits` / `Popup` / `WS_POPUP`, ~24% of main window) -> `Some("popup")`
        assert_eq!(
            classify_popup_overlay_candidate(
                "Qt51514QWindowToolSaveBits",
                WS_POPUP,
                0,
                false,
                (374, 329, 932, 954),
                main_wx,
                mon,
            ),
            Some("popup")
        );
        assert_eq!(
            classify_popup_overlay_candidate(
                "#32768",
                WS_POPUP,
                0,
                false,
                (400, 400, 240, 320),
                None,
                mon,
            ),
            Some("menu")
        );
        assert_eq!(
            classify_popup_overlay_candidate(
                "Microsoft.UI.Content.PopupWindowSiteBridge",
                WS_POPUP,
                0,
                false,
                (500, 300, 320, 420),
                None,
                mon,
            ),
            Some("popup")
        );
        // Same-PID owned/WS_POPUP flyout covering <75% of parent main window -> `Some("popup")`
        assert_eq!(
            classify_popup_overlay_candidate(
                "EmotionWnd",
                WS_POPUP,
                0,
                true,
                (374, 329, 932, 954),
                main_wx,
                mon,
            ),
            Some("popup")
        );
        // Normal unowned non-popup sibling window (e.g. 2nd Explorer/Chrome window) -> `None`!
        assert_eq!(
            classify_popup_overlay_candidate(
                "Chrome_WidgetWin_1",
                0,
                0,
                false,
                (200, 200, 800, 600),
                Some((0, 0, 1920, 1080)),
                mon,
            ),
            None
        );
        // Fullscreen borderless `WS_POPUP` window (>=75% of monitor) -> `None`!
        assert_eq!(
            classify_popup_overlay_candidate(
                "EmotionWnd",
                WS_POPUP,
                0,
                true,
                (0, 0, 2880, 1800),
                Some((0, 0, 2880, 1800)),
                mon,
            ),
            None
        );

        assert!(!should_send_escape_for_bare_dismiss(false, false, false, false));
        assert!(should_send_escape_for_bare_dismiss(true, false, false, false));
        assert!(should_send_escape_for_bare_dismiss(false, true, false, false));
        assert!(should_send_escape_for_bare_dismiss(false, false, true, false));
        assert!(should_send_escape_for_bare_dismiss(false, false, false, true));

        // 6. Outer-popup containment (`>= 80%`), hosted render surface detection (`>= 12%`), and `<2ms` open-window summary:
        // Inner WebView `5178498` (`[172, 232, 437, 327]`) inside outer popup `6164484` (`[149, 143, 484, 485]`) -> 100% contained!
        assert!(is_inner_rect_mostly_contained(
            (149, 143, 484, 485),
            (172, 232, 437, 327)
        ));
        assert!(!is_inner_rect_mostly_contained(
            (172, 232, 437, 327),
            (149, 143, 484, 485)
        ));
        assert!(!is_inner_rect_mostly_contained(
            (100, 100, 300, 300),
            (320, 100, 300, 300)
        ));

        assert!(is_hosted_render_class("Chrome_RenderWidgetHostHWND"));
        assert!(is_hosted_render_class("CefBrowserWindow"));
        assert!(is_hosted_render_class("Chrome_WidgetWin_0"));
        assert!(is_hosted_render_class("Intermediate D3D Window"));
        assert!(is_hosted_render_class("MMUIRenderSubWindowHW"));
        assert!(!is_hosted_render_class("Static"));

        assert!(has_hosted_render_area_12pct(
            484 * 485,
            437 * 327
        ));
        assert!(!has_hosted_render_area_12pct(
            484 * 485,
            40 * 24
        ));

        let t0 = std::time::Instant::now();
        let live_wins = fast_open_windows_summary(8);
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(25),
            "fast_open_windows_summary must stay sub-millisecond/fast without screenshots: {:?}",
            t0.elapsed()
        );
        assert!(live_wins.len() <= 8);
        assert!(live_wins.iter().all(|w| w.window_id != 0));

        // 7. Focused 0-UIA frameless/untitled smaller same-PID popup (`4853338` over `855782`) MUST classify as `"popup"`
        //    even without `WS_POPUP`/`WS_EX_TOOLWINDOW`/`GW_OWNER`, whereas normal titled sibling windows stay `None`!
        assert_eq!(
            classify_popup_overlay_candidate_with_focus(
                "Qt51514QWindowIcon",
                0,
                0,
                false,
                true,
                true,
                (316, 303, 1027, 1030),
                main_wx,
                mon,
            ),
            Some("popup")
        );
        // Normal titled secondary window with `WS_CAPTION` must NOT be classified as a popup even when focused.
        assert_eq!(
            classify_popup_overlay_candidate_with_focus(
                "Chrome_WidgetWin_1",
                WS_CAPTION,
                0,
                false,
                true,
                false,
                (200, 200, 800, 600),
                Some((0, 0, 1920, 1080)),
                mon,
            ),
            None
        );

        // 8. Cold-AX render-surface probe TTL (`10s`):
        //    - Fresh HWND: `(skip_walk=false, allow_cold_retry=true)`
        //    - Known-empty DirectUI HWND (`MMUIRenderSubWindowHW`): `(skip_walk=true, allow_cold_retry=false)` within 10s
        //    - Active WebView HWND (`5178498`, yielded items): `(skip_walk=false, allow_cold_retry=false)` within 10s
        //    - Expired (>10s): re-probed cleanly!
        let mut probe_cache = HashMap::new();
        let now = Instant::now();
        let ttl = Duration::from_secs(10);
        assert_eq!(render_surface_probe_policy(&probe_cache, 101, now, ttl), (false, true));
        probe_cache.insert(101, (now, false)); // DirectUI empty surface
        probe_cache.insert(202, (now, true)); // Hosted WebView with items
        assert_eq!(
            render_surface_probe_policy(&probe_cache, 101, now + Duration::from_secs(2), ttl),
            (true, false)
        );
        assert_eq!(
            render_surface_probe_policy(&probe_cache, 202, now + Duration::from_secs(2), ttl),
            (false, false)
        );
        assert_eq!(
            render_surface_probe_policy(&probe_cache, 101, now + Duration::from_secs(11), ttl),
            (false, true)
        );

        // 9. Newly mounted WebView & focused UIA_Document/URL transition re-probe policy +
        //    cross-PID hosted WebView occluder/click exclusion:
        assert!(is_webview_render_class("Chrome_RenderWidgetHostHWND"));
        assert!(is_webview_render_class("Chrome_WidgetWin_1"));
        assert!(is_webview_render_class("CefBrowserWindow"));
        assert!(is_webview_render_class("XWebWidget"));
        assert!(!is_webview_render_class("MMUIRenderSubWindowHW"));
        assert!(!is_webview_render_class("DirectUIHWND"));

        let mut probe_ex = HashMap::new();
        // L10: popup render HWND `986342` probed empty before clicking 🔍 (`doc_sig = 0`)
        probe_ex.insert(
            986342,
            RenderProbeEntry {
                probed_at: now,
                yielded_items: false,
                doc_sig: 0,
                bus_seqs: (1, 1),
            },
        );
        // Same non-WebView HWND with unchanged doc_sig stays fast-skipped `(true, false)`:
        assert_eq!(
            render_surface_probe_policy_ex(
                &probe_ex,
                986342,
                false,
                0,
                (1, 1),
                now + Duration::from_secs(2),
                ttl,
            ),
            (true, false)
        );
        // L12: user clicks 🔍 -> `UIA_Document "表情搜索"` (`doc_sig = 0x5EA1`) mounts inside popup!
        // MUST immediately re-probe (`skip_walk=false, allow_cold_retry=true`) despite < 10s TTL!
        assert_eq!(
            render_surface_probe_policy_ex(
                &probe_ex,
                986342,
                false,
                0x5EA1,
                (1, 1),
                now + Duration::from_secs(2),
                ttl,
            ),
            (false, true)
        );
        // Newly mounted child WebView HWND (`5178498`) is fresh -> `(false, true)` immediately:
        assert_eq!(
            render_surface_probe_policy_ex(
                &probe_ex,
                5178498,
                true,
                0x5EA1,
                (0, 0),
                now + Duration::from_secs(2),
                ttl,
            ),
            (false, true)
        );
        // Blank WebView (`5178498`, `is_webview_class = true`) probed empty at L12 MUST NOT be
        // suppressed for 10s (`skip_walk = false`), and re-enables cold retry when `bus_seqs` mutates!
        probe_ex.insert(
            5178498,
            RenderProbeEntry {
                probed_at: now + Duration::from_secs(2),
                yielded_items: false,
                doc_sig: 0x5EA1,
                bus_seqs: (1, 1),
            },
        );
        assert_eq!(
            render_surface_probe_policy_ex(
                &probe_ex,
                5178498,
                true,
                0x5EA1,
                (1, 1),
                now + Duration::from_secs(4),
                ttl,
            ),
            (false, false)
        );
        assert_eq!(
            render_surface_probe_policy_ex(
                &probe_ex,
                5178498,
                true,
                0x5EA1,
                (2, 1),
                now + Duration::from_secs(4),
                ttl,
            ),
            (false, true)
        );

        // Cross-PID hosted WebView (`WeChatAppEx.exe` PID 38332 hosted inside Weixin PID 27028)
        // must NEVER be treated as a foreign occluder or blocked by `check_point_target`!
        assert!(!is_foreign_occluder_window(38332, 27028, 9999, true, false, false));
        assert!(!is_foreign_occluder_window(38332, 27028, 9999, false, true, false));
        assert!(!is_foreign_occluder_window(38332, 27028, 9999, false, false, true));
        assert!(is_foreign_occluder_window(55555, 27028, 9999, false, false, false));
        assert!(evaluate_point_target_policy_with_owner(
            209,
            304,
            9999,
            38332,
            38332,
            false,
            Some(27028),
            true,
            "Chrome_WidgetWin_0",
            "WeChatAppEx",
        )
        .is_ok());
        assert!(evaluate_point_target_policy_with_owner(
            209,
            304,
            9999,
            55555,
            55555,
            false,
            Some(27028),
            false,
            "Notepad",
            "Notepad",
        )
        .is_err());
    }
}
