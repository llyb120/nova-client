//! Monitor/window frame capture, DXGI cached-frame reuse, pointer SDF rendering & cursor marking,
//! fast RGBA crop/resize/downscale & JPEG encoding, and `capture` / `observe` pipelines.

use super::*;
use crate::visual_guard::{changed_tiles, Delivered};
use xcap::Monitor;

/// Lazily pre-warms Windows' WinRT `OcrEngine` + language dictionary on a background thread so
/// `observationSequence: 1` never suffers cold-start zero-result OCR timeouts.
pub(crate) fn warm_up_ocr() {
    #[cfg(windows)]
    ocr::warm_up();
}

pub(super) struct CapturedFrame {
    pub(super) image: Arc<xcap::image::RgbaImage>,
    /// `true` for genuinely fresh GPU/GDI captures; `false` when DXGI reused `last_frame` on `NoUpdate`.
    pub(super) fresh: bool,
    /// Optional DXGI hardware dirty rectangles in monitor-local coordinates `(l, t, r, b)`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) dirty_rects: Option<Vec<(i32, i32, i32, i32)>>,
}

/// Only reuse a non-fresh DXGI cached frame (`fresh == false` / `NoUpdate`) when we explicitly
/// verified the exact same `Arc<RgbaImage>` for the same foreground window (`!require_fresh`).
/// Prevents pairing a newly focused window's UIA overlay onto a stale cached monitor frame (`EV[05]`).
pub(super) fn can_reuse_dxgi_cached_frame(
    require_fresh: bool,
    verified_fg: Option<(u32, u32)>,
    fg_start: Option<(u32, u32)>,
    fg_end: Option<(u32, u32)>,
    verified_raw: Option<&Arc<xcap::image::RgbaImage>>,
    candidate: &Arc<xcap::image::RgbaImage>,
) -> bool {
    !require_fresh
        && fg_start.is_some()
        && fg_start == fg_end
        && verified_fg == fg_start
        && verified_raw.is_some_and(|prev| Arc::ptr_eq(prev, candidate))
}

pub(super) fn capture_monitor_gdi_fresh(m: &Monitor) -> Result<CapturedFrame> {
    let image = Arc::new(m.capture_image().map_err(err)?);
    #[cfg(windows)]
    if let Ok(s) = monitor_surface(m) {
        dxgi::seed_cache(s.x, s.y, s.width, s.height, &image);
    }
    Ok(CapturedFrame {
        image,
        fresh: true,
        dirty_rects: None,
    })
}

/// Desktop Duplication on Windows (zero-copy `Arc` + freshness + hardware dirty rects);
/// falls back to `xcap` (GDI) when DXGI cannot serve this monitor.
pub(super) fn capture_monitor_meta(m: &Monitor) -> Result<CapturedFrame> {
    #[cfg(windows)]
    if let Ok(s) = monitor_surface(m) {
        match dxgi::try_grab_with_meta(s.x, s.y, s.width, s.height) {
            Ok(Some(out)) => {
                return Ok(CapturedFrame {
                    image: out.image,
                    fresh: out.fresh,
                    dirty_rects: out.dirty_rects,
                });
            }
            Ok(None) => {}
            Err(error) => eprintln!("[jianlai] DXGI截图失败，改用xcap：{error}"),
        }
    }
    capture_monitor_gdi_fresh(m)
}

/// Lyra 的 owner 就是会话的 `alkaid/tool-results/<session>` 目录：截图落在其下，随会话删除一并清理。
/// 其它客户端（MCP 进程随机 owner）无法对应到会话，落全局目录，由自动清理按修改时间回收。
pub(crate) fn shot_folder(owner: &str, kind: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let path = std::path::Path::new(owner);
    let name = |p: Option<&std::path::Path>| p.and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_owned);
    if path.is_absolute()
        && name(Some(path)).is_some_and(|id| crate::valid_lyra_session_id(&id))
        && name(path.parent()).as_deref() == Some("tool-results")
        && name(path.parent().and_then(|p| p.parent())).as_deref() == Some("alkaid")
    {
        return path.join(kind);
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    owner.hash(&mut hash);
    crate::lyra::config::nova_root().join(kind).join(format!("{:016x}", hash.finish()))
}

pub(super) fn cursor_position() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
            return Some((p.x, p.y));
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        background::mac_cursor_position()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

pub(super) fn mark_cursor(image: &mut xcap::image::RgbaImage, surface: &Surface, source: (u32, u32), region: Option<Region>, position: (i32, i32)) -> Option<(u32, u32)> {
    if surface.width == 0 || surface.height == 0 || source.0 == 0 || source.1 == 0 { return None; }
    let r = region.unwrap_or(Region { x:0, y:0, width:source.0, height:source.1 });
    if r.validate(source).is_err() { return None; }
    let x = (position.0 as i128 - surface.x as i128) * source.0 as i128 - r.x as i128 * surface.width as i128;
    let y = (position.1 as i128 - surface.y as i128) * source.1 as i128 - r.y as i128 * surface.height as i128;
    let width = r.width as i128 * surface.width as i128;
    let height = r.height as i128 * surface.height as i128;
    if x < 0 || y < 0 || x >= width || y >= height { return None; }
    // Map the desktop pixel's centre (like point()), so a click at image (x,y) is marked at (x,y), not one pixel up-left.
    let to_image = |v: i128, pixel: u32, size: i128, edge: u32| ((2 * v + pixel as i128) * edge as i128 / (2 * size)).min(edge as i128 - 1) as i32;
    let (x, y) = (to_image(x, source.0, width, image.width()), to_image(y, source.1, height, image.height()));
    // 与系统指针同款的剑（系统截图本就不含真实指针），剑尖即热点；光晕在反馈图里刻意很淡，
    // 压住的内容仍然可读，不干扰模型对目标的判断。
    static MARKER_PIXELS: std::sync::LazyLock<Vec<u32>> = std::sync::LazyLock::new(|| pointer_pixels(32, MARKER_GLOW));
    let hot = POINTER_TIP as i32;
    for (i, &c) in MARKER_PIXELS.iter().enumerate() {
        let a = (c >> 24) as f32 / 255.0;
        let (px, py) = (x + i as i32 % 32 - hot, y + i as i32 / 32 - hot);
        if a == 0.0 || px < 0 || py < 0 || px >= image.width() as i32 || py >= image.height() as i32 { continue; }
        let dst = image.get_pixel_mut(px as u32, py as u32);
        for (k, shift) in [16, 8, 0].into_iter().enumerate() {
            dst.0[k] = (((c >> shift) & 255) as f32 * a + dst.0[k] as f32 * (1.0 - a)).round() as u8;
        }
    }
    Some((x as u32, y as u32))
}

/// 指针尖端（热点）在 32 单位坐标系中的位置：留出紧凑白边与微光晕，主体铺满画布更锐利。
pub(crate) const POINTER_TIP: f32 = 5.5;
/// 尖端精致微光晕半径（紧贴热点，清晰不糊背景）。
pub(super) const TIP_GLOW: f32 = 5.2;
/// 真实系统指针上的光晕浓度：精致天蓝微光，在亮/暗屏幕上都能一眼捕捉热点。
pub(crate) const CURSOR_GLOW: f32 = 0.58;
/// 反馈截图里的光晕浓度：轻提示，不遮挡模型要读的内容。
pub(crate) const MARKER_GLOW: f32 = 0.18;

/// Signed distance to a polygon (negative inside).
pub(crate) fn polygon_sd(poly: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let (mut inside, mut d) = (false, f32::MAX);
    for i in 0..poly.len() {
        let ((ax, ay), (bx, by)) = (poly[i], poly[(i + 1) % poly.len()]);
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax { inside = !inside; }
        let (ex, ey) = (bx - ax, by - ay);
        let t = (((x - ax) * ex + (y - ay) * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        d = d.min((x - ax - t * ex).hypot(y - ay - t * ey));
    }
    if inside { -d } else { d }
}

/// 剑来曜石星刃指针（Obsidian Cyber-Blade Pointer）：
/// 极简锐利暗黑隐形翼箭刃：左面深邃哑光曜石炭黑、右面拉丝钛灰泛极光天青微泽、
/// 中脊一线高能冰蓝金属棱光，辅以细锐纯白外描边与克制悬空投影，无多余装饰。
/// 尖端 (POINTER_TIP, POINTER_TIP) 即精确热点。
pub(super) fn sword(x: f32, y: f32) -> (f32, (f32, f32, f32)) {
    let (dx, dy) = (x - POINTER_TIP, y - POINTER_TIP);
    // 极简修长隐形箭刃：左缘微倾 5.4°、中脊 27°、右翼利落收锋
    const BODY: [(f32, f32); 4] = [(0.0, 0.0), (2.2, 22.8), (8.5, 16.0), (19.0, 14.2)];
    let d_body = polygon_sd(&BODY, dx, dy);

    // 沿尖端 (0,0) -> 内凹脊点 (8.5, 16.0) 分割双面立体材质
    let len = dx.hypot(dy);
    let t = (len / 22.5).clamp(0.0, 1.0);
    let spine_len = 8.5f32.hypot(16.0);
    let side = (dx * 16.0 - dy * 8.5) / spine_len;
    let lerp = |a: f32, b: f32, k: f32| a + (b - a) * k;

    let mut color = if side <= 0.0 {
        // 左翼：深邃哑光曜石炭黑 (#1e2538 -> #06080f)
        (lerp(30.0, 6.0, t), lerp(37.0, 8.0, t), lerp(56.0, 15.0, t))
    } else {
        // 右翼：拉丝钛灰金属渐暗 + 尖端极光天青反光 (#3c4b68 -> #0b101d + #38bdf8 sheen)
        let base_r = lerp(60.0, 11.0, t);
        let base_g = lerp(75.0, 16.0, t);
        let base_b = lerp(104.0, 29.0, t);
        let sheen = (1.0 - t).powf(1.35) * 0.44;
        (lerp(base_r, 56.0, sheen), lerp(base_g, 189.0, sheen), lerp(base_b, 248.0, sheen))
    };

    // 中脊高能冰蓝光锋：从尖端纯白冰青渐隐入凹口靛光
    let ridge = (1.0 - (side.abs() / 0.62)).clamp(0.0, 1.0) * (1.0 - t * 0.35);
    if ridge > 0.0 {
        let s = ridge * 0.85;
        let rr = lerp(240.0, 99.0, t);
        let rg = lerp(249.0, 179.0, t);
        let rb = lerp(255.0, 248.0, t);
        color = (lerp(color.0, rr, s), lerp(color.1, rg, s), lerp(color.2, rb, s));
    }

    // 上右刃缘极细金属切角反光
    let edge_len = 19.0f32.hypot(14.2);
    let edge_d = ((dx * 14.2 - dy * 19.0) / edge_len).abs();
    if side > 0.0 && edge_d < 0.75 && d_body > -1.1 {
        let rim_s = (1.0 - edge_d / 0.75) * (1.0 - t * 0.5) * 0.42;
        color = (lerp(color.0, 224.0, rim_s), lerp(color.1, 242.0, rim_s), lerp(color.2, 254.0, rim_s));
    }

    (d_body, color)
}

/// Anti-aliased sculpted Nova pointer: pure-white crisp rim + soft ambient shadow + refined tip glow.
/// `glow` is the tip halo's peak alpha. Straight-alpha 0xAARRGGBB.
pub(crate) fn pointer_pixels(size: i32, glow: f32) -> Vec<u32> {
    paint_pointer(size, sword, (255.0, 255.0, 255.0), (56.0, 189.0, 248.0, glow))
}

/// Anti-aliased pointer from a signed-distance `shape` with crisp outline, soft ambient drop shadow,
/// and refined radial glow centred on the hotspot. Shared by Jianlai and 剑谱 recording cursor.
pub(crate) fn paint_pointer(size: i32, shape: fn(f32, f32) -> (f32, (f32, f32, f32)), outline: (f32, f32, f32), glow: (f32, f32, f32, f32)) -> Vec<u32> {
    const SS: i32 = 4;
    const RIM: f32 = 1.25;
    let unit = 32.0 / size as f32;
    let mut pixels = vec![0u32; (size * size) as usize];
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0f32; 4]; // premultiplied r,g,b,a
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) * unit;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * unit;
                    let (d, (r, g, b)) = shape(x, y);
                    let (r, g, b, a) = if d <= 0.0 {
                        (r, g, b, 1.0)
                    } else if d <= RIM {
                        (outline.0, outline.1, outline.2, 1.0)
                    } else {
                        // 底层柔和投影（偏移 +0.8, +1.5），让纯白外描边在纯白网页上也有立体浮起感
                        let (ds, _) = shape(x - 0.85, y - 1.55);
                        let shadow_a = if ds <= RIM + 2.4 {
                            let u = ((ds - RIM).max(0.0) / 2.4).clamp(0.0, 1.0);
                            0.34 * (1.0 - u) * (1.0 - u)
                        } else {
                            0.0
                        };
                        // 尖端紧致天蓝微光
                        let r2 = ((x - POINTER_TIP).powi(2) + (y - POINTER_TIP).powi(2)) / (TIP_GLOW * TIP_GLOW);
                        let glow_a = glow.3 * (1.0 - r2).max(0.0).powf(2.0);
                        // Alpha-composite glow over shadow
                        let out_a = glow_a + shadow_a * (1.0 - glow_a);
                        if out_a <= 1e-4 {
                            (0.0, 0.0, 0.0, 0.0)
                        } else {
                            let sr = 15.0;
                            let sg = 23.0;
                            let sb = 42.0;
                            let cr = (glow.0 * glow_a + sr * shadow_a * (1.0 - glow_a)) / out_a;
                            let cg = (glow.1 * glow_a + sg * shadow_a * (1.0 - glow_a)) / out_a;
                            let cb = (glow.2 * glow_a + sb * shadow_a * (1.0 - glow_a)) / out_a;
                            (cr, cg, cb, out_a)
                        }
                    };
                    acc[0] += r * a; acc[1] += g * a; acc[2] += b * a; acc[3] += a;
                }
            }
            let a = acc[3] / (SS * SS) as f32;
            if a <= 0.0 { continue; }
            let c = |v: f32| (v / acc[3]).round().clamp(0.0, 255.0) as u32;
            pixels[(py * size + px) as usize] = ((a * 255.0).round() as u32) << 24 | c(acc[0]) << 16 | c(acc[1]) << 8 | c(acc[2]);
        }
    }
    pixels
}

