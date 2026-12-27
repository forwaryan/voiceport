//! Worker-owned native recognizer. No auth, proxy, network, Node or shell calls.
use crate::{
    file_transcript::{FileTranscript, SubtitleCue},
    local_audio::{Incoming, MAX_SAMPLES, Packet, RATE, Resampler, Transcript, quiet_split},
    local_models::{Model, ModelKind},
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr::NonNull,
    sync::mpsc::RecvTimeoutError,
    time::Duration,
};
use voiceport_core::CancellationToken;

#[path = "local_runtime/app_engine.rs"]
mod app_engine;
#[path = "local_runtime/gguf.rs"]
pub(crate) mod gguf;
#[path = "local_runtime/live_whisper.rs"]
mod live_whisper;
#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
pub(crate) use app_engine::write_fixture_weights;
pub(crate) use app_engine::{AppModelAssets, AppModelFailure, AppModelInputs, stage_app_model};
#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) use app_engine::{fixture_catalog, install_fixture_sherpa, with_fixture_stage_input};

fn runtime_staging_directory() -> Result<tempfile::TempDir, String> {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    tempfile::Builder::new()
        .prefix("voiceport-runtime-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .map_err(|error| error.to_string())
}

#[cfg(target_arch = "aarch64")]
#[path = "local_runtime/verified.rs"]
mod verified;
#[cfg(target_arch = "aarch64")]
pub(crate) use verified::stage_verified_runtime;

#[cfg(target_arch = "aarch64")]
pub(crate) fn acceptance_whisper(input: &Path, stage: &Path) -> Result<Model, String> {
    use crate::local_models::{RUNTIME_VERSION, WHISPER};
    use std::fs;
    let definition = crate::model_library::MODELS
        .iter()
        .find(|d| d.id == WHISPER)
        .expect("Whisper Tiny definition");
    let weights = stage.join(definition.directory);
    let runtime = stage.join(format!("runtime-{RUNTIME_VERSION}"));
    let prepare = || -> std::io::Result<()> {
        fs::create_dir(&weights)?;
        fs::create_dir(&runtime)?;
        for asset in definition.assets {
            let source =
                crate::acceptance::asset(&input.join(definition.directory).join(asset.name))?;
            verified::copy_pinned(source, &weights.join(asset.name), asset.bytes, asset.sha256)?;
        }
        verified::copy_acceptance_runtime(
            &input.join(format!("runtime-{RUNTIME_VERSION}")),
            &runtime,
        )
    };
    prepare().map_err(|err| format!("Acceptance assets: {err}"))?;
    let model = Model::discover(weights, &runtime, definition.kind)?;
    // Demonstrate that the pinned runtime can really initialize the production
    // non-streaming recognizer before registering the Carbon shortcut.
    drop(Native::open(&model, "en", false)?);
    Ok(model)
}

#[cfg(debug_assertions)]
#[path = "local_runtime/performance.rs"]
mod performance;
#[cfg(debug_assertions)]
pub(crate) use performance::performance_model;
#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) use performance::verify_performance_model;

unsafe extern "C" {
    fn vp_local_open(
        directory: *const c_char,
        encoder: *const c_char,
        decoder: *const c_char,
        joiner: *const c_char,
        tokens: *const c_char,
        language: *const c_char,
        version: *const c_char,
        mode: i32,
        subtitles: bool,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
    fn vp_local_close(runtime: *mut c_void);
    fn vp_local_error(runtime: *mut c_void) -> *const c_char;
    fn vp_local_feed(runtime: *mut c_void, samples: *const f32, count: i32) -> i32;
    fn vp_local_ready(runtime: *mut c_void) -> i32;
    fn vp_local_decode(runtime: *mut c_void) -> i32;
    fn vp_local_endpoint(runtime: *mut c_void) -> i32;
    fn vp_local_reset(runtime: *mut c_void) -> i32;
    fn vp_local_finish(runtime: *mut c_void) -> i32;
    fn vp_local_result(runtime: *mut c_void) -> *mut c_char;
    fn vp_local_offline(
        runtime: *mut c_void,
        samples: *const f32,
        count: i32,
        view: *mut OfflineResultView,
    ) -> *const c_void;
    fn vp_local_offline_release(runtime: *mut c_void, result: *const c_void);
    fn vp_local_free(text: *mut c_char);
}

#[derive(Default)]
#[repr(C)]
struct OfflineResultView {
    text: *const c_char,
    starts: *const f32,
    durations: *const f32,
    texts: *const *const c_char,
    count: i32,
}

struct OfflineResult<'a> {
    native: &'a Native,
    handle: *const c_void,
    view: OfflineResultView,
}

impl OfflineResult<'_> {
    fn text(&self) -> Result<&str, String> {
        if self.view.text.is_null() {
            return Err("本地识别结果缺少文字。".into());
        }
        // SAFETY: The bridge's view borrows a NUL-terminated string from this result.
        unsafe { CStr::from_ptr(self.view.text) }
            .to_str()
            .map(str::trim)
            .map_err(|_| "本地识别结果格式无效。".into())
    }

    fn append_cues(
        &self,
        cues: &mut Vec<SubtitleCue>,
        plain: &str,
        offset: usize,
        samples: usize,
    ) -> Option<()> {
        let count = usize::try_from(self.view.count).ok()?;
        if count == 0
            || count > 1500
            || self.view.starts.is_null()
            || self.view.durations.is_null()
            || self.view.texts.is_null()
        {
            return None;
        }
        // SAFETY: The pinned Sherpa ABI exposes three parallel arrays, each of
        // segment_count entries, owned by the result until it is released.
        let starts = unsafe { std::slice::from_raw_parts(self.view.starts, count) };
        let durations = unsafe { std::slice::from_raw_parts(self.view.durations, count) };
        let texts = unsafe { std::slice::from_raw_parts(self.view.texts, count) };
        let first = cues.len();
        for ((&start, &duration), &text) in starts.iter().zip(durations).zip(texts) {
            if text.is_null() {
                return None;
            }
            // SAFETY: Each non-null element is a NUL-terminated segment string.
            let text = unsafe { CStr::from_ptr(text) }.to_str().ok()?;
            let cue = SubtitleCue::from_chunk(start, duration, text, offset, samples)?;
            if cues
                .last()
                .is_some_and(|previous| previous.end_ms > cue.start_ms)
            {
                return None;
            }
            cues.push(cue);
        }
        // Segment boundaries may add or remove spaces. Do not accept cues
        // that omit, add, or substitute any of the ordinary transcript text.
        cues[first..]
            .iter()
            .flat_map(|cue| cue.text.chars())
            .filter(|ch| !ch.is_whitespace())
            .eq(plain.chars().filter(|ch| !ch.is_whitespace()))
            .then_some(())
    }
}

