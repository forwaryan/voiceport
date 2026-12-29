//! One native audio operation at a time. AppKit owns only commands and plain
//! replies. A blocked framework call normally keeps the slot until native
//! teardown ends; an opening timeout, cancel or stop abandons the slot so the
//! next operation can start while the orphaned worker's late return is ignored.
use super::{
    CaptureMeter, EventSender, InputSignal, Recorder, Recovery,
    capture_trace::{self, Outcome, Stage, Trace},
    devices,
};
use crate::{local_audio, storage::Recording};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};

pub(crate) const WAIT: Duration = Duration::from_secs(5);
const AUDIO_POLL: Duration = Duration::from_millis(100);
pub(crate) const AUDIO_BUSY: &str =
    "系统音频仍在处理，暂不能打开麦克风。若一直无法恢复，请退出并重新打开 VoicePort。";
pub(crate) const START_TIMEOUT: &str = "等待麦克风超时，本轮未开始录音。";
pub(crate) const RECOVERY_TIMEOUT: &str = "等待麦克风恢复超时，本轮音频未提交转写。";
pub(crate) const STOP_TIMEOUT: &str = "等待麦克风停止超时，本轮音频未提交转写。";
const CANCELLED: &str = "本轮音频操作已取消。";

#[derive(Default)]
pub(crate) struct Lane {
    reserved: Arc<AtomicBool>,
    #[cfg(debug_assertions)]
    pub(crate) fixture: Option<devices::fixture::Backend>,
}

#[derive(Clone)]
pub(super) struct Reservation(Arc<ReservationState>);
struct ReservationState {
    reserved: Arc<AtomicBool>,
    trace: Option<Trace>,
    released: AtomicBool,
}
impl Reservation {
    pub(super) fn release(&self) {
        if self.0.released.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(trace) = &self.0.trace {
            trace.release(&self.0.reserved);
        } else {
            self.0.reserved.store(false, Ordering::Release);
        }
    }
}
struct ReservationGuard(Reservation);
impl Drop for ReservationGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl Lane {
    pub fn busy(&self) -> bool {
        self.reserved.load(Ordering::Acquire)
    }

    pub fn microphone_authorized(&self) -> bool {
        #[cfg(debug_assertions)]
        if let Some(fixture) = &self.fixture {
            return fixture.authorized();
        }
        Recorder::check_microphone().is_ok()
    }

    pub(super) fn spawn(&self, run: impl FnOnce() + Send + 'static) -> Result<(), String> {
        self.spawn_inner(None, run).map(|_| ())
    }

    pub(super) fn spawn_inner(
        &self,
        trace: Option<Trace>,
        run: impl FnOnce() + Send + 'static,
    ) -> Result<Reservation, String> {
        if self.reserved.swap(true, Ordering::AcqRel) {
            return Err(AUDIO_BUSY.into());
        }
        if let Some(trace) = &trace {
            trace.reserve();
        }
        let reservation = Reservation(Arc::new(ReservationState {
            reserved: self.reserved.clone(),
            trace,
            released: AtomicBool::new(false),
        }));
        // The worker owns its guard; the caller receives a handle that can
        // release the slot early without clearing a later reservation.
        let guard = ReservationGuard(reservation.clone());
        let worker_trace = reservation.0.trace.clone();
        #[cfg(debug_assertions)]
        let fixture = self.fixture.clone();
        std::thread::Builder::new()
            .name("voiceport-audio".into())
            .spawn(move || {
                let _guard = guard;
                #[cfg(debug_assertions)]
                devices::fixture::set_current(fixture);
                if let Some(trace) = &worker_trace {
                    trace.set_current();
                }
                objc2::rc::autoreleasepool(|_| {
                    run();
                    if let Some(trace) = &worker_trace {
                        trace.set_stage(Stage::Releasing);
                    }
                });
            })
            .map(|_| reservation) // Dropping the handle never joins the native thread.
            .map_err(|_| "无法启动音频线程，请重试。".into())
    }

    pub fn inventory(&self) -> Result<Inventory, String> {
        self.query(devices::inputs)
    }