pub(super) fn overlay_bounds(desktop_capture: bool) -> Option<crate::taskbar_status::Rect> {
    desktop_capture.then(crate::taskbar_status::bounds).flatten()
}

pub(super) fn overlay_on_surface(surface: &Surface, bounds: Option<crate::taskbar_status::Rect>) -> Option<crate::taskbar_status::Rect> {
    bounds.filter(|r| (r.left as i64) < surface.x as i64 + surface.width as i64 && r.right as i64 > surface.x as i64
        && (r.top as i64) < surface.y as i64 + surface.height as i64 && r.bottom as i64 > surface.y as i64)
}

pub(super) fn overlay_region(surface: &Surface, pixels: (u32, u32), bounds: Option<crate::taskbar_status::Rect>) -> Option<crate::visual_guard::PixelRect> {
    let r = bounds?;
    if surface.width == 0 || surface.height == 0 || pixels.0 == 0 || pixels.1 == 0
        || r.left >= r.right || r.top >= r.bottom { return None; }
    let axis = |start: i32, end: i32, origin: i32, size: u32, pixels: u32| {
        let start = (start as i64 - origin as i64).clamp(0, size as i64) as u64 * pixels as u64;
        let end = (end as i64 - origin as i64).clamp(0, size as i64) as u64 * pixels as u64;
        // Round inward: never exempt pixels partly outside the overlay at fractional scales.
        (start.div_ceil(size as u64) as u32, (end / size as u64) as u32)
    };
    let (left, right) = axis(r.left, r.right, surface.x, surface.width, pixels.0);
    let (top, bottom) = axis(r.top, r.bottom, surface.y, surface.height, pixels.1);
    (left < right && top < bottom).then_some(crate::visual_guard::PixelRect { left, top, right, bottom })
}

/// Zero-generic row-wise `copy_from_slice` crop helper (`<0.5ms` even in `opt-level = 0` NovaDev,
/// avoiding ~150ms monomorphized pixel-loop overhead from `imageops::crop_imm(...).to_image()`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn crop_rgba_fast(
    src: &xcap::image::RgbaImage,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> xcap::image::RgbaImage {
    let (sw, sh) = src.dimensions();
    let x0 = x.min(sw);
    let y0 = y.min(sh);
    let cw = width.min(sw.saturating_sub(x0));
    let ch = height.min(sh.saturating_sub(y0));
    if cw == 0 || ch == 0 {
        return xcap::image::RgbaImage::new(cw, ch);
    }
    let src_raw = src.as_raw();
    let src_stride = (sw as usize) * 4;
    let dst_stride = (cw as usize) * 4;
    let x_off = (x0 as usize) * 4;
    let mut out = vec![0u8; dst_stride * (ch as usize)];
    for row in 0..(ch as usize) {
        let s_start = (y0 as usize + row) * src_stride + x_off;
        let d_start = row * dst_stride;
        out[d_start..d_start + dst_stride].copy_from_slice(&src_raw[s_start..s_start + dst_stride]);
    }
    xcap::image::RgbaImage::from_raw(cw, ch, out).expect("cropped RGBA buffer matches dims")
}

/// Non-generic resize helper that dispatches inside `image` crate (`opt-level = 3` in Cargo.toml),
/// avoiding 40× NovaDev slowdown caused by monomorphizing generic `imageops::resize` in `opt-level = 0`.
pub(super) fn resize_rgba_fast(img: xcap::image::RgbaImage, width: u32, height: u32) -> xcap::image::RgbaImage {
    xcap::image::DynamicImage::ImageRgba8(img)
        .resize_exact(width, height, xcap::image::imageops::FilterType::Triangle)
        .into_rgba8()
}

/// Cache-friendly 2×2 integer box pre-halving pass (`2880×1800 -> 1440×900` in ~2–4ms with 0 source clone).
#[cfg_attr(debug_assertions, allow(dead_code))]
pub(super) fn halve_rgba_2x(src: &xcap::image::RgbaImage) -> xcap::image::RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = (src_w / 2).max(1);
    let dst_h = (src_h / 2).max(1);
    if src_w < 2 || src_h < 2 {
        return resize_rgba_fast(src.clone(), dst_w, dst_h);
    }
    let raw = src.as_raw();
    let row_stride = (src_w as usize) * 4;
    let even_row_bytes = (dst_w as usize) * 8;
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for (dy, dst_row) in out.chunks_exact_mut((dst_w as usize) * 4).enumerate() {
        let r0_start = (2 * dy) * row_stride;
        let r1_start = (2 * dy + 1) * row_stride;
        let r0 = &raw[r0_start..r0_start + even_row_bytes];
        let r1 = &raw[r1_start..r1_start + even_row_bytes];
        for (d, (t, b)) in dst_row
            .chunks_exact_mut(4)
            .zip(r0.chunks_exact(8).zip(r1.chunks_exact(8)))
        {
            d[0] = ((t[0] as u16 + t[4] as u16 + b[0] as u16 + b[4] as u16 + 2) >> 2) as u8;
            d[1] = ((t[1] as u16 + t[5] as u16 + b[1] as u16 + b[5] as u16 + 2) >> 2) as u8;
            d[2] = ((t[2] as u16 + t[6] as u16 + b[2] as u16 + b[6] as u16 + 2) >> 2) as u8;
            d[3] = ((t[3] as u16 + t[7] as u16 + b[3] as u16 + b[7] as u16 + 2) >> 2) as u8;
        }
    }
    xcap::image::RgbaImage::from_raw(dst_w, dst_h, out).expect("2x halved RGBA buffer matches dims")
}

/// Fast downscale from `&RgbaImage`: when `orig_w >= dst_w * 2 && orig_h >= dst_h * 2` (e.g. `2880×1800 -> 1356×848`),
/// runs a 2×2 integer box pre-halving pass directly from `src` (zero 20.7MB source clone!) before the final
/// `FilterType::Triangle` pass over 4× fewer pixels.
pub(super) fn downscale_rgba_ref_fast(
    src: &xcap::image::RgbaImage,
    dst_w: u32,
    dst_h: u32,
) -> xcap::image::RgbaImage {
    let (orig_w, orig_h) = src.dimensions();
    if (orig_w, orig_h) == (dst_w, dst_h) {
        return src.clone();
    }
    #[cfg(debug_assertions)]
    {
        // In `cargo tauri dev` (`opt-level = 0` on `nova`), `thumbnail_exact` runs integer box +
        // bilinear downscaling inside precompiled `image` (`opt-level = 3`) in ~6-10ms instead of
        // ~150ms of scalar f32 `Triangle` convolution over 5.2M pixels.
        let cloned = src.clone();
        return if orig_w > dst_w && orig_h > dst_h {
            xcap::image::DynamicImage::ImageRgba8(cloned)
                .thumbnail_exact(dst_w, dst_h)
                .into_rgba8()
        } else {
            resize_rgba_fast(cloned, dst_w, dst_h)
        };
    }
    #[cfg(not(debug_assertions))]
    if dst_w > 0
        && dst_h > 0
        && orig_w >= dst_w.saturating_mul(2)
        && orig_h >= dst_h.saturating_mul(2)
    {
        let mut cur = halve_rgba_2x(src);
        while cur.width() >= dst_w.saturating_mul(2) && cur.height() >= dst_h.saturating_mul(2) {
            cur = halve_rgba_2x(&cur);
        }
        if cur.dimensions() == (dst_w, dst_h) {
            cur
        } else {
            resize_rgba_fast(cur, dst_w, dst_h)
        }
    } else {
        resize_rgba_fast(src.clone(), dst_w, dst_h)
    }
}

pub(super) fn downscale_rgba_owned_fast(
    img: xcap::image::RgbaImage,
    dst_w: u32,
    dst_h: u32,
) -> xcap::image::RgbaImage {
    let (orig_w, orig_h) = img.dimensions();
    if (orig_w, orig_h) == (dst_w, dst_h) {
        return img;
    }
    #[cfg(debug_assertions)]
    {
        return if orig_w > dst_w && orig_h > dst_h {
            xcap::image::DynamicImage::ImageRgba8(img)
                .thumbnail_exact(dst_w, dst_h)
                .into_rgba8()
        } else {
            resize_rgba_fast(img, dst_w, dst_h)
        };
    }
    #[cfg(not(debug_assertions))]
    if dst_w > 0
        && dst_h > 0
        && orig_w >= dst_w.saturating_mul(2)
        && orig_h >= dst_h.saturating_mul(2)
    {
        downscale_rgba_ref_fast(&img, dst_w, dst_h)
    } else {
        resize_rgba_fast(img, dst_w, dst_h)
    }
}

/// Tight RGBA -> RGB conversion: uses `image`'s `opt-level = 3` conversion in debug builds and
/// zero-clone single-pass `chunks_exact(4)` in release builds.
pub(super) fn rgba_to_rgb_fast(image: &xcap::image::RgbaImage) -> xcap::image::RgbImage {
    #[cfg(debug_assertions)]
    {
        xcap::image::DynamicImage::ImageRgba8(image.clone()).into_rgb8()
    }
    #[cfg(not(debug_assertions))]
    {
        let (w, h) = image.dimensions();
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        for (src, dst) in image.as_raw().chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        }
        xcap::image::RgbImage::from_raw(w, h, rgb).expect("RGB buffer matches image dimensions")
    }
}

pub(super) const JPEG_QUALITY: u8 = 85;
#[cfg(all(windows, debug_assertions))]
pub(super) const WINRT_JPEG_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) fn encode_rgba_jpeg_fast(image: &xcap::image::RgbaImage) -> Result<Vec<u8>> {
    let rgb = rgba_to_rgb_fast(image);
    let mut bytes = Vec::with_capacity((rgb.width() as usize * rgb.height() as usize) / 6);
    let mut encoder = xcap::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY);
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            xcap::image::ExtendedColorType::Rgb8,
        )
        .map_err(err)?;
    Ok(bytes)
}

#[cfg(all(windows, debug_assertions))]
pub(super) fn encode_rgba_jpeg_winrt_mta(width: u32, height: u32, pixels: &[u8], quality: f32) -> Result<Vec<u8>> {
    use windows::{
        core::HSTRING,
        Foundation::{PropertyType, PropertyValue},
        Graphics::Imaging::{
            BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTypedValue,
        },
        Storage::Streams::{DataReader, InMemoryRandomAccessStream},
        Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    };
    struct RoGuard(bool);
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }
    let _ro = RoGuard(unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok());
    let stream = InMemoryRandomAccessStream::new().map_err(err)?;
    let enc_id = BitmapEncoder::JpegEncoderId().map_err(err)?;
    let props = BitmapPropertySet::new().map_err(err)?;
    let q_val = PropertyValue::CreateSingle(quality).map_err(err)?;
    let q_typed = BitmapTypedValue::Create(&q_val, PropertyType::Single).map_err(err)?;
    props.Insert(&HSTRING::from("ImageQuality"), &q_typed).map_err(err)?;
    let encoder = BitmapEncoder::CreateWithEncodingOptionsAsync(enc_id, &stream, &props)
        .map_err(err)?
        .join()
        .map_err(err)?;
    encoder
        .SetPixelData(BitmapPixelFormat::Rgba8, BitmapAlphaMode::Ignore, width, height, 96.0, 96.0, pixels)
        .map_err(err)?;
    encoder.FlushAsync().map_err(err)?.join().map_err(err)?;
    let size = usize::try_from(stream.Size().map_err(err)?).map_err(err)?;
    let size_u32 = u32::try_from(size).map_err(err)?;
    let input = stream.GetInputStreamAt(0).map_err(err)?;
    let reader = DataReader::CreateDataReader(&input).map_err(err)?;
    reader.LoadAsync(size_u32).map_err(err)?.join().map_err(err)?;
    let mut bytes = vec![0u8; size];
    reader.ReadBytes(&mut bytes).map_err(err)?;
    Ok(bytes)
}

