//! Windows text transport: paste the whole text once, never replay it as per-character keys.
//! Key-based input is rewritten/swallowed by active CJK IMEs (dropped 我/回, ，→ ,), so there is
//! deliberately no typing fallback. The text is offered by delayed rendering: the target asking
//! for it is a real paste acknowledgement, and the user's clipboard is restored only afterwards.
use enigo::{Direction, Enigo, Key, Keyboard};
use std::{cell::{Cell, RefCell}, ptr::{null, null_mut}, thread::sleep, time::{Duration, Instant}};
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
const PASTE_ACK: Duration = Duration::from_millis(2400);
const TERMINAL_PASTE_ACK: Duration = Duration::from_millis(850);
// Some targets (企业微信) ack with one read but insert from a later async read; restoring right after
// the first read left their input empty. The rendered text stays on the clipboard for that read.
// ponytail: fixed grace; a target reading again even later still gets the restored clipboard.
const PASTE_GRACE: Duration = Duration::from_millis(320);

thread_local! {
    // Text handed out on WM_RENDERFORMAT, and whether something has read it.
    static PENDING: RefCell<Option<Memory>> = const { RefCell::new(None) };
    static RENDERED: Cell<bool> = const { Cell::new(false) };
    // Until Ctrl+V is pressed every reader is a clipboard listener, never the target. Refused
    // requests leave the format delayed, so the target's later read is still our acknowledgement.
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static LAST_REFUSED: Cell<Option<Instant>> = const { Cell::new(None) };
}

// Bitmap/palette/metafile-picture are GDI handles that Windows re-synthesizes from the DIB/EMF we keep.
// ponytail: owner-display and private GDI formats cannot be copied and are dropped on restore (rare).
fn skipped(format: u32) -> bool { matches!(format, 2 | 3 | 9 | 0x80..=0x8F | 0x300..=0x3FF) }
fn payload(text: &str) -> Result<Vec<u8>> {
    if text.contains('\0') || text.chars().count() > 10_000 { return Err("文本过长或含NUL".into()); }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    Ok(normalized.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect())
}
fn os_error(context: &str) -> String { format!("{context}（Windows {}）", unsafe { GetLastError() }) }
/// Delivers sent messages (WM_RENDERFORMAT) to our owner window while we wait.
fn pump() {
    let mut message: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe { TranslateMessage(&message); DispatchMessageW(&message); }
    }
}

