//! Local Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) fallback for self-drawn / DirectUI /
//! WeChat canvas / non-accessible Electron regions where UIA returns too few controls inside the
//! target window's client body. Runs on a dedicated MTA worker with:
//! - `sync_channel(1)` + worker-ready handshake (zero cold-start "busy" race)
//! - Negative caching when no Windows OCR language pack is installed
//! - Cooperative `IAsyncOperation::Cancel()` on timeout so background CPU never leaks
//! - Horizontal gap phrase splitting (`gap > 1.4 * word_height`) so horizontal toolbars split cleanly.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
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
const MAX_OCR_ITEMS: usize = 36;
const WORKER_READY_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OcrItem {
    pub text: String,
    /// Bounding rectangle in the input image's pixel coordinates: `[x, y, width, height]`.
    pub rect: [u32; 4],
}

type OcrJob = Box<dyn FnOnce(&OcrEngine) + Send>;
static OCR_WORKER: Mutex<Option<mpsc::SyncSender<OcrJob>>> = Mutex::new(None);
/// Negative cache: set to `true` if `OcrEngine::TryCreateFromUserProfileLanguages()` fails
/// (no OCR language packs installed), avoiding repeated thread spawn & failure overhead.
static OCR_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

fn lock_worker() -> std::sync::MutexGuard<'static, Option<mpsc::SyncSender<OcrJob>>> {
    OCR_WORKER.lock().unwrap_or_else(|p| p.into_inner())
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
        let rw = (x1.ceil().max(0.0) as u32).saturating_sub(rx).min(img_w - rx);
        let rh = (y1.ceil().max(0.0) as u32).saturating_sub(ry).min(img_h - ry);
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

fn ensure_worker(slot: &mut Option<mpsc::SyncSender<OcrJob>>) -> bool {
    if OCR_UNAVAILABLE.load(Ordering::Acquire) {
        return false;
    }
    if slot.is_some() {
        return true;
    }
    // Capacity 1 + ready signal eliminates the `sync_channel(0)` first-call busy race!
    let (send, jobs) = mpsc::sync_channel::<OcrJob>(1);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
    let spawned = std::thread::Builder::new()
        .name("nova-ocr".into())
        .spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                let _ = ready_tx.send(false);
                return;
            }
            match OcrEngine::TryCreateFromUserProfileLanguages() {
                Ok(engine) => {
                    let _ = ready_tx.send(true);
                    for job in jobs {
                        job(&engine);
                    }
                }
                Err(_) => {
                    OCR_UNAVAILABLE.store(true, Ordering::Release);
                    let _ = ready_tx.send(false);
                }
            }
            CoUninitialize();
        })
        .is_ok();
    if !spawned {
        return false;
    }
    match ready_rx.recv_timeout(WORKER_READY_TIMEOUT) {
        Ok(true) => {
            *slot = Some(send);
            true
        }
        Ok(false) => false,
        Err(_) => {
            // Still initializing; keep sender queued (cap=1 accepts the first job cleanly).
            *slot = Some(send);
            true
        }
    }
}

/// Runs local Windows OCR on a tightly-scoped window client image within `timeout`.
/// Cancels the underlying WinRT `IAsyncOperation` immediately if `timeout` elapses.
pub(super) fn recognize_controls_budgeted(
    image: &RgbaImage,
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
    let rgba = image.as_raw().clone();
    let (tx, rx) = mpsc::channel();
    let deadline = Instant::now() + timeout;
    let job: OcrJob = Box::new(move |engine| {
        if Instant::now() >= deadline {
            return;
        }
        let items = run_ocr(engine, &rgba, w, h, limit, deadline).unwrap_or_default();
        let _ = tx.send(items);
    });

    let mut slot = lock_worker();
    if !ensure_worker(&mut slot) {
        return Vec::new();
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

fn run_ocr(
    engine: &OcrEngine,
    rgba: &[u8],
    width: u32,
    height: u32,
    limit: usize,
    deadline: Instant,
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
    // Poll AsyncStatus cooperatively up to `deadline` and explicitly `Cancel()` on timeout
    // so WinRT stops consuming background CPU immediately.
    loop {
        match op.Status()?.0 {
            1 => break, // AsyncStatus::Completed
            2 | 3 => return Ok(Vec::new()), // Canceled / Error
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = op.Cancel();
            let _ = op.Close();
            return Ok(Vec::new());
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let result = op.GetResults()?;
    let _ = op.Close();
    let lines = result.Lines()?;
    let mut items = Vec::new();
    for line in lines {
        let words_iter = line.Words()?;
        let mut word_boxes: Vec<(String, [f32; 4])> = Vec::new();
        for word in words_iter {
            let text = word.Text()?.to_string();
            let r = word.BoundingRect()?;
            word_boxes.push((text, [r.X, r.Y, r.Width, r.Height]));
        }
        for phrase in split_line_words_into_phrases(&word_boxes, width, height) {
            items.push(phrase);
            if items.len() >= limit {
                return Ok(items);
            }
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_gap_splits_toolbar_buttons_while_preserving_phrases() {
        // Two buttons on the same line: "发送 消息" (small 4px gap) and "取消" (60px gap > 1.4*16=22.4px).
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

        // English phrase with normal space gap stays one phrase; wide tab gap splits.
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
}
