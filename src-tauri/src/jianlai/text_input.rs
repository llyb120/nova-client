//! Windows text transport: paste the whole text once via delayed rendering, falling back to
//! `KEYEVENTF_UNICODE` (`VK_PACKET`) strictly for terminals, password fields, and security dialogs
//! when they ignore paste within the fast ack window (surrogate-pair-safe chunking).
//! The text is offered by delayed rendering so the target asking for it is a real paste
//! acknowledgement, and the user's clipboard is restored afterwards with privacy flags set.
//! R3 upgrades (`J5.3, J8.3`):
//! - Resolves child `Windows.UI.Core.CoreWindow` focus for UWP `ApplicationFrameWindow` and accepts
//!   `ConsoleWindowClass` / `Credential Dialog Xaml Host` active windows when `hwndFocus` is null;
//! - Fast 180ms paste-ack + `KEYEVENTF_UNICODE` fallback (<= 1024 chars, surrogate-pair safe) for
//!   terminals, password fields, and `Credential Dialog Xaml Host` (Windows Security / WebAuthn PIN),
//!   while general inputs use a 1200ms paste-ack and report an honest unread-paste error on timeout;
//! - Scopes 150ms `PASTE_GRACE` strictly to async multi-read IM clients (WeCom/WeChat/Feishu/DingTalk/QQ),
//!   using 20ms for standard Win32/UWP/Terminal/Browser/IDE controls;
//! - Soft-continues on post-ack focus shifts during grace (e.g. autocomplete popups / OTP auto-advance).
use enigo::{Direction, Enigo, Key, Keyboard};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{GetLastError, GlobalFree, SetLastError, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{CopyEnhMetaFileW, DeleteEnhMetaFile},
    System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE, VK_RETURN, VK_TAB,
        },
        WindowsAndMessaging::*,
    },
};

type Result<T> = std::result::Result<T, String>;
const MAX_BYTES: usize = 256 * 1024 * 1024;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const PASTE_ACK: Duration = Duration::from_millis(1200);
const TERMINAL_PASTE_ACK: Duration = Duration::from_millis(180);
const PASTE_GRACE_ASYNC: Duration = Duration::from_millis(150);
const PASTE_GRACE_FAST: Duration = Duration::from_millis(20);
const SETTLE_LISTENER_BASE: Duration = Duration::from_millis(6);
const SETTLE_LISTENER_CAP: Duration = Duration::from_millis(120);
const TERMINAL_UNICODE_FALLBACK_MAX_CHARS: usize = 1024;
const UNICODE_SEND_CHUNK_LEN: usize = 64;

#[inline]
fn should_use_unicode_fallback(is_terminal_or_secret: bool, char_count: usize) -> bool {
    is_terminal_or_secret && char_count > 0 && char_count <= TERMINAL_UNICODE_FALLBACK_MAX_CHARS
}

#[inline]
fn should_abort_on_grace_focus_shift(rendered_ack: bool) -> bool {
    !rendered_ack
}

