//! Per-turn measurements. Count the union of overlapping intervals, not the
//! sum of tool runtimes. A millisecond of overlap need not save a millisecond.
use super::*;
use std::time::Instant;

#[derive(Clone, Default)]
pub(super) struct Meter(Arc<Mutex<Counters>>);

#[derive(Default)]
struct Counters {
    sampling: bool,
    running: usize,
    since: Option<Instant>,
    overlap: Duration,
    predictions: u32,
    hits: u32,
    native: u32,
    frames: u32,
    resumes: u32,
    discarded: u64,
    background: u32,
    latency: Option<Duration>,
}

impl Counters {
    fn transition(&mut self) {
        match (self.sampling && self.running > 0, self.since) {
            (true, None) => self.since = Some(Instant::now()),
            (false, Some(at)) => {
                self.overlap += at.elapsed();
                self.since = None;
            }
            _ => {}
        }
    }
}
pub(super) struct Work(Arc<Mutex<Counters>>);
impl Drop for Work {
    fn drop(&mut self) {
        let mut m = self.0.lock().unwrap();
        m.running -= 1;
        m.transition();
    }
}

impl Meter {
    pub(super) fn work(&self) -> Work {
        let mut m = self.0.lock().unwrap();
        m.running += 1;
        m.transition();
        Work(self.0.clone())
    }
    pub(super) fn sampling(&self, active: bool) {
        let mut m = self.0.lock().unwrap();
        m.sampling = active;
        m.transition();
    }
    pub(super) fn latency(&self, duration: Duration) {
        let mut m = self.0.lock().unwrap();
        m.latency = Some(m.latency.map_or(duration, |old| (old * 3 + duration) / 4));
    }
    pub(super) fn predict(&self) -> bool {
        let mut m = self.0.lock().unwrap();
        if m.predictions >= 24 {
            return false;
        }
        m.predictions += 1;
        true
    }
    pub(super) fn hit(&self) {
        self.0.lock().unwrap().hits += 1;
    }
    pub(super) fn native(&self) {
        self.0.lock().unwrap().native += 1;
    }
    pub(super) fn framed(&self) {
        self.0.lock().unwrap().frames += 1;
    }
    pub(super) fn background(&self) {
        self.0.lock().unwrap().background += 1;
    }
    pub(super) fn interrupted(&self, discarded: u64) {
        let mut m = self.0.lock().unwrap();
        m.resumes += 1;
        m.discarded += discarded;
    }
    // Avoid restart loops. Long prompts with expensive first tokens, or a
    // nearly complete draft, favor the next natural boundary.
    pub(super) fn may_resume(&self, tokens: u64, urgent: bool, pending: usize) -> bool {
        let m = self.0.lock().unwrap();
        let latency = m.latency.unwrap_or_default().as_millis() as u64;
        let budget = if urgent {
            1536
        } else if pending > 1 {
            256
        } else {
            512
        };
        m.resumes < 3 && m.discarded + tokens <= 2048 && tokens + latency / 8 <= budget
    }
    pub(super) fn publish(&self, ui: &tokio::sync::mpsc::UnboundedSender<TurnEvent>) {
        let m = self.0.lock().unwrap();
        let stats = json!({
            "predictions":m.predictions, "hits":m.hits, "native":m.native, "frames":m.frames,
            "resumes":m.resumes, "discardedTokensEstimate":m.discarded,
            "overlapMs":m.overlap.as_millis() as u64, "background":m.background
        });
        drop(m);
        crate::session_diagnostics::record_metric("interleaved", stats.clone());
        let _ = ui.send(TurnEvent::Interleaved(stats));
    }
}

/// Spawned provider and search tasks must retain the parent's cost accounting.
pub(super) fn spawn_metered<F>(run: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let usage = crate::usage::REQUEST_SETTLED.try_with(Arc::clone).ok();
    let diagnostics = crate::session_diagnostics::SESSION
        .try_with(Clone::clone)
        .ok()
        .flatten();
    tokio::spawn(
        crate::session_diagnostics::SESSION.scope(diagnostics, async move {
            if let Some(meter) = usage {
                crate::usage::REQUEST_SETTLED.scope(meter, run).await
            } else {
                run.await
            }
        }),
    )
}
