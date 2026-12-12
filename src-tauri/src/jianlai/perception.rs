//! UIA/OCR/icon heuristics, shot coordinate mapping, element filtering & contextualization,
//! minted UIA snapshots, `elements` / `controls`, and post-action delta formatting.

use super::*;
use crate::visual_guard::changed_tiles;
#[cfg(windows)]
use xcap::Monitor;

/// Computes compact structured control diff (`+added / -removed / ~changed`) across consecutive
/// observations of the same window (Wave B2). Disambiguates duplicate `(role, automationId, name)`
/// keys by occurrence index so sibling inputs (e.g. two `"Select date"` fields) never fake-diff.
/// Returns `None` when identical or baseline is empty.
pub(super) fn compute_elements_diff(prev: &[ElementSummary], curr: &[ElementSummary]) -> Option<String> {
    if prev.is_empty() || prev == curr {
        return None;
    }
    let mut prev_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(prev.len());
    let mut prev_map: std::collections::HashMap<(&str, usize), &ElementSummary> =
        std::collections::HashMap::with_capacity(prev.len());
    let mut prev_indexed: Vec<(&str, usize, &ElementSummary)> = Vec::with_capacity(prev.len());
    for item in prev {
        let occ = prev_counts.entry(item.key.as_str()).or_insert(0);
        let idx = *occ;
        *occ += 1;
        prev_map.insert((item.key.as_str(), idx), item);
        prev_indexed.push((item.key.as_str(), idx, item));
    }
    let mut curr_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(curr.len());
    let mut curr_map: std::collections::HashMap<(&str, usize), &ElementSummary> =
        std::collections::HashMap::with_capacity(curr.len());
    let mut curr_indexed: Vec<(&str, usize, &ElementSummary)> = Vec::with_capacity(curr.len());
    for item in curr {
        let occ = curr_counts.entry(item.key.as_str()).or_insert(0);
        let idx = *occ;
        *occ += 1;
        curr_map.insert((item.key.as_str(), idx), item);
        curr_indexed.push((item.key.as_str(), idx, item));
    }
    let mut lines = Vec::new();
    for (key, idx, item) in curr_indexed {
        match prev_map.get(&(key, idx)) {
            None => lines.push(format!("+ {}", item.label)),
            Some(old) if old.state != item.state => {
                lines.push(format!("~ {} ({} -> {})", item.label, old.state, item.state));
            }
            _ => {}
        }
        if lines.len() >= 24 {
            break;
        }
    }
    if lines.len() < 24 {
        for (key, idx, item) in prev_indexed {
            if !curr_map.contains_key(&(key, idx)) {
                lines.push(format!("- {}", item.label));
                if lines.len() >= 24 {
                    break;
                }
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn count_controls_in_rect(controls: &[ControlTarget], rect: [u32; 4]) -> usize {
    let [rx, ry, rw, rh] = rect;
    let rr = rx.saturating_add(rw);
    let rb = ry.saturating_add(rh);
    controls
        .iter()
        .filter(|c| {
            let cx = c.x.max(0) as u32;
            let cy = c.y.max(0) as u32;
            cx >= rx && cx < rr && cy >= ry && cy < rb
        })
        .count()
}

pub(super) fn union_pixel_rect(
    a: Option<crate::visual_guard::PixelRect>,
    b: Option<crate::visual_guard::PixelRect>,
) -> Option<crate::visual_guard::PixelRect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(crate::visual_guard::PixelRect {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        }),
        (a, b) => a.or(b),
    }
}

#[cfg(all(windows, test))]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn should_run_client_body_ocr(
    allow_ocr: bool,
    controls: bool,
    has_filter: bool,
    visible: bool,
    minimized: bool,
    exe_stem: &str,
    title: &str,
    body_uia: usize,
) -> bool {
    should_run_client_body_ocr_for_hwnd(
        0,
        allow_ocr,
        controls,
        has_filter,
        visible,
        minimized,
        exe_stem,
        title,
        body_uia,
    )
}

#[cfg(windows)]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn should_run_client_body_ocr_for_hwnd(
    hwnd: u32,
    allow_ocr: bool,
    controls: bool,
    has_filter: bool,
    visible: bool,
    minimized: bool,
    exe_stem: &str,
    title: &str,
    body_uia: usize,
) -> bool {
    allow_ocr
        && controls
        && !has_filter
        && visible
        && !minimized
        && !uia::should_prune_browser_document_for_hwnd(hwnd, exe_stem, title)
        && body_uia < 3
}

#[cfg(windows)]
pub(super) const RICH_BROWSER_UIA_OCR_SKIP_THRESHOLD: usize = 50;

/// Skip sparse-pane client-body OCR/icon fallback on Chromium/browser windows that already exposed
/// a rich UIA tree (`>= 50` non-container client items); keeps sparse/canvas browser pages and all
/// non-browser DirectUI apps (WeChat/Qt/Electron) intact.
#[cfg(windows)]
#[inline]
pub(super) fn should_run_sparse_pane_fallback(exe_stem: &str, body_uia: usize) -> bool {
    !(privilege::is_browser_exe_stem(exe_stem) && body_uia >= RICH_BROWSER_UIA_OCR_SKIP_THRESHOLD)
}

/// Skip visual popup icon fallback when an active overlay already exposes `>= 4` real UIA items,
/// keeping 0-UIA / sparse self-drawn popup icon detection intact.
#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn should_run_popup_icon_fallback(overlay_uia_count: usize) -> bool {
    overlay_uia_count < 4
}

#[cfg(windows)]
#[inline]
pub(super) fn format_scroll_hint(percent: f64, view_size: f64) -> String {
    format!("scroll {percent:.0}% (view {view_size:.0}%, ↓more)")
}