thread_local! {
    static PENDING: RefCell<Option<Memory>> = const { RefCell::new(None) };
    static RENDERED: Cell<bool> = const { Cell::new(false) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static LAST_REFUSED: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn skipped(format: u32) -> bool {
    matches!(format, 2 | 3 | 9 | 0x80..=0x8F | 0x300..=0x3FF)
}
fn payload(text: &str) -> Result<Vec<u8>> {
    if text.contains('\0') || text.chars().count() > 10_000 {
        return Err("文本过长或含NUL".into());
    }
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    Ok(normalized
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect())
}
fn os_error(context: &str) -> String {
    format!("{context}（Windows {}）", unsafe { GetLastError() })
}
fn pump() {
    let mut message: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_RENDERFORMAT && wparam as u32 == CF_UNICODETEXT {
        if !ARMED.with(Cell::get) {
            LAST_REFUSED.with(|last| last.set(Some(Instant::now())));
            return 0;
        }
        if let Some(mut text) = PENDING.with(|pending| pending.borrow_mut().take()) {
            if text.transfer(CF_UNICODETEXT).is_ok() {
                RENDERED.with(|rendered| rendered.set(true));
            }
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct Owner(HWND);
impl Owner {
    fn new() -> Result<Self> {
        let class = "NovaJianlaiClipboardOwner\0"
            .encode_utf16()
            .collect::<Vec<_>>();
        let instance = unsafe { GetModuleHandleW(null()) };
        let mut window_class: WNDCLASSW = unsafe { std::mem::zeroed() };
        window_class.lpfnWndProc = Some(owner_proc);
        window_class.hInstance = instance;
        window_class.lpszClassName = class.as_ptr();
        if unsafe { RegisterClassW(&window_class) } == 0 && unsafe { GetLastError() } != 1410 {
            return Err(os_error("无法注册剪贴板暂存窗口"));
        }
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            Err(os_error("无法创建剪贴板暂存窗口"))
        } else {
            Ok(Self(hwnd))
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}
struct Open;
impl Open {
    fn new(owner: HWND) -> Result<Self> {
        for attempt in 0..50 {
            if super::is_cancelled() {
                return Err(super::CANCELLED.into());
            }
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Self);
            }
            if attempt < 49 {
                pump();
                sleep(Duration::from_millis(10));
            }
        }
        Err(os_error("剪贴板忙，无法暂存/恢复"))
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
struct Memory {
    handle: HGLOBAL,
    emf: bool,
}
impl Memory {
    fn copy(bytes: &[u8]) -> Result<Self> {
        let memory = Self {
            handle: unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) },
            emf: false,
        };
        if memory.handle.is_null() {
            return Err(os_error("无法分配剪贴板备份"));
        }
        let target = unsafe { GlobalLock(memory.handle) };
        if target.is_null() {
            return Err(os_error("无法锁定剪贴板备份"));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
            GlobalUnlock(memory.handle);
        }
        Ok(memory)
    }
    fn emf(source: HGLOBAL) -> Result<Self> {
        let handle = unsafe { CopyEnhMetaFileW(source, null()) };
        if handle.is_null() {
            Err(os_error("无法备份剪贴板图元"))
        } else {
            Ok(Self { handle, emf: true })
        }
    }
    fn transfer(&mut self, format: u32) -> Result<()> {
        if unsafe { SetClipboardData(format, self.handle) }.is_null() {
            return Err(os_error("设置剪贴板格式失败"));
        }
        self.handle = null_mut();
        Ok(())
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        unsafe {
            if self.emf {
                DeleteEnhMetaFile(self.handle);
            } else {
                GlobalFree(self.handle);
            }
        }
    }
}

struct Swap {
    owner: HWND,
    backup: Vec<(u32, Memory)>,
    staged: bool,
    restoring: bool,
}
impl Swap {
    fn privacy_handles() -> Result<Vec<(u32, Memory)>> {
        let mut privacy = Vec::new();
        for name in [
            "CanIncludeInClipboardHistory",
            "CanUploadToCloudClipboard",
            "ExcludeClipboardContentFromMonitorProcessing",
        ] {
            let wide = name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
            if format == 0 {
                return Err(os_error("无法关闭临时输入的剪贴板历史同步"));
            }
            privacy.push((format, Memory::copy(&0u32.to_le_bytes())?));
        }
        Ok(privacy)
    }
    fn capture_backup(owner: HWND, reserve: usize) -> Result<Self> {
        let _locked = Open::new(owner)?;
        let mut formats = Vec::new();
        let mut format = 0;
        loop {
            unsafe {
                SetLastError(0);
            }
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                if unsafe { GetLastError() } != 0 {
                    return Err(os_error("无法枚举剪贴板"));
                }
                break;
            }
            if formats.len() == 256 {
                return Err("剪贴板格式过多，无法暂存".into());
            }
            if !skipped(format) {
                formats.push(format);
            }
        }
        let mut swap = Self {
            owner,
            backup: Vec::new(),
            staged: false,
            restoring: false,
        };
        let mut total = reserve;
        for format in formats {
            let source = unsafe { GetClipboardData(format) };
            if source.is_null() {
                continue;
            }
            if format == CF_ENHMETAFILE {
                swap.backup.push((format, Memory::emf(source)?));
                continue;
            }
            let size = unsafe { GlobalSize(source) };
            if size == 0 {
                continue;
            }
            if size > MAX_BYTES.saturating_sub(total) {
                return Err("剪贴板内容超过256MiB，无法暂存".into());
            }
            total += size;
            let source_ptr = unsafe { GlobalLock(source) };
            if source_ptr.is_null() {
                continue;
            }
            let copied =
                Memory::copy(unsafe { std::slice::from_raw_parts(source_ptr.cast::<u8>(), size) });
            unsafe {
                GlobalUnlock(source);
            }
            swap.backup.push((format, copied?));
        }
        Ok(swap)
    }
    fn offer(&mut self, bytes: &[u8]) -> Result<()> {
        let text = Memory::copy(bytes)?;
        let mut privacy = Self::privacy_handles()?;
        let locked = Open::new(self.owner)?;
        if self.staged && !self.owned() {
            return Err("剪贴板已被其他程序改写，停止粘贴".into());
        }
        if unsafe { EmptyClipboard() } == 0 {
            return Err(os_error("无法暂存剪贴板"));
        }
        self.staged = true;
        RENDERED.with(|rendered| rendered.set(false));
        ARMED.with(|armed| armed.set(false));
        LAST_REFUSED.with(|last| last.set(None));
        PENDING.with(|pending| *pending.borrow_mut() = Some(text));
        let written = privacy
            .iter_mut()
            .try_for_each(|(format, memory)| memory.transfer(*format))
            .and_then(|_| {
                unsafe {
                    SetLastError(0);
                    SetClipboardData(CF_UNICODETEXT, null_mut());
                }
                if unsafe { GetLastError() } != 0 {
                    Err(os_error("设置剪贴板格式失败"))
                } else {
                    Ok(())
                }
            });
        drop(locked);
        if let Err(error) = written {
            let restored = self.restore();
            return Err(match restored {
                Ok(()) => error,
                Err(restore) => format!("{error}；{restore}"),
            });
        }
        Ok(())
    }
    fn stage(owner: HWND, bytes: &[u8]) -> Result<Self> {
        let mut swap = Self::capture_backup(owner, bytes.len())?;
        swap.offer(bytes)?;
        Ok(swap)
    }
    fn owned(&self) -> bool {
        (unsafe { GetClipboardOwner() }) == self.owner
    }
    fn restore(&mut self) -> Result<()> {
        PENDING.with(|pending| pending.borrow_mut().take());
        if !self.staged {
            return Ok(());
        }
        let _locked = Open::new(self.owner)?;
        if !self.owned() {
            self.staged = false;
            return Ok(());
        }
        if !self.restoring {
            if unsafe { EmptyClipboard() } == 0 {
                return Err(os_error("剪贴板恢复失败，无法清理临时内容"));
            }
            self.restoring = true;
        }
        for (format, memory) in &mut self.backup {
            if memory.handle.is_null() {
                continue;
            }
            memory
                .transfer(*format)
                .map_err(|error| format!("剪贴板恢复失败：{error}"))?;
        }
        self.staged = false;
        Ok(())
    }
}
impl Drop for Swap {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("[jianlai] {error}");
        }
    }
}

fn modifiers_released() -> Result<()> {
    for attempt in 0..12 {
        let held = [0x11, 0x10, 0x12, 0x5B, 0x5C]
            .iter()
            .any(|key| unsafe { GetAsyncKeyState(*key) } < 0);
        if !held {
            return Ok(());
        }
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        if attempt < 11 {
            sleep(Duration::from_millis(10));
        }
    }
    Err("Ctrl/Shift/Alt/Win仍被按下，请松开后再输入".into())
}

fn build_unicode_fallback_inputs(text: &str) -> Vec<INPUT> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let units: Vec<u16> = normalized.encode_utf16().collect();
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for code in units {
        let mut down = INPUT {
            r#type: INPUT_KEYBOARD,
            ..Default::default()
        };
        let mut up = INPUT {
            r#type: INPUT_KEYBOARD,
            ..Default::default()
        };
        if code == b'\n' as u16 || code == b'\t' as u16 {
            let vk = if code == b'\n' as u16 {
                VK_RETURN
            } else {
                VK_TAB
            };
            down.Anonymous.ki = KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: 0,
                time: 0,
                dwExtraInfo: 0,
            };
            up.Anonymous.ki = KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            };
        } else {
            down.Anonymous.ki = KEYBDINPUT {
                wVk: 0,
                wScan: code,
                dwFlags: KEYEVENTF_UNICODE,
                time: 0,
                dwExtraInfo: 0,
            };
            up.Anonymous.ki = KEYBDINPUT {
                wVk: 0,
                wScan: code,
                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            };
        }
        inputs.push(down);
        inputs.push(up);
    }
    inputs
}

