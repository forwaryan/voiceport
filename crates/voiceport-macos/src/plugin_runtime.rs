//! Batch adapters run only on a worker. HTTP has no access to ChatGPT auth.
use crate::{
    controller::failed_retry::Deadline,
    local_audio::{MAX_SAMPLES, Resampler},
    plugin_credentials::{Keychain, Secrets},
    plugin_process::{Custody, Failure},
    plugins::{Adapter, Manifest, Source, Store, validate_endpoint},
};
use std::{collections::BTreeMap, path::Path, time::Duration};
use voiceport_control::trace::{
    TranscriptionReason as Reason, TranscriptionSource as TraceSource, TranscriptionStage as Stage,
};
use voiceport_core::{CancellationToken, Error, RequestFailure};
pub const MAX_RESPONSE: usize = 1_000_000;
pub const MAX_WAV: usize = 44 + 180 * 16000 * 2;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub manifest: Manifest,
    pub source: Source,
    pub secrets: Option<Secrets>,
}
#[derive(Clone, Copy)]
pub(crate) struct Dispatch<'a> {
    pub cancel: &'a CancellationToken,
    pub retry_deadline: Option<&'a Deadline>,
}
impl<'a> Dispatch<'a> {
    pub(crate) fn without_deadline(cancel: &'a CancellationToken) -> Self {
        Self {
            cancel,
            retry_deadline: None,
        }
    }