impl Drop for OfflineResult<'_> {
    fn drop(&mut self) {
        unsafe { vp_local_offline_release(self.native.0.as_ptr(), self.handle) }
    }
}

struct Native(NonNull<c_void>);
impl Native {
    fn open(model: &Model, language: &str, subtitles: bool) -> Result<Self, String> {
        Self::open_classified(model, language, subtitles).map_err(FileError::into_message)
    }
    fn open_classified(model: &Model, language: &str, subtitles: bool) -> Result<Self, FileError> {
        if !model.kind.supports_language(language) {
            return Err(FileError::Failed("本地转写语言不受支持。".into()));
        }
        if model.kind.gguf() {
            return gguf::open(model, language).map_err(FileError::Unavailable);
        }
        model.validate()?;
        let string = |path: &Path| {
            CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| "本地模型路径包含无效字符。".to_string())
        };
        let directory = string(&model.runtime)?;
        let encoder = string(&model.encoder)?;
        let decoder = string(&model.decoder)?;
        let joiner = model.joiner.as_deref().map(string).transpose()?;
        let tokens = string(&model.tokens)?;
        let language = CString::new(if model.kind == ModelKind::Nemotron && language == "no" {
            "nb-NO"
        } else {
            language
        })
        .unwrap();
        let version = CString::new(crate::local_models::runtime_version(&model.runtime)?).unwrap();
        let mut error = [0 as c_char; 1024];
        // SAFETY: The exact versioned C header defines all native configuration layouts.
        // Inputs remain alive until creation returns; ownership of handles stays here.
        let pointer = unsafe {
            vp_local_open(
                directory.as_ptr(),
                encoder.as_ptr(),
                decoder.as_ptr(),
                joiner.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                tokens.as_ptr(),
                language.as_ptr(),
                version.as_ptr(),
                model.kind.native_mode(),
                subtitles,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        NonNull::new(pointer).map(Self).ok_or_else(|| {
            FileError::Failed(format!(
                "无法启动本地识别：{}",
                unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
            ))
        })
    }
    fn json(pointer: *mut c_char) -> Result<String, String> {
        if pointer.is_null() {
            return Err("本地识别未返回有效结果。".into());
        }
        // SAFETY: The bridge returns a strdup allocation and exposes its matching free.
        let result = unsafe { CStr::from_ptr(pointer) }.to_bytes();
        let result = serde_json::from_slice::<serde_json::Value>(result)
            .map_err(|_| "本地识别结果格式无效。".to_string())
            .and_then(|value| {
                value["text"]
                    .as_str()
                    .map(|s| s.trim().to_owned())
                    .ok_or_else(|| "本地识别结果缺少文字。".into())
            });
        unsafe {
            vp_local_free(pointer);
        }
        result
    }
    fn last_error(&self) -> String {
        let error = unsafe { CStr::from_ptr(vp_local_error(self.0.as_ptr())) }.to_string_lossy();
        if error.is_empty() {
            return "本地识别未返回有效结果。".into();
        }
        format!("本地模型运行失败：{error}")
    }
    fn status(&self, status: i32) -> Result<i32, String> {
        if status < 0 {
            Err(self.last_error())
        } else {
            Ok(status)
        }
    }
    fn feed(&self, samples: &[f32]) -> Result<(), String> {
        self.status(unsafe {
            vp_local_feed(self.0.as_ptr(), samples.as_ptr(), samples.len() as i32)
        })?;
        Ok(())
    }
    fn decode_ready(&self, cancel: &CancellationToken) -> Result<(), String> {
        while self.status(unsafe { vp_local_ready(self.0.as_ptr()) })? != 0 {
            check_cancel(cancel)?;
            self.status(unsafe { vp_local_decode(self.0.as_ptr()) })?;
        }
        Ok(())
    }
    fn offline(&self, samples: &[f32]) -> Result<OfflineResult<'_>, String> {
        let mut view = OfflineResultView::default();
        let handle = unsafe {
            vp_local_offline(
                self.0.as_ptr(),
                samples.as_ptr(),
                samples.len() as i32,
                &mut view,
            )
        };
        if handle.is_null() {
            return Err(self.last_error());
        }
        Ok(OfflineResult {
            native: self,
            handle,
            view,
        })
    }

