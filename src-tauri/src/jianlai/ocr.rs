//! Local Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) fallback for self-drawn / DirectUI /
//! WeChat canvas / non-accessible Electron regions where UIA returns too few controls inside the
//! target window's client body. Runs on a dedicated MTA worker with:
//! - `sync_channel(1)` + worker-ready handshake (zero cold-start "busy" race)
//! - Negative caching when no Windows OCR language pack is installed
//! - Event-driven `AsyncOperationCompletedHandler` + `Condvar` wakeup (zero `sleep(4ms)` tail jitter)
//!   with cooperative `IAsyncOperation::Cancel()` on timeout or user/MCP cancellation (`J8, J9.4`)
//! - Horizontal gap phrase splitting (`gap > 1.4 * word_height`) so horizontal toolbars split cleanly.
use std::{
    future::{Future, IntoFuture},
    pin::pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    task::{Context, RawWaker, RawWakerVTable, Waker},
    time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
};
use xcap::image::RgbaImage;

pub(super) const DEFAULT_OCR_TIMEOUT: Duration = Duration::from_millis(180);
#[allow(dead_code)]
pub(super) const POST_ACT_OCR_TIMEOUT: Duration = Duration::from_millis(160);
pub(super) const COLD_START_OCR_GRACE: Duration = Duration::from_millis(650);
pub(super) const MAX_DIRECTUI_OCR_EDGE: u32 = 1280;
const MAX_OCR_ITEMS: usize = 48;
const WORKER_READY_TIMEOUT: Duration = Duration::from_millis(450);

/// Computes the target `(dst_w, dst_h, scale_x_back, scale_y_back)` for downscaling oversized
/// HiDPI DirectUI OCR crops to `<= max_edge` while preserving aspect ratio and exact coordinate back-mapping.
#[inline]
pub(super) fn compute_ocr_downscale_dims(w: u32, h: u32, max_edge: u32) -> (u32, u32, f64, f64) {
    if max_edge == 0 || (w <= max_edge && h <= max_edge) {
        return (w, h, 1.0, 1.0);
    }
    let scale = max_edge as f64 / w.max(h) as f64;
    let nw = (w as f64 * scale).round().max(16.0) as u32;
    let nh = (h as f64 * scale).round().max(16.0) as u32;
    (nw, nh, w as f64 / nw as f64, h as f64 / nh as f64)
}

/// Returns the effective OCR recognition timeout: grants a one-time cold-start grace up to
/// `COLD_START_OCR_GRACE` (`650ms`) until WinRT `OcrEngine` completes its very first recognition
/// (loading Windows' language dictionary model), then restores the tight per-frame `requested` budget.
#[inline]
pub(super) fn effective_ocr_timeout(requested: Duration, first_recognition_done: bool) -> Duration {
    if requested.is_zero() || first_recognition_done {
        requested
    } else {
        requested.max(COLD_START_OCR_GRACE)
    }
}

