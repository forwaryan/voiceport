//! Preferences that are independent of the legacy source and language keys.
use crate::{
    dictation_dictionary::{Dictionary, Rule},
    dictation_output::{OutputPipeline, OutputRules},
    local_models::{Catalog, Model, SessionSource},
    local_runtime::{AppModelAssets, AppModelFailure, stage_app_model},
};
use serde::{Deserialize, Serialize};
use voiceport_control::DictationBlockReason as BlockReason;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Workflows {
    pub(crate) rules: Vec<Rule>,
    pub(crate) dictionary_enabled: bool,
    pub(crate) output_rules: OutputRules,
    pub(crate) presets: Vec<Preset>,
    pub(crate) app_rules: crate::dictation_app_rules::AppRules,
    #[serde(skip)]
    pub(crate) recovery: Option<DictionaryRecovery>,
}

// Only a pair of independently valid preference lists can enter recovery.
#[derive(Clone)]
pub(crate) struct DictionaryRecovery {
    rules: Vec<Rule>,
    phrases: String,
    pub(crate) error: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Preset {
    pub(crate) name: String,
    pub(crate) source_id: String,
    pub(crate) language: String,
    pub(crate) dictionary_enabled: bool,
    #[serde(default)]
    pub(crate) output_rules: OutputRules,
}

impl Workflows {
    pub(crate) fn load(saved: Option<&str>) -> Result<Self, String> {
        let Some(saved) = saved else {
            return Ok(Self::default());
        };
        let preferences: Self = serde_json::from_str(saved).map_err(|_| "无法读取听写设置。")?;
        Dictionary::compile(&preferences.rules)?;
        Ok(preferences)
    }

    // V1 readers ignore unknown fields on a rule. Keep snippets out of their
    // word list entirely, and preserve the row order for previews and export.
    pub(crate) fn encode_preferences(&self) -> Result<(String, String), String> {
        let mut legacy = self.clone();
        legacy.rules.retain(|rule| !rule.whole_phrase);
        let encode_error = |_| "无法保存听写设置。".to_string();
        // An unrelated setting may be saved while the original conflict is pending.
        // Preserve the sidecar verbatim, including positions clipped on load.
        if let Some(recovery) = &self.recovery
            && self.rules == recovery.rules
        {
            return Ok((
                serde_json::to_string(&legacy).map_err(encode_error)?,
                recovery.phrases.clone(),
            ));
        }
        Dictionary::compile(&self.rules)?;
        let phrases: Vec<_> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.whole_phrase)
            .collect();
        Ok((
            serde_json::to_string(&legacy).map_err(encode_error)?,
            serde_json::to_string(&phrases).map_err(encode_error)?,
        ))
    }

    pub(crate) fn load_preferences(
        legacy: Option<&str>,
        phrases: Option<&str>,
    ) -> Result<Self, String> {
        let mut settings = Self::load(legacy)?;
        let Some(phrases) = phrases else {
            return Ok(settings);
        };
        let invalid = || "无法读取整句规则。".to_string();
        let rows: Vec<(usize, Rule)> = serde_json::from_str(phrases).map_err(|_| invalid())?;
        let phrase_count = rows.len();
        if phrase_count > crate::dictation_dictionary::RULE_LIMIT {
            return Err(invalid());
        }
        let mut next = 0;
        for (index, rule) in rows {
            if !rule.whole_phrase
                || index < next
                || index >= crate::dictation_dictionary::RULE_LIMIT
            {
                return Err(invalid());
            }
            settings.rules.insert(index.min(settings.rules.len()), rule);
            next = index + 1;
        }
        if let Err(error) = Dictionary::compile(&settings.rules) {
            // A downgrade can introduce a collision or exceed the combined limit.
            // Reject malformed sidecars even when a collision masks a later error.
            let snippets: Vec<_> = settings
                .rules
                .iter()
                .filter(|r| r.whole_phrase)
                .cloned()
                .collect();
            if snippets.len() != phrase_count {
                return Err(invalid());
            }
            Dictionary::compile(&snippets)?;
            settings.recovery = Some(DictionaryRecovery {
                rules: settings.rules.clone(),
                phrases: phrases.to_owned(),
                error,
            });
        }
        Ok(settings)
    }

