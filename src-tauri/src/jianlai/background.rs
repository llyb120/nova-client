//! 后台操作：不碰用户的真实光标、键盘焦点与前台窗口，用户可以同时使用电脑。
//!
//! - Windows（R3 M4 `WinBgEngine` 全后台无感）：抓帧走无边框持久 WGC（抗遮挡），动作严格走 UIA 语义直调
//!   （Invoke / SetValue / Toggle / SelectionItem / Scroll / ExpandCollapse / ScrollIntoView / LegacyIAccessible），
//!   绝不调 SetForegroundWindow、绝不占 INPUT_LEASE、绝不动物理鼠标或剪贴板；遇纯自绘画布返回 `requires_foreground`。
//! - macOS：事件用 CGEventPostToPid 直接投给窗口所属进程，不需要前台、不被遮挡；截图取窗口自身像素。
//! - Linux：在 Nova 私有的 Xvfb「座席」里操作，用户的 X 会话完全不受影响。
//! - 任何平台都绝不静默回退到真实物理前台输入。
//!
//! 后台标志放在线程局部：一次 `run` 在同一个线程里完成，`foreground()` 据此返回 None，
//! 于是所有「前台未变」校验在后台模式下自然成立，不必逐处传参。

use super::{Action, Result};
use serde_json::{json, Value};
use std::cell::Cell;

thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }

/// 当前线程正在执行后台请求。
pub(super) fn active() -> bool {
    ACTIVE.with(Cell::get)
}

pub(super) struct Scope(bool);
impl Drop for Scope {
    fn drop(&mut self) {
        if self.0 {
            ACTIVE.with(|a| a.set(false));
        }
    }
}

/// 进入后台模式；平台不支持时直接报错，调用方不得改走真实输入。
pub(super) fn enter(on: bool) -> Result<Scope> {
    if !on {
        return Ok(Scope(false));
    }
    platform_ready()?;
    ACTIVE.with(|a| a.set(true));
    Ok(Scope(true))
}

/// 后台截图/操作的范围：Windows 与 macOS 必须是指定窗口（`windowId`），Linux 座席只有桌面视图。
pub(super) fn check_scope(window: bool) -> Result<()> {
    match (cfg!(any(target_os = "macos", windows)), window) {
        (true, false) => Err("Windows / macOS 后台无感操作需要指定 windowId（先用 jianlai_windows 查，窗口无需在前台）".into()),
        (false, true) => Err("Linux 后台座席只有桌面视图，不要传 windowId".into()),
        _ => Ok(()),
    }
}

/// 写进 windows 结果的后台说明，告诉模型这个模式下该怎么用。
pub(super) fn info() -> Result<Value> {
    #[cfg(windows)]
    {
        Ok(json!({
            "platform": "windows",
            "mode": "wgc-uia-semantic",
            "notice": "Windows 全后台无感模式：经无边框持久 WGC 抗遮挡抓帧 + UIA 语义直调（Invoke/SetValue/Toggle/Select/Scroll/ExpandCollapse/ScrollIntoView/LegacyIAccessible）操作指定 windowId，绝不切前台、绝不动物理鼠标、绝不读写剪贴板、不占物理桌面锁。若目标为无 UIA 语义的纯自绘画布控件，将返回 status=\"requires_foreground\"（requiresForeground=true），绝不静默抢夺用户鼠标。"
        }))
    }
    #[cfg(target_os = "linux")]
    {
        let (display, (width, height), _) = linux::seat()?;
        Ok(json!({"platform":"linux","display":display,"size":[width,height],
            "notice":format!("这是 Nova 私有的虚拟桌面，用户看不到。先在你的 shell 里用 DISPLAY={display} 启动要操作的应用（如 DISPLAY={display} firefox &），再 screenshot/act 并带 background:true。座席没有窗口管理器，只有桌面视图，windows 列表为空。")}))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(json!({"platform":"macos","mode":"post-to-pid",
            "notice":"事件直接投递给窗口所属进程，不动真实光标与前台。键盘最稳；点击/滚动个别应用可能不响应，或被应用自行激活（结果会带 foregroundChanged）。"}))
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(unsupported())
    }
}