/// Formats a detected visual icon's display body as `图标(<shape>)` when a high-confidence geometric
/// shape hint was recognized, or bare `图标` whenever uncertain.
#[inline]
pub(super) fn format_icon_label(shape: Option<&'static str>) -> String {
    match shape {
        Some(hint) => format!("图标({hint})"),
        None => "图标".to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OcrItem {
    pub text: String,
    /// Bounding rectangle in the input image's pixel coordinates: `[x, y, width, height]`.
    pub rect: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VisualIconGlyph {
    /// Bounding rectangle in the input crop's `1x` image-pixel coordinates: `[x, y, width, height]`.
    pub rect: [u32; 4],
    /// Clickable center `(cx, cy)` in the input crop's `1x` image-pixel coordinates.
    pub center: (u32, u32),
}

const MAX_VISUAL_ICON_CANDIDATES: usize = 24;

#[inline]
pub(super) fn is_icon_mask_leaf_rect([_, _, ew, eh]: [u32; 4], crop_w: u32, crop_h: u32) -> bool {
    ew > 0
        && eh > 0
        && !(ew.saturating_mul(4) >= crop_w.saturating_mul(3)
            && eh.saturating_mul(4) >= crop_h.saturating_mul(3))
        && ((eh <= 56 && !(ew > 220 && eh > 44)) || (ew <= 140 && eh <= 120))
}

/// Returns `true` when a UIA `LocalizedControlType` (zh-CN or en-US) represents a structural
/// container (`文档`, `窗格`, `组`, `列表`, `树`, `表格`, `窗口`, `滚动条`, `菜单`, `工具栏`, `自定义`,
/// `Document`, `Pane`, `Group`, `List`, `Tree`, `Table`, `Window`, `Custom`, etc.) that hosts child
/// content and MUST NEVER mask OCR text or visual icon glyphs inside its bounding rectangle.
pub(super) fn is_uia_container_role(role: &str) -> bool {
    let r = role.trim();
    if r.is_empty() {
        return false;
    }
    if matches!(
        r,
        "文档"
            | "窗格"
            | "组"
            | "列表"
            | "树"
            | "表格"
            | "数据网格"
            | "窗口"
            | "滚动条"
            | "菜单"
            | "菜单栏"
            | "工具栏"
            | "自定义"
            | "标题栏"
            | "状态栏"
            | "选项卡"
            | "标头"
            | "区域"
            | "对话框"
    ) {
        return true;
    }
    let low = r.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "document"
            | "pane"
            | "group"
            | "list"
            | "tree"
            | "table"
            | "data grid"
            | "datagrid"
            | "window"
            | "scroll bar"
            | "scrollbar"
            | "menu"
            | "menu bar"
            | "menubar"
            | "tool bar"
            | "toolbar"
            | "custom"
            | "title bar"
            | "titlebar"
            | "status bar"
            | "statusbar"
            | "tab"
            | "header"
            | "region"
            | "dialog"
            | "alertdialog"
            | "main"
            | "navigation"
            | "banner"
            | "contentinfo"
            | "complementary"
            | "form"
            | "application"
            | "article"
            | "section"
    )
}

/// Role-aware leaf-UIA masking predicate:
/// - Container roles (`文档`, `窗格`, `组`, `列表`, `Document`, `Pane`, `Group`, `List`, etc.)
///   ALWAYS return `false` so they never suppress OCR text or visual icons inside them.
/// - Real leaf controls (`按钮`, `选项`, `链接`, `复选框`, `单选`, `标签`, `文本`, `编辑`, etc.)
///   return `true` only when their bounding rect is leaf-sized (`is_icon_mask_leaf_rect`) and
///   covers `< 25%` of the image/crop area.
#[inline]
pub(super) fn is_uia_leaf_for_masking(
    role: &str,
    rect: [u32; 4],
    img_w: u32,
    img_h: u32,
) -> bool {
    if is_uia_container_role(role) {
        return false;
    }
    let [_, _, ew, eh] = rect;
    let img_area = (img_w as u64).saturating_mul(img_h as u64);
    let el_area = (ew as u64).saturating_mul(eh as u64);
    if img_area > 0 && el_area.saturating_mul(4) >= img_area {
        return false;
    }
    is_icon_mask_leaf_rect(rect, img_w, img_h)
}

#[inline]
fn median9_u8(mut v: [u8; 9], len: usize) -> u8 {
    for i in 1..len {
        let key = v[i];
        let mut j = i;
        while j > 0 && v[j - 1] > key {
            v[j] = v[j - 1];
            j -= 1;
        }
        v[j] = key;
    }
    v[len / 2]
}

/// Fast (`<5ms`), 100% app-agnostic pure-Rust visual icon glyph detector for self-drawn toolbars
/// and sidebars (WeChat, Feishu, Figma, Photoshop, Blender, WPS, TradingView, etc.):
/// 1. Computes robust `16×16` local background `(luma, R, G, B)` via `3×3` neighborhood tile medians;
/// 2. Extracts foreground ink components outside `existing_rects` (`UIA` + `OCR`), discarding long
///    structural borders/dividers (`>44px`) before merging multi-stroke icon parts within `<=5px` gap
///    (while letting missed text phrases naturally merge past `42px` width so text lines self-reject!);
/// 3. Requires `11..=42` px icon bounds (`aspect 0.35..=2.8`, or `⋯`/`⋮` ellipsis aligned with a sibling),
///    non-photographic ink transparency/palette, and a `>=5px` quiet uniform background border (`<10%`
///    foreground pixels and low luma variance — rejecting photo/meme interiors like cat/panda memes);
/// 4. Keeps toolbar/sidebar icons with horizontal (`|cy1 - cy2| <= 6px`, spacing `14..=105px`) or
///    vertical (`|cx1 - cx2| <= 6px`, spacing `14..=120px`) sibling alignment, capped at `<= 24`.
pub(super) fn detect_visual_icon_glyphs(
    crop: &RgbaImage,
    existing_rects: &[[u32; 4]],
    max_icons: usize,
) -> Vec<VisualIconGlyph> {
    let (w, h) = crop.dimensions();
    let cap = max_icons.min(MAX_VISUAL_ICON_CANDIDATES);
    if w < 48 || h < 48 || cap == 0 {
        return Vec::new();
    }
    let wu = w as usize;
    let hu = h as usize;
    let total_px = wu * hu;
    let raw = crop.as_raw();

    const TILE: usize = 16;
    let tcols = wu.div_ceil(TILE);
    let trows = hu.div_ceil(TILE);
    let tcount = tcols * trows;

    // Fast Pass 1 (`4×4` strided sampling = 16× fewer pixels): estimate per-tile mean `(luma, R, G, B)`.
    let mut mean_l = vec![0u8; tcount];
    let mut mean_r = vec![0u8; tcount];
    let mut mean_g = vec![0u8; tcount];
    let mut mean_b = vec![0u8; tcount];
    for tr in 0..trows {
        let y0 = tr * TILE;
        let y1 = (y0 + TILE).min(hu);
        for tc in 0..tcols {
            let x0 = tc * TILE;
            let x1 = (x0 + TILE).min(wu);
            let mut sl = 0u32;
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut cnt = 0u32;
            let mut sy = y0 + 1;
            if sy >= y1 {
                sy = y0;
            }
            while sy < y1 {
                let rbase = sy * wu;
                let mut sx = x0 + 1;
                if sx >= x1 {
                    sx = x0;
                }
                while sx < x1 {
                    let off = (rbase + sx) * 4;
                    let r = raw[off] as u32;
                    let g = raw[off + 1] as u32;
                    let b = raw[off + 2] as u32;
                    sl += (77 * r + 150 * g + 29 * b) >> 8;
                    sr += r;
                    sg += g;
                    sb += b;
                    cnt += 1;
                    sx += 4;
                }
                sy += 4;
            }
            let c = cnt.max(1);
            let ti = tr * tcols + tc;
            mean_l[ti] = (sl / c) as u8;
            mean_r[ti] = (sr / c) as u8;
            mean_g[ti] = (sg / c) as u8;
            mean_b[ti] = (sb / c) as u8;
        }
    }

    // 3×3 neighborhood median per tile so an icon filling much of one 16×16 cell never skews bg.
    let mut bg_l = vec![0u8; tcount];
    let mut bg_r = vec![0u8; tcount];
    let mut bg_g = vec![0u8; tcount];
    let mut bg_b = vec![0u8; tcount];
    for tr in 0..trows {
        let r0 = tr.saturating_sub(1);
        let r1 = (tr + 2).min(trows);
        for tc in 0..tcols {
            let c0 = tc.saturating_sub(1);
            let c1 = (tc + 2).min(tcols);
            let mut nl = [0u8; 9];
            let mut nr = [0u8; 9];
            let mut ng = [0u8; 9];
            let mut nb = [0u8; 9];
            let mut k = 0usize;
            for rr in r0..r1 {
                for cc in c0..c1 {
                    let idx = rr * tcols + cc;
                    nl[k] = mean_l[idx];
                    nr[k] = mean_r[idx];
                    ng[k] = mean_g[idx];
                    nb[k] = mean_b[idx];
                    k += 1;
                }
            }
            let out_idx = tr * tcols + tc;
            bg_l[out_idx] = median9_u8(nl, k);
            bg_r[out_idx] = median9_u8(nr, k);
            bg_g[out_idx] = median9_u8(ng, k);
            bg_b[out_idx] = median9_u8(nb, k);
        }
    }

    // Filter out large container boxes (e.g. full-window DirectUI root `Pane`/`Window`, `Document`,
    // `Group`, or multi-line chat `Edit` containers) so they NEVER blank out the entire client area!
    let leaf_existing: Vec<[u32; 4]> = existing_rects
        .iter()
        .copied()
        .filter(|&r| is_icon_mask_leaf_rect(r, w, h))
        .collect();

    // `fg` values: 0 = background, 1 = unvisited ink, 2 = masked/visited, 3 = visited ink.
    let mut fg = vec![0u8; total_px];
    for &[ex, ey, ew, eh] in &leaf_existing {
        let x0 = ex.saturating_sub(3).min(w) as usize;
        let y0 = ey.saturating_sub(3).min(h) as usize;
        let x1 = ex.saturating_add(ew).saturating_add(3).min(w) as usize;
        let y1 = ey.saturating_add(eh).saturating_add(3).min(h) as usize;
        for my in y0..y1 {
            let base = my * wu;
            fg[base + x0..base + x1].fill(2);
        }
    }

    // Single fused pass computing `luma` + `fg` + per-tile ink density (`tile_fg_cnt`).
    // Bind primitive slices (`&[u8]` / `&mut [u8]`) so even `opt-level = 0` emits direct MIR indexing
    // with zero `<Vec as Index>` or `Zip::next` function-call overhead (`<5ms` in debug, `<0.6ms` release)!
    let mut luma = vec![0u8; total_px];
    let mut tile_fg_cnt = vec![0u16; tcount];
    {
        let fg_s = fg.as_mut_slice();
        let luma_s = luma.as_mut_slice();
        let tfg_s = tile_fg_cnt.as_mut_slice();
        let bgl_s = bg_l.as_slice();
        let bgr_s = bg_r.as_slice();
        let bgg_s = bg_g.as_slice();
        let bgb_s = bg_b.as_slice();

        let mut py = 0usize;
        while py < hu {
            let tr_base = (py >> 4) * tcols;
            let row_px = py * wu;
            let mut tc = 0usize;
            while tc < tcols {
                let ti = tr_base + tc;
                let tl = bgl_s[ti];
                let tr_c = bgr_s[ti];
                let tg_c = bgg_s[ti];
                let tb_c = bgb_s[ti];
                let x_start = tc << 4;
                let x_end = (x_start + 16).min(wu);
                let mut tfg = 0u16;
                let mut px = x_start;
                while px < x_end {
                    let p = row_px + px;
                    let off = p << 2;
                    let r = raw[off];
                    let g = raw[off + 1];
                    let b = raw[off + 2];
                    let lum = ((77 * (r as u32) + 150 * (g as u32) + 29 * (b as u32)) >> 8) as u8;
                    luma_s[p] = lum;
                    if fg_s[p] == 0 {
                        let dl = if lum >= tl { lum - tl } else { tl - lum };
                        let dr = if r >= tr_c { r - tr_c } else { tr_c - r };
                        let dg = if g >= tg_c { g - tg_c } else { tg_c - g };
                        let db = if b >= tb_c { b - tb_c } else { tb_c - b };
                        let dc = if dr >= dg {
                            if dr >= db { dr } else { db }
                        } else if dg >= db {
                            dg
                        } else {
                            db
                        };
                        if dl >= 26 || dc >= 38 {
                            fg_s[p] = 1;
                            tfg += 1;
                        }
                    }
                    px += 1;
                }
                tfg_s[ti] += tfg;
                tc += 1;
            }
            py += 1;
        }
    }

    // Pre-mask dense photo/meme interior tiles (`>= 3` tiles in 3×3 block with `>= 196/256` ink)
    // so flood-fill skips large noisy photo interiors in O(1) per tile!
    for tr in 0..trows {
        for tc in 0..tcols {
            let ti = tr * tcols + tc;
            if tile_fg_cnt[ti] < 196 {
                continue;
            }
            let r0 = tr.saturating_sub(1);
            let r1 = (tr + 2).min(trows);
            let c0 = tc.saturating_sub(1);
            let c1 = (tc + 2).min(tcols);
            let mut dense_neighbors = 0u32;
            for rr in r0..r1 {
                for cc in c0..c1 {
                    if tile_fg_cnt[rr * tcols + cc] >= 180 {
                        dense_neighbors += 1;
                    }
                }
            }
            if dense_neighbors >= 3 {
                let y0 = tr * TILE;
                let y1 = (y0 + TILE).min(hu);
                let x0 = tc * TILE;
                let x1 = (x0 + TILE).min(wu);
                for my in y0..y1 {
                    let rbase = my * wu;
                    for f_cell in &mut fg[rbase + x0..rbase + x1] {
                        if *f_cell == 1 {
                            *f_cell = 2;
                        }
                    }
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct RawBox {
        x0: u32,
        y0: u32,
        x1: u32, // inclusive
        y1: u32, // inclusive
        ink: u32,
        active: bool,
    }

    let mut comps: Vec<RawBox> = Vec::with_capacity(128);
    let mut stack: Vec<u32> = Vec::with_capacity(256);

        let fg_s = fg.as_mut_slice();
        let stack_s = &mut stack;
        for sy in 0..h {
            let row_start = (sy as usize) * wu;
            if !fg_s[row_start..row_start + wu].contains(&1) {
                continue;
            }
            let mut sx = 0u32;
            while sx < w {
                let start = row_start + (sx as usize);
                if fg_s[start] != 1 {
                    sx += 1;
                    continue;
                }
                fg_s[start] = 3;
                stack_s.clear();
                stack_s.push(start as u32);
                let mut min_x = sx;
                let mut max_x = sx;
                let mut min_y = sy;
                let mut max_y = sy;
                let mut count = 0u32;

                while let Some(cur) = stack_s.pop() {
                    count += 1;
                    let cur_u = cur as usize;
                    let cy = (cur_u / wu) as u32;
                    let cx = (cur_u - (cy as usize) * wu) as u32;
                    if cx < min_x { min_x = cx; }
                    if cx > max_x { max_x = cx; }
                    if cy < min_y { min_y = cy; }
                    if cy > max_y { max_y = cy; }

                    let nx0 = if cx > 0 { cx - 1 } else { 0 };
                    let nx1 = if cx + 1 < w { cx + 1 } else { w - 1 };
                    let ny0 = if cy > 0 { cy - 1 } else { 0 };
                    let ny1 = if cy + 1 < h { cy + 1 } else { h - 1 };
                    let mut ny = ny0;
                    while ny <= ny1 {
                        let rbase = (ny as usize) * wu;
                        let mut nx = nx0;
                        while nx <= nx1 {
                            let ni = rbase + (nx as usize);
                            if fg_s[ni] == 1 {
                                fg_s[ni] = 3;
                                stack_s.push(ni as u32);
                            }
                            nx += 1;
                        }
                        ny += 1;
                    }
                }

                let cw = max_x - min_x + 1;
                let ch = max_y - min_y + 1;
                if count >= 3 && cw <= 46 && ch <= 46 {
                    comps.push(RawBox {
                        x0: min_x,
                        y0: min_y,
                        x1: max_x,
                        y1: max_y,
                        ink: count,
                        active: true,
                    });
                }
                sx += 1;
            }
        }

    // Sweep-line multi-stroke icon merge (`x0`-sorted with early break when `b.x0 > a.x1 + 4`):
    // Merges interior parts (e.g. `😊` eyes/mouth), horizontally adjacent strokes sharing vertical
    // span (`⋯`, `🔍`, `💬`, plus text runs so missed phrases merge past `42px` and self-reject),
    // and vertically stacked strokes sharing horizontal span (`☰`, `⋮`, `👤`), while preventing
    // diagonal corner-bridging across separate icons!
    const MAX_H_GAP: u32 = 4;
    const MAX_V_GAP: u32 = 4;
    loop {
        comps.retain(|c| c.active);
        comps.sort_unstable_by_key(|c| c.x0);
        let mut merged_any = false;
        let n = comps.len();
        for i in 0..n {
            if !comps[i].active {
                continue;
            }
            for j in (i + 1)..n {
                if !comps[j].active {
                    continue;
                }
                if comps[j].x0 > comps[i].x1.saturating_add(MAX_H_GAP) {
                    break;
                }
                let a = comps[i];
                let b = comps[j];
                let x_overlap = a.x0 <= b.x1 && b.x0 <= a.x1;
                let y_overlap = a.y0 <= b.y1 && b.y0 <= a.y1;
                let h_adj = a.x0 <= b.x1.saturating_add(MAX_H_GAP)
                    && b.x0 <= a.x1.saturating_add(MAX_H_GAP)
                    && y_overlap;
                let v_adj = a.y0 <= b.y1.saturating_add(MAX_V_GAP)
                    && b.y0 <= a.y1.saturating_add(MAX_V_GAP)
                    && x_overlap;
                let diag_touch = a.x0 <= b.x1.saturating_add(1)
                    && b.x0 <= a.x1.saturating_add(1)
                    && a.y0 <= b.y1.saturating_add(1)
                    && b.y0 <= a.y1.saturating_add(1);
                if h_adj || v_adj || diag_touch {
                    comps[i] = RawBox {
                        x0: a.x0.min(b.x0),
                        y0: a.y0.min(b.y0),
                        x1: a.x1.max(b.x1),
                        y1: a.y1.max(b.y1),
                        ink: a.ink.saturating_add(b.ink),
                        active: true,
                    };
                    comps[j].active = false;
                    merged_any = true;
                }
            }
        }
        if !merged_any {
            break;
        }
    }

    #[derive(Clone, Copy)]
    struct Candidate {
        rect: [u32; 4],
        cx: i32,
        cy: i32,
        bg_lum: u8,
        on_highlight_pill: bool,
        ellipsis_kind: u8, // 0 = standard 11..=42 icon, 1 = horizontal `⋯`, 2 = vertical `⋮`, 3 = chevron `>`/`<`
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for raw_c in &comps {
        if !raw_c.active {
            continue;
        }
        let mut c = *raw_c;
        let mut bw = c.x1 - c.x0 + 1;
        let mut bh = c.y1 - c.y0 + 1;
        if c.x0 < 3 || c.y0 < 3 || c.x0 + bw + 3 > w || c.y0 + bh + 3 > h {
            continue;
        }

        // Selected-tab highlight pill re-segmentation:
        // When an active tab rests on a soft grey/tinted highlight pill (e.g. `#E0E0E0` / `#EBEBEB`
        // inside `#FFFFFF` toolbar, or `#3A3A3C` inside `#1E1E1E`), the entire `22..=46px` pill can
        // merge as a solid blob against the outer toolbar. Check if its inner border ring is flat
        // uniform pill fill and extract the contrasting inner vector icon!
        let mut pill_bg_luma: Option<u8> = None;
        let raw_area = bw * bh;
        if (22..=46).contains(&bw)
            && (22..=46).contains(&bh)
            && (c.ink as f32 / raw_area as f32) > 0.72
        {
            let inset = 2u32;
            let corner_skip = 4u32.min(bw / 4).min(bh / 4);
            let mut ring_lums: Vec<u8> = Vec::with_capacity(128);
            let rx0 = c.x0 + inset;
            let rx1 = c.x1.saturating_sub(inset);
            let ry0 = c.y0 + inset;
            let ry1 = c.y1.saturating_sub(inset);
            if rx1 > rx0 + 8 && ry1 > ry0 + 8 {
                for xx in (rx0 + corner_skip)..=(rx1.saturating_sub(corner_skip)) {
                    ring_lums.push(luma[(ry0 as usize) * wu + (xx as usize)]);
                    ring_lums.push(luma[(ry1 as usize) * wu + (xx as usize)]);
                }
                for yy in (ry0 + corner_skip)..=(ry1.saturating_sub(corner_skip)) {
                    ring_lums.push(luma[(yy as usize) * wu + (rx0 as usize)]);
                    ring_lums.push(luma[(yy as usize) * wu + (rx1 as usize)]);
                }
                if ring_lums.len() >= 16 {
                    ring_lums.sort_unstable();
                    let pill_l = ring_lums[ring_lums.len() / 2];
                    let mad_ring: u32 = ring_lums
                        .iter()
                        .map(|&v| v.abs_diff(pill_l) as u32)
                        .sum();
                    let c_ti = (((c.y0 + bh / 2) as usize) >> 4) * tcols
                        + (((c.x0 + bw / 2) as usize) >> 4);
                    let outer_bg = bg_l[c_ti];
                    if mad_ring <= (ring_lums.len() as u32) * 8
                        && pill_l.abs_diff(outer_bg) <= 60
                    {
                        let mut ix0 = u32::MAX;
                        let mut iy0 = u32::MAX;
                        let mut ix1 = 0u32;
                        let mut iy1 = 0u32;
                        let mut inner_ink = 0u32;
                        for yy in (ry0 + 1)..=(ry1.saturating_sub(1)) {
                            let rbase = (yy as usize) * wu;
                            for xx in (rx0 + 1)..=(rx1.saturating_sub(1)) {
                                if luma[rbase + (xx as usize)].abs_diff(pill_l) >= 26 {
                                    inner_ink += 1;
                                    if xx < ix0 { ix0 = xx; }
                                    if xx > ix1 { ix1 = xx; }
                                    if yy < iy0 { iy0 = yy; }
                                    if yy > iy1 { iy1 = yy; }
                                }
                            }
                        }
                        if inner_ink >= 14 && ix1 >= ix0 && iy1 >= iy0 {
                            let ibw = ix1 - ix0 + 1;
                            let ibh = iy1 - iy0 + 1;
                            if (10..=36).contains(&ibw) && (10..=36).contains(&ibh) {
                                c = RawBox {
                                    x0: ix0,
                                    y0: iy0,
                                    x1: ix1,
                                    y1: iy1,
                                    ink: inner_ink,
                                    active: true,
                                };
                                bw = ibw;
                                bh = ibh;
                                pill_bg_luma = Some(pill_l);
                            }
                        }
                    }
                }
            }
        }

        let ellipsis_kind = if (11..=42).contains(&bw) && (11..=42).contains(&bh) {
            let ratio = bw as f32 / bh as f32;
            if !(0.35..=2.8).contains(&ratio) {
                continue;
            }
            0u8
        } else if (10..=28).contains(&bw) && (2..=10).contains(&bh) {
            1u8
        } else if (10..=28).contains(&bh) && (2..=10).contains(&bw) {
            2u8
        } else if (5..=10).contains(&bw) && (8..=22).contains(&bh) {
            let pad_r = [
                c.x0.saturating_sub(1),
                c.y0.saturating_sub(1),
                bw.saturating_add(2).min(w.saturating_sub(c.x0.saturating_sub(1))),
                bh.saturating_add(2).min(h.saturating_sub(c.y0.saturating_sub(1))),
            ];
            if matches!(classify_icon_glyph_shape(crop, pad_r), Some("右箭头" | "左箭头")) {
                3u8
            } else {
                continue;
            }
        } else {
            continue;
        };

        let area = bw * bh;
        if ellipsis_kind == 0 {
            let ink_ratio = c.ink as f32 / area as f32;
            // On 2x HiDPI downscaled screenshots (`2880×1800 -> 1356×848`), compact `11..=21px` outline
            // icons (`😊`, `📦`, `📁`) have 2px anti-aliased strokes across small interiors (`ink_ratio`
            // up to `0.95`), whereas larger boxes (`>= 22px`) are capped at `0.78` to reject avatars/patches.
            let max_ink_ratio = if bw <= 21 && bh <= 21 { 0.96 } else { 0.78 };
            if !(0.05..=max_ink_ratio).contains(&ink_ratio) {
                continue;
            }
            // Reject uniform flat solid blocks on small `<= 21px` boxes when `ink_ratio > 0.80`
            // (real anti-aliased vector glyphs always have stroke-to-hole luma range `>= 24`).
            if ink_ratio > 0.80 {
                let mut min_l = 255u8;
                let mut max_l = 0u8;
                for yy in c.y0..=c.y1 {
                    let rbase = (yy as usize) * wu;
                    for xx in c.x0..=c.x1 {
                        let lv = luma[rbase + (xx as usize)];
                        if lv < min_l { min_l = lv; }
                        if lv > max_l { max_l = lv; }
                    }
                }
                if max_l.saturating_sub(min_l) < 24 {
                    continue;
                }
            }
        } else if c.ink < 4 {
            continue;
        }

        let cx_u = c.x0 + bw / 2;
        let cy_u = c.y0 + bh / 2;

        // Reject if overlapping any existing leaf UIA/OCR item.
        let overlaps_existing = leaf_existing.iter().any(|&[ex, ey, ew, eh]| {
            if ew == 0 || eh == 0 {
                return false;
            }
            if cx_u >= ex.saturating_sub(3)
                && cx_u <= ex.saturating_add(ew).saturating_add(3)
                && cy_u >= ey.saturating_sub(3)
                && cy_u <= ey.saturating_add(eh).saturating_add(3)
            {
                return true;
            }
            let ix0 = c.x0.max(ex);
            let iy0 = c.y0.max(ey);
            let ix1 = c.x0.saturating_add(bw).min(ex.saturating_add(ew));
            let iy1 = c.y0.saturating_add(bh).min(ey.saturating_add(eh));
            if ix1 > ix0 && iy1 > iy0 {
                let inter = ix1.saturating_sub(ix0).saturating_mul(iy1.saturating_sub(iy0));
                inter.saturating_mul(5) >= area
            } else {
                false
            }
        });
        if overlaps_existing {
            continue;
        }

        // Reject high-saturation colored emoji/sticker interiors (`S > 0.38`, e.g. yellow emoji faces
        // in both 2D grids and 1D "recent emoji" strips) and photographic multi-tone avatars (`>=22x22`):
        if ellipsis_kind == 0 {
            let mut buckets = [0u64; 8]; // 512 bits for 8×8×8 RGB cube
            let mut distinct_colors = 0u32;
            let mut sat_sum = 0.0f32;
            let mut sat_cnt = 0u32;
            for yy in c.y0..=c.y1 {
                let rbase = (yy as usize) * wu;
                for xx in c.x0..=c.x1 {
                    let p = rbase + (xx as usize);
                    let is_ink = match pill_bg_luma {
                        Some(pl) => luma[p].abs_diff(pl) >= 26,
                        None => fg[p] == 3,
                    };
                    if is_ink {
                        let off = p * 4;
                        let r = raw[off];
                        let g = raw[off + 1];
                        let b = raw[off + 2];
                        let max_c = r.max(g).max(b);
                        let min_c = r.min(g).min(b);
                        if max_c >= 48 {
                            sat_sum += (max_c - min_c) as f32 / max_c as f32;
                            sat_cnt += 1;
                        }
                        if bw >= 22 && bh >= 22 {
                            let b_idx = (((r >> 5) as usize) << 6)
                                | (((g >> 5) as usize) << 3)
                                | ((b >> 5) as usize);
                            let word = b_idx >> 6;
                            let bit = 1u64 << (b_idx & 63);
                            if (buckets[word] & bit) == 0 {
                                buckets[word] |= bit;
                                distinct_colors += 1;
                            }
                        }
                    }
                }
            }
            if bw >= 22 && bh >= 22 && distinct_colors >= 12 {
                continue;
            }
            if sat_cnt >= 16 {
                let mean_sat = sat_sum / sat_cnt as f32;
                let ink_ratio = c.ink as f32 / area as f32;
                if (ink_ratio >= 0.30 && mean_sat > 0.38) || mean_sat > 0.48 {
                    continue;
                }
            }
        }

        // Quiet uniform border moat check around `[c.x0, c.y0, bw, bh]`:
        // 1) Standard `6px` moat against `bg_l[center_ti]` (`<10%` noisy, `mad <= 9`) cleanly rejects photos/memes;
        // 2) For icons resting on a soft highlighted active-tab pill (`#EBEBEB` / `#E0E0E0` inside `#FFFFFF`,
        //    or `#3A3A3C` inside `#1E1E1E`), also check the `4px` inner moat against its local median luma
        //    (`|local_bg - ref_bg_l| <= 52`, `<10%` noisy vs `local_bg`, `mad <= 7`)!
        let center_ti = ((cy_u as usize) >> 4) * tcols + ((cx_u as usize) >> 4);
        let ref_bg_l = bg_l[center_ti];
        let eval_moat = |pad_out: u32, ref_l: u8, max_mad: u32, ignore_fg3: bool| -> Option<u8> {
            let mx0 = c.x0.saturating_sub(pad_out) as usize;
            let my0 = c.y0.saturating_sub(pad_out) as usize;
            let mx1 = (c.x1 + pad_out + 1).min(w) as usize;
            let my1 = (c.y1 + pad_out + 1).min(h) as usize;
            let ix0 = c.x0.saturating_sub(1) as usize;
            let iy0 = c.y0.saturating_sub(1) as usize;
            let ix1 = (c.x1 + 2).min(w) as usize;
            let iy1 = (c.y1 + 2).min(h) as usize;
            let mut moat_total = 0u32;
            let mut moat_noisy = 0u32;
            let mut quiet_luma_sum = 0u32;
            let mut quiet_cnt = 0u32;
            for my in my0..my1 {
                let in_y = my >= iy0 && my < iy1;
                let rbase = my * wu;
                for mx in mx0..mx1 {
                    if in_y && mx >= ix0 && mx < ix1 {
                        continue;
                    }
                    moat_total += 1;
                    let p = rbase + mx;
                    let is_noisy = (!ignore_fg3 && fg[p] == 3) || luma[p].abs_diff(ref_l) >= 24;
                    if is_noisy {
                        moat_noisy += 1;
                    } else {
                        quiet_luma_sum += luma[p] as u32;
                        quiet_cnt += 1;
                    }
                }
            }
            if moat_total == 0 || moat_noisy * 10 >= moat_total || quiet_cnt == 0 {
                return None;
            }
            let quiet_mean = (quiet_luma_sum / quiet_cnt) as u8;
            let mut mad_sum = 0u32;
            for my in my0..my1 {
                let in_y = my >= iy0 && my < iy1;
                let rbase = my * wu;
                for mx in mx0..mx1 {
                    if in_y && mx >= ix0 && mx < ix1 {
                        continue;
                    }
                    let p = rbase + mx;
                    let is_noisy = (!ignore_fg3 && fg[p] == 3) || luma[p].abs_diff(ref_l) >= 24;
                    if !is_noisy {
                        mad_sum += luma[p].abs_diff(quiet_mean) as u32;
                    }
                }
            }
            (mad_sum <= quiet_cnt * max_mad).then_some(quiet_mean)
        };

        let mut on_highlight_pill = pill_bg_luma.is_some();
        let quiet_mean = if let Some(pl) = pill_bg_luma {
            match eval_moat(4, pl, 7, true) {
                Some(qm) => qm,
                None => continue,
            }
        } else if let Some(qm) = eval_moat(6, ref_bg_l, 9, false) {
            if qm.abs_diff(ref_bg_l) >= 10 {
                on_highlight_pill = true;
            }
            qm
        } else {
            // Fallback for icons on a soft highlighted active-tab pill (`#DFDFDF`..`#EFEFEF` on `#FFFFFF`
            // or `#38383C` on `#202022`): compute median luma of the 4px inner moat directly around the icon.
            let mx0 = c.x0.saturating_sub(4) as usize;
            let my0 = c.y0.saturating_sub(4) as usize;
            let mx1 = (c.x1 + 5).min(w) as usize;
            let my1 = (c.y1 + 5).min(h) as usize;
            let ix0 = c.x0.saturating_sub(1) as usize;
            let iy0 = c.y0.saturating_sub(1) as usize;
            let ix1 = (c.x1 + 2).min(w) as usize;
            let iy1 = (c.y1 + 2).min(h) as usize;
            let mut inner_lums: Vec<u8> = Vec::with_capacity(128);
            for my in my0..my1 {
                let in_y = my >= iy0 && my < iy1;
                let rbase = my * wu;
                for mx in mx0..mx1 {
                    if in_y && mx >= ix0 && mx < ix1 {
                        continue;
                    }
                    let p = rbase + mx;
                    if fg[p] != 3 {
                        inner_lums.push(luma[p]);
                    }
                }
            }
            if inner_lums.len() < 16 {
                continue;
            }
            inner_lums.sort_unstable();
            let local_bg = inner_lums[inner_lums.len() / 2];
            if local_bg.abs_diff(ref_bg_l) > 52 {
                continue;
            }
            match eval_moat(4, local_bg, 7, false) {
                Some(qm) => {
                    on_highlight_pill = true;
                    qm
                }
                None => continue,
            }
        };

        // Pad clickable box of thin `⋯` / `⋮` / `>` / `<` glyphs to at least 14px along their thin axis.
        let out_rect = if ellipsis_kind == 1 && bh < 14 {
            let pad_y = cy_u.saturating_sub(7).min(h.saturating_sub(14));
            [c.x0, pad_y, bw, 14.min(h.saturating_sub(pad_y))]
        } else if matches!(ellipsis_kind, 2 | 3) && bw < 14 {
            let pad_x = cx_u.saturating_sub(7).min(w.saturating_sub(14));
            [pad_x, c.y0, 14.min(w.saturating_sub(pad_x)), bh]
        } else {
            [c.x0, c.y0, bw, bh]
        };

        candidates.push(Candidate {
            rect: out_rect,
            cx: cx_u as i32,
            cy: cy_u as i32,
            bg_lum: quiet_mean,
            on_highlight_pill,
            ellipsis_kind,
        });
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    // 1D Toolbar/Sidebar vs 2D Regular Grid Discrimination:
    // An interactive icon toolbar/sidebar is a 1D row or 1D column, whereas emoji/sticker/symbol
    // pickers form dense 2D regular grids (`>= 2` same-sized aligned horizontal neighbors AND `>= 2`
    // same-sized aligned vertical neighbors with regular pitch, plus row/column peer propagation so
    // partially OCR-masked grid rows/cols are excluded cleanly while L-corners of 1D bars stay intact).
    let n_cand = candidates.len();
    let same_grid_scale = |a: &Candidate, b: &Candidate| -> bool {
        a.ellipsis_kind == 0
            && b.ellipsis_kind == 0
            && a.bg_lum.abs_diff(b.bg_lum) <= 24
            && a.rect[2].abs_diff(b.rect[2]) <= 7
            && a.rect[3].abs_diff(b.rect[3]) <= 7
    };
    let mut h_grid_peers: Vec<Vec<usize>> = vec![Vec::new(); n_cand];
    let mut v_grid_peers: Vec<Vec<usize>> = vec![Vec::new(); n_cand];
    for i in 0..n_cand {
        if candidates[i].ellipsis_kind != 0 {
            continue;
        }
        let mut row_all: Vec<(i32, usize)> = vec![(candidates[i].cx, i)];
        let mut col_all: Vec<(i32, usize)> = vec![(candidates[i].cy, i)];
        for j in 0..n_cand {
            if i == j || !same_grid_scale(&candidates[i], &candidates[j]) {
                continue;
            }
            let dx = (candidates[i].cx - candidates[j].cx).abs();
            let dy = (candidates[i].cy - candidates[j].cy).abs();
            if dy <= 6 && (18..=240).contains(&dx) {
                row_all.push((candidates[j].cx, j));
            }
            if dx <= 6 && (18..=240).contains(&dy) {
                col_all.push((candidates[j].cy, j));
            }
        }
        row_all.sort_unstable_by_key(|&(x, _)| x);
        if let Some(pos) = row_all.iter().position(|&(_, idx)| idx == i) {
            let mut l = pos;
            while l > 0 && (18..=110).contains(&(row_all[l].0 - row_all[l - 1].0)) {
                l -= 1;
            }
            let mut r = pos;
            while r + 1 < row_all.len() && (18..=110).contains(&(row_all[r + 1].0 - row_all[r].0)) {
                r += 1;
            }
            for &(_, idx) in &row_all[l..=r] {
                if idx != i {
                    h_grid_peers[i].push(idx);
                }
            }
        }
        col_all.sort_unstable_by_key(|&(y, _)| y);
        if let Some(pos) = col_all.iter().position(|&(_, idx)| idx == i) {
            let mut t = pos;
            while t > 0 && (18..=115).contains(&(col_all[t].0 - col_all[t - 1].0)) {
                t -= 1;
            }
            let mut b = pos;
            while b + 1 < col_all.len() && (18..=115).contains(&(col_all[b + 1].0 - col_all[b].0)) {
                b += 1;
            }
            for &(_, idx) in &col_all[t..=b] {
                if idx != i {
                    v_grid_peers[i].push(idx);
                }
            }
        }
    }

    let mut in_2d_grid = vec![false; n_cand];
    for i in 0..n_cand {
        if h_grid_peers[i].len() >= 2 && v_grid_peers[i].len() >= 2 {
            // Confirm true 2D matrix (not an L-junction corner of 1 horizontal + 1 vertical bar):
            // at least one horizontal peer must also have a vertical peer!
            if h_grid_peers[i].iter().any(|&hj| !v_grid_peers[hj].is_empty()) {
                in_2d_grid[i] = true;
            }
        }
    }
    // Propagate across partially OCR-masked rows/columns belonging to the same 2D matrix (`>= 2` core peers).
    for i in 0..n_cand {
        if in_2d_grid[i] || candidates[i].ellipsis_kind != 0 {
            continue;
        }
        let h_core = h_grid_peers[i].iter().filter(|&&hj| in_2d_grid[hj]).count();
        let v_core = v_grid_peers[i].iter().filter(|&&vj| in_2d_grid[vj]).count();
        if h_core >= 2 || v_core >= 2 {
            in_2d_grid[i] = true;
        }
    }

    // Toolbar / sidebar sibling alignment check:
    // - Horizontal toolbar row: `|cy1 - cy2| <= 6px`, center spacing `14..=105px`, matching toolbar bg (`<= 24` luma)
    // - Vertical sidebar column: `|cx1 - cx2| <= 6px`, center spacing `14..=120px`, matching sidebar bg (`<= 24` luma)
    // Also counts compact existing UIA/OCR toolbar controls (`eh <= 42 && ew <= 96`) on the same row/column so a
    // single vector icon beside OCR-badged toolbar buttons (like `🔊` next to `发送(S)` or `[+]` next to Search) is kept!
    // Pre-identify candidates that belong to an adjacent horizontal pair (`dx in 14..=105, dy <= 6`)
    // so a lone right-aligned / left-aligned end-cap icon (e.g. `🔊 @(817,622)` across a spacer from
    // `😊 📦 📁 ✂ 🎤 @(391..540,622)`) on an established `>= 3`-icon horizontal toolbar is preserved!
    let bg_tol_for = |a: &Candidate, b: &Candidate| -> u8 {
        if a.on_highlight_pill || b.on_highlight_pill {
            52
        } else {
            24
        }
    };
    let mut has_close_h_std = vec![false; n_cand];
    for i in 0..n_cand {
        if in_2d_grid[i] || candidates[i].ellipsis_kind != 0 {
            continue;
        }
        for j in 0..n_cand {
            if i == j || in_2d_grid[j] || candidates[j].ellipsis_kind != 0 {
                continue;
            }
            if candidates[i].bg_lum.abs_diff(candidates[j].bg_lum) <= bg_tol_for(&candidates[i], &candidates[j])
                && (candidates[i].cy - candidates[j].cy).abs() <= 6
                && (14..=105).contains(&(candidates[i].cx - candidates[j].cx).abs())
            {
                has_close_h_std[i] = true;
                break;
            }
        }
    }

    let mut scored: Vec<(u32, VisualIconGlyph)> = Vec::new();
    for (idx, cand) in candidates.iter().enumerate() {
        if in_2d_grid[idx] {
            continue;
        }
        let mut h_std_siblings = 0u32;
        let mut v_std_siblings = 0u32;
        let mut h_any_siblings = 0u32;
        let mut v_any_siblings = 0u32;
        let mut same_bar_cluster_peers = 0u32;

        for (j, other) in candidates.iter().enumerate() {
            if idx == j || in_2d_grid[j] || cand.bg_lum.abs_diff(other.bg_lum) > bg_tol_for(cand, other) {
                continue;
            }
            let dx = (cand.cx - other.cx).abs();
            let dy = (cand.cy - other.cy).abs();
            if dy <= 6 && (14..=105).contains(&dx) {
                h_any_siblings += 1;
                if other.ellipsis_kind == 0 {
                    h_std_siblings += 1;
                }
            } else if cand.ellipsis_kind == 0
                && has_close_h_std[j]
                && dy <= 3
                && (106..=420).contains(&dx)
                && cand.bg_lum.abs_diff(other.bg_lum) <= 12
                && cand.rect[3].abs_diff(other.rect[3]) <= 5
            {
                same_bar_cluster_peers += 1;
            }
            if dx <= 6 && (14..=120).contains(&dy) {
                v_any_siblings += 1;
                if other.ellipsis_kind == 0 {
                    v_std_siblings += 1;
                }
            }
        }

        let mut existing_bar_neighbors = 0u32;
        if cand.ellipsis_kind == 0 {
            for &[ex, ey, ew, eh] in &leaf_existing {
                if ew == 0 || eh == 0 || eh > 42 || ew > 96 {
                    continue;
                }
                let ecx = ex.saturating_add(ew / 2) as i64;
                let ecy = ey.saturating_add(eh / 2) as i64;
                let dx = (cand.cx as i64 - ecx).abs();
                let dy = (cand.cy as i64 - ecy).abs();
                let edge_gap_x = (cand.rect[0] as i64 - (ex as i64 + ew as i64))
                    .max(ex as i64 - (cand.rect[0] as i64 + cand.rect[2] as i64));
                if dy <= 6 && ((14..=95).contains(&dx) || (6..=48).contains(&edge_gap_x)) {
                    existing_bar_neighbors += 1;
                }
            }
        }

        let on_established_toolbar = same_bar_cluster_peers >= 3;
        let keep = match cand.ellipsis_kind {
            0 => {
                h_any_siblings >= 1
                    || v_any_siblings >= 1
                    || existing_bar_neighbors >= 1
                    || on_established_toolbar
            }
            1 | 3 => h_std_siblings >= 1,
            2 => v_std_siblings >= 1,
            _ => false,
        };
        if !keep {
            continue;
        }
        let score = (h_std_siblings + v_std_siblings) * 100
            + (h_any_siblings + v_any_siblings) * 25
            + existing_bar_neighbors * 15
            + u32::from(on_established_toolbar) * 60;
        scored.push((
            score,
            VisualIconGlyph {
                rect: cand.rect,
                center: (cand.cx as u32, cand.cy as u32),
            },
        ));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.center.1.cmp(&b.1.center.1))
            .then_with(|| a.1.center.0.cmp(&b.1.center.0))
    });
    scored.truncate(cap);
    // Emit in natural top-to-bottom, left-to-right toolbar reading order.
    scored.sort_by(|a, b| {
        (a.1.center.1 / 12)
            .cmp(&(b.1.center.1 / 12))
            .then_with(|| a.1.center.0.cmp(&b.1.center.0))
    });
    scored.into_iter().map(|(_, g)| g).collect()
}

/// Conservative, high-precision (`<1ms` pure Rust) geometric shape classifier for detected vector
/// toolbar icons on lossless native-DPI frames (before JPEG resize) and downscaled frames alike.
/// Returns `Some("放大镜" | "加号" | "更多" | "关闭" | "右箭头" | "左箭头")` ONLY when strict
/// geometric invariants match (zero false positives; uncertain glyphs fall back to `None` -> bare `图标`).
pub(super) fn classify_icon_glyph_shape(img: &RgbaImage, rect: [u32; 4]) -> Option<&'static str> {
    let (img_w, img_h) = img.dimensions();
    let [rx, ry, rw, rh] = rect;
    if img_w == 0
        || img_h == 0
        || rw < 5
        || rh < 3
        || rw > 96
        || rh > 96
        || rx >= img_w
        || ry >= img_h
    {
        return None;
    }
    let x0 = rx;
    let y0 = ry;
    let x1 = rx.saturating_add(rw).min(img_w);
    let y1 = ry.saturating_add(rh).min(img_h);
    let bw = x1.saturating_sub(x0) as usize;
    let bh = y1.saturating_sub(y0) as usize;
    if bw < 5 || bh < 3 {
        return None;
    }
    let raw = img.as_raw();
    let wu = img_w as usize;
    let luma_at = |px: usize, py: usize| -> (u8, u8, u8, u8) {
        let off = (py * wu + px) * 4;
        let r = raw[off];
        let g = raw[off + 1];
        let b = raw[off + 2];
        let l = ((77 * (r as u32) + 150 * (g as u32) + 29 * (b as u32)) >> 8) as u8;
        (l, r, g, b)
    };

    // 1. Robust local background from perimeter pixels (1px outside `rect` when inside image,
    //    filtering out any saturated colored border outline while using median so an adjacent
    //    element/pill edge never biases the background).
    let bx0 = (x0 as usize).saturating_sub(1);
    let by0 = (y0 as usize).saturating_sub(1);
    let bx1 = (x1 as usize).min(wu - 1);
    let by1 = (y1 as usize).min(img_h as usize - 1);
    let mut bg_ls: Vec<u8> = Vec::with_capacity((bw + bh) * 2 + 8);
    let mut bg_rs: Vec<u8> = Vec::with_capacity((bw + bh) * 2 + 8);
    let mut bg_gs: Vec<u8> = Vec::with_capacity((bw + bh) * 2 + 8);
    let mut bg_bs: Vec<u8> = Vec::with_capacity((bw + bh) * 2 + 8);
    let mut push_bg = |px: usize, py: usize| {
        let (l, r, g, b) = luma_at(px, py);
        if r.max(g).max(b) - r.min(g).min(b) < 28 {
            bg_ls.push(l);
            bg_rs.push(r);
            bg_gs.push(g);
            bg_bs.push(b);
        }
    };
    for px in bx0..=bx1 {
        push_bg(px, by0);
        push_bg(px, by1);
    }
    for py in (by0 + 1)..by1 {
        push_bg(bx0, py);
        push_bg(bx1, py);
    }
    if bg_ls.len() < 4 {
        for &(px, py) in &[
            (x0 as usize, y0 as usize),
            ((x1 - 1) as usize, y0 as usize),
            (x0 as usize, (y1 - 1) as usize),
            ((x1 - 1) as usize, (y1 - 1) as usize),
        ] {
            let (l, r, g, b) = luma_at(px, py);
            bg_ls.push(l);
            bg_rs.push(r);
            bg_gs.push(g);
            bg_bs.push(b);
        }
    }
    bg_ls.sort_unstable();
    bg_rs.sort_unstable();
    bg_gs.sort_unstable();
    bg_bs.sort_unstable();
    let mid = bg_ls.len() / 2;
    let (bg_l, bg_r, bg_g, bg_b) = (bg_ls[mid], bg_rs[mid], bg_gs[mid], bg_bs[mid]);

    // 2. Compute contrast map and reject multi-color photographic/sticker thumbnails.
    let mut diffs = vec![0u8; bw * bh];
    let mut sats = vec![0u8; bw * bh];
    let mut max_dl = 0u8;
    for gy in 0..bh {
        let py = y0 as usize + gy;
        for gx in 0..bw {
            let px = x0 as usize + gx;
            let (l, r, g, b) = luma_at(px, py);
            let dl = l.abs_diff(bg_l);
            let dc = r.abs_diff(bg_r).max(g.abs_diff(bg_g)).max(b.abs_diff(bg_b));
            let sat = r.max(g).max(b) - r.min(g).min(b);
            let idx = gy * bw + gx;
            diffs[idx] = dl.max(((dc as u16 * 3) >> 2) as u8);
            sats[idx] = sat;
            if dl > max_dl {
                max_dl = dl;
            }
        }
    }
    if max_dl < 36 {
        return None;
    }

    // If interior strokes are monochrome (grey/dark) while the outermost 1px ring has colored border
    // pixels (e.g. colored focus ring or baked SoM rectangle), strip those saturated border pixels!
    let mut interior_ink_cnt = 0u32;
    let mut interior_sat_cnt = 0u32;
    let mut border_sat_cnt = 0u32;
    let thr = ((max_dl as u32 * 38) / 100).clamp(24, 65) as u8;
    for gy in 0..bh {
        let on_edge_y = gy == 0 || gy + 1 == bh;
        for gx in 0..bw {
            let idx = gy * bw + gx;
            if diffs[idx] < thr {
                continue;
            }
            let on_edge = on_edge_y || gx == 0 || gx + 1 == bw;
            if on_edge {
                if sats[idx] >= 22 {
                    border_sat_cnt += 1;
                }
            } else {
                interior_ink_cnt += 1;
                if sats[idx] >= 28 {
                    interior_sat_cnt += 1;
                }
            }
        }
    }
    let strip_sat_border =
        border_sat_cnt >= 6 && interior_ink_cnt >= 6 && interior_sat_cnt * 4 < interior_ink_cnt;

    // Reject multi-color emoji/sticker thumbnails (`>= 3` distinct saturated hue sectors).
    let mut raw_mask = vec![false; bw * bh];
    let mut hue_mask = 0u8;
    let mut sat_ink = 0u32;
    let mut total_ink = 0u32;
    let mut ix0 = bw;
    let mut iy0 = bh;
    let mut ix1 = 0usize;
    let mut iy1 = 0usize;
    for gy in 0..bh {
        let on_edge_y = gy == 0 || gy + 1 == bh;
        let py = y0 as usize + gy;
        for gx in 0..bw {
            let idx = gy * bw + gx;
            if diffs[idx] < thr {
                continue;
            }
            let on_edge = on_edge_y || gx == 0 || gx + 1 == bw;
            if strip_sat_border && on_edge && sats[idx] >= 20 {
                continue;
            }
            raw_mask[idx] = true;
            total_ink += 1;
            if gx < ix0 { ix0 = gx; }
            if gx > ix1 { ix1 = gx; }
            if gy < iy0 { iy0 = gy; }
            if gy > iy1 { iy1 = gy; }
            if sats[idx] >= 40 {
                let off = (py * wu + (x0 as usize + gx)) * 4;
                let (r, g, b) = (raw[off], raw[off + 1], raw[off + 2]);
                if r.max(g).max(b) >= 72 {
                    sat_ink += 1;
                    let sector = if r >= g && r >= b {
                        if g >= b { 0 } else { 5 }
                    } else if g >= r && g >= b {
                        if b >= r { 2 } else { 1 }
                    } else if r >= g {
                        4
                    } else {
                        3
                    };
                    hue_mask |= 1u8 << sector;
                }
            }
        }
    }
    if total_ink < 6 || ix1 < ix0 || iy1 < iy0 {
        return None;
    }
    if hue_mask.count_ones() >= 3 && sat_ink * 4 >= total_ink {
        return None;
    }

    // Tight ink mask `[0..iw, 0..ih]`
    let iw = ix1 - ix0 + 1;
    let ih = iy1 - iy0 + 1;
    if iw < 5 || ih < 2 {
        return None;
    }
    let mut mask = vec![false; iw * ih];
    for gy in 0..ih {
        for gx in 0..iw {
            mask[gy * iw + gx] = raw_mask[(iy0 + gy) * bw + (ix0 + gx)];
        }
    }

    let frac_box = |u0: f32, v0: f32, u1: f32, v1: f32| -> (f32, u32) {
        let mut ink = 0u32;
        let mut tot = 0u32;
        for gy in 0..ih {
            let v = (gy as f32 + 0.5) / ih as f32;
            if v < v0 || v > v1 {
                continue;
            }
            let rbase = gy * iw;
            for gx in 0..iw {
                let u = (gx as f32 + 0.5) / iw as f32;
                if u < u0 || u > u1 {
                    continue;
                }
                tot += 1;
                if mask[rbase + gx] {
                    ink += 1;
                }
            }
        }
        (if tot > 0 { ink as f32 / tot as f32 } else { 0.0 }, tot)
    };

    let aspect = iw as f32 / ih as f32;
    let overall_density = total_ink as f32 / (iw * ih) as f32;

    // 3a. `更多` (`⋯` three collinear horizontal dots with clean gaps)
    if aspect >= 2.2 && iw >= 9 && ih <= 20 {
        let mut runs: Vec<(usize, usize, f32)> = Vec::new();
        let mut in_run = false;
        let mut r_start = 0usize;
        for gx in 0..iw {
            let mut col_ink = 0usize;
            for gy in 0..ih {
                if mask[gy * iw + gx] {
                    col_ink += 1;
                }
            }
            if col_ink > 0 && !in_run {
                in_run = true;
                r_start = gx;
            } else if col_ink == 0 && in_run {
                let mut y_sum = 0usize;
                let mut y_cnt = 0usize;
                for x in r_start..gx {
                    for gy in 0..ih {
                        if mask[gy * iw + x] {
                            y_sum += gy;
                            y_cnt += 1;
                        }
                    }
                }
                runs.push((r_start, gx - 1, y_sum as f32 / y_cnt.max(1) as f32));
                in_run = false;
            }
        }
        if in_run {
            let mut y_sum = 0usize;
            let mut y_cnt = 0usize;
            for x in r_start..iw {
                for gy in 0..ih {
                    if mask[gy * iw + x] {
                        y_sum += gy;
                        y_cnt += 1;
                    }
                }
            }
            runs.push((r_start, iw - 1, y_sum as f32 / y_cnt.max(1) as f32));
        }
        if runs.len() == 3 {
            let ws = [
                runs[0].1 - runs[0].0 + 1,
                runs[1].1 - runs[1].0 + 1,
                runs[2].1 - runs[2].0 + 1,
            ];
            let min_dw = ws[0].min(ws[1]).min(ws[2]);
            let max_dw = ws[0].max(ws[1]).max(ws[2]);
            let g1 = runs[1].0.saturating_sub(runs[0].1 + 1);
            let g2 = runs[2].0.saturating_sub(runs[1].1 + 1);
            let y_min = runs[0].2.min(runs[1].2).min(runs[2].2);
            let y_max = runs[0].2.max(runs[1].2).max(runs[2].2);
            if min_dw >= 1
                && max_dw <= ih + 3
                && max_dw * 10 <= min_dw * 24
                && g1 >= 1
                && g2 >= 1
                && g1.max(g2) * 10 <= g1.min(g2) * 24
                && (y_max - y_min) <= (ih as f32 * 0.25 + 1.0)
            {
                return Some("更多");
            }
        }
    }

    // 3b. `右箭头` (`>`) / `左箭头` (`<`) — single open diagonal chevron stroke
    if (0.32..=1.25).contains(&aspect) && ih >= 7 && overall_density <= 0.56 {
        let mut single_run_rows = 0usize;
        let mut inked_rows = 0usize;
        let mut row_xs: Vec<(usize, f32)> = Vec::with_capacity(ih);
        let max_stroke_w = ((iw as f32 * 0.56).ceil() as usize).max(3);
        let mut wide_row_fail = false;
        for gy in 0..ih {
            let rbase = gy * iw;
            let mut n_runs = 0usize;
            let mut in_r = false;
            let mut x_sum = 0usize;
            let mut x_cnt = 0usize;
            let mut r_w = 0usize;
            for gx in 0..iw {
                if mask[rbase + gx] {
                    x_sum += gx;
                    x_cnt += 1;
                    r_w += 1;
                    if !in_r {
                        in_r = true;
                        n_runs += 1;
                    }
                } else {
                    in_r = false;
                }
            }
            if x_cnt > 0 {
                inked_rows += 1;
                if n_runs == 1 {
                    single_run_rows += 1;
                }
                if r_w > max_stroke_w {
                    wide_row_fail = true;
                }
                row_xs.push((gy, (x_sum as f32 / x_cnt as f32 + 0.5) / iw as f32));
            }
        }
        if !wide_row_fail
            && inked_rows >= 7
            && single_run_rows * 10 >= inked_rows * 8
            && row_xs.len() >= 7
        {
            let m = row_xs.len() / 2;
            let top_mean = (row_xs[0].1 + row_xs[1].1) * 0.5;
            let bot_mean = (row_xs[row_xs.len() - 1].1 + row_xs[row_xs.len() - 2].1) * 0.5;
            let mid_peak_max = row_xs[m.saturating_sub(1)..=(m + 1).min(row_xs.len() - 1)]
                .iter()
                .map(|r| r.1)
                .fold(0.0f32, f32::max);
            let mid_peak_min = row_xs[m.saturating_sub(1)..=(m + 1).min(row_xs.len() - 1)]
                .iter()
                .map(|r| r.1)
                .fold(1.0f32, f32::min);
            let upper_steps = m;
            let lower_steps = row_xs.len() - 1 - m;
            let up_inc = (0..upper_steps)
                .filter(|&k| row_xs[k + 1].1 >= row_xs[k].1 - 0.04)
                .count();
            let lo_dec = (m..row_xs.len() - 1)
                .filter(|&k| row_xs[k + 1].1 <= row_xs[k].1 + 0.04)
                .count();
            let up_dec = (0..upper_steps)
                .filter(|&k| row_xs[k + 1].1 <= row_xs[k].1 + 0.04)
                .count();
            let lo_inc = (m..row_xs.len() - 1)
                .filter(|&k| row_xs[k + 1].1 >= row_xs[k].1 - 0.04)
                .count();
            if top_mean <= 0.40
                && bot_mean <= 0.40
                && mid_peak_max >= 0.72
                && (mid_peak_max - top_mean) >= 0.36
                && (mid_peak_max - bot_mean) >= 0.36
                && up_inc * 5 >= upper_steps * 4
                && lo_dec * 5 >= lower_steps * 4
                && frac_box(0.0, 0.34, 0.36, 0.66).0 <= 0.08
            {
                return Some("右箭头");
            }
            if top_mean >= 0.60
                && bot_mean >= 0.60
                && mid_peak_min <= 0.28
                && (top_mean - mid_peak_min) >= 0.36
                && (bot_mean - mid_peak_min) >= 0.36
                && up_dec * 5 >= upper_steps * 4
                && lo_inc * 5 >= lower_steps * 4
                && frac_box(0.64, 0.34, 1.0, 0.66).0 <= 0.08
            {
                return Some("左箭头");
            }
        }
    }

    // Near-square shapes (`放大镜`, `加号`, `关闭`)
    if !(0.76..=1.30).contains(&aspect) || iw < 9 || ih < 9 {
        return None;
    }

    // 3c. `放大镜` (`🔍`): hollow circular ring in upper-left `(cx ∈ [0.33, 0.48]w, cy ∈ [0.33, 0.48]h)`
    //     + empty interior + complete 8/8 annular ink ring + single diagonal handle protruding into
    //     bottom-right corner + TL/TR/BL outer corners and all non-handle exterior pixels clean!
    if iw >= 11 && ih >= 11 {
        let min_dim = iw.min(ih) as f32;
        let (tr_corner, _) = frac_box(0.84, 0.0, 1.0, 0.18);
        let (bl_corner, _) = frac_box(0.0, 0.84, 0.18, 1.0);
        let (br_handle_corner, _) = frac_box(0.75, 0.75, 1.0, 1.0);
        if !mask[0]
            && tr_corner <= 0.08
            && bl_corner <= 0.08
            && br_handle_corner >= 0.16
        {
            let mut matched_mag = false;
            'mag_search: for ci in 0..=4 {
                let cx_n = 0.34 + ci as f32 * 0.032; // 0.34..=0.468 (strictly upper-left of 0.50!)
                for cj in 0..=4 {
                    let cy_n = 0.34 + cj as f32 * 0.032; // 0.34..=0.468
                    if (cx_n - cy_n).abs() > 0.08 {
                        continue;
                    }
                    let cx = cx_n * iw as f32;
                    let cy = cy_n * ih as f32;
                    for ri in 0..=4 {
                        let r_n = 0.31 + ri as f32 * 0.030; // 0.31..=0.43
                        if cx_n + r_n > 0.92 || cy_n + r_n > 0.92 {
                            continue;
                        }
                        let r = r_n * min_dim;
                        let inner_lim = (r * 0.56).max(1.5);
                        let ring_lo = (r * 0.64).max(r - 1.5);
                        let ring_hi = (r * 1.28).max(r + 1.5);

                        let mut inner_tot = 0u32;
                        let mut inner_ink = 0u32;
                        let mut oct_ink = [0u32; 8];
                        let mut ring_tot = 0u32;
                        let mut ring_ink = 0u32;
                        let mut br_handle_ink = 0u32;
                        let mut br_tip_ink = 0u32;
                        let mut outer_other_ink = 0u32;
                        let mut outer_other_tot = 0u32;

                        for gy in 0..ih {
                            let dy = (gy as f32 + 0.5) - cy;
                            let rbase = gy * iw;
                            for gx in 0..iw {
                                let dx = (gx as f32 + 0.5) - cx;
                                let dist = dx.hypot(dy);
                                let is_ink = mask[rbase + gx];
                                if dist < inner_lim {
                                    inner_tot += 1;
                                    if is_ink {
                                        inner_ink += 1;
                                    }
                                } else if dist >= ring_lo && dist <= ring_hi {
                                    ring_tot += 1;
                                    if is_ink {
                                        ring_ink += 1;
                                        let ang = dy.atan2(dx); // -PI..PI
                                        let oct = (((ang + std::f32::consts::PI)
                                            / (std::f32::consts::TAU / 8.0))
                                            .floor()
                                            as i32)
                                            .rem_euclid(8)
                                            as usize;
                                        oct_ink[oct] += 1;
                                    }
                                } else if dist > ring_hi {
                                    let in_br_handle = dx > 0.65 * r
                                        && dy > 0.65 * r
                                        && (dx - dy).abs() <= (0.45 * r + 1.6);
                                    if in_br_handle {
                                        if is_ink {
                                            br_handle_ink += 1;
                                            let u = (gx as f32 + 0.5) / iw as f32;
                                            let v = (gy as f32 + 0.5) / ih as f32;
                                            if u >= 0.78 && v >= 0.78 {
                                                br_tip_ink += 1;
                                            }
                                        }
                                    } else {
                                        outer_other_tot += 1;
                                        if is_ink {
                                            outer_other_ink += 1;
                                        }
                                    }
                                }
                            }
                        }

                        let oct_covered = oct_ink.iter().filter(|&&c| c > 0).count();
                        if inner_tot >= 4
                            && inner_ink * 12 <= inner_tot
                            && oct_covered == 8
                            && ring_tot > 0
                            && ring_ink * 100 >= ring_tot * 42
                            && br_handle_ink >= 2
                            && br_tip_ink >= 1
                            && (outer_other_tot == 0
                                || outer_other_ink * 100 <= outer_other_tot * 8)
                        {
                            matched_mag = true;
                            break 'mag_search;
                        }
                    }
                }
            }
            if matched_mag {
                return Some("放大镜");
            }
        }
    }

    // 3d. `加号` (`＋` or `⊕`): symmetric H+V cross through center with empty inner quadrants.
    if iw >= 11 && ih >= 11 {
        let (center_ink, _) = frac_box(0.40, 0.40, 0.60, 0.60);
        let (q_ul, t_ul) = frac_box(0.24, 0.24, 0.39, 0.39);
        let (q_ur, t_ur) = frac_box(0.61, 0.24, 0.76, 0.39);
        let (q_bl, t_bl) = frac_box(0.24, 0.61, 0.39, 0.76);
        let (q_br, t_br) = frac_box(0.61, 0.61, 0.76, 0.76);
        if center_ink >= 0.45
            && t_ul >= 2
            && t_ur >= 2
            && t_bl >= 2
            && t_br >= 2
            && q_ul <= 0.14
            && q_ur <= 0.14
            && q_bl <= 0.14
            && q_br <= 0.14
        {
            let y_band0 = ((ih as f32 * 0.38).floor() as usize).min(ih - 1);
            let y_band1 = ((ih as f32 * 0.62).ceil() as usize).min(ih);
            let x_span0 = ((iw as f32 * 0.26).floor() as usize).min(iw - 1);
            let x_span1 = ((iw as f32 * 0.74).ceil() as usize).min(iw);
            let mut h_cols = 0usize;
            let h_tot = x_span1.saturating_sub(x_span0);
            for gx in x_span0..x_span1 {
                if (y_band0..y_band1).any(|gy| mask[gy * iw + gx]) {
                    h_cols += 1;
                }
            }
            let x_band0 = ((iw as f32 * 0.38).floor() as usize).min(iw - 1);
            let x_band1 = ((iw as f32 * 0.62).ceil() as usize).min(iw);
            let y_span0 = ((ih as f32 * 0.26).floor() as usize).min(ih - 1);
            let y_span1 = ((ih as f32 * 0.74).ceil() as usize).min(ih);
            let mut v_rows = 0usize;
            let v_tot = y_span1.saturating_sub(y_span0);
            for gy in y_span0..y_span1 {
                if (x_band0..x_band1).any(|gx| mask[gy * iw + gx]) {
                    v_rows += 1;
                }
            }
            if h_tot >= 4
                && v_tot >= 4
                && h_cols * 5 >= h_tot * 4
                && v_rows * 5 >= v_tot * 4
            {
                // Circle of radius 0.5 centered at (0.5, 0.5) passes at 0.5 - 0.5/sqrt(2) = 0.1464,
                // so corners inside `0.13` are strictly outside BOTH bare `＋` and circled `⊕` (rejecting square `田`!).
                let (c_tl, _) = frac_box(0.0, 0.0, 0.13, 0.13);
                let (c_tr, _) = frac_box(0.87, 0.0, 1.0, 0.13);
                let (c_bl, _) = frac_box(0.0, 0.87, 0.13, 1.0);
                let (c_br, _) = frac_box(0.87, 0.87, 1.0, 1.0);
                let corners_clean = !mask[0]
                    && !mask[iw - 1]
                    && !mask[(ih - 1) * iw]
                    && !mask[ih * iw - 1]
                    && c_tl <= 0.15
                    && c_tr <= 0.15
                    && c_bl <= 0.15
                    && c_br <= 0.15;
                if corners_clean && overall_density <= 0.62 {
                    return Some("加号");
                }
            }
        }
    }

    // 3e. `关闭` (`✕`): symmetric X diagonals crossing center with empty N/S/E/W midpoints.
    if overall_density <= 0.58 {
        let (center_ink, _) = frac_box(0.38, 0.38, 0.62, 0.62);
        let (n_mid, _) = frac_box(0.38, 0.0, 0.62, 0.24);
        let (s_mid, _) = frac_box(0.38, 0.76, 0.62, 1.0);
        let (w_mid, _) = frac_box(0.0, 0.38, 0.24, 0.62);
        let (e_mid, _) = frac_box(0.76, 0.38, 1.0, 0.62);
        let (d_tl, _) = frac_box(0.0, 0.0, 0.32, 0.32);
        let (d_tr, _) = frac_box(0.68, 0.0, 1.0, 0.32);
        let (d_bl, _) = frac_box(0.0, 0.68, 0.32, 1.0);
        let (d_br, _) = frac_box(0.68, 0.68, 1.0, 1.0);
        if center_ink >= 0.38
            && n_mid <= 0.08
            && s_mid <= 0.08
            && w_mid <= 0.08
            && e_mid <= 0.08
            && d_tl >= 0.18
            && d_tr >= 0.18
            && d_bl >= 0.18
            && d_br >= 0.18
        {
            return Some("关闭");
        }
    }

    None
}

type OcrJob = Box<dyn FnOnce(&OcrEngine) + Send>;
static OCR_WORKER: Mutex<Option<mpsc::SyncSender<OcrJob>>> = Mutex::new(None);
/// Negative cache: set to `true` if `OcrEngine::TryCreateFromUserProfileLanguages()` fails
/// (no OCR language packs installed), avoiding repeated thread spawn & failure overhead.
static OCR_UNAVAILABLE: AtomicBool = AtomicBool::new(false);
static OCR_ENGINE_READY: AtomicBool = AtomicBool::new(false);
static OCR_FIRST_RECOGNITION_DONE: AtomicBool = AtomicBool::new(false);

fn lock_worker() -> std::sync::MutexGuard<'static, Option<mpsc::SyncSender<OcrJob>>> {
    OCR_WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

fn condvar_waker(signal: Arc<(Mutex<bool>, Condvar)>) -> Waker {
    unsafe fn clone_raw(ptr: *const ()) -> RawWaker {
        Arc::increment_strong_count(ptr as *const (Mutex<bool>, Condvar));
        RawWaker::new(ptr, &VTABLE)
    }
    unsafe fn wake_raw(ptr: *const ()) {
        let arc = Arc::from_raw(ptr as *const (Mutex<bool>, Condvar));
        let mut notified = arc.0.lock().unwrap_or_else(|p| p.into_inner());
        *notified = true;
        arc.1.notify_all();
    }
    unsafe fn wake_by_ref_raw(ptr: *const ()) {
        let pair = &*(ptr as *const (Mutex<bool>, Condvar));
        let mut notified = pair.0.lock().unwrap_or_else(|p| p.into_inner());
        *notified = true;
        pair.1.notify_all();
    }
    unsafe fn drop_raw(ptr: *const ()) {
        drop(Arc::from_raw(ptr as *const (Mutex<bool>, Condvar)));
    }
    static VTABLE: RawWakerVTable =
        RawWakerVTable::new(clone_raw, wake_raw, wake_by_ref_raw, drop_raw);
    let raw = RawWaker::new(Arc::into_raw(signal) as *const (), &VTABLE);
    unsafe { Waker::from_raw(raw) }
}

/// Splits words from one `OcrLine` into separate clickable phrase items whenever the horizontal
/// gap between adjacent words exceeds `1.4 * avg_word_height`.
/// Prevents horizontal toolbar / tab strips from collapsing into a single giant bounding box.
pub(super) fn split_line_words_into_phrases(
    words: &[(String, [f32; 4])],
    img_w: u32,
    img_h: u32,
) -> Vec<OcrItem> {
    let mut valid: Vec<(&str, f32, f32, f32, f32)> = words
        .iter()
        .filter_map(|(text, r)| {
            let trimmed = text.trim();
            if trimmed.is_empty() || r[2] <= 0.0 || r[3] <= 0.0 {
                return None;
            }
            Some((trimmed, r[0], r[1], r[0] + r[2], r[1] + r[3]))
        })
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }
    valid.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut groups: Vec<Vec<(&str, f32, f32, f32, f32)>> = Vec::new();
    let mut current: Vec<(&str, f32, f32, f32, f32)> = Vec::new();
    for word in valid {
        if let Some(prev) = current.last() {
            let prev_h = prev.4 - prev.2;
            let cur_h = word.4 - word.2;
            let avg_h = ((prev_h + cur_h) * 0.5).max(8.0);
            let gap = word.1 - prev.3;
            if gap > avg_h * 1.4 {
                groups.push(std::mem::take(&mut current));
            }
        }
        current.push(word);
    }
    if !current.is_empty() {
        groups.push(current);
    }

    let mut out = Vec::with_capacity(groups.len());
    for group in groups {
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = 0.0f32;
        let mut y1 = 0.0f32;
        let mut joined = String::new();
        for (idx, (t, wx0, wy0, wx1, wy1)) in group.iter().enumerate() {
            if idx > 0 {
                let prev_is_cjk = joined.chars().last().is_some_and(is_cjk);
                let cur_is_cjk = t.chars().next().is_some_and(is_cjk);
                if !(prev_is_cjk && cur_is_cjk) {
                    joined.push(' ');
                }
            }
            joined.push_str(t);
            x0 = x0.min(*wx0);
            y0 = y0.min(*wy0);
            x1 = x1.max(*wx1);
            y1 = y1.max(*wy1);
        }
        let trimmed = joined.trim();
        if trimmed.is_empty() || x1 <= x0 || y1 <= y0 {
            continue;
        }
        let rx = (x0.floor().max(0.0) as u32).min(img_w.saturating_sub(1));
        let ry = (y0.floor().max(0.0) as u32).min(img_h.saturating_sub(1));
        let rw = (x1.ceil().max(0.0) as u32).saturating_sub(rx).min(img_w.saturating_sub(rx));
        let rh = (y1.ceil().max(0.0) as u32).saturating_sub(ry).min(img_h.saturating_sub(ry));
        if rw >= 6 && rh >= 6 {
            out.push(OcrItem {
                text: trimmed.chars().take(80).collect(),
                rect: [rx, ry, rw, rh],
            });
        }
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

fn spawn_worker_thread(ready_tx: Option<mpsc::SyncSender<bool>>) -> Option<mpsc::SyncSender<OcrJob>> {
    let (send, jobs) = mpsc::sync_channel::<OcrJob>(1);
    let spawned = std::thread::Builder::new()
        .name("nova-ocr".into())
        .spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                if let Some(tx) = ready_tx {
                    let _ = tx.send(false);
                }
                return;
            }
            match OcrEngine::TryCreateFromUserProfileLanguages() {
                Ok(engine) => {
                    OCR_ENGINE_READY.store(true, Ordering::Release);
                    if let Some(tx) = ready_tx {
                        let _ = tx.send(true);
                    }
                    // Pre-warm Windows' WinRT OCR language dictionary on a tiny 32×32 blank frame
                    // ONLY if no real job is already waiting in the queue — eliminating cold-start
                    // 0-result timeouts on the very first observation frame!
                    match jobs.try_recv() {
                        Ok(first_job) => first_job(&engine),
                        Err(mpsc::TryRecvError::Empty) => {
                            let blank = vec![255u8; 32 * 32 * 4];
                            let _ = run_ocr(
                                &engine,
                                &blank,
                                32,
                                32,
                                1,
                                Instant::now() + Duration::from_millis(800),
                                None,
                            );
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            CoUninitialize();
                            return;
                        }
                    }
                    for job in jobs {
                        job(&engine);
                    }
                }
                Err(_) => {
                    OCR_UNAVAILABLE.store(true, Ordering::Release);
                    if let Some(tx) = ready_tx {
                        let _ = tx.send(false);
                    }
                }
            }
            CoUninitialize();
        })
        .is_ok();
    spawned.then_some(send)
}

/// Non-blocking asynchronous WinRT `OcrEngine` pre-warm (called on app startup or first Jianlai entry)
/// so COM + `OcrEngine` + Windows' OCR language dictionary are already hot before `observationSequence: 1`.
pub(super) fn warm_up() {
    if OCR_UNAVAILABLE.load(Ordering::Acquire) || OCR_ENGINE_READY.load(Ordering::Acquire) {
        return;
    }
    let mut slot = lock_worker();
    if slot.is_none() && !OCR_UNAVAILABLE.load(Ordering::Acquire) {
        if let Some(sender) = spawn_worker_thread(None) {
            *slot = Some(sender);
        }
    }
}

fn ensure_worker(slot: &mut Option<mpsc::SyncSender<OcrJob>>) -> bool {
    if OCR_UNAVAILABLE.load(Ordering::Acquire) {
        return false;
    }
    if slot.is_some() {
        return true;
    }
    let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
    let Some(send) = spawn_worker_thread(Some(ready_tx)) else {
        return false;
    };
    match ready_rx.recv_timeout(WORKER_READY_TIMEOUT) {
        Ok(true) => {
            *slot = Some(send);
            true
        }
        Ok(false) => false,
        Err(_) => {
            *slot = Some(send);
            true
        }
    }
}

/// Runs local Windows OCR moving `image` directly (zero extra `Vec<u8>` clone before worker send),
/// waking immediately via `AsyncOperationCompletedHandler` and cancelling on timeout/abort.
/// Separates one-time WinRT `OcrEngine`/dictionary cold-init from the per-frame recognition budget
/// so `observationSequence: 1` never returns 0 OCR items due to engine cold-load.
pub(super) fn recognize_controls_owned(
    image: RgbaImage,
    max_items: usize,
    timeout: Duration,
) -> Vec<OcrItem> {
    if OCR_UNAVAILABLE.load(Ordering::Acquire) {
        return Vec::new();
    }
    let (w, h) = image.dimensions();
    if w < 16 || h < 16 || w > 4096 || h > 4096 || max_items == 0 || timeout.is_zero() {
        return Vec::new();
    }
    let limit = max_items.min(MAX_OCR_ITEMS);
    let rgba = image.into_raw();
    let cancel = super::ACTIVE_CANCELLED.with(|c| c.borrow().clone());
    let cancel_worker = cancel.clone();

    let mut slot = lock_worker();
    if !ensure_worker(&mut slot) {
        return Vec::new();
    }
    // Grant one-time cold-start grace (up to 650ms) AFTER worker/engine init completes so
    // first-frame dictionary loading never truncates recognition to 0 items!
    let is_cold = !OCR_FIRST_RECOGNITION_DONE.load(Ordering::Acquire);
    let eff_timeout = effective_ocr_timeout(timeout, !is_cold);
    let wait_deadline = Instant::now() + eff_timeout + if is_cold { Duration::from_millis(120) } else { Duration::ZERO };
    let (tx, rx) = mpsc::channel();
    let job: OcrJob = Box::new(move |engine| {
        if cancel_worker
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
        {
            return;
        }
        let run_deadline = Instant::now() + eff_timeout;
        let items = run_ocr(
            engine,
            &rgba,
            w,
            h,
            limit,
            run_deadline,
            cancel_worker.as_deref(),
        )
        .unwrap_or_default();
        let _ = tx.send(items);
    });

    let sent = match slot.as_ref() {
        Some(sender) => match sender.try_send(job) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                *slot = None;
                false
            }
            Err(mpsc::TrySendError::Full(_)) => false,
        },
        None => false,
    };
    drop(slot);
    if !sent {
        return Vec::new();
    }
    loop {
        if super::is_cancelled() {
            return Vec::new();
        }
        let rem = wait_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Vec::new();
        }
        match rx.recv_timeout(rem.min(Duration::from_millis(25))) {
            Ok(items) => return items,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Vec::new(),
        }
    }
}

