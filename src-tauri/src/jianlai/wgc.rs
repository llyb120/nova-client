//! Windows Graphics Capture (WGC) window-level frame capture (R3 upgraded):
//! - Dedicated persistent MTA worker (`nova-wgc`) so WinRT `IDirect3DDevice` / `GraphicsCaptureSession`
//!   objects never suffer apartment teardown across Tokio `spawn_blocking` threads (`J9.2`).
//! - Event-driven `FrameArrived` + `Closed` handlers (`TypedEventHandler` + `Condvar`) keeping 1 of 2
//!   pool buffers permanently free for DWM so pooled active windows NEVER serve multi-second stale frames
//!   and static windows return `Arc<RgbaImage>` in **0ms** instead of timing out at 260ms (`J1`).
//! - DWM invisible resize/shadow border cropping (`DWMWA_EXTENDED_FRAME_BOUNDS - GetWindowRect`).
//! - Hardware -> WARP D3D11 fallback + `SetIsBorderRequired(false)` borderless pooling.
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{IInspectable, Interface},
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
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
const POOL_MAX_SESSIONS: usize = 6;
const POOL_IDLE_TTL: Duration = Duration::from_secs(30);
/// How often the idle worker wakes to reap pooled sessions (only while anything is alive).
const POOL_SWEEP_INTERVAL: Duration = Duration::from_secs(5);
/// Fully idle worker drops the shared `ID3D11Device` after this long, returning to zero GPU objects.
const DEVICE_IDLE_TTL: Duration = Duration::from_secs(60);

/// Rich WGC grab outcome carrying zero-copy `Arc<RgbaImage>` and freshness metadata.
pub(super) struct WgcGrab {
    pub image: Arc<RgbaImage>,
    /// `true` when DWM delivered a new frame since the previous grab; `false` on 0ms static-window cache hit.
    pub fresh: bool,
}

struct SharedDevice {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    d3d_device: IDirect3DDevice,
}

struct SlotInner {
    /// Holds at most 1 unconsumed `Direct3D11CaptureFrame` (`Close()`ing any superseded frame immediately)
    /// so at least 1 of the 2 pool buffers stays free for DWM to deposit live updates at all times.
    latest_frame: Option<Direct3D11CaptureFrame>,
    frame_seq: u64,
    closed: bool,
}

struct FrameSlot {
    inner: Mutex<SlotInner>,
    cv: Condvar,
}

impl FrameSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SlotInner {
                latest_frame: None,
                frame_seq: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn drain_on_arrived(&self, pool: &Direct3D11CaptureFramePool) {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        if let Some(frame) = newest {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let prev = guard.latest_frame.replace(frame);
            guard.frame_seq = guard.frame_seq.wrapping_add(1);
            drop(guard);
            if let Some(old) = prev {
                let _ = old.Close();
            }
            self.cv.notify_all();
        }
    }

    fn mark_closed(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.closed = true;
        let stale = guard.latest_frame.take();
        drop(guard);
        if let Some(f) = stale {
            let _ = f.Close();
        }
        self.cv.notify_all();
    }
}

struct PooledWindowSession {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived_token: i64,
    closed_token: i64,
    slot: Arc<FrameSlot>,
    size: SizeInt32,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    /// `(processed_frame_seq, shadow_crop_rect, cached_rgba)` for 0ms static-window reuse.
    last_image: Option<(u64, (u32, u32, u32, u32), Arc<RgbaImage>)>,
    last_used: Instant,
}

