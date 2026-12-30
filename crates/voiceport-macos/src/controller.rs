//! Main-thread orchestration; cleanup confirmation gates recording release and admission.
use crate::{
    audio::{
        AudioEvent, Recorder,
        capture_trace::{
            self, Origin, Outcome as AudioOutcome, Stage as AudioStage, Trace as AudioTrace,
        },
        diagnostics::{CaptureDiagnostics, InputSignal, StageTimer, StageTimings},
        worker::{self as audio, Capture, Reply as CaptureReply},
    },
    delivery::{Delivery, model::ApplicationTarget},
    dictation_app_rules::AppRuleSelection,
    dictation_output::OutputPipeline,
    dictation_workflows::Workflows,
    lifecycle::{Lifecycle, Phase},
    local_audio::Incoming,
    local_models::{CHATGPT, Catalog, SessionSource},
    local_runtime::AppModelAssets,
    plugin_process::{CLEANUP_WARNING, Custody, Failure},
    storage::Recording,
};
#[path = "controller/dictation_result.rs"]
mod dictation_result;
pub(crate) use dictation_result::FailedAppRule;
use dictation_result::{
    FailedAppBinding, FailedAppModel, FailedAppPreparation, GuiResultContext, RetainedGuiResult,
};
#[cfg(test)]
#[path = "controller/dictation_workflow_tests.rs"]
mod dictation_workflow_tests;
#[path = "controller/latest_output.rs"]
mod latest_output;
#[path = "controller/recent_dictations.rs"]
pub(crate) mod recent_dictations;
use latest_output::LatestOutput;
#[path = "controller/operation_trace.rs"]
mod operation_trace;
use operation_trace::GuiTraces;
#[path = "controller/failed_retry.rs"]
pub(crate) mod failed_retry;

use std::sync::Mutex;
use std::{
    path::Path,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError},
    },
    time::{Duration, Instant},
};
type PartialSlot = Arc<Mutex<Option<(u64, String)>>>;
use voiceport_control::{
    CaptureSignal, CaptureSummary, DictationBlockReason as BlockReason, DictationTimings,
    GuiDictationDiagnostics, GuiDictationReceipt, TranscriptionState,
    trace::{
        Event as TraceEvent, Outcome as TraceOutcome, OverlayHideReason, ResultKind, StopSource,
        TextProcessingFailure, Trace, TraceId, TranscriptionFailure,
        TranscriptionReason as FailureReason, TranscriptionSource as FailureSource,
        TranscriptionStage as FailureStage,
        operations::{
            self, CopyRoute, Operation as OperationKind, Outcome as OperationOutcome,
            Reason as OperationReason, Stage as OperationStage,
        },
    },
};
use voiceport_core::{CancellationToken, TranscriptionClient};

struct Job {
    output: Arc<OutputPipeline>,
    text_processing: Option<crate::text_processing::Pending>,
    generation: u64,
    recording: Option<Arc<Recording>>,
    sample: bool,
    retry_connection: bool,
    language: String,
    proxy: Option<String>,
    cancel: CancellationToken,
    source: SessionSource,
    // The worker can outlive the controller's reference after cancellation.
    app_assets: Option<Arc<AppModelAssets>>,
    incoming: Option<Incoming>,
    partial: PartialSlot,
    custody: Custody,
    incomplete: bool,
    trace: Option<Trace>,
    retry_deadline: Option<failed_retry::Deadline>,
}
impl Job {
    fn check_retry_deadline(&self) -> Result<(), String> {
        failed_retry::Deadline::check(self.retry_deadline.as_ref(), &self.cancel)
    }

    fn plugin_dispatch(&self) -> crate::plugin_runtime::Dispatch<'_> {
        crate::plugin_runtime::Dispatch {
            cancel: &self.cancel,
            retry_deadline: self.retry_deadline.as_ref(),
        }
    }

    fn start(&self) -> Result<(), String> {
        self.check_retry_deadline()?;
        self.trace_started();
        Ok(())
    }

    fn prepare_text(
        &mut self,
        raw: &str,
        send: impl FnOnce(
            crate::text_processing::Pending,
            u64,
            &str,
            &CancellationToken,
        ) -> Result<String, TextProcessingFailure>,
    ) -> Option<Result<String, TextProcessingFailure>> {
        self.output.prepare_text(raw, |body| {
            self.text_processing
                .take()
                .map(|pending| send(pending, self.generation, body, &self.cancel))
        })
    }

    fn trace_started(&self) {
        if let Some(trace) = &self.trace {
            trace.record(TraceEvent::TranscriptionStarted);
        }
    }
}
struct Completion {
    processed: Option<Result<String, TextProcessingFailure>>,
    generation: u64,
    elapsed: Option<Duration>,
    result: Result<String, Failure>,
}
struct ActiveJob {
    text_receipt: Option<tokio::sync::oneshot::Sender<u64>>,
    generation: u64,
    cancel: CancellationToken,
    custody: Custody,
    // Established before dispatch; Job drop/panic/send failure cannot release it.
    _recording: Option<Arc<Recording>>,
}
struct CleanupBlock {
    generation: u64,
    custody: Custody,
    cancelled: bool,
    original_error: String,
    observation: Option<Receiver<bool>>,
}
struct Worker {
    jobs: SyncSender<Job>,
    results: Receiver<Completion>,
}
impl Worker {
    fn new() -> Result<Self, String> {
        let (jobs, incoming) = mpsc::sync_channel::<Job>(1);
        let (outgoing, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("voiceport-transcription".into())
            .spawn(move || {
                while let Ok(mut job) = incoming.recv() {
                    let generation = job.generation;
                    let started = StageTimer::start(Instant::now);
                    // Unwind on the worker only. Controller already holds custody
                    // and its recording lease before Job can drop or send can fail.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        job.start()?;
                        if job.incomplete {
                            crate::plugin_runtime::check(&job.cancel)?;
                            job.recording
                                .as_ref()
                                .ok_or("录音片段已不可用。")?
                                .validate_finalized()
                                .map_err(|_| "无法确认保留录音的归属。")?;
                        }
                        match &job.source {
                            SessionSource::Plugin(plugin) => {
                                return if job.sample {
                                    plugin.execute(
                                        crate::plugin_runtime::sample(),
                                        &job.language,
                                        job.plugin_dispatch(),
                                        &job.custody,
                                    )
                                } else {
                                    plugin.transcribe(
                                        job.recording.as_ref().ok_or("录音已不可用。")?.path(),
                                        &job.language,
                                        job.plugin_dispatch(),
                                        &job.custody,
                                    )
                                };
                            }
                            SessionSource::Local(model) => {
                                if let Some(assets) = &job.app_assets {
                                    assets.verify().map_err(|_| {
                                        Failure::classified(
                                            "本机模型快照不可用，请检查原模型或重新开始听写。",
                                            FailureSource::OnDevice,
                                            FailureStage::Preparation,
                                            FailureReason::Local,
                                        )
                                    })?;
                                }
                                let partial = |text| {
                                    if let Ok(mut slot) = job.partial.lock() {
                                        *slot = Some((generation, text));
                                    }
                                };
                                job.check_retry_deadline()?;
                                return match job.incoming.take() {
                                    Some(incoming) => crate::local_runtime::transcribe_live(
                                        model,
                                        &job.language,
                                        incoming,
                                        &job.cancel,
                                        partial,
                                    ),
                                    None => crate::local_runtime::transcribe_file(
                                        model,
                                        &job.language,
                                        job.recording.as_ref().ok_or("录音已不可用。")?.path(),
                                        &job.cancel,
                                        partial,
                                    ),
                                }
                                .map_err(|_| {
                                    Failure::classified(
                                        "本机识别未完成，请检查模型和录音，确认后手动重试。",
                                        FailureSource::OnDevice,
                                        FailureStage::Recognition,
                                        FailureReason::Local,
                                    )
                                });
                            }
                            SessionSource::ChatGpt => {}
                        }
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|_| {
                                Failure::classified(
                                    "无法启动转写任务，请检查本机状态后重试。",
                                    FailureSource::Chatgpt,
                                    FailureStage::Dispatch,
                                    FailureReason::Local,
                                )
                            })?;
                        let preparation = |error| {
                            Failure::request(
                                FailureSource::Chatgpt,
                                voiceport_core::RequestFailure::Preparation(error),
                            )
                        };
                        let auth = voiceport_core::auth::default_path().map_err(preparation)?;
                        let client =
                            TranscriptionClient::new_with_proxy(auth, job.proxy.as_deref())
                                .map_err(preparation)?;
                        job.check_retry_deadline()?;
                        let recording = job.recording.as_ref().ok_or("录音已不可用。")?;
                        let language = (!job.language.is_empty()).then_some(job.language.as_str());
                        let mut retried = false;
                        let result = if job.retry_connection {
                            let first = Instant::now();
                            runtime.block_on(client.transcribe_with_connect_retry(
                                recording.path(),
                                language,
                                &job.cancel,
                                || {
                                    recording
                                        .verify_playback_file()
                                        .map_err(|_| voiceport_core::Error::InvalidAudio)
                                },
                                || {
                                    retried = true;
                                    if let Some(trace) = &job.trace {
                                        trace.record(TraceEvent::ConnectionRetry {
                                            failure: TranscriptionFailure {
                                                source: FailureSource::Chatgpt,
                                                stage: FailureStage::Connect,
                                                reason: FailureReason::Timeout,
                                                http_status: None,
                                            },
                                            duration_ms: millis(Some(first.elapsed())),
                                        });
                                    }
                                },
                            ))
                        } else {
                            runtime.block_on(client.transcribe_detailed(
                                recording.path(),
                                language,
                                &job.cancel,
                            ))
                        };
                        result.map_err(|error| {
                            let mut failure = Failure::request(FailureSource::Chatgpt, error);
                            if retried {
                                failure.message =
                                    format!("连接超时后已重试一次。{}", failure.message);
                            }
                            failure
                        })
                    }))
                    .unwrap_or_else(|_| Err("转写任务异常结束，请手动重试。".into()));
                    let result = if job.custody.unresolved() {
                        let mut failure = result
                            .err()
                            .unwrap_or_else(|| job.custody.failure_message().into());
                        if failure.cleanup.is_none() {
                            failure.message = job.custody.failure_message();
                            failure.cleanup = Some(job.custody.clone());
                        }
                        Err(failure)
                    } else {
                        result
                    };
                    let processed = result.as_ref().ok().and_then(|raw| {
                        job.prepare_text(raw, crate::text_processing::Pending::process)
                    });
                    let elapsed = started.finish(Instant::now);
                    drop(job);
                    if outgoing
                        .send(Completion {
                            processed,
                            generation,
                            elapsed,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| "无法启动转写工作线程。".to_string())?;
        Ok(Self { jobs, results })
    }
}

fn millis(duration: Option<Duration>) -> Option<u64> {
    duration.and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

fn capture_summary(generation: u64, capture: CaptureDiagnostics) -> CaptureSummary {
    CaptureSummary {
        generation,
        signal: match capture.signal {
            InputSignal::NoCallbacks => CaptureSignal::NoCallbacks,
            InputSignal::NoFrames => CaptureSignal::NoFrames,
            InputSignal::DigitalSilence => CaptureSignal::DigitalSilence,
            InputSignal::LowEnergy => CaptureSignal::LowEnergy,
            InputSignal::Signal => CaptureSignal::Signal,
            InputSignal::Unknown => CaptureSignal::Unknown,
        },
        callbacks: capture.callbacks,
        observed_frames: capture.observed_frames,
    }
}

#[derive(Default)]
struct GuiDiagnostics {
    capture_pending: Option<u64>,
    capture: Option<CaptureSummary>,
    preparation: Option<StageTimer>,
    delivery: Option<StageTimer>,
    timings: StageTimings,
    overlay_started: Option<Instant>,
    overlay_settled: Option<Instant>,
    overlay_focus_lost: bool,
    overlay_live_preview: bool,
    device_preview_ended: bool,
}

impl GuiDiagnostics {
    fn projection(&self, receipt: &GuiDictationReceipt) -> GuiDictationDiagnostics {
        GuiDictationDiagnostics {
            session: receipt.session,
            generation: receipt.generation,
            capture: self.capture,
            timings: DictationTimings {
                capture_first_frame_ms: millis(self.timings.capture_first_frame),
                preparation_ms: millis(self.timings.preparation),
                transcription_ms: millis(self.timings.transcription),
                delivery_ms: millis(self.timings.delivery),
            },
        }
    }

    fn finish_preparation(&mut self) {
        if let Some(started) = self.preparation.take() {
            self.timings.preparation = started.finish(Instant::now);
        }
    }

    fn finish_delivery_if_settled(&mut self, delivery: &Delivery) {
        if !delivery.has_pending()
            && let Some(started) = self.delivery.take()
        {
            self.timings.delivery = started.finish(Instant::now);
        }
    }

    fn start_overlay_stage(&mut self) {
        self.overlay_started = Some(Instant::now());
        self.overlay_settled = None;
    }

    fn settle_overlay(&mut self) {
        if self.overlay_started.is_some() {
            self.overlay_settled.get_or_insert_with(Instant::now);
        }
    }

    fn result_expired(&self) -> bool {
        self.overlay_settled
            .is_some_and(|at| at.elapsed() >= crate::status_overlay::RESULT_TIME)
    }

    fn abandon_stages(&mut self) {
        self.preparation = None;
        self.delivery = None;
    }
}

/// Origin of the display buffer, not a new transcript store or delivery receipt.
#[derive(Clone, Copy)]
pub(crate) enum VisibleTranscript {
    Preview(u64),
    Final(u64),
    Incomplete(u64),
}

impl VisibleTranscript {
    pub(crate) fn final_generation(self) -> Option<u64> {
        match self {
            Self::Final(generation) | Self::Incomplete(generation) => Some(generation),
            Self::Preview(_) => None,
        }
    }
}

struct InterruptedRecording {
    generation: u64,
    confirmation: String,
}

impl InterruptedRecording {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            confirmation: uuid::Uuid::new_v4().to_string(),
        }
    }
}

#[derive(Clone, Copy)]
enum GuiStartOrigin<'a> {
    Frontmost,
    FrontmostWithoutHistory,
    Shortcut(Option<&'a ApplicationTarget>),
    Menu {
        target: Option<&'a ApplicationTarget>,
        focus: Option<&'a crate::delivery::MenuFocus>,
        controls: &'a crate::delivery::MenuInput,
    },
}

// This is the initial shortcut decision. A delayed capture error must not
// turn a recording that already started into a pre-recording refusal.
#[derive(Clone, Copy)]
enum ShortcutStart {
    Accepted,
    WithoutInput,
    Refused(crate::status_overlay::TargetHint),
}

#[derive(Clone, Copy)]
struct GuiTrigger {
    origin: Origin,
    automatic: bool,
}

impl GuiStartOrigin<'_> {
    fn trace_origin(self) -> Origin {
        match self {
            Self::Shortcut(_) => Origin::Shortcut,
            Self::Menu { .. } => Origin::Menu,
            Self::Frontmost | Self::FrontmostWithoutHistory => Origin::Window,
        }
    }
}

enum StartProfile<'a> {
    Gui(Option<&'a ApplicationTarget>, Origin),
    Pinned(SessionSource, String),
}

#[cfg(any(test, debug_assertions))]
impl<'a> StartProfile<'a> {
    fn gui(target: Option<&'a ApplicationTarget>) -> Self {
        Self::Gui(target, Origin::Other)
    }
}

struct GuiProfile {
    source: SessionSource,
    app_assets: Option<AppModelAssets>,
    language: String,
    context: GuiResultContext,
    output: OutputPipeline,
}

pub(crate) enum KeyboardDeliveryPoll {
    Settled,
    Pending,
    ConfirmSingleChunk,
}

struct CaptureStop {
    deadline: Instant,
    // A CLI stop can own a capture without owning a GUI attempt.
    control_trace: Option<Trace>,
}

const TEXT_PROCESSING_LABEL: &str = " · 正文按规则发往 OpenAI";

pub struct Controller {
    pub(crate) acceptance: Option<&'static crate::acceptance::Preferences>,
    pub state: Lifecycle,
    pub transcript: String,
    pub(crate) visible_transcript: Option<VisibleTranscript>,
    pub(crate) raw_transcript: Option<String>,
    copied_final_generation: Option<u64>,
    copied_raw_generation: Option<u64>,
    pub(crate) workflows: Workflows,
    pub(crate) text_processing: crate::text_processing::Policy,
    recorded_text_processing: Option<crate::text_processing::Snapshot>,
    recorded_output: Arc<OutputPipeline>,
    recorded_menu: Option<crate::delivery::MenuInput>,
    pub message: String,
    pub preview_status: String,
    pub delivery_status: String,
    pub automatic: bool,
    pub language: String,
    pub source_id: String,
    pub catalog: Catalog,
    pub(crate) fallback: crate::fallback::Policy,
    // A refresh can finish between UI ticks, even with identical catalog entries
    // when only a borrowed model's verified availability changed.
    pub(crate) catalog_revision: u64,
    pub source_tests: crate::source_tests::SourceTests,
    pub(crate) file_jobs: crate::file_transcription::Jobs,
    discovery: Option<Receiver<Catalog>>,
    catalog_refresh_failed: bool,
    failed_retry: Option<failed_retry::Retention>,
    comparison: Option<failed_retry::Comparison>,
    recorded_source: SessionSource,
    recorded_app_assets: Option<Arc<AppModelAssets>>,
    partial: PartialSlot,
    #[cfg(test)]
    recorder: Recorder,
    audio_lane: audio::Lane,
    capture: Option<Capture>,
    capture_trace: Option<AudioTrace>,
    audio_capture_log: Option<Arc<capture_trace::Journal>>,
    operation_journal: Option<operations::Journal>,
    last_microphone_test_trace: Option<operations::Trace>,
    gui_traces: GuiTraces,
    capture_failure_until: Option<Instant>,
    capture_incoming: Option<Incoming>,
    capture_route: Option<String>,
    capture_recovered: bool,
    capture_preview_status: Option<String>,
    capture_stop: Option<CaptureStop>,
    input_check: Option<(u64, Instant)>,
    deferred_completion: Option<Completion>,
    pub(crate) microphone_uid: Option<String>,
    recorded_microphone_uid: Option<String>,
    microphone_test: Option<crate::audio::level::Job>,
    microphone_test_status: String,
    microphone_test_start_error: Option<String>,
    microphone_test_fault: Option<crate::audio::level::Fault>,
    microphone_test_reading: Option<(crate::audio::level::Reading, Instant)>,
    microphone_test_revalidated: bool,
    last_microphone_test: Option<String>,
    delivery: Delivery,
    events_tx: Sender<(u64, AudioEvent)>,
    events: Receiver<(u64, AudioEvent)>,
    worker: Option<Worker>,
    active: Option<ActiveJob>,
    cleanup: Option<CleanupBlock>,
    playback: crate::failed_recording_playback::Playback,
    recording: Option<Arc<Recording>>,
    interrupted_recording: Option<InterruptedRecording>,
    recorded_language: String,
    started: Option<Instant>,
    allow_delivery: bool,
    delivery_settle: Option<Phase>,
    gui_receipt: Option<GuiDictationReceipt>,
    gui_result_context: GuiResultContext,
    retained_gui_result: Option<RetainedGuiResult>,
    recent_dictations: recent_dictations::RecentDictations,
    latest_output: LatestOutput,
    gui_owns_delivery: bool,
    overlay_origin_pid: Option<i32>,
    shortcut_focus: std::rc::Weak<crate::delivery::ShortcutFocus>,
    shortcut_watch: Option<std::rc::Rc<crate::delivery::DismissalWatch>>,
    shortcut_start: Option<(u64, ShortcutStart)>,
    gui_diagnostics: GuiDiagnostics,
    stop_failure: Option<String>,
    testing: bool,
    first_run_trial: Option<(u64, String)>,
}
#[cfg(debug_assertions)]
pub(crate) struct AudioFixtureAsr {
    jobs: Receiver<Job>,
    results: Sender<Completion>,
}

#[cfg(debug_assertions)]
impl AudioFixtureAsr {
    pub fn assert_no_job(&self) {
        assert!(matches!(self.jobs.try_recv(), Err(TryRecvError::Empty)));
    }

    pub fn complete(&self, generation: u64) -> bool {
        self.complete_checked(generation, false, "")
    }

    #[cfg(target_arch = "aarch64")]
    pub fn take_live_local(
        &self,
        generation: u64,
        finalized: bool,
    ) -> (Incoming, CancellationToken) {
        self.take_local_with_retry(generation, finalized, false)
    }

    #[cfg(target_arch = "aarch64")]
    pub fn take_local_with_retry(
        &self,
        generation: u64,
        finalized: bool,
        retry_recording: bool,
    ) -> (Incoming, CancellationToken) {
        let job = self.jobs.try_recv().unwrap();
        job.trace_started();
        assert_eq!((job.generation, job.language.as_str()), (generation, "zh"));
        assert!(job.source.is_local() && job.proxy.is_none());
        assert!(!job.sample && !job.incomplete);
        let incoming = job.incoming.unwrap();
        assert_eq!(incoming.retry_recording, retry_recording);
        let pcm = incoming
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!((pcm.rate, pcm.channels), (48_000.0, 1));
        assert_eq!(pcm.samples, [0.125; 1024]);
        if finalized {
            job.recording
                .as_ref()
                .unwrap()
                .validate_finalized()
                .unwrap();
            incoming.receiver.try_iter().for_each(drop);
            assert!(matches!(
                incoming.receiver.try_recv(),
                Err(TryRecvError::Disconnected)
            ));
            incoming.completed().unwrap();
        }
        (incoming, job.cancel)
    }

    pub fn stale_reply(&self, generation: u64) {
        self.send_result(generation, Ok("Late result from interrupted capture"));
    }

    pub fn complete_checked(&self, generation: u64, incomplete: bool, language: &str) -> bool {
        self.complete_result(
            generation,
            incomplete,
            language,
            Ok("Synthetic capture result"),
        )
    }

    pub(crate) fn fail(&self, generation: u64) -> bool {
        self.complete_result(
            generation,
            false,
            "",
            Err("Synthetic transcription failure"),
        )
    }

    fn complete_result(
        &self,
        generation: u64,
        incomplete: bool,
        language: &str,
        result: Result<&str, &str>,
    ) -> bool {
        let job = match self.jobs.try_recv() {
            Ok(job) => job,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => panic!("fixture ASR worker disconnected"),
        };
        assert_eq!(job.generation, generation);
        assert!(!job.sample && job.incoming.is_none());
        assert_eq!(job.incomplete, incomplete);
        if incomplete {
            assert!(matches!(job.source, SessionSource::ChatGpt));
            assert_eq!(job.language, language);
        }
        job.recording
            .as_ref()
            .unwrap()
            .validate_finalized()
            .unwrap();
        job.trace_started();
        self.send_result(generation, result);
        true
    }

    pub fn send_result(&self, generation: u64, result: Result<&str, &str>) {
        self.results
            .send(Completion {
                processed: None,
                generation,
                elapsed: None,
                result: result.map(str::to_owned).map_err(Failure::from),
            })
            .unwrap();
    }
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}
impl Controller {
    pub fn new() -> Self {
        let (events_tx, events) = mpsc::channel();
        Self {
            acceptance: None,
            state: Lifecycle::default(),
            transcript: String::new(),
            visible_transcript: None,
            raw_transcript: None,
            copied_final_generation: None,
            copied_raw_generation: None,
            workflows: Workflows::default(),
            text_processing: Default::default(),
            recorded_text_processing: None,
            failed_retry: None,
            comparison: None,
            recorded_output: Arc::default(),
            recorded_menu: None,
            message: "聚焦输入框，按快捷键开始听写。".into(),
            preview_status: "本机预览尚未启动".into(),
            delivery_status: String::new(),
            automatic: true,
            language: String::new(),
            source_id: CHATGPT.into(),
            catalog: Catalog::pending(CHATGPT),
            fallback: Default::default(),
            catalog_revision: 0,
            source_tests: crate::source_tests::SourceTests::new(),
            file_jobs: crate::file_transcription::Jobs::default(),
            discovery: None,
            catalog_refresh_failed: false,
            recorded_source: SessionSource::ChatGpt,
            recorded_app_assets: None,
            partial: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            recorder: Recorder::new(),
            audio_lane: audio::Lane::default(),
            capture: None,
            capture_trace: None,
            audio_capture_log: None,
            operation_journal: None,
            last_microphone_test_trace: None,
            gui_traces: GuiTraces::default(),
            capture_failure_until: None,
            capture_incoming: None,
            capture_route: None,
            capture_recovered: false,
            capture_preview_status: None,
            capture_stop: None,
            input_check: None,
            deferred_completion: None,
            microphone_uid: None,
            recorded_microphone_uid: None,
            microphone_test: None,
            microphone_test_status: String::new(),
            microphone_test_start_error: None,
            microphone_test_fault: None,
            microphone_test_reading: None,
            microphone_test_revalidated: false,
            last_microphone_test: None,
            delivery: Delivery::new(),
            events_tx,
            events,
            worker: None,
            active: None,
            cleanup: None,
            recording: None,
            playback: Default::default(),
            interrupted_recording: None,
            recorded_language: String::new(),
            started: None,
            allow_delivery: false,
            delivery_settle: None,
            gui_receipt: None,
            gui_result_context: GuiResultContext::default(),
            retained_gui_result: None,
            recent_dictations: recent_dictations::RecentDictations::default(),
            latest_output: LatestOutput::default(),
            gui_owns_delivery: false,
            overlay_origin_pid: None,
            shortcut_focus: std::rc::Weak::new(),
            shortcut_watch: None,
            shortcut_start: None,
            gui_diagnostics: GuiDiagnostics::default(),
            stop_failure: None,
            testing: false,
            first_run_trial: None,
        }
    }
    pub(crate) fn set_stop_shortcut(
        &mut self,
        shortcut: Option<crate::delivery::model::StopShortcut>,
    ) {
        self.delivery.set_stop_shortcut(shortcut);
    }
    pub fn refresh_catalog(&mut self) {
        if self.busy() || self.discovery.is_some() {
            return;
        }
        let saved = self.source_id.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("voiceport-model-discovery".into())
            .spawn(move || {
                let _ = sender.send(Catalog::system(&saved));
            }) {
            Ok(_) => self.discovery = Some(receiver),
            Err(_) => {
                self.catalog_refresh_failed = true;
                self.message = "无法检查本地模型，请再次刷新。".into();
            }
        }
    }
    #[cfg(debug_assertions)]
    pub(crate) fn fixture_catalog_refresh(&mut self) -> Sender<Catalog> {
        let (sender, receiver) = mpsc::channel();
        assert!(self.discovery.replace(receiver).is_none());
        sender
    }

    pub fn uses_system_speech(&self) -> bool {
        self.catalog
            .snapshot(&self.source_id)
            .is_ok_and(|s| s.uses_system_speech())
    }
    pub fn discovering(&self) -> bool {
        self.discovery.is_some()
    }
    pub(crate) fn catalog_refresh_failed(&self) -> bool {
        self.catalog_refresh_failed
    }
    pub fn seconds(&self) -> u64 {
        self.started.map(|s| s.elapsed().as_secs()).unwrap_or(0)
    }
    pub(crate) fn start_prepared_file(
        &mut self,
        input: crate::file_transcription::Input,
        plan: crate::file_transcription::Plan,
        accept_upload: bool,
    ) -> Result<crate::file_transcription::Status, crate::file_transcription::Error> {
        if self.busy() {
            return Err(crate::file_transcription::BUSY);
        }
        plan.verify_source(&self.catalog)?;
        self.file_jobs.start(input, plan, accept_upload)
    }
    pub fn busy(&self) -> bool {
        self.file_jobs.busy()
            || !self.state.can_start()
            || self.delivery.has_pending()
            || self.latest_output.has_pending()
            || self.source_tests.busy()
            || self.microphone_test.is_some()
    }
    /// Test concrete source IDs without changing preferences, transcript or lifecycle.
    pub fn start_source_tests(&mut self, ids: &[String]) -> Result<(), String> {
        self.start_source_tests_with_language(ids, self.language.clone())
    }
    pub(crate) fn start_source_tests_with_language(
        &mut self,
        ids: &[String],
        language: String,
    ) -> Result<(), String> {
        if !voiceport_core::language::supported(&language) {
            return Err("Unsupported source test language.".into());
        }
        if self.busy() || self.discovering() {
            return Err("请等待当前任务完成后再测试来源。".into());
        }
        let entries = ids
            .iter()
            .map(|id| {
                self.catalog
                    .entries
                    .iter()
                    .find(|entry| &entry.id == id)
                    .cloned()
                    .ok_or_else(|| "来源列表已变化，请重新选择测试目标。".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.source_tests.start(entries, language)?;
        self.message = self.source_tests.summary();
        Ok(())
    }
    pub(crate) fn input_failure_stage(&self) -> Option<&'static str> {
        self.delivery.failure_stage()
    }
    pub(crate) fn input_method(&self) -> Option<&'static str> {
        self.delivery.method()
    }
    fn foreground_pid() -> Option<i32> {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| app.processIdentifier())
    }

    pub(crate) fn capture_level(&self) -> Option<u8> {
        if let Some(capture) = &self.capture {
            return capture.level();
        }
        #[cfg(test)]
        if let Some(level) = self.recorder.live_level() {
            return Some(level);
        }
        None
    }

    pub(crate) fn observe_shortcut(&self, display: impl FnOnce() -> bool) {
        self.observe_shortcut_at(Instant::now(), display);
    }

    fn observe_shortcut_at(&self, now: Instant, display: impl FnOnce() -> bool) {
        if let Some(pin) = self.shortcut_focus.upgrade() {
            let mark = matches!(self.state.phase, Phase::Permissions | Phase::Recording)
                && self.delivery.target_hint(false) == crate::status_overlay::TargetHint::Field;
            pin.observe(now, display(), mark);
        } else if let Some(watch) = &self.shortcut_watch
            && !self.gui_diagnostics.result_expired()
        {
            watch.observe(now, display());
        }
    }

    pub(crate) fn overlay_snapshot(&self) -> crate::status_overlay::Snapshot {
        use crate::status_overlay::{Stage, TargetHint};
        let start = self
            .shortcut_start
            .filter(|(generation, _)| self.state.accepts(*generation))
            .map(|(_, start)| start);
        let rejected = matches!(start, Some(ShortcutStart::WithoutInput));
        let pin = self
            .shortcut_focus
            .upgrade()
            .filter(|_| matches!(start, Some(ShortcutStart::Accepted)) && self.gui_owns_delivery);
        let watch = self
            .shortcut_watch
            .as_ref()
            .filter(|_| start.is_some() && self.gui_owns_delivery);
        let focus_guard = self.gui_diagnostics.overlay_focus_lost
            || watch.is_some_and(|watch| watch.lost_focus())
            || (!rejected
                && self.gui_owns_delivery
                && (self.delivery.original_focus_unavailable()
                    || pin.as_ref().is_some_and(|pin| pin.lost_focus())));
        let attempt = self.gui_receipt.as_ref().filter(|_| !focus_guard);
        let mut snapshot = crate::status_overlay::Snapshot::project(
            &self.state,
            attempt.map(|receipt| (receipt.generation, receipt.transcription)),
            self.gui_owns_delivery && self.delivery.has_pending(),
            self.overlay_origin_pid,
            self.capture_stage(),
        );
        snapshot.focus_guard = focus_guard;
        if let Some(mute) = self.hold_mute(snapshot.generation) {
            snapshot.mute = mute.state();
        }
        if attempt.is_some_and(|r| self.state.accepts(r.generation)) {
            if matches!(self.state.phase, Phase::Ready | Phase::Failed)
                && self
                    .gui_diagnostics
                    .overlay_settled
                    .is_some_and(|at| at.elapsed() < crate::status_overlay::RESULT_TIME)
                && let Some(current) = self.gui_dictation_receipt()
            {
                snapshot.show_result(&current);
            } else if let Some(started) = self.gui_diagnostics.overlay_started {
                snapshot.show_wait(
                    started.elapsed(),
                    self.delivery.preparing_input(),
                    self.delivery.receipt().state,
                );
            }
        }
        if attempt.is_some_and(|receipt| self.state.accepts(receipt.generation))
            && matches!(self.state.phase, Phase::Failed | Phase::Stopping)
            && self
                .capture_failure_until
                .is_some_and(|until| Instant::now() < until)
            && let Some(fault) = self.audio_capture_fault()
        {
            snapshot.stage = Some(crate::status_overlay::Stage::CaptureFailed(fault.stage));
        } else if let Some(ShortcutStart::Refused(hint)) = start
            && self.state.phase == Phase::Failed
            && attempt
                .is_some_and(|receipt| receipt.transcription == TranscriptionState::NotStarted)
            && self
                .capture_failure_until
                .is_some_and(|until| Instant::now() < until)
        {
            snapshot.stage = Some(Stage::StartRejected);
            snapshot.hint = Some(hint);
        } else if start.is_some() && snapshot.stage.is_some() {
            // Copy only coordinates and match state. No controller borrow or AX
            // handle escapes with a snapshot retained by a delayed callback.
            snapshot.focus = pin
                .as_ref()
                .map(|pin| pin.geometry())
                .or_else(|| watch.map(|watch| watch.geometry()));
            if matches!(self.state.phase, Phase::Permissions | Phase::Recording) {
                snapshot.hint = Some(if !self.gui_owns_delivery {
                    TargetHint::PanelOnly
                } else if pin.as_ref().is_some_and(|pin| pin.invalidated()) {
                    TargetHint::Unavailable
                } else {
                    self.delivery
                        .target_hint(snapshot.focus.is_some_and(|f| f.same_field))
                });
            }
        }
        snapshot
    }

    /// Only a live source in this GUI attempt can offer preview. The empty
    /// string means that the first partial has not arrived yet.
    pub(crate) fn overlay_preview(
        &self,
        snapshot: crate::status_overlay::Snapshot,
    ) -> Option<&str> {
        use crate::status_overlay::TargetHint;
        if !self.gui_diagnostics.overlay_live_preview
            || !self.state.accepts(snapshot.generation)
            || self.state.phase != Phase::Recording
            || !snapshot
                .display_stage()
                .is_some_and(|stage| stage.shows_level())
            || snapshot.focus_guard
            || self.capture_suspends_preview()
            || self.first_run_trial().is_some()
            || snapshot.hint == Some(TargetHint::Protected)
            || self.delivery.target_hint(false) == TargetHint::Protected
        {
            return None;
        }
        Some(match self.visible_transcript {
            Some(VisibleTranscript::Preview(g)) if g == snapshot.generation => &self.transcript,
            _ => "",
        })
    }

    pub(crate) fn trace_overlay_hidden(&self, reason: OverlayHideReason) {
        self.gui_traces.record(
            self.state.generation(),
            TraceEvent::OverlayHidden {
                reason,
                recording: self.state.phase == Phase::Recording,
            },
        );
    }

    pub(crate) fn capture_stage(&self) -> Option<crate::status_overlay::CaptureStage> {
        use crate::status_overlay::CaptureStage;
        let capture = self.capture.as_ref()?;
        match self.state.phase {
            Phase::Permissions
                if self
                    .audio_capture_status()
                    .is_some_and(|s| s.stage == AudioStage::Starting) =>
            {
                Some(CaptureStage::Starting)
            }
            Phase::Permissions => Some(CaptureStage::Opening),
            Phase::Recording
                if !self.capture_recovered
                    && self.capture_route.is_some()
                    && capture.waiting_for_first_frame() =>
            {
                Some(CaptureStage::FirstFrame)
            }
            Phase::Recording => Some(
                match (self.capture_route.is_some(), self.capture_recovered) {
                    (true, false) => CaptureStage::Recording,
                    (false, false) => CaptureStage::Recovering,
                    (true, true) => CaptureStage::Resumed,
                    (false, true) => CaptureStage::Disconnected,
                },
            ),
            Phase::Transcribing if self.finalizing_capture() => Some(CaptureStage::Finalizing),
            _ => None,
        }
    }

