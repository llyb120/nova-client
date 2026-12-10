//! Trailing wait folding, post-input debounce policy, progressive & causal frame settle loops,
//! dirty-rect tile diffs, and transient loading detection.

use super::*;

pub(super) fn is_real_ui_action_for_wait_folding(a: &Action) -> bool {
    matches!(
        a.action.as_str(),
        "click"
            | "double_click"
            | "type"
            | "press"
            | "scroll"
            | "drag"
            | "toggle"
            | "select"
            | "dismiss"
    )
}

/// Pure planner deciding whether trailing `Action::Wait { ms }` step(s) at the end of `actions`
/// should be folded into event-driven causal settle (`Some((first_trailing_wait_idx, total_wait_ms))`)
/// instead of burning a blind `thread::sleep(ms)` before `observe_with_opts`!
/// Preserves exact `sleep(ms)` for standalone `[wait(ms)]` (`actions.len() == 1` or all-wait batches)
/// and when `feedback == Some("none")`.
pub(super) fn plan_trailing_wait_folding(actions: &[Action], feedback: Option<&str>) -> Option<(usize, u64)> {
    if actions.len() < 2 || matches!(feedback, Some("none")) {
        return None;
    }
    let mut first_wait = actions.len();
    while first_wait > 0 && actions[first_wait - 1].action == "wait" {
        first_wait -= 1;
    }
    if first_wait == 0 || first_wait == actions.len() {
        return None;
    }
    if !actions[..first_wait].iter().any(is_real_ui_action_for_wait_folding) {
        return None;
    }
    let total_ms = actions[first_wait..]
        .iter()
        .map(|a| a.ms.unwrap_or(250))
        .fold(0u64, u64::saturating_add);
    (total_ms > 0).then_some((first_wait, total_ms))
}

/// True when `a` triggers text/search input or submission whose downstream UI/network debounce
/// (typically `250..450ms`) must not be cut off by an early 2-frame static settle.
pub(super) fn action_triggers_input_debounce(a: &Action) -> bool {
    matches!(a.action.as_str(), "type" | "paste")
        || (matches!(a.action.as_str(), "press" | "key")
            && a.key.as_deref().is_some_and(|k| {
                let low = k.to_ascii_lowercase();
                low.contains("enter") || low.contains("return")
            }))
}

pub(super) fn batch_has_post_input_debounce(actions: &[Action], wait_start: usize, wait_ms: u64) -> bool {
    wait_ms >= 500
        && wait_start > 0
        && actions[..wait_start]
            .iter()
            .rev()
            .take(2)
            .any(action_triggers_input_debounce)
}

#[inline]
pub(super) fn post_input_debounce_floor_ms(wait_ms: u64, post_input_debounce: bool) -> u64 {
    if post_input_debounce && wait_ms >= 500 {
        (wait_ms / 2).min(450)
    } else {
        wait_ms.min(TRAILING_WAIT_MIN_REACTION_MS)
    }
}

#[inline]
pub(super) fn causal_settle_hard_cap_ms(wait_ms: u64, post_input_debounce: bool) -> u64 {
    if post_input_debounce && wait_ms > TRAILING_WAIT_SETTLE_CAP_MS {
        wait_ms.min(TRAILING_WAIT_LONG_INPUT_CAP_MS)
    } else {
        wait_ms.clamp(TRAILING_WAIT_MIN_CAP_MS, TRAILING_WAIT_SETTLE_CAP_MS)
    }
}

/// Active-transition ceiling when the caller explicitly requested a longer folded wait:
/// - For `wait_ms <= 1500`: honors up to `min(wait_ms, 1450ms)` (or `base` if larger);
/// - For explicit multi-second waits (`wait_ms > 1500`): honors up to `wait_ms.min(10_000)` while
///   transitions or transient loading are in flight (dead clicks with `!saw_change && !loading` still
///   early-exit at `TRAILING_WAIT_DEAD_CLICK_CAP_MS`).
#[inline]
pub(super) fn causal_settle_active_transition_cap_ms(wait_ms: u64, post_input_debounce: bool) -> u64 {
    if wait_ms > TRAILING_WAIT_LONG_THRESHOLD_MS {
        return wait_ms.min(TRAILING_WAIT_MAX_EXPLICIT_CAP_MS);
    }
    let base = causal_settle_hard_cap_ms(wait_ms, post_input_debounce);
    if wait_ms > base {
        wait_ms.min(TRAILING_WAIT_ACTIVE_TRANSITION_CAP_MS).max(base)
    } else {
        base
    }
}

/// Detects transient async loading / searching placeholders (`搜索中`, `正在搜索`, `加载中`,
/// `正在加载`, or standalone `Loading` / `Loading...`), plus faint-grey single-symbol OCR middle
/// garbles such as `"0 搜 # 中"`, without false-matching compound words or real result lines.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_transient_loading_text(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if ["搜索中", "正在搜索", "加载中", "正在加载"]
        .iter()
        .any(|kw| t.contains(kw))
    {
        return true;
    }
    if t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok.eq_ignore_ascii_case("loading"))
    {
        return true;
    }
    let compact: Vec<char> = t.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() <= 8 {
        for w in compact.windows(3) {
            let is_symbol_garble = !w[1].is_alphanumeric()
                && !matches!(w[1] as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF);
            if matches!(w[0], '搜' | '加') && is_symbol_garble && w[2] == '中' {
                return true;
            }
        }
    }
    false
}

pub(super) const SETTLE_INTERVALS: [Duration; 3] = [
    Duration::from_millis(60),
    Duration::from_millis(80),
    Duration::from_millis(100),
];
pub(super) const FAST_ACTIVATE_SETTLE_INTERVALS: [Duration; 2] = [
    Duration::from_millis(65),
    Duration::from_millis(85),
];
pub(super) const SCROLL_INITIAL_SETTLE_WAIT_MS: u64 = 45;
pub(super) const SCROLL_SETTLE_INTERVALS: [Duration; 4] = [
    Duration::from_millis(55),
    Duration::from_millis(75),
    Duration::from_millis(90),
    Duration::from_millis(110),
];
pub(super) const SCROLL_SETTLE_MAX_SAMPLES: usize = 4;
pub(super) const SCROLL_SETTLE_SAMPLE_CAP_MS: u64 = 450;
pub(super) const SETTLE_MAX_SAMPLES: usize = 4;
pub(super) const SETTLE_NOISE_TILES: usize = 2;
/// Caret blink / loading dot / tooltip edge. Two consecutive samples under this are not worth a `~1s` tail.
pub(super) const MICRO_MOTION_TILES: usize = 4;
/// Shortened Sample 3 confirm beat after `DXGI NoUpdate` when `ReactiveUiBus` observed zero target-HWND events.
const QUIET_CONFIRM_SAMPLE3_MS: u64 = 45;
/// Minimum elapsed settle time before the first `detect_frame_transient_loading` UIA+OCR probe.
#[cfg_attr(not(windows), allow(dead_code))]
const TRANSIENT_LOADING_MIN_ELAPSED_MS: u64 = 500;
/// Cooldown between repeated `detect_frame_transient_loading` probes inside a single settle pass.
#[cfg_attr(not(windows), allow(dead_code))]
const TRANSIENT_LOADING_COOLDOWN_MS: u64 = 700;

#[inline]
fn is_big_frame_for_micro_motion((fw, fh): (u32, u32)) -> bool {
    // Tiny fixture frames (e.g. 64x64 / 128x128) can repaint almost entirely within <= 4 tiles.
    u64::from(fw) * u64::from(fh) >= 320 * 320
}