    pub fn input_snapshot(&self) -> Result<Inventory<InputSnapshot>, String> {
        self.query(|| {
            Ok(InputSnapshot {
                observed: Instant::now(),
                devices: devices::inputs(),
                system: devices::system_input_preview(),
                permission: Recorder::microphone_permission_status(),
            })
        })
    }

    fn query<T: Send + 'static>(
        &self,
        read: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<Inventory<T>, String> {
        let deadline = Instant::now() + WAIT;
        let (tx, result) = mpsc::sync_channel(1);
        self.spawn(move || {
            let _ = tx.send(read());
        })?;
        Ok(Inventory { result, deadline })
    }
}

/// Observations for the input-device page. Never used by capture or test admission.
pub(crate) struct InputSnapshot {
    pub observed: Instant,
    pub devices: Result<Vec<devices::Device>, String>,
    pub system: Result<devices::Device, String>,
    pub permission: &'static str,
}

pub(crate) struct Inventory<T = Vec<devices::Device>> {
    result: Receiver<Result<T, String>>,
    deadline: Instant,
}

impl<T> Inventory<T> {
    pub fn poll(&self) -> Option<Result<T, String>> {
        if Instant::now() >= self.deadline {
            return Some(Err("等待读取系统音频设备超时。".into()));
        }
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("音频设备读取已结束。".into())),
        }
    }
}

pub(crate) struct Start {
    pub mute_key: Option<crate::shortcut::Shortcut>,
    pub generation: u64,
    pub events: EventSender,
    pub speech: bool,
    pub language: String,
    pub preferred_uid: Option<String>,
    pub local: Option<local_audio::Input>,
}

pub(crate) enum Reply {
    Prepared,
    Started {
        preview: bool,
        lease: Arc<Recording>,
        route: String,
        initial_frames: Option<super::InitialFrames>,
        meter: Option<CaptureMeter>,
    },
    Recovering,
    Route {
        route: String,
        meter: Option<CaptureMeter>,
    },
    Stopped {
        result: Result<(), String>,
        diagnostics: Option<super::CaptureDiagnostics>,
    },
    Interrupted {
        reason: String,
        diagnostics: Option<super::CaptureDiagnostics>,
    },
    Failed(String),
}

enum Command {
    Commit,
    Stop,
}

// Stop immediately closes tap admission while preserving the admitted audio
// for finalization. Cancel closes it without producing a usable recording.
#[derive(Clone, Default)]
pub(super) struct Activity {
    state: Arc<AtomicU8>,
    pub(super) mute: super::HoldMute,
}
impl Activity {
    const ACCEPTING: u8 = 0;
    const STOPPING: u8 = 1;
    const CANCELLED: u8 = 2;
    const INTERRUPTED: u8 = 3;

    fn close_interrupted(&self) -> Result<(), String> {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state != Self::CANCELLED).then_some(Self::INTERRUPTED)
            })
            .map(|_| ())
            .map_err(|_| CANCELLED.into())
    }

    pub fn accepting(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::ACCEPTING
    }

    fn stopping(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::STOPPING
    }

    fn cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::CANCELLED
    }
}

pub(crate) struct Capture {
    pub generation: u64,
    pub deadline: Instant,
    pub replies: Receiver<Reply>,
    pub initial_frames: Option<super::InitialFrames>,
    pub meter: Option<CaptureMeter>,
    commands: SyncSender<Command>,
    activity: Activity,
    // Only a validated Stop or interrupted reply can transfer this path.
    pending_recording: Arc<Mutex<Option<Arc<Recording>>>>,
    checking: Arc<AtomicU64>,
    input_lost: Arc<AtomicBool>,
    reservation: Reservation,
    abandon: bool,
    opening: bool,
}

