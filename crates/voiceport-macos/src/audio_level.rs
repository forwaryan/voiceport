//! User-initiated, RAM-only input level. No AAC, speech service, clipboard,
//! credentials, or transcription. Native input belongs to the audio worker.
use super::{
    MAXIMUM_TAP_FRAMES, Recorder,
    devices::{InputHealth, OpenError, OpenInput, Route, StartupRevalidation},
    pcm_samples,
    worker::{Lane, Reservation, WAIT},
};
use objc2_avf_audio::AVAudioPCMBuffer;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
use voiceport_control::trace::operations::{
    self, Outcome as TraceOutcome, Reason as TraceReason, Stage as TraceStage,
};

const DURATION: Duration = Duration::from_secs(10);
const STALE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Sample {
    #[default]
    Waiting,
    Peak {
        at: Instant,
        value: f64,
    },
    Unavailable,
}

impl Sample {
    fn observe(&mut self, buffer: &AVAudioPCMBuffer, now: Instant) {
        let Ok(pcm) = pcm_samples(buffer, MAXIMUM_TAP_FRAMES as usize) else {
            return;
        };
        if pcm.frames == 0 {
            return;
        }
        let mut peak = 0.0_f64;
        for frame in 0..pcm.frames {
            for channel in 0..pcm.channels {
                let sample = (pcm.sample)(frame, channel);
                if !sample.is_finite() {
                    return;
                }
                peak = peak.max(sample.abs());
            }
        }
        *self = Self::Peak {
            at: now,
            value: peak.min(1.0),
        };
    }

    pub(crate) fn is_stale_at(self, now: Instant) -> bool {
        matches!(self, Self::Peak { at, .. } if now.saturating_duration_since(at) > STALE)
    }

    pub(crate) fn text(self) -> String {
        match self {
            Self::Waiting => "峰值：等待有效采样…".into(),
            Self::Unavailable => "峰值：不可用".into(),
            Self::Peak { value: 0.0, .. } => "峰值：静音（已收到采样）".into(),
            Self::Peak { value, .. } => format!("峰值：{:.0} dBFS", 20.0 * value.log10()),
        }
    }

    fn detail(self, now: Instant) -> String {
        if self.is_stale_at(now) {
            Self::Waiting.text()
        } else {
            self.text()
        }
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Fault {
    stage: &'static str,
    reason: &'static str,
}

impl Fault {
    pub(crate) fn timeout_detail(self) -> Option<&'static str> {
        match (self.stage, self.reason) {
            ("opening", "timeout") => Some("打开麦克风超时，测试未开始。"),
            ("admitting", "timeout") => Some("接入麦克风采样超时，测试未开始。"),
            ("checking_input", "timeout") => Some("测试期间检查输入超时，测试已停止。"),
            _ => None,
        }
    }

    pub(crate) fn next_step(self) -> &'static str {
        match (self.stage, self.reason) {
            (_, "permission_denied") => "在「首次使用与自检」修复麦克风权限，再重新测试。",
            ("opening", "timeout") => "请刷新设备，重新选择麦克风再测。",
            ("admitting", "timeout") => "关闭正在使用麦克风的其他应用，再重新测试。",
            ("checking_input", "timeout") => "检查麦克风连接和系统输入电平，再重新测试。",
            (_, "disconnected" | "input_unavailable" | "input_unverified") => {
                "确认麦克风已连接，刷新设备并重新选择后再测。"
            }
            _ => "待系统释放音频输入后重新测试；如仍失败，请尝试另一支麦克风。",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Reading {
    pub route: String,
    pub sample: Sample,
}

impl Reading {
    fn detail(&self, now: Instant) -> String {
        format!("{} · {}", self.route, self.sample.detail(now))
    }
}

#[derive(Debug)]
pub(crate) struct End {
    pub detail: String,
    pub fault: Option<Fault>,
}

impl End {
    fn fault(stage: &'static str, reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            fault: Some(Fault { stage, reason }),
        }
    }

    fn startup(stage: &'static str, error: OpenError, deadline: Instant) -> Self {
        let reason = if Recorder::check_microphone().is_err() {
            "permission_denied"
        } else if Instant::now() >= deadline {
            "timeout"
        } else if matches!(error, OpenError::Reconfigured) {
            "reconfigured"
        } else {
            "input_unavailable"
        };
        Self::fault(stage, reason, error.message())
    }
}

const CANCELLED: u8 = 1;
const REVALIDATED: u8 = 2;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Opening,
    Admitting,
    CheckingInput,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Opening => "opening",
            Self::Admitting => "admitting",
            Self::CheckingInput => "checking_input",
        }
    }
}