/// Detects when UIA items inside `body_rect` only cluster in a top bar (`<= 20%` height) and/or
/// a side rail (`<= 25%` width), leaving a large main content sub-rect (`>= 240x160` and `>= 25%`
/// of `body_rect` area) with `< 3` leaf UIA items (`J3`: fixes "1 `<input>` kills viewport OCR").
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn find_sparse_main_content_subrect(
    body_rect: [u32; 4],
    leaf_uia_rects: &[[u32; 4]],
) -> Option<[u32; 4]> {
    let [bx, by, bw, bh] = body_rect;
    if bw < 240 || bh < 160 {
        return None;
    }
    let bx1 = bx.saturating_add(bw);
    let by1 = by.saturating_add(bh);
    let body_area = bw as u64 * bh as u64;

    let in_body: Vec<[u32; 4]> = leaf_uia_rects
        .iter()
        .copied()
        .filter(|r| {
            let cx = r[0].saturating_add(r[2] / 2);
            let cy = r[1].saturating_add(r[3] / 2);
            cx >= bx && cx < bx1 && cy >= by && cy < by1
        })
        .collect();

    let top_limit_y = by.saturating_add((bh.saturating_mul(20)) / 100);
    let left_limit_x = bx.saturating_add((bw.saturating_mul(25)) / 100);
    let right_limit_x = bx1.saturating_sub((bw.saturating_mul(25)) / 100);

    let any_below_top_band = in_body
        .iter()
        .any(|r| r[1].saturating_add(r[3] / 2) > top_limit_y);
    let mut sub_y0 = by;
    for r in &in_body {
        let cy = r[1].saturating_add(r[3] / 2);
        let rx1 = r[0].saturating_add(r[2]);
        if cy <= top_limit_y && (rx1 > left_limit_x || !any_below_top_band) {
            let rb = r[1].saturating_add(r[3]).min(top_limit_y);
            sub_y0 = sub_y0.max(rb);
        }
    }

    let mut sub_x0 = bx;
    let mut sub_x1 = bx1;
    for r in &in_body {
        let cx = r[0].saturating_add(r[2] / 2);
        let cy = r[1].saturating_add(r[3] / 2);
        if cy <= sub_y0 {
            continue;
        }
        if cx <= left_limit_x {
            let rr = r[0].saturating_add(r[2]).min(left_limit_x);
            sub_x0 = sub_x0.max(rr);
        } else if cx >= right_limit_x {
            let rl = r[0].max(right_limit_x);
            sub_x1 = sub_x1.min(rl);
        }
    }

    let sw = sub_x1.saturating_sub(sub_x0);
    let sh = by1.saturating_sub(sub_y0);
    if sw < 240 || sh < 160 {
        return None;
    }
    if (sw as u64 * sh as u64) * 4 < body_area {
        return None;
    }
    if [sub_x0, sub_y0, sw, sh] == body_rect {
        return None;
    }
    let remaining_uia = in_body
        .iter()
        .filter(|r| {
            let cx = r[0].saturating_add(r[2] / 2);
            let cy = r[1].saturating_add(r[3] / 2);
            cx >= sub_x0 && cx < sub_x1 && cy >= sub_y0 && cy < by1
        })
        .count();
    (remaining_uia < 3).then_some([sub_x0, sub_y0, sw, sh])
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn ocr_titlebar_inset_px(class: &str, wh: u32, shot_h: u32, surface_h: u32) -> u32 {
    if class == "#32768" || class.contains("Popup") || class.contains("ToolSaveBits") || wh <= 160 {
        0
    } else {
        (44.0 * shot_h as f64 / surface_h.max(1) as f64).round() as u32
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn icon_caption_inset_px(class: &str, wh: u32, shot_h: u32, surface_h: u32) -> u32 {
    if class == "#32768" || class.contains("Popup") || class.contains("ToolSaveBits") || wh <= 160 {
        0
    } else {
        (28.0 * shot_h as f64 / surface_h.max(1) as f64).round() as u32
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn map_screen_rect_to_shot(shot: &Shot, rect: (i32, i32, i32, i32)) -> Option<[u32; 4]> {
    let (x, y, width, height) = rect;
    let (left, top) = (shot.surface.x, shot.surface.y);
    let (right, bottom) = (
        left.saturating_add(shot.surface.width as i32),
        top.saturating_add(shot.surface.height as i32),
    );
    let (x0, y0) = (x.max(left), y.max(top));
    let (x1, y1) = (x.saturating_add(width).min(right), y.saturating_add(height).min(bottom));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (ix0, iy0) = source_to_image(shot, screen_to_source(shot, x0, y0));
    let (ix1, iy1) = source_to_image(shot, screen_to_source(shot, x1, y1));
    let ix = ix0.round().clamp(0.0, shot.pixels.0 as f64) as u32;
    let iy = iy0.round().clamp(0.0, shot.pixels.1 as f64) as u32;
    let ir = ix1.round().clamp(0.0, shot.pixels.0 as f64) as u32;
    let ib = iy1.round().clamp(0.0, shot.pixels.1 as f64) as u32;
    let iw = ir.saturating_sub(ix);
    let ih = ib.saturating_sub(iy);
    (iw >= 4 && ih >= 4).then_some([ix, iy, iw, ih])
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn map_screen_pt_to_shot(shot: &Shot, pt: (i32, i32)) -> Option<(i32, i32)> {
    let (sx, sy) = pt;
    let (left, top) = (shot.surface.x, shot.surface.y);
    let (right, bottom) = (
        left.saturating_add(shot.surface.width as i32),
        top.saturating_add(shot.surface.height as i32),
    );
    if sx < left || sy < top || sx >= right || sy >= bottom {
        return None;
    }
    let (ix, iy) = source_to_image(shot, screen_to_source(shot, sx, sy));
    if ix < 0.0 || iy < 0.0 || ix >= shot.pixels.0 as f64 || iy >= shot.pixels.1 as f64 {
        return None;
    }
    Some((ix.round() as i32, iy.round() as i32))
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShotElementKind {
    Uia,
    Icon,
    Ocr,
}

impl ShotElementKind {
    #[cfg_attr(not(windows), allow(dead_code))]
    #[inline]
    pub(super) fn priority_rank(self) -> u8 {
        match self {
            Self::Uia => 0,
            Self::Icon => 1,
            Self::Ocr => 2,
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const DEFAULT_MAX_SHOT_ELEMENTS: usize = 140;
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const RESERVED_ICON_SLOTS: usize = 12;

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) struct PendingShotElement {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) screen_x: i32,
    pub(super) screen_y: i32,
    pub(super) target_pid: Option<u32>,
    pub(super) rect: [u32; 4],
    pub(super) semantic: Option<SemanticMeta>,
    pub(super) in_overlay: bool,
    pub(super) role_and_body: String,
    pub(super) summary_entry: Option<(String, String, String)>, // `(key, label_body_without_id, state)`
}

impl PendingShotElement {
    #[cfg_attr(not(windows), allow(dead_code))]
    #[inline]
    pub(super) fn element_kind(&self) -> ShotElementKind {
        if self.role_and_body == "图标" || self.role_and_body.starts_with("图标(") {
            ShotElementKind::Icon
        } else if self.role_and_body.starts_with("ocr ") {
            ShotElementKind::Ocr
        } else {
            ShotElementKind::Uia
        }
    }

    #[cfg(windows)]
    #[inline]
    pub(super) fn uia_role(&self) -> &str {
        if self.element_kind() != ShotElementKind::Uia {
            return "";
        }
        if let Some((key, _, _)) = self.summary_entry.as_ref() {
            if let Some(role) = key.split('|').next() {
                return role.trim();
            }
        }
        let s = self.role_and_body.as_str();
        let cut = [" \"", " val=", " [", " scroll="]
            .iter()
            .filter_map(|pat| s.find(pat))
            .min()
            .unwrap_or(s.len());
        s[..cut].trim()
    }
}

#[cfg(windows)]
pub(super) fn pending_element_text(el: &PendingShotElement) -> Option<&str> {
    if let Some((_, ref label_body, _)) = el.summary_entry {
        if let Some((_, rest)) = label_body.split_once(" \"") {
            if let Some(inner) = rest.strip_suffix('"') {
                let clean = uia::strip_contextual_in_suffix(inner);
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
        }
    }
    if let Some(rest) = el.role_and_body.strip_prefix("ocr \"") {
        if let Some(inner) = rest.strip_suffix('"') {
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

/// Image-pixel (`1x` CSS scale) pass appending `(in: <edit_name>)` or `(in: <chip_text>)` onto
/// compact (`<= 36x36`) `close|dismiss|clear|remove|关闭|清除|删除|×` controls (`J3`), so HiDPI
/// physical coordinates and OCR-backed chips are handled uniformly alongside UIA items.
#[cfg(windows)]
pub(super) fn contextualize_pending_close_elements(els: &mut [PendingShotElement]) {
    let n = els.len();
    if n < 2 {
        return;
    }
    let mut updates: Vec<(usize, String)> = Vec::new();
    for i in 0..n {
        let r = els[i].rect;
        if r[2] > 36 || r[3] > 36 {
            continue;
        }
        let Some(raw_name) = pending_element_text(&els[i]) else {
            continue;
        };
        if !uia::is_generic_close_or_clear_name(raw_name) {
            continue;
        }
        let (cx, cy) = (r[0].saturating_add(r[2] / 2), r[1].saturating_add(r[3] / 2));

        // 1. Inside an `[editable]` `Edit` / `ComboBox`:
        let edit_ctx = els
            .iter()
            .enumerate()
            .filter(|&(j, ed)| {
                j != i
                    && ed.role_and_body.contains(" [editable]")
                    && center_in_bounds(cx, cy, Some(ed.rect))
            })
            .min_by_key(|(_, ed)| ed.rect[2] as u64 * ed.rect[3] as u64)
            .and_then(|(_, ed)| {
                pending_element_text(ed)
                    .filter(|t| !uia::is_generic_close_or_clear_name(t))
                    .map(str::to_string)
                    .or_else(|| {
                        ed.role_and_body
                            .split_once(" val=\"")
                            .and_then(|(_, rest)| rest.split_once('"'))
                            .map(|(v, _)| v.trim().to_string())
                            .filter(|v| !v.is_empty() && v != "***")
                    })
            });
        if let Some(ctx) = edit_ctx {
            let short: String = ctx.chars().take(40).collect();
            updates.push((i, short));
            continue;
        }

        // 2. Inside or right-adjacent (`<= 14px` gap, `>= 50%` vertical overlap) to a compact chip/tag
        //    (`h <= 44, w <= 320`, short label `<= 40` chars):
        let mut best_chip: Option<(i64, u64, String)> = None;
        for (j, cand) in els.iter().enumerate() {
            if j == i || cand.rect[2] > 320 || cand.rect[3] > 44 {
                continue;
            }
            let Some(label) = pending_element_text(cand) else {
                continue;
            };
            let char_len = label.chars().count();
            if char_len == 0 || char_len > 40 || uia::is_generic_close_or_clear_name(label) {
                continue;
            }
            let inside = center_in_bounds(cx, cy, Some(cand.rect))
                && (cand.rect[2] as u64 * cand.rect[3] as u64 > r[2] as u64 * r[3] as u64);
            let y0 = r[1].max(cand.rect[1]);
            let y1 = r[1].saturating_add(r[3]).min(cand.rect[1].saturating_add(cand.rect[3]));
            let v_ov = y1.saturating_sub(y0) as u64;
            let min_h = r[3].min(cand.rect[3]).max(1) as u64;
            let gap = r[0] as i64 - (cand.rect[0] as i64 + cand.rect[2] as i64);
            let right_adj = v_ov * 2 >= min_h && (-8..=14).contains(&gap);
            if inside || right_adj {
                let dist = if inside { 0 } else { gap.abs().saturating_add(1) };
                let area = cand.rect[2].max(1) as u64 * cand.rect[3].max(1) as u64;
                let better = match &best_chip {
                    None => true,
                    Some((bd, ba, _)) => (dist, area) < (*bd, *ba),
                };
                if better {
                    best_chip = Some((dist, area, label.to_string()));
                }
            }
        }
        if let Some((_, _, chip_text)) = best_chip {
            updates.push((i, chip_text));
        }
    }

    for (idx, ctx) in updates {
        let el = &mut els[idx];
        let Some(orig) = pending_element_text(el).map(str::to_string) else {
            continue;
        };
        let old_quoted = format!(" \"{}\"", orig.replace('\n', " ").replace('"', "'"));
        let new_name = format!("{orig} (in: {ctx})");
        let new_quoted = format!(" \"{}\"", new_name.replace('\n', " ").replace('"', "'"));
        if el.role_and_body.contains(&old_quoted) {
            el.role_and_body = el.role_and_body.replacen(&old_quoted, &new_quoted, 1);
        }
        if let Some((ref mut key, ref mut label_body, _)) = el.summary_entry {
            let role_prefix = key.split('|').next().unwrap_or_default().to_string();
            *label_body = format!("{role_prefix} \"{}\"", new_name.replace('\n', " "));
        }
        if let Some(ref mut sem) = el.semantic {
            sem.name = new_name;
        }
    }
}

/// Builds compact `"activeWindow": { "windowId", "app", "title", "bounds": [x, y, w, h] }` in
/// `image-pixels` whenever the real foreground window intersects one of the captured `shots`.
/// On `target="zoom"` crops (`shot.region.is_some()`), avoids falsely reporting zoom crop dimensions
/// as full-window `bounds` and emits `zoomClipped: true` (+ `parentBounds` when parent shot is known).
#[cfg(test)]
pub(super) fn build_active_window_json(
    fg_hwnd: u32,
    app: &str,
    title: &str,
    phys_rect: (i32, i32, i32, i32),
    shots: &[Shot],
) -> Option<Value> {
    build_active_window_json_with_parent(fg_hwnd, app, title, phys_rect, shots, None)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn build_active_window_json_with_parent(
    fg_hwnd: u32,
    app: &str,
    title: &str,
    phys_rect: (i32, i32, i32, i32),
    shots: &[Shot],
    parent_shot: Option<&Shot>,
) -> Option<Value> {
    if fg_hwnd == 0 || phys_rect.2 <= 0 || phys_rect.3 <= 0 {
        return None;
    }
    let best_full_bounds = shots
        .iter()
        .filter(|shot| shot.region.is_none())
        .filter_map(|shot| map_screen_rect_to_shot(shot, phys_rect))
        .max_by_key(|b| (b[2] as u64) * (b[3] as u64));
    if let Some(best_bounds) = best_full_bounds {
        return Some(json!({
            "windowId": fg_hwnd,
            "app": app,
            "title": title,
            "bounds": best_bounds,
        }));
    }
    let intersects_zoom = shots
        .iter()
        .any(|shot| map_screen_rect_to_shot(shot, phys_rect).is_some());
    if !intersects_zoom {
        return None;
    }
    let mut obj = json!({
        "windowId": fg_hwnd,
        "app": app,
        "title": title,
        "zoomClipped": true,
    });
    if let Some(pb) = parent_shot
        .filter(|ps| ps.region.is_none())
        .and_then(|ps| map_screen_rect_to_shot(ps, phys_rect))
    {
        obj["parentBounds"] = json!(pb);
    }
    Some(obj)
}

/// Scans inward up to `min(56px, 22% of w/h)` on each side of a popup's raw `GetWindowRect`
/// in captured image space to trim transparent layered drop-shadow margins onto the actual
/// continuous card contour, while NEVER shrinking tighter than `min_content_bounds` (popup-owned
/// child UIA controls).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn tighten_popup_shadow_bounds(
    image: &xcap::image::RgbaImage,
    raw_bounds: [u32; 4],
    min_content_bounds: Option<[u32; 4]>,
) -> [u32; 4] {
    let (img_w, img_h) = image.dimensions();
    if img_w == 0 || img_h == 0 {
        return raw_bounds;
    }
    let rx = raw_bounds[0].min(img_w.saturating_sub(1));
    let ry = raw_bounds[1].min(img_h.saturating_sub(1));
    let rw = raw_bounds[2].min(img_w.saturating_sub(rx));
    let rh = raw_bounds[3].min(img_h.saturating_sub(ry));
    if rw < 64 || rh < 48 {
        return [rx, ry, rw, rh];
    }
    let max_dx = (rw * 22 / 100).min(56);
    let max_dy = (rh * 22 / 100).min(56);
    if max_dx < 4 || max_dy < 4 {
        return [rx, ry, rw, rh];
    }

    let raw = image.as_raw();
    let wu = img_w as usize;
    let sample_rgb = |px: i32, py: i32| -> [u8; 3] {
        let cx = px.clamp(0, img_w as i32 - 1) as usize;
        let cy = py.clamp(0, img_h as i32 - 1) as usize;
        let off = (cy * wu + cx) * 4;
        [raw[off], raw[off + 1], raw[off + 2]]
    };
    let luma_of = |[r, g, b]: [u8; 3]| -> u8 {
        ((77 * (r as u32) + 150 * (g as u32) + 29 * (b as u32)) >> 8) as u8
    };
    let diff_rgb = |a: [u8; 3], b: [u8; 3]| -> u8 {
        let dl = luma_of(a).abs_diff(luma_of(b));
        let dc = a[0]
            .abs_diff(b[0])
            .max(a[1].abs_diff(b[1]))
            .max(a[2].abs_diff(b[2]));
        dl.max(((dc as u16 * 3) >> 2) as u8)
    };

    let find_trim = |max_d: u32, span0: u32, span1: u32, get_px: &dyn Fn(i32, u32) -> [u8; 3]| -> u32 {
        if span1 <= span0 + 12 || max_d < 3 {
            return 0;
        }
        let span = span1 - span0;
        let step_t = (span / 80).max(1);
        let mut ts: Vec<u32> = Vec::with_capacity(96);
        let mut t = span0;
        while t < span1 && ts.len() < 96 {
            ts.push(t);
            t += step_t;
        }
        let n = ts.len();
        if n < 8 {
            return 0;
        }
        let md = max_d as usize;
        let mut p60_step = vec![0u8; md + 1];
        let mut p60_flat2 = vec![0u8; md + 1];
        let mut p60_flat3 = vec![0u8; md + 1];
        let mut iqr_lum2 = vec![0u8; md + 1];
        let mut iqr_lum3 = vec![0u8; md + 1];

        let mut buf_step = vec![0u8; n];
        let mut buf_f2 = vec![0u8; n];
        let mut buf_f3 = vec![0u8; n];
        let mut buf_l2 = vec![0u8; n];
        let mut buf_l3 = vec![0u8; n];

        for d in 0..=md {
            let di = d as i32;
            for (k, &tv) in ts.iter().enumerate() {
                let p_cur = get_px(di, tv);
                let p_out = get_px(di - 1, tv);
                let p_in1 = get_px(di + 1, tv);
                let p_in2 = get_px(di + 2, tv);
                let p_in3 = get_px(di + 3, tv);
                let s1 = diff_rgb(p_cur, p_out);
                let s2 = if d >= 1 {
                    ((diff_rgb(p_in1, p_out) as u16 * 4) / 5) as u8
                } else {
                    0
                };
                buf_step[k] = s1.max(s2);
                buf_f2[k] = diff_rgb(p_in2, p_in1);
                buf_f3[k] = diff_rgb(p_in3, p_in2);
                buf_l2[k] = luma_of(p_in2);
                buf_l3[k] = luma_of(p_in3);
            }
            buf_step.sort_unstable();
            buf_f2.sort_unstable();
            buf_f3.sort_unstable();
            buf_l2.sort_unstable();
            buf_l3.sort_unstable();
            p60_step[d] = buf_step[n * 60 / 100];
            p60_flat2[d] = buf_f2[n * 60 / 100];
            p60_flat3[d] = buf_f3[n * 60 / 100];
            iqr_lum2[d] = buf_l2[n * 75 / 100].saturating_sub(buf_l2[n * 25 / 100]);
            iqr_lum3[d] = buf_l3[n * 75 / 100].saturating_sub(buf_l3[n * 25 / 100]);
        }

        let interior_coherent = |d: usize| -> bool {
            (p60_flat2[d] <= 6 && iqr_lum2[d] <= 18) || (p60_flat3[d] <= 6 && iqr_lum3[d] <= 18)
        };

        let best_deep = (3..=md)
            .filter(|&d| interior_coherent(d))
            .map(|d| p60_step[d])
            .max()
            .unwrap_or(0);
        let zero_shadow_edge = (0..=1.min(md))
            .any(|d| p60_step[d] >= 12 && interior_coherent(d))
            && best_deep <= p60_step[0].max(p60_step[1.min(md)]).saturating_add(4);
        if zero_shadow_edge {
            return 0;
        }

        for d in 3..=md {
            let s = p60_step[d];
            if s < 10 || !interior_coherent(d) {
                continue;
            }
            let prev_ok = s >= p60_step[d - 1];
            let next_ok = d == md || s >= p60_step[d + 1];
            if prev_ok && next_ok {
                return d as u32;
            }
        }
        0
    };

    let y_span0 = ry + rh * 18 / 100;
    let y_span1 = ry + rh * 82 / 100;
    let x_span0 = rx + rw * 18 / 100;
    let x_span1 = rx + rw * 82 / 100;

    let left_trim = find_trim(max_dx, y_span0, y_span1, &|d, y| {
        sample_rgb(rx as i32 + d, y as i32)
    });
    let right_trim = find_trim(max_dx, y_span0, y_span1, &|d, y| {
        sample_rgb((rx + rw - 1) as i32 - d, y as i32)
    });
    let top_trim = find_trim(max_dy, x_span0, x_span1, &|d, x| {
        sample_rgb(x as i32, ry as i32 + d)
    });
    let bottom_trim = find_trim(max_dy, x_span0, x_span1, &|d, x| {
        sample_rgb(x as i32, (ry + rh - 1) as i32 - d)
    });

    let mut x0 = rx.saturating_add(left_trim);
    let mut y0 = ry.saturating_add(top_trim);
    let mut x1 = (rx + rw).saturating_sub(right_trim);
    let mut y1 = (ry + rh).saturating_sub(bottom_trim);

    if let Some([mx, my, mw, mh]) = min_content_bounds {
        if mw > 0 && mh > 0 {
            let cx0 = mx.max(rx);
            let cy0 = my.max(ry);
            let cx1 = mx.saturating_add(mw).min(rx + rw);
            let cy1 = my.saturating_add(mh).min(ry + rh);
            if cx1 > cx0 && cy1 > cy0 {
                x0 = x0.min(cx0);
                y0 = y0.min(cy0);
                x1 = x1.max(cx1);
                y1 = y1.max(cy1);
            }
        }
    }

    if x1 <= x0.saturating_add(32) || y1 <= y0.saturating_add(24) {
        [rx, ry, rw, rh]
    } else {
        [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn center_in_bounds(cx: u32, cy: u32, bounds: Option<[u32; 4]>) -> bool {
    bounds.is_some_and(|[bx, by, bw, bh]| {
        cx >= bx && cx < bx.saturating_add(bw) && cy >= by && cy < by.saturating_add(bh)
    })
}

/// Overflow-safe (`i64`) intersection of a physical UIA item rect `(x, y, w, h)` against visible
/// screen bounds `(vis_l, vis_t, vis_r, vis_b)`, returning `(clipped_rect, center_pt)` when the
/// clipped intersection is at least `4x4` physical pixels.
#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn clip_item_rect_to_visible(
    item_rect: (i32, i32, i32, i32),
    vis: (i32, i32, i32, i32),
) -> Option<((i32, i32, i32, i32), (i32, i32))> {
    if item_rect.2 < 4 || item_rect.3 < 4 {
        return None;
    }
    let (vis_l, vis_t, vis_r, vis_b) = (vis.0 as i64, vis.1 as i64, vis.2 as i64, vis.3 as i64);
    if vis_r <= vis_l || vis_b <= vis_t {
        return None;
    }
    let sx0 = vis_l.max(item_rect.0 as i64);
    let sy0 = vis_t.max(item_rect.1 as i64);
    let sx1 = vis_r.min(item_rect.0 as i64 + item_rect.2 as i64);
    let sy1 = vis_b.min(item_rect.1 as i64 + item_rect.3 as i64);
    let w = sx1 - sx0;
    let h = sy1 - sy0;
    if w < 4 || h < 4 {
        return None;
    }
    let clipped = (
        sx0.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        sy0.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        w.min(i32::MAX as i64) as i32,
        h.min(i32::MAX as i64) as i32,
    );
    let center = (
        (sx0 + w / 2).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        (sy0 + h / 2).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
    );
    Some((clipped, center))
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn expand_clamped_rect([rx, ry, rw, rh]: [u32; 4], pad: u32, (max_w, max_h): (u32, u32)) -> [u32; 4] {
    let x0 = rx.saturating_sub(pad).min(max_w);
    let y0 = ry.saturating_sub(pad).min(max_h);
    let x1 = rx.saturating_add(rw).saturating_add(pad).min(max_w);
    let y1 = ry.saturating_add(rh).saturating_add(pad).min(max_h);
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn union_clamped_rect(a: [u32; 4], b: [u32; 4], (max_w, max_h): (u32, u32)) -> [u32; 4] {
    let x0 = a[0].min(b[0]).min(max_w);
    let y0 = a[1].min(b[1]).min(max_h);
    let x1 = a[0].saturating_add(a[2]).max(b[0].saturating_add(b[2])).min(max_w);
    let y1 = a[1].saturating_add(a[3]).max(b[1].saturating_add(b[3])).min(max_h);
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(super) fn should_emit_item_scroll_badge(phys_rect: (i32, i32, i32, i32), view_size: f64) -> bool {
    view_size < 96.0 && phys_rect.2 >= 120 && phys_rect.3 >= 100
}

/// Stable-sorts `[overlay]` elements ahead of background window elements, prioritizes interactive
/// `UIA` + `图标` elements ahead of passive `OCR` lines, reserves guaranteed capacity (up to
/// `RESERVED_ICON_SLOTS = 12`) for `图标` elements under `max_elements` capping, and assigns
/// sequential `[id]` badges 1:1 across `controls_out`, `som_boxes`, `elements_lines`, and `elements_summary`.
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_shot_elements(
    mut pending: Vec<PendingShotElement>,
    image_id: &str,
    overlay_bounds: Option<[u32; 4]>,
    max_elements: Option<usize>,
    next_control_id: &mut u32,
    controls_out: &mut Vec<ControlTarget>,
    som_boxes: &mut Vec<crate::browser::annotate::SomBox>,
    elements_lines: &mut Vec<String>,
    elements_summary: &mut Vec<ElementSummary>,
) {
    let has_explicit_uia_overlay = pending
        .iter()
        .any(|e| e.element_kind() == ShotElementKind::Uia && e.in_overlay);
    for el in &mut pending {
        if !(has_explicit_uia_overlay && el.element_kind() == ShotElementKind::Uia)
            && center_in_bounds(el.x.max(0) as u32, el.y.max(0) as u32, overlay_bounds)
        {
            el.in_overlay = true;
        }
    }
    let sort_key = |el: &PendingShotElement| {
        let occluded_bg = !el.in_overlay
            && center_in_bounds(el.x.max(0) as u32, el.y.max(0) as u32, overlay_bounds);
        (!el.in_overlay, occluded_bg, el.element_kind().priority_rank())
    };
    pending.sort_by_key(sort_key);

    if let Some(cap) = max_elements {
        if cap == 0 {
            pending.clear();
        } else if pending.len() > cap {
            let total_icons = pending
                .iter()
                .filter(|e| e.element_kind() == ShotElementKind::Icon)
                .count();
            let target_icons = total_icons.min(RESERVED_ICON_SLOTS).min(cap);
            let kept_icons = pending[..cap]
                .iter()
                .filter(|e| e.element_kind() == ShotElementKind::Icon)
                .count();
            if kept_icons < target_icons {
                let mut need = target_icons - kept_icons;
                let mut keep_flags = vec![false; pending.len()];
                for flag in &mut keep_flags[..cap] {
                    *flag = true;
                }
                for idx in cap..pending.len() {
                    if need == 0 {
                        break;
                    }
                    if pending[idx].element_kind() == ShotElementKind::Icon {
                        keep_flags[idx] = true;
                        need -= 1;
                    }
                }
                let mut to_evict = (target_icons - kept_icons) - need;
                // Evict passive OCR items from the tail of `..cap` first, then non-icon items from the tail.
                for pass in 0..2 {
                    for idx in (0..cap).rev() {
                        if to_evict == 0 {
                            break;
                        }
                        if !keep_flags[idx] || pending[idx].element_kind() == ShotElementKind::Icon
                        {
                            continue;
                        }
                        if pass == 0 && pending[idx].element_kind() != ShotElementKind::Ocr {
                            continue;
                        }
                        keep_flags[idx] = false;
                        to_evict -= 1;
                    }
                }
                let mut k = 0usize;
                pending.retain(|_| {
                    let take = keep_flags[k];
                    k += 1;
                    take
                });
                pending.sort_by_key(sort_key);
            } else {
                pending.truncate(cap);
            }
        }
    }

    for el in pending {
        let cid = *next_control_id;
        *next_control_id += 1;
        controls_out.push(ControlTarget {
            id: cid,
            image_id: image_id.to_string(),
            x: el.x,
            y: el.y,
            screen_x: el.screen_x,
            screen_y: el.screen_y,
            target_pid: el.target_pid,
            rect: el.rect,
            semantic: el.semantic,
        });
        som_boxes.push(crate::browser::annotate::SomBox {
            id: cid,
            rect: [
                el.rect[0] as f64,
                el.rect[1] as f64,
                el.rect[2] as f64,
                el.rect[3] as f64,
            ],
        });
        let ov_tag = if el.in_overlay { " [overlay]" } else { "" };
        elements_lines.push(format!(
            "[{cid}] {}{ov_tag} @({},{})",
            el.role_and_body, el.x, el.y
        ));
        if let Some((key, label_body, state)) = el.summary_entry {
            elements_summary.push(ElementSummary {
                key,
                label: format!("[{cid}] {label_body}"),
                state,
            });
        }
    }
}

/// `source_point` 的逆：屏幕物理像素 → 该 shot 的原始像素。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn screen_to_source(shot: &Shot, sx: i32, sy: i32) -> (f64, f64) {
    let s = &shot.surface;
    (
        (sx as f64 - s.x as f64) * shot.source_pixels.0 as f64 / s.width.max(1) as f64,
        (sy as f64 - s.y as f64) * shot.source_pixels.1 as f64 / s.height.max(1) as f64,
    )
}
/// 原始像素 → 图片像素；越界由调用方夹到图片范围，`source_point` 是它的逆。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn source_to_image(shot: &Shot, o: (f64, f64)) -> (f64, f64) {
    let r = shot.region.unwrap_or(Region { x: 0, y: 0, width: shot.source_pixels.0, height: shot.source_pixels.1 });
    (
        (o.0 - r.x as f64) * shot.pixels.0 as f64 / r.width.max(1) as f64,
        (o.1 - r.y as f64) * shot.pixels.1 as f64 / r.height.max(1) as f64,
    )
}

/// Mints an actionable UIA-backed `Snapshot` (without screen pixel capture or JPEG encode) so `[1..N]`
/// control `id`s returned by `jianlai_view(screenshot=false)` or `jianlai_act(feedback="elements"|"auto")`
/// can be immediately actuated in the next `jianlai_act` call (`J6.1`).
#[cfg(windows)]
pub(super) fn mint_uia_snapshot(
    owner: &str,
    hwnd: u32,
    bg: bool,
    report: &uia::Report,
    prev_snap: Option<&Snapshot>,
) -> Option<(Snapshot, Vec<String>, Option<String>)> {
    let occluders = if bg {
        Vec::new()
    } else {
        foreign_occluders_above(hwnd)
    };
    mint_uia_snapshot_with_occluders(owner, hwnd, bg, report, prev_snap, &occluders)
}

#[cfg(windows)]
pub(super) fn mint_uia_snapshot_with_occluders(
    owner: &str,
    hwnd: u32,
    bg: bool,
    report: &uia::Report,
    prev_snap: Option<&Snapshot>,
    occluders: &[(i32, i32, i32, i32)],
) -> Option<(Snapshot, Vec<String>, Option<String>)> {
    let info = privilege::window_info_fast(hwnd)?;
    if info.minimized || info.rect.2 == 0 || info.rect.3 == 0 {
        return None;
    }
    let host_mon = privilege::window_monitor_rect(hwnd).and_then(|(mx, my, mw, mh)| {
        let monitors = Monitor::all().ok()?;
        monitors.iter().find_map(|m| {
            let s = monitor_surface(m).ok()?;
            (s.x == mx && s.y == my && s.width == mw && s.height == mh).then_some(s.id)
        })
    });
    Some(mint_uia_snapshot_with_geom(
        owner,
        hwnd,
        info.pid,
        info.rect,
        host_mon,
        bg,
        report,
        prev_snap,
        occluders,
    ))
}

/// Preserves `prev_snap`'s `shot.pixels` scale for matching `window-{hwnd}` or monitor geometry (`J6`),
/// preventing coordinate whiplash between downscaled `image-pixels` (`~1399x822`) and physical
/// `2880x1704` screen pixels on `feedback="elements"|"auto"`.
#[cfg(windows)]
pub(super) fn resolve_minted_uia_shot_pixels(
    hwnd: u32,
    win_rect: (i32, i32, u32, u32),
    host_mon: Option<u32>,
    prev_snap: Option<&Snapshot>,
) -> ((u32, u32), (u32, u32)) {
    let default_dims = (win_rect.2, win_rect.3);
    let Some(prev) = prev_snap else {
        return (default_dims, default_dims);
    };
    let win_image_id = format!("window-{hwnd}");
    if let Some(sh) = prev.shots.iter().find(|sh| {
        sh.region.is_none()
            && (sh.wgc_window == Some(hwnd) || sh.image_id == win_image_id)
            && sh.surface.width == win_rect.2
            && sh.surface.height == win_rect.3
            && sh.pixels.0 > 0
            && sh.pixels.1 > 0
    }) {
        return (sh.pixels, sh.source_pixels.max(default_dims));
    }
    let wcx = win_rect.0.saturating_add(win_rect.2 as i32 / 2);
    let wcy = win_rect.1.saturating_add(win_rect.3 as i32 / 2);
    if let Some(sh) = prev.shots.iter().find(|sh| {
        sh.region.is_none()
            && sh.wgc_window.is_none()
            && sh.image_id.starts_with("monitor-")
            && sh.surface.width > 0
            && sh.surface.height > 0
            && sh.pixels.0 > 0
            && sh.pixels.1 > 0
            && (host_mon.is_some_and(|m| sh.surface.id == m || sh.host_monitor_id == Some(m))
                || (wcx >= sh.surface.x
                    && wcx < sh.surface.x.saturating_add(sh.surface.width as i32)
                    && wcy >= sh.surface.y
                    && wcy < sh.surface.y.saturating_add(sh.surface.height as i32)))
    }) {
        if sh.pixels != (sh.surface.width, sh.surface.height) {
            let sx = sh.pixels.0 as f64 / sh.surface.width as f64;
            let sy = sh.pixels.1 as f64 / sh.surface.height as f64;
            let pw = (win_rect.2 as f64 * sx).round().max(1.0) as u32;
            let ph = (win_rect.3 as f64 * sy).round().max(1.0) as u32;
            return ((pw, ph), default_dims);
        }
    }
    (default_dims, default_dims)
}

#[cfg(windows)]
pub(super) fn mint_uia_snapshot_with_geom(
    owner: &str,
    hwnd: u32,
    win_pid: u32,
    win_rect: (i32, i32, u32, u32),
    host_mon: Option<u32>,
    bg: bool,
    report: &uia::Report,
    prev_snap: Option<&Snapshot>,
    occluders: &[(i32, i32, i32, i32)],
) -> (Snapshot, Vec<String>, Option<String>) {
    let image_id = format!("window-{hwnd}");
    let surface = Surface {
        id: hwnd,
        pid: Some(win_pid),
        x: win_rect.0,
        y: win_rect.1,
        width: win_rect.2,
        height: win_rect.3,
    };
    let (minted_pixels, minted_source_pixels) =
        resolve_minted_uia_shot_pixels(hwnd, win_rect, host_mon, prev_snap);
    let shot = Shot {
        image_id: image_id.clone(),
        surface,
        pixels: minted_pixels,
        source_pixels: minted_source_pixels,
        region: None,
        overlay: None,
        desktop_capture: false,
        wgc_window: Some(hwnd),
        host_monitor_id: host_mon,
    };
    let in_foreign = |px: i32, py: i32| {
        occluders
            .iter()
            .any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
    };
    let mut controls_out = Vec::with_capacity(report.items.len());
    let mut lines = Vec::with_capacity(report.items.len());
    let mut summaries = Vec::with_capacity(report.items.len());
    let mut cid = 1u32;
    for item in &report.items {
        let scx = item.rect.0.saturating_add(item.rect.2 / 2);
        let scy = item.rect.1.saturating_add(item.rect.3 / 2);
        if in_foreign(scx, scy) {
            continue;
        }
        let (ix, iy) = map_screen_pt_to_shot(&shot, (scx, scy)).unwrap_or_else(|| {
            let (fx, fy) = source_to_image(&shot, screen_to_source(&shot, scx, scy));
            (
                (fx.round() as i32).clamp(0, shot.pixels.0.saturating_sub(1) as i32),
                (fy.round() as i32).clamp(0, shot.pixels.1.saturating_sub(1) as i32),
            )
        });
        let rect = map_screen_rect_to_shot(&shot, item.rect).unwrap_or([
            ix.max(0) as u32,
            iy.max(0) as u32,
            item.rect.2.max(4) as u32,
            item.rect.3.max(4) as u32,
        ]);
        let item_hwnd = if item.owner_hwnd != 0 {
            item.owner_hwnd
        } else {
            hwnd
        };
        let item_pid = if item.owner_pid != 0 {
            item.owner_pid
        } else {
            win_pid
        };
        controls_out.push(ControlTarget {
            id: cid,
            image_id: image_id.clone(),
            x: ix,
            y: iy,
            screen_x: scx,
            screen_y: scy,
            target_pid: Some(item_pid),
            rect,
            semantic: Some(SemanticMeta {
                hwnd: item_hwnd,
                runtime_id: item.runtime_id.clone(),
                role: item.role.clone(),
                name: item.name.clone(),
                automation_id: item.automation_id.clone(),
                patterns: item.patterns,
                in_overlay: item.in_overlay,
                disabled: item.disabled,
                checked: item.checked,
                sort: item.sort,
                is_plain_button: item.is_plain_button,
            }),
        });
        let mut line = format!("[{cid}] {}", item.role);
        if !item.name.is_empty() {
            line.push_str(&format!(
                " \"{}\"",
                item.name.replace('\n', " ").replace('"', "'")
            ));
        }
        let mut state_bits = String::new();
        if let Some(val) = item.value.as_deref().filter(|v| !v.is_empty() && *v != item.name) {
            let sv = val.replace('\n', " ").replace('"', "'");
            line.push_str(&format!(" val=\"{sv}\""));
            state_bits.push_str(&format!("val={sv};"));
        }
        if let Some(ch) = item.checked {
            line.push_str(if ch { " [checked]" } else { " [unchecked]" });
            state_bits.push_str(if ch { "checked;" } else { "unchecked;" });
        }
        if let Some(sort_dir) = item.sort {
            line.push_str(&format!(" [sort={sort_dir}]"));
            state_bits.push_str(&format!("sort={sort_dir};"));
        }
        if item.disabled {
            line.push_str(" [disabled]");
            state_bits.push_str("disabled;");
        }
        if item.editable {
            line.push_str(" [editable]");
        }
        if item.in_overlay {
            line.push_str(" [overlay]");
        }
        line.push_str(&format!(" @({ix},{iy}) screen=({scx},{scy})"));
        lines.push(line);
        summaries.push(ElementSummary {
            key: format!("{}|{}|{}", item.role, item.automation_id, item.name),
            label: format!("[{cid}] {} \"{}\"", item.role, item.name.replace('\n', " ")),
            state: state_bits,
        });
        cid += 1;
    }

    let diff = prev_snap
        .and_then(|s| s.last_elements_sig.as_ref())
        .filter(|(prev_h, _)| *prev_h == hwnd)
        .and_then(|(_, prev)| compute_elements_diff(prev, &summaries));

    let overlay_is_non_confirm_popover = report
        .overlay
        .as_ref()
        .is_some_and(|ov| is_non_confirm_popover_overlay(ov.kind, ov.has_confirm));
    let overlay_rect = report.overlay.as_ref().map(|ov| ov.surface_rect);
    let overlay_outside = if overlay_is_non_confirm_popover && !bg {
        report.overlay.as_ref().and_then(|ov| {
            let (hh, hr) = resolve_host_window_rect(hwnd)?;
            let item_rects: Vec<(i32, i32, i32, i32)> = report.items.iter().map(|it| it.rect).collect();
            let mut extra_excluded: Vec<(i32, i32, i32, i32)> = uia::discover_popup_hwnds(hh, hr)
                .into_iter()
                .map(|(_, _, _, r)| r)
                .collect();
            if ov.rect != ov.surface_rect {
                extra_excluded.push(ov.rect);
            }
            let screen_pt = probe_live_outside_point(
                &shot,
                hh,
                hr,
                Some(ov.surface_rect),
                &extra_excluded,
                &item_rects,
                None,
            )?;
            let (ix, iy) = map_screen_pt_to_shot_strict(&shot, screen_pt)?;
            Some((image_id.clone(), ix, iy))
        })
    } else {
        None
    };
    let snap_id = uuid::Uuid::new_v4().to_string();
    let primary_scroll = report
        .scroll
        .as_ref()
        .and_then(|sc| map_screen_rect_to_shot(&shot, sc.rect))
        .map(|r| {
            (
                image_id.clone(),
                (r[0] + r[2] / 2) as i32,
                (r[1] + r[3] / 2) as i32,
            )
        });
    let next_disabled_buttons = Some((
        hwnd,
        merge_disabled_buttons(
            prev_snap
                .and_then(|s| s.last_disabled_buttons.as_ref())
                .filter(|(ph, _)| *ph == hwnd)
                .map(|(_, v)| v.as_slice()),
            &controls_out,
            report.truncated,
        ),
    ));

    let last_focused = report.focused.clone();
    let snap = Snapshot {
        id: snap_id,
        owner: owner.to_string(),
        taken: Instant::now(),
        window: bg.then_some(hwnd),
        max_edge: prev_snap.map(|s| s.max_edge).unwrap_or(1600),
        foreground: if bg {
            None
        } else {
            foreground().ok().flatten().or(Some((hwnd, win_pid)))
        },
        shots: vec![shot],
        invalidated: None,
        background: bg,
        delivered: prev_snap.map(|s| s.delivered.clone()).unwrap_or_default(),
        controls: controls_out,
        overlay_outside,
        overlay_is_non_confirm_popover,
        overlay_rect,
        primary_scroll,
        raw_resize_cache: prev_snap
            .map(|s| s.raw_resize_cache.clone())
            .unwrap_or_default(),
        last_elements_sig: (!summaries.is_empty())
            .then_some((hwnd, summaries))
            .or_else(|| prev_snap.and_then(|s| s.last_elements_sig.clone())),
        last_disabled_buttons: next_disabled_buttons,
        last_focused,
    };
    (snap, lines, diff)
}

#[cfg(windows)]
pub(super) fn apply_minted_elements_to_value(
    val: &mut Value,
    background: bool,
    minted: Snapshot,
    lines: Vec<String>,
    diff: Option<String>,
    state: &mut Option<Snapshot>,
) {
    let sh = &minted.shots[0];
    val["snapshotId"] = json!(minted.id);
    val["imageId"] = json!(sh.image_id);
    val["coordinateSpace"] = json!("image-pixels");
    val["imageWidth"] = json!(sh.pixels.0);
    val["imageHeight"] = json!(sh.pixels.1);
    if let Some(items_arr) = val.get_mut("items").and_then(Value::as_array_mut) {
        for (row, ctrl) in items_arr.iter_mut().zip(minted.controls.iter()) {
            if row.get("id").and_then(Value::as_u64) == Some(ctrl.id as u64) {
                row["x"] = json!(ctrl.rect[0]);
                row["y"] = json!(ctrl.rect[1]);
                row["width"] = json!(ctrl.rect[2]);
                row["height"] = json!(ctrl.rect[3]);
                row["center"] = json!({ "x": ctrl.x, "y": ctrl.y });
            }
        }
    }
    if let Some(ov_obj) = val.get_mut("overlay").and_then(Value::as_object_mut) {
        if let Some(raw_b) = ov_obj.get("bounds").and_then(Value::as_array) {
            if raw_b.len() == 4 {
                let br = (
                    raw_b[0].as_i64().unwrap_or(0) as i32,
                    raw_b[1].as_i64().unwrap_or(0) as i32,
                    raw_b[2].as_i64().unwrap_or(0) as i32,
                    raw_b[3].as_i64().unwrap_or(0) as i32,
                );
                if let Some(mapped) = map_screen_rect_to_shot(sh, br) {
                    ov_obj.insert("bounds".into(), json!(mapped));
                }
            }
        }
        let out_pt = minted.overlay_outside.as_ref().map(|&(_, ox, oy)| (ox, oy));
        let out_val = out_pt.map(|(ox, oy)| json!([ox, oy])).unwrap_or(Value::Null);
        let has_confirm = ov_obj.get("hasConfirm").and_then(Value::as_bool).unwrap_or(false);
        ov_obj.insert("outsidePoint".into(), out_val);
        ov_obj.insert("hint".into(), json!(overlay_action_hint_with_outside(has_confirm, out_pt)));
    }
    if background {
        val["background"] = json!(true);
    }
    if !lines.is_empty() {
        val["elements"] = json!(lines.join("\n"));
        val["elementCount"] = json!(lines.len());
    }
    if let Some(d) = diff {
        val["elementsDiff"] = json!(d);
    }
    *state = Some(minted);
}

/// 控件观察：只读系统控件树，不产生新图、不发送输入。
/// - 当未显式绑定 `snapshotId`/`imageId` 时（含首次调用、Handoff 后 `windowId` 切窗、或带 `filter` 过滤），
///   统一基于本次 `report` 无条件签发全新的轻量 UIA `Snapshot`，确保 `items[*].id`、`elements` 行号与 `state.controls[*].id` 严格 1:1 同步（`J6.1`）。
/// - 当显式传入 `snapshotId`/`imageId` 投影到既有截图坐标系时，同步更新 `snap.controls` 使筛选后的 `id` 与快照控件表一致。
#[cfg(windows)]
pub(super) fn elements(request: &Request, state: &mut Option<Snapshot>, owner: &str, background: bool) -> Result<Value> {
    if background {
        let has_win = request.window_id.is_some()
            || state
                .as_ref()
                .filter(|s| s.owner == owner && s.background)
                .and_then(|s| s.window)
                .is_some();
        background::check_scope(has_win)?;
    }
    let existing = state
        .as_ref()
        .filter(|snap| {
            snap.owner == owner
                && snap.background == background
                && snap.taken.elapsed() <= Duration::from_secs(180)
        })
        .cloned();

    if request.snapshot_id.is_none() && request.image_id.is_none() {
        let window = if background {
            let wid = request
                .window_id
                .or_else(|| existing.as_ref().and_then(|s| s.window))
                .ok_or("Windows 后台控件观察需要指定 windowId")?;
            ensure_window_exists(wid)?;
            privilege::check_window_writable(wid)?;
            wid
        } else {
            let prior_shot = existing
                .as_ref()
                .and_then(|s| action_shot(&s.shots, None).ok());
            let observed_h = existing
                .as_ref()
                .and_then(|s| s.window.or_else(|| s.foreground.map(|(h, _)| h)));
            target_window(prior_shot, request.window_id, request.x, request.y, observed_h)?
        };
        let report = uia::collect(
            window,
            request.depth.unwrap_or(3) as usize,
            request.max_items.unwrap_or(40),
            request.filter.as_deref(),
        )?;
        let occluders = if background {
            Vec::new()
        } else {
            foreign_occluders_above(window)
        };
        let mut val = controls_from_report_with_occluders(window, None, request, &report, &occluders)?;
        if background {
            val["background"] = json!(true);
        }
        let prev_disabled = existing.as_ref().and_then(|s| s.last_disabled_buttons.clone());
        if let Some((mut minted, lines, diff)) = mint_uia_snapshot_with_occluders(
            owner,
            window,
            background,
            &report,
            existing.as_ref(),
            &occluders,
        ) {
            if request.filter.is_some() {
                minted.last_disabled_buttons = prev_disabled;
            }
            apply_minted_elements_to_value(&mut val, background, minted, lines, diff, state);
        }
        return Ok(val);
    }

    let Some(mut snap) = existing.filter(|s| {
        s.invalidated.is_none()
            && request
                .snapshot_id
                .as_ref()
                .is_none_or(|sid| sid == &s.id)
    }) else {
        return Err("指定 snapshotId/imageId 不可用或已失效；省略 snapshotId/imageId 即可直接观察并签发新控件快照".into());
    };
    let shot = action_shot(&snap.shots, request.image_id.as_deref())?.clone();
    let window = if background {
        let wid = request
            .window_id
            .or(snap.window)
            .ok_or("Windows 后台控件观察需要指定 windowId")?;
        ensure_window_exists(wid)?;
        privilege::check_window_writable(wid)?;
        wid
    } else {
        target_window(
            Some(&shot),
            request.window_id,
            request.x,
            request.y,
            snap.foreground.map(|(hwnd, _)| hwnd),
        )?
    };
    let report = uia::collect(
        window,
        request.depth.unwrap_or(3) as usize,
        request.max_items.unwrap_or(40),
        request.filter.as_deref(),
    )?;
    let occluders = if background {
        Vec::new()
    } else {
        foreign_occluders_above(window)
    };
    let mut val = controls_from_report_with_occluders(
        window,
        Some((&snap.id, &shot)),
        request,
        &report,
        &occluders,
    )?;
    if background {
        val["background"] = json!(true);
    }
    let fallback_pid = privilege::window_info_fast(window)
        .map(|w| w.pid)
        .or(shot.surface.pid)
        .unwrap_or(0);
    let in_foreign = |px: i32, py: i32| {
        occluders
            .iter()
            .any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
    };
    let clamp_px = |v: f64, limit: u32| v.round().clamp(0.0, limit as f64) as i64;
    let mut synced_controls = Vec::new();
    let mut cid = 1u32;
    for item in &report.items {
        let (x, y, width, height) = item.rect;
        let (scx, scy) = (x.saturating_add(width / 2), y.saturating_add(height / 2));
        if in_foreign(scx, scy) {
            continue;
        }
        let (left, top) = (shot.surface.x, shot.surface.y);
        let (right, bottom) = (
            left.saturating_add(shot.surface.width as i32),
            top.saturating_add(shot.surface.height as i32),
        );
        let (x0, y0) = (x.max(left), y.max(top));
        let (x1, y1) = (
            x.saturating_add(width).min(right),
            y.saturating_add(height).min(bottom),
        );
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (ix0, iy0) = source_to_image(&shot, screen_to_source(&shot, x0, y0));
        let (ix1, iy1) = source_to_image(&shot, screen_to_source(&shot, x1, y1));
        let (ix, iy) = (clamp_px(ix0, shot.pixels.0), clamp_px(iy0, shot.pixels.1));
        let iw = clamp_px(ix1, shot.pixels.0).saturating_sub(ix);
        let ih = clamp_px(iy1, shot.pixels.1).saturating_sub(iy);
        if iw == 0 || ih == 0 {
            continue;
        }
        let item_hwnd = if item.owner_hwnd != 0 { item.owner_hwnd } else { window };
        let item_pid = if item.owner_pid != 0 { item.owner_pid } else { fallback_pid };
        synced_controls.push(ControlTarget {
            id: cid,
            image_id: shot.image_id.clone(),
            x: (ix + iw / 2) as i32,
            y: (iy + ih / 2) as i32,
            screen_x: scx,
            screen_y: scy,
            target_pid: (item_pid != 0).then_some(item_pid),
            rect: [ix as u32, iy as u32, iw as u32, ih as u32],
            semantic: Some(SemanticMeta {
                hwnd: item_hwnd,
                runtime_id: item.runtime_id.clone(),
                role: item.role.clone(),
                name: item.name.clone(),
                automation_id: item.automation_id.clone(),
                patterns: item.patterns,
                in_overlay: item.in_overlay,
                disabled: item.disabled,
                checked: item.checked,
                sort: item.sort,
                is_plain_button: item.is_plain_button,
            }),
        });
        cid += 1;
    }
    snap.controls = synced_controls;
    snap.overlay_is_non_confirm_popover = report
        .overlay
        .as_ref()
        .is_some_and(|ov| is_non_confirm_popover_overlay(ov.kind, ov.has_confirm));
    snap.overlay_rect = report.overlay.as_ref().map(|ov| ov.surface_rect);
    if request.filter.is_none() {
        let prev_for_win = snap
            .last_disabled_buttons
            .as_ref()
            .filter(|(ph, _)| *ph == window)
            .map(|(_, v)| v.as_slice());
        snap.last_disabled_buttons = Some((
            window,
            merge_disabled_buttons(prev_for_win, &snap.controls, report.truncated),
        ));
    }
    snap.last_focused = report.focused.clone();
    *state = Some(snap);
    Ok(val)
}

/// 控件矩形按调用方要用的坐标系输出：有图就是该图的图片像素（可直接点），没有就是屏幕物理像素。
#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn controls(window: u32, image: Option<(&str, &Shot)>, request: &Request) -> Result<Value> {
    let report = uia::collect(
        window,
        request.depth.unwrap_or(3) as usize,
        request.max_items.unwrap_or(40),
        request.filter.as_deref(),
    )?;
    controls_from_report(window, image, request, &report, false)
}

#[cfg(windows)]
pub(super) fn controls_from_report(
    window: u32,
    image: Option<(&str, &Shot)>,
    request: &Request,
    report: &uia::Report,
    bg: bool,
) -> Result<Value> {
    let occluders = if bg {
        Vec::new()
    } else {
        foreign_occluders_above(window)
    };
    controls_from_report_with_occluders(window, image, request, report, &occluders)
}

#[cfg(windows)]
pub(super) fn controls_from_report_with_occluders(
    window: u32,
    image: Option<(&str, &Shot)>,
    _request: &Request,
    report: &uia::Report,
    occluders: &[(i32, i32, i32, i32)],
) -> Result<Value> {
    let in_foreign = |px: i32, py: i32| {
        occluders.iter().any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
    };
    let clamp = |v: f64, limit: u32| v.round().clamp(0.0, limit as f64) as i64;
    let mut items = Vec::new();
    let mut next_id = 1u32;
    for item in &report.items {
        let (x, y, width, height) = item.rect;
        let (scx, scy) = (x.saturating_add(width / 2), y.saturating_add(height / 2));
        if in_foreign(scx, scy) {
            continue;
        }
        let rect = match image {
            Some((_, shot)) => {
                // 只报告这张图里真的看得见的范围：屏幕外和被遮挡的控件不能按它点击。
                let (left, top) = (shot.surface.x, shot.surface.y);
                let (right, bottom) = (left.saturating_add(shot.surface.width as i32), top.saturating_add(shot.surface.height as i32));
                let (x0, y0) = (x.max(left), y.max(top));
                let (x1, y1) = (x.saturating_add(width).min(right), y.saturating_add(height).min(bottom));
                if x1 <= x0 || y1 <= y0 { continue; }
                let (ix0, iy0) = source_to_image(shot, screen_to_source(shot, x0, y0));
                let (ix1, iy1) = source_to_image(shot, screen_to_source(shot, x1, y1));
                let (ix, iy) = (clamp(ix0, shot.pixels.0), clamp(iy0, shot.pixels.1));
                let iw = clamp(ix1, shot.pixels.0).saturating_sub(ix);
                let ih = clamp(iy1, shot.pixels.1).saturating_sub(iy);
                if iw == 0 || ih == 0 { continue; }
                (ix, iy, iw, ih)
            }
            None => (x as i64, y as i64, width as i64, height as i64),
        };
        let (ix, iy, iw, ih) = rect;
        let cid = next_id;
        next_id += 1;
        let mut row = json!({
            "id": cid,
            "role": item.role, "kind": item.kind.0, "name": item.name, "automationId": item.automation_id,
            "x": ix, "y": iy, "width": iw, "height": ih,
            "center": { "x": ix + iw / 2, "y": iy + ih / 2 },
            "screen": { "x": x, "y": y, "width": width, "height": height }, "depth": item.depth,
        });
        if item.disabled { row["disabled"] = json!(true); }
        if item.editable { row["editable"] = json!(true); }
        if let Some(ch) = item.checked { row["checked"] = json!(ch); }
        if let Some(sort_dir) = item.sort { row["sort"] = json!(sort_dir); }
        if let Some(ref val) = item.value { row["value"] = json!(val); }
        if let Some((pct, view)) = item.scroll.filter(|&(_, view)| should_emit_item_scroll_badge(item.rect, view)) {
            row["scroll"] = json!({"percent": pct.round(), "viewSize": view.round()});
        }
        if item.in_overlay { row["inOverlay"] = json!(true); }
        items.push(row);
    }
    let (app, title) = window_label(window).unzip();
    let empty = items.is_empty();
    let mut result = json!({
        "windowId": window, "app": app, "title": title,
        "items": items, "truncated": report.truncated, "truncatedBy": report.truncated_by,
        "visited": report.visited, "elapsedMs": report.elapsed_ms,
    });
    if let Some(ref ov) = report.overlay {
        let bounds = match image {
            Some((_, shot)) => map_screen_rect_to_shot(shot, ov.rect)
                .map(|b| json!(b))
                .unwrap_or_else(|| json!([ov.rect.0, ov.rect.1, ov.rect.2, ov.rect.3])),
            None => json!([ov.rect.0, ov.rect.1, ov.rect.2, ov.rect.3]),
        };
        result["overlay"] = json!({
            "windowId": ov.window_id.unwrap_or(window),
            "bounds": bounds.clone(),
            "rect": bounds,
            "kind": ov.kind, "hasConfirm": ov.has_confirm,
            "outsidePoint": Value::Null,
            "hint": overlay_action_hint(ov.has_confirm),
        });
    }
    if let Some(ref sc) = report.scroll {
        result["scrollHint"] = json!(format_scroll_hint(sc.percent, sc.view_size));
    }
    let truncation = "truncatedBy 说明触到哪个上限：itemLimit 用 filter 或加大 maxItems，visitLimit/deadline 用 windowId 或 x/y 缩小目标，queryFailed 表示有子树读取失败、列表不完整。";
    match image {
        Some((snapshot_id, shot)) => {
            result["snapshotId"] = json!(snapshot_id);
            result["imageId"] = json!(shot.image_id);
            result["coordinateSpace"] = json!("image-pixels");
            result["note"] = json!(format!("坐标是 imageId 图片像素，可直接传 id 或 x/y 给 jianlai_act；沿用这张快照、不产生新图，点击不激活窗口；窗口被移动或布局改变后图片像素失效，先 jianlai_view 重新观察。{truncation}"));
        }
        None => {
            result["snapshotId"] = Value::Null;
            result["imageId"] = Value::Null;
            result["coordinateSpace"] = json!("screen-pixels");
            result["note"] = json!(format!("x/y/width/height/center 是屏幕物理像素；若返回含 snapshotId 可直接按控件 id 调用 jianlai_act，也可传 coordinateSpace=screen 直接操作。{truncation}"));
        }
    }
    if empty {
        result["hint"] = json!("没有带名称的可见控件：加大 depth、去掉 filter，或该界面是自绘/未开辅助功能（Chrome/Electron 常只到文档层），改用截图定位");
    }
    Ok(result)
}

#[cfg(target_os = "macos")]
pub(super) fn elements(request: &Request, state: &mut Option<Snapshot>, owner: &str, background: bool) -> Result<Value> {
    if background {
        return Err("控件观察（AXUIElement）仅支持普通桌面；后台模式仍按截图定位".into());
    }
    let snap = state.as_ref().filter(|snap| snap.owner == owner && !snap.background
        && snap.taken.elapsed() <= Duration::from_secs(180));
    let image = match snap {
        Some(s) => Some((s.id.as_str(), action_shot(&s.shots, request.image_id.as_deref())?)),
        None => None,
    };
    let (wid, pid, app, title) = if let Some(id) = request.window_id {
        let w = window(id)?;
        (id, w.pid().map_err(err)?, w.app_name().ok(), w.title().ok())
    } else if let Some((id, pid)) = snap.and_then(|s| s.foreground).or_else(|| real_foreground().ok().flatten()) {
        let (app, title) = window_label(id).unzip();
        (id, pid, app, title)
    } else {
        return Err("未找到可观察的目标窗口".into());
    };
    let ax_items = background::mac_collect_ax(
        pid,
        request.depth.unwrap_or(5) as usize,
        request.max_items.unwrap_or(40),
        request.filter.as_deref(),
    )?;
    let mut items = Vec::new();
    for (idx, item) in ax_items.into_iter().enumerate() {
        let (x, y, w, h) = item.rect;
        let (ix, iy, iw, ih) = match image {
            Some((_, shot)) => {
                let Some(r) = map_screen_rect_to_shot(shot, item.rect) else { continue; };
                (r[0] as i64, r[1] as i64, r[2] as i64, r[3] as i64)
            }
            None => (x as i64, y as i64, w as i64, h as i64),
        };
        let mut row = json!({
            "id": idx + 1,
            "role": item.role, "name": item.name,
            "x": ix, "y": iy, "width": iw, "height": ih,
            "center": { "x": ix + iw / 2, "y": iy + ih / 2 },
            "screen": { "x": x, "y": y, "width": w, "height": h }, "depth": item.depth,
        });
        if item.disabled { row["disabled"] = json!(true); }
        if item.editable { row["editable"] = json!(true); }
        if let Some(val) = item.value { row["value"] = json!(val); }
        items.push(row);
    }
    Ok(json!({
        "windowId": wid, "app": app, "title": title, "items": items,
        "snapshotId": image.map(|(sid, _)| sid),
        "imageId": image.map(|(_, s)| s.image_id.as_str()),
        "coordinateSpace": if image.is_some() { "image-pixels" } else { "screen-pixels" },
    }))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn elements(_: &Request, _: &mut Option<Snapshot>, _: &str, _: bool) -> Result<Value> {
    Err("控件观察目前支持 Windows (UIAutomation) 与 macOS (AXUIElement)；其它平台仍按截图定位".into())
}

pub(super) fn compute_post_action_delta(
    pre_fg: Option<(u32, u32)>,
    after_fg: Option<(u32, u32)>,
    pre_seen: Option<&xcap::image::RgbaImage>,
    after_seen: Option<&xcap::image::RgbaImage>,
    focus: Option<Value>,
    elements_changed: bool,
) -> Value {
    let window_changed = pre_fg != after_fg;
    let mut changed_count = 0usize;
    let mut changed_region: Option<[u32; 4]> = None;
    let mut pixels_changed = false;
    if let (Some(before), Some(after)) = (pre_seen, after_seen) {
        if let Some(tiles) = changed_tiles(before, after, None) {
            let (w, h) = after.dimensions();
            let cols = w.div_ceil(32) as usize;
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
            for (idx, changed) in tiles.iter().enumerate() {
                if *changed {
                    changed_count += 1;
                    let col = (idx % cols) as u32;
                    let row = (idx / cols) as u32;
                    x0 = x0.min(col * 32);
                    y0 = y0.min(row * 32);
                    x1 = x1.max(((col + 1) * 32).min(w));
                    y1 = y1.max(((row + 1) * 32).min(h));
                }
            }
            if changed_count > 0 && x1 > x0 && y1 > y0 {
                pixels_changed = true;
                changed_region = Some([x0, y0, x1 - x0, y1 - y0]);
            }
        } else {
            // Dimensions changed between frames -> treat as visual change.
            pixels_changed = true;
        }
    }
    let mut delta = json!({
        "changed": pixels_changed || window_changed || elements_changed,
        "changedTiles": changed_count,
        "windowChanged": window_changed,
    });
    if elements_changed && !pixels_changed {
        delta["elementsChanged"] = json!(true);
    }
    if let Some(region) = changed_region {
        delta["changedRegion"] = json!(region);
    }
    if let Some(f) = focus {
        delta["focus"] = f;
    }
    delta
}

/// #49 P2-1: Denoises DirectUI top-level window focus (`role="窗口"/"window"` && `!editable`)
/// so models are never misled into thinking clicking inside WeCom/WeChat/Qt canvas failed to focus.
#[cfg(windows)]
pub(super) fn format_focus_delta(f: &uia::FocusedInfo) -> Value {
    if f.is_top_level_window && !f.editable {
        return json!({
            "role": f.role,
            "name": f.name,
            "directUiTopLevel": true,
            "note": "自绘顶层窗口，无法通过 UIA 判断内部子输入区焦点",
        });
    }
    let mut obj = json!({
        "role": f.role,
        "name": f.name,
        "editable": f.editable,
    });
    if let Some(ref val) = f.value {
        obj["value"] = json!(val);
    }
    obj
}

// Compare a short, unmasked value only on the same UIA runtime ID.
#[cfg(windows)]
pub(super) fn input_readback(action: &Action, focus: &uia::FocusedInfo) -> Option<bool> {
    if action.action != "type" || action.clear != Some(true) || !focus.editable || focus.runtime_id.is_empty()
        || action.semantic_target.as_ref()?.runtime_id != focus.runtime_id
    {
        return None;
    }
    let actual = focus.value.as_deref()?;
    let text = action.text.as_deref()?;
    if text.is_empty() || text.trim() != text || actual == "***" || actual.chars().count() >= 240
        || text.chars().count() >= 240 || text.contains(['\n', '\r'])
    {
        return None;
    }
    Some(actual == text)
}

// Keep all current numbers and labels. Drop only duplicate coordinates
// when every control still has the same identity and number.
#[cfg(windows)]
fn compact_stable_controls(previous: &[ElementSummary], current: &[ElementSummary], lines: &mut [String]) {
    if current.len() < 8 || current.len() != lines.len() || previous.len() != current.len()
        || !previous.iter().zip(current).all(|(a,b)| a.key == b.key && a.label == b.label)
    {
        return;
    }
    for ((old, now), line) in previous.iter().zip(current).zip(lines) {
        if old.state == now.state {
            if let Some(at) = line.rfind(" @(") {
                line.truncate(at);
            }
        }
    }
}

#[cfg(all(windows, test))]
#[test]
fn automation_compact_feedback_keeps_changed_controls_and_reordered_lists() {
    let mut previous: Vec<_> = (1..=10).map(|id| ElementSummary {
        key: format!("checkbox|c{id}"),
        label: format!("[{id}] checkbox Option{id}"),
        state: "unchecked".into(),
    }).collect();
    let mut current = previous.clone();
    current[4].state = "checked".into();
    let full: Vec<_> = current.iter()
        .map(|item| format!("{} [{}] @(19,20) screen=(100,200)", item.label, item.state))
        .collect();
    let mut lines = full.clone();
    compact_stable_controls(&previous, &current, &mut lines);
    assert_eq!(lines[4], full[4]);
    assert_eq!(lines[0], "[1] checkbox Option1 [unchecked]");
    assert!(lines.iter().zip(&current).all(|(line, item)| line.starts_with(&item.label)));
    previous.swap(2, 3);
    let mut reordered = full.clone();
    compact_stable_controls(&previous, &current, &mut reordered);
    assert_eq!(reordered, full);
}

/// Wave B2 + J6.1 Text-First `feedback: "elements" | "auto"`: skips screenshot capture/encode,
/// mints an actionable UIA-backed `Snapshot` (`snapshotId` + `imageId`), and returns fresh
/// structured UIA/AX controls + compact `elementsDiff` + overlay/scroll hints directly.
pub(super) fn attach_elements_feedback(
    owner: &str,
    target_hwnd: Option<u32>,
    state: &mut Option<Snapshot>,
    result: &mut Value,
    auto_actions: Option<&[Action]>,
) {
    #[cfg(not(windows))]
    if auto_actions.is_some() { return; }
    #[cfg(windows)]
    {
        let bg = background::active();
        let hwnd = target_hwnd.or_else(|| {
            if bg {
                None
            } else {
                foreground().ok().flatten().map(|(h, _)| h)
            }
        });
        let Some(hwnd) = hwnd else { return };
        if auto_actions.is_some() {
            uia::invalidate_cache();
        }
        let deadline = auto_actions.map(|_| Instant::now() + Duration::from_millis(180));
        let Ok(report) = uia::start_fast(hwnd, DEFAULT_FAST_UIA_MAX_ITEMS, None)
            .and_then(|p| p.wait_before(deadline)) else { return };
        if let Some(actions) = auto_actions {
            if report.truncated || report.overlay.is_some() || report.items.is_empty()
                || (!bg && foreground().ok().flatten().map(|(h,_)| h) != Some(hwnd))
                || actions.iter().any(|a| a.action == "type" && a.evidence != Some("control_readback")
                    && report.focused.as_ref().and_then(|f| input_readback(a, f)) != Some(true))
            {
                return;
            }
        }
        if let Some((minted, mut lines, diff)) = mint_uia_snapshot(owner, hwnd, bg, &report, state.as_ref()) {
            if let Some(actions) = auto_actions {
                if actions.iter().any(|a| a.action == "click" && !feedback::verified_click(a, &minted))
                    || feedback::has_busy_control(&minted)
                    || lines.is_empty() || minted.controls.is_empty()
                    || (!bg && minted.foreground.map(|(h, _)| h) != Some(hwnd))
                {
                    return;
                }
                if let Some(prev) = state.as_ref() {
                    let same_layout = prev.controls.len() == minted.controls.len()
                        && prev.controls.iter().zip(&minted.controls).all(|(a, b)| {
                            (a.id, a.x, a.y, a.screen_x, a.screen_y) == (b.id, b.x, b.y, b.screen_x, b.screen_y)
                        });
                    if let (Some((old_h, old)), Some((new_h, new))) =
                        (prev.last_elements_sig.as_ref(), minted.last_elements_sig.as_ref())
                    {
                        if same_layout && old_h == new_h {
                            compact_stable_controls(old, new, &mut lines);
                        }
                    }
                }
            }
            result["snapshotId"] = json!(minted.id);
            result["windowId"] = json!(hwnd);
            result["coordinateSpace"] = json!("image-pixels");
            if let Some(sh) = minted.shots.first() {
                result["imageId"] = json!(sh.image_id);
                result["imageWidth"] = json!(sh.pixels.0);
                result["imageHeight"] = json!(sh.pixels.1);
            }
            if !lines.is_empty() {
                result["elements"] = json!(lines.join("\n"));
                result["elementCount"] = json!(lines.len());
            }
            if let Some(d) = diff {
                result["elementsDiff"] = json!(d);
            }
            *state = Some(minted);
        } else if auto_actions.is_some() {
            return;
        } else if let Some(snap) = state.as_mut() {
            snap.last_focused = report.focused.clone();
            result["coordinateSpace"] = json!("image-pixels");
        }
        let has_ov = report.overlay.is_some();
        if has_ov {
            LAST_OBSERVED_OVERLAY_HWND.store(hwnd, Ordering::Release);
        } else if LAST_OBSERVED_OVERLAY_HWND.load(Ordering::Acquire) == hwnd {
            LAST_OBSERVED_OVERLAY_HWND.store(0, Ordering::Release);
        }
        if let Some(ref ov) = report.overlay {
            let bounds = state
                .as_ref()
                .and_then(|s| s.shots.first())
                .and_then(|sh| map_screen_rect_to_shot(sh, ov.rect))
                .map(|b| json!(b))
                .unwrap_or_else(|| json!([ov.rect.0, ov.rect.1, ov.rect.2, ov.rect.3]));
            let out_pt = state
                .as_ref()
                .and_then(|s| s.overlay_outside.as_ref())
                .map(|&(_, ox, oy)| (ox, oy));
            let out_val = out_pt.map(|(ox, oy)| json!([ox, oy])).unwrap_or(Value::Null);
            result["overlay"] = json!({
                "windowId": ov.window_id.unwrap_or(hwnd),
                "bounds": bounds.clone(),
                "rect": bounds,
                "kind": ov.kind,
                "hasConfirm": ov.has_confirm,
                "outsidePoint": out_val,
                "hint": overlay_action_hint_with_outside(ov.has_confirm, out_pt),
            });
        }
        if let Some(ref sc) = report.scroll {
            result["scrollHint"] = json!(format_scroll_hint(sc.percent, sc.view_size));
        }
        result["feedbackMode"] = json!("elements");
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (owner, state);
        let pid = target_hwnd
            .and_then(|id| window(id).ok().and_then(|w| w.pid().ok()))
            .or_else(|| real_foreground().ok().flatten().map(|(_, p)| p));
        if let Some(pid) = pid {
            if let Ok(ax_items) = background::mac_collect_ax(pid, 6, 60, None) {
                let lines: Vec<String> = ax_items
                    .iter()
                    .enumerate()
                    .map(|(i, it)| format!("[{}] {} \"{}\"", i + 1, it.role, it.name))
                    .collect();
                if !lines.is_empty() {
                    result["elements"] = json!(lines.join("\n"));
                    result["elementCount"] = json!(lines.len());
                }
                result["feedbackMode"] = json!("elements");
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (owner, target_hwnd, state, result);
    }
}