impl Drop for PooledWindowSession {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        if let Ok(mut g) = self.slot.inner.lock() {
            if let Some(f) = g.latest_frame.take() {
                let _ = f.Close();
            }
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct WgcPool {
    device: Option<SharedDevice>,
    sessions: HashMap<u32, PooledWindowSession>,
    /// Last time a capture command touched the worker; drives `DEVICE_IDLE_TTL`.
    last_activity: Option<Instant>,
}

/// Pure policy: a pooled session survives only while it is open, recently used and its window
/// still exists unminimized (a closed/minimized window would only stall frames).
fn session_kept(closed: bool, idle: Duration, window_alive: bool, window_iconic: bool) -> bool {
    !closed && idle < POOL_IDLE_TTL && window_alive && !window_iconic
}

/// Pure policy: the shared D3D11 device is released only when every session is gone and nothing
/// touched the worker for `DEVICE_IDLE_TTL` (a new device costs ~20ms to recreate).
fn device_expired(sessions_empty: bool, idle: Option<Duration>) -> bool {
    sessions_empty && idle.is_some_and(|idle| idle >= DEVICE_IDLE_TTL)
}

/// Reaps idle/closed/vanished sessions and, once the pool has been empty for a minute, the device.
unsafe fn sweep_idle_sessions(pool: &mut WgcPool, now: Instant) {
    pool.sessions.retain(|&h, s| {
        let sys_h = h as usize as windows_sys::Win32::Foundation::HWND;
        let closed = s.slot.inner.lock().map(|g| g.closed).unwrap_or(true);
        session_kept(
            closed,
            now.saturating_duration_since(s.last_used),
            windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(sys_h) != 0,
            windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(sys_h) != 0,
        )
    });
    if device_expired(
        pool.sessions.is_empty(),
        pool.last_activity.map(|t| now.saturating_duration_since(t)),
    ) {
        pool.device = None;
    }
}

enum WgcCmd {
    Capture {
        hwnd: u32,
        require_borderless: bool,
        cancel: Option<Arc<AtomicBool>>,
        reply: mpsc::Sender<Result<WgcGrab, String>>,
    },
    Evict(u32),
}

static WGC_WORKER: Mutex<Option<mpsc::Sender<WgcCmd>>> = Mutex::new(None);
static WGC_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

fn ensure_wgc_worker() -> Result<mpsc::Sender<WgcCmd>, String> {
    if WGC_UNSUPPORTED.load(Ordering::Acquire) {
        return Err("当前系统不支持 Windows Graphics Capture".into());
    }
    let mut slot = WGC_WORKER.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(ref tx) = *slot {
        return Ok(tx.clone());
    }
    let (tx, rx) = mpsc::channel::<WgcCmd>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    std::thread::Builder::new()
        .name("nova-wgc".into())
        .spawn(move || unsafe {
            use windows_sys::Win32::UI::HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            };
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let ro_ok = RoInitialize(RO_INIT_MULTITHREADED).is_ok();
            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                WGC_UNSUPPORTED.store(true, Ordering::Release);
                let _ = ready_tx.send(Err("当前系统不支持 Windows Graphics Capture".into()));
                if ro_ok {
                    RoUninitialize();
                }
                return;
            }
            let _ = ready_tx.send(Ok(()));
            let mut pool = WgcPool {
                device: None,
                sessions: HashMap::new(),
                last_activity: None,
            };
            // Idle windows with live sessions/device wake every `POOL_SWEEP_INTERVAL` to reap;
            // a fully empty pool blocks in `recv()` with **zero** timer wakeups and 0% CPU.
            loop {
                let cmd = if pool.sessions.is_empty() && pool.device.is_none() {
                    match rx.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => break,
                    }
                } else {
                    match rx.recv_timeout(POOL_SWEEP_INTERVAL) {
                        Ok(cmd) => cmd,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            sweep_idle_sessions(&mut pool, Instant::now());
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                };
                match cmd {
                    WgcCmd::Capture {
                        hwnd,
                        require_borderless,
                        cancel,
                        reply,
                    } => {
                        let res = worker_capture(&mut pool, hwnd, require_borderless, cancel.as_deref());
                        let _ = reply.send(res);
                    }
                    WgcCmd::Evict(hwnd) => {
                        pool.sessions.remove(&hwnd);
                    }
                }
            }
            drop(pool);
            if ro_ok {
                RoUninitialize();
            }
        })
        .map_err(|e| format!("启动 WGC 线程失败：{e}"))?;

    match ready_rx.recv_timeout(Duration::from_millis(300)) {
        Ok(Ok(())) => {
            *slot = Some(tx.clone());
            Ok(tx)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            *slot = Some(tx.clone());
            Ok(tx)
        }
    }
}

struct FrameGuard(Option<Direct3D11CaptureFrame>);
impl Drop for FrameGuard {
    fn drop(&mut self) {
        if let Some(frame) = self.0.take() {
            let _ = frame.Close();
        }
    }
}

