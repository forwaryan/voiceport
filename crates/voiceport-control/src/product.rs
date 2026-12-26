//! Additive product requests for the running App's control socket.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Result,
    Settings,
    FirstRun,
    Permissions,
    Sources,
    SourceTests,
    Models,
    Microphone,
    Shortcut,
    Dictionary,
    Scenes,
    QuickPanel,
    File,
    AppRules,
    History,
    Updates,
    Diagnostics,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingMode {
    Toggle,
    Hold,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferencesRequest {
    Get,
    Language { language: String },
    AutomaticInput { enabled: bool },
    StatusOverlay { enabled: bool },
    RecordingReadyCue { enabled: bool },
    RecordingMode { mode: RecordingMode },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuiJobsRequest {
    List,
    BatchRetry {
        instance: super::trace::TraceId,
        batch: super::trace::TraceId,
        revision: super::trace::TraceId,
        confirm: bool,
    },
    DictationResult {
        instance: super::trace::TraceId,
        generation: u64,
        original: bool,
    },
    DictationRetry {
        instance: super::trace::TraceId,
        generation: u64,
        confirm: bool,
        accept_upload: bool,
        #[serde(default)]
        accept_text_upload: bool,
    },
    DictationFragment {
        instance: super::trace::TraceId,
        generation: u64,
        token: String,
        confirm: bool,
        accept_upload: bool,
    },
    FileStatus {
        instance: super::trace::TraceId,
        operation: String,
        generation: u64,
    },
    FileResult {
        instance: super::trace::TraceId,
        operation: String,
        generation: u64,
    },
    FileRetry {
        instance: super::trace::TraceId,
        operation: String,
        generation: u64,
        confirm: bool,
        accept_upload: bool,
    },
}

pub const UPDATE_CHECK_INTERVAL_HOURS: [u8; 4] = [1, 6, 12, 24];

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum UpdateRequest {
    Plan,
    AutoCheck {
        enabled: Option<bool>,
    },
    AutoCheckInterval {
        hours: u8,
    },
    Download {
        check_id: super::trace::TraceId,
    },
    Install {
        download_id: super::trace::TraceId,
        confirm: bool,
    },
    CancelAutoInstall {
        download_id: super::trace::TraceId,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum FirstRunRequest {
    Status,
    CheckInput,
    Open {
        step: FirstRunStep,
    },
    Start {
        check: FirstRunCheck,
    },
    Result {
        check: FirstRunCheck,
        operation: super::trace::TraceId,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstRunCheck {
    Trial,
    Practice,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstRunStep {
    Permissions,
    Input,
    Trial,
    Practice,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShortcutRequest {
    Get,
    Validate { binding: String },
    Set { binding: String, confirm: bool },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MicrophoneRequest {
    List,
    Status,
    Select { uid: Option<String> },
    TestStart { confirm: bool },
    TestStop { operation: String },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelMutation {
    Download { id: String },
    Update { id: String },
    Import { id: String, directory: PathBuf },
    Remove { id: String },
    InstallEngine,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPreview {
    #[default]
    Any,
    Live,
    AfterStop,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelsRequest {
    Details {
        id: String,
    },
    Recommend {
        language: Option<String>,
        #[serde(default)]
        preview: ModelPreview,
    },
    Plan {
        mutation: ModelMutation,
    },
    Start {
        operation: String,
        confirm: bool,
    },
    Status {
        operation: String,
    },
    Cancel {
        operation: String,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DictionaryImportMode {
    Merge,
    Replace,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DictionaryRequest {
    Show,
    ShowPage {
        offset: usize,
        revision: Option<String>,
    },
    Set {
        rules: String,
        enabled: bool,
    },
    Preview {
        text: String,
    },
    Import {
        path: PathBuf,
        mode: DictionaryImportMode,
    },
    ImportPreview {
        operation: String,
        offset: usize,
    },
    ImportApply {
        operation: String,
        confirm: bool,
    },
    ImportCancel {
        operation: String,
    },
    Export {
        path: PathBuf,
    },
    OutputShow,
    TextProcessingShow,
    TextProcessingLocal,
    TextProcessingOpenAi {
        accept_text_upload: bool,
    },
    OutputSet {
        rule: OutputRule,
        enabled: bool,
    },
    OutputPreview {
        text: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRule {
    TrimEdges,
    NormalizeNewlines,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AppRulesRequest {
    List,
    Enable {
        enabled: bool,
    },
    Set {
        bundle_id: String,
        scene: String,
    },
    Remove {
        bundle_id: String,
    },
    Match {
        bundle_id: Option<String>,
    },
    Preview {
        bundle_id: Option<String>,
    },
    LocalSource {
        bundle_id: String,
    },
    SetLocalSource {
        bundle_id: String,
        scene: String,
        enabled: bool,
        confirm: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScenesRequest {
    List,
    Add {
        name: String,
        source: String,
        language: String,
        dictionary_enabled: bool,
    },
    Remove {
        name: String,
        confirm: bool,
    },
    Apply {
        name: String,
    },
    Preview {
        name: String,
    },
    ApplyPlan {
        operation: String,
        confirm: bool,
        accept_upload: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryDelivery {
    Confirmed,
    Failed,
    Uncertain,
    NotSent,
    Pending,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryRequest {
    Overview,
    List {
        limit: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<HistoryDelivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        application: Option<String>,
    },
    ShowPart {
        id: String,
        offset: usize,
    },
    Show {
        id: String,
    },
    Clear {
        confirm: bool,
    },
    Settings {
        enabled: Option<bool>,
        confirm: bool,
    },
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
    Text,
    Markdown,
    Srt,
}

impl FileFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Markdown => "md",
            Self::Srt => "srt",
        }
    }
}

impl std::str::FromStr for FileFormat {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "text" => Ok(Self::Text),
            "markdown" => Ok(Self::Markdown),
            "srt" => Ok(Self::Srt),
            _ => Err(()),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum FileRequest {
    Sources {
        language: String,
    },
    Plan {
        path: PathBuf,
        source: String,
        language: String,
    },
    Start {
        operation: String,
        confirm: bool,
    },
    Status {
        operation: String,
    },
    Result {
        operation: String,
    },
    Cancel {
        operation: String,
    },
    Export {
        operation: String,
        path: PathBuf,
        format: FileFormat,
    },
}