unsafe extern "system" fn owner_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_RENDERFORMAT && wparam as u32 == CF_UNICODETEXT {
        if !ARMED.with(Cell::get) { LAST_REFUSED.with(|last| last.set(Some(Instant::now()))); return 0; }
        // After the call ends PENDING is empty: a late reader gets nothing instead of stale text.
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
        let class = "NovaJianlaiClipboardOwner\0".encode_utf16().collect::<Vec<_>>();
        let instance = unsafe { GetModuleHandleW(null()) };
        let mut window_class: WNDCLASSW = unsafe { std::mem::zeroed() };
        window_class.lpfnWndProc = Some(owner_proc);
        window_class.hInstance = instance;
        window_class.lpszClassName = class.as_ptr();
        // 1410 = ERROR_CLASS_ALREADY_EXISTS on every call after the first.
        if unsafe { RegisterClassW(&window_class) } == 0 && unsafe { GetLastError() } != 1410 {
            return Err(os_error("无法注册剪贴板暂存窗口"));
        }
        // Message-only: never shown or focused.
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), instance, null()) };
        if hwnd.is_null() { Err(os_error("无法创建剪贴板暂存窗口")) } else { Ok(Self(hwnd)) }
    }
}
impl Drop for Owner { fn drop(&mut self) { unsafe { DestroyWindow(self.0); } } }
struct Open;
impl Open {
    fn new(owner: HWND) -> Result<Self> {
        // The target may still hold the clipboard while reading the pasted text.
        for attempt in 0..50 {
            if super::is_cancelled() {
                return Err(super::CANCELLED.into());
            }
            if unsafe { OpenClipboard(owner) } != 0 { return Ok(Self); }
            if attempt < 49 { pump(); sleep(Duration::from_millis(10)); }
        }
        Err(os_error("剪贴板忙，无法暂存/恢复"))
    }
}
impl Drop for Open { fn drop(&mut self) { unsafe { CloseClipboard(); } } }
struct Memory { handle: HGLOBAL, emf: bool }
impl Memory {
    fn copy(bytes: &[u8]) -> Result<Self> {
        let memory = Self { handle: unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }, emf: false };
        if memory.handle.is_null() { return Err(os_error("无法分配剪贴板备份")); }
        let target = unsafe { GlobalLock(memory.handle) };
        if target.is_null() { return Err(os_error("无法锁定剪贴板备份")); }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
            GlobalUnlock(memory.handle);
        }
        Ok(memory)
    }
    fn emf(source: HGLOBAL) -> Result<Self> {
        let handle = unsafe { CopyEnhMetaFileW(source, null()) };
        if handle.is_null() { Err(os_error("无法备份剪贴板图元")) } else { Ok(Self { handle, emf: true }) }
    }
    fn transfer(&mut self, format: u32) -> Result<()> {
        if unsafe { SetClipboardData(format, self.handle) }.is_null() { return Err(os_error("设置剪贴板格式失败")); }
        self.handle = null_mut(); // The system owns this handle now.
        Ok(())
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        if self.handle.is_null() { return; }
        unsafe { if self.emf { DeleteEnhMetaFile(self.handle); } else { GlobalFree(self.handle); } }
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
        // Temporary input (including credentials) must not enter clipboard history/cloud sync or
        // be pulled early by clipboard managers (which would trigger the render before Ctrl+V).
        let mut privacy = Vec::new();
        for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard", "ExcludeClipboardContentFromMonitorProcessing"] {
            let wide = name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
            if format == 0 { return Err(os_error("无法关闭临时输入的剪贴板历史同步")); }
            privacy.push((format, Memory::copy(&0u32.to_le_bytes())?));
        }
        Ok(privacy)
    }
    fn capture_backup(owner: HWND, reserve: usize) -> Result<Self> {
        let _locked = Open::new(owner)?;
        let mut formats = Vec::new();
        let mut format = 0;
        loop {
            unsafe { SetLastError(0); }
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                if unsafe { GetLastError() } != 0 { return Err(os_error("无法枚举剪贴板")); }
                break;
            }
            if formats.len() == 256 { return Err("剪贴板格式过多，无法暂存".into()); }
            if !skipped(format) { formats.push(format); }
        }
        let mut swap = Self { owner, backup: Vec::new(), staged: false, restoring: false };
        let mut total = reserve;
        for format in formats {
            let source = unsafe { GetClipboardData(format) };
            if source.is_null() { continue; } // Delayed render failed (source app gone): nothing to keep.
            if format == CF_ENHMETAFILE { swap.backup.push((format, Memory::emf(source)?)); continue; }
            let size = unsafe { GlobalSize(source) };
            if size == 0 { continue; } // Not an HGLOBAL; cannot be copied.
            if size > MAX_BYTES.saturating_sub(total) { return Err("剪贴板内容超过256MiB，无法暂存".into()); }
            total += size;
            let source_ptr = unsafe { GlobalLock(source) };
            if source_ptr.is_null() { continue; }
            let copied = Memory::copy(unsafe { std::slice::from_raw_parts(source_ptr.cast::<u8>(), size) });
            unsafe { GlobalUnlock(source); }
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
        // Every original format and all replacement handles exist before the destructive call.
        if unsafe { EmptyClipboard() } == 0 { return Err(os_error("无法暂存剪贴板")); }
        self.staged = true;
        RENDERED.with(|rendered| rendered.set(false));
        ARMED.with(|armed| armed.set(false));
        LAST_REFUSED.with(|last| last.set(None));
        PENDING.with(|pending| *pending.borrow_mut() = Some(text));
        let written = privacy.iter_mut().try_for_each(|(format, memory)| memory.transfer(*format)).and_then(|_| {
            unsafe { SetLastError(0); SetClipboardData(CF_UNICODETEXT, null_mut()); } // Delayed rendering.
            if unsafe { GetLastError() } != 0 { Err(os_error("设置剪贴板格式失败")) } else { Ok(()) }
        });
        drop(locked);
        if let Err(error) = written {
            let restored = self.restore();
            return Err(match restored { Ok(()) => error, Err(restore) => format!("{error}；{restore}") });
        }
        Ok(())
    }
    fn stage(owner: HWND, bytes: &[u8]) -> Result<Self> {
        let mut swap = Self::capture_backup(owner, bytes.len())?;
        swap.offer(bytes)?;
        Ok(swap)
    }
    /// Anyone else writing the clipboard must EmptyClipboard and thereby takes ownership. Unlike the
    /// sequence number, ownership is unaffected by readers, delayed rendering and listener activity.
    fn owned(&self) -> bool { (unsafe { GetClipboardOwner() }) == self.owner }
    fn restore(&mut self) -> Result<()> {
        PENDING.with(|pending| pending.borrow_mut().take()); // Unrendered text never outlives the call.
        if !self.staged { return Ok(()); }
        let _locked = Open::new(self.owner)?;
        // Check under the clipboard lock: never overwrite content copied by the user/another app.
        if !self.owned() { self.staged = false; return Ok(()); }
        if !self.restoring {
            if unsafe { EmptyClipboard() } == 0 { return Err(os_error("剪贴板恢复失败，无法清理临时内容")); }
            self.restoring = true;
        }
        for (format, memory) in &mut self.backup {
            if memory.handle.is_null() { continue; }
            memory.transfer(*format).map_err(|error| format!("剪贴板恢复失败：{error}"))?;
        }
        self.staged = false;
        Ok(())
    }
}
impl Drop for Swap {
    fn drop(&mut self) {
        // One bounded recovery attempt, including remaining formats after partial restoration.
        // Never empty again after some restored handles have transferred to the system.
        if let Err(error) = self.restore() { eprintln!("[jianlai] {error}"); }
    }
}