#[inline]
fn is_unicode_surrogate_down(input: &INPUT, range: std::ops::RangeInclusive<u16>) -> bool {
    let ki = unsafe { input.Anonymous.ki };
    ki.wVk == 0
        && (ki.dwFlags & KEYEVENTF_UNICODE) != 0
        && (ki.dwFlags & KEYEVENTF_KEYUP) == 0
        && range.contains(&ki.wScan)
}

fn next_unicode_input_chunk_end(inputs: &[INPUT], start: usize, max_chunk: usize) -> usize {
    let cap = max_chunk.max(1);
    let mut end = start.saturating_add(cap).min(inputs.len());
    if end < inputs.len() && (end - start) % 2 == 1 && end - start >= 2 {
        end -= 1;
    }
    if end < inputs.len()
        && end - start >= 4
        && is_unicode_surrogate_down(&inputs[end - 2], 0xD800..=0xDBFF)
        && is_unicode_surrogate_down(&inputs[end], 0xDC00..=0xDFFF)
    {
        end -= 2;
    }
    end
}

fn send_unicode_fallback(text: &str) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let all_inputs = build_unicode_fallback_inputs(text);
    let mut start = 0usize;
    while start < all_inputs.len() {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        let end = next_unicode_input_chunk_end(&all_inputs, start, UNICODE_SEND_CHUNK_LEN);
        let chunk = &all_inputs[start..end];
        let sent = unsafe {
            SendInput(
                chunk.len() as u32,
                chunk.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != chunk.len() {
            return Err(os_error("KEYEVENTF_UNICODE 回退输入失败"));
        }
        start = end;
        if start < all_inputs.len() {
            sleep(Duration::from_millis(4));
        }
    }
    Ok(())
}

pub(super) fn is_security_or_password_classes(fg_class: &str, focus_class: &str, focus_style: u32) -> bool {
    const ES_PASSWORD: u32 = 0x0020;
    if fg_class.eq_ignore_ascii_case("Credential Dialog Xaml Host") {
        return true;
    }
    let fcls = focus_class.to_ascii_lowercase();
    (fcls == "edit" || fcls.contains("richedit") || fcls.contains("password"))
        && ((focus_style & ES_PASSWORD) != 0 || fcls.contains("password"))
}

fn is_password_or_security_edit(fg_hwnd: HWND, hwnd_focus: HWND) -> bool {
    let fg_cls = if fg_hwnd.is_null() {
        String::new()
    } else {
        super::privilege::read_window_class(fg_hwnd)
    };
    let (focus_cls, style) = if hwnd_focus.is_null() {
        (String::new(), 0)
    } else {
        let s = unsafe { GetWindowLongW(hwnd_focus, GWL_STYLE) as u32 };
        (super::privilege::read_window_class(hwnd_focus), s)
    };
    is_security_or_password_classes(&fg_cls, &focus_cls, style)
}

fn send_key_chord(enigo: &mut Enigo, keys: &[Key]) -> Result<()> {
    let pressed = keys
        .iter()
        .try_for_each(|key| enigo.key(*key, Direction::Press).map_err(|e| e.to_string()));
    let mut released = Ok(());
    for key in keys.iter().rev() {
        if let Err(error) = enigo.key(*key, Direction::Release) {
            released = Err(error.to_string());
        }
    }
    pressed?;
    released
}

pub(super) fn verify_focus(expected: Option<(u32, u32)>, target: HWND) -> Result<()> {
    if super::is_cancelled() {
        return Err(super::CANCELLED.into());
    }
    if focus(expected)? != target {
        return Err("输入焦点已改变，停止输入".into());
    }
    Ok(())
}

/// Resolves the focused Win32/UWP/Console window handle (`J8.3`):
/// - Queries `GetGUIThreadInfo` on `fg_hwnd`'s thread first;
/// - If `hwndFocus` is null on UWP `ApplicationFrameWindow`, drills into child `Windows.UI.Core.CoreWindow`'s thread;
/// - Accepts `ConsoleWindowClass`, `CASCADIA_HOSTING_WINDOW_CLASS`, `Credential Dialog Xaml Host`, or `hwndActive` fallback.
pub(super) fn focus(expected: Option<(u32, u32)>) -> Result<HWND> {
    if expected.is_none() {
        return Err("无法确认前台窗口，停止输入".into());
    }
    super::regain(expected)?;
    let fg_hwnd = unsafe { GetForegroundWindow() };
    if fg_hwnd.is_null() || expected.map(|(h, _)| h) != Some(fg_hwnd as usize as u32) {
        return Err("无法确认前台窗口，停止输入".into());
    }
    super::privilege::check_window_writable(fg_hwnd as usize as u32)?;
    let thread = unsafe { GetWindowThreadProcessId(fg_hwnd, null_mut()) };
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    if thread != 0 && unsafe { GetGUIThreadInfo(thread, &mut info) } != 0 && !info.hwndFocus.is_null() {
        return Ok(info.hwndFocus);
    }
    let fg_cls = super::privilege::read_window_class(fg_hwnd);
    if fg_cls == "ApplicationFrameWindow" {
        let core_cls: Vec<u16> = "Windows.UI.Core.CoreWindow\0".encode_utf16().collect();
        let core = unsafe { FindWindowExW(fg_hwnd, null_mut(), core_cls.as_ptr(), null()) };
        if !core.is_null() {
            let core_thread = unsafe { GetWindowThreadProcessId(core, null_mut()) };
            let mut cinfo: GUITHREADINFO = unsafe { std::mem::zeroed() };
            cinfo.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if core_thread != 0
                && unsafe { GetGUIThreadInfo(core_thread, &mut cinfo) } != 0
                && !cinfo.hwndFocus.is_null()
            {
                return Ok(cinfo.hwndFocus);
            }
            return Ok(core);
        }
    }
    if matches!(
        fg_cls.as_str(),
        "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "Credential Dialog Xaml Host"
    ) {
        return Ok(fg_hwnd);
    }
    if !info.hwndActive.is_null() {
        return Ok(info.hwndActive);
    }
    Err("无法确认输入焦点，停止输入".into())
}

fn settle_listeners() -> Result<()> {
    let start = Instant::now();
    loop {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        pump();
        let last = LAST_REFUSED.with(Cell::get);
        let settled = match last {
            Some(last) => last.max(start).elapsed() >= Duration::from_millis(50),
            None => start.elapsed() >= SETTLE_LISTENER_BASE,
        };
        if settled || start.elapsed() >= SETTLE_LISTENER_CAP {
            return Ok(());
        }
        sleep(Duration::from_millis(4));
    }
}
fn wait_for_render(timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        pump();
        if RENDERED.with(Cell::get) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        sleep(Duration::from_millis(4));
    }
}

