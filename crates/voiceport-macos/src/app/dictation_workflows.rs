//! Explicit GUI entry points for dictation output and manual presets.
use super::*;
use crate::{
    dictation_output::{OutputRules, StopPhrase},
    dictation_workflows::{Preset, Workflows},
    dictionary_exchange as exchange,
};
use objc2::Message;
use objc2_foundation::{NSArray, NSRange};
use std::path::PathBuf;
use voiceport_control::DictionaryImportMode;
use voiceport_core::language;

pub(in crate::app) mod app_rules;
mod dictionary;

const APPLY: &str = "应用场景";

#[test]
fn conflict_after_downgrade_survives_output_save_and_can_be_edited() {
    use crate::dictation_dictionary::parse_rules;
    use objc2::AnyThread;

    let suite = NSString::from_str(&format!("vp.synthetic.{}", uuid::Uuid::new_v4()));
    let defaults =
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
    let original = Workflows {
        dictionary_enabled: true,
        rules: parse_rules("[整句]\n签名 → 谢谢\n北经 → 北京\n[整句]\n清单 → 检查边界").unwrap(),
        ..Default::default()
    };
    let (legacy, phrases) = original.encode_preferences().unwrap();
    let mut old = Workflows::load(Some(&legacy)).unwrap();
    old.rules.extend(parse_rules("签名 → 旧版签名").unwrap());
    old.output_rules.normalize_newlines = true;
    let legacy = serde_json::to_string(&old).unwrap();
    let words_key = ns_string!("dictationWorkflowsV1");
    let phrases_key = ns_string!("dictationWholePhrasesV1");
    unsafe {
        defaults.setObject_forKey(Some(&NSString::from_str(&legacy)), words_key);
        defaults.setObject_forKey(Some(&NSString::from_str(&phrases)), phrases_key);
    }
    let reopen = || {
        let mut c = Controller::new();
        load(&mut c, &defaults);
        c
    };
    let save = |settings: &Workflows| {
        for (key, value) in workflow_changes(settings).unwrap() {
            unsafe { defaults.setObject_forKey(Some(&value), key) };
        }
    };
    let mut c = reopen();
    let mut expected = original.rules;
    expected.push(old.rules[1].clone());
    println!(
        "reopen: {} rules={} enabled={}",
        c.message,
        c.workflows.rules.len(),
        c.workflows.dictionary_enabled
    );
    c.workflows.output_rules.trim_edges = true;
    save(&c.workflows);
    let mut again = reopen();
    let saved_phrases = defaults.stringForKey(phrases_key).unwrap().to_string();
    println!(
        "after output-only save: rules={} phrases={saved_phrases}",
        again.workflows.rules.len()
    );
    defaults.removePersistentDomainForName(&suite);
    assert!(c.message.contains("重复"));
    assert_eq!(c.workflows.rules, expected);
    assert_eq!(again.workflows.rules, expected);
    assert_eq!(saved_phrases, phrases);
    assert!(again.workflows.dictionary_enabled);
    assert!(again.workflows.output_rules.trim_edges);
    assert!(again.workflows.output_rules.normalize_newlines);
    let pipeline = again
        .workflows
        .output_for_session(true, again.workflows.output_rules);
    assert_eq!(pipeline.process_final(" 签名 ").final_text(), "签名");
    assert_eq!(pipeline.process_final("签名").final_text(), "签名");
    assert_eq!(pipeline.process_final("北经").final_text(), "北经");
    let draft = exchange::format_editor(&again.workflows.rules);
    assert!(exchange::parse_editor(&draft).is_err());
    again.workflows.replace_rules(
        exchange::parse_editor(&draft.replace("签名 → 旧版签名", "落款 → 旧版签名")).unwrap(),
    );
    assert!(again.workflows.recovery.is_none());
    save(&again.workflows);
    let repaired = reopen();
    defaults.removePersistentDomainForName(&suite);
    assert_eq!(repaired.workflows.rules, again.workflows.rules);
    let pipeline = repaired
        .workflows
        .output_for_session(true, repaired.workflows.output_rules);
    assert_eq!(pipeline.process_final("签名").final_text(), "谢谢");
    assert_eq!(pipeline.process_final("落款").final_text(), "旧版签名");
    assert_eq!(pipeline.process_final("北经").final_text(), "北京");
    assert_eq!(pipeline.process_final("清单").final_text(), "检查边界");
    let plan = exchange::ImportPlan::new(
        &repaired.workflows.rules,
        parse_rules("签名 → 新签名\n[com.example.Mail]\n签名 → 邮件签名").unwrap(),
        DictionaryImportMode::Merge,
    )
    .unwrap();
    assert_eq!(plan.skipped_duplicates, 1);
    assert_eq!(plan.rules.len(), 5);
    assert_eq!(plan.rules[0], repaired.workflows.rules[0]);
}

