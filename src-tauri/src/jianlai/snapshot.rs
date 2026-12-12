//! Snapshot store, bounded observation history, cancellation/owner scopes, input lease,
//! direct browser engagement tracking, core snapshot structs, and geometry/action checks.

use super::*;
use crate::visual_guard::Delivered;
use std::cell::RefCell;
use xcap::Monitor;

// Short-locked per-(owner, background) snapshot store (`J9.1`): never held across capture/act/wait_until!
pub(super) static DESKTOP: std::sync::LazyLock<Mutex<std::collections::HashMap<(String, bool), Snapshot>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
// Bounded history of recent non-mutated observations per `(owner, background)` (preserved across `zoom`
// and read-only `jianlai_view` calls; cleared immediately whenever `activate` or mutating `act` runs).
pub(super) static DESKTOP_HISTORY: std::sync::LazyLock<
    Mutex<std::collections::HashMap<(String, bool), std::collections::VecDeque<Snapshot>>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
pub(super) const MAX_SNAPSHOT_HISTORY: usize = 4;
pub(super) static DESKTOP_IN_FLIGHT: std::sync::LazyLock<Mutex<std::collections::HashSet<(String, bool)>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));
pub(super) static OBSERVATION_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
// One real screen: chrome tab/focus/navigation changes and jianlai input must never interleave.
// The lease is a plain marker (no MutexGuard held across awaits) so chrome's async path can hold it.
pub(super) static INPUT_LEASE: Mutex<Option<(&'static str, Instant, u64)>> = Mutex::new(None);
pub(super) static INPUT_LEASE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// 最近一次注入输入结束的时间。
pub(super) static LAST_INJECTED: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) struct InFlightSlotGuard {
    pub(super) key: (String, bool),
}

impl InFlightSlotGuard {
    pub(super) fn try_acquire(owner: &str, bg: bool) -> Result<Self> {
        let key = (owner.to_string(), bg);
        let mut set = lock_mutex(&DESKTOP_IN_FLIGHT);
        if !set.insert(key.clone()) {
            return Err("剑来正在操作桌面，请勿并行调用".into());
        }
        Ok(Self { key })
    }
}

impl Drop for InFlightSlotGuard {
    fn drop(&mut self) {
        let mut set = lock_mutex(&DESKTOP_IN_FLIGHT);
        set.remove(&self.key);
    }
}

pub(super) fn load_snapshot(owner: &str, bg: bool) -> Option<Snapshot> {
    lock_mutex(&DESKTOP).get(&(owner.to_string(), bg)).cloned()
}

pub(super) fn clear_snapshot_history(owner: &str, bg: bool) {
    lock_mutex(&DESKTOP_HISTORY).remove(&(owner.to_string(), bg));
}

pub(super) fn preserve_parent_snapshot(owner: &str, bg: bool, prior: Option<&Snapshot>) {
    let Some(snap) = prior.filter(|s| {
        s.owner == owner
            && s.background == bg
            && s.invalidated.is_none()
            && s.taken.elapsed() <= Duration::from_secs(180)
    }) else {
        return;
    };
    let mut hist_map = lock_mutex(&DESKTOP_HISTORY);
    let key = (owner.to_string(), bg);
    if hist_map.len() >= 24 && !hist_map.contains_key(&key) {
        hist_map.retain(|_, q| {
            q.retain(|s| s.taken.elapsed() <= Duration::from_secs(180));
            !q.is_empty()
        });
    }
    let queue = hist_map.entry(key).or_default();
    queue.retain(|s| s.id != snap.id && s.taken.elapsed() <= Duration::from_secs(180));
    queue.push_front(snap.clone());
    while queue.len() > MAX_SNAPSHOT_HISTORY {
        queue.pop_back();
    }
}

pub(super) fn find_preserved_snapshot(owner: &str, bg: bool, snapshot_id: &str) -> Option<Snapshot> {
    let key = (owner.to_string(), bg);
    if let Some(cur) = lock_mutex(&DESKTOP).get(&key).filter(|s| {
        s.id == snapshot_id
            && s.owner == owner
            && s.background == bg
            && s.invalidated.is_none()
            && s.taken.elapsed() <= Duration::from_secs(180)
    }) {
        return Some(cur.clone());
    }
    lock_mutex(&DESKTOP_HISTORY)
        .get(&key)
        .and_then(|q| {
            q.iter()
                .find(|s| {
                    s.id == snapshot_id
                        && s.owner == owner
                        && s.background == bg
                        && s.invalidated.is_none()
                        && s.taken.elapsed() <= Duration::from_secs(180)
                })
                .cloned()
        })
}

/// Returns the newest un-invalidated full-view `Snapshot` (`shot.region.is_none()`) for `(owner, bg)`,
/// checking `state` first and then `DESKTOP_HISTORY`.
pub(super) fn find_latest_full_snapshot(owner: &str, bg: bool, state: Option<&Snapshot>) -> Option<Snapshot> {
    let valid_full = |s: &Snapshot| -> bool {
        s.owner == owner
            && s.background == bg
            && s.invalidated.is_none()
            && s.taken.elapsed() <= Duration::from_secs(180)
            && !s.shots.is_empty()
            && s.shots.iter().all(|sh| sh.region.is_none())
    };
    if let Some(cur) = state.filter(|s| valid_full(s)) {
        return Some(cur.clone());
    }
    if let Some(cur) = lock_mutex(&DESKTOP)
        .get(&(owner.to_string(), bg))
        .filter(|s| valid_full(s))
    {
        return Some(cur.clone());
    }
    lock_mutex(&DESKTOP_HISTORY)
        .get(&(owner.to_string(), bg))
        .and_then(|q| q.iter().find(|s| valid_full(s)).cloned())
}

/// Finds a valid `Snapshot` for `(owner, bg)` containing a shot with `image_id` (e.g. a preserved
/// `...-region-...` zoom crop in `DESKTOP_HISTORY` when `snapshotId` is omitted).
pub(super) fn find_snapshot_by_image_id(
    owner: &str,
    bg: bool,
    state: Option<&Snapshot>,
    image_id: &str,
) -> Option<Snapshot> {
    let valid_with_img = |s: &Snapshot| -> bool {
        s.owner == owner
            && s.background == bg
            && s.invalidated.is_none()
            && s.taken.elapsed() <= Duration::from_secs(180)
            && s.shots.iter().any(|sh| sh.image_id == image_id)
    };
    if let Some(cur) = state.filter(|s| valid_with_img(s)) {
        return Some(cur.clone());
    }
    if let Some(cur) = lock_mutex(&DESKTOP)
        .get(&(owner.to_string(), bg))
        .filter(|s| valid_with_img(s))
    {
        return Some(cur.clone());
    }
    lock_mutex(&DESKTOP_HISTORY)
        .get(&(owner.to_string(), bg))
        .and_then(|q| q.iter().find(|s| valid_with_img(s)).cloned())
}

