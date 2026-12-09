//! 读取系统剪贴板里的文件路径（资源管理器 / Finder 复制的文件）。
//!
//! WebView2 把 Ctrl+Shift+V 映射为「粘贴为纯文本」，JS `paste` 事件通常没有 `File.path`，
//! 也往往不再带 `kind=file` 项。前端需要走原生 CF_HDROP。

pub fn file_paths() -> Vec<String> {
    #[cfg(windows)]
    {
        windows_hdrop_paths()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn windows_hdrop_paths() -> Vec<String> {
    use std::ptr;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    const CF_HDROP: u32 = 15;

    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return Vec::new();
        }
        let handle = GetClipboardData(CF_HDROP);
        if handle.is_null() {
            CloseClipboard();
            return Vec::new();
        }
        let count = DragQueryFileW(handle, 0xFFFF_FFFF, ptr::null_mut(), 0);
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = DragQueryFileW(handle, index, ptr::null_mut(), 0) as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len + 1];
            let written =
                DragQueryFileW(handle, index, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if written == 0 {
                continue;
            }
            if let Ok(path) = String::from_utf16(&buf[..written]) {
                if !path.is_empty() {
                    paths.push(path);
                }
            }
        }
        CloseClipboard();
        paths
    }
}

/// 系统剪贴板变更序号。自动化批次前后比较，只回传本批动作（Ctrl+C/右键复制）新产生的文本，
/// 不读取用户原有剪贴板。
pub fn sequence() -> u32 {
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
    }
    // ponytail: 非 Windows 没有无依赖的剪贴板读取，复制结果不回传；需要时引入 arboard 并按内容比对。
    #[cfg(not(windows))]
    {
        0
    }
}

/// `before` 之后复制出的文本（Canvas 表格为 TSV），附在 act 结果的 `clipboard` 字段；未变化/非文本时为 None。
pub fn copied_since(before: u32) -> Option<serde_json::Value> {
    if sequence() == before {
        return None;
    }
    let text = text()?;
    const LIMIT: usize = 100_000;
    let truncated = text.chars().count() > LIMIT;
    let text: String = text.chars().take(LIMIT).collect();
    Some(serde_json::json!({
        "text": text, "truncated": truncated, "rows": text.lines().count(),
        "note": "本批动作复制出的剪贴板文本；表格选区为制表符分隔(TSV)，按行列解析，比看图识别更准"
    }))
}

#[cfg(windows)]
pub(crate) fn text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let mut text = None;
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let wide = std::slice::from_raw_parts(ptr, GlobalSize(handle) / 2);
                let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
                text = Some(String::from_utf16_lossy(&wide[..end]));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        text
    }
}
#[cfg(not(windows))]
pub(crate) fn text() -> Option<String> {
    None
}

/// Read only the current clipboard image, releasing the clipboard before PNG encoding.
#[cfg(windows)]
pub(crate) fn image_png() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;
    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened { return None; }
        let mut handle = GetClipboardData(CF_DIBV5);
        if handle.is_null() { handle = GetClipboardData(CF_DIB); }
        let mut dib = None;
        if !handle.is_null() {
            let size = GlobalSize(handle);
            if (12..=64 * 1024 * 1024).contains(&size) {
                let ptr = GlobalLock(handle) as *const u8;
                if !ptr.is_null() {
                    dib = Some(std::slice::from_raw_parts(ptr, size).to_vec());
                    GlobalUnlock(handle);
                }
            }
        }
        CloseClipboard();
        dib.as_deref().and_then(dib_to_png)
    }
}

#[cfg(not(windows))]
pub(crate) fn image_png() -> Option<Vec<u8>> { None }

