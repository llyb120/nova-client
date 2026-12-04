//! Windows Graphics Capture (WGC) window-level frame capture:
//! - Occlusion-resistant window capture + HDR-safe BGRA8 conversion via D3D11/WinRT
//! - DWM invisible resize/shadow border cropping (`DWMWA_EXTENDED_FRAME_BOUNDS - GetWindowRect`)
//! - Hardware -> WARP D3D11 fallback for headless VMs / software adapters
//! - Bounded LRU persistent capture session pool keyed by HWND (only kept persistent when
//!   `SetIsBorderRequired(false)` succeeds on Win11 / Win10 Build 20348+ so no yellow border lingers).
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use windows::{
    core::Interface,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HMODULE, HWND},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::IDXGIDevice,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
        },
    },
};
use xcap::image::RgbaImage;

const WGC_FRAME_TIMEOUT: Duration = Duration::from_millis(260);
const POOL_MAX_SESSIONS: usize = 4;
const POOL_IDLE_TTL: Duration = Duration::from_secs(20);

struct SharedDevice {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    d3d_device: IDirect3DDevice,
}

struct PooledWindowSession {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    last_used: Instant,
}

impl Drop for PooledWindowSession {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct WgcPool {
    device: Option<SharedDevice>,
    sessions: HashMap<u32, PooledWindowSession>,
}

// Safety: Every COM/WinRT access inside `WgcPool` happens strictly under `POOL` mutex lock.
unsafe impl Send for WgcPool {}

static POOL: LazyLock<Mutex<WgcPool>> = LazyLock::new(|| {
    Mutex::new(WgcPool {
        device: None,
        sessions: HashMap::new(),
    })
});

struct FrameGuard(Option<windows::Graphics::Capture::Direct3D11CaptureFrame>);
impl Drop for FrameGuard {
    fn drop(&mut self) {
        if let Some(frame) = self.0.take() {
            let _ = frame.Close();
        }
    }
}

/// Pure geometry helper: computes the cropped sub-rectangle `(x, y, w, h)` inside a WGC texture
/// (`tex_w x tex_h`, captured from full `GetWindowRect`) that matches the visible shadow-free
/// `DWMWA_EXTENDED_FRAME_BOUNDS` rectangle returned by `privilege::window_info`.
pub(super) fn compute_shadow_crop(
    win_rect: (i32, i32, i32, i32),
    ext_rect: (i32, i32, i32, i32),
    tex_w: u32,
    tex_h: u32,
) -> (u32, u32, u32, u32) {
    if tex_w == 0 || tex_h == 0 {
        return (0, 0, tex_w, tex_h);
    }
    let (wl, wt, wr, wb) = win_rect;
    let (el, et, er, eb) = ext_rect;
    let win_w = wr.saturating_sub(wl);
    let win_h = wb.saturating_sub(wt);
    let ext_w = er.saturating_sub(el);
    let ext_h = eb.saturating_sub(et);
    if win_w <= 0 || win_h <= 0 || ext_w <= 0 || ext_h <= 0 {
        return (0, 0, tex_w, tex_h);
    }
    // Scale insets proportionally in case DWM capture texture dimensions differ slightly from GetWindowRect.
    let sx = tex_w as f64 / win_w as f64;
    let sy = tex_h as f64 / win_h as f64;
    let left_inset = ((el - wl).max(0) as f64 * sx).round() as u32;
    let top_inset = ((et - wt).max(0) as f64 * sy).round() as u32;
    let crop_w = (ext_w as f64 * sx).round().max(1.0) as u32;
    let crop_h = (ext_h as f64 * sy).round().max(1.0) as u32;
    if left_inset >= tex_w || top_inset >= tex_h {
        return (0, 0, tex_w, tex_h);
    }
    let final_w = crop_w.min(tex_w - left_inset);
    let final_h = crop_h.min(tex_h - top_inset);
    if final_w < 4 || final_h < 4 {
        return (0, 0, tex_w, tex_h);
    }
    (left_inset, top_inset, final_w, final_h)
}

fn read_shadow_crop_for_hwnd(hwnd_u32: u32, tex_w: u32, tex_h: u32) -> (u32, u32, u32, u32) {
    use windows_sys::Win32::{
        Foundation::{HWND as SysHwnd, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::GetWindowRect,
    };
    let h = hwnd_u32 as usize as SysHwnd;
    unsafe {
        let mut wr = RECT::default();
        let mut er = RECT::default();
        if GetWindowRect(h, &mut wr) == 0 {
            return (0, 0, tex_w, tex_h);
        }
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut er as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        ) != 0
        {
            return (0, 0, tex_w, tex_h);
        }
        compute_shadow_crop(
            (wr.left, wr.top, wr.right, wr.bottom),
            (er.left, er.top, er.right, er.bottom),
            tex_w,
            tex_h,
        )
    }
}

/// Captures a single window frame via Windows Graphics Capture (`GraphicsCaptureItem::CreateForWindow`).
/// Works even when partially occluded by other windows, crops DWM transparent shadow borders,
/// falls back to D3D11 WARP when hardware D3D11 is unavailable, and pools sessions on Win11+.
pub(super) fn capture_window(hwnd_u32: u32) -> Result<RgbaImage, String> {
    if hwnd_u32 == 0 {
        return Err("无效窗口句柄".into());
    }
    unsafe { capture_window_inner(hwnd_u32) }
}

/// Explicitly evicts any pooled WGC session for `hwnd_u32` (e.g. if window closed/minimized).
pub(super) fn evict_window(hwnd_u32: u32) {
    let mut guard = POOL.lock().unwrap_or_else(|p| p.into_inner());
    guard.sessions.remove(&hwnd_u32);
}

unsafe fn create_d3d11_device() -> windows::core::Result<SharedDevice> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let try_driver = |driver| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        Ok((device.unwrap(), context.unwrap()))
    };
    let (device, context) = match try_driver(D3D_DRIVER_TYPE_HARDWARE) {
        Ok(pair) => pair,
        Err(_) => try_driver(D3D_DRIVER_TYPE_WARP)?,
    };
    let dxgi_device: IDXGIDevice = device.cast()?;
    let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
    let d3d_device: IDirect3DDevice = inspectable.cast()?;
    Ok(SharedDevice {
        device,
        context,
        d3d_device,
    })
}