/// Auto-resolves `(windowId, monitorId)` when `zoom(space="source")` omits both `windowId` and `monitorId`:
/// binds from `snapshotId` (if given), else from the active/latest single-shot `Snapshot`, else from the
/// sole system monitor when `monitors.len() == 1` (requiring explicit disambiguation on multi-monitor setups).
pub(super) fn resolve_default_source_zoom_target(
    owner: &str,
    bg: bool,
    snapshot_id: Option<&str>,
    image_id: Option<&str>,
    state: Option<&Snapshot>,
) -> Result<(Option<u32>, Option<u32>)> {
    let req_sid = snapshot_id.map(str::trim).filter(|s| !s.is_empty());
    let req_img = image_id.map(str::trim).filter(|s| !s.is_empty());
    let extract_from_snap = |snap: &Snapshot| -> Result<(Option<u32>, Option<u32>)> {
        if snap.background != bg {
            return Err("局部截图依据的快照与本次background模式不一致，请重新截图".into());
        }
        let shot = action_shot(&snap.shots, req_img)?;
        if let Some(w) = shot.wgc_window.or(snap.window) {
            Ok((Some(w), None))
        } else {
            Ok((None, shot.host_monitor_id.or(Some(shot.surface.id))))
        }
    };

    if let Some(sid) = req_sid {
        let resolved = state
            .filter(|s| {
                s.owner == owner
                    && s.id == sid
                    && s.invalidated.is_none()
                    && s.taken.elapsed() <= Duration::from_secs(180)
            })
            .cloned()
            .or_else(|| find_preserved_snapshot(owner, bg, sid))
            .or_else(|| {
                find_owner_snapshot_by_id(owner, sid).filter(|s| {
                    s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180)
                })
            })
            .ok_or("局部截图依据已失效，请先重新截图")?;
        return extract_from_snap(&resolved);
    }

    if let Some(cur) = find_latest_full_snapshot(owner, bg, state).or_else(|| {
        state
            .filter(|s| {
                s.owner == owner
                    && s.background == bg
                    && s.invalidated.is_none()
                    && s.taken.elapsed() <= Duration::from_secs(180)
                    && !s.shots.is_empty()
            })
            .cloned()
    }) {
        if req_img.is_none() && cur.shots.len() > 1 {
            return Err(
                "多显示器环境下原始像素region需要指定windowId、monitorId或imageId".into(),
            );
        }
        return extract_from_snap(&cur);
    }

    if !bg && req_img.is_none() {
        if let Ok(monitors) = Monitor::all() {
            if monitors.len() == 1 {
                let surf = monitor_surface(&monitors[0])?;
                return Ok((None, Some(surf.id)));
            }
        }
    }
    Err("原始像素region需要windowId或monitorId".into())
}

pub(super) fn store_snapshot(owner: &str, bg: bool, snap: Option<Snapshot>) {
    let clear_hist = snap.as_ref().is_none_or(|s| s.invalidated.is_some());
    {
        let mut map = lock_mutex(&DESKTOP);
        let key = (owner.to_string(), bg);
        match snap {
            Some(s) => {
                if map.len() >= 24 && !map.contains_key(&key) {
                    map.retain(|_, v| v.taken.elapsed() <= Duration::from_secs(300));
                }
                map.insert(key, s);
            }
            None => {
                map.remove(&key);
            }
        }
    }
    if clear_hist {
        clear_snapshot_history(owner, bg);
    }
}

pub(super) fn find_owner_snapshot_by_id(owner: &str, snapshot_id: &str) -> Option<Snapshot> {
    {
        let map = lock_mutex(&DESKTOP);
        if let Some(found) = [false, true].into_iter().find_map(|bg| {
            map.get(&(owner.to_string(), bg))
                .filter(|s| s.id == snapshot_id)
                .cloned()
        }) {
            return Some(found);
        }
    }
    let hist = lock_mutex(&DESKTOP_HISTORY);
    [false, true].into_iter().find_map(|bg| {
        hist.get(&(owner.to_string(), bg))
            .and_then(|q| q.iter().find(|s| s.id == snapshot_id).cloned())
    })
}

pub(super) fn find_any_snapshot_by_id(snapshot_id: &str) -> Option<Snapshot> {
    if let Some(found) = lock_mutex(&DESKTOP)
        .values()
        .find(|s| s.id == snapshot_id)
        .cloned()
    {
        return Some(found);
    }
    lock_mutex(&DESKTOP_HISTORY)
        .values()
        .flat_map(|q| q.iter())
        .find(|s| s.id == snapshot_id)
        .cloned()
}

thread_local! {
    pub(super) static ACTIVE_CANCELLED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub(super) const CANCELLED: &str = "操作已取消：剩余桌面动作未执行。";

pub(super) fn is_cancelled() -> bool {
    ACTIVE_CANCELLED.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}

pub(super) struct CancelScope(Option<Arc<AtomicBool>>);
impl CancelScope {
    pub(super) fn enter(flag: Option<Arc<AtomicBool>>) -> Self {
        let prev = ACTIVE_CANCELLED.with(|cell| cell.replace(flag));
        Self(prev)
    }
}
impl Drop for CancelScope {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CANCELLED.with(|cell| {
            let _ = cell.replace(prev);
        });
    }
}

pub(super) const DIRECT_BROWSER_ENGAGEMENT_TTL: Duration = Duration::from_secs(300);

pub(super) static DIRECT_BROWSER_ENGAGED: std::sync::OnceLock<
    Mutex<std::collections::HashMap<(String, u32), Instant>>,
> = std::sync::OnceLock::new();

pub(super) fn direct_browser_engaged_map() -> &'static Mutex<std::collections::HashMap<(String, u32), Instant>> {
    DIRECT_BROWSER_ENGAGED.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

thread_local! {
    pub(super) static ACTIVE_JIANLAI_OWNER: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(super) struct ActiveOwnerScope(Option<String>);
impl ActiveOwnerScope {
    pub(super) fn enter(owner: Option<String>) -> Self {
        let prev = ACTIVE_JIANLAI_OWNER.with(|cell| cell.replace(owner));
        Self(prev)
    }
}
impl Drop for ActiveOwnerScope {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_JIANLAI_OWNER.with(|cell| {
            let _ = cell.replace(prev);
        });
    }
}

