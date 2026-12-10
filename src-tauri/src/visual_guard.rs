//! Shared screenshot delivery and bounded 32×32 tile visual diffing. No OCR or object recognition.
use xcap::image::RgbaImage;

/// Half-open rectangle in original image pixels, never display/cropped-image coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub(crate) struct PixelRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}
impl PixelRect {
    #[allow(dead_code)]
    pub(crate) fn contains(self, x: f64, y: f64) -> bool {
        x >= self.left as f64 && x < self.right as f64
            && y >= self.top as f64 && y < self.bottom as f64
    }
}

/// 截图统一存无损 WebP，保留 RGBA 像素，避免压缩噪声影响落点校验。
pub(crate) fn encode_webp(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    xcap::image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(image.as_raw(), image.width(), image.height(), xcap::image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Delivered comparison pixels before cursor annotation; ignored self-UI regions may be masked.
#[derive(Clone)]
pub(crate) struct Delivered {
    pub stream: String,
    pub basis: serde_json::Value,
    pub path: std::path::PathBuf,
    pub seen: std::sync::Arc<RgbaImage>,
}

const TILE: u32 = 32;

/// Which 32×32 blocks visibly changed (any RGB channel > 16).
pub(crate) fn changed_tiles(a: &RgbaImage, b: &RgbaImage, exclude: Option<PixelRect>) -> Option<Vec<bool>> {
    changed_tiles_excluding(a, b, exclude.as_slice())
}

/// Same as `changed_tiles`, allowing multiple excluded self-UI / taskbar status / clock rectangles.
pub(crate) fn changed_tiles_excluding(
    a: &RgbaImage,
    b: &RgbaImage,
    excludes: &[PixelRect],
) -> Option<Vec<bool>> {
    let (w, h) = a.dimensions();
    if b.dimensions() != (w, h) || w == 0 || h == 0 { return None; }
    let cols = w.div_ceil(TILE) as usize;
    let rows = h.div_ceil(TILE) as usize;
    let mut tiles = vec![false; cols * rows];
    let (ra, rb) = (a.as_raw(), b.as_raw());
    // memcmp before per-pixel scans keeps unoptimized NovaDev builds fast.
    if ra == rb { return Some(tiles); }
    let w_usize = w as usize;
    let tile_usize = TILE as usize;
    let mut tile_has_exclude = vec![false; cols * rows];
    if !excludes.is_empty() {
        for r in excludes {
            if r.left >= r.right || r.top >= r.bottom {
                continue;
            }
            let c0 = (r.left.min(w) as usize) / tile_usize;
            let c1 = (r.right.min(w) as usize).div_ceil(tile_usize).min(cols);
            let r0 = (r.top.min(h) as usize) / tile_usize;
            let r1 = (r.bottom.min(h) as usize).div_ceil(tile_usize).min(rows);
            for tr in r0..r1 {
                for tc in c0..c1 {
                    tile_has_exclude[tr * cols + tc] = true;
                }
            }
        }
    }
    for y in 0..h as usize {
        let row_tile_base = (y / tile_usize) * cols;
        let row_px_base = y * w_usize;
        for col in 0..cols {
            let t = row_tile_base + col;
            if tiles[t] {
                continue;
            }
            let x0 = col * tile_usize;
            let x1 = (x0 + tile_usize).min(w_usize);
            let b0 = (row_px_base + x0) * 4;
            let b1 = (row_px_base + x1) * 4;
            if ra[b0..b1] == rb[b0..b1] {
                continue;
            }
            let check_ex = tile_has_exclude[t];
            let mut x = x0;
            let mut off = b0;
            while x < x1 {
                let diff = ra[off].abs_diff(rb[off]) > 16
                    || ra[off + 1].abs_diff(rb[off + 1]) > 16
                    || ra[off + 2].abs_diff(rb[off + 2]) > 16;
                if diff && (!check_ex || !excludes.iter().any(|r| x as u32 >= r.left && (x as u32) < r.right && y as u32 >= r.top && (y as u32) < r.bottom)) {
                    tiles[t] = true;
                    break;
                }
                x += 1;
                off += 4;
            }
        }
    }
    Some(tiles)
}

/// 快速 JPEG q85 编码（使用非泛型 `DynamicImage::into_rgb8` + `JpegEncoder::encode(..., Rgb8)` 直达
/// `image` crate 预编译优化实现，避免 dev 模式下泛型 `encode_image` 220–300ms 退化）。
pub(crate) fn encode_jpeg(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let rgb = xcap::image::DynamicImage::ImageRgba8(image.clone()).into_rgb8();
    let mut bytes = Vec::with_capacity((rgb.width() as usize * rgb.height() as usize) / 8);
    let mut encoder = xcap::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85);
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            xcap::image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Shared desktop/browser delivery: every frame is a complete image. A visibly unchanged frame
/// (same stream and geometry) reuses the previously delivered file and is marked `unchanged`.
#[cfg(test)]
pub(crate) fn deliver_frame(entry: &mut serde_json::Value, prior: Option<&Delivered>, stream: Option<String>,
    plain: RgbaImage, annotated: Option<&RgbaImage>, path: std::path::PathBuf)
    -> Result<Option<Delivered>, String> {
    deliver_frame_inner(entry, prior, stream, plain, annotated, path, false, None)
}

/// Fast JPEG delivery for model-annotated screenshots (preserves plain RGBA pixels for unchanged-frame diffing).
#[allow(dead_code)]
pub(crate) fn deliver_frame_jpeg(entry: &mut serde_json::Value, prior: Option<&Delivered>, stream: Option<String>,
    plain: RgbaImage, annotated: Option<&RgbaImage>, path: std::path::PathBuf)
    -> Result<Option<Delivered>, String> {
    deliver_frame_inner(entry, prior, stream, plain, annotated, path, true, None)
}

/// Same as `deliver_frame_jpeg`, adding a SoM layout signature to the frame basis so UIA/overlay
/// badge updates on static pixels invalidate the `unchanged` cache instead of serving stale IDs.
pub(crate) fn deliver_frame_jpeg_with_sig(entry: &mut serde_json::Value, prior: Option<&Delivered>, stream: Option<String>,
    plain: RgbaImage, annotated: Option<&RgbaImage>, path: std::path::PathBuf, som_sig: Option<u64>)
    -> Result<Option<Delivered>, String> {
    deliver_frame_inner(entry, prior, stream, plain, annotated, path, true, som_sig)
}

fn deliver_frame_inner(entry: &mut serde_json::Value, prior: Option<&Delivered>, stream: Option<String>,
    plain: RgbaImage, annotated: Option<&RgbaImage>, path: std::path::PathBuf, jpeg: bool, som_sig: Option<u64>)
    -> Result<Option<Delivered>, String> {
    use serde_json::json;
    // Equal resized dimensions alone do not prove the same monitor geometry or source scale.
    // Changed exclusion geometry or SoM badge layout must reveal newly exposed areas/IDs cleanly.
    let basis = json!([entry["desktopBounds"], entry["originalWidth"], entry["originalHeight"], entry["ignoredRegions"], som_sig]);
    if let Some(stream) = &stream { entry["frameStream"] = json!(stream); }
    let same = prior.filter(|p| Some(&p.stream) == stream.as_ref() && p.basis == basis
        && changed_tiles(&p.seen, &plain, None).is_some_and(|c| !c.contains(&true)));
    if let Some(p) = same {
        entry["unchanged"] = json!(true);
        entry["path"] = json!(p.path);
        return Ok(Some(p.clone()));
    }
    let target = annotated.unwrap_or(&plain);
    let (path, bytes) = if jpeg {
        (path.with_extension("jpg"), encode_jpeg(target)?)
    } else {
        (path.with_extension("webp"), encode_webp(target)?)
    };
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    entry["path"] = json!(path);
    Ok(stream.map(|stream| Delivered { stream, basis, path, seen: std::sync::Arc::new(plain) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xcap::image::Rgba;
    #[test]
    fn delivery_reuses_unchanged_frames_and_resets_on_any_other_change() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let page = RgbaImage::from_pixel(320, 320, Rgba([255, 255, 255, 255]));
        let deliver = |id: &str, prior: Option<&Delivered>, stream: &str, bounds: i64, image: &RgbaImage, annotated: Option<&RgbaImage>| {
            let mut e = json!({"imageId":"window-1","snapshotId":id,"desktopBounds":{"x":bounds}});
            let frame = deliver_frame(&mut e, prior, Some(stream.into()), image.clone(), annotated, dir.path().join(format!("{id}.webp"))).unwrap();
            (e, frame.unwrap())
        };
        let (first, prior) = deliver("key", None, "window", 0, &page, None);
        let path = std::path::Path::new(first["path"].as_str().unwrap());
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(xcap::image::guess_format(&bytes).unwrap(), xcap::image::ImageFormat::WebP);
        assert_eq!(xcap::image::load_from_memory(&bytes).unwrap().to_rgba8(), page);
        assert_eq!(first["frameStream"], "window");
        let mut annotated = page.clone();
        annotated.put_pixel(150, 150, Rgba([0, 100, 255, 255]));
        let (same, _) = deliver("same", Some(&prior), "window", 0, &page, Some(&annotated));
        assert!(same["unchanged"] == true && same["path"] == first["path"], "cursor annotation alone is not a change");
        let mut changed = page.clone();
        changed.put_pixel(150, 150, Rgba([0, 0, 0, 255]));
        let (next, seen) = deliver("next", Some(&prior), "window", 0, &changed, Some(&annotated));
        assert!(next["unchanged"].is_null() && next["path"] != first["path"]);
        assert_eq!(xcap::image::open(next["path"].as_str().unwrap()).unwrap().to_rgba8(), annotated);
        assert_eq!(seen.seen.as_ref(), &changed, "guard pixels never contain the cursor marker");
        // Another stream or changed geometry never reuses the prior frame.
        for (stream, bounds) in [("other", 0), ("window", 10)] {
            let (e, _) = deliver("reset", Some(&prior), stream, bounds, &page, None);
            assert!(e["unchanged"].is_null() && e["path"] != first["path"]);
        }
    }

    #[test]
    fn changed_tiles_cover_clipped_edges() {
        for size in [(1,1),(2,2),(641,479)] {
            let blank = RgbaImage::new(size.0,size.1);
            let mut edge = blank.clone();
            edge.put_pixel(size.0-1,size.1-1,Rgba([255,255,255,255]));
            assert_eq!(changed_tiles(&blank,&edge,None).unwrap().last(), Some(&true), "clipped edge cells are still detected");
        }
    }

    #[test]
    fn webp_roundtrip_preserves_pixels_and_detects_visual_changes() {
        // 密集细字、彩色控件及透明度均须逐像素保真。
        let source = RgbaImage::from_fn(240, 140, |x, y| {
            if (y / 12) % 2 == 0 && (x % 5 == 0 || (x + y) % 7 == 0) { Rgba([20, 20, 20, 255]) }
            else if (100..180).contains(&x) && (90..120).contains(&y) { Rgba([30, 110, 230, 128]) }
            else { Rgba([250, 250, 250, ((x + y) % 256) as u8]) }
        });
        let decoded = xcap::image::load_from_memory(&encode_webp(&source).unwrap()).unwrap().to_rgba8();
        assert_eq!(decoded, source);
        assert_eq!(changed_tiles(&decoded, &source, None).unwrap().iter().any(|&c| c), false);
        let mut moved = source.clone();
        for y in 0..140 { for x in 0..240 { moved.put_pixel(x, y, *source.get_pixel((x + 3) % 240, y)); } }
        assert!(changed_tiles(&decoded, &moved, None).unwrap().contains(&true), "real content shifts must still be detected");
    }

    #[test]
    fn excluded_self_ui_rect_ignores_masked_region_but_catches_outside_changes() {
        let original = RgbaImage::from_pixel(240, 140, Rgba([80, 80, 80, 255]));
        let mask = PixelRect { left: 180, top: 0, right: 240, bottom: 40 };
        let mut masked_only = original.clone();
        for y in 0..40 { for x in 180..240 { masked_only.put_pixel(x, y, Rgba([255, 0, 0, 255])); } }
        assert!(
            !changed_tiles(&original, &masked_only, Some(mask)).unwrap().contains(&true),
            "masked self-UI region must not trigger tile change"
        );
        let mut outside = masked_only.clone();
        outside.put_pixel(30, 60, Rgba([0, 255, 0, 255]));
        assert!(
            changed_tiles(&original, &outside, Some(mask)).unwrap().contains(&true),
            "changes outside excluded rect must be detected"
        );
        assert!(changed_tiles(&original, &RgbaImage::new(240, 141), None).is_none());
    }

    #[test]
    fn non_generic_jpeg_encode_roundtrips_and_invalidates_on_som_sig() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let img = RgbaImage::from_fn(128, 96, |x, y| {
            Rgba([(x * 2) as u8, (y * 2) as u8, ((x + y) % 255) as u8, 255])
        });
        let encoded = encode_jpeg(&img).unwrap();
        assert_eq!(xcap::image::guess_format(&encoded).unwrap(), xcap::image::ImageFormat::Jpeg);
        let decoded = xcap::image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (128, 96));

        let mut e1 = json!({"imageId":"m-0","snapshotId":"s1"});
        let d1 = deliver_frame_jpeg_with_sig(
            &mut e1, None, Some("m:0".into()), img.clone(), None, dir.path().join("s1"), Some(11),
        ).unwrap().unwrap();
        assert!(e1["path"].as_str().unwrap().ends_with(".jpg"));
        assert!(e1["unchanged"].is_null());

        let mut e2 = json!({"imageId":"m-0","snapshotId":"s2"});
        let _ = deliver_frame_jpeg_with_sig(
            &mut e2, Some(&d1), Some("m:0".into()), img.clone(), None, dir.path().join("s2"), Some(11),
        ).unwrap();
        assert_eq!(e2["unchanged"], true);

        let mut e3 = json!({"imageId":"m-0","snapshotId":"s3"});
        let _ = deliver_frame_jpeg_with_sig(
            &mut e3, Some(&d1), Some("m:0".into()), img, None, dir.path().join("s3"), Some(22),
        ).unwrap();
        assert!(e3["unchanged"].is_null(), "changed SoM signature must invalidate unchanged cache");
    }
}