impl Capture {
    pub fn begin(lane: &Lane, trace: Trace, start: Start) -> Result<Self, String> {
        trace.set_stage(Stage::Opening);
        let (commands, command_rx) = mpsc::sync_channel(1);
        let (reply_tx, replies) = mpsc::channel();
        let activity = Activity::default();
        // The tap can run before the main thread observes Reply::Started.
        if let Some(key) = start.mute_key {
            activity.mute.arm(key);
        }
        let pending_recording = Arc::new(Mutex::new(None));
        let checking = Arc::new(AtomicU64::new(0));
        let input_lost = Arc::new(AtomicBool::new(false));
        let generation = start.generation;
        let deadline = Instant::now() + WAIT;
        let worker = Worker {
            commands: command_rx,
            replies: reply_tx,
            activity: activity.clone(),
            checking: checking.clone(),
            input_lost: input_lost.clone(),
        };
        let worker_recording = pending_recording.clone();
        let reservation = lane.spawn_inner(Some(trace.clone()), move || {
            if let Err(error) = worker.run(start, deadline, &worker_recording, &trace)
                && !worker.activity.cancelled()
            {
                let outcome = if matches!(error.as_str(), START_TIMEOUT | RECOVERY_TIMEOUT) {
                    Outcome::Timeout
                } else {
                    Outcome::Failed
                };
                trace.worker_failed(None, outcome);
                let _ = worker.replies.send(Reply::Failed(error));
            }
        })?;
        Ok(Self {
            generation,
            deadline,
            replies,
            initial_frames: None,
            meter: None,
            commands,
            activity,
            pending_recording,
            checking,
            input_lost,
            reservation,
            abandon: false,
            opening: true,
        })
    }

    /// The opening deadline expired while the worker may still be blocked in a
    /// native call. Cancel its activity now and release the shared slot when the
    /// Controller drops this capture, so a late return cannot affect later work.
    pub fn abandon(&mut self) {
        self.abandon = true;
        self.activity
            .state
            .store(Activity::CANCELLED, Ordering::Release);
    }

    pub fn opening(&self) -> bool {
        self.opening
    }

    pub fn mark_started(&mut self) {
        self.opening = false;
    }

    pub fn commit(&self) -> Result<(), String> {
        self.commands
            .try_send(Command::Commit)
            .map_err(|_| "麦克风准备已结束，请重新开始。".into())
    }

    pub fn stop(&self) -> Result<(), String> {
        match self.activity.state.compare_exchange(
            Activity::ACCEPTING,
            Activity::STOPPING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {}
            Err(Activity::INTERRUPTED) => return Ok(()), // Consume the single pending terminal reply.
            Err(_) => return Err(CANCELLED.into()),
        }
        match self.commands.try_send(Command::Stop) {
            Ok(()) => Ok(()),
            Err(_) if self.activity.state.load(Ordering::Acquire) == Activity::INTERRUPTED => {
                Ok(())
            }
            Err(_) => Err("录音线程已结束，请重新开始。".into()),
        }
    }

    pub fn take_finalized(&self) -> Result<Arc<Recording>, String> {
        self.pending_recording
            .lock()
            .expect("capture recording custody")
            .take()
            .ok_or_else(|| "录音已不可用。".into())
    }

    pub fn input_lost(&self) -> bool {
        self.input_lost.load(Ordering::Acquire)
    }

    pub fn checking(&self) -> Option<u64> {
        let check = self.checking.load(Ordering::Acquire);
        (check % 2 == 1).then_some(check)
    }

    pub fn waiting_for_first_frame(&self) -> bool {
        self.initial_frames
            .as_ref()
            .is_some_and(|frames| !frames.received())
    }