    fn result(&self) -> Result<String, String> {
        let pointer = unsafe { vp_local_result(self.0.as_ptr()) };
        if pointer.is_null() {
            self.status(-1)?;
        }
        Self::json(pointer)
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            vp_local_close(self.0.as_ptr());
        }
    }
}
pub(crate) const TRANSCRIPTION_CANCELLED: &str = "本地转写已取消。";

fn check_cancel(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        Err(TRANSCRIPTION_CANCELLED.into())
    } else {
        Ok(())
    }
}
#[derive(Debug)]
pub(crate) enum FileError {
    Unavailable(&'static str),
    NoSpeech,
    NoText,
    Failed(String),
}

impl From<String> for FileError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl FileError {
    fn into_message(self) -> String {
        match self {
            Self::NoSpeech => "未检测到可转写的声音，请重新录音。".into(),
            Self::NoText => "本地模型未识别出文字，可重试或重新录音。".into(),
            Self::Unavailable(reason) => reason.into(),
            Self::Failed(error) => error,
        }
    }
}

// Keep every segment private until the complete recording succeeds. A failed or
// cancelled tail must not publish the already decoded prefix, even within Session.
fn offline_transcript(
    samples: &[f32],
    cancel: &CancellationToken,
    mut decode: impl FnMut(&[f32], usize) -> Result<String, String>,
) -> Result<Transcript, String> {
    let mut transcript = Transcript::default();
    let mut offset = 0;
    while offset < samples.len() {
        check_cancel(cancel)?;
        let count = quiet_split(&samples[offset..]);
        let segment = &samples[offset..offset + count];
        decode_segment(&mut transcript, segment, cancel, || decode(segment, offset))?;
        offset += count;
    }
    Ok(transcript)
}

fn decode_segment(
    transcript: &mut Transcript,
    segment: &[f32],
    cancel: &CancellationToken,
    decode: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    if segment.iter().any(|s| s.abs() > 0.0001) {
        let text = decode()?;
        check_cancel(cancel)?;
        transcript.commit(&text);
    }
    Ok(())
}

struct Session {
    native: Native,
    kind: ModelKind,
    resampler: Resampler,
    transcript: Transcript,
    offline: Vec<f32>,
    heard_audio: bool,
    subtitles: bool,
    timed: Option<Native>,
}
impl Session {
    fn new(model: &Model, language: &str, cancel: &CancellationToken) -> Result<Self, String> {
        Self::with_subtitles(model, language, cancel, false).map_err(FileError::into_message)
    }

    fn with_subtitles(
        model: &Model,
        language: &str,
        cancel: &CancellationToken,
        subtitles: bool,
    ) -> Result<Self, FileError> {
        check_cancel(cancel)?;
        let subtitles = subtitles && model.supports_subtitles();
        let native = Native::open_classified(model, language, false);
        check_cancel(cancel)?;
        let native = native?;
        let timed = if subtitles {
            // Timestamp mode can change recognized text. It must never replace
            // the ordinary recognizer, even if it is the only mode that has cues.
            Native::open(model, language, true).ok()
        } else {
            None
        };
        check_cancel(cancel)?;
        Ok(Self::from_native(native, model.kind, subtitles, timed))
    }

