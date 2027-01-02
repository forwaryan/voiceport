//! UI action state independent of Win32.
use crate::{
    Controller, Job, Outcome, Phase, Recording, Refused,
    capture::{
        self,
        owner::{CaptureOwner, Factory, Status},
    },
    executor::{Executor, FailureKind},
};
use voiceport_control::trace::operations::{
    self, CopyRoute, Operation as OperationKind, Outcome as OperationOutcome,
    Reason as OperationReason, Route as OperationRoute, Stage as OperationStage,
};
#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Action {
    Start = 1,
    Stop = 2,
    Cancel = 3,
    Copy = 4,
    Retry = 5,
    Exit = 6,
    Poll = 7,
    RecoverCapture = 9,
    ToggleCapture = 10,
}
impl Action {
    pub(crate) fn queued(self, bits: u32) -> bool {
        bits & (1 << self as u32) != 0
    }
}
/// Coarse presentation stage derived from existing action state for the native
/// quick panel and dictation overlay. Never persisted; Trace remains authoritative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Idle,
    Opening,
    Recording,
    Finishing,
    Transcribing,
    Result,
    Failed,
    Stopping,
    CaptureFailed,
    Unavailable,
}

type StartCapture = Box<dyn Fn(&mut CaptureOwner) -> capture::Result<u64> + Send + Sync>;

