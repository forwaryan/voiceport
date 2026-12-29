//! Presentation metadata for the visible GUI result. No transcript or audio is stored here.
use super::{Catalog, SessionSource};
use crate::plugins::{Adapter, validate_endpoint};
use crate::{local_models::Model, local_runtime::AppModelInputs};
use std::net::IpAddr;
use voiceport_control::{GuiDictationDiagnostics, GuiDictationReceipt};

#[derive(Default)]
pub(crate) struct GuiResultContext {
    pub(crate) source: Option<String>,
    pub(super) source_id: String,
    pub(crate) target: Option<String>,
    pub(crate) target_bundle_id: Option<String>,
    pub(crate) without_history: bool,
    pub(super) app_rule: Option<String>,
    pub(super) app_local_title: Option<String>,
    pub(super) app_source_issue: Option<String>,
    pub(crate) text_issue: Option<String>,
    pub(super) transcription_issue: Option<(&'static str, String)>,
    pub(super) failed_app_binding: Option<FailedAppBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailedAppRule {
    pub(crate) bundle_id: String,
    pub(crate) scene: String,
    pub(crate) issue: String,
}

pub(super) struct FailedAppBinding {
    pub(super) bundle: String,
    pub(super) scene: String,
    pub(super) model: Option<FailedAppModel>,
}

pub(super) struct FailedAppModel {
    pub(super) source_id: String,
    pub(super) language: String,
    pub(super) preparation: FailedAppPreparation,
}

pub(super) enum FailedAppPreparation {
    Preflight,
    Stage(Model, Option<AppModelInputs>),
}

impl SessionSource {
    pub(super) fn trace_source(&self) -> voiceport_control::trace::TranscriptionSource {
        use voiceport_control::trace::TranscriptionSource;
        match self {
            Self::ChatGpt => TranscriptionSource::Chatgpt,
            Self::Local(_) => TranscriptionSource::OnDevice,
            Self::Plugin(plugin) => plugin.trace_source(),
        }
    }
}

impl GuiResultContext {
    /// The delivery label can describe a later foreground app. Only the frozen ID
    /// identifies the dictionary scope and is safe to show at confirmation.
    pub(crate) fn source_id(&self) -> &str {
        &self.source_id
    }

    pub(crate) fn correction_target(&self) -> Result<&str, String> {
        self.target_bundle_id
            .as_deref()
            .ok_or_else(|| "本轮缺少原目标应用的 Bundle ID，无法保存纠错。".into())
    }

    pub(super) fn at_start(
        source: &SessionSource,
        language: &str,
        catalog: &Catalog,
        source_id: &str,
        app_local: bool,
    ) -> Self {
        let descriptor = source.descriptor();
        let title = catalog
            .entries
            .iter()
            .find(|entry| entry.id == source_id)
            .map_or(descriptor.name.as_str(), |entry| entry.title.as_str());
        let language = voiceport_core::language::LANGUAGES
            .iter()
            .find(|(code, _)| *code == language)
            .map_or(language, |(_, name)| *name);
        let destination = match source {
            SessionSource::Local(_) => "在本机处理",
            SessionSource::ChatGpt => "远端转写服务",
            SessionSource::Plugin(plugin) => match descriptor.adapter {
                Adapter::Http => {
                    let endpoint = plugin
                        .source
                        .config
                        .get("endpoint")
                        .and_then(|value| validate_endpoint(value).ok());
                    match endpoint.as_ref().and_then(|url| url.host_str()) {
                        Some(host)
                            if host == "localhost"
                                || host
                                    .trim_matches(['[', ']'])
                                    .parse::<IpAddr>()
                                    .is_ok_and(|ip| ip.is_loopback()) =>
                        {
                            "本机 HTTP 服务（可能转发）"
                        }
                        Some(_) => "远端 HTTP 服务",
                        None => "HTTP 服务（地址未确认）",
                    }
                }
                Adapter::Jsonl => "外部程序（可能转发）",
                Adapter::Chatgpt => "远端转写服务",
                _ => "在本机处理",
            },
        };
        Self {
            source: Some(format!("{title} · {language} · {destination}")),
            source_id: source_id.to_owned(),
            app_local_title: app_local.then(|| title.to_owned()),
            ..Self::default()
        }
    }
}

/// Kept only while a newer start leaves the previous final text visible.
pub(crate) struct RetainedGuiResult {
    pub(crate) receipt: GuiDictationReceipt,
    pub(crate) diagnostics: GuiDictationDiagnostics,
    pub(crate) context: GuiResultContext,
}

#[cfg(test)]
mod tests {
    #[test]
    fn correction_target_never_pairs_an_unverified_delivery_name_with_the_original_id() {
        let mut context = super::GuiResultContext {
            target: Some("应用 B".into()),
            target_bundle_id: Some("com.example.A".into()),
            ..Default::default()
        };
        assert_eq!(context.correction_target().unwrap(), "com.example.A");
        context.target_bundle_id = None;
        assert!(context.correction_target().is_err());
    }
}
