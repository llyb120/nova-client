//! Fast JPEG screenshot pipeline & crisp Rust-side Set-of-Mark ([1], [2]...) renderer.
//! Badges are drawn ONLY on the screenshot copy sent to the model — the live webpage stays clean
//! with just the sleek animated virtual mouse cursor.
use image::{
    codecs::jpeg::JpegEncoder,
    imageops::FilterType,
    GenericImageView, ImageFormat, Rgba, RgbaImage,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(crate) struct SomBox {
    pub id: u32,
    /// CSS viewport rectangle `[x, y, width, height]`.
    pub rect: [f64; 4],
}

#[derive(Clone, Debug)]
pub(crate) struct ShotMapping {
    #[cfg_attr(not(test), allow(dead_code))]
    pub path: PathBuf,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub css_x: f64,
    pub css_y: f64,
    pub css_width: f64,
    pub css_height: f64,
}

impl ShotMapping {
    /// Convert a model-supplied screenshot pixel coordinate `(px, py)` to CSS viewport `(x, y)`.
    pub(crate) fn image_to_css(&self, px: f64, py: f64) -> Result<(f64, f64), String> {
        if !px.is_finite() || !py.is_finite() || px < 0.0 || py < 0.0
            || px > self.pixel_width as f64 || py > self.pixel_height as f64
        {
            return Err(format!(
                "坐标 ({px:.0}, {py:.0}) 超出当前截图范围 {}x{}",
                self.pixel_width, self.pixel_height
            ));
        }
        let x = self.css_x + px * self.css_width / self.pixel_width.max(1) as f64;
        let y = self.css_y + py * self.css_height / self.pixel_height.max(1) as f64;
        Ok((x, y))
    }

    /// Convert a CSS viewport coordinate `(cx, cy)` to screenshot pixel coordinate `(px, py)`.
    pub(crate) fn css_to_image(&self, cx: f64, cy: f64) -> (i32, i32) {
        let px = ((cx - self.css_x) * self.pixel_width as f64 / self.css_width.max(1.0)).round() as i32;
        let py = ((cy - self.css_y) * self.pixel_height as f64 / self.css_height.max(1.0)).round() as i32;
        (px.clamp(0, self.pixel_width as i32), py.clamp(0, self.pixel_height as i32))
    }
}

/// Compute a fast deterministic signature of the mapped SoM boxes so `unchanged` frames
/// are only reused when both the page pixels AND the `[1][2]` badge layout match.
pub(crate) fn som_signature(
    boxes: &[SomBox],
    out_w: u32,
    out_h: u32,
    css_view: (f64, f64, f64, f64),
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    out_w.hash(&mut hasher);
    out_h.hash(&mut hasher);
    let (vx, vy, vw, vh) = css_view;
    let sx = out_w as f64 / vw.max(1.0);
    let sy = out_h as f64 / vh.max(1.0);
    let w = out_w as i32;
    let h = out_h as i32;
    for b in boxes {
        let cx0 = (((b.rect[0] - vx) * sx).round() as i32).clamp(0, (w - 1).max(0));
        let cy0 = (((b.rect[1] - vy) * sy).round() as i32).clamp(0, (h - 1).max(0));
        let cx1 = (((b.rect[0] + b.rect[2] - vx) * sx).round() as i32).clamp(0, (w - 1).max(0));
        let cy1 = (((b.rect[1] + b.rect[3] - vy) * sy).round() as i32).clamp(0, (h - 1).max(0));
        if cx1 - cx0 >= 4 && cy1 - cy0 >= 4 {
            (b.id, cx0, cy0, cx1, cy1).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Process a base64 JPEG from CDP `Page.captureScreenshot`:
/// optional crop -> vision-cap downscale (only if needed) -> optional crisp SoM badges -> fast JPEG q85.
#[cfg(test)]
pub(crate) fn process_screenshot(
    jpeg_base64: &str,
    css_viewport: (f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
) -> Result<ShotMapping, String> {
    let mut dummy = serde_json::Value::Null;
    let (mapping, _) = process_screenshot_with_guard(
        jpeg_base64,
        (0.0, 0.0, css_viewport.0, css_viewport.1),
        crop_css,
        boxes,
        draw_som,
        out_path,
        &mut dummy,
        None,
        None,
    )?;
    Ok(mapping)
}

fn raw_bytes_hash(raw: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw.len().hash(&mut hasher);
    raw.hash(&mut hasher);
    hasher.finish()
}

fn basis_geometry_matches(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a.as_array(), b.as_array()) {
        (Some(aa), Some(bb)) if aa.len() >= 7 && bb.len() >= 7 => aa[..7] == bb[..7],
        _ => a == b,
    }
}

fn cursor_pixel_rect(
    cursor_css: [f64; 2],
    css_view: (f64, f64, f64, f64),
    out_w: u32,
    out_h: u32,
) -> Option<crate::visual_guard::PixelRect> {
    if out_w == 0 || out_h == 0 || !cursor_css[0].is_finite() || !cursor_css[1].is_finite() {
        return None;
    }
    let (vx, vy, vw, vh) = css_view;
    let sx = out_w as f64 / vw.max(1.0);
    let sy = out_h as f64 / vh.max(1.0);
    // Covers #__nova-cursor-host pointer (24x26 + shadow), ripple (±16px), and optional key badge (+88x44px).
    let l = (((cursor_css[0] - 18.0 - vx) * sx).floor() as i64).clamp(0, out_w as i64) as u32;
    let t = (((cursor_css[1] - 18.0 - vy) * sy).floor() as i64).clamp(0, out_h as i64) as u32;
    let r = (((cursor_css[0] + 88.0 - vx) * sx).ceil() as i64).clamp(0, out_w as i64) as u32;
    let b = (((cursor_css[1] + 44.0 - vy) * sy).ceil() as i64).clamp(0, out_h as i64) as u32;
    (r > l && b > t).then_some(crate::visual_guard::PixelRect {
        left: l,
        top: t,
        right: r,
        bottom: b,
    })
}

fn rgba_to_rgb_vec(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

/// Computes target pixel dimensions `(out_w, out_h)` for a browser screenshot.
/// - Full-viewport screenshots (`is_zoomed == false`) cap HiDPI bitmaps (`DPR > 1`) at 1:1 CSS pixels
///   (`css_w × css_h`) before applying `vision_scale`, so viewports fitting the vision cap (e.g.
///   `1440×709` at DPR=2) render at exact 1:1 CSS pixels (`1440×709`) matching `elements @(x,y)`,
///   `screenshot: false`, and `browser_eval` `getBoundingClientRect()`. Larger viewports (e.g.
///   `2000×1200`) still scale down proportionally within `vision_scale`.
/// - Zoom crops (`is_zoomed == true`, either optical `zoom_clipped` or Rust-cropped `crop_css`) stay
///   high-resolution up to `vision_scale` for small-icon and text readability.
pub(crate) fn compute_target_dimensions(
    src_w: u32,
    src_h: u32,
    css_w: f64,
    css_h: f64,
    is_zoomed: bool,
) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (src_w.max(1), src_h.max(1));
    }
    let sw = src_w as f64;
    let sh = src_h as f64;
    let (base_w, base_h) = if !is_zoomed
        && css_w.is_finite()
        && css_h.is_finite()
        && css_w >= 1.0
        && css_h >= 1.0
        && (sw > css_w + 0.5 || sh > css_h + 0.5)
    {
        let rx = sw / css_w;
        let ry = sh / css_h;
        let cw_round = css_w.round().max(1.0);
        let ch_round = css_h.round().max(1.0);
        if (rx - ry).abs() <= 0.03 * rx.max(ry) && cw_round <= sw && ch_round <= sh {
            (cw_round, ch_round)
        } else {
            let cap = (css_w / sw).min(css_h / sh).min(1.0);
            ((sw * cap).max(1.0), (sh * cap).max(1.0))
        }
    } else {
        (sw, sh)
    };
    let vis_scale = crate::lyra::bridge::vision_scale(base_w, base_h);
    if vis_scale < 1.0 {
        (
            ((base_w * vis_scale).round() as u32).max(1),
            ((base_h * vis_scale).round() as u32).max(1),
        )
    } else {
        ((base_w.round() as u32).max(1), (base_h.round() as u32).max(1))
    }
}

/// Processes a base64 browser screenshot while integrating `visual_guard` unchanged-frame deduplication:
/// - Zero-base64-decode fast path when base64 hash + SoM signature + existing disk file match `prior`;
/// - Masks old/new virtual cursor boxes so cursor-only movement on static pages stays `unchanged=true`.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn process_screenshot_with_guard(
    jpeg_base64: &str,
    base_css: (f64, f64, f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
    entry: &mut serde_json::Value,
    prior: Option<&crate::visual_guard::Delivered>,
    stream: Option<String>,
) -> Result<(ShotMapping, Option<crate::visual_guard::Delivered>), String> {
    process_screenshot_with_guard_cursors(
        jpeg_base64,
        base_css,
        crop_css,
        crop_css.is_some(),
        boxes,
        draw_som,
        out_path,
        entry,
        prior,
        stream,
        (None, None),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn process_screenshot_with_guard_cursors(
    jpeg_base64: &str,
    base_css: (f64, f64, f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    is_zoomed: bool,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
    entry: &mut serde_json::Value,
    prior: Option<&crate::visual_guard::Delivered>,
    stream: Option<String>,
    cursors_css: (Option<[f64; 2]>, Option<[f64; 2]>),
) -> Result<(ShotMapping, Option<crate::visual_guard::Delivered>), String> {
    use base64::Engine;
    use serde_json::json;
    let (bx, by, vw, vh) = (base_css.0, base_css.1, base_css.2.max(1.0), base_css.3.max(1.0));
    let b64_hash = raw_bytes_hash(jpeg_base64.as_bytes());

    // Pre-decode shortcut: identical base64 payload + identical geometry + identical SoM signature -> skip base64::decode completely!
    if crop_css.is_none() && !is_zoomed {
        if let (Some(stream_name), Some(p)) = (stream.as_ref(), prior) {
            if p.stream == *stream_name
                && p.path.exists()
                && p.basis.as_array().and_then(|a| a.get(8)).and_then(|v| v.as_u64()) == Some(b64_hash)
            {
                if let (Some(out_w), Some(out_h)) = (
                    p.basis.as_array().and_then(|a| a.get(4)).and_then(|v| v.as_u64()).map(|n| n as u32),
                    p.basis.as_array().and_then(|a| a.get(5)).and_then(|v| v.as_u64()).map(|n| n as u32),
                ) {
                    if out_w > 0 && out_h > 0 {
                        let som_sig = if draw_som && !boxes.is_empty() {
                            som_signature(boxes, out_w, out_h, (bx, by, vw, vh))
                        } else {
                            0
                        };
                        let candidate = json!([bx, by, vw, vh, out_w, out_h, som_sig, 0, b64_hash]);
                        if basis_geometry_matches(&p.basis, &candidate) {
                            if entry.is_object() {
                                entry["unchanged"] = json!(true);
                                entry["path"] = json!(p.path);
                                entry["frameStream"] = json!(stream_name);
                                entry["pixelWidth"] = json!(out_w);
                                entry["pixelHeight"] = json!(out_h);
                                entry["x"] = json!(bx);
                                entry["y"] = json!(by);
                                entry["width"] = json!(vw);
                                entry["height"] = json!(vh);
                            }
                            return Ok((
                                ShotMapping {
                                    path: p.path.clone(),
                                    pixel_width: out_w,
                                    pixel_height: out_h,
                                    css_x: bx,
                                    css_y: by,
                                    css_width: vw,
                                    css_height: vh,
                                },
                                Some(p.clone()),
                            ));
                        }
                    }
                }
            }
        }
    }

    let raw = base64::engine::general_purpose::STANDARD
        .decode(jpeg_base64)
        .map_err(|e| format!("截图 base64 解码失败：{e}"))?;
    process_screenshot_bytes_inner(
        &raw,
        Some(b64_hash),
        base_css,
        crop_css,
        is_zoomed,
        boxes,
        draw_som,
        out_path,
        entry,
        prior,
        stream,
        cursors_css,
    )
}

/// Processes raw JPEG bytes directly (used by binary WebSocket frames with zero base64 overhead).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn process_screenshot_bytes_with_guard(
    raw: &[u8],
    base_css: (f64, f64, f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
    entry: &mut serde_json::Value,
    prior: Option<&crate::visual_guard::Delivered>,
    stream: Option<String>,
) -> Result<(ShotMapping, Option<crate::visual_guard::Delivered>), String> {
    process_screenshot_bytes_inner(raw, None, base_css, crop_css, crop_css.is_some(), boxes, draw_som, out_path, entry, prior, stream, (None, None))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn process_screenshot_bytes_with_guard_cursors(
    raw: &[u8],
    base_css: (f64, f64, f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    is_zoomed: bool,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
    entry: &mut serde_json::Value,
    prior: Option<&crate::visual_guard::Delivered>,
    stream: Option<String>,
    cursors_css: (Option<[f64; 2]>, Option<[f64; 2]>),
) -> Result<(ShotMapping, Option<crate::visual_guard::Delivered>), String> {
    process_screenshot_bytes_inner(raw, None, base_css, crop_css, is_zoomed, boxes, draw_som, out_path, entry, prior, stream, cursors_css)
}

#[allow(clippy::too_many_arguments)]
fn process_screenshot_bytes_inner(
    raw: &[u8],
    b64_hash: Option<u64>,
    base_css: (f64, f64, f64, f64),
    crop_css: Option<(f64, f64, f64, f64)>,
    is_zoomed: bool,
    boxes: &[SomBox],
    draw_som: bool,
    out_path: &Path,
    entry: &mut serde_json::Value,
    prior: Option<&crate::visual_guard::Delivered>,
    stream: Option<String>,
    cursors_css: (Option<[f64; 2]>, Option<[f64; 2]>),
) -> Result<(ShotMapping, Option<crate::visual_guard::Delivered>), String> {
    use serde_json::json;
    let (bx, by, vw, vh) = (base_css.0, base_css.1, base_css.2.max(1.0), base_css.3.max(1.0));
    let raw_hash = raw_bytes_hash(raw);
    let effective_zoomed = is_zoomed || crop_css.is_some();

    // Zero-decode fast path when stream guard is active, no crop, disk file exists, and raw JPEG bytes + SoM signature match prior frame.
    if crop_css.is_none() && !effective_zoomed {
        if let (Some(stream_name), Some(p)) = (stream.as_ref(), prior) {
            if p.stream == *stream_name
                && p.path.exists()
                && p.basis.as_array().and_then(|a| a.get(7)).and_then(|v| v.as_u64()) == Some(raw_hash)
            {
                if let Ok((src_w, src_h)) = image::ImageReader::with_format(std::io::Cursor::new(raw), ImageFormat::Jpeg).into_dimensions() {
                    if src_w > 0 && src_h > 0 {
                        let (out_w, out_h) = compute_target_dimensions(src_w, src_h, vw, vh, effective_zoomed);
                        let som_sig = if draw_som && !boxes.is_empty() {
                            som_signature(boxes, out_w, out_h, (bx, by, vw, vh))
                        } else {
                            0
                        };
                        let candidate = json!([bx, by, vw, vh, out_w, out_h, som_sig, raw_hash, b64_hash.unwrap_or(0)]);
                        if basis_geometry_matches(&p.basis, &candidate) {
                            if entry.is_object() {
                                entry["unchanged"] = json!(true);
                                entry["path"] = json!(p.path);
                                entry["frameStream"] = json!(stream_name);
                                entry["pixelWidth"] = json!(out_w);
                                entry["pixelHeight"] = json!(out_h);
                                entry["x"] = json!(bx);
                                entry["y"] = json!(by);
                                entry["width"] = json!(vw);
                                entry["height"] = json!(vh);
                            }
                            return Ok((
                                ShotMapping {
                                    path: p.path.clone(),
                                    pixel_width: out_w,
                                    pixel_height: out_h,
                                    css_x: bx,
                                    css_y: by,
                                    css_width: vw,
                                    css_height: vh,
                                },
                                Some(p.clone()),
                            ));
                        }
                    }
                }
            }
        }
    }

    // Zero-reencode fast path when no stream guard is active, no crop, no SoM badges, and already exact target dimensions.
    if stream.is_none() && crop_css.is_none() && (!draw_som || boxes.is_empty()) {
        if let Ok((w, h)) = image::ImageReader::with_format(std::io::Cursor::new(raw), ImageFormat::Jpeg).into_dimensions() {
            if w > 0 && h > 0 && compute_target_dimensions(w, h, vw, vh, effective_zoomed) == (w, h) {
                let path = out_path.with_extension("jpg");
                std::fs::write(&path, raw).map_err(|e| e.to_string())?;
                if entry.is_object() {
                    entry["path"] = json!(path);
                    entry["pixelWidth"] = json!(w);
                    entry["pixelHeight"] = json!(h);
                    entry["x"] = json!(bx);
                    entry["y"] = json!(by);
                    entry["width"] = json!(vw);
                    entry["height"] = json!(vh);
                }
                return Ok((
                    ShotMapping {
                        path,
                        pixel_width: w,
                        pixel_height: h,
                        css_x: bx,
                        css_y: by,
                        css_width: vw,
                        css_height: vh,
                    },
                    None,
                ));
            }
        }
    }

    let decoded = image::load_from_memory(raw).map_err(|e| format!("截图解码失败：{e}"))?;
    let (src_w, src_h) = decoded.dimensions();
    if src_w == 0 || src_h == 0 {
        return Err("截图尺寸为空".into());
    }

    let (cropped, css_x, css_y, css_w, css_h) = match crop_css {
        Some((cx, cy, cw, ch)) => {
            let x0 = cx.clamp(bx, bx + vw);
            let y0 = cy.clamp(by, by + vh);
            let x1 = (cx + cw).clamp(bx, bx + vw);
            let y1 = (cy + ch).clamp(by, by + vh);
            if x1 <= x0 + 1.0 || y1 <= y0 + 1.0 {
                return Err("局部放大区域超出当前视口".into());
            }
            let sx = src_w as f64 / vw;
            let sy = src_h as f64 / vh;
            let l = ((x0 - bx) * sx).round().clamp(0.0, (src_w - 1) as f64) as u32;
            let t = ((y0 - by) * sy).round().clamp(0.0, (src_h - 1) as f64) as u32;
            let r = ((x1 - bx) * sx).round().clamp((l + 1) as f64, src_w as f64) as u32;
            let b = ((y1 - by) * sy).round().clamp((t + 1) as f64, src_h as f64) as u32;
            (
                decoded.crop_imm(l, t, r - l, b - t),
                bx + l as f64 / sx,
                by + t as f64 / sy,
                (r - l) as f64 / sx,
                (b - t) as f64 / sy,
            )
        }
        None => (decoded, bx, by, vw, vh),
    };

    let (cw, ch) = cropped.dimensions();
    let (nw, nh) = compute_target_dimensions(cw, ch, css_w, css_h, effective_zoomed);
    let mut plain: RgbaImage = if (nw, nh) != (cw, ch) {
        cropped.resize_exact(nw, nh, FilterType::Triangle).into_rgba8()
    } else {
        cropped.to_rgba8()
    };

    let (out_w, out_h) = plain.dimensions();
    let som_sig = if draw_som && !boxes.is_empty() {
        som_signature(boxes, out_w, out_h, (css_x, css_y, css_w, css_h))
    } else {
        0
    };

    if let Some(ref stream_name) = stream {
        let basis = json!([css_x, css_y, css_w, css_h, out_w, out_h, som_sig, raw_hash, b64_hash.unwrap_or(0)]);
        let prev_cursor_rect = cursors_css
            .0
            .and_then(|c| cursor_pixel_rect(c, (css_x, css_y, css_w, css_h), out_w, out_h));
        let curr_cursor_rect = cursors_css
            .1
            .and_then(|c| cursor_pixel_rect(c, (css_x, css_y, css_w, css_h), out_w, out_h));

        let same = if let Some(p) = prior.filter(|p| {
            p.stream == *stream_name
                && p.path.exists()
                && basis_geometry_matches(&p.basis, &basis)
                && p.seen.dimensions() == (out_w, out_h)
        }) {
            // Mask both the previous cursor position (patch ~11KB from p.seen temporarily) and current cursor position
            // so moving #__nova-cursor-host on an unchanged page never defeats visual_guard or StuckLoopDetector!
            let mut saved_patch: Vec<u8> = Vec::new();
            if let Some(pr) = prev_cursor_rect {
                let stride = (out_w as usize) * 4;
                let row_bytes = ((pr.right - pr.left) as usize) * 4;
                saved_patch.reserve(row_bytes * ((pr.bottom - pr.top) as usize));
                let plain_raw: &mut [u8] = plain.as_mut();
                let seen_raw = p.seen.as_raw();
                for y in pr.top as usize..pr.bottom as usize {
                    let off = y * stride + (pr.left as usize) * 4;
                    saved_patch.extend_from_slice(&plain_raw[off..off + row_bytes]);
                    plain_raw[off..off + row_bytes].copy_from_slice(&seen_raw[off..off + row_bytes]);
                }
            }
            let tiles_unchanged = crate::visual_guard::changed_tiles(&p.seen, &plain, curr_cursor_rect)
                .is_some_and(|c| !c.contains(&true));
            if !tiles_unchanged && !saved_patch.is_empty() {
                if let Some(pr) = prev_cursor_rect {
                    let stride = (out_w as usize) * 4;
                    let row_bytes = ((pr.right - pr.left) as usize) * 4;
                    let plain_raw: &mut [u8] = plain.as_mut();
                    for (idx, y) in (pr.top as usize..pr.bottom as usize).enumerate() {
                        let off = y * stride + (pr.left as usize) * 4;
                        let src_off = idx * row_bytes;
                        plain_raw[off..off + row_bytes].copy_from_slice(&saved_patch[src_off..src_off + row_bytes]);
                    }
                }
            }
            tiles_unchanged.then_some(p)
        } else {
            None
        };
        if let Some(p) = same {
            if entry.is_object() {
                entry["unchanged"] = json!(true);
                entry["path"] = json!(p.path);
                entry["frameStream"] = json!(stream_name);
                entry["pixelWidth"] = json!(out_w);
                entry["pixelHeight"] = json!(out_h);
                entry["x"] = json!(css_x);
                entry["y"] = json!(css_y);
                entry["width"] = json!(css_w);
                entry["height"] = json!(css_h);
            }
            let updated = crate::visual_guard::Delivered {
                stream: p.stream.clone(),
                basis,
                path: p.path.clone(),
                seen: p.seen.clone(),
            };
            return Ok((
                ShotMapping {
                    path: p.path.clone(),
                    pixel_width: out_w,
                    pixel_height: out_h,
                    css_x,
                    css_y,
                    css_width: css_w,
                    css_height: css_h,
                },
                Some(updated),
            ));
        }
    }

    // Zero-extra-RGBA-clone path: convert plain -> RGB8 once, draw SoM badges directly onto RGB8,
    // and move `plain` straight into `Arc<RgbaImage>` (saves 4.56MB clone per frame!).
    let mut rgb = rgba_to_rgb_vec(plain.as_raw());
    if draw_som && !boxes.is_empty() {
        draw_som_rgb(&mut rgb, out_w, out_h, boxes, (css_x, css_y, css_w, css_h));
    }

    let path = out_path.with_extension("jpg");
    let mut encoded = Vec::with_capacity((out_w as usize * out_h as usize) / 8);
    // Call non-generic `JpegEncoder::encode` with Rgb8 so NovaDev runs inside `image` crate's opt-level=3 code.
    let mut encoder = JpegEncoder::new_with_quality(&mut encoded, 85);
    encoder
        .encode(&rgb, out_w, out_h, image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("JPEG 编码失败：{e}"))?;
    std::fs::write(&path, &encoded).map_err(|e| e.to_string())?;

    if entry.is_object() {
        entry["path"] = json!(path);
        entry["pixelWidth"] = json!(out_w);
        entry["pixelHeight"] = json!(out_h);
        entry["x"] = json!(css_x);
        entry["y"] = json!(css_y);
        entry["width"] = json!(css_w);
        entry["height"] = json!(css_h);
        if let Some(ref stream_name) = stream {
            entry["frameStream"] = json!(stream_name);
        }
    }

    let delivered = stream.map(|stream_name| crate::visual_guard::Delivered {
        stream: stream_name,
        basis: json!([css_x, css_y, css_w, css_h, out_w, out_h, som_sig, raw_hash, b64_hash.unwrap_or(0)]),
        path: path.clone(),
        seen: std::sync::Arc::new(plain),
    });

    Ok((
        ShotMapping {
            path,
            pixel_width: out_w,
            pixel_height: out_h,
            css_x,
            css_y,
            css_width: css_w,
            css_height: css_h,
        },
        delivered,
    ))
}

#[allow(clippy::too_many_arguments)]
fn choose_som_pill_slot(
    id: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    pw: i32,
    ph: i32,
    w: i32,
    h: i32,
    placed: &[(i32, i32, i32, i32)],
    compact_boxes: &[(u32, i32, i32, i32, i32)],
) -> Option<(i32, i32)> {
    if pw > w || ph > h {
        return None;
    }
    let box_w = x1 - x0;
    let box_h = y1 - y0;
    let is_compact = box_w <= 56 || box_h <= 44;
    let own_cx = (x0 + x1) / 2;
    let own_cy = (y0 + y1) / 2;
    let mid_x = (x0 + x1 - pw) / 2;
    let mid_y = (y0 + y1 - ph) / 2;
    let clamp_x = |px: i32| px.clamp(0, w - pw);

    let mut raw_cands: Vec<(i32, i32)> = Vec::with_capacity(24);
    if is_compact {
        // Primary outside anchors: above-left / above-center / above-right + anti-overlap horizontal nudges
        let y_above = y0 - ph - 1;
        if y_above >= 0 && y_above + ph <= h {
            for px in [
                clamp_x(x0.saturating_sub(2)),
                clamp_x(mid_x),
                clamp_x(x1 - pw + 2),
                clamp_x(x0 + 6),
                clamp_x(x0 - 8),
                clamp_x(x0 + 14),
                clamp_x(x0 - 14),
            ] {
                raw_cands.push((px, y_above));
            }
        }
        // Secondary outside anchors: below-left / below-center / below-right + horizontal nudges
        let y_below = y1 + 1;
        if y_below >= 0 && y_below + ph <= h {
            for px in [
                clamp_x(x0.saturating_sub(2)),
                clamp_x(mid_x),
                clamp_x(x1 - pw + 2),
                clamp_x(x0 + 6),
                clamp_x(x0 - 8),
                clamp_x(x0 + 14),
                clamp_x(x0 - 14),
            ] {
                raw_cands.push((px, y_below));
            }
        }
        // Side outside anchors (left / right of icon)
        let x_left = x0 - pw - 1;
        if x_left >= 0 && x_left + pw <= w {
            raw_cands.push((x_left, mid_y.clamp(0, h - ph)));
            raw_cands.push((x_left, y0.clamp(0, h - ph)));
        }
        let x_right = x1 + 1;
        if x_right >= 0 && x_right + pw <= w {
            raw_cands.push((x_right, mid_y.clamp(0, h - ph)));
            raw_cands.push((x_right, y0.clamp(0, h - ph)));
        }
        // Second-tier vertical offsets for dense multi-row icon palettes
        let y_above2 = y0 - 2 * ph - 2;
        if y_above2 >= 0 && y_above2 + ph <= h {
            raw_cands.push((clamp_x(x0.saturating_sub(2)), y_above2));
            raw_cands.push((clamp_x(mid_x), y_above2));
        }
        let y_below2 = y1 + ph + 2;
        if y_below2 >= 0 && y_below2 + ph <= h {
            raw_cands.push((clamp_x(x0.saturating_sub(2)), y_below2));
            raw_cands.push((clamp_x(mid_x), y_below2));
        }
        // Emergency fallback ONLY when canvas is too small to fit any outside slot (e.g. 12×13 test canvas)
        raw_cands.push((clamp_x(x0), y0.clamp(0, h - ph)));
    } else {
        // Large containers/inputs/cards: outside top-left or crisp inside corners (never dead-center)
        let y_above = y0 - ph - 1;
        if y_above >= 0 && y_above + ph <= h {
            raw_cands.push((clamp_x(x0), y_above));
        }
        for (px, py) in [
            (x0 + 2, y0 + 2),
            (x1 - pw - 2, y0 + 2),
            (x0 + 2, y1 - ph - 2),
            (x1 - pw - 2, y1 - ph - 2),
            (x0, y1 + 1),
            (x0, y0),
        ] {
            let bx = clamp_x(px);
            let by = py.clamp(0, h - ph);
            raw_cands.push((bx, by));
        }
    }

    raw_cands
        .into_iter()
        .enumerate()
        .filter(|&(_, (bx, by))| {
            bx >= 0 && by >= 0 && bx + pw <= w && by + ph <= h && !overlaps(placed, bx, by, pw, ph)
        })
        .min_by_key(|&(rank, (bx, by))| {
            let covers_own_center =
                (bx..bx + pw).contains(&own_cx) && (by..by + ph).contains(&own_cy);
            let covers_own_interior = is_compact
                && bx < x1
                && bx + pw > x0
                && by < y1
                && by + ph > y0;
            let covers_other_center = compact_boxes.iter().any(|&(other, ol, ot, or_, ob)| {
                let ocx = (ol + or_) / 2;
                let ocy = (ot + ob) / 2;
                other != id && (bx..bx + pw).contains(&ocx) && (by..by + ph).contains(&ocy)
            });
            let other_interior_hits = compact_boxes
                .iter()
                .filter(|&&(other, ol, ot, or_, ob)| {
                    other != id
                        && bx < (or_ - 1).max(ol + 1)
                        && bx + pw > (ol + 1).min(or_)
                        && by < (ob - 1).max(ot + 1)
                        && by + ph > (ot + 1).min(ob)
                })
                .count();
            let shares_x = bx < x1 && bx + pw > x0;
            let shares_y = by < y1 && by + ph > y0;
            let is_diagonal = !shares_x && !shares_y;
            (
                covers_own_center,
                covers_own_interior,
                covers_other_center,
                other_interior_hits,
                is_diagonal,
                rank,
            )
        })
        .map(|(_, pos)| pos)
}

/// Crate-agnostic entrypoint for drawing `[1][2]` SoM badges directly onto any tightly-packed RGBA8 buffer in-place.
pub(crate) fn draw_som_raw(rgba: &mut [u8], width: u32, height: u32, boxes: &[SomBox], css_view: (f64, f64, f64, f64)) {
    let (w, h) = (width as i32, height as i32);
    if boxes.is_empty() || w <= 0 || h <= 0 || rgba.len() < (width as usize * height as usize * 4) {
        return;
    }
    let (vx, vy, vw, vh) = css_view;
    let sx = w as f64 / vw.max(1.0);
    let sy = h as f64 / vh.max(1.0);

    // 4-color high-contrast palette (pill fill, subtle outline) so dense adjacent badges are distinct.
    const PALETTE: [(Rgba<u8>, Rgba<u8>); 4] = [
        (Rgba([49, 46, 129, 236]), Rgba([79, 70, 229, 108])),   // deep indigo
        (Rgba([6, 78, 59, 236]), Rgba([16, 185, 129, 108])),   // deep emerald
        (Rgba([136, 19, 55, 236]), Rgba([225, 29, 72, 108])),  // deep rose
        (Rgba([12, 74, 110, 236]), Rgba([14, 165, 233, 108])), // deep slate-cyan
    ];
    let border = Rgba([255, 255, 255, 245]);
    let text = Rgba([255, 255, 255, 255]);

    let mut placed: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(boxes.len());
    let mut mapped = Vec::with_capacity(boxes.len());
    for b in boxes {
        let x0 = ((b.rect[0] - vx) * sx).round() as i32;
        let y0 = ((b.rect[1] - vy) * sy).round() as i32;
        let x1 = ((b.rect[0] + b.rect[2] - vx) * sx).round() as i32;
        let y1 = ((b.rect[1] + b.rect[3] - vy) * sy).round() as i32;
        let cx0 = x0.clamp(0, w - 1);
        let cy0 = y0.clamp(0, h - 1);
        let cx1 = x1.clamp(0, w - 1);
        let cy1 = y1.clamp(0, h - 1);
        if cx1 - cx0 < 4 || cy1 - cy0 < 4 {
            continue;
        }
        let (fill, outline) = PALETTE[(b.id as usize) % PALETTE.len()];
        draw_rect_outline_raw(rgba, w, h, cx0, cy0, cx1, cy1, outline);
        mapped.push((b.id, cx0, cy0, cx1, cy1, fill));
    }

    let compact_boxes: Vec<(u32, i32, i32, i32, i32)> = mapped
        .iter()
        .filter(|(_, l, t, r, b, _)| r - l <= 56 || b - t <= 44)
        .map(|&(id, l, t, r, b, _)| (id, l, t, r, b))
        .collect();

    for (id, x0, y0, x1, y1, fill) in mapped {
        let label = id.to_string();
        let digits = label.len() as i32;
        let pw = digits * (GLYPH_W + 1) - 1 + 6;
        let ph = GLYPH_H + 4;
        if let Some((bx, by)) =
            choose_som_pill_slot(id, x0, y0, x1, y1, pw, ph, w, h, &placed, &compact_boxes)
        {
            placed.push((bx, by, bx + pw, by + ph));
            draw_pill_badge_raw(rgba, w, h, bx, by, pw, ph, &label, fill, border, text);
        }
    }
}

/// Draw crisp subtle element outlines + collision-avoiding `[id]` pill badges onto `img`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn draw_som_overlay(img: &mut RgbaImage, boxes: &[SomBox], css_view: (f64, f64, f64, f64)) {
    let (w, h) = img.dimensions();
    draw_som_raw(img.as_mut(), w, h, boxes, css_view);
}

/// Draw crisp SoM badges directly onto a tightly-packed 3-byte RGB8 buffer (zero RGBA roundtrip).
pub(crate) fn draw_som_rgb(rgb: &mut [u8], width: u32, height: u32, boxes: &[SomBox], css_view: (f64, f64, f64, f64)) {
    let (w, h) = (width as i32, height as i32);
    if boxes.is_empty() || w <= 0 || h <= 0 || rgb.len() < (width as usize * height as usize * 3) {
        return;
    }
    let (vx, vy, vw, vh) = css_view;
    let sx = w as f64 / vw.max(1.0);
    let sy = h as f64 / vh.max(1.0);
    const PALETTE: [(Rgba<u8>, Rgba<u8>); 4] = [
        (Rgba([49, 46, 129, 236]), Rgba([79, 70, 229, 108])),
        (Rgba([6, 78, 59, 236]), Rgba([16, 185, 129, 108])),
        (Rgba([136, 19, 55, 236]), Rgba([225, 29, 72, 108])),
        (Rgba([12, 74, 110, 236]), Rgba([14, 165, 233, 108])),
    ];
    let border = Rgba([255, 255, 255, 245]);
    let text = Rgba([255, 255, 255, 255]);

    let mut placed: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(boxes.len());
    let mut mapped = Vec::with_capacity(boxes.len());
    for b in boxes {
        let cx0 = (((b.rect[0] - vx) * sx).round() as i32).clamp(0, w - 1);
        let cy0 = (((b.rect[1] - vy) * sy).round() as i32).clamp(0, h - 1);
        let cx1 = (((b.rect[0] + b.rect[2] - vx) * sx).round() as i32).clamp(0, w - 1);
        let cy1 = (((b.rect[1] + b.rect[3] - vy) * sy).round() as i32).clamp(0, h - 1);
        if cx1 - cx0 < 4 || cy1 - cy0 < 4 {
            continue;
        }
        let (fill, outline) = PALETTE[(b.id as usize) % PALETTE.len()];
        for x in cx0..=cx1 {
            blend_px_rgb(rgb, w, h, x, cy0, outline);
            blend_px_rgb(rgb, w, h, x, cy1, outline);
        }
        for y in (cy0 + 1)..cy1 {
            blend_px_rgb(rgb, w, h, cx0, y, outline);
            blend_px_rgb(rgb, w, h, cx1, y, outline);
        }
        mapped.push((b.id, cx0, cy0, cx1, cy1, fill));
    }

    let compact_boxes: Vec<(u32, i32, i32, i32, i32)> = mapped
        .iter()
        .filter(|(_, l, t, r, b, _)| r - l <= 56 || b - t <= 44)
        .map(|&(id, l, t, r, b, _)| (id, l, t, r, b))
        .collect();

    for (id, x0, y0, x1, y1, fill) in mapped {
        let label = id.to_string();
        let digits = label.len() as i32;
        let pw = digits * (GLYPH_W + 1) - 1 + 6;
        let ph = GLYPH_H + 4;
        if let Some((bx, by)) =
            choose_som_pill_slot(id, x0, y0, x1, y1, pw, ph, w, h, &placed, &compact_boxes)
        {
            placed.push((bx, by, bx + pw, by + ph));
            for dy in 0..ph {
                for dx in 0..pw {
                    let corner = (dx == 0 || dx == pw - 1) && (dy == 0 || dy == ph - 1);
                    if corner {
                        continue;
                    }
                    let is_border = dx == 0 || dx == pw - 1 || dy == 0 || dy == ph - 1
                        || ((dx == 1 || dx == pw - 2) && (dy == 1 || dy == ph - 2));
                    blend_px_rgb(rgb, w, h, bx + dx, by + dy, if is_border { border } else { fill });
                }
            }
            let mut cursor_x = bx + 3;
            let cursor_y = by + 2;
            for ch in label.bytes() {
                if let Some(glyph) = digit_glyph(ch) {
                    for (row, &bits) in glyph.iter().enumerate() {
                        for col in 0..GLYPH_W {
                            if (bits >> (GLYPH_W - 1 - col)) & 1 != 0 {
                                blend_px_rgb(rgb, w, h, cursor_x + col, cursor_y + row as i32, text);
                            }
                        }
                    }
                    cursor_x += GLYPH_W + 1;
                }
            }
        }
    }
}

#[inline]
fn blend_px_rgb(rgb: &mut [u8], w: i32, h: i32, x: i32, y: i32, src: Rgba<u8>) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let a = src[3] as u32;
    if a == 0 {
        return;
    }
    let idx = ((y * w + x) * 3) as usize;
    if a == 255 {
        rgb[idx..idx + 3].copy_from_slice(&src.0[..3]);
        return;
    }
    let inv = 255 - a;
    rgb[idx] = ((src[0] as u32 * a + rgb[idx] as u32 * inv) / 255) as u8;
    rgb[idx + 1] = ((src[1] as u32 * a + rgb[idx + 1] as u32 * inv) / 255) as u8;
    rgb[idx + 2] = ((src[2] as u32 * a + rgb[idx + 2] as u32 * inv) / 255) as u8;
}

fn overlaps(placed: &[(i32, i32, i32, i32)], x: i32, y: i32, w: i32, h: i32) -> bool {
    let (x1, y1) = (x + w, y + h);
    placed.iter().any(|&(ax0, ay0, ax1, ay1)| x < ax1 && x1 > ax0 && y < ay1 && y1 > ay0)
}

#[inline]
fn blend_px_raw(rgba: &mut [u8], w: i32, h: i32, x: i32, y: i32, src: Rgba<u8>) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let a = src[3] as u32;
    if a == 0 {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    if a == 255 {
        rgba[idx..idx + 4].copy_from_slice(&src.0);
        return;
    }
    let inv = 255 - a;
    rgba[idx] = ((src[0] as u32 * a + rgba[idx] as u32 * inv) / 255) as u8;
    rgba[idx + 1] = ((src[1] as u32 * a + rgba[idx + 1] as u32 * inv) / 255) as u8;
    rgba[idx + 2] = ((src[2] as u32 * a + rgba[idx + 2] as u32 * inv) / 255) as u8;
    rgba[idx + 3] = 255;
}

fn draw_rect_outline_raw(rgba: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgba<u8>) {
    for x in x0..=x1 {
        blend_px_raw(rgba, w, h, x, y0, color);
        blend_px_raw(rgba, w, h, x, y1, color);
    }
    for y in (y0 + 1)..y1 {
        blend_px_raw(rgba, w, h, x0, y, color);
        blend_px_raw(rgba, w, h, x1, y, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_badge_raw(
    rgba: &mut [u8],
    img_w: i32,
    img_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &str,
    fill: Rgba<u8>,
    border: Rgba<u8>,
    text: Rgba<u8>,
) {
    // Rounded 1px corners
    for dy in 0..h {
        for dx in 0..w {
            let corner = (dx == 0 || dx == w - 1) && (dy == 0 || dy == h - 1);
            if corner {
                continue;
            }
            let is_border = dx == 0 || dx == w - 1 || dy == 0 || dy == h - 1
                || ((dx == 1 || dx == w - 2) && (dy == 1 || dy == h - 2));
            blend_px_raw(rgba, img_w, img_h, x + dx, y + dy, if is_border { border } else { fill });
        }
    }
    let mut cursor_x = x + 3;
    let cursor_y = y + 2;
    for ch in label.bytes() {
        if let Some(glyph) = digit_glyph(ch) {
            for (row, &bits) in glyph.iter().enumerate() {
                for col in 0..GLYPH_W {
                    if (bits >> (GLYPH_W - 1 - col)) & 1 != 0 {
                        blend_px_raw(rgba, img_w, img_h, cursor_x + col, cursor_y + row as i32, text);
                    }
                }
            }
            cursor_x += GLYPH_W + 1;
        }
    }
}

/// Crisp 6x9 bold bitmap font for digits '0'..'9' (readable even after JPEG q82 compression).
const GLYPH_W: i32 = 6;
const GLYPH_H: i32 = 9;

fn digit_glyph(b: u8) -> Option<&'static [u8; 9]> {
    const DIGITS: [[u8; 9]; 10] = [
        // 0
        [0b011110, 0b110011, 0b110011, 0b110011, 0b110011, 0b110011, 0b110011, 0b110011, 0b011110],
        // 1
        [0b001100, 0b011100, 0b111100, 0b001100, 0b001100, 0b001100, 0b001100, 0b001100, 0b111111],
        // 2
        [0b011110, 0b110011, 0b000011, 0b000110, 0b001100, 0b011000, 0b110000, 0b110011, 0b111111],
        // 3
        [0b011110, 0b110011, 0b000011, 0b001110, 0b000011, 0b000011, 0b000011, 0b110011, 0b011110],
        // 4
        [0b000110, 0b001110, 0b011110, 0b110110, 0b110110, 0b111111, 0b000110, 0b000110, 0b000110],
        // 5
        [0b111111, 0b110000, 0b110000, 0b111110, 0b000011, 0b000011, 0b000011, 0b110011, 0b011110],
        // 6
        [0b011110, 0b110011, 0b110000, 0b111110, 0b110011, 0b110011, 0b110011, 0b110011, 0b011110],
        // 7
        [0b111111, 0b110011, 0b000011, 0b000110, 0b001100, 0b001100, 0b011000, 0b011000, 0b011000],
        // 8
        [0b011110, 0b110011, 0b110011, 0b011110, 0b110011, 0b110011, 0b110011, 0b110011, 0b011110],
        // 9
        [0b011110, 0b110011, 0b110011, 0b110011, 0b011111, 0b000011, 0b000011, 0b110011, 0b011110],
    ];
    if (b'0'..=b'9').contains(&b) {
        Some(&DIGITS[(b - b'0') as usize])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn dense_badges_do_not_overpaint_the_only_available_slot() {
        let paint = |ids: &[u32]| {
            let mut img = RgbaImage::new(12, 13);
            let boxes: Vec<_> = ids.iter().map(|&id| SomBox { id, rect: [0., 0., 11., 12.] }).collect();
            draw_som_overlay(&mut img, &boxes, (0., 0., 12., 13.));
            img
        };
        let (one, two) = (paint(&[1]), paint(&[1, 2]));
        for y in 1..12 {
            for x in 1..11 {
                assert_eq!(one.get_pixel(x, y), two.get_pixel(x, y));
            }
        }
    }

    #[test]
    fn guard_reuses_unchanged_frame_and_invalidates_on_som_change() {
        let dir = tempfile::tempdir().unwrap();
        let canvas = RgbaImage::from_pixel(320, 200, Rgba([248, 250, 252, 255]));
        let rgb = image::DynamicImage::ImageRgba8(canvas).to_rgb8();
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 80)
            .encode(rgb.as_raw(), 320, 200, image::ExtendedColorType::Rgb8)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let boxes1 = vec![SomBox { id: 1, rect: [20.0, 20.0, 80.0, 30.0] }];
        let boxes2 = vec![SomBox { id: 1, rect: [60.0, 20.0, 80.0, 30.0] }];

        let mut e1 = serde_json::json!({});
        let (_, d1) = process_screenshot_with_guard(
            &b64, (0.0, 0.0, 320.0, 200.0), None, &boxes1, true, &dir.path().join("s1"),
            &mut e1, None, Some("H1:viewport".into()),
        ).unwrap();
        let d1 = d1.unwrap();
        assert!(e1["unchanged"].is_null());

        let mut e2 = serde_json::json!({});
        let (_, _) = process_screenshot_with_guard(
            &b64, (0.0, 0.0, 320.0, 200.0), None, &boxes1, true, &dir.path().join("s2"),
            &mut e2, Some(&d1), Some("H1:viewport".into()),
        ).unwrap();
        assert_eq!(e2["unchanged"], true);
        assert_eq!(e2["path"], e1["path"]);

        let mut e3 = serde_json::json!({});
        let (_, _) = process_screenshot_with_guard(
            &b64, (0.0, 0.0, 320.0, 200.0), None, &boxes2, true, &dir.path().join("s3"),
            &mut e3, Some(&d1), Some("H1:viewport".into()),
        ).unwrap();
        assert!(e3["unchanged"].is_null(), "changed SoM boxes must invalidate unchanged frame reuse");
    }

    #[test]
    fn annotates_som_badges_and_preserves_exact_coordinate_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let canvas = RgbaImage::from_pixel(1280, 800, Rgba([248, 250, 252, 255]));
        let rgb = image::DynamicImage::ImageRgba8(canvas).to_rgb8();
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 80)
            .encode(rgb.as_raw(), 1280, 800, image::ExtendedColorType::Rgb8)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let boxes = vec![
            SomBox { id: 1, rect: [100.0, 50.0, 200.0, 36.0] },
            SomBox { id: 24, rect: [102.0, 52.0, 120.0, 30.0] },
        ];
        let out = dir.path().join("shot");
        let map = process_screenshot(&b64, (1280.0, 800.0), None, &boxes, true, &out).unwrap();
        assert_eq!((map.pixel_width, map.pixel_height), (1280, 800));
        assert_eq!(map.image_to_css(640.0, 400.0).unwrap(), (640.0, 400.0));
        assert_eq!(map.css_to_image(100.0, 50.0), (100, 50));
        assert!(map.path.exists());
        // Verify crop mapping scales accurately
        let crop = process_screenshot(&b64, (1280.0, 800.0), Some((200.0, 100.0, 400.0, 200.0)), &boxes, false, &dir.path().join("crop")).unwrap();
        assert_eq!((crop.pixel_width, crop.pixel_height), (400, 200));
        assert_eq!(crop.image_to_css(200.0, 100.0).unwrap(), (400.0, 200.0));
    }

    #[test]
    fn guard_uses_zero_decode_raw_hash_fast_path_and_keeps_dense_toolbar_badges() {
        let dir = tempfile::tempdir().unwrap();
        let canvas = RgbaImage::from_pixel(320, 200, Rgba([248, 250, 252, 255]));
        let rgb = image::DynamicImage::ImageRgba8(canvas).to_rgb8();
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 80)
            .encode(rgb.as_raw(), 320, 200, image::ExtendedColorType::Rgb8)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let boxes: Vec<SomBox> = (1..=6)
            .map(|i| SomBox { id: i, rect: [20.0 + (i as f64) * 18.0, 80.0, 16.0, 24.0] })
            .collect();

        let mut e1 = serde_json::json!({});
        let (_, d1) = process_screenshot_with_guard(
            &b64, (0.0, 0.0, 320.0, 200.0), None, &boxes, true, &dir.path().join("z1"),
            &mut e1, None, Some("H2:viewport".into()),
        ).unwrap();
        let d1 = d1.unwrap();
        assert!(d1.basis.as_array().unwrap().len() >= 8, "basis must store raw jpeg hash at slot 7");

        let mut e2 = serde_json::json!({});
        let (_, _) = process_screenshot_with_guard(
            &b64, (0.0, 0.0, 320.0, 200.0), None, &boxes, true, &dir.path().join("z2"),
            &mut e2, Some(&d1), Some("H2:viewport".into()),
        ).unwrap();
        assert_eq!(e2["unchanged"], true);
        assert_eq!(e2["path"], e1["path"]);

        // Direct binary bytes path (zero base64 decode) + missing cached file invalidation!
        let mut eb1 = serde_json::json!({});
        let (m_bin, db1) = process_screenshot_bytes_with_guard(
            &raw, (0.0, 0.0, 320.0, 200.0), None, &boxes, true, &dir.path().join("b1"),
            &mut eb1, None, Some("H3:viewport".into()),
        ).unwrap();
        assert_eq!((m_bin.pixel_width, m_bin.pixel_height), (320, 200));
        let db1 = db1.unwrap();
        assert!(db1.path.exists());
        // If cached file was externally deleted, guard MUST NOT return unchanged with dead path!
        std::fs::remove_file(&db1.path).unwrap();
        let mut eb2 = serde_json::json!({});
        let (m_regen, _) = process_screenshot_bytes_with_guard(
            &raw, (0.0, 0.0, 320.0, 200.0), None, &boxes, true, &dir.path().join("b2"),
            &mut eb2, Some(&db1), Some("H3:viewport".into()),
        ).unwrap();
        assert!(eb2["unchanged"].is_null(), "deleted cached file must trigger fresh encode");
        assert!(m_regen.path.exists());
    }

    #[test]
    fn guard_masks_old_and_new_virtual_cursor_rects_so_static_page_stays_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let draw_fake_cursor = |cx: u32, cy: u32| -> Vec<u8> {
            let mut img = RgbaImage::from_pixel(640, 400, Rgba([245, 247, 250, 255]));
            for y in cy..((cy + 26).min(400)) {
                for x in cx..((cx + 22).min(640)) {
                    img.put_pixel(x, y, Rgba([15, 23, 42, 255]));
                }
            }
            let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
            let mut raw = Vec::new();
            JpegEncoder::new_with_quality(&mut raw, 92)
                .encode(rgb.as_raw(), 640, 400, image::ExtendedColorType::Rgb8)
                .unwrap();
            raw
        };
        let raw1 = draw_fake_cursor(120, 140);
        let raw2 = draw_fake_cursor(420, 260);
        let mut e1 = serde_json::json!({});
        let (_, d1) = process_screenshot_bytes_with_guard_cursors(
            &raw1,
            (0.0, 0.0, 640.0, 400.0),
            None,
            false,
            &[],
            false,
            &dir.path().join("c1"),
            &mut e1,
            None,
            Some("H9:viewport".into()),
            (None, Some([120.0, 140.0])),
        )
        .unwrap();
        let d1 = d1.unwrap();

        let mut e2 = serde_json::json!({});
        let (_, _) = process_screenshot_bytes_with_guard_cursors(
            &raw2,
            (0.0, 0.0, 640.0, 400.0),
            None,
            false,
            &[],
            false,
            &dir.path().join("c2"),
            &mut e2,
            Some(&d1),
            Some("H9:viewport".into()),
            (Some([120.0, 140.0]), Some([420.0, 260.0])),
        )
        .unwrap();
        assert_eq!(e2["unchanged"], true, "moving only the virtual cursor on an identical page must stay unchanged=true");
    }

    #[test]
    fn compact_icon_pills_anchor_outside_leaving_center_graphic_unoccluded() {
        let sentinel = Rgba([17, 134, 219, 255]);
        let mut img = RgbaImage::from_pixel(400, 200, Rgba([248, 248, 250, 255]));
        // Row of 5 compact `16×16` toolbar icons (`[7] 🔍`, `[12] 😊`, `[31]`, `[32]`, `[30]`) + top-edge icon (`y=3`)
        let icons = vec![
            SomBox { id: 7, rect: [60.0, 120.0, 16.0, 16.0] },
            SomBox { id: 12, rect: [84.0, 120.0, 16.0, 16.0] },
            SomBox { id: 31, rect: [108.0, 120.0, 16.0, 16.0] },
            SomBox { id: 32, rect: [132.0, 120.0, 16.0, 16.0] },
            SomBox { id: 30, rect: [156.0, 120.0, 16.0, 16.0] },
            SomBox { id: 9, rect: [240.0, 3.0, 18.0, 18.0] },
        ];
        for b in &icons {
            let cx = (b.rect[0] + b.rect[2] * 0.5) as u32;
            let cy = (b.rect[1] + b.rect[3] * 0.5) as u32;
            for dy in -2..=2i32 {
                for dx in -2..=2i32 {
                    img.put_pixel((cx as i32 + dx) as u32, (cy as i32 + dy) as u32, sentinel);
                }
            }
        }
        let mut rgb = rgba_to_rgb_vec(img.as_raw());
        draw_som_overlay(&mut img, &icons, (0.0, 0.0, 400.0, 200.0));
        draw_som_rgb(&mut rgb, 400, 200, &icons, (0.0, 0.0, 400.0, 200.0));

        for b in &icons {
            let cx = (b.rect[0] + b.rect[2] * 0.5) as u32;
            let cy = (b.rect[1] + b.rect[3] * 0.5) as u32;
            assert_eq!(
                *img.get_pixel(cx, cy),
                sentinel,
                "RGBA SoM pill must NEVER occlude compact icon center ({cx},{cy}) for id={}",
                b.id
            );
            let rgb_idx = ((cy * 400 + cx) * 3) as usize;
            assert_eq!(
                &rgb[rgb_idx..rgb_idx + 3],
                &sentinel.0[..3],
                "RGB SoM pill must NEVER occlude compact icon center ({cx},{cy}) for id={}",
                b.id
            );
        }
        // Verify `[7]` pill WAS drawn right above `y0 = 120` (`y in 106..119`) and `[9]` (at `y=3`) flipped below `y1 = 21`!
        let above_7_changed = (106..119).any(|y| (58..78).any(|x| *img.get_pixel(x, y) != Rgba([248, 248, 250, 255])));
        assert!(above_7_changed, "id=7 pill must be anchored cleanly above the icon");
        let below_9_changed = (22..35).any(|y| (238..260).any(|x| *img.get_pixel(x, y) != Rgba([248, 248, 250, 255])));
        assert!(below_9_changed, "top-edge id=9 pill must flip cleanly below y1+1 instead of clamping onto icon center");
    }

    #[test]
    fn hidpi_full_viewport_caps_to_exact_1to1_css_pixels_while_oversized_and_zoom_scale_cleanly() {
        // 1. 1440x709 CSS at DPR=2 (2880x1418) -> EXACT 1:1 CSS pixels 1440x709 (eliminates 1.061x 1528x752 drift!).
        assert_eq!(compute_target_dimensions(2880, 1418, 1440.0, 709.0, false), (1440, 709));
        // Fractional DPR=1.25 (1800x887) & DPR=1.5 (2160x1064) also land on exact 1440x709!
        assert_eq!(compute_target_dimensions(1800, 887, 1440.0, 709.0, false), (1440, 709));
        assert_eq!(compute_target_dimensions(2160, 1064, 1440.0, 709.0, false), (1440, 709));

        // 2. Oversized 2000x1200 viewport (DPR=2 or DPR=1) still scales down proportionally within <= 1568 vision cap.
        let (ow, oh) = compute_target_dimensions(4000, 2400, 2000.0, 1200.0, false);
        assert!(ow <= 1568 && oh <= 1568, "oversized viewport must fit vision max_edge: {ow}x{oh}");
        assert_eq!((ow, oh), compute_target_dimensions(2000, 1200, 2000.0, 1200.0, false));
        assert!(((ow as f64 / oh as f64) - (2000.0 / 1200.0)).abs() < 0.01);

        // 3. Optical GPU zoom crop (is_zoomed=true) stays crisp HiDPI (735x258 covering 260x88 CSS), NOT shrunk to 260x88!
        assert_eq!(compute_target_dimensions(735, 258, 260.0, 88.0, true), (735, 258));
        // Huge zoom crop still respects vision cap.
        let (zw, zh) = compute_target_dimensions(2400, 1200, 800.0, 400.0, true);
        assert!(zw <= 1568 && zh <= 1568 && zw > 800, "large zoom crop stays high-res within cap: {zw}x{zh}");

        // 4. End-to-end JPEG encode of a 2880x1418 (DPR=2) capture on 1440x709 CSS viewport yields exact 1440x709 ShotMapping!
        let dir = tempfile::tempdir().unwrap();
        let canvas = RgbaImage::from_pixel(2880, 1418, Rgba([244, 247, 250, 255]));
        let rgb = image::DynamicImage::ImageRgba8(canvas).to_rgb8();
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 75)
            .encode(rgb.as_raw(), 2880, 1418, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut entry = serde_json::json!({});
        let (map, _) = process_screenshot_bytes_with_guard_cursors(
            &raw,
            (0.0, 0.0, 1440.0, 709.0),
            None,
            false,
            &[],
            false,
            &dir.path().join("hidpi-full"),
            &mut entry,
            None,
            None,
            (None, None),
        )
        .unwrap();
        assert_eq!((map.pixel_width, map.pixel_height), (1440, 709));
        assert_eq!(map.css_to_image(759.0, 194.0), (759, 194));
        assert_eq!(map.image_to_css(759.0, 194.0).unwrap(), (759.0, 194.0));
    }

    #[test]
    fn stacked_compact_dropdown_rows_keep_ascending_non_diagonal_pills() {
        let (pw, ph) = (GLYPH_W + 6, GLYPH_H + 4);
        // 1. Bounded 3-row 69x34 dropdown (`Day [1]`, `Week [2]`, `Month [3]`) right below a trigger box
        //    and near the bottom canvas edge: every pill must sit beside its own row with cy1 < cy2 < cy3.
        let trigger = (99u32, 100, 46, 169, 80);
        let rows = [
            (1u32, 100, 80, 169, 114),
            (2u32, 100, 114, 169, 148),
            (3u32, 100, 148, 169, 182),
        ];
        let compact_bounded = [trigger, rows[0], rows[1], rows[2]];
        let mut placed = Vec::new();
        let mut centers = Vec::new();
        for &(id, x0, y0, x1, y1) in &rows {
            let (bx, by) = choose_som_pill_slot(id, x0, y0, x1, y1, pw, ph, 400, 190, &placed, &compact_bounded)
                .expect("pill slot");
            assert!(
                by < y1 && by + ph > y0,
                "row [{id}] pill ({bx},{by},{pw}x{ph}) must vertically overlap its own row y={y0}..{y1}"
            );
            placed.push((bx, by, bx + pw, by + ph));
            centers.push(by * 2 + ph);
        }
        assert!(
            centers[0] < centers[1] && centers[1] < centers[2],
            "pill vertical centers must be strictly ascending, got {centers:?}"
        );

        // 2. Open-canvas 3-row 69x34 stack with `Week`'s upper-left diagonal occupied (exact [2]/[3] swap repro):
        //    `Week [2]` must pick its left slot instead of diagonal `(x0 - 14, y_below)` beside `Month`.
        let mut placed_open = vec![(86, 100, 86 + pw, 100 + ph)];
        let mut open_centers = Vec::new();
        for &(id, x0, y0, x1, y1) in &rows {
            let (bx, by) = choose_som_pill_slot(id, x0, y0, x1, y1, pw, ph, 400, 260, &placed_open, &rows)
                .expect("open pill slot");
            let shares_x = bx < x1 && bx + pw > x0;
            let shares_y = by < y1 && by + ph > y0;
            assert!(shares_x || shares_y, "row [{id}] pill ({bx},{by}) must not be diagonal");
            if id == 2 {
                assert!(by < y1 && by + ph > y0, "middle row [2] must overlap its own row y={y0}..{y1}");
            }
            placed_open.push((bx, by, bx + pw, by + ph));
            open_centers.push(by * 2 + ph);
        }
        assert!(
            open_centers[0] < open_centers[1] && open_centers[1] < open_centers[2],
            "open-canvas pill vertical centers must stay ascending, got {open_centers:?}"
        );
    }
}