#[cfg(any(windows, test))]
fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    use image::ImageDecoder;
    use std::io::Cursor;
    let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    let (width, height) = decoder.dimensions();
    // Clipboard data is untrusted; bound decoded allocation before reading any pixels.
    if width == 0 || height == 0 || width > 8192 || height > 8192
        || u64::from(width) * u64::from(height) > 16_777_216 {
        return None;
    }
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PasteFilesResult {
    pub pasted_paths: Vec<String>,
    pub fallback_paths: Vec<String>,
}

/// 构造 Win32 `CF_HDROP` 二进制载荷：`DROPFILES`（20 字节，`fWide = 1`）+ UTF-16LE 路径 + 双 NUL 终止符。
/// 剥离 `\\?\` 扩展路径前缀，避免 CLI 按普通本地路径读取失败。
#[cfg(any(windows, test))]
pub(crate) fn build_hdrop_payload(path: &str) -> Result<Vec<u8>, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("无效的本地文件路径".into());
    }
    let cleaned = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| trimmed.to_owned());
    let wide: Vec<u16> = cleaned.encode_utf16().chain([0u16, 0u16]).collect();
    let header_len: u32 = 20;
    let mut buf = Vec::with_capacity(header_len as usize + wide.len() * 2);
    // DROPFILES { pFiles: 20, pt: (0, 0), fNC: 0, fWide: 1 }
    buf.extend_from_slice(&header_len.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&1i32.to_le_bytes());
    for unit in wide {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(buf)
}

#[cfg(any(windows, test))]
fn is_skipped_backup_format(format: u32) -> bool {
    matches!(format, 2 | 3 | 9 | 0x80..=0x8F | 0x300..=0x3FF)
}

