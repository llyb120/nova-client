//! Local Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) fallback for self-drawn / DirectUI /
//! WeChat canvas / non-accessible Electron / RDP regions where UIA returns too few controls.
//! Runs on a dedicated MTA worker with strict timeout so it never blocks capture or stalls UI.
use std::{
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
};
use xcap::image::RgbaImage;

const OCR_TIMEOUT: Duration = Duration::from_millis(360);
const MAX_OCR_ITEMS: usize = 45;

#[derive(Clone, Debug)]
pub(super) struct OcrItem {
    pub text: String,
    /// Bounding rectangle in the input image's pixel coordinates: `[x, y, width, height]`.
    pub rect: [u32; 4],
}

type OcrJob = Box<dyn FnOnce(&OcrEngine) + Send>;
static OCR_WORKER: Mutex<Option<mpsc::SyncSender<OcrJob>>> = Mutex::new(None);

fn lock_worker() -> std::sync::MutexGuard<'static, Option<mpsc::SyncSender<OcrJob>>> {
    OCR_WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

/// Runs local Windows OCR on an already-downscaled screenshot (`image`) within a tight timeout.
/// Returns at most `max_items` readable text regions (lines/phrases) suitable for clickable `[id]` SoM badges.
pub(super) fn recognize_controls(image: &RgbaImage, max_items: usize) -> Vec<OcrItem> {
    let (w, h) = image.dimensions();
    if w < 16 || h < 16 || w > 4096 || h > 4096 || max_items == 0 {
        return Vec::new();
    }
    let limit = max_items.min(MAX_OCR_ITEMS);
    let rgba = image.as_raw().clone();
    let (tx, rx) = mpsc::channel();
    let deadline = Instant::now() + OCR_TIMEOUT;
    let job: OcrJob = Box::new(move |engine| {
        if Instant::now() >= deadline {
            return;
        }
        let items = run_ocr(engine, &rgba, w, h, limit).unwrap_or_default();
        let _ = tx.send(items);
    });

    let mut slot = lock_worker();
    if slot.is_none() {
        let (send, jobs) = mpsc::sync_channel::<OcrJob>(0);
        if std::thread::Builder::new()
            .name("nova-ocr".into())
            .spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return;
                }
                if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
                    for job in jobs {
                        job(&engine);
                    }
                }
                CoUninitialize();
            })
            .is_ok()
        {
            *slot = Some(send);
        }
    }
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
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_default()
}

fn run_ocr(engine: &OcrEngine, rgba: &[u8], width: u32, height: u32, limit: usize) -> windows::core::Result<Vec<OcrItem>> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(rgba)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Rgba8,
        width as i32,
        height as i32,
    )?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    let lines = result.Lines()?;
    let mut items = Vec::new();
    for line in lines {
        let text = line.Text()?.to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let words = line.Words()?;
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = 0.0f32;
        let mut y1 = 0.0f32;
        for word in words {
            let r = word.BoundingRect()?;
            if r.Width <= 0.0 || r.Height <= 0.0 {
                continue;
            }
            x0 = x0.min(r.X);
            y0 = y0.min(r.Y);
            x1 = x1.max(r.X + r.Width);
            y1 = y1.max(r.Y + r.Height);
        }
        if x1 > x0 && y1 > y0 {
            let rx = (x0.floor().max(0.0) as u32).min(width.saturating_sub(1));
            let ry = (y0.floor().max(0.0) as u32).min(height.saturating_sub(1));
            let rw = (x1.ceil().max(0.0) as u32).saturating_sub(rx).min(width - rx);
            let rh = (y1.ceil().max(0.0) as u32).saturating_sub(ry).min(height - ry);
            if rw >= 6 && rh >= 6 {
                let clean: String = trimmed.chars().take(80).collect();
                items.push(OcrItem { text: clean, rect: [rx, ry, rw, rh] });
                if items.len() >= limit {
                    break;
                }
            }
        }
    }
    Ok(items)
}
