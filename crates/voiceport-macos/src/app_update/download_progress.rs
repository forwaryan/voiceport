use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const STALE_AFTER: Duration = Duration::from_secs(2);

pub(crate) use voiceport_control::trace::update::{DownloadRoute, TransferOutcome};
use voiceport_control::trace::update::{Event, Trace, TransferStage};

/// One slot per user action. A restart keeps the first attempt's final observation.
#[derive(Clone, Default)]
pub(crate) struct DownloadProgress(Arc<Mutex<Transfer>>);

#[derive(Default)]
struct Transfer {
    current: DownloadSnapshot,
    previous: Option<DownloadSnapshot>,
    trace: Option<Arc<Trace>>,
    stalled: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct DownloadSnapshot {
    pub(crate) attempt: u8,
    pub(crate) route: Option<DownloadRoute>,
    pub(crate) outcome: Option<TransferOutcome>,
    // Set only at a definitive size rejection. Partial progress alone proves nothing.
    pub(super) length_mismatch: bool,
    pub(crate) last_progress: Option<Duration>,
    started: Option<Instant>,
    // A single wakeup can cover several pipe reads. Keep the first read separately.
    first: Option<(u64, Instant)>,
    pub(crate) received: u64,
    pub(crate) verifying: bool,
    pub(crate) total: Option<u64>,
    sample: Option<(Instant, u64)>,
    last_chunk: Option<Instant>,
    rate: Option<f64>,
}

impl Transfer {
    fn observe(&self, stage: TransferStage, now: Instant) {
        let current = self.current;
        let (Some(trace), Some(route)) = (&self.trace, current.route) else {
            return;
        };
        let (received, last) = if stage == TransferStage::FirstBody {
            let Some((bytes, at)) = current.first else {
                return;
            };
            (bytes, Some(at))
        } else {
            (current.received, current.last_chunk)
        };
        let millis = |delta: Duration| delta.as_millis() as u64;
        trace.enqueue(Event::Transfer {
            attempt: current.attempt,
            route,
            stage,
            outcome: current.outcome,
            received,
            total: current.total,
            last_progress_ms: last
                .zip(current.started)
                .map(|(at, start)| millis(at.saturating_duration_since(start))),
            idle_ms: last.map(|at| millis(now.saturating_duration_since(at))),
        });
    }

    fn advanced(&mut self, before: u64, now: Instant) {
        if self.trace.is_none() || self.current.received <= before || self.current.outcome.is_some()
        {
            return;
        }
        if before == 0 {
            self.observe(TransferStage::FirstBody, now);
        }
        if std::mem::take(&mut self.stalled) {
            self.observe(TransferStage::Resumed, now);
        }
        if self.current.total == Some(self.current.received) {
            self.observe(TransferStage::BodyComplete, now);
        } else if before > 0 {
            self.observe(TransferStage::Progress, now);
        }
    }
}

impl DownloadProgress {
    pub(crate) fn traced(trace: Arc<Trace>) -> Self {
        Self(Arc::new(Mutex::new(Transfer {
            trace: Some(trace),
            ..Default::default()
        })))
    }

    pub(super) fn observe(&self, stage: TransferStage) {
        self.0.lock().unwrap().observe(stage, Instant::now());
    }

    pub(super) fn enqueue(&self, event: Event) {
        if let Some(trace) = &self.0.lock().unwrap().trace {
            trace.enqueue(event);
        }
    }

    pub(crate) fn sample(&self, now: Instant) {
        let mut slot = self.0.lock().unwrap();
        let current = slot.current;
        if !slot.stalled
            && current.outcome.is_none()
            && current.received > 0
            && current.total.is_some_and(|total| current.received < total)
            && current.stalled(now)
        {
            slot.stalled = true;
            slot.observe(TransferStage::Stalled, now);
        }
        let trace = slot.trace.clone();
        drop(slot);
        if let Some(trace) = trace {
            trace.flush();
        }
    }

    pub(crate) fn set_total(&self, total: Option<u64>) {
        self.0.lock().unwrap().current.total = total.filter(|&total| total > 0);
    }

    pub(crate) fn begin_attempt(&self, route: DownloadRoute) {
        let mut slot = self.0.lock().unwrap();
        let old = slot.current;
        slot.previous = old.outcome.map(|_| old);
        slot.current = DownloadSnapshot {
            attempt: old.attempt + 1,
            route: Some(route),
            started: Some(Instant::now()),
            total: old.total,
            ..Default::default()
        };
        slot.stalled = false;
        slot.observe(TransferStage::AttemptStarted, Instant::now());
    }

    pub(super) fn reject_length(&self) {
        self.0.lock().unwrap().current.length_mismatch = true;
    }

    /// Only a confirmed network failure before a complete body permits a restart.
    pub(crate) fn finish_attempt(&self, outcome: TransferOutcome) -> bool {
        let mut slot = self.0.lock().unwrap();
        slot.current.outcome = Some(outcome);
        slot.observe(TransferStage::AttemptFinished, Instant::now());
        let current = &slot.current;
        current.attempt == 1
            && current.total.is_some_and(|size| current.received < size)
            && matches!(
                outcome,
                TransferOutcome::TimedOut | TransferOutcome::Connection
            )
    }

    pub(crate) fn previous_attempt(&self) -> Option<DownloadSnapshot> {
        self.0.lock().unwrap().previous
    }

    /// Keep the last non-empty byte count visible if the restart never got a body.
    pub(crate) fn failure_progress(&self) -> DownloadSnapshot {
        let slot = self.0.lock().unwrap();
        if slot.current.received == 0
            && let Some(first) = slot.previous
            && first.received > 0
        {
            return first;
        }
        slot.current
    }

