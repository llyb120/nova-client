//! 剑来接手桌面时的可见提示：屏幕边缘呼吸光效 + 剑形鼠标指针（仅 Windows）。
//! 不影响剑来自己的判断：光效层 WDA_EXCLUDEFROMCAPTURE 排除在所有截图之外（不支持时直接不显示），
//! 鼠标穿透、不可激活，并以无标题 WS_EX_TOOLWINDOW 避开 xcap 窗口枚举（前台/遮挡校验看不到它）；
//! 系统截图本就不含鼠标指针，换指针样式不改变任何截图像素。
use std::{
    ptr::null_mut,
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, WebviewWindow};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS},
    UI::WindowsAndMessaging::*,
};

/// 会话回合仍在运行时保持（模型看图思考、两次剑来调用之间不断开）；回合结束即收起。
/// 回合还在跑但这么久没再碰桌面，说明已转去做别的事（或卡住），也收起。
const IDLE_CAP: Duration = Duration::from_secs(60);
/// 外部 MCP 调用方不是 Nova 会话，看不到回合状态，只能按时间保持。
const EXTERNAL_LINGER: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(500);
const LABEL: &str = "agent-glow";
static APP: OnceLock<AppHandle> = OnceLock::new();
struct State { holds: u32, generation: u64, last: Option<Instant>, watching: bool }
static STATE: Mutex<State> = Mutex::new(State { holds: 0, generation: 0, last: None, watching: false });
static CURSOR: AtomicBool = AtomicBool::new(false);
/// 剑谱录制中：暖金慢呼吸 +「剑谱录制中」标签 + 带录制圆点的箭头指针，与剑来的天蓝 + 剑互斥（录制中剑来不接手桌面）。
static RECORDING: AtomicBool = AtomicBool::new(false);
/// 开始录制时的指针位置（屏幕物理像素）：按钮/快捷键触发处，涟漪从这里铺满屏幕。
static ORIGIN: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// 光效页当前加载的查询串；锁住整个 show，剑来与剑谱的显示互斥，不会各自以为页面已是自己的颜色。
static LOADED: Mutex<String> = Mutex::new(String::new());
/// 系统不支持把光效排除出截图时只报一次，之后不再建窗口；剑形指针不受影响（指针从不进截图）。
static OVERLAY_OFF: AtomicBool = AtomicBool::new(false);
/// 永久关闭的原因前缀（结构性问题）；其余失败当做一次性的，下次调用再试。
const FATAL: &str = "不再重试：";
/// 光效亮着时用户亲手按下 Esc 的时刻（毫秒，0 为没有）；剑来注入的 Esc 带 INJECTED 标记，不算。
static ESC_AT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// 用户最近一次真实物理键鼠输入时刻（毫秒，0 为未记录）；注入输入（INJECTED / LOWER_IL_INJECTED）绝不计入。
static LAST_PHYSICAL_USER_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Active desktop control lease window: physical user input interrupts immediately while Jianlai
/// holds a recent control lease (`<= 5s` since last bot mutating action), whereas cold/idle entry
/// (first mutating call of a turn, or `> 5s` idle) re-anchors cleanly instead of false-aborting
/// on stale pre-turn user mouse/key input (e.g. clicking Send or lifting hand off mouse).
pub(crate) const ACTIVE_CONTROL_LEASE_MS: u64 = 5_000;
static LAST_BOT_CONTROL_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static HAS_PHYS_POS: AtomicBool = AtomicBool::new(false);
static LAST_PHYS_POS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn is_within_window(last_ms: i64, now_ms: i64, window_ms: u64) -> bool {
    last_ms > 0 && now_ms >= last_ms && (now_ms - last_ms) as u64 <= window_ms
}

/// Pure policy deciding whether mutating desktop action entry should immediately yield
/// `user_intervened`:
/// - Physical `Esc` emergency stop always aborts within `window_ms`;
/// - Physical mouse/key input aborts ONLY when Jianlai already holds an active control lease
///   (`last_bot_control_ms` within `lease_ms`), never on cold/idle first-action-of-turn entry!
pub(crate) fn should_abort_on_mutating_entry(
    now_ms: i64,
    last_bot_control_ms: i64,
    last_physical_user_ms: i64,
    esc_at_ms: i64,
    lease_ms: u64,
    window_ms: u64,
) -> bool {
    if is_within_window(esc_at_ms, now_ms, window_ms) {
        return true;
    }
    if !is_within_window(last_bot_control_ms, now_ms, lease_ms) {
        return false;
    }
    is_within_window(last_physical_user_ms, now_ms, window_ms)
}

/// 自 ms 起用户是否按 Esc 叫停过。
pub(crate) fn escaped_since(ms: i64) -> bool {
    let at = ESC_AT.load(Ordering::Acquire);
    at != 0 && at >= ms
}