#[allow(dead_code)]
pub(super) fn recognize_controls_budgeted(
    image: &RgbaImage,
    max_items: usize,
    timeout: Duration,
) -> Vec<OcrItem> {
    recognize_controls_owned(image.clone(), max_items, timeout)
}

/// Fast (`<1ms`) pure-Rust low-contrast text enhancer for subtle light-grey-on-white (`#A8A8A8`
/// on `#FFFFFF`, e.g. `"搜索中"`, `"加载中"`, `"Loading..."`) or dark-grey-on-black UI placeholders.
/// Returns `None` on mid-tone / photographic surfaces so normal high-contrast images stay untouched.
pub(super) fn enhance_low_contrast_text_for_ocr(src: &RgbaImage) -> Option<RgbaImage> {
    let (w, h) = src.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    let raw = src.as_raw();
    let wu = w as usize;
    let hu = h as usize;
    let mut samples: Vec<u8> = Vec::with_capacity(256);
    let step_y = (hu / 16).max(1);
    let step_x = (wu / 16).max(1);
    let mut y = step_y / 2;
    while y < hu {
        let rbase = y * wu;
        let mut x = step_x / 2;
        while x < wu {
            let off = (rbase + x) * 4;
            let lum = ((77 * raw[off] as u32 + 150 * raw[off + 1] as u32 + 29 * raw[off + 2] as u32)
                >> 8) as u8;
            samples.push(lum);
            x += step_x;
        }
        y += step_y;
    }
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable();
    let median_bg = samples[samples.len() / 2];
    let light_mode = if median_bg >= 180 {
        true
    } else if median_bg <= 75 {
        false
    } else {
        return None;
    };

    let mut out = vec![0u8; raw.len()];
    if light_mode {
        for (dst, px) in out.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
            dst[0] = 255u8.saturating_sub(((255 - px[0]) as u32 * 12 / 5).min(255) as u8);
            dst[1] = 255u8.saturating_sub(((255 - px[1]) as u32 * 12 / 5).min(255) as u8);
            dst[2] = 255u8.saturating_sub(((255 - px[2]) as u32 * 12 / 5).min(255) as u8);
            dst[3] = 255;
        }
    } else {
        for (dst, px) in out.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
            dst[0] = ((px[0] as u32 * 12 / 5).min(255)) as u8;
            dst[1] = ((px[1] as u32 * 12 / 5).min(255)) as u8;
            dst[2] = ((px[2] as u32 * 12 / 5).min(255)) as u8;
            dst[3] = 255;
        }
    }
    RgbaImage::from_raw(w, h, out)
}