/// Runs WinRT WIC JPEG encoding (`ImageQuality = 0.85`) on an isolated MTA thread with an explicit
/// timeout so callers on COM STA threads can never deadlock and debug quality matches release (`85`).
#[cfg(all(windows, debug_assertions))]
pub(super) fn try_save_rgba_jpeg_winrt(
    image: &xcap::image::RgbaImage,
    jpg_path: &std::path::Path,
) -> Result<()> {
    let (width, height) = image.dimensions();
    let pixels = image.as_raw().to_vec();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("jianlai-wic-jpeg".into())
        .spawn(move || {
            let _ = tx.send(encode_rgba_jpeg_winrt_mta(
                width,
                height,
                &pixels,
                JPEG_QUALITY as f32 / 100.0,
            ));
        })
        .map_err(err)?;
    let bytes = rx
        .recv_timeout(WINRT_JPEG_TIMEOUT)
        .map_err(|_| format!("WinRT WIC JPEG 编码超时（>{}ms）", WINRT_JPEG_TIMEOUT.as_millis()))??;
    std::fs::write(jpg_path, bytes).map_err(err)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn deliver_shot_jpeg_fast(
    entry: &mut Value,
    prior: Option<&Delivered>,
    stream: Option<String>,
    plain: Arc<xcap::image::RgbaImage>,
    annotated: &xcap::image::RgbaImage,
    path: std::path::PathBuf,
    som_sig: Option<u64>,
) -> Result<Option<Delivered>> {
    deliver_shot_jpeg_fast_with_ignored(entry, prior, stream, plain, annotated, path, som_sig, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn deliver_shot_jpeg_fast_with_ignored(
    entry: &mut Value,
    prior: Option<&Delivered>,
    stream: Option<String>,
    plain: Arc<xcap::image::RgbaImage>,
    annotated: &xcap::image::RgbaImage,
    path: std::path::PathBuf,
    som_sig: Option<u64>,
    ignored_basis: Option<&[crate::visual_guard::PixelRect]>,
) -> Result<Option<Delivered>> {
    let _ = crate::visual_guard::deliver_frame_jpeg_with_sig;
    let ignored_val = match ignored_basis {
        Some(regs) => json!(regs),
        None => entry["ignoredRegions"].clone(),
    };
    let basis = json!([
        entry["desktopBounds"],
        entry["originalWidth"],
        entry["originalHeight"],
        ignored_val,
        som_sig
    ]);
    if let Some(ref s) = stream {
        entry["frameStream"] = json!(s);
    }
    let same = prior.filter(|p| {
        Some(&p.stream) == stream.as_ref()
            && p.basis == basis
            && changed_tiles(&p.seen, &plain, None).is_some_and(|c| !c.contains(&true))
    });
    if let Some(p) = same {
        entry["unchanged"] = json!(true);
        entry["path"] = json!(p.path);
        return Ok(Some(p.clone()));
    }
    let jpg_path = path.with_extension("jpg");
    #[cfg(all(windows, debug_assertions))]
    let saved_native = match try_save_rgba_jpeg_winrt(annotated, &jpg_path) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[jianlai] WinRT WIC JPEG 编码失败，回退纯 Rust 编码：{e}");
            false
        }
    };
    #[cfg(not(all(windows, debug_assertions)))]
    let saved_native = false;
    if !saved_native {
        let bytes = encode_rgba_jpeg_fast(annotated)?;
        std::fs::write(&jpg_path, bytes).map_err(err)?;
    }
    entry["path"] = json!(jpg_path);
    Ok(stream.map(|s| Delivered {
        stream: s,
        basis,
        path: jpg_path,
        seen: plain,
    }))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const POST_ACT_OCR_TIMEOUT: Duration = Duration::from_millis(160);
pub(super) const POST_ACT_DEFAULT_SETTLE_CAP_MS: u64 = 400;
#[cfg(windows)]
pub(super) const DEFAULT_FAST_UIA_MAX_ITEMS: usize = 150;

#[derive(Clone, Copy)]
pub(super) struct CaptureOpts<'a> {
    pub(super) controls: bool,
    pub(super) filter: Option<&'a str>,
    pub(super) max_items: Option<usize>,
    pub(super) settle: bool,
    pub(super) fast_activate_settle: bool,
    pub(super) fast_scroll_settle: bool,
    pub(super) settle_hard_cap_ms: Option<u64>,
    pub(super) allow_fg_change: bool,
    pub(super) crop_to_window: bool,
    /// Enables native-res single-window client-body OCR fallback ONLY when the target/foreground
    /// window is a non-browser self-drawn window (`!is_browser_exe_stem` and `body_uia < 3`),
    /// cropped strictly to that window's bounds (never full-monitor 4K desktop OCR, #49 P0-3).
    pub(super) allow_ocr: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) ocr_timeout: Duration,
    /// Trailing explicit `wait(ms)` folded into causal settle (None for standalone waits / normal views).
    pub(super) trailing_wait_budget_ms: Option<u64>,
    pub(super) trailing_wait_elapsed_ms: u64,
    pub(super) post_input_debounce: bool,
    #[cfg(windows)]
    pub(super) causal_epoch: Option<reactive_bus::ActionEpoch>,
    /// Require a fresh first monitor frame (never reuse stale DXGI `last_frame` on `NoUpdate`).
    pub(super) require_fresh: bool,
    /// True when `pad_zoom_image_region` expanded a tiny sliver zoom crop to minimum readable size.
    pub(super) zoom_clamped: bool,
}

impl Default for CaptureOpts<'_> {
    fn default() -> Self {
        Self {
            controls: true,
            filter: None,
            max_items: None,
            settle: false,
            fast_activate_settle: false,
            fast_scroll_settle: false,
            settle_hard_cap_ms: None,
            allow_fg_change: false,
            crop_to_window: false,
            allow_ocr: false,
            ocr_timeout: Duration::from_millis(180),
            trailing_wait_budget_ms: None,
            trailing_wait_elapsed_ms: 0,
            post_input_debounce: false,
            #[cfg(windows)]
            causal_epoch: None,
            require_fresh: false,
            zoom_clamped: false,
        }
    }
}