pub(super) const BROWSER_HANDOFF_HINT_TTL: Duration = Duration::from_secs(300);

pub(super) static BROWSER_HANDOFF_HINT_EMITTED: std::sync::OnceLock<
    Mutex<std::collections::HashMap<(String, u32), Instant>>,
> = std::sync::OnceLock::new();

pub(super) fn browser_handoff_hint_emitted_map(
) -> &'static Mutex<std::collections::HashMap<(String, u32), Instant>> {
    BROWSER_HANDOFF_HINT_EMITTED.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn should_emit_browser_handoff_hint_once(owner: &str, hwnd: u32, now: Instant) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut map = lock_mutex(browser_handoff_hint_emitted_map());
    map.retain(|_, at| now.saturating_duration_since(*at) <= BROWSER_HANDOFF_HINT_TTL);
    let key = (owner.to_string(), hwnd);
    if map.contains_key(&key) {
        false
    } else {
        map.insert(key, now);
        true
    }
}

/// Clears any direct Jianlai browser-client engagement and `browserHandoffHint` dedup entries
/// recorded for `owner` (also sweeps expired `5m` TTL entries).
pub(crate) fn clear_direct_browser_engagement(owner: &str) {
    let now = Instant::now();
    let mut changed = false;
    {
        let mut map = lock_mutex(direct_browser_engaged_map());
        let before = map.len();
        map.retain(|(o, _), at| {
            o != owner && now.saturating_duration_since(*at) <= DIRECT_BROWSER_ENGAGEMENT_TTL
        });
        if map.len() != before {
            changed = true;
        }
    }
    {
        let mut hint_map = lock_mutex(browser_handoff_hint_emitted_map());
        hint_map.retain(|(o, _), at| {
            o != owner && now.saturating_duration_since(*at) <= BROWSER_HANDOFF_HINT_TTL
        });
    }
    if changed {
        #[cfg(windows)]
        uia::invalidate_cache();
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn record_direct_browser_engagement(owner: &str, hwnd: u32) {
    if hwnd == 0 || owner.is_empty() {
        return;
    }
    let now = Instant::now();
    let was_new = {
        let mut map = lock_mutex(direct_browser_engaged_map());
        map.retain(|_, at| now.saturating_duration_since(*at) <= DIRECT_BROWSER_ENGAGEMENT_TTL);
        map.insert((owner.to_string(), hwnd), now).is_none()
    };
    if was_new {
        #[cfg(windows)]
        uia::invalidate_cache();
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_browser_directly_engaged(owner: &str, hwnd: u32) -> bool {
    if hwnd == 0 || owner.is_empty() {
        return false;
    }
    let now = Instant::now();
    let mut map = lock_mutex(direct_browser_engaged_map());
    map.retain(|_, at| now.saturating_duration_since(*at) <= DIRECT_BROWSER_ENGAGEMENT_TTL);
    map.contains_key(&(owner.to_string(), hwnd))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_browser_hwnd_engaged_in_context(hwnd: u32) -> bool {
    if hwnd == 0 {
        return false;
    }
    let active_owner = ACTIVE_JIANLAI_OWNER.with(|cell| cell.borrow().clone());
    if let Some(owner) = active_owner {
        return is_browser_directly_engaged(&owner, hwnd);
    }
    let now = Instant::now();
    let mut map = lock_mutex(direct_browser_engaged_map());
    map.retain(|_, at| now.saturating_duration_since(*at) <= DIRECT_BROWSER_ENGAGEMENT_TTL);
    map.keys().any(|(_, h)| *h == hwnd)
}

#[cfg(windows)]
fn resolve_engageable_browser_window(raw_h: u32) -> Option<(u32, privilege::WinInfo)> {
    if raw_h == 0 {
        return None;
    }
    if privilege::window_info_fast(raw_h)
        .is_some_and(|i| is_native_browser_dialog_class(&i.class))
    {
        return None;
    }
    let main_h = privilege::is_popup_or_menu_window(raw_h)
        .and_then(|p| p.parent_hwnd)
        .unwrap_or(raw_h);
    let info = privilege::window_info_fast(main_h)?;
    if info.minimized
        || !privilege::is_browser_exe_stem(&info.exe_stem)
        || is_native_browser_dialog_class(&info.class)
    {
        return None;
    }
    Some((main_h, info))
}

#[cfg(windows)]
pub(super) fn maybe_mark_direct_browser_engagement_at_point(
    owner: &str,
    hint_hwnd: Option<u32>,
    sx: i32,
    sy: i32,
) {
    if owner.is_empty() {
        return;
    }
    let Some(hit_h) = privilege::top_window_at_point(sx, sy)
        .map(|(h, _)| h)
        .or(hint_hwnd)
    else {
        return;
    };
    let Some((main_h, info)) = resolve_engageable_browser_window(hit_h) else {
        return;
    };
    if is_point_in_browser_client_area(sx, sy, info.rect, window_dpi_scale(main_h)) {
        record_direct_browser_engagement(owner, main_h);
    }
}

/// True when a `jianlai_act` step drives browser navigation via keyboard (`Ctrl+T`, `Ctrl+L`,
/// `Alt+D`, `Enter`/`Return`, `F5`, `Ctrl+R`, `Alt+Left`/`Right`, or `type(submit=true)`).
pub(super) fn action_engages_browser_navigation(a: &Action) -> bool {
    if a.action == "type" && a.submit == Some(true) {
        return true;
    }
    let Some(key) = (a.action == "press").then_some(a.key.as_deref()).flatten() else {
        return false;
    };
    if is_tab_or_window_open_shortcut(key) {
        return true;
    }
    let norm: String = key
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        norm.as_str(),
        "enter" | "return" | "f5"
            | "ctrl+l" | "control+l" | "cmd+l" | "meta+l" | "alt+d"
            | "ctrl+r" | "control+r" | "cmd+r" | "meta+r"
            | "ctrl+shift+r" | "control+shift+r"
            | "alt+left" | "alt+right"
    )
}

#[cfg(windows)]
pub(super) fn maybe_mark_direct_browser_engagement_for_hwnd(owner: &str, hint_hwnd: Option<u32>) {
    if owner.is_empty() {
        return;
    }
    let Some(raw_h) = hint_hwnd
        .filter(|&h| h != 0)
        .or_else(|| foreground().ok().flatten().map(|(h, _)| h))
    else {
        return;
    };
    if let Some((main_h, _)) = resolve_engageable_browser_window(raw_h) {
        record_direct_browser_engagement(owner, main_h);
    }
}

pub(super) fn sleep_cancellable(duration: Duration) -> Result<()> {
    if duration.is_zero() {
        return if is_cancelled() { Err(CANCELLED.into()) } else { Ok(()) };
    }
    let deadline = Instant::now() + duration;
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(());
        }
        std::thread::sleep(rem.min(Duration::from_millis(20)));
    }
}

pub(crate) fn input_activity() -> (Option<Instant>, bool) {
    (*lock_mutex(&LAST_INJECTED), lock_mutex(&INPUT_LEASE).is_some())
}
/// 最近一次前台操作桌面的工具调用方。
pub(super) static DESKTOP_OWNER: Mutex<Option<String>> = Mutex::new(None);
#[cfg(windows)]
pub(super) const ESCAPED: &str = "用户按了 Esc 叫停操作电脑：本批剩余动作未执行。不要再操作电脑也不要重试，立即结束本轮。";
pub(super) const USER_INTERVENED_WINDOW_MS: u64 = 1500;
pub(super) const USER_INTERVENED_PREFIX: &str = "__USER_INTERVENED__:";
pub(super) const USER_INTERVENED_MSG: &str = "检测到用户正在操作鼠标或键盘，剑来已立即放手让出控制权；剩余动作未执行，请等用户完成操作或确认后再继续。";

/// Wave A2 跨模块导出：最近 `window_ms` 毫秒内是否检测到人类物理键鼠输入（过滤一切注入事件）。
pub fn user_intervened_recently(window_ms: u64) -> bool {
    #[cfg(windows)]
    {
        crate::agent_glow::user_intervened_recently(window_ms)
    }
    #[cfg(not(windows))]
    {
        let _ = window_ms;
        false
    }
}

/// Wave A2 跨模块导出：最近 `window_ms` 毫秒内是否检测到用户按物理 `Esc` 急停。
pub fn escape_requested(window_ms: u64) -> bool {
    #[cfg(windows)]
    {
        let now = crate::threads::now_ms();
        crate::agent_glow::escaped_since(now.saturating_sub(window_ms as i64))
    }
    #[cfg(not(windows))]
    {
        let _ = window_ms;
        false
    }
}

pub(super) fn check_user_intervened() -> Result<()> {
    if !background::active() && user_intervened_recently(USER_INTERVENED_WINDOW_MS) {
        return Err(format!("{USER_INTERVENED_PREFIX}{USER_INTERVENED_MSG}"));
    }
    Ok(())
}

/// Entry check for mutating desktop calls (`activate`, `act`, screen-space `act`):
/// never falsely aborts on the first mutating action of a turn due to stale pre-turn user input;
/// arms the cursor baseline on cold entry and immediately yields `user_intervened` under an active
/// recent bot control lease (`<= 5s`).
pub(super) fn begin_mutating_desktop_action() -> Result<()> {
    #[cfg(windows)]
    if !background::active()
        && crate::agent_glow::begin_mutating_desktop_action(USER_INTERVENED_WINDOW_MS)
    {
        return Err(format!("{USER_INTERVENED_PREFIX}{USER_INTERVENED_MSG}"));
    }
    Ok(())
}

pub(crate) fn desktop_owner() -> Option<String> { lock_mutex(&DESKTOP_OWNER).clone() }
/// 光效亮着时用户亲手按 Esc（由光效的键盘钩子调用）：停掉正在用桌面的会话。
/// 不只靠调用方标识（非自动模式的 MCP 会话映射不到会话）：正在调剑来的会话一并叫停。
#[cfg(windows)]
pub(crate) fn user_escaped(app: tauri::AppHandle) {
    use tauri::Manager;
    let owner = lock_mutex(&DESKTOP_OWNER).clone();
    let state = app.state::<crate::AppState>();
    let mut threads: Vec<String> = owner.as_deref().and_then(|o| crate::owner_thread(&state, o)).into_iter().collect();
    {
        let store = state.store.lock().unwrap();
        for t in store.threads.iter().filter(|t| crate::is_running(&state, t)) {
            let calling = t.items.iter().rev().take_while(|i| !matches!(i, crate::threads::Item::User { .. })).any(|i| matches!(i,
                crate::threads::Item::Tool { call, .. } if matches!(call.status.as_str(), "pending" | "in_progress") && call.title.to_lowercase().contains("jianlai")));
            if calling && !threads.contains(&t.id) {
                threads.push(t.id.clone());
            }
        }
    }
    tauri::async_runtime::spawn(async move {
        for thread in threads {
            let _ = crate::cancel_turn(app.clone(), app.state::<crate::AppState>(), thread, None, None).await;
        }
    });
}


#[derive(Debug)]
pub(crate) struct InputLease(u64);
impl Drop for InputLease {
    fn drop(&mut self) {
        let mut lease = lock_mutex(&INPUT_LEASE);
        if let Some((tool, _, id)) = *lease {
            if id != self.0 { return; }
            *lease = None;
            *lock_mutex(&LAST_INJECTED) = Some(Instant::now());
            #[cfg(windows)]
            if tool == "jianlai" { crate::agent_glow::release(); }
            let _ = tool;
        }
    }
}
/// Claim the desktop for one tool call. A concurrent claim by the other tool fails fast with a
/// clear reason instead of racing keystrokes against a tab switch; cancellation/unwinding releases the lease through Drop.
#[allow(dead_code)]
pub(crate) fn lease_input(tool: &'static str) -> Result<InputLease> {
    lease_input_cancellable(tool, Duration::ZERO, None)
}

/// Fine-grained physical desktop lock with optional bounded wait and cancellation propagation.
/// Exported for Wave 2 unified orchestration (Lyra / MCP / Chrome / Jianlai) to share one lock layer.
pub(crate) fn lease_input_cancellable(
    tool: &'static str,
    max_wait: Duration,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<InputLease> {
    let deadline = Instant::now() + max_wait;
    loop {
        if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) || is_cancelled() {
            return Err(CANCELLED.into());
        }
        // 用户正在演示剑谱：剑来的输入会混进录制，也会和用户抢鼠标。
        if tool == "jianlai" && crate::jianpu::recording() {
            return Err("剑谱录制中，桌面正由用户演示，本次未执行；等用户停止录制（Alt+R 或 Butterfly 面板）后再调用".into());
        }
        // 用户刚按 Esc 叫停：仅拦截前台物理桌面操作（jianlai），不中断隔离 CDP 的 Chrome 标签页自动化。
        #[cfg(windows)]
        if tool == "jianlai" && escape_requested(5000) {
            return Err(ESCAPED.into());
        }
        {
            let mut lease = lock_mutex(&INPUT_LEASE);
            if lease.is_none() {
                let id = INPUT_LEASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                *lease = Some((tool, Instant::now(), id));
                // 整批输入期间保持桌面光效，即使调用方不是 Nova 会话（看不到回合状态）。
                #[cfg(windows)]
                if tool == "jianlai" { crate::agent_glow::hold(); }
                return Ok(InputLease(id));
            }
            if max_wait.is_zero() || Instant::now() >= deadline {
                let (holder, since, _) = lease.unwrap();
                return Err(format!(
                    "{holder} 正在操作桌面/浏览器（已 {}ms），本次未执行；等待其结果返回后再调用，不要并行调用 chrome 与 jianlai",
                    since.elapsed().as_millis()
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Canonical process-wide physical desktop turn gate shared across Lyra / MCP / Jianlai / real Chrome.
/// Lock hierarchy (strictly acyclic, never re-entrant):
/// `physical_desktop_lock()` (outer async turn gate) -> `DESKTOP` (snapshot state) -> `INPUT_LEASE` (foreground input).
/// Headless browser and read-only/background desktop queries bypass this gate completely.
pub(crate) fn physical_desktop_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Async physical desktop input lease helper with bounded wait and immediate cancellation exit.
/// Used by foreground real-Chrome mutations and external callers to serialize physical input cleanly
/// without conflicting with `physical_desktop_lock()`.
pub(crate) async fn acquire_physical_desktop_lock(
    tool: &'static str,
    timeout: Duration,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<InputLease> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(CANCELLED.into());
        }
        match lease_input_cancellable(tool, Duration::ZERO, cancelled.as_ref()) {
            Ok(lease) => return Ok(lease),
            Err(e) if e.contains("正在操作桌面/浏览器") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Surface {
    pub(super) id: u32,
    pub(super) pid: Option<u32>,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}
#[derive(Clone)]
pub(super) struct Shot {
    pub(super) image_id: String,
    pub(super) surface: Surface,
    pub(super) pixels: (u32, u32),
    pub(super) source_pixels: (u32, u32),
    pub(super) region: Option<Region>,
    pub(super) overlay: Option<crate::taskbar_status::Rect>,
    /// Only visible desktop pixels contain the taskbar; PrintWindow/WGC/private seats do not.
    pub(super) desktop_capture: bool,
    /// Set when captured via WGC (`crop: true`): `check_target` validates window geometry instead of `Monitor::all()`.
    pub(super) wgc_window: Option<u32>,
    /// Hosting monitor ID so `wait`/`act` feedback never passes a window HWND as `monitor_id`.
    pub(super) host_monitor_id: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Region { pub(super) x: u32, pub(super) y: u32, pub(super) width: u32, pub(super) height: u32 }
impl Region {
    pub(super) fn validate(self, pixels: (u32, u32)) -> Result<()> {
        if self.width == 0 || self.height == 0
            || self.x.checked_add(self.width).is_none_or(|v| v > pixels.0)
            || self.y.checked_add(self.height).is_none_or(|v| v > pixels.1) {
            return Err("region超出所选图片范围；regionSpace=image用图内像素，source用originalWidth/originalHeight原始像素".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub(super) struct SemanticMeta {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) hwnd: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) runtime_id: Vec<i32>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) role: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) name: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) automation_id: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) patterns: u8,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) in_overlay: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) disabled: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) checked: Option<bool>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) sort: Option<&'static str>,
    #[allow(dead_code)]
    pub(super) is_plain_button: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ControlTarget {
    pub(super) id: u32,
    pub(super) image_id: String,
    pub(super) x: i32,
    pub(super) y: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) screen_x: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) screen_y: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) target_pid: Option<u32>,
    pub(super) rect: [u32; 4],
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) semantic: Option<SemanticMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ElementSummary {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) state: String,
}

#[derive(Clone)]
pub(super) struct RawResizeCache {
    pub(super) stream: String,
    pub(super) raw: Arc<xcap::image::RgbaImage>,
    pub(super) target_dims: (u32, u32),
    pub(super) region: Option<Region>,
    pub(super) resized: Arc<xcap::image::RgbaImage>,
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) id: String,
    pub(super) owner: String,
    pub(super) taken: Instant,
    pub(super) window: Option<u32>,
    pub(super) max_edge: u32,
    pub(super) foreground: Option<(u32, u32)>,
    pub(super) shots: Vec<Shot>,
    pub(super) invalidated: Option<String>,
    /// 后台截图：act 必须同样带 background，两种模式的快照互不通用。
    pub(super) background: bool,
    /// What the model actually received per image, so unchanged repeats are not resent.
    pub(super) delivered: Vec<Delivered>,
    /// Auto-collected UIA controls mapped to screenshot pixel coords for O(1) `id` targeting in act/zoom.
    pub(super) controls: Vec<ControlTarget>,
    /// Safe blank outside point `(image_id, x, y)` when a native popup/menu/dialog is open.
    pub(super) overlay_outside: Option<(String, i32, i32)>,
    /// True when the observed overlay is a `!hasConfirm` `popover | menu | listbox`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) overlay_is_non_confirm_popover: bool,
    /// Physical screen rect `(x, y, w, h)` of the observed overlay when present.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) overlay_rect: Option<(i32, i32, i32, i32)>,
    /// Primary scrollable region center `(image_id, x, y)` for `scroll` without explicit coords.
    pub(super) primary_scroll: Option<(String, i32, i32)>,
    /// Zero-resize short-circuit cache keyed by `Arc::ptr_eq` on raw DXGI/WGC frames.
    pub(super) raw_resize_cache: Vec<RawResizeCache>,
    /// Last structured elements per HWND for compact Wave B2 `elementsDiff` (`+added/-removed/~changed`).
    pub(super) last_elements_sig: Option<(u32, Vec<ElementSummary>)>,
    /// Last disabled buttons per HWND for factual `delta.enabledActions` on `jianlai_act`.
    pub(super) last_disabled_buttons: Option<(u32, Vec<DisabledButtonSig>)>,
    /// Cached focused element from the single UIA pass (avoids extra 85ms serial `focused_element()` query).
    #[cfg(windows)]
    pub(super) last_focused: Option<uia::FocusedInfo>,
}