    pub(crate) fn replace_rules(&mut self, rules: Vec<Rule>) {
        self.rules = rules;
        self.recovery = None;
    }

    pub(crate) fn needs_application_target(&self) -> bool {
        self.app_rules.enabled
            || self.dictionary_enabled
                && self
                    .rules
                    .iter()
                    .any(|rule| !rule.paused && rule.bundle_id.is_some())
    }

    pub(crate) fn output_for_session(
        &self,
        dictionary_enabled: bool,
        output_rules: OutputRules,
    ) -> OutputPipeline {
        self.output_for_target(dictionary_enabled, output_rules, None)
    }

    pub(crate) fn output_for_target(
        &self,
        dictionary_enabled: bool,
        output_rules: OutputRules,
        target: Option<&str>,
    ) -> OutputPipeline {
        let rules = if dictionary_enabled && self.recovery.is_none() {
            &self.rules[..]
        } else {
            &[]
        };
        // If validated settings somehow become invalid, preserve the source text.
        OutputPipeline::compile_for_target(rules, output_rules, target).unwrap_or_default()
    }

    pub(crate) fn add_preset(&mut self, mut preset: Preset) -> Result<(), String> {
        let name = preset.name.trim();
        if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 40 {
            return Err("场景名称应为 1–40 个可显示字符。".into());
        }
        if self.presets.iter().any(|entry| entry.name == name) {
            return Err("已有同名场景。请更换名称，或先删除原场景。".into());
        }
        if self.presets.len() >= 32 {
            return Err("最多保存 32 个听写场景。".into());
        }
        preset.name = name.to_owned();
        self.presets.push(preset);
        Ok(())
    }

    pub(crate) fn apply_preset_output(&mut self, preset: &Preset) {
        self.dictionary_enabled = preset.dictionary_enabled;
        self.output_rules = preset.output_rules;
        self.app_rules.prioritize_manual_scene(&preset.name);
    }

    pub(crate) fn remove_preset(&mut self, index: usize) {
        let preset = self.presets.remove(index);
        self.app_rules.remove_scene(&preset.name);
    }
}

impl Preset {
    pub(crate) fn source(&self, catalog: &Catalog) -> Result<SessionSource, String> {
        let source = catalog.snapshot(&self.source_id)?;
        if !voiceport_core::language::supported(&self.language)
            || matches!(&source, SessionSource::Local(model) if !model.kind.supports_language(&self.language))
        {
            return Err("此场景的来源不支持保存的识别语言。".into());
        }
        Ok(source)
    }

    pub(crate) fn check_app_local_source(
        &self,
        catalog: &Catalog,
    ) -> Result<(), (BlockReason, String)> {
        self.stage_app_local_source(&self.app_local_model(catalog)?)
            .map(|_| ())
            .map_err(|failure| (BlockReason::SourceUnavailable, failure.message))
    }

    pub(crate) fn stage_app_local_source(
        &self,
        model: &Model,
    ) -> Result<(SessionSource, AppModelAssets), AppModelFailure> {
        let (model, assets) = stage_app_model(model, &self.language).map_err(|mut failure| {
            failure.message = self
                .app_source_error(BlockReason::SourceUnavailable, &failure.message)
                .1;
            failure
        })?;
        Ok((SessionSource::Local(model), assets))
    }

    pub(crate) fn app_local_model(
        &self,
        catalog: &Catalog,
    ) -> Result<Model, (BlockReason, String)> {
        let source = catalog
            .snapshot(&self.source_id)
            .map_err(|message| self.app_source_error(BlockReason::SourceUnavailable, &message))?;
        // A loopback HTTP address or a locally launched JSONL adapter can still forward audio.
        let SessionSource::Local(model) = source else {
            return Err(self.app_source_error(
                BlockReason::SourceUnavailable,
                "应用规则仅可选择 VoicePort 的本机模型。",
            ));
        };
        if !voiceport_core::language::supported(&self.language)
            || !model.kind.supports_language(&self.language)
        {
            return Err(self.app_source_error(
                BlockReason::UnsupportedLanguage,
                "模型不支持场景保存的识别语言。",
            ));
        }
        // The catalog may predate a model or engine removal; recheck before requesting capture.
        model
            .validate()
            .map_err(|message| self.app_source_error(BlockReason::SourceUnavailable, &message))?;
        Ok(model)
    }