    fn from_native(
        native: Native,
        kind: ModelKind,
        subtitles: bool,
        timed: Option<Native>,
    ) -> Self {
        Self {
            native,
            kind,
            resampler: Resampler::default(),
            transcript: Transcript::default(),
            offline: vec![],
            heard_audio: false,
            subtitles,
            timed,
        }
    }
    fn push(
        &mut self,
        packet: Packet,
        cancel: &CancellationToken,
        partial: &mut impl FnMut(String),
    ) -> Result<(), String> {
        check_cancel(cancel)?;
        let samples = self.resampler.push(packet)?;
        self.accept(&samples, cancel, partial)
    }
    fn accept(
        &mut self,
        samples: &[f32],
        cancel: &CancellationToken,
        partial: &mut impl FnMut(String),
    ) -> Result<(), String> {
        check_cancel(cancel)?;
        self.heard_audio |= samples.iter().any(|s| s.abs() > 0.0001);
        match self.kind {
            ModelKind::Paraformer | ModelKind::ParakeetUnified | ModelKind::Nemotron => {
                if !samples.is_empty() {
                    self.native.feed(samples)?;
                    self.native.decode_ready(cancel)?;
                    let text = self.native.result()?;
                    if self
                        .native
                        .status(unsafe { vp_local_endpoint(self.native.0.as_ptr()) })?
                        != 0
                    {
                        self.transcript.commit(&text);
                        self.native
                            .status(unsafe { vp_local_reset(self.native.0.as_ptr()) })?;
                        partial(self.transcript.current(""));
                    } else {
                        partial(self.transcript.current(&text));
                    }
                }
            }
            ModelKind::Whisper
            | ModelKind::GgufWhisper
            | ModelKind::GgufSenseVoice
            | ModelKind::WhisperTurbo
            | ModelKind::SenseVoice
            | ModelKind::ParakeetTdtV3
            | ModelKind::ParakeetTdtV2 => {
                if self.offline.len() + samples.len() > MAX_SAMPLES {
                    return Err("本地音频超过 180 秒。".into());
                }
                self.offline.extend_from_slice(samples);
            }
        }
        Ok(())
    }
    fn transcribe_file(
        &mut self,
        path: &Path,
        cancel: &CancellationToken,
        mut partial: impl FnMut(String),
    ) -> Result<FileTranscript, FileError> {
        crate::audio::read_pcm(path, |packet| self.push(packet, cancel, &mut partial))?;
        self.finish_file(cancel, &mut partial)
    }

    fn finish(
        &mut self,
        cancel: &CancellationToken,
        partial: &mut impl FnMut(String),
    ) -> Result<String, FileError> {
        self.finish_file(cancel, partial).map(|result| result.text)
    }