fn platform_ready() -> Result<()> {
    #[cfg(windows)]
    {
        super::privilege::check_session_ready()
    }
    #[cfg(target_os = "linux")]
    {
        linux::seat().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        if !mac::trusted() {
            return Err("后台输入需要「系统设置 → 隐私与安全性 → 辅助功能」授权 Nova，授权后重试".into());
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(unsupported())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn unsupported() -> String {
    "当前系统不支持后台无感操作；本次未执行，不会改用真实输入".into()
}

// ───────────────────────── Linux：私有 Xvfb 座席 ─────────────────────────

#[cfg(target_os = "linux")]
pub(super) use linux::{seat_grab, seat_settings, seat_surface};

/// 非 Linux 没有座席；这些入口只为让共用代码在所有平台编译，check_scope 已在到达前拒绝。
#[cfg(not(target_os = "linux"))]
pub(super) fn seat_surface() -> Result<super::Surface> {
    Err("该平台没有后台座席".into())
}
#[cfg(not(target_os = "linux"))]
pub(super) fn seat_grab() -> Result<xcap::image::RgbaImage> {
    Err("该平台没有后台座席".into())
}
#[cfg(not(target_os = "linux"))]
pub(super) fn seat_settings() -> Result<enigo::Settings> {
    Err("该平台没有后台座席".into())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{err, Surface};
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

    const SIZE: (u32, u32) = (1440, 900);
    /// 座席在剑来里的虚拟显示器 id 高位；低位是第几次拉起，座席重启后旧快照因 Surface 不同而失效。
    const SEAT_MONITOR: u32 = 0x5ea7_0000;
    static GENERATION: AtomicU32 = AtomicU32::new(0);
    // ponytail: 全进程一个座席，所有会话共用；要按会话隔离时改成 owner → Seat 的表。
    static SEAT: Mutex<Option<(Child, String, u32)>> = Mutex::new(None);
    /// Reuse a single X11 connection to the private Xvfb seat instead of reconnecting per frame.
    static SEAT_CONN: Mutex<Option<(String, x11rb::rust_connection::RustConnection, usize)>> = Mutex::new(None);

    /// 座席的 (DISPLAY, 尺寸, 第几代)；没有或已退出就重新拉起。
    pub(super) fn seat() -> Result<(String, (u32, u32), u32)> {
        let mut seat = SEAT.lock().map_err(|_| "座席锁不可用")?;
        if let Some((child, display, generation)) = seat.as_mut() {
            if child.try_wait().map_err(err)?.is_none() {
                return Ok((display.clone(), SIZE, *generation));
            }
        }
        let n = (200..300)
            .find(|n| !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
                && !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists())
            .ok_or("没有空闲的 X 显示号")?;
        let display = format!(":{n}");
        let mut command = Command::new("Xvfb");
        command
            .args([&display, "-screen", "0", &format!("{}x{}x24", SIZE.0, SIZE.1), "-nolisten", "tcp"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Nova 退出（含崩溃）时由内核带走座席，不留孤儿 Xvfb。
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| format!("无法启动 Xvfb（请先安装 xvfb）：{e}"))?;
        // 套接字文件出现不等于已经在监听，以真正连上为准。
        for _ in 0..80 {
            if x11rb::rust_connection::RustConnection::connect(Some(display.as_str())).is_ok() {
                let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
                *seat = Some((child, display.clone(), generation));
                return Ok((display, SIZE, generation));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(format!("Xvfb 在 2 秒内没有接受连接（{display}）"))
    }

    pub(crate) fn seat_surface() -> Result<Surface> {
        let (_, (width, height), generation) = seat()?;
        Ok(Surface { id: SEAT_MONITOR | generation, pid: None, x: 0, y: 0, width, height })
    }

    /// 输入走座席：Enigo 按实例指定 X 显示，不读也不改进程环境变量。
    pub(crate) fn seat_settings() -> Result<enigo::Settings> {
        Ok(enigo::Settings { x11_display: Some(seat()?.0), ..Default::default() })
    }

    pub(crate) fn seat_grab() -> Result<xcap::image::RgbaImage> {
        let (display, ..) = seat()?;
        let mut slot = SEAT_CONN.lock().unwrap_or_else(|p| p.into_inner());
        let needs_connect = slot.as_ref().is_none_or(|(d, _, _)| d != &display);
        if needs_connect {
            let (conn, screen) = x11rb::rust_connection::RustConnection::connect(Some(display.as_str())).map_err(err)?;
            *slot = Some((display.clone(), conn, screen));
        }
        let grab_with = |conn: &x11rb::rust_connection::RustConnection, screen_idx: usize| -> Result<xcap::image::RgbaImage> {
            let screen = &conn.setup().roots[screen_idx];
            let (width, height) = (screen.width_in_pixels, screen.height_in_pixels);
            let reply = conn
                .get_image(ImageFormat::Z_PIXMAP, screen.root, 0, 0, width, height, !0).map_err(err)?
                .reply().map_err(err)?;
            let bits = conn.setup().pixmap_formats.iter().find(|f| f.depth == reply.depth).map(|f| f.bits_per_pixel);
            if bits != Some(32) {
                return Err(format!("座席像素格式不受支持：depth={} bpp={bits:?}", reply.depth));
            }
            let rgba = reply.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
            xcap::image::RgbaImage::from_raw(width as u32, height as u32, rgba).ok_or_else(|| "座席截图尺寸异常".into())
        };
        if let Some((_, conn, screen_idx)) = slot.as_ref() {
            if let Ok(img) = grab_with(conn, *screen_idx) {
                return Ok(img);
            }
        }
        // Reconnect once if the cached X11 socket was reset.
        let (conn, screen) = x11rb::rust_connection::RustConnection::connect(Some(display.as_str())).map_err(err)?;
        let img = grab_with(&conn, screen)?;
        *slot = Some((display, conn, screen));
        Ok(img)
    }
}

// ───────────────────── macOS：事件直接投递给目标进程 ─────────────────────

/// 组合键解析，与平台无关，便于直接测试：返回 (修饰键, ANSI 物理键码)。
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Mods { pub shift: bool, pub ctrl: bool, pub alt: bool, pub cmd: bool }

/// ponytail: 键码按 ANSI/US 物理键位；非 US 布局下 Cmd+字母 可能对应到别的字符，需要时改查 TIS 布局表。
/// 使用 ANSI 物理键码也彻底绕开了 enigo 在后台线程调 Carbon `TISCopyCurrentKeyboardInputSource` 触发的 SIGTRAP。
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_combo(raw: &str) -> Result<(Mods, u16)> {
    let (mut mods, mut main) = (Mods::default(), None);
    for part in super::split_key_combo(raw) {
        match part.to_ascii_lowercase().as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" => mods.alt = true,
            "meta" | "super" | "cmd" | "win" => mods.cmd = true,
            key => {
                let (needs_shift, code) = mac_key_code(key).ok_or_else(|| format!("后台按键不支持：{part}"))?;
                if needs_shift {
                    mods.shift = true;
                }
                if main.replace(code).is_some() {
                    return Err("后台组合键只能有一个非修饰键".into());
                }
            }
        }
    }
    Ok((mods, main.ok_or("后台组合键需要一个非修饰键")?))
}

/// Maps key token (lowercase) to `(needs_shift, macOS ANSI CGKeyCode)` so both background CGEvent
/// and foreground Enigo (`Key::Other(code)`) avoid Carbon TIS main-thread assertions on macOS 10.15+.
#[cfg(any(target_os = "macos", test))]
pub(super) fn mac_key_code(name: &str) -> Option<(bool, u16)> {
    Some(match name {
        "a" => (false, 0), "s" => (false, 1), "d" => (false, 2), "f" => (false, 3),
        "h" => (false, 4), "g" => (false, 5), "z" => (false, 6), "x" => (false, 7),
        "c" => (false, 8), "v" => (false, 9), "b" => (false, 11), "q" => (false, 12),
        "w" => (false, 13), "e" => (false, 14), "r" => (false, 15), "y" => (false, 16),
        "t" => (false, 17),
        "1" => (false, 18), "2" => (false, 19), "3" => (false, 20), "4" => (false, 21),
        "6" => (false, 22), "5" => (false, 23), "=" | "equal" => (false, 24), "9" => (false, 25),
        "7" => (false, 26), "-" | "minus" => (false, 27), "8" => (false, 28), "0" => (false, 29),
        "]" | "bracketright" => (false, 30), "o" => (false, 31), "u" => (false, 32),
        "[" | "bracketleft" => (false, 33), "i" => (false, 34), "p" => (false, 35),
        "enter" | "return" => (false, 36), "l" => (false, 37), "j" => (false, 38),
        "'" | "quote" => (false, 39), "k" => (false, 40), ";" | "semicolon" => (false, 41),
        "\\" | "backslash" => (false, 42), "," | "comma" => (false, 43), "/" | "slash" => (false, 44),
        "n" => (false, 45), "m" => (false, 46), "." | "period" => (false, 47),
        "tab" => (false, 48), "space" => (false, 49), "`" | "backquote" | "grave" => (false, 50),
        "backspace" => (false, 51), "escape" | "esc" => (false, 53), "delete" => (false, 117),
        "home" => (false, 115), "end" => (false, 119), "pageup" => (false, 116), "pagedown" => (false, 121),
        "left" | "arrowleft" => (false, 123), "right" | "arrowright" => (false, 124),
        "down" | "arrowdown" => (false, 125), "up" | "arrowup" => (false, 126),
        "f1" => (false, 122), "f2" => (false, 120), "f3" => (false, 99), "f4" => (false, 118),
        "f5" => (false, 96), "f6" => (false, 97), "f7" => (false, 98), "f8" => (false, 100),
        "f9" => (false, 101), "f10" => (false, 109), "f11" => (false, 103), "f12" => (false, 111),
        // Shifted ANSI punctuation symbols:
        "+" | "plus" => (true, 24),
        "_" => (true, 27),
        "!" => (true, 18), "@" => (true, 19), "#" => (true, 20), "$" => (true, 21),
        "%" => (true, 23), "^" => (true, 22), "&" => (true, 26), "*" => (true, 28),
        "(" => (true, 25), ")" => (true, 29),
        "{" => (true, 33), "}" => (true, 30), "|" => (true, 42),
        ":" => (true, 41), "\"" => (true, 39),
        "<" => (true, 43), ">" => (true, 47), "?" => (true, 44), "~" => (true, 50),
        _ => return None,
    })
}

/// 后台键位表比 Enigo 窄：整批预校验，不能等前几个动作已执行后才发现按键不支持。
pub(super) fn validate(a: &Action) -> Result<()> {
    #[cfg(target_os = "macos")]
    if a.action == "press" {
        parse_combo(a.key.as_deref().ok_or("press 缺少key")?)?;
    }
    let _ = a;
    Ok(())
}

/// 把一个动作投给 `pid`。`at`/`to` 是屏幕全局坐标（点）；返回前绝不触碰真实输入设备。
#[cfg(target_os = "macos")]
pub(super) fn post(pid: i32, window: u32, at: (i32, i32), to: (i32, i32), a: &Action) -> Result<()> {
    mac::post(pid, window, at, to, a)
}
#[cfg(not(target_os = "macos"))]
pub(super) fn post(_: i32, _: u32, _: (i32, i32), _: (i32, i32), _: &Action) -> Result<()> {
    Err("该平台没有按进程投递事件的通道".into())
}

/// 真实前台窗口是否在后台批次中被应用自行改变（AppKit 可能在收到点击时激活应用）。
pub(super) fn foreground_notice(before: Option<(u32, u32)>, after: Option<(u32, u32)>) -> Option<Value> {
    (before != after).then(|| json!({"before":before,"after":after,
        "notice":"应用在后台收到输入后自行把窗口提到了前台，影响了用户；改用键盘或换不抢前台的方式，不要重放整批"}))
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventType, CGMouseButton, EventField, ScrollEventUnit};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    use std::time::Duration;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    /// 没有辅助功能授权时系统会静默丢弃事件，必须提前拦住，否则会得到「executed 但什么都没发生」。
    pub(super) fn trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    fn pause(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn failed<T>(_: T) -> String {
        "无法创建系统事件".into()
    }

    /// 按下并抬起一个物理键（带修饰键标志）。
    fn tap(source: &CGEventSource, pid: i32, code: u16, flags: CGEventFlags) -> Result<()> {
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(source.clone(), code, down).map_err(failed)?;
            event.set_flags(flags);
            event.post_to_pid(pid);
            pause(8);
        }
        Ok(())
    }

    /// CGEventKeyboardSetUnicodeString 一次最多可靠地带 20 个字符；输入文本忽略所有修饰键。
    fn type_text(source: &CGEventSource, pid: i32, text: &str) -> Result<()> {
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(20) {
            let chunk: String = chunk.iter().collect();
            for down in [true, false] {
                let event = CGEvent::new_keyboard_event(source.clone(), 0, down).map_err(failed)?;
                event.set_string(&chunk);
                event.set_flags(CGEventFlags::CGEventFlagNull);
                event.post_to_pid(pid);
            }
            pause(8);
        }
        Ok(())
    }

    pub(super) fn post(pid: i32, window: u32, at: (i32, i32), to: (i32, i32), a: &Action) -> Result<()> {
        // Private 状态源：用户此刻按住的真实修饰键不会混进我们的事件。
        let source = CGEventSource::new(CGEventSourceStateID::Private).map_err(failed)?;
        let point = |p: (i32, i32)| CGPoint::new(p.0 as f64, p.1 as f64);
        let button = match a.button.as_deref() {
            Some("right") => (CGMouseButton::Right, CGEventType::RightMouseDown, CGEventType::RightMouseUp, CGEventType::RightMouseDragged),
            Some("middle") => (CGMouseButton::Center, CGEventType::OtherMouseDown, CGEventType::OtherMouseUp, CGEventType::OtherMouseDragged),
            _ => (CGMouseButton::Left, CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, CGEventType::LeftMouseDragged),
        };
        let mouse = |kind: CGEventType, p: (i32, i32), click: i64| -> Result<()> {
            let event = CGEvent::new_mouse_event(source.clone(), kind, point(p), button.0).map_err(failed)?;
            event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click);
            // 告诉 AppKit 这个点属于哪个窗口：投递给进程时不会经过 WindowServer 的命中测试。
            event.set_integer_value_field(EventField::MOUSE_EVENT_WINDOW_UNDER_MOUSE_POINTER, window as i64);
            event.set_integer_value_field(EventField::MOUSE_EVENT_WINDOW_UNDER_MOUSE_POINTER_THAT_CAN_HANDLE_THIS_EVENT, window as i64);
            event.post_to_pid(pid);
            Ok(())
        };
        let hover = |p: (i32, i32)| mouse(CGEventType::MouseMoved, p, 0);
        let click = |p: (i32, i32), count: i64| -> Result<()> {
            mouse(button.1, p, count)?;
            pause(25);
            mouse(button.2, p, count)
        };
        match a.action.as_str() {
            "move" => hover(at)?,
            "click" => {
                hover(at)?;
                click(at, 1)?;
            }
            "double_click" => {
                hover(at)?;
                click(at, 1)?;
                pause(60);
                click(at, 2)?;
            }
            "drag" => {
                hover(at)?;
                mouse(button.1, at, 1)?;
                for i in 1..=12i64 {
                    let step = |from: i32, end: i32| (from as i64 + (end as i64 - from as i64) * i / 12) as i32;
                    mouse(button.3, (step(at.0, to.0), step(at.1, to.1)), 1)?;
                    pause(16);
                }
                mouse(button.2, to, 1)?;
            }
            "scroll" => {
                hover(at)?;
                let delta = a.delta.unwrap_or(0);
                let horizontal = a.axis.as_deref() == Some("horizontal");
                // 与 Enigo 同号：delta>0 向下/向右。
                let (w1, w2) = if horizontal { (0, -delta.signum()) } else { (-delta.signum(), 0) };
                for _ in 0..delta.unsigned_abs() {
                    let event = CGEvent::new_scroll_event(source.clone(), ScrollEventUnit::LINE, if horizontal { 2 } else { 1 }, w1, w2, 0).map_err(failed)?;
                    event.set_location(point(at));
                    event.post_to_pid(pid);
                    pause(8);
                }
            }
            "type" => {
                // 换行/制表符作为文本块首字符时 SetUnicodeString 会静默失败，拆成真实的 Return/Tab 键。
                let mut text = String::new();
                for c in a.text.as_deref().unwrap_or_default().replace("\r\n", "\n").chars() {
                    match c {
                        '\n' | '\r' | '\t' => {
                            type_text(&source, pid, &std::mem::take(&mut text))?;
                            tap(&source, pid, if c == '\t' { 48 } else { 36 }, CGEventFlags::CGEventFlagNull)?;
                        }
                        _ => text.push(c),
                    }
                }
                type_text(&source, pid, &text)?;
            }
            "press" => {
                let (mods, code) = parse_combo(a.key.as_deref().ok_or("press 缺少key")?)?;
                let mut flags = CGEventFlags::CGEventFlagNull;
                for (on, flag) in [(mods.shift, CGEventFlags::CGEventFlagShift), (mods.ctrl, CGEventFlags::CGEventFlagControl),
                    (mods.alt, CGEventFlags::CGEventFlagAlternate), (mods.cmd, CGEventFlags::CGEventFlagCommand)] {
                    if on { flags |= flag; }
                }
                tap(&source, pid, code, flags)?;
            }
            "wait" => pause(a.ms.unwrap_or(250)),
            _ => unreachable!(),
        }
        Ok(())
    }

    // ───────── macOS 前台能力补齐：AXUIElement 控件树 / activate / 剪贴板粘贴 / 光标位置 ─────────

    use std::ffi::c_void;

    #[derive(Clone, Debug)]
    pub(crate) struct AxItem {
        pub role: String,
        pub name: String,
        pub value: Option<String>,
        pub rect: (i32, i32, i32, i32),
        pub depth: usize,
        pub disabled: bool,
        pub editable: bool,
    }

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFArrayRef = *const c_void;
    type AXUIElementRef = *const c_void;
    type AXValueRef = *const c_void;
    type CFAllocatorRef = *const c_void;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGSize { width: f64, height: f64 }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
        fn CFArrayGetTypeID() -> usize;
        fn CFArrayGetCount(array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFArrayRef, idx: isize) -> CFTypeRef;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external: bool,
        ) -> CFStringRef;
        fn CFStringGetLength(s: CFStringRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, encoding: u32) -> isize;
        fn CFStringGetCString(s: CFStringRef, buf: *mut u8, buf_size: isize, encoding: u32) -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
        fn AXValueGetValue(value: AXValueRef, value_type: u32, out: *mut c_void) -> bool;
    }

    struct CfOwned(CFTypeRef);
    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0); }
            }
        }
    }

    unsafe fn cf_str(s: &str) -> CfOwned {
        CfOwned(CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            false,
        ))
    }

    unsafe fn cf_to_string(cf: CFTypeRef) -> Option<String> {
        if cf.is_null() || CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(cf);
        let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max <= 1 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; max as usize];
        if CFStringGetCString(cf, buf.as_mut_ptr(), max, K_CF_STRING_ENCODING_UTF8) {
            let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Some(String::from_utf8_lossy(&buf[..nul]).trim().to_string())
        } else {
            None
        }
    }

    unsafe fn ax_attr(el: AXUIElementRef, name: &str) -> Option<CfOwned> {
        let attr = cf_str(name);
        if attr.0.is_null() {
            return None;
        }
        let mut out: CFTypeRef = std::ptr::null();
        if AXUIElementCopyAttributeValue(el, attr.0, &mut out) == 0 && !out.is_null() {
            Some(CfOwned(out))
        } else {
            None
        }
    }

    unsafe fn ax_rect(el: AXUIElementRef) -> Option<(i32, i32, i32, i32)> {
        let pos_val = ax_attr(el, "AXPosition")?;
        let size_val = ax_attr(el, "AXSize")?;
        let mut pt = CGPoint::new(0.0, 0.0);
        let mut sz = CGSize::default();
        if !AXValueGetValue(pos_val.0, K_AX_VALUE_CGPOINT_TYPE, (&mut pt as *mut CGPoint).cast()) {
            return None;
        }
        if !AXValueGetValue(size_val.0, K_AX_VALUE_CGSIZE_TYPE, (&mut sz as *mut CGSize).cast()) {
            return None;
        }
        let (w, h) = (sz.width.round() as i32, sz.height.round() as i32);
        (w >= 4 && h >= 4).then_some((pt.x.round() as i32, pt.y.round() as i32, w, h))
    }

    pub(crate) fn cursor_position() -> Option<(i32, i32)> {
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
        let event = CGEvent::new(source).ok()?;
        let pt = event.location();
        Some((pt.x.round() as i32, pt.y.round() as i32))
    }

    /// Activates an application window on macOS natively via `AXRaise` + `AXFrontmost` (zero
    /// `osascript` / System Events Automation permission prompt), falling back to `osascript` only if needed.
    pub(crate) fn activate_window(pid: u32, title: &str) -> Result<()> {
        if !trusted() {
            return Err("macOS 激活窗口需要「系统设置 → 隐私与安全性 → 辅助功能」授权 Nova".into());
        }
        let mut frontmost_ok = false;
        unsafe {
            let app = CfOwned(AXUIElementCreateApplication(pid as i32));
            if !app.0.is_null() {
                if let Some(windows) = ax_attr(app.0, "AXWindows") {
                    if CFGetTypeID(windows.0) == CFArrayGetTypeID() {
                        let count = CFArrayGetCount(windows.0);
                        let raise = cf_str("AXRaise");
                        for i in 0..count {
                            let win = CFArrayGetValueAtIndex(windows.0, i);
                            if win.is_null() { continue; }
                            let win_title = ax_attr(win, "AXTitle").and_then(|v| cf_to_string(v.0)).unwrap_or_default();
                            if title.is_empty() || win_title == title || count == 1 {
                                let _ = AXUIElementPerformAction(win, raise.0);
                                break;
                            }
                        }
                    }
                }
                let frontmost = cf_str("AXFrontmost");
                if !frontmost.0.is_null() && AXUIElementSetAttributeValue(app.0, frontmost.0, kCFBooleanTrue) == 0 {
                    frontmost_ok = true;
                }
            }
        }
        if frontmost_ok {
            return Ok(());
        }
        let script = format!(
            "tell application \"System Events\" to set frontmost of first process whose unix id is {pid} to true"
        );
        let status = std::process::Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map_err(|e| format!("macOS 激活窗口失败：{e}"))?;
        if !status.success() {
            return Err("macOS 未能激活目标窗口；请确认辅助功能与自动化权限".into());
        }
        Ok(())
    }

    /// CJK-safe foreground paste on macOS: backs up plain text via `pbpaste`, writes via `pbcopy`
    /// with `LC_CTYPE=UTF-8`, sends physical ANSI Cmd+V (`Key::Other(9)`, never `Key::Unicode`
    /// which crashes via Carbon TIS main-thread assertion on Tokio blocking threads), then restores.
    pub(crate) fn paste_text(enigo: &mut enigo::Enigo, text: &str) -> Result<()> {
        use enigo::{Direction, Key, Keyboard};
        use std::io::Write;
        use std::process::{Command, Stdio};
        if text.is_empty() {
            return Ok(());
        }
        let backup = Command::new("pbpaste")
            .env("LC_CTYPE", "UTF-8")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout);
        let mut child = Command::new("pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("无法写入 macOS 剪贴板：{e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| format!("写入 macOS 剪贴板失败：{e}"))?;
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("pbcopy 写入失败".into());
        }
        pause(20);
        // kVK_ANSI_V = 9: bypasses Carbon TISCopyCurrentKeyboardInputSource() on non-main thread!
        let pressed = enigo.key(Key::Meta, Direction::Press)
            .and_then(|_| enigo.key(Key::Other(9), Direction::Click));
        let released = enigo.key(Key::Meta, Direction::Release);
        pause(120);
        if let Some(orig) = backup {
            if let Ok(mut restore) = Command::new("pbcopy")
                .env("LC_CTYPE", "UTF-8")
                .stdin(Stdio::piped())
                .spawn()
            {
                if let Some(mut stdin) = restore.stdin.take() {
                    let _ = stdin.write_all(&orig);
                }
                let _ = restore.wait();
            }
        }
        pressed.map_err(|e| e.to_string())?;
        released.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Bounded BFS over macOS AXUIElement tree for a target PID.
    /// Wakes Electron/Chromium apps (`AXEnhancedUserInterface` + `AXManualAccessibility`) and reads
    /// `AXRole` first so non-interactive containers skip 4-5 unnecessary AX attribute IPCs.
    pub(crate) fn collect_ax_elements(
        pid: u32,
        max_depth: usize,
        max_items: usize,
        filter: Option<&str>,
    ) -> Result<Vec<AxItem>> {
        if !trusted() {
            return Err("macOS 控件树需要「系统设置 → 隐私与安全性 → 辅助功能」授权 Nova".into());
        }
        let filter_low = filter.map(str::to_lowercase);
        let started = std::time::Instant::now();
        let deadline = Duration::from_millis(220);
        let mut items = Vec::new();
        let mut visited = 0usize;
        unsafe {
            let app = CfOwned(AXUIElementCreateApplication(pid as i32));
            if app.0.is_null() {
                return Err("无法访问目标应用的可访问性树".into());
            }
            for wake_attr in ["AXEnhancedUserInterface", "AXManualAccessibility"] {
                let k = cf_str(wake_attr);
                if !k.0.is_null() {
                    let _ = AXUIElementSetAttributeValue(app.0, k.0, kCFBooleanTrue);
                }
            }
            let Some(windows) = ax_attr(app.0, "AXWindows") else {
                return Ok(items);
            };
            if CFGetTypeID(windows.0) != CFArrayGetTypeID() {
                return Ok(items);
            }
            let mut queue: std::collections::VecDeque<(CfOwned, usize)> =
                std::collections::VecDeque::new();
            let count = CFArrayGetCount(windows.0);
            for i in 0..count.min(4) {
                let w = CFArrayGetValueAtIndex(windows.0, i);
                if !w.is_null() {
                    queue.push_back((CfOwned(CFRetain(w)), 0));
                }
            }
            while let Some((el_owned, depth)) = queue.pop_front() {
                let el = el_owned.0;
                visited += 1;
                if visited > 480 || started.elapsed() > deadline || items.len() >= max_items {
                    break;
                }
                let role = ax_attr(el, "AXRole").and_then(|v| cf_to_string(v.0)).unwrap_or_default();
                let interactive = matches!(
                    role.as_str(),
                    "AXButton" | "AXTextField" | "AXTextArea" | "AXCheckBox" | "AXRadioButton"
                        | "AXPopUpButton" | "AXMenuButton" | "AXMenuItem" | "AXLink" | "AXTab"
                        | "AXComboBox" | "AXSearchField" | "AXSlider" | "AXRow" | "AXCell"
                );
                if depth > 0 && interactive {
                    let title = ax_attr(el, "AXTitle").and_then(|v| cf_to_string(v.0)).unwrap_or_default();
                    let desc = if title.is_empty() {
                        ax_attr(el, "AXDescription").and_then(|v| cf_to_string(v.0)).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let name = if !title.is_empty() { title } else { desc };
                    let disabled = ax_attr(el, "AXEnabled")
                        .filter(|v| CFGetTypeID(v.0) == CFBooleanGetTypeID())
                        .map(|v| !CFBooleanGetValue(v.0))
                        .unwrap_or(false);
                    let editable = !disabled && matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField");
                    if !name.is_empty() || editable {
                        let matched = filter_low.as_deref().is_none_or(|f| {
                            name.to_lowercase().contains(f) || role.to_lowercase().contains(f)
                        });
                        if matched {
                            if let Some(rect) = ax_rect(el) {
                                let value = if editable {
                                    ax_attr(el, "AXValue").and_then(|v| cf_to_string(v.0)).filter(|s| !s.is_empty())
                                } else {
                                    None
                                };
                                items.push(AxItem {
                                    role,
                                    name: name.chars().take(100).collect(),
                                    value: value.map(|v| v.chars().take(80).collect()),
                                    rect,
                                    depth,
                                    disabled,
                                    editable,
                                });
                                if items.len() >= max_items {
                                    break;
                                }
                            }
                        }
                    }
                }
                if depth < max_depth {
                    if let Some(children) = ax_attr(el, "AXChildren") {
                        if CFGetTypeID(children.0) == CFArrayGetTypeID() {
                            let ccount = CFArrayGetCount(children.0).min(48);
                            for ci in 0..ccount {
                                let child = CFArrayGetValueAtIndex(children.0, ci);
                                if !child.is_null() {
                                    queue.push_back((CfOwned(CFRetain(child)), depth + 1));
                                }
                            }
                        }
                    }
                }
            }
            drop(windows);
        }
        Ok(items)
    }
}