fn modifiers_released() -> Result<()> {
    // Brief grace window in case a modifier key was just released right before the tool call.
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

/// Builds Win32 `INPUT` keyboard events for last-resort fallback typing:
/// emits real `VK_RETURN` / `VK_TAB` virtual keys for `\n` / `\t` (which `KEYEVENTF_UNICODE`
/// drops in many terminals and native edits) and `KEYEVENTF_UNICODE` for all other UTF-16 units.
fn build_unicode_fallback_inputs(text: &str) -> Vec<INPUT> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let units: Vec<u16> = normalized.encode_utf16().collect();
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for code in units {
        let mut down = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
        let mut up = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
        if code == b'\n' as u16 || code == b'\t' as u16 {
            let vk = if code == b'\n' as u16 { VK_RETURN } else { VK_TAB };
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

/// Sends text via `SendInput(KEYEVENTF_UNICODE)` (+ `VK_RETURN`/`VK_TAB`) as a last-resort fallback
/// ONLY when clipboard delayed rendering was never read (`!RENDERED`) on a terminal or paste-blocking
/// password/edit control.
fn send_unicode_fallback(text: &str) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let all_inputs = build_unicode_fallback_inputs(text);
    for chunk in all_inputs.chunks(64) {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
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
        if all_inputs.len() > 64 {
            sleep(Duration::from_millis(4));
        }
    }
    Ok(())
}

fn is_password_or_native_edit(hwnd_focus: HWND) -> bool {
    if hwnd_focus.is_null() {
        return false;
    }
    unsafe {
        let style = GetWindowLongW(hwnd_focus, GWL_STYLE) as u32;
        const ES_PASSWORD: u32 = 0x0020;
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd_focus, buf.as_mut_ptr(), buf.len() as i32);
        let class = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase()
        } else {
            String::new()
        };
        (class == "edit" || class.contains("richedit") || class.contains("password"))
            && ((style & ES_PASSWORD) != 0 || class.contains("password"))
    }
}

fn send_key_chord(enigo: &mut Enigo, keys: &[Key]) -> Result<()> {
    let pressed = keys.iter().try_for_each(|key| enigo.key(*key, Direction::Press).map_err(|e| e.to_string()));
    let mut released = Ok(());
    for key in keys.iter().rev() {
        if let Err(error) = enigo.key(*key, Direction::Release) {
            released = Err(error.to_string());
        }
    }
    pressed?;
    released
}