#[inline]
fn ocr_symbol_noise_count(text: &str) -> usize {
    text.chars()
        .filter(|&c| {
            !c.is_whitespace()
                && !c.is_alphanumeric()
                && !is_cjk(c)
                && !matches!(c, ':' | '%' | '.' | '/' | '-' | '+' | '(' | ')' | '[' | ']' | '：' | '！' | '？')
        })
        .count()
}

/// Runs fast WinRT OCR on a popup crop and, ONLY when the raw pass returns sparse results (`<= 3`
/// items) with remaining timeout budget, performs one low-contrast fallback pass to recover faint
/// grey placeholders (`"搜索中"`, `"加载中"`, `"Loading..."`) without degrading crisp raw labels.
pub(super) fn recognize_popup_controls_with_low_contrast_fallback(
    image: RgbaImage,
    max_items: usize,
    timeout: Duration,
) -> Vec<OcrItem> {
    let started = Instant::now();
    let boost_candidate = if timeout >= Duration::from_millis(60) {
        enhance_low_contrast_text_for_ocr(&image)
    } else {
        None
    };
    let mut items = recognize_controls_owned(image, max_items, timeout);
    let rem = timeout.saturating_sub(started.elapsed());
    let has_garble = items.iter().any(|it| ocr_symbol_noise_count(&it.text) > 0);
    if (items.len() <= 3 || has_garble) && rem >= Duration::from_millis(30) {
        if let Some(boosted) = boost_candidate {
            let extra = recognize_controls_owned(boosted, max_items, rem);
            for cand in extra {
                let cx = cand.rect[0] + cand.rect[2] / 2;
                let cy = cand.rect[1] + cand.rect[3] / 2;
                if let Some(existing) = items.iter_mut().find(|ex| {
                    let [ex0, ey0, ew, eh] = ex.rect;
                    cx >= ex0.saturating_sub(6)
                        && cx <= ex0.saturating_add(ew).saturating_add(6)
                        && cy >= ey0.saturating_sub(6)
                        && cy <= ey0.saturating_add(eh).saturating_add(6)
                }) {
                    let ex_noise = ocr_symbol_noise_count(&existing.text);
                    let cand_noise = ocr_symbol_noise_count(&cand.text);
                    if ex_noise > cand_noise {
                        *existing = cand;
                    }
                } else if items.len() < max_items {
                    items.push(cand);
                }
            }
        }
    }
    items
}