    /// The native slot can outlive its UI operation. Read it on each refresh so
    /// the waiting text disappears on release without starting another capture.
    pub(crate) fn audio_release_notice(&self) -> Option<&'static str> {
        (self.capture.is_none() && !self.microphone_test_running() && self.audio_input_busy())
            .then_some(crate::status_overlay::WAITING_FOR_AUDIO_RELEASE)
    }

    /// Read the latest GUI session, even after another CLI operation takes over.
    pub(crate) fn gui_dictation_receipt(&self) -> Option<GuiDictationReceipt> {
        let mut receipt = self.gui_receipt.clone()?;
        if self.gui_owns_delivery {
            receipt.delivery = self.delivery.receipt();
            receipt.method = self.delivery.method().map(str::to_owned);
            receipt.failure_stage = self.delivery.failure_stage().map(str::to_owned);
        }
        Some(receipt)
    }
    pub(crate) fn gui_delivery_progress(
        &self,
        receipt: &GuiDictationReceipt,
    ) -> Option<voiceport_control::trace::DeliveryProgress> {
        let current = self.gui_receipt.as_ref()?;
        if (current.session, current.generation) != (receipt.session, receipt.generation) {
            return None;
        }
        let observation = if self.gui_owns_delivery {
            self.delivery.trace_observation()
        } else {
            self.gui_traces.settled_delivery(receipt.generation)?
        };
        if observation.receipt != receipt.delivery {
            return None;
        }
        observation.progress
    }

    pub(crate) fn gui_dictation_diagnostics(&self) -> Option<GuiDictationDiagnostics> {
        self.gui_receipt
            .as_ref()
            .map(|receipt| self.gui_diagnostics.projection(receipt))
    }
    pub(crate) fn gui_result_context(&self) -> &GuiResultContext {
        &self.gui_result_context
    }
    pub(crate) fn active_app_rule(&self) -> Option<&str> {
        let receipt = self.gui_receipt.as_ref()?;
        if receipt.generation == self.state.generation()
            && matches!(
                self.state.phase,
                Phase::Permissions | Phase::Recording | Phase::Transcribing | Phase::Delivering
            )
        {
            self.gui_result_context.app_rule.as_deref()
        } else {
            None
        }
    }
    pub(crate) fn active_app_source(&self) -> Option<(&str, &str)> {
        self.active_app_rule()?;
        Some((
            self.gui_result_context.app_local_title.as_deref()?,
            &self.recorded_language,
        ))
    }
    pub(crate) fn app_source_issue(&self) -> Option<(&'static str, &str)> {
        let receipt = self.gui_receipt.as_ref()?;
        if receipt.generation != self.state.generation() {
            return None;
        }
        let context = &self.gui_result_context;
        if let Some(issue) = context.text_issue.as_deref() {
            return Some(("文字处理失败", issue));
        }
        if let Some(issue) = context.app_source_issue.as_deref() {
            let title = if receipt.transcription == TranscriptionState::NotStarted {
                "场景本机来源不可用 · 未录音"
            } else {
                "原本机模型不可用 · 录音已保留"
            };
            return Some((title, issue));
        }
        if let Some((title, message)) = &context.transcription_issue {
            return Some((*title, message));
        }
        (context.app_local_title.is_some()
            && receipt.block_reason == Some(BlockReason::TranscriptionFailed))
        .then_some((
            "场景本机转写失败 · 未切换来源",
            "重试仍使用原模型和语言。若已有实时文字，请检查原输入位置。",
        ))
    }
    pub(crate) fn failed_app_rule(&self) -> Option<FailedAppRule> {
        let receipt = self.gui_receipt.as_ref()?;
        if self.state.phase != Phase::Failed || !self.state.accepts(receipt.generation) {
            return None;
        }
        let context = &self.gui_result_context;
        let binding = context.failed_app_binding.as_ref()?;
        let selection = self
            .workflows
            .app_rules
            .selection(Some(&binding.bundle), &self.workflows.presets);
        let issue = match (selection, &binding.model) {
            (AppRuleSelection::MissingLocalScene(name), None) if name == binding.scene => {
                context.app_source_issue.clone()?
            }
            (
                AppRuleSelection::Application {
                    preset,
                    local_source: true,
                },
                Some(failed),
            ) if preset.name == binding.scene
                && preset.source_id == failed.source_id
                && preset.language == failed.language =>
            {
                match (&failed.preparation, preset.app_local_model(&self.catalog)) {
                    (FailedAppPreparation::Preflight, Err((_, issue))) => issue,
                    // A matching file alone cannot prove recovery. GGUF requires a
                    // later successful check of the stage that rejected this rule.
                    (FailedAppPreparation::Stage(previous, Some(inputs)), Ok(current))
                        if *previous == current && inputs.failure_applies(&current) =>
                    {
                        context.app_source_issue.clone()?
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(FailedAppRule {
            bundle_id: binding.bundle.clone(),
            scene: binding.scene.clone(),
            issue,
        })
    }
    pub(crate) fn retained_gui_result(&self) -> Option<&RetainedGuiResult> {
        self.retained_gui_result.as_ref().filter(|result| {
            self.visible_transcript
                .and_then(VisibleTranscript::final_generation)
                == Some(result.receipt.generation)
        })
    }
    fn seal_gui_capture(&mut self, capture: Option<CaptureDiagnostics>, outcome: TraceOutcome) {
        let Some(generation) = self.gui_diagnostics.capture_pending.take() else {
            return;
        };
        self.recent_dictations
            .capture_sealed(generation, capture.and_then(|c| c.recording_ms));
        let summary = capture.map(|capture| capture_summary(generation, capture));
        self.gui_diagnostics.timings.capture_first_frame =
            capture.and_then(|capture| capture.timings.capture_first_frame);
        self.gui_diagnostics.capture = summary;
        self.gui_traces.record(
            generation,
            TraceEvent::CaptureSealed {
                outcome,
                summary,
                first_frame_ms: millis(self.gui_diagnostics.timings.capture_first_frame),
            },
        );
    }
    fn discard_recording(&mut self) {
        self.failed_retry = None;
        self.playback.stop();
        self.recording = None;
        self.recorded_app_assets = None;
    }

    fn cancel_capture(&mut self, outcome: TraceOutcome) {
        // An opening capture may still be blocked in the native input-node call.
        // Cancel its activity and abandon the shared audio slot on drop so an
        // early shortcut release, toggle stop or explicit cancel cannot pin the
        // slot until the late worker returns; the late return is ignored.
        if let Some(capture) = self.capture.as_mut()
            && capture.opening()
        {
            capture.abandon();
        }
        if self.capture.take().is_some() {
            self.seal_gui_capture(Some(CaptureDiagnostics::default()), outcome);
        }
        self.capture_incoming = None;
        self.capture_route = None;
        self.capture_preview_status = None;
        self.capture_stop = None;
        self.input_check = None;
        // Keep a deferred ASR completion until its active job is settled.
        #[cfg(test)]
        {
            self.recorder.cancel();
            self.seal_gui_capture(self.recorder.capture_diagnostics(), outcome);
        }
    }
    #[cfg(test)]
    fn stop_fixture_capture(&mut self) -> Result<Arc<Recording>, String> {
        let result = self.recorder.stop();
        self.seal_gui_capture(
            self.recorder.capture_diagnostics(),
            if result.is_ok() {
                TraceOutcome::Completed
            } else {
                TraceOutcome::Failed
            },
        );
        result
    }
    #[cfg(debug_assertions)]
    pub(crate) fn install_audio_fixture(
        &mut self,
        fixture: crate::audio::devices::fixture::Backend,
    ) -> AudioFixtureAsr {
        self.audio_lane.fixture = Some(fixture);
        let (sender, jobs) = mpsc::sync_channel(1);
        let (results, receiver) = mpsc::channel();
        self.worker = Some(Worker {
            jobs: sender,
            results: receiver,
        });
        AudioFixtureAsr { jobs, results }
    }
    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    pub(crate) fn emit_fixture_audio_failure(&self, generation: u64, reason: &str) {
        self.events_tx
            .send((generation, AudioEvent::Failed(reason.into())))
            .unwrap();
    }

    pub(crate) fn shortcut_can_stop(&self) -> bool {
        self.state.phase == Phase::Recording
            || self.opening_microphone()
            || (self.state.phase == Phase::Permissions
                && self
                    .gui_receipt
                    .as_ref()
                    .is_some_and(|receipt| self.state.accepts(receipt.generation)))
    }

    fn ordinary_gui_generation(&self) -> Option<u64> {
        let generation = self.state.generation();
        (self.acceptance.is_none()
            && self.gui_receipt.as_ref().is_some_and(|receipt| {
                receipt.session == generation && receipt.generation == generation
            }))
        .then_some(generation)
    }

    /// Only an active ordinary GUI attempt may temporarily own bare Space.
    pub(crate) fn space_stop_generation(&self) -> Option<u64> {
        self.ordinary_gui_generation()
            .filter(|_| self.state.phase == Phase::Recording)
    }

    pub(crate) fn hold_mute(&self, generation: u64) -> Option<crate::audio::HoldMute> {
        let capture = self.capture.as_ref()?;
        if self.space_stop_generation() != Some(generation) || capture.generation != generation {
            return None;
        }
        capture.hold_mute()
    }

    pub(crate) fn opening_microphone(&self) -> bool {
        self.state.phase == Phase::Permissions && self.capture.is_some()
    }
    pub(crate) fn finalizing_capture(&self) -> bool {
        self.capture_stop.is_some()
    }
    pub(crate) fn audio_input_busy(&self) -> bool {
        self.audio_lane.busy()
    }

    pub(crate) fn set_audio_capture_socket(&mut self, path: &Path) {
        let journal = capture_trace::Journal::for_socket(path);
        self.gui_traces.bind(journal.file());
        self.audio_capture_log = Some(journal);
        let operations = operations::Journal::for_socket(path);
        self.file_jobs.bind_operations(operations.clone());
        self.source_tests.bind_operations(operations.clone());
        self.operation_journal = Some(operations);
    }

    pub(crate) fn record_manual_copy(&mut self, route: CopyRoute) {
        let _ = operations::Trace::copy(self.operation_journal.clone(), route, None);
    }

    #[cfg(test)]
    pub(crate) fn bind_operation_journal(&mut self, journal: operations::Journal) {
        self.operation_journal = Some(journal);
    }

    pub(crate) fn audio_capture_log(&self) -> Option<&Path> {
        self.audio_capture_log
            .as_deref()
            .map(capture_trace::Journal::path)
    }

    pub(crate) fn trace_id(&self, generation: u64) -> Option<TraceId> {
        Some(self.gui_traces.get(generation)?.id())
    }

    pub(crate) fn transcription_failure(&self, generation: u64) -> Option<TranscriptionFailure> {
        self.gui_traces.failure(generation)
    }

    pub(crate) fn current_gui_trace(&self) -> Option<&Trace> {
        let receipt = self.gui_receipt.as_ref()?;
        self.gui_traces.get(receipt.generation)
    }

    fn current_capture_trace(&self) -> Option<&AudioTrace> {
        self.capture_trace
            .as_ref()
            .filter(|trace| self.state.accepts(trace.generation()))
    }

    pub(crate) fn audio_capture_status(&self) -> Option<capture_trace::Snapshot> {
        Some(self.current_capture_trace()?.snapshot())
    }

    pub(crate) fn audio_capture_fault(&self) -> Option<capture_trace::Fault> {
        self.audio_capture_status()?.fault
    }

    fn note_audio_fault(
        &mut self,
        stage: Option<AudioStage>,
        outcome: AudioOutcome,
    ) -> Option<capture_trace::Fault> {
        let fault = self.current_capture_trace()?.failure(stage, outcome);
        self.capture_failure_until = Some(Instant::now() + audio::WAIT);
        Some(fault)
    }

    fn describe_audio_failure(
        &mut self,
        detail: String,
        stage: Option<AudioStage>,
        outcome: AudioOutcome,
    ) -> String {
        match self.note_audio_fault(stage, outcome) {
            Some(fault)
                if outcome != AudioOutcome::Failed || fault.stage == AudioStage::FirstFrame =>
            {
                fault.message.into()
            }
            Some(fault) => format!("{}。{detail}", fault.message),
            None => detail,
        }
    }

    pub(crate) fn read_microphones(&self) -> Result<audio::Inventory, String> {
        self.audio_lane.inventory()
    }
    pub(crate) fn input_device_snapshot(
        &self,
    ) -> Result<audio::Inventory<audio::InputSnapshot>, String> {
        self.audio_lane.input_snapshot()
    }
    fn detach_gui_delivery(&mut self) {
        self.shortcut_watch = None;
        if self.gui_owns_delivery {
            self.gui_receipt = self.gui_dictation_receipt();
            self.gui_owns_delivery = false;
        }
    }
    fn begin_session(&mut self) -> Option<u64> {
        let generation = self.state.begin()?;
        self.comparison = None;
        Some(generation)
    }

    fn begin_gui_receipt(&mut self, generation: u64, automatic: bool) {
        self.shortcut_watch = None;
        let context = std::mem::take(&mut self.gui_result_context);
        if let Some(receipt) = self.gui_dictation_receipt()
            && self
                .visible_transcript
                .and_then(VisibleTranscript::final_generation)
                == Some(receipt.generation)
        {
            self.retained_gui_result = Some(RetainedGuiResult {
                diagnostics: self.gui_diagnostics.projection(&receipt),
                receipt,
                context,
            });
        }
        self.gui_diagnostics = GuiDiagnostics::default();
        self.gui_receipt = Some(GuiDictationReceipt {
            session: generation,
            generation,
            automatic,
            transcription: TranscriptionState::Pending,
            delivery: Default::default(),
            method: None,
            failure_stage: None,
            block_reason: (!automatic).then_some(BlockReason::PanelOnly),
        });
        self.gui_owns_delivery = false;
    }
    fn current_gui_receipt(&mut self) -> Option<&mut GuiDictationReceipt> {
        self.gui_receipt
            .as_mut()
            .filter(|receipt| receipt.generation == self.state.generation())
    }
    fn report_gui_transcription(
        &mut self,
        transcription: TranscriptionState,
        reason: Option<BlockReason>,
    ) {
        self.record_gui_transcription(transcription, reason, None);
    }
    fn report_transcription_failure(&mut self, error: &Failure, elapsed: Option<Duration>) {
        let source = self
            .selected_retry_source()
            .unwrap_or(&self.recorded_source)
            .trace_source();
        let failure = error.evidence.unwrap_or(TranscriptionFailure {
            source,
            stage: FailureStage::Recognition,
            reason: FailureReason::Unknown,
            http_status: None,
        });
        if self.current_gui_receipt().is_none() {
            self.gui_traces
                .record_failure(self.state.generation(), failure, millis(elapsed));
            return;
        }
        if self
            .current_gui_receipt()
            .is_some_and(|r| r.transcription == TranscriptionState::Pending)
            && error.cleanup.is_none()
        {
            let title = match failure.reason {
                FailureReason::Connection => "转写网络连接失败",
                FailureReason::Timeout if failure.stage == FailureStage::Connect => "转写连接超时",
                FailureReason::Timeout => "转写超时",
                FailureReason::Transport => "转写通信中断",
                FailureReason::Http => "转写服务返回错误",
                FailureReason::Authentication => "转写认证或权限失败",
                FailureReason::InvalidResponse => "转写响应无效",
                FailureReason::Local | FailureReason::Unknown
                    if self.gui_result_context.app_local_title.is_some() =>
                {
                    "场景本机转写失败 · 未切换来源"
                }
                FailureReason::Local => "本机转写处理失败",
                FailureReason::Unknown => "转写失败 · 原因未明",
            };
            self.gui_result_context.transcription_issue = Some((title, error.message.clone()));
        }
        self.record_gui_transcription(
            TranscriptionState::Failed,
            Some(BlockReason::TranscriptionFailed),
            Some(failure),
        );
    }
    fn record_gui_transcription(
        &mut self,
        transcription: TranscriptionState,
        reason: Option<BlockReason>,
        failure: Option<TranscriptionFailure>,
    ) {
        if let Some(receipt) = self.current_gui_receipt()
            && receipt.transcription == TranscriptionState::Pending
        {
            receipt.transcription = transcription;
            if reason.is_some() {
                receipt.block_reason = reason;
            }
            let generation = receipt.generation;
            let reason = receipt.block_reason;
            match transcription {
                TranscriptionState::Completed => self.gui_diagnostics.start_overlay_stage(),
                TranscriptionState::Empty | TranscriptionState::Failed => {
                    self.gui_diagnostics.settle_overlay()
                }
                _ => {}
            }
            // Only the passive identity check survives delivery. The weak pin
            // cannot keep the input monitor or a writable target alive.
            if self
                .shortcut_watch
                .as_ref()
                .is_some_and(|watch| watch.lost_focus())
            {
                self.gui_diagnostics.overlay_focus_lost = true;
                self.shortcut_watch = None;
            } else if transcription == TranscriptionState::Cancelled
                || self.gui_diagnostics.overlay_started.is_none()
            {
                self.shortcut_watch = None;
            }
            let duration_ms = millis(self.gui_diagnostics.timings.transcription);
            if let Some(failure) = failure {
                self.gui_traces
                    .record_failure(generation, failure, duration_ms);
            } else {
                self.gui_traces.record(
                    generation,
                    TraceEvent::Transcription {
                        state: transcription,
                        reason,
                        failure: None,
                        duration_ms,
                    },
                );
            }
            if transcription == TranscriptionState::Failed {
                if let Some(window) = &mut self.failed_retry {
                    if window.stage == failed_retry::ComparisonStage::Second {
                        self.state.retry_available = false;
                        if self.active.is_none() {
                            self.discard_recording();
                        }
                        return;
                    }
                    window.stage = failed_retry::ComparisonStage::Ordinary;
                }
                self.offer_gui_recovery(generation);
            }
        }
    }

    fn offer_gui_recovery(&mut self, generation: u64) {
        if !self.state.retry_available || self.recording.is_none() {
            return;
        }
        let incomplete = self.fragment_generation(generation);
        if !incomplete {
            self.failed_retry
                .get_or_insert_with(failed_retry::Retention::new);
        }
        self.gui_traces
            .record(generation, TraceEvent::RecoveryAvailable { incomplete });
    }

    pub(crate) fn reject_shortcut_target(&mut self, message: &str) {
        let previous = self.state.generation();
        self.reject_start(message);
        if self.state.generation() != previous {
            self.show_shortcut_refusal(crate::status_overlay::TargetHint::NoTarget, None);
        }
    }

    fn show_shortcut_refusal(&mut self, hint: crate::status_overlay::TargetHint, pid: Option<i32>) {
        self.shortcut_start = Some((self.state.generation(), ShortcutStart::Refused(hint)));
        self.overlay_origin_pid = pid;
        self.capture_failure_until = Some(Instant::now() + audio::WAIT);
    }

    pub(crate) fn reject_start(&mut self, message: &str) {
        self.reject_gui_start(
            message,
            BlockReason::StartRejected,
            GuiTrigger {
                origin: Origin::Shortcut,
                automatic: self.automatic,
            },
        );
    }
    fn reject_gui_start(&mut self, message: &str, reason: BlockReason, trigger: GuiTrigger) {
        if self.busy() {
            return;
        }
        if let Some(generation) = self.begin_session() {
            self.gui_traces
                .begin(generation, trigger.origin, trigger.automatic);
            self.begin_gui_receipt(generation, trigger.automatic);
            self.report_gui_transcription(TranscriptionState::NotStarted, Some(reason));
        }
        self.mark_start_rejected(message);
    }
    fn reject_app_local_start(
        &mut self,
        reason: BlockReason,
        error: String,
        trigger: GuiTrigger,
        target: Option<&ApplicationTarget>,
        scene: String,
        model: Option<FailedAppModel>,
    ) {
        self.reject_gui_start(&error, reason, trigger);
        self.gui_result_context.app_source_issue = Some(error);
        self.gui_result_context.failed_app_binding = target.map(|t| FailedAppBinding {
            bundle: t.bundle.clone(),
            scene,
            model,
        });
    }
    fn mark_start_rejected(&mut self, message: &str) {
        self.playback.stop();
        if self.interrupted_recording.take().is_some() || self.failed_retry.is_some() {
            self.discard_recording();
        }
        self.state.phase = Phase::Failed;
        self.state.retry_available = false;
        self.message = format!("{message} 本轮未开始录音，已有文字保留在结果区。");
    }
    pub fn toggle(&mut self) {
        if self.state.phase == Phase::Recording || self.opening_microphone() {
            self.stop_with_source(StopSource::UiToggle);
        } else if self.state.can_start() {
            self.start();
        }
    }
    pub fn start(&mut self) {
        self.start_gui(GuiStartOrigin::Frontmost);
    }
    pub(crate) fn start_without_history(&mut self) {
        self.start_gui(GuiStartOrigin::FrontmostWithoutHistory);
    }
    pub(crate) fn start_from_shortcut(&mut self, target: Option<&ApplicationTarget>) {
        self.start_gui(GuiStartOrigin::Shortcut(target));
    }
    pub(crate) fn start_from_menu(
        &mut self,
        target: Option<&ApplicationTarget>,
        focus: Option<&crate::delivery::MenuFocus>,
        controls: &crate::delivery::MenuInput,
    ) {
        if self.capture_permission_status().0 != "authorized" {
            self.reject_gui_start(
                "麦克风权限需要检查。未开始录音。",
                BlockReason::MicrophoneDenied,
                GuiTrigger {
                    origin: Origin::Menu,
                    automatic: self.automatic,
                },
            );
            return;
        }
        self.start_gui(GuiStartOrigin::Menu {
            target,
            focus,
            controls,
        });
    }

    pub(crate) fn start_from_press(
        &mut self,
        target: &ApplicationTarget,
        focus: Option<std::rc::Rc<crate::delivery::ShortcutFocus>>,
    ) {
        self.start_gui_bound(GuiStartOrigin::Shortcut(Some(target)), focus);
    }

    fn start_gui(&mut self, start: GuiStartOrigin<'_>) {
        self.start_gui_bound(start, None);
    }

    fn start_gui_bound(
        &mut self,
        start: GuiStartOrigin<'_>,
        focus: Option<std::rc::Rc<crate::delivery::ShortcutFocus>>,
    ) {
        let acceptance = self.acceptance;
        let menu = match start {
            GuiStartOrigin::Menu {
                focus, controls, ..
            } => Some((focus, controls.clone())),
            _ => None,
        };
        self.start_gui_with(
            start,
            |c| {
                (
                    c.capture_permission_status().0 == "authorized",
                    c.accessibility_trusted(),
                )
            },
            |delivery, expected, original| match menu {
                Some((focus, controls)) => {
                    delivery.begin_from_menu(expected, original, focus, controls)
                }
                None => {
                    original.shortcut = focus;
                    delivery.begin_in_application_reporting(expected, Some(original), acceptance)
                }
            },
            Recorder::request_permissions_for_source,
        );
    }

    fn start_gui_with(
        &mut self,
        start: GuiStartOrigin<'_>,
        existing_grants: impl Fn(&Self) -> (bool, bool),
        capture_target: impl FnOnce(
            &mut Delivery,
            Option<&ApplicationTarget>,
            &mut crate::delivery::OriginalApplication,
        ) -> Result<(), String>,
        request_permissions: impl FnOnce(u64, Sender<(u64, AudioEvent)>, bool),
    ) {
        if self.busy() {
            return;
        }
        if self.audio_input_busy() {
            self.message = audio::AUDIO_BUSY.into();
            return;
        }
        let trace_origin = start.trace_origin();
        let shortcut_target = match start {
            GuiStartOrigin::Shortcut(target) if self.automatic => target,
            _ => None,
        };
        let acceptance = self.acceptance;
        if let Some(prefs) = acceptance {
            if shortcut_target.is_none_or(|target| !prefs.matches_orca(target)) {
                self.reject_gui_start(
                    "Acceptance requires the designated Orca composer.",
                    BlockReason::StartRejected,
                    GuiTrigger {
                        origin: trace_origin,
                        automatic: true,
                    },
                );
                return;
            }
            if existing_grants(self) != (true, true) {
                self.reject_gui_start(
                    "Acceptance requires existing microphone and Accessibility grants.",
                    BlockReason::StartRejected,
                    GuiTrigger {
                        origin: trace_origin,
                        automatic: true,
                    },
                );
                return;
            }
        }
        #[cfg(debug_assertions)]
        let fixture = self.audio_lane.fixture.is_some();
        #[cfg(not(debug_assertions))]
        let fixture = false;
        let frontmost = if fixture || shortcut_target.is_some() {
            None
        } else {
            objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication()
        };
        let origin = match start {
            GuiStartOrigin::Menu { target, .. } => target.map(|target| target.pid),
            _ => shortcut_target
                .map(|target| target.pid)
                .or_else(|| frontmost.as_ref().map(|app| app.processIdentifier())),
        };
        // The first correction also needs the original application, before any scoped rules exist.
        let panel_target = if matches!(
            start,
            GuiStartOrigin::Frontmost | GuiStartOrigin::FrontmostWithoutHistory
        ) {
            frontmost
                .as_deref()
                .and_then(crate::hotkey::application_target)
        } else {
            None
        };
        let needs_history_target =
            panel_target.is_none() || self.workflows.needs_application_target();
        let prepared =
            self.prepare_gui_start(start, panel_target.as_ref(), capture_target, |target| {
                if fixture {
                    None
                } else {
                    Delivery::history_focus(target.filter(|_| needs_history_target))
                }
            });
        if let Some((generation, use_speech)) = prepared {
            if let Some(trace) = self.gui_traces.get(generation).cloned() {
                self.capture_trace = Some(AudioTrace::for_operation(
                    trace,
                    trace_origin,
                    self.audio_capture_log.clone(),
                ));
            }
            self.capture_failure_until = None;
            self.recorded_menu = match start {
                GuiStartOrigin::Menu { controls, .. } => Some(controls.clone()),
                _ => None,
            };
            self.overlay_origin_pid = origin;
            if acceptance.is_some() {
                self.enqueue_permissions(generation, existing_grants(self) == (true, true), false);
                return;
            }
            #[cfg(debug_assertions)]
            if self.audio_lane.fixture.is_some() {
                let _ = self.events_tx.send((
                    generation,
                    AudioEvent::Permissions {
                        microphone: self.capture_permission_status().0 == "authorized",
                        speech: false,
                    },
                ));
                return;
            }
            request_permissions(generation, self.events_tx.clone(), use_speech);
        }
    }
    /// Use the pinned local capture path and keep the result off delivery/history surfaces.
    pub(crate) fn start_first_run_trial(&mut self, source: SessionSource) {
        let permissions = self.capture_permission_status();
        if source.is_local()
            && permissions.0 == "authorized"
            && let Some(generation) =
                self.start_pinned_with_permissions(source, self.language.clone(), false, || {
                    permissions
                })
        {
            self.first_run_trial = Some((generation, String::new()));
        }
    }

    pub(crate) fn first_run_trial(&self) -> Option<&str> {
        self.first_run_trial
            .as_ref()
            .filter(|(generation, _)| self.state.accepts(*generation))
            .map(|(_, text)| text.as_str())
    }

    pub(crate) fn close_first_run_trial(&mut self) {
        if self.first_run_trial().is_some() && !self.state.can_start() {
            self.cancel();
        }
        self.first_run_trial = None;
    }

    /// Start a background-pinned source without changing GUI preferences.
    /// Only an accepted start returns a generation that a CLI operation may own.
    pub(crate) fn start_pinned(
        &mut self,
        source: SessionSource,
        language: String,
        automatic: bool,
    ) -> Option<u64> {
        let permissions = self.capture_permission_status();
        self.start_pinned_with_permissions(source, language, automatic, || permissions)
    }
    pub(crate) fn accessibility_trusted(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.audio_lane.fixture.is_some() {
            return false;
        }
        Delivery::trusted()
    }

    pub(crate) fn capture_permission_status(&self) -> (&'static str, &'static str) {
        #[cfg(debug_assertions)]
        if let Some(fixture) = &self.audio_lane.fixture {
            return (
                if fixture.authorized() {
                    "authorized"
                } else {
                    "denied"
                },
                "denied",
            );
        }
        if self.acceptance.is_some() {
            return (Recorder::microphone_permission_status(), "notRequired");
        }
        Recorder::permission_status()
    }

    pub(crate) fn start_pinned_with_permissions(
        &mut self,
        source: SessionSource,
        language: String,
        automatic: bool,
        permissions: impl FnOnce() -> (&'static str, &'static str),
    ) -> Option<u64> {
        let (generation, use_speech) = self.prepare_start(source, language, automatic)?;
        let capture = AudioTrace::new(generation, Origin::Pinned, self.audio_capture_log.clone());
        self.gui_traces.add(capture.operation().clone());
        self.capture_trace = Some(capture);
        self.capture_failure_until = None;
        // CLI operations consume existing grants only. Speech is optional;
        // an undecided grant must not open an authorization dialog.
        let (microphone, speech) = permissions();
        self.enqueue_permissions(
            generation,
            microphone == "authorized",
            use_speech && speech == "authorized",
        );
        Some(generation)
    }

    fn enqueue_permissions(&self, generation: u64, microphone: bool, speech: bool) {
        let _ = self
            .events_tx
            .send((generation, AudioEvent::Permissions { microphone, speech }));
    }

    fn prepare_start(
        &mut self,
        source: SessionSource,
        language: String,
        automatic: bool,
    ) -> Option<(u64, bool)> {
        self.prepare_start_with(
            StartProfile::Pinned(source, language),
            automatic,
            |delivery| delivery.begin_in_application_reporting(None, None, None),
        )
    }
    fn target_bundle_id(target: Option<&ApplicationTarget>) -> Option<&str> {
        target
            .filter(|target| target.pid > 0 && target.pid as u32 != std::process::id())
            .map(|target| target.bundle.as_str())
    }

    pub(crate) fn app_rule_for_target(
        &self,
        target: Option<&ApplicationTarget>,
    ) -> AppRuleSelection<'_> {
        self.workflows
            .app_rules
            .selection(Self::target_bundle_id(target), &self.workflows.presets)
    }

    pub(crate) fn requires_app_local_source(&self, target: Option<&ApplicationTarget>) -> bool {
        matches!(
            self.app_rule_for_target(target),
            AppRuleSelection::Application {
                local_source: true,
                ..
            } | AppRuleSelection::MissingLocalScene(_)
        )
    }

    fn gui_profile(
        &mut self,
        target: Option<&ApplicationTarget>,
        trigger: GuiTrigger,
    ) -> Option<GuiProfile> {
        let (dictionary, output) = (
            self.workflows.dictionary_enabled,
            self.workflows.output_rules,
        );
        if self.acceptance.is_some()
            && !matches!(self.catalog.snapshot(&self.source_id), Ok(SessionSource::Local(model))
                if self.source_id == crate::local_models::WHISPER
                    && model.kind == crate::local_models::ModelKind::Whisper)
        {
            self.reject_gui_start(
                "Acceptance requires the verified local Whisper source.",
                BlockReason::SourceUnavailable,
                trigger,
            );
            return None;
        }
        let (dictionary, output, label, local_preset) = match self.app_rule_for_target(target) {
            AppRuleSelection::Global => (
                dictionary,
                output,
                self.workflows.app_rules.enabled.then(|| "全局规则".into()),
                None,
            ),
            AppRuleSelection::Manual(name) => (
                dictionary,
                output,
                Some(format!("手动场景「{name}」")),
                None,
            ),
            AppRuleSelection::Application {
                preset,
                local_source,
            } => (
                preset.dictionary_enabled,
                preset.output_rules,
                Some(format!("场景「{}」", preset.name)),
                local_source.then_some(preset),
            ),
            AppRuleSelection::MissingLocalScene(name) => {
                let error =
                    format!("场景「{name}」已不存在。请检查应用输出规则；不会改用全局来源。");
                self.reject_app_local_start(
                    BlockReason::SourceUnavailable,
                    error,
                    trigger,
                    target,
                    name.to_owned(),
                    None,
                );
                return None;
            }
        };
        let (source, source_id, language, app_assets) = if let Some(preset) = local_preset {
            let prepared = match preset.app_local_model(&self.catalog) {
                Ok(model) => preset.stage_app_local_source(&model).map_err(|failure| {
                    (
                        BlockReason::SourceUnavailable,
                        failure.message,
                        FailedAppPreparation::Stage(model, failure.inputs),
                    )
                }),
                Err((reason, error)) => Err((reason, error, FailedAppPreparation::Preflight)),
            };
            match prepared {
                Ok((source, assets)) => (source, &preset.source_id, &preset.language, Some(assets)),
                Err((reason, error, preparation)) => {
                    let failed = FailedAppModel {
                        source_id: preset.source_id.clone(),
                        language: preset.language.clone(),
                        preparation,
                    };
                    self.reject_app_local_start(
                        reason,
                        error,
                        trigger,
                        target,
                        preset.name.clone(),
                        Some(failed),
                    );
                    return None;
                }
            }
        } else {
            match self
                .catalog
                .snapshot(&self.source_id)
                .and_then(SessionSource::pin)
            {
                Ok(source) => (source, &self.source_id, &self.language, None),
                Err(error) => {
                    self.reject_gui_start(&error, BlockReason::SourceUnavailable, trigger);
                    return None;
                }
            }
        };
        let mut context = GuiResultContext::at_start(
            &source,
            language,
            &self.catalog,
            source_id,
            local_preset.is_some(),
        );
        context.app_rule = label;
        context.target_bundle_id = Self::target_bundle_id(target)
            .filter(|id| crate::dictation_app_rules::valid_bundle_id(id))
            .map(str::to_owned);
        Some(GuiProfile {
            source,
            app_assets,
            language: language.clone(),
            context,
            output: self.workflows.output_for_target(
                dictionary,
                output,
                Self::target_bundle_id(target),
            ),
        })
    }
    fn prepare_gui_start(
        &mut self,
        start: GuiStartOrigin<'_>,
        frontmost: Option<&ApplicationTarget>,
        capture_target: impl FnOnce(
            &mut Delivery,
            Option<&ApplicationTarget>,
            &mut crate::delivery::OriginalApplication,
        ) -> Result<(), String>,
        panel_focus: impl FnOnce(Option<&ApplicationTarget>) -> Option<crate::delivery::HistoryFocus>,
    ) -> Option<(u64, bool)> {
        let (rule_target, expected) = match start {
            GuiStartOrigin::Shortcut(target) | GuiStartOrigin::Menu { target, .. } => {
                (target, target)
            }
            GuiStartOrigin::Frontmost | GuiStartOrigin::FrontmostWithoutHistory => {
                let matched = matches!(
                    self.app_rule_for_target(frontmost),
                    AppRuleSelection::Application { .. }
                );
                let scoped = self.workflows.dictionary_enabled
                    && Self::target_bundle_id(frontmost).is_some_and(|id| {
                        self.workflows
                            .rules
                            .iter()
                            .any(|rule| !rule.paused && rule.bundle_id.as_deref() == Some(id))
                    });
                (frontmost, frontmost.filter(|_| matched || scoped))
            }
        };
        let mut original = crate::delivery::OriginalApplication::default();
        let previous = self.state.generation();
        let prepared = self.prepare_start_with(
            StartProfile::Gui(rule_target, start.trace_origin()),
            self.automatic,
            |delivery| capture_target(delivery, expected, &mut original),
        );
        if let Some(name) = original.name {
            self.gui_result_context.target = Some(name);
        }
        if let GuiStartOrigin::Shortcut(target) = start
            && self.state.generation() != previous
        {
            use crate::status_overlay::TargetHint;
            let rejected = self.gui_owns_delivery && self.delivery.capture_failed();
            if prepared.is_some() {
                // Preserve identities before any preview, stop flush or idle
                // check can synchronously release the delivery monitor.
                if self.gui_owns_delivery && !self.delivery.original_focus_unavailable() {
                    self.shortcut_watch = original
                        .shortcut
                        .as_ref()
                        .and_then(|pin| pin.dismissal_watch(rejected));
                }
                let start = if rejected {
                    ShortcutStart::WithoutInput
                } else {
                    ShortcutStart::Accepted
                };
                self.shortcut_start = Some((self.state.generation(), start));
            } else if rejected {
                match self.delivery.failure_stage() {
                    Some("accessibility") => self
                        .show_shortcut_refusal(TargetHint::Permission, target.map(|app| app.pid)),
                    Some("application") => self.show_shortcut_refusal(TargetHint::NoTarget, None),
                    _ => {}
                }
            }
        }
        let (generation, _) = prepared?;
        self.shortcut_focus = original
            .shortcut
            .as_ref()
            .map(std::rc::Rc::downgrade)
            .unwrap_or_default();
        // The accepted start has already discarded the preceding candidate. Skip
        // history initialization entirely, including the in-memory latest result.
        if matches!(start, GuiStartOrigin::FrontmostWithoutHistory) {
            self.gui_result_context.without_history = true;
            if let Some(source) = &mut self.gui_result_context.source {
                source.push_str(" · 本轮不留历史");
            }
            return prepared;
        }
        let focus = match start {
            GuiStartOrigin::Shortcut(None) | GuiStartOrigin::Menu { target: None, .. } => None,
            _ if self.automatic => original.history_focus,
            _ => panel_focus(rule_target),
        };
        self.begin_recent_dictation(generation, focus);
        prepared
    }

    fn prepare_start_with(
        &mut self,
        profile: StartProfile<'_>,
        automatic: bool,
        capture_target: impl FnOnce(&mut Delivery) -> Result<(), String>,
    ) -> Option<(u64, bool)> {
        if self.busy() {
            return None;
        }
        if self.audio_input_busy() {
            self.message = audio::AUDIO_BUSY.into();
            return None;
        }
        let trigger = match profile {
            StartProfile::Gui(_, origin) => Some(GuiTrigger { origin, automatic }),
            StartProfile::Pinned(..) => None,
        };
        let (source, language, app_assets, gui_settings) = match profile {
            StartProfile::Pinned(source, language) => (source, language, None, None),
            StartProfile::Gui(target, origin) => {
                let GuiProfile {
                    source,
                    app_assets,
                    language,
                    context,
                    output,
                } = self.gui_profile(target, GuiTrigger { origin, automatic })?;
                (source, language, app_assets, Some((context, output)))
            }
        };
        let gui = gui_settings.is_some();
        let text_processing = if let Some(trigger) = trigger {
            match self.text_processing.snapshot() {
                Ok(snapshot) => snapshot,
                Err(message) => {
                    self.reject_gui_start(&message, BlockReason::TranscriptionFailed, trigger);
                    self.gui_result_context.text_issue = Some(message);
                    return None;
                }
            }
        } else {
            None
        };
        if !voiceport_core::language::supported(&language)
            || matches!(&source, SessionSource::Local(model) if !model.kind.supports_language(&language))
        {
            let message = "所选模型不支持此语言，请更改语言或模型。";
            if let Some(trigger) = trigger {
                self.reject_gui_start(message, BlockReason::UnsupportedLanguage, trigger);
            } else {
                self.message = message.into();
            }
            return None;
        }
        self.detach_gui_delivery();
        self.gui_diagnostics.abandon_stages();
        self.delivery.clear();
        if self.delivery.has_pending() {
            self.wait_for_delivery();
            self.message = "正在确认上一轮输入，请稍后重新开始。".into();
            return None;
        }
        let generation = self.begin_session()?;
        self.first_run_trial = None;
        if let Some(trigger) = trigger {
            self.gui_traces.begin(generation, trigger.origin, automatic);
            self.begin_gui_receipt(generation, automatic);
            self.gui_owns_delivery = automatic;
        }
        if automatic {
            if gui {
                self.gui_diagnostics.preparation = Some(StageTimer::start(Instant::now));
            }
            let target = capture_target(&mut self.delivery);
            self.trace_clipboard_capture(generation);
            if !self.delivery.preparing_input() {
                self.gui_diagnostics.finish_preparation();
            }
            if let Err(message) = target {
                self.delivery_status = message.clone();
                self.observe_gui_delivery(true);
                if self.acceptance.is_some() || self.delivery.blocks_recording() {
                    self.report_gui_transcription(TranscriptionState::NotStarted, None);
                    self.mark_start_rejected(&message);
                    return None;
                }
            }
        }
        self.discard_recent_dictation_candidate();
        self.recorded_menu = None;
        self.recorded_text_processing = text_processing;
        self.recorded_output = Arc::new(if let Some((context, output)) = gui_settings {
            self.gui_result_context = context;
            if self.recorded_text_processing.is_some()
                && let Some(source) = self.gui_result_context.source.as_mut()
            {
                source.push_str(TEXT_PROCESSING_LABEL);
            }
            output
        } else {
            OutputPipeline::default()
        });
        self.cancel_capture(TraceOutcome::Cancelled);
        self.discard_recording();
        self.interrupted_recording = None;
        self.testing = false;
        self.recorded_language = language;
        self.recorded_source = source;
        self.recorded_app_assets = app_assets.map(Arc::new);
        self.recorded_microphone_uid = self.microphone_uid.clone();
        self.allow_delivery = automatic;
        let use_speech = self.recorded_source.uses_system_speech();
        self.message = if use_speech {
            "正在检查麦克风和本机语音识别权限…"
        } else {
            "正在检查麦克风权限；此来源无需系统语音识别权限…"
        }
        .into();
        Some((generation, use_speech))
    }
    /// Legacy selected-plugin fixture; GUI tests now use independent source IDs.
    #[cfg(test)]
    pub fn test_source(&mut self) {
        if self.busy() || self.discovering() {
            return;
        }
        let result = self
            .catalog
            .snapshot(&self.source_id)
            .and_then(|s| match s {
                SessionSource::Plugin(_) => s.pin(),
                _ => Err("内置样例测试适用于自定义服务或外部适配器；请选择一个配置实例。".into()),
            });
        let source = match result {
            Ok(s) => s,
            Err(e) => {
                self.message = e;
                return;
            }
        };
        let _ = self.test_pinned(source, self.language.clone());
    }
    pub(crate) fn test_pinned(&mut self, source: SessionSource, language: String) -> Option<u64> {
        if self.busy() {
            return None;
        }
        self.detach_gui_delivery();
        self.gui_diagnostics.abandon_stages();
        self.delivery.clear();
        self.discard_recording();
        self.interrupted_recording = None;
        self.latest_output.clear_notice();
        self.transcript.clear();
        self.visible_transcript = None;
        self.retained_gui_result = None;
        self.raw_transcript = None;
        self.recorded_text_processing = None;
        self.recorded_output = Arc::default();
        let generation = self.begin_session()?;
        self.discard_recent_dictation_candidate();
        self.state.permissions(generation, true);
        self.state.transcribe();
        self.testing = true;
        self.allow_delivery = false;
        self.recorded_source = source;
        self.recorded_language = language;
        self.submit();
        Some(generation)
    }
    pub(crate) fn stop_from_menu(&mut self, blocked: Option<crate::delivery::model::Failure>) {
        if let Some(controls) = &self.recorded_menu {
            controls.restoring_for_stop.set(false);
        }
        if let Some(failure) = blocked
            && self.gui_owns_delivery
            && matches!(self.state.phase, Phase::Recording | Phase::Transcribing)
        {
            self.delivery.block_menu_delivery(failure);
            self.gui_diagnostics.abandon_stages();
        }
        if self.state.phase == Phase::Recording {
            self.stop_with_source(StopSource::Menu);
        }
    }

    pub fn stop(&mut self) {
        self.stop_with_source(StopSource::Unknown);
    }

    pub(crate) fn poll_toggle_before_delivery(&self) -> bool {
        self.state.phase == Phase::Permissions
            || (self.state.phase == Phase::Recording
                && self.delivery.terminal_waits_for_final_text())
    }

    pub(crate) fn stop_from_toggle(&mut self, at: Option<Instant>) {
        if self.state.phase == Phase::Recording
            && self.capture_stop.is_none()
            && let Some(at) = at
        {
            self.delivery.confirm_shortcut_stop(at);
        }
        self.stop_with_source(StopSource::ShortcutToggle);
    }

    pub(crate) fn stop_with_source(&mut self, source: StopSource) {
        let opening = self.opening_microphone();
        if !opening && (self.state.phase != Phase::Recording || self.capture_stop.is_some()) {
            return;
        }
        let gui_trace = self.gui_traces.get(self.state.generation());
        let control_trace = if source == StopSource::Control
            && !opening
            && self.gui_diagnostics.capture_pending != Some(self.state.generation())
        {
            self.current_capture_trace()
                .map(|trace| trace.operation().clone())
        } else {
            None
        };
        if let Some(trace) = gui_trace.or(control_trace.as_ref()) {
            trace.record(TraceEvent::StopRequested { source });
        }
        if opening {
            self.cancel();
            return;
        }
        self.started = None;
        if let Some(capture) = &self.capture {
            match capture.stop() {
                Ok(()) => {
                    self.capture_stop = Some(CaptureStop {
                        deadline: Instant::now() + audio::WAIT,
                        control_trace,
                    });
                    self.state.transcribe();
                    self.message = "正在停止麦克风并完成录音…".into();
                }
                Err(error) => {
                    let message = self.describe_audio_failure(
                        error,
                        Some(AudioStage::Stopping),
                        AudioOutcome::Failed,
                    );
                    self.fail_capture(message);
                }
            }
            return;
        }
        #[cfg(test)]
        let recording = self.stop_fixture_capture();
        #[cfg(not(test))]
        let recording = Err("当前没有录音。".into());
        self.finish_capture(recording);
    }
    fn finish_capture(&mut self, recording: Result<Arc<Recording>, String>) {
        match recording {
            Ok(recording) => {
                if self.recorded_menu.is_none()
                    && self.recorded_text_processing.is_none()
                    && self.recorded_output.is_identity()
                {
                    self.delivery_status = self.delivery.finish_preview();
                } else if self.allow_delivery && self.delivery.failure_stage().is_none() {
                    self.delivery_status = "文字处理完成后，再输入最终文字。".into();
                }
                self.recording = Some(recording);
                self.state.transcribe();
                if self.current_gui_receipt().is_some() {
                    self.gui_diagnostics.start_overlay_stage();
                }
                if self.recorded_source.is_local() && self.active.is_some() {
                    let generation = self.state.generation();
                    if let Some(active) = self.active.as_mut()
                        && active.generation == generation
                        && self.state.phase == Phase::Transcribing
                        && !active.cancel.is_cancelled()
                        && let Some(sender) = active.text_receipt.take()
                    {
                        let _ = sender.send(generation);
                    }
                    self.message = "正在本地处理剩余音频并完成最终转写…".into();
                } else {
                    self.submit();
                }
            }
            Err(message) => self.fail_capture(message),
        }
    }
    fn fail_capture(&mut self, message: String) {
        self.settle_capture_failure(message, None);
    }

    fn trial_failure_message(&self, mut message: String) -> String {
        if self.first_run_trial().is_some() {
            message.push_str(" 请重新试录。");
        }
        message
    }

    fn settle_capture_failure(&mut self, mut message: String, fragment: Option<Arc<Recording>>) {
        // A live local job must still settle before a separate explicit request
        // can use the finalized fragment; its old completion is not a result.
        self.started = None;
        let lost = fragment.is_some() || self.capture_has_input_loss();
        self.cancel_capture(TraceOutcome::Failed);
        let fragment = fragment.filter(|_| self.first_run_trial().is_none());
        let offered = fragment.is_some();
        self.recording = fragment;
        self.interrupted_recording =
            offered.then(|| InterruptedRecording::new(self.state.generation()));
        if offered {
            message.push_str(" 已保留有声片段；未自动转写或发送。");
        }
        if lost {
            self.delivery.stop_interrupted_preview();
            self.allow_delivery = false;
            self.discard_recent_dictation_candidate();
            self.delivery_status = "已停止自动输入；原输入框可能已有实时文字，请先检查。".into();
        }
        self.state.phase = Phase::Failed;
        if let Some(active) = &self.active {
            active.cancel.cancel();
            self.stop_failure = Some(message.clone());
            self.state.phase = Phase::Stopping;
        }
        self.state.retry_available = offered;
        self.message = self.trial_failure_message(message);
        self.report_gui_transcription(
            TranscriptionState::Failed,
            Some(if offered {
                BlockReason::InterruptedPanelOnly
            } else {
                BlockReason::CaptureFailed
            }),
        );
        self.gui_diagnostics.abandon_stages();
        self.delivery.retain_preview();
        self.wait_for_delivery();
    }
    pub(crate) fn microphone_route(&self) -> Option<String> {
        self.capture_route.clone()
    }
    /// Return this attempt's Trace ID even when the audio worker fails to start.
    pub(crate) fn start_microphone_test(&mut self) -> Option<operations::TraceId> {
        if self.busy() {
            return None;
        }
        let trace = operations::Trace::start(
            self.operation_journal.clone(),
            OperationKind::MicrophoneTest,
            None,
            None,
        );
        trace.stage(OperationStage::Opening, None, None);
        match crate::audio::level::Job::start_with_trace(
            &self.audio_lane,
            self.microphone_uid.clone(),
            Some(trace.clone()),
        ) {
            Ok(test) => {
                self.microphone_test_start_error = None;
                self.microphone_test_status = "正在打开麦克风…".into();
                self.microphone_test_fault = None;
                self.microphone_test_reading = None;
                self.microphone_test_revalidated = false;
                self.last_microphone_test = Some(test.id.clone());
                self.last_microphone_test_trace = Some(trace.clone());
                self.microphone_test = Some(test);
                self.poll_microphone_test();
            }
            Err(error) => {
                trace.finished(
                    OperationOutcome::Failed,
                    None,
                    Some(OperationReason::StartFailed),
                    None,
                );
                // A rejected start has no operation ID. Keep the last test's detail.
                self.microphone_test_start_error = Some(error);
            }
        }
        Some(trace.id())
    }
    pub(crate) fn microphone_test_running(&self) -> bool {
        self.microphone_test.is_some()
    }
    pub(crate) fn microphone_test_measuring(&self) -> bool {
        self.microphone_test
            .as_ref()
            .is_some_and(crate::audio::level::Job::measuring)
    }
    pub(crate) fn microphone_test_id(&self) -> Option<&str> {
        self.microphone_test.as_ref().map(|test| test.id.as_str())
    }
    pub(crate) fn microphone_test_status(&self) -> &str {
        self.microphone_test_start_error
            .as_deref()
            .unwrap_or(&self.microphone_test_status)
    }
    pub(crate) fn last_microphone_test_id(&self) -> Option<&str> {
        self.last_microphone_test.as_deref()
    }
    fn is_last_microphone_test(&self, operation: Option<&str>) -> bool {
        operation.is_some() && operation == self.last_microphone_test_id()
    }
    pub(crate) fn microphone_test_detail(&self, operation: Option<&str>) -> Option<&str> {
        self.is_last_microphone_test(operation)
            .then_some(self.microphone_test_status.as_str())
    }
    pub(crate) fn microphone_test_reading(
        &self,
        operation: Option<&str>,
        now: Instant,
    ) -> Option<(crate::audio::level::Reading, Instant)> {
        if !self.is_last_microphone_test(operation) {
            return None;
        }
        self.microphone_test.as_ref().map_or_else(
            || self.microphone_test_reading.clone(),
            |test| test.reading().map(|reading| (reading, now)),
        )
    }

    pub(crate) fn microphone_test_fault(
        &self,
        operation: Option<&str>,
    ) -> Option<crate::audio::level::Fault> {
        if self.is_last_microphone_test(operation) {
            self.microphone_test_fault
        } else {
            None
        }
    }
    pub(crate) fn microphone_test_revalidated(&self, operation: Option<&str>) -> bool {
        self.is_last_microphone_test(operation)
            && self.microphone_test.as_ref().map_or(
                self.microphone_test_revalidated,
                crate::audio::level::Job::startup_revalidated,
            )
    }
    pub(crate) fn microphone_test_trace_id(
        &self,
        operation: Option<&str>,
    ) -> Option<operations::TraceId> {
        self.microphone_test_trace(operation)
            .map(operations::Trace::id)
    }
    pub(crate) fn microphone_test_trace_write_failed(
        &self,
        operation: Option<&str>,
    ) -> Option<bool> {
        self.microphone_test_trace(operation)
            .map(operations::Trace::write_failed)
    }
    fn microphone_test_trace(&self, operation: Option<&str>) -> Option<&operations::Trace> {
        self.last_microphone_test_trace
            .as_ref()
            .filter(|_| self.is_last_microphone_test(operation))
    }
    pub(crate) fn stop_microphone_test(&mut self) {
        if let Some(test) = self.microphone_test.take() {
            let (revalidated, reading) = test.stop();
            self.microphone_test_revalidated = revalidated;
            self.microphone_test_reading = reading;
            self.microphone_test_status = "电平测试已停止。".into();
        }
    }
    fn poll_microphone_test(&mut self) {
        if let Some(test) = self.microphone_test.as_mut() {
            match test.status(Instant::now()) {
                Ok(Some(detail)) => self.microphone_test_status = detail,
                Ok(None) => {}
                Err(end) => {
                    self.stop_microphone_test();
                    self.microphone_test_status = end.detail;
                    self.microphone_test_fault = end.fault;
                }
            }
        }
    }
    pub(crate) fn has_retained_recording(&self) -> bool {
        self.recording.is_some()
    }
    pub(crate) fn can_retry_recording(&self) -> bool {
        !self.busy()
            && self.active.is_none()
            && self.cleanup.is_none()
            && !self.testing
            && self.recording.is_some()
            && self.state.phase == Phase::Failed
            && self.state.retry_available
            && self
                .failed_retry
                .as_ref()
                .is_none_or(|window| !window.expired())
            && self.interrupted_recording.is_none()
    }

    pub(crate) fn gui_failed_recording(&self) -> Option<(u64, &Arc<Recording>)> {
        let receipt = self.gui_receipt.as_ref()?;
        if !self.can_retry_recording()
            || !self.state.accepts(receipt.generation)
            || receipt.transcription != TranscriptionState::Failed
            || self.audio_input_busy()
            || self.capture.is_some()
            || self.capture_stop.is_some()
            || self.deferred_completion.is_some()
            || self.delivery_settle.is_some()
            || self.first_run_trial().is_some()
        {
            return None;
        }
        Some((receipt.generation, self.recording.as_ref()?))
    }

    pub(crate) fn toggle_failed_recording_playback(&mut self, generation: u64) {
        if self.playback.playing(generation) {
            self.playback.stop();
            return;
        }
        if let Some((current, recording)) = self.gui_failed_recording()
            && current == generation
        {
            let recording = Arc::clone(recording);
            self.playback.start(generation, &recording);
        }
    }

    pub(crate) fn stop_playback(&mut self) {
        self.playback.stop();
    }

    pub(crate) fn is_playing_recording(&self) -> bool {
        self.playback.playing(self.state.generation())
    }

    pub(crate) fn playback_failed(&self) -> bool {
        self.playback.failed(self.state.generation())
    }

    pub(crate) fn discard_gui_recording(
        &mut self,
        generation: u64,
        expected: &std::sync::Weak<Recording>,
    ) -> Option<&'static str> {
        let (current, recording) = self
            .gui_failed_recording()
            .or_else(|| self.comparison_offer())?;
        if current != generation || !expected.ptr_eq(&Arc::downgrade(recording)) {
            return None;
        }
        self.playback.stop();
        let recording = match Arc::try_unwrap(self.recording.take()?) {
            Ok(recording) => recording,
            Err(shared) => {
                self.recording = Some(shared);
                return Some("录音仍在使用，未放弃。请稍后再试。");
            }
        };
        self.state.retry_available = false;
        self.discard_recording();
        Some(if recording.discard_finalized() {
            "已放弃本轮录音，无法再重试。"
        } else {
            "已取消重试，但无法确认录音已清除。"
        })
    }

    pub(crate) fn fragment_offer(&self) -> Option<(u64, &str, &SessionSource, &str)> {
        let fragment = self.interrupted_recording.as_ref()?;
        (!self.busy()
            && !self.audio_lane.busy()
            && self.active.is_none()
            && self.cleanup.is_none()
            && self.state.phase == Phase::Failed
            && self.state.accepts(fragment.generation)
            && self.recording.is_some())
        .then_some((
            fragment.generation,
            &fragment.confirmation,
            &self.recorded_source,
            &self.recorded_language,
        ))
        .map(|(generation, confirmation, source, language)| {
            (generation, confirmation.as_str(), source, language.as_str())
        })
    }

    pub(crate) fn gui_retry_sends_text(&self) -> bool {
        self.recorded_text_processing.is_some()
    }

    pub(crate) fn gui_retry_offer(&self) -> Option<(u64, &SessionSource, &str)> {
        let (generation, _) = self.gui_failed_recording()?;
        Some((generation, &self.recorded_source, &self.recorded_language))
    }

    pub(crate) fn gui_fragment_retained(&self) -> bool {
        self.fragment_generation(self.state.generation())
            && self.recording.is_some()
            && self
                .gui_receipt
                .as_ref()
                .is_some_and(|r| r.generation == self.state.generation())
    }

    pub(crate) fn fragment_generation(&self, generation: u64) -> bool {
        self.interrupted_recording
            .as_ref()
            .is_some_and(|fragment| fragment.generation == generation)
    }

    pub(crate) fn transcribe_fragment(&mut self, confirmation: &str) -> bool {
        if self
            .fragment_offer()
            .is_none_or(|(_, token, _, _)| token != confirmation)
        {
            return false;
        }
        if !self.audio_lane.microphone_authorized() {
            self.interrupted_recording = None;
            self.discard_recording();
            self.state.retry_available = false;
            self.message = "无法确认麦克风权限；未转写录音片段。".into();
            return false;
        }
        self.retry_retained(true, None)
    }

    pub fn retry(&mut self) -> bool {
        self.can_retry_recording() && self.retry_retained(false, None)
    }

    fn retry_retained(
        &mut self,
        incomplete: bool,
        selection: Option<(SessionSource, GuiResultContext)>,
    ) -> bool {
        self.playback.stop();
        if selection.is_none()
            && !incomplete
            && let Some(snapshot) = &self.recorded_text_processing
            && !snapshot.authorized_by(&self.text_processing)
        {
            self.message = "文字处理设置已改变，录音已保留。请重新开始听写。".into();
            return false;
        }
        if selection.is_none()
            && let Some(assets) = &self.recorded_app_assets
            && let Err(error) = assets.verify()
        {
            self.message = format!("原本机模型的快照已不可用，录音已保留。{error}");
            self.gui_result_context.app_source_issue = Some(self.message.clone());
            return false;
        }
        let gui = self.current_gui_receipt().is_some();
        let previous = self.state.generation();
        let second = self
            .failed_retry
            .as_ref()
            .is_some_and(|window| window.stage == failed_retry::ComparisonStage::Second);
        let next = if second {
            self.state.retry_for_comparison()
        } else {
            self.state.retry()
        };
        let Some(generation) = next else {
            if second {
                self.discard_recording();
            }
            return false;
        };
        if second && let Some(receipt) = self.gui_dictation_receipt() {
            self.retained_gui_result = Some(RetainedGuiResult {
                diagnostics: self.gui_diagnostics.projection(&receipt),
                receipt,
                context: std::mem::take(&mut self.gui_result_context),
            });
        }
        if let Some(window) = &mut self.failed_retry {
            window.begin_attempt(selection, &mut self.gui_result_context);
        }
        if incomplete {
            self.interrupted_recording = Some(InterruptedRecording::new(generation));
        }
        self.detach_gui_delivery();
        self.gui_traces.continue_from(previous, generation);
        self.gui_traces
            .record(generation, TraceEvent::RetryRequested { incomplete });
        if gui && let Some(receipt) = self.gui_receipt.as_mut() {
            receipt.generation = generation;
            self.gui_result_context.transcription_issue = None;
            receipt.transcription = TranscriptionState::Pending;
            receipt.block_reason = Some(if incomplete {
                BlockReason::InterruptedPanelOnly
            } else {
                BlockReason::RetryPanelOnly
            });
            self.overlay_origin_pid = Self::foreground_pid();
            self.gui_diagnostics.start_overlay_stage();
            self.gui_diagnostics.overlay_focus_lost = false;
            self.gui_diagnostics.timings = StageTimings {
                capture_first_frame: self.gui_diagnostics.timings.capture_first_frame,
                ..StageTimings::default()
            };
            if !incomplete && !second {
                self.retry_recent_dictation(previous, generation);
            }
        }
        self.gui_diagnostics.abandon_stages();
        if !incomplete {
            self.delivery.clear();
        }
        self.allow_delivery = false;
        self.submit();
        self.active.is_some()
    }
    fn submit(&mut self) {
        self.submit_input(None);
    }
    fn submit_input(&mut self, incoming: Option<Incoming>) {
        let selection = self.selected_retry_source().cloned();
        let selected = selection.is_some();
        let source = selection.unwrap_or_else(|| self.recorded_source.clone());
        let result = (|| {
            if self.worker.is_none() {
                self.worker = Some(Worker::new()?);
            }
            let cancel = CancellationToken::new();
            let recording = self.recording.clone();
            if recording.is_none() && !self.testing {
                return Err("录音已不可用。".to_string());
            }
            let custody = Custody::default();
            // These local clones survive send and are installed synchronously in
            // Controller. No worker/channel path can become the sole custodian.
            let retained_recording = recording.clone();
            let generation = self.state.generation();
            let retry_deadline = self
                .failed_retry
                .as_ref()
                .map(|window| window.deadline.clone());
            let mut text_receipt = None;
            let text_processing =
                if selected || self.testing || self.fragment_generation(generation) {
                    None
                } else {
                    self.recorded_text_processing.clone().map(|snapshot| {
                        let (pending, sender) =
                            crate::text_processing::Pending::new(snapshot, retry_deadline.clone());
                        if incoming.is_some() {
                            text_receipt = Some(sender);
                        } else if self.state.phase == Phase::Transcribing && recording.is_some() {
                            // File-based jobs start only after Stop or an explicit retry of that lease.
                            let _ = sender.send(generation);
                        }
                        pending
                    })
                };
            let job = Job {
                output: if selected {
                    Arc::default()
                } else {
                    self.recorded_output.clone()
                },
                text_processing,
                generation,
                recording,
                custody: custody.clone(),
                sample: self.testing,
                retry_connection: matches!(source, SessionSource::ChatGpt)
                    && !self.testing
                    && self.first_run_trial().is_none()
                    && self.acceptance.is_none()
                    && self.gui_receipt.as_ref().is_some_and(|receipt| {
                        receipt.session == generation && receipt.generation == generation
                    }),
                language: self.recorded_language.clone(),
                proxy: if matches!(source, SessionSource::ChatGpt) {
                    crate::proxy::https_proxy()
                } else {
                    None
                },
                cancel: cancel.clone(),
                source: source.clone(),
                app_assets: if selected {
                    None
                } else {
                    self.recorded_app_assets.clone()
                },
                incoming,
                partial: self.partial.clone(),
                incomplete: self.fragment_generation(self.state.generation()),
                retry_deadline,
                trace: self
                    .current_gui_trace()
                    .filter(|trace| trace.generation() == generation)
                    .cloned(),
            };
            if job.check_retry_deadline().is_err() {
                return Ok(false);
            }
            self.active = Some(ActiveJob {
                text_receipt,
                generation,
                cancel,
                custody,
                _recording: retained_recording,
            });
            match self.worker.as_ref().unwrap().jobs.try_send(job) {
                Ok(()) => {}
                Err(TrySendError::Disconnected(_)) => {
                    self.active = None; // Rejected Job never reached a worker.
                    self.worker = None;
                    return Err(if self.first_run_trial().is_some() {
                        "转写线程已退出。"
                    } else {
                        "转写线程已退出，请手动重试。"
                    }
                    .into());
                }
                Err(TrySendError::Full(_)) => {
                    self.active = None;
                    return Err(if self.first_run_trial().is_some() {
                        "转写线程仍忙。"
                    } else {
                        "转写线程仍忙，请稍后手动重试。"
                    }
                    .into());
                }
            }
            Ok::<bool, String>(true)
        })();
        match result {
            Ok(false) => {
                self.cancel();
                self.message = "本轮录音已到期，无法再重试。".into();
            }
            Ok(true) => {
                self.message = if source.is_local() {
                    "正在载入本地模型并处理音频…"
                } else if matches!(source, SessionSource::Plugin(_)) {
                    if self.testing {
                        "正在发送内置一秒静音样例；未启用麦克风，可取消。"
                    } else {
                        "正在使用所选插件完成停止后转写…"
                    }
                } else {
                    "正在使用 ChatGPT 完成最终转写…"
                }
                .into()
            }
            Err(message) => {
                if self.state.phase == Phase::Recording {
                    self.fail_capture(message);
                    return;
                }
                self.state.phase = Phase::Failed;
                self.state.retry_available = self.recording.is_some();
                self.message = self.trial_failure_message(message);
                let error = Failure::classified(
                    self.message.clone(),
                    source.trace_source(),
                    FailureStage::Dispatch,
                    FailureReason::Local,
                );
                self.report_transcription_failure(&error, None);
                self.gui_diagnostics.abandon_stages();
                self.delivery.retain_preview();
                self.wait_for_delivery();
            }
        }
    }
    fn wait_for_delivery(&mut self) {
        if self.delivery.has_pending()
            && matches!(self.state.phase, Phase::Idle | Phase::Ready | Phase::Failed)
        {
            self.delivery_settle = Some(self.state.phase);
            self.state.phase = Phase::Delivering;
        }
    }
    fn block_cleanup(&mut self, mut error: Failure) {
        if self.cleanup.is_none() {
            let Some(active) = &self.active else {
                return;
            };
            self.cleanup = Some(CleanupBlock {
                generation: active.generation,
                custody: active.custody.clone(),
                cancelled: self.state.phase == Phase::Stopping,
                original_error: error.message.clone(),
                observation: None,
            });
        }
        if error.evidence.is_none() {
            error = Failure::classified(
                error.message,
                self.selected_retry_source()
                    .unwrap_or(&self.recorded_source)
                    .trace_source(),
                FailureStage::Cleanup,
                FailureReason::Unknown,
            );
        }
        error.cleanup = self.cleanup.as_ref().map(|block| block.custody.clone());
        self.report_transcription_failure(&error, None);
        self.state.phase = Phase::Stopping;
        self.state.retry_available = false;
        self.allow_delivery = false;
        self.delivery_settle = None;
        self.gui_diagnostics.abandon_stages();
        self.delivery.clear();
        self.started = None;
        self.cancel_capture(TraceOutcome::Failed);
        self.show_cleanup_warning();
    }
    fn show_cleanup_warning(&mut self) {
        if let Some(block) = &self.cleanup {
            self.message = format!("{}{CLEANUP_WARNING}", block.original_error);
        }
    }
    fn request_cleanup_observation(&mut self) {
        let Some(block) = &mut self.cleanup else {
            return;
        };
        if block.observation.is_some() {
            return;
        }
        let Some(active) = &self.active else {
            return;
        };
        if active.generation != block.generation || !active.custody.same_owner(&block.custody) {
            return;
        }
        let custody = block.custody.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("voiceport-cleanup-check".into())
            .spawn(move || {
                let _ = sender.send(custody.observe_once());
            }) {
            Ok(_) => {
                block.observation = Some(receiver);
                self.message = format!(
                    "{}正在检查一次；清理尚未确认，录音仍被保留。",
                    block.original_error
                );
            }
            Err(_) => self.show_cleanup_warning(),
        }
    }
    fn poll_cleanup_observation(&mut self) {
        let result = self
            .cleanup
            .as_ref()
            .and_then(|block| block.observation.as_ref())
            .map(|receiver| receiver.try_recv());
        match result {
            Some(Ok(true))
                if self.active.as_ref().is_some_and(|active| {
                    !active.custody.unresolved()
                        && self.cleanup.as_ref().is_some_and(|block| {
                            active.generation == block.generation
                                && active.custody.same_owner(&block.custody)
                        })
                }) =>
            {
                let block = self.cleanup.take().expect("matching cleanup observation");
                self.active = None;
                if block.cancelled {
                    self.finish_stopping();
                    if self.state.phase == Phase::Idle {
                        self.message =
                            format!("{}插件清理已确认；听写已取消。", block.original_error);
                    }
                } else {
                    self.state.phase = Phase::Failed;
                    if self
                        .failed_retry
                        .as_ref()
                        .is_some_and(|window| window.stage == failed_retry::ComparisonStage::Second)
                    {
                        self.discard_recording();
                    }
                    self.state.retry_available = self.recording.is_some();
                    if self.current_gui_receipt().is_some_and(|receipt| {
                        receipt.generation == block.generation
                            && receipt.transcription == TranscriptionState::Failed
                    }) {
                        self.offer_gui_recovery(block.generation);
                    }
                    self.message = format!("{}插件清理已确认；未重试转写。", block.original_error);
                }
            }
            Some(Ok(_)) | Some(Err(TryRecvError::Disconnected)) => {
                if let Some(block) = &mut self.cleanup {
                    block.observation = None;
                }
                self.show_cleanup_warning();
            }
            Some(Err(TryRecvError::Empty)) | None => {}
        }
    }
    pub fn cancel(&mut self) {
        self.playback.stop();
        self.comparison = None;
        if self.cancel_repaste() {
            return;
        }
        if self.file_jobs.busy() {
            return;
        }
        self.stop_microphone_test();
        if self.source_tests.busy() {
            self.source_tests.cancel();
            self.message = self.source_tests.summary();
            return;
        }
        if self.cleanup.is_some() {
            // This existing, enabled native action is an explicit observation
            // request. Neither polling nor repeated Quit flags call it for us.
            self.request_cleanup_observation();
            return;
        }
        if self.capture_has_input_loss() {
            self.delivery.stop_interrupted_preview();
        }
        let delivery_pending = self.delivery.has_pending();
        let gui_pending = self.current_gui_receipt().is_some_and(|receipt| {
            let pending = receipt.transcription == TranscriptionState::Pending;
            if !pending && delivery_pending {
                receipt.block_reason = Some(BlockReason::Cancelled);
            }
            pending
        });
        if gui_pending
            || delivery_pending
            || self.gui_fragment_retained()
            || self.can_retry_recording()
        {
            self.gui_traces
                .record(self.state.generation(), TraceEvent::CancelRequested);
        }
        if gui_pending {
            self.report_gui_transcription(
                TranscriptionState::Cancelled,
                Some(BlockReason::Cancelled),
            );
        }
        if !gui_pending && !delivery_pending {
            self.detach_gui_delivery();
        }
        self.shortcut_watch = None;
        self.stop_failure = None;
        self.interrupted_recording = None;
        self.delivery_settle = None;
        let worker_active = self.active.is_some();
        self.state.cancel(worker_active);
        self.first_run_trial = None;
        self.discard_recent_dictation_candidate();
        self.gui_diagnostics.abandon_stages();
        self.delivery.clear();
        self.observe_gui_delivery(!self.delivery.has_pending());
        self.observe_recent_dictation();
        self.started = None;
        self.cancel_capture(TraceOutcome::Cancelled);
        if let Some(active) = &self.active {
            active.cancel.cancel();
            self.message = "正在取消并释放录音…".into();
        } else {
            self.discard_recording();
            self.message = "听写已取消。".into();
        }
        self.wait_for_delivery();
    }
    pub(crate) fn cancel_released_shortcut(&mut self) {
        self.cancel();
        self.message = "准备期间已松开快捷键，未开始录音。".into();
    }

    fn capture_has_input_loss(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.input_lost() || (!self.opening_microphone() && self.capture_route.is_none())
        })
    }

    fn capture_suspends_preview(&self) -> bool {
        self.capture_stop.is_some() || self.capture_has_input_loss()
    }

    fn update_dictation_partial(&mut self, generation: u64, text: String) {
        if self.capture_suspends_preview() || self.first_run_trial().is_some() {
            return;
        }
        self.transcript = text;
        self.visible_transcript = Some(VisibleTranscript::Preview(generation));
        // Menu recording can temporarily give the popover focus during Stop.
        // Its final result uses the ordinary delivery guard after that handoff.
        // An append-only target also cannot undo raw partial text after correction.
        if self.recorded_menu.is_none()
            && self.recorded_text_processing.is_none()
            && self.recorded_output.is_identity()
        {
            self.delivery_status = self.delivery.preview(&self.transcript);
            self.observe_gui_delivery(false);
        }
    }

    fn apply_dictation_final(&mut self, text: String, processed: Option<String>) {
        self.copied_final_generation = None;
        self.copied_raw_generation = None;
        if self.selected_retry_source().is_some() {
            if self
                .failed_retry
                .as_ref()
                .is_some_and(|window| window.stage == failed_retry::ComparisonStage::Second)
                && let Some(first) = self.retained_gui_result()
                && let Some(current) = self.gui_receipt.as_ref()
                && first.receipt.session == current.session
                && first.receipt.generation != current.generation
                && !text.trim().is_empty()
            {
                self.comparison = Some(failed_retry::Comparison {
                    session: current.session,
                    first_generation: first.receipt.generation,
                    first_source: first.context.source_id.clone(),
                    second_generation: current.generation,
                    first: std::mem::take(&mut self.transcript),
                });
            }
            self.retained_gui_result = None;
            self.transcript = text;
            self.raw_transcript = None;
            return;
        }
        let body = processed.as_deref().unwrap_or(&text);
        // Only a truly empty body clears the original. Whitespace still follows
        // the frozen formatting rules, while delivery checks for visible text.
        if body.is_empty() {
            self.transcript.clear();
            self.raw_transcript = None;
            return;
        }
        let stages = self
            .recorded_output
            .process_completion(&text, processed.as_deref());
        if stages.expanded
            && let Some(source) = &mut self.gui_result_context.source
        {
            // Replace only our own suffix, preserving the audio destination, title
            // and the no-history marker added after the initial announcement.
            let suffix = if self.gui_result_context.without_history {
                " · 本轮不留历史"
            } else {
                ""
            };
            if self.recorded_text_processing.is_some()
                && let Some(base) = source
                    .strip_suffix(suffix)
                    .and_then(|s| s.strip_suffix(TEXT_PROCESSING_LABEL))
            {
                *source = format!("{base} · 整句在本机展开{suffix}");
            } else {
                source.push_str(" · 整句在本机展开");
            }
        }
        let corrected = stages.into_final();
        if corrected == text {
            self.transcript = text;
            self.raw_transcript = None;
        } else {
            self.transcript = corrected.into_owned();
            self.raw_transcript = Some(text);
        }
    }

    #[cfg(test)]
    pub fn poll(&mut self) {
        self.poll_with_start_gate(|_| true);
    }

    #[cfg(any(test, debug_assertions))]
    pub(crate) fn poll_with_start_gate(&mut self, start_allowed: impl FnMut(u64) -> bool) {
        self.poll_with_mute(start_allowed, None);
    }

    pub(crate) fn poll_with_mute(
        &mut self,
        start_allowed: impl FnMut(u64) -> bool,
        mute_key: Option<crate::shortcut::Shortcut>,
    ) {
        self.poll_inner(start_allowed, |c, speech, generation, local| {
            let trace = c.current_capture_trace().cloned().unwrap_or_else(|| {
                AudioTrace::new(generation, Origin::Other, c.audio_capture_log.clone())
            });
            c.capture_trace = Some(trace.clone());
            c.capture = Some(Capture::begin(
                &c.audio_lane,
                trace,
                audio::Start {
                    mute_key: mute_key.filter(|_| c.ordinary_gui_generation() == Some(generation)),
                    generation,
                    events: c.events_tx.clone(),
                    speech: speech && c.recorded_source.uses_system_speech(),
                    language: c.recorded_language.clone(),
                    preferred_uid: c.recorded_microphone_uid.clone(),
                    local,
                },
            )?);
            Ok(None)
        });
    }

    pub(crate) fn poll_with_capture(
        &mut self,
        start_allowed: impl FnMut(u64) -> bool,
        mut start_capture: impl FnMut(
            &mut Self,
            bool,
            u64,
            Option<crate::local_audio::Input>,
        ) -> Result<bool, String>,
    ) {
        self.poll_inner(start_allowed, |c, speech, generation, local| {
            start_capture(c, speech, generation, local).map(Some)
        });
    }

    fn fail_start(&mut self, message: String) {
        self.state.phase = Phase::Failed;
        self.message = self.trial_failure_message(message);
        self.report_gui_transcription(
            TranscriptionState::NotStarted,
            Some(BlockReason::CaptureFailed),
        );
        self.seal_gui_capture(Some(CaptureDiagnostics::default()), TraceOutcome::Failed);
        self.cancel_capture(TraceOutcome::Failed);
        self.discard_recording();
        self.gui_diagnostics.abandon_stages();
        self.delivery.clear();
        self.wait_for_delivery();
    }

    fn capture_started(
        &mut self,
        generation: u64,
        preview: bool,
        lease: Option<Arc<Recording>>,
        incoming: Option<Incoming>,
    ) {
        if !self.state.permissions(generation, true) {
            return;
        }
        if self.first_run_trial().is_none() {
            self.latest_output.clear_notice();
            self.transcript.clear();
            self.visible_transcript = None;
            self.retained_gui_result = None;
            self.raw_transcript = None;
        }
        self.gui_diagnostics.device_preview_ended = self.capture_preview_status.is_some();
        self.gui_diagnostics.overlay_live_preview = self.recorded_source.streaming()
            || (preview
                && !self.gui_diagnostics.device_preview_ended
                && self.recorded_source.uses_system_speech());
        self.gui_traces
            .record(generation, TraceEvent::CaptureStarted);
        self.started = Some(Instant::now());
        if let Some(incoming) = incoming {
            self.recording = lease;
            self.submit_input(Some(incoming));
        }
        let whisper_tiny = matches!(
            &self.recorded_source,
            SessionSource::Local(model) if model.kind == crate::local_models::ModelKind::Whisper
        );
        if self.state.phase == Phase::Recording {
            self.message = if self.delivery.uses_clipboard() {
                crate::delivery::PASTE_RECORDING
            } else if whisper_tiny {
                "正在录音；长录音后台识别，停止后出字。"
            } else {
                "正在录音；结束后转写。"
            }
            .into();
            self.update_paste_warning();
        }
        self.preview_status = if self.recorded_source.streaming() {
            "Paraformer 本地流式识别（模型在后台载入）"
        } else if whisper_tiny {
            "Whisper Tiny 长录音后台识别；停止后出字"
        } else if self.recorded_source.is_local() {
            "Whisper Tiny 本地离线识别；停止后出字"
        } else if preview {
            "设备端语音预览已启用"
        } else {
            "本机预览不可用，停止后批量转写"
        }
        .into();
    }

    pub(crate) fn take_recording_ready_cue(&mut self) -> Option<u64> {
        if self.state.phase != Phase::Recording || self.current_gui_receipt().is_none() {
            return None;
        }
        let capture = self.capture.as_ref()?;
        (self.state.accepts(capture.generation) && capture.take_first_frame())
            .then_some(capture.generation)
    }

    fn poll_capture(&mut self, start_allowed: &mut impl FnMut(u64) -> bool) {
        let opening = self.opening_microphone();
        let Some(capture) = &mut self.capture else {
            return;
        };
        let generation = capture.generation;
        if !self.state.accepts(generation) {
            self.cancel_capture(TraceOutcome::Cancelled);
            return;
        }
        let now = Instant::now();
        if self.state.phase == Phase::Recording
            && !capture.input_lost()
            && capture.expire_first_frame(now)
        {
            let fault = self.note_audio_fault(Some(AudioStage::FirstFrame), AudioOutcome::Timeout);
            self.fail_capture(fault.expect("native capture has a trace").message.into());
            return;
        }
        if opening {
            if !start_allowed(generation) {
                self.cancel_released_shortcut();
                return;
            }
            if self.recorded_microphone_uid != self.microphone_uid {
                self.fail_start("准备期间麦克风偏好已变化，请重新开始。".into());
                return;
            }
            if now >= capture.deadline {
                // Record the input-node/opening fault before cancelling the
                // worker, then let the dropped capture release the slot even if
                // the native open is still blocked. Any late worker return
                // therefore cannot overwrite the fault stage or skip a release
                // record.
                let fault = self
                    .capture_trace
                    .as_ref()
                    .filter(|trace| self.state.accepts(trace.generation()))
                    .map(|trace| trace.failure(None, AudioOutcome::Timeout));
                if fault.is_some() {
                    self.capture_failure_until = Some(Instant::now() + audio::WAIT);
                }
                capture.abandon();
                #[cfg(debug_assertions)]
                if let Some(backend) = &self.audio_lane.fixture {
                    backend.after_timeout_abandon();
                }
                self.fail_start(
                    fault
                        .map_or(audio::START_TIMEOUT, |fault| fault.message)
                        .into(),
                );
                return;
            }
        } else if let Some(stop) = &self.capture_stop {
            if now >= stop.deadline {
                let fault = self.note_audio_fault(None, AudioOutcome::Timeout);
                self.fail_capture(
                    fault
                        .map_or(audio::STOP_TIMEOUT, |fault| fault.message)
                        .into(),
                );
                return;
            }
        } else if let Some(check) = capture.checking() {
            match self.input_check {
                Some((current, deadline)) if current == check => {
                    if now >= deadline {
                        let fault = self.note_audio_fault(None, AudioOutcome::Timeout);
                        self.fail_capture(
                            fault
                                .map_or(audio::RECOVERY_TIMEOUT, |fault| fault.message)
                                .into(),
                        );
                        return;
                    }
                }
                _ => self.input_check = Some((check, now + audio::WAIT)),
            }
        } else {
            self.input_check = None;
        }
        let reply = match capture.replies.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                CaptureReply::Failed("音频线程已退出，请重新开始。".into())
            }
        };
        match reply {
            CaptureReply::Prepared if opening => {
                if let Err(message) = capture.commit() {
                    self.note_audio_fault(None, AudioOutcome::Failed);
                    self.fail_start(message);
                }
            }
            CaptureReply::Started {
                preview,
                lease,
                route,
                initial_frames,
                meter,
            } if opening => {
                capture.mark_started();
                capture.initial_frames = initial_frames;
                capture.meter = meter;
                self.capture_route = Some(route);
                self.capture_recovered = false;
                let incoming = self.capture_incoming.take();
                self.capture_started(generation, preview, Some(lease), incoming);
                if let Some(status) = self.capture_preview_status.take() {
                    self.preview_status = status;
                }
            }
            CaptureReply::Recovering if self.state.phase == Phase::Recording => {
                capture.meter = None;
                self.capture_route = None;
                self.message = "输入设备已断开，正在尝试恢复麦克风…".into();
            }
            CaptureReply::Route { route, meter } if self.state.phase == Phase::Recording => {
                capture.meter = meter;
                self.capture_route = Some(route);
                self.capture_recovered = true;
                self.message = "麦克风已恢复，正在继续录音。".into();
            }
            CaptureReply::Stopped {
                result,
                diagnostics,
            } if self.capture_stop.is_some() => {
                let stop = self.capture_stop.take().unwrap();
                let recording = result
                    .and_then(|()| capture.take_finalized())
                    .map_err(|message| {
                        let stage = if diagnostics.is_some_and(|d| {
                            matches!(d.signal, InputSignal::NoCallbacks | InputSignal::NoFrames)
                        }) {
                            AudioStage::FirstFrame
                        } else {
                            AudioStage::Stopping
                        };
                        self.describe_audio_failure(message, Some(stage), AudioOutcome::Failed)
                    });
                let outcome = if recording.is_ok() {
                    TraceOutcome::Completed
                } else {
                    TraceOutcome::Failed
                };
                self.seal_gui_capture(diagnostics, outcome);
                if let Some(trace) = stop.control_trace {
                    trace.record(TraceEvent::CaptureSealed {
                        outcome,
                        summary: diagnostics.map(|capture| capture_summary(generation, capture)),
                        first_frame_ms: millis(
                            diagnostics.and_then(|d| d.timings.capture_first_frame),
                        ),
                    });
                }
                if recording.is_ok() {
                    self.capture = None;
                    self.input_check = None;
                }
                self.finish_capture(recording);
            }
            CaptureReply::Interrupted {
                reason,
                diagnostics,
            } if !opening => {
                let fragment = capture.take_finalized();
                self.capture = None;
                self.seal_gui_capture(
                    diagnostics,
                    if fragment.is_ok() {
                        TraceOutcome::Retained
                    } else {
                        TraceOutcome::Failed
                    },
                );
                match fragment {
                    Ok(fragment) => {
                        let stage = if self.capture_stop.is_some() {
                            AudioStage::Stopping
                        } else {
                            AudioStage::Recovering
                        };
                        let message =
                            self.describe_audio_failure(reason, Some(stage), AudioOutcome::Failed);
                        self.settle_capture_failure(message, Some(fragment));
                    }
                    Err(message) => self.fail_capture(message),
                }
            }
            CaptureReply::Failed(message) => {
                let outcome = if matches!(
                    message.as_str(),
                    audio::START_TIMEOUT | audio::RECOVERY_TIMEOUT
                ) {
                    AudioOutcome::Timeout
                } else {
                    AudioOutcome::Failed
                };
                let message = self.describe_audio_failure(message, None, outcome);
                if opening {
                    self.fail_start(message);
                } else {
                    self.fail_capture(message);
                }
            }
            _ => {}
        }
    }

    fn finish_stopping(&mut self) {
        self.cancel_capture(TraceOutcome::Cancelled);
        if self.interrupted_recording.is_none() {
            self.discard_recording();
        }
        if let Some(error) = self.stop_failure.take() {
            self.state.phase = Phase::Failed;
            self.state.retry_available = self.interrupted_recording.is_some();
            self.message = self.trial_failure_message(error);
        } else {
            self.state.phase = Phase::Idle;
            self.message = "听写已取消。".into();
        }
    }

    fn poll_transcription_worker(&mut self) -> Option<Completion> {
        match self.worker.as_ref().map(|worker| worker.results.try_recv()) {
            Some(Ok(completion)) => Some(completion),
            Some(Err(TryRecvError::Disconnected)) => {
                if self.state.phase == Phase::Recording {
                    self.stop_with_source(StopSource::TranscriptionWorker);
                    if self.capture_stop.is_some() {
                        return None;
                    }
                }
                self.worker = None;
                if self.cleanup.is_some()
                    || self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.custody.unresolved())
                {
                    if let Some(active) = &self.active {
                        active.cancel.cancel();
                        let error = active.custody.failure_message();
                        self.block_cleanup(error.into());
                    }
                } else if let Some(active) = self.active.take() {
                    active.cancel.cancel();
                    self.allow_delivery = false;
                    self.gui_diagnostics.abandon_stages();
                    self.delivery.retain_preview();
                    self.wait_for_delivery();
                    let stopping = self.state.phase == Phase::Stopping;
                    if self.state.worker_disconnected(self.recording.is_some()) {
                        if stopping {
                            self.finish_stopping();
                        } else {
                            self.message = if self.first_run_trial().is_some() {
                                "转写工作线程已退出。请重新试录。"
                            } else {
                                "转写工作线程已退出，录音保留供手动重试。"
                            }
                            .into();
                            let error = Failure::classified(
                                self.message.clone(),
                                self.selected_retry_source()
                                    .unwrap_or(&self.recorded_source)
                                    .trace_source(),
                                FailureStage::Dispatch,
                                FailureReason::Local,
                            );
                            self.report_transcription_failure(&error, None);
                        }
                    }
                }
                None
            }
            Some(Err(TryRecvError::Empty)) | None => None,
        }
    }

    fn poll_inner(
        &mut self,
        mut start_allowed: impl FnMut(u64) -> bool,
        mut start_capture: impl FnMut(
            &mut Self,
            bool,
            u64,
            Option<crate::local_audio::Input>,
        ) -> Result<Option<bool>, String>,
    ) {
        if self.gui_diagnostics.result_expired() {
            self.shortcut_watch = None;
        }
        self.poll_failed_retry();
        let mut playback = std::mem::take(&mut self.playback);
        playback.poll(self.gui_failed_recording());
        self.playback = playback;
        self.flush_recent_dictations();
        self.file_jobs.poll();
        self.poll_microphone_test();
        let was_testing = self.source_tests.busy();
        self.source_tests.poll();
        if was_testing {
            self.message = self.source_tests.summary();
        }
        self.poll_cleanup_observation();
        if let Some(discovery) = &self.discovery {
            match discovery.try_recv() {
                Ok(catalog) => {
                    self.source_tests.retain_catalog(&catalog.entries);
                    self.catalog = catalog;
                    self.catalog_revision = self.catalog_revision.wrapping_add(1);
                    self.discovery = None;
                    self.catalog_refresh_failed = false;
                }
                Err(TryRecvError::Disconnected) => {
                    self.discovery = None;
                    self.catalog_refresh_failed = true;
                    self.message = "本地模型发现线程已退出，请刷新模型。".into();
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        self.poll_capture(&mut start_allowed);
        let partial = self.partial.lock().ok().and_then(|mut slot| slot.take());
        if let Some((generation, text)) = partial
            && self.state.accepts(generation)
            && self.state.phase == Phase::Recording
        {
            self.update_dictation_partial(generation, text);
        }
        while let Ok((generation, event)) = self.events.try_recv() {
            if !self.state.accepts(generation) {
                continue;
            }
            match event {
                AudioEvent::Permissions { microphone, speech } => {
                    // Duplicate callbacks must not cancel an already-started
                    // session or change its delivery target.
                    if self.state.phase != Phase::Permissions || self.capture.is_some() {
                        continue;
                    }
                    // A synchronous permission reply can arrive during the same tick
                    // that began preparations, while Carbon key-up is still pending.
                    if !start_allowed(generation) {
                        self.cancel_released_shortcut();
                        continue;
                    }
                    if !microphone {
                        self.note_audio_fault(Some(AudioStage::Permission), AudioOutcome::Denied);
                        self.state.permissions(generation, false);
                        self.discard_recording();
                        self.message = "请在系统设置中允许 VoicePort 使用麦克风。".into();
                        self.report_gui_transcription(
                            TranscriptionState::NotStarted,
                            Some(BlockReason::MicrophoneDenied),
                        );
                        self.gui_diagnostics.abandon_stages();
                        self.delivery.clear();
                        continue;
                    }
                    let (local, incoming) = if self.recorded_source.is_local() {
                        let (input, incoming) = if self.first_run_trial().is_some() {
                            crate::local_audio::trial_channel()
                        } else {
                            crate::local_audio::channel()
                        };
                        (Some(input), Some(incoming))
                    } else {
                        (None, None)
                    };
                    if self.current_gui_receipt().is_some() {
                        self.gui_diagnostics.capture_pending = Some(generation);
                    }
                    match start_capture(self, speech, generation, local) {
                        Ok(None) => {
                            self.capture_incoming = incoming;
                            self.message = "正在打开麦克风…".into();
                        }
                        // The synchronous fixtures own isolated synthetic recording leases.
                        Ok(Some(preview)) => {
                            #[cfg(test)]
                            let lease = self.recorder.lease();
                            #[cfg(not(test))]
                            let lease = None;
                            self.capture_started(generation, preview, lease, incoming);
                        }
                        Err(message) => {
                            let message = self.describe_audio_failure(
                                message,
                                Some(AudioStage::Opening),
                                AudioOutcome::Failed,
                            );
                            self.fail_start(message);
                        }
                    }
                }
                AudioEvent::Partial(text)
                    if self.state.phase == Phase::Recording
                        && !self.gui_diagnostics.device_preview_ended =>
                {
                    self.update_dictation_partial(generation, text);
                }
                AudioEvent::Status(text) if self.opening_microphone() => {
                    self.capture_preview_status = Some(text);
                }
                AudioEvent::Status(text) if self.state.phase == Phase::Recording => {
                    // Speech can finish after sending a partial, including while a
                    // second callback is still in flight. Keep the result and
                    // delivery history intact but retire this round’s preview.
                    self.gui_diagnostics.device_preview_ended = true;
                    self.gui_diagnostics.overlay_live_preview = false;
                    self.preview_status = text;
                }
                AudioEvent::Failed(message)
                    if self.state.phase == Phase::Recording && self.recorded_source.is_local() =>
                {
                    if self.first_run_trial().is_some() {
                        self.fail_capture(message);
                    } else {
                        self.stop_with_source(StopSource::CaptureError);
                        self.message = message;
                    }
                }
                AudioEvent::Failed(message) if self.state.phase == Phase::Recording => {
                    self.message = self.describe_audio_failure(
                        message,
                        Some(AudioStage::Recording),
                        AudioOutcome::Failed,
                    );
                    self.state.phase = Phase::Failed;
                    self.started = None;
                    self.cancel_capture(TraceOutcome::Failed);
                    self.report_gui_transcription(
                        TranscriptionState::Failed,
                        Some(BlockReason::CaptureFailed),
                    );
                    self.gui_diagnostics.abandon_stages();
                    self.delivery.retain_preview();
                    self.wait_for_delivery();
                }
                AudioEvent::LimitReached if self.state.phase == Phase::Recording => {
                    self.stop_with_source(StopSource::Limit);
                }
                _ => {}
            }
        }
        if self.state.phase == Phase::Recording && self.seconds() >= 180 {
            self.stop_with_source(StopSource::Limit);
        }
        // A limit or shortcut can stop capture before the menu restores focus.
        // Keep the result queued until that generation's Stop handoff settles.
        let menu_stop_pending = matches!(self.state.phase, Phase::Recording | Phase::Transcribing)
            && self
                .recorded_menu
                .as_ref()
                .is_some_and(|controls| controls.restoring_for_stop.get());
        let completion = if self.capture_stop.is_some() || menu_stop_pending {
            None
        } else if self.deferred_completion.is_some() {
            self.deferred_completion.take()
        } else {
            self.poll_transcription_worker()
        };
        if let Some(completion) = completion {
            // A stale completion cannot release a newer job's cancellation
            // token or recording lease, including during shutdown.
            if self
                .active
                .as_ref()
                .is_none_or(|active| active.generation != completion.generation)
            {
                return;
            }
            if self.state.phase == Phase::Recording {
                // A local worker can fail while loading or consuming live audio.
                // Finalize the valid AAC lease before offering the same-source retry.
                self.stop_with_source(StopSource::TranscriptionWorker);
                if self.capture_stop.is_some() {
                    self.deferred_completion = Some(completion);
                    return;
                }
            }
            if self.state.phase == Phase::Transcribing && self.current_gui_receipt().is_some() {
                self.gui_diagnostics.timings.transcription = completion.elapsed;
            }
            if self.cleanup.is_some()
                || self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.custody.unresolved())
                || completion
                    .result
                    .as_ref()
                    .is_err_and(|error| error.cleanup.is_some())
            {
                let error = completion.result.err().unwrap_or_else(|| {
                    self.active
                        .as_ref()
                        .unwrap()
                        .custody
                        .failure_message()
                        .into()
                });
                self.block_cleanup(error);
                return;
            }
            // A retry can expire while this poll is receiving its completion.
            // Cancel while the active job still owns its token and recording lease.
            self.poll_failed_retry();
            self.active = None;
            if self.state.phase == Phase::Stopping {
                // The receiver can disconnect in an earlier poll than the recognizer failure.
                if self.first_run_trial().is_some()
                    && self.state.accepts(completion.generation)
                    && self.stop_failure.as_deref()
                        == Some(crate::local_audio::TRIAL_RECEIVER_DISCONNECTED)
                    && let Err(error) = completion.result
                    && error.message != crate::local_runtime::TRANSCRIPTION_CANCELLED
                {
                    self.stop_failure = Some(error.message);
                }
                self.finish_stopping();
            } else if self.state.complete(
                completion.generation,
                completion.result.is_ok(),
                self.recording.is_some(),
            ) {
                let trial = self
                    .first_run_trial
                    .as_mut()
                    .filter(|(generation, _)| *generation == completion.generation);
                match (trial, completion.result) {
                    (Some((_, result)), outcome) => {
                        self.message = match outcome {
                            Ok(text) => {
                                *result = text;
                                if result.trim().is_empty() {
                                    "没有识别到语音。".into()
                                } else {
                                    "本机转写完成。".into()
                                }
                            }
                            Err(error) => self.trial_failure_message(error.message),
                        };
                        self.cancel_capture(TraceOutcome::Completed);
                    }
                    (None, Ok(text)) => {
                        let incomplete = self.fragment_generation(completion.generation);
                        self.gui_result_context.text_issue = None;
                        let processing_failure = match completion.processed {
                            Some(Err(failure)) => {
                                self.allow_delivery = false;
                                self.delivery.retain_preview();
                                self.transcript = text;
                                self.raw_transcript = None;
                                self.copied_final_generation = None;
                                self.copied_raw_generation = None;
                                Some(failure)
                            }
                            result => {
                                self.apply_dictation_final(text, result.and_then(Result::ok));
                                None
                            }
                        };
                        if incomplete {
                            self.raw_transcript = None;
                        }
                        let has_text = !self.transcript.trim().is_empty();
                        if has_text {
                            self.report_gui_transcription(TranscriptionState::Completed, None);
                        } else {
                            self.report_gui_transcription(
                                TranscriptionState::Empty,
                                Some(if incomplete {
                                    BlockReason::InterruptedPanelOnly
                                } else {
                                    BlockReason::EmptyTranscript
                                }),
                            );
                        }
                        if self.gui_owns_delivery
                            && self.allow_delivery
                            && has_text
                            && self.delivery.failure_stage().is_none()
                            && (self.delivery.method().is_some() || self.delivery.preparing_input())
                        {
                            self.gui_diagnostics.delivery = Some(StageTimer::start(Instant::now));
                        }
                        if !has_text {
                            self.gui_diagnostics.preparation = None;
                        }
                        self.visible_transcript = has_text.then_some(if incomplete {
                            VisibleTranscript::Incomplete(completion.generation)
                        } else {
                            VisibleTranscript::Final(completion.generation)
                        });
                        if has_text {
                            let kind = if incomplete {
                                ResultKind::Incomplete
                            } else if self
                                .gui_receipt
                                .as_ref()
                                .is_some_and(|receipt| receipt.session != receipt.generation)
                            {
                                ResultKind::Retry
                            } else {
                                ResultKind::Final
                            };
                            self.gui_traces
                                .record(completion.generation, TraceEvent::ResultReady { kind });
                        }
                        if !incomplete && processing_failure.is_none() {
                            if self.gui_diagnostics.delivery.is_some() {
                                self.gui_traces
                                    .record(completion.generation, TraceEvent::DeliveryStarted);
                            }
                            self.delivery_status =
                                self.delivery.deliver(&self.transcript, self.allow_delivery);
                        }
                        self.gui_diagnostics
                            .finish_delivery_if_settled(&self.delivery);
                        self.observe_gui_delivery(!self.delivery.has_pending());
                        self.message = match (self.testing, has_text) {
                            (true, false) => "样例接口已响应：没有识别到语音（内置样例为一秒静音）；未验证识别质量。",
                            (true, true) => "样例接口已响应，返回文字见面板；静音样例不能证明识别质量。",
                            (false, false) => "没有识别到语音。",
                            (false, true) => "最终转写完成。",
                        }
                        .into();
                        if let Some(failure) = processing_failure {
                            let message = crate::text_processing::failure_message(failure);
                            self.message = format!("{message} 已保留转写原文，未自动输入。");
                            self.delivery_status = self.message.clone();
                            self.gui_result_context.text_issue = Some(self.message.clone());
                        } else if incomplete {
                            self.message = if has_text {
                                "不完整 · 已转写录音片段；仅供查看或复制。"
                            } else {
                                "不完整 · 保留的录音片段未识别到文字。"
                            }
                            .into();
                        } else if self.allow_delivery && has_text && self.delivery.uses_clipboard()
                        {
                            self.message = self.delivery_status.clone();
                        }
                        self.cancel_capture(TraceOutcome::Completed);
                        if has_text
                            && !incomplete
                            && processing_failure.is_none()
                            && let Some(window) = &mut self.failed_retry
                            && window.stage == failed_retry::ComparisonStage::First
                            && !window.expired()
                        {
                            window.stage = failed_retry::ComparisonStage::Waiting;
                            self.message = "第一稿已完成，可在剩余时间内选择第二个模型。".into();
                        } else {
                            self.discard_recording();
                        }
                        if let Some(failure) = processing_failure {
                            self.gui_traces.record(
                                completion.generation,
                                TraceEvent::TextProcessingFailed { failure },
                            );
                        }
                    }
                    (None, Err(error)) => {
                        self.report_transcription_failure(&error, completion.elapsed);
                        self.message = error.message;
                        self.gui_diagnostics.abandon_stages();
                        self.delivery.retain_preview();
                        self.wait_for_delivery();
                    }
                }
            }
        }
        self.wait_for_delivery();
        if !self.delivery.keyboard_timer_pending() {
            self.poll_delivery();
        }
        if self.first_run_trial().is_some() && self.state.can_start() {
            self.state.retry_available = false;
            self.discard_recording();
        }
        self.observe_recent_dictation();
        self.poll_repaste();
    }

    pub(crate) fn use_keyboard_delivery_timer(&mut self) {
        self.delivery.use_keyboard_timer();
    }

    pub(crate) fn keyboard_delivery_pending(&self) -> bool {
        self.state.phase == Phase::Delivering && self.delivery.keyboard_timer_pending()
    }

    pub(crate) fn poll_keyboard_delivery(&mut self) -> KeyboardDeliveryPoll {
        if !self.keyboard_delivery_pending() {
            return KeyboardDeliveryPoll::Settled;
        }
        let was_awaiting_readback = self.delivery.single_keyboard_chunk_readback_pending();
        self.poll_delivery();
        self.observe_recent_dictation();
        if !self.keyboard_delivery_pending() {
            KeyboardDeliveryPoll::Settled
        } else if !was_awaiting_readback && self.delivery.single_keyboard_chunk_readback_pending() {
            KeyboardDeliveryPoll::ConfirmSingleChunk
        } else {
            KeyboardDeliveryPoll::Pending
        }
    }

    fn trace_clipboard_capture(&mut self, generation: u64) {
        if let Some(capture) = self.delivery.take_clipboard_capture() {
            self.gui_traces
                .record(generation, TraceEvent::ClipboardTargetCaptured { capture });
        }
    }

    fn observe_gui_delivery(&mut self, settled: bool) {
        if settled
            && self.gui_receipt.as_ref().is_some_and(|receipt| {
                self.state.accepts(receipt.generation)
                    && receipt.transcription == TranscriptionState::Completed
            })
        {
            self.gui_diagnostics.settle_overlay();
        }
        if self.gui_owns_delivery
            && let Some(generation) = self.gui_receipt.as_ref().map(|receipt| receipt.generation)
        {
            self.trace_clipboard_capture(generation);
            self.gui_traces.observe_delivery(
                generation,
                self.delivery.trace_observation(),
                settled,
                millis(self.gui_diagnostics.timings.delivery),
            );
        }
    }

    fn update_paste_warning(&mut self) {
        if self.state.phase == Phase::Recording
            && self.message == crate::delivery::PASTE_RECORDING
            && (self.delivery.target_hint(false) == crate::status_overlay::TargetHint::Unavailable
                || self
                    .shortcut_focus
                    .upgrade()
                    .is_some_and(|pin| pin.paste_unavailable()))
        {
            self.message = "正在录音，无法自动写入，结束后可从面板复制。".into();
            self.delivery_status = self.message.clone();
        }
    }

    fn poll_delivery(&mut self) {
        let status = if self.capture_suspends_preview() && !self.opening_microphone() {
            None
        } else {
            self.delivery
                .poll_observing_preparation(|| self.gui_diagnostics.finish_preparation())
        };
        self.gui_diagnostics
            .finish_delivery_if_settled(&self.delivery);
        let settled = !self.delivery.has_pending()
            && self
                .gui_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.transcription != TranscriptionState::Pending);
        self.observe_gui_delivery(settled);
        if let Some(status) = status {
            self.delivery_status = status;
            if self.delivery.uses_clipboard() {
                self.message = self.delivery_status.clone();
            }
        }
        self.update_paste_warning();
        if self.state.phase == Phase::Delivering && !self.delivery.has_pending() {
            self.state.phase = self.delivery_settle.take().unwrap_or(Phase::Ready);
        }
    }
}

