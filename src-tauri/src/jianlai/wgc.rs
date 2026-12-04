//! Windows Graphics Capture (WGC) window-level frame capture:
//! supports occlusion-resistant window capture and HDR-safe BGRA8 conversion via D3D11/WinRT.
//! Automatically falls back to DXGI/xcap on older Windows builds or unsupported window types.
use std::time::{Duration, Instant};
use windows::{
    core::Interface,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::DirectXPixelFormat,
    },
    Win32::{
        Foundation::{HMODULE, HWND},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0},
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

/// Captures a single window frame via Windows Graphics Capture (`GraphicsCaptureItem::CreateForWindow`).
/// Works even when partially occluded by other windows and handles HDR surfaces via BGRA8 pool format.
pub(super) fn capture_window(hwnd_u32: u32) -> Result<RgbaImage, String> {
    if hwnd_u32 == 0 {
        return Err("无效窗口句柄".into());
    }
    let supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
    if !supported {
        return Err("当前系统不支持 Windows Graphics Capture".into());
    }
    unsafe { capture_window_inner(hwnd_u32).map_err(|e| format!("WGC 窗口采集失败：{e}")) }
}

unsafe fn capture_window_inner(hwnd_u32: u32) -> windows::core::Result<RgbaImage> {
    let ro_init = RoInitialize(RO_INIT_MULTITHREADED).is_ok();
    struct RoGuard(bool);
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize(); }
            }
        }
    }
    let _ro = RoGuard(ro_init);

    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = interop.CreateForWindow(HWND(hwnd_u32 as usize as _))?;
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147024809i32)));
    }

    let (mut device, mut context) = (None, None);
    let levels = [D3D_FEATURE_LEVEL_11_0];
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )?;
    let (device, context) = (device.unwrap(), context.unwrap());
    let dxgi_device: IDXGIDevice = device.cast()?;
    let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
    let d3d_device: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice = inspectable.cast()?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &d3d_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;

    let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
    let frame = loop {
        if let Ok(frame) = pool.TryGetNextFrame() {
            break frame;
        }
        if Instant::now() >= deadline {
            let _ = session.Close();
            let _ = pool.Close();
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147023436i32)));
        }
        std::thread::sleep(Duration::from_millis(6));
    };

    let content_size = frame.ContentSize()?;
    let surface = frame.Surface()?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
    let texture: ID3D11Texture2D = access.GetInterface()?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    let width = (content_size.Width.max(1) as u32).min(desc.Width);
    let height = (content_size.Height.max(1) as u32).min(desc.Height);

    let mut staging_desc = desc;
    staging_desc.Usage = D3D11_USAGE_STAGING;
    staging_desc.BindFlags = 0;
    staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    staging_desc.MiscFlags = 0;
    let mut staging = None;
    device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
    let staging = staging.unwrap();

    context.CopyResource(&staging, &texture);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    let row = width as usize * 4;
    let mut pixels = vec![0u8; row * height as usize];
    for y in 0..height as usize {
        let src = std::slice::from_raw_parts(
            (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
            row,
        );
        pixels[y * row..(y + 1) * row].copy_from_slice(src);
    }
    context.Unmap(&staging, 0);

    let _ = frame.Close();
    let _ = session.Close();
    let _ = pool.Close();

    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-2147467259i32)))
}