pub(super) fn is_pure_window_scoped_batch(actions: &[Action]) -> bool {
    !actions.is_empty()
        && actions.iter().all(|a| {
            let no_coords_or_id = a.id.is_none()
                && a.to_id.is_none()
                && a.to.is_none()
                && a.x.is_none()
                && a.y.is_none()
                && a.to_x.is_none()
                && a.to_y.is_none();
            no_coords_or_id
                && (matches!(
                    a.action.as_str(),
                    "press" | "type" | "wait" | "wait_until" | "dismiss"
                ) || (a.target.is_some()
                    && matches!(
                        a.action.as_str(),
                        "click" | "double_click" | "toggle" | "select" | "move" | "scroll"
                    )))
        })
}

pub(super) fn bootstrap_focused_window_snapshot(
    owner: &str,
    req_wid: u32,
    fg: (u32, u32),
    max_edge: u32,
    prev: Option<&Snapshot>,
) -> Result<Option<Snapshot>> {
    #[cfg(windows)]
    {
        privilege::check_window_writable(req_wid)?;
        let Some(info) = privilege::window_info_fast(req_wid) else {
            return Ok(None);
        };
        if info.minimized || info.rect.2 == 0 || info.rect.3 == 0 {
            return Ok(None);
        }
        let monitors = Monitor::all().map_err(err)?;
        let mon_rect = privilege::window_monitor_rect(req_wid);
        let surface = mon_rect
            .and_then(|(mx, my, mw, mh)| {
                monitors.iter().find_map(|m| {
                    let s = monitor_surface(m).ok()?;
                    (s.x == mx && s.y == my && s.width == mw && s.height == mh).then_some(s)
                })
            })
            .or_else(|| monitors.first().and_then(|m| monitor_surface(m).ok()));
        let Some(surface) = surface else {
            return Ok(None);
        };
        let image_id = format!("monitor-{}", surface.id);
        let shot = Shot {
            image_id,
            pixels: (surface.width, surface.height),
            source_pixels: (surface.width, surface.height),
            host_monitor_id: Some(surface.id),
            surface,
            region: None,
            overlay: None,
            desktop_capture: true,
            wgc_window: None,
        };
        let same_owner_prev = prev.filter(|s| s.owner == owner && !s.background);
        return Ok(Some(Snapshot {
            id: uuid::Uuid::new_v4().to_string(),
            owner: owner.to_string(),
            taken: Instant::now(),
            window: None,
            max_edge,
            foreground: Some(fg),
            shots: vec![shot],
            invalidated: None,
            background: false,
            delivered: same_owner_prev
                .map(|s| s.delivered.clone())
                .unwrap_or_default(),
            controls: Vec::new(),
            overlay_outside: None,
            overlay_is_non_confirm_popover: false,
            overlay_rect: None,
            primary_scroll: None,
            raw_resize_cache: same_owner_prev
                .map(|s| s.raw_resize_cache.clone())
                .unwrap_or_default(),
            last_elements_sig: same_owner_prev.and_then(|s| s.last_elements_sig.clone()),
            last_disabled_buttons: same_owner_prev.and_then(|s| s.last_disabled_buttons.clone()),
            last_focused: None,
        }));
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, req_wid, fg, max_edge, prev);
        Ok(None)
    }
}