#[derive(Default)]
struct Meter {
    stage: Stage,
    reading: Option<Reading>,
}

#[derive(Default)]
struct JobState {
    flags: AtomicU8,
    meter: Mutex<Meter>,
    trace: Option<operations::Trace>,
    ended: std::sync::atomic::AtomicBool,
}

fn trace_stage(stage: Stage) -> TraceStage {
    match stage {
        Stage::Opening => TraceStage::Opening,
        Stage::Admitting => TraceStage::Admitting,
        Stage::CheckingInput => TraceStage::CheckingInput,
    }
}

fn trace_stage_name(name: &str) -> TraceStage {
    match name {
        "opening" => TraceStage::Opening,
        "admitting" => TraceStage::Admitting,
        "checking_input" => TraceStage::CheckingInput,
        _ => TraceStage::Working,
    }
}

fn trace_reason(reason: &str) -> TraceReason {
    match reason {
        "permission_denied" => TraceReason::PermissionDenied,
        "timeout" => TraceReason::Timeout,
        "disconnected" => TraceReason::Disconnected,
        "reconfigured" => TraceReason::Reconfigured,
        "engine_stopped" => TraceReason::EngineStopped,
        "format_changed" => TraceReason::FormatChanged,
        "input_unverified" => TraceReason::InputUnverified,
        "input_unavailable" => TraceReason::InputUnavailable,
        "worker_ended" => TraceReason::WorkerEnded,
        _ => TraceReason::Unknown,
    }
}

impl JobState {
    fn cancelled(&self) -> bool {
        self.flags.load(Ordering::Acquire) & CANCELLED != 0
    }

    fn revalidated(&self) -> bool {
        self.flags.load(Ordering::Acquire) & REVALIDATED != 0
    }