/// 最近 `window_ms` 毫秒内是否检测到用户真实物理键鼠输入（过滤一切注入事件与微小鼠标抖动）。
pub(crate) fn user_intervened_recently(window_ms: u64) -> bool {
    let now = crate::threads::now_ms();
    let last = LAST_PHYSICAL_USER_MS.load(Ordering::Acquire);
    is_within_window(last, now, window_ms)
        || is_within_window(ESC_AT.load(Ordering::Acquire), now, window_ms)
}

/// Entry gate for mutating desktop calls (`activate`, `act`, screen-space `act`):
/// - If Jianlai already holds a recent active control lease (`<= 5s`), yields immediately (`true`)
///   when physical user input was detected within `window_ms`;
/// - If cold/idle (first mutating call of a session/turn, or `> 5s` since last bot mutating action),
///   anchors the current physical cursor position, clears stale pre-turn physical input timestamp,
///   arms the active control lease, and returns `false` so genuine user input *during* execution or
///   *between back-to-back steps* still interrupts within `1ms`.
pub(crate) fn begin_mutating_desktop_action(window_ms: u64) -> bool {
    let now = crate::threads::now_ms();
    let last_bot = LAST_BOT_CONTROL_MS.load(Ordering::Acquire);
    let last_phys = LAST_PHYSICAL_USER_MS.load(Ordering::Acquire);
    let esc_at = ESC_AT.load(Ordering::Acquire);
    if should_abort_on_mutating_entry(
        now,
        last_bot,
        last_phys,
        esc_at,
        ACTIVE_CONTROL_LEASE_MS,
        window_ms,
    ) {
        return true;
    }
    if !is_within_window(last_bot, now, ACTIVE_CONTROL_LEASE_MS) {
        let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } != 0 {
            record_bot_cursor_pos(pt.x, pt.y);
        }
        LAST_PHYSICAL_USER_MS.store(0, Ordering::Release);
    }
    LAST_BOT_CONTROL_MS.store(now, Ordering::Release);
    false
}

/// Refreshes the active desktop control lease timestamp after a mutating bot action executes.
pub(crate) fn mark_bot_control_active() {
    LAST_BOT_CONTROL_MS.store(crate::threads::now_ms(), Ordering::Release);
}

/// Releases the active desktop control lease when a turn ends and hands control back to the user.
pub(crate) fn clear_bot_control_lease() {
    LAST_BOT_CONTROL_MS.store(0, Ordering::Release);
}

