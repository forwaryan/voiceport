//! Single-file work owns its audio and cancellation independently of dictation.
use crate::{
    FileTranscript,
    local_models::{Catalog, SessionSource},
    plugin_process::Custody,
    plugins::{Adapter, validate_endpoint},
};
use serde::Serialize;
#[cfg(target_arch = "aarch64")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::VecDeque,
    fs::{File, Metadata, OpenOptions, Permissions},
    io::Write,
    net::IpAddr,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
};
use voiceport_control::trace::operations::{
    self, Operation, Outcome, Reason, Route, Stage, TraceId,
};
use voiceport_core::{
    CancellationToken, TranscriptionClient,
    audio::{MAXIMUM_AUDIO_BYTES, MAXIMUM_LOCAL_FILES},
};

const RECEIPTS: usize = 4;
// Leave room for Status + response envelope even if every transcript byte
// expands to a six-byte JSON escape in the shared CLI transport.
const MAX_TEXT_BYTES: usize = 40_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Destination {
    OnDevice,
    ChatGpt,
    Http { origin: String, loopback: bool },
    ExternalProgram,
}

fn destination_route(destination: &Destination) -> Route {
    match destination {
        Destination::OnDevice => Route::OnDevice,
        Destination::ChatGpt => Route::ChatGpt,
        Destination::Http { loopback: true, .. } => Route::HttpLoopback,
        Destination::Http {
            loopback: false, ..
        } => Route::HttpRemote,
        Destination::ExternalProgram => Route::ExternalProgram,
    }
}