    fn check(self) -> Result<(), String> {
        match self.retry_deadline {
            Some(deadline) => Deadline::check(Some(deadline), self.cancel),
            None => check(self.cancel),
        }
    }
}
impl Snapshot {
    pub fn configured(store: &Store, source: &Source) -> Result<Self, String> {
        let manifest = store.validate_source(source)?;
        Ok(Self {
            manifest,
            source: source.clone(),
            secrets: None,
        })
    }
    pub fn pin(mut self) -> Result<Self, String> {
        self.secrets = Some(Secrets::pin(&self.source.credential_refs, &Keychain)?);
        Ok(self)
    }
    pub(crate) fn trace_source(&self) -> TraceSource {
        match self.manifest.adapter {
            Adapter::Http => TraceSource::HttpPlugin,
            Adapter::Jsonl => TraceSource::JsonlPlugin,
            Adapter::Chatgpt => TraceSource::Chatgpt,
            _ => TraceSource::OnDevice,
        }
    }
    pub(crate) fn transcribe(
        &self,
        path: &Path,
        language: &str,
        dispatch: Dispatch<'_>,
        custody: &Custody,
    ) -> Result<String, Failure> {
        let wav = convert_with_dispatch(path, dispatch).map_err(|message| {
            Failure::classified(
                message,
                self.trace_source(),
                Stage::Preparation,
                Reason::Local,
            )
        })?;
        self.execute(wav, language, dispatch, custody)
    }
    pub(crate) fn execute(
        &self,
        wav: Vec<u8>,
        language: &str,
        dispatch: Dispatch<'_>,
        custody: &Custody,
    ) -> Result<String, Failure> {
        dispatch.check()?;
        let auth = |message| {
            Failure::classified(
                message,
                self.trace_source(),
                Stage::Authentication,
                Reason::Authentication,
            )
        };
        let secrets = self
            .secrets
            .as_ref()
            .ok_or_else(|| auth("来源凭据尚未固定。".into()))?;
        secrets.check(&Keychain).map_err(auth)?;
        if wav.len() > MAX_WAV {
            return Err("音频超过 180 秒限制。".into());
        }
        let mut config = self.source.config.clone();
        config.extend(secrets.values());
        let result = match self.manifest.adapter {
            Adapter::Http => {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| "无法启动 HTTP 转写任务。")?;
                runtime.block_on(http(
                    &config,
                    wav,
                    language,
                    dispatch,
                    Duration::from_secs(110),
                    Duration::from_secs(30),
                ))
            }
            Adapter::Jsonl => crate::plugin_process::execute_owned(
                &self.manifest,
                &config,
                &wav,
                language,
                dispatch.cancel,
                Duration::from_secs(110),
                custody,
            ),
            _ => Err("此来源的插件不支持通用批量派发。".into()),
        };
        redact_result(result, secrets).map_err(|mut error| {
            if error.evidence.is_none() {
                let stage = if self.manifest.adapter == Adapter::Jsonl {
                    Stage::Plugin
                } else {
                    Stage::Preparation
                };
                error.evidence = Some(voiceport_control::trace::TranscriptionFailure {
                    source: self.trace_source(),
                    stage,
                    reason: Reason::Local,
                    http_status: None,
                });
            }
            error
        })
    }
}
fn redact_result(result: Result<String, Failure>, secrets: &Secrets) -> Result<String, Failure> {
    result
        .map(|text| secrets.redact(&text))
        .map_err(|mut error| {
            error.message = secrets.redact(&error.message);
            if let Some(owner) = &error.cleanup {
                owner.remember_failure(&error.message);
            }
            error
        })
}
pub fn check(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        Err("转写已取消。".into())
    } else {
        Ok(())
    }
}
pub fn convert(path: &Path, cancel: &CancellationToken) -> Result<Vec<u8>, String> {
    convert_with_dispatch(path, Dispatch::without_deadline(cancel))
}
fn convert_with_dispatch(path: &Path, dispatch: Dispatch<'_>) -> Result<Vec<u8>, String> {
    dispatch.check()?;
    let mut resampler = Resampler::default();
    let mut samples = vec![];
    crate::audio::read_pcm(path, |packet| {
        dispatch.check()?;
        let out = resampler.push(packet)?;
        if samples.len() + out.len() > MAX_SAMPLES {
            return Err("音频超过 180 秒。".into());
        }
        samples.extend(out);
        Ok(())
    })?;
    samples.extend(resampler.finish()?);
    dispatch.check()?;
    wav(&samples)
}
pub fn wav(samples: &[f32]) -> Result<Vec<u8>, String> {
    if samples.is_empty() || samples.len() > MAX_SAMPLES || samples.iter().any(|s| !s.is_finite()) {
        return Err("音频为空、超过 180 秒或含无效采样。".into());
    }
    let count = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(count as usize + 44);
    bytes.extend(b"RIFF");
    bytes.extend((count + 36).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(32000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(count.to_le_bytes());
    for sample in samples {
        bytes.extend(
            ((sample.clamp(-1., 1.) * 32768.)
                .round()
                .clamp(-32768., 32767.) as i16)
                .to_le_bytes(),
        );
    }
    Ok(bytes)
}
pub fn sample() -> Vec<u8> {
    wav(&vec![0.; 16000]).expect("fixed silent sample")
}
async fn http(
    config: &BTreeMap<String, String>,
    wav: Vec<u8>,
    language: &str,
    dispatch: Dispatch<'_>,
    timeout: Duration,
    read_timeout: Duration,
) -> Result<String, Failure> {
    dispatch.check()?;
    if wav.len() > MAX_WAV {
        return Err("音频超过大小限制。".into());
    }
    let endpoint = validate_endpoint(config.get("endpoint").ok_or("未配置转写地址。")?)?;
    let model = config
        .get("model")
        .filter(|s| !s.trim().is_empty())
        .ok_or("未配置模型标识。")?;
    let language = match language {
        "" => None,
        code if voiceport_core::language::supported(code) => Some(code.to_owned()),
        _ => return Err("语言代码无效。".into()),
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .read_timeout(read_timeout)
        .build()
        .map_err(|_| "无法建立转写连接。")?;
    let part = reqwest::multipart::Part::bytes(wav)
        .file_name("dictation.wav")
        .mime_str("audio/wav")
        .map_err(|_| "无法创建音频请求。")?;
    let mut form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", model.clone())
        .text("response_format", "json");
    if let Some(language) = language {
        form = form.text("language", language);
    }
    #[cfg(test)]
    let synthetic = endpoint.host_str() == Some("example.invalid");
    let mut request = client.post(endpoint).multipart(form);
    if let Some(key) = config.get("api_key").filter(|s| !s.is_empty()) {
        let mut header =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
                Failure::classified(
                    "来源密钥格式无效，请检查来源凭据。",
                    TraceSource::HttpPlugin,
                    Stage::Authentication,
                    Reason::Authentication,
                )
            })?;
        header.set_sensitive(true);
        request = request.header(reqwest::header::AUTHORIZATION, header);
    }
    let failure = |error| Failure::request(TraceSource::HttpPlugin, error);
    let invalid = |message: String| {
        Failure::classified(
            message,
            TraceSource::HttpPlugin,
            Stage::Response,
            Reason::InvalidResponse,
        )
    };
    let operation = async {
        dispatch.check()?;
        // The synthetic endpoint must never reach the network, even if the deadline is lost.
        #[cfg(test)]
        if synthetic {
            return Ok("synthetic response".into());
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| failure(RequestFailure::from_send(error)))?;
        if !response.status().is_success() {
            return Err(failure(RequestFailure::Response(Error::Service(
                response.status().as_u16(),
            ))));
        }
        if response
            .content_length()
            .is_some_and(|s| s > MAX_RESPONSE as u64)
        {
            return Err(invalid("转写响应超过大小限制。".into()));
        }
        let mut body = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| failure(RequestFailure::from_read(error)))?
        {
            if chunk.len() > MAX_RESPONSE - body.len() {
                return Err(invalid("转写响应超过大小限制。".into()));
            }
            body.extend_from_slice(&chunk);
        }
        parse_response(&body).map_err(invalid)
    };
    tokio::select! {biased; _=dispatch.cancel.cancelled()=>Err("转写已取消。".into()),result=operation=>result}
}
fn parse_response(bytes: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "转写响应不是合法 JSON 对象。")?;
    value
        .as_object()
        .and_then(|o| o.get("text"))
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_owned())
        .ok_or_else(|| "转写响应缺少字符串 text。".into())
}
#[cfg(test)]
mod cleanup_redaction_tests {
    use super::*;
    struct SyntheticCredentials;
    impl crate::plugin_credentials::Credentials for SyntheticCredentials {
        fn get(&self, reference: &str) -> Result<String, String> {
            assert_eq!(reference, "synthetic-reference");
            Ok("synthetic-secret".into())
        }
    }
    #[test]
    fn redaction_preserves_typed_cleanup_owner_and_ordinary_results() {
        let secrets = Secrets::pin(
            &BTreeMap::from([("api_key".into(), "synthetic-reference".into())]),
            &SyntheticCredentials,
        )
        .unwrap();
        let child = crate::plugin_process::cleanup_fixture::PendingChild::new();
        let error = redact_result(
            Err(Failure {
                message: "插件转写超时。synthetic-secret".into(),
                evidence: None,
                cleanup: Some(child.custody.clone()),
            }),
            &secrets,
        )
        .unwrap_err();
        assert_eq!(error.message, "插件转写超时。[redacted]");
        assert!(error.cleanup.as_ref().unwrap().same_owner(&child.custody));
        assert_eq!(child.custody.failure_message(), error.message);
        assert!(!format!("{error:?}").contains("synthetic-secret"));
        assert_eq!(
            redact_result(Ok("synthetic-secret".into()), &secrets).unwrap(),
            "[redacted]"
        );
        let ordinary = redact_result(Err("synthetic-secret".into()), &secrets).unwrap_err();
        assert_eq!(ordinary.message, "[redacted]");
        assert!(ordinary.cleanup.is_none());
        child.terminate();
        assert!(child.custody.observe_once());
    }
}
#[cfg(test)]
mod tests;
