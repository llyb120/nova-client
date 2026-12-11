//! Windows monitor capture through a persistent DXGI Desktop Duplication pool (GPU-composited frame, no GDI).
//! Reuses `ID3D11Device` + `IDXGIOutputDuplication` + staging texture across turns (~0.05-2ms warm capture)
//! with `Arc<RgbaImage>` zero-copy sharing, `IDXGIOutput5::DuplicateOutput1` HDR BGRA8 support,
//! hardware `GetFrameDirtyRects` metadata, single-pass BGRA→RGBA row conversion, and topology-aware invalidation.
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
};
use xcap::image::RgbaImage;

type RectKey = (i32, i32, u32, u32);
type DisplaySig = (i32, i32, i32, i32, i32);

const UNSUPPORTED_TTL: Duration = Duration::from_secs(15);
/// A duplication sat unused this long is released, so DWM pays nothing for idle screens.
const ACTIVE_IDLE_TTL: Duration = Duration::from_secs(60);
const REAPER_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Rich DXGI grab outcome carrying both zero-copy frame sharing and hardware change metadata.
pub(super) struct GrabOutcome {
    pub image: Arc<RgbaImage>,
    /// `true` iff DWM presented a brand-new desktop frame (`AcquireNextFrame` succeeded with `LastPresentTime != 0`);
    /// `false` when `DXGI_ERROR_WAIT_TIMEOUT` reused `last_frame` (`Arc::ptr_eq`).
    pub fresh: bool,
    /// Hardware-reported dirty rectangles in monitor-local pixels `(left, top, right, bottom)` when available.
    pub dirty_rects: Option<Vec<(i32, i32, i32, i32)>>,
}

struct OutputSession {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    display_sig: DisplaySig,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    last_frame: Option<Arc<RgbaImage>>,
    /// Last successful grab through this duplication (`ACTIVE_IDLE_TTL` bookkeeping).
    last_used: Instant,
}

struct SendSession(OutputSession);
// Safety: Every COM call on `OutputSession` happens strictly under `POOL` mutex lock (never concurrent).
unsafe impl Send for SendSession {}

enum PoolEntry {
    Active(SendSession),
    /// Negative cache for HDR / rotated / unsupported outputs so we do not recreate D3D11
    /// and stall 18ms on every single capture. Invalidated on TTL or display topology change.
    Unsupported { since: Instant, display_sig: DisplaySig },
}

static POOL: LazyLock<Mutex<HashMap<RectKey, PoolEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_pool() -> std::sync::MutexGuard<'static, HashMap<RectKey, PoolEntry>> {
    POOL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

static REAPER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Pure: an active duplication is spent once it sat unused for `ACTIVE_IDLE_TTL` or the display
/// topology changed under it.
fn active_session_expired(idle: Duration, display_unchanged: bool) -> bool {
    idle >= ACTIVE_IDLE_TTL || !display_unchanged
}

/// Pure: an entry is spent once its duplication sat unused for `ACTIVE_IDLE_TTL`, the display
/// topology changed under it, or its negative-cache TTL ran out.
fn entry_expired(entry: &PoolEntry, now: Instant, current_sig: DisplaySig) -> bool {
    match entry {
        PoolEntry::Active(s) => active_session_expired(
            now.saturating_duration_since(s.0.last_used),
            s.0.display_sig == current_sig,
        ),
        PoolEntry::Unsupported { since, display_sig } => {
            !unsupported_still_valid(*since, *display_sig, now, current_sig)
        }
    }
}

/// Removes every expired entry and hands the values back, so the caller can drop the COM/D3D11
/// objects **after** releasing `POOL` (tearing them down under the lock would stall captures).
fn take_expired_entries(
    pool: &mut HashMap<RectKey, PoolEntry>,
    now: Instant,
    current_sig: DisplaySig,
) -> Vec<PoolEntry> {
    let stale: Vec<RectKey> = pool
        .iter()
        .filter(|(_, entry)| entry_expired(entry, now, current_sig))
        .map(|(key, _)| *key)
        .collect();
    stale.into_iter().filter_map(|key| pool.remove(&key)).collect()
}