    pub fn expire_first_frame(&self, now: Instant) -> bool {
        if self
            .initial_frames
            .as_ref()
            .is_some_and(|frames| frames.expire(now))
        {
            // Revoke the session before reporting. Do not let a worker try to
            // recover a tap that the Controller just expired.
            self.activity
                .state
                .store(Activity::CANCELLED, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn take_first_frame(&self) -> bool {
        self.initial_frames
            .as_ref()
            .is_some_and(|frames| frames.take() && self.activity.accepting() && !self.input_lost())
    }

    pub(crate) fn hold_mute(&self) -> Option<super::HoldMute> {
        self.activity
            .accepting()
            .then(|| self.activity.mute.clone())
    }

    pub fn level(&self) -> Option<u8> {
        if !self.activity.accepting()
            || self.input_lost()
            || self.activity.mute.state() != super::MuteState::Open
        {
            return None;
        }
        self.meter.as_ref()?.read()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.activity
            .state
            .store(Activity::CANCELLED, Ordering::Release);
        let recording = self
            .pending_recording
            .lock()
            .expect("capture recording custody")
            .take();
        if let Some(recording) = recording
            && let Err(error) = recording.discard_unfinished()
        {
            eprintln!("无法撤销未完成的录音缓存：{error}");
        }
        if self.abandon {
            self.reservation.release();
        }
    }
}

struct Worker {
    commands: Receiver<Command>,
    replies: mpsc::Sender<Reply>,
    activity: Activity,
    checking: Arc<AtomicU64>,
    input_lost: Arc<AtomicBool>,
}

impl Worker {
    fn finish_interruption(
        &self,
        mut recorder: Recorder,
        reason: String,
        deadline: Instant,
    ) -> Result<(), String> {
        self.activity.close_interrupted()?;
        let result = objc2::rc::autoreleasepool(|_| recorder.finalize_interrupted());
        let diagnostics = recorder.capture_diagnostics();
        drop(recorder);
        if self.activity.cancelled() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(RECOVERY_TIMEOUT.into());
        }
        result.map_err(|error| format!("{reason} {error} 请重新开始。"))?;
        self.replies
            .send(Reply::Interrupted {
                reason,
                diagnostics,
            })
            .map_err(|_| CANCELLED.into())
    }

    fn check(&self, deadline: Instant, trace: &Trace) -> Result<(), String> {
        if !self.activity.accepting() {
            Err(CANCELLED.into())
        } else if Instant::now() >= deadline {
            // Record the timeout while the native stage scope is still active,
            // before this worker can enter its release path.
            trace.failure(None, Outcome::Timeout);
            Err(START_TIMEOUT.into())
        } else {
            Ok(())
        }
    }

    fn run(
        &self,
        start: Start,
        deadline: Instant,
        pending_recording: &Mutex<Option<Arc<Recording>>>,
        trace: &Trace,
    ) -> Result<(), String> {
        let push = |reply| self.replies.send(reply).map_err(|_| CANCELLED.to_owned());
        let check = || self.check(deadline, trace);
        check()?;
        let timer = super::StageTimer::start(Instant::now);
        let input = objc2::rc::autoreleasepool(|_| {
            Recorder::prepare_input(start.preferred_uid.as_deref(), &check)
        })?;
        capture_trace::clear_system_error();
        trace.set_stage(Stage::Starting);
        let commit = || {
            push(Reply::Prepared)?;
            match self
                .commands
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Command::Commit) => check(),
                Err(RecvTimeoutError::Timeout) => {
                    trace.failure(None, Outcome::Timeout);
                    Err(START_TIMEOUT.into())
                }
                _ => Err(CANCELLED.into()),
            }
        };
        let preferred_uid = start.preferred_uid.clone();
        let mut recorder = Recorder::new();
        let preview = objc2::rc::autoreleasepool(|_| {
            recorder.start_prepared(
                super::PreparedCapture {
                    input,
                    started: timer,
                },
                start,
                self.activity.clone(),
                &check,
                commit,
                || {
                    let store = super::capture_storage().map_err(|error| error.to_string())?;
                    // The slot covers only local cache creation and registration.
                    // Quit can wait for those syscalls without waiting for AVFoundation.
                    let mut pending = pending_recording.lock().expect("capture recording custody");
                    check()?;
                    let recording = Arc::new(store.create_recording().map_err(|e| e.to_string())?);
                    *pending = Some(recording.clone());
                    Ok(recording)
                },
            )
        })?;
        capture_trace::clear_system_error();
        trace.set_stage(Stage::FirstFrame);
        push(Reply::Started {
            preview,
            lease: recorder.lease().expect("started recorder owns its lease"),
            route: recorder.route().unwrap().summary(),
            initial_frames: recorder.initial_frames(),
            meter: recorder.meter(),
        })?;
        loop {
            match self.commands.recv_timeout(AUDIO_POLL) {
                Ok(Command::Stop) if !self.activity.cancelled() => {
                    capture_trace::clear_system_error();
                    trace.set_stage(Stage::Stopping);
                    let deadline = Instant::now() + WAIT;
                    let loss = objc2::rc::autoreleasepool(|_| recorder.interrupted_at_stop());
                    if loss.is_some() {
                        self.input_lost.store(true, Ordering::Release);
                    }
                    if loss == Some(true) {
                        return self.finish_interruption(
                            recorder,
                            "麦克风在结束录音前已断开。".into(),
                            deadline,
                        );
                    }
                    let result = if loss.is_some() {
                        Err("无法确认结束录音时的麦克风；未转写本轮音频，请重新开始。".into())
                    } else {
                        objc2::rc::autoreleasepool(|_| recorder.finalize_capture()).map(|_| ())
                    };
                    let diagnostics = recorder.capture_diagnostics();
                    drop(recorder);
                    if self.activity.cancelled() {
                        return Ok(());
                    }
                    if result.is_err() {
                        let stage = if diagnostics.is_some_and(|d| {
                            matches!(d.signal, InputSignal::NoCallbacks | InputSignal::NoFrames)
                        }) {
                            Stage::FirstFrame
                        } else {
                            Stage::Stopping
                        };
                        trace.worker_failed(Some(stage), Outcome::Failed);
                    }
                    return push(Reply::Stopped {
                        result,
                        diagnostics,
                    });
                }
                Err(RecvTimeoutError::Timeout) => {}
                _ => return Ok(()),
            }
            if self.activity.cancelled() {
                return Ok(());
            }
            if self.activity.stopping() {
                continue;
            }
            trace.set_stage(Stage::CheckingInput);
            self.checking.fetch_add(1, Ordering::Release);
            let deadline = Instant::now() + WAIT;
            let recover = || {
                if self.activity.cancelled() {
                    Err(CANCELLED.into())
                } else if Instant::now() >= deadline {
                    Err(RECOVERY_TIMEOUT.into())
                } else {
                    Ok(())
                }
            };
            let recovered = objc2::rc::autoreleasepool(|_| {
                recorder.recover_input(
                    preferred_uid.as_deref(),
                    &recover,
                    || {
                        trace.set_stage(Stage::Recovering);
                        self.input_lost.store(true, Ordering::Release);
                        push(Reply::Recovering)
                    },
                    || self.activity.stopping(),
                )
            });
            recover()?;
            match recovered? {
                Recovery::Unchanged => {}
                Recovery::Recovered => {
                    // Admission succeeded before Stop. Its command finalizes
                    // the verified capture in the next iteration.
                    self.input_lost.store(false, Ordering::Release);
                    push(Reply::Route {
                        route: recorder.route().unwrap().summary(),
                        meter: recorder.meter(),
                    })?;
                }
                Recovery::Interrupted(reason) => {
                    return self.finish_interruption(recorder, reason, deadline);
                }
            }
            capture_trace::clear_system_error();
            let awaiting_frame = recorder
                .initial_frames()
                .is_some_and(|frames| !frames.received());
            trace.set_stage(if awaiting_frame {
                Stage::FirstFrame
            } else {
                Stage::Recording
            });
            self.checking.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    #[test]
    fn mute_stop_during_device_check_rejects_late_release_and_queued_pcm() {
        use super::*;
        use crate::hotkey::Stroke;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let backend =
            devices::fixture::Backend::new(crate::storage::Storage::at(root.join("capture")));
        backend.set_samples(960, 0.01);
        let lane = Lane {
            fixture: Some(backend.clone()),
            ..Lane::default()
        };
        let (local, incoming) = local_audio::channel();
        let capture = Capture::begin(
            &lane,
            Trace::new(1, capture_trace::Origin::Other, None),
            Start {
                mute_key: Some(crate::shortcut::Shortcut::REPASTE),
                generation: 1,
                events: mpsc::channel().0,
                speech: false,
                language: "en".into(),
                preferred_uid: None,
                local: Some(local),
            },
        )
        .unwrap();
        assert!(capture.hold_mute().unwrap().is_armed());
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Prepared
        ));
        capture.commit().unwrap();
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Started { .. }
        ));
        let (resume, entered) = backend.block_next_matches();
        entered.recv_timeout(WAIT).unwrap();
        let mute = capture.hold_mute().unwrap();
        let stroke = Stroke::fixture_stroke(1);
        mute.simulate_keyboard_idle(f64::MAX);
        mute.listener_ready();
        backend.deliver_pcm(48_000., 960, 0.01);
        mute.press(stroke);
        backend.deliver_pcm(48_000., 960, 0.85);
        capture.stop().unwrap();
        assert!(capture.hold_mute().is_none());
        mute.release(stroke);
        backend.deliver_pcm(48_000., 960, 0.85);
        resume.send(()).unwrap();
        let Reply::Stopped {
            result,
            diagnostics,
        } = capture.replies.recv_timeout(WAIT).unwrap()
        else {
            panic!("stop must finalize the same capture");
        };
        result.unwrap();
        let frames = diagnostics.unwrap().observed_frames.unwrap();
        let samples: Vec<_> = incoming
            .receiver
            .try_iter()
            .flat_map(|packet| packet.samples)
            .collect();
        assert_eq!(samples.len() as u64, frames);
        assert!(samples.len() >= 960);
        assert!(samples.iter().all(|sample| sample.abs() < 0.05));
        let recording = capture.take_finalized().unwrap();
        super::super::read_pcm(recording.path(), |packet| {
            assert!(packet.samples.iter().all(|sample| sample.abs() < 0.05));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn status_overlay_meter_follows_pcm_during_a_blocked_device_check() {
        use super::*;

        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let backend =
            devices::fixture::Backend::new(crate::storage::Storage::at(root.join("capture")));
        let lane = Lane {
            fixture: Some(backend.clone()),
            ..Lane::default()
        };
        let mut capture = Capture::begin(
            &lane,
            Trace::new(1, capture_trace::Origin::Other, None),
            Start {
                mute_key: None,
                generation: 1,
                events: mpsc::channel().0,
                speech: false,
                language: "en".into(),
                preferred_uid: None,
                local: None,
            },
        )
        .unwrap();
        assert_eq!(capture.level(), None);
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Prepared
        ));
        capture.commit().unwrap();
        let Reply::Started { meter, .. } = capture.replies.recv_timeout(WAIT).unwrap() else {
            panic!("missing initial recording");
        };
        capture.meter = meter;
        let deadline = Instant::now() + WAIT;
        while capture.level().is_none_or(|level| level == 0) {
            assert!(Instant::now() < deadline, "no live PCM before the stall");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (resume, entered) = backend.block_next_matches();
        entered.recv_timeout(WAIT).unwrap();
        assert!(capture.checking().is_some());
        // A worker can be waiting in HAL while the actual tap keeps delivering,
        // or while the device produces no frames at all.
        std::thread::sleep(Duration::from_millis(320));
        let no_frames = capture.level();
        let mut levels = Vec::new();
        // Replay already captured blocks while the device check is blocked.
        // The meter depends on sample counts, not 90 real-time capture waits.
        for rms in [0.0, 0.009, 0.018, 0.045, 0.22, 0.0] {
            for _ in 0..15 {
                backend.deliver_pcm_at(48_000.0, 960, rms, devices::audio_host_time());
            }
            levels.push(capture.level());
        }
        resume.send(()).unwrap();
        capture.stop().unwrap();
        assert_eq!(capture.level(), None);
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Stopped { result: Ok(()), .. }
        ));
        let recording = capture.take_finalized().unwrap();
        super::super::validate_fragment_signal(recording.path()).unwrap();
        assert_eq!(
            (no_frames, levels),
            (
                None,
                vec![Some(0), Some(1), Some(2), Some(3), Some(4), Some(0)]
            )
        );
    }

    #[test]
    fn replacement_start_rejection_preserves_verified_audible_fragment_without_retry() {
        use super::*;
        use objc2_core_audio::kAudioHardwareIllegalOperationError as REJECTED;

        let mut failures = Vec::new();
        for preferred_uid in [None, Some("fixture-1")] {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path().canonicalize().unwrap();
            let backend =
                devices::fixture::Backend::new(crate::storage::Storage::at(root.join("capture")));
            let lane = Lane {
                fixture: Some(backend.clone()),
                ..Lane::default()
            };
            let deadline = Instant::now() + WAIT;
            let wait = |condition: &dyn Fn() -> bool| {
                while !condition() {
                    assert!(
                        Instant::now() < deadline,
                        "fixture deadline: {preferred_uid:?}"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let mut capture = Capture::begin(
                &lane,
                Trace::new(1, capture_trace::Origin::Other, None),
                Start {
                    mute_key: None,
                    generation: 1,
                    events: mpsc::channel().0,
                    speech: false,
                    language: "en".into(),
                    preferred_uid: preferred_uid.map(str::to_owned),
                    local: None,
                },
            )
            .unwrap();
            let next = || capture.replies.recv_timeout(WAIT).unwrap();
            assert!(matches!(next(), Reply::Prepared));
            capture.commit().unwrap();
            let Reply::Started { lease, meter, .. } = next() else {
                panic!("missing initial recording")
            };
            capture.meter = meter;
            let original = lease.path().to_owned();
            drop(lease);
            // Each completed synthetic health check has delivered a PCM block.
            wait(&|| capture.checking.load(Ordering::Acquire) >= 8);
            assert!(capture.level().is_some_and(|level| level > 0));
            assert!(original.is_file());
            backend.reject_next_engine_start(REJECTED);
            backend.set_default(2);
            backend.disconnect(1);
            assert!(matches!(next(), Reply::Recovering));
            let terminal = next();
            wait(&|| !lane.busy());
            assert_eq!(backend.counts(), (2, 2, 1, 2), "{preferred_uid:?}");
            match terminal {
                Reply::Interrupted {
                    diagnostics: Some(diagnostics),
                    ..
                } => {
                    assert_eq!(diagnostics.signal, super::super::InputSignal::Signal);
                    let fragment = capture.take_finalized().unwrap();
                    assert_eq!(fragment.path(), original);
                    super::super::validate_fragment_signal(fragment.path()).unwrap();
                    assert!(capture.take_finalized().is_err());
                    drop(fragment);
                    assert!(!original.exists());
                }
                Reply::Failed(error) => {
                    drop(capture);
                    assert!(!original.exists());
                    failures.push(format!(
                        "lost verified fragment for {preferred_uid:?}: {error}"
                    ));
                }
                _ => panic!("unexpected recovery reply for {preferred_uid:?}"),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn starting_failure_is_recorded_before_release_even_with_a_delayed_reader() {
        use super::*;
        use crate::audio::capture_trace::{Journal, Origin};
        use std::{fs, os::unix::fs::PermissionsExt};

        let folder = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let root = folder.path().canonicalize().unwrap();
        let backend =
            devices::fixture::Backend::new(crate::storage::Storage::at(root.join("capture")));
        let journal = Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
        let trace = Trace::new(7, Origin::Shortcut, Some(journal.clone()));
        let lane = Lane {
            fixture: Some(backend.clone()),
            ..Lane::default()
        };
        let capture = Capture::begin(
            &lane,
            trace.clone(),
            Start {
                mute_key: None,
                generation: 7,
                events: mpsc::channel().0,
                speech: false,
                language: "en".into(),
                preferred_uid: None,
                local: None,
            },
        )
        .unwrap();
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Prepared
        ));
        assert!(backend.notify_default_changed());
        capture.commit().unwrap();
        let deadline = Instant::now() + WAIT;
        while lane.busy() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Failed(_)
        ));
        let fault = trace.failure(None, Outcome::Failed);
        assert_eq!(
            (fault.stage, fault.outcome),
            (Stage::Starting, Outcome::Failed)
        );
        let rows: Vec<serde_json::Value> = fs::read_to_string(journal.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        let progress = &rows[0]["startup"];
        assert_eq!(progress["selection"], "default");
        assert!(progress["selected_ms"].as_u64() <= progress["node_ready_ms"].as_u64());
        assert!(progress["node_ready_ms"].as_u64() <= progress["engine_ready_ms"].as_u64());
        assert!(progress["engine_ready_ms"].is_u64());
        assert!(progress["attached_ms"].is_null());
        assert!(progress["first_frame_ms"].is_null());
        for row in &rows {
            assert_eq!(row["attempt"], trace.operation().id().to_string());
            assert_eq!(row["generation"], 7);
        }
        assert_eq!(rows[0]["event"], "failure");
        assert_eq!(rows[0]["lane_held"], true);
        assert_eq!(rows[1]["event"], "released");
        assert_eq!(rows[1]["lane_held"], false);
        assert!(rows[1]["elapsed_ms"].as_u64() >= rows[0]["elapsed_ms"].as_u64());
        assert_eq!(backend.counts(), (1, 1, 0, 1));
    }

    #[test]
    fn worker_self_timeout_records_input_node_before_release() {
        use super::*;
        use crate::audio::capture_trace::{Journal, Origin};
        use std::{fs, os::unix::fs::PermissionsExt};

        let folder = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let root = folder.path().canonicalize().unwrap();
        let backend =
            devices::fixture::Backend::new(crate::storage::Storage::at(root.join("capture")));
        let journal = Journal::for_socket(&root.join("control.sock"));
        let trace = Trace::new(7, Origin::Shortcut, Some(journal.clone()));
        let lane = Lane {
            fixture: Some(backend.clone()),
            ..Lane::default()
        };
        let baseline = backend.references();
        let resume = backend.block_next_open();
        let capture = Capture::begin(
            &lane,
            trace.clone(),
            Start {
                mute_key: None,
                generation: 7,
                events: mpsc::channel().0,
                speech: false,
                language: "en".into(),
                preferred_uid: None,
                local: None,
            },
        )
        .unwrap();
        let deadline = Instant::now() + WAIT;
        while backend.counts().0 == 0 {
            assert!(Instant::now() < deadline, "fixture did not block in open");
            std::thread::sleep(Duration::from_millis(5));
        }
        while Instant::now() < capture.deadline + Duration::from_millis(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        resume.send(true).unwrap();
        assert!(matches!(
            capture.replies.recv_timeout(WAIT).unwrap(),
            Reply::Failed(error) if error == START_TIMEOUT
        ));
        let exit_deadline = Instant::now() + WAIT;
        while backend.references() > baseline {
            assert!(
                Instant::now() < exit_deadline,
                "worker did not exit after timeout"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let snapshot = trace.snapshot();
        assert!(!snapshot.lane_held);
        assert_eq!(snapshot.stage, Stage::Released);
        let fault = snapshot.fault.expect("self timeout must record a fault");
        assert_eq!(
            (fault.stage, fault.outcome),
            (Stage::InputNode, Outcome::Timeout)
        );
        assert!(fault.message.contains("等待输入节点超时"));
        let rows: Vec<serde_json::Value> = fs::read_to_string(journal.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        let progress = &rows[0]["startup"];
        assert_eq!(progress["selection"], "default");
        assert!(progress["selected_ms"].is_u64());
        assert!(progress["node_ready_ms"].is_null());
        assert!(progress["engine_ready_ms"].is_null());
        assert!(progress["attached_ms"].is_null());
        assert!(progress["first_frame_ms"].is_null());
        for (row, event, stage, held) in [
            (&rows[0], "failure", "input_node", true),
            (&rows[1], "released", "released", false),
        ] {
            assert_eq!(row["event"], event);
            assert_eq!(row["stage"], stage);
            assert_eq!(row["lane_held"], held);
            assert_eq!(row["attempt"], snapshot.attempt.to_string());
        }
        assert_eq!(rows[0]["outcome"], "timeout");
        assert_eq!(rows[1]["outcome"], "timeout");
        assert!(rows[1]["elapsed_ms"].as_u64() >= rows[0]["elapsed_ms"].as_u64());
        assert_eq!(backend.counts(), (1, 0, 0, 0));
        drop(capture);
        assert_eq!(
            fs::read_to_string(journal.path()).unwrap().lines().count(),
            2
        );
    }
}