pub(super) fn bind_input_snapshot<'a>(requested: &mut Option<String>, snapshot: Option<&'a Snapshot>, owner: &str, background: bool) -> Option<&'a Snapshot> {
    let current = snapshot.filter(|snap| snap.owner == owner && snap.background == background
        && snap.invalidated.is_none() && snap.taken.elapsed() <= Duration::from_secs(180));
    if requested.as_deref().is_none_or(|id| id.trim().is_empty()) {
        *requested = current.map(|snap| snap.id.clone());
    }
    current
}

pub(super) fn is_pure_non_positional_action(a: &Action) -> bool {
    let has_any_pos = a.id.is_some()
        || a.to_id.is_some()
        || a.to.is_some()
        || a.target.is_some()
        || a.x.is_some()
        || a.y.is_some()
        || a.to_x.is_some()
        || a.to_y.is_some();
    !has_any_pos
        && matches!(
            a.action.as_str(),
            "press" | "key" | "wait" | "wait_until" | "type"
        )
}

pub(super) fn is_pure_non_positional_batch(actions: &[Action]) -> bool {
    !actions.is_empty() && actions.iter().all(is_pure_non_positional_action)
}

pub(super) fn is_prior_action_invalidation(reason: &str) -> bool {
    matches!(
        reason,
        "动作已执行，请先观察新画面，不重放输入"
            | "后台动作已执行，请先观察新画面，不重放输入"
            | "后台部分动作已执行，请先观察新画面"
    )
}