unsafe fn capture_window_inner(hwnd_u32: u32) -> Result<RgbaImage, String> {
    let ro_init = RoInitialize(RO_INIT_MULTITHREADED).is_ok();
    struct RoGuard(bool);
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    RoUninitialize();
                }
            }
        }
    }
    let _ro = RoGuard(ro_init);

    // Must be checked AFTER `RoInitialize` so Tokio `spawn_blocking` threads do not hit `CO_E_NOTINITIALIZED`.
    if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        return Err("当前系统不支持 Windows Graphics Capture".into());
    }

    let mut guard = POOL.lock().unwrap_or_else(|p| p.into_inner());
    // Evict stale or closed pooled sessions before capturing.
    let now = Instant::now();
    guard.sessions.retain(|&h, s| {
        let sys_h = h as usize as windows_sys::Win32::Foundation::HWND;
        now.saturating_duration_since(s.last_used) < POOL_IDLE_TTL
            && windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(sys_h) != 0
            && windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(sys_h) == 0
    });

    if guard.device.is_none() {
        guard.device = Some(
            create_d3d11_device().map_err(|e| format!("WGC 初始化 D3D11 设备失败：{e}"))?,
        );
    }

    match capture_window_pooled(&mut guard, hwnd_u32) {
        Ok(img) => Ok(img),
        Err(first_err) => {
            // Reset pooled session (and device on device-removed) once before reporting error.
            guard.sessions.remove(&hwnd_u32);
            if guard
                .device
                .as_ref()
                .is_some_and(|d| d.device.GetDeviceRemovedReason().is_err())
            {
                guard.sessions.clear();
                guard.device = None;
            }
            Err(format!("WGC 窗口采集失败：{first_err}"))
        }
    }
}

