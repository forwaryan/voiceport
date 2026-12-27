//! The model picker only stages a choice. Each attempt requires a separate confirmation.
use super::{Delegate, source_manager::destination::Destination};
use crate::local_models::SessionSource;
use objc2::{DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAccessibility, NSAlert, NSAlertSecondButtonReturn, NSPopUpButton};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

fn confirmation(
    source: &SessionSource,
    title: &str,
    language: &str,
) -> Option<(String, &'static str)> {
    let destination = Destination::for_session(source);
    if matches!(
        destination,
        Destination::Unknown | Destination::HttpNotConfigured
    ) {
        return None;
    }
    let action = if destination.requires_confirmation() {
        "同意发送并重试"
    } else {
        "本机重试"
    };
    let language = if language.is_empty() {
        "自动检测"
    } else {
        language
    };
    Some((
        format!(
            "音频去向：{}\n识别语言：{}\n\n将使用「{}」重新转写完整录音。结果仅在工作台显示原文，不自动输入或润色。",
            destination.summary(),
            language,
            title
        ),
        action,
    ))
}

impl Delegate {
    pub(super) fn choose_failed_retry(&self, generation: u64) {
        let mut choices = Vec::new();
        self.with_controller(|c| choices = c.retry_choices(generation));
        choices.retain(|choice| {
            confirmation(&choice.source, &choice.title, &choice.language).is_some()
        });
        if choices.is_empty() {
            self.retry_feedback("录音或转写来源已不可用，请检查本轮状态。");
            return;
        }
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm()),
            NSRect::new(NSPoint::ZERO, NSSize::new(360., 30.)),
            false,
        );
        picker.setAccessibilityLabel(Some(&NSString::from_str("重试转写来源")));
        picker.addItemWithTitle(&NSString::from_str("请选择转写模型或来源"));
        for choice in &choices {
            picker.addItemWithTitle(&NSString::from_str(&choice.title));
        }
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str("选择本轮重试来源"));
        alert.setInformativeText(&NSString::from_str(
            "本机临时保留 5 分钟，重试失败不会延长。取消将清理录音。",
        ));
        alert.setAccessoryView(Some(&picker));
        alert.addButtonWithTitle(&NSString::from_str("取消并清理"));
        alert.addButtonWithTitle(&NSString::from_str("查看去向"));
        if alert.runModal() != NSAlertSecondButtonReturn {
            self.cancel_failed_retry(generation);
            return;
        }
        let index = picker.indexOfSelectedItem();
        let Some(choice) = index
            .checked_sub(1)
            .and_then(|i| choices.into_iter().nth(i as usize))
        else {
            self.retry_feedback("请先选择转写来源。");
            return;
        };
        let Some((details, action)) = confirmation(&choice.source, &choice.title, &choice.language)
        else {
            return;
        };
        let confirm = NSAlert::new(self.mtm());
        confirm.setMessageText(&NSString::from_str("重试本轮转写？"));
        confirm.setInformativeText(&NSString::from_str(&details));
        confirm.addButtonWithTitle(&NSString::from_str("取消并清理"));
        confirm.addButtonWithTitle(&NSString::from_str(action));
        if confirm.runModal() != NSAlertSecondButtonReturn {
            self.cancel_failed_retry(generation);
            return;
        }
        if self.settings_locked() || self.ivars().quitting.get() {
            return;
        }
        let mut started = false;
        self.with_controller(|c| started = c.retry_choice(choice));
        if !started {
            self.retry_feedback("录音或来源已变化，未启动重试。请重新检查。");
        }
    }

    fn cancel_failed_retry(&self, generation: u64) {
        if self.ivars().quitting.get() {
            return;
        }
        let mut feedback = None;
        self.with_controller(|c| {
            if let Some((current, recording)) = c.gui_failed_recording()
                && current == generation
            {
                let expected = std::sync::Arc::downgrade(recording);
                feedback = c.discard_gui_recording(generation, &expected);
            }
        });
        if let Some(message) = feedback {
            self.retry_feedback(message);
        }
    }

    fn retry_feedback(&self, message: &str) {
        if let Some(page) = self.ivars().dictation_result.get() {
            page.show_discard_feedback(message);
        }
    }
}

#[test]
fn external_retry_requires_the_actual_destination_without_disclosing_secrets() {
    use crate::plugins::{HTTP, Source, Store};
    let plugin = Store::default().plugin(HTTP).unwrap();
    for language in ["zh", "ja"] {
        let (chat, action) = confirmation(&SessionSource::ChatGpt, "ChatGPT", language).unwrap();
        assert_eq!(action, "同意发送并重试");
        assert!(chat.contains("远端服务 · ChatGPT"));
        assert!(chat.contains(language));
    }
    for endpoint in [
        "https://example.invalid/path?key=synthetic",
        "http://127.0.0.1:8/path?key=synthetic",
        "",
    ] {
        let source = SessionSource::Plugin(Box::new(crate::plugin_runtime::Snapshot {
            source: Source {
                id: "fixture".into(),
                name: "Fixture".into(),
                plugin_id: plugin.id.clone(),
                plugin_version: plugin.version.clone(),
                enabled: true,
                config: [("endpoint".into(), endpoint.into())].into(),
                credential_refs: Default::default(),
            },
            manifest: plugin.clone(),
            secrets: None,
        }));
        let prompt = confirmation(&source, "Fixture", "zh");
        if endpoint.is_empty() {
            assert!(prompt.is_none());
            continue;
        }
        let (text, action) = prompt.unwrap();
        assert_eq!(action, "同意发送并重试");
        assert!(text.contains(endpoint.split("/path").next().unwrap()));
        assert!(!text.contains("synthetic") && !text.contains("/path"));
    }
}
