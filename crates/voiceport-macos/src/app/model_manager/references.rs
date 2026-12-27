//! External package pages only. These are not selectable VoicePort sources.
use super::*;
use objc2_foundation::NSURL;

struct Reference {
    name: &'static str,
    detail: &'static str,
    page: &'static str,
}

const REFERENCES: [Reference; 3] = [
    Reference {
        name: "Qwen3-ASR 1.7B 8bit",
        detail: "中英混说 · MLX · 约 2.47 GB",
        page: "https://huggingface.co/mlx-community/Qwen3-ASR-1.7B-8bit/tree/main",
    },
    Reference {
        name: "Qwen3-ASR 0.6B 4bit",
        detail: "轻量听写 · MLX · 约 713 MB",
        page: "https://huggingface.co/mlx-community/Qwen3-ASR-0.6B-4bit/tree/main",
    },
    Reference {
        name: "MOSS-Transcribe-Diarize",
        detail: "多人转写与说话人区分 · Transformers · 约 1.83 GB",
        page: "https://huggingface.co/OpenMOSS-Team/MOSS-Transcribe-Diarize/tree/main",
    },
];

fn description() -> String {
    let mut text = String::from(
        "VoicePort 不支持这三款模型，不能安装、导入或用于识别。点击包页只会在浏览器中打开 Hugging Face，不会下载模型。\n",
    );
    for model in &REFERENCES {
        text.push_str(&format!("\n{}\n{}\n", model.name, model.detail));
    }
    text.push_str("\n两款 Qwen 为 mlx-community 的 Apple 芯片 Mac 量化包，不是 GGUF。MOSS 为 OpenMOSS 原包，官方示例使用 CUDA。三款均为 Safetensors 权重，许可为 Apache-2.0。");
    text
}

fn page_for_response(response: NSModalResponse) -> Option<&'static str> {
    // The first button is Close. AppKit numbers subsequent responses in insertion order.
    let index = response.checked_sub(NSAlertSecondButtonReturn)?;
    REFERENCES
        .get(usize::try_from(index).ok()?)
        .map(|model| model.page)
}

fn build_alert(mtm: MainThreadMarker) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(ns_string!("推荐模型 · 仅供参考"));
    alert.setInformativeText(&NSString::from_str(&description()));
    alert.addButtonWithTitle(ns_string!("关闭"));
    for model in &REFERENCES {
        alert.addButtonWithTitle(&NSString::from_str(&format!("打开 {} 包页…", model.name)));
    }
    alert
}

impl Manager {
    pub(super) fn show_references(&self) {
        let iv = self.ivars();
        if iv.closed.get() || iv.shutting_down.get() || self.window().attachedSheet().is_some() {
            return;
        }
        let alert = build_alert(self.mtm());
        let manager = self.retain();
        let callback = RcBlock::new(move |response| {
            let iv = manager.ivars();
            iv.alert.borrow_mut().take();
            if iv.closed.get() || iv.shutting_down.get() {
                return;
            }
            if let Some(page) = page_for_response(response)
                && !NSURL::URLWithString(&NSString::from_str(page))
                    .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
            {
                manager.notice("无法打开模型包页，请检查默认浏览器。");
            }
        });
        *iv.alert.borrow_mut() = Some(alert.clone());
        alert.beginSheetModalForWindow_completionHandler(self.window(), Some(&callback));
    }
}

#[cfg(debug_assertions)]
pub(super) fn check_alert_layout(mtm: MainThreadMarker) {
    let alert = build_alert(mtm);
    alert.layout();
    let buttons = alert.buttons();
    assert_eq!(buttons.count(), REFERENCES.len() + 1);
    assert_eq!(buttons.objectAtIndex(0).title().to_string(), "关闭");
    for (index, model) in REFERENCES.iter().enumerate() {
        let button = buttons.objectAtIndex(index + 1);
        assert!(button.title().to_string().contains(model.name));
        assert!(button.frame().size.width >= button.intrinsicContentSize().width);
    }
    assert!(!alert.window().isVisible());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_package_buttons_resolve_to_their_own_page() {
        let text = description();
        assert!(text.contains("VoicePort 不支持"));
        for model in &REFERENCES {
            assert!(text.contains(model.name));
            assert!(text.contains(model.detail));
        }
        for response in [
            NSModalResponseCancel,
            NSAlertFirstButtonReturn,
            NSAlertThirdButtonReturn + 2,
            isize::MIN,
        ] {
            assert_eq!(page_for_response(response), None);
        }
        for (index, id) in [
            "mlx-community/Qwen3-ASR-1.7B-8bit",
            "mlx-community/Qwen3-ASR-0.6B-4bit",
            "OpenMOSS-Team/MOSS-Transcribe-Diarize",
        ]
        .iter()
        .enumerate()
        {
            let page = format!("https://huggingface.co/{id}/tree/main");
            assert_eq!(
                page_for_response(NSAlertSecondButtonReturn + index as isize),
                Some(page.as_str())
            );
            assert!(
                MODELS
                    .iter()
                    .all(|model| !model.name.contains(REFERENCES[index].name) && model.id != *id)
            );
        }
    }
}
