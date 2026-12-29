//! Content-free stages shared by App producers and offline diagnostic readers.
use crate::{CaptureSummary, DeliveryReceipt, DictationBlockReason, TranscriptionState};
use serde::{Deserialize, Serialize};

pub use uuid::Uuid as TraceId;

mod journal;
pub use journal::{Journal, Trace};
pub mod history;
pub mod operations;
pub mod update;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<CaptureProgress>,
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

/// Only fixed reasons and an HTTP status may leave the text processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum TextProcessingFailure {
    Http { http_status: u16 },
    Timeout,
    Transport,
    Refused,
    InvalidResponse,
    Credentials,
    InputLimit,
    CaptureUnconfirmed,
    Cancelled,
    Local,
}

/// Evidence from one transcription attempt. Only fixed labels and an HTTP
/// status can cross the journal boundary, even for third-party adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptionFailure {
    pub source: TranscriptionSource,
    pub stage: TranscriptionStage,
    pub reason: TranscriptionReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionSource {
    Chatgpt,
    HttpPlugin,
    JsonlPlugin,
    OnDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionStage {
    Dispatch,
    Preparation,
    Authentication,
    Connect,
    Request,
    Response,
    Recognition,
    Plugin,
    Cleanup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionReason {
    Connection,
    Timeout,
    Transport,
    Http,
    Authentication,
    InvalidResponse,
    Local,
    Unknown,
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

/// Classification at capture time. Never store a label, bundle, role or DOM value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTarget {
    Terminal,
    AmbiguousWebField,
    WebEditor,
    AppEditor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteBasis {
    TerminalLabel,
    TerminalLabelWebFieldClass,
    UnmarkedEmptyFinalOnly,
    UnmarkedNonempty,
    WebAncestor,
    AppRule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRoute {
    pub target: DeliveryTarget,
    pub basis: RouteBasis,
}

/// Comparison made by an existing guard. A divergent snapshot does not
/// establish how much the receiver accepted or what caused the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotComparison {
    Matched,
    Unchanged,
    SelectionChanged,
    TextMatchedSelectionDiffers,
    TextChanged,
    TextAndSelectionChanged,
    ShorterPrefix,
    PrefixMismatch,
    EchoLost,
}

/// Cumulative payload sizes for append-only or final keyboard delivery.
/// Confirmation counts only exact full-chunk readbacks. A terminal has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryProgress {
    pub expected_utf16: Option<usize>,
    pub submitted_utf16: usize,
    pub confirmed_utf16: Option<usize>,
    pub comparison: Option<SnapshotComparison>,
    /// Only for a nonempty strict prefix seen by the ownership guard.
    /// This is neither an acknowledgement nor a count of received units.
    pub observed_prefix_utf16: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryObservation {
    pub receipt: DeliveryReceipt,
    pub method: Option<DeliveryMethod>,
    pub guard: Option<DeliveryGuard>,
    pub check: Option<DeliveryCheck>,
    #[serde(default)]
    pub route: Option<DeliveryRoute>,
    #[serde(default)]
    pub progress: Option<DeliveryProgress>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSource {
    ShortcutRelease,
    ShortcutToggle,
    Space,
    Menu,
    UiToggle,
    Control,
    Limit,
    CaptureError,
    TranscriptionWorker,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayHideReason {
    Disabled,
    NoStage,
    FocusUnavailable,
    FocusGuard,
    NoPlacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardBinding {
    Field,
    WindowOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardCapture {
    pub binding: ClipboardBinding,
    pub wechat: bool,
    pub missing_focus_ax_status: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSelection {
    Preferred,
    Default,
    Fallback,
}

/// Only the last selected candidate of the initial capture, never a device ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureProgress {
    pub selection: CaptureSelection,
    pub selected_ms: u64,
    pub node_ready_ms: Option<u64>,
    pub engine_ready_ms: Option<u64>,
    pub attached_ms: Option<u64>,
    pub first_frame_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Triggered {
        origin: Origin,
        automatic: bool,
        unix_ms: Option<u64>,
    },
    StopRequested {
        #[serde(default)]
        source: StopSource,
    },
    OverlayHidden {
        reason: OverlayHideReason,
        recording: bool,
    },
    ClipboardTargetCaptured {
        #[serde(flatten)]
        capture: ClipboardCapture,
    },
    CancelRequested,
    CaptureStarted,
    CaptureProgress {
        #[serde(flatten)]
        progress: CaptureProgress,
    },
    CaptureSealed {
        outcome: Outcome,
        summary: Option<CaptureSummary>,
        first_frame_ms: Option<u64>,
    },
    TranscriptionStarted,
    /// A pre-upload connection timeout prompted one same-source retry.
    ConnectionRetry {
        failure: TranscriptionFailure,
        duration_ms: Option<u64>,
    },
    RetryRequested {
        incomplete: bool,
    },
    RecoveryAvailable {
        incomplete: bool,
    },
    Transcription {
        state: TranscriptionState,
        reason: Option<DictationBlockReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<TranscriptionFailure>,
        duration_ms: Option<u64>,
    },
    ResultReady {
        kind: ResultKind,
    },
    TextProcessingFailed {
        #[serde(flatten)]
        failure: TextProcessingFailure,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: u8,
    pub attempt: TraceId,
    pub generation: u64,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<update::Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_build: Option<u32>,
    #[serde(flatten)]
    pub evidence: Evidence,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub trace_id: TraceId,
    pub trigger_retained: bool,
    pub events: Vec<Record>,
}