/// Reuses the clipboard backup and hidden owner window across consecutive `type` actions
/// within one batch, overlapping async paste grace with post-action settle/capture and restoring cleanly.
pub(super) struct BatchClipboard {
    owner: Option<Owner>,
    swap: Option<Swap>,
    grace_until: Option<Instant>,
    last_target: Option<(Option<(u32, u32)>, HWND)>,
    rendered_ack: bool,
}

impl BatchClipboard {
    pub(super) fn new() -> Self {
        Self {
            owner: None,
            swap: None,
            grace_until: None,
            last_target: None,
            rendered_ack: false,
        }
    }
    pub(super) fn active(&self) -> bool {
        self.swap.is_some()
    }
    /// Clears focus verification requirement before post-action observation when focus may legitimately move
    /// (e.g. after pressing `Enter` on `submit=true`), while still waiting out clipboard grace before restore.
    pub(super) fn clear_focus_guard(&mut self) {
        self.last_target = None;
    }
    pub(super) fn wait_grace(&mut self) -> Result<()> {
        let Some(deadline) = self.grace_until.take() else {
            self.rendered_ack = false;
            return Ok(());
        };
        let rendered_ack = std::mem::take(&mut self.rendered_ack);
        while Instant::now() < deadline {
            if super::is_cancelled() {
                return Err(super::CANCELLED.into());
            }
            pump();
            sleep(Duration::from_millis(4));
        }
        let target_info = self.last_target.take();
        if let Some((expected_foreground, expected_target)) = target_info {
            match focus(expected_foreground) {
                Ok(current) if current == expected_target => {}
                Ok(_) if !should_abort_on_grace_focus_shift(rendered_ack) => {
                    // `WM_RENDERFORMAT` was already served: focus shifts during grace usually come from
                    // autocomplete popups or auto-advancing inputs (OTP/date segments), not failed pastes.
                    eprintln!("[jianlai] paste grace: focus shifted after WM_RENDERFORMAT ack; continuing");
                }
                Err(e) if !should_abort_on_grace_focus_shift(rendered_ack) => {
                    eprintln!("[jianlai] paste grace: focus readback skipped after WM_RENDERFORMAT ack ({e}); continuing");
                }
                Ok(_) => {
                    return Err("可能已输入，请核验，勿重放：粘贴期间输入焦点改变".into());
                }
                Err(e) => {
                    return Err(format!("可能已输入，请核验，勿重放：{e}"));
                }
            }
        }
        if self.swap.as_ref().is_some_and(|s| !s.owned()) {
            return Err(
                "可能已输入，请核验，勿重放：粘贴期间剪贴板被其他程序改写，已保留新的剪贴板".into(),
            );
        }
        Ok(())
    }
    pub(super) fn finish(&mut self) -> Result<()> {
        let waited = self.wait_grace();
        let restored = self.swap.take().map_or(Ok(()), |mut s| s.restore());
        self.owner = None;
        match (waited, restored) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(e), Ok(())) => Err(e),
            (Ok(()), Err(e)) => Err(format!("可能已输入，请核验，勿重放：{e}")),
            (Err(e), Err(r)) => Err(format!("{e}；{r}")),
        }
    }
    pub(super) fn paste(
        &mut self,
        enigo: &mut Enigo,
        text: &str,
        expected_foreground: Option<(u32, u32)>,
        target: HWND,
    ) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if let Err(err) = self.wait_grace() {
            let _ = self.finish();
            return Err(err);
        }
        let not_sent = |error| format!("未输入：{error}");
        let bytes = payload(text).map_err(not_sent)?;
        modifiers_released().map_err(not_sent)?;
        verify_focus(expected_foreground, target).map_err(not_sent)?;
        let owner_hwnd = match &self.owner {
            Some(owner) => owner.0,
            None => {
                let owner = Owner::new().map_err(not_sent)?;
                let hwnd = owner.0;
                self.owner = Some(owner);
                hwnd
            }
        };
        match &mut self.swap {
            Some(swap) if swap.owned() => {
                if let Err(error) = swap.offer(&bytes) {
                    let _ = self.swap.take().map(|mut s| s.restore());
                    self.owner = None;
                    return Err(not_sent(error));
                }
            }
            _ => {
                self.swap = None;
                let swap = Swap::stage(owner_hwnd, &bytes).map_err(not_sent)?;
                self.swap = Some(swap);
            }
        }
        let mut attempted = false;
        let mut unread = false;
        let sent = (|| -> Result<()> {
            modifiers_released()?;
            settle_listeners()?;
            if self.swap.as_ref().is_some_and(|s| !s.owned()) {
                return Err("剪贴板已被其他程序改写，停止粘贴".into());
            }
            let fg_hwnd_u32 = expected_foreground.map(|(h, _)| h).unwrap_or(0);
            let fg_hwnd = fg_hwnd_u32 as usize as HWND;
            let term_kind = super::privilege::terminal_paste_kind(fg_hwnd_u32);
            let is_terminal = term_kind != super::privilege::TerminalPasteKind::None;
            let is_pwd_or_sec = is_password_or_security_edit(fg_hwnd, target);

            verify_focus(expected_foreground, target)?;
            attempted = true;
            ARMED.with(|armed| armed.set(true));

            let acknowledged = match term_kind {
                super::privilege::TerminalPasteKind::ClassicConsole => {
                    send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                    let first = wait_for_render(TERMINAL_PASTE_ACK)?;
                    if first {
                        true
                    } else {
                        verify_focus(expected_foreground, target)?;
                        send_key_chord(enigo, &[Key::Control, Key::Shift, Key::Other(0x56)])?;
                        wait_for_render(TERMINAL_PASTE_ACK)?
                    }
                }
                super::privilege::TerminalPasteKind::ModernTerminal => {
                    send_key_chord(enigo, &[Key::Control, Key::Shift, Key::Other(0x56)])?;
                    let first = wait_for_render(TERMINAL_PASTE_ACK)?;
                    if first {
                        true
                    } else {
                        verify_focus(expected_foreground, target)?;
                        send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                        wait_for_render(TERMINAL_PASTE_ACK)?
                    }
                }
                super::privilege::TerminalPasteKind::None => {
                    send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                    wait_for_render(if is_pwd_or_sec {
                        TERMINAL_PASTE_ACK
                    } else {
                        PASTE_ACK
                    })?
                }
            };

            if !acknowledged {
                ARMED.with(|armed| armed.set(false));
                pump();
                if !RENDERED.with(Cell::get) {
                    let is_terminal_or_secret = is_terminal || is_pwd_or_sec;
                    let char_count = text.chars().count();
                    if should_use_unicode_fallback(is_terminal_or_secret, char_count) {
                        PENDING.with(|pending| pending.borrow_mut().take());
                        match focus(expected_foreground) {
                            Ok(cur) if cur == target => {}
                            Ok(_) => {
                                unread = true;
                                return Err("等待粘贴确认期间输入焦点改变，未回退键入".into());
                            }
                            Err(e) => {
                                unread = true;
                                return Err(format!(
                                    "等待粘贴确认期间无法确认焦点，未回退键入：{e}"
                                ));
                            }
                        }
                        send_unicode_fallback(text)?;
                        return Ok(());
                    }
                    unread = true;
                    let ack_ms = if is_terminal_or_secret {
                        TERMINAL_PASTE_ACK.as_millis()
                    } else {
                        PASTE_ACK.as_millis()
                    };
                    if is_terminal_or_secret && char_count > TERMINAL_UNICODE_FALLBACK_MAX_CHARS {
                        return Err(format!(
                            "目标应用未在 {ack_ms}ms 内读取粘贴内容（且文本 {char_count} 字符超过终端/密码框 Unicode 回退上限 {TERMINAL_UNICODE_FALLBACK_MAX_CHARS}），焦点可能不在可粘贴的输入框"
                        ));
                    }
                    return Err(format!(
                        "目标应用未在 {ack_ms}ms 内读取粘贴内容，焦点可能不在可粘贴的输入框"
                    ));
                }
            }
            let grace = if super::privilege::needs_async_paste_grace(fg_hwnd_u32) {
                PASTE_GRACE_ASYNC
            } else {
                PASTE_GRACE_FAST
            };
            self.grace_until = Some(Instant::now() + grace);
            self.last_target = Some((expected_foreground, target));
            self.rendered_ack = true;
            Ok(())
        })();
        if let Err(error) = sent {
            self.grace_until = None;
            self.last_target = None;
            self.rendered_ack = false;
            let restored = self.swap.take().map_or(Ok(()), |mut s| s.restore());
            self.owner = None;
            let combined = match restored {
                Ok(()) => error,
                Err(restore) => format!("{error}；{restore}"),
            };
            return Err(format!(
                "{}：{combined}",
                if attempted && !unread {
                    "可能已输入，请核验，勿重放"
                } else {
                    "未输入"
                }
            ));
        }
        Ok(())
    }
}