fn run_ocr(
    engine: &OcrEngine,
    rgba: &[u8],
    width: u32,
    height: u32,
    limit: usize,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> windows::core::Result<Vec<OcrItem>> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(rgba)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Rgba8,
        width as i32,
        height as i32,
    )?;
    let op = engine.RecognizeAsync(&bitmap)?;
    let op_ctrl = op.clone();
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let waker = condvar_waker(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(op.into_future());

    let result = loop {
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(Ok(res)) => break res,
            std::task::Poll::Ready(Err(_)) => {
                let _ = op_ctrl.Close();
                return Ok(Vec::new());
            }
            std::task::Poll::Pending => {}
        }
        if Instant::now() >= deadline || cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            let _ = op_ctrl.Cancel();
            let _ = op_ctrl.Close();
            return Ok(Vec::new());
        }
        let (lock, cv) = &*signal;
        let mut notified = lock.lock().unwrap_or_else(|p| p.into_inner());
        if !*notified {
            let slice = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20));
            let (next, _) = cv.wait_timeout(notified, slice).unwrap_or_else(|p| p.into_inner());
            notified = next;
        }
        *notified = false;
    };
    let _ = op_ctrl.Close();
    OCR_FIRST_RECOGNITION_DONE.store(true, Ordering::Release);
    let lines = result.Lines()?;
    let mut line_words_list: Vec<Vec<(String, [f32; 4])>> = Vec::new();
    let mut all_words: Vec<(String, [f32; 4])> = Vec::new();
    for line in lines {
        let words_iter = line.Words()?;
        let mut word_boxes: Vec<(String, [f32; 4])> = Vec::new();
        for word in words_iter {
            let text = word.Text()?.to_string();
            let r = word.BoundingRect()?;
            let entry = (text, [r.X, r.Y, r.Width, r.Height]);
            all_words.push(entry.clone());
            word_boxes.push(entry);
        }
        if !word_boxes.is_empty() {
            line_words_list.push(word_boxes);
        }
    }
    let mut items = Vec::new();
    for word_boxes in &line_words_list {
        for phrase in split_line_words_into_phrases(word_boxes, width, height) {
            if is_saturated_round_emoji_false_positive(rgba, width, height, &phrase.text, phrase.rect)
                || is_isolated_circular_icon_ocr_misread(&phrase, &all_words, width, height)
            {
                continue;
            }
            items.push(phrase);
            if items.len() >= limit {
                return Ok(items);
            }
        }
    }
    Ok(items)
}