/// Synchronizes the physical-hook cursor anchor whenever Jianlai repositions the pointer via
/// `SetCursorPos` / `SendInput`, preventing unflagged `SetCursorPos` / window-reflow `WM_MOUSEMOVE`
/// echoes or small mixed-DPI / micro-bump jitter from false-triggering `user_intervened`.
pub(crate) fn record_bot_cursor_pos(x: i32, y: i32) {
    let packed = ((x as u32 as u64) << 32) | (y as u32 as u64);
    LAST_PHYS_POS.store(packed, Ordering::Release);
    HAS_PHYS_POS.store(true, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn set_last_physical_user_ms_for_test(ms: i64) {
    LAST_PHYSICAL_USER_MS.store(ms, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn set_last_bot_control_ms_for_test(ms: i64) {
    LAST_BOT_CONTROL_MS.store(ms, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn set_esc_at_for_test(ms: i64) {
    ESC_AT.store(ms, Ordering::Release);
}

/// Minimum Euclidean `WM_MOUSEMOVE` displacement (pixels) before treating an uninjected move as
/// intentional human takeover; clicks, wheel ticks, drags, keys, and `Esc` still yield immediately.
const MOUSE_MOVE_INTERVENTION_PX: i64 = 20;
const MOUSE_MOVE_INTERVENTION_SQ: i64 = MOUSE_MOVE_INTERVENTION_PX * MOUSE_MOVE_INTERVENTION_PX;

pub(crate) fn is_physical_key_event(wparam: u32, flags: u32) -> bool {
    matches!(wparam, WM_KEYDOWN | WM_SYSKEYDOWN)
        && (flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED)) == 0
}

pub(crate) fn is_physical_mouse_event(
    wparam: u32,
    flags: u32,
    pt: (i32, i32),
    prev: Option<(i32, i32)>,
) -> (bool, Option<(i32, i32)>) {
    if (flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0 {
        // Track bot-injected cursor landings so subsequent window-focus `WM_MOUSEMOVE(0px)` or
        // small DPI jitter at the bot's new cursor never compares against a stale pre-bot point!
        return (false, Some(pt));
    }
    match wparam {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => (true, Some(pt)),
        WM_MOUSEMOVE => match prev {
            None => (false, Some(pt)),
            Some((px, py)) => {
                let dx = pt.0 as i64 - px as i64;
                let dy = pt.1 as i64 - py as i64;
                // Require `> 20px` Euclidean displacement (`dx^2 + dy^2 > 400`) from the last anchor:
                // ignores accidental desk bumps / optical sensor micro-jitter while accumulating
                // genuine smooth human movement past 20px immediately.
                if dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
                    > MOUSE_MOVE_INTERVENTION_SQ
                {
                    (true, Some(pt))
                } else {
                    (false, Some((px, py)))
                }
            }
        },
        _ => (false, prev),
    }
}

pub(crate) fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    // ponytail: 进程被强杀时品牌指针会留到下次启动/注销；这里无条件恢复用户的指针方案。
    restore_cursor();
    // 低级键鼠钩子不再常驻：只有真正接手桌面（hold）时才挂，收起即卸载。
}

/// 只看窗口列表/截图不算接手：只给已点亮的光效续期，从不点亮。
pub(crate) fn touch() {
    let mut s = STATE.lock().unwrap();
    if s.watching { s.last = Some(Instant::now()); }
}

/// 剑来拿到输入闸门（真正要动鼠标键盘/切窗）时才点亮；整批输入期间都保持，外部调用方也不会中途熄灭。
/// 显示在后台线程完成，从不阻塞工具。锁序：`STATE` -> `esc::HOOK_LOCK`（钩子回调不取任何锁）。
pub(crate) fn hold() {
    let mut s = STATE.lock().unwrap();
    s.holds += 1;
    s.generation += 1;
    // 刚开始接手桌面时按需挂上物理键鼠钩子：Esc 急停与物理输入退让只在接手期间有意义。
    if APP.get().is_some() { esc::ensure_installed(); }
    if !s.watching { s.watching = true; std::thread::spawn(watch); }
}

pub(crate) fn release() {
    let mut s = STATE.lock().unwrap();
    s.holds = s.holds.saturating_sub(1);
    s.last = Some(Instant::now());
}

/// 剑谱开始/停止录制。剑来的光效若还在延时保持，watch 看到录制后自行退出、不再收起。
pub(crate) fn recording(on: bool) {
    RECORDING.store(on, Ordering::Release);
    if on {
        // 点按钮开始时指针就停在按钮上；快捷键开始则从指针所在处起涟漪。
        let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        *ORIGIN.lock().unwrap() = (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y));
    }
    let Some(app) = APP.get() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        // 持 STATE 锁：剑来 watch 的「收起」要么排在前面，要么看到录制后退出，不会把刚亮起的暖金光效收掉。
        let _state = STATE.lock().unwrap();
        // 停止后马上又开始时，两个线程的先后不定：只执行与当前状态一致的那个，迟到的「收起」不会熄掉新录制。
        if RECORDING.load(Ordering::Acquire) != on { return; }
        if !on { hide(&app); }
        else {
            // 剑来若还挂着物理钩子，立刻卸掉：录制期间不做退让判定，也不必等 watch 自己收起。
            esc::uninstall();
            brand_cursor(true);
            if !OVERLAY_OFF.load(Ordering::Relaxed) {
                if let Err(e) = show(&app) { eprintln!("[agent-glow] {e}"); }
            }
        }
    });
}

/// 退出时只恢复指针并卸钩子：不等待 UI 线程，窗口随进程销毁。
pub(crate) fn exit() {
    esc::uninstall();
    if CURSOR.load(Ordering::Acquire) { restore_cursor(); }
}

fn any_running(app: &AppHandle) -> bool {
    let Some(state) = app.try_state::<crate::AppState>() else { return false };
    // 只看占着桌面的那个会话：别的会话还在跑不该让光效一直亮着。
    let owner = crate::jianlai::desktop_owner().and_then(|o| crate::owner_thread(&state, &o));
    let Ok(store) = state.store.lock() else { return false };
    store.threads.iter().any(|t| owner.as_ref().map_or(true, |id| *id == t.id) && crate::is_running(&state, t))
}

fn wanted(holds: u32, idle: Duration, running: bool, saw_running: bool) -> bool {
    holds > 0 || idle < if running { IDLE_CAP } else if saw_running { Duration::ZERO } else { EXTERNAL_LINGER }
}

/// 正在亮着的光效轮数；>0 时用户按 Esc 才叫停（计数而非布尔：旧一轮收尾与新一轮点亮可能交错）。
static LIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn watch() {
    LIT.fetch_add(1, Ordering::AcqRel);
    watch_lit();
    LIT.fetch_sub(1, Ordering::AcqRel);
}

/// 低级键鼠钩子：**仅在剑来真正接手桌面期间挂载**（`hold` 时装上、光效收起即卸载），空闲时零钩子开销，
/// 1) 所有真实物理键鼠输入（过滤 INJECTED/LOWER_IL_INJECTED）立即写 `LAST_PHYSICAL_USER_MS` 供 8ms 优雅退让；
/// 2) 光效亮着时捕获用户亲手按的 Esc，记下时刻并叫停剑来（不传给前台程序）。
/// 锁序固定为 `STATE` -> `HOOK_LOCK`；钩子回调绝不取锁（只读写原子量），
/// 也绝不打印：stderr 管道写满会阻塞全局钩子、卡死全系统输入。
mod esc {
    use super::{
        is_physical_key_event, is_physical_mouse_event, ESC_AT, HAS_PHYS_POS, LAST_PHYSICAL_USER_MS,
        LAST_PHYS_POS, LIT,
    };
    use std::{
        ptr::null_mut,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Mutex,
        },
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST},
        },
        UI::{Input::KeyboardAndMouse::VK_ESCAPE, WindowsAndMessaging::*},
    };

    struct HookHandle {
        thread_id: u32,
        join: Option<std::thread::JoinHandle<()>>,
    }

    static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
    static HOOK_LOCK: Mutex<Option<HookHandle>> = Mutex::new(None);

    pub(super) fn is_installed() -> bool {
        HOOK_INSTALLED.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn installed_thread() -> Option<u32> {
        HOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|h| h.thread_id)
    }

    fn pack_pos(x: i32, y: i32) -> u64 {
        ((x as u32 as u64) << 32) | (y as u32 as u64)
    }

    fn unpack_pos(v: u64) -> (i32, i32) {
        ((v >> 32) as u32 as i32, (v & 0xFFFF_FFFF) as u32 as i32)
    }

    /// 幂等：已在运行则立即返回；否则挂上钩子并等钩子线程就位（最多 500ms）。
    /// shortcut: 就位超时不重试也不保留句柄（钩子线程若迟到安装会留到进程退出），
    /// 只有桌面会话卡死才会遇到，正常路径 ≤1ms。
    pub(super) fn ensure_installed() {
        if HOOK_INSTALLED.load(Ordering::Acquire) { return; }
        let mut slot = HOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_some() { return; }
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, ()>>(1);
        let Ok(join) = std::thread::Builder::new().name("nova-glow-esc".into()).spawn(move || unsafe {
            // 提升到 HIGHEST：钩子回调直接参与全系统输入链路，慢一拍用户就能感到卡顿。
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let mut msg = MSG::default();
            // 先强制建出本线程消息队列，之后 PostThreadMessageW(WM_QUIT) 绝不会丢失。
            let _ = PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
            let hmod = GetModuleHandleW(null_mut());
            let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), hmod, 0);
            let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), hmod, 0);
            if kb_hook.is_null() && mouse_hook.is_null() {
                let _ = ready_tx.send(Err(()));
                return;
            }
            let _ = ready_tx.send(Ok(GetCurrentThreadId()));
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
            if !kb_hook.is_null() { UnhookWindowsHookEx(kb_hook); }
            if !mouse_hook.is_null() { UnhookWindowsHookEx(mouse_hook); }
        }) else { return };
        if let Ok(Ok(thread_id)) = ready_rx.recv_timeout(Duration::from_millis(500)) {
            *slot = Some(HookHandle { thread_id, join: Some(join) });
            HOOK_INSTALLED.store(true, Ordering::Release);
        }
    }

    /// 卸载并等钩子线程真正退出：先放锁再投 WM_QUIT，避免一次卸载拖住后续安装。
    pub(super) fn uninstall() {
        if !is_installed() { return; }
        let handle = {
            let mut slot = HOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            HOOK_INSTALLED.store(false, Ordering::Release);
            slot.take()
        };
        let Some(mut handle) = handle else { return };
        // 首帧重新挂载后不能拿上一次会话的旧光标位置做位移比较。
        HAS_PHYS_POS.store(false, Ordering::Release);
        // 只有确实把 WM_QUIT 投进消息队列才能 join，否则线程不会醒。
        if unsafe { PostThreadMessageW(handle.thread_id, WM_QUIT, 0, 0) } != 0 {
            if let Some(join) = handle.join.take() { let _ = join.join(); }
        }
    }

    unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let m = &*(lparam as *const MSLLHOOKSTRUCT);
            let prev = HAS_PHYS_POS.load(Ordering::Acquire).then(|| unpack_pos(LAST_PHYS_POS.load(Ordering::Acquire)));
            let (intervened, next_pos) = is_physical_mouse_event(wparam as u32, m.flags, (m.pt.x, m.pt.y), prev);
            if let Some((nx, ny)) = next_pos {
                LAST_PHYS_POS.store(pack_pos(nx, ny), Ordering::Release);
                HAS_PHYS_POS.store(true, Ordering::Release);
            }
            if intervened {
                LAST_PHYSICAL_USER_MS.store(crate::threads::now_ms(), Ordering::Release);
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 && matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let k = &*(lparam as *const KBDLLHOOKSTRUCT);
            if is_physical_key_event(wparam as u32, k.flags) {
                LAST_PHYSICAL_USER_MS.store(crate::threads::now_ms(), Ordering::Release);
            }
            if LIT.load(Ordering::Acquire) > 0 && k.vkCode == VK_ESCAPE as u32 {
                // 只认物理键盘：没有注入标记（含低完整性注入）、没有附加信息、扫描码就是 Esc 键本身。
                // 远控/改键软件、输入法等生成的按键往往带其中某项，不当成用户叫停。
                let physical = k.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) == 0 && k.dwExtraInfo == 0 && k.scanCode == 0x01;
                if physical {
                    let now = crate::threads::now_ms();
                    // 按住不放的自动重复只算一次。
                    if now - ESC_AT.swap(now, Ordering::AcqRel) > 1000 {
                        if let Some(app) = super::APP.get().cloned() {
                            std::thread::spawn(move || {
                                eprintln!("[agent-glow] 用户按 Esc 叫停");
                                crate::jianlai::user_escaped(app);
                            });
                        }
                    }
                    return 1;
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }
}

