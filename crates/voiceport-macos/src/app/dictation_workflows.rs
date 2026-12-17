//! Explicit GUI entry points for dictation output and manual presets.
use super::*;
use crate::{
    dictation_output::OutputRules,
    dictation_workflows::{Preset, Workflows},
    dictionary_exchange as exchange,
};
use objc2_foundation::NSArray;
use std::path::PathBuf;
use voiceport_control::DictionaryImportMode;
use voiceport_core::language;

pub(in crate::app) mod app_rules;

const APPLY: &str = "应用场景";

pub(super) fn load(controller: &mut Controller, defaults: &NSUserDefaults) {
    let saved = defaults.stringForKey(ns_string!("dictationWorkflowsV1"));
    match Workflows::load(saved.as_ref().map(|value| value.to_string()).as_deref()) {
        Ok(preferences) => controller.workflows = preferences,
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
        iv.workflow_dialog.set(true);
        if let Err(error) = action() {
            self.workflow_alert("无法完成操作", &error, &["好"])
                .runModal();
        }
        iv.workflow_dialog.set(false);
        self.refresh();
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
                "原始转写",
                "应用文字处理规则前的本次听写结果。",
                &["关闭", "复制原始转写"],
            );
            alert.setAccessoryView(Some(&view));
            if alert.runModal() == NSAlertSecondButtonReturn {
                if !self.copy_dictation_text(&original) {
                    return Err("复制失败，请重新打开原始转写后重试。".into());
                }
                self.with_controller(|c| c.record_raw_copy(generation, &original));
            }
            Ok(())
        });
    }

    fn edit_dictionary(&self) -> Result<(), String> {
        let mut preferences = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .workflows
            .clone();
        let view = self.workflow_view(324.);
        let enable = self.workflow_checkbox(
            &view,
            "启用转写后替换",
            preferences.dictionary_enabled,
            298.,
        );
        self.label(&view, "纠错与常用短语", rect(0., 273., 410., 22.), 13.);
        let rules = self.workflow_text(
            &view,
            &exchange::format_editor(&preferences.rules),
            "词典规则",
            137.,
            130.,
            true,
        );
        let trim = self.workflow_checkbox(
            &view,
            "去除首尾空白",
            preferences.output_rules.trim_edges,
            109.,
        );
        let newlines = self.workflow_checkbox(
            &view,
            "统一换行为 LF",
            preferences.output_rules.normalize_newlines,
            81.,
        );
        self.label(&view, "试一段文字", rect(0., 55., 410., 22.), 13.);
        let sample = self.workflow_text(&view, "", "输出预览输入", 0., 52., true);
        let alert = self.workflow_alert(
            "个人词典与输出",
            "规则在本机替换最终转写文字，识别模型不会收到词典。每行用 → 分隔，例如 北经 → 北京。词典也支持 UTF-8 CSV。可在本机预览草稿。",
            &["保存", "预览", "交换文件…", "取消"],
        );
        alert.setAccessoryView(Some(&view));
        loop {
            let response = alert.runModal();
            if self.ivars().quitting.get() {
                return Ok(());
            }
            if response == NSAlertThirdButtonReturn {
                if let Err(error) = self.exchange_dictionary(&rules) {
                    self.workflow_alert("无法交换词典", &error, &["返回编辑"])
                        .runModal();
                }
                continue;
            }
            if response != NSAlertFirstButtonReturn && response != NSAlertSecondButtonReturn {
                return Ok(());
            }
            let candidate = match exchange::parse_editor(&rules.string().to_string()) {
                Ok(candidate) => candidate,
                Err(message) => {
                    self.workflow_alert("检查词典规则", &message, &["返回编辑"])
                        .runModal();
                    continue;
                }
            };
            preferences.rules = candidate;
            preferences.dictionary_enabled = enable.state() == NSControlStateValueOn;
            preferences.output_rules = OutputRules {
                trim_edges: trim.state() == NSControlStateValueOn,
                normalize_newlines: newlines.state() == NSControlStateValueOn,
            };
            if response == NSAlertSecondButtonReturn {
                let sample = sample.string().to_string();
                let pipeline = preferences
                    .output_for_session(preferences.dictionary_enabled, preferences.output_rules);
                let stages = pipeline.process(&sample);
                let preview = self.workflow_view(247.);
                for (label, text, y) in [
                    ("原文", stages.original, 166.),
                    ("词典结果", stages.after_dictionary.as_ref(), 83.),
                    ("最终输出", stages.final_text(), 0.),
                ] {
                    self.label(&preview, label, rect(0., y + 58., 410., 20.), 13.);
                    self.workflow_text(&preview, text, label, y, 56., false);
                }
                let result = self.workflow_alert(
                    "输出预览",
                    "最终输出是面板保留的正文。自动输入会将换行和控制字符转为空格，不会发送回车。",
                    &["返回编辑"],
                );
                result.setAccessoryView(Some(&preview));
                result.runModal();
                continue;
            }
            self.update_workflows(preferences)?;
            self.with_controller(|c| c.message = "已保存个人词典与输出规则。".into());
            return Ok(());
        }
    }

    fn exchange_dictionary(&self, editor: &NSTextView) -> Result<(), String> {
        let action = self.workflow_alert(
            "交换个人词典",
            "导入到当前草稿，或将已保存规则导出为 UTF-8 CSV。",
            &["导入…", "导出已保存规则…", "取消"],
        );
        match action.runModal() {
            response if response == NSAlertFirstButtonReturn => self.import_dictionary(editor),
            response if response == NSAlertSecondButtonReturn => {
                let panel = NSSavePanel::savePanel(self.mtm());
                panel.setNameFieldStringValue(ns_string!("VoicePort-词典.csv"));
                panel.setMessage(Some(ns_string!("请使用新的 .csv 文件名。")));
                if panel.runModal() == NSModalResponseOK && !self.ivars().quitting.get() {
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
                        &format!("已导出 {} 条规则。", saved.len()),
                        &["好"],
                    )
                    .runModal();
                }
                Ok(())
            }
            _ => Ok(()),
        }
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
            "合并时保留草稿中同名原词的现有规则。替换会从草稿移除文件中没有的规则。",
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
        let preferences = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .workflows
            .clone();
        if preferences.presets.is_empty() {
            if self
                .workflow_alert(
                    "听写场景",
                    "保存来源、识别语言、词典开关和当前输出规则，之后可手动应用。",
                    &["新建场景", "关闭"],
                )
                .runModal()
                == NSAlertFirstButtonReturn
            {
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
            0,
        );
        let alert = self.workflow_alert(
            "听写场景",
            "选择一个场景，确认后将应用到当前听写设置。",
            &[APPLY, "新建场景", "删除场景", "关闭"],
        );
        alert.setAccessoryView(Some(&view));
        let response = alert.runModal();
        if self.ivars().quitting.get() {
            return Ok(());
        }
        if response == NSAlertSecondButtonReturn {
            return self.create_preset(preferences);
        }
        let index = picker.indexOfSelectedItem() as usize;
        let Some(preset) = preferences.presets.get(index) else {
            return Ok(());
        };
        if response == NSAlertFirstButtonReturn {
            self.apply_preset(preset, preferences.clone())?;
        } else if response == NSAlertThirdButtonReturn
            && self
                .workflow_alert("删除听写场景", &preset.name, &["删除", "取消"])
                .runModal()
                == NSAlertFirstButtonReturn
            && !self.ivars().quitting.get()
        {
            let mut preferences = preferences;
            preferences.remove_preset(index);
            self.update_workflows(preferences)?;
        }
        Ok(())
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
        let output = [
            (preset.output_rules.trim_edges, "去除首尾空白"),
            (preset.output_rules.normalize_newlines, "统一换行为 LF"),
        ]
        .into_iter()
        .filter_map(|(enabled, title)| enabled.then_some(title))
        .collect::<Vec<_>>()
        .join("、");
        let output = if output.is_empty() { "关闭" } else { &output };
        let mut details = format!(
            "来源：{source_title}\n识别语言：{language_title}\n个人词典：{dictionary}\n输出规则：{output}\n\n{}",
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
            let encoded = serde_json::to_string(&preferences).map_err(|_| "无法保存听写设置。")?;
            let changes = [
                (
                    ns_string!("transcriptionSource"),
                    NSString::from_str(&preset.source_id),
                ),
                (ns_string!("language"), NSString::from_str(&preset.language)),
                (
                    ns_string!("dictationWorkflowsV1"),
                    NSString::from_str(&encoded),
                ),
            ];
            let previous = changes
                .each_ref()
                .map(|(key, _)| defaults.objectForKey(key));
            // Last fallible source check, after preparation and before **any** write.
            if &preset.source(&c.catalog)? != confirmed {
                return Err("来源配置已变化，请重新确认音频去向。".into());
            }
            for (key, value) in &changes {
                unsafe { defaults.setObject_forKey(Some(value), key) };
            }
            if !synchronize() {
                for ((key, _), old) in changes.iter().zip(previous) {
                    if let Some(value) = old {
                        unsafe { defaults.setObject_forKey(Some(&value), key) };
                    } else {
                        defaults.removeObjectForKey(key);
                    }
                }
                return Err(if synchronize() {
                    "无法保存听写设置，已恢复原设置。"
                } else {
                    "无法同步听写设置，请在重启后核对来源和语言。"
                }
                .into());
            }
            Ok(())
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
        let encoded = serde_json::to_string(&preferences).map_err(|_| "无法保存听写设置。")?;
        let defaults = self.workflow_defaults();
        unsafe {
            defaults.setObject_forKey(
                Some(&NSString::from_str(&encoded)),
                ns_string!("dictationWorkflowsV1"),
            );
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

    fn workflow_view(&self, height: f64) -> Retained<NSView> {
        NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., 410., height))
    }

    fn workflow_text(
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

    fn workflow_checkbox(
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

    fn workflow_picker<'a>(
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
