//! Out-of-context Windows `WinEvent` Reactive UI Bus (`ReactiveUiBus` — R3 M1):
//! - Dedicated lightweight message-pump thread installing `SetWinEventHook` with
//!   `WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS` (0 DLL injection, 0 self-event noise).
//! - Tracks per-root-HWND `(structure_seq, prop_seq)` + global dialog/popup sequence so:
//!   1) `uia.rs` `TREE_CACHE` gets 0ms invalidation on non-focus mutations (`VALUECHANGE`,
//!      `NAMECHANGE`, `STATECHANGE`, `SHOW`, `HIDE`, `CREATE`, `DESTROY`, `DIALOGSTART`) while
//!      hitting in 0ms when the window is genuinely idle;
//!   2) Post-action causality settle wakes in 2–15ms on the target UI's first reaction and
//!      settles after a crisp quiet-debounce window (~32ms) instead of 390–550ms blind sleeps.
use std::{
    collections::HashMap,
    ptr::null_mut,
    sync::{Condvar, LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        DispatchMessageW, GetAncestor, GetMessageW, TranslateMessage, GA_ROOT, MSG,
    },
};

const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_DIALOGEND: u32 = 0x0011;
const EVENT_OBJECT_CREATE: u32 = 0x8000;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const EVENT_OBJECT_REORDER: u32 = 0x8004;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
const EVENT_OBJECT_VALUECHANGE: u32 = 0x800E;

const MAX_TRACKED_HWNDS: usize = 128;

type WinEventProc = Option<
    unsafe extern "system" fn(
        h_win_event_hook: isize,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        id_event_thread: u32,
        dwms_event_time: u32,
    ),
>;

#[link(name = "user32")]
extern "system" {
    fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        hmod_win_event_proc: isize,
        pfn_win_event_proc: WinEventProc,
        id_process: u32,
        id_thread: u32,
        dw_flags: u32,
    ) -> isize;
    fn UnhookWinEvent(h_win_event_hook: isize) -> i32;
}

#[derive(Clone, Copy, Debug)]
struct HwndEntry {
    structure_seq: u64,
    prop_seq: u64,
    last_at: Instant,
}

struct BusState {
    global_structure_seq: u64,
    global_prop_seq: u64,
    last_event_at: Option<Instant>,
    per_hwnd: HashMap<u32, HwndEntry>,
}

struct BusSync {
    state: Mutex<BusState>,
    cv: Condvar,
}

static BUS: LazyLock<BusSync> = LazyLock::new(|| BusSync {
    state: Mutex::new(BusState {
        global_structure_seq: 1,
        global_prop_seq: 1,
        last_event_at: None,
        per_hwnd: HashMap::new(),
    }),
    cv: Condvar::new(),
});

static STARTED: OnceLock<bool> = OnceLock::new();

/// Ensures the background out-of-context WinEvent listener thread is running.
pub(super) fn ensure_started() -> bool {
    *STARTED.get_or_init(|| {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let spawned = std::thread::Builder::new()
            .name("nova-reactive-bus".into())
            .spawn(move || unsafe {
                let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
                let hook_sys = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_DIALOGEND,
                    0,
                    Some(on_win_event),
                    0,
                    0,
                    flags,
                );
                let hook_obj = SetWinEventHook(
                    EVENT_OBJECT_CREATE,
                    EVENT_OBJECT_VALUECHANGE,
                    0,
                    Some(on_win_event),
                    0,
                    0,
                    flags,
                );
                let ok = hook_sys != 0 || hook_obj != 0;
                let _ = ready_tx.send(ok);
                if !ok {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if hook_sys != 0 {
                    let _ = UnhookWinEvent(hook_sys);
                }
                if hook_obj != 0 {
                    let _ = UnhookWinEvent(hook_obj);
                }
            })
            .is_ok();
        if !spawned {
            return false;
        }
        ready_rx
            .recv_timeout(Duration::from_millis(150))
            .unwrap_or(false)
    })
}

fn is_structural_event(event: u32) -> bool {
    matches!(
        event,
        EVENT_SYSTEM_FOREGROUND..=EVENT_SYSTEM_DIALOGEND
            | EVENT_OBJECT_CREATE
            | EVENT_OBJECT_DESTROY
            | EVENT_OBJECT_SHOW
            | EVENT_OBJECT_HIDE
            | EVENT_OBJECT_REORDER
    )
}