fn watch_lit() {
    let Some(app) = APP.get() else { STATE.lock().unwrap().watching = false; return };
    let (mut shown, mut saw_running) = (0u64, false);
    loop {
        let running = any_running(app);
        saw_running |= running;
        let generation = {
            let mut s = STATE.lock().unwrap();
            if RECORDING.load(Ordering::Acquire) {
                s.watching = false;
                // 剑谱录制中剑来不接手桌面：钩子一并卸掉，录制期间不做任何退让判定。
                esc::uninstall();
                return;
            }
            if !wanted(s.holds, s.last.map_or(Duration::ZERO, |t| t.elapsed()), running, saw_running) {
                // 持锁收起：新的 hold 只能排在这次隐藏之后再显示。
                s.watching = false;
                hide(app);
                return;
            }
            s.generation
        };
        // 每次新的剑来调用都换好指针、重新置顶并按当前显示器布局铺满。
        if generation != shown {
            shown = generation;
            if !CURSOR.load(Ordering::Acquire) { brand_cursor(false); }
            if !OVERLAY_OFF.load(Ordering::Relaxed) {
                if let Err(e) = show(app) {
                    eprintln!("[agent-glow] {e}");
                    if e.starts_with(FATAL) { OVERLAY_OFF.store(true, Ordering::Relaxed); }
                }
            }
        }
        std::thread::sleep(TICK);
    }
}