    pub(crate) fn received(&self, bytes: u64) {
        self.received_at(bytes, Instant::now());
    }

    pub(super) fn received_at(&self, bytes: u64, now: Instant) {
        let mut slot = self.0.lock().unwrap();
        let before = slot.current.received;
        slot.current.received_at(bytes, now);
        slot.advanced(before, now);
    }

    pub(super) fn publish(&self, snapshot: DownloadSnapshot) {
        let mut slot = self.0.lock().unwrap();
        let current = slot.current;
        if current.outcome.is_none()
            && !current.verifying
            && current.attempt == snapshot.attempt
            && snapshot.received > current.received
        {
            slot.current = snapshot;
            slot.advanced(current.received, Instant::now());
        }
    }

    pub(crate) fn verifying(&self) {
        self.0.lock().unwrap().current.verifying = true;
        self.enqueue(Event::VerificationStarted);
    }

    pub(crate) fn snapshot(&self) -> DownloadSnapshot {
        self.0.lock().unwrap().current
    }
}

impl DownloadSnapshot {
    pub(super) fn received_at(&mut self, bytes: u64, now: Instant) {
        if bytes <= self.received {
            return;
        }
        if self
            .last_chunk
            .is_none_or(|last| now.duration_since(last) >= STALE_AFTER)
        {
            self.sample = Some((now, bytes));
            self.rate = None;
        } else if let Some((at, received)) = self.sample {
            let elapsed = now.duration_since(at);
            if elapsed >= SAMPLE_INTERVAL {
                self.rate = Some((bytes - received) as f64 / elapsed.as_secs_f64());
                self.sample = Some((now, bytes));
            }
        }
        self.first.get_or_insert((bytes, now));
        self.received = bytes;
        self.last_chunk = Some(now);
        self.last_progress = self.started.map(|start| now.duration_since(start));
    }

    pub(crate) fn percent(self) -> Option<u64> {
        let total = self.total?;
        if self.verifying {
            return (self.received == total).then_some(100);
        }
        // The transport still needs to finish successfully, even when all
        // expected bytes have arrived (for example, before gh exits).
        (self.received <= total).then(|| (self.received * 100 / total).min(99))
    }

    pub(crate) fn stalled(self, now: Instant) -> bool {
        !self.verifying
            && self
                .last_chunk
                .is_some_and(|last| now.duration_since(last) >= STALE_AFTER)
    }

    pub(crate) fn rate(self, now: Instant) -> Option<f64> {
        if self.verifying || self.stalled(now) {
            return None;
        }
        self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_uses_intervals_and_expires_across_a_stall() {
        let progress = DownloadProgress::default();
        let start = Instant::now();
        progress.received_at(60, start);
        progress.received_at(100, start);
        assert_eq!(progress.snapshot().rate(start), None);
        let second = start + SAMPLE_INTERVAL;
        progress.received_at(600, second);
        assert_eq!(progress.snapshot().rate(second), Some(1080.0));
        let third = second + SAMPLE_INTERVAL;
        progress.received_at(800, third);
        assert_eq!(progress.snapshot().rate(third), Some(400.0));
        let resume = third + STALE_AFTER;
        assert!(!progress.snapshot().stalled(third));
        assert!(progress.snapshot().stalled(resume));
        assert_eq!(progress.snapshot().rate(resume), None);
        progress.received_at(1200, resume);
        assert!(!progress.snapshot().stalled(resume));
        assert_eq!(progress.snapshot().rate(resume), None);
        let next = resume + SAMPLE_INTERVAL;
        progress.received_at(1400, next);
        assert_eq!(progress.snapshot().rate(next), Some(400.0));
    }

    #[test]
    fn retry_keeps_first_evidence_but_resets_bytes_rate_and_verification() {
        let progress = DownloadProgress::default();
        progress.set_total(Some(8));
        progress.begin_attempt(DownloadRoute::Release);
        let start = Instant::now();
        progress.received_at(1, start);
        progress.received_at(4, start + SAMPLE_INTERVAL);
        assert!(progress.finish_attempt(TransferOutcome::TimedOut));
        progress.begin_attempt(DownloadRoute::AssetApi);
        let first = progress.previous_attempt().unwrap();
        assert_eq!(first.received, 4);
        assert_eq!(first.rate(start + SAMPLE_INTERVAL), Some(6.0));
        assert_eq!(progress.failure_progress().received, 4);
        let fresh = progress.snapshot();
        assert_eq!(fresh.percent(), Some(0));
        assert_eq!(fresh.rate(start), None);
        assert_eq!(fresh.last_progress, None);
        progress.received(1);
        assert_eq!(progress.failure_progress().received, 1);
        progress.received(8);
        assert!(!progress.finish_attempt(TransferOutcome::Received));
        assert_eq!(progress.snapshot().percent(), Some(99));
        progress.verifying();
        assert_eq!(progress.snapshot().percent(), Some(100));
    }

    #[test]
    fn even_a_fast_download_reaches_100_only_after_successful_transfer() {
        let progress = DownloadProgress::default();
        progress.set_total(Some(10));
        assert_eq!(progress.snapshot().percent(), Some(0));
        progress.received(10);
        assert_eq!(progress.snapshot().percent(), Some(99));
        assert_eq!(progress.snapshot().rate(Instant::now()), None);
        progress.verifying();
        assert_eq!(progress.snapshot().percent(), Some(100));
        assert_eq!(progress.snapshot().rate(Instant::now()), None);
        for total in [None, Some(0), Some(1)] {
            let unknown = DownloadProgress::default();
            unknown.set_total(total);
            unknown.received(2);
            assert_eq!(unknown.snapshot().percent(), None);
            unknown.verifying();
            assert_eq!(unknown.snapshot().percent(), None);
        }
    }
}