unsafe extern "system" fn on_win_event(
    _hook: isize,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Ignore noisy cursor/caret/mouse-location micro-events (`OBJID_CURSOR = -9`, `OBJID_CARET = -8`).
    if id_object == -9 || id_object == -8 {
        return;
    }
    // Pure `LOCATIONCHANGE` fires continuously during mouse hover/scrollbars; only track window-level moves (`id_object == 0`).
    if event == EVENT_OBJECT_LOCATIONCHANGE && id_object != 0 {
        return;
    }
    let root_u32 = if hwnd.is_null() {
        0
    } else {
        let root = GetAncestor(hwnd, GA_ROOT);
        (if root.is_null() { hwnd } else { root }) as usize as u32
    };
    let structural = is_structural_event(event);
    let now = Instant::now();
    let mut guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    if structural {
        guard.global_structure_seq = guard.global_structure_seq.wrapping_add(1);
    } else {
        guard.global_prop_seq = guard.global_prop_seq.wrapping_add(1);
    }
    guard.last_event_at = Some(now);
    if root_u32 != 0 {
        if !guard.per_hwnd.contains_key(&root_u32) && guard.per_hwnd.len() >= MAX_TRACKED_HWNDS {
            if let Some((&oldest_k, _)) = guard.per_hwnd.iter().min_by_key(|(_, v)| v.last_at) {
                guard.per_hwnd.remove(&oldest_k);
            }
        }
        let entry = guard.per_hwnd.entry(root_u32).or_insert(HwndEntry {
            structure_seq: 1,
            prop_seq: 1,
            last_at: now,
        });
        if structural {
            entry.structure_seq = entry.structure_seq.wrapping_add(1);
        } else {
            entry.prop_seq = entry.prop_seq.wrapping_add(1);
        }
        entry.last_at = now;
    }
    drop(guard);
    BUS.cv.notify_all();
}

/// Returns `(structure_seq, prop_seq)` for `hwnd` (keyed into `uia.rs` `TREE_CACHE`).
pub(super) fn hwnd_seqs(hwnd: u32) -> (u64, u64) {
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    if hwnd != 0 {
        if let Some(entry) = guard.per_hwnd.get(&hwnd) {
            return (entry.structure_seq, entry.prop_seq);
        }
    }
    (1, 1)
}

/// Pre-action causal snapshot captured BEFORE input dispatch.
#[derive(Clone, Copy, Debug)]
pub(super) struct ActionEpoch {
    pub hwnd: u32,
    pub hwnd_structure_seq: u64,
    pub hwnd_prop_seq: u64,
    pub global_structure_seq: u64,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(super) struct CausalWaitOutcome {
    pub reacted: bool,
    pub quiet_settled: bool,
    pub elapsed_ms: u128,
}

/// Captures pre-action sequence counters before dispatching an action.
pub(super) fn begin_action_epoch(hwnd: Option<u32>) -> ActionEpoch {
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    let h = hwnd.unwrap_or(0);
    let (hs, hp) = guard
        .per_hwnd
        .get(&h)
        .map(|e| (e.structure_seq, e.prop_seq))
        .unwrap_or((1, 1));
    ActionEpoch {
        hwnd: h,
        hwnd_structure_seq: hs,
        hwnd_prop_seq: hp,
        global_structure_seq: guard.global_structure_seq,
    }
}

fn has_epoch_reacted(state: &BusState, epoch: &ActionEpoch) -> (bool, Option<Instant>) {
    // Any new top-level window/menu/dialog (`global_structure_seq`) or mutation on `epoch.hwnd` counts!
    if state.global_structure_seq != epoch.global_structure_seq {
        return (true, state.last_event_at);
    }
    if epoch.hwnd != 0 {
        if let Some(entry) = state.per_hwnd.get(&epoch.hwnd) {
            if entry.structure_seq != epoch.hwnd_structure_seq
                || entry.prop_seq != epoch.hwnd_prop_seq
            {
                return (true, Some(entry.last_at));
            }
        }
    }
    (false, None)
}

/// Fast non-blocking check returning whether any causal WinEvent has fired since `epoch`.
#[allow(dead_code)]
pub(super) fn has_reacted_since(epoch: &ActionEpoch) -> bool {
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    has_epoch_reacted(&guard, epoch).0
}

/// Strict target-HWND-only reaction check (`epoch.hwnd != 0`), immune to background WinEvent noise
/// from unrelated desktop processes (Explorer tooltips, IME hidden windows, background tabs).
pub(super) fn has_hwnd_reacted_since(epoch: &ActionEpoch) -> bool {
    if epoch.hwnd == 0 {
        return false;
    }
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    guard.per_hwnd.get(&epoch.hwnd).is_some_and(|entry| {
        entry.structure_seq != epoch.hwnd_structure_seq || entry.prop_seq != epoch.hwnd_prop_seq
    })
}

/// Captures `(hwnd_structure_seq, hwnd_prop_seq)` strictly for `hwnd` (`target_hwnd` only!),
/// never mixing in `global_structure_seq` noise from unrelated processes.
pub(super) fn hwnd_activity_seq(hwnd: u32) -> (u64, u64) {
    if hwnd == 0 {
        return (1, 1);
    }
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .per_hwnd
        .get(&hwnd)
        .map(|e| (e.structure_seq, e.prop_seq))
        .unwrap_or((1, 1))
}

/// Captures `(global_structure_seq, hwnd_structure_seq, hwnd_prop_seq)` for legacy callers.
#[allow(dead_code)]
pub(super) fn snapshot_activity_seq(hwnd: u32) -> (u64, u64, u64) {
    let _ = ensure_started();
    let guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());
    let (hs, hp) = if hwnd != 0 {
        guard
            .per_hwnd
            .get(&hwnd)
            .map(|e| (e.structure_seq, e.prop_seq))
            .unwrap_or((1, 1))
    } else {
        (1, 1)
    };
    (guard.global_structure_seq, hs, hp)
}