fn show(app: &AppHandle) -> Result<(), String> {
    let mut rects = Vec::new();
    for m in xcap::Monitor::all().map_err(|e| e.to_string())? {
        rects.push((m.x().map_err(|e| e.to_string())?, m.y().map_err(|e| e.to_string())?,
            m.width().map_err(|e| e.to_string())? as i32, m.height().map_err(|e| e.to_string())? as i32));
    }
    let (Some(left), Some(top)) = (rects.iter().map(|r| r.0).min(), rects.iter().map(|r| r.1).min()) else { return Err("没有显示器".into()) };
    let right = rects.iter().map(|r| r.0 + r.2).max().unwrap();
    let bottom = rects.iter().map(|r| r.1 + r.3).max().unwrap();
    // 各屏相对窗口左上角的物理像素，页面按 devicePixelRatio 换算。
    let layout = rects.iter().map(|r| format!("{},{},{},{}", r.0 - left, r.1 - top, r.2, r.3)).collect::<Vec<_>>().join(",");
    let mut query = format!("s={layout}{}", if RECORDING.load(Ordering::Acquire) { "&m=rec" } else { "" });
    // 起点每次不同，带上它会让页面重新加载，涟漪也就每次开始录制都播一遍。
    if let Some((x, y)) = ORIGIN.lock().unwrap().take().filter(|_| RECORDING.load(Ordering::Acquire)) {
        query += &format!("&o={},{}", x - left, y - top);
    }
    let mut loaded = LOADED.lock().unwrap();
    let fresh = app.get_webview_window(LABEL).is_none();
    let window = window(app, &query)?;
    // 新建的窗口已带着 query 加载；已有窗口在天蓝 ↔ 暖金、布局变化或新起点时重新加载。
    if fresh { *loaded = query; } else if *loaded != query {
        let mut url = window.url().map_err(|e| e.to_string())?;
        url.set_query(Some(&query));
        window.navigate(url).map_err(|e| e.to_string())?;
        *loaded = query;
    }
    let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as usize;
    let (tx, rx) = mpsc::channel();
    let shown = window.clone();
    window.run_on_main_thread(move || {
        let result = unsafe {
            let hwnd = hwnd as HWND;
            // tao 重算样式时会丢掉自加的 TOOLWINDOW，所以每次显示前补上并回读。
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) | WS_EX_TOOLWINDOW as isize);
            let mut affinity = 0;
            if GetWindowDisplayAffinity(hwnd, &mut affinity) == 0 || affinity != WDA_EXCLUDEFROMCAPTURE {
                Err(format!("{FATAL}系统不支持把光效排除出截图（需 Windows 10 2004+），不显示"))
            } else if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) as isize
                != (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) as isize {
                Err(format!("{FATAL}光效层样式未就绪，不显示"))
            } else {
                // 跨 DPI 移动会触发 WM_DPICHANGED 把窗口改成建议尺寸；第二次落在同一 DPI，尺寸准确。
                for _ in 0..2 {
                    SetWindowPos(hwnd, HWND_TOPMOST, left, top, right - left, bottom - top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                // 再经 tao 显示一次：只用 Win32 显示时 WebView2 仍当自己不可见，动画停在首帧（涟漪不播、呼吸不动）。
                // 窗口不可聚焦（NOACTIVATE），不会抢前台。
                let _ = shown.show();
                Ok(())
            }
        };
        let _ = tx.send(result);
    }).map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(2)).map_err(|_| "光效层显示超时".to_string())?
}

