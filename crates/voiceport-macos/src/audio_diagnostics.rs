//! Per-capture observations and independent monotonic stage durations.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Signal level at the input tap, before any channel mixing or normalization
/// beyond converting PCM to full-scale units. A level does not indicate speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) enum InputSignal {
    NoCallbacks,
    NoFrames,
    DigitalSilence,
    LowEnergy,
    Signal,
    #[default]
    Unknown,
}

/// A snapshot contains elapsed durations only. Overlapping stages can each
/// have a duration, and stages lacking either boundary are absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StageTimings {
    /// From native capture preparation to observation of the first valid input frame.
    pub(crate) capture_first_frame: Option<Duration>,
    /// Input or model preparation, when its boundaries are observable.
    pub(crate) preparation: Option<Duration>,
    /// From the start of the recognition attempt to its observed outcome.
    pub(crate) transcription: Option<Duration>,
    /// From the attempted final delivery to its observed outcome.
    pub(crate) delivery: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StageTimer(Instant);

impl StageTimer {
    pub(crate) fn start(now: impl FnOnce() -> Instant) -> Self {
        Self(now())
    }

    pub(crate) fn finish(self, now: impl FnOnce() -> Instant) -> Option<Duration> {
        now().checked_duration_since(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CaptureDiagnostics {
    pub(crate) signal: InputSignal,
    /// Callbacks received while the sink accepted input, including empty buffers.
    pub(crate) callbacks: Option<u64>,
    /// Frames successfully inspected within the recording limit, before encoding.
    pub(crate) observed_frames: Option<u64>,
    pub(crate) recording_ms: Option<u64>,
    pub(crate) timings: StageTimings,
}

/// A diagnostic peak boundary of -60 dBFS. Each channel is tested before mixing.
/// Even a single nonzero sample below the boundary is distinct from digital zero.
pub(super) const SIGNAL_PEAK: f64 = 0.001;

const LEVEL_FRESHNESS: Duration = Duration::from_millis(300);
const METER_FLOOR_DB: f64 = -60.0;
const METER_THRESHOLDS_DB: [f64; 4] = [-44.0, -36.0, -30.0, -16.0];

#[derive(Clone, Copy)]
pub(super) struct DisplayLevel {
    observed: Instant,
    db: f64,
    bars: u8,
}

impl DisplayLevel {
    fn is_fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.observed)
            .is_some_and(|age| age < LEVEL_FRESHNESS)
    }

    fn update(previous: Option<Self>, observed: Instant, mean_square: f64, seconds: f64) -> Self {
        let previous = previous.filter(|level| level.is_fresh(observed));
        let db = previous.map_or(METER_FLOOR_DB, |level| level.db);
        let target = (10.0 * mean_square.log10()).clamp(METER_FLOOR_DB, 0.0);
        // Rise quickly, then release slowly across syllable gaps. Use PCM
        // duration so scheduling jitter does not change the meter response.
        let time_constant = if target > db { 0.035 } else { 0.170 };
        let db = target + (db - target) * (-seconds / time_constant).exp();
        let previous_bars = previous.map_or(0, |level| usize::from(level.bars));
        let bars = METER_THRESHOLDS_DB
            .into_iter()
            .enumerate()
            .take_while(|(i, threshold)| {
                let threshold = if *i < previous_bars {
                    threshold - 2.0 // Release an existing bar 2 dB below its entry threshold.
                } else {
                    *threshold
                };
                db >= threshold
            })
            .count() as u8;
        Self { observed, db, bars }
    }
}

/// One atomic snapshot keeps the bar count and its observation time together.
/// The UI can expire it even while the device check or recording writer stalls.
pub(super) struct PublishedLevel {
    epoch: Instant,
    snapshot: AtomicU64,
}

impl PublishedLevel {
    const BAR_BITS: u32 = 3;
    const BAR_MASK: u64 = (1 << Self::BAR_BITS) - 1;

    fn publish(&self, level: Option<DisplayLevel>) {
        let snapshot = level.map_or(0, |level| {
            // 61 bits of nanoseconds covers the entire lifetime of a capture.
            let nanos = level.observed.duration_since(self.epoch).as_nanos() as u64;
            (nanos << Self::BAR_BITS) | u64::from(level.bars + 1)
        });
        self.snapshot.store(snapshot, Ordering::Relaxed);
    }