#[inline]
fn is_micro_motion_frame(dims: (u32, u32), changed: usize, prev_changed: usize) -> bool {
    is_big_frame_for_micro_motion(dims)
        && (1..=MICRO_MOTION_TILES).contains(&changed)
        && (1..=MICRO_MOTION_TILES).contains(&prev_changed)
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
fn should_probe_transient_loading(elapsed_ms: u64, last_probe_ms: Option<u64>) -> bool {
    match last_probe_ms {
        None => elapsed_ms >= TRANSIENT_LOADING_MIN_ELAPSED_MS,
        Some(prev) => elapsed_ms.saturating_sub(prev) >= TRANSIENT_LOADING_COOLDOWN_MS,
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
fn eval_transient_loading_with_cooldown(
    elapsed_ms: u64,
    last_probe_ms: &mut Option<u64>,
    last_state: &mut bool,
    probe: impl FnOnce() -> bool,
) -> bool {
    if should_probe_transient_loading(elapsed_ms, *last_probe_ms) {
        *last_probe_ms = Some(elapsed_ms);
        *last_state = probe();
    }
    *last_state
}

/// Capture once; animations and loading indicators are for the model to interpret, not a wait gate.
pub(super) fn sample_image(
    grab: impl FnOnce() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)> {
    let started = Instant::now();
    let relevant_overlay = || desktop_surface.and_then(|s| overlay_on_surface(s, overlay_bounds(true)));
    let overlay = relevant_overlay();
    let frame = grab()?;
    let overlay = overlay.filter(|bounds| Some(*bounds) == relevant_overlay());
    let report = json!({"status":"not_checked","samples":1,"elapsedMs":started.elapsed().as_millis()});
    Ok((frame.image, report, overlay))
}

/// Builds source-pixel exclusion list for settle sampling from both `taskbar_status` overlay
/// and `nova_regions` self-UI / taskbar chip / clock rectangles, padded by 2px against DWM edge bleed.
pub(super) fn build_settle_excludes(
    desktop_surface: Option<&Surface>,
    dims: (u32, u32),
    ov1: Option<crate::taskbar_status::Rect>,
    ov2: Option<crate::taskbar_status::Rect>,
    self_masks: &[crate::taskbar_status::Rect],
) -> Vec<crate::visual_guard::PixelRect> {
    let Some(s) = desktop_surface else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(self_masks.len() + 2);
    let mut push_padded = |r: crate::visual_guard::PixelRect| {
        let padded = crate::visual_guard::PixelRect {
            left: r.left.saturating_sub(2).min(dims.0),
            top: r.top.saturating_sub(2).min(dims.1),
            right: r.right.saturating_add(2).min(dims.0),
            bottom: r.bottom.saturating_add(2).min(dims.1),
        };
        if padded.left < padded.right && padded.top < padded.bottom {
            out.push(padded);
        }
    };
    if let Some(u) = union_pixel_rect(
        overlay_region(s, dims, ov1),
        overlay_region(s, dims, ov2),
    ) {
        push_padded(u);
    }
    for &mask in self_masks {
        if let Some(pr) = overlay_region(s, dims, Some(mask)) {
            push_padded(pr);
        }
    }
    out
}

/// Progressive post-action settle sampling (`60 -> 80 -> 100ms`) with anti-premature-exit protection
/// (#49 P0-1), full `nova_regions` self-UI / taskbar mask exclusion, and DXGI dirty-rect short-circuit:
/// - Never treats Sample 1 unchanged vs `pre_action_raw` + Sample 2 `DXGI NoUpdate (Arc::ptr_eq)` as
///   already settled on the first round — confirms with Sample 3 (shortened to `45ms` when
///   `ReactiveUiBus` observed zero target-HWND events so static screens exit in ~150–205ms total).
#[cfg(test)]
pub(super) fn sample_settled_progressive_checked<F>(
    grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    intervals: &[Duration],
    max_samples: usize,
    sleep_fn: F,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    F: FnMut(Duration) -> Result<()>,
{
    sample_settled_progressive_bounded(
        grab,
        desktop_surface,
        self_masks,
        pre_action_raw,
        intervals,
        max_samples,
        None,
        sleep_fn,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_settled_progressive_bounded<F>(
    grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    intervals: &[Duration],
    max_samples: usize,
    hard_cap: Option<Duration>,
    sleep_fn: F,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    F: FnMut(Duration) -> Result<()>,
{
    sample_settled_progressive_with_causal(
        grab,
        desktop_surface,
        self_masks,
        pre_action_raw,
        intervals,
        max_samples,
        hard_cap,
        || true,
        sleep_fn,
    )
}

#[allow(clippy::too_many_arguments)]
fn sample_settled_progressive_with_causal<R, F>(
    mut grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    intervals: &[Duration],
    max_samples: usize,
    hard_cap: Option<Duration>,
    mut has_causal_reaction: R,
    mut sleep_fn: F,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    R: FnMut() -> bool,
    F: FnMut(Duration) -> Result<()>,
{
    let started = Instant::now();
    let max_samples = max_samples.max(2);
    let mut virtual_sleep = Duration::ZERO;
    let elapsed_now = |vs: Duration| started.elapsed().max(vs);
    let relevant_overlay = || desktop_surface.and_then(|s| overlay_on_surface(s, overlay_bounds(true)));
    let mut grab_one = || {
        let overlay = relevant_overlay();
        let frame = grab()?;
        let overlay = overlay.filter(|bounds| Some(*bounds) == relevant_overlay());
        Ok::<_, String>((frame, overlay))
    };

    let t_grab0 = Instant::now();
    let (mut prev, mut prev_overlay) = grab_one()?;
    let mut last_grab_cost = t_grab0.elapsed();
    // Measure `hard_cap` settle budget from right AFTER Sample 1 finishes so a one-time cold DXGI
    // initialization inside Sample 1 never aborts the loop before Sample 2 (`samples: 1, timed_out`).
    let settle_started = Instant::now();
    let settle_elapsed = |vs: Duration| settle_started.elapsed().max(vs);
    let has_pre_baseline = pre_action_raw.is_some();
    let sample1_unchanged_vs_pre = pre_action_raw.is_some_and(|baseline| {
        if Arc::ptr_eq(&prev.image, baseline) {
            true
        } else {
            let excludes = build_settle_excludes(
                desktop_surface,
                prev.image.dimensions(),
                prev_overlay,
                None,
                self_masks,
            );
            crate::visual_guard::changed_tiles_excluding(baseline, &prev.image, &excludes)
                .map(|tiles| tiles.into_iter().filter(|&c| c).count() == 0)
                .unwrap_or(false)
        }
    });

    let mut last_changed = 0usize;
    let mut prev_changed = 0usize;
    let mut prev_suspect_premature = false;
    let mut taken_samples = 1usize;
    for sample in 2..=max_samples {
        let base_interval = intervals
            .get(sample - 2)
            .copied()
            .or_else(|| intervals.last().copied())
            .unwrap_or(Duration::from_millis(80));
        // J5.2: When Sample 1 already differs from pre-action baseline, confirm stability in 55ms.
        // Relax #49 P0-1: when Sample 2 was DXGI NoUpdate AND `ReactiveUiBus` saw zero target-HWND
        // events, shorten the extra Sample 3 confirm beat to 45ms so static screens exit fast while
        // still catching silent async DirectUI redraws.
        let mut interval = if sample == 2 && has_pre_baseline && !sample1_unchanged_vs_pre {
            base_interval.min(Duration::from_millis(55))
        } else if sample == 3 && prev_suspect_premature && !has_causal_reaction() {
            base_interval.min(Duration::from_millis(QUIET_CONFIRM_SAMPLE3_MS))
        } else {
            base_interval
        };
        let actively_changing = sample >= 3 && last_changed > SETTLE_NOISE_TILES;
        if let Some(cap) = hard_cap {
            let cur = settle_elapsed(virtual_sleep);
            if cur >= cap {
                break;
            }
            let rem = cap.saturating_sub(cur);
            if sample >= 3
                && !actively_changing
                && last_grab_cost > Duration::from_millis(5)
                && cur.saturating_add(interval).saturating_add(last_grab_cost) > cap
            {
                break;
            }
            interval = interval.min(rem);
            if interval.is_zero() {
                break;
            }
        }
        sleep_fn(interval)?;
        virtual_sleep += interval;
        if let Some(cap) = hard_cap {
            if sample >= 3 && !actively_changing && settle_elapsed(virtual_sleep) >= cap {
                break;
            }
        }
        let step_t0 = Instant::now();
        let (curr, curr_overlay) = grab_one()?;
        last_grab_cost = step_t0.elapsed();
        taken_samples = sample;
        let no_update_reuse = !curr.fresh || Arc::ptr_eq(&prev.image, &curr.image);
        let changed = count_non_self_changed_tiles(
            &prev,
            prev_overlay,
            &curr,
            curr_overlay,
            desktop_surface,
            self_masks,
        );
        last_changed = changed;
        prev = curr;
        prev_overlay = curr_overlay;

        // #49 P0-1 guard: if Sample 1 barely differed from pre-action baseline AND Sample 2 returned
        // DXGI NoUpdate (`Arc::ptr_eq`), do NOT early-exit on Sample 2 — confirm with at least Sample 3!
        let suspect_premature = sample == 2
            && max_samples >= 3
            && changed <= SETTLE_NOISE_TILES
            && sample1_unchanged_vs_pre
            && no_update_reuse;
        prev_suspect_premature = suspect_premature;
        // A blinking caret / dot / tooltip edge is `2–4` tiles. When two consecutive samples show only that, and
        // the frame is a real screen-sized capture where such motion is genuinely tiny, the extra `~1s` tail buys
        // nothing. Tiny fixture frames are excluded: there one changed tile can be a whole repaint.
        let micro_motion = is_micro_motion_frame(prev.image.dimensions(), changed, prev_changed)
            && sample >= 2
            && !suspect_premature;
        if changed <= SETTLE_NOISE_TILES && !suspect_premature {
            let report = json!({
                "status": "settled",
                "samples": sample,
                "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
                "changedTiles": changed,
            });
            return Ok((prev.image, report, prev_overlay));
        }
        if micro_motion {
            let report = json!({
                "status": "settled",
                "samples": sample,
                "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
                "changedTiles": changed,
                "microMotion": true,
            });
            return Ok((prev.image, report, prev_overlay));
        }
        prev_changed = changed;
    }
    let status = if hard_cap.is_some() && last_changed <= SETTLE_NOISE_TILES && taken_samples >= 2 {
        "settled"
    } else {
        "timed_out"
    };
    let report = json!({
        "status": status,
        "samples": taken_samples,
        "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
        "changedTiles": last_changed,
    });
    Ok((prev.image, report, prev_overlay))
}

#[cfg(test)]
pub(super) fn sample_settled_with(
    mut grab: impl FnMut() -> Result<xcap::image::RgbaImage>,
    desktop_surface: Option<&Surface>,
    interval: Duration,
    max_samples: usize,
    mut sleep_fn: impl FnMut(Duration),
) -> Result<(xcap::image::RgbaImage, Value, Option<crate::taskbar_status::Rect>)> {
    let (img, report, overlay) = sample_settled_progressive_checked(
        || {
            Ok(CapturedFrame {
                image: Arc::new(grab()?),
                fresh: true,
                dirty_rects: None,
            })
        },
        desktop_surface,
        &[],
        None,
        &[interval],
        max_samples,
        |d| {
            sleep_fn(d);
            Ok(())
        },
    )?;
    Ok((Arc::try_unwrap(img).unwrap_or_else(|arc| (*arc).clone()), report, overlay))
}

pub(super) const DEFAULT_SETTLE_BUDGET_MS: u64 = 420;
pub(super) const FAST_ACTIVATE_VISIBLE_CAP_MS: u64 = 360;
pub(super) const ACTIVATE_RESTORE_CAP_MS: u64 = 720;
pub(super) const TRAILING_WAIT_MIN_REACTION_MS: u64 = 60;
pub(super) const TRAILING_WAIT_REACTION_CAP_MS: u64 = 220;
pub(super) const TRAILING_WAIT_MIN_CAP_MS: u64 = 220;
pub(super) const TRAILING_WAIT_ACTIVE_MIN_CAP_MS: u64 = 650;
pub(super) const TRAILING_WAIT_SETTLE_CAP_MS: u64 = 750;
pub(super) const TRAILING_WAIT_ACTIVE_TRANSITION_CAP_MS: u64 = 1450;
pub(super) const TRAILING_WAIT_LONG_INPUT_CAP_MS: u64 = 1600;
pub(super) const TRAILING_WAIT_LONG_THRESHOLD_MS: u64 = 1500;
pub(super) const TRAILING_WAIT_DEAD_CLICK_CAP_MS: u64 = 750;
pub(super) const TRAILING_WAIT_MAX_EXPLICIT_CAP_MS: u64 = 10_000;
pub(super) const TRAILING_WAIT_LONG_POLL_MS: u64 = 250;
pub(super) const TRAILING_WAIT_LOADING_MIN_WAIT_MS: u64 = 800;
pub(super) const TRAILING_WAIT_LOADING_RETRY_BEAT_MS: u64 = 400;
pub(super) const TRAILING_WAIT_LOADING_RETRY_GRACE_MS: u64 = 350;
pub(super) const TRAILING_WAIT_LOADING_RETRY_MAX_TOTAL_MS: u64 = 1900;
pub(super) const TRAILING_WAIT_LOADING_SPINNER_MAX_TILES: usize = 24;
pub(super) const TRAILING_WAIT_QUIET_SAMPLE_MS: u64 = 33;
pub(super) const MAX_CAUSAL_SAMPLES: usize = 6;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CausalSettlePolicy {
    pub(super) post_input_debounce: bool,
}

/// Counts changed 32×32 tiles strictly within DXGI hardware `dirty_rects` (outside `excludes`)
/// without scanning the untouched 20.7 MB full-screen RGBA buffer, while using `memcmp` row-slice
/// checks so `WDA_EXCLUDEFROMCAPTURE` (`agent-glow`) phantom dirty rects still settle at `0` in <0.1ms.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn count_changed_tiles_in_dirty_rects(
    prev: &xcap::image::RgbaImage,
    curr: &xcap::image::RgbaImage,
    dirty_rects: &[(i32, i32, i32, i32)],
    excludes: &[crate::visual_guard::PixelRect],
) -> usize {
    let (w, h) = curr.dimensions();
    if prev.dimensions() != (w, h) || w == 0 || h == 0 || dirty_rects.is_empty() {
        return 0;
    }
    let cols = w.div_ceil(32) as usize;
    let rows = h.div_ceil(32) as usize;
    let max_w = w.min(i32::MAX as u32) as i32;
    let max_h = h.min(i32::MAX as u32) as i32;
    let mut visited_tile = vec![false; cols * rows];
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for &(l, t, r, b) in dirty_rects {
        let x0 = l.clamp(0, max_w) as u32;
        let y0 = t.clamp(0, max_h) as u32;
        let x1 = r.clamp(0, max_w) as u32;
        let y1 = b.clamp(0, max_h) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        if excludes
            .iter()
            .any(|ex| x0 >= ex.left && x1 <= ex.right && y0 >= ex.top && y1 <= ex.bottom)
        {
            continue;
        }
        let tc0 = (x0 / 32) as usize;
        let tc1 = (x1.saturating_sub(1) / 32) as usize;
        let tr0 = (y0 / 32) as usize;
        let tr1 = (y1.saturating_sub(1) / 32) as usize;
        for tr in tr0..=tr1.min(rows.saturating_sub(1)) {
            for tc in tc0..=tc1.min(cols.saturating_sub(1)) {
                let idx = tr * cols + tc;
                if !visited_tile[idx] {
                    visited_tile[idx] = true;
                    candidates.push((tc, tr));
                }
            }
        }
    }
    if candidates.is_empty() {
        return 0;
    }
    let ra = prev.as_raw();
    let rb = curr.as_raw();
    let w_usize = w as usize;
    let mut changed = 0usize;
    for (tc, tr) in candidates {
        let px0 = tc * 32;
        let px1 = (px0 + 32).min(w_usize);
        let py0 = tr * 32;
        let py1 = (py0 + 32).min(h as usize);
        let tx0 = px0 as u32;
        let tx1 = px1 as u32;
        let ty0 = py0 as u32;
        let ty1 = py1 as u32;
        if excludes
            .iter()
            .any(|ex| tx0 >= ex.left && tx1 <= ex.right && ty0 >= ex.top && ty1 <= ex.bottom)
        {
            continue;
        }
        let tile_overlaps_ex = excludes
            .iter()
            .any(|ex| tx0 < ex.right && tx1 > ex.left && ty0 < ex.bottom && ty1 > ex.top);
        let mut tile_changed = false;
        for y in py0..py1 {
            let b0 = (y * w_usize + px0) * 4;
            let b1 = (y * w_usize + px1) * 4;
            if ra[b0..b1] == rb[b0..b1] {
                continue;
            }
            let mut x = px0;
            let mut off = b0;
            while x < px1 {
                let diff = ra[off].abs_diff(rb[off]) > 16
                    || ra[off + 1].abs_diff(rb[off + 1]) > 16
                    || ra[off + 2].abs_diff(rb[off + 2]) > 16;
                if diff
                    && (!tile_overlaps_ex
                        || !excludes.iter().any(|ex| {
                            (x as u32) >= ex.left
                                && (x as u32) < ex.right
                                && (y as u32) >= ex.top
                                && (y as u32) < ex.bottom
                        }))
                {
                    tile_changed = true;
                    break;
                }
                x += 1;
                off += 4;
            }
            if tile_changed {
                break;
            }
        }
        if tile_changed {
            changed += 1;
        }
    }
    changed
}

/// Computes non-self changed 32×32 tile count between `prev` and `curr`, honoring self-UI masks
/// and hardware DXGI `dirty_rects` zero-full-frame-scan evaluation.
pub(super) fn count_non_self_changed_tiles(
    prev: &CapturedFrame,
    prev_overlay: Option<crate::taskbar_status::Rect>,
    curr: &CapturedFrame,
    curr_overlay: Option<crate::taskbar_status::Rect>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
) -> usize {
    if Arc::ptr_eq(&prev.image, &curr.image) {
        return 0;
    }
    let excludes = build_settle_excludes(
        desktop_surface,
        curr.image.dimensions(),
        prev_overlay,
        curr_overlay,
        self_masks,
    );
    if let Some(rects) = curr.dirty_rects.as_deref() {
        #[cfg(windows)]
        {
            let (w, h) = curr.image.dimensions();
            if dxgi::dirty_rects_tile_estimate_excluding(rects, w, h, &excludes) == 0 {
                return 0;
            }
        }
        return count_changed_tiles_in_dirty_rects(&prev.image, &curr.image, rects, &excludes);
    }
    crate::visual_guard::changed_tiles_excluding(&prev.image, &curr.image, &excludes)
        .map(|tiles| tiles.into_iter().filter(|&c| c).count())
        .unwrap_or(usize::MAX)
}

/// Event-driven causal settle folding a trailing explicit `Action::Wait { ms }` into observation:
/// - Enforces a STRICT hard wall-clock deadline (`hard_cap = ms.clamp(220, 750)` measured from `t0`,
///   including capture & diff cost!) and STRICT `MAX_CAUSAL_SAMPLES = 4` (`samples <= 4`).
/// - Only checks WinEvents on `target_hwnd` (never background/unrelated PIDs).
/// - Exits immediately after `1` quiet interval (`changed_tiles <= SETTLE_NOISE_TILES` and no target-HWND
///   WinEvent burst) once initial UI reaction occurred (or reaction ceiling elapsed).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_settled_causal_checked<R, B, S>(
    grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    trailing_wait_ms: u64,
    already_elapsed: Duration,
    has_win_event_reacted: R,
    has_win_event_burst_since_last: B,
    sleep_fn: S,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    R: FnMut() -> bool,
    B: FnMut() -> bool,
    S: FnMut(Duration) -> Result<()>,
{
    sample_settled_causal_with_policy(
        grab,
        desktop_surface,
        self_masks,
        pre_action_raw,
        trailing_wait_ms,
        already_elapsed,
        CausalSettlePolicy::default(),
        has_win_event_reacted,
        has_win_event_burst_since_last,
        |_| false,
        sleep_fn,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_settled_causal_with_policy<R, B, L, S>(
    mut grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    trailing_wait_ms: u64,
    already_elapsed: Duration,
    policy: CausalSettlePolicy,
    mut has_win_event_reacted: R,
    mut has_win_event_burst_since_last: B,
    mut is_transient_loading: L,
    mut sleep_fn: S,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)>
where
    R: FnMut() -> bool,
    B: FnMut() -> bool,
    L: FnMut(&xcap::image::RgbaImage) -> bool,
    S: FnMut(Duration) -> Result<()>,
{
    let t0 = Instant::now();
    let base_cap = Duration::from_millis(causal_settle_hard_cap_ms(
        trailing_wait_ms,
        policy.post_input_debounce,
    ));
    let active_cap = Duration::from_millis(causal_settle_active_transition_cap_ms(
        trailing_wait_ms,
        policy.post_input_debounce,
    ));
    let min_reaction = Duration::from_millis(post_input_debounce_floor_ms(
        trailing_wait_ms,
        policy.post_input_debounce,
    ))
    .min(base_cap);
    let reaction_ceiling = if policy.post_input_debounce {
        Duration::from_millis(trailing_wait_ms.min(600))
            .max(min_reaction)
            .min(base_cap)
    } else {
        Duration::from_millis(trailing_wait_ms.min(TRAILING_WAIT_REACTION_CAP_MS)).min(base_cap)
    };
    let loading_retry_eligible = policy.post_input_debounce
        || trailing_wait_ms >= TRAILING_WAIT_LOADING_MIN_WAIT_MS;
    let loading_retry_ceiling = Duration::from_millis(
        trailing_wait_ms
            .saturating_add(TRAILING_WAIT_LOADING_RETRY_GRACE_MS)
            .min(TRAILING_WAIT_LOADING_RETRY_MAX_TOTAL_MS),
    )
    .max(base_cap);
    let mut virtual_sleep = Duration::ZERO;
    let elapsed_now = |vs: Duration| already_elapsed.saturating_add(t0.elapsed().max(vs));

    let cur0 = elapsed_now(virtual_sleep);
    if cur0 < min_reaction {
        let floor_sleep = min_reaction.saturating_sub(cur0);
        sleep_fn(floor_sleep)?;
        virtual_sleep += floor_sleep;
    }

    let relevant_overlay =
        || desktop_surface.and_then(|s| overlay_on_surface(s, overlay_bounds(true)));
    let mut grab_one = || {
        let overlay = relevant_overlay();
        let frame = grab()?;
        let overlay = overlay.filter(|bounds| Some(*bounds) == relevant_overlay());
        Ok::<_, String>((frame, overlay))
    };

    let step0 = Instant::now();
    let (mut prev, mut prev_overlay) = grab_one()?;
    // Prime incremental WinEvent sequence baseline at Sample 1.
    let _ = has_win_event_burst_since_last();

    let changed_vs_pre = pre_action_raw.is_some_and(|baseline| {
        if Arc::ptr_eq(&prev.image, baseline) {
            false
        } else {
            let excludes = build_settle_excludes(
                desktop_surface,
                prev.image.dimensions(),
                prev_overlay,
                None,
                self_masks,
            );
            crate::visual_guard::changed_tiles_excluding(baseline, &prev.image, &excludes)
                .map(|tiles| tiles.into_iter().any(|c| c))
                .unwrap_or(false)
        }
    });
    let mut last_step_cost = step0.elapsed();

    if trailing_wait_ms > TRAILING_WAIT_LONG_THRESHOLD_MS {
        let explicit_cap = Duration::from_millis(
            trailing_wait_ms.min(TRAILING_WAIT_MAX_EXPLICIT_CAP_MS),
        );
        let dead_click_cap = Duration::from_millis(
            TRAILING_WAIT_DEAD_CLICK_CAP_MS.min(explicit_cap.as_millis() as u64),
        )
        .max(min_reaction);
        let max_long_samples = ((explicit_cap.as_millis() as usize) / 180 + 8).clamp(8, 64);
        let mut saw_change = changed_vs_pre;
        let mut cur_loading = is_transient_loading(&prev.image);
        let mut saw_loading = cur_loading;
        let mut loading_retried = cur_loading;
        let mut quiet_streak = 0usize;
        let mut samples = 1usize;
        let mut last_changed = 0usize;

        while samples < max_long_samples {
            let eff_cap = if saw_change || saw_loading {
                explicit_cap
            } else {
                dead_click_cap
            };
            let cur_elapsed = elapsed_now(virtual_sleep);
            if cur_elapsed >= eff_cap {
                break;
            }
            let rem_total = eff_cap.saturating_sub(cur_elapsed);
            if rem_total.is_zero() {
                break;
            }
            let grab_ms = last_step_cost.as_millis() as u64;
            let pace_ms = TRAILING_WAIT_LONG_POLL_MS
                .saturating_sub(grab_ms)
                .clamp(80, 280);
            let interval = Duration::from_millis(pace_ms).min(rem_total);
            if interval.is_zero() {
                break;
            }
            let actively_changing = samples >= 2 && last_changed > SETTLE_NOISE_TILES;
            if samples >= 2
                && !actively_changing
                && last_step_cost > Duration::from_millis(5)
                && cur_elapsed
                    .saturating_add(interval)
                    .saturating_add(last_step_cost)
                    > eff_cap
            {
                break;
            }
            sleep_fn(interval)?;
            virtual_sleep += interval;
            if samples >= 2 && !actively_changing && elapsed_now(virtual_sleep) >= eff_cap {
                break;
            }

            let step_t0 = Instant::now();
            let (curr, curr_overlay) = grab_one()?;
            samples += 1;
            let changed = count_non_self_changed_tiles(
                &prev,
                prev_overlay,
                &curr,
                curr_overlay,
                desktop_surface,
                self_masks,
            );
            last_step_cost = step_t0.elapsed();
            let event_burst = has_win_event_burst_since_last();
            let _ = has_win_event_reacted();
            last_changed = changed;
            prev = curr;
            prev_overlay = curr_overlay;

            // Intentionally omit `microMotion` early-exit in explicit long waits (> 1500ms):
            // centered loading spinners frequently occupy <= 4 32x32 tiles and must keep waiting
            // until the page settles (`changed <= SETTLE_NOISE_TILES`) or the budget expires.
            if changed > SETTLE_NOISE_TILES {
                saw_change = true;
                quiet_streak = 0;
            } else {
                let was_loading = cur_loading;
                cur_loading = is_transient_loading(&prev.image);
                if cur_loading {
                    saw_loading = true;
                    loading_retried = true;
                    quiet_streak = 0;
                } else {
                    if was_loading || saw_loading {
                        saw_change = true;
                    }
                    if !event_burst {
                        quiet_streak += 1;
                    } else {
                        quiet_streak = 0;
                    }
                }
            }

            if saw_change && !cur_loading && quiet_streak >= 2 {
                let mut report = json!({
                    "status": "settled",
                    "samples": samples,
                    "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
                    "changedTiles": last_changed,
                    "foldedWaitMs": trailing_wait_ms,
                });
                if loading_retried {
                    report["loadingRetried"] = json!(true);
                }
                return Ok((prev.image, report, prev_overlay));
            }
        }

        let status = if (!saw_change && !saw_loading)
            || (last_changed <= SETTLE_NOISE_TILES && !cur_loading && quiet_streak >= 1)
        {
            "settled"
        } else {
            "timed_out"
        };
        let mut report = json!({
            "status": status,
            "samples": samples,
            "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
            "changedTiles": last_changed,
            "foldedWaitMs": trailing_wait_ms,
        });
        if loading_retried {
            report["loadingRetried"] = json!(true);
        }
        return Ok((prev.image, report, prev_overlay));
    }

    let mut ui_reacted = changed_vs_pre || has_win_event_reacted();
    let mut quiet_streak = 0usize;
    let mut active_change_streak = 0usize;
    let mut samples = 1usize;
    let mut last_changed = 0usize;
    let mut prev_changed = 0usize;
    let mut settled_micro_motion = false;
    let mut loading_retried = false;

    while samples < MAX_CAUSAL_SAMPLES {
        let in_active_transition = samples >= 2 && last_changed > 0 && !settled_micro_motion;
        let actively_changing =
            samples >= 2 && last_changed > SETTLE_NOISE_TILES && !settled_micro_motion;
        let eff_cap = if actively_changing {
            active_cap.max(Duration::from_millis(TRAILING_WAIT_ACTIVE_MIN_CAP_MS))
        } else if in_active_transition {
            active_cap
        } else {
            base_cap
        };
        let cur_elapsed = elapsed_now(virtual_sleep);
        if cur_elapsed >= eff_cap {
            break;
        }
        let rem_total = eff_cap.saturating_sub(cur_elapsed);
        if rem_total.is_zero() {
            break;
        }
        let interval = if in_active_transition && active_change_streak >= 2 {
            let rem_samples = MAX_CAUSAL_SAMPLES.saturating_sub(samples).max(1) as u64;
            let target_step_ms = (rem_total.as_millis() as u64 / rem_samples).clamp(60, 280);
            let grab_ms = last_step_cost.as_millis() as u64;
            let pace_ms = target_step_ms
                .saturating_sub(grab_ms)
                .max(TRAILING_WAIT_QUIET_SAMPLE_MS);
            Duration::from_millis(pace_ms).min(rem_total)
        } else if ui_reacted || cur_elapsed >= reaction_ceiling {
            Duration::from_millis(TRAILING_WAIT_QUIET_SAMPLE_MS).min(rem_total)
        } else {
            let rem_react = reaction_ceiling.saturating_sub(cur_elapsed);
            Duration::from_millis(55)
                .min(rem_react.max(Duration::from_millis(TRAILING_WAIT_QUIET_SAMPLE_MS)))
                .min(rem_total)
        };
        if interval.is_zero() {
            break;
        }
        if samples >= 2
            && !actively_changing
            && last_step_cost > Duration::from_millis(5)
            && cur_elapsed
                .saturating_add(interval)
                .saturating_add(last_step_cost)
                > eff_cap
        {
            break;
        }
        sleep_fn(interval)?;
        virtual_sleep += interval;
        if samples >= 2 && !actively_changing && elapsed_now(virtual_sleep) >= eff_cap {
            break;
        }

        let step_t0 = Instant::now();
        let (curr, curr_overlay) = grab_one()?;
        samples += 1;
        let changed = count_non_self_changed_tiles(
            &prev,
            prev_overlay,
            &curr,
            curr_overlay,
            desktop_surface,
            self_masks,
        );
        last_step_cost = step_t0.elapsed();
        let event_burst = has_win_event_burst_since_last();
        if changed > 0 || event_burst || has_win_event_reacted() {
            ui_reacted = true;
        }
        last_changed = changed;
        prev = curr;
        prev_overlay = curr_overlay;

        let micro_motion = is_micro_motion_frame(prev.image.dimensions(), changed, prev_changed);
        if (changed <= SETTLE_NOISE_TILES || micro_motion) && !event_burst {
            quiet_streak += 1;
            active_change_streak = 0;
            settled_micro_motion = micro_motion && changed > SETTLE_NOISE_TILES;
        } else {
            quiet_streak = 0;
            settled_micro_motion = false;
            if changed > 0 {
                active_change_streak += 1;
            }
        }
        prev_changed = changed;

        let cur_after = elapsed_now(virtual_sleep);
        if cur_after >= min_reaction
            && (ui_reacted || cur_after >= reaction_ceiling)
            && quiet_streak >= 1
        {
            if loading_retry_eligible
                && !loading_retried
                && cur_after < loading_retry_ceiling
                && loading_retry_ceiling.saturating_sub(cur_after) >= Duration::from_millis(120)
                && is_transient_loading(&prev.image)
            {
                loading_retried = true;
                let rem_after_check =
                    loading_retry_ceiling.saturating_sub(elapsed_now(virtual_sleep));
                if rem_after_check >= Duration::from_millis(120) {
                    let beat = Duration::from_millis(TRAILING_WAIT_LOADING_RETRY_BEAT_MS)
                        .min(
                            rem_after_check
                                .saturating_sub(last_step_cost.min(Duration::from_millis(60))),
                        )
                        .max(Duration::from_millis(120))
                        .min(rem_after_check);
                    sleep_fn(beat)?;
                    virtual_sleep += beat;
                    let (post_load, post_ov) = grab_one()?;
                    samples += 1;
                    last_changed = count_non_self_changed_tiles(
                        &prev,
                        prev_overlay,
                        &post_load,
                        post_ov,
                        desktop_surface,
                        self_masks,
                    );
                    if last_changed <= SETTLE_NOISE_TILES {
                        settled_micro_motion = false;
                    }
                    prev = post_load;
                    prev_overlay = post_ov;
                }
            }
            let mut report = json!({
                "status": "settled",
                "samples": samples,
                "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
                "changedTiles": last_changed,
                "foldedWaitMs": trailing_wait_ms,
            });
            if loading_retried {
                report["loadingRetried"] = json!(true);
            }
            if settled_micro_motion {
                report["microMotion"] = json!(true);
            }
            return Ok((prev.image, report, prev_overlay));
        }
    }

    if loading_retry_eligible
        && !loading_retried
        && last_changed <= TRAILING_WAIT_LOADING_SPINNER_MAX_TILES
    {
        let cur_end = elapsed_now(virtual_sleep);
        let rem_budget = loading_retry_ceiling.saturating_sub(cur_end);
        if cur_end < loading_retry_ceiling
            && rem_budget >= Duration::from_millis(120)
            && is_transient_loading(&prev.image)
        {
            loading_retried = true;
            let rem_after_check =
                loading_retry_ceiling.saturating_sub(elapsed_now(virtual_sleep));
            if rem_after_check >= Duration::from_millis(120) {
                let beat = Duration::from_millis(TRAILING_WAIT_LOADING_RETRY_BEAT_MS)
                    .min(rem_after_check);
                sleep_fn(beat)?;
                virtual_sleep += beat;
                let (post_load, post_ov) = grab_one()?;
                samples += 1;
                last_changed = count_non_self_changed_tiles(
                    &prev,
                    prev_overlay,
                    &post_load,
                    post_ov,
                    desktop_surface,
                    self_masks,
                );
                if last_changed <= SETTLE_NOISE_TILES {
                    settled_micro_motion = false;
                }
                prev = post_load;
                prev_overlay = post_ov;
            }
        }
    }

    let status = if last_changed <= SETTLE_NOISE_TILES || settled_micro_motion {
        "settled"
    } else {
        "timed_out"
    };
    let mut report = json!({
        "status": status,
        "samples": samples,
        "elapsedMs": elapsed_now(virtual_sleep).as_millis(),
        "changedTiles": last_changed,
        "foldedWaitMs": trailing_wait_ms,
    });
    if loading_retried {
        report["loadingRetried"] = json!(true);
    }
    if settled_micro_motion {
        report["microMotion"] = json!(true);
    }
    Ok((prev.image, report, prev_overlay))
}

#[cfg(windows)]
pub(super) fn detect_crop_transient_loading_ocr(
    cropped: xcap::image::RgbaImage,
    timeout: Duration,
) -> bool {
    let (cw, ch) = cropped.dimensions();
    if cw < 24 || ch < 16 {
        return false;
    }
    let small = if cw.max(ch) > 960 {
        let s = 960.0 / cw.max(ch) as f64;
        downscale_rgba_owned_fast(
            cropped,
            ((cw as f64) * s).round().max(24.0) as u32,
            ((ch as f64) * s).round().max(24.0) as u32,
        )
    } else {
        cropped
    };
    let started = Instant::now();
    let boost_candidate = ocr::enhance_low_contrast_text_for_ocr(&small);
    if ocr::recognize_controls_owned(small, 20, timeout)
        .iter()
        .any(|it| is_transient_loading_text(&it.text))
    {
        return true;
    }
    let rem = timeout.saturating_sub(started.elapsed());
    if rem >= Duration::from_millis(25) {
        if let Some(boosted) = boost_candidate {
            if ocr::recognize_controls_owned(boosted, 20, rem)
                .iter()
                .any(|it| is_transient_loading_text(&it.text))
            {
                return true;
            }
        }
    }
    false
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_browser_stop_loading_name(name: &str) -> bool {
    let t = name.trim();
    matches!(t, "停止" | "停止加载" | "停止加载此页" | "停止载入" | "停止載入")
        || t.eq_ignore_ascii_case("stop")
        || t.eq_ignore_ascii_case("stop loading")
        || t.eq_ignore_ascii_case("stop loading this page")
}

#[cfg(windows)]
pub(super) fn is_browser_stop_loading_item(it: &uia::Item, win_top: i32, dpi_scale: f64) -> bool {
    const UIA_BUTTON_ID: i32 = 50000;
    const UIA_SPLIT_BUTTON_ID: i32 = 50031;
    if it.disabled || !is_browser_stop_loading_name(&it.name) {
        return false;
    }
    let is_button = it.kind.0 == UIA_BUTTON_ID
        || it.kind.0 == UIA_SPLIT_BUTTON_ID
        || it.role == "按钮"
        || it.role.eq_ignore_ascii_case("button");
    if !is_button {
        return false;
    }
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.75, 4.0)
    } else {
        1.0
    };
    let max_toolbar_y = (win_top as i64) + (125.0 * scale).round() as i64;
    (it.rect.1 as i64) <= max_toolbar_y
}

#[cfg(windows)]
pub(super) fn detect_frame_transient_loading(
    frame_img: &xcap::image::RgbaImage,
    desktop_surface: Option<&Surface>,
    hint_hwnd: Option<u32>,
) -> bool {
    const UIA_PROGRESS_BAR_ID: i32 = 50012;
    let fg_hwnd = foreground().ok().flatten().map(|(h, _)| h).or(hint_hwnd);
    let Some(raw_th) = fg_hwnd else { return false };
    let target_h = privilege::is_popup_or_menu_window(raw_th)
        .and_then(|p| p.parent_hwnd)
        .unwrap_or(raw_th);

    let target_info = privilege::window_info_fast(target_h);
    let is_target_browser = target_info
        .as_ref()
        .is_some_and(|i| privilege::is_browser_exe_stem(&i.exe_stem));
    let target_top = target_info.as_ref().map(|i| i.rect.1).unwrap_or(0);
    let target_dpi_scale = if is_target_browser {
        window_dpi_scale(target_h)
    } else {
        1.0
    };
    // Ensure live navigation button transitions ("停止" <-> "重新加载") never read a stale cached UIA tree;
    // keep the freshly walked tree warm when `!is_loading` (when `loadingRetried` fires, `sample_frame` invalidates).
    uia::invalidate_cache();
    if let Ok(rep) = uia::start_fast(target_h, DEFAULT_FAST_UIA_MAX_ITEMS, None).and_then(|p| p.wait()) {
        let is_loading = rep.items.iter().any(|it| {
            it.kind.0 == UIA_PROGRESS_BAR_ID
                || is_transient_loading_text(&it.name)
                || it.value.as_deref().is_some_and(is_transient_loading_text)
                || (is_target_browser && is_browser_stop_loading_item(it, target_top, target_dpi_scale))
        });
        if is_loading {
            return true;
        }
    }

    let Some(info) = privilege::window_info_fast(raw_th) else {
        return false;
    };
    if info.minimized || privilege::is_browser_exe_stem(&info.exe_stem) {
        return false;
    }
    let scope_screen = privilege::is_popup_or_menu_window(raw_th)
        .map(|p| p.rect)
        .or_else(|| {
            let wr = (
                info.rect.0,
                info.rect.1,
                info.rect.2 as i32,
                info.rect.3 as i32,
            );
            uia::discover_popup_hwnds(raw_th, wr)
                .first()
                .map(|p| p.3)
                .or(Some(wr))
        });
    let Some((sx, sy, sw, sh)) = scope_screen else {
        return false;
    };
    if sw < 40 || sh < 24 {
        return false;
    }
    let (fw, fh) = frame_img.dimensions();
    let (cx0, cy0, cw, ch) = if let Some(surf) = desktop_surface {
        if surf.width == 0 || surf.height == 0 {
            return false;
        }
        let scale_x = fw as f64 / surf.width as f64;
        let scale_y = fh as f64 / surf.height as f64;
        let x0 = (((sx as i64 - surf.x as i64).max(0) as f64) * scale_x).floor() as u32;
        let y0 = (((sy as i64 - surf.y as i64).max(0) as f64) * scale_y).floor() as u32;
        let x1 = (((sx as i64 + sw as i64 - surf.x as i64).max(0) as f64) * scale_x).ceil() as u32;
        let y1 = (((sy as i64 + sh as i64 - surf.y as i64).max(0) as f64) * scale_y).ceil() as u32;
        let x0 = x0.min(fw.saturating_sub(1));
        let y0 = y0.min(fh.saturating_sub(1));
        (
            x0,
            y0,
            x1.saturating_sub(x0).min(fw.saturating_sub(x0)),
            y1.saturating_sub(y0).min(fh.saturating_sub(y0)),
        )
    } else {
        (0, 0, fw, fh)
    };
    if cw < 32 || ch < 24 {
        return false;
    }
    let cropped = crop_rgba_fast(frame_img, cx0, cy0, cw, ch);
    detect_crop_transient_loading_ocr(cropped, Duration::from_millis(120))
}

pub(super) fn sample_frame(
    grab: impl FnMut() -> Result<CapturedFrame>,
    desktop_surface: Option<&Surface>,
    self_masks: &[crate::taskbar_status::Rect],
    pre_action_raw: Option<&Arc<xcap::image::RgbaImage>>,
    opts: &CaptureOpts<'_>,
) -> Result<(Arc<xcap::image::RgbaImage>, Value, Option<crate::taskbar_status::Rect>)> {
    if let Some(wait_ms) = opts.trailing_wait_budget_ms {
        #[cfg(windows)]
        let epoch = opts.causal_epoch;
        #[cfg(windows)]
        let mut prev_seq = epoch.map(|e| reactive_bus::hwnd_activity_seq(e.hwnd));
        #[cfg(windows)]
        let settle_started = Instant::now();
        #[cfg(windows)]
        let mut last_loading_probe_ms: Option<u64> = None;
        #[cfg(windows)]
        let mut last_loading_state = false;
        let policy = CausalSettlePolicy {
            post_input_debounce: opts.post_input_debounce,
        };
        let (img, rep, ov) = sample_settled_causal_with_policy(
            grab,
            desktop_surface,
            self_masks,
            pre_action_raw,
            wait_ms,
            Duration::from_millis(opts.trailing_wait_elapsed_ms),
            policy,
            || {
                #[cfg(windows)]
                {
                    epoch.as_ref().is_some_and(reactive_bus::has_hwnd_reacted_since)
                }
                #[cfg(not(windows))]
                {
                    false
                }
            },
            || {
                #[cfg(windows)]
                {
                    if let (Some(ep), Some(prev)) = (epoch, prev_seq.as_mut()) {
                        if ep.hwnd != 0 {
                            let cur = reactive_bus::hwnd_activity_seq(ep.hwnd);
                            if cur != *prev {
                                *prev = cur;
                                return true;
                            }
                        }
                    }
                    false
                }
                #[cfg(not(windows))]
                {
                    false
                }
            },
            |frame_img| {
                #[cfg(windows)]
                {
                    if !(opts.post_input_debounce || wait_ms >= TRAILING_WAIT_LOADING_MIN_WAIT_MS) {
                        return false;
                    }
                    let total_elapsed_ms = opts
                        .trailing_wait_elapsed_ms
                        .saturating_add(settle_started.elapsed().as_millis() as u64);
                    eval_transient_loading_with_cooldown(
                        total_elapsed_ms,
                        &mut last_loading_probe_ms,
                        &mut last_loading_state,
                        || {
                            detect_frame_transient_loading(
                                frame_img,
                                desktop_surface,
                                epoch.map(|e| e.hwnd),
                            )
                        },
                    )
                }
                #[cfg(not(windows))]
                {
                    let _ = frame_img;
                    false
                }
            },
            sleep_cancellable,
        )?;
        #[cfg(windows)]
        if rep.get("loadingRetried") == Some(&json!(true)) {
            uia::invalidate_cache();
        }
        Ok((img, rep, ov))
    } else if opts.settle {
        let intervals: &[Duration] = if opts.fast_scroll_settle {
            &SCROLL_SETTLE_INTERVALS
        } else if opts.fast_activate_settle {
            &FAST_ACTIVATE_SETTLE_INTERVALS
        } else {
            &SETTLE_INTERVALS
        };
        let max_samples = if opts.fast_scroll_settle {
            SCROLL_SETTLE_MAX_SAMPLES
        } else if opts.fast_activate_settle {
            3
        } else {
            SETTLE_MAX_SAMPLES
        };
        #[cfg(windows)]
        let epoch = opts.causal_epoch;
        sample_settled_progressive_with_causal(
            grab,
            desktop_surface,
            self_masks,
            pre_action_raw,
            intervals,
            max_samples,
            opts.settle_hard_cap_ms.map(Duration::from_millis),
            || {
                #[cfg(windows)]
                {
                    epoch
                        .as_ref()
                        .is_none_or(|ep| ep.hwnd == 0 || reactive_bus::has_hwnd_reacted_since(ep))
                }
                #[cfg(not(windows))]
                {
                    true
                }
            },
            sleep_cancellable,
        )
    } else {
        sample_image(grab, desktop_surface)
    }
}

pub(super) fn should_settle_after(actions: &[Action], completed: usize) -> bool {
    actions.iter().take(completed).any(|a| {
        matches!(
            a.action.as_str(),
            "click"
                | "double_click"
                | "press"
                | "dismiss"
                | "type"
                | "toggle"
                | "select"
                | "scroll"
        )
    })
}

/// True when the trailing non-wait/non-move executed action is `scroll` (e.g. `scroll` or `click + scroll`).
pub(super) fn is_scroll_only_settle(actions: &[Action], completed: usize) -> bool {
    actions
        .iter()
        .take(completed)
        .rev()
        .find(|a| !matches!(a.action.as_str(), "wait" | "wait_until" | "move"))
        .is_some_and(|a| a.action == "scroll")
}

/// True when post-action settle warrants clearing `uia::TREE_CACHE` before collecting fresh `[id]`s.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn should_invalidate_uia_after_settle(
    stability: &Value,
    frame_changed_vs_pre: bool,
) -> bool {
    frame_changed_vs_pre
        || stability["loadingRetried"].as_bool().unwrap_or(false)
        || stability["status"].as_str() == Some("timed_out")
        || stability["changedTiles"].as_u64().unwrap_or(0) > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use xcap::image::{Rgba, RgbaImage};

    fn screen_frame_with_tiles(tiles: &[u32]) -> Arc<RgbaImage> {
        let mut img = RgbaImage::from_pixel(360, 360, Rgba([200, 200, 200, 255]));
        for &t in tiles {
            *img.get_pixel_mut((t % 11) * 32, (t / 11) * 32) = Rgba([0, 0, 0, 255]);
        }
        Arc::new(img)
    }

    #[test]
    fn settle_constants_and_transient_loading_rate_limit_match_tuning() {
        assert_eq!(
            SETTLE_INTERVALS,
            [
                Duration::from_millis(60),
                Duration::from_millis(80),
                Duration::from_millis(100),
            ]
        );
        assert_eq!(SETTLE_MAX_SAMPLES, 4);
        assert_eq!(SCROLL_INITIAL_SETTLE_WAIT_MS, 45);
        assert_eq!(
            SCROLL_SETTLE_INTERVALS,
            [
                Duration::from_millis(55),
                Duration::from_millis(75),
                Duration::from_millis(90),
                Duration::from_millis(110),
            ]
        );
        assert_eq!(SCROLL_SETTLE_MAX_SAMPLES, 4);
        assert_eq!(SCROLL_SETTLE_SAMPLE_CAP_MS, 450);
        assert_eq!(TRAILING_WAIT_DEAD_CLICK_CAP_MS, 750);
        assert_eq!(TRANSIENT_LOADING_MIN_ELAPSED_MS, 500);
        assert_eq!(TRANSIENT_LOADING_COOLDOWN_MS, 700);

        assert!(!should_probe_transient_loading(0, None));
        assert!(!should_probe_transient_loading(499, None));
        assert!(should_probe_transient_loading(500, None));
        assert!(!should_probe_transient_loading(500, Some(500)));
        assert!(!should_probe_transient_loading(1199, Some(500)));
        assert!(should_probe_transient_loading(1200, Some(500)));

        // Cooldown preserves the last observed `loading` result between ticks so long spinners
        // in > 1500ms waits do not falsely flip back to `false` on the very next 250ms poll.
        let mut last_probe_ms = None;
        let mut last_state = false;
        let mut probe_calls = 0usize;
        assert!(!eval_transient_loading_with_cooldown(
            250,
            &mut last_probe_ms,
            &mut last_state,
            || {
                probe_calls += 1;
                true
            }
        ));
        assert_eq!(probe_calls, 0);
        assert!(eval_transient_loading_with_cooldown(
            500,
            &mut last_probe_ms,
            &mut last_state,
            || {
                probe_calls += 1;
                true
            }
        ));
        assert_eq!(probe_calls, 1);
        assert!(eval_transient_loading_with_cooldown(
            750,
            &mut last_probe_ms,
            &mut last_state,
            || {
                probe_calls += 1;
                false
            }
        ));
        assert!(eval_transient_loading_with_cooldown(
            1000,
            &mut last_probe_ms,
            &mut last_state,
            || {
                probe_calls += 1;
                false
            }
        ));
        assert_eq!(probe_calls, 1);
        assert!(!eval_transient_loading_with_cooldown(
            1200,
            &mut last_probe_ms,
            &mut last_state,
            || {
                probe_calls += 1;
                false
            }
        ));
        assert_eq!(probe_calls, 2);
        assert_eq!(last_probe_ms, Some(1200));
    }

    #[test]
    fn progressive_settle_shortens_sample3_when_causal_bus_is_quiet() {
        let frame_old = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255])));
        let mut slept = Vec::new();
        let (_, rep, _) = sample_settled_progressive_with_causal(
            || {
                Ok(CapturedFrame {
                    image: Arc::clone(&frame_old),
                    fresh: false,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            Some(&frame_old),
            &SETTLE_INTERVALS,
            SETTLE_MAX_SAMPLES,
            None,
            || false,
            |d| {
                slept.push(d);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rep["status"], json!("settled"));
        assert_eq!(rep["samples"], json!(3));
        assert_eq!(
            slept,
            vec![Duration::from_millis(60), Duration::from_millis(45)]
        );
    }

    #[test]
    fn causal_settle_micro_motion_applies_only_to_short_waits() {
        let fa = screen_frame_with_tiles(&[0, 1]);
        let fb = screen_frame_with_tiles(&[2, 3]);
        let fc = screen_frame_with_tiles(&[10, 11, 12, 13, 14, 15]);
        let pre = Arc::new(RgbaImage::from_pixel(360, 360, Rgba([100, 100, 100, 255])));

        // Short folded wait (<= 1500ms): alternating 4 changed tiles settles cleanly instead of timing out.
        let mut idx_short = 0usize;
        let mut slept_short = Duration::ZERO;
        let (_, rep_short, _) = sample_settled_causal_with_policy(
            || {
                let img = if idx_short % 2 == 0 {
                    Arc::clone(&fa)
                } else {
                    Arc::clone(&fb)
                };
                idx_short += 1;
                Ok(CapturedFrame {
                    image: img,
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            Some(&pre),
            1200,
            Duration::ZERO,
            CausalSettlePolicy::default(),
            || true,
            || false,
            |_| false,
            |d| {
                slept_short += d;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rep_short["status"], json!("settled"));
        assert_eq!(rep_short["microMotion"], json!(true));
        assert_eq!(rep_short["samples"], json!(3));
        assert!(slept_short < Duration::from_millis(250));

        // Long folded wait (> 1500ms): persistent 4-tile spinner does NOT early-exit on micro-motion;
        // it keeps waiting until explicit_cap (5000ms) and reports `timed_out`.
        let mut idx_spin = 0usize;
        let mut slept_spin = Duration::ZERO;
        let (_, rep_spin, _) = sample_settled_causal_with_policy(
            || {
                let img = if idx_spin % 2 == 0 {
                    Arc::clone(&fa)
                } else {
                    Arc::clone(&fb)
                };
                idx_spin += 1;
                Ok(CapturedFrame {
                    image: img,
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            Some(&pre),
            5000,
            Duration::ZERO,
            CausalSettlePolicy::default(),
            || true,
            || false,
            |_| false,
            |d| {
                slept_spin += d;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rep_spin["status"], json!("timed_out"));
        assert!(rep_spin.get("microMotion").is_none());
        assert!(slept_spin >= Duration::from_millis(4500));

        // Long folded wait (> 1500ms): waits through a 5-sample 4-tile spinner, then settles once
        // the real page renders and stays static (`changedTiles == 0`) for 2 quiet polls.
        let mut idx_finish = 0usize;
        let mut slept_finish = Duration::ZERO;
        let (_, rep_finish, _) = sample_settled_causal_with_policy(
            || {
                let img = if idx_finish < 5 {
                    if idx_finish % 2 == 0 {
                        Arc::clone(&fa)
                    } else {
                        Arc::clone(&fb)
                    }
                } else {
                    Arc::clone(&fc)
                };
                idx_finish += 1;
                Ok(CapturedFrame {
                    image: img,
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            Some(&pre),
            5000,
            Duration::ZERO,
            CausalSettlePolicy::default(),
            || true,
            || false,
            |_| false,
            |d| {
                slept_finish += d;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rep_finish["status"], json!("settled"));
        assert!(rep_finish.get("microMotion").is_none());
        assert_eq!(rep_finish["changedTiles"], json!(0));
        assert_eq!(rep_finish["samples"], json!(8));
        assert!(slept_finish < Duration::from_millis(4000));

        // Long folded wait dead click on a truly static screen stays bounded by 750ms dead-click cap.
        let mut slept_dead = Duration::ZERO;
        let (_, rep_dead, _) = sample_settled_causal_with_policy(
            || {
                Ok(CapturedFrame {
                    image: Arc::clone(&fa),
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            Some(&fa),
            5000,
            Duration::ZERO,
            CausalSettlePolicy::default(),
            || false,
            || false,
            |_| false,
            |d| {
                slept_dead += d;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rep_dead["status"], json!("settled"));
        assert!(rep_dead.get("microMotion").is_none());
        assert_eq!(rep_dead["changedTiles"], json!(0));
        assert!(slept_dead <= Duration::from_millis(750));
    }
}