fn window(app: &AppHandle, query: &str) -> Result<WebviewWindow, String> {
    if let Some(window) = app.get_webview_window(LABEL) { return Ok(window); }
    let url = tauri::WebviewUrl::App(format!("agent-glow.html?{query}").into());
    // 空标题：xcap 只跳过无标题的 TOOLWINDOW。
    let window = tauri::WebviewWindowBuilder::new(app, LABEL, url)
        .title("").decorations(false).resizable(false).shadow(false)
        .transparent(true).background_color(tauri::window::Color(0, 0, 0, 0))
        .always_on_top(true).skip_taskbar(true).visible(false).focused(false).focusable(false)
        .content_protected(true)
        .build().map_err(|e| e.to_string())?;
    window.set_ignore_cursor_events(true).map_err(|e| e.to_string())?;
    Ok(window)
}

fn hide(app: &AppHandle) {
    restore_cursor();
    clear_bot_control_lease();
    esc::uninstall();
    // 下次显示一定重新加载页面：同一按钮位置再次开始录制时 query 相同，不重载就不会再播涟漪。
    LOADED.lock().unwrap().clear();
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let Ok(hwnd) = window.hwnd() else { return };
    let hwnd = hwnd.0 as usize;
    let hidden = window.clone();
    // tao 与 Win32 都收起：tao 记得自己「已显示」，下一次 show() 才不会被它当成无事可做。
    let _ = window.run_on_main_thread(move || { let _ = hidden.hide(); unsafe { ShowWindow(hwnd as HWND, SW_HIDE); } });
}

/// 剑谱录制指针：同款修长隐形箭刃（暖琥珀金双面 + 右下小红点录制徽记），与剑来暗黑星刃一眼区分。
fn rec_arrow(x: f32, y: f32) -> (f32, (f32, f32, f32)) {
    use crate::jianlai::{polygon_sd, POINTER_TIP as T};
    let (dx, dy) = (x - T, y - T);
    let arrow = polygon_sd(&[(0.0, 0.0), (2.2, 22.6), (8.5, 16.0), (18.8, 14.2)], dx, dy);
    let dot = ((dx - 17.4).powi(2) + (dy - 19.6).powi(2)).sqrt() - 3.1;
    if dot < arrow {
        (dot, (239.0, 68.0, 68.0))
    } else {
        let t = (dx.hypot(dy) / 22.0).clamp(0.0, 1.0);
        let side = dx * 16.0 - dy * 8.5;
        let col = if side <= 0.0 {
            (217.0 - 30.0 * t, 119.0 - 25.0 * t, 6.0)
        } else {
            (251.0 - 15.0 * t, 191.0 - 30.0 * t, 36.0 - 10.0 * t)
        };
        (arrow, col)
    }
}

/// 剑来：立体双面星刃指针 + 右下四芒星；剑谱：暖琥珀录制指针 + 红点，两者在亮/暗屏均清晰区分。
fn rec_pixels(size: i32) -> Vec<u32> {
    crate::jianlai::paint_pointer(size, rec_arrow, (255.0, 255.0, 255.0), (245.0, 158.0, 11.0, crate::jianlai::CURSOR_GLOW * 0.75))
}

fn brand_cursor(recording: bool) {
    use crate::jianlai::{pointer_pixels, CURSOR_GLOW, POINTER_TIP};
    unsafe {
        let size = GetSystemMetrics(SM_CXCURSOR).clamp(32, 256);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size,
            biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..std::mem::zeroed() };
        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() || bits.is_null() { return; }
        let pixels = if recording { rec_pixels(size) } else { pointer_pixels(size, CURSOR_GLOW) };
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());
        // 全 0 的 AND 掩码：像素完全由带 alpha 的彩色位图决定。
        let mask_bits = vec![0u8; (((size + 15) / 16) * 2 * size) as usize];
        let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as _);
        let hotspot = (POINTER_TIP * size as f32 / 32.0) as u32;
        let cursor = CreateIconIndirect(&ICONINFO { fIcon: 0, xHotspot: hotspot, yHotspot: hotspot, hbmMask: mask, hbmColor: color });
        DeleteObject(color);
        DeleteObject(mask);
        if cursor.is_null() { return; }
        // SetSystemCursor 接管并销毁传入句柄，每个系统指针各给一份副本。
        for id in [OCR_NORMAL, OCR_IBEAM, OCR_HAND] {
            if SetSystemCursor(CopyIcon(cursor), id) != 0 { CURSOR.store(true, Ordering::Release); }
        }
        DestroyIcon(cursor);
    }
}