unsafe fn capture_window_pooled(
    pool_state: &mut WgcPool,
    hwnd_u32: u32,
) -> windows::core::Result<RgbaImage> {
    let shared = pool_state.device.as_ref().unwrap();
    let mut ephemeral: Option<PooledWindowSession> = None;

    let session_ref: &mut PooledWindowSession = if let Some(existing) = pool_state.sessions.get_mut(&hwnd_u32) {
        let cur_size = existing.item.Size()?;
        if cur_size.Width <= 0 || cur_size.Height <= 0 {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147024809i32)));
        }
        if cur_size.Width != existing.size.Width || cur_size.Height != existing.size.Height {
            existing.pool.Recreate(
                &shared.d3d_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                cur_size,
            )?;
            existing.size = cur_size;
            existing.staging = None;
        }
        existing.last_used = Instant::now();
        existing
    } else {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = interop.CreateForWindow(HWND(hwnd_u32 as usize as _))?;
        let size = item.Size()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147024809i32)));
        }
        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &shared.d3d_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = frame_pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        // Only keep persistent in pool when border suppression succeeds (Win11 / Win10 Build 20348+);
        // otherwise run ephemeral so no persistent yellow capture border stays on screen.
        let borderless_ok = session.SetIsBorderRequired(false).is_ok();
        session.StartCapture()?;

        let created = PooledWindowSession {
            item,
            pool: frame_pool,
            session,
            size,
            staging: None,
            last_used: Instant::now(),
        };
        if borderless_ok {
            if pool_state.sessions.len() >= POOL_MAX_SESSIONS {
                if let Some((&oldest_k, _)) = pool_state
                    .sessions
                    .iter()
                    .min_by_key(|(_, v)| v.last_used)
                {
                    pool_state.sessions.remove(&oldest_k);
                }
            }
            pool_state.sessions.insert(hwnd_u32, created);
            pool_state.sessions.get_mut(&hwnd_u32).unwrap()
        } else {
            ephemeral = Some(created);
            ephemeral.as_mut().unwrap()
        }
    };

    // Drain any queued frames and take the freshest one; if none queued yet, wait up to WGC_FRAME_TIMEOUT.
    let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
    let mut latest_frame: Option<FrameGuard> = None;
    while let Ok(frame) = session_ref.pool.TryGetNextFrame() {
        latest_frame = Some(FrameGuard(Some(frame)));
    }
    let frame = match latest_frame {
        Some(f) => f,
        None => FrameGuard(Some(loop {
            if let Ok(frame) = session_ref.pool.TryGetNextFrame() {
                break frame;
            }
            if Instant::now() >= deadline {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147023436i32)));
            }
            std::thread::sleep(Duration::from_millis(6));
        })),
    };

    let frame_ref = frame.0.as_ref().unwrap();
    let content_size = frame_ref.ContentSize()?;
    let surface = frame_ref.Surface()?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
    let texture: ID3D11Texture2D = access.GetInterface()?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    let tex_w = (content_size.Width.max(1) as u32).min(desc.Width);
    let tex_h = (content_size.Height.max(1) as u32).min(desc.Height);

    let needs_staging = session_ref
        .staging
        .as_ref()
        .is_none_or(|(sw, sh, _)| (*sw, *sh) != (desc.Width, desc.Height));
    if needs_staging {
        let mut staging_desc = desc;
        staging_desc.Usage = D3D11_USAGE_STAGING;
        staging_desc.BindFlags = 0;
        staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        staging_desc.MiscFlags = 0;
        let mut staging = None;
        shared
            .device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
        session_ref.staging = Some((desc.Width, desc.Height, staging.unwrap()));
    }
    let staging = &session_ref.staging.as_ref().unwrap().2;

    shared.context.CopyResource(staging, &texture);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    shared
        .context
        .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

    let (crop_x, crop_y, crop_w, crop_h) = read_shadow_crop_for_hwnd(hwnd_u32, tex_w, tex_h);
    let row_bytes = crop_w as usize * 4;
    let mut pixels = vec![0u8; row_bytes * crop_h as usize];
    for y in 0..crop_h as usize {
        let src_offset = (crop_y as usize + y) * mapped.RowPitch as usize + crop_x as usize * 4;
        let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(src_offset), row_bytes);
        super::dxgi::bgra_row_to_rgba(src, &mut pixels[y * row_bytes..(y + 1) * row_bytes]);
    }
    shared.context.Unmap(staging, 0);

    // Explicitly close frame (and ephemeral session if on Win10 < Build 20348).
    drop(frame);
    drop(ephemeral);

    RgbaImage::from_raw(crop_w, crop_h, pixels)
        .ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-2147467259i32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_crop_strips_dwm_invisible_resize_borders_accurately() {
        // Typical 100% DPI Win11 window: 7px left/right/bottom invisible border, 0px top.
        let win_rect = (100, 50, 1114, 757); // 1014 x 707
        let ext_rect = (107, 50, 1107, 750); // 1000 x 700
        assert_eq!(compute_shadow_crop(win_rect, ext_rect, 1014, 707), (7, 0, 1000, 700));

        // 150% DPI window: 11px invisible border, including negative monitor x coordinate.
        let neg_win = (-1931, 0, -909, 811); // 1022 x 811
        let neg_ext = (-1920, 0, -920, 800); // 1000 x 800
        assert_eq!(compute_shadow_crop(neg_win, neg_ext, 1022, 811), (11, 0, 1000, 800));

        // Borderless / maximized window where ext == win -> no crop.
        assert_eq!(compute_shadow_crop((0, 0, 1920, 1080), (0, 0, 1920, 1080), 1920, 1080), (0, 0, 1920, 1080));

        // Degenerate rects fall back safely to full texture dimensions.
        assert_eq!(compute_shadow_crop((0, 0, 0, 0), (0, 0, 0, 0), 800, 600), (0, 0, 800, 600));
    }
}