impl Drop for BatchClipboard {
    fn drop(&mut self) {
        if self.swap.is_some() {
            if let Err(error) = self.finish() {
                eprintln!("[jianlai] {error}");
            }
        }
    }
}

#[allow(dead_code)]
pub(super) fn type_text(
    enigo: &mut Enigo,
    text: &str,
    expected_foreground: Option<(u32, u32)>,
) -> Result<()> {
    let mut batch = BatchClipboard::new();
    batch.paste(enigo, text, expected_foreground, focus(expected_foreground)?)?;
    batch.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_gdi_and_owner_drawn_formats_are_skipped() {
        for format in [1, 7, 8, 13, 14, 15, 16, 17, 0x200, 0xC001] {
            assert!(!skipped(format), "{format}");
        }
        for format in [2, 3, 9, 0x80, 0x82, 0x8E, 0x300] {
            assert!(skipped(format), "{format}");
        }
    }
    #[test]
    fn text_is_one_utf16_clipboard_payload_not_enter_or_tab_events() {
        let bytes = payload("中文😀\nA\r\nB\rC\tD").unwrap();
        let wide = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>();
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            "中文😀\r\nA\r\nB\r\nC\tD"
        );
        assert!(payload("a\0b").is_err());
        assert!(payload(&"界".repeat(10_001)).is_err());
        assert!(payload(&"😀".repeat(10_000)).is_ok());
    }
    #[test]
    fn unicode_fallback_emits_vk_return_and_vk_tab_and_detects_credential_dialog() {
        let inputs = build_unicode_fallback_inputs("A\r\n\t中");
        assert_eq!(inputs.len(), 8);
        unsafe {
            assert_eq!(inputs[0].Anonymous.ki.wVk, 0);
            assert_eq!(inputs[0].Anonymous.ki.wScan, b'A' as u16);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
            assert_eq!(inputs[2].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[2].Anonymous.ki.dwFlags, 0);
            assert_eq!(inputs[3].Anonymous.ki.wVk, KEY_RETURN_CHECK);
            assert_eq!(inputs[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[4].Anonymous.ki.wVk, VK_TAB);
            assert_eq!(inputs[6].Anonymous.ki.wScan, '中' as u16);
        }
        assert!(is_security_or_password_classes(
            "Credential Dialog Xaml Host",
            "Windows.UI.Core.CoreWindow",
            0
        ));
        assert!(is_security_or_password_classes("Notepad", "Edit", 0x0020));
        assert!(!is_security_or_password_classes("Notepad", "Edit", 0));
    }
    const KEY_RETURN_CHECK: u16 = VK_RETURN;

    #[test]
    fn paste_timings_unicode_fallback_and_grace_focus_policy_match_tuning() {
        assert_eq!(PASTE_ACK, Duration::from_millis(1200));
        assert_eq!(TERMINAL_PASTE_ACK, Duration::from_millis(180));
        assert_eq!(PASTE_GRACE_ASYNC, Duration::from_millis(150));
        assert_eq!(PASTE_GRACE_FAST, Duration::from_millis(20));
        assert_eq!(SETTLE_LISTENER_BASE, Duration::from_millis(6));
        assert_eq!(SETTLE_LISTENER_CAP, Duration::from_millis(120));

        assert!(!should_use_unicode_fallback(false, 0));
        assert!(!should_use_unicode_fallback(false, 1));
        assert!(!should_use_unicode_fallback(false, 512));
        assert!(!should_use_unicode_fallback(true, 0));
        assert!(should_use_unicode_fallback(true, 1));
        assert!(should_use_unicode_fallback(true, 1024));
        assert!(!should_use_unicode_fallback(true, 1025));

        assert!(!should_abort_on_grace_focus_shift(true));
        assert!(should_abort_on_grace_focus_shift(false));
    }

    #[test]
    fn unicode_fallback_chunking_keeps_utf16_surrogate_pairs_intact() {
        // 31 BMP chars (62 INPUTs) + supplementary emoji/CJK Ext B (4 INPUTs) + 1 BMP char (2 INPUTs).
        for ch in ['😀', '𠮷'] {
            let mut text = "a".repeat(31);
            text.push(ch);
            text.push('b');
            let inputs = build_unicode_fallback_inputs(&text);
            assert_eq!(inputs.len(), 68);
            let c1 = next_unicode_input_chunk_end(&inputs, 0, UNICODE_SEND_CHUNK_LEN);
            assert_eq!(c1, 62);
            let c2 = next_unicode_input_chunk_end(&inputs, c1, UNICODE_SEND_CHUNK_LEN);
            assert_eq!(c2, 68);
        }

        // Exact 16 surrogate pairs = 64 INPUTs fits in one batch without backing up.
        let exact = build_unicode_fallback_inputs(&"😀".repeat(16));
        assert_eq!(exact.len(), 64);
        assert_eq!(
            next_unicode_input_chunk_end(&exact, 0, UNICODE_SEND_CHUNK_LEN),
            64
        );

        // 17 surrogate pairs: index 62 is a low surrogate, so chunk 1 still takes all 16 full pairs.
        let over = build_unicode_fallback_inputs(&"😀".repeat(17));
        assert_eq!(over.len(), 68);
        assert_eq!(
            next_unicode_input_chunk_end(&over, 0, UNICODE_SEND_CHUNK_LEN),
            64
        );

        // Degenerate small cap still makes forward progress without stalling.
        let single_pair = build_unicode_fallback_inputs("😀");
        assert_eq!(next_unicode_input_chunk_end(&single_pair, 0, 2), 2);
    }

    #[test]
    #[ignore = "uses the real Windows clipboard: cargo test delayed_render -- --ignored"]
    fn delayed_render_acknowledges_the_read_and_restores_the_original_clipboard() {
        let read = || {
            let _open = Open::new(null_mut()).unwrap();
            let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
            if handle.is_null() {
                return None;
            }
            let wide = unsafe { GlobalLock(handle) }.cast::<u16>();
            let len = (0..).take_while(|&i| unsafe { *wide.add(i) } != 0).count();
            let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
            unsafe {
                GlobalUnlock(handle);
            }
            Some(text)
        };
        let owner = Owner::new().unwrap();
        let before = read();
        let mut swap = Swap::stage(
            owner.0,
            &payload("哈哈，我这边现在有点事在忙，回头再聊～").unwrap(),
        )
        .unwrap();
        settle_listeners().unwrap();
        assert_eq!(read(), None);
        assert_eq!(
            read(),
            None,
            "a refused render must not consume the delayed format"
        );
        assert!(!wait_for_render(Duration::ZERO).unwrap());
        ARMED.with(|armed| armed.set(true));
        assert_eq!(
            read().as_deref(),
            Some("哈哈，我这边现在有点事在忙，回头再聊～")
        );
        assert!(wait_for_render(Duration::ZERO).unwrap());
        assert!(
            swap.owned(),
            "render/read must not count as the clipboard being changed"
        );
        swap.restore().unwrap();
        assert_eq!(read(), before, "the user's clipboard is restored");
    }
}