#[cfg(target_os = "macos")]
pub(super) use mac::{activate_window as mac_activate_window, collect_ax_elements as mac_collect_ax, cursor_position as mac_cursor_position, paste_text as mac_paste_text};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_split_modifiers_from_one_physical_key() {
        let (mods, code) = parse_combo("Cmd+Shift+4").unwrap();
        assert_eq!((mods, code), (Mods { cmd: true, shift: true, ..Default::default() }, 21));
        assert_eq!(parse_combo("Enter").unwrap().1, 36);
        assert_eq!(parse_combo("ctrl+left").unwrap(), (Mods { ctrl: true, ..Default::default() }, 123));
        assert_eq!(parse_combo("Cmd+V").unwrap(), (Mods { cmd: true, ..Default::default() }, 9));
        assert_eq!(parse_combo("Cmd+A").unwrap(), (Mods { cmd: true, ..Default::default() }, 0));
        assert_eq!(parse_combo("Cmd++").unwrap(), (Mods { cmd: true, shift: true, ..Default::default() }, 24));
        assert_eq!(parse_combo("?").unwrap(), (Mods { shift: true, ..Default::default() }, 44));
        assert_eq!(mac_key_code("v"), Some((false, 9)));
        assert_eq!(mac_key_code("@"), Some((true, 19)));
        // 只有修饰键、两个主键、未知键都必须在发送任何事件之前被拒绝。
        assert!(parse_combo("cmd+shift").is_err());
        assert!(parse_combo("a+b").is_err());
        assert!(parse_combo("你").is_err());
    }

    #[test]
    fn scope_matches_each_platforms_background_surface() {
        let needs_window = cfg!(any(target_os = "macos", windows));
        assert!(check_scope(needs_window).is_ok());
        assert!(check_scope(!needs_window).is_err());
    }

    #[test]
    fn scope_guard_resets_even_when_nested_work_fails() {
        assert!(!active());
        {
            let _off = enter(false).unwrap();
            assert!(!active());
        }
        ACTIVE.with(|a| a.set(true));
        drop(Scope(true));
        assert!(!active());
    }
}