    fn mark_revalidated(&self) {
        // Publish success and cancel through the same atomic so that stopping
        // a job can take a final snapshot without racing a later publication.
        if self
            .flags
            .compare_exchange(0, REVALIDATED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && let Some(trace) = &self.trace
        {
            trace.stage(TraceStage::Revalidated, None, None);
        }
    }

    fn cancel(&self) -> bool {
        self.flags.fetch_or(CANCELLED, Ordering::AcqRel) & REVALIDATED != 0
    }

    fn stage(&self) -> Stage {
        self.meter
            .lock()
            .map_or(Stage::Opening, |meter| meter.stage)
    }

    fn enter(&self, stage: Stage, route: Option<String>) {
        if let Ok(mut meter) = self.meter.lock()
            && !self.cancelled()
        {
            let changed = meter.stage != stage;
            meter.stage = stage;
            meter.reading = route.map(|route| Reading {
                route,
                sample: Sample::Waiting,
            });
            drop(meter);
            if changed && let Some(trace) = &self.trace {
                trace.stage(trace_stage(stage), None, None);
            }
        }
    }

    fn finish(
        &self,
        outcome: TraceOutcome,
        stage: Option<TraceStage>,
        reason: Option<TraceReason>,
    ) {
        if let Some(trace) = &self.trace {
            if !self.ended.swap(true, Ordering::AcqRel) {
                trace.finished(outcome, stage, reason, None);
            }
        } else {
            self.ended.store(true, Ordering::Release);
        }
    }

    fn finish_end(&self, end: &End) {
        match &end.fault {
            Some(fault) => self.finish(
                TraceOutcome::Failed,
                Some(trace_stage_name(fault.stage)),
                Some(trace_reason(fault.reason)),
            ),
            None => self.finish(TraceOutcome::Completed, Some(TraceStage::Ready), None),
        }
    }

    fn finished(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    fn observe(&self, buffer: &AVAudioPCMBuffer) {
        let mut sample = Sample::Waiting;
        sample.observe(buffer, Instant::now());
        if matches!(sample, Sample::Peak { .. })
            && let Ok(mut meter) = self.meter.try_lock()
            && !self.cancelled()
            && let Some(reading) = &mut meter.reading
        {
            reading.sample = sample;
        }
    }

    fn stop(&self) -> (bool, Option<(Reading, Instant)>) {
        // Only short in-memory updates hold this lock. In particular, PCM
        // scanning and native input operations stay outside it. Cancellation
        // and the callback's final write are ordered by the same lock.
        let meter = self.meter.lock();
        let revalidated = self.cancel();
        let stopped_at = Instant::now();
        let reading = meter
            .ok()
            .and_then(|meter| meter.reading.clone())
            .map(|reading| (reading, stopped_at));
        (revalidated, reading)
    }
}

struct LevelTest {
    input: OpenInput,
    route: Route,
    until: Instant,
    startup_deadline: Instant,
    state: Arc<JobState>,
}

impl LevelTest {
    fn start(
        preferred: Option<&str>,
        state: Arc<JobState>,
        startup_deadline: Instant,
    ) -> Result<Self, End> {
        if Recorder::check_microphone().is_err() {
            return Err(End::fault(
                "opening",
                "permission_denied",
                "尚未获得麦克风权限，无法开始电平测试。",
            ));
        }
        let check = || check_startup(&state, startup_deadline);
        let initial = OpenInput::select(preferred, &check)
            .map_err(|error| End::startup("opening", error, startup_deadline))?;
        state.enter(Stage::Admitting, None);
        let verify = || {
            Recorder::check_microphone()?;
            check()
        };
        let (route, input, ()) = initial
            .admit(&verify, |route, input| {
                let accepting = state.clone();
                let callback = state.clone();
                let summary = route.summary();
                input.attach_consumer(
                    route,
                    &verify,
                    move || !accepting.cancelled(),
                    false,
                    || state.enter(Stage::CheckingInput, Some(summary)),
                    move |buffer, _, _| callback.observe(buffer),
                )
            })
            .map_err(|error| End::startup("admitting", error, startup_deadline))?;
        // Exercise stopping after the callback can run and before the first
        // worker status can be published.
        #[cfg(test)]
        if let Some(backend) = super::devices::fixture::current() {
            backend.after_first_frame_write();
        }
        Ok(Self {
            input,
            route,
            until: Instant::now() + DURATION,
            startup_deadline,
            state,
        })
    }

    fn status(&mut self, now: Instant) -> Result<Reading, End> {
        if now >= self.until {
            return Err(End {
                detail: "电平测试已结束。".into(),
                fault: None,
            });
        }
        let check_permission = || {
            Recorder::check_microphone().map_err(|_| {
                End::fault(
                    "checking_input",
                    "permission_denied",
                    "麦克风权限已撤回，电平测试已停止。",
                )
            })
        };
        check_permission()?;
        let health = self.input.check_health(&self.route, false);
        // The configuration notice can arrive after attach, or while the first
        // input readback blocks. Try the same one-shot startup revalidation
        // used before attach, with the original opening deadline.
        let health = if let Err(tap_failure) = self.input.check_tap() {
            let check = || check_startup(&self.state, self.startup_deadline);
            if check().is_ok() {
                match self
                    .input
                    .revalidate_startup(&self.route, &check, || check().is_ok())
                    .map_err(|error| End::startup("checking_input", error, self.startup_deadline))?
                {
                    StartupRevalidation::Resumed => {
                        self.state.mark_revalidated();
                        self.input.check_tap()
                    }
                    StartupRevalidation::Rejected(failure) => Err(failure),
                }
            } else {
                Err(tap_failure)
            }
        } else {
            health
        };
        check_permission()?;
        if let Err(failure) = health {
            let failure = match failure {
                InputHealth::TapInvalid | InputHealth::EngineStopped
                    if self.input.device_loss_observed(&self.route) =>
                {
                    InputHealth::DeviceDisconnected
                }
                failure => failure,
            };
            check_permission()?;
            let (reason, detail) = match failure {
                InputHealth::DeviceDisconnected => {
                    ("disconnected", "测试期间输入设备已断开，测试已停止。")
                }
                InputHealth::TapInvalid | InputHealth::InitialFrameExpired => {
                    ("reconfigured", "系统音频已重新配置，电平测试已停止。")
                }
                InputHealth::EngineStopped => {
                    ("engine_stopped", "音频引擎已停止，电平测试已结束。")
                }
                InputHealth::FormatChanged => {
                    ("format_changed", "输入格式已变化，电平测试已停止。")
                }
                InputHealth::DeviceUnverified => (
                    "input_unverified",
                    "无法确认测试所用的输入设备，电平测试已停止。",
                ),
            };
            return Err(End::fault("checking_input", reason, detail));
        }
        let reading = self
            .state
            .meter
            .lock()
            .ok()
            .and_then(|meter| meter.reading.clone());
        Ok(reading.unwrap_or_else(|| Reading {
            route: self.route.summary(),
            sample: Sample::Unavailable,
        }))
    }
}

fn check_startup(state: &JobState, deadline: Instant) -> Result<(), String> {
    if state.cancelled() || Instant::now() >= deadline {
        Err("麦克风测试准备已取消或超时。".into())
    } else {
        Ok(())
    }
}

pub(crate) struct Job {
    pub id: String,
    state: Arc<JobState>,
    status: Arc<Mutex<Option<(Instant, Reading)>>>,
    result: Receiver<End>,
    deadline: Instant,
    last_update: Option<Instant>,
    reservation: Option<Reservation>,
}

impl Job {
    #[cfg(test)]
    pub fn start(lane: &Lane, preferred: Option<String>) -> Result<Self, String> {
        Self::start_with_trace(lane, preferred, None)
    }

    pub(crate) fn start_with_trace(
        lane: &Lane,
        preferred: Option<String>,
        trace: Option<operations::Trace>,
    ) -> Result<Self, String> {
        let (done, result) = mpsc::sync_channel(1);
        let state = Arc::new(JobState {
            trace,
            ..JobState::default()
        });
        let status = Arc::new(Mutex::new(None));
        let snapshot = status.clone();
        let worker_state = state.clone();
        let deadline = Instant::now() + WAIT;
        let reservation = lane.spawn_inner(None, move || {
            let run = || {
                let mut input =
                    LevelTest::start(preferred.as_deref(), worker_state.clone(), deadline)?;
                while !worker_state.cancelled() {
                    let now = Instant::now();
                    let reading = objc2::rc::autoreleasepool(|_| input.status(now))?;
                    if let Ok(mut slot) = snapshot.lock()
                        && !worker_state.cancelled()
                    {
                        *slot = Some((now, reading));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(())
            };
            if let Err(end) = run() {
                let _ = done.send(end);
            }
        })?;
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            state,
            status,
            result,
            deadline,
            last_update: None,
            reservation: Some(reservation),
        })
    }

    pub fn startup_revalidated(&self) -> bool {
        self.state.revalidated()
    }

    pub fn stop(&self) -> (bool, Option<(Reading, Instant)>) {
        let result = self.state.stop();
        if !self.state.finished() {
            self.state.finish(
                TraceOutcome::Cancelled,
                Some(TraceStage::Stopping),
                Some(TraceReason::Cancelled),
            );
        }
        result
    }

    pub fn reading(&self) -> Option<Reading> {
        self.status
            .lock()
            .ok()?
            .as_ref()
            .map(|(_, reading)| reading.clone())
    }

    pub fn measuring(&self) -> bool {
        self.last_update.is_some()
    }

    pub fn status(&mut self, now: Instant) -> Result<Option<String>, End> {
        match self.result.try_recv() {
            Ok(end) => {
                self.state.finish_end(&end);
                return Err(end);
            }
            Err(TryRecvError::Disconnected) => {
                let end = End::fault(
                    self.state.stage().name(),
                    "worker_ended",
                    "麦克风测试已结束。",
                );
                self.state.finish_end(&end);
                return Err(end);
            }
            Err(TryRecvError::Empty) => {}
        }
        if let Ok(slot) = self.status.try_lock()
            && let Some((updated, reading)) = slot.as_ref()
        {
            self.deadline = *updated + WAIT;
            if now < self.deadline {
                self.last_update = Some(*updated);
                return Ok(Some(reading.detail(*updated)));
            }
        }
        if now >= self.deadline {
            let stage = self.state.stage();
            if matches!(stage, Stage::Opening)
                && let Some(reservation) = &self.reservation
            {
                // The opening call may still be blocked in the system. Stop
                // accepting this test and let the next operation use the slot;
                // the orphaned worker's late return cannot publish a reading or
                // clear a later reservation.
                self.state.cancel();
                reservation.release();
            }
            let end = End::fault(stage.name(), "timeout", "等待麦克风测试超时。");
            self.state.finish_end(&end);
            return Err(end);
        }
        Ok(None)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.state.cancel();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_status_keeps_a_reconfigured_input_when_the_route_is_still_valid() {
        use super::*;
        use crate::{audio::devices::fixture, storage::Storage};

        for preferred in [None, Some("fixture-1")] {
            let root = tempfile::tempdir().unwrap();
            let backend = fixture::Backend::new(Storage::at(root.path()));
            fixture::set_current(Some(backend.clone()));
            let mut test = LevelTest::start(
                preferred,
                Arc::new(JobState::default()),
                Instant::now() + WAIT,
            )
            .unwrap();
            assert_eq!(backend.counts(), (1, 1, 1, 0));
            if preferred.is_some() {
                backend.set_default(2);
            }
            backend.notify_engine_configuration();

            let first_status = test.status(Instant::now());
            assert!(first_status.is_ok(), "{preferred:?}: {first_status:?}");
            let reading = test.status(Instant::now()).unwrap();
            assert!(test.state.revalidated());
            assert!(reading.sample.text().contains("-18 dBFS"), "{reading:?}");
            let finished = test.status(test.until).unwrap_err();
            assert!(finished.fault.is_none());
            assert_eq!(finished.detail, "电平测试已结束。");
            drop(test);
            assert_eq!(backend.counts(), (1, 1, 1, 1));
            fixture::set_current(None);
        }
    }

    #[test]
    fn level_faults_distinguish_loss_permission_and_unverified_input() {
        use super::*;
        use crate::{audio::devices::fixture, storage::Storage};

        for (case, reason) in [
            ("disconnect", "disconnected"),
            ("disconnect_and_notice", "disconnected"),
            ("permission_and_notice", "permission_denied"),
            ("reused_uid", "input_unverified"),
            ("reused_uid_and_notice", "input_unverified"),
            ("new_default", "reconfigured"),
            ("default_notice", "reconfigured"),
            ("new_format", "format_changed"),
            ("repeated_notice", "reconfigured"),
            ("after_first_frame", "reconfigured"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let backend = fixture::Backend::new(Storage::at(root.path()));
            fixture::set_current(Some(backend.clone()));
            let mut test =
                LevelTest::start(None, Arc::new(JobState::default()), Instant::now() + WAIT)
                    .unwrap();
            match case {
                "disconnect" | "disconnect_and_notice" => backend.disconnect(1),
                "permission_and_notice" => backend.set_authorized(false),
                "reused_uid" | "reused_uid_and_notice" => backend.replace_device_uid(1),
                "new_default" => backend.set_default(2),
                "default_notice" => assert!(backend.notify_default_changed()),
                "new_format" => backend.set_first_input_rate(24_000),
                "repeated_notice" => backend.notify_engine_configuration(),
                "after_first_frame" => {
                    let reading = test.status(Instant::now()).unwrap();
                    assert!(reading.sample.text().contains("-18 dBFS"));
                }
                _ => unreachable!(),
            }
            if !matches!(case, "disconnect" | "reused_uid") {
                backend.notify_engine_configuration();
            }
            let end = test.status(Instant::now()).unwrap_err();
            let fault = end.fault.unwrap();
            assert_eq!(fault.stage, "checking_input", "{case}");
            assert_eq!(fault.reason, reason, "{case}");
            assert_eq!(end.detail.contains("设备已断开"), reason == "disconnected");
            drop(test);
            assert_eq!(backend.counts(), (1, 1, 1, 1));
            fixture::set_current(None);
        }
    }

    #[test]
    fn distinguishes_open_and_input_check_timeouts_without_changing_cli_receipts() {
        use super::*;

        let now = Instant::now();
        for (phase, stage, message, next_step) in [
            (Stage::Opening, "opening", "打开麦克风超时", "刷新设备"),
            (
                Stage::Admitting,
                "admitting",
                "接入麦克风采样超时",
                "其他应用",
            ),
            (
                Stage::CheckingInput,
                "checking_input",
                "检查输入超时",
                "系统输入电平",
            ),
        ] {
            let (_done, result) = mpsc::sync_channel(1);
            let mut job = Job {
                id: String::new(),
                state: Arc::default(),
                status: Arc::default(),
                result,
                deadline: now,
                last_update: None,
                reservation: None,
            };
            job.state.enter(phase, None);
            let end = job.status(now).unwrap_err();
            assert_eq!(end.detail, "等待麦克风测试超时。");
            let fault = end.fault.unwrap();
            assert_eq!(fault.stage, stage);
            assert_eq!(fault.reason, "timeout");
            assert!(fault.timeout_detail().unwrap().contains(message));
            assert!(fault.next_step().contains(next_step));
        }
    }

    #[test]
    fn opening_timeout_releases_the_lane_while_an_old_open_is_blocked() {
        use super::*;
        use crate::{audio::devices::fixture, storage::Storage};

        let root = tempfile::tempdir().unwrap();
        let backend = fixture::Backend::new(Storage::at(root.path()));
        let mut lane = Lane::default();
        lane.fixture = Some(backend.clone());
        let baseline = backend.references();
        let deadline = Instant::now() + WAIT;
        let wait = |condition: &dyn Fn() -> bool| {
            while !condition() {
                assert!(Instant::now() < deadline, "fixture deadline");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let resume_old = backend.block_next_open();
        let mut old = Job::start(&lane, None).unwrap();
        wait(&|| backend.counts().0 == 1);
        assert!(lane.busy());
        old.deadline = Instant::now();
        let end = old.status(Instant::now()).unwrap_err();
        let fault = end.fault.unwrap();
        assert_eq!((fault.stage, fault.reason), ("opening", "timeout"));
        assert!(fault.timeout_detail().unwrap().contains("打开麦克风超时"));
        assert!(!lane.busy());
        drop(old);

        let mut next = Job::start(&lane, None).unwrap();
        while next.status(Instant::now()).unwrap().is_none() {
            assert!(Instant::now() < deadline, "fixture deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lane.busy());
        assert_eq!(backend.counts().0, 2);
        let next_and_blocked = backend.references();
        resume_old.send(true).unwrap();
        wait(&|| backend.references() < next_and_blocked);
        assert!(
            lane.busy(),
            "late old return must not clear the next reservation"
        );
        assert!(next.status(Instant::now()).unwrap().is_some());

        next.stop();
        drop(next);
        wait(&|| !lane.busy());
        wait(&|| backend.references() <= baseline);
        assert_eq!(backend.counts().2, 1);
        assert_eq!(backend.counts().3, 1);
    }

    #[test]
    fn reports_direct_peak_distinguishing_silence_no_frames_and_stale_readings() {
        use super::*;

        let now = Instant::now();
        let (_, buffer) = super::super::tests::synthetic_buffer(48_000., 2, 8);
        let mut level = Sample::default();
        assert_eq!(level.text(), "峰值：等待有效采样…");
        unsafe {
            let data = buffer.floatChannelData();
            assert!(!data.is_null());
            for n in 0..2 {
                std::slice::from_raw_parts_mut((*data.add(n)).as_ptr(), 8).fill(0.0);
            }
        }
        level.observe(&buffer, now);
        assert_eq!(level.text(), "峰值：静音（已收到采样）");
        // A louder value on the second channel must not be hidden by mixing.
        unsafe {
            *(*buffer.floatChannelData().add(1)).as_ptr().add(4) = -0.5;
        }
        level.observe(&buffer, now);
        assert_eq!(level.text(), "峰值：-6 dBFS");
        assert_eq!(
            level.detail(now + STALE + Duration::from_millis(1)),
            "峰值：等待有效采样…"
        );
    }
}
