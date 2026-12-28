//! Operations diagnostics for file transcription, source tests, microphone
//! level tests, manual text copies and the Windows adapter. Records contain
//! fixed codes, routes, counts, durations and IDs only; never transcript,
//! clipboard, input field, file name, source label or device text.
pub use super::TraceId;
use super::TranscriptionFailure;
use crate::Response;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const SCHEMA: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    FileTranscription,
    SourceTest,
    MicrophoneTest,
    ManualCopy,
    WindowsDictation,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FileTranscription => "file_transcription",
            Self::SourceTest => "source_test",
            Self::MicrophoneTest => "microphone_test",
            Self::ManualCopy => "manual_copy",
            Self::WindowsDictation => "windows_dictation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Preparing,
    Working,
    Exporting,
    Ready,
    Waiting,
    Recording,
    Transcribing,
    Stopping,
    Opening,
    Admitting,
    CheckingInput,
    Revalidated,
    Queued,
    Probing,
    CleanupPending,
    Cancelling,
    Recovering,
    Recovered,
    Retrying,
    Closed,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Working => "working",
            Self::Exporting => "exporting",
            Self::Ready => "ready",
            Self::Waiting => "waiting",
            Self::Recording => "recording",
            Self::Transcribing => "transcribing",
            Self::Stopping => "stopping",
            Self::Opening => "opening",
            Self::Admitting => "admitting",
            Self::CheckingInput => "checking_input",
            Self::Revalidated => "revalidated",
            Self::Queued => "queued",
            Self::Probing => "probing",
            Self::CleanupPending => "cleanup_pending",
            Self::Cancelling => "cancelling",
            Self::Recovering => "recovering",
            Self::Recovered => "recovered",
            Self::Retrying => "retrying",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    CleanupPending,
    Retained,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::CleanupPending => "cleanup_pending",
            Self::Retained => "retained",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Busy,
    NotFound,
    SourceUnavailable,
    InvalidAudio,
    InvalidFile,
    AudioTooLarge,
    FileChanged,
    FileReadError,
    Cancelled,
    TranscriptionError,
    EmptyTranscript,
    CleanupPending,
    ConfirmationRequired,
    SourceChanged,
    UnsupportedSource,
    UnsupportedLanguage,
    TranscriptTooLarge,
    InvalidState,
    NoSpeech,
    InvalidConfig,
    UnsupportedFormat,
    ExportError,
    MissingTimestamps,
    ProbeFailed,
    SourceMissing,
    SourcePinFailed,
    ThreadStartFailed,
    ThreadPanicked,
    Timeout,
    PermissionDenied,
    Disconnected,
    Reconfigured,
    EngineStopped,
    FormatChanged,
    InputUnverified,
    InputUnavailable,
    WorkerEnded,
    StartFailed,
    ClipboardUnavailable,
    CaptureBusy,
    CaptureStart,
    CaptureUnavailable,
    CaptureExhausted,
    CaptureClosed,
    CaptureOpen,
    CaptureFormat,
    CapturePrepare,
    CaptureRead,
    CaptureInvalidEvent,
    CaptureOverflow,
    CaptureWrite,
    CaptureEmpty,
    CaptureStop,
    CaptureReset,
    CaptureUnprepare,
    CaptureClose,
    CaptureFinalize,
    CaptureCleanup,
    CaptureRecoveryRequired,
    CaptureInterrupted,
    RefusedBusy,
    RefusedClosed,
    RefusedExhausted,
    RefusedNotRetryable,
    ResultTooLarge,
    TranscriptionFailed,
    UserCancelled,
    Shutdown,
    Ignored,
    Unknown,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::NotFound => "not_found",
            Self::SourceUnavailable => "source_unavailable",
            Self::InvalidAudio => "invalid_audio",
            Self::InvalidFile => "invalid_file",
            Self::AudioTooLarge => "audio_too_large",
            Self::FileChanged => "file_changed",
            Self::FileReadError => "file_read_error",
            Self::Cancelled => "cancelled",
            Self::TranscriptionError => "transcription_error",
            Self::EmptyTranscript => "empty_transcript",
            Self::CleanupPending => "cleanup_pending",
            Self::ConfirmationRequired => "confirmation_required",
            Self::SourceChanged => "source_changed",
            Self::UnsupportedSource => "unsupported_source",
            Self::UnsupportedLanguage => "unsupported_language",
            Self::TranscriptTooLarge => "transcript_too_large",
            Self::InvalidState => "invalid_state",
            Self::NoSpeech => "no_speech",
            Self::InvalidConfig => "invalid_config",
            Self::UnsupportedFormat => "unsupported_format",
            Self::ExportError => "export_error",
            Self::MissingTimestamps => "missing_timestamps",
            Self::ProbeFailed => "probe_failed",
            Self::SourceMissing => "source_missing",
            Self::SourcePinFailed => "source_pin_failed",
            Self::ThreadStartFailed => "thread_start_failed",
            Self::ThreadPanicked => "thread_panicked",
            Self::Timeout => "timeout",
            Self::PermissionDenied => "permission_denied",
            Self::Disconnected => "disconnected",
            Self::Reconfigured => "reconfigured",
            Self::EngineStopped => "engine_stopped",
            Self::FormatChanged => "format_changed",
            Self::InputUnverified => "input_unverified",
            Self::InputUnavailable => "input_unavailable",
            Self::WorkerEnded => "worker_ended",
            Self::StartFailed => "start_failed",
            Self::ClipboardUnavailable => "clipboard_unavailable",
            Self::CaptureBusy => "capture_busy",
            Self::CaptureStart => "capture_start",
            Self::CaptureUnavailable => "capture_unavailable",
            Self::CaptureExhausted => "capture_exhausted",
            Self::CaptureClosed => "capture_closed",
            Self::CaptureOpen => "capture_open",
            Self::CaptureFormat => "capture_format",
            Self::CapturePrepare => "capture_prepare",
            Self::CaptureRead => "capture_read",
            Self::CaptureInvalidEvent => "capture_invalid_event",
            Self::CaptureOverflow => "capture_overflow",
            Self::CaptureWrite => "capture_write",
            Self::CaptureEmpty => "capture_empty",
            Self::CaptureStop => "capture_stop",
            Self::CaptureReset => "capture_reset",
            Self::CaptureUnprepare => "capture_unprepare",
            Self::CaptureClose => "capture_close",
            Self::CaptureFinalize => "capture_finalize",
            Self::CaptureCleanup => "capture_cleanup",
            Self::CaptureRecoveryRequired => "capture_recovery_required",
            Self::CaptureInterrupted => "capture_interrupted",
            Self::RefusedBusy => "refused_busy",
            Self::RefusedClosed => "refused_closed",
            Self::RefusedExhausted => "refused_exhausted",
            Self::RefusedNotRetryable => "refused_not_retryable",
            Self::ResultTooLarge => "result_too_large",
            Self::TranscriptionFailed => "transcription_failed",
            Self::UserCancelled => "user_cancelled",
            Self::Shutdown => "shutdown",
            Self::Ignored => "ignored",
            Self::Unknown => "unknown",
        }
    }
}