pub(super) fn workflow_changes(
    preferences: &Workflows,
) -> Result<[(&'static NSString, Retained<NSString>); 2], String> {
    let (encoded, phrases) = preferences.encode_preferences()?;
    Ok([
        (
            ns_string!("dictationWorkflowsV1"),
            NSString::from_str(&encoded),
        ),
        (
            ns_string!("dictationWholePhrasesV1"),
            NSString::from_str(&phrases),
        ),
    ])
}

pub(super) fn load(controller: &mut Controller, defaults: &NSUserDefaults) {
    let key = ns_string!("dictationTextProcessingV1");
    let saved = defaults.stringForKey(key);
    controller.text_processing = if saved.is_none() && defaults.objectForKey(key).is_some() {
        crate::text_processing::Policy::Invalid
    } else {
        crate::text_processing::Policy::load(
            saved.as_ref().map(|value| value.to_string()).as_deref(),
        )
    };
    let saved = defaults.stringForKey(ns_string!("dictationWorkflowsV1"));
    let phrases = defaults.stringForKey(ns_string!("dictationWholePhrasesV1"));
    match Workflows::load_preferences(
        saved.as_ref().map(|value| value.to_string()).as_deref(),
        phrases.as_ref().map(|value| value.to_string()).as_deref(),
    ) {
        Ok(preferences) => {
            if let Some(recovery) = &preferences.recovery {
                controller.message =
                    format!("{}词典已暂停，请在个人词典中修改后保存。", recovery.error);
            }
            controller.workflows = preferences;
        }
        Err(error) => controller.message = error,
    }
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_scene_final_check_preserves_all_preferences_then_switches_together() {
    use crate::local_models::{CHATGPT, SessionSource};
    let prefs = control::FixtureDefaults::new();
    let fixture = crate::local_runtime::gguf::fixture::Fixture::new();
    let mut c = Controller::new();
    let entry = fixture.entry();
    let old = Preset {
        name: "旧场景".into(),
        source_id: CHATGPT.into(),
        language: "en".into(),
        dictionary_enabled: false,
        output_rules: OutputRules::default(),
    };
    let local = Preset {
        name: "本机".into(),
        source_id: entry.id.clone(),
        language: "zh".into(),
        dictionary_enabled: true,
        output_rules: OutputRules {
            trim_edges: true,
            normalize_newlines: true,
            ..Default::default()
        },
    };
    c.catalog.entries.push(entry);
    let mut settings = Workflows {
        presets: vec![old.clone(), local.clone()],
        ..Workflows::default()
    };
    settings.app_rules.enable_fixture();
    let check = |c: &Controller, scene: &Preset| {
        let saved = Delegate::load_controller_preferences(&prefs.store);
        for current in [c, &saved] {
            assert_eq!(current.source_id, scene.source_id);
            assert_eq!(current.language, scene.language);
            assert_eq!(
                current.workflows.dictionary_enabled,
                scene.dictionary_enabled
            );
            assert_eq!(current.workflows.output_rules, scene.output_rules);
            assert!(
                matches!(current.workflows.app_rules.selection(None, &current.workflows.presets),
                crate::dictation_app_rules::AppRuleSelection::Manual(name) if name == scene.name)
            );
        }
        assert_eq!(
            serde_json::to_string(&c.workflows).unwrap(),
            serde_json::to_string(&saved.workflows).unwrap()
        );
    };
    Delegate::commit_preset(
        &mut c,
        &old,
        &SessionSource::ChatGpt,
        settings,
        &prefs.store,
    )
    .unwrap();
    let before = serde_json::to_string(&c.workflows).unwrap();
    let confirmed = local.source(&c.catalog).unwrap();
    let apply = |c: &mut Controller| {
        let settings = c.workflows.clone();
        Delegate::commit_preset(c, &local, &confirmed, settings, &prefs.store)
    };
    std::fs::remove_file(&fixture.model.encoder).unwrap();
    let error = apply(&mut c).unwrap_err();
    assert_eq!(c.message, error);
    assert!(error.contains("GGUF") && !error.contains("已应用"));
    assert_eq!(serde_json::to_string(&c.workflows).unwrap(), before);
    assert_eq!(
        prefs
            .store
            .stringForKey(ns_string!("dictationWorkflowsV1"))
            .unwrap()
            .to_string(),
        before
    );
    check(&c, &old);
    assert_eq!(c.catalog.snapshot(&c.source_id), Ok(SessionSource::ChatGpt));
    fixture.replace();
    fixture.refresh(true).unwrap();
    // Fail only the first sync, after all three new values have been written.
    let settings = c.workflows.clone();
    let syncs = std::cell::Cell::new(0);
    let error = Delegate::commit_preset_with_sync(
        &mut c,
        &local,
        &confirmed,
        settings,
        &prefs.store,
        || {
            syncs.set(syncs.get() + 1);
            if syncs.get() == 1 {
                assert_eq!(
                    prefs
                        .store
                        .stringForKey(ns_string!("transcriptionSource"))
                        .unwrap()
                        .to_string(),
                    local.source_id
                );
                assert_eq!(
                    prefs
                        .store
                        .stringForKey(ns_string!("language"))
                        .unwrap()
                        .to_string(),
                    local.language
                );
                assert_ne!(
                    prefs
                        .store
                        .stringForKey(ns_string!("dictationWorkflowsV1"))
                        .unwrap()
                        .to_string(),
                    before
                );
                false
            } else {
                prefs.store.synchronize()
            }
        },
    )
    .unwrap_err();
    assert_eq!(syncs.get(), 2);
    assert!(error.contains("已恢复原设置"));
    assert_eq!(c.message, error);
    check(&c, &old);
    let check_route = |mut restored: Controller, expected: SessionSource, language: &str| {
        use crate::{
            audio::devices::fixture::Backend,
            storage::{NAMESPACE, Storage},
        };
        let backend = Backend::new(Storage::at(
            fixture.root.path().canonicalize().unwrap().join(NAMESPACE),
        ));
        let asr = restored.install_audio_fixture(backend.clone());
        restored.catalog.entries.push(fixture.entry());
        assert_eq!(
            restored.fixture_gui_route(None),
            Some((expected, language.to_owned()))
        );
        asr.assert_no_job();
        assert_eq!(backend.counts(), (0, 0, 0, 0));
    };
    check_route(
        Delegate::load_controller_preferences(&prefs.store),
        SessionSource::ChatGpt,
        "en",
    );
    apply(&mut c).unwrap();
    check(&c, &local);
    assert!(c.message.starts_with("已应用"));
    assert_eq!(c.catalog.snapshot(&c.source_id), Ok(confirmed.clone()));
    check_route(
        Delegate::load_controller_preferences(&prefs.store),
        confirmed,
        "zh",
    );
    println!("scene sync failed, rollback read back, prepared ChatGPT/en then GGUF/zh, ASR jobs=0");
}

const STOP_PHRASES: [Option<StopPhrase>; 3] =
    [None, Some(StopPhrase::Chinese), Some(StopPhrase::English)];

struct DictionaryFields {
    owner: Retained<Delegate>,
    list: dictionary::List,
    preview_id: Retained<NSTextField>,
    rules: Retained<NSTextView>,
    enable: Retained<NSButton>,
    trim: Retained<NSButton>,
    normalize: Retained<NSButton>,
    stop_phrase: Retained<NSPopUpButton>,
    sample: Retained<NSTextView>,
    result: Retained<NSTextView>,
}

impl DictionaryFields {
    fn read(&self, mut preferences: Workflows) -> Result<Workflows, String> {
        preferences.replace_rules(exchange::parse_editor(&self.rules.string().to_string())?);
        preferences.dictionary_enabled = self.enable.state() == NSControlStateValueOn;
        preferences.output_rules = OutputRules {
            trim_edges: self.trim.state() == NSControlStateValueOn,
            normalize_newlines: self.normalize.state() == NSControlStateValueOn,
            stop_phrase: STOP_PHRASES
                .get(self.stop_phrase.indexOfSelectedItem() as usize)
                .copied()
                .flatten(),
        };
        Ok(preferences)
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = DictionaryFields]
    struct DictionaryPreview;

    impl DictionaryPreview {
        #[unsafe(method(filterDictionary:))]
        fn filter(&self, _sender: &NSControl) {
            self.refresh_list();
        }

        #[unsafe(method(changeDictionaryRule:))]
        fn change(&self, sender: &NSButton) {
            self.change_rule(sender);
        }

        #[unsafe(method(addDictionaryApplication:))]
        fn add_application(&self, _sender: &NSButton) {
            let fields = self.ivars();
            let id = match fields.owner.choose_application() {
                Some(Ok(id)) => id,
                Some(Err(error)) => {
                    fields.result.setString(&NSString::from_str(error));
                    return;
                }
                None => return,
            };
            fields.preview_id.setStringValue(&NSString::from_str(&id));
            let text = fields.rules.string();
            let draft = text.to_string();
            if exchange::is_csv_editor(&draft) {
                fields.result.setString(ns_string!("CSV 草稿请在 bundle_id 列填写预览应用的 ID。两列格式需先添加第三列。整句规则请在 match 列填 whole_phrase，普通词条填 word。"));
                return;
            }
            let separator = if draft.is_empty() || draft.ends_with('\n') { "" } else { "\n" };
            let header = NSString::from_str(&format!("{separator}[{id}]\n"));
            let end = NSRange::new(text.length(), 0);
            // NSTextInputClient accepts NSString for plain text.
            unsafe { fields.rules.insertText_replacementRange(&header, end) };
            if let Some(window) = fields.rules.window() {
                window.makeFirstResponder(Some(&fields.rules));
            }
        }

        #[unsafe(method(previewDictionaryDraft:))]
        fn preview(&self, _sender: &NSButton) {
            let fields = self.ivars();
            let text = match fields.read(Workflows::default()) {
                Ok(draft) => {
                    let sample = fields.sample.string().to_string();
                    let id = fields.preview_id.currentEditor()
                        .map_or_else(|| fields.preview_id.stringValue(), |editor| editor.string())
                        .to_string();
                    let id = id.trim();
                    if !id.is_empty() && !crate::dictation_app_rules::valid_bundle_id(id) {
                        fields.result.setString(ns_string!("请输入有效的 Bundle ID，或留空预览全局词典。"));
                        return;
                    }
                    let pipeline = draft.output_for_target(
                        draft.dictionary_enabled, draft.output_rules, (!id.is_empty()).then_some(id),
                    );
                    dictionary::preview(&draft.rules, &pipeline, &sample)
                }
                Err(error) => format!("检查草稿规则：{error}"),
            };
            fields.result.setString(&NSString::from_str(&text));
        }
    }
);

fn scene_delete_escape(event: &NSEvent, window: &NSWindow, modal: Option<&NSWindow>) -> bool {
    event.keyCode() == 53
        && event.windowNumber() == window.windowNumber()
        && modal.is_some_and(|active| std::ptr::eq(active, window))
}

#[cfg(debug_assertions)]
pub(super) fn isolated_dictionary_preview(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let saved = Workflows::default();
    let (_view, preview, button) = owner.dictionary_editor(&saved);
    dictionary::check_list(&preview);
    let fields = preview.ivars();
    fields.rules.setString(ns_string!("原词 → 新词"));
    fields.sample.setString(ns_string!("  原词  "));
    fields.enable.setState(NSControlStateValueOn);
    fields.trim.setState(NSControlStateValueOn);
    unsafe { button.performClick(None) };
    assert_eq!(
        fields.result.string().to_string(),
        "词典结果\n  新词  \n\n最终输出\n新词\n\n命中规则\n全局 · 纠错 · 原词 → 新词"
    );
    assert!(saved.rules.is_empty());
    assert!(!fields.result.isEditable());
    fields.rules.setString(ns_string!("无分隔规则"));
    unsafe { button.performClick(None) };
    assert!(fields.result.string().to_string().contains("检查草稿规则"));

    let name = "合成场景";
    assert!(!owner.confirm_preset_deletion(name, |alert| {
        assert_eq!(alert.informativeText().to_string(), name);
        let buttons = alert.buttons();
        let cancel = buttons.objectAtIndex(0);
        let delete = buttons.objectAtIndex(1);
        assert_eq!(cancel.title().to_string(), "取消");
        assert_eq!(delete.title().to_string(), "删除");
        assert_eq!(cancel.keyEquivalent().to_string(), "\r");
        assert!(delete.keyEquivalent().to_string().is_empty());
        let window = alert.window();
        let default = window.defaultButtonCell().unwrap();
        let cell = cancel.cell().unwrap().downcast::<NSButtonCell>().unwrap();
        assert!(std::ptr::eq(&*cell, &*default));
        let key = |number, chars, code| {
            NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0., number,
                None, chars, chars, false, code,
            ).unwrap()
        };
        let escape = key(window.windowNumber(), ns_string!("\u{1b}"), 53);
        assert!(scene_delete_escape(&escape, &window, Some(&window)));
        assert!(!scene_delete_escape(&escape, &window, None));
        let other = key(window.windowNumber() + 1, ns_string!("\u{1b}"), 53);
        assert!(!scene_delete_escape(&other, &window, Some(&window)));
        let enter = key(window.windowNumber(), ns_string!("\r"), 36);
        assert!(!scene_delete_escape(&enter, &window, Some(&window)));
        NSAlertFirstButtonReturn
    }));
    assert!(!owner.confirm_preset_deletion(name, |_| NSModalResponseCancel));
    assert!(owner.confirm_preset_deletion(name, |_| NSAlertSecondButtonReturn));
    owner.ivars().quitting.set(true);
    assert!(!owner.confirm_preset_deletion(name, |_| NSAlertSecondButtonReturn));
}

impl Delegate {
    pub(super) fn workflow_dialog(&self, action: impl FnOnce() -> Result<(), String>) {
        let iv = self.ivars();
        if self.settings_locked()
            || iv.quitting.get()
            || iv.permission_rx.borrow().is_some()
            || iv.pending_hotkey.borrow().is_some()
            || iv.control.borrow().preparing()
            || iv.controller.borrow().as_ref().is_none_or(|c| c.busy())
        {
            return;
        }
        if !self.try_lock_settings(&iv.workflow_dialog) {
            return;
        }
        if let Err(error) = action() {
            self.workflow_alert("无法完成操作", &error, &["好"])
                .runModal();
        }
        iv.workflow_dialog.set(false);
        self.refresh();
    }

    pub(super) fn show_text_processing(&self) {
        self.workflow_dialog(|| {
            use crate::text_processing::{Policy, ENDPOINT, MODEL};
            let current = self.ivars().controller.borrow().as_ref().unwrap().text_processing.clone();
            let mode = match current {
                Policy::OpenAi { .. } => "OpenAI 云端整理",
                Policy::Invalid => "设置无效，请重新选择",
                _ => "仅本机规则",
            };
            let detail = format!("当前：{mode}。转写来源单独选择。\n\n启用后，每次普通听写（含本机转写）会先按设置去掉原文末尾的一个结束词。整句口令命中时在本机直接展开。其他非空正文连同整理指令发送到 OpenAI 的 {ENDPOINT}，使用 {MODEL}，可能产生费用。整理后再应用本机词典、首尾修剪和换行规则。整理失败时保留原文，停止自动输入。听写结果页选模型重试时仅显示识别原文。\n\n选择仅本机规则后停止发送文字，保留已存密钥。音频仍按转写来源处理。");
            let alert = self.workflow_alert("文字处理", &detail, &["仅本机规则", "同意发送并启用 OpenAI", "取消"]);
            let key = NSSecureTextField::initWithFrame(NSSecureTextField::alloc(self.mtm()), rect(0., 0., 410., 24.));
            let hint = if current.reference().is_some() { "留空使用已存的文字密钥，输入新密钥可替换" } else { "输入 OpenAI API 密钥，保存在钥匙串" };
            key.setAccessibilityLabel(Some(ns_string!("OpenAI 文字整理密钥")));
            key.setPlaceholderString(Some(&NSString::from_str(hint)));
            alert.setAccessoryView(Some(&key));
            let result = alert.runModal();
            if self.ivars().quitting.get() { return Ok(()); }
            let enable = if result == NSAlertSecondButtonReturn { true }
                else if result == NSAlertFirstButtonReturn { false }
                else { return Ok(()); };
            let secret = key.stringValue().to_string();
            let mut result = Err("听写尚未就绪。".into());
            self.with_controller(|c| result = self.set_text_processing(c, enable, &secret));
            result
        });
    }

    pub(in crate::app) fn set_text_processing(
        &self,
        c: &mut Controller,
        enable: bool,
        secret: &str,
    ) -> Result<(), String> {
        use crate::{plugin_credentials::TextKeychain, text_processing::Policy};
        if c.busy() || self.ivars().quitting.get() {
            return Err("请在听写结束后更改文字处理。".into());
        }
        let old = c.text_processing.reference();
        let created = enable && !secret.is_empty();
        let next = if enable {
            let reference = if created {
                if secret.trim().is_empty() {
                    return Err("请输入有效的文字整理密钥。".into());
                }
                TextKeychain.create(secret)?
            } else {
                old.ok_or("请先在偏好设置的「文字处理」中配置 OpenAI 密钥。")?
                    .to_owned()
            };
            Policy::OpenAi { reference }
        } else {
            c.text_processing.disabled()
        };
        let defaults = self.workflow_defaults();
        let saved = (|| {
            next.snapshot()?;
            let value = serde_json::to_string(&next).map_err(|_| "无法保存文字设置。")?;
            Self::sync_workflow_preferences(
                &defaults,
                &[(
                    ns_string!("dictationTextProcessingV1"),
                    NSString::from_str(&value),
                )],
                || defaults.synchronize(),
            )
        })();
        if let Err(error) = saved {
            if created && let Some(reference) = next.reference() {
                let _ = TextKeychain.delete(reference);
            }
            return Err(error);
        }
        let cleanup_failed =
            created && old.is_some_and(|reference| TextKeychain.delete(reference).is_err());
        c.text_processing = next;
        c.message = if cleanup_failed {
            "已启用 OpenAI 文字整理，旧密钥清理失败，请检查钥匙串。"
        } else if enable {
            "已启用 OpenAI 文字整理。"
        } else {
            "已切换至仅本机文字处理。"
        }
        .into();
        Ok(())
    }

    pub(super) fn show_dictionary(&self) {
        self.workflow_dialog(|| self.edit_dictionary());
    }

    pub(super) fn show_presets(&self) {
        self.workflow_dialog(|| self.edit_presets());
    }

    pub(super) fn show_original_transcript(&self) {
        self.workflow_dialog(|| {
            let original = self
                .ivars()
                .controller
                .borrow()
                .as_ref()
                .and_then(|c| Some((c.raw_transcript_generation(), c.raw_transcript.clone()?)));
            let Some((generation, original)) = original else {
                return Ok(());
            };
            let view = self.workflow_view(170.);
            self.workflow_text(&view, &original, "原始转写", 0., 170., false);
            let alert = self.workflow_alert(
                "识别原文",
                "这里显示当前正文在应用文字处理规则前的识别结果。",
                &["关闭", "复制识别原文"],
            );
            alert.setAccessoryView(Some(&view));
            if alert.runModal() == NSAlertSecondButtonReturn {
                if !self.copy_dictation_text(&original) {
                    return Err("复制失败，请重新打开识别原文后重试。".into());
                }
                self.with_controller(|c| c.record_raw_copy(generation, &original));
            }
            Ok(())
        });
    }

    fn dictionary_editor(
        &self,
        preferences: &Workflows,
    ) -> (
        Retained<NSView>,
        Retained<DictionaryPreview>,
        Retained<NSButton>,
    ) {
        let view = NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., 720., 530.));
        let enable =
            self.workflow_checkbox(&view, "启用个人词典", preferences.dictionary_enabled, 491.);

        let rules = self.workflow_text(
            &view,
            &exchange::format_editor(&preferences.rules),
            "词典草稿规则",
            0.,
            451.,
            true,
        );
        let list = dictionary::List::new(self, &view);
        let trim = self.workflow_checkbox(
            &view,
            "去除首尾空白",
            preferences.output_rules.trim_edges,
            313.,
        );
        let normalize = self.workflow_checkbox(
            &view,
            "统一换行为 LF",
            preferences.output_rules.normalize_newlines,
            285.,
        );
        let stop_titles = STOP_PHRASES.map(|phrase| {
            let title = phrase.map_or("关闭", StopPhrase::text);
            format!("去除结束词 · {title}")
        });
        let stop_phrase = self.workflow_picker(
            &view,
            stop_titles.iter().map(String::as_str),
            "去除独立成句的结束词",
            251.,
            STOP_PHRASES
                .iter()
                .position(|&phrase| phrase == preferences.output_rules.stop_phrase)
                .unwrap_or_default(),
        );
        let preview_id =
            NSTextField::initWithFrame(NSTextField::alloc(self.mtm()), rect(0., 219., 410., 24.));
        preview_id.setPlaceholderString(Some(ns_string!("预览应用 Bundle ID（留空仅用全局词条）")));
        preview_id.setAccessibilityLabel(Some(ns_string!("预览应用 Bundle ID，留空仅用全局词条")));
        view.addSubview(&preview_id);
        self.label(&view, "样例原文", rect(430., 330., 150., 22.), 13.);
        let panel = NSView::initWithFrame(NSView::alloc(self.mtm()), rect(430., 0., 290., 322.));
        view.addSubview(&panel);
        let sample = self.workflow_text(&panel, "", "输出预览样例原文", 246., 76., true);
        self.label(&view, "最近一次草稿预览", rect(430., 216., 290., 22.), 13.);
        let result = self.workflow_text(
            &panel,
            "输入样例后点「预览草稿」。",
            "草稿的词典结果与最终输出",
            0.,
            208.,
            false,
        );
        for scroll in panel.subviews().iter() {
            scroll.setFrameSize(NSSize::new(290., scroll.frame().size.height));
        }
        for text in [&sample, &result] {
            let width = text.enclosingScrollView().unwrap().contentSize().width;
            text.setFrameSize(NSSize::new(width, text.frame().size.height));
        }
        for field in [&enable, &trim, &normalize] {
            field.setFrameSize(NSSize::new(290., 26.));
        }
        enable.setFrameOrigin(NSPoint::new(430., 491.));
        trim.setFrameOrigin(NSPoint::new(430., 463.));
        normalize.setFrameOrigin(NSPoint::new(430., 435.));
        stop_phrase.setFrame(rect(430., 398., 290., 30.));
        preview_id.setFrame(rect(430., 364., 290., 24.));
        let preview = DictionaryPreview::alloc(self.mtm()).set_ivars(DictionaryFields {
            list,
            owner: self.retain(),
            preview_id,
            rules,
            enable,
            trim,
            normalize,
            stop_phrase,
            sample,
            result,
        });
        let preview: Retained<DictionaryPreview> = unsafe { msg_send![super(preview), init] };
        preview.ivars().list.connect(&preview);
        let add_app = self.button(
            &view,
            "添加应用组…",
            sel!(addDictionaryApplication:),
            278.,
            455.,
            132.,
        );
        unsafe { add_app.setTarget(Some(&*preview)) };
        preview.ivars().list.add_app.set(add_app).unwrap();
        preview.refresh_list();
        let run_preview = self.button(
            &view,
            "预览草稿",
            sel!(previewDictionaryDraft:),
            588.,
            327.,
            132.,
        );
        unsafe { run_preview.setTarget(Some(&*preview)) };
        (view, preview, run_preview)
    }

    fn edit_dictionary(&self) -> Result<(), String> {
        let preferences = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .workflows
            .clone();
        let (view, preview, _run_preview) = self.dictionary_editor(&preferences);
        let alert = self.workflow_alert(
            "个人词典与输出",
            "纠错替换正文中的词。常用短语须匹配完整正文，包含标点。批量编辑用「原词 → 替换」，另起一行写 [整句]、[暂停] 或 [应用 Bundle ID]，用 [全局] 返回全局。",
            &["保存并应用", "导入到草稿…", "导出已保存…", "取消"],
        );
        alert.setAccessoryView(Some(&view));
        loop {
            let response = alert.runModal();
            if self.ivars().quitting.get() {
                return Ok(());
            }
            let fields = preview.ivars();
            if response == NSAlertFirstButtonReturn {
                match fields.read(preferences.clone()) {
                    Ok(candidate) => {
                        self.update_workflows(candidate)?;
                        self.with_controller(|c| c.message = "已保存个人词典与输出规则。".into());
                        return Ok(());
                    }
                    Err(error) => fields
                        .result
                        .setString(&NSString::from_str(&format!("检查草稿规则：{error}"))),
                }
                continue;
            }
            let exchange = if response == NSAlertSecondButtonReturn {
                self.import_dictionary(&fields.rules)
            } else if response == NSAlertThirdButtonReturn {
                self.export_saved_dictionary()
            } else {
                return Ok(());
            };
            preview.refresh_list();
            if let Err(error) = exchange {
                self.workflow_alert("无法交换词典", &error, &["返回编辑"])
                    .runModal();
            }
        }
    }

    fn export_saved_dictionary(&self) -> Result<(), String> {
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setNameFieldStringValue(ns_string!("VoicePort-词典.csv"));
        panel.setMessage(Some(ns_string!(
            "导出已保存的规则。请使用新的 .csv 文件名。"
        )));
        if panel.runModal() != NSModalResponseOK || self.ivars().quitting.get() {
            return Ok(());
        }
        let path = panel
            .URL()
            .and_then(|url| url.path())
            .ok_or("无法读取导出路径。")?;
        let saved = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .workflows
            .rules
            .clone();
        exchange::write(&PathBuf::from(path.to_string()), &saved)?;
        self.workflow_alert(
            "已导出个人词典",
            &format!("已导出 {} 条已保存规则。", saved.len()),
            &["好"],
        )
        .runModal();
        Ok(())
    }

    fn import_dictionary(&self, editor: &NSTextView) -> Result<(), String> {
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setResolvesAliases(false);
        panel.setTreatsFilePackagesAsDirectories(false);
        panel.setMessage(Some(ns_string!("请选择 UTF-8 CSV 或 TXT，最多 1 MiB。")));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[
            ns_string!("csv"),
            ns_string!("txt"),
        ])));
        if panel.runModal() != NSModalResponseOK || self.ivars().quitting.get() {
            return Ok(());
        }
        let path = panel
            .URL()
            .and_then(|url| url.path())
            .ok_or("无法读取导入路径。")?;
        let incoming = exchange::read(&PathBuf::from(path.to_string()))?;
        let choice = self.workflow_alert(
            "选择导入方式",
            "合并时保留草稿中同组同名原词的现有规则。替换会从草稿移除文件中没有的规则。",
            &["合并", "替换全部", "取消"],
        );
        let mode = match choice.runModal() {
            response if response == NSAlertFirstButtonReturn => DictionaryImportMode::Merge,
            response if response == NSAlertSecondButtonReturn => DictionaryImportMode::Replace,
            _ => return Ok(()),
        };
        let current = match mode {
            DictionaryImportMode::Merge => exchange::parse_editor(&editor.string().to_string())?,
            DictionaryImportMode::Replace => Vec::new(),
        };
        let plan = exchange::ImportPlan::new(&current, incoming, mode)?;
        let review = self.workflow_alert(
            "预览导入规则",
            &format!(
                "文件有 {} 条规则，保留 {} 条重复原词的现有规则，草稿将有 {} 条规则。回到编辑页后点「保存」生效。",
                plan.imported, plan.skipped_duplicates, plan.rules.len()
            ),
            &["应用到草稿", "取消"],
        );
        let view = self.workflow_view(180.);
        let proposed = exchange::format_editor(&plan.rules);
        self.workflow_text(&view, &proposed, "拟导入的完整词典", 0., 180., false);
        review.setAccessoryView(Some(&view));
        if review.runModal() == NSAlertFirstButtonReturn && !self.ivars().quitting.get() {
            editor.setString(&NSString::from_str(&proposed));
        }
        Ok(())
    }

    fn edit_presets(&self) -> Result<(), String> {
        let mut notice = None;
        let mut selection = 0;
        loop {
            let preferences = self
                .ivars()
                .controller
                .borrow()
                .as_ref()
                .unwrap()
                .workflows
                .clone();
            let summary = app_rules::matching_summary(&preferences);
            let detail = notice
                .take()
                .map_or_else(|| summary.clone(), |notice| format!("{notice}\n{summary}"));
            if preferences.presets.is_empty() {
                let response = self
                    .workflow_alert("听写场景", &detail, &["新建场景", "关闭"])
                    .runModal();
                if response == NSAlertFirstButtonReturn && !self.ivars().quitting.get() {
                    self.create_preset(preferences)?;
                }
                return Ok(());
            }
            let view = self.workflow_view(34.);
            let picker = self.workflow_picker(
                &view,
                preferences
                    .presets
                    .iter()
                    .map(|preset| preset.name.as_str()),
                "已保存的听写场景",
                0.,
                selection,
            );
            let mut buttons = vec![APPLY, "新建场景", "删除场景", "关闭"];
            if app_rules::manual_scene(&preferences).is_some() {
                buttons.push("恢复应用匹配");
            }
            let alert = self.workflow_alert("听写场景", &detail, &buttons);
            alert.setAccessoryView(Some(&view));
            let response = alert.runModal();
            if self.ivars().quitting.get() {
                return Ok(());
            }
            selection = picker.indexOfSelectedItem().max(0) as usize;
            if response == NSAlertThirdButtonReturn + 2 && buttons.len() == 5 {
                notice = Some(match self.restore_saved_matching() {
                    Ok(()) => "已恢复应用匹配。".to_owned(),
                    Err(error) => format!("无法恢复应用匹配：{error}"),
                });
                continue;
            }
            if response == NSAlertSecondButtonReturn {
                return self.create_preset(preferences);
            }
            let Some(preset) = preferences.presets.get(selection) else {
                return Ok(());
            };
            if response == NSAlertFirstButtonReturn {
                self.apply_preset(preset, preferences.clone())?;
                continue;
            }
            if response == NSAlertThirdButtonReturn
                && self.confirm_preset_deletion(&preset.name, NSAlert::runModal)
            {
                let mut preferences = preferences;
                preferences.remove_preset(selection);
                self.update_workflows(preferences)?;
            }
            return Ok(());
        }
    }

    fn confirm_preset_deletion(
        &self,
        name: &str,
        confirm: impl FnOnce(&NSAlert) -> NSModalResponse,
    ) -> bool {
        let alert = self.workflow_alert("删除听写场景", name, &["取消", "删除"]);
        let buttons = alert.buttons();
        buttons.objectAtIndex(0).setKeyEquivalent(ns_string!("\r"));
        buttons.objectAtIndex(1).setKeyEquivalent(ns_string!(""));
        alert.layout();
        let window = alert.window();
        let mtm = self.mtm();
        // AppKit reserves the first button's single key equivalent for Return at layout.
        let handler = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
            let app = NSApplication::sharedApplication(mtm);
            if scene_delete_escape(
                unsafe { event.as_ref() },
                &window,
                app.modalWindow().as_deref(),
            ) {
                app.stopModalWithCode(NSAlertFirstButtonReturn);
                return std::ptr::null_mut();
            }
            event.as_ptr()
        });
        let Some(monitor) = (unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
        }) else {
            return false;
        };
        let response = confirm(&alert);
        unsafe { NSEvent::removeMonitor(&monitor) };
        response == NSAlertSecondButtonReturn && !self.ivars().quitting.get()
    }

    fn create_preset(&self, mut preferences: Workflows) -> Result<(), String> {
        let (sources, selected_source, selected_language) = {
            let slot = self.ivars().controller.borrow();
            let c = slot.as_ref().unwrap();
            let sources: Vec<_> = c
                .catalog
                .entries
                .iter()
                .filter(|entry| entry.current().is_ok())
                .map(|entry| (entry.id.clone(), entry.title.clone()))
                .collect();
            let selected_source = sources.iter().position(|(id, _)| *id == c.source_id);
            (sources, selected_source, language::index(&c.language))
        };
        if sources.is_empty() {
            return Err("当前没有可用的转写来源。".into());
        }
        let view = self.workflow_view(216.);
        self.label(&view, "场景名称", rect(0., 192., 410., 20.), 13.);
        let name =
            NSTextField::initWithFrame(NSTextField::alloc(self.mtm()), rect(0., 160., 410., 26.));
        name.setAccessibilityLabel(Some(ns_string!("场景名称")));
        view.addSubview(&name);
        self.label(&view, "转写来源", rect(0., 130., 410., 20.), 13.);
        let source = self.workflow_picker(&view, std::iter::empty(), "场景转写来源", 97., 0);
        picker::set_rows(&source, &sources);
        if let Some(index) = selected_source {
            picker::select_id(&source, &sources[index].0);
        }
        self.label(&view, "识别语言", rect(0., 69., 410., 20.), 13.);
        let language = self.workflow_picker(
            &view,
            language::LANGUAGES.iter().map(|(_, title)| *title),
            "场景识别语言",
            38.,
            selected_language,
        );
        let dictionary =
            self.workflow_checkbox(&view, "使用个人词典", preferences.dictionary_enabled, 0.);
        let alert = self.workflow_alert(
            "新建听写场景",
            "新场景会保存当前输出规则，之后可手动应用。",
            &["保存场景", "取消"],
        );
        alert.setAccessoryView(Some(&view));
        loop {
            if alert.runModal() != NSAlertFirstButtonReturn || self.ivars().quitting.get() {
                return Ok(());
            }
            let Some(source_id) = picker::selected_id(&source) else {
                return Err("请选择转写来源。".into());
            };
            let preset = Preset {
                name: name.stringValue().to_string(),
                source_id,
                language: language::code(language.indexOfSelectedItem() as usize).into(),
                dictionary_enabled: dictionary.state() == NSControlStateValueOn,
                output_rules: preferences.output_rules,
            };
            let validation = {
                let slot = self.ivars().controller.borrow();
                preset.source(&slot.as_ref().unwrap().catalog)
            };
            match validation.and_then(|_| preferences.add_preset(preset)) {
                Ok(()) => return self.update_workflows(preferences),
                Err(message) => {
                    self.workflow_alert("检查场景设置", &message, &["返回编辑"])
                        .runModal();
                }
            }
        }
    }

    pub(super) fn confirm_named_scene(&self, name: &str) {
        self.workflow_dialog(|| {
            let preferences = self
                .ivars()
                .controller
                .borrow()
                .as_ref()
                .ok_or("听写尚未就绪。")?
                .workflows
                .clone();
            let preset = preferences
                .presets
                .iter()
                .find(|preset| preset.name == name)
                .cloned()
                .ok_or("场景已不存在。")?;
            self.apply_preset(&preset, preferences)
        });
    }

    fn apply_preset(&self, preset: &Preset, preferences: Workflows) -> Result<(), String> {
        let (source, source_title) = {
            let slot = self.ivars().controller.borrow();
            let catalog = &slot.as_ref().unwrap().catalog;
            (
                preset.source(catalog)?,
                catalog
                    .entries
                    .iter()
                    .find(|entry| entry.id == preset.source_id)
                    .unwrap()
                    .title
                    .clone(),
            )
        };
        let destination = source_manager::destination::Destination::for_session(&source);
        let language_title = language::LANGUAGES[language::index(&preset.language)].1;
        let dictionary = if preset.dictionary_enabled {
            "启用"
        } else {
            "关闭"
        };
        let stop_phrase = preset
            .output_rules
            .stop_phrase
            .map(|phrase| format!("去除结束词「{}」", phrase.text()));
        let output = [
            (preset.output_rules.trim_edges, "去除首尾空白"),
            (preset.output_rules.normalize_newlines, "统一换行为 LF"),
            (
                stop_phrase.is_some(),
                stop_phrase.as_deref().unwrap_or_default(),
            ),
        ]
        .into_iter()
        .filter_map(|(enabled, title)| enabled.then_some(title))
        .collect::<Vec<_>>()
        .join("、");
        let output = if output.is_empty() { "关闭" } else { &output };
        let mut details = format!(
            "来源：{source_title}\n来源标识：{}\n识别语言：{language_title}\n个人词典：{dictionary}\n输出规则：{output}\n\n{}",
            preset.source_id,
            destination.details(),
        );
        if preferences.app_rules.enabled {
            details.push_str("\n\n暂不使用按应用设置的来源、语言和输出规则，直至恢复应用匹配。");
        }
        if self
            .workflow_alert(
                &format!("应用「{}」？", preset.name),
                &details,
                &[APPLY, "取消"],
            )
            .runModal()
            != NSAlertFirstButtonReturn
            || self.ivars().quitting.get()
        {
            return Ok(());
        }
        let mut result = Err("听写尚未就绪。".into());
        self.with_controller(|c| {
            result =
                Self::commit_preset(c, preset, &source, preferences, &self.workflow_defaults());
        });
        result
    }

    pub(super) fn commit_preset(
        c: &mut Controller,
        preset: &Preset,
        confirmed: &crate::local_models::SessionSource,
        preferences: Workflows,
        defaults: &NSUserDefaults,
    ) -> Result<(), String> {
        Self::commit_preset_with_sync(c, preset, confirmed, preferences, defaults, || {
            defaults.synchronize()
        })
    }

    fn commit_preset_with_sync(
        c: &mut Controller,
        preset: &Preset,
        confirmed: &crate::local_models::SessionSource,
        mut preferences: Workflows,
        defaults: &NSUserDefaults,
        synchronize: impl Fn() -> bool,
    ) -> Result<(), String> {
        preferences.apply_preset_output(preset);
        let save = || -> Result<(), String> {
            let [words, phrases] = workflow_changes(&preferences)?;
            let changes = [
                (
                    ns_string!("transcriptionSource"),
                    NSString::from_str(&preset.source_id),
                ),
                (ns_string!("language"), NSString::from_str(&preset.language)),
                words,
                phrases,
            ];
            // Last fallible source check, after preparation and before **any** write.
            if &preset.source(&c.catalog)? != confirmed {
                return Err("来源配置已变化，请重新确认音频去向。".into());
            }
            Self::sync_workflow_preferences(defaults, &changes, synchronize)
        };
        if let Err(error) = save() {
            c.message = format!("未应用听写场景「{}」。{error}", preset.name);
            return Err(c.message.clone());
        }
        c.source_id.clone_from(&preset.source_id);
        c.language.clone_from(&preset.language);
        c.workflows = preferences;
        c.message = format!("已应用听写场景「{}」。", preset.name);
        Ok(())
    }

    fn update_workflows(&self, preferences: Workflows) -> Result<(), String> {
        let mut result = Err("听写尚未就绪。".into());
        self.with_controller(|c| result = self.commit_workflows(c, preferences));
        result
    }

    pub(super) fn sync_workflow_preferences(
        defaults: &NSUserDefaults,
        changes: &[(&NSString, Retained<NSString>)],
        synchronize: impl Fn() -> bool,
    ) -> Result<(), String> {
        let previous: Vec<_> = changes
            .iter()
            .map(|(key, _)| defaults.objectForKey(key))
            .collect();
        for (key, value) in changes {
            unsafe { defaults.setObject_forKey(Some(value), key) };
        }
        if synchronize() {
            return Ok(());
        }
        for ((key, _), old) in changes.iter().zip(previous) {
            if let Some(value) = old {
                unsafe { defaults.setObject_forKey(Some(&value), key) };
            } else {
                defaults.removeObjectForKey(key);
            }
        }
        Err(if synchronize() {
            "无法保存听写设置，已恢复原设置。"
        } else {
            "无法同步听写设置，请在重启后核对来源和语言。"
        }
        .into())
    }

    pub(super) fn workflow_defaults(&self) -> Retained<NSUserDefaults> {
        #[cfg(debug_assertions)]
        if let Some(defaults) = self
            .ivars()
            .dictionary_fixture_defaults
            .get()
            .or_else(|| self.ivars().source_defaults_fixture.get())
        {
            return defaults.clone();
        }
        NSUserDefaults::standardUserDefaults()
    }

    pub(super) fn commit_workflows(
        &self,
        c: &mut Controller,
        preferences: Workflows,
    ) -> Result<(), String> {
        let defaults = self.workflow_defaults();
        for (key, value) in workflow_changes(&preferences)? {
            unsafe { defaults.setObject_forKey(Some(&value), key) };
        }
        c.workflows = preferences;
        Ok(())
    }

    pub(super) fn workflow_alert(
        &self,
        title: &str,
        detail: &str,
        buttons: &[&str],
    ) -> Retained<NSAlert> {
        // A choice saved without an alert keeps the quick panel and its focus path.
        self.close_quick_panel();
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(detail));
        for button in buttons {
            let native = alert.addButtonWithTitle(&NSString::from_str(button));
            if matches!(*button, "取消" | "关闭") {
                native.setKeyEquivalent(ns_string!("\u{1b}"));
            }
        }
        alert
    }

    pub(super) fn workflow_view(&self, height: f64) -> Retained<NSView> {
        NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., 410., height))
    }

    pub(super) fn workflow_text(
        &self,
        view: &NSView,
        value: &str,
        label: &str,
        y: f64,
        height: f64,
        editable: bool,
    ) -> Retained<NSTextView> {
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(self.mtm()), rect(0., y, 410., height));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        let text = NSTextView::initWithFrame(
            NSTextView::alloc(self.mtm()),
            rect(0., 0., scroll.contentSize().width, height),
        );
        text.setRichText(false);
        text.setAutomaticQuoteSubstitutionEnabled(false);
        text.setAutomaticDashSubstitutionEnabled(false);
        text.setAutomaticTextReplacementEnabled(false);
        text.setAutomaticSpellingCorrectionEnabled(false);
        text.setAutomaticTextCompletionEnabled(false);
        text.setAutomaticLinkDetectionEnabled(false);
        text.setAutomaticDataDetectionEnabled(false);
        text.setContinuousSpellCheckingEnabled(false);
        text.setEditable(editable);
        text.setSelectable(true);
        text.setAccessibilityLabel(Some(&NSString::from_str(label)));
        text.setString(&NSString::from_str(value));
        scroll.setDocumentView(Some(&text));
        view.addSubview(&scroll);
        text
    }

    pub(super) fn workflow_checkbox(
        &self,
        view: &NSView,
        label: &str,
        checked: bool,
        y: f64,
    ) -> Retained<NSButton> {
        let check = NSButton::initWithFrame(NSButton::alloc(self.mtm()), rect(0., y, 410., 26.));
        check.setButtonType(NSButtonType::Switch);
        check.setTitle(&NSString::from_str(label));
        check.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        view.addSubview(&check);
        check
    }

    pub(super) fn workflow_picker<'a>(
        &self,
        view: &NSView,
        titles: impl IntoIterator<Item = &'a str>,
        label: &str,
        y: f64,
        index: usize,
    ) -> Retained<NSPopUpButton> {
        let popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm()),
            rect(0., y, 410., 30.),
            false,
        );
        for title in titles {
            popup.addItemWithTitle(&NSString::from_str(title));
        }
        popup.setAccessibilityLabel(Some(&NSString::from_str(label)));
        popup.selectItemAtIndex(index as isize);
        view.addSubview(&popup);
        popup
    }
}