    pub(super) fn read(&self, now: impl FnOnce() -> Instant) -> Option<u8> {
        let snapshot = self.snapshot.load(Ordering::Relaxed);
        let bars = ((snapshot & Self::BAR_MASK) as u8).checked_sub(1)?;
        let observed = Duration::from_nanos(snapshot >> Self::BAR_BITS);
        let age = now()
            .checked_duration_since(self.epoch)?
            .checked_sub(observed)?;
        (age < LEVEL_FRESHNESS).then_some(bars)
    }
}

pub(super) struct CaptureObservation {
    started: StageTimer,
    first_frame: Option<Duration>,
    callbacks: u64,
    observed_frames: u64,
    duration_seconds: f64,
    signal: InputSignal,
    live_level: Option<DisplayLevel>,
    published_level: Arc<PublishedLevel>,
}

impl CaptureObservation {
    pub(super) fn new(started: StageTimer) -> Self {
        Self {
            started,
            first_frame: None,
            callbacks: 0,
            observed_frames: 0,
            duration_seconds: 0.,
            signal: InputSignal::NoCallbacks,
            live_level: None,
            published_level: Arc::new(PublishedLevel {
                epoch: started.0,
                snapshot: AtomicU64::new(0),
            }),
        }
    }

    pub(super) fn published_level(&self) -> Arc<PublishedLevel> {
        self.published_level.clone()
    }

    pub(super) fn callback(&mut self) {
        self.callbacks = self.callbacks.saturating_add(1);
        self.signal = self.signal.max(InputSignal::NoFrames);
    }

    pub(super) fn unavailable(&mut self) {
        self.signal = InputSignal::Unknown;
        self.clear_live_level();
    }

    pub(super) fn clear_live_level(&mut self) {
        self.live_level = None;
        self.published_level.publish(None);
    }

    pub(super) fn publish_live_level(&mut self, level: DisplayLevel) {
        self.live_level = Some(level);
        self.published_level.publish(Some(level));
    }

    #[cfg(test)]
    pub(super) fn live_level(&self, now: Instant) -> Option<u8> {
        self.published_level.read(|| now)
    }

    /// Observe the bounds-checked PCM prefix once. The caller may publish the
    /// pre-mix level only after the recording accepts those frames.
    pub(super) fn observe(
        &mut self,
        frames: usize,
        channels: usize,
        rate: f64,
        sample: impl Fn(usize, usize) -> f64,
        now: impl FnOnce() -> Instant,
    ) -> Option<DisplayLevel> {
        let observed = now();
        let mut peak = 0.0_f64;
        let mut max_energy = 0.0_f64;
        for channel in 0..channels {
            let mut energy = 0.0;
            for frame in 0..frames {
                let sample = sample(frame, channel);
                if !sample.is_finite() {
                    self.unavailable();
                    return None;
                }
                peak = peak.max(sample.abs());
                energy += sample * sample;
            }
            max_energy = max_energy.max(energy);
        }
        if self.observed_frames == 0 {
            self.first_frame = self.started.finish(|| observed);
        }
        self.observed_frames += frames as u64;
        self.duration_seconds += frames as f64 / rate;
        let signal = if peak >= SIGNAL_PEAK {
            InputSignal::Signal
        } else if peak > 0.0 {
            InputSignal::LowEnergy
        } else {
            InputSignal::DigitalSilence
        };
        self.signal = self.signal.max(signal);
        // Use the strongest channel so silent or opposite-phase channels do
        // not attenuate the display. Signal diagnostics still use the peak.
        Some(DisplayLevel::update(
            self.live_level,
            observed,
            max_energy / frames as f64,
            frames as f64 / rate,
        ))
    }