/// Event-driven causal wait:
/// 1) Waits up to `reaction_budget` (e.g. 80ms) for the first UI reaction after `epoch`;
/// 2) Once reacted, waits for a `quiet_window` (e.g. 32ms) without further WinEvent bursts on `epoch.hwnd`,
///    bounded by `max_budget` and checking `super::is_cancelled()` every 20ms.
pub(super) fn wait_causal_quiet(
    epoch: ActionEpoch,
    reaction_budget: Duration,
    quiet_window: Duration,
    max_budget: Duration,
) -> Result<CausalWaitOutcome, String> {
    wait_causal_quiet_with_min_floor(epoch, Duration::ZERO, reaction_budget, quiet_window, max_budget)
}

/// Event-driven causal wait with a guaranteed `min_floor` reaction floor (e.g. `60ms` when absorbing
/// a trailing `wait(ms)`), waking as soon as UI activity settles after `min_floor`.
pub(super) fn wait_causal_quiet_with_min_floor(
    epoch: ActionEpoch,
    min_floor: Duration,
    reaction_budget: Duration,
    quiet_window: Duration,
    max_budget: Duration,
) -> Result<CausalWaitOutcome, String> {
    let started = Instant::now();
    let eff_min_floor = min_floor.min(max_budget);
    if !ensure_started() {
        super::sleep_cancellable(reaction_budget.max(eff_min_floor).min(max_budget))?;
        return Ok(CausalWaitOutcome {
            reacted: false,
            quiet_settled: false,
            elapsed_ms: started.elapsed().as_millis(),
        });
    }
    let reaction_deadline = started + reaction_budget.max(eff_min_floor).min(max_budget);
    let min_deadline = started + eff_min_floor;
    let total_deadline = started + max_budget;
    let mut guard = BUS.state.lock().unwrap_or_else(|p| p.into_inner());

    // Phase 1: Wait for first UI reaction (may have already occurred synchronously during input!).
    let mut reacted_at = loop {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        let (reacted, last_at) = has_epoch_reacted(&guard, &epoch);
        let now = Instant::now();
        if reacted && now >= min_deadline {
            break Some(last_at.unwrap_or(now));
        }
        if now >= reaction_deadline {
            break reacted.then(|| last_at.unwrap_or(now));
        }
        let wake_until = if reacted {
            min_deadline
        } else {
            reaction_deadline
        };
        let slice = wake_until
            .saturating_duration_since(now)
            .min(Duration::from_millis(20));
        let (next_guard, _) = BUS
            .cv
            .wait_timeout(guard, slice)
            .unwrap_or_else(|p| p.into_inner());
        guard = next_guard;
    };

    let Some(mut latest) = reacted_at.take() else {
        return Ok(CausalWaitOutcome {
            reacted: false,
            quiet_settled: true,
            elapsed_ms: started.elapsed().as_millis(),
        });
    };

    // Phase 2: Debounce until `quiet_window` elapses after the latest event on `epoch.hwnd` / global structure,
    // while also honoring `min_deadline`.
    let mut prev_gs = guard.global_structure_seq;
    let mut prev_hwnd = guard
        .per_hwnd
        .get(&epoch.hwnd)
        .map(|e| (e.structure_seq, e.prop_seq));
    loop {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        let now = Instant::now();
        let quiet_target = (latest + quiet_window).max(min_deadline).min(total_deadline);
        if now >= quiet_target {
            let quiet_settled = now.saturating_duration_since(latest) >= quiet_window;
            return Ok(CausalWaitOutcome {
                reacted: true,
                quiet_settled,
                elapsed_ms: started.elapsed().as_millis(),
            });
        }
        let slice = quiet_target
            .saturating_duration_since(now)
            .min(Duration::from_millis(20));
        let (next_guard, _) = BUS
            .cv
            .wait_timeout(guard, slice)
            .unwrap_or_else(|p| p.into_inner());
        guard = next_guard;
        let cur_hwnd = guard
            .per_hwnd
            .get(&epoch.hwnd)
            .map(|e| (e.structure_seq, e.prop_seq, e.last_at));
        if epoch.hwnd == 0 && guard.global_structure_seq != prev_gs {
            prev_gs = guard.global_structure_seq;
            latest = guard.last_event_at.unwrap_or_else(Instant::now);
        }
        if cur_hwnd.map(|(s, p, _)| (s, p)) != prev_hwnd {
            prev_hwnd = cur_hwnd.map(|(s, p, _)| (s, p));
            if let Some((_, _, at)) = cur_hwnd {
                latest = latest.max(at);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_reaction_tracks_per_hwnd_and_global_structural_mutations() {
        let mut state = BusState {
            global_structure_seq: 10,
            global_prop_seq: 20,
            last_event_at: None,
            per_hwnd: HashMap::new(),
        };
        let t0 = Instant::now();
        state.per_hwnd.insert(
            42,
            HwndEntry {
                structure_seq: 3,
                prop_seq: 7,
                last_at: t0,
            },
        );
        let ep = ActionEpoch {
            hwnd: 42,
            hwnd_structure_seq: 3,
            hwnd_prop_seq: 7,
            global_structure_seq: 10,
        };
        assert_eq!(has_epoch_reacted(&state, &ep).0, false);

        // Unrelated HWND property change must NOT falsely trigger `ep` reaction.
        state.global_prop_seq += 1;
        state.per_hwnd.insert(
            99,
            HwndEntry {
                structure_seq: 1,
                prop_seq: 2,
                last_at: t0,
            },
        );
        assert_eq!(has_epoch_reacted(&state, &ep).0, false);

        // Property change on target HWND triggers immediately.
        state.per_hwnd.get_mut(&42).unwrap().prop_seq += 1;
        assert_eq!(has_epoch_reacted(&state, &ep).0, true);

        // Global structural event (e.g. #32770 modal dialog pop) also triggers immediately.
        let ep2 = ActionEpoch {
            hwnd: 42,
            hwnd_structure_seq: 3,
            hwnd_prop_seq: 8,
            global_structure_seq: 10,
        };
        state.global_structure_seq += 1;
        assert_eq!(has_epoch_reacted(&state, &ep2).0, true);
        // Meanwhile strict target-HWND check (`has_hwnd_reacted_since`) ignores `global_structure_seq`
        // noise from unrelated PIDs unless `ep2.hwnd` itself mutated!
        assert!(
            !(state.per_hwnd.get(&ep2.hwnd).is_some_and(|e| {
                e.structure_seq != ep2.hwnd_structure_seq || e.prop_seq != ep2.hwnd_prop_seq
            }))
        );
        assert_eq!(hwnd_activity_seq(0), (1, 1));
    }
}