pub(super) fn bind_input_snapshot_for_actions<'a>(
    requested: &mut Option<String>,
    snapshot: Option<&'a Snapshot>,
    owner: &str,
    background: bool,
    actions: &[Action],
    live_fg_hwnd: Option<u32>,
) -> (Option<&'a Snapshot>, bool) {
    if let Some(cur) = bind_input_snapshot(requested, snapshot, owner, background) {
        return (Some(cur), false);
    }
    let Some(snap) = snapshot.filter(|s| {
        s.owner == owner
            && s.background == background
            && s.taken.elapsed() <= Duration::from_secs(180)
            && s.invalidated.as_deref().is_some_and(is_prior_action_invalidation)
    }) else {
        return (None, false);
    };
    if !is_pure_non_positional_batch(actions) {
        return (None, false);
    }
    let req_trimmed = requested.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if req_trimmed.is_some_and(|req_id| req_id != snap.id) {
        return (None, false);
    }
    let window_matches = if background {
        snap.window.is_some()
    } else {
        let expected_hwnd = snap.window.or_else(|| snap.foreground.map(|(h, _)| h));
        expected_hwnd.is_some() && live_fg_hwnd == expected_hwnd
    };
    if !window_matches {
        return (None, false);
    }
    if req_trimmed.is_none() {
        *requested = Some(snap.id.clone());
    }
    (Some(snap), true)
}

pub(super) static LAST_OBSERVED_OVERLAY_HWND: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn is_non_confirm_popover_overlay(kind: &str, has_confirm: bool) -> bool {
    !has_confirm && matches!(kind, "popover" | "menu" | "listbox")
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn overlay_action_hint(has_confirm: bool) -> &'static str {
    if has_confirm {
        "弹层含确认按钮，操作后点击确认或 dismiss 关闭。"
    } else {
        "无确认弹层：选完优先用 dismiss 或点弹层外空白处收起（避免用 Escape 导致无效或撤销）。"
    }
}