// Compiled into tests/stop_failure.rs, whose custom harness runs on the OS
// main thread. Ordinary libtest threads cannot exercise native Recorder.stop.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod stop_failure_regression {
    use super::*;
    use crate::audio::stop_failure_fixture::{self, Input};
    use crate::storage::{NAMESPACE, Storage};
    use objc2::MainThreadMarker;
    use std::{
        fs::File, os::fd::AsRawFd, path::PathBuf, sync::Weak, thread::JoinHandle, time::Duration,
    };

    include!("controller/keyboard_timer_fixture.rs");
    include!("controller/long_dictation_fixture.rs");

    const STOP_ERROR: &str = "无法写入完整录音，请重新录音。";
    const WRITE_ERROR: &str = "录音写入失败，请重新录音：录音文件已关闭。";
    const PREVIEW: &str = "synthetic local preview";

    struct Fixture {
        controller: Controller,
        recording: Weak<Recording>,
        audio: PathBuf,
        lease: File,
        _temp: tempfile::TempDir,
    }

    impl Fixture {
        fn new(input: Input) -> Self {
            Self::with_start(input, |controller| controller.state.begin().unwrap())
        }

        fn with_start(input: Input, start: impl FnOnce(&mut Controller) -> u64) -> Self {
            assert!(MainThreadMarker::new().is_some());
            let temp = tempfile::tempdir().unwrap();
            let store = Storage::at(temp.path().canonicalize().unwrap().join(NAMESPACE));
            let mut controller = Controller::new();
            controller.automatic = false;
            let generation = start(&mut controller);
            assert!(controller.state.permissions(generation, true));
            let (recorder, recording, audio) = stop_failure_fixture::recorder(
                &store,
                generation,
                controller.events_tx.clone(),
                input,
            );
            controller.recorder = recorder;
            controller.transcript = PREVIEW.into();
            controller.preview_status = "synthetic preview status".into();
            controller.started = Some(Instant::now());
            let lease = File::open(audio.parent().unwrap().join("lease")).unwrap();
            let fixture = Self {
                controller,
                recording,
                audio,
                lease,
                _temp: temp,
            };
            assert!(fixture.lease_active());
            assert!(fixture.recording.upgrade().is_some());
            fixture
        }

        // An independent descriptor probes the actual kernel flock, including
        // after the lease pathname has been unlinked. No cleanup clock or delete
        // operation can make the resource assertions pass.
        fn lease_active(&self) -> bool {
            let fd = self.lease.as_raw_fd();
            if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                assert_eq!(unsafe { libc::flock(fd, libc::LOCK_UN) }, 0);
                false
            } else {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EWOULDBLOCK)
                );
                true
            }
        }

        fn released(&self, case: &str, stage: &str) -> bool {
            let c = &self.controller;
            let recorder_audio = stop_failure_fixture::owns_recording(&c.recorder);
            let controller_audio = c.recording.is_some();
            let live_audio = self.recording.upgrade().is_some();
            let audio_exists = self.audio.exists();
            let session_exists = self.audio.parent().unwrap().exists();
            let lease_active = self.lease_active();
            println!(
                "{}",
                serde_json::json!({
                    "case": case, "stage": stage, "os_main_thread": MainThreadMarker::new().is_some(),
                    "phase": format!("{:?}", c.state.phase), "retry": c.state.retry_available,
                    "active_job": c.active.is_some(), "recorder_audio": recorder_audio,
                    "controller_audio": controller_audio, "live_audio": live_audio,
                    "audio_exists": audio_exists, "session_exists": session_exists,
                    "lease_active": lease_active, "message": c.message,
                })
            );
            !recorder_audio
                && !controller_audio
                && !live_audio
                && !audio_exists
                && !session_exists
                && !lease_active
        }
    }

    fn local_failure(case: &str) {
        let mut fixture = Fixture::new(if case == "zero" {
            Input::Empty
        } else {
            Input::Damaged
        });
        if case != "zero" {
            // Inspect and restore the single real Sink event, without fabricating
            // a failure or changing its generation or its order relative to Stop.
            let event = fixture.controller.events.try_recv().unwrap();
            assert_eq!(
                event,
                (
                    fixture.controller.state.generation(),
                    AudioEvent::Failed(WRITE_ERROR.into())
                )
            );
            println!("{case}: real Sink.consume event={event:?}");
            assert!(fixture.controller.events.try_recv().is_err());
            fixture.controller.events_tx.send(event).unwrap();
        }
        if case == "poll-first" {
            fixture.controller.poll();
            assert_eq!(fixture.controller.message, WRITE_ERROR);
        }
        fixture.controller.stop();
        let immediate = fixture.released(case, "immediate");
        fixture.controller.poll();
        let after_poll = fixture.released(case, "after-poll");
        let c = &fixture.controller;
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(!c.state.retry_available);
        assert!(c.active.is_none() && c.worker.is_none());
        assert!(c.started.is_none());
        assert_eq!(c.transcript, PREVIEW);
        assert_eq!(c.preview_status, "synthetic preview status");
        assert_eq!(
            c.message,
            if case == "poll-first" {
                WRITE_ERROR
            } else {
                STOP_ERROR
            }
        );
        assert!(
            immediate && after_poll,
            "a non-retryable local Stop failure must release recording references, session files and the real flock before returning and after poll"
        );
    }

    struct WorkerControl {
        started: Receiver<u64>,
        reply: Sender<Result<String, String>>,
        published: Receiver<()>,
        outgoing: Sender<Completion>,
        thread: JoinHandle<()>,
    }

    // A controlled service substitute receives actual production Job values
    // from submit(). A real thread owns each Arc and publishes completion only
    // after dropping that Job, matching Worker's resource ordering. No auth or
    // network client is constructed and no join is used to claim UI completion.
    fn controlled_worker(c: &mut Controller, count: usize) -> WorkerControl {
        let (jobs, incoming) = mpsc::sync_channel::<Job>(1);
        let (outgoing, results) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        let (reply, responses) = mpsc::channel::<Result<String, String>>();
        let (published_tx, published) = mpsc::channel();
        let completion = outgoing.clone();
        let thread = std::thread::spawn(move || {
            for _ in 0..count {
                let job = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(
                    job.recording
                        .as_ref()
                        .expect("synthetic job must own a recording")
                        .path()
                        .exists()
                );
                let generation = job.generation;
                let timer = StageTimer::start(Instant::now);
                started_tx.send(generation).unwrap();
                let result = responses.recv_timeout(Duration::from_secs(5)).unwrap();
                let elapsed = timer.finish(Instant::now);
                drop(job);
                completion
                    .send(Completion {
                        processed: None,
                        elapsed,
                        generation,
                        result: result.map_err(Failure::from),
                    })
                    .unwrap();
                published_tx.send(()).unwrap();
            }
        });
        c.worker = Some(Worker { jobs, results });
        WorkerControl {
            started,
            reply,
            published,
            outgoing,
            thread,
        }
    }

    fn retry_preserves_recording() {
        use crate::{dictation_output::OutputRules, dictation_workflows::Preset};

        let mut fixture = Fixture::with_start(Input::Valid, |c| {
            let editor = ApplicationTarget {
                pid: 1,
                bundle: "com.example.Editor".into(),
            };
            let manual = Preset {
                name: "手选".into(),
                source_id: CHATGPT.into(),
                language: "zh".into(),
                dictionary_enabled: false,
                output_rules: OutputRules {
                    trim_edges: true,
                    ..Default::default()
                },
            };
            c.workflows.add_preset(manual.clone()).unwrap();
            c.workflows
                .add_preset(Preset {
                    name: "编辑".into(),
                    output_rules: OutputRules {
                        normalize_newlines: true,
                        ..Default::default()
                    },
                    ..manual.clone()
                })
                .unwrap();
            c.workflows.app_rules.enable_fixture();
            c.workflows
                .app_rules
                .assign(&editor.bundle, "编辑", &c.workflows.presets)
                .unwrap();
            c.workflows.apply_preset_output(&manual);
            c.language = "zh".into();
            c.prepare_start_with(StartProfile::gui(Some(&editor)), false, |_| {
                panic!("synthetic panel-only session cannot capture an input target")
            })
            .unwrap()
            .0
        });
        let original = fixture.controller.state.generation();
        assert_eq!(
            fixture.controller.active_app_rule(),
            Some("手动场景「手选」")
        );
        fixture.controller.gui_diagnostics.capture_pending = Some(original);
        let control = controlled_worker(&mut fixture.controller, 2);
        fixture.controller.stop();
        let first = control
            .started
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(fixture.controller.state.phase, Phase::Transcribing);
        control
            .reply
            .send(Err("synthetic transcription failure".into()))
            .unwrap();
        control
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        fixture.controller.poll();
        assert_eq!(fixture.controller.state.phase, Phase::Failed);
        assert!(fixture.controller.state.retry_available);
        assert_eq!(
            fixture.controller.message,
            "synthetic transcription failure"
        );
        assert!(
            fixture.recording.upgrade().is_some()
                && fixture.audio.exists()
                && fixture.lease_active()
        );
        assert!(stop_failure_fixture::owns_recording(
            &fixture.controller.recorder
        ));
        assert!(fixture.controller.recording.is_some());
        let failed = fixture.controller.gui_dictation_diagnostics().unwrap();
        assert_eq!(failed.capture.unwrap().generation, original);
        assert!(failed.timings.transcription_ms.is_some());
        fixture.controller.workflows.app_rules.enable_fixture();
        fixture.controller.retry();
        assert_eq!(
            fixture.controller.active_app_rule(),
            Some("手动场景「手选」")
        );
        let current = control
            .started
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_ne!(current, first);
        let retried = fixture.controller.gui_dictation_diagnostics().unwrap();
        assert_eq!(retried.session, original);
        assert_eq!(retried.generation, current);
        assert_eq!(retried.capture, failed.capture);
        assert_eq!(
            retried.timings.capture_first_frame_ms,
            failed.timings.capture_first_frame_ms
        );
        assert_eq!(retried.timings.transcription_ms, None);
        assert_eq!(retried.timings.delivery_ms, None);
        for _ in 0..2 {
            control
                .outgoing
                .send(Completion {
                    processed: None,
                    elapsed: None,
                    generation: first,
                    result: Ok("stale result".into()),
                })
                .unwrap();
            fixture.controller.poll();
            assert_eq!(
                fixture.controller.active.as_ref().unwrap().generation,
                current
            );
            assert_eq!(fixture.controller.state.phase, Phase::Transcribing);
            assert_eq!(fixture.controller.transcript, PREVIEW);
            assert!(fixture.recording.upgrade().is_some() && fixture.lease_active());
        }
        const RAW: &str = "  synthetic final\r\ntranscription  ";
        control.reply.send(Ok(RAW.into())).unwrap();
        control
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        fixture.controller.poll();
        assert_eq!(fixture.controller.state.phase, Phase::Ready);
        assert!(!fixture.controller.state.retry_available);
        assert_eq!(
            fixture.controller.transcript,
            "synthetic final\r\ntranscription"
        );
        assert_eq!(fixture.controller.raw_transcript.as_deref(), Some(RAW));
        assert!(fixture.released("retry", "matching-success"));
        control.thread.join().unwrap();
    }

    fn cancellation_waits_for_recording_release() {
        let mut fixture = Fixture::new(Input::Valid);
        let original = fixture.controller.state.generation();
        fixture.controller.begin_gui_receipt(original, false);
        fixture.controller.gui_diagnostics.capture_pending = Some(original);
        let control = controlled_worker(&mut fixture.controller, 1);
        fixture.controller.stop();
        let generation = control
            .started
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let token = fixture.controller.active.as_ref().unwrap().cancel.clone();
        fixture.controller.cancel();
        fixture.controller.cancel();
        fixture.controller.poll();
        assert!(token.is_cancelled());
        assert_eq!(fixture.controller.state.phase, Phase::Stopping);
        assert!(
            fixture.recording.upgrade().is_some()
                && fixture.audio.exists()
                && fixture.lease_active()
        );
        control
            .outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation: generation - 1,
                result: Ok("stale".into()),
            })
            .unwrap();
        fixture.controller.poll();
        assert_eq!(fixture.controller.state.phase, Phase::Stopping);
        assert!(fixture.controller.active.is_some() && fixture.lease_active());
        control.reply.send(Ok("cancelled result".into())).unwrap();
        control
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        fixture.controller.poll();
        assert_eq!(fixture.controller.state.phase, Phase::Idle);
        assert!(!fixture.controller.state.retry_available);
        assert_eq!(fixture.controller.transcript, PREVIEW);
        let cancelled = fixture.controller.gui_dictation_diagnostics().unwrap();
        assert_eq!(cancelled.generation, original);
        assert_eq!(cancelled.capture.unwrap().signal, CaptureSignal::Signal);
        assert_eq!(cancelled.timings.transcription_ms, None);
        assert_eq!(cancelled.timings.delivery_ms, None);
        assert!(fixture.released("cancel", "matching-completion"));
        control.thread.join().unwrap();
    }

    fn local_stop_failure_waits_for_worker() {
        let mut fixture = Fixture::new(Input::Damaged);
        let c = &mut fixture.controller;
        c.recorded_source = SessionSource::Local(crate::local_models::Model {
            managed: false,
            kind: crate::local_models::ModelKind::Paraformer,
            directory: "/synthetic/model".into(),
            runtime: "/synthetic/runtime".into(),
            encoder: "/synthetic/encoder".into(),
            decoder: "/synthetic/decoder".into(),
            tokens: "/synthetic/tokens".into(),
            joiner: None,
        });
        c.recording = c.recorder.lease();
        let control = controlled_worker(c, 1);
        let (_input, incoming) = crate::local_audio::channel();
        c.submit_input(Some(incoming));
        let generation = control
            .started
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let token = c.active.as_ref().unwrap().cancel.clone();
        assert_eq!(c.state.phase, Phase::Recording);
        c.stop();
        assert_eq!(c.message, STOP_ERROR);
        assert!(token.is_cancelled());
        assert_eq!(c.state.phase, Phase::Stopping);
        assert!(!c.state.retry_available && !c.state.can_start());
        assert!(
            fixture.recording.upgrade().is_some()
                && fixture.audio.exists()
                && fixture.lease_active()
        );
        // Drain the real queued Sink failure and a stale completion. Neither
        // may settle this active local Job or release its file/lock early.
        control
            .outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation: generation - 1,
                result: Ok("stale local result".into()),
            })
            .unwrap();
        fixture.controller.poll();
        assert_eq!(fixture.controller.state.phase, Phase::Stopping);
        assert!(fixture.controller.active.is_some() && fixture.lease_active());
        assert_eq!(fixture.controller.message, STOP_ERROR);
        control
            .reply
            .send(Ok("cancelled local result".into()))
            .unwrap();
        control
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        fixture.controller.poll();
        let c = &fixture.controller;
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(!c.state.retry_available && c.active.is_none());
        assert_eq!(c.message, STOP_ERROR);
        assert_eq!(c.transcript, PREVIEW);
        assert_eq!(c.preview_status, "synthetic preview status");
        assert!(fixture.released("local-stop-failure", "matching-completion"));
        control.thread.join().unwrap();
    }

    fn cli_start_stop_uses_pinned_policy_without_devices() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::at(temp.path().canonicalize().unwrap().join(NAMESPACE));
        let mut c = Controller::new();
        c.language = "en".into();
        c.automatic = true;
        let source = SessionSource::Local(crate::local_models::Model {
            managed: false,
            kind: crate::local_models::ModelKind::Whisper,
            directory: "/synthetic/model".into(),
            runtime: "/synthetic/runtime".into(),
            encoder: "/synthetic/encoder".into(),
            decoder: "/synthetic/decoder".into(),
            tokens: "/synthetic/tokens".into(),
            joiner: None,
        });
        // Same production preparation used by start_pinned; substitute only the
        // permission/device boundary, never invoke an OS permission request.
        let (generation, speech) = c.prepare_start(source.clone(), "zh".into(), false).unwrap();
        assert!(!speech && !c.allow_delivery);
        assert_eq!(c.source_id, CHATGPT);
        assert_eq!(c.language, "en");
        assert!(c.automatic);
        assert_eq!(c.recorded_source, source);
        assert_eq!(c.recorded_language, "zh");
        assert!(
            c.prepare_start(SessionSource::ChatGpt, "en".into(), false)
                .is_none()
        );
        assert_eq!(c.recorded_source, source);
        assert!(c.state.permissions(generation, true));
        let (recorder, recording, audio) =
            stop_failure_fixture::recorder(&storage, generation, c.events_tx.clone(), Input::Valid);
        c.recorder = recorder;
        let worker = controlled_worker(&mut c, 1);
        c.stop();
        assert_eq!(
            worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
            generation
        );
        assert_eq!(c.state.phase, Phase::Transcribing);
        assert!(!c.allow_delivery);
        assert_eq!(c.recorded_source, source);
        worker
            .reply
            .send(Ok("synthetic CLI result".into()))
            .unwrap();
        worker
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        c.poll();
        assert_eq!(c.state.phase, Phase::Ready);
        assert_eq!(c.transcript, "synthetic CLI result");
        assert!(recording.upgrade().is_none() && !audio.exists());
        assert_eq!(c.source_id, CHATGPT);
        assert_eq!(c.language, "en");
        worker.thread.join().unwrap();
    }
    // Called on the OS main thread by stop_failure. Feed the live controller
    // snapshots to the normal display policy without opening a native window.
    pub(crate) fn refusal_refresh(
        partial: bool,
        mut refresh: impl FnMut(crate::status_overlay::Snapshot),
    ) {
        use crate::delivery::AcceptanceFixture;
        use crate::status_overlay::TargetHint;
        use std::rc::Rc;
        let mut c = Controller::new();
        c.automatic = true;
        let app = ApplicationTarget {
            pid: 42,
            bundle: "test.editor".into(),
        };
        let fixture = if partial {
            AcceptanceFixture::missing_field(false, false)
        } else {
            AcceptanceFixture::read_only(900.)
        };
        let counts = Rc::new(std::cell::Cell::new((0, 0)));
        let (generation, _) = c
            .prepare_gui_start(
                GuiStartOrigin::Shortcut(Some(&app)),
                None,
                |delivery, _, original| fixture.begin_shortcut(delivery, original, counts.clone()),
                |_| None,
            )
            .unwrap();
        let watch = Rc::downgrade(c.shortcut_watch.as_ref().unwrap());
        c.capture_started(generation, false, None, None);
        let now = Instant::now();
        if partial {
            assert_eq!(c.delivery.method(), Some("clipboard_final"));
            assert_eq!(c.shortcut_focus.strong_count(), 1);
            fixture.show_field(true);
            fixture.field_bounds(520., 0., 400., 82.);
            // poll_dictation samples before processing this preview. No panel
            // has seen the bounds when the paste failure releases the monitor.
            c.observe_shortcut_at(now, || true);
            assert!(c.overlay_snapshot().focus.unwrap().field.is_some());
            c.events_tx
                .send((generation, AudioEvent::Partial("预览".into())))
                .unwrap();
            c.poll();
            assert_eq!(c.transcript, "预览");
            assert_eq!(c.delivery.failure_stage(), Some("focus"));
            fixture.show_field(false);
        } else {
            assert!(c.delivery.capture_failed());
        }
        assert!(c.shortcut_focus.upgrade().is_none() && !c.delivery.has_pending());
        for tick in 0..4 {
            match tick {
                1 if !partial => fixture.resize_read_only(860.),
                2 => fixture.change_focus(),
                3 => fixture.show_field(true),
                _ => {}
            }
            if !partial || tick > 0 {
                c.poll();
            }
            let interval = if partial { 300 } else { 3000 };
            c.observe_shortcut_at(now + Duration::from_millis(tick * interval), || true);
            let snapshot = c.overlay_snapshot();
            assert_eq!(snapshot.hint, (tick < 2).then_some(TargetHint::Unavailable));
            refresh(snapshot);
        }
        c.delivery.deliver("测", true);
        assert_eq!(c.delivery.receipt().submitted_operations, 0);
        assert_eq!((counts.get(), fixture.readback().1), ((0, 0), 0));
        c.cancel();
        assert!(watch.upgrade().is_none() && c.overlay_snapshot().stage.is_none());
    }

    // Start with W1 alone. The first readable field can precede the first HUD
    // frame or arrive one poll later, after recording has started.
    pub(crate) fn window_refusal_refresh(mut layout: impl FnMut(crate::status_overlay::Snapshot)) {
        use crate::status_overlay::{CaptureStage, Stage, TargetHint, Visibility};
        use std::rc::Rc;
        let app = ApplicationTarget {
            pid: crate::acceptance::tests::preferences().orca_pid,
            bundle: "com.example.Editor".into(),
        };
        let identity = ["AXFocusedUIElement", "AXFocusedWindow"];
        for (delayed, enabled) in [(false, true), (true, true), (false, false)] {
            let mut c = Controller::new();
            c.automatic = true;
            let fixture = crate::delivery::AcceptanceFixture::window_only_refusal();
            let initial = fixture.readback();
            let counts = Rc::new(std::cell::Cell::new((0, 0)));
            assert!(fixture.take_focus_reads().is_empty());
            c.start_gui_with(
                GuiStartOrigin::Shortcut(Some(&app)),
                |_| (true, true),
                |delivery, _, original| fixture.begin_shortcut(delivery, original, counts.clone()),
                |_, _, _| {},
            );
            assert_eq!(
                fixture.take_focus_reads(),
                ["AXFocusedWindow", "AXFocusedUIElement"]
            );
            assert!(c.delivery.capture_failed() && c.shortcut_focus.upgrade().is_none());
            assert_eq!(c.delivery.failure_stage(), Some("focus"));
            let watch = Rc::downgrade(c.shortcut_watch.as_ref().unwrap());
            let generation = c.state.generation();
            let mut visibility = Visibility::default();
            let mut now = Instant::now();
            if delayed {
                c.observe_shortcut_at(now, || enabled);
                let pending = c.overlay_snapshot();
                assert_eq!(visibility.observe(pending, enabled), Some(Stage::Preparing));
                assert!(pending.focus.unwrap().field.is_none());
                assert_eq!(fixture.take_focus_reads(), identity);
                now += Duration::from_millis(300);
                c.capture_started(generation, false, None, None);
            }
            fixture.show_field(true);
            fixture.field_bounds(520., 0., 400., 82.);
            c.observe_shortcut_at(now, || enabled);
            let snapshot = c.overlay_snapshot();
            assert_eq!(snapshot.origin_pid, Some(app.pid));
            assert_eq!(snapshot.generation, generation);
            assert_eq!(snapshot.hint, Some(TargetHint::Unavailable));
            let stage = if delayed {
                Stage::Capture(CaptureStage::Recording)
            } else {
                Stage::Preparing
            };
            assert_eq!(
                visibility.observe(snapshot, enabled),
                enabled.then_some(stage)
            );
            if enabled {
                assert_eq!(
                    fixture.take_focus_reads(),
                    [
                        "AXFocusedUIElement",
                        "AXFocusedWindow",
                        "AXPosition",
                        "AXSize"
                    ]
                );
                layout(snapshot);
            } else {
                assert_eq!(fixture.take_focus_reads(), identity);
                assert!(snapshot.focus.unwrap().field.is_none());
                assert!(visibility.observe(snapshot, true).is_none());
            }
            fixture.change_focus();
            fixture.field_bounds(0., 0., 180., 35.);
            c.observe_shortcut_at(now + Duration::from_millis(299), || enabled);
            assert!(fixture.take_focus_reads().is_empty());
            if !delayed {
                c.capture_started(generation, false, None, None);
            }
            c.observe_shortcut_at(now + Duration::from_millis(300), || enabled);
            let next = c.overlay_snapshot();
            assert_eq!(next.hint, Some(TargetHint::Unavailable));
            assert_eq!(
                next.focus.unwrap().field.map(|r| r.size.height),
                enabled.then_some(35.)
            );
            assert_eq!(
                snapshot.focus.unwrap().field.map(|r| r.size.height),
                enabled.then_some(82.)
            );
            assert!(c.shortcut_focus.upgrade().is_none() && !c.delivery.has_pending());
            c.delivery.deliver("测", true);
            assert_eq!(c.delivery.receipt().submitted_operations, 0);
            c.cancel();
            let cancelled = c.overlay_snapshot();
            assert!(
                watch.upgrade().is_none() && cancelled.stage.is_none() && cancelled.focus.is_none()
            );
            assert!(visibility.observe(cancelled, enabled).is_none());
            assert!(visibility.observe(snapshot, enabled).is_none());
            assert_eq!((counts.get(), fixture.readback()), ((0, 0), initial));
        }
    }

    fn shortcut_terminal_hint(
        refresh_dismissal: impl Fn(&Controller, crate::status_overlay::Snapshot),
    ) {
        use crate::delivery::AcceptanceFixture;
        use crate::status_overlay::{CaptureStage, Stage, TargetHint, Visibility};
        use std::{cell::Cell, os::unix::fs::PermissionsExt, rc::Rc};
        use voiceport_control::{
            DeliveryState,
            trace::{
                ClipboardBinding, ClipboardCapture, DeliveryCheck, DeliveryGuard, Evidence,
                Journal, OverlayHideReason,
            },
        };

        let interval = Duration::from_millis(300);
        let temp = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let journal = Journal::for_socket_in(
            &temp.path().join("control.sock"),
            &temp.path().join("diagnostics"),
        );
        for case in [
            "editor",
            "editor-switch-field",
            "editor-switch-window",
            "editor-expire",
            "editor-next",
            "terminal",
            "terminal-late",
            "terminal-switched",
            "clipboard",
            "clipboard-late",
            "clipboard-switched",
            "clipboard-window",
            "clipboard-descendant",
            "clipboard-descendant-switched",
            "clipboard-descendant-window-changed",
            "clipboard-descendant-selection",
            "clipboard-wechat-window-seeded",
            "clipboard-wechat-window-empty",
            "clipboard-wechat-window-late-field",
            "clipboard-wechat-window-changed",
            "missing",
        ] {
            let clipboard = case.starts_with("clipboard");
            let descendant = case.starts_with("clipboard-descendant");
            let selection_refused = case == "clipboard-descendant-selection";
            let wechat_window = case.starts_with("clipboard-wechat-window-");
            let empty_draft = case == "clipboard-wechat-window-empty";
            let late_wechat_field = case == "clipboard-wechat-window-late-field";
            let window_changed = matches!(
                case,
                "clipboard-descendant-window-changed" | "clipboard-wechat-window-changed"
            );
            let stable_wechat_window = wechat_window && !late_wechat_field && !window_changed;
            let editor = case.starts_with("editor");
            let app = ApplicationTarget {
                pid: crate::acceptance::tests::preferences().orca_pid,
                bundle: if descendant || wechat_window {
                    "com.tencent.xinWeChat"
                } else if clipboard {
                    "com.example.Editor"
                } else {
                    crate::acceptance::ORCA
                }
                .into(),
            };
            let fixture = match case {
                _ if descendant || wechat_window => AcceptanceFixture::wechat_receiver(empty_draft),
                "clipboard-window" => AcceptanceFixture::missing_field(false, false),
                _ if clipboard => AcceptanceFixture::compatible_receiver(),
                _ => AcceptanceFixture::orca_receiver(!editor),
            };
            if editor {
                fixture.field_bounds(100., 100., 400., 60.);
            }
            let late = case.ends_with("-late");
            let preparing = late || case == "missing";
            let has_field = !preparing && case != "clipboard-window" && !wechat_window;
            fixture.show_field(has_field);
            let before = fixture.readback();
            let paste = Rc::new(Cell::new((0, 0)));
            let mut c = Controller::new();
            c.gui_traces.bind(journal.clone());
            let (generation, _) = c
                .prepare_gui_start(
                    GuiStartOrigin::Shortcut(Some(&app)),
                    None,
                    |delivery, _, original| {
                        fixture.begin_shortcut(delivery, original, paste.clone())
                    },
                    |_| None,
                )
                .unwrap();
            assert_eq!(c.delivery.preparing_input(), preparing);
            c.capture_started(generation, false, None, None);
            let mut now = Instant::now();
            c.observe_shortcut_at(now, || true);
            let mut snapshot = c.overlay_snapshot();
            if preparing {
                assert_eq!(snapshot.hint, Some(TargetHint::Unconfirmed));
                if late {
                    fixture.show_field(true);
                    now += interval;
                    c.observe_shortcut_at(now, || true);
                    assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Unconfirmed));
                    c.poll_delivery();
                    snapshot = c.overlay_snapshot();
                    assert!(!c.delivery.preparing_input());
                }
            }
            if wechat_window {
                assert_eq!(before.0, if empty_draft { "" } else { "A|B" });
                assert_eq!(snapshot.hint, Some(TargetHint::WeChatWindow), "{case}");
            } else {
                let hint = match case {
                    _ if editor => TargetHint::Field,
                    "missing" | "clipboard-window" => TargetHint::Unconfirmed,
                    _ => TargetHint::Located,
                };
                assert_eq!(snapshot.hint, Some(hint), "{case}");
            }
            let focus = snapshot.focus.unwrap();
            assert_eq!(focus.same_field, has_field || late);
            assert_eq!(focus.field.is_some(), editor);
            assert!(focus.caret.is_none());
            if descendant {
                fixture.expose_focus_as_descendant();
                now += interval;
                c.observe_shortcut_at(now, || true);
                assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Located));
            }
            if window_changed {
                fixture.other_window(true);
                c.observe_shortcut_at(now + interval, || true);
                assert!(c.overlay_snapshot().focus_guard);
                assert!(c.overlay_snapshot().stage.is_none());
                assert!(c.overlay_snapshot().hint.is_none());
            }
            if selection_refused || late_wechat_field {
                if late_wechat_field {
                    fixture.show_field(true);
                } else {
                    AcceptanceFixture::select_first_character();
                }
                now += interval;
                c.observe_shortcut_at(now, || true);
                assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Unavailable));
            }
            if matches!(case, "terminal" | "clipboard") {
                fixture.show_field(false);
                now += interval;
                c.observe_shortcut_at(now, || true);
                assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Unconfirmed));
                fixture.show_field(true);
                now += interval;
                c.observe_shortcut_at(now, || true);
                assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Located));
            }
            if case.ends_with("-switched") {
                let mut visibility = Visibility::default();
                assert_eq!(
                    visibility.observe(snapshot, true),
                    Some(Stage::Capture(CaptureStage::Recording))
                );
                fixture.change_focus();
                c.observe_shortcut_at(now + interval, || true);
                let changed = c.overlay_snapshot();
                assert!(changed.focus_guard);
                assert!(visibility.observe(changed, true).is_none());
                fixture.show_field(true);
                c.observe_shortcut_at(now + 2 * interval, || true);
                assert!(c.overlay_snapshot().stage.is_none());
                assert!(visibility.observe(snapshot, true).is_none());
            }
            assert_eq!(fixture.readback(), before);
            if descendant || (wechat_window && !stable_wechat_window) {
                c.delivery.finish_preview();
                c.observe_gui_delivery(false);
            }
            if selection_refused {
                assert!(c.shortcut_focus.upgrade().is_none());
                assert!(c.shortcut_watch.is_some());
                let recording = Some(Stage::Capture(CaptureStage::Recording));
                for (label, field_present) in [("same descendant", true), ("unknown focus", false)]
                {
                    fixture.show_field(field_present);
                    now += interval;
                    c.observe_shortcut_at(now, || true);
                    let snapshot = c.overlay_snapshot();
                    assert_eq!(snapshot.stage, recording, "{label}");
                    assert!(!snapshot.focus_guard, "{label}");
                }
                let presented = c.overlay_snapshot();
                fixture.change_focus();
                now += interval;
                c.observe_shortcut_at(now, || true);
                let switched = c.overlay_snapshot();
                assert!(
                    switched.focus_guard,
                    "passive watch: replacement descendant"
                );
                assert!(switched.stage.is_none());
                refresh_dismissal(&c, presented);
                let trace = journal
                    .query(c.gui_traces.get(generation).unwrap().id())
                    .unwrap();
                let hides: Vec<_> = trace
                    .events
                    .iter()
                    .filter_map(|record| match record.evidence {
                        Evidence::Operation(TraceEvent::OverlayHidden { reason, recording }) => {
                            Some((record.generation, reason, recording))
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(hides, [(generation, OverlayHideReason::FocusGuard, true)]);
                println!(
                    "shortcut-terminal-hint: passive watch logged one focus_guard while recording"
                );
                fixture.show_field(true);
                c.observe_shortcut_at(now + interval, || true);
                assert!(c.overlay_snapshot().stage.is_none());
            }
            assert!(c.state.transcribe());
            c.active = Some(ActiveJob {
                text_receipt: None,
                generation,
                cancel: CancellationToken::new(),
                custody: Custody::default(),
                _recording: None,
            });
            let (jobs, _incoming) = mpsc::sync_channel(1);
            let (outgoing, results) = mpsc::channel();
            c.worker = Some(Worker { jobs, results });
            outgoing
                .send(Completion {
                    processed: None,
                    generation,
                    elapsed: None,
                    result: Ok("测".into()),
                })
                .unwrap();
            c.poll();
            c.poll_delivery();
            let receipt = c.delivery.receipt();
            let (text, posts, clipboard_text) = fixture.readback();
            let uses_clipboard = stable_wechat_window
                || matches!(
                    case,
                    "clipboard" | "clipboard-late" | "clipboard-window" | "clipboard-descendant"
                );
            assert_eq!(
                clipboard_text,
                if uses_clipboard { "测" } else { &before.2 }
            );
            match case {
                "terminal" | "terminal-late" => {
                    assert_eq!(receipt.state, DeliveryState::Submitted);
                    assert_eq!(receipt.submitted_operations, 1);
                    assert_eq!(receipt.confirmed_operations, 0);
                    assert_eq!((text, posts), (format!("{}测", before.0), 1));
                    assert_eq!(paste.get(), (0, 0));
                }
                _ if uses_clipboard => {
                    assert_eq!(receipt.state, DeliveryState::Submitted);
                    assert_eq!(receipt.submitted_operations, 1);
                    assert_eq!(receipt.confirmed_operations, 0);
                    if descendant {
                        assert_eq!((text.as_str(), posts), ("A测B", 1));
                    } else {
                        assert_eq!((text.as_str(), posts), (before.0.as_str(), 0));
                    }
                    assert_eq!(paste.get(), (1, 1));
                }
                _ if editor => {
                    assert_eq!(receipt.state, DeliveryState::Confirmed);
                    assert_eq!(receipt.confirmed_operations, 1);
                    assert_eq!((text.as_str(), posts), ("测", 1));
                    assert_eq!(paste.get(), (0, 0));
                }
                _ => {
                    assert_eq!(receipt.submitted_operations, 0);
                    assert_eq!((text, posts), (before.0, 0));
                    assert_eq!(paste.get(), (0, 0));
                }
            }
            assert!(
                matches!(c.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
            );
            assert_eq!(c.transcript, "测");
            if descendant || wechat_window {
                let trace = c.gui_traces.get(generation).unwrap();
                let report = journal.query(trace.id()).unwrap();
                let captures: Vec<_> = report
                    .events
                    .iter()
                    .filter_map(|record| match record.evidence {
                        Evidence::Operation(TraceEvent::ClipboardTargetCaptured { capture }) => {
                            Some(capture)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    captures,
                    [ClipboardCapture {
                        binding: if wechat_window {
                            ClipboardBinding::WindowOnly
                        } else {
                            ClipboardBinding::Field
                        },
                        wechat: true,
                        missing_focus_ax_status: wechat_window.then_some(-25212),
                    }]
                );
                let expected_guard = match case {
                    "clipboard-descendant-switched" => Some(DeliveryGuard::FocusElementChanged),
                    _ if window_changed => Some(DeliveryGuard::FocusElementChanged),
                    "clipboard-descendant-selection" => Some(DeliveryGuard::Selection),
                    "clipboard-wechat-window-late-field" => Some(DeliveryGuard::FocusUnknown),
                    _ => None,
                };
                assert!(report.events.iter().any(|record| matches!(record.evidence,
                    Evidence::Operation(TraceEvent::Delivery { observation, settled: true, .. })
                        if observation.guard == expected_guard
                            && observation.check == expected_guard.map(|_| DeliveryCheck::PreWrite)
                            && observation.receipt == receipt
                )), "{case}");
            }
            if editor {
                use crate::status_overlay::{Outcome, RESULT_TIME};
                let mut view = Visibility::default();
                assert_eq!(view.observe(snapshot, true), snapshot.stage);
                let written = c.overlay_snapshot();
                assert_eq!(
                    view.observe(written, true),
                    Some(Stage::Result(Outcome::Written))
                );
                assert!(c.shortcut_focus.upgrade().is_none());
                assert!(!c.delivery.has_pending());
                match case {
                    "editor-switch-field" | "editor-switch-window" => {
                        if case == "editor-switch-field" {
                            fixture.change_focus();
                        } else {
                            fixture.other_window(true);
                        }
                        c.observe_shortcut_at(now + interval, || true);
                        let switched = c.overlay_snapshot();
                        assert!(switched.focus_guard, "{case}");
                        assert_eq!(view.observe(switched, true), None);
                        fixture.show_field(true);
                        fixture.other_window(false);
                        c.observe_shortcut_at(now + 2 * interval, || true);
                        assert!(c.overlay_snapshot().focus_guard);
                        assert_eq!(view.observe(c.overlay_snapshot(), true), None);
                        assert_eq!(view.observe(written, true), None);
                    }
                    "editor-expire" => {
                        c.gui_diagnostics.overlay_settled = Some(Instant::now() - RESULT_TIME);
                        c.poll();
                        assert!(c.shortcut_watch.is_none());
                        assert_eq!(view.observe(c.overlay_snapshot(), true), None);
                        assert_eq!(view.observe(written, true), None);
                    }
                    "editor-next" => {
                        let (next, _) = c
                            .prepare_start_with(StartProfile::gui(None), false, |_| unreachable!())
                            .unwrap();
                        assert!(next > generation && c.shortcut_watch.is_none());
                        assert_eq!(
                            view.observe(c.overlay_snapshot(), true),
                            Some(Stage::Preparing)
                        );
                        assert_eq!(view.observe(written, true), Some(Stage::Preparing));
                    }
                    _ => {}
                }
                assert_eq!(fixture.readback().1, 1);
            }
            println!("shortcut-terminal-hint: {case} passed");
        }
    }

    fn stop_during_terminal_read() {
        use crate::{delivery::AcceptanceFixture, shortcut::Shortcut};
        for click in [false, true] {
            let receiver = AcceptanceFixture::orca_terminal_without_echo();
            let mut fixture = Fixture::with_start(Input::Valid, |c| {
                c.automatic = true;
                c.state.begin().unwrap()
            });
            let c = &mut fixture.controller;
            let generation = c.state.generation();
            c.begin_gui_receipt(generation, true);
            c.gui_owns_delivery = true;
            c.allow_delivery = true;
            c.set_stop_shortcut(Some(Shortcut::DEFAULT.stop_chord()));
            c.delivery.begin().unwrap();
            assert!(c.poll_toggle_before_delivery());
            let worker = controlled_worker(c, 1);
            let origin = Instant::now();
            receiver.stop_during_ax_read();
            c.poll_delivery();
            assert_eq!(receiver.readback().1, 0);
            if click {
                receiver.observe_local_click();
            }
            let at = receiver.stop_press_time();
            c.stop_from_toggle(Some(at));
            assert_eq!(
                worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
                generation
            );
            let result = "完整终稿🙂";
            worker.reply.send(Ok(result.into())).unwrap();
            worker
                .published
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            for _ in 0..8 {
                c.poll();
            }
            assert_eq!(c.transcript, result);
            let (text, posts, _) = receiver.readback();
            assert_eq!(posts, usize::from(!click));
            assert_eq!(text, if click { "" } else { result });
            assert_eq!(c.delivery.receipt().submitted_operations, posts);
            assert_eq!(c.delivery.receipt().confirmed_operations, 0);
            println!(
                "generation={generation} phase=idle_ax edge_us={} elapsed_us={} click={click} posts={posts} guard={:?}",
                at.duration_since(origin).as_micros(),
                origin.elapsed().as_micros(),
                c.delivery.trace_observation().guard
            );
            worker.thread.join().unwrap();
        }
    }

    fn gui_delivery_without_devices() {
        use crate::delivery::model::{
            Failure as InputFailure, ReplacementFailure, Snapshot, Target, TextRange, byte_range,
        };
        use crate::status_overlay::{CaptureStage, Stage, TargetHint};
        use std::{cell::RefCell, rc::Rc};
        use voiceport_control::DeliveryState;

        struct ReceiverState {
            snapshot: Snapshot,
            failure: Option<InputFailure>,
            write_error: bool,
            writes: usize,
        }
        struct Receiver(Rc<RefCell<ReceiverState>>);
        impl Target for Receiver {
            fn read(&mut self) -> Result<Snapshot, InputFailure> {
                let receiver = self.0.borrow();
                if let Some(failure) = receiver.failure {
                    return Err(failure);
                }
                Ok(receiver.snapshot.clone())
            }
            fn replace(
                &mut self,
                range: TextRange,
                text: &str,
                expected: &Snapshot,
            ) -> Result<(), ReplacementFailure> {
                assert_eq!(
                    &self.read().map_err(ReplacementFailure::BeforeWrite)?,
                    expected
                );
                let mut receiver = self.0.borrow_mut();
                let bytes = byte_range(&receiver.snapshot.text, range).unwrap();
                receiver.snapshot.text.replace_range(bytes, text);
                receiver.snapshot.selection = TextRange {
                    location: range.location + text.encode_utf16().count(),
                    length: 0,
                };
                receiver.writes += 1;
                if receiver.write_error {
                    return Err(ReplacementFailure::Uncertain(InputFailure::Write));
                }
                Ok(())
            }
        }
        fn receiver() -> Rc<RefCell<ReceiverState>> {
            Rc::new(RefCell::new(ReceiverState {
                snapshot: Snapshot {
                    text: "A|B".into(),
                    selection: TextRange {
                        location: 1,
                        length: 1,
                    },
                },
                failure: None,
                write_error: false,
                writes: 0,
            }))
        }
        fn start(c: &mut Controller) -> (u64, Rc<RefCell<ReceiverState>>) {
            let receiver = receiver();
            c.language = "zh".into();
            let (generation, _) = c
                .prepare_start_with(StartProfile::gui(None), true, |delivery| {
                    delivery.begin_fixture(Box::new(Receiver(receiver.clone())))
                })
                .unwrap();
            assert_eq!(c.overlay_snapshot().stage, Some(Stage::Preparing));
            c.capture_started(generation, false, None, None);
            assert_eq!(
                c.overlay_snapshot().stage,
                Some(Stage::Capture(CaptureStage::Recording))
            );
            assert!(c.state.transcribe());
            c.gui_diagnostics.start_overlay_stage();
            assert_eq!(c.overlay_snapshot().stage, Some(Stage::Transcribing));
            c.active = Some(ActiveJob {
                text_receipt: None,
                generation,
                cancel: CancellationToken::new(),
                custody: Custody::default(),
                _recording: None,
            });
            (generation, receiver)
        }
        fn finish(c: &mut Controller, outgoing: &Sender<Completion>, generation: u64, text: &str) {
            outgoing
                .send(Completion {
                    processed: c.recorded_output.prepare_text(text, |_| None),
                    elapsed: None,
                    generation,
                    result: Ok(text.into()),
                })
                .unwrap();
            c.poll();
        }

        // Same app and two otherwise identical receivers. Only the original
        // capture for this generation may receive a final, never a stale callback.
        {
            let mut c = Controller::new();
            c.language = "zh".into();
            let (outgoing, results) = mpsc::channel();
            let (jobs, incoming) = mpsc::sync_channel(1);
            c.worker = Some(Worker { jobs, results });
            let app = ApplicationTarget {
                pid: 42,
                bundle: "test.editor".into(),
            };
            let fields = [receiver(), receiver()];
            c.automatic = true;
            c.transcript = "原结果".into();
            fields[0].borrow_mut().failure = Some(InputFailure::Accessibility);
            assert!(
                c.prepare_gui_start(
                    GuiStartOrigin::Shortcut(Some(&app)),
                    None,
                    |delivery, _, _| delivery.begin_fixture(Box::new(Receiver(fields[0].clone()))),
                    |_| None
                )
                .is_none()
            );
            assert_eq!(c.state.phase, Phase::Failed);
            assert_eq!(c.transcript, "原结果");
            assert_eq!(c.overlay_snapshot().stage, Some(Stage::StartRejected));
            assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Permission));
            c.capture_failure_until = Some(Instant::now());
            assert!(c.overlay_snapshot().stage.is_none());
            for failure in [
                InputFailure::FocusElementChanged,
                InputFailure::Accessibility,
            ] {
                let (generation, _) = c
                    .prepare_gui_start(
                        GuiStartOrigin::Shortcut(Some(&app)),
                        None,
                        |delivery, _, _| delivery.begin_delayed_fixture(failure),
                        |_| None,
                    )
                    .unwrap();
                let mut visibility = crate::status_overlay::Visibility::default();
                let initial = c.overlay_snapshot();
                assert_eq!(initial.hint, Some(TargetHint::Unconfirmed));
                assert_eq!(visibility.observe(initial, true), Some(Stage::Preparing));
                c.capture_trace = Some(AudioTrace::new(generation, Origin::Shortcut, None));
                c.capture_started(generation, false, None, None);
                assert_eq!(
                    visibility.observe(c.overlay_snapshot(), true),
                    Some(Stage::Capture(CaptureStage::Recording))
                );
                c.poll_delivery();
                assert!(c.delivery.capture_failed());
                if failure == InputFailure::FocusElementChanged {
                    assert!(c.overlay_snapshot().stage.is_none());
                    assert!(visibility.observe(c.overlay_snapshot(), true).is_none());
                    assert!(visibility.observe(initial, true).is_none());
                    assert!(c.state.transcribe());
                    c.active = Some(ActiveJob {
                        text_receipt: None,
                        generation,
                        cancel: CancellationToken::new(),
                        custody: Custody::default(),
                        _recording: None,
                    });
                    finish(&mut c, &outgoing, generation, "保留换窗结果");
                    assert_eq!(c.transcript, "保留换窗结果");
                    assert_eq!(c.delivery.receipt().submitted_operations, 0);
                } else {
                    assert!(!c.recorded_source.is_local());
                    assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Unavailable));
                    c.events_tx
                        .send((generation, AudioEvent::Partial("保留预览".into())))
                        .unwrap();
                    c.events_tx
                        .send((generation, AudioEvent::Failed("合成采集故障".into())))
                        .unwrap();
                    c.poll();
                    assert_eq!(c.state.phase, Phase::Failed);
                    assert_eq!(c.transcript, "保留预览");
                    assert_eq!(
                        c.gui_dictation_receipt().unwrap().transcription,
                        TranscriptionState::Failed
                    );
                    assert_eq!(c.delivery.failure_stage(), Some("accessibility"));
                    assert_eq!(c.overlay_snapshot().hint, None);
                    assert_eq!(
                        visibility.observe(c.overlay_snapshot(), true),
                        Some(Stage::CaptureFailed(AudioStage::Recording))
                    );
                    c.capture_failure_until = Some(Instant::now());
                    assert!(c.overlay_snapshot().stage.is_none());
                }
            }
            // Key-down can return just A or just W1. After refusal, only a
            // fresh match of A may establish the missing window identity.
            for (field_first, gap) in [(true, false), (true, true), (false, false), (false, true)] {
                let fixture = if field_first {
                    let field = crate::delivery::AcceptanceFixture::read_only(900.);
                    field.hide_window();
                    field
                } else {
                    crate::delivery::AcceptanceFixture::window_only_refusal()
                };
                let counts = Rc::new(std::cell::Cell::new((0, 0)));
                let (generation, _) = c
                    .prepare_gui_start(
                        GuiStartOrigin::Shortcut(Some(&app)),
                        None,
                        |delivery, _, original| {
                            fixture.begin_shortcut(delivery, original, counts.clone())
                        },
                        |_| None,
                    )
                    .unwrap();
                assert!(c.delivery.capture_failed() && c.shortcut_focus.upgrade().is_none());
                let watch = Rc::downgrade(c.shortcut_watch.as_ref().unwrap());
                let mut visibility = crate::status_overlay::Visibility::default();
                c.capture_started(generation, false, None, None);
                let mut now = Instant::now();
                let mut observe = |visible: bool, height: Option<f64>| {
                    c.observe_shortcut_at(now, || true);
                    now += Duration::from_millis(300);
                    let snapshot = c.overlay_snapshot();
                    assert_eq!(visibility.observe(snapshot, true).is_some(), visible);
                    assert_eq!(snapshot.hint, visible.then_some(TargetHint::Unavailable));
                    assert_eq!(snapshot.focus.is_some(), visible);
                    if let Some(geometry) = snapshot.focus {
                        assert!(!geometry.matched && geometry.caret.is_none());
                        assert_eq!(geometry.field.map(|r| r.size.height), height);
                    }
                };
                if field_first {
                    if gap {
                        fixture.show_field(false);
                        fixture.other_window(true);
                        observe(true, None); // Unrelated W2 must not be claimed.
                        fixture.show_field(true);
                    }
                    fixture.other_window(false);
                    observe(true, Some(900.));
                    if gap {
                        fixture.resize_read_only(860.);
                        observe(true, Some(860.));
                    }
                } else {
                    observe(true, None); // W1 confirmed, AXCannotComplete for the field.
                    if gap {
                        fixture.show_field(true);
                        fixture.field_bounds(520., 0., 400., 82.);
                        fixture.hide_window();
                        observe(true, None); // No W1 match, no anonymous geometry.
                        fixture.other_window(false);
                        observe(true, Some(82.));
                        fixture.change_focus();
                        fixture.field_bounds(0., 0., 180., 35.);
                        observe(true, Some(35.)); // B replaces only the exclusion.
                    }
                }
                fixture.show_field(false);
                if gap {
                    fixture.hide_window();
                    observe(true, Some(if field_first { 860. } else { 35. }));
                }
                if gap && !field_first {
                    fixture.show_field(true);
                    fixture.field_bounds(0., 0., 900., 800.);
                }
                assert!(fixture.take_focus_reads().is_empty());
                fixture.other_window(true);
                observe(false, None);
                assert_eq!(
                    fixture.take_focus_reads(),
                    ["AXFocusedUIElement", "AXFocusedWindow"]
                );
                fixture.other_window(false);
                fixture.show_field(true);
                observe(false, None);
                assert!(fixture.take_focus_reads().is_empty());
                assert!(c.state.transcribe());
                c.active = Some(ActiveJob {
                    text_receipt: None,
                    generation,
                    cancel: CancellationToken::new(),
                    custody: Custody::default(),
                    _recording: None,
                });
                finish(&mut c, &outgoing, generation, "保留结果");
                assert_eq!(c.transcript, "保留结果");
                assert!(watch.upgrade().is_none() && c.overlay_snapshot().stage.is_none());
                assert_eq!(c.delivery.receipt().submitted_operations, 0);
                assert_eq!((counts.get(), fixture.readback().1), ((0, 0), 0));
            }
            println!(
                "gui-delivery: field-first and window-only refusals dismissed on window change, no adoption or writes, result retained"
            );
            // The delivery monitor is the only long-lived owner of the pin.
            // Test each first failure before the next HUD refresh, including
            // Partial and the synchronous stop flush that run before idle().
            #[derive(Clone, Copy, PartialEq)]
            enum Exit {
                Idle,
                Partial,
                Stop,
            }
            #[derive(Clone, Copy, PartialEq)]
            enum Move {
                Stay,
                Field,
                Window,
                DuringTranscription,
            }
            let temp = tempfile::tempdir().unwrap();
            let store = Storage::at(temp.path().canonicalize().unwrap().join(NAMESPACE));
            for (terminal, exit) in [
                (true, Exit::Idle),
                (true, Exit::Partial),
                (true, Exit::Stop),
                (false, Exit::Partial),
                (false, Exit::Stop),
            ] {
                for movement in [
                    Move::Stay,
                    Move::Field,
                    Move::Window,
                    Move::DuringTranscription,
                ] {
                    let fixture = if terminal {
                        crate::delivery::AcceptanceFixture::shortcut_terminal()
                    } else {
                        crate::delivery::AcceptanceFixture::missing_field(false, false)
                    };
                    let counts = Rc::new(std::cell::Cell::new((0, 0)));
                    let (generation, _) = c
                        .prepare_gui_start(
                            GuiStartOrigin::Shortcut(Some(&app)),
                            None,
                            |delivery, _, original| {
                                fixture.begin_shortcut(delivery, original, counts.clone())
                            },
                            |_| None,
                        )
                        .unwrap();
                    c.capture_started(generation, false, None, None);
                    assert!(c.recorded_output.is_identity() && c.recorded_menu.is_none());
                    assert_eq!(
                        c.delivery.method(),
                        Some(if terminal {
                            "terminal"
                        } else {
                            "clipboard_final"
                        })
                    );
                    let weak = c.shortcut_focus.clone();
                    let watch = Rc::downgrade(c.shortcut_watch.as_ref().unwrap());
                    assert_eq!(weak.strong_count(), 1);
                    let mut visibility = crate::status_overlay::Visibility::default();
                    let recording = Stage::Capture(CaptureStage::Recording);
                    let initial = c.overlay_snapshot();
                    assert_eq!(visibility.observe(initial, true), Some(recording));
                    let mut now = Instant::now();
                    if terminal {
                        crate::delivery::AcceptanceFixture::select_first_character();
                    } else {
                        fixture.show_field(true);
                    }
                    // poll_dictation observes first. One Partial also arrives
                    // during the 300 ms gap and discovers A in verify() itself.
                    if !(exit == Exit::Partial && movement == Move::Stay) {
                        c.observe_shortcut_at(now, || true);
                        assert_eq!(c.overlay_snapshot().hint, Some(TargetHint::Unavailable));
                    }
                    match exit {
                        Exit::Idle => c.poll_delivery(),
                        Exit::Partial => {
                            c.events_tx
                                .send((generation, AudioEvent::Partial("预览".into())))
                                .unwrap();
                            c.poll();
                            assert_eq!(c.transcript, "预览");
                        }
                        Exit::Stop => {
                            let (recorder, _, _) = stop_failure_fixture::recorder(
                                &store,
                                generation,
                                c.events_tx.clone(),
                                Input::Valid,
                            );
                            c.recorder = recorder;
                            c.stop();
                            assert_eq!(c.state.phase, Phase::Transcribing);
                            assert_eq!(incoming.try_recv().unwrap().generation, generation);
                        }
                    }
                    assert_eq!(
                        c.delivery.failure_stage(),
                        Some(if terminal { "selection" } else { "focus" })
                    );
                    assert!(!c.delivery.original_focus_unavailable());
                    assert!(weak.upgrade().is_none() && !c.delivery.has_pending());
                    assert!(watch.upgrade().is_some());
                    c.observe_shortcut_at(now, || true);
                    let refused = c.overlay_snapshot();
                    let current = if exit == Exit::Stop {
                        Stage::Transcribing
                    } else {
                        recording
                    };
                    assert_eq!(visibility.observe(refused, true), Some(current));
                    assert_eq!(
                        refused.hint,
                        (exit != Exit::Stop).then_some(TargetHint::Unavailable)
                    );
                    assert!(refused.focus.is_some_and(|geometry| !geometry.matched));
                    let mut lost = false;
                    for stage in [recording, Stage::Transcribing] {
                        if exit == Exit::Stop && stage == recording {
                            continue;
                        }
                        if stage == Stage::Transcribing && exit != Exit::Stop {
                            assert!(c.state.transcribe());
                        }
                        let switch = match movement {
                            Move::Stay => false,
                            Move::DuringTranscription => stage == Stage::Transcribing,
                            Move::Field | Move::Window => stage == current,
                        };
                        if switch {
                            if movement == Move::Window {
                                fixture.other_window(true);
                            } else {
                                fixture.change_focus();
                            }
                            lost = true;
                        } else {
                            fixture.show_field(false);
                        }
                        for restore in [false, true] {
                            if restore {
                                fixture.other_window(false);
                                fixture.show_field(true);
                            }
                            now += Duration::from_millis(300);
                            c.observe_shortcut_at(now, || true);
                            c.poll();
                            c.observe_shortcut_at(now, || true);
                            let snapshot = c.overlay_snapshot();
                            assert_eq!(snapshot.stage, (!lost).then_some(stage));
                            assert_eq!(
                                visibility.observe(snapshot, true),
                                (!lost).then_some(stage)
                            );
                            if lost {
                                assert!(visibility.observe(initial, true).is_none());
                            }
                        }
                    }
                    if exit != Exit::Stop {
                        c.active = Some(ActiveJob {
                            text_receipt: None,
                            generation,
                            cancel: CancellationToken::new(),
                            custody: Custody::default(),
                            _recording: None,
                        });
                    }
                    finish(&mut c, &outgoing, generation, "保留结果");
                    assert_eq!(c.transcript, "保留结果");
                    assert_eq!(watch.upgrade().is_none(), lost);
                    let result = c.overlay_snapshot();
                    assert_eq!(result.focus_guard, lost);
                    assert_eq!(
                        result.stage,
                        (!lost).then_some(Stage::Result(crate::status_overlay::Outcome::Copy))
                    );
                    assert_eq!(visibility.observe(result, true), result.stage);
                    assert_eq!(c.delivery.receipt().submitted_operations, 0);
                    let (text, posts, _) = fixture.readback();
                    assert_eq!(
                        (text.as_str(), posts, counts.get()),
                        (if terminal { "甲乙丙" } else { "" }, 0, (0, 0))
                    );
                }
            }
            println!(
                "gui-delivery: idle, Partial and stop flush released delivery before refresh, no retarget or revival"
            );
            // No field at key-down or in the bounded descendant scan. Switch
            // immediately after W1, or reveal A before/after recording starts.
            #[derive(Clone, Copy, PartialEq)]
            enum Change {
                Window,
                None,
                Field,
                FieldThenGap,
            }
            for display in [false, true] {
                for (delayed, change) in [
                    (true, Change::Window),
                    (false, Change::Window),
                    (true, Change::Field),
                    (false, Change::None),
                    (false, Change::Field),
                    (false, Change::FieldThenGap),
                ] {
                    let switch = change == Change::Window;
                    let late = matches!(change, Change::Field | Change::FieldThenGap);
                    let disappears = change == Change::FieldThenGap;
                    let fixture =
                        crate::delivery::AcceptanceFixture::missing_field(delayed, switch);
                    let counts = Rc::new(std::cell::Cell::new((0, 0)));
                    let (generation, _) = c
                        .prepare_gui_start(
                            GuiStartOrigin::Shortcut(Some(&app)),
                            None,
                            |delivery, _, original| {
                                fixture.begin_shortcut(delivery, original, counts.clone())
                            },
                            |_| None,
                        )
                        .unwrap();
                    let snapshot = c.overlay_snapshot();
                    let unavailable = Some(TargetHint::Unavailable);
                    let uncertain = Some(TargetHint::Unconfirmed);
                    assert_eq!(snapshot.hint, if switch { unavailable } else { uncertain });
                    assert_eq!(snapshot.focus.is_none(), switch);
                    assert_eq!(c.delivery.failure_stage(), switch.then_some("focus"));
                    assert_eq!(c.delivery.preparing_input(), delayed && !switch);
                    assert_eq!(c.delivery.uses_clipboard(), !delayed && !switch);
                    let now = Instant::now();
                    if disappears {
                        fixture.show_field(true);
                        c.observe_shortcut_at(now, || display);
                        assert_eq!(c.overlay_snapshot().hint, unavailable);
                    }
                    c.capture_started(generation, false, None, None);
                    if late {
                        fixture.show_field(!disappears);
                    }
                    c.observe_shortcut_at(now + Duration::from_millis(300), || display);
                    if late {
                        assert_eq!(
                            c.overlay_snapshot().hint,
                            if delayed { uncertain } else { unavailable }
                        );
                    }
                    c.poll_delivery();
                    let blocked = switch || (!delayed && late);
                    let hint = if blocked {
                        unavailable
                    } else if delayed {
                        Some(TargetHint::Field)
                    } else {
                        uncertain
                    };
                    assert_eq!(c.overlay_snapshot().hint, hint);
                    if late && !delayed {
                        assert!(
                            c.message.contains("无法自动写入") && c.message.contains("面板复制")
                        );
                        assert!(!c.message.contains("粘贴"));
                    }
                    assert_eq!(counts.get(), (0, 0));
                    assert_eq!(fixture.readback().1, 0);
                    assert!(c.state.transcribe());
                    c.active = Some(ActiveJob {
                        text_receipt: None,
                        generation,
                        cancel: CancellationToken::new(),
                        custody: Custody::default(),
                        _recording: None,
                    });
                    finish(&mut c, &outgoing, generation, "测");
                    c.poll_delivery();
                    assert_eq!(c.transcript, "测");
                    let pasted = usize::from(!delayed && !blocked);
                    assert_eq!(counts.get(), (pasted, pasted));
                    let (text, received, _) = fixture.readback();
                    assert_eq!(received, usize::from(delayed && !blocked));
                    assert_eq!(text, if received == 1 { "测" } else { "" });
                    assert_eq!(
                        c.delivery.receipt().submitted_operations,
                        usize::from(!blocked)
                    );
                    assert_eq!(c.delivery.receipt().confirmed_operations, received);
                    assert!(!c.delivery.has_pending());
                }
            }
            for (round, index) in [0, 1, 0, 1, 0, 1, 0, 1].into_iter().enumerate() {
                c.automatic = round != 5;
                let field = &fields[index];
                let pin = Rc::new(crate::delivery::ShortcutFocus::default());
                let (generation, _) = c
                    .prepare_gui_start(
                        GuiStartOrigin::Shortcut(Some(&app)),
                        None,
                        |delivery, expected, original| {
                            original.shortcut = Some(pin.clone());
                            assert_eq!(expected, Some(&app));
                            assert_ne!(round, 5);
                            field.borrow_mut().failure = match round {
                                2 => Some(InputFailure::Disabled),
                                6 => Some(InputFailure::FocusElementChanged), // key-down A, capture B
                                _ => None,
                            };
                            delivery.begin_fixture(Box::new(Receiver(field.clone())))
                        },
                        |_| None,
                    )
                    .unwrap();
                let hint = match round {
                    2 | 6 => Some(TargetHint::Unavailable),
                    5 => Some(TargetHint::PanelOnly),
                    _ => Some(TargetHint::Field),
                };
                assert_eq!(c.overlay_snapshot().hint, hint);
                assert_eq!(c.overlay_snapshot().stage, Some(Stage::Preparing));
                assert_eq!(c.overlay_snapshot().generation, generation);
                assert_eq!(
                    c.overlay_snapshot().focus.is_some(),
                    !matches!(round, 2 | 5 | 6)
                );
                c.capture_started(generation, false, None, None);
                if round == 3 {
                    field.borrow_mut().failure = Some(InputFailure::FocusElementChanged);
                }
                if matches!(round, 4 | 5) {
                    c.cancel();
                } else {
                    assert!(c.state.transcribe());
                    assert_eq!(c.overlay_snapshot().hint, None);
                    if !matches!(round, 2 | 6) {
                        assert!(c.overlay_snapshot().focus.is_some());
                        assert!(c.shortcut_focus.ptr_eq(&Rc::downgrade(&pin)));
                    }
                    c.active = Some(ActiveJob {
                        text_receipt: None,
                        generation,
                        cancel: CancellationToken::new(),
                        custody: Custody::default(),
                        _recording: None,
                    });
                    finish(&mut c, &outgoing, generation, "合成");
                    assert_eq!(c.transcript, "合成");
                }
                assert!(c.overlay_snapshot().hint.is_none());
                field.borrow_mut().failure = None;
                assert_eq!(fields[0].borrow().writes, 1);
                assert_eq!(
                    fields[1].borrow().writes,
                    usize::from(round >= 1) + usize::from(round == 7)
                );
            }
            println!(
                "gui-delivery: shortcut hint generations, two fields, lost focus, cancel and panel-only passed"
            );
        }
        let mut c = Controller::new();
        let (outgoing, results) = mpsc::channel();
        let (jobs, _incoming) = mpsc::sync_channel(1);
        c.worker = Some(Worker { jobs, results });
        assert!(c.gui_dictation_receipt().is_none());
        let mut preceding = 0;
        for (case, result, state, stage, target_text, writes) in [
            (
                "in-place",
                "测试",
                DeliveryState::Confirmed,
                None,
                "A测试B",
                1,
            ),
            (
                "focus-change",
                "测试",
                DeliveryState::NotSent,
                Some("focus"),
                "A|B",
                0,
            ),
            (
                "user-edit",
                "测试",
                DeliveryState::NotSent,
                Some("ownership"),
                "A用户B",
                0,
            ),
            (
                "menu-final",
                "测试",
                DeliveryState::Confirmed,
                None,
                "A测试B",
                1,
            ),
            (
                "menu-target-lost",
                "测试",
                DeliveryState::NotSent,
                Some("focus"),
                "A|B",
                0,
            ),
            ("empty", "", DeliveryState::NotSent, None, "A|B", 0),
            ("whitespace", " \n", DeliveryState::NotSent, None, "A|B", 0),
            (
                "unknown-write",
                "测试",
                DeliveryState::Uncertain,
                Some("write"),
                "A测试B",
                1,
            ),
        ] {
            let (generation, receiver) = start(&mut c);
            let pending = c.gui_dictation_receipt().unwrap();
            assert_eq!(
                (pending.session, pending.generation),
                (generation, generation)
            );
            assert_eq!(pending.transcription, TranscriptionState::Pending);
            assert_eq!(pending.delivery.state, DeliveryState::NotSent);
            assert_eq!(pending.method.as_deref(), Some("accessibility"));
            assert_eq!(pending.failure_stage, None);

            c.events_tx
                .send((preceding, AudioEvent::Partial("旧轮".into())))
                .unwrap();
            finish(&mut c, &outgoing, preceding, "迟到结果");
            assert_eq!(c.gui_dictation_receipt().unwrap(), pending, "{case}");
            assert_eq!(c.overlay_snapshot().stage, Some(Stage::Transcribing));
            c.gui_diagnostics.overlay_started = Some(Instant::now() - audio::WAIT);
            assert_eq!(c.overlay_snapshot().wait.unwrap().text(), "正在识别 · 5 秒");
            assert!(c.transcript.is_empty());
            assert_eq!(receiver.borrow().writes, 0);

            if matches!(case, "menu-final" | "menu-target-lost") {
                c.recorded_menu = Some(Default::default());
                c.update_dictation_partial(generation, "菜单预览".into());
                assert_eq!(c.transcript, "菜单预览");
                assert_eq!(receiver.borrow().writes, 0);
            }
            match case {
                "menu-target-lost" => c
                    .delivery
                    .block_menu_delivery(crate::delivery::model::Failure::FocusApplicationChanged),
                "focus-change" => {
                    receiver.borrow_mut().failure = Some(InputFailure::FocusElementChanged)
                }
                "user-edit" => receiver.borrow_mut().snapshot.text = "A用户B".into(),
                "unknown-write" => receiver.borrow_mut().write_error = true,
                _ => {}
            }
            finish(&mut c, &outgoing, generation, result);
            assert_eq!(c.state.phase, Phase::Ready, "{case}");
            use crate::status_overlay::Outcome;
            let expected = match case {
                "focus-change" | "menu-target-lost" => None,
                "in-place" | "menu-final" => Some(Stage::Result(Outcome::Written)),
                "unknown-write" => Some(Stage::Result(Outcome::Unconfirmed)),
                "user-edit" => Some(Stage::Result(Outcome::Copy)),
                _ => Some(Stage::Result(Outcome::Empty)),
            };
            assert_eq!(c.overlay_snapshot().stage, expected, "{case}");
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.delivery.state, state, "{case}");
            assert_eq!(receipt.failure_stage.as_deref(), stage, "{case}");
            let empty = result.trim().is_empty();
            assert_eq!(
                receipt.transcription,
                if empty {
                    TranscriptionState::Empty
                } else {
                    TranscriptionState::Completed
                }
            );
            assert_eq!(
                receipt.block_reason,
                empty.then_some(BlockReason::EmptyTranscript)
            );
            assert_eq!(
                receipt.delivery.submitted_operations,
                usize::from(state == DeliveryState::Confirmed)
            );
            assert_eq!(
                receipt.delivery.confirmed_operations,
                usize::from(state == DeliveryState::Confirmed)
            );
            c.events_tx
                .send((generation, AudioEvent::Partial("迟到预览".into())))
                .unwrap();
            finish(&mut c, &outgoing, generation, "重复结果");
            assert_eq!(c.gui_dictation_receipt().unwrap(), receipt, "{case}");
            assert_eq!(c.overlay_snapshot().stage, expected, "{case}");
            c.gui_diagnostics.overlay_settled =
                Some(Instant::now() - crate::status_overlay::RESULT_TIME);
            c.poll();
            assert_eq!(c.overlay_snapshot().stage, None, "{case}");
            assert_eq!(&c.transcript, result);
            let receiver = receiver.borrow();
            assert_eq!(receiver.snapshot.text, target_text, "{case}");
            assert_eq!(receiver.writes, writes, "{case}");
            if writes > 0 {
                assert_eq!(
                    receiver.snapshot.selection,
                    TextRange {
                        location: 3,
                        length: 0
                    }
                );
            }
            let json = serde_json::to_value(&receipt).unwrap();
            assert_eq!(
                serde_json::from_value::<GuiDictationReceipt>(json.clone()).unwrap(),
                receipt
            );
            for private in ["A|B", "A测试B", "测试", "A用户B", "重复结果", "迟到预览"]
            {
                assert!(!json.to_string().contains(private));
            }
            preceding = generation;
            println!(
                "gui-delivery: {case} text={target_text:?} selection={:?} writes={writes} receipt={json}",
                receiver.snapshot.selection
            );
        }

        // Starting a panel-only GUI session or a CLI operation cannot borrow a
        // previous automatic route, failure, or ambiguous-write outcome.
        let automatic = c.gui_dictation_receipt().unwrap();
        let (cli, _) = c
            .prepare_start(SessionSource::ChatGpt, "zh".into(), false)
            .unwrap();
        assert!(cli > automatic.generation);
        assert_eq!(c.overlay_snapshot().stage, None);
        assert_eq!(c.gui_dictation_receipt().unwrap(), automatic);
        c.cancel();
        assert_eq!(c.gui_dictation_receipt().unwrap(), automatic);
        let original_source = c.gui_result_context().source.clone().unwrap();
        c.gui_result_context.target = Some("原目标夹具".into());
        c.language = "en".into();
        c.reject_start("目标应用发生变化。");
        let retained = c
            .retained_gui_result()
            .expect("previous final remains visible");
        assert_eq!(retained.receipt, automatic);
        assert_eq!(retained.diagnostics.generation, automatic.generation);
        assert_eq!(
            retained.context.source.as_deref(),
            Some(original_source.as_str())
        );
        assert_eq!(retained.context.target.as_deref(), Some("原目标夹具"));
        assert_eq!(c.gui_result_context().target, None);
        assert_eq!(c.transcript, "测试");
        let (panel, _) = c
            .prepare_start_with(StartProfile::gui(None), false, |_| {
                panic!("panel-only GUI must not capture a target");
            })
            .unwrap();
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.generation, panel);
        assert_eq!(receipt.method, None);
        assert_eq!(receipt.failure_stage, None);
        assert_eq!(receipt.delivery, Default::default());
        assert_eq!(receipt.block_reason, Some(BlockReason::PanelOnly));
        assert_eq!(c.overlay_snapshot().stage, Some(Stage::Preparing));
        c.cancel();
        assert_eq!(c.overlay_snapshot().stage, None);
        let cancelled = c.gui_dictation_receipt().unwrap();
        assert_eq!(cancelled.generation, panel);
        assert_eq!(c.retained_gui_result().unwrap().receipt, automatic);
        assert_eq!(cancelled.transcription, TranscriptionState::Cancelled);
        assert_eq!(cancelled.block_reason, Some(BlockReason::Cancelled));
        finish(&mut c, &outgoing, panel, "晚于取消");
        assert_eq!(c.gui_dictation_receipt().unwrap(), cancelled);

        c.workflows.dictionary_enabled = true;
        c.workflows.rules = crate::dictation_dictionary::parse_rules("北经 → 北京").unwrap();
        c.workflows.output_rules.trim_edges = true;
        c.workflows.output_rules.normalize_newlines = true;
        let (generation, corrected_receiver) = start(&mut c);
        assert!(c.retained_gui_result().is_none());
        c.update_dictation_partial(c.state.generation(), "北经".into());
        assert_eq!(c.transcript, "北经");
        assert_eq!(corrected_receiver.borrow().writes, 0);
        let original = "\r\n  北经🙂\r\n\r\n第二行 \r\n";
        finish(&mut c, &outgoing, generation, original);
        finish(&mut c, &outgoing, generation, "重复结果");
        assert_eq!(c.transcript, "北京🙂\n\n第二行");
        assert_eq!(c.raw_transcript.as_deref(), Some(original));
        let corrected = corrected_receiver.borrow();
        assert_eq!(corrected.snapshot.text, "A北京🙂  第二行B");
        assert_eq!(corrected.snapshot.selection.location, 10);
        assert_eq!(corrected.writes, 1);
        assert_eq!(
            c.gui_dictation_receipt().unwrap().delivery.state,
            DeliveryState::Confirmed
        );
        println!(
            "gui-delivery: dictionary and output preview writes=0, processed final writes=1, original retained; panel keeps LF, target receives spaces"
        );

        c.workflows.dictionary_enabled = false;
        let (generation, empty_receiver) = start(&mut c);
        c.update_dictation_partial(generation, "仅面板预览".into());
        assert_eq!(c.transcript, "仅面板预览");
        assert_eq!(empty_receiver.borrow().writes, 0);
        finish(&mut c, &outgoing, generation, " \t\n");
        assert!(c.transcript.is_empty());
        assert!(c.visible_transcript.is_none());
        assert_eq!(
            c.gui_dictation_receipt().unwrap().transcription,
            TranscriptionState::Empty
        );
        assert_eq!(empty_receiver.borrow().snapshot.text, "A|B");
        assert_eq!(empty_receiver.borrow().writes, 0);

        c.workflows.output_rules = Default::default();
        c.workflows.output_rules.stop_phrase = Some(crate::dictation_output::StopPhrase::Chinese);
        let (generation, stop_receiver) = start(&mut c);
        c.update_dictation_partial(generation, "正文。听写结束".into());
        assert_eq!(c.transcript, "正文。听写结束");
        assert_eq!(stop_receiver.borrow().writes, 0);
        finish(&mut c, &outgoing, generation, "正文。听写结束。听写结束。");
        finish(&mut c, &outgoing, generation, "重复结果");
        assert_eq!(c.transcript, "正文。听写结束。");
        assert_eq!(stop_receiver.borrow().writes, 1);
        assert_eq!(stop_receiver.borrow().snapshot.text, "A正文。听写结束。B");
        let (generation, empty_receiver) = start(&mut c);
        finish(&mut c, &outgoing, generation, "听写结束。");
        assert!(c.transcript.is_empty());
        assert!(c.visible_transcript.is_none());
        assert_eq!(empty_receiver.borrow().writes, 0);
        c.workflows.output_rules = Default::default();

        // Real synthetic PCM/AAC and production Stop/Job dispatch, with an
        // isolated receiver and an ASR stand-in that returns a successful empty
        // result. Leave the receiver open to detect any second request.
        let mut fixture = Fixture::new(Input::Valid);
        let c = &mut fixture.controller;
        let generation = c.state.generation();
        c.begin_gui_receipt(generation, true);
        c.gui_diagnostics.capture_pending = Some(generation);
        c.allow_delivery = true;
        c.gui_owns_delivery = true;
        let receiver = receiver();
        c.delivery
            .begin_fixture(Box::new(Receiver(receiver.clone())))
            .unwrap();
        assert!(c.gui_dictation_diagnostics().unwrap().capture.is_none());
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        let recording = c.overlay_snapshot();
        assert_eq!(
            recording.stage,
            Some(Stage::Capture(CaptureStage::Recording))
        );
        // Synthetic PCM went through the actual capture sink, but scheduling can
        // delay this observation past the meter's freshness window.
        assert!(c.capture_level().is_none_or(|level| level == 3));
        c.stop();
        assert_eq!(c.overlay_snapshot().stage, Some(Stage::Transcribing));
        let job = incoming
            .try_recv()
            .expect("one ASR request for audible input");
        assert_eq!(job.generation, generation);
        assert!(job.recording.as_ref().unwrap().path().exists());
        let elapsed = StageTimer::start(Instant::now).finish(Instant::now);
        drop(job);
        outgoing
            .send(Completion {
                processed: None,
                generation,
                elapsed,
                result: Ok(String::new()),
            })
            .unwrap();
        c.poll();
        let receipt = c.gui_dictation_receipt().unwrap();
        let diagnostics = c.gui_dictation_diagnostics().unwrap();
        let capture = diagnostics.capture.unwrap();
        assert_eq!(capture.generation, generation);
        assert_eq!(capture.signal, CaptureSignal::Signal);
        assert_eq!(capture.callbacks, Some(3));
        assert_eq!(capture.observed_frames, Some(14_400));
        assert!(diagnostics.timings.capture_first_frame_ms.is_some());
        assert!(diagnostics.timings.transcription_ms.is_some());
        assert_eq!(diagnostics.timings.preparation_ms, None);
        assert_eq!(diagnostics.timings.delivery_ms, None);
        assert_eq!(receipt.transcription, TranscriptionState::Empty);
        assert_eq!(receipt.delivery.state, DeliveryState::NotSent);
        assert!(!c.can_retry_recording());
        c.retry();
        finish(c, &outgoing, generation, "重复结果");
        assert!(matches!(incoming.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(c.gui_dictation_diagnostics().unwrap(), diagnostics);
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
        assert_eq!(receiver.borrow().snapshot.text, "A|B");
        assert_eq!(receiver.borrow().writes, 0);
        println!(
            "gui-delivery: audible empty ASR requests=1 writes=0 diagnostics={}",
            serde_json::to_string(&diagnostics).unwrap()
        );

        #[cfg(debug_assertions)]
        {
            let mut fixture = Fixture::new(Input::Valid);
            let c = &mut fixture.controller;
            let storage = Storage::at(fixture._temp.path().join(NAMESPACE));
            let asr =
                c.install_audio_fixture(crate::audio::devices::fixture::Backend::new(storage));
            let generation = c.state.generation();
            c.begin_gui_receipt(generation, true);
            c.allow_delivery = true;
            c.gui_owns_delivery = true;
            let target = Rc::new(RefCell::new(ReceiverState {
                snapshot: Snapshot {
                    text: "A|B".into(),
                    selection: TextRange {
                        location: 1,
                        length: 1,
                    },
                },
                failure: None,
                write_error: false,
                writes: 0,
            }));
            c.delivery
                .begin_fixture(Box::new(Receiver(target.clone())))
                .unwrap();
            c.update_dictation_partial(generation, "实时".into());
            assert_eq!(target.borrow().writes, 1);
            assert_eq!(target.borrow().snapshot.text, "A实时B");
            let fragment = c.stop_fixture_capture().unwrap();
            c.settle_capture_failure("合成断开".into(), Some(fragment));
            assert!(c.gui_fragment_retained());
            asr.assert_no_job();
            let token = c.fragment_offer().unwrap().1.to_owned();
            assert!(c.transcribe_fragment(&token));
            assert_eq!(target.borrow().writes, 1);
            assert_eq!(target.borrow().snapshot.text, "A实时B");
            assert!(!c.transcribe_fragment(&token));
            let attempt = c.state.generation();
            assert!(asr.complete_checked(attempt, true, ""));
            c.poll();
            assert!(
                matches!(c.visible_transcript, Some(VisibleTranscript::Incomplete(generation)) if generation == attempt)
            );
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(
                receipt.block_reason,
                Some(BlockReason::InterruptedPanelOnly)
            );
            assert_eq!(receipt.delivery.submitted_operations, 1);
            assert!(receipt.delivery.stopped);
            c.reject_start("合成启动被拒绝。");
            assert_eq!(c.state.phase, Phase::Failed);
            assert_ne!(c.gui_dictation_receipt().unwrap().generation, attempt);
            assert_eq!(c.retained_gui_result().unwrap().receipt, receipt);
            let copied = c.copy_latest_with(|text| text == "Synthetic capture result");
            assert_eq!(copied.data["generation"], attempt);
            assert_eq!(copied.data["incomplete"], true);
            assert_eq!(copied.data["possible_duplicate"], true);
            assert_eq!(target.borrow().writes, 1);
            assert_eq!(target.borrow().snapshot.text, "A实时B");
            assert!(!fixture.audio.exists() && !fixture.lease_active());
            println!("gui-delivery: copy after rejected start retains the preview receipt");
            println!(
                "gui-delivery: interrupted final retains one preview write with no restoration or replay"
            );
        }
    }

    fn acceptance_start_stop_without_os_permissions(case: &str) {
        use crate::delivery::AcceptanceFixture;
        use crate::local_models::{Model, ModelKind, WHISPER, local_entry};
        use std::cell::Cell;
        use voiceport_control::DeliveryState;

        let prefs: &'static crate::acceptance::Preferences =
            Box::leak(Box::new(crate::acceptance::tests::preferences()));
        let target = ApplicationTarget {
            pid: prefs.orca_pid,
            bundle: crate::acceptance::ORCA.into(),
        };
        let model = Model {
            managed: false,
            kind: ModelKind::Whisper,
            directory: "/synthetic/model".into(),
            runtime: "/synthetic/runtime".into(),
            encoder: "/synthetic/encoder".into(),
            decoder: "/synthetic/decoder".into(),
            tokens: "/synthetic/tokens".into(),
            joiner: None,
        };
        let prepare = |c: &mut Controller| {
            c.acceptance = Some(prefs);
            c.automatic = true;
            c.language = "en".into();
            c.source_id = WHISPER.into();
            c.catalog = Catalog {
                entries: vec![local_entry(WHISPER, model.clone())],
            };
        };
        let mut denied = Controller::new();
        prepare(&mut denied);
        for grants in [(false, true), (true, false), (false, false)] {
            denied.start_gui_with(
                GuiStartOrigin::Shortcut(Some(&target)),
                |_| grants,
                |_, _, _| panic!("attempted AX capture without grants"),
                |_, _, _| panic!("attempted TCC prompt"),
            );
            assert_eq!(denied.state.phase, Phase::Failed);
            assert!(denied.events.try_recv().is_err());
        }
        let foreign = ApplicationTarget {
            pid: target.pid + 1,
            ..target.clone()
        };
        denied.start_gui_with(
            GuiStartOrigin::Shortcut(Some(&foreign)),
            |_| panic!("looked up grants for another application"),
            |_, _, _| panic!("attempted to capture another application"),
            |_, _, _| panic!("attempted TCC prompt"),
        );
        assert!(denied.events.try_recv().is_err());
        denied.catalog = Catalog::pending(CHATGPT);
        denied.source_id = CHATGPT.into();
        denied.start_gui_with(
            GuiStartOrigin::Shortcut(Some(&target)),
            |_| (true, true),
            |_, _, _| panic!("attempted target capture for a cloud source"),
            |_, _, _| panic!("attempted TCC prompt"),
        );
        assert!(denied.events.try_recv().is_err());
        assert_eq!(
            denied.gui_dictation_receipt().unwrap().block_reason,
            Some(BlockReason::SourceUnavailable)
        );

        let mut revoked = Controller::new();
        prepare(&mut revoked);
        let first = Cell::new(true);
        revoked.start_gui_with(
            GuiStartOrigin::Shortcut(Some(&target)),
            |_| (first.replace(false), true),
            |_, expected, _| {
                assert_eq!(expected, Some(&target));
                Ok(())
            },
            |_, _, _| panic!("attempted TCC prompt"),
        );
        revoked.poll_inner(
            |_| true,
            |_, _, _, _| panic!("attempted capture after revocation"),
        );
        assert_eq!(revoked.state.phase, Phase::Failed);
        assert_eq!(
            revoked.gui_dictation_receipt().unwrap().block_reason,
            Some(BlockReason::MicrophoneDenied)
        );

        let composer = AcceptanceFixture::new(prefs);
        let (initial, posts, clipboard) = composer.readback();
        assert!(initial.is_empty());
        assert_eq!(posts, 0);
        let mut fixture = Fixture::with_start(Input::Valid, |c| {
            prepare(c);
            c.set_stop_shortcut(Some(AcceptanceFixture::STOP));
            c.start_gui_with(
                GuiStartOrigin::Shortcut(Some(&target)),
                |_| (true, true),
                |delivery, expected, original| {
                    assert_eq!(expected, Some(&target));
                    delivery.begin_in_application_reporting(expected, Some(original), Some(prefs))
                },
                |_, _, _| panic!("attempted TCC prompt"),
            );
            let (generation, event) = c.events.try_recv().unwrap();
            assert_eq!(generation, c.state.generation());
            assert_eq!(
                event,
                AudioEvent::Permissions {
                    microphone: true,
                    speech: false
                }
            );
            assert_eq!(c.recorded_source, SessionSource::Local(model.clone()));
            assert!(c.allow_delivery);
            assert_eq!(c.delivery.method(), Some("keyboard_final"));
            assert!(c.delivery.failure_stage().is_none());
            generation
        });
        let c = &mut fixture.controller;
        let generation = c.state.generation();
        let worker = controlled_worker(c, 1);
        if case == "stop-and-feedback" {
            composer.observe_stop();
            composer.after_first_post(AcceptanceFixture::observe_delivery_feedback);
        }
        c.stop();
        assert_eq!(
            worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
            generation
        );
        worker
            .reply
            .send(Ok("Synthetic acceptance result".into()))
            .unwrap();
        worker
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        match case {
            "key-before-write" => AcceptanceFixture::observe_unmatched_key(),
            "click-before-write" => composer.observe_local_click(),
            "focus-before-write" => composer.change_focus(),
            "key-during-readback" => {
                composer.after_first_post(AcceptanceFixture::observe_unmatched_key)
            }
            "selection-during-readback" => {
                composer.after_first_post(AcceptanceFixture::select_first_character)
            }
            _ => {}
        }
        for _ in 0..64 {
            c.poll();
            if c.state.phase == Phase::Ready {
                break;
            }
        }
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(c.transcript, "Synthetic acceptance result");
        assert_eq!(receipt.transcription, TranscriptionState::Completed);
        let chunks = crate::delivery::model::unicode_chunks("Synthetic acceptance result");
        let first_chunk = chunks[0];
        let (stage, state, expected_text, posts) = match case {
            "stop-and-feedback" => (
                None,
                DeliveryState::Confirmed,
                "Synthetic acceptance result",
                chunks.len(),
            ),
            "key-before-write" | "click-before-write" => {
                (Some("userInput"), DeliveryState::NotSent, "", 0)
            }
            "focus-before-write" => (Some("focus"), DeliveryState::NotSent, "", 0),
            "key-during-readback" => (Some("userInput"), DeliveryState::Uncertain, first_chunk, 1),
            "selection-during-readback" => {
                (Some("ownership"), DeliveryState::Uncertain, first_chunk, 1)
            }
            _ => unreachable!(),
        };
        let confirmations = if stage.is_none() { posts } else { 0 };
        assert_eq!(receipt.method.as_deref(), Some("keyboard_final"), "{case}");
        assert_eq!(receipt.failure_stage.as_deref(), stage, "{case}");
        assert_eq!(receipt.delivery.state, state, "{case}");
        assert_eq!(receipt.delivery.stopped, stage.is_some(), "{case}");
        assert_eq!(
            (
                receipt.delivery.submitted_operations,
                receipt.delivery.confirmed_operations
            ),
            (posts, confirmations),
            "{case}"
        );
        assert_eq!(
            composer.input_block_reported(),
            stage == Some("userInput"),
            "{case}"
        );
        c.delivery.deliver("duplicate final", true);
        c.delivery.preview("late preview");
        c.poll();
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt, "{case}");
        assert_eq!(
            composer.readback(),
            (expected_text.into(), posts, clipboard),
            "{case}"
        );
        println!(
            "acceptance: {case} state={state:?} stage={stage:?} posts={posts} confirmations={confirmations}"
        );
        worker.thread.join().unwrap();
        assert!(fixture.released("acceptance-start-stop", case));
    }

    fn final_delivery_timing(fast: bool) {
        use crate::delivery::{compatibility_matrix::Surface, model::TextRange};
        use voiceport_control::DeliveryState;

        let interval = if fast {
            crate::delivery::KEYBOARD_POLL_INTERVAL
        } else {
            Duration::from_millis(100)
        };
        let short = "今天天气很好。";
        let long = "请把这段听写原样写回光标：先确认中文标点，再核对 VoicePort 0.3.24，保留笑脸 🙂、组合字符 e\u{301} 和手势 👍🏽。最后检查前后文字以及光标。";
        for surface in [
            Surface::NativeField,
            Surface::WebRichText,
            Surface::OrcaComposer,
        ] {
            for (sample, text) in [("short", short), ("long", long)] {
                let mut field = None;
                let mut fixture = Fixture::with_start(Input::Valid, |c| {
                    c.language = "zh".into();
                    c.prepare_start_with(StartProfile::gui(None), true, |delivery| {
                        field = Some(surface.bind(delivery, "A|B", 1));
                        Ok(())
                    })
                    .unwrap()
                    .0
                });
                let field = field.unwrap();
                let c = &mut fixture.controller;
                if fast {
                    c.use_keyboard_delivery_timer();
                }
                let generation = c.state.generation();
                let worker = controlled_worker(c, 1);
                let stopped = Instant::now();
                c.stop();
                assert_eq!(
                    worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
                    generation
                );
                // Keep the source latency fixed at the same point in the app's
                // 100 ms turn on both sides. No recognizer or audio device runs.
                std::thread::sleep(
                    (stopped + Duration::from_millis(20)).saturating_duration_since(Instant::now()),
                );
                worker.reply.send(Ok(text.into())).unwrap();
                worker
                    .published
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                let result = Instant::now();
                assert!(field.borrow().writes.is_empty());
                std::thread::sleep(
                    (stopped + Duration::from_millis(100)).saturating_duration_since(result),
                );
                c.poll();
                if fast && !matches!(surface, Surface::NativeField) {
                    assert!(c.keyboard_delivery_pending());
                    assert!(field.borrow().writes.is_empty());
                }
                // Probe duplicate final and late preview while a keyboard queue
                // is in flight, then repeat after the receipt settles.
                c.delivery.deliver("重复最终", true);
                c.delivery.preview("迟到预览");
                while c.delivery.has_pending() {
                    assert!(
                        result.elapsed() < Duration::from_secs(20),
                        "{surface:?} {sample}"
                    );
                    std::thread::sleep(interval);
                    if fast {
                        assert!(c.keyboard_delivery_pending());
                        let expected_writes = field.borrow().writes.len();
                        // Simulate a regular tick also being due before the
                        // keyboard timer. It must not advance the queue.
                        c.poll();
                        assert_eq!(field.borrow().writes.len(), expected_writes);
                        let next = c.poll_keyboard_delivery();
                        if matches!(surface, Surface::WebRichText | Surface::OrcaComposer)
                            && sample == "short"
                        {
                            if expected_writes == 0 {
                                assert!(matches!(next, KeyboardDeliveryPoll::ConfirmSingleChunk));
                            } else {
                                assert!(matches!(next, KeyboardDeliveryPoll::Settled));
                            }
                        } else {
                            assert!(!matches!(next, KeyboardDeliveryPoll::ConfirmSingleChunk));
                        }
                    } else {
                        c.poll();
                    }
                }
                let confirmed = Instant::now();
                let receipt = c.gui_dictation_receipt().unwrap().delivery;
                c.delivery.deliver("完成后重复", true);
                c.delivery.preview("完成后迟到预览");
                c.poll();
                assert_eq!(c.gui_dictation_receipt().unwrap().delivery, receipt);
                assert_eq!(receipt.state, DeliveryState::Confirmed);
                let field = field.borrow();
                let writes = &field.writes;
                assert_eq!(field.snapshot.text, format!("A{text}B"));
                assert_eq!(
                    field.snapshot.selection,
                    TextRange {
                        location: 1 + text.encode_utf16().count(),
                        length: 0
                    }
                );
                assert_eq!(writes.concat(), text);
                assert_eq!(receipt.submitted_operations, writes.len());
                assert_eq!(receipt.confirmed_operations, writes.len());
                assert!(field.clipboard.is_none());
                let ms = |duration: Duration| duration.as_secs_f64() * 1_000.0;
                println!(
                    "{}",
                    serde_json::json!({
                        "surface": format!("{surface:?}"), "sample": sample,
                        "poll_ms": ms(interval), "stop_to_result_ms": ms(result.duration_since(stopped)),
                        "result_to_first_ms": ms(field.first_write.unwrap().duration_since(result)),
                        "result_to_confirmed_ms": ms(confirmed.duration_since(result)),
                        "operations": writes.len(), "chunks_utf16": writes.iter().map(|s| s.encode_utf16().count()).collect::<Vec<_>>(),
                        "duplicate_writes": 0,
                    })
                );
                worker.thread.join().unwrap();
                assert!(fixture.released("final-delivery-timing", sample));
            }
        }
    }

    fn menu_terminal_stop() {
        use crate::{
            delivery::{
                MenuControls, MenuInput,
                model::{Failure, ReplacementFailure, TerminalTarget},
            },
            input_target::{self, ApplicationTarget},
        };
        use std::{cell::RefCell, rc::Rc};
        use voiceport_control::trace::{DeliveryCheck, DeliveryGuard};

        #[derive(Default)]
        struct Focus {
            original: bool,
            own_frontmost: bool,
            key_window: Option<isize>,
            external_input: bool,
            writes: Vec<String>,
        }
        struct Receiver(MenuInput, Rc<RefCell<Focus>>);
        impl TerminalTarget for Receiver {
            fn current(&mut self) -> Result<(), Failure> {
                let focus = self.1.borrow();
                if focus.external_input {
                    Err(Failure::UserInput)
                } else if focus.original {
                    Ok(())
                } else {
                    Err(Failure::FocusApplicationChanged)
                }
            }
            fn idle(&mut self) -> Result<(), Failure> {
                let focus = self.1.borrow();
                if self
                    .0
                    .holds_idle_focus(focus.own_frontmost, focus.key_window)
                {
                    return if focus.external_input {
                        Err(Failure::UserInput)
                    } else {
                        Ok(())
                    };
                }
                drop(focus);
                self.current()
            }
            fn post(&mut self, text: &str) -> Result<(), ReplacementFailure> {
                self.current().map_err(ReplacementFailure::BeforeWrite)?;
                self.1.borrow_mut().writes.push(text.into());
                Ok(())
            }
            fn end(&mut self) {}
        }

        for (case, failure) in [
            ("popover-and-handoff", None),
            ("other-application", Some("focus")),
            ("other-voiceport-window", Some("focus")),
            ("other-voiceport-window-during-handoff", Some("focus")),
            ("external-input", Some("userInput")),
            ("restore-failed", Some("focus")),
            ("application-changed-at-stop", Some("focus")),
            ("missing-application-at-stop", Some("focus")),
            ("limit-expired", Some("focus")),
            ("toggle-expired", Some("focus")),
            ("toggle-restored", None),
        ] {
            let controls = Rc::new(MenuControls::default());
            let focus = Rc::new(RefCell::new(Focus {
                original: true,
                ..Focus::default()
            }));
            let mut fixture = Fixture::with_start(Input::Valid, |c| {
                let (generation, _) = c
                    .prepare_start_with(StartProfile::gui(None), true, |delivery| {
                        delivery.begin_fixture_terminal(Box::new(Receiver(
                            controls.clone(),
                            focus.clone(),
                        )))
                    })
                    .unwrap();
                c.recorded_menu = Some(controls.clone());
                generation
            });
            let c = &mut fixture.controller;
            let worker = controlled_worker(c, 1);
            controls.panel_window.set(10);
            {
                let mut focus = focus.borrow_mut();
                focus.original = false;
                focus.own_frontmost = case != "other-application";
                focus.key_window = Some(if case == "other-voiceport-window" {
                    11
                } else {
                    10
                });
                focus.external_input = case == "external-input";
            }
            c.poll();
            assert!(focus.borrow().writes.is_empty(), "{case}");
            let competing_stop =
                matches!(case, "limit-expired" | "toggle-expired" | "toggle-restored");
            if competing_stop
                || matches!(
                    case,
                    "popover-and-handoff" | "other-voiceport-window-during-handoff"
                )
            {
                controls.restoring_for_stop.set(true);
                controls.panel_window.set(0);
                focus.borrow_mut().key_window =
                    (case == "other-voiceport-window-during-handoff").then_some(11);
                c.poll();
                assert_eq!(
                    c.delivery.failure_stage(),
                    focus.borrow().key_window.map(|_| "focus")
                );
            }
            let generation = c.state.generation();
            let publish_result = || {
                assert_eq!(
                    worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
                    generation
                );
                worker.reply.send(Ok("终端结果".into())).unwrap();
                worker
                    .published
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            };
            if competing_stop {
                if case == "limit-expired" {
                    c.events_tx
                        .send((generation, AudioEvent::LimitReached))
                        .unwrap();
                    c.poll();
                } else {
                    c.stop();
                }
                assert_eq!(c.state.phase, Phase::Transcribing);
                assert!(controls.restoring_for_stop.get());
            }
            let early_completion = case == "toggle-restored";
            if early_completion {
                focus.borrow_mut().original = true;
                publish_result();
                c.poll();
                assert_eq!(c.state.phase, Phase::Transcribing);
                assert!(focus.borrow().writes.is_empty());
            }
            controls.panel_window.set(0);
            let original = ApplicationTarget {
                pid: 12,
                bundle: "fixture.original".into(),
            };
            let different = ApplicationTarget {
                pid: 24,
                bundle: "fixture.different".into(),
            };
            let (current, elapsed, expected_guard) = match case {
                "restore-failed" | "limit-expired" | "toggle-expired" => (
                    Some(&original),
                    input_target::START_DEADLINE,
                    Some(DeliveryGuard::MenuRestoreExpired),
                ),
                "application-changed-at-stop" => (
                    Some(&different),
                    Duration::ZERO,
                    Some(DeliveryGuard::FocusApplicationChanged),
                ),
                "missing-application-at-stop" => {
                    (None, Duration::ZERO, Some(DeliveryGuard::FocusUnknown))
                }
                _ => (Some(&original), Duration::ZERO, None),
            };
            let route = input_target::route(1, Some(&original), current, elapsed);
            c.stop_from_menu(route.menu_stop_failure());
            assert!(!controls.restoring_for_stop.get());
            focus.borrow_mut().original = true;
            if !early_completion {
                publish_result();
            }
            c.poll();
            c.poll();
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.method.as_deref(), Some("terminal"));
            assert_eq!(receipt.failure_stage.as_deref(), failure, "{case}");
            let observation = c.delivery.trace_observation();
            assert_eq!(observation.receipt, receipt.delivery, "{case}");
            let progress = observation.progress.unwrap();
            assert_eq!(progress.confirmed_utf16, None, "{case}");
            assert_eq!(
                progress.submitted_utf16,
                if failure.is_none() { 4 } else { 0 },
                "{case}"
            );
            assert_eq!(
                progress.expected_utf16,
                failure.is_none().then_some(4),
                "{case}"
            );
            if let Some(guard) = expected_guard {
                assert_eq!(observation.guard, Some(guard), "{case}");
                assert_eq!(observation.check, Some(DeliveryCheck::MenuFocusRestore));
                assert!(receipt.delivery.stopped, "{case}");
            }
            assert_eq!(
                receipt.delivery.submitted_operations,
                usize::from(failure.is_none()),
                "{case}"
            );
            assert_eq!(receipt.delivery.confirmed_operations, 0, "{case}");
            assert_eq!(c.transcript, "终端结果");
            let writes = &focus.borrow().writes;
            assert_eq!(
                writes.concat(),
                if failure.is_none() {
                    "终端结果"
                } else {
                    ""
                }
            );
            println!(
                "gui-delivery: menu-terminal {case} writes={} failure={failure:?}",
                writes.len()
            );
            worker.thread.join().unwrap();
        }
    }

    pub(crate) fn run(
        case: &str,
        main_thread: MainThreadMarker,
        refresh_dismissal: impl Fn(&Controller, crate::status_overlay::Snapshot),
        check_display: impl Fn(voiceport_control::trace::DeliveryObservation, &str),
    ) {
        assert!(MainThreadMarker::new().is_some());
        match case {
            "zero" | "stop-first" | "poll-first" => local_failure(case),
            "retry" => retry_preserves_recording(),
            "cancel" => cancellation_waits_for_recording_release(),
            "local-stop-failure" => local_stop_failure_waits_for_worker(),
            "cli-session" => cli_start_stop_uses_pinned_policy_without_devices(),
            "orca-xterm-shortcut" => crate::delivery::AcceptanceFixture::compare_xterm_shortcut(),
            "orca-input-routes" => crate::delivery::AcceptanceFixture::verify_orca_routes(),
            "orca-guarded-draft" => {
                crate::delivery::AcceptanceFixture::verify_guarded_draft(check_display)
            }
            "orca-guarded-draft-pty" => crate::delivery::AcceptanceFixture::guarded_draft_pty(),
            "orca-long-dictation" => long_dictation(),
            "shortcut-terminal-hint" => shortcut_terminal_hint(refresh_dismissal),
            "acceptance-start-stop" => {
                for case in [
                    "stop-and-feedback",
                    "key-before-write",
                    "click-before-write",
                    "focus-before-write",
                    "key-during-readback",
                    "selection-during-readback",
                ] {
                    acceptance_start_stop_without_os_permissions(case);
                }
            }
            "final-delivery-baseline" => final_delivery_timing(false),
            "final-delivery-fast" => final_delivery_timing(true),
            "keyboard-timer-input-activity" => keyboard_timer_input_activity(main_thread),
            "acceptance-draft" | "acceptance-other-window" | "acceptance-window-changed" => {
                let prefs = Box::leak(Box::new(crate::acceptance::tests::preferences()));
                crate::delivery::reject_acceptance_fixture(case, prefs);
            }
            "gui-delivery" => {
                stop_during_terminal_read();
                gui_delivery_without_devices();
                menu_terminal_stop();
                #[cfg(debug_assertions)]
                {
                    super::recent_dictations::fixture::verify_refused_shortcut_history();
                    super::recent_dictations::fixture::verify_update_result_protection();
                    super::dictation_workflow_tests::verify_manual_scene_history_and_repaste(true);
                }
                #[cfg(all(debug_assertions, target_arch = "aarch64"))]
                super::dictation_workflow_tests::verify_app_local_delivery_and_retry();
            }
            _ => panic!("unknown stop_failure case: {case}"),
        }
        println!("stop_failure: {case} passed");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Tests use inert device/delivery constructors and synthetic leased storage.
    // None requests permissions, starts capture/inference, or contacts a service.
    // The separate OS-main-thread stop_failure target exercises real isolated
    // recordings and Job Arcs with a controlled transcription worker.
    fn transcribing() -> Controller {
        let mut c = Controller::new();
        let generation = c.state.begin().unwrap();
        c.state.permissions(generation, true);
        c.state.transcribe();
        c.active = Some(ActiveJob {
            text_receipt: None,
            generation,
            cancel: CancellationToken::new(),
            custody: Custody::default(),
            _recording: None,
        });
        c.allow_delivery = true;
        c
    }

    #[test]
    fn cli_permission_policy_never_requests_undecided_grants() {
        for microphone in ["authorized", "notDetermined", "denied", "restricted"] {
            for speech in ["authorized", "notDetermined", "denied", "restricted"] {
                for use_speech in [false, true] {
                    let mut c = Controller::new();
                    let source = if use_speech {
                        SessionSource::ChatGpt
                    } else {
                        local_source()
                    };
                    let accepted =
                        c.start_pinned_with_permissions(source, "zh".into(), false, || {
                            (microphone, speech)
                        });
                    assert_eq!(accepted, Some(c.state.generation()));
                    let (generation, event) = c.events.try_recv().unwrap();
                    assert_eq!(generation, c.state.generation());
                    assert_eq!(
                        event,
                        AudioEvent::Permissions {
                            microphone: microphone == "authorized",
                            speech: use_speech && speech == "authorized",
                        }
                    );
                    assert!(c.events.try_recv().is_err());
                    assert_eq!(c.state.phase, Phase::Permissions);
                    assert!(c.worker.is_none() && c.recording.is_none());
                    assert!(!c.allow_delivery);
                }
            }
        }
    }
    #[cfg(debug_assertions)]
    #[test]
    fn opening_cancel_wins_over_an_unread_worker_failure() {
        use crate::audio::devices::fixture::Backend;
        use crate::storage::Storage;
        use std::{os::unix::fs::PermissionsExt, time::Duration};

        for case in ["cancel", "stop", "shortcut-release"] {
            let root = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/private/tmp")
                .unwrap();
            let root = root.path().canonicalize().unwrap();
            let backend = Backend::new(Storage::at(root.join("voiceport")));
            let mut c = Controller::new();
            c.automatic = false;
            let asr = c.install_audio_fixture(backend.clone());
            let journal = capture_trace::Journal::for_socket_in(
                &root.join("control.sock"),
                &root.join("diagnostics"),
            );
            c.audio_capture_log = Some(journal.clone());
            let resume = backend.block_next_open();
            c.start_pinned(SessionSource::ChatGpt, "en".into(), false)
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(4);
            while backend.counts().0 == 0 {
                assert!(Instant::now() < deadline);
                c.poll_with_start_gate(|_| true);
                std::thread::sleep(Duration::from_millis(2));
            }
            let (finish, entered) = backend.block_next_default_query();
            resume.send(true).unwrap();
            while entered.try_recv().is_err() {
                assert!(Instant::now() < deadline);
                c.poll_with_start_gate(|_| true);
                std::thread::sleep(Duration::from_millis(2));
            }
            let trace = c.current_capture_trace().unwrap().clone();
            assert!(backend.notify_default_changed());
            finish.send(()).unwrap();
            while c.audio_input_busy() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(c.opening_microphone());
            match case {
                "cancel" => c.cancel(),
                "stop" => c.stop(),
                "shortcut-release" => c.poll_with_start_gate(|_| false),
                _ => unreachable!(),
            }
            assert_eq!(c.state.phase, Phase::Idle, "{case}");
            assert!(trace.snapshot().fault.is_none(), "{case}");
            assert_eq!(backend.counts(), (1, 1, 0, 1));
            if journal.path().exists() {
                let report = journal.file().query(trace.operation().id()).unwrap();
                assert!(
                    report.events.iter().all(|record| matches!(
                        record.evidence,
                        voiceport_control::trace::Evidence::Operation(
                            TraceEvent::StopRequested { .. }
                        )
                    )),
                    "{case}"
                );
            }
            asr.assert_no_job();
        }
    }
    #[cfg(debug_assertions)]
    #[test]
    fn opening_cancel_stop_and_shortcut_release_slot_before_late_worker_returns() {
        use crate::audio::capture_trace::Stage as AudioStage;
        use crate::audio::devices::fixture::Backend;
        use crate::storage::Storage;
        use std::time::Duration;

        fn wait(mut ready: impl FnMut() -> bool, case: &str) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !ready() {
                assert!(Instant::now() < deadline, "{case}: synthetic deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        for case in ["cancel", "stop", "shortcut-release"] {
            let root = tempfile::tempdir().unwrap();
            let storage = Storage::at(root.path().canonicalize().unwrap().join("voiceport"));
            let backend = Backend::new(storage);
            let mut c = Controller::new();
            c.automatic = false;
            let _asr = c.install_audio_fixture(backend.clone());
            let baseline = backend.references();

            let old_open = backend.block_next_open();
            assert!(
                c.start_pinned(SessionSource::ChatGpt, "en".into(), false)
                    .is_some()
            );
            wait(
                || {
                    c.poll_with_start_gate(|_| true);
                    backend.counts().0 == 1
                },
                case,
            );
            assert_eq!(c.state.phase, Phase::Permissions, "{case}");
            assert!(c.audio_input_busy() && c.opening_microphone(), "{case}");
            let old_trace = c.current_capture_trace().unwrap().clone();
            let old_generation = old_trace.generation();
            match case {
                "cancel" => c.cancel(),
                "stop" => c.stop(),
                "shortcut-release" => c.cancel_released_shortcut(),
                _ => unreachable!(),
            }
            assert_eq!(c.state.phase, Phase::Idle, "{case}");
            assert!(!c.audio_input_busy(), "{case}");
            assert!(!c.opening_microphone(), "{case}");
            assert!(c.audio_release_notice().is_none(), "{case}");
            let snapshot = old_trace.snapshot();
            assert!(!snapshot.lane_held, "{case}");
            assert_eq!(snapshot.stage, AudioStage::Released, "{case}");
            assert!(snapshot.fault.is_none(), "{case}");

            // A microphone inventory operation can start before the old open returns.
            let inventory = c.read_microphones().unwrap();
            let inventory_deadline = Instant::now() + Duration::from_secs(3);
            let devices = loop {
                if let Some(result) = inventory.poll() {
                    break result;
                }
                assert!(Instant::now() < inventory_deadline, "{case}");
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(devices.unwrap().len(), 2, "{case}");
            wait(|| !c.audio_input_busy(), case);

            // The next capture starts while the cancelled worker remains blocked.
            let next_open = backend.block_next_open();
            assert!(
                c.start_pinned(SessionSource::ChatGpt, "en".into(), false)
                    .is_some()
            );
            wait(
                || {
                    c.poll_with_start_gate(|_| true);
                    backend.counts().0 == 2
                },
                case,
            );
            assert!(c.audio_input_busy(), "{case}");
            let next_trace = c.current_capture_trace().unwrap().clone();
            assert_ne!(next_trace.generation(), old_generation, "{case}");
            wait(
                || {
                    c.poll_with_start_gate(|_| true);
                    next_trace.snapshot().stage == AudioStage::InputNode
                },
                case,
            );
            let both_blocked = backend.references();
            old_open.send(true).unwrap();
            wait(|| backend.references() < both_blocked, case);
            assert!(c.audio_input_busy(), "{case}");
            assert!(c.opening_microphone(), "{case}");
            assert_eq!(
                c.current_capture_trace().unwrap().generation(),
                next_trace.generation(),
                "{case}"
            );
            assert_eq!(
                c.current_capture_trace().unwrap().snapshot().stage,
                AudioStage::InputNode,
                "{case}"
            );
            let old_snapshot = old_trace.snapshot();
            assert!(!old_snapshot.lane_held, "{case}");
            assert_eq!(old_snapshot.stage, AudioStage::Released, "{case}");
            assert!(old_snapshot.fault.is_none(), "{case}");

            // Finish the next capture so no worker or shared slot remains.
            next_open.send(true).unwrap();
            wait(
                || {
                    c.poll_with_start_gate(|_| true);
                    c.state.phase == Phase::Recording
                },
                case,
            );
            c.cancel();
            wait(
                || {
                    c.poll_with_start_gate(|_| true);
                    !c.audio_input_busy()
                },
                case,
            );
            wait(|| backend.references() <= baseline, case);
            assert_eq!(backend.counts(), (2, 1, 1, 1), "{case}");
            assert_eq!(c.state.phase, Phase::Idle, "{case}");
        }
    }

    fn disconnected_worker() -> Worker {
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        drop(incoming);
        drop(outgoing);
        Worker { jobs, results }
    }

    #[test]
    fn text_processing_pinned_local_trial_skips_gui_policy() {
        let mut c = Controller::new();
        c.text_processing = crate::text_processing::Policy::Invalid;
        let generation =
            c.start_pinned_with_permissions(local_source(), "zh".into(), false, || {
                ("authorized", "authorized")
            });
        assert!(generation.is_some());
        assert!(c.recorded_text_processing.is_none());
        assert!(c.recorded_source.is_local());
    }

    #[tokio::test]
    async fn text_processing_requires_successful_current_capture_receipt() {
        use std::{cell::Cell, future::Future, task::Poll};
        for case in ["failed", "interrupted", "cancelled", "stale", "success"] {
            let temp = tempfile::tempdir().unwrap();
            let store = crate::storage::Storage::at(
                temp.path()
                    .canonicalize()
                    .unwrap()
                    .join(crate::storage::NAMESPACE),
            );
            let recording = Arc::new(store.create_recording().unwrap());
            std::fs::write(recording.path(), b"synthetic").unwrap();
            recording.secure_audio_file().unwrap();
            recording.validate_finalized().unwrap();
            let mut c = Controller::new();
            let generation = c.state.begin().unwrap();
            assert!(c.state.permissions(generation, true));
            c.recorded_source = local_source();
            c.recording = Some(recording.clone());
            let (sender, receipt) = tokio::sync::oneshot::channel();
            let cancel = CancellationToken::new();
            let active_generation = if case == "stale" {
                generation - 1
            } else {
                generation
            };
            c.active = Some(ActiveJob {
                text_receipt: Some(sender),
                generation: active_generation,
                cancel: cancel.clone(),
                custody: Custody::default(),
                _recording: Some(recording.clone()),
            });
            let calls = Cell::new(0);
            let work = crate::text_processing::after_capture(
                receipt,
                active_generation,
                &cancel,
                || async {
                    calls.set(calls.get() + 1);
                    Ok("整理结果".into())
                },
            );
            tokio::pin!(work);
            assert!(
                std::future::poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx)))
                    .await
                    .is_pending()
            );
            match case {
                "failed" => c.finish_capture(Err("写入失败".into())),
                "interrupted" => c.settle_capture_failure("设备断开".into(), Some(recording)),
                "cancelled" => c.cancel(),
                "stale" | "success" => c.finish_capture(Ok(recording)),
                _ => unreachable!(),
            }
            if case == "stale" {
                assert!(
                    std::future::poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx)))
                        .await
                        .is_pending()
                );
                c.cancel();
            }
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), work)
                    .await
                    .unwrap()
                    .is_ok(),
                case == "success"
            );
            assert_eq!(calls.get(), usize::from(case == "success"));
        }
    }

    fn local_source() -> SessionSource {
        SessionSource::Local(crate::local_models::Model {
            managed: false,
            kind: crate::local_models::ModelKind::Paraformer,
            directory: "/synthetic/model".into(),
            runtime: "/synthetic/runtime".into(),
            encoder: "/synthetic/encoder".into(),
            decoder: "/synthetic/decoder".into(),
            tokens: "/synthetic/tokens".into(),
            joiner: None,
        })
    }
    #[test]
    fn status_overlay_device_failure_retires_preview_until_next_capture() {
        let mut c = Controller::new();
        let begin = |c: &mut Controller| {
            let (generation, _) = c
                .prepare_start(SessionSource::ChatGpt, "zh".into(), false)
                .unwrap();
            c.begin_gui_receipt(generation, false);
            c.capture_started(generation, true, None, None);
            generation
        };
        let mut protected = Controller::new();
        begin(&mut protected);
        // The library test runs off the AppKit thread: prepare_start calls
        // clear(), which records MainThread. Use an inert, unbound delivery
        // for this isolated menu protection observation after startup.
        protected.delivery = Delivery::new();
        assert_eq!(protected.delivery.failure_stage(), None);
        assert!(
            protected
                .overlay_preview(protected.overlay_snapshot())
                .is_some()
        );
        protected
            .delivery
            .block_menu_delivery(crate::delivery::model::Failure::SecureInput);
        assert_eq!(
            protected.delivery.target_hint(false),
            crate::status_overlay::TargetHint::Protected
        );
        assert_eq!(
            protected.overlay_preview(protected.overlay_snapshot()),
            None
        );
        let g = begin(&mut c);
        let send = c.events_tx.clone();
        send.send((g, AudioEvent::Partial("本轮".into()))).unwrap();
        c.poll();
        assert_eq!(c.overlay_preview(c.overlay_snapshot()), Some("本轮"));
        assert_eq!(
            c.overlay_preview(crate::status_overlay::Snapshot {
                hint: Some(crate::status_overlay::TargetHint::PanelOnly),
                ..c.overlay_snapshot()
            }),
            Some("本轮")
        );
        send.send((g, AudioEvent::Status("预览失败".into())))
            .unwrap();
        send.send((g, AudioEvent::Partial("迟到".into()))).unwrap();
        c.poll();
        assert_eq!(c.preview_status, "预览失败");
        assert_eq!(c.transcript, "本轮");
        assert_eq!(c.overlay_preview(c.overlay_snapshot()), None);
        c.cancel();
        let next = begin(&mut c);
        send.send((g, AudioEvent::Status("旧轮".into()))).unwrap();
        send.send((next, AudioEvent::Partial("新轮".into())))
            .unwrap();
        c.poll();
        assert_eq!(c.overlay_preview(c.overlay_snapshot()), Some("新轮"));
        send.send((next, AudioEvent::Status("预览已结束".into())))
            .unwrap();
        send.send((next, AudioEvent::Partial("迟到".into())))
            .unwrap();
        c.poll();
        assert_eq!(c.state.phase, Phase::Recording);
        assert_eq!(c.transcript, "新轮");
        assert_eq!(c.overlay_preview(c.overlay_snapshot()), None);
        c.cancel();
        let (generation, _) = c
            .prepare_start(SessionSource::ChatGpt, "zh".into(), false)
            .unwrap();
        c.begin_gui_receipt(generation, false);
        c.capture_preview_status = Some("启动期间失败".into());
        c.capture_started(generation, true, None, None);
        assert_eq!(c.overlay_preview(c.overlay_snapshot()), None);
    }

    #[test]
    fn status_overlay_preview_requires_live_source_and_current_partial() {
        use crate::local_models::ModelKind;
        for (kind, live) in [(ModelKind::Paraformer, true), (ModelKind::Whisper, false)] {
            let mut c = Controller::new();
            let SessionSource::Local(mut model) = local_source() else {
                unreachable!()
            };
            model.kind = kind;
            let (generation, _) = c
                .prepare_start(SessionSource::Local(model), "zh".into(), false)
                .unwrap();
            c.begin_gui_receipt(generation, false);
            c.capture_started(generation, false, None, None);
            let snapshot = c.overlay_snapshot();
            assert_eq!(c.overlay_preview(snapshot), live.then_some(""));
            c.transcript = "previous".into();
            c.visible_transcript = Some(VisibleTranscript::Preview(generation - 1));
            assert_eq!(c.overlay_preview(snapshot), live.then_some(""));
            c.update_dictation_partial(generation, "current".into());
            assert_eq!(c.overlay_preview(snapshot), live.then_some("current"));
            c.visible_transcript = Some(VisibleTranscript::Final(generation));
            assert_eq!(c.overlay_preview(snapshot), live.then_some(""));
            c.gui_diagnostics.overlay_focus_lost = true;
            assert_eq!(c.overlay_preview(c.overlay_snapshot()), None);
            c.gui_diagnostics.overlay_focus_lost = false;
            c.cancel();
            assert_eq!(c.overlay_preview(snapshot), None);
        }
    }

    #[test]
    fn recording_status_distinguishes_whisper_tiny_from_streaming_and_other_offline_models() {
        use crate::local_models::ModelKind;
        for (kind, expected) in [
            (
                ModelKind::Whisper,
                "Whisper Tiny 长录音后台识别；停止后出字",
            ),
            (
                ModelKind::Paraformer,
                "Paraformer 本地流式识别（模型在后台载入）",
            ),
            (
                ModelKind::WhisperTurbo,
                "Whisper Tiny 本地离线识别；停止后出字",
            ),
        ] {
            let mut c = Controller::new();
            let SessionSource::Local(mut model) = local_source() else {
                unreachable!();
            };
            model.kind = kind;
            let (generation, speech) = c
                .prepare_start(SessionSource::Local(model), "zh".into(), false)
                .unwrap();
            assert!(!speech);
            c.capture_started(generation, false, None, None);
            assert_eq!(c.preview_status, expected);
            assert_eq!(c.message.contains("后台识别"), kind == ModelKind::Whisper);
        }
    }

    #[test]
    fn unsupported_model_language_is_rejected_before_recording_preparation() {
        let mut c = Controller::new();
        let source = local_source(); // Fixed bilingual Paraformer fixture; no model/device I/O.
        assert!(
            c.prepare_start(source.clone(), "ja".into(), false)
                .is_none()
        );
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(matches!(c.recorded_source, SessionSource::ChatGpt));
        assert!(c.recording.is_none());
        assert!(c.message.contains("不支持此语言"));
        let (_, speech) = c.prepare_start(source.clone(), "zh".into(), false).unwrap();
        assert!(!speech);
        assert_eq!(c.recorded_source, source);
        assert_eq!(c.recorded_language, "zh");
    }
    pub(crate) fn check_control_start_rejection(
        mut start: impl FnMut(&mut Controller, SessionSource, u64),
    ) {
        for phase in [Phase::Ready, Phase::Failed, Phase::Idle] {
            let temp = tempfile::tempdir().unwrap();
            let recording = Arc::new(
                crate::storage::Storage::at(
                    temp.path()
                        .canonicalize()
                        .unwrap()
                        .join(crate::storage::NAMESPACE),
                )
                .create_recording()
                .unwrap(),
            );
            let mut c = Controller::new();
            let generation = c.state.begin().unwrap();
            c.state.phase = phase;
            c.state.retry_available = phase == Phase::Failed;
            c.transcript = "synthetic previous transcript".into();
            c.recorded_source = SessionSource::ChatGpt;
            c.recorded_language = "en".into();
            c.allow_delivery = true;
            if phase == Phase::Failed {
                c.recording = Some(recording.clone());
            }
            start(&mut c, local_source(), generation);
            assert_eq!(c.state.generation(), generation);
            assert_eq!(c.state.phase, phase);
            assert_eq!(c.transcript, "synthetic previous transcript");
            assert_eq!(c.recorded_source, SessionSource::ChatGpt);
            assert_eq!(c.recorded_language, "en");
            assert!(c.allow_delivery);
            assert_eq!(c.state.retry_available, phase == Phase::Failed);
            if phase == Phase::Failed {
                assert!(Arc::ptr_eq(c.recording.as_ref().unwrap(), &recording));
                assert!(c.can_retry_recording());
            } else {
                assert!(c.recording.is_none());
            }
            assert!(c.events.try_recv().is_err());
            assert!(c.worker.is_none() && c.active.is_none());
            assert!(c.message.contains("不支持此语言"));
        }
    }
    #[test]
    fn text_processing_stop_phrase_precedes_upload_on_initial_job_and_retry() {
        use crate::dictation_output::StopPhrase;
        let temp = tempfile::tempdir().unwrap();
        let store = crate::storage::Storage::at(
            temp.path()
                .canonicalize()
                .unwrap()
                .join(crate::storage::NAMESPACE),
        );
        let recording = Arc::new(store.create_recording().unwrap());
        std::fs::write(recording.path(), b"synthetic").unwrap();
        recording.secure_audio_file().unwrap();
        recording.validate_finalized().unwrap();
        let (policy, snapshot) = crate::text_processing::synthetic_policy();
        let mut calls = Vec::new();
        for (retry, raw, expected) in [
            (false, "北经。听写结束。听写结束。", "北京。听写结束。"),
            (true, "北经。听写结束。", "北京。听写结束。"),
            (true, "听写结束！", ""),
        ] {
            let mut c = transcribing();
            c.active = None;
            let (_dir, journal) = dictation_workflow_tests::trace_scope();
            let initial = c.state.generation();
            c.gui_traces.bind(journal.clone());
            c.gui_traces.begin(initial, Origin::Shortcut, false);
            c.begin_gui_receipt(initial, false);
            c.recording = Some(recording.clone());
            c.recorded_source = local_source();
            c.text_processing = policy.clone();
            c.recorded_text_processing = Some(snapshot.clone());
            c.workflows.output_rules.stop_phrase = Some(StopPhrase::Chinese);
            c.workflows.dictionary_enabled = true;
            c.workflows.rules = crate::dictation_dictionary::parse_rules(
                "北经 → 全局\n[com.example.Editor]\n北经 → 北京",
            )
            .unwrap();
            c.recorded_output = Arc::new(c.workflows.output_for_target(
                true,
                c.workflows.output_rules,
                Some("com.example.Editor"),
            ));
            let (jobs, incoming) = mpsc::sync_channel(1);
            let (outgoing, results) = mpsc::channel();
            c.worker = Some(Worker { jobs, results });
            c.submit();
            c.workflows.output_rules.stop_phrase = None;
            c.workflows.rules.clear();
            let mut job = incoming.try_recv().unwrap();
            if retry {
                let first = job.generation;
                drop(job);
                outgoing
                    .send(Completion {
                        processed: None,
                        generation: first,
                        elapsed: None,
                        result: Err("转写失败".into()),
                    })
                    .unwrap();
                c.poll();
                c.retry();
                job = incoming.try_recv().unwrap();
                assert_ne!(job.generation, first);
            }
            let generation = job.generation;

            assert!(job.text_processing.is_some());
            let processed = job.prepare_text(raw, |pending, generation, body, cancel| {
                pending.process_with(generation, cancel, |_| async {
                    calls.push(body.to_owned());
                    Ok("北经。听写结束。".into())
                })
            });
            if retry {
                c.gui_result_context.text_issue = Some("旧错误".into());
            }
            drop(job);
            outgoing
                .send(Completion {
                    processed,
                    generation,
                    elapsed: None,
                    result: Ok(raw.into()),
                })
                .unwrap();
            c.poll();
            assert_eq!(c.transcript, expected);
            assert_eq!(
                c.raw_transcript.as_deref(),
                (!expected.is_empty()).then_some(raw)
            );
            assert_eq!(c.visible_transcript.is_some(), !expected.is_empty());
            assert!(c.gui_result_context.text_issue.is_none());
            let events = journal
                .query(c.trace_id(generation).unwrap())
                .unwrap()
                .events;
            assert!(!events.iter().any(|row| matches!(
                row.evidence,
                voiceport_control::trace::Evidence::Operation(
                    TraceEvent::TextProcessingFailed { .. }
                )
            )));
            assert!(!voiceport_control::trace::history::dictation(&events)[0].failed);
        }
        assert_eq!(calls, ["北经。听写结束。", "北经。"]);
    }

    #[test]
    fn gui_transcription_failure_and_retry_keep_distinct_evidence_without_redelivery() {
        use std::os::unix::fs::PermissionsExt;
        use voiceport_control::trace::{Evidence, Journal, history};
        use voiceport_core::{Error, RequestFailure};
        let temp = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let journal = Journal::for_socket_in(
            &temp.path().join("control.sock"),
            &temp.path().join("diagnostics"),
        );
        let mut c = transcribing();
        let initial = c.state.generation();
        c.gui_traces.bind(journal.clone());
        c.gui_traces.begin(initial, Origin::Shortcut, true);
        c.begin_gui_receipt(initial, true);
        c.recording = Some(Arc::new(
            crate::storage::Storage::at(
                temp.path()
                    .canonicalize()
                    .unwrap()
                    .join(crate::storage::NAMESPACE),
            )
            .create_recording()
            .unwrap(),
        ));
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        let complete = |generation, result| {
            outgoing
                .send(Completion {
                    generation,
                    result,
                    elapsed: Some(Duration::from_millis(5015)),
                    processed: None,
                })
                .unwrap()
        };
        complete(
            initial,
            Err(Failure::request(
                FailureSource::Chatgpt,
                RequestFailure::Connect(Error::Network),
            )),
        );
        c.poll();
        assert!(c.can_retry_recording());
        assert_eq!(c.app_source_issue().unwrap().0, "转写网络连接失败");
        assert!(c.app_source_issue().unwrap().1.contains("检查网络"));
        let id = c.trace_id(initial).unwrap();
        let records = journal.query(id).unwrap().events;
        let entry = &history::dictation(&records)[0];
        assert!(entry.failed);
        assert_eq!(
            entry.transcription_failure.unwrap().reason,
            FailureReason::Connection
        );
        assert!(records.iter().any(|record| matches!(
            record.evidence,
            Evidence::Operation(TraceEvent::RecoveryAvailable { .. })
        )));
        c.retry();
        let retry = incoming.try_recv().unwrap();
        assert!(!c.allow_delivery);
        assert!(c.app_source_issue().is_none());
        complete(
            retry.generation,
            Err(Failure::request(
                FailureSource::Chatgpt,
                RequestFailure::Response(Error::Service(503)),
            )),
        );
        c.poll();
        assert_eq!(c.app_source_issue().unwrap().0, "转写服务返回错误");
        assert!(c.app_source_issue().unwrap().1.contains("503"));
        let records = journal.query(id).unwrap().events;
        let failures: Vec<_> = records
            .iter()
            .filter_map(|record| match record.evidence {
                Evidence::Operation(TraceEvent::Transcription {
                    failure: Some(failure),
                    ..
                }) => Some((record.generation, failure.reason, failure.http_status)),
                _ => None,
            })
            .collect();
        assert_eq!(
            failures,
            [
                (initial, FailureReason::Connection, None),
                (retry.generation, FailureReason::Http, Some(503))
            ]
        );
        assert_eq!(
            c.gui_dictation_receipt().unwrap().delivery,
            Default::default()
        );
        drop(retry);
        c.retry();
        let retry = incoming.try_recv().unwrap();
        complete(retry.generation, Ok("synthetic-private-text".into()));
        c.poll();
        assert!(c.app_source_issue().is_none());
        assert_eq!(
            c.gui_dictation_receipt().unwrap().block_reason,
            Some(BlockReason::RetryPanelOnly)
        );
        assert_eq!(
            c.gui_dictation_receipt().unwrap().delivery,
            Default::default()
        );
        let records = journal.query(id).unwrap().events;
        assert!(
            history::dictation(&records)[0]
                .transcription_failure
                .is_none()
        );
        assert!(
            !std::fs::read_to_string(journal.current_path())
                .unwrap()
                .contains("synthetic-private-text")
        );
    }

    #[test]
    fn retry_snapshots_original_local_source_and_language_without_cloud_dispatch() {
        check_control_retry(|c, _| assert!(c.retry()));
    }
    pub(crate) fn check_control_retry(retry: impl FnOnce(&mut Controller, u64)) {
        let temp = tempfile::tempdir().unwrap();
        let recording = Arc::new(
            crate::storage::Storage::at(
                temp.path()
                    .canonicalize()
                    .unwrap()
                    .join(crate::storage::NAMESPACE),
            )
            .create_recording()
            .unwrap(),
        );
        let mut c = transcribing();
        let old = c.state.generation();
        c.active = None;
        c.state.complete(old, false, true);
        c.recording = Some(recording.clone());
        c.recorded_source = local_source();
        c.gui_traces.add(Trace::new(old, None));
        c.report_transcription_failure(
            &Failure::classified(
                "synthetic local failure",
                FailureSource::OnDevice,
                FailureStage::Recognition,
                FailureReason::Local,
            ),
            None,
        );
        c.recorded_language = "zh".into();
        c.source_id = CHATGPT.into();
        c.language = "en".into();
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (_outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        retry(&mut c, old);
        assert_eq!(c.trace_id(old), c.trace_id(c.state.generation()));
        assert!(c.transcription_failure(c.state.generation()).is_none());
        let job = incoming.try_recv().unwrap();
        assert_eq!(job.source, local_source());
        assert_eq!(job.language, "zh");
        assert!(job.proxy.is_none() && job.incoming.is_none());
        assert_ne!(job.generation, old);
        assert!(!c.allow_delivery);
        c.cancel();
        assert!(job.cancel.is_cancelled());
        assert_eq!(c.state.phase, Phase::Stopping);
        assert!(!c.state.can_start());
        drop(job);
        drop(c);
        drop(recording);
    }
    fn configured_source() -> crate::plugins::Source {
        crate::plugins::Source {
            id: "source-synthetic".into(),
            name: "Synthetic HTTP".into(),
            plugin_id: crate::plugins::HTTP.into(),
            plugin_version: "1".into(),
            enabled: true,
            config: std::collections::BTreeMap::from([
                ("endpoint".into(), "http://127.0.0.1:1/transcribe".into()),
                ("model".into(), "pinned-model".into()),
            ]),
            credential_refs: std::collections::BTreeMap::new(),
        }
    }
    #[test]
    fn independent_source_probes_preserve_dictation_and_hold_admission_until_exit() {
        use std::time::Duration;
        let mut c = Controller::new();
        let entry = crate::local_models::Entry {
            id: "synthetic-local-probe".into(),
            title: "Synthetic local probe".into(),
            detail: "Never opens a model".into(),
            source: Ok(local_source()),
        };
        c.catalog.entries.push(entry.clone());
        c.source_id = CHATGPT.into();
        c.language = "en".into();
        c.automatic = false;
        c.transcript = "existing dictation".into();
        c.preview_status = "existing preview".into();
        c.delivery_status = "existing delivery".into();
        // A failed dictation can have a retained recording available to Retry.
        let generation = c.state.begin().unwrap();
        c.state.permissions(generation, true);
        c.state.transcribe();
        c.state.complete(generation, false, true);
        let temp = tempfile::tempdir().unwrap();
        let recording = Arc::new(
            crate::storage::Storage::at(
                temp.path()
                    .canonicalize()
                    .unwrap()
                    .join(crate::storage::NAMESPACE),
            )
            .create_recording()
            .unwrap(),
        );
        c.recording = Some(recording.clone());
        let (started_tx, started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        c.source_tests = crate::source_tests::SourceTests::with_executor(
            Duration::from_secs(5),
            move |source, language, cancel, _custody| {
                started_tx
                    .send((source, language.to_owned(), cancel.clone()))
                    .unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                Ok(())
            },
        );
        c.start_source_tests(std::slice::from_ref(&entry.id))
            .unwrap();
        let (source, language, cancel) = started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(source, local_source());
        assert_eq!(language, "en");
        assert!(c.busy());
        assert!(
            c.start_source_tests(std::slice::from_ref(&entry.id))
                .is_err()
        );
        c.start();
        c.retry();
        assert_eq!(c.state.phase, Phase::Failed);
        assert_eq!(c.state.generation(), generation);
        assert!(c.state.retry_available);
        assert!(c.active.is_none() && c.worker.is_none());
        assert!(c.events.try_recv().is_err());
        c.cancel();
        c.poll();
        assert!(cancel.is_cancelled());
        assert!(
            c.busy(),
            "cancel must keep admission until the worker exits"
        );
        assert_eq!(c.source_id, CHATGPT);
        assert_eq!(c.language, "en");
        assert!(!c.automatic);
        assert_eq!(c.transcript, "existing dictation");
        assert_eq!(c.preview_status, "existing preview");
        assert_eq!(c.delivery_status, "existing delivery");
        assert!(Arc::ptr_eq(c.recording.as_ref().unwrap(), &recording));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while c.busy() && Instant::now() < deadline {
            c.poll();
            std::thread::yield_now();
        }
        assert!(!c.busy());
        assert_eq!(
            c.source_tests.row(&entry).unwrap().status,
            crate::source_tests::Status::Cancelled
        );
        assert_eq!(c.state.generation(), generation);
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(c.state.retry_available);
        assert_eq!(c.transcript, "existing dictation");
        assert!(Arc::ptr_eq(c.recording.as_ref().unwrap(), &recording));
    }

    #[test]
    fn independent_source_probe_selection_is_atomic_and_respects_dictation_admission() {
        let mut c = Controller::new();
        assert!(
            c.start_source_tests(&[CHATGPT.into(), "missing-source".into()])
                .is_err()
        );
        assert!(!c.source_tests.busy());
        let generation = c.state.begin().unwrap();
        assert!(c.start_source_tests(&[CHATGPT.into()]).is_err());
        assert_eq!(c.state.generation(), generation);
        assert!(!c.source_tests.busy());
    }

    #[test]
    fn plugin_sample_has_no_mic_target_or_recording_and_cancel_waits_for_release() {
        let mut c = Controller::new();
        let mut store = crate::plugins::Store::default();
        store.sources.push(configured_source());
        c.catalog.add_configured(&store);
        c.source_id = store.sources[0].id.clone();
        assert!(!c.uses_system_speech());
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        c.test_source();
        let job = incoming.try_recv().unwrap();
        assert!(job.sample && job.recording.is_none() && job.proxy.is_none());
        assert!(c.events.try_recv().is_err());
        assert!(!c.allow_delivery);
        assert!(c.busy());
        c.source_id = CHATGPT.into();
        c.language = "zh".into();
        assert!(matches!(job.source, SessionSource::Plugin(_)));
        assert_eq!(job.language, "");
        let generation = job.generation;
        c.cancel();
        assert!(job.cancel.is_cancelled());
        assert_eq!(c.state.phase, Phase::Stopping);
        drop(job);
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation,
                result: Ok("late".into()),
            })
            .unwrap();
        c.poll();
        assert!(!c.busy());
        assert!(c.transcript.is_empty());
        assert!(!c.state.retry_available);
    }
    #[test]
    fn plugin_retry_binds_original_endpoint_version_language_and_no_new_target() {
        let temp = tempfile::tempdir().unwrap();
        let recording = Arc::new(
            crate::storage::Storage::at(
                temp.path()
                    .canonicalize()
                    .unwrap()
                    .join(crate::storage::NAMESPACE),
            )
            .create_recording()
            .unwrap(),
        );
        let mut c = transcribing();
        let mut store = crate::plugins::Store::default();
        store.sources.push(configured_source());
        let pinned = crate::plugin_runtime::Snapshot::configured(&store, &store.sources[0])
            .unwrap()
            .pin()
            .unwrap();
        c.recorded_source = SessionSource::Plugin(Box::new(pinned.clone()));
        c.recorded_language = "en".into();
        c.active = None;
        let old = c.state.generation();
        c.state.complete(old, false, true);
        c.recording = Some(recording);
        c.source_id = CHATGPT.into();
        c.language = "zh".into();
        store.sources[0]
            .config
            .insert("endpoint".into(), "https://different.example/new".into());
        c.catalog.add_configured(&store);
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (_outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        c.retry();
        let job = incoming.try_recv().unwrap();
        assert_eq!(job.source, SessionSource::Plugin(Box::new(pinned)));
        assert_eq!(job.language, "en");
        assert!(!job.sample && job.proxy.is_none());
        assert!(!c.allow_delivery);
        assert_ne!(job.generation, old);
        assert!(c.busy());
    }
    #[test]
    fn missing_saved_source_fails_before_permissions_delivery_or_cloud_worker() {
        let mut c = Controller::new();
        c.source_id = crate::local_models::PARAFORMER.into();
        c.catalog = Catalog::pending(&c.source_id);
        c.start();
        assert_eq!(c.state.phase, Phase::Failed);
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.generation, c.state.generation());
        assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
        assert_eq!(receipt.block_reason, Some(BlockReason::SourceUnavailable));
        assert_eq!(receipt.delivery, Default::default());
        assert!(c.worker.is_none() && c.active.is_none());
        assert!(c.events.try_recv().is_err());
        assert_eq!(c.source_id, crate::local_models::PARAFORMER);
        assert!(c.message.contains("不可用"));
    }
    #[test]
    fn local_partials_are_coalesced_and_never_cross_generations_or_stop() {
        let mut c = Controller::new();
        c.automatic = false;
        let old = c.state.begin().unwrap();
        c.state.permissions(old, true);
        c.state.cancel(false);
        let current = c.state.begin().unwrap();
        c.state.permissions(current, true);
        *c.partial.lock().unwrap() = Some((old, "stale".into()));
        c.poll();
        assert!(c.transcript.is_empty());
        *c.partial.lock().unwrap() = Some((current, "current".into()));
        c.poll();
        assert_eq!(c.transcript, "current");
        c.state.transcribe();
        *c.partial.lock().unwrap() = Some((current, "late".into()));
        c.poll();
        assert_eq!(c.transcript, "current");
        assert!(c.partial.lock().unwrap().is_none());
    }
    #[test]
    fn local_cancel_during_loading_waits_for_matching_release_and_allows_restart() {
        let mut c = Controller::new();
        let generation = c.state.begin().unwrap();
        c.state.permissions(generation, true);
        c.recorded_source = local_source();
        let cancel = CancellationToken::new();
        c.active = Some(ActiveJob {
            text_receipt: None,
            generation,
            cancel: cancel.clone(),
            custody: Custody::default(),
            _recording: None,
        });
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        c.cancel();
        assert!(cancel.is_cancelled());
        assert_eq!(c.state.phase, Phase::Stopping);
        assert!(c.state.begin().is_none());
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation,
                result: Err("cancelled".into()),
            })
            .unwrap();
        c.poll();
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(c.active.is_none());
        let next = c.state.begin().unwrap();
        assert_ne!(next, generation);
    }
    #[test]
    fn disconnected_worker_exits_transcribing_and_is_recreated_on_next_submission() {
        let mut c = transcribing();
        let token = c.active.as_ref().unwrap().cancel.clone();
        c.worker = Some(disconnected_worker());
        c.poll();
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(c.worker.is_none());
        assert!(c.active.is_none());
        assert!(!c.allow_delivery);
        assert!(!c.state.retry_available); // no synthetic recording is provided
        assert!(token.is_cancelled());
    }

    #[test]
    fn disconnected_worker_releases_stopping_without_waiting_forever() {
        let mut c = transcribing();
        c.worker = Some(disconnected_worker());
        c.cancel();
        assert_eq!(c.state.phase, Phase::Stopping);
        c.poll();
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(c.worker.is_none() && c.active.is_none());
        assert!(!c.state.retry_available);
    }

    #[test]
    fn empty_result_channel_keeps_current_job_and_state() {
        let mut c = transcribing();
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (_outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        c.poll();
        assert_eq!(c.state.phase, Phase::Transcribing);
        assert!(c.worker.is_some() && c.active.is_some());
    }

    #[test]
    fn stale_completion_cannot_release_current_job_or_replace_transcript() {
        let mut c = transcribing();
        let current = c.state.generation();
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation: current - 1,
                result: Ok("stale".into()),
            })
            .unwrap();
        c.worker = Some(Worker { jobs, results });
        c.poll();
        assert_eq!(c.active.as_ref().unwrap().generation, current);
        assert_eq!(c.state.phase, Phase::Transcribing);
        assert!(c.transcript.is_empty());
    }

    #[test]
    fn cancelled_completion_only_releases_matching_job() {
        let mut c = transcribing();
        let job_generation = c.state.generation();
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation: job_generation - 1,
                result: Ok("stale".into()),
            })
            .unwrap();
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation: job_generation,
                result: Ok("cancelled".into()),
            })
            .unwrap();
        c.worker = Some(Worker { jobs, results });
        c.cancel();
        c.cancel(); // repeated cancellation does not lose the active job identity
        c.poll();
        assert_eq!(c.state.phase, Phase::Stopping);
        assert!(c.active.is_some());
        c.poll();
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(c.active.is_none());
        assert!(c.transcript.is_empty());
    }

    #[test]
    fn cancelled_and_duplicate_permission_callbacks_never_start_or_cancel_a_session() {
        let mut c = Controller::new();
        let old = c.state.begin().unwrap();
        c.state.cancel(false);
        let current = c.state.begin().unwrap();
        c.events_tx
            .send((
                old,
                AudioEvent::Permissions {
                    microphone: true,
                    speech: true,
                },
            ))
            .unwrap();
        c.poll();
        assert_eq!(c.state.phase, Phase::Permissions);
        c.state.permissions(current, true); // pure transition, no recorder start
        c.message = "current recording".into();
        c.events_tx
            .send((
                current,
                AudioEvent::Permissions {
                    microphone: false,
                    speech: false,
                },
            ))
            .unwrap();
        c.poll();
        assert_eq!(c.state.phase, Phase::Recording);
        assert_eq!(c.message, "current recording");
        assert_eq!(c.delivery.failure_stage(), None);
    }

    #[test]
    fn late_permission_after_shortcut_release_cannot_capture_or_transcribe() {
        let mut c = Controller::new();
        let (generation, _) = c
            .prepare_start_with(StartProfile::gui(None), false, |_| {
                panic!("panel-only start must not capture a target")
            })
            .unwrap();
        c.poll_with_capture(
            |_| panic!("permission has not arrived"),
            |_, _, _, _| panic!("capture without permission"),
        );
        assert_eq!(c.state.phase, Phase::Permissions);
        for _ in 0..2 {
            c.events_tx
                .send((
                    generation,
                    AudioEvent::Permissions {
                        microphone: true,
                        speech: false,
                    },
                ))
                .unwrap();
        }
        let samples = std::cell::Cell::new(0);
        c.poll_with_capture(
            |reply_generation| {
                assert_eq!(reply_generation, generation);
                samples.set(samples.get() + 1);
                false
            },
            |_, _, _, _| panic!("released shortcut reached capture"),
        );
        assert_eq!(samples.get(), 1);
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(c.active.is_none() && c.worker.is_none() && c.recording.is_none());
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.transcription, TranscriptionState::Cancelled);
        assert_eq!(receipt.block_reason, Some(BlockReason::Cancelled));
    }

    #[test]
    fn rejected_start_keeps_previous_text_but_cannot_look_like_completed_recording() {
        let mut c = Controller::new();
        c.state.phase = Phase::Ready;
        c.state.retry_available = true;
        c.transcript = "previous synthetic result".into();
        let generation = c.state.generation();
        c.reject_start("目标应用发生变化。");
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(!c.state.retry_available);
        assert_eq!(c.state.generation(), generation + 1);
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.session, generation + 1);
        assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
        assert_eq!(receipt.block_reason, Some(BlockReason::StartRejected));
        assert_eq!(receipt.delivery, Default::default());
        assert_eq!(c.transcript, "previous synthetic result");
        assert!(c.message.contains("本轮未开始录音"));
        assert!(c.active.is_none());
        assert!(c.recording.is_none());
    }

    // Real Controller/Job/Custody and a real synthetic Recording/flock. Only the
    // transcription service is substituted: it installs a fresh owned child in
    // the pre-dispatch custody and models an already-unconfirmed cleanup. Native
    // termination/budget semantics are tested separately in plugin_process.
    struct CleanupRecording {
        path: std::path::PathBuf,
        recording: std::sync::Weak<Recording>,
        lease: std::fs::File,
        _temp: tempfile::TempDir,
    }
    impl CleanupRecording {
        fn install(c: &mut Controller) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let recording = Arc::new(
                crate::storage::Storage::at(
                    temp.path()
                        .canonicalize()
                        .unwrap()
                        .join(crate::storage::NAMESPACE),
                )
                .create_recording()
                .unwrap(),
            );
            let path = recording.path().to_owned();
            let lease = std::fs::File::open(path.parent().unwrap().join("lease")).unwrap();
            let weak = Arc::downgrade(&recording);
            c.recording = Some(recording);
            Self {
                path,
                recording: weak,
                lease,
                _temp: temp,
            }
        }
        fn held(&self) -> bool {
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(self.lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                assert_eq!(
                    unsafe { libc::flock(self.lease.as_raw_fd(), libc::LOCK_UN) },
                    0
                );
                false
            } else {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EWOULDBLOCK)
                );
                true
            }
        }
        fn assert_retained(&self) {
            assert!(self.recording.upgrade().is_some() && self.path.exists() && self.held());
        }
        fn assert_released(&self) {
            assert!(self.recording.upgrade().is_none(), "recording still owned");
            assert!(!self.path.exists(), "recording file still exists");
            // A concurrent test's fork can inherit the lease until exec closes
            // CLOEXEC descriptors. Ownership and unlink must be immediate; only
            // this process-wide descriptor inheritance gets a bounded wait.
            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            while self.held() {
                assert!(Instant::now() < deadline, "recording lease still held");
                std::thread::yield_now();
            }
        }
    }
    fn dispatch_cleanup_control(
        c: &mut Controller,
        mode: &'static str,
    ) -> (
        crate::plugin_process::cleanup_fixture::PendingChild,
        Sender<()>,
        std::thread::JoinHandle<()>,
    ) {
        use std::time::Duration;
        let (jobs, incoming) = mpsc::sync_channel::<Job>(1);
        let (outgoing, results) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let job = incoming.recv_timeout(Duration::from_secs(2)).unwrap();
            let child = crate::plugin_process::cleanup_fixture::PendingChild::in_custody(
                job.custody.clone(),
            );
            ready_tx
                .send(child)
                .unwrap_or_else(|_| panic!("fixture receiver disappeared"));
            gate.recv_timeout(Duration::from_secs(2)).unwrap();
            if mode == "panic" {
                panic!("deliberate worker unwind with a retained cleanup owner");
            }
            let generation = job.generation;
            let failure = || Failure {
                message: "插件转写超时。".into(),
                evidence: None,
                cleanup: Some(job.custody.clone()),
            };
            if mode == "stale" {
                outgoing
                    .send(Completion {
                        processed: None,
                        elapsed: None,
                        generation: generation + 1,
                        result: Err(failure()),
                    })
                    .unwrap();
            }
            let result = if mode == "success" {
                Ok("must never be delivered".into())
            } else {
                Err(failure())
            };
            drop(job);
            let sent = outgoing.send(Completion {
                processed: None,
                elapsed: None,
                generation,
                result,
            });
            if mode == "send-failure" {
                assert!(sent.is_err());
            } else {
                assert!(sent.is_ok());
            }
        });
        c.active = None;
        c.recorded_source = local_source(); // No proxy, auth, model load or network.
        c.worker = Some(Worker { jobs, results });
        c.submit(); // The real dispatch establishes custody and lease first.
        let child = ready.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            c.active
                .as_ref()
                .unwrap()
                .custody
                .same_owner(&child.custody)
        );
        (child, release, thread)
    }
    fn assert_cleanup_blocks(c: &mut Controller, recording: &CleanupRecording) {
        let generation = c.state.generation();
        assert_eq!(c.state.phase, Phase::Stopping); // Also blocks normal App termination.
        assert!(c.busy() && !c.state.can_start() && !c.state.retry_available);
        assert!(c.active.is_some() && c.cleanup.is_some());
        assert!(!c.allow_delivery && !c.delivery.has_pending());
        assert!(c.message.contains("超时") && c.message.contains("无法确认"));
        assert!(c.message.contains("再次点取消") && !c.message.contains("听写已取消"));
        c.start();
        c.retry();
        c.toggle();
        c.test_source();
        assert_eq!(c.state.generation(), generation);
        assert_eq!(c.state.phase, Phase::Stopping);
        assert!(c.transcript.is_empty());
        recording.assert_retained();
    }
    fn await_single_cleanup_check(c: &mut Controller) {
        // Poll only transports ONE explicitly requested async observation. It
        // neither queries native state nor starts another observation itself.
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while c
            .cleanup
            .as_ref()
            .is_some_and(|block| block.observation.is_some())
        {
            assert!(
                Instant::now() < deadline,
                "single observation thread did not return"
            );
            c.poll();
            std::thread::yield_now();
        }
    }
    #[test]
    fn unresolved_cleanup_must_not_reopen_admission() {
        let mut c = transcribing();
        let recording = CleanupRecording::install(&mut c);
        let (child, release, thread) = dispatch_cleanup_control(&mut c, "error");
        c.cancel();
        release.send(()).unwrap();
        thread.join().unwrap();
        c.poll();
        assert_cleanup_blocks(&mut c, &recording);
        c.poll(); // Disconnected completion channel must retain the same owner.
        assert_cleanup_blocks(&mut c, &recording);
        child.while_locked(|| {
            for _ in 0..8 {
                c.cancel();
            }
            assert!(c.cleanup.as_ref().unwrap().observation.is_some());
            await_single_cleanup_check(&mut c);
        });
        assert_eq!(child.observations(), 1); // No queue, native wait or hidden retry.
        assert_cleanup_blocks(&mut c, &recording);
        c.poll();
        c.poll();
        assert_eq!(child.observations(), 1);
        child.terminate(); // Fixture owner alone signals its fresh child.
        c.cancel();
        await_single_cleanup_check(&mut c);
        assert_eq!(child.observations(), 2);
        assert!(c.cleanup.is_none() && c.active.is_none());
        assert_eq!(c.state.phase, Phase::Idle);
        assert!(c.message.contains("超时") && c.message.contains("清理已确认"));
        assert!(c.transcript.is_empty());
        recording.assert_released();
    }
    #[test]
    fn unresolved_normal_error_retains_recording_until_explicit_confirmation() {
        let mut c = transcribing();
        let recording = CleanupRecording::install(&mut c);
        let (child, release, thread) = dispatch_cleanup_control(&mut c, "stale");
        release.send(()).unwrap();
        thread.join().unwrap();
        c.poll(); // Stale typed completion cannot discard the existing owner.
        assert!(c.active.as_ref().unwrap().custody.unresolved());
        recording.assert_retained();
        c.poll();
        assert_cleanup_blocks(&mut c, &recording);
        child.terminate();
        c.poll(); // Terminal OS state alone does not request reconciliation.
        assert_eq!(child.observations(), 0);
        assert_cleanup_blocks(&mut c, &recording);
        c.cancel();
        await_single_cleanup_check(&mut c);
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(c.state.retry_available && c.state.can_start());
        assert!(c.message.contains("超时") && c.transcript.is_empty());
        recording.assert_retained(); // Original ordinary-error retention policy.
        c.cancel();
        recording.assert_released();
    }
    #[test]
    fn worker_unwind_and_send_failure_cannot_discard_cleanup_or_recording() {
        for mode in ["panic", "send-failure"] {
            let mut c = transcribing();
            let recording = CleanupRecording::install(&mut c);
            let (child, release, thread) = dispatch_cleanup_control(&mut c, mode);
            c.cancel();
            if mode == "send-failure" {
                c.worker = None;
            }
            release.send(()).unwrap();
            let joined = thread.join();
            assert_eq!(joined.is_err(), mode == "panic");
            if mode == "send-failure" {
                c.worker = Some(disconnected_worker());
            }
            c.poll();
            assert_cleanup_blocks(&mut c, &recording);
            child.terminate();
            c.cancel();
            await_single_cleanup_check(&mut c);
            assert_eq!(c.state.phase, Phase::Idle);
            recording.assert_released();
        }
    }
    #[test]
    fn unconfirmed_success_and_duplicate_completion_never_deliver_or_release() {
        let mut c = transcribing();
        let recording = CleanupRecording::install(&mut c);
        let (child, release, thread) = dispatch_cleanup_control(&mut c, "success");
        release.send(()).unwrap();
        thread.join().unwrap();
        c.poll();
        assert_cleanup_blocks(&mut c, &recording);
        let generation = c.active.as_ref().unwrap().generation;
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        outgoing
            .send(Completion {
                processed: None,
                elapsed: None,
                generation,
                result: Ok("duplicate must not deliver".into()),
            })
            .unwrap();
        c.worker = Some(Worker { jobs, results });
        c.poll();
        assert_cleanup_blocks(&mut c, &recording);
        child.terminate();
        c.cancel();
        await_single_cleanup_check(&mut c);
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(c.transcript.is_empty());
        c.cancel();
        recording.assert_released();
    }
    #[test]
    fn cleanup_observation_result_cannot_release_a_different_owner_or_generation() {
        let mut c = transcribing();
        let recording = CleanupRecording::install(&mut c);
        let (child, release, thread) = dispatch_cleanup_control(&mut c, "error");
        release.send(()).unwrap();
        thread.join().unwrap();
        c.poll();
        let original = c.active.as_ref().unwrap().custody.clone();
        // Inject a stale observation receipt; even true cannot clear another
        // owner, an unresolved owner, or a mismatched generation.
        for mismatch in ["pending", "owner", "generation"] {
            let (sender, receiver) = mpsc::sync_channel(1);
            c.cleanup.as_mut().unwrap().observation = Some(receiver);
            match mismatch {
                "owner" => c.active.as_mut().unwrap().custody = Custody::default(),
                "generation" => {
                    c.active.as_mut().unwrap().generation += 1;
                }
                _ => {}
            }
            sender.send(true).unwrap();
            c.poll();
            assert!(c.cleanup.is_some() && c.active.is_some() && c.busy());
            c.active.as_mut().unwrap().custody = original.clone();
            c.active.as_mut().unwrap().generation = c.cleanup.as_ref().unwrap().generation;
            recording.assert_retained();
        }
        child.terminate();
        assert!(child.custody.observe_once()); // Explicit terminal evidence for this owner.
        let (sender, receiver) = mpsc::sync_channel(1);
        c.cleanup.as_mut().unwrap().observation = Some(receiver);
        c.active.as_mut().unwrap().generation += 1;
        sender.send(true).unwrap();
        c.poll();
        assert!(c.cleanup.is_some() && c.active.is_some() && c.busy());
        recording.assert_retained();
        c.active.as_mut().unwrap().generation = c.cleanup.as_ref().unwrap().generation;
        c.cancel();
        await_single_cleanup_check(&mut c);
        c.cancel();
        recording.assert_released();
    }
}