pub(super) fn capture(owner: &str, window_id: Option<u32>, monitor_id: Option<u32>, region: Option<Region>, max_edge: u32, opts: CaptureOpts<'_>, state: &mut Option<Snapshot>) -> Result<Value> {
    let _activity = crate::taskbar_status::activity("截取画面");
    let started = Instant::now();
    let mut capture_ms = 0;
    let mut resize_ms = 0;
    let mut encode_ms = 0;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut uia_ms = 0u128;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut uia_worker_ms = 0u128;
    let bg = background::active();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_variables))]
    let requested_window = window_id;
    #[cfg_attr(not(windows), allow(unused_variables))]
    let is_explicit_zoom = region.is_some();
    #[cfg(windows)]
    privilege::check_session_ready()?;
    if bg {
        background::check_scope(window_id.is_some())?;
    }
    // Ordinary desktop observations use visible monitor pixels unless `crop_to_window` (or `background: true` on Windows) is active.
    // On Windows, locate the window's monitor via Win32 `MonitorFromWindow` instead of `Window::all()`.
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut effective_region = region;
    #[cfg(windows)]
    let mut wgc_ready: Option<(u32, Surface, bool, WgcFirstGrab)> = None;
    #[cfg(windows)]
    type WgcFirstGrab = Option<wgc::WgcGrab>;
    #[cfg(windows)]
    if bg || opts.crop_to_window {
        if let Some(wid) = window_id {
            if bg {
                privilege::check_window_writable(wid)?;
            }
            let Some(info) = privilege::window_info(wid) else {
                wgc::evict_window(wid);
                return Err(closed_window_error(Some(wid)));
            };
            if info.minimized {
                return Err(if bg {
                    "后台目标窗口已最小化（DWM 已停止合成纹理），请先恢复窗口后再进行后台观察/操作".into()
                } else {
                    "窗口已最小化，请先激活或恢复窗口后再截图".into()
                });
            }
            if info.rect.2 > 0 && info.rect.3 > 0 {
                let require_borderless = bg;
                let wgc_started = Instant::now();
                let wgc_res = wgc::capture_window_meta(wid, require_borderless);
                capture_ms += wgc_started.elapsed().as_millis();
                if let Ok(first) = wgc_res {
                    wgc_ready = Some((
                        wid,
                        Surface {
                            id: wid,
                            pid: Some(info.pid),
                            x: info.rect.0,
                            y: info.rect.1,
                            width: info.rect.2,
                            height: info.rect.3,
                        },
                        require_borderless,
                        Some(first),
                    ));
                }
            }
        }
    }

    let (window_id, monitor_id) = if bg {
        #[cfg(windows)]
        let host_mon = window_id.and_then(|id| {
            let (mx, my, mw, mh) = privilege::window_monitor_rect(id)?;
            let monitors = Monitor::all().ok()?;
            monitors.iter().find_map(|m| {
                let s = monitor_surface(m).ok()?;
                (s.x == mx && s.y == my && s.width == mw && s.height == mh).then_some(s.id)
            })
        });
        #[cfg(not(windows))]
        let host_mon = monitor_id;
        (window_id, host_mon)
    } else {
        #[cfg(windows)]
        let resolved_mon = match window_id {
            Some(id) => {
                ensure_window_exists(id)?;
                if let Some((mx, my, mw, mh)) = privilege::window_monitor_rect(id) {
                    let monitors = Monitor::all().map_err(err)?;
                    let matched = monitors.iter().find_map(|m| {
                        let s = monitor_surface(m).ok()?;
                        (s.x == mx && s.y == my && s.width == mw && s.height == mh).then_some(s.id)
                    });
                    if opts.crop_to_window && wgc_ready.is_none() && effective_region.is_none() {
                        if let Some(info) = privilege::window_info(id) {
                            let rx = (info.rect.0 as i64 - mx as i64).clamp(0, mw as i64) as u32;
                            let ry = (info.rect.1 as i64 - my as i64).clamp(0, mh as i64) as u32;
                            let r_right = (info.rect.0 as i64 + info.rect.2 as i64 - mx as i64)
                                .clamp(0, mw as i64) as u32;
                            let r_bottom = (info.rect.1 as i64 + info.rect.3 as i64 - my as i64)
                                .clamp(0, mh as i64) as u32;
                            let rw = r_right.saturating_sub(rx);
                            let rh = r_bottom.saturating_sub(ry);
                            if rw >= 16 && rh >= 16 {
                                effective_region = Some(Region { x: rx, y: ry, width: rw, height: rh });
                            }
                        }
                    }
                    matched.or(monitor_id)
                } else {
                    Some(window(id)?.current_monitor().map_err(err)?.id().map_err(err)?)
                }
            }
            None => monitor_id,
        };
        #[cfg(not(windows))]
        let resolved_mon = match window_id {
            Some(id) => Some(window(id)?.current_monitor().map_err(err)?.id().map_err(err)?),
            None => monitor_id,
        };
        (None, resolved_mon)
    };
    let region = effective_region;
    let prev_snap = state
        .as_ref()
        .filter(|s| s.owner == owner && s.background == bg && s.taken.elapsed() <= Duration::from_secs(180));
    let previous = prev_snap.map(|s| s.delivered.clone()).unwrap_or_default();
    let prev_raw_cache = prev_snap.map(|s| s.raw_resize_cache.clone()).unwrap_or_default();
    let prev_elements_sig = prev_snap.and_then(|s| s.last_elements_sig.clone());
    let prev_disabled_buttons = prev_snap.and_then(|s| s.last_disabled_buttons.clone());
    let prev_snap_fg = prev_snap.and_then(|s| s.foreground);
    let zoom_parent_shot_and_hint: Option<(Shot, (String, u32, u32, u32, u32))> = if region.is_some() {
        find_latest_full_snapshot(owner, bg, prev_snap).and_then(|s| {
            let pshot = s
                .shots
                .iter()
                .find(|sh| {
                    window_id.is_some_and(|w| sh.wgc_window == Some(w) || sh.surface.id == w)
                        || monitor_id.is_some_and(|m| sh.surface.id == m || sh.host_monitor_id == Some(m))
                })
                .or_else(|| s.shots.first())?;
            Some((
                pshot.clone(),
                (
                    s.id.clone(),
                    pshot.pixels.0,
                    pshot.pixels.1,
                    pshot.source_pixels.0,
                    pshot.source_pixels.1,
                ),
            ))
        })
    } else {
        None
    };
    #[cfg_attr(not(windows), allow(unused_variables))]
    let zoom_parent_shot = zoom_parent_shot_and_hint.as_ref().map(|(sh, _)| sh.clone());
    let zoom_parent_hint = zoom_parent_shot_and_hint.map(|(_, h)| h);
    let mut delivered: Vec<Delivered> = Vec::new();
    let mut next_raw_cache: Vec<RawResizeCache> = Vec::new();

    let id = uuid::Uuid::new_v4().to_string();
    let sequence = OBSERVATION_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let folder = shot_folder(owner, "desktop-shots");
    std::fs::create_dir_all(&folder).map_err(err)?;
    let mut before = foreground()?;
    let cursor_before = if bg { None } else { cursor_position() };
    let nova_bounds = if !bg && region.is_none() { nova_regions::visible() } else { Vec::new() };

    #[cfg(windows)]
    let will_settle = opts.settle || opts.trailing_wait_budget_ms.is_some();
    #[cfg(windows)]
    let (mut uia_target, mut focused_popup) = if opts.controls && !will_settle {
        resolve_uia_target_and_popup(requested_window, before)
    } else {
        (None, None)
    };
    #[cfg(windows)]
    if is_explicit_zoom {
        if let Some(r) = region {
            let zoom_origin = wgc_ready
                .as_ref()
                .map(|(_, surf, _, _)| (surf.x, surf.y))
                .or_else(|| zoom_parent_shot.as_ref().map(|ps| (ps.surface.x, ps.surface.y)))
                .or_else(|| {
                    uia_target
                        .and_then(privilege::window_monitor_rect)
                        .map(|(mx, my, _, _)| (mx, my))
                });
            if let Some((ox, oy)) = zoom_origin {
                let zx = (ox as i64 + r.x as i64 + (r.width / 2) as i64)
                    .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                let zy = (oy as i64 + r.y as i64 + (r.height / 2) as i64)
                    .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                maybe_mark_direct_browser_engagement_at_point(owner, uia_target, zx, zy);
            }
        }
    }
    #[cfg(windows)]
    let mut uia_warning: Option<String> = None;
    #[cfg(windows)]
    let mut uia_pending = uia_target.and_then(|hwnd| {
        match uia::start_fast_with_popup(
            hwnd,
            focused_popup,
            opts.max_items.unwrap_or(DEFAULT_FAST_UIA_MAX_ITEMS),
            opts.filter,
        ) {
            Ok(p) => Some(p),
            Err(e) => {
                uia_warning = Some(e);
                None
            }
        }
    });
    #[cfg(windows)]
    let mut uia_report: Option<uia::Report> = None;
    #[cfg(windows)]
    let mut foreign_occluders: Vec<(i32, i32, i32, i32)> = Vec::new();
    #[cfg(windows)]
    let mut uia_target_pid: Option<u32> = uia_target.and_then(|h| privilege::window_info_fast(h).map(|w| w.pid));

    let mut shots = Vec::new();
    let mut images = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut controls_out: Vec<ControlTarget> = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut elements_lines: Vec<String> = Vec::new();
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut elements_summary: Vec<ElementSummary> = Vec::new();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_outside: Option<(String, i32, i32)> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_is_non_confirm_popover = false;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_rect: Option<(i32, i32, i32, i32)> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut overlay_json: Option<Value> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut primary_scroll: Option<(String, i32, i32)> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut scroll_hint: Option<String> = None;
    #[cfg(any(windows, target_os = "macos"))]
    let mut next_control_id: u32 = 1;
    let host_mon_for_wgc = monitor_id;

    let mut save = |surface: Surface, image_arc: Arc<xcap::image::RgbaImage>, stability: Value, overlay, desktop_capture, current_fg: Option<(u32, u32)>, is_wgc: bool, frame_changed_vs_pre: bool, _monitor: Option<&Monitor>| -> Result<()> {
        #[cfg(not(windows))]
        let _ = frame_changed_vs_pre;
        #[cfg(windows)]
        if opts.controls && uia_pending.is_none() && uia_report.is_none() && uia_warning.is_none() {
            if will_settle && should_invalidate_uia_after_settle(&stability, frame_changed_vs_pre) {
                uia::invalidate_cache();
            }
            let (resolved_target, resolved_popup) =
                resolve_uia_target_and_popup(requested_window, current_fg);
            uia_target = resolved_target;
            focused_popup = resolved_popup;
            uia_target_pid = uia_target.and_then(|h| privilege::window_info_fast(h).map(|w| w.pid));
            uia_pending = uia_target.and_then(|hwnd| {
                match uia::start_fast_with_popup(
                    hwnd,
                    focused_popup,
                    opts.max_items.unwrap_or(DEFAULT_FAST_UIA_MAX_ITEMS),
                    opts.filter,
                ) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        uia_warning = Some(e);
                        None
                    }
                }
            });
        }
        let captured_at = chrono::Utc::now().to_rfc3339();
        if surface.width == 0 || surface.height == 0 || image_arc.width() == 0 || image_arc.height() == 0 {
            return Err("截图范围为空".into());
        }
        let mut image_id = format!(
            "{}-{}",
            if window_id.is_some() || is_wgc {
                "window"
            } else {
                "monitor"
            },
            surface.id
        );
        if let Some(r) = region {
            image_id.push_str(&format!("-region-{}-{}-{}-{}", r.x, r.y, r.width, r.height));
        }
        let original_pixels = image_arc.dimensions();
        let ignored_bounds = if desktop_capture && region.is_none() {
            if opts.settle {
                nova_regions::stable(&nova_bounds, &nova_regions::visible())
            } else {
                nova_bounds.clone()
            }
        } else { Vec::new() };
        let resize_started = Instant::now();
        let (crop_w, crop_h) = match region {
            Some(r) => {
                r.validate(original_pixels)?;
                (r.width, r.height)
            }
            None => original_pixels,
        };
        let long = crop_w.max(crop_h) as f64;
        let requested_scale = if max_edge > 0 && (region.is_some() || long > max_edge as f64) {
            max_edge as f64 / long
        } else {
            1.0
        };
        let scale = requested_scale.min(crate::lyra::bridge::vision_scale(crop_w as f64, crop_h as f64));
        let target_dims = if scale != 1.0 {
            (
                (crop_w as f64 * scale).round().max(1.0) as u32,
                (crop_h as f64 * scale).round().max(1.0) as u32,
            )
        } else {
            (crop_w, crop_h)
        };
        // #49 P0-2 + J1: Static-frame `Arc::ptr_eq` zero-resize short-circuit across BOTH DXGI and WGC!
        let cached_hit = prev_raw_cache.iter().find(|c| {
            c.stream == image_id
                && Arc::ptr_eq(&c.raw, &image_arc)
                && c.target_dims == target_dims
                && c.region == region
        });
        let mut image = if let Some(hit) = cached_hit {
            (*hit.resized).clone()
        } else if let Some(r) = region {
            let cropped = crop_rgba_fast(image_arc.as_ref(), r.x, r.y, r.width, r.height);
            if scale != 1.0 {
                downscale_rgba_owned_fast(cropped, target_dims.0, target_dims.1)
            } else {
                cropped
            }
        } else if scale != 1.0 {
            downscale_rgba_ref_fast(image_arc.as_ref(), target_dims.0, target_dims.1)
        } else {
            (*image_arc).clone()
        };
        let unannotated_arc = if region.is_none() {
            let resized_arc = cached_hit
                .map(|h| Arc::clone(&h.resized))
                .unwrap_or_else(|| Arc::new(image.clone()));
            next_raw_cache.push(RawResizeCache {
                stream: image_id.clone(),
                raw: Arc::clone(&image_arc),
                target_dims,
                region,
                resized: Arc::clone(&resized_arc),
            });
            Some(resized_arc)
        } else {
            None
        };
        let ignored: Vec<_> = ignored_bounds
            .into_iter()
            .filter_map(|r| overlay_region(&surface, image.dimensions(), Some(r)))
            .collect();
        let padded_ignored = nova_regions::expand_scaled_regions(&ignored, original_pixels, image.dimensions());
        let plain = if !padded_ignored.is_empty() {
            Arc::new(nova_regions::comparison_pixels(&image, &padded_ignored))
        } else if let Some(shared) = unannotated_arc {
            shared
        } else {
            Arc::new(image.clone())
        };
        resize_ms += resize_started.elapsed().as_millis();
        let shot = Shot {
            image_id: image_id.clone(),
            surface: surface.clone(),
            pixels: image.dimensions(),
            source_pixels: original_pixels,
            region,
            overlay,
            desktop_capture,
            wgc_window: is_wgc.then_some(surface.id),
            host_monitor_id: if is_wgc {
                host_mon_for_wgc
            } else if window_id.is_none() {
                Some(surface.id)
            } else {
                None
            },
        };

        // Stamp crisp offline [1][2] SoM badges ONLY on `image` (never on `plain` or the live screen).
        // Always retain UIA `[id]` bindings even when settle timed out on a spinner/animation.
        #[cfg(windows)]
        let som_sig = {
            let mut just_waited_uia = false;
            if let Some(pending) = uia_pending.take() {
                let uia_started = Instant::now();
                match pending.wait() {
                    Ok(rep) => {
                        uia_worker_ms += rep.elapsed_ms;
                        uia_report = Some(rep);
                    }
                    Err(e) => { uia_warning.get_or_insert(e); }
                }
                just_waited_uia = true;
                uia_ms += uia_started.elapsed().as_millis();
            }
            let in_ignored = |cx: u32, cy: u32| {
                ignored.iter().any(|r| cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom)
            };
            let mut som_boxes = Vec::new();
            let mut pending_els: Vec<PendingShotElement> = Vec::new();

            // Resolve active popup/flyout/menu overlay from EITHER `uia_report.overlay`, `uia_target`
            // itself being a focused popup window (e.g. WeChat `Qt5*ToolSaveBits` / `#32768` /
            // `PopupWindowSiteBridge` / same-PID `<75%` popup), OR `uia::discover_popup_hwnds` above `uia_target`.
            #[derive(Clone, Copy)]
            struct ResolvedOverlay {
                window_id: Option<u32>,
                kind: &'static str,
                phys_rect: (i32, i32, i32, i32),
                has_confirm: bool,
                surface_rect: (i32, i32, i32, i32),
            }
            let resolved_overlay: Option<ResolvedOverlay> = uia_report
                .as_ref()
                .and_then(|r| r.overlay.as_ref())
                .map(|ov| ResolvedOverlay {
                    window_id: ov.window_id.or(focused_popup.map(|p| p.window_id)).or(uia_target),
                    kind: ov.kind,
                    phys_rect: ov.rect,
                    has_confirm: ov.has_confirm,
                    surface_rect: ov.surface_rect,
                })
                .or_else(|| {
                    let active_pop = focused_popup
                        .or_else(|| current_fg.and_then(|(h, _)| privilege::is_popup_or_menu_window(h)))
                        .or_else(|| uia_target.and_then(privilege::is_popup_or_menu_window));
                    if let Some(pop) = active_pop {
                        return Some(ResolvedOverlay {
                            window_id: Some(pop.window_id),
                            kind: pop.kind,
                            phys_rect: pop.rect,
                            has_confirm: false,
                            surface_rect: pop.rect,
                        });
                    }
                    let th = uia_target?;
                    let (x, y, w, h) = privilege::window_info_fast(th)?.rect;
                    let wrect = (x, y, w as i32, h as i32);
                    let &(pop_h, _, pop_kind, pop_rect) =
                        uia::discover_popup_hwnds(th, wrect).first()?;
                    Some(ResolvedOverlay {
                        window_id: Some(pop_h),
                        kind: pop_kind,
                        phys_rect: pop_rect,
                        has_confirm: false,
                        surface_rect: pop_rect,
                    })
                });
            if just_waited_uia {
                foreign_occluders = if is_wgc || bg {
                    Vec::new()
                } else if let Some(th) = uia_target {
                    let mut trusted_hwnds: Vec<u32> = Vec::new();
                    if let Some(ow) = resolved_overlay.and_then(|o| o.window_id) {
                        trusted_hwnds.push(ow);
                    }
                    if let Some(ref rep) = uia_report {
                        for it in &rep.items {
                            if it.owner_hwnd != 0 && !trusted_hwnds.contains(&it.owner_hwnd) {
                                trusted_hwnds.push(it.owner_hwnd);
                            }
                        }
                    }
                    foreign_occluders_above_with_context(
                        th,
                        resolved_overlay.map(|o| o.phys_rect),
                        &trusted_hwnds,
                    )
                } else {
                    Vec::new()
                };
            }
            let in_foreign = |px: i32, py: i32| {
                foreign_occluders.iter().any(|&(l, t, r, b)| px >= l && px < r && py >= t && py < b)
            };
            let raw_ov_shot_bounds: Option<[u32; 4]> =
                resolved_overlay.and_then(|ov| map_screen_rect_to_shot(&shot, ov.phys_rect));
            let separate_popup_overlay = resolved_overlay
                .and_then(|o| o.window_id)
                .is_some_and(|ow| Some(ow) != uia_target);
            let min_ov_uia_bounds: Option<[u32; 4]> = match (&uia_report, raw_ov_shot_bounds) {
                (Some(rep), Some(raw_b)) => {
                    let ov_wid = resolved_overlay.and_then(|o| o.window_id);
                    rep.items
                        .iter()
                        .filter(|it| {
                            if separate_popup_overlay {
                                (it.owner_hwnd != 0 && Some(it.owner_hwnd) != uia_target)
                                    || (ov_wid.is_some() && Some(it.owner_hwnd) == ov_wid)
                            } else {
                                it.in_overlay
                            }
                        })
                        .filter_map(|it| map_screen_rect_to_shot(&shot, it.rect))
                        .filter_map(|r| {
                            let x0 = r[0].max(raw_b[0]);
                            let y0 = r[1].max(raw_b[1]);
                            let x1 = r[0].saturating_add(r[2]).min(raw_b[0].saturating_add(raw_b[2]));
                            let y1 = r[1].saturating_add(r[3]).min(raw_b[1].saturating_add(raw_b[3]));
                            (x1 > x0.saturating_add(3) && y1 > y0.saturating_add(3))
                                .then_some([x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)])
                        })
                        .reduce(|acc, r| union_clamped_rect(acc, r, shot.pixels))
                }
                _ => None,
            };
            let ov_shot_bounds: Option<[u32; 4]> = raw_ov_shot_bounds
                .map(|raw_b| tighten_popup_shadow_bounds(&image, raw_b, min_ov_uia_bounds));

            if overlay_json.is_none() {
                if let (Some(ov), Some(ov_bounds)) = (resolved_overlay, ov_shot_bounds) {
                    overlay_is_non_confirm_popover = is_non_confirm_popover_overlay(ov.kind, ov.has_confirm);
                    overlay_rect = Some(ov.surface_rect);
                    // Probe a live UIA-verified blank outside point ONLY when a non-confirm popover is open
                    // (0ms on normal frames; skipped in background mode so we never probe occluding windows).
                    let out_pt: Option<(i32, i32)> = if overlay_is_non_confirm_popover && !bg && !is_explicit_zoom {
                        let raw_h = uia_target.or(ov.window_id).unwrap_or(0);
                        resolve_host_window_rect(raw_h)
                            .and_then(|(hh, hr)| {
                                let item_rects: Vec<(i32, i32, i32, i32)> = uia_report
                                    .as_ref()
                                    .map(|r| r.items.iter().map(|it| it.rect).collect())
                                    .unwrap_or_default();
                                let mut extra_excluded: Vec<(i32, i32, i32, i32)> =
                                    uia::discover_popup_hwnds(hh, hr)
                                        .into_iter()
                                        .map(|(_, _, _, r)| r)
                                        .collect();
                                if ov.phys_rect != ov.surface_rect {
                                    extra_excluded.push(ov.phys_rect);
                                }
                                probe_live_outside_point(
                                    &shot,
                                    hh,
                                    hr,
                                    Some(ov.surface_rect),
                                    &extra_excluded,
                                    &item_rects,
                                    None,
                                )
                            })
                            .filter(|&(sx, sy)| !in_foreign(sx, sy))
                            .and_then(|pt| map_screen_pt_to_shot_strict(&shot, pt))
                            .filter(|&(ix, iy)| !in_ignored(ix as u32, iy as u32))
                    } else {
                        None
                    };
                    overlay_outside = out_pt.map(|(ix, iy)| (shot.image_id.clone(), ix, iy));
                    let hint = overlay_action_hint_with_outside(ov.has_confirm, out_pt);
                    overlay_json = Some(json!({
                        "windowId": ov.window_id,
                        "bounds": ov_bounds,
                        "rect": ov_bounds,
                        "surfaceBounds": map_screen_rect_to_shot(&shot, ov.surface_rect),
                        "kind": ov.kind,
                        "imageId": shot.image_id,
                        "hasConfirm": ov.has_confirm,
                        "outsidePoint": out_pt.map(|(ix, iy)| json!([ix, iy])).unwrap_or(Value::Null),
                        "hint": hint,
                    }));
                }
            }

            if let Some(ref report) = uia_report {
                let has_explicit_in_window_ov_items =
                    !separate_popup_overlay && report.items.iter().any(|i| i.in_overlay);
                let (vis_l, vis_t, vis_r, vis_b) = match shot.region {
                    Some(r) if shot.source_pixels.0 > 0 && shot.source_pixels.1 > 0 => {
                        let sx = shot.surface.width as f64 / shot.source_pixels.0 as f64;
                        let sy = shot.surface.height as f64 / shot.source_pixels.1 as f64;
                        (
                            shot.surface.x.saturating_add((r.x as f64 * sx).round() as i32),
                            shot.surface.y.saturating_add((r.y as f64 * sy).round() as i32),
                            shot.surface.x.saturating_add((r.x.saturating_add(r.width) as f64 * sx).round() as i32),
                            shot.surface.y.saturating_add((r.y.saturating_add(r.height) as f64 * sy).round() as i32),
                        )
                    }
                    _ => (
                        shot.surface.x,
                        shot.surface.y,
                        shot.surface.x.saturating_add(shot.surface.width.min(i32::MAX as u32) as i32),
                        shot.surface.y.saturating_add(shot.surface.height.min(i32::MAX as u32) as i32),
                    ),
                };
                for item in &report.items {
                    let Some((clipped_phys, (screen_x, screen_y))) =
                        clip_item_rect_to_visible(item.rect, (vis_l, vis_t, vis_r, vis_b))
                    else {
                        continue;
                    };
                    if in_foreign(screen_x, screen_y) { continue; }
                    let Some(mut rect) = map_screen_rect_to_shot(&shot, clipped_phys) else { continue; };
                    if item.in_overlay {
                        if let Some(ov_b) = ov_shot_bounds {
                            let cx0 = rect[0].max(ov_b[0]);
                            let cy0 = rect[1].max(ov_b[1]);
                            let cx1 = rect[0].saturating_add(rect[2]).min(ov_b[0].saturating_add(ov_b[2]));
                            let cy1 = rect[1].saturating_add(rect[3]).min(ov_b[1].saturating_add(ov_b[3]));
                            if cx1 <= cx0.saturating_add(3) || cy1 <= cy0.saturating_add(3) {
                                continue;
                            }
                            rect = [cx0, cy0, cx1.saturating_sub(cx0), cy1.saturating_sub(cy0)];
                        }
                    }
                    let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
                    if in_ignored(cx, cy) { continue; }
                    let in_ov = if separate_popup_overlay {
                        (item.owner_hwnd != 0 && Some(item.owner_hwnd) != uia_target)
                            || center_in_bounds(cx, cy, ov_shot_bounds)
                    } else if has_explicit_in_window_ov_items {
                        item.in_overlay
                    } else {
                        item.in_overlay || center_in_bounds(cx, cy, ov_shot_bounds)
                    };
                    // J10.2: Preserve popup/owner HWND & PID accurately per item.
                    let item_hwnd = if item.owner_hwnd != 0 {
                        Some(item.owner_hwnd)
                    } else {
                        uia_target
                    };
                    let item_pid = if item.owner_pid != 0 {
                        Some(item.owner_pid)
                    } else {
                        uia_target_pid
                    };
                    let semantic = item_hwnd.map(|hwnd| SemanticMeta {
                        hwnd,
                        runtime_id: item.runtime_id.clone(),
                        role: item.role.clone(),
                        name: item.name.clone(),
                        automation_id: item.automation_id.clone(),
                        patterns: item.patterns,
                        in_overlay: in_ov,
                        disabled: item.disabled,
                        checked: item.checked,
                        sort: item.sort,
                        is_plain_button: item.is_plain_button,
                    });
                    let mut body = item.role.clone();
                    if !item.name.is_empty() {
                        body.push_str(&format!(" \"{}\"", item.name.replace('\n', " ").replace('"', "'")));
                    }
                    let mut state_bits = String::new();
                    if let Some(val) = item.value.as_deref().filter(|v| !v.is_empty() && *v != item.name) {
                        let safe_val = val.replace('\n', " ").replace('"', "'");
                        body.push_str(&format!(" val=\"{safe_val}\""));
                        state_bits.push_str(&format!("val={safe_val};"));
                    }
                    if let Some(ch) = item.checked {
                        body.push_str(if ch { " [checked]" } else { " [unchecked]" });
                        state_bits.push_str(if ch { "checked;" } else { "unchecked;" });
                    }
                    if item.disabled {
                        body.push_str(" [disabled]");
                        state_bits.push_str("disabled;");
                    }
                    if item.editable { body.push_str(" [editable]"); }
                    if let Some(sort_dir) = item.sort {
                        body.push_str(&format!(" [sort={sort_dir}]"));
                        state_bits.push_str(&format!("sort={sort_dir};"));
                    }
                    if let Some((pct, view)) = item.scroll {
                        if should_emit_item_scroll_badge(item.rect, view) {
                            let dir = if pct < 98.0 { "↓more" } else { "bottom" };
                            body.push_str(&format!(" scroll={pct:.0}%({dir})"));
                        }
                    }
                    pending_els.push(PendingShotElement {
                        x: cx as i32,
                        y: cy as i32,
                        screen_x,
                        screen_y,
                        target_pid: item_pid,
                        rect,
                        semantic,
                        in_overlay: in_ov,
                        role_and_body: body,
                        summary_entry: Some((
                            format!("{}|{}|{}", item.role, item.automation_id, item.name),
                            format!("{} \"{}\"", item.role, item.name.replace('\n', " ")),
                            state_bits,
                        )),
                    });
                }
                if primary_scroll.is_none() {
                    if let Some(ref sc) = report.scroll {
                        if let Some(sc_rect) = map_screen_rect_to_shot(&shot, sc.rect) {
                            let (scx, scy) = ((sc_rect[0] + sc_rect[2] / 2) as i32, (sc_rect[1] + sc_rect[3] / 2) as i32);
                            primary_scroll = Some((shot.image_id.clone(), scx, scy));
                            scroll_hint = Some(format_scroll_hint(sc.percent, sc.view_size));
                        }
                    }
                }
            }

            // J8.1 + J8.2 + J3 Universal `<5ms` DirectUI / Unconnected-Browser / Sparse-Pane OCR & `图标` Detection:
            // 1) Gated by `!uia::should_prune_browser_document` (0ms overhead when Chrome extension IS connected,
            //    while unlocking `zoom` OCR, sparse-pane OCR, and `<5ms` icon glyphs when disconnected / `chrome://` / Firefox);
            // 2) Fixes "1 `<input>` kills viewport OCR": when UIA controls only cluster in a top bar (`<= 20%` height)
            //    and/or side rail (`<= 25%` width), runs bounded (`<= 1280px` max edge) OCR + icon detection on the sparse main pane!
            if opts.controls && opts.filter.is_none() {
                let target_visible = uia_target.is_some_and(is_hwnd_visible_uncloaked);
                let target_h_for_prune = uia_target.unwrap_or(0);
                let target_info = uia_target
                    .filter(|_| target_visible)
                    .and_then(privilege::window_info_fast)
                    .filter(|info| {
                        !info.minimized
                            && (is_explicit_zoom
                                || !uia::should_prune_browser_document_for_hwnd(
                                    target_h_for_prune,
                                    &info.exe_stem,
                                    &info.title,
                                ))
                    });
                let target_is_popup = resolved_overlay
                    .and_then(|ov| ov.window_id)
                    .is_some_and(|pw| Some(pw) == uia_target);
                let count_uia_in_rect =
                    |els: &[PendingShotElement], [rx, ry, rw, rh]: [u32; 4], overlay_only: Option<bool>| -> usize {
                        let (x1, y1) = (rx.saturating_add(rw), ry.saturating_add(rh));
                        els.iter()
                            .filter(|c| {
                                c.element_kind() == ShotElementKind::Uia
                                    && !ocr::is_uia_container_role(c.uia_role())
                                    && overlay_only.is_none_or(|ov| c.in_overlay == ov)
                                    && {
                                        let (cx, cy) = (c.x.max(0) as u32, c.y.max(0) as u32);
                                        cx >= rx && cx < x1 && cy >= ry && cy < y1
                                    }
                            })
                            .count()
                    };
                let mut detected_sparse_subrect: Option<[u32; 4]> = None;

                if opts.allow_ocr || !bg {
                    if let Some(info) = target_info.as_ref() {
                        if shot.region.is_none() && !target_is_popup {
                            if let Some([wx, wy, ww, wh]) = map_screen_rect_to_shot(
                                &shot,
                                (info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32),
                            ) {
                                let titlebar_h = ocr_titlebar_inset_px(
                                    &info.class,
                                    wh,
                                    shot.pixels.1,
                                    shot.surface.height,
                                );
                                let cy = wy.saturating_add(titlebar_h).min(shot.pixels.1);
                                let ch = wh.saturating_sub(titlebar_h);
                                let body_rect = [wx, cy, ww, ch];
                                let body_uia = count_uia_in_rect(&pending_els, body_rect, Some(false));
                                if body_uia >= 3
                                    && should_run_sparse_pane_fallback(&info.exe_stem, body_uia)
                                {
                                    let leaf_non_ov: Vec<[u32; 4]> = pending_els
                                        .iter()
                                        .filter(|c| {
                                            c.element_kind() == ShotElementKind::Uia
                                                && !c.in_overlay
                                                && !ocr::is_uia_container_role(c.uia_role())
                                        })
                                        .map(|c| c.rect)
                                        .collect();
                                    detected_sparse_subrect =
                                        find_sparse_main_content_subrect(body_rect, &leaf_non_ov);
                                }
                            }
                        }
                    }
                }

                if opts.allow_ocr {
                    let ocr_scope_rect: Option<([u32; 4], bool)> = target_info.as_ref().and_then(|info| {
                        if shot.region.is_some() {
                            let full_zoom = [0, 0, shot.pixels.0, shot.pixels.1];
                            let zoom_uia = count_uia_in_rect(&pending_els, full_zoom, None);
                            let allow_zoom_ocr = if is_explicit_zoom {
                                opts.allow_ocr
                                    && opts.controls
                                    && opts.filter.is_none()
                                    && target_visible
                                    && !info.minimized
                                    && zoom_uia < 12
                            } else {
                                should_run_client_body_ocr_for_hwnd(
                                    target_h_for_prune,
                                    opts.allow_ocr,
                                    opts.controls,
                                    opts.filter.is_some(),
                                    target_visible,
                                    info.minimized,
                                    &info.exe_stem,
                                    &info.title,
                                    zoom_uia,
                                )
                            };
                            return (shot.pixels.0 >= 24
                                && shot.pixels.1 >= 24
                                && allow_zoom_ocr)
                                .then_some((full_zoom, false));
                        }
                        let [wx, wy, ww, wh] = map_screen_rect_to_shot(
                            &shot,
                            (info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32),
                        )?;
                        let titlebar_h = if target_is_popup {
                            0
                        } else {
                            ocr_titlebar_inset_px(&info.class, wh, shot.pixels.1, shot.surface.height)
                        };
                        let cy = wy.saturating_add(titlebar_h).min(shot.pixels.1);
                        let ch = wh.saturating_sub(titlebar_h);
                        let base_crect = if target_is_popup {
                            expand_clamped_rect([wx, cy, ww, ch], 2, shot.pixels)
                        } else {
                            [wx, cy, ww, ch]
                        };
                        let body_uia = count_uia_in_rect(
                            &pending_els,
                            base_crect,
                            (!target_is_popup).then_some(false),
                        );
                        let run_main = ww >= 40
                            && ch >= 24
                            && should_run_client_body_ocr_for_hwnd(
                                target_h_for_prune,
                                opts.allow_ocr,
                                opts.controls,
                                opts.filter.is_some(),
                                target_visible,
                                info.minimized,
                                &info.exe_stem,
                                &info.title,
                                body_uia,
                            );
                        let tight_ov = ov_shot_bounds.map(|b| expand_clamped_rect(b, 2, shot.pixels));
                        let ov_sparse = ov_shot_bounds
                            .is_some_and(|raw_ov| count_uia_in_rect(&pending_els, raw_ov, Some(true)) < 3);
                        // When an active overlay popup is open, scope fast DirectUI OCR strictly to
                        // the popup bounds (skipping full-window background OCR while popup is active!)
                        // so latency stays ~100ms instead of running full-window HiDPI OCR every frame.
                        if let Some(pov) = tight_ov {
                            if pov[2] >= 40 && pov[3] >= 24 && ov_sparse {
                                Some((pov, true))
                            } else {
                                None
                            }
                        } else if run_main {
                            Some((base_crect, target_is_popup))
                        } else if let Some(sparse_sub) = detected_sparse_subrect {
                            let sparse_uia = count_uia_in_rect(&pending_els, sparse_sub, Some(false));
                            should_run_client_body_ocr_for_hwnd(
                                target_h_for_prune,
                                opts.allow_ocr,
                                opts.controls,
                                opts.filter.is_some(),
                                target_visible,
                                info.minimized,
                                &info.exe_stem,
                                &info.title,
                                sparse_uia,
                            )
                            .then_some((sparse_sub, false))
                        } else {
                            None
                        }
                    });

                    if let Some((crect, is_popup_scope)) = ocr_scope_rect {
                        let [cx0, cy0, cw, ch] = crect;
                        let (sx0, sy0) = source_point(&shot, cx0 as f64, cy0 as f64);
                        let (sx1, sy1) = source_point(
                            &shot,
                            cx0.saturating_add(cw) as f64,
                            cy0.saturating_add(ch) as f64,
                        );
                        let scx0 = (sx0.floor().max(0.0) as u32).min(original_pixels.0.saturating_sub(1));
                        let scy0 = (sy0.floor().max(0.0) as u32).min(original_pixels.1.saturating_sub(1));
                        let scw = (sx1.ceil().max(0.0) as u32)
                            .saturating_sub(scx0)
                            .min(original_pixels.0.saturating_sub(scx0));
                        let sch = (sy1.ceil().max(0.0) as u32)
                            .saturating_sub(scy0)
                            .min(original_pixels.1.saturating_sub(scy0));
                        if scw >= 24 && sch >= 24 {
                            let native_crop =
                                crop_rgba_fast(image_arc.as_ref(), scx0, scy0, scw, sch);
                            let (nw, nh, ox_scale, oy_scale) =
                                ocr::compute_ocr_downscale_dims(scw, sch, ocr::MAX_DIRECTUI_OCR_EDGE);
                            let ocr_img = if nw != scw || nh != sch {
                                downscale_rgba_owned_fast(native_crop, nw, nh)
                            } else {
                                native_crop
                            };
                            let ocr_limit = opts.max_items.unwrap_or(48).min(48);
                            let ocr_items = if is_popup_scope {
                                ocr::recognize_popup_controls_with_low_contrast_fallback(
                                    ocr_img,
                                    ocr_limit,
                                    opts.ocr_timeout,
                                )
                            } else {
                                ocr::recognize_controls_owned(ocr_img, ocr_limit, opts.ocr_timeout)
                            };
                            let (img_w, img_h) = image.dimensions();
                            let leaf_uia_rects: Vec<[u32; 4]> = pending_els
                                .iter()
                                .filter(|u| {
                                    u.element_kind() == ShotElementKind::Uia
                                        && ocr::is_uia_leaf_for_masking(
                                            u.uia_role(),
                                            u.rect,
                                            img_w,
                                            img_h,
                                        )
                                })
                                .map(|u| u.rect)
                                .collect();
                            for item in ocr_items {
                                let src_x0 = scx0 as f64 + item.rect[0] as f64 * ox_scale;
                                let src_y0 = scy0 as f64 + item.rect[1] as f64 * oy_scale;
                                let src_x1 = scx0 as f64 + (item.rect[0] + item.rect[2]) as f64 * ox_scale;
                                let src_y1 = scy0 as f64 + (item.rect[1] + item.rect[3]) as f64 * oy_scale;
                                let (ix0, iy0) = source_to_image(&shot, (src_x0, src_y0));
                                let (ix1, iy1) = source_to_image(&shot, (src_x1, src_y1));
                                let rx = (ix0.round().max(0.0) as u32).min(image.width().saturating_sub(1));
                                let ry = (iy0.round().max(0.0) as u32).min(image.height().saturating_sub(1));
                                let rw = (ix1.round().max(0.0) as u32)
                                    .saturating_sub(rx)
                                    .min(image.width().saturating_sub(rx));
                                let rh = (iy1.round().max(0.0) as u32)
                                    .saturating_sub(ry)
                                    .min(image.height().saturating_sub(ry));
                                if rw < 6 || rh < 6 { continue; }
                                let rect = [rx, ry, rw, rh];
                                let (cx, cy) = (rx + rw / 2, ry + rh / 2);
                                if in_ignored(cx, cy) { continue; }
                                if leaf_uia_rects
                                    .iter()
                                    .any(|&ur| center_in_bounds(cx, cy, Some(ur)))
                                {
                                    continue;
                                }
                                let Ok((screen_x, screen_y)) = point(&shot, Some(cx as i32), Some(cy as i32)) else { continue; };
                                if in_foreign(screen_x, screen_y) { continue; }
                                let safe_text = item.text.replace('\n', " ").replace('"', "'");
                                pending_els.push(PendingShotElement {
                                    x: cx as i32,
                                    y: cy as i32,
                                    screen_x,
                                    screen_y,
                                    target_pid: uia_target_pid,
                                    rect,
                                    semantic: None,
                                    in_overlay: center_in_bounds(cx, cy, ov_shot_bounds),
                                    role_and_body: format!("ocr \"{safe_text}\""),
                                    summary_entry: None,
                                });
                            }
                        }
                    }
                }

                // Universal `<5ms` pure-Rust `detect_visual_icon_glyphs` across DirectUI / sparse-UIA
                // foreground windows and active popups (scanning active popup bounds FIRST so popup
                // toolbar icons like `🔍`/`😊`/`♡`/`>` are never evicted by background window icons,
                // and classifying each glyph's geometric shape on lossless native-DPI pixels!).
                // Tuple: `(crop_rect, skip_inside_overlay)`
                let mut icon_passes: Vec<([u32; 4], bool)> = Vec::with_capacity(2);
                if let Some(info) = target_info.as_ref() {
                    if opts.allow_ocr || !bg {
                        if shot.region.is_some() {
                            if shot.pixels.0 >= 48 && shot.pixels.1 >= 48 {
                                icon_passes.push(([0, 0, shot.pixels.0, shot.pixels.1], false));
                            }
                        } else {
                            if let Some(ov_b) = ov_shot_bounds {
                                let pov = expand_clamped_rect(ov_b, 4, shot.pixels);
                                let ov_uia = count_uia_in_rect(&pending_els, ov_b, Some(true));
                                if pov[2] >= 48
                                    && pov[3] >= 48
                                    && should_run_popup_icon_fallback(ov_uia)
                                {
                                    icon_passes.push((pov, false));
                                }
                            }
                            if let Some([wx, wy, ww, wh]) = map_screen_rect_to_shot(
                                &shot,
                                (info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32),
                            ) {
                                let cap_inset = if target_is_popup {
                                    0
                                } else {
                                    icon_caption_inset_px(
                                        &info.class,
                                        wh,
                                        shot.pixels.1,
                                        shot.surface.height,
                                    )
                                };
                                let iy0 = wy.saturating_add(cap_inset).min(shot.pixels.1);
                                let ih = wh.saturating_sub(cap_inset);
                                let ix0 = wx.saturating_sub(4);
                                let ix1 = wx.saturating_add(ww).saturating_add(4).min(shot.pixels.0);
                                let iy1 = iy0.saturating_add(ih).saturating_add(4).min(shot.pixels.1);
                                let main_icon_rect =
                                    [ix0, iy0, ix1.saturating_sub(ix0), iy1.saturating_sub(iy0)];
                                let non_ov_uia = count_uia_in_rect(
                                    &pending_els,
                                    main_icon_rect,
                                    (!target_is_popup).then_some(false),
                                );
                                if main_icon_rect[2] >= 48
                                    && main_icon_rect[3] >= 48
                                    && non_ov_uia < 28
                                    && !target_is_popup
                                {
                                    icon_passes.push((main_icon_rect, ov_shot_bounds.is_some()));
                                } else if let Some(sparse_sub) = detected_sparse_subrect {
                                    if sparse_sub[2] >= 48 && sparse_sub[3] >= 48 && !target_is_popup
                                    {
                                        icon_passes.push((sparse_sub, ov_shot_bounds.is_some()));
                                    }
                                }
                            }
                        }
                    }
                }

                let icon_budget = opts
                    .max_items
                    .map(|m| m.clamp(1, 24))
                    .unwrap_or(24);
                let mut total_icons_added = 0usize;
                for ([cx0, cy0, cw, ch], skip_inside_overlay) in icon_passes {
                    let pass_budget = icon_budget.saturating_sub(total_icons_added);
                    if pass_budget == 0 || cw < 48 || ch < 48 {
                        continue;
                    }
                    let scan_budget = pass_budget;
                    let client_crop = crop_rgba_fast(&image, cx0, cy0, cw, ch);
                    // Normalize HiDPI / magnified `zoom` crops to `1x` logical UI scale so
                    // `detect_visual_icon_glyphs` sees standard `11..=42px` icon sizes & spacing!
                    let (det_img, det_sx, det_sy) = if let Some(r) = shot.region {
                        let full_long = original_pixels.0.max(original_pixels.1) as f64;
                        let req_base = if max_edge > 0 && full_long > max_edge as f64 {
                            max_edge as f64 / full_long
                        } else {
                            1.0
                        };
                        let base_1x = req_base
                            .min(crate::lyra::bridge::vision_scale(
                                original_pixels.0 as f64,
                                original_pixels.1 as f64,
                            ))
                            .min(1.0);
                        let lw = (r.width as f64 * base_1x * (cw as f64 / image.width().max(1) as f64))
                            .round()
                            .max(48.0) as u32;
                        let lh = (r.height as f64 * base_1x * (ch as f64 / image.height().max(1) as f64))
                            .round()
                            .max(48.0) as u32;
                        if cw > lw.saturating_add(12) || ch > lh.saturating_add(12) {
                            (
                                downscale_rgba_owned_fast(client_crop, lw, lh),
                                cw as f64 / lw as f64,
                                ch as f64 / lh as f64,
                            )
                        } else {
                            (client_crop, 1.0, 1.0)
                        }
                    } else {
                        (client_crop, 1.0, 1.0)
                    };
                    let (dw, dh) = det_img.dimensions();
                    let existing_in_client: Vec<[u32; 4]> = pending_els
                        .iter()
                        .filter_map(|c| {
                            let ix0 = c.rect[0].max(cx0);
                            let iy0 = c.rect[1].max(cy0);
                            let ix1 = c.rect[0].saturating_add(c.rect[2]).min(cx0.saturating_add(cw));
                            let iy1 = c.rect[1].saturating_add(c.rect[3]).min(cy0.saturating_add(ch));
                            if ix1 <= ix0 || iy1 <= iy0 {
                                return None;
                            }
                            let lx0 = ((ix0.saturating_sub(cx0) as f64) / det_sx).floor().max(0.0) as u32;
                            let ly0 = ((iy0.saturating_sub(cy0) as f64) / det_sy).floor().max(0.0) as u32;
                            let lx1 = ((ix1.saturating_sub(cx0) as f64) / det_sx).ceil().min(dw as f64) as u32;
                            let ly1 = ((iy1.saturating_sub(cy0) as f64) / det_sy).ceil().min(dh as f64) as u32;
                            let cand = [lx0, ly0, lx1.saturating_sub(lx0), ly1.saturating_sub(ly0)];
                            let keep = if c.element_kind() == ShotElementKind::Uia {
                                ocr::is_uia_leaf_for_masking(c.uia_role(), cand, dw, dh)
                            } else {
                                ocr::is_icon_mask_leaf_rect(cand, dw, dh)
                            };
                            keep.then_some(cand)
                        })
                        .collect();
                    for glyph in ocr::detect_visual_icon_glyphs(
                        &det_img,
                        &existing_in_client,
                        scan_budget,
                    ) {
                        if total_icons_added >= icon_budget {
                            break;
                        }
                        let gx = (glyph.rect[0] as f64 * det_sx).round() as u32;
                        let gy = (glyph.rect[1] as f64 * det_sy).round() as u32;
                        let gw = (glyph.rect[2] as f64 * det_sx).round().max(6.0) as u32;
                        let gh = (glyph.rect[3] as f64 * det_sy).round().max(6.0) as u32;
                        let gcx = (glyph.center.0 as f64 * det_sx).round() as u32;
                        let gcy = (glyph.center.1 as f64 * det_sy).round() as u32;
                        let rx = cx0.saturating_add(gx).min(image.width().saturating_sub(1));
                        let ry = cy0.saturating_add(gy).min(image.height().saturating_sub(1));
                        let rw = gw.min(image.width().saturating_sub(rx));
                        let rh = gh.min(image.height().saturating_sub(ry));
                        if rw < 6 || rh < 6 {
                            continue;
                        }
                        let rect = [rx, ry, rw, rh];
                        let cx = (cx0 + gcx).min(image.width().saturating_sub(1));
                        let cy = (cy0 + gcy).min(image.height().saturating_sub(1));
                        if skip_inside_overlay && center_in_bounds(cx, cy, ov_shot_bounds) {
                            continue;
                        }
                        if in_ignored(cx, cy) {
                            continue;
                        }
                        let Ok((screen_x, screen_y)) =
                            point(&shot, Some(cx as i32), Some(cy as i32))
                        else {
                            continue;
                        };
                        if in_foreign(screen_x, screen_y) {
                            continue;
                        }
                        // Classify icon shape on lossless native-DPI frame `image_arc` BEFORE JPEG resize!
                        let (nsx0, nsy0) = source_point(&shot, rx as f64, ry as f64);
                        let (nsx1, nsy1) = source_point(&shot, (rx + rw) as f64, (ry + rh) as f64);
                        let nx0 = (nsx0.floor().max(0.0) as u32).saturating_sub(2);
                        let ny0 = (nsy0.floor().max(0.0) as u32).saturating_sub(2);
                        let nx1 = (nsx1.ceil().max(0.0) as u32)
                            .saturating_add(2)
                            .min(original_pixels.0);
                        let ny1 = (nsy1.ceil().max(0.0) as u32)
                            .saturating_add(2)
                            .min(original_pixels.1);
                        let native_rect =
                            [nx0, ny0, nx1.saturating_sub(nx0), ny1.saturating_sub(ny0)];
                        let shape_hint = if nx1 > nx0 && ny1 > ny0 {
                            ocr::classify_icon_glyph_shape(image_arc.as_ref(), native_rect)
                                .or_else(|| ocr::classify_icon_glyph_shape(&image, rect))
                        } else {
                            ocr::classify_icon_glyph_shape(&image, rect)
                        };
                        let icon_label = ocr::format_icon_label(shape_hint);
                        total_icons_added += 1;
                        pending_els.push(PendingShotElement {
                            x: cx as i32,
                            y: cy as i32,
                            screen_x,
                            screen_y,
                            target_pid: uia_target_pid,
                            rect,
                            semantic: None,
                            in_overlay: center_in_bounds(cx, cy, ov_shot_bounds),
                            role_and_body: icon_label.clone(),
                            summary_entry: Some((
                                format!("图标||{cx},{cy}"),
                                icon_label,
                                String::new(),
                            )),
                        });
                    }
                }
            }

            contextualize_pending_close_elements(&mut pending_els);
            finalize_shot_elements(
                pending_els,
                &shot.image_id,
                ov_shot_bounds,
                Some(opts.max_items.unwrap_or(DEFAULT_MAX_SHOT_ELEMENTS)),
                &mut next_control_id,
                &mut controls_out,
                &mut som_boxes,
                &mut elements_lines,
                &mut elements_summary,
            );
            let (w, h) = image.dimensions();
            if !som_boxes.is_empty() {
                crate::browser::annotate::draw_som_raw(
                    image.as_mut(), w, h, &som_boxes, (0.0, 0.0, w as f64, h as f64),
                );
                Some(crate::browser::annotate::som_signature(&som_boxes, w, h, (0.0, 0.0, w as f64, h as f64)))
            } else {
                None
            }
        };
        #[cfg(target_os = "macos")]
        let som_sig: Option<u64> = {
            let mut som_boxes = Vec::new();
            if !bg && opts.controls {
                let target_pid = requested_window
                    .and_then(|wid| window(wid).ok().and_then(|w| w.pid().ok()))
                    .or_else(|| current_fg.map(|(_, pid)| pid));
                if let Some(pid) = target_pid {
                    if let Ok(ax_items) = background::mac_collect_ax(pid, 8, opts.max_items.unwrap_or(60), opts.filter) {
                        for item in ax_items {
                            let Some(rect) = map_screen_rect_to_shot(&shot, item.rect) else { continue; };
                            let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
                            let cid = next_control_id;
                            next_control_id += 1;
                            controls_out.push(ControlTarget {
                                id: cid,
                                image_id: shot.image_id.clone(),
                                x: cx as i32,
                                y: cy as i32,
                                screen_x: item.rect.0 + item.rect.2 / 2,
                                screen_y: item.rect.1 + item.rect.3 / 2,
                                target_pid: Some(pid),
                                rect,
                                semantic: None,
                            });
                            som_boxes.push(crate::browser::annotate::SomBox {
                                id: cid,
                                rect: [rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64],
                            });
                            let mut line = format!("[{cid}] {}", item.role);
                            if !item.name.is_empty() {
                                line.push_str(&format!(" \"{}\"", item.name.replace('\n', " ").replace('"', "'")));
                            }
                            if item.disabled { line.push_str(" [disabled]"); }
                            if item.editable { line.push_str(" [editable]"); }
                            line.push_str(&format!(" @({cx},{cy})"));
                            elements_lines.push(line);
                            elements_summary.push(ElementSummary {
                                key: format!("{}||{}", item.role, item.name),
                                label: format!("[{cid}] {} \"{}\"", item.role, item.name.replace('\n', " ")),
                                state: if item.disabled { "disabled;".into() } else { String::new() },
                            });
                        }
                    }
                }
            }
            let (w, h) = image.dimensions();
            if !som_boxes.is_empty() {
                crate::browser::annotate::draw_som_raw(
                    image.as_mut(), w, h, &som_boxes, (0.0, 0.0, w as f64, h as f64),
                );
                Some(crate::browser::annotate::som_signature(&som_boxes, w, h, (0.0, 0.0, w as f64, h as f64)))
            } else {
                None
            }
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let som_sig: Option<u64> = None;

        let cursor = cursor_before.filter(|p| Some(*p) == cursor_position())
            .filter(|_| window_id.is_none() || current_fg.map(|f| f.0) == window_id)
            .and_then(|p| mark_cursor(&mut image, &surface, original_pixels, region, p));
        let encode_started = Instant::now();
        let is_animating = stability["status"] == "timed_out";
        let mut entry = json!({"imageId":image_id,"width":image.width(),"height":image.height(),
            "pixelWidth":image.width(),"pixelHeight":image.height(),
            "snapshotId":id,"capturedAt":captured_at,"stability":stability,
            "originalWidth":original_pixels.0,"originalHeight":original_pixels.1,
            "cursor":cursor.map(|(x,y)| json!({"x":x,"y":y,"marker":"sword-tip","source":"system-pointer"})),
            "desktopBounds":{"x":surface.x,"y":surface.y,"width":surface.width,"height":surface.height}});
        if is_animating {
            entry["animating"] = json!(true);
        }
        entry["monitorId"] = json!((window_id.is_none() && !is_wgc).then_some(surface.id));
        if is_wgc {
            entry["captureSource"] = json!("wgc");
            entry["windowId"] = json!(surface.id);
        }
        if let Some(r) = region {
            let clamped_tag = if opts.zoom_clamped { " (expanded to min readable size)" } else { "" };
            let notice = match zoom_parent_hint.as_ref() {
                Some((pid, pw, ph, psw, psh)) => {
                    let sx = *pw as f64 / (*psw).max(1) as f64;
                    let sy = *ph as f64 / (*psh).max(1) as f64;
                    let px = ((r.x as f64 * sx).round().max(0.0) as u32).min(*pw);
                    let py = ((r.y as f64 * sy).round().max(0.0) as u32).min(*ph);
                    let prw = ((r.width as f64 * sx).round().max(1.0) as u32).min(pw.saturating_sub(px).max(1));
                    let prh = ((r.height as f64 * sy).round().max(1.0) as u32).min(ph.saturating_sub(py).max(1));
                    // Keep zoom crop region strictly in parent image-pixels to avoid physical-DPI confusion.
                    entry["region"] = json!({"x":px,"y":py,"width":prw,"height":prh});
                    entry["parentSnapshotId"] = json!(pid);
                    entry["parentImageRect"] = json!([px, py, prw, prh]);
                    format!(
                        "ZOOM CROP {}x{}{clamped_tag} (parentImageRect=[{},{},{},{}] in {}x{} parent snapshotId=\"{}\") — pass snapshotId=\"{}\" for zoom coords, or omit snapshotId for {}x{} full-view coords",
                        image.width(), image.height(),
                        px, py, prw, prh, pw, ph, pid,
                        id, pw, ph
                    )
                }
                None => format!(
                    "ZOOM CROP {}x{}{clamped_tag} — coords within 0..{}, 0..{}",
                    image.width(), image.height(), image.width(), image.height()
                ),
            };
            entry["zoomNotice"] = json!(notice);
        }
        let stream = (region.is_none() && opts.filter.is_none()).then(|| image_id.clone());
        // J10.1: Verify cached reference file still exists on disk before returning `unchanged: true`!
        let prior = previous
            .iter()
            .find(|p| Some(&p.stream) == stream.as_ref() && p.path.exists());
        // Pass `ignored` strictly for unchanged-frame basis hashing instead of bloating every `images[]` receipt.
        let frame = deliver_shot_jpeg_fast_with_ignored(
            &mut entry,
            prior,
            stream,
            plain,
            &image,
            folder.join(format!("{id}-{image_id}.jpg")),
            som_sig,
            (!ignored.is_empty()).then_some(ignored.as_slice()),
        )?;
        delivered.extend(frame);
        encode_ms += encode_started.elapsed().as_millis();
        images.push(entry);
        shots.push(shot);
        Ok(())
    };
    #[cfg(windows)]
    let wgc_used = if let Some((wid, surface, require_borderless, mut first_grab)) = wgc_ready {
        let win_stream = format!("window-{wid}");
        let pre_action_raw = prev_raw_cache
            .iter()
            .find(|c| c.stream == win_stream && c.region.is_none())
            .map(|c| &c.raw);
        let capture_started = Instant::now();
        let (wgc_img, stability, _) = sample_frame(
            || {
                if let Some(first) = first_grab.take() {
                    return Ok(CapturedFrame {
                        image: first.image,
                        fresh: first.fresh,
                        dirty_rects: None,
                    });
                }
                let next = wgc::capture_window_meta(wid, require_borderless)?;
                Ok(CapturedFrame {
                    image: next.image,
                    fresh: next.fresh,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            pre_action_raw,
            &opts,
        )?;
        capture_ms += capture_started.elapsed().as_millis();
        let frame_changed = !pre_action_raw.is_some_and(|b| Arc::ptr_eq(b, &wgc_img));
        save(surface, wgc_img, stability, None, false, before, true, frame_changed, None)?;
        true
    } else {
        false
    };
    #[cfg(not(windows))]
    let wgc_used = false;

    if wgc_used {
        // Already captured via WGC window capture above.
    } else if let Some(wid) = window_id {
        let w = window(wid)?;
        if w.is_minimized().map_err(err)? {
            return Err("窗口已最小化，请先通过桌面恢复窗口".into());
        }
        let surface = window_surface(&w)?;
        let capture_started = Instant::now();
        let (image, stability, overlay) = sample_frame(
            || {
                Ok(CapturedFrame {
                    image: Arc::new(w.capture_image().map_err(err)?),
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            None,
            &opts,
        )?;
        capture_ms += capture_started.elapsed().as_millis();
        if window_surface(&w)? != surface {
            return Err("截图期间窗口移动，请重新截图".into());
        }
        save(surface, image, stability, overlay, false, before, false, true, None)?;
    } else if bg {
        let surface = background::seat_surface()?;
        let capture_started = Instant::now();
        let (image, stability, overlay) = sample_frame(
            || {
                Ok(CapturedFrame {
                    image: Arc::new(background::seat_grab()?),
                    fresh: true,
                    dirty_rects: None,
                })
            },
            None,
            &[],
            None,
            &opts,
        )?;
        capture_ms += capture_started.elapsed().as_millis();
        save(surface, image, stability, overlay, false, before, false, true, None)?;
    } else {
        let monitors = Monitor::all().map_err(err)?;
        if monitors.is_empty() || monitors.len() > 16 {
            return Err("需要1至16个可截图显示器".into());
        }
        for m in monitors {
            let surface = monitor_surface(&m)?;
            if monitor_id.is_some_and(|id| id != surface.id) { continue; }
            let mon_stream = format!("monitor-{}", surface.id);
            let pre_action_raw = prev_raw_cache
                .iter()
                .find(|c| c.stream == mon_stream && c.region.is_none())
                .map(|c| &c.raw);
            let capture_started = Instant::now();
            let mut settled_fg = before;
            let mut last_verified_fg = prev_snap_fg;
            let mut last_verified_raw = pre_action_raw.cloned();
            let mut require_fresh_next = opts.require_fresh;
            let (image, stability, overlay) = sample_frame(
                || {
                    let fg_start = foreground()?;
                    if (!opts.settle && !opts.allow_fg_change && fg_start != before) || monitor_surface(&m)? != surface {
                        return Err("取样期间屏幕或焦点改变，请重新截图".into());
                    }
                    let mut frame = capture_monitor_meta(&m)?;
                    let mut fg_end = foreground()?;
                    if !opts.allow_fg_change && fg_end != fg_start {
                        return Err("取样期间屏幕或焦点改变，请重新截图".into());
                    }
                    if !frame.fresh
                        && !can_reuse_dxgi_cached_frame(
                            require_fresh_next,
                            last_verified_fg,
                            fg_start,
                            fg_end,
                            last_verified_raw.as_ref(),
                            &frame.image,
                        )
                    {
                        frame = capture_monitor_gdi_fresh(&m)?;
                        fg_end = foreground()?;
                        if !opts.allow_fg_change && fg_end != fg_start {
                            return Err("取样期间屏幕或焦点改变，请重新截图".into());
                        }
                    }
                    require_fresh_next = false;
                    last_verified_fg = fg_end;
                    last_verified_raw = Some(Arc::clone(&frame.image));
                    settled_fg = fg_end;
                    Ok(frame)
                },
                Some(&surface),
                &nova_bounds,
                pre_action_raw,
                &opts,
            )?;
            if opts.settle || opts.allow_fg_change {
                before = settled_fg;
            }
            capture_ms += capture_started.elapsed().as_millis();
            let frame_changed = !pre_action_raw.is_some_and(|b| Arc::ptr_eq(b, &image));
            save(surface, image, stability, overlay, true, before, false, frame_changed, Some(&m))?;
        }
        if shots.is_empty() { return Err("显示器不存在，请重新截图".into()); }
    }
    let mut fg_changed_during_capture = false;
    let fg_after = foreground()?;
    if fg_after != before {
        // Never discard already-completed UIA/OCR/SoM/JPEG capture work on a transient focus shift;
        // surface `foregroundChangedDuringCapture: true` and track the latest foreground handle.
        fg_changed_during_capture = true;
        before = fg_after;
    }
    for p in previous { if !delivered.iter().any(|d| d.stream == p.stream) { delivered.push(p); } }
    for r in prev_raw_cache { if !next_raw_cache.iter().any(|c| c.stream == r.stream) { next_raw_cache.push(r); } }

    let obs_hwnd = requested_window.or_else(|| before.map(|(h, _)| h));
    if let Some(cur_h) = obs_hwnd {
        if overlay_json.is_some() {
            LAST_OBSERVED_OVERLAY_HWND.store(cur_h, Ordering::Release);
        } else if LAST_OBSERVED_OVERLAY_HWND.load(Ordering::Acquire) == cur_h {
            LAST_OBSERVED_OVERLAY_HWND.store(0, Ordering::Release);
        }
    }
    let elements_diff = match (obs_hwnd, prev_elements_sig.as_ref()) {
        (Some(cur_h), Some((prev_h, prev_list))) if *prev_h == cur_h && !elements_summary.is_empty() => {
            compute_elements_diff(prev_list, &elements_summary)
        }
        _ => None,
    };
    let next_elements_sig = match obs_hwnd {
        Some(cur_h) if !elements_summary.is_empty() => Some((cur_h, elements_summary)),
        _ => prev_elements_sig,
    };
    #[cfg(windows)]
    let last_focused = uia_report.as_ref().and_then(|r| r.focused.clone());

    #[cfg(windows)]
    let active_window_json: Option<Value> = before.and_then(|(fg_hwnd, _)| {
        if privilege::is_self_hud_overlay(fg_hwnd) {
            return None;
        }
        let info = privilege::window_info_fast(fg_hwnd)?;
        if info.minimized {
            return None;
        }
        build_active_window_json_with_parent(
            fg_hwnd,
            &info.app,
            &info.title,
            (info.rect.0, info.rect.1, info.rect.2 as i32, info.rect.3 as i32),
            &shots,
            zoom_parent_shot.as_ref(),
        )
    });
    #[cfg(not(windows))]
    let active_window_json: Option<Value> = None;

    let control_count = controls_out.len();
    #[cfg(windows)]
    let next_disabled_buttons = if !opts.controls || is_explicit_zoom || opts.filter.is_some() {
        prev_disabled_buttons
    } else if let Some(cur_h) = obs_hwnd {
        let uia_truncated = uia_report.as_ref().is_none_or(|r| r.truncated);
        let prev_for_hwnd = prev_disabled_buttons
            .as_ref()
            .filter(|(ph, _)| *ph == cur_h)
            .map(|(_, v)| v.as_slice());
        Some((cur_h, merge_disabled_buttons(prev_for_hwnd, &controls_out, uia_truncated)))
    } else {
        prev_disabled_buttons
    };
    #[cfg(not(windows))]
    let next_disabled_buttons = prev_disabled_buttons;
    *state = Some(Snapshot {
        id: id.clone(),
        owner: owner.into(),
        taken: Instant::now(),
        window: window_id,
        max_edge,
        foreground: before,
        shots,
        invalidated: None,
        background: bg,
        delivered,
        controls: controls_out,
        overlay_outside,
        overlay_is_non_confirm_popover,
        overlay_rect,
        primary_scroll,
        raw_resize_cache: next_raw_cache,
        last_elements_sig: next_elements_sig,
        last_disabled_buttons: next_disabled_buttons,
        #[cfg(windows)]
        last_focused,
    });
    let mut out = json!({"snapshotId":id,"observationSequence":sequence,"historical":false,"windowId":window_id,"images":images,"coordinateSpace":"image-pixels","expiresInMs":180000,"background":bg,
            "foreground":before,"maxEdge":max_edge,
            "timingsMs":{"capture":capture_ms,"uia":uia_ms,"uiaWorker":uia_worker_ms,"resize":resize_ms,"encodeAndSave":encode_ms,
                "other":started.elapsed().as_millis().saturating_sub(capture_ms + uia_ms + resize_ms + encode_ms),
                "total":started.elapsed().as_millis()}});
    if let Some(active_win) = active_window_json {
        out["activeWindow"] = active_win;
    }
    if fg_changed_during_capture {
        out["foregroundChangedDuringCapture"] = json!(true);
    }
    #[cfg(windows)]
    if let Some(warn) = uia_warning {
        out["uiaWarning"] = json!(warn);
    }
    if !elements_lines.is_empty() {
        out["elements"] = json!(elements_lines.join("\n"));
        out["elementCount"] = json!(control_count);
    }
    if let Some(diff) = elements_diff {
        out["elementsDiff"] = json!(diff);
    }
    if let Some(ov) = overlay_json {
        out["overlay"] = ov;
    }
    if let Some(hint) = scroll_hint {
        out["scrollHint"] = json!(hint);
    }
    Ok(out)
}

// Feedback stays on the input image's monitor (or WGC cropped window), never on whichever popup gained focus.
pub(super) fn observe(owner: &str, previous_window: Option<u32>, monitor_id: Option<u32>, desktop: bool, max_edge: u32, state: &mut Option<Snapshot>, result: &mut Value) {
    observe_with_opts(
        owner,
        previous_window,
        monitor_id,
        desktop,
        max_edge,
        CaptureOpts {
            settle: false,
            allow_fg_change: true,
            allow_ocr: !background::active(),
            ..CaptureOpts::default()
        },
        state,
        result,
    );
}

pub(super) fn observe_with_opts(
    owner: &str,
    previous_window: Option<u32>,
    monitor_id: Option<u32>,
    desktop: bool,
    max_edge: u32,
    opts: CaptureOpts<'_>,
    state: &mut Option<Snapshot>,
    result: &mut Value,
) {
    if background::active() {
        match capture(owner, previous_window, None, None, max_edge, opts, state) {
            Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
            Err(e) => result["observationError"] = json!(e),
        }
        return;
    }
    let (cap_win, cap_mon) = if desktop {
        (None, None)
    } else if (opts.crop_to_window || monitor_id.is_none()) && previous_window.is_some() {
        (previous_window, None)
    } else {
        (None, monitor_id)
    };
    let observation = capture(owner, cap_win, cap_mon, None, max_edge, opts, state);
    match observation {
        Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
        Err(e) => result["observationError"] = json!(e),
    }
}