/// 端到端：真实 Xvfb 座席 + 一个 X 客户端窗口，验证后台截图、点击、键入确实只落在座席里。
/// 没装 Xvfb 时跳过（与 desktop_smoke 一样依赖本机环境）。
#[cfg(all(test, target_os = "linux"))]
mod seat_e2e {
    use super::super::{input_activity, run};
    use super::*;
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, EventMask, WindowClass};
    use x11rb::protocol::Event;

    /// 剑来同一时刻只允许一个调用；并行的其它测试占着桌面锁时重试。
    fn call(args: Value) -> Value {
        for _ in 0..150 {
            match run("seat-e2e".into(), args.clone()) {
                Ok(v) if v["error"].as_str().is_some_and(|e| e.contains("请勿并行")) => {}
                Ok(v) => return v,
                Err(e) if e.contains("请勿并行") => {}
                Err(e) => panic!("{args}: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("桌面锁一直被占用");
    }

    #[test]
    fn seat_screenshot_click_and_type_reach_only_the_private_display() {
        let display = match linux::seat() {
            Ok((display, ..)) => display,
            Err(e) => return eprintln!("跳过：无法启动座席：{e}"),
        };
        // 客户端窗口：纯红 200x200，位于座席 (100,100)。
        let (conn, n) = x11rb::rust_connection::RustConnection::connect(Some(display.as_str())).unwrap();
        let screen = &conn.setup().roots[n];
        let window = conn.generate_id().unwrap();
        conn.create_window(screen.root_depth, window, screen.root, 100, 100, 200, 200, 0, WindowClass::INPUT_OUTPUT, 0,
            &CreateWindowAux::new().background_pixel(0x00ff_0000).event_mask(EventMask::BUTTON_PRESS | EventMask::KEY_PRESS)).unwrap();
        conn.map_window(window).unwrap();
        conn.flush().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let injected_before = input_activity().0;

        let shot = call(json!({"operation":"screenshot","background":true}));
        assert_eq!(shot["background"], true, "{shot}");
        let path = shot["images"][0]["path"].as_str().unwrap().to_string();
        let pixel = *xcap::image::open(&path).unwrap().to_rgba8().get_pixel(150, 150);
        assert_eq!(pixel.0, [255, 0, 0, 255], "后台截图应读到座席里的红色窗口");

        // 模式必须一致：后台快照上不带 background 的 act 不得执行，更不能落到真实输入。
        let act = |background: Option<bool>| {
            let mut args = json!({"operation":"act","snapshotId":shot["snapshotId"],"imageId":shot["images"][0]["imageId"],
                "feedback":"none","actions":[{"action":"click","x":150,"y":150},{"action":"type","text":"hi"},{"action":"press","key":"Enter"}]});
            if let Some(b) = background { args["background"] = json!(b); }
            call(args)
        };
        let refused = act(None);
        assert_eq!(refused["status"], "not_executed", "{refused}");
        assert_eq!(refused["completedActions"], 0);
        assert!(refused["error"].as_str().unwrap().contains("后台截图"), "{refused}");

        // 被拒绝的调用不消耗快照；同一快照上正确的后台 act 执行。
        let done = act(Some(true));
        assert_eq!(done["status"], "executed", "{done}");
        assert_eq!(done["completedActions"], 3);

        let (mut clicks, mut keys) = (vec![], 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !(clicks.len() == 1 && keys >= 3) {
            match conn.poll_for_event().unwrap() {
                Some(Event::ButtonPress(e)) => clicks.push((e.event_x, e.event_y)),
                Some(Event::KeyPress(_)) => keys += 1,
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert_eq!(clicks, vec![(50, 50)], "点击应以窗口内相对坐标落在座席窗口上");
        assert!(keys >= 3, "h、i、Enter 都应送达座席窗口，实际 {keys}");
        assert_eq!(input_activity().0, injected_before, "后台输入不得记为真实注入，否则会掩盖用户自己的操作");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn background_flag_is_rejected_where_it_cannot_apply() {
        for args in [json!({"operation":"activate","windowId":1,"background":true}),
                     json!({"operation":"screenshot","monitorId":1,"background":true})] {
            let error = run("seat-e2e".into(), args).unwrap_err();
            assert!(error.contains("background") || error.contains("后台"), "{error}");
        }
    }
}