struct Capture {
    owner: CaptureOwner,
    start: StartCapture,
    generation: Option<u64>,
    stop_requested: bool,
    start_error: Option<capture::Error>,
}
pub trait ManualClipboard {
    fn copy(&mut self, text: &str) -> Result<(), String>;
}
pub struct Actions {
    controller: Controller,
    result: Option<String>,
    pub status: String,
    closing: bool,
    executor: Option<Executor>,
    capture: Option<Capture>,
    trace_journal: Option<operations::Journal>,
    trace: Option<operations::Trace>,
    trace_finished: bool,
    last_trace_id: Option<operations::TraceId>,
    last_capture_status: Option<Status>,
    recovering: bool,
    failure: Option<FailureKind>,
}
impl Default for Actions {
    fn default() -> Self {
        Self {
            controller: Controller::default(),
            result: None,
            status: "Recording unavailable; automatic paste disabled".into(),
            closing: false,
            executor: None,
            capture: None,
            trace_journal: None,
            trace: None,
            trace_finished: false,
            last_trace_id: None,
            last_capture_status: None,
            recovering: false,
            failure: None,
        }
    }
}
/// UI-only Chinese hint for a transcription failure. Never logged or persisted.
fn failure_hint(kind: FailureKind) -> &'static str {
    use FailureKind::*;
    match kind {
        SignInRequired => "未找到 ChatGPT 登录，请先运行 codex login",
        InvalidCredentials => {
            "当前不是 ChatGPT 文件登录（如 API Key 模式），请运行 codex login 重新登录"
        }
        ExpiredCredentials => "Codex 登录已到期，请重新登录后重试",
        Service(401) => "转写服务认证失败（401），请重新登录 Codex",
        Service(403) => "账号或服务拒绝了转写（403），请确认听写权限",
        Service(429) => "转写请求受限（429），请稍后重试",
        Service(_) => "转写服务返回异常，请稍后重试",
        InvalidResponse => "转写服务响应异常，请稍后重试",
        EmptyTranscript => "没有识别到文字，请确认麦克风和录音内容",
        InvalidAudio => "录音文件无法识别，请重新录音",
        AudioTooLarge => "录音文件过大，请缩短录音后重试",
        InvalidLanguage => "识别语言设置无效",
        Network => "无法连接转写服务，请检查网络或系统代理",
        TimedOut => "转写请求超时，请重试",
        Cancelled => "转写已取消",
        ResultTooLarge => "转写结果过长，无法显示",
        Other => "录音已保留，可点击重试转写",
    }
}
fn capture_reason(error: capture::Error) -> OperationReason {
    use capture::Error::*;
    match error {
        Unsupported => OperationReason::UnsupportedFormat,
        Busy => OperationReason::CaptureBusy,
        Exhausted => OperationReason::CaptureExhausted,
        Closed => OperationReason::CaptureClosed,
        Open => OperationReason::CaptureOpen,
        Format => OperationReason::CaptureFormat,
        Prepare => OperationReason::CapturePrepare,
        Start => OperationReason::CaptureStart,
        Read => OperationReason::CaptureRead,
        InvalidEvent => OperationReason::CaptureInvalidEvent,
        Overflow => OperationReason::CaptureOverflow,
        Write => OperationReason::CaptureWrite,
        Empty => OperationReason::CaptureEmpty,
        Stop => OperationReason::CaptureStop,
        Reset => OperationReason::CaptureReset,
        Unprepare => OperationReason::CaptureUnprepare,
        Close => OperationReason::CaptureClose,
        Finalize => OperationReason::CaptureFinalize,
        Cleanup => OperationReason::CaptureCleanup,
    }
}
fn refused_reason(error: Refused) -> OperationReason {
    match error {
        Refused::Busy => OperationReason::RefusedBusy,
        Refused::Closed => OperationReason::RefusedClosed,
        Refused::Exhausted => OperationReason::RefusedExhausted,
        Refused::NotRetryable => OperationReason::RefusedNotRetryable,
    }
}
impl Actions {
    pub fn bind_operations(&mut self, journal: operations::Journal) {
        self.trace_journal = Some(journal);
    }
    pub fn trace_id(&self) -> Option<operations::TraceId> {
        self.last_trace_id
    }
    fn start_operation_trace(&mut self) {
        let trace = operations::Trace::start(
            self.trace_journal.clone(),
            OperationKind::WindowsDictation,
            Some(OperationRoute::WindowsDesktop),
            None,
        );
        self.last_trace_id = Some(trace.id());
        self.trace = Some(trace);
        self.trace_finished = false;
    }
    fn ensure_trace(&mut self) {
        if self.trace.is_none() || self.trace_finished {
            self.start_operation_trace();
        }
    }
    fn trace_stage(&self, stage: OperationStage) {
        if let Some(trace) = &self.trace {
            trace.stage(stage, None, None);
        }
    }
    fn trace_stage_reason(&self, stage: OperationStage, reason: OperationReason) {
        if let Some(trace) = &self.trace {
            trace.stage_reason(stage, None, None, Some(reason));
        }
    }
    fn finish_trace(&mut self, outcome: OperationOutcome, reason: Option<OperationReason>) {
        if !self.trace_finished {
            if let Some(trace) = &self.trace {
                trace.finished(outcome, None, reason, None);
            }
            self.trace_finished = true;
        }
    }
    pub fn with_executor(executor: Executor) -> Self {
        Self {
            executor: Some(executor),
            ..Self::default()
        }
    }
    pub fn with_capture<F: Factory>(
        executor: Executor,
        factory: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self {
        Self {
            capture: Some(Capture {
                owner: CaptureOwner::default(),
                start: Box::new(move |owner| owner.start(factory())),
                generation: None,
                stop_requested: false,
                start_error: None,
            }),
            status: "Ready to record; results are copied manually".into(),
            ..Self::with_executor(executor)
        }
    }
    fn capture_status(&self) -> Status {
        self.capture
            .as_ref()
            .map_or(Status::Idle, |capture| capture.owner.poll())
    }
    fn capture_idle(&self) -> bool {
        matches!(self.capture_status(), Status::Idle | Status::Stopped)
    }
    pub fn can_start(&self) -> bool {
        !self.closing
            && self
                .capture
                .as_ref()
                .is_some_and(|capture| capture.start_error.is_none())
            && self.capture_idle()
            && matches!(self.controller.phase(), Phase::Idle | Phase::Ready)
            && self.executor.as_ref().is_some_and(Executor::idle)
    }
    pub fn can_stop(&self) -> bool {
        !self.closing
            && self.capture.as_ref().is_some_and(|capture| {
                capture.generation.is_some()
                    && !capture.stop_requested
                    && matches!(capture.owner.poll(), Status::Starting | Status::Running)
            })
    }
    pub fn can_recover_capture(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            (!self.closing && capture.start_error == Some(capture::Error::Start))
                || capture.owner.poll() == Status::RecoveryRequired
        })
    }
    fn start_capture(&mut self) {
        if !self.can_start() {
            return;
        }
        self.start_operation_trace();
        self.trace_stage(OperationStage::Opening);
        self.recovering = false;
        self.last_capture_status = None;
        let started = {
            let capture = self.capture.as_mut().unwrap();
            (capture.start)(&mut capture.owner)
        };
        match started {
            Ok(generation) => {
                let capture = self.capture.as_mut().unwrap();
                capture.generation = Some(generation);
                capture.stop_requested = false;
                self.result = None;
                self.failure = None;
                self.status = "Starting microphone".into();
            }
            Err(error) => {
                {
                    let capture = self.capture.as_mut().unwrap();
                    capture.start_error = (error != capture::Error::Busy).then_some(error);
                }
                self.finish_trace(OperationOutcome::Failed, Some(capture_reason(error)));
                self.status = if error == capture::Error::Start {
                    "Capture could not start; recover capture to try again".into()
                } else {
                    error.to_string()
                };
            }
        }
    }
    fn stop_capture(&mut self) {
        if !self.can_stop() {
            return;
        }
        let capture = self.capture.as_mut().unwrap();
        capture.stop_requested = true;
        capture.owner.stop();
        self.status = "Finishing recording".into();
    }
    fn recover_capture(&mut self) {
        self.recover_capture_with(CaptureOwner::recover_infrastructure);
    }
    fn recover_capture_with(
        &mut self,
        recover_infrastructure: impl FnOnce() -> capture::Result<()>,
    ) {
        if !self.can_recover_capture() {
            return;
        }
        let infrastructure = self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.start_error == Some(capture::Error::Start));
        if infrastructure {
            if recover_infrastructure().is_ok() {
                if let Some(capture) = &mut self.capture {
                    capture.start_error = None;
                }
                self.status = "Ready to try recording again".into();
                self.start_operation_trace();
                self.trace_stage(OperationStage::Recovering);
                self.finish_trace(OperationOutcome::Completed, None);
            }
        } else if self
            .capture
            .as_mut()
            .is_some_and(|capture| capture.owner.recover().is_ok())
        {
            self.status = "Recovering microphone release".into();
            self.recovering = true;
            if self.trace_finished {
                self.start_operation_trace();
            }
            self.trace_stage(OperationStage::Recovering);
        }
    }
    fn drain_capture(&mut self, snapshot: Status) {
        if self.capture.is_none() {
            return;
        }
        match snapshot {
            Status::RecoveryRequired => {
                self.status = "Microphone release failed; select Recover capture".into()
            }
            Status::Interrupted | Status::Unavailable => {
                self.status = "Microphone release could not be confirmed".into()
            }
            _ => {}
        }
        if self.last_capture_status != Some(snapshot) {
            self.last_capture_status = Some(snapshot);
            match snapshot {
                Status::Running
                    if !self
                        .capture
                        .as_ref()
                        .is_some_and(|capture| capture.stop_requested) =>
                {
                    self.trace_stage(OperationStage::Recording);
                }
                Status::Stopping | Status::Joining => {
                    self.trace_stage(OperationStage::Stopping);
                }
                Status::RecoveryRequired => {
                    self.trace_stage_reason(
                        OperationStage::CleanupPending,
                        OperationReason::CaptureRecoveryRequired,
                    );
                }
                Status::Interrupted => {
                    self.trace_stage_reason(
                        OperationStage::CleanupPending,
                        OperationReason::CaptureInterrupted,
                    );
                }
                Status::Unavailable => {
                    self.trace_stage_reason(
                        OperationStage::CleanupPending,
                        OperationReason::CaptureUnavailable,
                    );
                }
                _ => {}
            }
        }
        if self.recovering && matches!(snapshot, Status::Idle | Status::Stopped | Status::Ready) {
            self.recovering = false;
            self.trace_stage(OperationStage::Recovered);
        }
        let Some(generation) = self.capture.as_ref().and_then(|capture| capture.generation) else {
            return;
        };
        match snapshot {
            Status::Running
                if !self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.stop_requested) =>
            {
                self.status = "Recording".into();
            }
            Status::Stopping | Status::Joining => self.status = "Finishing recording".into(),
            Status::Ready => {
                let answer = self
                    .capture
                    .as_mut()
                    .and_then(|capture| capture.owner.take_result(generation));
                let Some(answer) = answer else {
                    return;
                };
                if let Some(capture) = &mut self.capture {
                    capture.generation = None;
                }
                match answer {
                    Ok(recording) => match self.admit(recording) {
                        Ok(job) => self.enqueue(job),
                        Err(error) => {
                            self.status = format!("Recording could not be submitted ({error:?})");
                            self.finish_trace(
                                OperationOutcome::Failed,
                                Some(refused_reason(error)),
                            );
                        }
                    },
                    Err(error) => {
                        self.status = error.to_string();
                        self.finish_trace(OperationOutcome::Failed, Some(capture_reason(error)));
                    }
                }
            }
            _ => {}
        }
    }
    pub fn submit_finalized(&mut self, r: Recording) -> Result<(), Refused> {
        if self.executor.as_ref().is_none_or(|e| !e.idle()) {
            return Err(Refused::Busy);
        }
        let job = self.admit_finalized(r)?;
        self.enqueue(job);
        Ok(())
    }
    fn enqueue(&mut self, job: Job) {
        self.failure = None;
        let submitted = match &mut self.executor {
            Some(executor) => executor.submit(job),
            None => Err(job),
        };
        match submitted {
            Ok(()) => {
                self.trace_stage(OperationStage::Transcribing);
                self.status = "Transcribing".into();
            }
            Err(job) => self.complete(job, Err(())),
        }
    }
    fn drain(&mut self) {
        if let Some(done) = self.executor.as_mut().and_then(|e| e.poll()) {
            self.complete_with(done.0, done.1.map_err(|failure| failure.0));
        }
    }
    pub fn can_retry(&self) -> bool {
        !self.closing
            && self.capture_idle()
            && self.controller.phase() == Phase::Failed
            && self.executor.as_ref().is_some_and(Executor::idle)
    }

    pub fn admit_finalized(&mut self, r: Recording) -> Result<Job, Refused> {
        if !self.closing && !self.capture_idle() {
            return Err(Refused::Busy);
        }
        self.admit(r)
    }
    fn admit(&mut self, r: Recording) -> Result<Job, Refused> {
        self.ensure_trace();
        let job = match self.controller.start(r) {
            Ok(job) => job,
            Err(error) => {
                self.finish_trace(OperationOutcome::Failed, Some(refused_reason(error)));
                return Err(error);
            }
        };
        self.trace_stage(OperationStage::Queued);
        self.result = None;
        self.status = "Queued".into();
        Ok(job)
    }
    pub fn complete(&mut self, job: Job, result: Result<String, ()>) {
        self.complete_with(job, result.map_err(|_| FailureKind::Other));
    }
    pub fn complete_with(&mut self, job: Job, result: Result<String, FailureKind>) {
        let failure = result.as_ref().err().copied();
        match self.controller.complete(job, result.map_err(|_| ())) {
            Outcome::Result { text, .. } => {
                self.failure = None;
                if text.len() <= 1_000_000 {
                    self.trace_stage(OperationStage::Ready);
                    self.finish_trace(OperationOutcome::Completed, None);
                    self.result = Some(text);
                    self.status = "Result available for manual copy".into();
                } else {
                    self.finish_trace(
                        OperationOutcome::Failed,
                        Some(OperationReason::ResultTooLarge),
                    );
                    self.result = None;
                    self.failure = Some(FailureKind::ResultTooLarge);
                    self.status = "Result too large".into();
                }
            }
            Outcome::Failed => {
                self.finish_trace(
                    OperationOutcome::Failed,
                    Some(OperationReason::TranscriptionFailed),
                );
                self.result = None;
                self.failure = Some(failure.unwrap_or_default());
                self.status = "Transcription failed; recording retained".into();
            }
            Outcome::Ignored => {}
        }
    }
    /// UI-only explanation of the latest failed transcription, if any.
    pub fn failure_hint(&self) -> Option<&'static str> {
        if self.closing {
            return None;
        }
        match self.controller.phase() {
            Phase::Failed => Some(failure_hint(self.failure.unwrap_or_default())),
            Phase::Ready if self.failure == Some(FailureKind::ResultTooLarge) => {
                Some(failure_hint(FailureKind::ResultTooLarge))
            }
            _ => None,
        }
    }
    /// Invalidation precedes result consumption, even if a timer or Stop was queued.
    pub fn dispatch(&mut self, bits: u32, sink: &mut impl ManualClipboard) -> bool {
        if Action::Exit.queued(bits) {
            return self.act(Action::Exit, sink);
        }
        if !self.closing && Action::Cancel.queued(bits) {
            return self.act(Action::Cancel, sink);
        }
        if Action::RecoverCapture.queued(bits) {
            self.act(Action::RecoverCapture, sink);
        }
        if self.closing {
            return self.act(Action::Poll, sink);
        }
        if let Some(action) = [Action::Stop, Action::ToggleCapture, Action::Start]
            .into_iter()
            .find(|action| action.queued(bits))
        {
            self.act(action, sink);
        }
        self.drain();
        for action in [Action::Copy, Action::Retry, Action::Poll] {
            if action.queued(bits) {
                self.act(action, sink);
            }
        }
        false
    }
    pub fn can_copy(&self) -> bool {
        !self.closing && self.controller.phase() == Phase::Ready && self.result.is_some()
    }
    /// Result text available for manual copy, if any.
    pub fn result_text(&self) -> Option<&str> {
        self.result.as_deref()
    }
    /// Read-only presentation stage for the native UI.
    pub fn stage(&self) -> Stage {
        if self.closing {
            return Stage::Stopping;
        }
        if self.capture.is_none() {
            return Stage::Unavailable;
        }
        let stop_requested = self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.stop_requested);
        match self.capture_status() {
            Status::Starting => return Stage::Opening,
            Status::Running if !stop_requested => return Stage::Recording,
            Status::Running | Status::Stopping | Status::Joining | Status::Ready => {
                return Stage::Finishing;
            }
            Status::RecoveryRequired | Status::Interrupted | Status::Unavailable => {
                return Stage::CaptureFailed;
            }
            Status::Idle | Status::Stopped => {}
        }
        match self.controller.phase() {
            Phase::Working => Stage::Transcribing,
            Phase::Ready => Stage::Result,
            Phase::Failed => Stage::Failed,
            Phase::Stopping => Stage::Stopping,
            _ => {
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.start_error.is_some())
                {
                    Stage::CaptureFailed
                } else {
                    Stage::Idle
                }
            }
        }
    }
    fn invalidate_capture(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.generation = None;
            if self.closing {
                capture.owner.exit();
            } else {
                capture.owner.cancel();
            }
        }
    }
    fn poll(&mut self) -> bool {
        self.drain();
        let capture_status = self.capture_status();
        self.drain_capture(capture_status);
        let capture_idle = matches!(capture_status, Status::Idle | Status::Stopped);
        if self.controller.phase() == Phase::Stopping || (self.closing && !capture_idle) {
            if capture_idle && self.controller.poll_stopped() {
                self.status = if self.capture.is_some() {
                    "Cancelled; microphone and service stopped"
                } else {
                    "Cancelled; service stopped"
                }
                .into();
                self.finish_trace(
                    OperationOutcome::Cancelled,
                    Some(if self.closing {
                        OperationReason::Shutdown
                    } else {
                        OperationReason::UserCancelled
                    }),
                );
            } else if !matches!(
                capture_status,
                Status::RecoveryRequired | Status::Interrupted | Status::Unavailable
            ) {
                self.status = if self.capture.is_some() {
                    "Waiting for microphone and service to stop"
                } else {
                    "Cancelled; waiting for service stop"
                }
                .into();
            }
        }
        self.closing && capture_idle && self.controller.phase() == Phase::Closed
    }
    /// True means confirmed idle shutdown; false keeps the message pump alive.
    pub fn act(&mut self, a: Action, sink: &mut impl ManualClipboard) -> bool {
        match a {
            Action::Start => self.start_capture(),
            Action::Stop => self.stop_capture(),
            Action::ToggleCapture => {
                if self.can_stop() {
                    self.stop_capture();
                } else {
                    self.start_capture();
                }
            }
            Action::RecoverCapture => self.recover_capture(),
            Action::Retry => {
                if self.can_retry()
                    && let Ok(job) = self.controller.retry()
                {
                    self.trace_stage(OperationStage::Retrying);
                    self.trace_finished = false;
                    self.trace_stage(OperationStage::Queued);
                    self.result = None;
                    self.status = "Retrying".into();
                    self.enqueue(job);
                }
            }
            Action::Copy => {
                if self.can_copy() {
                    let copied = sink.copy(self.result.as_deref().unwrap());
                    let (outcome, reason) = match copied {
                        Ok(()) => {
                            self.status = "Copied manually".into();
                            (OperationOutcome::Completed, None)
                        }
                        Err(_) => {
                            self.status = "Clipboard unavailable; result retained".into();
                            (
                                OperationOutcome::Failed,
                                Some(OperationReason::ClipboardUnavailable),
                            )
                        }
                    };
                    let trace = operations::Trace::start(
                        self.trace_journal.clone(),
                        OperationKind::ManualCopy,
                        None,
                        None,
                    );
                    trace.copied(CopyRoute::WindowsTray, outcome, reason, self.last_trace_id);
                }
            }
            Action::Cancel | Action::Exit => {
                self.closing |= matches!(a, Action::Exit);
                if !self.trace_finished {
                    self.trace_stage(OperationStage::Cancelling);
                }
                self.result = None;
                self.failure = None;
                self.invalidate_capture();
                if self.closing {
                    self.controller.shutdown();
                } else {
                    self.controller.cancel();
                }
                return self.poll();
            }
            Action::Poll => return self.poll(),
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Job,
        capture::owner::CaptureOwner,
        executor::{Executor, Service, ServiceFailure},
    };
    use std::sync::Arc;
    use voiceport_control::trace::{
        history,
        operations::{Event, Journal, Outcome as TraceOutcome, Reason, Stage},
    };
    struct NoopService;
    impl Service for NoopService {
        fn run(&self, _: &Job) -> Result<String, ServiceFailure> {
            Ok(String::new())
        }
    }
    struct NoopSink;
    impl ManualClipboard for NoopSink {
        fn copy(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }
    #[test]
    fn failed_start_stays_failed_and_recovery_uses_finished_trace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let journal =
            Journal::for_socket_in(&root.join("ipc/control.sock"), &root.join("diagnostics"));
        let mut ui = Actions::with_executor(Executor::new(Arc::new(NoopService)));
        ui.bind_operations(journal.clone());
        ui.capture = Some(Capture {
            owner: CaptureOwner::default(),
            start: Box::new(|_| Err(capture::Error::Start)),
            generation: None,
            stop_requested: false,
            start_error: None,
        });
        let mut sink = NoopSink;
        assert!(ui.can_start());
        assert!(!ui.act(Action::Start, &mut sink));
        let failed = ui.trace_id().unwrap();
        let report = journal.query(failed).unwrap();
        assert!(matches!(
            report.events.last().unwrap().event,
            Event::Finished {
                outcome: TraceOutcome::Failed,
                reason: Some(Reason::CaptureStart),
                ..
            }
        ));
        ui.recover_capture_with(|| Ok(()));
        let recovered = ui.trace_id().unwrap();
        assert_ne!(recovered, failed);
        let report = journal.query(failed).unwrap();
        assert!(matches!(
            report.events.last().unwrap().event,
            Event::Finished {
                outcome: TraceOutcome::Failed,
                reason: Some(Reason::CaptureStart),
                ..
            }
        ));
        let report = journal.query(recovered).unwrap();
        assert!(matches!(report.events[0].event, Event::Started { .. }));
        assert!(matches!(
            report.events[1].event,
            Event::Stage {
                stage: Stage::Recovering,
                ..
            }
        ));
        assert!(matches!(
            report.events[2].event,
            Event::Finished {
                outcome: TraceOutcome::Completed,
                ..
            }
        ));
        let entries = history::operations(&journal.records().unwrap());
        let old = entries
            .iter()
            .find(|entry| entry.trace_id == failed)
            .unwrap();
        assert!(old.failed);
        assert_eq!(old.reason, Some("capture_start"));
    }
}