/// Pure geometry helper: computes the cropped sub-rectangle `(x, y, w, h)` inside a WGC texture
/// (`tex_w x tex_h`) that matches the visible shadow-free `DWMWA_EXTENDED_FRAME_BOUNDS` rectangle
/// returned by `privilege::window_info`.
///
/// On Win10/11 DWM, `GraphicsCaptureItem::CreateForWindow` already captures `DWMWA_EXTENDED_FRAME_BOUNDS`
/// (`tex_w == ext_w, tex_h == ext_h`), NOT `GetWindowRect` (`win_w > ext_w`). Per axis independently,
/// only strip DWM invisible borders when `win_len > ext_len` AND `tex_len` is strictly closer to `win_len`
/// than `ext_len`, preventing double-shadow-cropping (~13px shift at 200% DPI).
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
    let win_w = wr as i64 - wl as i64;
    let win_h = wb as i64 - wt as i64;
    let ext_w = er as i64 - el as i64;
    let ext_h = eb as i64 - et as i64;
    if win_w <= 0 || win_h <= 0 || ext_w <= 0 || ext_h <= 0 {
        return (0, 0, tex_w, tex_h);
    }
    let (left_inset, crop_w) = if win_w > ext_w
        && (tex_w as i64 - ext_w).abs() <= (tex_w as i64 - win_w).abs()
    {
        (0u32, tex_w)
    } else if win_w > ext_w {
        let sx = tex_w as f64 / win_w as f64;
        (
            ((el as i64 - wl as i64).max(0) as f64 * sx).round() as u32,
            (ext_w as f64 * sx).round().max(1.0) as u32,
        )
    } else {
        (0u32, tex_w)
    };
    let (top_inset, crop_h) = if win_h > ext_h
        && (tex_h as i64 - ext_h).abs() <= (tex_h as i64 - win_h).abs()
    {
        (0u32, tex_h)
    } else if win_h > ext_h {
        let sy = tex_h as f64 / win_h as f64;
        (
            ((et as i64 - wt as i64).max(0) as f64 * sy).round() as u32,
            (ext_h as f64 * sy).round().max(1.0) as u32,
        )
    } else {
        (0u32, tex_h)
    };
    if left_inset >= tex_w || top_inset >= tex_h {
        return (0, 0, tex_w, tex_h);
    }
    let final_w = crop_w.min(tex_w.saturating_sub(left_inset));
    let final_h = crop_h.min(tex_h.saturating_sub(top_inset));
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

/// Captures a window frame via persistent event-driven WGC (`WgcGrab { image, fresh }`).
pub(super) fn capture_window_meta(hwnd_u32: u32, require_borderless: bool) -> Result<WgcGrab, String> {
    if hwnd_u32 == 0 {
        return Err("无效窗口句柄".into());
    }
    let sender = ensure_wgc_worker()?;
    let cancel = super::ACTIVE_CANCELLED.with(|c| c.borrow().clone());
    let (reply_tx, reply_rx) = mpsc::channel();
    sender
        .send(WgcCmd::Capture {
            hwnd: hwnd_u32,
            require_borderless,
            cancel,
            reply: reply_tx,
        })
        .map_err(|_| {
            *WGC_WORKER.lock().unwrap_or_else(|p| p.into_inner()) = None;
            "WGC 采集线程已断开".to_string()
        })?;
    let deadline = Instant::now() + WGC_FRAME_TIMEOUT + Duration::from_millis(120);
    loop {
        if super::is_cancelled() {
            return Err(super::CANCELLED.into());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err("WGC 窗口采集等待超时".into());
        }
        match reply_rx.recv_timeout(rem.min(Duration::from_millis(25))) {
            Ok(res) => return res,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("WGC 采集线程意外退出".into()),
        }
    }
}

#[allow(dead_code)]
pub(super) fn capture_window(hwnd_u32: u32) -> Result<RgbaImage, String> {
    capture_window_meta(hwnd_u32, false).map(|g| (*g.image).clone())
}