#[cfg(windows)]
mod hdrop_paste {
    use super::{build_hdrop_payload, is_skipped_backup_format, PasteFilesResult};
    use std::{
        cell::{Cell, RefCell},
        path::Path,
        ptr::{null, null_mut},
        sync::Mutex,
        thread::sleep,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{GetLastError, GlobalFree, SetLastError, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{CopyEnhMetaFileW, DeleteEnhMetaFile},
        System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
        UI::WindowsAndMessaging::*,
    };

    const CF_ENHMETAFILE: u32 = 14;
    const CF_HDROP: u32 = 15;
    const MAX_BACKUP_BYTES: usize = 256 * 1024 * 1024;
    const PASTE_ACK_TIMEOUT: Duration = Duration::from_millis(1200);
    const PASTE_POST_RENDER_GRACE: Duration = Duration::from_millis(140);

    static CLIPBOARD_PASTE_LOCK: Mutex<()> = Mutex::new(());

    thread_local! {
        static PENDING_HDROP: RefCell<Option<Memory>> = const { RefCell::new(None) };
        static RENDERED: Cell<bool> = const { Cell::new(false) };
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static LAST_REFUSED: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    fn pump_messages() {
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
        if message == WM_RENDERFORMAT && wparam as u32 == CF_HDROP {
            if !ARMED.with(Cell::get) {
                LAST_REFUSED.with(|last| last.set(Some(Instant::now())));
                return 0;
            }
            if let Some(mut payload) = PENDING_HDROP.with(|pending| pending.borrow_mut().take()) {
                if payload.transfer(CF_HDROP).is_ok() {
                    RENDERED.with(|rendered| rendered.set(true));
                }
            }
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    struct Owner(HWND);
    impl Owner {
        fn new() -> Result<Self, String> {
            let class = "NovaTerminalClipboardOwner\0"
                .encode_utf16()
                .collect::<Vec<_>>();
            let instance = unsafe { GetModuleHandleW(null()) };
            let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
            wc.lpfnWndProc = Some(owner_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            if unsafe { RegisterClassW(&wc) } == 0 && unsafe { GetLastError() } != 1410 {
                return Err("无法注册终端剪贴板窗口类".into());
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
                Err("无法创建终端剪贴板隐藏窗口".into())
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
        fn new(owner: HWND) -> Result<Self, String> {
            for attempt in 0..50 {
                if unsafe { OpenClipboard(owner) } != 0 {
                    return Ok(Self);
                }
                if attempt < 49 {
                    pump_messages();
                    sleep(Duration::from_millis(10));
                }
            }
            Err("剪贴板忙，无法暂存/恢复".into())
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
        fn copy(bytes: &[u8]) -> Result<Self, String> {
            let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
            if handle.is_null() {
                return Err("无法分配剪贴板内存".into());
            }
            let memory = Self { handle, emf: false };
            let target = unsafe { GlobalLock(memory.handle) };
            if target.is_null() {
                return Err("无法锁定剪贴板内存".into());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
                GlobalUnlock(memory.handle);
            }
            Ok(memory)
        }
        fn emf(source: HGLOBAL) -> Result<Self, String> {
            let handle = unsafe { CopyEnhMetaFileW(source, null()) };
            if handle.is_null() {
                Err("无法备份剪贴板图元".into())
            } else {
                Ok(Self { handle, emf: true })
            }
        }
        fn transfer(&mut self, format: u32) -> Result<(), String> {
            if unsafe { SetClipboardData(format, self.handle) }.is_null() {
                return Err("写入剪贴板格式失败".into());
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

    struct ClipboardSwap {
        owner: HWND,
        backup: Vec<(u32, Memory)>,
        staged: bool,
        restoring: bool,
    }
    impl ClipboardSwap {
        fn privacy_handles() -> Result<Vec<(u32, Memory)>, String> {
            let mut handles = Vec::new();
            for name in [
                "CanIncludeInClipboardHistory",
                "CanUploadToCloudClipboard",
                "ExcludeClipboardContentFromMonitorProcessing",
            ] {
                let wide = name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
                let fmt = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
                if fmt != 0 {
                    handles.push((fmt, Memory::copy(&0u32.to_le_bytes())?));
                }
            }
            Ok(handles)
        }

        fn capture_backup(owner: HWND) -> Result<Self, String> {
            let _open = Open::new(owner)?;
            let mut formats = Vec::new();
            let mut format = 0u32;
            loop {
                unsafe {
                    SetLastError(0);
                }
                format = unsafe { EnumClipboardFormats(format) };
                if format == 0 {
                    if unsafe { GetLastError() } != 0 {
                        return Err("无法枚举当前剪贴板格式".into());
                    }
                    break;
                }
                if formats.len() == 256 {
                    return Err("剪贴板格式过多，放弃暂存".into());
                }
                if !is_skipped_backup_format(format) {
                    formats.push(format);
                }
            }
            let mut swap = Self {
                owner,
                backup: Vec::new(),
                staged: false,
                restoring: false,
            };
            let mut total = 0usize;
            for fmt in formats {
                let source = unsafe { GetClipboardData(fmt) };
                if source.is_null() {
                    continue;
                }
                if fmt == CF_ENHMETAFILE {
                    swap.backup.push((fmt, Memory::emf(source)?));
                    continue;
                }
                let size = unsafe { GlobalSize(source) };
                if size == 0 {
                    continue;
                }
                if size > MAX_BACKUP_BYTES.saturating_sub(total) {
                    return Err("剪贴板内容过大，放弃暂存".into());
                }
                total += size;
                let ptr = unsafe { GlobalLock(source) };
                if ptr.is_null() {
                    continue;
                }
                let copied = Memory::copy(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) });
                unsafe {
                    GlobalUnlock(source);
                }
                swap.backup.push((fmt, copied?));
            }
            Ok(swap)
        }

        fn owned(&self) -> bool {
            unsafe { GetClipboardOwner() == self.owner }
        }

        fn offer_hdrop(&mut self, bytes: &[u8]) -> Result<(), String> {
            let hdrop = Memory::copy(bytes)?;
            let mut privacy = Self::privacy_handles()?;
            let _open = Open::new(self.owner)?;
            if self.staged && !self.owned() {
                return Err("剪贴板已被其他程序改写".into());
            }
            if unsafe { EmptyClipboard() } == 0 {
                return Err("无法清空剪贴板以暂存图片".into());
            }
            self.staged = true;
            RENDERED.with(|rendered| rendered.set(false));
            ARMED.with(|armed| armed.set(false));
            LAST_REFUSED.with(|last| last.set(None));
            PENDING_HDROP.with(|pending| *pending.borrow_mut() = Some(hdrop));
            for (fmt, mem) in &mut privacy {
                mem.transfer(*fmt)?;
            }
            unsafe {
                SetLastError(0);
                SetClipboardData(CF_HDROP, null_mut());
            }
            if unsafe { GetLastError() } != 0 {
                return Err("注册 CF_HDROP 延迟渲染失败".into());
            }
            Ok(())
        }

        fn restore(&mut self) -> Result<(), String> {
            PENDING_HDROP.with(|pending| pending.borrow_mut().take());
            ARMED.with(|armed| armed.set(false));
            if !self.staged {
                return Ok(());
            }
            let _open = Open::new(self.owner)?;
            // 若期间用户或其他程序改写了剪贴板，保留新内容不覆盖。
            if !self.owned() {
                self.staged = false;
                return Ok(());
            }
            if !self.restoring {
                if unsafe { EmptyClipboard() } == 0 {
                    return Err("无法清理临时剪贴板内容".into());
                }
                self.restoring = true;
            }
            for (fmt, mem) in &mut self.backup {
                if mem.handle.is_null() {
                    continue;
                }
                mem.transfer(*fmt)?;
            }
            self.staged = false;
            Ok(())
        }
    }
    impl Drop for ClipboardSwap {
        fn drop(&mut self) {
            let _ = self.restore();
        }
    }

    fn settle_listeners() {
        let start = Instant::now();
        loop {
            pump_messages();
            let last = LAST_REFUSED.with(Cell::get);
            let settled = match last {
                Some(ts) => ts.max(start).elapsed() >= Duration::from_millis(50),
                None => start.elapsed() >= Duration::from_millis(25),
            };
            if settled || start.elapsed() >= Duration::from_millis(300) {
                return;
            }
            sleep(Duration::from_millis(5));
        }
    }

    fn wait_for_render(timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            pump_messages();
            if RENDERED.with(Cell::get) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(5));
        }
    }

    /// 通过 `CF_HDROP` 延迟渲染 + 完整剪贴板备份/恢复，将本地图片逐张粘贴到 `agy` PTY（触发键 `Ctrl+V`）。
    /// 任一图片失败或超时未触发 `WM_RENDERFORMAT` 时立即还原剪贴板，并将剩余路径放入 `fallback_paths` 供上层平滑降级。
    pub(crate) fn paste_files_via_hdrop<F>(paths: &[String], mut write_trigger: F) -> PasteFilesResult
    where
        F: FnMut() -> Result<(), String>,
    {
        if paths.is_empty() {
            return PasteFilesResult::default();
        }
        let _guard = CLIPBOARD_PASTE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let owner = match Owner::new() {
            Ok(owner) => owner,
            Err(_) => {
                return PasteFilesResult {
                    pasted_paths: Vec::new(),
                    fallback_paths: paths.to_vec(),
                };
            }
        };
        let mut swap = match ClipboardSwap::capture_backup(owner.0) {
            Ok(swap) => swap,
            Err(_) => {
                return PasteFilesResult {
                    pasted_paths: Vec::new(),
                    fallback_paths: paths.to_vec(),
                };
            }
        };

        let mut pasted_paths = Vec::with_capacity(paths.len());
        let mut fallback_paths = Vec::new();

        for (idx, raw_path) in paths.iter().enumerate() {
            let simplified = dunce::simplified(Path::new(raw_path));
            if !simplified.is_file() {
                fallback_paths.push(raw_path.clone());
                continue;
            }
            let normalized = simplified.to_string_lossy().into_owned();
            let Ok(hdrop) = build_hdrop_payload(&normalized) else {
                fallback_paths.push(raw_path.clone());
                continue;
            };
            if swap.offer_hdrop(&hdrop).is_err() {
                fallback_paths.extend(paths[idx..].iter().cloned());
                break;
            }
            settle_listeners();
            if !swap.owned() {
                fallback_paths.extend(paths[idx..].iter().cloned());
                break;
            }
            ARMED.with(|armed| armed.set(true));
            if write_trigger().is_err() {
                PENDING_HDROP.with(|pending| pending.borrow_mut().take());
                ARMED.with(|armed| armed.set(false));
                fallback_paths.extend(paths[idx..].iter().cloned());
                break;
            }
            if wait_for_render(PASTE_ACK_TIMEOUT) {
                pasted_paths.push(raw_path.clone());
                let grace_until = Instant::now() + PASTE_POST_RENDER_GRACE;
                while Instant::now() < grace_until {
                    pump_messages();
                    sleep(Duration::from_millis(5));
                }
            } else {
                // 未收到 WM_RENDERFORMAT：零字节交给目标，安全降级不重复。
                PENDING_HDROP.with(|pending| pending.borrow_mut().take());
                ARMED.with(|armed| armed.set(false));
                fallback_paths.extend(paths[idx..].iter().cloned());
                break;
            }
        }

        let _ = swap.restore();
        PasteFilesResult {
            pasted_paths,
            fallback_paths,
        }
    }
}

#[cfg(windows)]
pub(crate) use hdrop_paste::paste_files_via_hdrop;

#[cfg(test)]
mod tests {
    #[test]
    fn clipboard_dib_decodes_without_a_bmp_file_header_and_rejects_bad_input() {
        let source = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([23, 45, 67])));
        let mut bmp = std::io::Cursor::new(Vec::new());
        source.write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        let dib = &bmp.get_ref()[14..];
        let png = super::dib_to_png(dib).unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgb8(), source.to_rgb8());
        assert!(super::dib_to_png(&dib[..10]).is_none());
        let mut oversized = dib.to_vec();
        oversized[4..8].copy_from_slice(&8193_i32.to_le_bytes());
        assert!(super::dib_to_png(&oversized).is_none());
    }

    #[test]
    fn hdrop_payload_encodes_dropfiles_header_utf16_and_double_null() {
        let raw = super::build_hdrop_payload(r"\\?\C:\Users\油彬\My Shot 1.png").unwrap();
        assert_eq!(u32::from_le_bytes(raw[0..4].try_into().unwrap()), 20);
        assert_eq!(i32::from_le_bytes(raw[16..20].try_into().unwrap()), 1);
        let units: Vec<u16> = raw[20..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(units[units.len() - 2..], [0, 0]);
        assert_eq!(
            String::from_utf16(&units[..units.len() - 2]).unwrap(),
            r"C:\Users\油彬\My Shot 1.png"
        );

        let unc = super::build_hdrop_payload(r"\\?\UNC\server\share\a.png").unwrap();
        let unc_units: Vec<u16> = unc[20..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&unc_units[..unc_units.len() - 2]).unwrap(),
            r"\\server\share\a.png"
        );

        assert!(super::build_hdrop_payload("").is_err());
        assert!(super::build_hdrop_payload("a\0b.png").is_err());
    }

    #[test]
    fn skipped_clipboard_formats_match_gdi_and_owner_drawn_ranges() {
        for fmt in [1, 7, 8, 13, 14, 15, 16, 17, 0xC001] {
            assert!(!super::is_skipped_backup_format(fmt));
        }
        for fmt in [2, 3, 9, 0x80, 0x82, 0x8F, 0x300, 0x3FF] {
            assert!(super::is_skipped_backup_format(fmt));
        }
    }
}