impl Destination {
    pub(crate) fn requires_confirmation(&self) -> bool {
        !matches!(self, Self::OnDevice)
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::OnDevice => "本机模型".into(),
            Self::ChatGpt => "ChatGPT · chatgpt.com".into(),
            Self::Http {
                origin,
                loopback: true,
            } => format!("{origin}（本机服务，可能转发）"),
            Self::Http {
                origin,
                loopback: false,
            } => origin.clone(),
            Self::ExternalProgram => "外部程序（可能转发）".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Target {
    pub source: String,
    pub source_name: String,
    pub language: String,
    pub destination: Destination,
}

impl Target {
    pub(crate) fn confirmation_detail(&self) -> String {
        let label = self.destination.label();
        let language = voiceport_core::language::LANGUAGES
            .iter()
            .find(|(code, _)| *code == self.language)
            .map_or("自动检测", |(_, name)| name);
        let detail = format!("音频去向：{label} · {language}");
        if self.destination.requires_confirmation() {
            format!("来源标识：{}\n{detail}", self.source)
        } else {
            detail
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Working,
    Cancelling,
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Status {
    pub operation: String,
    pub trace_id: TraceId,
    pub generation: u64,
    pub state: State,
    #[serde(flatten)]
    pub target: Target,
    pub delivery: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Error {
    pub code: &'static str,
    pub message: &'static str,
    #[serde(skip)]
    evidence: Option<voiceport_control::trace::TranscriptionFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Box<Target>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
}

impl Error {
    pub(crate) const fn new(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            evidence: None,
            target: None,
            trace_id: None,
        }
    }

    fn worker_start_failed(trace: &operations::Trace) -> Self {
        trace.finished(Outcome::Failed, None, Some(Reason::ThreadStartFailed), None);
        Self {
            trace_id: Some(trace.id()),
            ..TRANSCRIPTION
        }
    }

    fn from_plugin(failure: crate::plugin_process::Failure) -> Self {
        Self {
            evidence: failure.evidence,
            ..TRANSCRIPTION
        }
    }
}

pub(crate) const BUSY: Error = Error::new("busy", "请先结束当前听写或文件转写。");
const MISSING: Error = Error::new("not_found", "找不到这次文件转写。");
const UNAVAILABLE: Error = Error::new("source_unavailable", "所选来源不可用，请选择可用来源。");
const INVALID_AUDIO: Error = Error::new(
    "invalid_audio",
    "请选择可完整解码的 WAV、M4A 或 MP3，时长最多 180 秒。",
);
const INVALID_FILE: Error = Error::new("invalid_file", "请选择一个非空的本地普通文件。");
const TOO_LARGE: Error = Error::new("audio_too_large", "音频文件最多 20 MB。");
const CHANGED: Error = Error::new("file_changed", "文件在转写前发生变化，请重新选择。");
const STAGING: Error = Error::new("file_read_error", "无法读取或准备所选文件。");
const CANCELLED: Error = Error::new("cancelled", "文件转写已取消。");
const TRANSCRIPTION: Error =
    Error::new("transcription_error", "所选来源转写失败，请检查来源配置。");
const EMPTY_TRANSCRIPT: Error = Error::new("empty_transcript", "未识别到文字。");
const CLEANUP: Error = Error::new("cleanup_pending", "外部程序尚未确认退出，请检查退出状态。");

#[derive(Clone, Copy)]
enum Format {
    Wav,
    M4a,
    Mp3,
}

impl Format {
    fn for_path(path: &Path) -> Result<Self, Error> {
        let extension = path.extension().and_then(|value| value.to_str());
        match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("wav") => Ok(Self::Wav),
            Some("m4a") => Ok(Self::M4a),
            Some("mp3") => Ok(Self::Mp3),
            _ => Err(INVALID_AUDIO),
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Wav => ".wav",
            Self::M4a => ".m4a",
            Self::Mp3 => ".mp3",
        }
    }

    fn matches_header(self, header: &[u8]) -> bool {
        match self {
            Self::Wav => header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WAVE"),
            Self::M4a => header.get(4..8) == Some(b"ftyp"),
            Self::Mp3 => {
                header.starts_with(b"ID3")
                    || matches!(header, [0xff, next, ..] if next & 0xe0 == 0xe0)
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Input {
    file: Arc<File>,
    selected: Metadata,
    format: Format,
}

struct Snapshot {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl Input {
    pub(crate) fn same_selection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.file, &other.file)
    }

    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        if !path.is_absolute() {
            return Err(INVALID_FILE);
        }
        let format = Format::for_path(path)?;
        let before = path.symlink_metadata().map_err(|_| INVALID_FILE)?;
        if !before.is_file() {
            return Err(INVALID_FILE);
        }
        // No final symlink traversal or blocking on a FIFO substituted at open.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| INVALID_FILE)?;
        let selected = file.metadata().map_err(|_| INVALID_FILE)?;
        if !selected.is_file() || selected.len() == 0 {
            return Err(INVALID_FILE);
        }
        if (before.dev(), before.ino()) != (selected.dev(), selected.ino()) {
            return Err(CHANGED);
        }
        if selected.len() > MAXIMUM_AUDIO_BYTES {
            return Err(TOO_LARGE);
        }
        Ok(Self {
            file: Arc::new(file),
            selected,
            format,
        })
    }

    fn stage(self, cancel: &CancellationToken) -> Result<Snapshot, Error> {
        check_cancel(cancel)?;
        self.verify_unchanged()?;
        let directory = tempfile::Builder::new()
            .prefix("voiceport-file-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(std::env::temp_dir().canonicalize().map_err(|_| STAGING)?)
            .map_err(|_| STAGING)?;
        let path = directory
            .path()
            .join(format!("audio{}", self.format.suffix()));
        let mut snapshot = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| STAGING)?;
        let mut buffer = [0; 32 * 1024];
        let mut remaining = self.selected.len();
        while remaining > 0 {
            check_cancel(cancel)?;
            let count = remaining.min(buffer.len() as u64) as usize;
            let chunk = &mut buffer[..count];
            // A GUI retry uses the original file descriptor and starts at byte zero.
            let offset = self.selected.len() - remaining;
            self.file
                .read_exact_at(chunk, offset)
                .map_err(|_| CHANGED)?;
            if offset == 0 && !self.format.matches_header(chunk) {
                return Err(INVALID_AUDIO);
            }
            snapshot.write_all(chunk).map_err(|_| STAGING)?;
            remaining -= count as u64;
        }
        self.verify_unchanged()?;
        Ok(Snapshot {
            _directory: directory,
            path,
        })
    }

    pub(crate) fn verify_path(&self, path: &Path) -> Result<(), Error> {
        let current = path.symlink_metadata().map_err(|_| CHANGED)?;
        if !current.is_file()
            || (current.dev(), current.ino()) != (self.selected.dev(), self.selected.ino())
        {
            return Err(CHANGED);
        }
        self.verify_unchanged()
    }

    fn verify_unchanged(&self) -> Result<(), Error> {
        let current = self.file.metadata().map_err(|_| STAGING)?;
        let fingerprint = |metadata: &Metadata| {
            (
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        if fingerprint(&self.selected) != fingerprint(&current) {
            return Err(CHANGED);
        }
        Ok(())
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Plan {
    pub target: Target,
    source: SessionSource,
}

fn destination(source: &SessionSource) -> Option<Destination> {
    match source {
        SessionSource::Local(_) => Some(Destination::OnDevice),
        SessionSource::ChatGpt => Some(Destination::ChatGpt),
        SessionSource::Plugin(plugin) if plugin.manifest.capabilities.batch => {
            match plugin.manifest.adapter {
                Adapter::Http => {
                    let endpoint = validate_endpoint(plugin.source.config.get("endpoint")?).ok()?;
                    let loopback = endpoint.host_str().is_some_and(|host| {
                        host == "localhost"
                            || host
                                .trim_matches(['[', ']'])
                                .parse::<IpAddr>()
                                .is_ok_and(|ip| ip.is_loopback())
                    });
                    Some(Destination::Http {
                        origin: endpoint.origin().ascii_serialization(),
                        loopback,
                    })
                }
                Adapter::Jsonl => Some(Destination::ExternalProgram),
                _ => None,
            }
        }
        _ => None,
    }
}

impl Plan {
    pub(crate) fn resolve(
        catalog: &Catalog,
        source_id: &str,
        language: &str,
    ) -> Result<Self, Error> {
        let entry = catalog
            .entries
            .iter()
            .find(|entry| entry.id == source_id)
            .ok_or(UNAVAILABLE)?;
        let source = entry.source.clone().map_err(|_| UNAVAILABLE)?;
        if let SessionSource::Local(model) = &source
            && model.kind.gguf()
        {
            crate::local_runtime::gguf::available(model)
                .map_err(|reason| Error::new("source_unavailable", reason))?;
        }
        let destination = destination(&source).ok_or(Error::new(
            "unsupported_source",
            "所选来源不支持文件转写，请选择支持文件的来源。",
        ))?;
        let language = if language == "auto" { "" } else { language };
        if !voiceport_core::language::supported(language)
            || matches!(&source, SessionSource::Local(model) if !model.kind.supports_language(language))
        {
            return Err(Error::new(
                "unsupported_language",
                "所选来源不支持当前语言。",
            ));
        }
        Ok(Self {
            target: Target {
                source: entry.id.clone(),
                source_name: entry.title.clone(),
                language: language.into(),
                destination,
            },
            source,
        })
    }

    pub(crate) fn verify_source(&self, catalog: &Catalog) -> Result<(), Error> {
        let configured = catalog
            .entries
            .iter()
            .find(|entry| entry.id == self.target.source)
            .and_then(|entry| entry.source.as_ref().ok());
        // Discovery may have replaced the failed entry with a diagnostic or
        // omitted it altogether. Keep the original failure for that exact plan.
        if let SessionSource::Local(model) = &self.source
            && model.kind.gguf()
            && configured.is_none_or(|source| source == &self.source)
        {
            crate::local_runtime::gguf::available(model)
                .map_err(|reason| Error::new("source_unavailable", reason))?;
        }
        if configured != Some(&self.source) {
            return Err(Error::new(
                "source_changed",
                "所选来源配置已变化，请重新选取音频。",
            ));
        }
        Ok(())
    }
}

pub(crate) fn sources(catalog: &Catalog, language: &str) -> Vec<Target> {
    catalog
        .entries
        .iter()
        .filter_map(|entry| {
            Plan::resolve(catalog, &entry.id, language)
                .ok()
                .map(|plan| plan.target)
        })
        .collect()
}

#[path = "file_export.rs"]
pub mod export;
pub(crate) use export::ExportFormat;

pub(crate) struct Work {
    plan: Plan,
    cancel: CancellationToken,
    custody: Custody,
}

impl Work {
    fn execute(
        self,
        stage: &mut Stage,
        open_input: impl FnOnce() -> Result<Input, Error>,
        transcribe: impl FnOnce(
            &Plan,
            &Path,
            &CancellationToken,
            &Custody,
        ) -> Result<FileTranscript, Error>,
    ) -> Result<FileTranscript, Error> {
        check_cancel(&self.cancel)?;
        let snapshot = open_input()?.stage(&self.cancel)?;
        *stage = Stage::CheckingInput;
        let path = if matches!(self.plan.source, SessionSource::ChatGpt) {
            // The portable ChatGPT client uploads its input bytes as-is. Give
            // it only resampled audio, never source containers or metadata.
            stage_upload_wav(&snapshot.path, &self.cancel)?
        } else {
            // Use the same bounded decoder as the local engine before dispatch.
            // Configured adapters already normalize before sending audio.
            validate_audio(&snapshot.path, &self.cancel)?;
            snapshot.path.clone()
        };
        check_cancel(&self.cancel)?;
        *stage = Stage::Transcribing;
        let result = transcribe(&self.plan, &path, &self.cancel, &self.custody);
        check_cancel(&self.cancel)?;
        finish_result(result?)
    }
}

fn validate_audio(path: &Path, cancel: &CancellationToken) -> Result<(), Error> {
    crate::audio::validate_file_pcm(path, || check_cancel(cancel).map_err(|e| e.message.into()))
        .map_err(|_| INVALID_AUDIO)
}

fn finish_result(mut result: FileTranscript) -> Result<FileTranscript, Error> {
    let text = result.text.trim();
    if text.is_empty() {
        return Err(EMPTY_TRANSCRIPT);
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(Error::new("transcript_too_large", "转写结果超过大小限制。"));
    }
    if text.len() != result.text.len() {
        result.text = text.to_owned();
    }
    Ok(result)
}

/// Decode a user-selected file via one explicit local model, without opening
/// AppKit, reading configured sources, or invoking any installer/provider.
#[cfg(target_arch = "aarch64")]
pub fn transcribe_local_file(
    path: &Path,
    model_id: &str,
    language: &str,
    cancel: &CancellationToken,
    subtitles: bool,
) -> Result<FileTranscript, voiceport_control::Response> {
    let run = || {
        check_cancel(cancel)?;
        let (mut model, language) = select_local_model(model_id, language, subtitles)?;
        transcribe_local_input(path, cancel, |audio| {
            // Keep single-file error precedence: validate input before staging the engine.
            let _runtime = stage_local_runtime(&mut model)?;
            check_cancel(cancel)?;
            crate::local_runtime::transcribe_file_classified(
                &model, language, audio, cancel, subtitles,
            )
            .map_err(local_file_error)
        })
    };
    local_response(run(), cancel)
}

/// Prepare the installed engine before reading any input, then process in order.
/// The outer error is for batch setup or cancellation; each row is a file outcome.
#[cfg(target_arch = "aarch64")]
pub fn transcribe_local_batch(
    paths: &[std::path::PathBuf],
    model_id: &str,
    language: &str,
    cancel: &CancellationToken,
    interrupted: &AtomicBool,
    subtitles: bool,
) -> Result<Vec<Result<FileTranscript, voiceport_control::Failure>>, voiceport_control::Response> {
    let run = || {
        check_batch_cancel(cancel, interrupted)?;
        let (model, language) = select_local_model(model_id, language, subtitles)?;
        transcribe_selected_batch(paths, model, language, cancel, interrupted, subtitles)
    };
    Ok(local_response(run(), cancel)?
        .into_iter()
        .map(|result| {
            result.map_err(|e| voiceport_control::Failure {
                code: e.code.into(),
                message: e.message.into(),
            })
        })
        .collect())
}

#[cfg(target_arch = "aarch64")]
fn transcribe_selected_batch(
    paths: &[std::path::PathBuf],
    mut model: crate::local_models::Model,
    language: &str,
    cancel: &CancellationToken,
    interrupted: &AtomicBool,
    subtitles: bool,
) -> Result<Vec<Result<FileTranscript, Error>>, Error> {
    check_batch_cancel(cancel, interrupted)?;
    let _runtime = stage_local_runtime(&mut model)?;
    check_batch_cancel(cancel, interrupted)?;
    let opened = crate::local_runtime::BatchRecognizer::open(&model, language, cancel, subtitles);
    check_batch_cancel(cancel, interrupted)?;
    let mut recognizer = opened.map_err(|error| match error {
        crate::local_runtime::FileError::Unavailable(reason) => {
            Error::new("source_unavailable", reason)
        }
        _ => LOCAL_UNAVAILABLE,
    })?;
    transcribe_local_batch_inputs(paths, cancel, interrupted, |audio| {
        recognizer
            .transcribe(audio, cancel)
            .map_err(local_file_error)
    })
}

#[cfg(target_arch = "aarch64")]
const LOCAL_UNAVAILABLE: Error = Error::new(
    "source_unavailable",
    "本地模型或识别引擎未安装或不可用。请打开 VoicePort 的「语音模型」安装或修复后再试。",
);

#[cfg(target_arch = "aarch64")]
fn select_local_model<'a>(
    model_id: &str,
    language: &'a str,
    subtitles: bool,
) -> Result<(crate::local_models::Model, &'a str), Error> {
    use crate::model_library::{ALL_MODELS as MODELS, Paths};
    let definition = MODELS.iter().find(|m| m.id == model_id).ok_or(Error::new(
        "not_found",
        "未知本地模型 ID。请查看 voiceport transcribe-local --help。",
    ))?;
    let language = if language == "auto" { "" } else { language };
    if !voiceport_core::language::supported(language)
        || !definition.kind.supports_language(language)
    {
        return Err(Error::new(
            "unsupported_language",
            "所选来源不支持当前语言。",
        ));
    }
    if subtitles && !definition.kind.supports_subtitles() {
        let error = export::ExportError::UnsupportedFormat;
        return Err(Error::new(error.code(), error.message()));
    }
    if definition.kind.gguf() {
        let root = crate::local_models::orca_model_root();
        let model = crate::local_runtime::gguf::discover(root.as_deref(), definition)
            .map_err(|reason| Error::new("source_unavailable", reason))?;
        return Ok((model, language));
    }
    let paths = Paths::system().map_err(|_| {
        Error::new(
            "invalid_config",
            "无法定位模型目录。请检查 HOME 或非空绝对路径 VOICEPORT_MODELS_PATH。",
        )
    })?;
    let catalog = Catalog::onnx_models(model_id, Some(&paths));
    let Ok(SessionSource::Local(model)) = catalog.snapshot(model_id) else {
        return Err(LOCAL_UNAVAILABLE);
    };
    if subtitles && !model.supports_subtitles() {
        return Err(Error::new(
            "unsupported_format",
            "SRT 字幕需要 sherpa-onnx 2.0.1。",
        ));
    }
    Ok((model, language))
}

#[cfg(target_arch = "aarch64")]
fn stage_local_runtime(
    model: &mut crate::local_models::Model,
) -> Result<Option<tempfile::TempDir>, Error> {
    if model.kind.gguf() {
        return Ok(None);
    }
    let runtime = crate::local_runtime::stage_verified_runtime(&model.runtime).map_err(|_| {
        Error::new(
            "source_unavailable",
            "无法验证或暂存识别引擎。请检查临时目录，并确认已安装原始发行版引擎文件。",
        )
    })?;
    model.runtime = runtime.path().to_path_buf();
    Ok(Some(runtime))
}

#[cfg(target_arch = "aarch64")]
fn local_file_error(error: crate::local_runtime::FileError) -> Error {
    use crate::local_runtime::FileError;
    match error {
        FileError::NoSpeech | FileError::NoText => EMPTY_TRANSCRIPT,
        other => transcription_error(other),
    }
}

#[cfg(target_arch = "aarch64")]
fn local_response<T>(
    result: Result<T, Error>,
    cancel: &CancellationToken,
) -> Result<T, voiceport_control::Response> {
    // Cancellation takes precedence even when a blocking native call fails.
    check_cancel(cancel)
        .and(result)
        .map_err(|e| voiceport_control::Response::error(e.code, e.message))
}

#[cfg(target_arch = "aarch64")]
fn check_batch_cancel(cancel: &CancellationToken, interrupted: &AtomicBool) -> Result<(), Error> {
    // The signal handler can finish before Tokio turns the signal into token
    // cancellation. Read the latch directly on the worker at file boundaries.
    if interrupted.load(Ordering::SeqCst) {
        cancel.cancel();
    }
    check_cancel(cancel)
}

#[cfg(target_arch = "aarch64")]
fn transcribe_local_batch_inputs(
    paths: &[std::path::PathBuf],
    cancel: &CancellationToken,
    interrupted: &AtomicBool,
    mut recognize: impl FnMut(&Path) -> Result<FileTranscript, Error>,
) -> Result<Vec<Result<FileTranscript, Error>>, Error> {
    paths
        .iter()
        .map(|path| {
            check_batch_cancel(cancel, interrupted)?;
            let result = transcribe_local_input(path, cancel, &mut recognize);
            check_batch_cancel(cancel, interrupted)?;
            Ok(result)
        })
        .collect()
}

#[cfg(target_arch = "aarch64")]
fn transcribe_local_input(
    path: &Path,
    cancel: &CancellationToken,
    recognize: impl FnOnce(&Path) -> Result<FileTranscript, Error>,
) -> Result<FileTranscript, Error> {
    check_cancel(cancel)?;
    let path = std::path::absolute(path).map_err(|_| INVALID_FILE)?;
    let snapshot = Input::open(&path)?.stage(cancel)?;
    validate_audio(&snapshot.path, cancel)?;
    check_cancel(cancel)?;
    let result = recognize(&snapshot.path);
    check_cancel(cancel)?;
    finish_result(result?)
}

fn stage_upload_wav(path: &Path, cancel: &CancellationToken) -> Result<std::path::PathBuf, Error> {
    let wav = crate::plugin_runtime::convert(path, cancel).map_err(|_| INVALID_AUDIO)?;
    check_cancel(cancel)?;
    let normalized = path.with_file_name("upload.wav");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&normalized)
        .and_then(|mut file| file.write_all(&wav))
        .map_err(|_| STAGING)?;
    Ok(normalized)
}

type Transcriber = fn(&Plan, &Path, &CancellationToken, &Custody) -> Result<FileTranscript, Error>;
fn run_source(
    plan: &Plan,
    path: &Path,
    cancel: &CancellationToken,
    custody: &Custody,
) -> Result<FileTranscript, Error> {
    let language = &plan.target.language;
    let source = plan.source.clone().pin().map_err(|_| UNAVAILABLE)?;
    check_cancel(cancel)?;
    match source {
        SessionSource::Local(model) => {
            crate::local_runtime::transcribe_file_classified(&model, language, path, cancel, true)
                .map_err(transcription_error)
        }
        SessionSource::Plugin(plugin) => plugin
            .transcribe(
                path,
                language,
                crate::plugin_runtime::Dispatch::without_deadline(cancel),
                custody,
            )
            .map(FileTranscript::plain)
            .map_err(Error::from_plugin),
        SessionSource::ChatGpt => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| TRANSCRIPTION)?;
            runtime.block_on(async {
                let auth = voiceport_core::auth::default_path().map_err(|_| UNAVAILABLE)?;
                let proxy = crate::proxy::https_proxy();
                let client = TranscriptionClient::new_with_proxy(auth, proxy.as_deref())
                    .map_err(|_| TRANSCRIPTION)?;
                client
                    .transcribe(
                        path,
                        (!language.is_empty()).then_some(language.as_str()),
                        cancel,
                    )
                    .await
                    .map(FileTranscript::plain)
                    .map_err(|error| match error {
                        voiceport_core::Error::EmptyTranscript => EMPTY_TRANSCRIPT,
                        _ => TRANSCRIPTION,
                    })
            })
        }
    }
}

fn run_local_batch_source(
    plan: &Plan,
    path: &Path,
    cancel: &CancellationToken,
    _: &Custody,
) -> Result<FileTranscript, Error> {
    let SessionSource::Local(model) = &plan.source else {
        return Err(UNAVAILABLE);
    };
    crate::local_runtime::transcribe_file_classified(
        model,
        &plan.target.language,
        path,
        cancel,
        true,
    )
    .map_err(local_batch_error)
}

pub(crate) fn local_batch_error(error: crate::local_runtime::FileError) -> Error {
    use crate::local_runtime::FileError;
    match error {
        FileError::NoSpeech => Error::new("no_speech", "未检测到可转写的声音。"),
        FileError::NoText => EMPTY_TRANSCRIPT,
        other => transcription_error(other),
    }
}

fn transcription_error(error: crate::local_runtime::FileError) -> Error {
    match error {
        crate::local_runtime::FileError::Unavailable(reason) => {
            Error::new("source_unavailable", reason)
        }
        _ => TRANSCRIPTION,
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(CANCELLED)
    } else {
        Ok(())
    }
}

type WorkResult = (Result<FileTranscript, Error>, Option<Input>);
type WorkCompletion = (WorkResult, bool, Option<Stage>);

struct Active {
    status: Status,
    batch_row: Option<usize>,
    receiver: Receiver<(u64, WorkCompletion)>,
    completion: Option<WorkCompletion>,
    cancel: CancellationToken,
    custody: Custody,
    trace: operations::Trace,
    cancel_traced: bool,
    cleanup_traced: bool,
    finished_traced: bool,
}
impl Active {
    fn finish(&mut self, outcome: Outcome, stage: Option<Stage>, reason: Option<Reason>) {
        if !self.finished_traced {
            self.trace.record(operations::Event::Finished {
                outcome,
                stage,
                reason,
                counts: None,
                failure: self.status.error.as_ref().and_then(|error| error.evidence),
            });
            self.finished_traced = true;
        }
    }
}

struct Completed {
    status: Status,
    transcript: Option<FileTranscript>,
    exported: bool,
    retry_input: Option<Input>,
    trace: operations::Trace,
}

#[derive(Default)]
pub(crate) struct Jobs {
    generation: u64,
    active: Option<Active>,
    batch_pending: bool,
    completed: VecDeque<Completed>,
    page_operation: Option<String>,
    page_batch: [Option<Completed>; MAXIMUM_LOCAL_FILES],
    journal: Option<operations::Journal>,
    #[cfg(any(test, debug_assertions))]
    transcriber: Option<Transcriber>,
    #[cfg(test)]
    pub(crate) fail_next_worker_start: bool,
}

impl Jobs {
    pub(crate) fn bind_operations(&mut self, journal: operations::Journal) {
        self.journal = Some(journal);
    }

    pub(crate) fn busy(&self) -> bool {
        self.has_active() || self.batch_pending
    }

    pub(crate) fn has_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn set_batch_pending(&mut self, pending: bool) {
        self.batch_pending = pending;
    }

    pub(crate) fn start(
        &mut self,
        input: Input,
        plan: Plan,
        accept_upload: bool,
    ) -> Result<Status, Error> {
        self.start_input(move || Ok(input), plan, accept_upload, None)
    }

    pub(crate) fn start_local_path(
        &mut self,
        row: usize,
        path: PathBuf,
        plan: Plan,
    ) -> Result<Status, Error> {
        self.start_input(move || Input::open(&path), plan, false, Some(row))
    }

    pub(crate) fn retry_local_path(
        &mut self,
        row: usize,
        path: PathBuf,
        input: Input,
        plan: Plan,
    ) -> Result<Status, Error> {
        self.start_input(
            move || {
                input.verify_path(&path)?;
                Ok(input)
            },
            plan,
            false,
            Some(row),
        )
    }

    pub(crate) fn batch_retry_input(&self, operation: &str) -> Option<Input> {
        let job = self.completed(operation).ok()?;
        job.retry_input.clone()
    }

    fn start_input(
        &mut self,
        open_input: impl FnOnce() -> Result<Input, Error> + Send + std::panic::UnwindSafe + 'static,
        plan: Plan,
        accept_upload: bool,
        batch_row: Option<usize>,
    ) -> Result<Status, Error> {
        if self.has_active() || (self.batch_pending && batch_row.is_none()) {
            return Err(BUSY);
        }
        if plan.target.destination.requires_confirmation() && !accept_upload {
            return Err(Error {
                target: Some(Box::new(plan.target)),
                ..Error::new("confirmation_required", "请先确认音频去向。")
            });
        }
        let generation = self.generation.checked_add(1).ok_or(TRANSCRIPTION)?;
        let route = destination_route(&plan.target.destination);
        let trace = operations::Trace::start(
            self.journal.clone(),
            Operation::FileTranscription,
            Some(route),
            Some(1),
        );
        trace.stage(Stage::Preparing, None, None);
        let status = Status {
            operation: uuid::Uuid::new_v4().to_string(),
            trace_id: trace.id(),
            generation,
            state: State::Working,
            target: plan.target.clone(),
            delivery: "none",
            error: None,
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancel = CancellationToken::new();
        let custody = Custody::default();
        let work = Work {
            plan,
            cancel: cancel.clone(),
            custody: custody.clone(),
        };
        let transcriber: Transcriber = if batch_row.is_some() {
            run_local_batch_source
        } else {
            run_source
        };
        #[cfg(any(test, debug_assertions))]
        let transcriber = self.transcriber.unwrap_or(transcriber);
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_worker_start) {
            return Err(Error::worker_start_failed(&trace));
        }
        let worker_trace = trace.clone();
        let spawned = std::thread::Builder::new()
            .name("voiceport-file-transcription".into())
            .spawn(move || {
                worker_trace.stage(Stage::Working, None, None);
                // Only the last assigned stage is observed after a panic.
                let mut stage = Stage::Preparing;
                let mut progress = std::panic::AssertUnwindSafe(&mut stage);
                let (result, panicked) = match std::panic::catch_unwind(move || {
                    let mut opened = None;
                    let result = work.execute(
                        &mut progress,
                        || {
                            let input = open_input()?;
                            if batch_row.is_some() {
                                opened = Some(input.clone());
                            }
                            Ok(input)
                        },
                        transcriber,
                    );
                    let retry_input = if result.as_ref().is_err_and(|error| {
                        !matches!(
                            error.code,
                            "invalid_audio" | "file_changed" | "file_read_error" | "cancelled"
                        )
                    }) {
                        opened
                    } else {
                        None
                    };
                    (result, retry_input)
                }) {
                    Ok(result) => (result, false),
                    Err(_) => ((Err(TRANSCRIPTION), None), true),
                };
                let _ = sender.send((generation, (result, panicked, Some(stage))));
            });
        if spawned.is_err() {
            return Err(Error::worker_start_failed(&trace));
        }
        self.generation = generation;
        self.active = Some(Active {
            status: status.clone(),
            batch_row,
            receiver,
            completion: None,
            cancel,
            custody,
            trace,
            cancel_traced: false,
            cleanup_traced: false,
            finished_traced: false,
        });
        Ok(status)
    }

    pub(crate) fn poll(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        if active.completion.is_none() {
            active.completion = match active.receiver.try_recv() {
                Ok((generation, completion)) if generation == active.status.generation => {
                    Some(completion)
                }
                Ok(_) | Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(((Err(TRANSCRIPTION), None), false, None)),
            };
        }
        if active.completion.is_none() {
            return;
        }
        if active.custody.unresolved() {
            if !active.cleanup_traced && !active.finished_traced {
                active.trace.stage_reason(
                    Stage::CleanupPending,
                    None,
                    None,
                    Some(Reason::CleanupPending),
                );
                active.cleanup_traced = true;
            }
            active.status.error = Some(CLEANUP);
            return;
        }
        let Some(mut active) = self.active.take() else {
            return;
        };
        let ((result, retry_input), panicked, stage) = if active.cancel.is_cancelled() {
            ((Err(CANCELLED), None), false, None)
        } else {
            active.completion.take().expect("settled job")
        };
        let transcript = match result {
            Ok(transcript) => {
                active.status.state = State::Ready;
                active.status.error = None;
                active.finish(Outcome::Completed, Some(Stage::Ready), None);
                Some(transcript)
            }
            Err(error) => {
                let cancelled = error == CANCELLED;
                let reason = if cancelled {
                    Reason::Cancelled
                } else if panicked {
                    Reason::ThreadPanicked
                } else {
                    operations::file_error_reason(error.code)
                };
                active.status.state = if cancelled {
                    State::Cancelled
                } else {
                    State::Failed
                };
                active.status.error = Some(error);
                active.finish(
                    if cancelled {
                        Outcome::Cancelled
                    } else {
                        Outcome::Failed
                    },
                    if cancelled { None } else { stage },
                    Some(reason),
                );
                None
            }
        };
        let completed = Completed {
            status: active.status,
            transcript,
            exported: false,
            retry_input,
            trace: active.trace,
        };
        if let Some(row) = active.batch_row {
            self.page_batch[row] = Some(completed);
            return;
        }
        if self.completed.len() == RECEIPTS {
            let oldest_unpinned = self
                .completed
                .iter()
                .rposition(|job| {
                    self.page_operation.as_deref() != Some(job.status.operation.as_str())
                })
                .expect("at most one page operation is pinned");
            self.completed.remove(oldest_unpinned);
        }
        self.completed.push_front(completed);
    }

    pub(crate) fn clear_page_batch(&mut self) {
        self.page_batch.fill_with(|| None);
    }

    // Other automation may run while the user chooses an export location.
    // Budget the visible GUI operation within the same bounded receipts.
    pub(crate) fn keep_for_page(&mut self, operation: &str) {
        self.page_operation = Some(operation.to_owned());
    }

    pub(crate) fn status(&self, operation: &str) -> Result<&Status, Error> {
        self.status_with_trace(operation).map(|(status, _)| status)
    }

    pub(crate) fn status_with_trace(
        &self,
        operation: &str,
    ) -> Result<(&Status, &operations::Trace), Error> {
        if let Some(active) = &self.active
            && active.status.operation == operation
        {
            return Ok((&active.status, &active.trace));
        }
        let job = self.completed(operation)?;
        Ok((&job.status, &job.trace))
    }

    fn completed(&self, operation: &str) -> Result<&Completed, Error> {
        self.completed
            .iter()
            .chain(self.page_batch.iter().flatten())
            .find(|job| job.status.operation == operation)
            .ok_or(MISSING)
    }

    /// A pending, failed or cancelled result carries status and has no text.
    pub(crate) fn result(&self, operation: &str) -> Result<(&Status, Option<&str>), Error> {
        let status = self.status(operation)?;
        let text = if status.state == State::Ready {
            self.export_result(operation)
                .map(|result| result.text.as_str())
        } else {
            None
        };
        Ok((status, text))
    }

    pub(crate) fn cancel(&mut self, operation: &str) -> Result<Status, Error> {
        if let Some(active) = &mut self.active
            && active.status.operation == operation
        {
            // Once an adapter reports unresolved cleanup, a further explicit
            // action only observes its original process group, never re-signals.
            if active.completion.is_some() && active.custody.unresolved() {
                active.custody.observe_once();
            } else {
                active.status.state = State::Cancelling;
                active.cancel.cancel();
                if !active.cancel_traced {
                    active.trace.stage(Stage::Cancelling, None, None);
                    active.cancel_traced = true;
                }
            }
            self.poll();
        }
        self.status(operation).cloned()
    }

    pub(crate) fn cancel_for_shutdown(&mut self) {
        self.batch_pending = false;
        if let Some(active) = &mut self.active {
            active.status.state = State::Cancelling;
            active.cancel.cancel();
            if !active.cancel_traced {
                active.trace.stage(Stage::Cancelling, None, None);
                active.cancel_traced = true;
            }
            if active.completion.is_some() && active.custody.unresolved() {
                if !active.cleanup_traced && !active.finished_traced {
                    active.trace.stage_reason(
                        Stage::CleanupPending,
                        None,
                        None,
                        Some(Reason::CleanupPending),
                    );
                    active.cleanup_traced = true;
                }
                active.custody.observe_once();
                active.finish(Outcome::CleanupPending, None, Some(Reason::CleanupPending));
            } else {
                active.finish(Outcome::Cancelled, None, Some(Reason::Shutdown));
            }
        }
    }

    pub(crate) fn export_result(&self, operation: &str) -> Option<&FileTranscript> {
        self.completed(operation).ok()?.transcript.as_ref()
    }

    pub(crate) fn newest_unexported(&self) -> Option<u64> {
        self.completed
            .iter()
            .chain(self.page_batch.iter().flatten())
            .filter(|job| job.transcript.is_some() && !job.exported)
            .map(|job| job.status.generation)
            .max()
    }

    fn completed_mut(&mut self, operation: &str) -> Option<&mut Completed> {
        self.completed
            .iter_mut()
            .chain(self.page_batch.iter_mut().flatten())
            .find(|job| job.status.operation == operation)
    }

    pub(crate) fn export(
        &mut self,
        operation: &str,
        path: &Path,
        format: ExportFormat,
    ) -> Result<(), Error> {
        self.status(operation)?;
        let Some(job) = self.completed_mut(operation) else {
            return Err(MISSING);
        };
        let Some(result) = job.transcript.as_ref() else {
            job.trace
                .exported(false, Outcome::Failed, Some(Reason::InvalidState));
            return Err(Error::new("invalid_state", "转写结果尚不可导出。"));
        };
        match export::save(path, format, result) {
            Ok(()) => {
                job.exported = true;
                job.trace.exported(false, Outcome::Completed, None);
                Ok(())
            }
            Err(error) => {
                job.trace.exported(
                    false,
                    Outcome::Failed,
                    Some(operations::file_error_reason(error.code())),
                );
                Err(Error::new(error.code(), error.message()))
            }
        }
    }

    pub(crate) fn export_batch<'a>(
        &mut self,
        directory: &Path,
        format: ExportFormat,
        operations: impl Iterator<Item = (&'a str, &'a Path)>,
    ) -> Vec<Result<PathBuf, export::ExportError>> {
        operations
            .filter_map(|(operation, source)| {
                let job = self.completed_mut(operation)?;
                let result = job.transcript.as_ref()?;
                let outcome = export::save_in_directory(directory, format, source, result);
                job.exported |= outcome.is_ok();
                let (trace_outcome, reason) = match &outcome {
                    Ok(_) => (Outcome::Completed, None),
                    Err(error) => (
                        Outcome::Failed,
                        Some(operations::file_error_reason(error.code())),
                    ),
                };
                job.trace.exported(true, trace_outcome, reason);
                Some(outcome)
            })
            .collect()
    }

    #[cfg(any(test, debug_assertions))]
    pub(crate) fn use_test_transcriber(&mut self, transcriber: Transcriber) {
        self.transcriber = Some(transcriber);
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel_for_shutdown();
    }
}

#[cfg(test)]
#[path = "file_transcription_tests.rs"]
mod tests;