fn focus(expected: Option<(u32, u32)>) -> Result<HWND> {
    if expected.is_none() { return Err("无法确认前台窗口，停止输入".into()); }
    super::regain(expected)?;
    let fg_hwnd = unsafe { GetForegroundWindow() };
    if !fg_hwnd.is_null() {
        super::privilege::check_window_writable(fg_hwnd as usize as u32)?;
    }
    let thread = unsafe { GetWindowThreadProcessId(fg_hwnd, null_mut()) };
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    if thread == 0 || unsafe { GetGUIThreadInfo(thread, &mut info) } == 0 || info.hwndFocus.is_null() {
        return Err("无法确认输入焦点，停止输入".into());
    }
    Ok(info.hwndFocus)
}
/// Lets eager clipboard listeners (they read right after every change, here before Ctrl+V) get their
/// refusal and go quiet, so they cannot take the acknowledgement meant for the target.
// ponytail: a listener that keeps polling past 500ms could still steal the ack and restore too early.
fn settle_listeners() -> Result<()> {
    let start = Instant::now();
    loop {
        if super::is_cancelled() { return Err(super::CANCELLED.into()); }
        pump();
        let last = LAST_REFUSED.with(Cell::get);
        let settled = match last {
            Some(last) => last.max(start).elapsed() >= Duration::from_millis(60),
            None => start.elapsed() >= Duration::from_millis(30),
        };
        if settled || start.elapsed() >= Duration::from_millis(500) { return Ok(()); }
        sleep(Duration::from_millis(5));
    }
}
fn wait_for_render(timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if super::is_cancelled() { return Err(super::CANCELLED.into()); }
        pump();
        if RENDERED.with(Cell::get) { return Ok(true); }
        if Instant::now() >= deadline { return Ok(false); }
        sleep(Duration::from_millis(5));
    }
}

/// Reuses the clipboard backup and hidden owner window across consecutive `type` actions
/// within one batch, overlapping async paste grace with action delays and restoring cleanly.
pub(super) struct BatchClipboard {
    owner: Option<Owner>,
    swap: Option<Swap>,
    grace_until: Option<Instant>,
    last_target: Option<(Option<(u32, u32)>, HWND)>,
}