    pub(super) fn snapshot(&self) -> CaptureDiagnostics {
        CaptureDiagnostics {
            signal: self.signal,
            callbacks: Some(self.callbacks),
            observed_frames: Some(self.observed_frames),
            recording_ms: (self.duration_seconds.is_finite() && self.duration_seconds > 0.)
                .then(|| (self.duration_seconds * 1000.).round().max(1.) as u64),
            timings: StageTimings {
                capture_first_frame: self.first_frame,
                ..StageTimings::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CaptureObservation, Instant};

    fn observe_tone(meter: &mut CaptureObservation, rms: f64, ms: usize, now: Instant) {
        let level = meter.observe(
            ms * 48,
            2,
            48_000.0,
            |frame, channel| {
                let phase = std::f64::consts::TAU * (frame % 48) as f64 / 48.0;
                let sample = rms * std::f64::consts::SQRT_2 * phase.sin();
                if channel == 0 { sample } else { -sample }
            },
            || now,
        );
        meter.publish_live_level(level.unwrap());
    }

    #[test]
    fn status_overlay_meter_distinguishes_steady_levels_before_channel_mixing() {
        use super::{Duration, StageTimer};

        let epoch = Instant::now();
        for (rms, bars) in [
            (0.0, 0),
            (0.0035, 0),
            (0.008, 1),
            (0.018, 2),
            (0.045, 3),
            (0.100, 3),
            (std::f64::consts::FRAC_1_SQRT_2, 4),
        ] {
            let mut meter = CaptureObservation::new(StageTimer::start(|| epoch));
            assert_eq!(meter.live_level(epoch), None);
            for ms in (20..=600).step_by(20) {
                let now = epoch + Duration::from_millis(ms);
                observe_tone(&mut meter, rms, 20, now);
                if ms >= 200 && ms % 100 == 0 {
                    assert_eq!(meter.live_level(now), Some(bars), "RMS {rms} at {ms} ms");
                }
            }
        }
    }

    #[test]
    fn status_overlay_meter_holds_through_short_dips_and_releases_into_silence() {
        use super::{Duration, StageTimer};

        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        let mut meter = CaptureObservation::new(StageTimer::start(|| epoch));
        observe_tone(&mut meter, 0.045, 200, at(200));
        assert_eq!(meter.live_level(at(200)), Some(3));
        observe_tone(&mut meter, 0.0, 20, at(220));
        assert_eq!(meter.live_level(at(220)), Some(3));
        observe_tone(&mut meter, 0.0, 80, at(300));
        assert_eq!(meter.live_level(at(300)), Some(1));
        observe_tone(&mut meter, 0.0, 100, at(400));
        assert_eq!(meter.live_level(at(400)), Some(0));

        observe_tone(&mut meter, 0.018, 200, at(600));
        assert_eq!(meter.live_level(at(600)), Some(2));
        for ms in (620..=1000).step_by(20) {
            let rms = if ms % 40 == 0 { 0.014 } else { 0.017 };
            observe_tone(&mut meter, rms, 20, at(ms));
            assert_eq!(meter.live_level(at(ms)), Some(2));
        }
    }

    #[test]
    fn status_overlay_meter_rejects_stale_or_invalid_levels_and_ignores_brief_saturation() {
        use super::{Duration, StageTimer};

        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        let mut meter = CaptureObservation::new(StageTimer::start(|| epoch));
        observe_tone(&mut meter, 0.045, 200, at(200));
        observe_tone(&mut meter, std::f64::consts::FRAC_1_SQRT_2, 20, at(220));
        assert_eq!(meter.live_level(at(220)), Some(3));
        assert_eq!(meter.live_level(at(519)), Some(3));
        assert_eq!(meter.live_level(at(520)), None);
        observe_tone(&mut meter, 0.0, 20, at(520));
        assert_eq!(meter.live_level(at(520)), Some(0));
        meter.observe(960, 1, 48_000.0, |_, _| f64::NAN, || at(540));
        assert_eq!(meter.live_level(at(540)), None);
    }

    #[test]
    fn stage_timers_measure_overlap_independently_with_a_substitute_clock() {
        use super::{Duration, Instant, StageTimer, StageTimings};

        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        let preparation = StageTimer::start(|| at(3));
        let transcription = StageTimer::start(|| at(7));
        let timings = StageTimings {
            preparation: preparation.finish(|| at(11)),
            transcription: transcription.finish(|| at(23)),
            ..StageTimings::default()
        };
        assert_eq!(timings.preparation, Some(Duration::from_millis(8)));
        assert_eq!(timings.transcription, Some(Duration::from_millis(16)));
        assert_eq!(timings.delivery, None);
        assert_eq!(timings.capture_first_frame, None);
        assert_eq!(StageTimer::start(|| at(23)).finish(|| at(22)), None);
    }

    #[test]
    fn recording_time_uses_pcm_frames_not_wall_time_or_channel_count() {
        let mut observation = CaptureObservation::new(super::StageTimer::start(Instant::now));
        assert_eq!(observation.snapshot().recording_ms, None);
        observation.observe(480, 2, 48_000., |_, _| 0., Instant::now);
        observation.observe(320, 1, 16_000., |_, _| 0.2, Instant::now);
        assert_eq!(observation.snapshot().recording_ms, Some(30));
    }

    #[test]
    fn first_frame_is_timed_once_after_empty_and_unobservable_buffers() {
        use super::{CaptureObservation, Duration, InputSignal, Instant, StageTimer};

        let started = Instant::now();
        let mut observation = CaptureObservation::new(StageTimer::start(|| started));
        observation.callback(); // Empty buffer.
        observation.callback();
        observation.observe(2, 1, 48_000.0, |_, _| f64::NAN, || started);
        assert_eq!(observation.snapshot().timings.capture_first_frame, None);
        observation.callback();
        observation.observe(
            2,
            1,
            48_000.0,
            |_, _| 0.0,
            || started + Duration::from_millis(5),
        );
        observation.callback();
        observation.observe(
            2,
            1,
            48_000.0,
            |_, _| 0.04,
            || started + Duration::from_millis(310),
        );
        let snapshot = observation.snapshot();
        assert_eq!(snapshot.signal, InputSignal::Unknown);
        assert_eq!(snapshot.callbacks, Some(4));
        assert_eq!(snapshot.observed_frames, Some(4));
        assert_eq!(
            snapshot.timings.capture_first_frame,
            Some(Duration::from_millis(5))
        );
    }
}