    fn finish_file(
        &mut self,
        cancel: &CancellationToken,
        partial: &mut impl FnMut(String),
    ) -> Result<FileTranscript, FileError> {
        let tail = self.resampler.finish()?;
        self.accept(&tail, cancel, partial)?;
        if !self.heard_audio {
            return Err(FileError::NoSpeech);
        }
        let mut subtitles = self.subtitles.then(Vec::new);
        let mut timed = self.timed.as_ref();
        match self.kind {
            ModelKind::Paraformer | ModelKind::ParakeetUnified | ModelKind::Nemotron => {
                let padding = vec![0.0; RATE * 8 / 10];
                // Flush the final model context before InputFinished. Padding is never
                // endpoint-committed separately, so the last segment is appended once.
                self.native.feed(&padding)?;
                self.native
                    .status(unsafe { vp_local_finish(self.native.0.as_ptr()) })?;
                self.native.decode_ready(cancel)?;
                self.transcript.commit(&self.native.result()?);
            }
            ModelKind::Whisper
            | ModelKind::GgufWhisper
            | ModelKind::GgufSenseVoice
            | ModelKind::WhisperTurbo
            | ModelKind::SenseVoice
            | ModelKind::ParakeetTdtV3
            | ModelKind::ParakeetTdtV2 => {
                self.transcript = offline_transcript(&self.offline, cancel, |samples, offset| {
                    let count = samples.len();
                    let result = self.native.offline(samples)?;
                    let text = result.text()?;
                    if let (Some(recognizer), Some(cues)) = (timed, subtitles.as_mut())
                        && !text.is_empty()
                    {
                        check_cancel(cancel)?;
                        if recognizer
                            .offline(samples)
                            .ok()
                            .and_then(|segments| segments.append_cues(cues, text, offset, count))
                            .is_none()
                        {
                            // Continue ordinary decoding, but do not spend any
                            // more time on this file's already incomplete SRT.
                            cues.clear();
                            timed = None;
                        }
                    }
                    Ok(text.to_owned())
                })?;
            }
        }
        check_cancel(cancel)?;
        let text = self.transcript.current("");
        if text.trim().is_empty() {
            return Err(FileError::NoText);
        }
        Ok(FileTranscript { text, subtitles })
    }
}

pub fn transcribe_live(
    model: &Model,
    language: &str,
    incoming: Incoming,
    cancel: &CancellationToken,
    partial: impl FnMut(String),
) -> Result<String, String> {
    if !matches!(model.kind, ModelKind::Whisper) {
        return receive_live(
            &mut Session::new(model, language, cancel)?,
            incoming,
            cancel,
            partial,
        );
    }
    live_whisper::recognize(&incoming, cancel, || {
        let native = Native::open(model, language, false)?;
        Ok(move |samples: &[f32]| Ok(native.offline(samples)?.text()?.to_owned()))
    })
    .map_err(|error| live_error(error, &incoming))
}

fn receive_live(
    session: &mut Session,
    incoming: Incoming,
    cancel: &CancellationToken,
    mut partial: impl FnMut(String),
) -> Result<String, String> {
    receive_packets(&incoming, cancel, |packet| {
        session.push(packet, cancel, &mut partial)
    })?;
    session
        .finish(cancel, &mut partial)
        .map_err(|error| live_error(error, &incoming))
}

fn live_error(error: FileError, incoming: &Incoming) -> String {
    match error {
        FileError::NoSpeech if !incoming.retry_recording => "未检测到可转写的声音。".into(),
        FileError::NoText if !incoming.retry_recording => "本地模型未识别出文字。".into(),
        error => error.into_message(),
    }
}

fn receive_packets(
    incoming: &Incoming,
    cancel: &CancellationToken,
    mut consume: impl FnMut(Packet) -> Result<(), String>,
) -> Result<(), String> {
    loop {
        check_cancel(cancel)?;
        incoming.check()?;
        match incoming.receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(packet) => consume(packet)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return incoming.completed(),
        }
    }
}

pub fn transcribe_file(
    model: &Model,
    language: &str,
    path: &Path,
    cancel: &CancellationToken,
    partial: impl FnMut(String),
) -> Result<String, String> {
    Session::new(model, language, cancel)
        .map_err(FileError::from)
        .and_then(|mut session| session.transcribe_file(path, cancel, partial))
        .map(|result| result.text)
        .map_err(FileError::into_message)
}

pub(crate) fn transcribe_file_classified(
    model: &Model,
    language: &str,
    path: &Path,
    cancel: &CancellationToken,
    subtitles: bool,
) -> Result<FileTranscript, FileError> {
    Session::with_subtitles(model, language, cancel, subtitles)?.transcribe_file(
        path,
        cancel,
        |_| {},
    )
}

#[cfg(target_arch = "aarch64")]
pub(crate) struct BatchRecognizer<'a> {
    model: &'a Model,
    language: &'a str,
    subtitles: bool,
    ready: Option<Session>,
}

#[cfg(target_arch = "aarch64")]
impl<'a> BatchRecognizer<'a> {
    pub(crate) fn open(
        model: &'a Model,
        language: &'a str,
        cancel: &CancellationToken,
        subtitles: bool,
    ) -> Result<Self, FileError> {
        Ok(Self {
            model,
            language,
            subtitles,
            ready: Some(Session::with_subtitles(model, language, cancel, subtitles)?),
        })
    }