/// Starts the idle reaper. **Must be called while holding `POOL`**: the reaper only clears the flag
/// under the same lock, so claiming it here can never race with its retirement and leave live
/// sessions unreaped. A fully idle app therefore spends no timer wakeups at all.
fn ensure_reaper_running() {
    if REAPER_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // The child sleeps one interval before touching `POOL`, so spawning under the lock is safe.
    if std::thread::Builder::new()
        .name("nova-dxgi-reaper".into())
        .spawn(reap_idle_sessions)
        .is_err()
    {
        REAPER_RUNNING.store(false, Ordering::Release);
    }
}

fn reap_idle_sessions() {
    loop {
        std::thread::sleep(REAPER_CHECK_INTERVAL);
        let (expired, empty) = {
            let mut pool = lock_pool();
            let expired = take_expired_entries(&mut pool, Instant::now(), current_display_sig());
            // Retire under the same lock `ensure_reaper_running` claims: an insert from now on
            // claims the flag again, so nothing is ever left unwatched and no extra sleep is paid.
            let empty = pool.is_empty();
            if empty {
                REAPER_RUNNING.store(false, Ordering::Release);
            }
            (expired, empty)
        };
        drop(expired);
        if empty {
            return;
        }
    }
}

fn current_display_sig() -> DisplaySig {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CMONITORS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_CMONITORS),
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn unsupported_still_valid(
    since: Instant,
    cached_sig: DisplaySig,
    now: Instant,
    current_sig: DisplaySig,
) -> bool {
    cached_sig == current_sig && now.saturating_duration_since(since) < UNSUPPORTED_TTL
}

/// Fast single-pass BGRA→RGBA row converter with alpha pinned to 255.
/// Uses 32-bit word loads/stores (4× fewer loop iterations than byte-swapping) and converts
/// directly from mapped D3D11 staging memory into the output buffer without an extra full-frame copy.
pub(super) fn bgra_row_to_rgba(src: &[u8], dst: &mut [u8]) {
    let pixel_count = (src.len().min(dst.len())) / 4;
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    let mut i = 0usize;
    unsafe {
        while i + 4 <= pixel_count {
            for k in 0..4 {
                let off = (i + k) * 4;
                let px = std::ptr::read_unaligned(src_ptr.add(off) as *const u32);
                // Little-endian BGRA bytes [B, G, R, A] -> word 0xAARRGGBB -> RGBA word 0xFFBBGGRR.
                let swapped = (px & 0x0000_FF00)
                    | ((px & 0x00FF_0000) >> 16)
                    | ((px & 0x0000_00FF) << 16)
                    | 0xFF00_0000;
                std::ptr::write_unaligned(dst_ptr.add(off) as *mut u32, swapped);
            }
            i += 4;
        }
        while i < pixel_count {
            let off = i * 4;
            let px = std::ptr::read_unaligned(src_ptr.add(off) as *const u32);
            let swapped = (px & 0x0000_FF00)
                | ((px & 0x00FF_0000) >> 16)
                | ((px & 0x0000_00FF) << 16)
                | 0xFF00_0000;
            std::ptr::write_unaligned(dst_ptr.add(off) as *mut u32, swapped);
            i += 1;
        }
    }
}

/// Estimates how many 32×32 tiles are covered by hardware dirty rects outside `exclude`.
/// Lets post-action settle short-circuit CPU tile scans when hardware reports tiny or localized updates.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn dirty_rects_tile_estimate(
    dirty_rects: &[(i32, i32, i32, i32)],
    width: u32,
    height: u32,
    exclude: Option<crate::visual_guard::PixelRect>,
) -> usize {
    dirty_rects_tile_estimate_excluding(dirty_rects, width, height, exclude.as_slice())
}

pub(super) fn dirty_rects_tile_estimate_excluding(
    dirty_rects: &[(i32, i32, i32, i32)],
    width: u32,
    height: u32,
    excludes: &[crate::visual_guard::PixelRect],
) -> usize {
    if width == 0 || height == 0 || dirty_rects.is_empty() {
        return 0;
    }
    let cols = width.div_ceil(32) as usize;
    let rows = height.div_ceil(32) as usize;
    let mut touched = vec![false; cols * rows];
    let mut count = 0usize;
    for &(l, t, r, b) in dirty_rects {
        let x0 = l.clamp(0, width as i32) as u32;
        let y0 = t.clamp(0, height as i32) as u32;
        let x1 = r.clamp(0, width as i32) as u32;
        let y1 = b.clamp(0, height as i32) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        // Skip dirty rect entirely contained inside any excluded Nova self-UI / taskbar / clock rect.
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
                if !touched[idx] {
                    touched[idx] = true;
                    count += 1;
                }
            }
        }
    }
    count
}

