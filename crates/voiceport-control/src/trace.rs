//! Content-free stages shared by App producers and offline diagnostic readers.
use crate::{CaptureSummary, DeliveryReceipt, DictationBlockReason, TranscriptionState};
use serde::{Deserialize, Serialize};

pub use uuid::Uuid as TraceId;

#[cfg(unix)]
mod journal;
#[cfg(unix)]
pub use journal::{Journal, Trace};

pub const SCHEMA: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Shortcut,
    Menu,
    Window,
    Pinned,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStage {
    Permission,
    Opening,
    InputNode,
    Starting,
    FirstFrame,
    Recording,
    CheckingInput,
    Recovering,
    Stopping,
    Releasing,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFailure {
    Timeout,
    Failed,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemErrorDomain {
    #[serde(rename = "NSOSStatusErrorDomain")]
    OsStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemError {
    pub domain: SystemErrorDomain,
    pub code: isize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureEvent {
    Failure,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRecord {
    pub event: CaptureEvent,
    pub origin: Origin,
    pub stage: CaptureStage,
    pub lane_held: bool,
    pub outcome: CaptureFailure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_error: Option<SystemError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Failed,
    Cancelled,
    Retained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Final,
    Incomplete,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyKind {
    Final,
    Incomplete,
    Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMethod {
    Accessibility,
    KeyboardFinal,
    ClipboardFinal,
    Terminal,
    Unknown,
}

/// Record a guard's observation. It may explain why writing stopped even
/// when the initiating cause of that observation remains unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryGuard {
    MainThread,
    Accessibility,
    SecureInput,
    Application,
    FocusUnknown,
    FocusRead,
    FocusReadCannotComplete,
    FocusApplicationChanged,
    MenuRestoreExpired,
    FocusElementChanged,
    AcceptanceTarget,
    AcceptanceEmpty,
    Role,
    Sensitive,
    Disabled,
    Writable,
    Content,
    Selection,
    Ownership,
    Readback,
    Write,
    Monitor,
    UserInput,
    Revision,
    Event,
    Menu,
    Clipboard,
    ClipboardChanged,
    Modifiers,
    PasteRequest,
    Ended,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryCheck {
    TargetCapture,
    MenuFocusRestore,
    PreWrite,
    Readiness,
    Submission,
    Readback,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryObservation {
    pub receipt: DeliveryReceipt,
    pub method: Option<DeliveryMethod>,
    pub guard: Option<DeliveryGuard>,
    pub check: Option<DeliveryCheck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Triggered {
        origin: Origin,
        automatic: bool,
        unix_ms: Option<u64>,
    },
    StopRequested,
    CancelRequested,
    CaptureStarted,
    CaptureSealed {
        outcome: Outcome,
        summary: Option<CaptureSummary>,
        first_frame_ms: Option<u64>,
    },
    TranscriptionStarted,
    RetryRequested {
        incomplete: bool,
    },
    RecoveryAvailable {
        incomplete: bool,
    },
    Transcription {
        state: TranscriptionState,
        reason: Option<DictationBlockReason>,
        duration_ms: Option<u64>,
    },
    ResultReady {
        kind: ResultKind,
    },
    DeliveryStarted,
    Delivery {
        #[serde(flatten)]
        observation: DeliveryObservation,
        settled: bool,
        duration_ms: Option<u64>,
    },
    Copied {
        kind: CopyKind,
        outcome: Outcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Evidence {
    Operation(Event),
    Capture(CaptureRecord),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: u8,
    pub attempt: TraceId,
    pub generation: u64,
    pub elapsed_ms: u64,
    #[serde(flatten)]
    pub evidence: Evidence,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub trace_id: TraceId,
    pub trigger_retained: bool,
    pub events: Vec<Record>,
}