/// Suppresses isolated single-char circle-lookalike OCR misreads (`"0"`, `"O"`, `"o"`, `"Q"`, `"@"`, `"〇"`)
/// produced when WinRT OCR misreads monochrome circular toolbar icons (`🔍`, `😊`, `🤍`, `⚙️`, `🔊`, `🔘`),
/// allowing `detect_visual_icon_glyphs` to emit clean `[id] 图标 @(cx, cy)` targets instead, while
/// preserving genuine `"0"` / `"O"` text next to digits/labels (`"10:30"`, `"0条"`, `"Count: 0"`) or in
/// numeric keypads / table columns.
pub(super) fn is_isolated_circular_icon_ocr_misread(
    phrase: &OcrItem,
    all_words: &[(String, [f32; 4])],
    img_w: u32,
    img_h: u32,
) -> bool {
    let trimmed = phrase.text.trim();
    if trimmed.chars().count() != 1
        || !trimmed
            .chars()
            .all(|c| matches!(c, '0' | 'O' | 'o' | 'Q' | '@' | '〇' | '°'))
    {
        return false;
    }
    let [rx, ry, rw, rh] = phrase.rect;
    let max_icon_px = if img_w.max(img_h) > 720 { 56u32 } else { 40u32 };
    if rw < 9 || rh < 9 || rw > max_icon_px || rh > max_icon_px {
        return false;
    }
    let ratio = rw as f32 / rh as f32;
    if !(0.65..=1.55).contains(&ratio) {
        return false;
    }

    let p_x0 = rx as f32;
    let p_y0 = ry as f32;
    let p_x1 = (rx + rw) as f32;
    let p_y1 = (ry + rh) as f32;
    let p_cx = p_x0 + (rw as f32) * 0.5;
    let p_cy = p_y0 + (rh as f32) * 0.5;
    let h_gap_limit = if img_w.max(img_h) > 720 {
        (rh as f32 * 1.15).clamp(24.0, 48.0)
    } else {
        24.0
    };

    let mut vertical_numeric_peers = 0u32;
    for (w_txt, [wx, wy, ww, wh]) in all_words {
        let wt = w_txt.trim();
        if wt.is_empty() || *ww <= 0.0 || *wh <= 0.0 {
            continue;
        }
        if (wx - p_x0).abs() < 2.5
            && (wy - p_y0).abs() < 2.5
            && (ww - rw as f32).abs() < 3.5
            && (wh - rh as f32).abs() < 3.5
        {
            continue;
        }
        let is_circle_only = wt.chars().count() == 1
            && wt
                .chars()
                .all(|c| matches!(c, '0' | 'O' | 'o' | 'Q' | '@' | '〇' | '°'));
        if is_circle_only {
            continue;
        }
        let has_real_text = wt.chars().any(|c| {
            c.is_alphanumeric()
                || is_cjk(c)
                || matches!(c, ':' | '%' | '.' | '/' | '-' | '+' | '¥' | '$')
        });
        if !has_real_text {
            continue;
        }

        let w_x1 = wx + ww;
        let w_y1 = wy + wh;
        let w_cx = wx + ww * 0.5;
        let w_cy = wy + wh * 0.5;
        let max_h = (rh as f32).max(*wh);
        let same_baseline = *wy < p_y1 && w_y1 > p_y0 && (w_cy - p_cy).abs() <= max_h * 0.75;
        let edge_gap_x = (*wx - p_x1).max(p_x0 - w_x1);
        if same_baseline && edge_gap_x <= h_gap_limit {
            return false;
        }

        if trimmed == "0" {
            let is_numeric_peer = wt
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | '%'))
                && wt.chars().any(|c| c.is_ascii_digit());
            if is_numeric_peer {
                if same_baseline && edge_gap_x <= max_h * 2.8 {
                    return false;
                }
                let edge_gap_y = (*wy - p_y1).max(p_y0 - w_y1);
                if (w_cx - p_cx).abs() <= max_h * 0.85 && edge_gap_y <= max_h * 4.5 {
                    vertical_numeric_peers += 1;
                    if vertical_numeric_peers >= 2 {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Rejects Windows OCR single/double circle-glyph hallucinations (`"0"`, `"O"`, `"o"`, `"Q"`, `"@"`)
/// produced over high-saturation colored emoji faces (e.g. yellow WeChat/Emoji-picker faces in `c1d64fab`),
/// while keeping genuine `"0"` / `"O"` text on monochrome UI backgrounds or crisp white-ink badges.
pub(super) fn is_saturated_round_emoji_false_positive(
    rgba: &[u8],
    width: u32,
    height: u32,
    text: &str,
    rect: [u32; 4],
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 2
        || !trimmed
            .chars()
            .all(|c| matches!(c, '0' | 'O' | 'o' | 'Q' | '@' | '°' | '〇'))
    {
        return false;
    }
    let [rx, ry, rw, rh] = rect;
    if rw == 0 || rh == 0 || rw > 64 || rh > 64 || width == 0 || height == 0 {
        return false;
    }
    let ratio = rw as f32 / rh as f32;
    if !(0.45..=2.2).contains(&ratio) {
        return false;
    }
    let x0 = rx.min(width.saturating_sub(1)) as usize;
    let y0 = ry.min(height.saturating_sub(1)) as usize;
    let x1 = rx.saturating_add(rw).min(width) as usize;
    let y1 = ry.saturating_add(rh).min(height) as usize;
    if x1 <= x0 || y1 <= y0 || rgba.len() < (width as usize * height as usize * 4) {
        return false;
    }
    let wu = width as usize;
    let mut total = 0u32;
    let mut high_sat = 0u32;
    let mut warm_emoji = 0u32;
    let mut crisp_white = 0u32;

    for y in y0..y1 {
        let rbase = y * wu;
        for x in x0..x1 {
            let off = (rbase + x) * 4;
            let r = rgba[off];
            let g = rgba[off + 1];
            let b = rgba[off + 2];
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let sat = max_c - min_c;
            total += 1;
            if sat >= 65 && max_c >= 145 {
                high_sat += 1;
            }
            if r >= 185 && g >= 120 && r.saturating_sub(b) >= 75 {
                warm_emoji += 1;
            }
            if min_c >= 235 && sat <= 18 {
                crisp_white += 1;
            }
        }
    }
    if total == 0 {
        return false;
    }
    // Warm yellow/amber emoji fill (`>= 25%` warm yellow) or `>= 35%` high-saturation colored fill
    // without crisp white text strokes (`< 18%` pure white).
    warm_emoji * 4 >= total || (high_sat * 20 >= total * 7 && crisp_white * 100 < total * 18)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_gap_splits_toolbar_buttons_while_preserving_phrases() {
        let words = vec![
            ("发送".to_string(), [10.0, 20.0, 28.0, 16.0]),
            ("消息".to_string(), [42.0, 20.0, 28.0, 16.0]),
            ("取消".to_string(), [130.0, 20.0, 28.0, 16.0]),
        ];
        let items = split_line_words_into_phrases(&words, 400, 100);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "发送消息");
        assert_eq!(items[0].rect, [10, 20, 60, 16]);
        assert_eq!(items[1].text, "取消");
        assert_eq!(items[1].rect, [130, 20, 28, 16]);

        let en = vec![
            ("Save".to_string(), [10.0, 10.0, 32.0, 14.0]),
            ("As".to_string(), [47.0, 10.0, 18.0, 14.0]),
            ("Cancel".to_string(), [120.0, 10.0, 44.0, 14.0]),
        ];
        let en_items = split_line_words_into_phrases(&en, 400, 100);
        assert_eq!(en_items.len(), 2);
        assert_eq!(en_items[0].text, "Save As");
        assert_eq!(en_items[1].text, "Cancel");
    }

    #[test]
    fn detect_visual_icon_glyphs_finds_toolbar_and_sidebar_icons_while_rejecting_photos_and_avatars() {
        use xcap::image::Rgba;

        let mut img = RgbaImage::from_pixel(830, 580, Rgba([248, 248, 248, 255]));
        // Left gray sidebar (`x = 0..56`, luma ~188)
        for y in 0..580 {
            for x in 0..56 {
                img.put_pixel(x, y, Rgba([188, 188, 194, 255]));
            }
        }
        // Helper to draw crisp outline/multi-stroke icon glyphs
        let draw_ring = |im: &mut RgbaImage, cx: i32, cy: i32, r: i32, col: [u8; 4]| {
            for dy in -r..=r {
                for dx in -r..=r {
                    let d2 = dx * dx + dy * dy;
                    if d2 >= (r - 1) * (r - 1) && d2 <= r * r {
                        im.put_pixel((cx + dx) as u32, (cy + dy) as u32, Rgba(col));
                    }
                }
            }
        };
        let ink = [96, 98, 102, 255];

        // 1. Bottom horizontal icon toolbar (`😊`, `📦`, `📁`, `✂` multi-stroke, plus OCR-covered `🎤`):
        //    Centers at `(310, 548)`, `(344, 548)`, `(378, 548)`, `(412, 548)` + masked `(460, 548)`.
        // `😊` at (310, 548)
        draw_ring(&mut img, 310, 548, 7, ink);
        img.put_pixel(308, 546, Rgba(ink));
        img.put_pixel(308, 547, Rgba(ink));
        img.put_pixel(312, 546, Rgba(ink));
        img.put_pixel(312, 547, Rgba(ink));
        for dx in -2..=2 {
            img.put_pixel((310 + dx) as u32, 551, Rgba(ink));
        }

        // `📦` box icon at (344, 548) (`15x15`)
        for i in -7..=7 {
            img.put_pixel((344 + i) as u32, 541, Rgba(ink));
            img.put_pixel((344 + i) as u32, 555, Rgba(ink));
            img.put_pixel(337, (548 + i) as u32, Rgba(ink));
            img.put_pixel(351, (548 + i) as u32, Rgba(ink));
        }

        // `📁` folder icon at (378, 548) (`16x14`)
        for x in 370..=385 {
            img.put_pixel(x, 543, Rgba(ink));
            img.put_pixel(x, 554, Rgba(ink));
        }
        for y in 542..=554 {
            img.put_pixel(370, y, Rgba(ink));
            img.put_pixel(385, y, Rgba(ink));
        }

        // `✂` multi-stroke scissors at (412, 548) (two separate handle rings + X blades within <=5px gap!)
        draw_ring(&mut img, 408, 552, 3, ink);
        draw_ring(&mut img, 416, 552, 3, ink);
        for t in 0..9 {
            img.put_pixel((408 + t) as u32, (549 - t) as u32, Rgba(ink));
            img.put_pixel((416 - t) as u32, (549 - t) as u32, Rgba(ink));
        }

        // Masked `🎤` at (460, 548) — covered by `existing_rects`, must NOT emit a duplicate!
        draw_ring(&mut img, 460, 548, 7, ink);

        // 2. Top-right header toolbar (`💬` at (710, 30), `📞` at (748, 30), `⋯` 3-dot ellipsis at (786, 30)):
        draw_ring(&mut img, 710, 30, 7, ink);
        draw_ring(&mut img, 748, 30, 7, ink);
        for dot_cx in [780u32, 786, 792] {
            for dy in 29..=31 {
                for dx in (dot_cx - 1)..=(dot_cx + 1) {
                    img.put_pixel(dx, dy, Rgba(ink));
                }
            }
        }

        // 3. Left vertical sidebar icons (`x = 28`, `y = 140, 184, 228`):
        for sy in [140i32, 184, 228] {
            draw_ring(&mut img, 28, sy, 8, [92, 94, 98, 255]);
        }

        // 4. Cat photo / meme interior (`x = 560..740, y = 90..210`) — high-contrast noisy texture, MUST NOT spam!
        for y in 90..210u32 {
            for x in 560..740u32 {
                let r = ((x.wrapping_mul(73) ^ y.wrapping_mul(151)) & 0xFF) as u8;
                let g = ((x.wrapping_mul(19) + y.wrapping_mul(97)) & 0xFF) as u8;
                let b = ((x.wrapping_mul(43) ^ y.wrapping_mul(31)) & 0xFF) as u8;
                img.put_pixel(x, y, Rgba([r, g, b, 255]));
            }
        }

        // 5. Photographic square contact avatars (`x = 76..110`, `y = 130, 195, 260`) — dense multi-color squares, MUST NOT match!
        for ay in [130u32, 195, 260] {
            for y in ay..(ay + 34) {
                for x in 76..110u32 {
                    let r = ((x * 29 + y * 13) & 0xFF) as u8;
                    let g = ((x * 61 ^ y * 47) & 0xFF) as u8;
                    let b = ((x * 17 + y * 83) & 0xFF) as u8;
                    img.put_pixel(x, y, Rgba([r, g, b, 255]));
                }
            }
        }

        let existing = vec![[451u32, 539, 18, 18]];
        let t0 = Instant::now();
        let glyphs = detect_visual_icon_glyphs(&img, &existing, 24);
        let elapsed = t0.elapsed();
        let budget = if cfg!(debug_assertions) {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(5)
        };
        assert!(
            elapsed < budget,
            "visual icon glyph detector must stay ultra-fast (<{budget:?}), took {elapsed:?}"
        );

        let near = |tx: i32, ty: i32| {
            glyphs.iter().any(|g| {
                (g.center.0 as i32 - tx).abs() <= 3 && (g.center.1 as i32 - ty).abs() <= 3
            })
        };
        for &(tx, ty, label) in &[
            (310, 548, "😊"),
            (344, 548, "📦"),
            (378, 548, "📁"),
            (412, 548, "✂"),
            (710, 30, "💬"),
            (748, 30, "📞"),
            (786, 30, "⋯"),
            (28, 140, "sidebar-1"),
            (28, 184, "sidebar-2"),
            (28, 228, "sidebar-3"),
        ] {
            assert!(near(tx, ty), "missing expected icon {label} near ({tx},{ty}), got {glyphs:?}");
        }
        assert!(!near(460, 548), "already-covered OCR/UIA rect must not be duplicated");
        assert!(
            !glyphs.iter().any(|g| (555..=745).contains(&g.center.0) && (85..=215).contains(&g.center.1)),
            "photo/meme interior must emit 0 false icon badges: {glyphs:?}"
        );
        assert!(
            !glyphs.iter().any(|g| (72..=114).contains(&g.center.0)),
            "photographic contact avatars must not be misclassified as vector icons: {glyphs:?}"
        );
    }

    #[test]
    fn detect_visual_icon_glyphs_matches_live_wechat_session_screenshot() {
        let shot_path = std::path::Path::new(
            r"C:\Users\41406\.novadev\desktop-shots\a77744ae4ebeadce\89956e54-9296-4d96-99c8-21017c76180d-monitor-65537.jpg",
        );
        if !shot_path.exists() {
            return;
        }
        let full = xcap::image::open(shot_path).unwrap().to_rgba8();
        // WeChat client body inside `1356×848` screenshot (`wx=80, cy0=72, cw=830, ch=582`)
        let (cx0, cy0, cw, ch) = (80u32, 72u32, 830u32, 582u32);
        let client = xcap::image::imageops::crop_imm(&full, cx0, cy0, cw, ch).to_image();
        // Mask already-stamped `[26]` (`🎤` at shot `(538, 621)`) & `[33]` (`🔊` at shot `(813, 621)`)
        let existing = vec![[530 - cx0, 612 - cy0, 18, 18], [804 - cx0, 612 - cy0, 18, 18]];
        let glyphs = detect_visual_icon_glyphs(&client, &existing, 24);
        let shot_centers: Vec<(i32, i32)> = glyphs
            .iter()
            .map(|g| ((cx0 + g.center.0) as i32, (cy0 + g.center.1) as i32))
            .collect();

        // Verify `😊` ~(390, 621) (within <=4px of true visual center!), `📦` ~(424, 621), `📁` ~(458, 621), `✂` ~(492, 620)
        for &(tx, ty, name) in &[
            (390, 621, "😊"),
            (424, 621, "📦"),
            (458, 621, "📁"),
            (492, 620, "✂"),
            (795, 102, "💬"),
            (842, 102, "📞"),
            (876, 102, "⋯"),
        ] {
            assert!(
                shot_centers
                    .iter()
                    .any(|&(x, y)| (x - tx).abs() <= 4 && (y - ty).abs() <= 4),
                "live WeChat screenshot missing {name} near ({tx},{ty}); detected={shot_centers:?}"
            );
        }
        // Cat meme (`x=710..836, y=124..180` in shot coords) must have ZERO false icon badges!
        assert!(
            !shot_centers
                .iter()
                .any(|&(x, y)| (710..=836).contains(&x) && (124..=180).contains(&y)),
            "cat photo interior must NOT be spammed with false icon badges: {shot_centers:?}"
        );
    }

    #[test]
    fn filters_saturated_yellow_emoji_zero_hallucinations_while_keeping_real_ui_zeros() {
        use xcap::image::Rgba;

        // 1. Yellow round emoji face (`RGB(255, 204, 52)` + brown eyes/mouth) -> `"0"` / `"O"` / `"o"` rejected!
        let mut emoji_img = RgbaImage::from_pixel(40, 40, Rgba([250, 250, 250, 255]));
        for y in 6..34u32 {
            for x in 6..34u32 {
                let dx = x as i32 - 20;
                let dy = y as i32 - 20;
                if dx * dx + dy * dy <= 144 {
                    emoji_img.put_pixel(x, y, Rgba([255, 204, 52, 255]));
                }
            }
        }
        for bad in ["0", "O", "o", "00"] {
            assert!(
                is_saturated_round_emoji_false_positive(emoji_img.as_raw(), 40, 40, bad, [6, 6, 28, 28]),
                "expected `{bad}` over yellow emoji face to be filtered"
            );
        }
        // Real words/numbers (`"OK"`, `"10"`, `"保存"`) are NEVER filtered even over colored backgrounds!
        for real in ["OK", "10", "保存"] {
            assert!(
                !is_saturated_round_emoji_false_positive(emoji_img.as_raw(), 40, 40, real, [6, 6, 28, 28]),
                "real text `{real}` must never be filtered"
            );
        }

        // 2. Monochrome dark `"0"` on white/gray UI background -> kept!
        let mut ui_img = RgbaImage::from_pixel(40, 40, Rgba([248, 248, 250, 255]));
        for y in 10..30u32 {
            ui_img.put_pixel(14, y, Rgba([40, 42, 46, 255]));
            ui_img.put_pixel(26, y, Rgba([40, 42, 46, 255]));
        }
        assert!(
            !is_saturated_round_emoji_false_positive(ui_img.as_raw(), 40, 40, "0", [12, 8, 16, 24]),
            "monochrome UI '0' must be preserved"
        );
    }

    #[test]
    fn demotes_isolated_circular_icon_ocr_misreads_and_rejects_2d_emoji_grids_in_926bd70e() {
        use xcap::image::Rgba;

        // 1. Isolated square circle-lookalike OCR tokens (`"0"`, `"O"`, `"o"`, `"Q"`, `"@"`, `"〇"`)
        //    on a toolbar row are suppressed even when multiple circular icons sit 45px apart,
        //    whereas `"0"` adjacent to labels/digits (`"0 条"`, `"Count: 0"`, `"10: 0"`) or in a
        //    numeric keypad/column is preserved!
        let toolbar_words = vec![
            ("0".to_string(), [199.0, 575.0, 14.0, 14.0]),
            ("O".to_string(), [244.0, 575.0, 15.0, 15.0]),
            ("0".to_string(), [291.0, 575.0, 14.0, 15.0]),
            ("Q".to_string(), [382.0, 576.0, 15.0, 14.0]),
        ];
        for (txt, r) in &toolbar_words {
            let item = OcrItem {
                text: txt.clone(),
                rect: [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32],
            };
            assert!(
                is_isolated_circular_icon_ocr_misread(&item, &toolbar_words, 600, 620),
                "isolated circular toolbar icon `{txt}` should be suppressed"
            );
        }

        // Adjacent CJK/label within 24px on same baseline preserves real `"0"`:
        let labeled_words = vec![
            ("Count:".to_string(), [100.0, 200.0, 42.0, 16.0]),
            ("0".to_string(), [158.0, 200.0, 14.0, 16.0]),
        ];
        assert!(!is_isolated_circular_icon_ocr_misread(
            &OcrItem { text: "0".into(), rect: [158, 200, 14, 16] },
            &labeled_words,
            600,
            400,
        ));
        // Numeric column (`"12"`, `"5"`, `"0"`) preserves real `"0"`:
        let table_words = vec![
            ("12".to_string(), [296.0, 120.0, 20.0, 16.0]),
            ("5".to_string(), [300.0, 148.0, 12.0, 16.0]),
            ("0".to_string(), [300.0, 176.0, 14.0, 16.0]),
        ];
        assert!(!is_isolated_circular_icon_ocr_misread(
            &OcrItem { text: "0".into(), rect: [300, 176, 14, 16] },
            &table_words,
            600,
            400,
        ));

        // 2. Synthetic 4×4 monochrome 2D grid (`x = 200..320, y = 120..240`, 40px pitch) vs
        //    1D horizontal bottom toolbar + 1D vertical left sidebar sharing an L-corner `(40, 340)`:
        let mut grid_img = RgbaImage::from_pixel(440, 380, Rgba([250, 250, 250, 255]));
        let draw_ring = |im: &mut RgbaImage, cx: i32, cy: i32, r: i32, col: [u8; 4]| {
            for dy in -r..=r {
                for dx in -r..=r {
                    let d2 = dx * dx + dy * dy;
                    if d2 >= (r - 1) * (r - 1) && d2 <= r * r {
                        im.put_pixel((cx + dx) as u32, (cy + dy) as u32, Rgba(col));
                    }
                }
            }
        };
        let ink = [88, 90, 94, 255];
        for gy in [120, 160, 200, 240] {
            for gx in [200, 240, 280, 320] {
                draw_ring(&mut grid_img, gx, gy, 7, ink);
            }
        }
        // 1D vertical sidebar `(40, 220), (40, 260), (40, 300), (40, 340)` + 1D horizontal toolbar `(40, 340), (84, 340), (128, 340), (172, 340)`
        for sy in [220, 260, 300, 340] {
            draw_ring(&mut grid_img, 40, sy, 7, ink);
        }
        for tx in [84, 128, 172] {
            draw_ring(&mut grid_img, tx, 340, 7, ink);
        }
        let syn_glyphs = detect_visual_icon_glyphs(&grid_img, &[], 24);
        assert!(
            !syn_glyphs
                .iter()
                .any(|g| (185..=335).contains(&g.center.0) && (105..=255).contains(&g.center.1)),
            "4x4 monochrome 2D grid must be 100% excluded: {syn_glyphs:?}"
        );
        for &(ex, ey) in &[(40i32, 220i32), (40, 340), (84, 340), (172, 340)] {
            assert!(
                syn_glyphs.iter().any(|g| (g.center.0 as i32 - ex).abs() <= 2 && (g.center.1 as i32 - ey).abs() <= 2),
                "1D sidebar/toolbar icon ({ex},{ey}) including L-corner must be preserved: {syn_glyphs:?}"
            );
        }

        // 3. Live session `926bd70e` (`b204` Line 13/14) verification:
        let shot_path = std::path::Path::new(
            r"C:\Users\41406\.novadev\desktop-shots\d960e11d98d723d1\926bd70e-b167-469c-ace3-07e614974a96-monitor-65537.jpg",
        );
        if !shot_path.exists() {
            return;
        }
        let full = xcap::image::open(shot_path).unwrap().to_rgba8();
        let (px0, py0, pw, ph) = (176u32, 155u32, 439u32, 449u32);
        let raw_popup = xcap::image::imageops::crop_imm(&full, px0, py0, pw, ph).to_image();

        // Even on the already-annotated JPEG directly, the 8×6 2D yellow emoji grid emits 0 false `图标`!
        let raw_glyphs = detect_visual_icon_glyphs(&raw_popup, &[], 24);
        assert!(
            !raw_glyphs.iter().any(|g| {
                let sy = py0 + g.center.1;
                (295..=562).contains(&sy) || (220..=252).contains(&sy)
            }),
            "2D yellow emoji grid & recent-emoji row in 926bd70e must emit 0 `图标`: {raw_glyphs:?}"
        );

        // Strip baked-in `draw_som_raw` dark badge pills (`y = 560..574` on bottom bar + grid pills)
        // and 1px colored SoM borders around bottom toolbar icons to recover the clean popup frame:
        let mut clean_popup = raw_popup.clone();
        // Erase badge pills (`y_shot = 560..=574`) and 1px colored box outlines on the bottom toolbar (`y_shot = 574..=591`)
        for sy in 560..=591u32 {
            for sx in 190..=450u32 {
                let lx = sx - px0;
                let ly = sy - py0;
                let p = *clean_popup.get_pixel(lx, ly);
                let mx = p[0].max(p[1]).max(p[2]);
                let mn = p[0].min(p[1]).min(p[2]);
                let sat = mx - mn;
                // Dark SoM pill (`sy <= 574`) or saturated colored 1px SoM box border (`sat >= 22`)
                if sy <= 574 || sat >= 22 {
                    clean_popup.put_pixel(lx, ly, Rgba([255, 255, 255, 255]));
                }
            }
        }

        // Run real WinRT OCR (2x upscaled matching native `932×954` HiDPI crop) + `detect_visual_icon_glyphs`:
        let hidpi_popup = xcap::image::imageops::resize(
            &clean_popup,
            pw * 2,
            ph * 2,
            xcap::image::imageops::FilterType::Triangle,
        );
        let ocr_items = recognize_controls_owned(hidpi_popup, 48, Duration::from_millis(500));
        for bad_icon_pt in [(206i32, 582i32), (251, 582), (298, 582)] {
            assert!(
                !ocr_items.iter().any(|it| {
                    let cx = px0 as i32 + ((it.rect[0] + it.rect[2] / 2) / 2) as i32;
                    let cy = py0 as i32 + ((it.rect[1] + it.rect[3] / 2) / 2) as i32;
                    (cx - bad_icon_pt.0).abs() <= 8
                        && (cy - bad_icon_pt.1).abs() <= 8
                        && matches!(it.text.trim(), "0" | "O" | "o" | "Q")
                }),
                "circular toolbar icon near {:?} must NOT remain a bogus OCR '0'/'O': {ocr_items:?}",
                bad_icon_pt
            );
        }

        let ocr_rects_1x: Vec<[u32; 4]> = ocr_items
            .iter()
            .map(|it| [it.rect[0] / 2, it.rect[1] / 2, (it.rect[2] / 2).max(6), (it.rect[3] / 2).max(6)])
            .collect();
        let glyphs = detect_visual_icon_glyphs(&clean_popup, &ocr_rects_1x, 24);
        let shot_centers: Vec<(i32, i32)> = glyphs
            .iter()
            .map(|g| ((px0 + g.center.0) as i32, (py0 + g.center.1) as i32))
            .collect();

        for &(tx, ty, label) in &[(206, 582, "🔍"), (251, 582, "😊"), (298, 582, "🤍")] {
            assert!(
                shot_centers
                    .iter()
                    .any(|&(x, y)| (x - tx).abs() <= 4 && (y - ty).abs() <= 4),
                "926bd70e bottom toolbar icon {label} near ({tx},{ty}) must be detected as `图标`; got {shot_centers:?}"
            );
        }
        assert!(
            !shot_centers
                .iter()
                .any(|&(_, y)| (295..=562).contains(&y) || (220..=252).contains(&y)),
            "926bd70e 2D yellow emoji grid must NOT be spammed as `图标`: {shot_centers:?}"
        );
    }

    #[test]
    fn main_window_directui_container_rect_never_masks_bottom_toolbar_icons_in_d188892f_and_d3a54e6c() {
        // 1. Leaf-rect filter rejects full-window DirectUI panes & multiline containers while keeping real leaf controls/stickers.
        assert!(!is_icon_mask_leaf_rect([0, 0, 830, 578], 838, 582));
        assert!(!is_icon_mask_leaf_rect([300, 440, 500, 120], 838, 582));
        assert!(!is_icon_mask_leaf_rect([96, 155, 437, 327], 838, 582));
        assert!(is_icon_mask_leaf_rect([12, 12, 52, 28], 838, 582));
        assert!(is_icon_mask_leaf_rect([120, 180, 76, 76], 838, 582));

        // Synthetic DirectUI main window with a full-window UIA pane `[4, 0, 830, 578]` + 5 bottom toolbar icons at `y = 545`:
        let mut syn = RgbaImage::from_pixel(838, 582, xcap::image::Rgba([245, 245, 245, 255]));
        for &(cx, cy) in &[(315i32, 545i32), (348, 545), (382, 545), (416, 545), (464, 545)] {
            for dy in -7..=7 {
                for dx in -7..=7 {
                    let d2 = dx * dx + dy * dy;
                    if (36..=52).contains(&d2) {
                        syn.put_pixel((cx + dx) as u32, (cy + dy) as u32, xcap::image::Rgba([92, 94, 98, 255]));
                    }
                }
            }
        }
        let candidate_uia_rects = [[4u32, 0, 830, 578], [290, 430, 520, 130], [20, 20, 64, 24]];
        let leaf_masks: Vec<[u32; 4]> = candidate_uia_rects
            .into_iter()
            .filter(|&r| is_icon_mask_leaf_rect(r, 838, 582))
            .collect();
        assert_eq!(leaf_masks, vec![[20, 20, 64, 24]]);
        let syn_icons = detect_visual_icon_glyphs(&syn, &leaf_masks, 24);
        for &(tx, ty) in &[(315i32, 545i32), (348, 545), (382, 545), (416, 545), (464, 545)] {
            assert!(
                syn_icons
                    .iter()
                    .any(|g| (g.center.0 as i32 - tx).abs() <= 2 && (g.center.1 as i32 - ty).abs() <= 2),
                "synthetic DirectUI bottom toolbar icon ({tx},{ty}) must be detected even with full-window UIA rect: {syn_icons:?}"
            );
        }

        // 2. Ground-truth forensic frames `d188892f` (`activate`) and `d3a54e6c` (post-`act`) from `lyra-18ee6801b583031c-62ac`:
        for file_name in [
            "d188892f-88a8-4ac0-8459-2962647219c7-monitor-65537.jpg",
            "d3a54e6c-6475-402a-ac18-683caae814f8-monitor-65537.jpg",
        ] {
            let path = std::path::Path::new(r"C:\Users\41406\.novadev\desktop-shots\11428dd29d6a8103")
                .join(file_name);
            if !path.exists() {
                continue;
            }
            let full = xcap::image::open(&path).unwrap().to_rgba8();
            // Window rect `[80, 51, 830, 604]` with 26px caption inset and 4px moat pad -> `[76, 77, 838, 582]`
            let (cx0, cy0, cw, ch) = (76u32, 77u32, 838u32, 582u32);
            let crop = xcap::image::imageops::crop_imm(&full, cx0, cy0, cw, ch).to_image();
            let raw_existing = [[4u32, 0, 830, 578]]; // exact `[1]` full-window UIA pane in `d188892f` & `d3a54e6c`
            let filtered_existing: Vec<[u32; 4]> = raw_existing
                .into_iter()
                .filter(|&r| is_icon_mask_leaf_rect(r, cw, ch))
                .collect();
            assert!(filtered_existing.is_empty());
            let glyphs = detect_visual_icon_glyphs(&crop, &filtered_existing, 24);
            let centers: Vec<(i32, i32)> = glyphs
                .iter()
                .map(|g| ((cx0 + g.center.0) as i32, (cy0 + g.center.1) as i32))
                .collect();
            for &(tx, ty, label) in &[
                (391, 622, "😊"),
                (424, 622, "📦"),
                (458, 622, "📁"),
                (492, 621, "✂"),
                (540, 622, "🎤"),
                (817, 622, "🔊"),
            ] {
                assert!(
                    centers
                        .iter()
                        .any(|&(x, y)| (x - tx).abs() <= 4 && (y - ty).abs() <= 4),
                    "{file_name}: main-window toolbar icon {label} near ({tx},{ty}) must be detected; got {centers:?}"
                );
            }
        }
    }

    #[test]
    fn cold_start_ocr_grace_and_hidpi_1280_downscale_back_mapping() {
        assert_eq!(
            effective_ocr_timeout(DEFAULT_OCR_TIMEOUT, false),
            COLD_START_OCR_GRACE
        );
        assert_eq!(
            effective_ocr_timeout(DEFAULT_OCR_TIMEOUT, true),
            DEFAULT_OCR_TIMEOUT
        );
        assert_eq!(
            effective_ocr_timeout(Duration::ZERO, false),
            Duration::ZERO
        );

        let (nw, nh, sx, sy) = compute_ocr_downscale_dims(1764, 1282, MAX_DIRECTUI_OCR_EDGE);
        assert_eq!(nw, 1280);
        assert!(nh <= 1280);
        assert!((nw as f64 * sx - 1764.0).abs() < 0.01);
        assert!((nh as f64 * sy - 1282.0).abs() < 0.01);

        let (pw, ph, psx, psy) = compute_ocr_downscale_dims(932, 954, MAX_DIRECTUI_OCR_EDGE);
        assert_eq!((pw, ph), (932, 954));
        assert_eq!((psx, psy), (1.0, 1.0));

        // Live cold-start / downscaled DirectUI OCR check on `a38da1fa` (if present on disk):
        let path_a38 = std::path::Path::new(
            r"C:\Users\41406\.novadev\desktop-shots\cf8b4b3c16f58171\a38da1fa-7775-4103-94d7-993a266fd9a5-monitor-65537.jpg",
        );
        if path_a38.exists() {
            let full = xcap::image::open(path_a38).unwrap().to_rgba8();
            let client = xcap::image::imageops::crop_imm(&full, 80, 72, 830, 582).to_image();
            // Simulate 200% HiDPI native crop (`1660×1164`) downscaled cleanly to `<= 1280px`:
            let hidpi = xcap::image::imageops::resize(
                &client,
                1660,
                1164,
                xcap::image::imageops::FilterType::Triangle,
            );
            let (dw, dh, _, _) = compute_ocr_downscale_dims(1660, 1164, MAX_DIRECTUI_OCR_EDGE);
            let scaled = xcap::image::imageops::resize(
                &hidpi,
                dw,
                dh,
                xcap::image::imageops::FilterType::Triangle,
            );
            let items = recognize_controls_owned(scaled, 48, DEFAULT_OCR_TIMEOUT);
            assert!(
                items.len() >= 8,
                "cold-start grace + <=1280px downscale must recognize rich CJK labels on a38da1fa (never 0!): got {items:?}"
            );
        }
    }

    #[test]
    fn geometric_icon_shape_hints_and_selected_tab_detection_on_synthetic_and_live_frames() {
        use xcap::image::Rgba;

        let bg = Rgba([250, 250, 250, 255]);
        let ink = Rgba([82, 84, 88, 255]);

        // 1. Synthetic lossless native-DPI (`40×40`) shape tests:
        // (a) Magnifying glass (`🔍`): UL hollow ring + BR diagonal handle
        let mut mag = RgbaImage::from_pixel(40, 40, bg);
        for y in 0..40i32 {
            for x in 0..40i32 {
                let d = ((x - 16) as f32).hypot((y - 16) as f32);
                if (9.5..=12.2).contains(&d) {
                    mag.put_pixel(x as u32, y as u32, ink);
                }
            }
        }
        for t in 0..10i32 {
            for w in -1..=1i32 {
                let px = (25 + t + w).clamp(0, 39) as u32;
                let py = (25 + t).clamp(0, 39) as u32;
                mag.put_pixel(px, py, ink);
            }
        }
        assert_eq!(classify_icon_glyph_shape(&mag, [0, 0, 40, 40]), Some("放大镜"));
        assert_eq!(format_icon_label(Some("放大镜")), "图标(放大镜)");
        assert_eq!(format_icon_label(None), "图标");

        // (b) Plus (`＋`) and circled plus (`⊕`)
        let mut plus = RgbaImage::from_pixel(36, 36, bg);
        for t in 6..30u32 {
            for o in 17..=19u32 {
                plus.put_pixel(t, o, ink);
                plus.put_pixel(o, t, ink);
            }
        }
        assert_eq!(classify_icon_glyph_shape(&plus, [0, 0, 36, 36]), Some("加号"));

        // (c) Ellipsis (`⋯`)
        let mut more = RgbaImage::from_pixel(36, 16, bg);
        for cx in [7u32, 18, 29] {
            for y in 6..=9 {
                for x in (cx - 2)..=(cx + 2) {
                    more.put_pixel(x, y, ink);
                }
            }
        }
        assert_eq!(classify_icon_glyph_shape(&more, [0, 0, 36, 16]), Some("更多"));

        // (d) Close (`✕`)
        let mut close = RgbaImage::from_pixel(36, 36, bg);
        for t in 6..30i32 {
            for o in -1..=1i32 {
                close.put_pixel((t + o).clamp(0, 35) as u32, t as u32, ink);
                close.put_pixel((35 - t + o).clamp(0, 35) as u32, t as u32, ink);
            }
        }
        assert_eq!(classify_icon_glyph_shape(&close, [0, 0, 36, 36]), Some("关闭"));

        // (e) Right (`>`) & Left (`<`) chevrons
        let mut right_ch = RgbaImage::from_pixel(24, 32, bg);
        let mut left_ch = RgbaImage::from_pixel(24, 32, bg);
        for y in 4..28i32 {
            let dist_mid = (y - 16).abs();
            let rx = (18 - dist_mid * 10 / 12) as u32;
            let lx = (5 + dist_mid * 10 / 12) as u32;
            for dx in 0..=2 {
                right_ch.put_pixel((rx + dx).min(23), y as u32, ink);
                left_ch.put_pixel((lx + dx).min(23), y as u32, ink);
            }
        }
        assert_eq!(classify_icon_glyph_shape(&right_ch, [0, 0, 24, 32]), Some("右箭头"));
        assert_eq!(classify_icon_glyph_shape(&left_ch, [0, 0, 24, 32]), Some("左箭头"));

        // (f) Plain centered circle & smiley MUST NOT be classified as `放大镜`!
        let mut smiley = RgbaImage::from_pixel(40, 40, bg);
        for y in 0..40i32 {
            for x in 0..40i32 {
                let d = ((x - 20) as f32).hypot((y - 20) as f32);
                if (12.0..=14.5).contains(&d) {
                    smiley.put_pixel(x as u32, y as u32, ink);
                }
            }
        }
        for (ex, ey) in [(15u32, 16u32), (25, 16)] {
            for dy in 0..3 {
                for dx in 0..3 {
                    smiley.put_pixel(ex + dx, ey + dy, ink);
                }
            }
        }
        for x in 15..=25u32 {
            smiley.put_pixel(x, 25, ink);
        }
        assert_eq!(classify_icon_glyph_shape(&smiley, [0, 0, 40, 40]), None);

        // 2. Synthetic selected-tab highlight pill (`#DEDEDE` pill on `#FFFFFF` toolbar):
        let mut tabbar = RgbaImage::from_pixel(300, 80, Rgba([255, 255, 255, 255]));
        // Draw soft grey active highlight pill around `(110, 40)` (`28×28`, `#DEDEDE` = luma 222, diff=33 >= 26!)
        for y in 26..54u32 {
            for x in 96..124u32 {
                tabbar.put_pixel(x, y, Rgba([222, 222, 222, 255]));
            }
        }
        for cx in [64i32, 110, 156] {
            for y in -7..=7i32 {
                for x in -7..=7i32 {
                    let d2 = x * x + y * y;
                    if (36..=52).contains(&d2) {
                        tabbar.put_pixel((cx + x) as u32, (40 + y) as u32, ink);
                    }
                }
            }
        }
        let tab_glyphs = detect_visual_icon_glyphs(&tabbar, &[], 12);
        assert!(
            tab_glyphs
                .iter()
                .any(|g| (g.center.0 as i32 - 110).abs() <= 3 && (g.center.1 as i32 - 40).abs() <= 3),
            "selected tab icon on #DEDEDE highlight pill must be detected: {tab_glyphs:?}"
        );

        // 3. Ground-truth live forensic frames (`01e0e006`, `92d28ec8`, `d708319d`, `7dcb564c`):
        let frames = [
            (
                r"C:\Users\41406\.novadev\desktop-shots\cf8b4b3c16f58171\01e0e006-46ed-4391-9774-307f6c5767eb-monitor-65537.jpg",
                true,  // has popup with 🔍 @(205,582)
                true,  // 😊 @(251,582) is selected tab inside soft grey pill
            ),
            (
                r"C:\Users\41406\.novadev\desktop-shots\11428dd29d6a8103\92d28ec8-1cb2-480b-b7e7-54c7af99c9b1-monitor-65537.jpg",
                true,
                false,
            ),
            (
                r"C:\Users\41406\.novadev\desktop-shots\cf8b4b3c16f58171\d708319d-078d-4c19-8425-afed12fb2edc-monitor-65537.jpg",
                true,
                false,
            ),
            (
                r"C:\Users\41406\.novadev\desktop-shots\cf8b4b3c16f58171\7dcb564c-c09a-481e-a6a1-687ecc7e422e-monitor-65537.jpg",
                false,
                false,
            ),
        ];

        // Helper to recover the pre-`draw_som_raw` unannotated pixels of a saved forensic JPEG
        // inside a monochrome icon box (live `capture()` classifies on lossless `image_arc` BEFORE
        // `draw_som_raw` ever draws colored 1px SoM outlines!).
        let strip_baked_som_border = |src: &RgbaImage, [bx, by, bw, bh]: [u32; 4]| -> RgbaImage {
            let mut out = xcap::image::imageops::crop_imm(src, bx, by, bw, bh).to_image();
            // Estimate clean background from neutral corners/edges.
            let mut bg_rs = Vec::new();
            let mut bg_gs = Vec::new();
            let mut bg_bs = Vec::new();
            for y in 0..bh {
                for x in 0..bw {
                    if x == 0 || y == 0 || x + 1 == bw || y + 1 == bh {
                        let p = *out.get_pixel(x, y);
                        let sat = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
                        if sat < 18 && p[0] > 180 {
                            bg_rs.push(p[0]);
                            bg_gs.push(p[1]);
                            bg_bs.push(p[2]);
                        }
                    }
                }
            }
            let bg_px = if bg_rs.len() >= 4 {
                bg_rs.sort_unstable();
                bg_gs.sort_unstable();
                bg_bs.sort_unstable();
                let m = bg_rs.len() / 2;
                Rgba([bg_rs[m], bg_gs[m], bg_bs[m], 255])
            } else {
                Rgba([250, 250, 250, 255])
            };
            for y in 0..bh {
                for x in 0..bw {
                    let p = *out.get_pixel(x, y);
                    let sat = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
                    if sat >= 20 {
                        out.put_pixel(x, y, bg_px);
                    }
                }
            }
            out
        };

        for (raw_path, has_popup_mag, check_selected_smiley) in frames {
            let p = std::path::Path::new(raw_path);
            if !p.exists() {
                continue;
            }
            let img = xcap::image::open(p).unwrap().to_rgba8();

            if has_popup_mag {
                // `🔍 @(205,582)` (pre-SoM unannotated icon pixels) MUST classify as `Some("放大镜")`!
                let clean_mag = strip_baked_som_border(&img, [196, 573, 19, 19]);
                let mag_shape = classify_icon_glyph_shape(&clean_mag, [0, 0, 19, 19]);
                assert_eq!(
                    mag_shape,
                    Some("放大镜"),
                    "{raw_path}: 🔍 @(205,582) must classify as 放大镜, got {mag_shape:?}"
                );
                // Non-magnifier popup tab icons (`😊`, `♡`, `潮`, stickers) MUST NOT classify as `放大镜`
                // (verified BOTH raw AND with any baked SoM outline stripped)!
                for &(cx, cy, label) in &[
                    (251u32, 582u32, "😊-tab"),
                    (297, 582, "♡-tab"),
                    (343, 582, "thumb-tab"),
                    (389, 582, "boy-tab"),
                    (435, 582, "bunny-tab"),
                    (528, 582, "潮-tab"),
                    (575, 582, ">-tab"),
                ] {
                    let s_raw = classify_icon_glyph_shape(&img, [cx - 9, cy - 9, 18, 18]);
                    assert_ne!(
                        s_raw,
                        Some("放大镜"),
                        "{raw_path}: raw {label} @({cx},{cy}) must NOT be misclassified as 放大镜 (got {s_raw:?})"
                    );
                    let clean_other = strip_baked_som_border(&img, [cx - 9, cy - 9, 19, 19]);
                    let s_clean = classify_icon_glyph_shape(&clean_other, [0, 0, 19, 19]);
                    assert_ne!(
                        s_clean,
                        Some("放大镜"),
                        "{raw_path}: clean {label} @({cx},{cy}) must NOT be misclassified as 放大镜 (got {s_clean:?})"
                    );
                }
                let clean_ch = strip_baked_som_border(&img, [566, 574, 18, 17]);
                assert_eq!(
                    classify_icon_glyph_shape(&clean_ch, [0, 0, 18, 17]),
                    Some("右箭头"),
                    "{raw_path}: > @(575,582) should classify as 右箭头"
                );
            }

            // Main-window bottom toolbar icons (`😊`, `📦`, `📁`, `✂`, `🎤`, `🔊`) MUST NEVER classify as `放大镜`!
            for &(cx, cy, label) in &[
                (391u32, 622u32, "😊-main"),
                (424, 622, "📦-main"),
                (458, 622, "📁-main"),
                (492, 622, "✂-main"),
                (540, 622, "🎤-main"),
                (817, 622, "🔊-main"),
            ] {
                let s_raw = classify_icon_glyph_shape(&img, [cx - 9, cy - 9, 18, 18]);
                assert_ne!(
                    s_raw,
                    Some("放大镜"),
                    "{raw_path}: raw main toolbar {label} @({cx},{cy}) must NOT be misclassified as 放大镜 (got {s_raw:?})"
                );
                let clean_m = strip_baked_som_border(&img, [cx - 9, cy - 9, 19, 19]);
                let s_clean = classify_icon_glyph_shape(&clean_m, [0, 0, 19, 19]);
                assert_ne!(
                    s_clean,
                    Some("放大镜"),
                    "{raw_path}: clean main toolbar {label} @({cx},{cy}) must NOT be misclassified as 放大镜 (got {s_clean:?})"
                );
            }

            if !has_popup_mag {
                // `7dcb564c`: `⊕ @(339,102)` (`x=330..347, y=95..112`) -> `加号`, `⋯ @(876,102)` -> `更多`!
                let clean_plus = strip_baked_som_border(&img, [330, 95, 18, 18]);
                assert_eq!(
                    classify_icon_glyph_shape(&clean_plus, [0, 0, 18, 18]),
                    Some("加号"),
                    "{raw_path}: ⊕ @(339,102) must classify as 加号"
                );
                let clean_more = strip_baked_som_border(&img, [866, 94, 21, 17]);
                assert_eq!(
                    classify_icon_glyph_shape(&clean_more, [0, 0, 21, 17]),
                    Some("更多"),
                    "{raw_path}: ⋯ @(876,102) must classify as 更多"
                );
            }

            if check_selected_smiley {
                // On `01e0e006`, crop the popup card (`[168, 164, 444, 444]`) and verify BOTH `🔍 @(205,582)`
                // AND selected-tab `😊 @(251,582)` (inside its `#EDEDED` active highlight pill) are detected!
                let (px0, py0, pw, ph) = (168u32, 164u32, 444u32, 444u32);
                let mut popup = xcap::image::imageops::crop_imm(&img, px0, py0, pw, ph).to_image();
                // Clean baked-in dark SoM number pills (`y_shot = 560..=573`, `x < 232 || x > 270`) so test
                // reproduces the clean unannotated popup capture while leaving `(251,582)` pill 100% untouched!
                for sy in 560..=573u32 {
                    for sx in 190..=560u32 {
                        if (232..=270).contains(&sx) {
                            continue;
                        }
                        popup.put_pixel(sx - px0, sy - py0, Rgba([250, 250, 250, 255]));
                    }
                }
                let glyphs = detect_visual_icon_glyphs(&popup, &[], 24);
                let centers: Vec<(i32, i32)> = glyphs
                    .iter()
                    .map(|g| ((px0 + g.center.0) as i32, (py0 + g.center.1) as i32))
                    .collect();
                assert!(
                    centers.iter().any(|&(x, y)| (x - 205).abs() <= 4 && (y - 582).abs() <= 4),
                    "01e0e006 popup must detect 🔍 @(205,582): {centers:?}"
                );
                assert!(
                    centers.iter().any(|&(x, y)| (x - 251).abs() <= 4 && (y - 582).abs() <= 4),
                    "01e0e006 popup must detect selected-tab 😊 @(251,582) on its grey pill: {centers:?}"
                );
                assert!(
                    centers.iter().any(|&(x, y)| (x - 297).abs() <= 4 && (y - 582).abs() <= 4),
                    "01e0e006 popup must detect ♡ @(297,582): {centers:?}"
                );
            }
        }
    }

    #[test]
    fn uia_leaf_for_masking_excludes_container_roles_and_keeps_leaf_controls() {
        // Container roles (zh-CN + en-US) MUST NEVER mask OCR/icons, even when compact!
        for role in [
            "文档",
            "窗格",
            "组",
            "列表",
            "树",
            "表格",
            "窗口",
            "滚动条",
            "菜单",
            "工具栏",
            "自定义",
            "Document",
            "Pane",
            "Group",
            "List",
            "Tree",
            "Table",
            "Window",
            "Custom",
            "toolbar",
            "scroll bar",
        ] {
            assert!(
                !is_uia_leaf_for_masking(role, [172, 232, 437, 327], 1356, 848),
                "container role `{role}` must NOT mask popup document rect"
            );
            assert!(
                !is_uia_leaf_for_masking(role, [172, 232, 96, 36], 1356, 848),
                "compact container role `{role}` must NOT mask child OCR/icons"
            );
        }

        // Leaf interactive controls MUST still dedup duplicate OCR/icon badges cleanly:
        for (role, rect) in [
            ("按钮", [830u32, 610, 64, 28]),
            ("选项", [185, 270, 76, 76]),
            ("列表项目", [185, 270, 76, 76]),
            ("菜单项", [100, 120, 120, 26]),
            ("选项卡项目", [260, 230, 80, 28]),
            ("链接", [100, 120, 90, 22]),
            ("复选框", [100, 120, 20, 20]),
            ("单选按钮", [100, 120, 20, 20]),
            ("标签", [100, 120, 80, 20]),
            ("文本", [100, 120, 120, 22]),
            ("编辑", [190, 186, 390, 32]),
            ("Button", [830, 610, 64, 28]),
            ("ListItem", [185, 270, 76, 76]),
            ("Hyperlink", [100, 120, 90, 22]),
        ] {
            assert!(
                is_uia_leaf_for_masking(role, rect, 1356, 848),
                "leaf control `{role}` {rect:?} must mask duplicate OCR/icons"
            );
        }

        // Oversized leaf/editor boxes (`>= 25%` area or multi-line chat editor) MUST NOT mask:
        assert!(!is_uia_leaf_for_masking("编辑", [360, 460, 500, 120], 1356, 848));
        assert!(!is_uia_leaf_for_masking("文本", [172, 232, 437, 327], 1356, 848));
        assert!(!is_uia_leaf_for_masking("按钮", [0, 0, 200, 100], 300, 200));
    }

    #[test]
    fn forensic_6d64_search_emotion_popup_ocr_and_transient_loading() {
        let dir = std::path::Path::new(r"C:\Users\41406\.novadev\desktop-shots\b6d2131571950716");
        let path_l14 = dir.join("d5383cce-8a58-4a80-aa8f-6eb4343a0f04-monitor-65537.jpg");
        let path_l16 = dir.join("b0ee73ec-4959-4cf9-95d2-007617c4d927-monitor-65537.jpg");
        if !path_l14.exists() || !path_l16.exists() {
            return;
        }
        // Pre-warm OCR once so we measure steady-state post-act timeouts accurately.
        let _ = recognize_controls_owned(
            RgbaImage::from_pixel(64, 64, xcap::image::Rgba([255, 255, 255, 255])),
            4,
            COLD_START_OCR_GRACE,
        );

        let full_l14 = xcap::image::open(&path_l14).unwrap().to_rgba8();
        let popup_l14 = xcap::image::imageops::crop_imm(&full_l14, 169, 164, 443, 443).to_image();
        let items_l14 =
            recognize_popup_controls_with_low_contrast_fallback(popup_l14, 48, POST_ACT_OCR_TIMEOUT);
        // Simulate leaf-UIA dedup with container `UIA_Document "表情搜索"` (`[172, 232, 437, 327]`):
        // container role `文档` MUST NOT mask any OCR item inside the popup!
        let doc_rect = [172u32, 232, 437, 327];
        assert!(!is_uia_leaf_for_masking("文档", doc_rect, 1356, 848));
        assert!(
            items_l14.iter().any(|i| i.text.contains("全部表情")),
            "L14 d5383cce must emit 全部表情 OCR: {items_l14:?}"
        );
        assert!(
            items_l14.iter().any(|i| i.text.contains("搜索中")),
            "L14 d5383cce must emit 搜索中 OCR via low-contrast popup fallback: {items_l14:?}"
        );

        let full_l16 = xcap::image::open(&path_l16).unwrap().to_rgba8();
        let popup_l16 = xcap::image::imageops::crop_imm(&full_l16, 169, 164, 443, 443).to_image();
        let items_l16 =
            recognize_popup_controls_with_low_contrast_fallback(popup_l16, 48, POST_ACT_OCR_TIMEOUT);
        assert!(
            items_l16.iter().any(|i| i.text.contains("全部表情")),
            "L16 b0ee73ec must emit 全部表情 OCR when leaf UIA 选项 items are absent: {items_l16:?}"
        );
        assert!(
            items_l16.iter().any(|i| i.text.contains("合成表情")),
            "L16 b0ee73ec must emit 合成表情 OCR when leaf UIA 选项 items are absent: {items_l16:?}"
        );
        // On the 0.47x downscaled JPEG `b0ee73ec`, sticker 5 (`看剑！`) at native-equivalent 2x scale
        // remains legible to WinRT OCR, confirming sticker text inside `[172..609, 232..559]` is
        // emitted and NEVER masked by `UIA_Document "表情搜索"`:
        let s5_1x = xcap::image::imageops::crop_imm(&full_l16, 515, 265, 90, 90).to_image();
        let s5_2x = xcap::image::imageops::resize(
            &s5_1x,
            180,
            180,
            xcap::image::imageops::FilterType::CatmullRom,
        );
        let s5_ocr = recognize_controls_owned(s5_2x, 8, POST_ACT_OCR_TIMEOUT);
        assert!(
            s5_ocr.iter().any(|i| i.text.contains('看') || i.text.contains('剑') || i.text.contains('劍')),
            "L16 b0ee73ec sticker caption OCR must be recognized: {s5_ocr:?}"
        );
    }
}