fn restore_cursor() {
    // 从注册表重新加载用户自己的指针方案，而不是猜测默认值。
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0); }
    CURSOR.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sword_renders_blade_guard_and_an_ink_dot_glow_at_the_tip() {
        for size in [32, 48, 64] {
            let p = crate::jianlai::pointer_pixels(size, crate::jianlai::CURSOR_GLOW);
            let at = |x: f32, y: f32| p[((y * size as f32 / 32.0) as i32 * size + (x * size as f32 / 32.0) as i32) as usize];
            assert_eq!(at(31.0, 0.5), 0, "{size}px 右上角透明");
            assert_eq!(at(0.5, 31.0), 0, "{size}px 左下角透明");
            // 曜石暗黑左翼、拉丝钛青右翼均实心不透明，且右翼比左翼更亮带极光冰青光泽
            let left_facet = at(9.2, 19.0);
            let right_facet = at(14.5, 17.0);
            assert_eq!(left_facet >> 24, 255, "{size}px 左翼实心: {left_facet:08x}");
            assert_eq!(right_facet >> 24, 255, "{size}px 右翼实心: {right_facet:08x}");
            assert!((right_facet & 255) > (left_facet & 255) + 20, "{size}px 右翼高光亮于左翼: {right_facet:08x} vs {left_facet:08x}");
            // 尖端左上方微光由浓到淡
            let near = at(3.8, 4.2) >> 24;
            let far = at(1.5, 5.5) >> 24;
            assert!(near > far && far > 0 && near < 255, "{size}px 尖端微光由浓到淡: {near} -> {far}");
        }
    }

    #[test]
    fn recording_pointer_is_a_cream_arrow_with_a_warm_glow_unlike_the_sword() {
        let (p, sword) = (rec_pixels(32), crate::jianlai::pointer_pixels(32, crate::jianlai::CURSOR_GLOW));
        let at = |p: &Vec<u32>, x: usize, y: usize| p[y * 32 + x];
        let fill = at(&p, 14, 17);
        assert!(fill >> 24 == 255 && ((fill >> 16) & 0xff) > 200, "录制箭头是暖金实心: {fill:08x}");
        let dot = at(&p, 23, 25);
        assert!(dot >> 24 == 255 && ((dot >> 16) & 0xff) > 200 && (dot & 0xff) < 90, "右下是红/琥珀录制点: {dot:08x}");
        let glow = at(&p, 3, 5);
        assert!(glow >> 24 > 0 && ((glow >> 16) & 0xff) > 180 && (glow & 0xff) < 90, "尖端是暖金光晕: {glow:08x}");
        assert!((at(&sword, 3, 5) & 0xff) > 180, "星刃指针是天蓝，两者一眼可分");
    }

    #[test]
    fn the_screenshot_marker_keeps_the_tip_readable() {
        let (cursor, marker) = (crate::jianlai::pointer_pixels(32, crate::jianlai::CURSOR_GLOW),
            crate::jianlai::pointer_pixels(32, crate::jianlai::MARKER_GLOW));
        let alpha = |p: &Vec<u32>, x: usize, y: usize| p[y * 32 + x] >> 24;
        // 尖端左上微光区域：反馈图更淡，不挡文字。
        assert!(alpha(&marker, 3, 4) * 2 < alpha(&cursor, 3, 4) && alpha(&marker, 3, 4) < 64,
            "反馈图里的光晕明显更淡，不挡内容：{} vs {}", alpha(&marker, 3, 4), alpha(&cursor, 3, 4));
        assert_eq!(alpha(&marker, 11, 17), 255, "箭身本身仍然实心可辨");
    }

    #[test]
    fn glow_follows_the_turn_not_each_call() {
        let s = Duration::from_secs;
        assert!(wanted(1, s(999), false, true), "正在输入");
        assert!(wanted(0, s(30), true, true), "回合仍在跑：调用之间不断开");
        assert!(!wanted(0, s(90), true, true), "回合在跑但久未操作桌面");
        touch();
        assert!(!STATE.lock().unwrap().watching, "只观察不点亮");
        assert!(!wanted(0, s(0), false, true), "回合结束立即收起");
        assert!(wanted(0, s(10), false, false) && !wanted(0, s(30), false, false), "外部调用方按时间");
    }

    #[test]
    fn physical_user_hook_filters_injected_and_tiny_jitter() {
        // Injected keyboard and mouse events must NEVER register as physical user input.
        assert!(!is_physical_key_event(WM_KEYDOWN, LLKHF_INJECTED));
        assert!(!is_physical_key_event(WM_KEYDOWN, LLKHF_LOWER_IL_INJECTED));
        assert!(is_physical_key_event(WM_KEYDOWN, 0));
        assert!(is_physical_key_event(WM_SYSKEYDOWN, 0));
        assert!(!is_physical_key_event(WM_KEYUP, 0));

        // Bot-injected events NEVER trigger intervention, AND update the cursor anchor so subsequent
        // 0px focus-change `WM_MOUSEMOVE` or `<=20px` DPI / micro-bump jitter at `(200, 200)` never false-triggers!
        assert_eq!(is_physical_mouse_event(WM_LBUTTONDOWN, LLMHF_INJECTED, (100, 100), None), (false, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, LLMHF_LOWER_IL_INJECTED, (200, 200), Some((100, 100))), (false, Some((200, 200))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (201, 199), Some((200, 200))), (false, Some((200, 200))));
        // Initial physical mouse sample seeds anchor without false trigger; <=20px Euclidean micro-bump is ignored
        // (preserving anchor so smooth drags/moves accumulate); >20px triggers immediately.
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (100, 100), None), (false, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (120, 100), Some((100, 100))), (false, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (114, 114), Some((100, 100))), (false, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (121, 100), Some((100, 100))), (true, Some((121, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEMOVE, 0, (115, 115), Some((100, 100))), (true, Some((115, 115))));
        // Clicks, drag-start downs, and wheel ticks still yield immediately at 0px displacement.
        assert_eq!(is_physical_mouse_event(WM_LBUTTONDOWN, 0, (100, 100), Some((100, 100))), (true, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_RBUTTONDOWN, 0, (100, 100), Some((100, 100))), (true, Some((100, 100))));
        assert_eq!(is_physical_mouse_event(WM_MOUSEWHEEL, 0, (100, 100), Some((100, 100))), (true, Some((100, 100))));

        // Window boundary checks.
        assert!(!is_within_window(0, 5000, 1500));
        assert!(is_within_window(4000, 5000, 1500));
        assert!(is_within_window(3500, 5000, 1500));
        assert!(!is_within_window(3499, 5000, 1500));
        assert!(!is_within_window(6000, 5000, 1500));
    }

    #[test]
    fn mutating_entry_policy_never_falsely_aborts_cold_turn_but_interrupts_active_lease() {
        let lease = ACTIVE_CONTROL_LEASE_MS; // 5000ms
        let win = 1500u64;
        // 1. First mutating action of a turn (`last_bot == 0`) with fresh pre-turn mouse/key input (400ms ago,
        //    e.g. user clicked Send or lifted hand off mouse) -> MUST NOT abort!
        assert!(!should_abort_on_mutating_entry(10_000, 0, 9_600, 0, lease, win));
        // 2. Idle > 5s since last bot action (`last_bot == 4_000`, `now == 10_000`) -> re-anchors cleanly, MUST NOT abort!
        assert!(!should_abort_on_mutating_entry(10_000, 4_000, 9_700, 0, lease, win));
        // 3. Active control lease (`last_bot == 8_500`, `now == 10_000`) with physical user input (`9_600`) -> ABORTS!
        assert!(should_abort_on_mutating_entry(10_000, 8_500, 9_600, 0, lease, win));
        // 4. Active control lease (`last_bot == 8_500`) with NO recent physical input (`7_000`, 3s old) -> proceeds cleanly!
        assert!(!should_abort_on_mutating_entry(10_000, 8_500, 7_000, 0, lease, win));
        // 5. Physical Esc emergency stop ALWAYS aborts within window!
        assert!(should_abort_on_mutating_entry(10_000, 0, 0, 9_800, lease, win));
    }

    #[test]
    fn esc_hook_is_mounted_on_demand_and_unmounts_cleanly() {
        esc::uninstall();
        assert!(!esc::is_installed(), "启动不再常驻低级键鼠钩子");
        esc::ensure_installed();
        // shortcut: 无桌面会话（纯 CI）装不上全局钩子时只验证不崩，不判失败
        if !esc::is_installed() { return; }
        let first = esc::installed_thread();
        esc::ensure_installed();
        assert!(first.is_some());
        assert_eq!(esc::installed_thread(), first, "幂等：只挂一个钩子线程");
        esc::uninstall();
        assert!(!esc::is_installed(), "卸载后钩子线程完全退出");
        esc::ensure_installed();
        assert!(esc::is_installed(), "卸载后可以再次按需挂载");
        esc::uninstall();
        assert!(!esc::is_installed());
    }
}