impl BatchClipboard {
    pub(super) fn new() -> Self {
        Self { owner: None, swap: None, grace_until: None, last_target: None }
    }
    pub(super) fn active(&self) -> bool { self.swap.is_some() }
    pub(super) fn wait_grace(&mut self) -> Result<()> {
        let Some(deadline) = self.grace_until.take() else { return Ok(()); };
        while Instant::now() < deadline {
            if super::is_cancelled() {
                return Err(super::CANCELLED.into());
            }
            pump();
            sleep(Duration::from_millis(5));
        }
        let target_info = self.last_target.take();
        if let Some((expected_foreground, expected_target)) = target_info {
            if focus(expected_foreground).map_err(|e| format!("可能已输入，请核验，勿重放：{e}"))? != expected_target {
                return Err("可能已输入，请核验，勿重放：粘贴期间输入焦点改变".into());
            }
        }
        if self.swap.as_ref().is_some_and(|s| !s.owned()) {
            return Err("可能已输入，请核验，勿重放：粘贴期间剪贴板被其他程序改写，已保留新的剪贴板".into());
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
    pub(super) fn paste(&mut self, enigo: &mut Enigo, text: &str, expected_foreground: Option<(u32, u32)>) -> Result<()> {
        if text.is_empty() { return Ok(()); }
        if let Err(err) = self.wait_grace() {
            let _ = self.finish();
            return Err(err);
        }
        let not_sent = |error| format!("未输入：{error}");
        let bytes = payload(text).map_err(not_sent)?;
        modifiers_released().map_err(not_sent)?;
        let target = focus(expected_foreground).map_err(not_sent)?;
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
            if focus(expected_foreground)? != target { return Err("输入焦点已改变，停止粘贴".into()); }
            modifiers_released()?;
            settle_listeners()?;
            if self.swap.as_ref().is_some_and(|s| !s.owned()) {
                return Err("剪贴板已被其他程序改写，停止粘贴".into());
            }
            let fg_hwnd = expected_foreground.map(|(h, _)| h).unwrap_or(0);
            let term_kind = super::privilege::terminal_paste_kind(fg_hwnd);
            let is_terminal = term_kind != super::privilege::TerminalPasteKind::None;
            let is_pwd_edit = is_password_or_native_edit(target);

            attempted = true; // Any key error may still mean partial input. Never retry or fall back once read.
            ARMED.with(|armed| armed.set(true));

            let acknowledged = match term_kind {
                super::privilege::TerminalPasteKind::ClassicConsole => {
                    // Classic Windows console (`ConsoleWindowClass` / `cmd.exe`) accepts `Ctrl+V` directly;
                    // trying `Ctrl+V` first avoids burning 850ms on an unhandled `Ctrl+Shift+V`.
                    send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                    let first = wait_for_render(TERMINAL_PASTE_ACK)?;
                    if first {
                        true
                    } else {
                        send_key_chord(enigo, &[Key::Control, Key::Shift, Key::Other(0x56)])?;
                        wait_for_render(TERMINAL_PASTE_ACK)?
                    }
                }
                super::privilege::TerminalPasteKind::ModernTerminal => {
                    // Modern terminals (Windows Terminal / mintty / WSL) often bind paste to Ctrl+Shift+V.
                    send_key_chord(enigo, &[Key::Control, Key::Shift, Key::Other(0x56)])?;
                    let first = wait_for_render(TERMINAL_PASTE_ACK)?;
                    if first {
                        true
                    } else {
                        send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                        wait_for_render(TERMINAL_PASTE_ACK)?
                    }
                }
                super::privilege::TerminalPasteKind::None => {
                    send_key_chord(enigo, &[Key::Control, Key::Other(0x56)])?;
                    wait_for_render(if is_pwd_edit { TERMINAL_PASTE_ACK } else { PASTE_ACK })?
                }
            };

            if !acknowledged {
                // Safe zero-duplication fallback: `WM_RENDERFORMAT` never fired, so ZERO clipboard text
                // was handed out. Only fall back to `KEYEVENTF_UNICODE` on terminals or password/native
                // edit controls that explicitly reject clipboard paste.
                if (is_terminal || is_pwd_edit) && text.chars().count() <= 1024 {
                    ARMED.with(|armed| armed.set(false));
                    send_unicode_fallback(text)?;
                    return Ok(());
                }
                unread = true;
                return Err("目标应用未在超时内读取粘贴内容，焦点可能不在可粘贴的输入框".into());
            }
            self.grace_until = Some(Instant::now() + PASTE_GRACE);
            self.last_target = Some((expected_foreground, target));
            Ok(())
        })();
        if let Err(error) = sent {
            self.grace_until = None;
            self.last_target = None;
            let restored = self.swap.take().map_or(Ok(()), |mut s| s.restore());
            self.owner = None;
            let combined = match restored {
                Ok(()) => error,
                Err(restore) => format!("{error}；{restore}"),
            };
            // Unread: the text was never handed out, so nothing of ours can have been inserted.
            return Err(format!("{}：{combined}", if attempted && !unread { "可能已输入，请核验，勿重放" } else { "未输入" }));
        }
        Ok(())
    }
}

impl Drop for BatchClipboard {
    fn drop(&mut self) {
        if self.swap.is_some() {
            if let Err(error) = self.finish() { eprintln!("[jianlai] {error}"); }
        }
    }
}