    pub(crate) fn transcribe(
        &mut self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<FileTranscript, FileError> {
        let mut session = match self.ready.take() {
            Some(session) => session,
            None => Session::with_subtitles(self.model, self.language, cancel, self.subtitles)?,
        };
        let result = session.transcribe_file(path, cancel, |_| {});
        // Offline decoding creates a fresh native stream for each segment. The
        // other recognizers own a stream that cannot be reused after InputFinished.
        // Drop a failed native session rather than carrying it into the next file.
        if !self.model.kind.streaming()
            && matches!(result, Ok(_) | Err(FileError::NoSpeech | FileError::NoText))
        {
            self.ready = Some(Session::from_native(
                session.native,
                self.model.kind,
                session.subtitles,
                session.timed,
            ));
        }
        result
    }
}

/// Test actual runtime initialization and one decode using generated silence.
/// No model output is retained and no microphone or recording file is opened.
pub(crate) fn probe(
    model: &Model,
    language: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    check_cancel(cancel)?;
    let native = Native::open(model, language, false)?;
    check_cancel(cancel)?;
    let silence = vec![0.0; RATE];
    match model.kind {
        ModelKind::Paraformer | ModelKind::ParakeetUnified | ModelKind::Nemotron => {
            native.feed(&silence)?;
            native.status(unsafe { vp_local_finish(native.0.as_ptr()) })?;
            native.decode_ready(cancel)?;
            native.result()?;
        }
        ModelKind::Whisper
        | ModelKind::GgufWhisper
        | ModelKind::GgufSenseVoice
        | ModelKind::WhisperTurbo
        | ModelKind::SenseVoice
        | ModelKind::ParakeetTdtV3
        | ModelKind::ParakeetTdtV2 => {
            native.offline(&silence)?.text()?;
        }
    }
    check_cancel(cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gguf_late_segment_failure_or_cancellation_discards_the_prefix() {
        let samples = vec![0.25; 36 * RATE];
        for outcome in ["error", "cancel", "ok"] {
            let cancel = CancellationToken::new();
            let mut offsets = Vec::new();
            let result = offline_transcript(&samples, &cancel, |_, offset| {
                offsets.push(offset);
                if offset == 0 {
                    return Ok("London fox".into());
                }
                match outcome {
                    "error" => return Err("tail failed".into()),
                    "cancel" => cancel.cancel(),
                    _ => {}
                }
                Ok("train dreams".into())
            })
            .map(|text| text.current(""));
            assert_eq!(offsets, [0, 25 * RATE + RATE / 20]);
            match outcome {
                "error" => assert_eq!(result, Err("tail failed".into())),
                "cancel" => assert_eq!(result, Err(TRANSCRIPTION_CANCELLED.into())),
                _ => assert_eq!(result.unwrap(), "London fox train dreams"),
            }
        }
    }

    #[test]
    fn null_native_result_never_becomes_an_empty_success() {
        assert!(Native::json(std::ptr::null_mut()).is_err());
    }

    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    #[test]
    fn native_single_and_batch_decode_with_offline_recognizer_reuse() {
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let (_, libraries) = app_engine::fixture_catalog_with_runtime(
            temp.path(),
            crate::local_models::RUNTIME_VERSION,
        );
        let directory = temp.path().join("whisper-tiny");
        fs::create_dir(&directory).unwrap();
        for name in [
            "tiny-encoder.int8.onnx",
            "tiny-decoder.int8.onnx",
            "tiny-tokens.txt",
        ] {
            fs::write(directory.join(name), [1]).unwrap();
        }
        let model = Model::discover(
            directory,
            libraries[0].parent().unwrap(),
            ModelKind::Whisper,
        )
        .unwrap();
        let wave = temp.path().join("first.wav");
        let later = temp.path().join("second.wav");
        let incomplete = temp.path().join("incomplete.wav");
        let audio = crate::plugin_runtime::wav(&[0.25; 16000]).unwrap();
        fs::write(&wave, &audio).unwrap();
        fs::write(&later, audio).unwrap();
        fs::write(
            &incomplete,
            crate::plugin_runtime::wav(&[0.25; 32000]).unwrap(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(
            transcribe_file(&model, "en", &wave, &cancel, |_| {}).unwrap(),
            "synthetic offline"
        );
        let (input, incoming) = crate::local_audio::channel();
        for _ in 0..62 {
            input
                .send(Packet {
                    rate: RATE as f64,
                    channels: 1,
                    samples: vec![0.25; 8000],
                })
                .unwrap();
        }
        input.finish();
        assert_eq!(
            transcribe_live(&model, "en", incoming, &cancel, |_| {
                panic!("Whisper Tiny must never publish a partial transcript")
            })
            .unwrap(),
            "synthetic offline synthetic offline"
        );
        let mut batch = BatchRecognizer::open(&model, "en", &cancel, true).unwrap();
        let first = batch.transcribe(&wave, &cancel).unwrap();
        assert_eq!(first.text, "synthetic offline");
        let cues = first.subtitles.as_deref().unwrap();
        assert_eq!(
            cues.iter()
                .map(|cue| (cue.start_ms, cue.end_ms, cue.text.as_str()))
                .collect::<Vec<_>>(),
            [(200, 400, "synthetic"), (600, 900, "offline")]
        );
        let missing = batch.transcribe(&incomplete, &cancel).unwrap();
        assert_eq!(missing.text, first.text);
        assert_eq!(missing.subtitles.as_deref(), Some([].as_slice()));
        let plain = transcribe_file_classified(&model, "en", &incomplete, &cancel, false).unwrap();
        assert_eq!(plain, FileTranscript::plain(first.text.as_str()));
        // A new recognizer would reopen model files. The next file uses both
        // loaded offline recognizers, with fresh streams, even after a bad cue.
        fs::remove_file(&model.encoder).unwrap();
        assert_eq!(batch.transcribe(&later, &cancel).unwrap(), first);
        assert!(transcribe_file(&model, "en", &later, &cancel, |_| {}).is_err());
    }

    #[test]
    fn native_bridge_rejects_unknown_modes_before_loading_libraries() {
        let mut error = [0 as c_char; 256];
        let pointer = unsafe {
            vp_local_open(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                99,
                false,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        assert!(pointer.is_null());
        assert!(
            unsafe { CStr::from_ptr(error.as_ptr()) }
                .to_str()
                .unwrap()
                .contains("Unsupported local model mode: 99")
        );
    }
    #[test]
    fn cancelled_probe_does_not_open_even_missing_model_files() {
        let model = Model {
            managed: false,
            kind: ModelKind::Whisper,
            directory: "/nonexistent-synthetic-model".into(),
            runtime: "/nonexistent-synthetic-runtime".into(),
            encoder: "/nonexistent-synthetic-encoder".into(),
            decoder: "/nonexistent-synthetic-decoder".into(),
            joiner: None,
            tokens: "/nonexistent-synthetic-tokens".into(),
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(probe(&model, "", &cancel), Err("本地转写已取消。".into()));
    }
    #[test]
    #[ignore = "explicit installed-model synthetic silence test; no microphone, auth or network"]
    fn installed_models_decode_synthetic_probe() {
        let own_root = std::env::var_os("VOICEPORT_TEST_MODELS_ROOT").map(std::path::PathBuf::from);
        let root = own_root.clone().unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
                .join("Library/Application Support/orca/speech-models")
        });
        assert!(root.is_absolute());
        let runtime = own_root
            .map(|root| root.join(format!("runtime-{}", crate::local_models::RUNTIME_VERSION)))
            .unwrap_or_else(|| crate::local_models::RUNTIME_DIRECTORY.into());
        let ids = std::env::var("VOICEPORT_TEST_MODEL")
            .map(|id| vec![id])
            .unwrap_or_else(|_| {
                vec![
                    crate::local_models::PARAFORMER.into(),
                    crate::local_models::WHISPER.into(),
                ]
            });
        for id in ids {
            let catalog = crate::local_models::Catalog::discover(
                &root,
                &runtime,
                &id,
                std::env::consts::ARCH,
            );
            let crate::local_models::SessionSource::Local(model) = catalog.snapshot(&id).unwrap()
            else {
                panic!("expected installed model");
            };
            for language in ["", "zh", "en"]
                .into_iter()
                .filter(|language| model.kind.supports_language(language))
            {
                let start = std::time::Instant::now();
                probe(&model, language, &CancellationToken::new()).unwrap();
                println!(
                    "synthetic silence {id} language={language:?}: {} ms",
                    start.elapsed().as_millis()
                );
            }
        }
    }
    #[test]
    #[ignore = "explicit new-model ASR using hash-pinned public WAV and dedicated model root; no microphone or network"]
    fn expanded_model_transcribes_pinned_public_fixture() {
        use std::io::Read;
        let root = std::path::PathBuf::from(
            std::env::var_os("VOICEPORT_TEST_MODELS_ROOT").expect("dedicated model root"),
        );
        let fixture = std::path::PathBuf::from(
            std::env::var_os("VOICEPORT_TEST_PUBLIC_WAV").expect("pinned public WAV path"),
        );
        assert!(root.is_absolute() && fixture.is_absolute());
        let id = std::env::var("VOICEPORT_TEST_MODEL").expect("explicit expanded model ID");
        assert!(matches!(
            id.as_str(),
            crate::local_models::PARAFORMER
                | crate::local_models::WHISPER
                | crate::local_models::SENSEVOICE
                | crate::local_models::WHISPER_TURBO
                | crate::local_models::PARAKEET_TDT_V3
                | crate::local_models::PARAKEET_TDT_V2
                | crate::local_models::PARAKEET_UNIFIED
                | crate::local_models::NEMOTRON
        ));
        let mut bytes = vec![];
        std::fs::File::open(&fixture)
            .unwrap()
            .take(1_000_001)
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes.len(), 212044);
        // Official whisper-tiny revision 65176e2deb88badc814a94058666cadccc29b61c,
        // test_wavs/0.wav. Existing production fixture tests independently expect "yellow".
        let digest: String = ring::digest::digest(&ring::digest::SHA256, &bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            digest,
            "6bc58a4efdf20daac252b6b1502632601a71efe0308f6757dc1eda34891a7e4f"
        );
        assert_eq!(&bytes[..12], b"RIFF\x44\x3c\x03\x00WAVE");
        let runtime = root.join(format!("runtime-{}", crate::local_models::RUNTIME_VERSION));
        let catalog =
            crate::local_models::Catalog::discover(&root, &runtime, &id, std::env::consts::ARCH);
        let crate::local_models::SessionSource::Local(model) = catalog.snapshot(&id).unwrap()
        else {
            panic!("local model")
        };
        let mut partials = vec![];
        let started = std::time::Instant::now();
        let text = transcribe_file(&model, "en", &fixture, &CancellationToken::new(), |text| {
            partials.push(text)
        })
        .unwrap();
        assert!(!text.trim().is_empty());
        assert!(
            text.to_lowercase().contains("yellow"),
            "unexpected public fixture ASR: {text}"
        );
        if model.kind.streaming() {
            assert!(
                partials.iter().any(|text| !text.trim().is_empty()),
                "streaming preview missing"
            );
        } else {
            assert!(
                partials.is_empty(),
                "offline models must not claim streaming previews"
            );
        }
        let (input, incoming) = crate::local_audio::channel();
        crate::audio::read_pcm(&fixture, |packet| input.send(packet)).unwrap();
        input.finish();
        let live =
            transcribe_live(&model, "en", incoming, &CancellationToken::new(), |_| {}).unwrap();
        assert_eq!(live, text, "queued capture and file retry route must agree");
        println!(
            "PUBLIC FIXTURE ASR {id}: {text:?}; file+queued-capture {:?}",
            started.elapsed()
        );
    }
    #[test]
    #[ignore = "explicit public model fixture inference, no microphone or auth"]
    fn installed_models_transcribe_public_fixture_through_production_path() {
        let catalog = crate::local_models::Catalog::system(crate::local_models::CHATGPT);
        let home = std::env::var_os("HOME").unwrap();
        let fixture = std::path::PathBuf::from(home)
            .join("Library/Application Support/orca/speech-models/whisper-tiny/test_wavs/0.wav");
        for id in [
            crate::local_models::PARAFORMER,
            crate::local_models::WHISPER,
        ] {
            let crate::local_models::SessionSource::Local(model) = catalog.snapshot(id).unwrap()
            else {
                panic!("missing installed model")
            };
            let mut partials = vec![];
            let text = transcribe_file(&model, "en", &fixture, &CancellationToken::new(), |text| {
                partials.push(text)
            })
            .unwrap();
            println!(
                "DEVELOPMENT SELF-CHECK {id}: final={text:?}; partial_count={}",
                partials.len()
            );
            assert!(
                text.to_lowercase().contains("yellow"),
                "unexpected fixture transcription: {text}"
            );
            if id == crate::local_models::PARAFORMER {
                assert!(partials.iter().any(|p| !p.trim().is_empty()));
            } else {
                assert!(partials.is_empty());
            }
            let (input, incoming) = crate::local_audio::channel();
            // Stopping before model creation must still drain the complete queued tail.
            crate::audio::read_pcm(&fixture, |packet| input.send(packet)).unwrap();
            input.finish();
            let live =
                transcribe_live(&model, "en", incoming, &CancellationToken::new(), |_| {}).unwrap();
            assert_eq!(live, text);
            if model.kind == ModelKind::Paraformer {
                let (input, incoming) = crate::local_audio::channel();
                crate::audio::read_pcm(&fixture, |packet| input.send(packet)).unwrap();
                for _ in 0..6 {
                    input
                        .send(Packet {
                            rate: 16000.,
                            channels: 1,
                            samples: vec![0.; 8000],
                        })
                        .unwrap();
                }
                crate::audio::read_pcm(&fixture, |packet| input.send(packet)).unwrap();
                input.finish();
                let mut accumulated = vec![];
                let repeated =
                    transcribe_live(&model, "en", incoming, &CancellationToken::new(), |text| {
                        accumulated.push(text)
                    })
                    .unwrap();
                assert_eq!(
                    repeated.to_lowercase().matches("yellow").count(),
                    2,
                    "endpoint segments duplicated or lost: {repeated}"
                );
                assert!(
                    accumulated
                        .iter()
                        .any(|text| text.to_lowercase().matches("yellow").count() == 2)
                );
                println!("DEVELOPMENT SELF-CHECK endpoint accumulation: {repeated:?}");
            }
            let fixture8k = fixture.with_file_name("8k.wav");
            let result8k =
                transcribe_file(&model, "en", &fixture8k, &CancellationToken::new(), |_| {})
                    .unwrap();
            println!(
                "DEVELOPMENT SELF-CHECK {id}: 8k_final={result8k:?}; live stop-flush equals file result"
            );
            assert!(result8k.to_lowercase().contains("thought"));
            let (input, incoming) = crate::local_audio::channel();
            input
                .send(Packet {
                    rate: 16000.,
                    channels: 1,
                    samples: vec![0.; 1600],
                })
                .unwrap();
            input.finish();
            assert!(
                transcribe_live(&model, "", incoming, &CancellationToken::new(), |_| {})
                    .unwrap_err()
                    .contains("声音")
            );
        }
    }
}