    fn app_source_error(&self, reason: BlockReason, detail: &str) -> (BlockReason, String) {
        (
            reason,
            format!(
                "场景「{}」的本机来源不可用。不会改用全局来源。请检查应用输出规则。{detail}",
                self.name
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn workflow_preferences_accept_legacy_and_roundtrip_named_presets() {
        use super::*;
        use crate::local_models::CHATGPT;

        for input in [None, Some("{}"), Some(r#"{"legacy":true}"#)] {
            let old = Workflows::load(input).unwrap();
            assert!(!old.dictionary_enabled);
            assert!(old.presets.is_empty());
            assert_eq!(old.output_rules, OutputRules::default());
            assert!(
                old.output_for_session(false, old.output_rules)
                    .is_identity()
            );
        }
        let legacy = Workflows::load(Some(r#"{"presets":[{"name":"test","source_id":"chatgpt","language":"zh","dictionary_enabled":true}]}"#)).unwrap();
        assert_eq!(legacy.presets[0].output_rules, OutputRules::default());
        let mut config = Workflows::default();
        let preset = Preset {
            name: "中英会议".into(),
            source_id: CHATGPT.into(),
            language: "zh".into(),
            dictionary_enabled: true,
            output_rules: OutputRules {
                trim_edges: true,
                ..Default::default()
            },
        };
        config.add_preset(preset.clone()).unwrap();
        assert!(config.add_preset(preset).is_err());
        let saved = serde_json::to_string(&config).unwrap();
        let loaded = Workflows::load(Some(&saved)).unwrap();
        let preset = &loaded.presets[0];
        assert!(
            !loaded.dictionary_enabled,
            "saving does not activate a preset"
        );
        assert!(preset.dictionary_enabled);
        assert!(preset.output_rules.trim_edges);
        assert_eq!(preset.language, "zh");
        let catalog = Catalog::pending(CHATGPT);
        assert_eq!(preset.source(&catalog), Ok(SessionSource::ChatGpt));
        let mut unavailable = preset.clone();
        unavailable.source_id = "removed-source".into();
        assert!(unavailable.source(&catalog).is_err());
        unavailable.source_id = CHATGPT.into();
        unavailable.language = "unsupported-language".into();
        assert!(unavailable.source(&catalog).is_err());
    }

    #[test]
    fn whole_phrase_and_correction_keep_scope_and_type_across_reload() {
        use super::*;
        use crate::{dictation_correction::add_correction, dictation_dictionary::parse_rules};
        let mut settings = Workflows {
            dictionary_enabled: true,
            rules: parse_rules(
                "[整句]\n评审清单 → 检查边界\n[com.example.Mail]\n[整句]\n签名 → 谢谢",
            )
            .unwrap(),
            ..Default::default()
        };
        let mail = Some("com.example.Mail");
        assert!(add_correction(&settings.rules, mail, "签名", Some("新签名")).is_err());
        settings.rules = add_correction(&settings.rules, mail, "评审清单", Some("列表"))
            .unwrap()
            .unwrap();
        let (legacy, phrases) = settings.encode_preferences().unwrap();
        let restored = Workflows::load_preferences(Some(&legacy), Some(&phrases)).unwrap();
        assert_eq!(restored.rules, settings.rules);
        let local = restored.output_for_target(true, Default::default(), mail);
        let global = restored.output_for_session(true, Default::default());
        assert_eq!(local.process_final("请发评审清单").final_text(), "请发列表");
        assert_eq!(local.process_final("评审清单").final_text(), "列表");
        assert_eq!(local.process_final("签名").final_text(), "谢谢");
        assert_eq!(global.process_final("评审清单").final_text(), "检查边界");
        assert_eq!(
            global.process_final("请发评审清单").final_text(),
            "请发评审清单"
        );
        assert_eq!(global.process_final("签名").final_text(), "签名");
    }

    #[test]
    fn downgrade_recovery_requires_valid_lists_and_preserves_over_limit_rows() {
        use super::*;
        use crate::dictation_dictionary::{RULE_LIMIT, parse_rules};
        let mut old = Workflows::default();
        for index in 0..RULE_LIMIT {
            old.rules
                .extend(parse_rules(&format!("词{index} → 普通词")).unwrap());
        }
        let legacy = serde_json::to_string(&old).unwrap();
        let phrases = r#"[[255, {"input":"短语","output":"整句","whole_phrase":true}]]"#;
        let settings = Workflows::load_preferences(Some(&legacy), Some(phrases)).unwrap();
        assert_eq!(settings.rules.len(), RULE_LIMIT + 1);
        assert!(settings.recovery.as_ref().unwrap().error.contains("最多"));
        assert_eq!(settings.encode_preferences().unwrap().1, phrases);
        let mut edited = settings.clone();
        edited.rules[0].output = "改动".into();
        assert!(edited.encode_preferences().is_err());
        let invalid = r#"[[0,{"input":"词0","output":"整句","whole_phrase":true}],[1,{"input":"短语","output":"","whole_phrase":true}]]"#;
        assert!(Workflows::load_preferences(Some(&legacy), Some(invalid)).is_err());
    }

    #[test]
    fn downgrade_conflict_uses_canonical_input_and_exact_group() {
        use super::*;
        let phrases = r#"[[0,{"input":"café","output":"整句","whole_phrase":true}]]"#;
        let legacy = r#"{"rules":[{"input":"cafe\u0301","output":"普通词","bundle_id":"com.example.Mail"}]}"#;
        let settings = Workflows::load_preferences(Some(legacy), Some(phrases)).unwrap();
        assert!(settings.recovery.is_none());
        let output = settings.output_for_target(true, Default::default(), Some("com.example.Mail"));
        assert_eq!(output.process_final("café").final_text(), "普通词");
        let global = r#"{"rules":[{"input":"cafe\u0301","output":"普通词"}]}"#;
        let settings = Workflows::load_preferences(Some(global), Some(phrases)).unwrap();
        assert!(settings.recovery.is_some());
    }

    #[test]
    fn whole_phrase_survives_legacy_reader_and_resave_without_substring_expansion() {
        use super::*;
        #[derive(serde::Serialize, serde::Deserialize)]
        struct LegacyRule {
            input: String,
            output: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            bundle_id: Option<String>,
        }
        #[derive(serde::Serialize, serde::Deserialize)]
        struct LegacyWorkflows {
            dictionary_enabled: bool,
            rules: Vec<LegacyRule>,
        }
        let settings = Workflows {
            dictionary_enabled: true,
            rules: crate::dictation_dictionary::parse_rules(
                "[整句]\n评审清单 → 检查边界\n北经 → 北京\n[com.example.Chat]\n[整句]\n签名 → 谢谢",
            )
            .unwrap(),
            ..Default::default()
        };
        let (legacy, phrases) = settings.encode_preferences().unwrap();
        let mut old: LegacyWorkflows = serde_json::from_str(&legacy).unwrap();
        assert_eq!(old.rules.len(), 1);
        let old_settings = Workflows::load(Some(&legacy)).unwrap();
        let old_output = old_settings.output_for_session(true, Default::default());
        assert_eq!(
            old_output.process_final("请发评审清单").final_text(),
            "请发评审清单"
        );
        assert_eq!(old_output.process_final("在北经").final_text(), "在北京");
        old.rules[0].output = "新词".into();
        let saved = serde_json::to_string(&old).unwrap();
        let restored = Workflows::load_preferences(Some(&saved), Some(&phrases)).unwrap();
        assert_eq!(restored.rules[0], settings.rules[0]);
        assert_eq!(restored.rules[1].output, "新词");
        assert_eq!(restored.rules[2], settings.rules[2]);
        let output = restored.output_for_session(true, Default::default());
        assert_eq!(output.process_final("评审清单").final_text(), "检查边界");
        assert_eq!(
            output.process_final("请发评审清单").final_text(),
            "请发评审清单"
        );
        assert_eq!(
            Workflows::load_preferences(Some(&legacy), None)
                .unwrap()
                .rules,
            old_settings.rules
        );
        assert!(
            Workflows::load_preferences(Some(&legacy), Some(r#"[[0,{"input":"a","output":"b"}]]"#))
                .is_err()
        );
    }

    #[test]
    fn workflow_dictionary_migrates_old_rules_and_roundtrips_target_selection() {
        use super::*;
        let legacy = r#"{"dictionary_enabled":true,"rules":[{"input":"vp","output":"global"}]}"#;
        let mut settings = Workflows::load(Some(legacy)).unwrap();
        assert_eq!(settings.rules[0].bundle_id, None);
        assert_eq!(
            serde_json::to_value(&settings.rules).unwrap(),
            serde_json::from_str::<serde_json::Value>(legacy).unwrap()["rules"]
        );
        settings.rules.extend(
            crate::dictation_dictionary::parse_rules("[com.example.Chat]\nvp → local\nchat → only")
                .unwrap(),
        );
        let saved = serde_json::to_string(&settings).unwrap();
        let restored = Workflows::load(Some(&saved)).unwrap();
        assert!(restored.needs_application_target());
        for (target, expected) in [
            (None, "global chat"),
            (Some("com.example.Chat"), "local only"),
            (Some("com.example.chat"), "global chat"),
            (Some("com.example.Editor"), "global chat"),
        ] {
            let output = restored.output_for_target(true, restored.output_rules, target);
            assert_eq!(output.process("vp chat").final_text(), expected);
            assert!(
                restored
                    .output_for_target(false, restored.output_rules, target)
                    .is_identity()
            );
        }
        assert!(Workflows::load(Some(&saved.replace("com.example.Chat", "bad id"))).is_err());
        settings.rules.remove(0);
        assert!(
            settings
                .output_for_session(true, settings.output_rules)
                .is_identity()
        );
    }

    #[test]
    fn paused_application_rules_do_not_require_target_until_resumed() {
        use super::*;
        let legacy = r#"{"dictionary_enabled":true,"rules":[{"input":"vp","output":"local","bundle_id":"com.example.Chat"}]}"#;
        let mut settings = Workflows::load(Some(legacy)).unwrap();
        assert!(settings.needs_application_target());
        settings.rules[0].paused = true;
        let saved = serde_json::to_string(&settings).unwrap();
        let mut restored = Workflows::load(Some(&saved)).unwrap();
        assert!(!restored.needs_application_target());
        assert!(
            restored
                .output_for_target(true, restored.output_rules, Some("com.example.Chat"))
                .is_identity()
        );
        restored.rules[0].paused = false;
        assert!(restored.needs_application_target());
        assert!(
            restored
                .output_for_target(true, restored.output_rules, None)
                .is_identity()
        );
        restored.dictionary_enabled = false;
        assert!(!restored.needs_application_target());
    }

    #[test]
    fn scoped_preview_strips_one_stop_phrase_before_local_replacement() {
        use super::*;
        let settings = Workflows {
            rules: crate::dictation_dictionary::parse_rules(
                "vp → global\n[com.example.Chat]\nvp → local。听写结束",
            )
            .unwrap(),
            output_rules: OutputRules {
                stop_phrase: Some(crate::dictation_output::StopPhrase::Chinese),
                ..Default::default()
            },
            ..Default::default()
        };
        let output =
            settings.output_for_target(true, settings.output_rules, Some("com.example.Chat"));
        assert_eq!(
            output.process_final("vp。听写结束").final_text(),
            "local。听写结束。"
        );
        assert_eq!(output.process_final("听写结束").final_text(), "");
    }

    #[test]
    fn workflow_output_uses_explicit_session_choices() {
        use super::*;
        use crate::dictation_dictionary::parse_rules;

        let config = Workflows {
            rules: parse_rules("vp → VoicePort").unwrap(),
            ..Workflows::default()
        };
        let rules = OutputRules {
            trim_edges: true,
            ..Default::default()
        };
        assert_eq!(
            config
                .output_for_session(false, rules)
                .process(" vp ")
                .final_text(),
            "vp"
        );
        assert_eq!(
            config
                .output_for_session(true, rules)
                .process(" vp ")
                .final_text(),
            "VoicePort"
        );
    }
}