#[allow(dead_code)]
pub(super) fn type_text(enigo: &mut Enigo, text: &str, expected_foreground: Option<(u32, u32)>) -> Result<()> {
    let mut batch = BatchClipboard::new();
    batch.paste(enigo, text, expected_foreground)?;
    batch.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_gdi_and_owner_drawn_formats_are_skipped() {
        for format in [1, 7, 8, 13, 14, 15, 16, 17, 0x200, 0xC001] { assert!(!skipped(format), "{format}"); }
        for format in [2, 3, 9, 0x80, 0x82, 0x8E, 0x300] { assert!(skipped(format), "{format}"); }
    }
    #[test]
    fn text_is_one_utf16_clipboard_payload_not_enter_or_tab_events() {
        let bytes = payload("中文😀\nA\r\nB\rC\tD").unwrap();
        let wide = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect::<Vec<_>>();
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), "中文😀\r\nA\r\nB\r\nC\tD");
        assert!(payload("a\0b").is_err());
        assert!(payload(&"界".repeat(10_001)).is_err());
        assert!(payload(&"😀".repeat(10_000)).is_ok());
    }
    #[test]
    fn unicode_fallback_emits_vk_return_and_vk_tab_for_control_chars() {
        let inputs = build_unicode_fallback_inputs("A\r\n\t中");
        // Expect 4 characters -> 8 INPUT events (down+up pairs): 'A', '\n'(VK_RETURN), '\t'(VK_TAB), '中'.
        assert_eq!(inputs.len(), 8);
        unsafe {
            assert_eq!(inputs[0].Anonymous.ki.wVk, 0);
            assert_eq!(inputs[0].Anonymous.ki.wScan, b'A' as u16);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
            assert_eq!(inputs[2].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[2].Anonymous.ki.dwFlags, 0);
            assert_eq!(inputs[3].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[4].Anonymous.ki.wVk, VK_TAB);
            assert_eq!(inputs[4].Anonymous.ki.dwFlags, 0);
            assert_eq!(inputs[5].Anonymous.ki.wVk, VK_TAB);
            assert_eq!(inputs[5].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[6].Anonymous.ki.wVk, 0);
            assert_eq!(inputs[6].Anonymous.ki.wScan, '中' as u16);
            assert_eq!(inputs[6].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
        }
    }
    #[test]
    #[ignore = "uses the real Windows clipboard: cargo test delayed_render -- --ignored"]
    fn delayed_render_acknowledges_the_read_and_restores_the_original_clipboard() {
        let read = || {
            let _open = Open::new(null_mut()).unwrap();
            let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
            if handle.is_null() { return None; }
            let wide = unsafe { GlobalLock(handle) }.cast::<u16>();
            let len = (0..).take_while(|&i| unsafe { *wide.add(i) } != 0).count();
            let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
            unsafe { GlobalUnlock(handle); }
            Some(text)
        };
        let owner = Owner::new().unwrap();
        let before = read();
        let mut swap = Swap::stage(owner.0, &payload("哈哈，我这边现在有点事在忙，回头再聊～").unwrap()).unwrap();
        // Before Ctrl+V, listeners (and this read) are refused and the text stays delayed.
        settle_listeners().unwrap();
        assert_eq!(read(), None);
        assert_eq!(read(), None, "a refused render must not consume the delayed format");
        assert!(!wait_for_render(Duration::ZERO).unwrap());
        ARMED.with(|armed| armed.set(true));
        // Same-thread read renders directly; reading must not look like a foreign write.
        assert_eq!(read().as_deref(), Some("哈哈，我这边现在有点事在忙，回头再聊～"));
        assert!(wait_for_render(Duration::ZERO).unwrap());
        assert!(swap.owned(), "render/read must not count as the clipboard being changed");
        swap.restore().unwrap();
        assert_eq!(read(), before, "the user's clipboard is restored");
        // A foreign write takes ownership; restore must keep it instead of clobbering it.
        let outer = Swap::stage(owner.0, &payload("外层").unwrap()).unwrap(); // Backs up the user's clipboard.
        let mut inner = Swap::stage(owner.0, &payload("内层").unwrap()).unwrap();
        let foreign = Owner::new().unwrap();
        {
            let _open = Open::new(foreign.0).unwrap();
            unsafe { EmptyClipboard(); }
            Memory::copy(&payload("外部").unwrap()).unwrap().transfer(CF_UNICODETEXT).unwrap();
        }
        assert!(!inner.owned());
        inner.restore().unwrap();
        assert_eq!(read().as_deref(), Some("外部"));
        { let _open = Open::new(owner.0).unwrap(); unsafe { EmptyClipboard(); } } // Hand back to outer.
        drop(outer);
        assert_eq!(read(), before, "the user's clipboard is restored");
    }
}