/// Explicitly evicts any pooled WGC session for `hwnd_u32` (e.g. if window closed/minimized).
pub(super) fn evict_window(hwnd_u32: u32) {
    if let Some(ref tx) = *WGC_WORKER.lock().unwrap_or_else(|p| p.into_inner()) {
        let _ = tx.send(WgcCmd::Evict(hwnd_u32));
    }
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

unsafe fn worker_capture(
    pool_state: &mut WgcPool,
    hwnd_u32: u32,
    require_borderless: bool,
    cancel: Option<&AtomicBool>,
) -> Result<WgcGrab, String> {
    let now = Instant::now();
    pool_state.last_activity = Some(now);
    sweep_idle_sessions(pool_state, now);

    if pool_state.device.is_none() {
        pool_state.device = Some(
            create_d3d11_device().map_err(|e| format!("WGC 初始化 D3D11 设备失败：{e}"))?,
        );
    }

    match capture_window_pooled(pool_state, hwnd_u32, require_borderless, cancel) {
        Ok(grab) => Ok(grab),
        Err(first_err) => {
            pool_state.sessions.remove(&hwnd_u32);
            if pool_state
                .device
                .as_ref()
                .is_some_and(|d| d.device.GetDeviceRemovedReason().is_err())
            {
                pool_state.sessions.clear();
                pool_state.device = None;
            }
            Err(format!("WGC 窗口采集失败：{first_err}"))
        }
    }
}

unsafe fn create_session(
    shared: &SharedDevice,
    hwnd_u32: u32,
) -> windows::core::Result<(PooledWindowSession, bool)> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = interop.CreateForWindow(HWND(hwnd_u32 as usize as _))?;
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
            -2147024809i32,
        )));
    }
    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &shared.d3d_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )?;
    let slot = FrameSlot::new();
    let slot_arrived = Arc::clone(&slot);
    let arrived_token = frame_pool.FrameArrived(&TypedEventHandler::<
        Direct3D11CaptureFramePool,
        IInspectable,
    >::new(move |pool_opt, _| {
        if let Some(pool) = pool_opt.as_ref() {
            slot_arrived.drain_on_arrived(pool);
        }
        Ok(())
    }))?;
    let slot_closed = Arc::clone(&slot);
    let closed_token = item.Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
        move |_, _| {
            slot_closed.mark_closed();
            Ok(())
        },
    ))?;

    let session = frame_pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let borderless_ok = session.SetIsBorderRequired(false).is_ok();
    session.StartCapture()?;

    Ok((
        PooledWindowSession {
            item,
            pool: frame_pool,
            session,
            arrived_token,
            closed_token,
            slot,
            size,
            staging: None,
            last_image: None,
            last_used: Instant::now(),
        },
        borderless_ok,
    ))
}