/// Concise Chrome-aligned hint for active popovers; embeds `@(x,y)` when a live-verified `outsidePoint` exists.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn overlay_action_hint_with_outside(
    has_confirm: bool,
    outside: Option<(i32, i32)>,
) -> String {
    match (has_confirm, outside) {
        (false, Some((px, py))) => format!(
            "无确认弹层：选完优先用 dismiss 或点 @({px},{py}) 空白处收起（避免用 Escape 导致无效或撤销）。"
        ),
        _ => overlay_action_hint(has_confirm).to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DisabledButtonSig {
    pub(super) runtime_id: Vec<i32>,
    pub(super) norm_role: &'static str,
    pub(super) norm_name: String,
    pub(super) in_overlay: bool,
    pub(super) screen_xy: [i32; 2],
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn normalize_control_name_ws(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn collect_disabled_buttons(controls: &[ControlTarget]) -> Vec<DisabledButtonSig> {
    controls
        .iter()
        .filter_map(|c| {
            let m = c.semantic.as_ref()?;
            if !m.disabled || canonical_role_group(&m.role) != "button" {
                return None;
            }
            let norm_name = normalize_control_name_ws(&m.name);
            if m.runtime_id.is_empty() && norm_name.is_empty() {
                return None;
            }
            Some(DisabledButtonSig {
                runtime_id: m.runtime_id.clone(),
                norm_role: "button",
                norm_name,
                in_overlay: m.in_overlay,
                screen_xy: [c.screen_x, c.screen_y],
            })
        })
        .collect()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn match_disabled_sig_fields(
    p: &DisabledButtonSig, runtime_id: &[i32], norm_name: &str, in_overlay: bool, screen_x: i32, screen_y: i32,
) -> Option<(u8, u64)> {
    if p.in_overlay != in_overlay { return None; }
    if !p.runtime_id.is_empty() && p.runtime_id.as_slice() == runtime_id { return Some((0, 0)); }
    if !p.norm_name.is_empty() && p.norm_role == "button" && p.norm_name == norm_name {
        let (dx, dy) = (p.screen_xy[0].abs_diff(screen_x) as u64, p.screen_xy[1].abs_diff(screen_y) as u64);
        if dx <= 64 && dy <= 64 {
            return Some((1, dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))));
        }
    }
    None
}

#[cfg_attr(not(windows), allow(dead_code))]
fn match_disabled_sig_rank(p: &DisabledButtonSig, c: &ControlTarget, m: &SemanticMeta, norm_name: &str) -> Option<(u8, u64)> {
    match_disabled_sig_fields(p, &m.runtime_id, norm_name, m.in_overlay, c.screen_x, c.screen_y)
}

/// Retains prior `last_disabled_buttons` entries that were NOT re-observed (enabled or disabled)
/// when a UIA scan truncated (`deadline`/`visitLimit`/`itemLimit`/`queryFailed`), so `delta.enabledActions`
/// still fires once the button re-enters view enabled. Full non-truncated scans replace the list cleanly.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn merge_disabled_buttons(
    prev: Option<&[DisabledButtonSig]>,
    curr_controls: &[ControlTarget],
    truncated: bool,
) -> Vec<DisabledButtonSig> {
    let mut next = collect_disabled_buttons(curr_controls);
    if !truncated {
        return next;
    }
    let Some(prev_list) = prev else {
        return next;
    };
    for p in prev_list {
        if next.len() >= 64 {
            break;
        }
        let reobserved = curr_controls.iter().any(|c| {
            let Some(m) = c.semantic.as_ref() else {
                return false;
            };
            if canonical_role_group(&m.role) != "button" {
                return false;
            }
            let norm_name = normalize_control_name_ws(&m.name);
            match_disabled_sig_rank(p, c, m, &norm_name).is_some()
        });
        if !reobserved {
            next.push(p.clone());
        }
    }
    next
}

/// Factual, zero-wordlist detection of buttons transitioning `disabled -> !disabled` after an
/// executed `jianlai_act` batch. Matches strictly by `runtime_id` (when non-empty) OR
/// `(role, normalized_name, in_overlay)` within `<= 64px` screen distance — never by SoM `id`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn diff_enabled_actions(
    prev_disabled: &[DisabledButtonSig],
    curr_controls: &[ControlTarget],
) -> Vec<String> {
    if prev_disabled.is_empty() {
        return Vec::new();
    }
    let mut matched = vec![false; prev_disabled.len()];
    let mut out = Vec::new();
    for c in curr_controls {
        let Some(m) = c.semantic.as_ref() else {
            continue;
        };
        if m.disabled || canonical_role_group(&m.role) != "button" {
            continue;
        }
        let norm_name = normalize_control_name_ws(&m.name);
        let found = prev_disabled
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                if matched[idx] {
                    return None;
                }
                match_disabled_sig_rank(p, c, m, &norm_name).map(|rank| (rank, idx))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, idx)| idx);
        if let Some(idx) = found {
            matched[idx] = true;
            let trimmed = m.name.trim();
            if trimmed.is_empty() {
                out.push(format!("[{}] {} @({},{})", c.id, m.role, c.x, c.y));
            } else {
                out.push(format!("[{}] {} \"{}\" @({},{})", c.id, m.role, trimmed, c.x, c.y));
            }
        }
    }
    out
}

#[cfg(windows)]
pub(super) fn attach_act_enabled_actions(
    result: &mut Value,
    completed: usize,
    pre_snap_id: &str,
    pre_disabled: Option<&(u32, Vec<DisabledButtonSig>)>,
    after_snap: Option<&Snapshot>,
) {
    if completed == 0 {
        return;
    }
    let (Some((prev_h, prev_btns)), Some(after)) = (pre_disabled, after_snap) else {
        return;
    };
    if after.id == pre_snap_id {
        return;
    }
    let after_h = after
        .last_disabled_buttons
        .as_ref()
        .map(|(h, _)| *h)
        .or(after.window)
        .or_else(|| after.foreground.map(|(h, _)| h));
    if after_h != Some(*prev_h) {
        return;
    }
    let enabled = diff_enabled_actions(prev_btns, &after.controls);
    if enabled.is_empty() {
        return;
    }
    let clause = format!("新变为可用：{}。", enabled.join("、"));
    result["enabledActions"] = json!(enabled);
    if let Some(delta_obj) = result.get_mut("delta").and_then(Value::as_object_mut) {
        delta_obj.insert("enabledActions".into(), json!(enabled));
        delta_obj.insert("changed".into(), json!(true));
    } else {
        result["delta"] = json!({
            "changed": true,
            "enabledActions": enabled,
        });
    }
    if let Some(obj) = result.as_object_mut() {
        match obj.get("executedNotice").and_then(Value::as_str).map(str::trim_end) {
            Some(prev) if !prev.trim().is_empty() => {
                if !prev.contains(&clause) {
                    obj.insert("executedNotice".into(), json!(format!("{prev} {clause}")));
                }
            }
            _ => {
                obj.insert("executedNotice".into(), json!(clause));
            }
        }
    }
}