enum FrameResult {
    Fresh(Arc<RgbaImage>, Option<Vec<(i32, i32, i32, i32)>>),
    NoUpdate,
    Unsupported,
}

/// Fast non-stalling DXGI grab returning frame + freshness + hardware dirty rect metadata.
pub(super) fn try_grab_with_meta(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<Option<GrabOutcome>, String> {
    try_grab_inner((x, y, width, height), 18).map_err(|e| e.to_string())
}

#[allow(dead_code)]
pub(super) fn try_grab(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<Option<Arc<RgbaImage>>, String> {
    Ok(try_grab_with_meta(x, y, width, height)?.map(|o| o.image))
}

/// Seeds the warm duplication session's baseline frame when a cold static desktop was captured via `xcap`.
/// Drains any concurrent DWM present first so a newer GPU frame always wins over the fallback `xcap` read.
pub(super) fn seed_cache(x: i32, y: i32, width: u32, height: u32, image: &Arc<RgbaImage>) {
    if image.dimensions() != (width, height) {
        return;
    }
    let mut pool = lock_pool();
    ensure_reaper_running();
    let key = (x, y, width, height);
    if let Some(PoolEntry::Active(entry)) = pool.get_mut(&key) {
        entry.0.last_used = Instant::now();
        match unsafe { acquire_latest(&mut entry.0, width, height, 0) } {
            Ok(FrameResult::Fresh(_, _)) => return,
            Ok(FrameResult::NoUpdate) => {
                if entry.0.last_frame.is_none() {
                    entry.0.last_frame = Some(Arc::clone(image));
                }
            }
            Ok(FrameResult::Unsupported) => {
                pool.insert(
                    key,
                    PoolEntry::Unsupported {
                        since: Instant::now(),
                        display_sig: current_display_sig(),
                    },
                );
            }
            Err(_) => {
                pool.remove(&key);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn grab(x: i32, y: i32, width: u32, height: u32) -> Result<Arc<RgbaImage>, String> {
    if let Some(out) = try_grab_inner((x, y, width, height), 250).map_err(|e| e.to_string())? {
        return Ok(out.image);
    }
    Err("没有匹配的DXGI输出或屏幕完全静止".into())
}

fn try_grab_inner(key: RectKey, cold_wait_ms: u32) -> windows::core::Result<Option<GrabOutcome>> {
    let mut pool = lock_pool();
    // Sessions are only ever established from here: make sure the idle reaper watches them.
    ensure_reaper_running();
    let sig = current_display_sig();
    let now = Instant::now();
    if let Some(entry) = pool.get_mut(&key) {
        match entry {
            PoolEntry::Unsupported { since, display_sig } => {
                if unsupported_still_valid(*since, *display_sig, now, sig) {
                    return Ok(None);
                }
                pool.remove(&key);
            }
            PoolEntry::Active(send_session) => {
                if send_session.0.display_sig != sig {
                    pool.remove(&key);
                } else {
                    match unsafe { acquire_latest(&mut send_session.0, key.2, key.3, 0) } {
                        Ok(FrameResult::Fresh(img, dirty_rects)) => {
                            send_session.0.last_used = now;
                            return Ok(Some(GrabOutcome {
                                image: img,
                                fresh: true,
                                dirty_rects,
                            }));
                        }
                        Ok(FrameResult::NoUpdate) => {
                            send_session.0.last_used = now;
                            return Ok(send_session.0.last_frame.clone().map(|image| GrabOutcome {
                                image,
                                fresh: false,
                                dirty_rects: Some(Vec::new()),
                            }));
                        }
                        Ok(FrameResult::Unsupported) => {
                            pool.insert(
                                key,
                                PoolEntry::Unsupported {
                                    since: now,
                                    display_sig: sig,
                                },
                            );
                            return Ok(None);
                        }
                        Err(_) => {
                            // `DXGI_ERROR_ACCESS_LOST` / mode switch / desktop lock: drop stale session and recreate once.
                            pool.remove(&key);
                        }
                    }
                }
            }
        }
    }

    let Some(mut session) = (unsafe { open_session(key.0, key.1, key.2, key.3, sig)? }) else {
        pool.insert(
            key,
            PoolEntry::Unsupported {
                since: now,
                display_sig: sig,
            },
        );
        return Ok(None);
    };
    match unsafe { acquire_latest(&mut session, key.2, key.3, cold_wait_ms) } {
        Ok(FrameResult::Fresh(img, dirty_rects)) => {
            pool.insert(key, PoolEntry::Active(SendSession(session)));
            Ok(Some(GrabOutcome {
                image: img,
                fresh: true,
                dirty_rects,
            }))
        }
        Ok(FrameResult::NoUpdate) => {
            pool.insert(key, PoolEntry::Active(SendSession(session)));
            Ok(None)
        }
        Ok(FrameResult::Unsupported) => {
            pool.insert(
                key,
                PoolEntry::Unsupported {
                    since: now,
                    display_sig: sig,
                },
            );
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}

unsafe fn open_session(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    display_sig: DisplaySig,
) -> windows::core::Result<Option<OutputSession>> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
    let mut a = 0;
    while let Ok(adapter) = factory.EnumAdapters1(a) {
        a += 1;
        let mut o = 0;
        while let Ok(output) = adapter.EnumOutputs(o) {
            o += 1;
            let r = output.GetDesc()?;
            let c = r.DesktopCoordinates;
            if (c.left, c.top) != (x, y)
                || (c.right as i64 - c.left as i64, c.bottom as i64 - c.top as i64)
                    != (width as i64, height as i64)
            {
                continue;
            }
            if !matches!(
                r.Rotation,
                DXGI_MODE_ROTATION_UNSPECIFIED | DXGI_MODE_ROTATION_IDENTITY
            ) {
                return Ok(None);
            }
            let base_adapter = adapter.cast::<IDXGIAdapter>()?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &base_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (device, context) = (device.unwrap(), context.unwrap());
            // Prefer `IDXGIOutput5::DuplicateOutput1` requesting BGRA8 so HDR displays convert
            // directly in DWM instead of falling back to slow GDI `xcap`.
            let duplication = if let Ok(output5) = output.cast::<IDXGIOutput5>() {
                match output5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                    Ok(dup) => dup,
                    Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?,
                }
            } else {
                output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?
            };
            return Ok(Some(OutputSession {
                device,
                context,
                duplication,
                display_sig,
                staging: None,
                last_frame: None,
                last_used: Instant::now(),
            }));
        }
    }
    Ok(None)
}

unsafe fn read_dirty_rects(
    duplication: &IDXGIOutputDuplication,
    meta_bytes: u32,
) -> Option<Vec<(i32, i32, i32, i32)>> {
    if meta_bytes == 0 || meta_bytes > 256 * 1024 {
        return None;
    }
    let rect_size = std::mem::size_of::<RECT>();
    let cap = (meta_bytes as usize).div_ceil(rect_size).max(1);
    let mut rects = vec![RECT::default(); cap];
    let mut required = 0u32;
    let buf_bytes = (rects.len() * rect_size) as u32;
    if duplication
        .GetFrameDirtyRects(buf_bytes, rects.as_mut_ptr(), &mut required)
        .is_err()
    {
        return None;
    }
    let count = (required as usize / rect_size).min(rects.len());
    Some(
        rects[..count]
            .iter()
            .map(|r| (r.left, r.top, r.right, r.bottom))
            .collect(),
    )
}

unsafe fn acquire_latest(
    session: &mut OutputSession,
    width: u32,
    height: u32,
    initial_timeout_ms: u32,
) -> windows::core::Result<FrameResult> {
    for attempt in 0..16 {
        let timeout = if attempt == 0 { initial_timeout_ms } else { 0 };
        let (mut info, mut resource) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        match session
            .duplication
            .AcquireNextFrame(timeout, &mut info, &mut resource)
        {
            Ok(()) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(FrameResult::NoUpdate),
            Err(err) => return Err(err),
        }

        // Pointer-only updates (`LastPresentTime == 0`) carry no desktop pixels; release and keep draining
        // so any real desktop present queued behind the cursor update is never skipped.
        if info.LastPresentTime == 0 {
            drop(resource);
            session.duplication.ReleaseFrame()?;
            continue;
        }

        let dirty_rects = read_dirty_rects(&session.duplication, info.TotalMetadataBufferSize);

        let copy_res = (|| -> windows::core::Result<Option<RgbaImage>> {
            let texture: ID3D11Texture2D = resource.unwrap().cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || (desc.Width, desc.Height) != (width, height) {
                return Ok(None);
            }
            let needs_staging = session
                .staging
                .as_ref()
                .is_none_or(|(sw, sh, _)| (*sw, *sh) != (width, height));
            if needs_staging {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut staging = None;
                session.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
                session.staging = Some((width, height, staging.unwrap()));
            }
            let staging = &session.staging.as_ref().unwrap().2;
            session.context.CopyResource(staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            session.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row = width as usize * 4;
            let mut pixels = vec![0u8; row * height as usize];
            for y in 0..height as usize {
                let src = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    row,
                );
                bgra_row_to_rgba(src, &mut pixels[y * row..(y + 1) * row]);
            }
            session.context.Unmap(staging, 0);
            Ok(RgbaImage::from_raw(width, height, pixels))
        })();

        let _ = session.duplication.ReleaseFrame();
        return match copy_res? {
            Some(img) => {
                let shared = Arc::new(img);
                session.last_frame = Some(Arc::clone(&shared));
                Ok(FrameResult::Fresh(shared, dirty_rects))
            }
            None => Ok(FrameResult::Unsupported),
        };
    }
    Ok(FrameResult::NoUpdate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_negative_cache_respects_ttl_and_display_topology() {
        let t0 = Instant::now();
        let sig_a = (1, 0, 0, 1920, 1080);
        let sig_b = (2, -1920, 0, 3840, 1080);
        assert!(unsupported_still_valid(t0, sig_a, t0 + Duration::from_secs(5), sig_a));
        assert!(!unsupported_still_valid(t0, sig_a, t0 + UNSUPPORTED_TTL, sig_a));
        assert!(!unsupported_still_valid(t0, sig_a, t0 + Duration::from_secs(1), sig_b));
    }

    #[test]
    fn idle_duplication_expires_at_ttl_or_display_change() {
        assert!(
            !active_session_expired(ACTIVE_IDLE_TTL - Duration::from_millis(1), true),
            "just used: keep the warm duplication"
        );
        assert!(active_session_expired(ACTIVE_IDLE_TTL, true), "60s untouched: release it");
        assert!(active_session_expired(Duration::ZERO, false), "topology changed: recreate");
    }

    #[test]
    fn bgra_row_conversion_swaps_rb_and_forces_opaque_alpha() {
        let src = [
            10u8, 20, 30, 0, // pixel 0
            1, 2, 3, 128, // pixel 1
            255, 128, 64, 5, // pixel 2
            0, 0, 0, 0, // pixel 3
            9, 8, 7, 6, // pixel 4 (tail)
        ];
        let mut dst = vec![0u8; src.len()];
        bgra_row_to_rgba(&src, &mut dst);
        assert_eq!(
            dst,
            vec![
                30, 20, 10, 255,
                3, 2, 1, 255,
                64, 128, 255, 255,
                0, 0, 0, 255,
                7, 8, 9, 255,
            ]
        );
    }

    #[test]
    fn dirty_rect_tile_estimate_respects_excluded_overlay_and_bounds() {
        let ex = crate::visual_guard::PixelRect { left: 1700, top: 1030, right: 1920, bottom: 1080 };
        // Clock-only update inside excluded rect -> 0 tiles.
        assert_eq!(dirty_rects_tile_estimate(&[(1750, 1040, 1850, 1075)], 1920, 1080, Some(ex)), 0);
        // Real UI update spanning 2x2 tiles -> 4 tiles.
        assert_eq!(dirty_rects_tile_estimate(&[(10, 10, 40, 40)], 1920, 1080, Some(ex)), 4);
        // Overlapping dirty rects are deduplicated.
        assert_eq!(dirty_rects_tile_estimate(&[(10, 10, 20, 20), (12, 12, 24, 24)], 1920, 1080, None), 1);
    }

    #[test]
    #[ignore = "needs a real desktop: cargo test dxgi_matches_xcap -- --ignored"]
    fn dxgi_matches_xcap() {
        for m in xcap::Monitor::all().unwrap() {
            let (x, y, w, h) = (m.x().unwrap(), m.y().unwrap(), m.width().unwrap(), m.height().unwrap());
            let image = super::grab(x, y, w, h).unwrap();
            assert_eq!(image.dimensions(), m.capture_image().unwrap().dimensions());
            assert!(image.pixels().any(|p| p.0[..3] != [0, 0, 0]), "black frame");
        }
    }
}