unsafe fn capture_window_pooled(
    pool_state: &mut WgcPool,
    hwnd_u32: u32,
    require_borderless: bool,
    cancel: Option<&AtomicBool>,
) -> Result<WgcGrab, String> {
    let shared = pool_state.device.as_ref().unwrap();
    let mut ephemeral: Option<PooledWindowSession> = None;

    let session_ref: &mut PooledWindowSession =
        if let Some(existing) = pool_state.sessions.get_mut(&hwnd_u32) {
            let cur_size = existing.item.Size().map_err(|e| e.to_string())?;
            if cur_size.Width <= 0 || cur_size.Height <= 0 {
                return Err("窗口尺寸为 0（可能已最小化或关闭）".into());
            }
            if cur_size.Width != existing.size.Width || cur_size.Height != existing.size.Height {
                if let Ok(mut g) = existing.slot.inner.lock() {
                    if let Some(f) = g.latest_frame.take() {
                        let _ = f.Close();
                    }
                }
                existing
                    .pool
                    .Recreate(
                        &shared.d3d_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        cur_size,
                    )
                    .map_err(|e| e.to_string())?;
                existing.size = cur_size;
                existing.staging = None;
                existing.last_image = None;
            }
            existing.last_used = Instant::now();
            existing
        } else {
            let (created, borderless_ok) =
                create_session(shared, hwnd_u32).map_err(|e| e.to_string())?;
            if require_borderless && !borderless_ok {
                drop(created);
                return Err(
                    "当前系统版本不支持无黄框后台捕获（需 Windows 11 或 Windows 10 Build 20348+）"
                        .into(),
                );
            }
            if borderless_ok {
                if pool_state.sessions.len() >= POOL_MAX_SESSIONS {
                    if let Some((&oldest_k, _)) =
                        pool_state.sessions.iter().min_by_key(|(_, v)| v.last_used)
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

    // Opportunistically drain any frame queued right before `FrameArrived` runs.
    session_ref.slot.drain_on_arrived(&session_ref.pool);

    // Fast path for warm sessions:
    // - If `latest_frame` is ready, consume & convert it (`fresh: true`).
    // - Else if `last_image` already exists and `frame_seq` hasn't changed, the window is completely
    //   static -> return `Arc::clone` in 0ms (`fresh: false`) without stalling 260ms!
    let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
    let (frame_guard, seq_taken) = {
        let mut guard = session_ref
            .slot
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(super::CANCELLED.into());
            }
            if guard.closed {
                return Err("目标窗口已关闭".into());
            }
            if let Some(frame) = guard.latest_frame.take() {
                break (FrameGuard(Some(frame)), guard.frame_seq);
            }
            if let Some((cached_seq, cached_crop, ref cached_img)) = session_ref.last_image {
                if cached_seq == guard.frame_seq {
                    let cur_crop = read_shadow_crop_for_hwnd(
                        hwnd_u32,
                        session_ref.size.Width.max(1) as u32,
                        session_ref.size.Height.max(1) as u32,
                    );
                    if cur_crop == cached_crop {
                        return Ok(WgcGrab {
                            image: Arc::clone(cached_img),
                            fresh: false,
                        });
                    }
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("等待 WGC 首帧超时（窗口可能被最小化或挂起）".into());
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(20));
            let (next_guard, _) = session_ref
                .slot
                .cv
                .wait_timeout(guard, slice)
                .unwrap_or_else(|p| p.into_inner());
            guard = next_guard;
            // Also check pool directly on wake in case `FrameArrived` coalesced.
            while let Ok(f) = session_ref.pool.TryGetNextFrame() {
                if let Some(old) = guard.latest_frame.replace(f) {
                    let _ = old.Close();
                }
                guard.frame_seq = guard.frame_seq.wrapping_add(1);
            }
        }
    };

    let frame_ref = frame_guard.0.as_ref().unwrap();
    let content_size = frame_ref.ContentSize().map_err(|e| e.to_string())?;
    let surface = frame_ref.Surface().map_err(|e| e.to_string())?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| e.to_string())?;
    let texture: ID3D11Texture2D = access.GetInterface().map_err(|e| e.to_string())?;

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
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|e| e.to_string())?;
        session_ref.staging = Some((desc.Width, desc.Height, staging.unwrap()));
    }
    let staging = &session_ref.staging.as_ref().unwrap().2;

    shared.context.CopyResource(staging, &texture);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    shared
        .context
        .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        .map_err(|e| e.to_string())?;

    let shadow_crop = read_shadow_crop_for_hwnd(hwnd_u32, tex_w, tex_h);
    let (crop_x, crop_y, crop_w, crop_h) = shadow_crop;
    let row_bytes = crop_w as usize * 4;
    let mut pixels = vec![0u8; row_bytes * crop_h as usize];
    for y in 0..crop_h as usize {
        let src_offset = (crop_y as usize + y) * mapped.RowPitch as usize + crop_x as usize * 4;
        let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(src_offset), row_bytes);
        super::dxgi::bgra_row_to_rgba(src, &mut pixels[y * row_bytes..(y + 1) * row_bytes]);
    }
    shared.context.Unmap(staging, 0);

    drop(frame_guard);

    let rgba = RgbaImage::from_raw(crop_w, crop_h, pixels)
        .ok_or_else(|| "构造 WGC RgbaImage 失败".to_string())?;
    let arc_img = Arc::new(rgba);
    session_ref.last_image = Some((seq_taken, shadow_crop, Arc::clone(&arc_img)));
    drop(ephemeral);

    Ok(WgcGrab {
        image: arc_img,
        fresh: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_crop_strips_dwm_invisible_resize_borders_accurately() {
        let win_rect = (100, 50, 1114, 757);
        let ext_rect = (107, 50, 1107, 750);
        assert_eq!(
            compute_shadow_crop(win_rect, ext_rect, 1014, 707),
            (7, 0, 1000, 700)
        );

        let neg_win = (-1931, 0, -909, 811);
        let neg_ext = (-1920, 0, -920, 800);
        assert_eq!(
            compute_shadow_crop(neg_win, neg_ext, 1022, 811),
            (11, 0, 1000, 800)
        );

        assert_eq!(
            compute_shadow_crop((0, 0, 1920, 1080), (0, 0, 1920, 1080), 1920, 1080),
            (0, 0, 1920, 1080)
        );

        assert_eq!(
            compute_shadow_crop((0, 0, 0, 0), (0, 0, 0, 0), 800, 600),
            (0, 0, 800, 600)
        );

        // J2: Win10/11 DWM `CreateForWindow` already captures `DWMWA_EXTENDED_FRAME_BOUNDS` (`tex == ext`):
        // MUST keep `(0, 0, 2880, 1704)` instead of double-cropping 13px off edges!
        let hidpi_win = (-13, 0, 2893, 1717); // 2906x1717
        let hidpi_ext = (0, 0, 2880, 1704); // 2880x1704
        assert_eq!(
            compute_shadow_crop(hidpi_win, hidpi_ext, 2880, 1704),
            (0, 0, 2880, 1704)
        );
        assert_eq!(
            compute_shadow_crop((-13, -13, 2893, 1717), hidpi_ext, 2880, 1704),
            (0, 0, 2880, 1704)
        );
        // Conversely, when `tex == win` (`2906x1717`), DWM shadow borders ARE cropped to `2880x1704`.
        assert_eq!(
            compute_shadow_crop(hidpi_win, hidpi_ext, 2906, 1717),
            (13, 0, 2880, 1704)
        );
    }

    #[test]
    fn compute_shadow_crop_never_overflows_on_extreme_inverted_or_small_textures() {
        // Extreme i32::MIN / i32::MAX coordinates
        let _ = compute_shadow_crop((i32::MIN, i32::MIN, i32::MAX, i32::MAX), (0, 0, 1920, 1080), 2000, 1200);
        let _ = compute_shadow_crop((i32::MIN, -8, 100, i32::MAX), (i32::MAX - 10, 0, i32::MAX, 100), 1920, 1080);
        // Inverted rects (r < l, b < t)
        assert_eq!(compute_shadow_crop((1000, 800, 200, 100), (0, 0, 800, 600), 800, 600), (0, 0, 800, 600));
        assert_eq!(compute_shadow_crop((0, 0, 1000, 800), (500, 500, 100, 100), 800, 600), (0, 0, 800, 600));
        // Maximized -8,-8 DWM resize borders with tex_w < ext_w
        assert_eq!(compute_shadow_crop((-8, -8, 1928, 1048), (0, 0, 1920, 1040), 1600, 900), (0, 0, 1600, 900));
        // Multi-monitor negative coordinates
        assert_eq!(compute_shadow_crop((-2888, -8, 8, 1712), (-2880, 0, 0, 1704), 2896, 1720), (8, 8, 2880, 1704));
        // Degenerate zero texture
        assert_eq!(compute_shadow_crop((-8, -8, 1928, 1048), (0, 0, 1920, 1040), 0, 0), (0, 0, 0, 0));
    }

    #[test]
    fn idle_sweep_keeps_warm_sessions_and_releases_the_device_only_when_fully_idle() {
        // Warm, open, visible window: keep.
        assert!(session_kept(false, Duration::from_secs(1), true, false));
        // Idle beyond `POOL_IDLE_TTL` / closed / vanished / minimized: drop.
        assert!(!session_kept(false, POOL_IDLE_TTL, true, false));
        assert!(!session_kept(true, Duration::ZERO, true, false));
        assert!(!session_kept(false, Duration::ZERO, false, false));
        assert!(!session_kept(false, Duration::ZERO, true, true));

        // The D3D11 device is only released once every session is gone AND the worker sat idle
        // for `DEVICE_IDLE_TTL`; any session or a recent capture keeps it.
        assert!(!device_expired(false, Some(DEVICE_IDLE_TTL)));
        assert!(!device_expired(true, None));
        assert!(!device_expired(true, Some(DEVICE_IDLE_TTL - Duration::from_millis(1))));
        assert!(device_expired(true, Some(DEVICE_IDLE_TTL)));
    }
}