pub(super) fn check_overlay(shot: &Shot, action: &Action, current: Option<crate::taskbar_status::Rect>) -> Result<Option<crate::visual_guard::PixelRect>> {
    let current = overlay_on_surface(&shot.surface, current);
    if guarded_pointer(action) {
        let start = action.exact_screen.map(Ok).unwrap_or_else(|| point(shot, action.x, action.y))?;
        let end = if action.action == "drag" {
            action.exact_to_screen.map(Ok).unwrap_or_else(|| point(shot, action.to_x, action.to_y))?
        } else {
            start
        };
        if [shot.overlay, current].into_iter().flatten().any(|r|
            [start, end].iter().any(|&(x,y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)) {
            return Err("工具不能点击或拖动任务栏状态提示，请选择提示区域之外的目标".into());
        }
    }
    Ok((shot.overlay == current).then(|| overlay_region(&shot.surface, shot.source_pixels, current)).flatten())
}

// Scroll is excluded: it never lands on the taskbar status strip in a harmful way and is reversible.
pub(super) fn guarded_pointer(action: &Action) -> bool {
    matches!(action.action.as_str(), "click" | "double_click" | "drag" | "toggle" | "select")
        || (matches!(action.action.as_str(), "type" | "dismiss")
            && (action.exact_screen.is_some() || (action.x.is_some() && action.y.is_some())))
}
pub(super) fn pointer_matches(expected:(i32,i32),actual:(i32,i32)) -> bool {
    // Allow native rounding (e.g. a late SendInput normalization), not a wrong monitor or DPI mapping.
    (expected.0 as i64-actual.0 as i64).abs()<=2 && (expected.1 as i64-actual.1 as i64).abs()<=2
}
/// Read-only snapshot geometry & TTL validator for `jianlai_view(target="zoom")`.
/// Validates 180s expiry and monitor/WGC surface stability WITHOUT checking foreground
/// `check_window_writable(fg_hwnd)`, `regain`, or taskbar input overlay — so zooming a
/// previously captured screenshot while Nova itself is foreground never fails with self-UI block.
pub(super) fn check_snapshot_geometry(snap: &Snapshot, shot: &Shot) -> Result<()> {
    if snap.taken.elapsed() > Duration::from_secs(180) {
        return Err("截图已过期".into());
    }
    let bg = background::active();
    if let Some(wgc_wid) = shot.wgc_window {
        // #46 B1: Validate WGC-cropped window geometry directly against Win32 window state instead of `Monitor::all()`.
        #[cfg(windows)]
        {
            let Some(info) = privilege::window_info_fast(wgc_wid) else {
                wgc::evict_window(wgc_wid);
                return Err(closed_window_error(Some(wgc_wid)));
            };
            if info.minimized
                || (info.rect.0, info.rect.1, info.rect.2, info.rect.3)
                    != (shot.surface.x, shot.surface.y, shot.surface.width, shot.surface.height)
            {
                wgc::evict_window(wgc_wid);
                return Err("目标窗口已最小化、移动或尺寸改变，请重新截图".into());
            }
        }
        #[cfg(not(windows))]
        {
            let _ = wgc_wid;
        }
    } else if let Some(id) = snap.window {
        #[cfg(windows)]
        {
            let Some(info) = privilege::window_info_fast(id) else {
                wgc::evict_window(id);
                return Err(closed_window_error(Some(id)));
            };
            if info.minimized
                || (info.rect.0, info.rect.1, info.rect.2, info.rect.3)
                    != (shot.surface.x, shot.surface.y, shot.surface.width, shot.surface.height)
            {
                wgc::evict_window(id);
                return Err("后台窗口已最小化、移动或尺寸改变，请重新观察".into());
            }
        }
        #[cfg(not(windows))]
        {
            let w = window(id)?;
            if w.is_minimized().map_err(err)? || window_surface(&w)? != shot.surface {
                return Err("后台窗口已最小化、移动或尺寸改变，请重新截图".into());
            }
        }
    } else if bg {
        let seat = background::seat_surface()?;
        if snap.shots.iter().any(|s| s.surface != seat) {
            return Err("座席已重启或尺寸改变，请重新截图".into());
        }
    } else {
        let monitors = Monitor::all().map_err(err)?;
        let current = monitors
            .iter()
            .map(monitor_surface)
            .collect::<Result<Vec<_>>>()?;
        if snap.shots.iter().any(|s| s.wgc_window.is_none() && !current.contains(&s.surface)) {
            return Err("显示器布局已改变，请重新截图".into());
        }
    }
    Ok(())
}

pub(super) fn check_target(snap: &Snapshot, shot: &Shot, a: &Action) -> Result<()> {
    if snap.taken.elapsed() > Duration::from_secs(180) {
        return Err("截图已过期".into());
    }
    let has_target_pt = a.exact_screen.is_some() || (a.x.is_some() && a.y.is_some());
    if (a.action == "type" && !has_target_pt)
        || a.action == "press"
        || (a.action == "dismiss" && !has_target_pt)
    {
        regain(snap.foreground)?;
    }
    let bg = background::active();
    let overlay = overlay_on_surface(&shot.surface, overlay_bounds(shot.desktop_capture));
    check_overlay(shot, a, overlay)?;
    #[cfg(windows)]
    if !bg {
        if guarded_pointer(a) {
            let (sx, sy) = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?;
            let disp_xy = a.x.zip(a.y).or_else(|| map_screen_pt_to_shot(shot, (sx, sy)));
            privilege::check_point_target_with_display(sx, sy, disp_xy, a.target_pid)?;
            // J4.1 + J4.2: Validate BOTH drag start AND drag destination against Nova self-PID & UIPI!
            if a.action == "drag" {
                let (tx, ty) = a.exact_to_screen.map(Ok).unwrap_or_else(|| point(shot, a.to_x, a.to_y))?;
                let disp_to = a.to_x.zip(a.to_y).or_else(|| map_screen_pt_to_shot(shot, (tx, ty)));
                privilege::check_point_target_with_display(tx, ty, disp_to, a.to_target_pid)?;
            }
        } else if let Some((fg_hwnd, _)) = snap.foreground {
            privilege::check_window_writable(fg_hwnd)?;
        } else {
            privilege::check_session_ready()?;
        }
    }
    if shot.wgc_window.is_none() && snap.window.is_some() && !bg {
        return Err("旧窗口快照不再用于桌面输入，请重新截屏".into());
    }
    check_snapshot_geometry(snap, shot)?;
    if overlay != overlay_on_surface(&shot.surface, overlay_bounds(shot.desktop_capture)) { return Err("落点校验期间任务栏状态条范围改变，请重新截图".into()); }
    Ok(())
}