/// Fixed routing labels. Never store a source ID, plugin name, origin URL or
/// file name here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    OnDevice,
    #[serde(rename = "chatgpt")]
    ChatGpt,
    HttpLoopback,
    HttpRemote,
    ExternalProgram,
    LocalSource,
    PluginHttp,
    PluginJsonl,
    MissingSource,
    WindowsDesktop,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnDevice => "on_device",
            Self::ChatGpt => "chatgpt",
            Self::HttpLoopback => "http_loopback",
            Self::HttpRemote => "http_remote",
            Self::ExternalProgram => "external_program",
            Self::LocalSource => "local_source",
            Self::PluginHttp => "plugin_http",
            Self::PluginJsonl => "plugin_jsonl",
            Self::MissingSource => "missing_source",
            Self::WindowsDesktop => "windows_desktop",
        }
    }
}

/// Fixed origin of a manual text copy. The selected range itself is never read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyRoute {
    DictationPage,
    RecentDictation,
    FileTranscription,
    QuickHistory,
    QuickRecovery,
    WindowsTray,
}

impl CopyRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DictationPage => "dictation_page",
            Self::RecentDictation => "recent_dictation",
            Self::FileTranscription => "file_transcription",
            Self::QuickHistory => "quick_history",
            Self::QuickRecovery => "quick_recovery",
            Self::WindowsTray => "windows_tray",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub timed_out: u32,
    pub cancelled: u32,
    pub cleanup_pending: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<Route>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unix_ms: Option<u64>,
    },
    Stage {
        stage: Stage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probe_index: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<Route>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
    },
    Finished {
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<Stage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        counts: Option<Counts>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<super::TranscriptionFailure>,
    },
    Export {
        batch: bool,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
    },
    Probe {
        route: Route,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probe_index: Option<u32>,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<TranscriptionFailure>,
    },
    Copy {
        route: CopyRoute,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<TraceId>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Record {
    pub schema: u8,
    pub trace_id: TraceId,
    pub operation: Operation,
    pub elapsed_ms: u64,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub trace_id: TraceId,
    pub start_retained: bool,
    pub events: Vec<Record>,
}

#[derive(Clone)]
pub struct Journal(super::Journal);

impl Journal {
    pub fn for_socket(socket: &Path) -> Self {
        Self(super::Journal::for_kind(socket, ".operations"))
    }

    /// Isolate tests and fixtures without reading or writing the user's App data.
    pub fn for_socket_in(socket: &Path, root: &Path) -> Self {
        Self(super::Journal::for_kind_in(socket, ".operations", root))
    }

    /// The single Windows desktop instance under LOCALAPPDATA.
    #[cfg(windows)]
    pub fn for_default() -> Self {
        Self(super::Journal::for_default_kind(".operations"))
    }

    pub fn lock_path(&self) -> &Path {
        self.0.lock_path()
    }

    pub fn current_path(&self) -> &Path {
        self.0.current_path()
    }

    pub fn directory(&self) -> &Path {
        self.0.directory()
    }

    pub fn records(&self) -> Result<Vec<Record>, Response> {
        match self.0.rows(|row: &Record| row.schema == SCHEMA) {
            Ok(rows) => Ok(rows),
            Err(error) if error.error.as_ref().is_some_and(|e| e.code == "not_found") => {
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    pub fn query(&self, id: TraceId) -> Result<Report, Response> {
        let events = self
            .0
            .rows(|row: &Record| row.schema == SCHEMA && row.trace_id == id)?;
        Ok(Report {
            trace_id: id,
            start_retained: events
                .iter()
                .any(|row| matches!(row.event, Event::Started { .. })),
            events,
        })
    }
}

fn now_unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

struct Inner {
    id: TraceId,
    operation: Operation,
    started: Instant,
    journal: Option<Journal>,
    write_failed: AtomicBool,
    writer: Mutex<()>,
}

/// Bind to the operation before work starts. A missing journal never disables
/// the operation; it only marks `write_failed`.
#[derive(Clone)]
pub struct Trace {
    inner: Arc<Inner>,
}

impl Trace {
    fn new(journal: Option<Journal>, operation: Operation) -> Self {
        Self {
            inner: Arc::new(Inner {
                id: TraceId::new_v4(),
                operation,
                started: Instant::now(),
                write_failed: AtomicBool::new(journal.is_none()),
                journal,
                writer: Mutex::default(),
            }),
        }
    }

    pub fn start(
        journal: Option<Journal>,
        operation: Operation,
        route: Option<Route>,
        count: Option<u32>,
    ) -> Self {
        let trace = Self::new(journal, operation);
        trace.record(Event::Started {
            route,
            count,
            unix_ms: now_unix_ms(),
        });
        trace
    }

    /// A single explicit manual copy attempt with its own Trace ID.
    pub fn copy(journal: Option<Journal>, route: CopyRoute, source: Option<TraceId>) -> Self {
        let trace = Self::start(journal, Operation::ManualCopy, None, None);
        trace.copied(route, Outcome::Completed, None, source);
        trace
    }

    pub fn id(&self) -> TraceId {
        self.inner.id
    }

    pub fn operation(&self) -> Operation {
        self.inner.operation
    }

    pub fn write_failed(&self) -> bool {
        self.inner.write_failed.load(Ordering::Relaxed)
    }

    pub fn record(&self, event: Event) {
        let Some(journal) = &self.inner.journal else {
            self.inner.write_failed.store(true, Ordering::Relaxed);
            return;
        };
        let Ok(_writer) = self.inner.writer.lock() else {
            self.inner.write_failed.store(true, Ordering::Relaxed);
            return;
        };
        let record = Record {
            schema: SCHEMA,
            trace_id: self.inner.id,
            operation: self.inner.operation,
            elapsed_ms: self.inner.started.elapsed().as_millis() as u64,
            event,
        };
        if journal.0.append(record).is_err() {
            self.inner.write_failed.store(true, Ordering::Relaxed);
        }
    }

    pub fn stage(&self, stage: Stage, route: Option<Route>, count: Option<u32>) {
        self.record(Event::Stage {
            probe_index: None,
            stage,
            route,
            count,
            reason: None,
        });
    }

    pub fn stage_reason(
        &self,
        stage: Stage,
        route: Option<Route>,
        count: Option<u32>,
        reason: Option<Reason>,
    ) {
        self.record(Event::Stage {
            probe_index: None,
            stage,
            route,
            count,
            reason,
        });
    }

    pub fn finished(
        &self,
        outcome: Outcome,
        stage: Option<Stage>,
        reason: Option<Reason>,
        counts: Option<Counts>,
    ) {
        self.record(Event::Finished {
            outcome,
            stage,
            reason,
            counts,
            failure: None,
        });
    }

    pub fn exported(&self, batch: bool, outcome: Outcome, reason: Option<Reason>) {
        self.record(Event::Export {
            batch,
            outcome,
            reason,
        });
    }

    pub fn copied(
        &self,
        route: CopyRoute,
        outcome: Outcome,
        reason: Option<Reason>,
        source: Option<TraceId>,
    ) {
        self.record(Event::Copy {
            route,
            outcome,
            reason,
            source,
        });
    }
}

/// Map only known App error codes to fixed reason codes.
pub fn file_error_reason(code: &str) -> Reason {
    match code {
        "busy" => Reason::Busy,
        "not_found" => Reason::NotFound,
        "source_unavailable" => Reason::SourceUnavailable,
        "invalid_audio" => Reason::InvalidAudio,
        "invalid_file" => Reason::InvalidFile,
        "audio_too_large" => Reason::AudioTooLarge,
        "file_changed" => Reason::FileChanged,
        "file_read_error" => Reason::FileReadError,
        "cancelled" => Reason::Cancelled,
        "transcription_error" => Reason::TranscriptionError,
        "empty_transcript" => Reason::EmptyTranscript,
        "cleanup_pending" => Reason::CleanupPending,
        "confirmation_required" => Reason::ConfirmationRequired,
        "source_changed" => Reason::SourceChanged,
        "unsupported_source" => Reason::UnsupportedSource,
        "unsupported_language" => Reason::UnsupportedLanguage,
        "transcript_too_large" => Reason::TranscriptTooLarge,
        "invalid_state" => Reason::InvalidState,
        "no_speech" => Reason::NoSpeech,
        "invalid_config" => Reason::InvalidConfig,
        "unsupported_format" => Reason::UnsupportedFormat,
        "export_error" => Reason::ExportError,
        "missing_timestamps" => Reason::MissingTimestamps,
        _ => Reason::Unknown,
    }
}

#[cfg(test)]
mod tests;
