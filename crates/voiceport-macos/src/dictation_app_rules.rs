//! Exact application-to-scene bindings. Local source selection is opt-in per binding.
use crate::{dictation_workflows::Preset, local_models::Catalog};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const MAX_RULES: usize = 32;
#[cfg(any(debug_assertions, test))]
const LOCAL_PREFIX: &str = "本机 ";

#[derive(Clone, Default)]
pub(crate) struct RuleRow {
    pub(crate) bundle_id: String,
    pub(crate) scene: String,
    pub(crate) local_source: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub(crate) struct AppRules {
    pub(crate) enabled: bool,
    bindings: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    local_sources: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manual_scene: Option<String>,
}

pub(crate) enum AppRuleSelection<'a> {
    Global,
    Application {
        preset: &'a Preset,
        local_source: bool,
    },
    Manual(&'a str),
    MissingLocalScene(&'a str),
}

pub(crate) fn valid_bundle_id(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

impl AppRules {
    pub(crate) fn set_enabled(
        &mut self,
        enabled: bool,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<(), String> {
        if enabled {
            self.validate_local_bindings(presets, catalog)
                .map_err(|(bundle, error)| format!("应用规则 {bundle}：{error}"))?;
        }
        self.enabled = enabled;
        self.manual_scene = None;
        Ok(())
    }

    fn validate_local_bindings(
        &self,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<(), (&str, String)> {
        let mut validated = BTreeSet::new();
        for id in &self.local_sources {
            let Some(scene) = self.bindings.get(id) else {
                continue;
            };
            if !validated.insert(scene) {
                continue;
            }
            let preset = presets
                .iter()
                .find(|preset| &preset.name == scene)
                .ok_or_else(|| (id.as_str(), format!("场景「{scene}」已不存在。")))?;
            preset
                .check_app_local_source(catalog)
                .map_err(|(_, error)| (id.as_str(), error))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn enable_fixture(&mut self) {
        self.enabled = true;
        self.manual_scene = None;
    }

    pub(crate) fn prioritize_manual_scene(&mut self, name: &str) {
        self.manual_scene = self.enabled.then(|| name.to_owned());
    }

    pub(crate) fn selection<'a>(
        &'a self,
        bundle_id: Option<&str>,
        presets: &'a [Preset],
    ) -> AppRuleSelection<'a> {
        if self.enabled
            && let Some(name) = self.manual_scene.as_deref()
            && presets.iter().any(|preset| preset.name == name)
        {
            return AppRuleSelection::Manual(name);
        }
        let Some(id) = bundle_id.filter(|id| self.enabled && valid_bundle_id(id)) else {
            return AppRuleSelection::Global;
        };
        let Some(scene) = self.bindings.get(id) else {
            return AppRuleSelection::Global;
        };
        let local_source = self.local_sources.contains(id);
        match presets.iter().find(|preset| &preset.name == scene) {
            Some(preset) => AppRuleSelection::Application {
                preset,
                local_source,
            },
            // An inconsistent saved binding must not silently use a remote default.
            None if local_source => AppRuleSelection::MissingLocalScene(scene),
            None => AppRuleSelection::Global,
        }
    }

    pub(crate) fn assign(
        &mut self,
        bundle_id: &str,
        scene: &str,
        presets: &[Preset],
    ) -> Result<(), String> {
        if !valid_bundle_id(bundle_id) {
            return Err("请输入有效的应用 Bundle ID，例如 com.example.Editor。".into());
        }
        if !presets.iter().any(|preset| preset.name == scene) {
            return Err("请选择一个已保存的听写场景。".into());
        }
        if self.bindings.len() >= MAX_RULES && !self.bindings.contains_key(bundle_id) {
            return Err(format!("最多保存 {MAX_RULES} 条应用输出规则。"));
        }
        let previous = self.bindings.insert(bundle_id.into(), scene.into());
        if previous.as_deref() != Some(scene) {
            // An output-only assignment does not authorize a different scene's source.
            self.local_sources.remove(bundle_id);
        }
        Ok(())
    }

    pub(crate) fn set_local_source(
        &mut self,
        bundle_id: &str,
        scene: &str,
        enabled: bool,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<(), String> {
        if self.bindings.get(bundle_id).map(String::as_str) != Some(scene) {
            return Err("The application is no longer bound to the expected scene.".into());
        }
        if enabled {
            presets
                .iter()
                .find(|preset| preset.name == scene)
                .ok_or("The bound scene is missing.")?
                .check_app_local_source(catalog)
                .map_err(|(_, message)| message)?;
            self.local_sources.insert(bundle_id.to_owned());
        } else {
            self.local_sources.remove(bundle_id);
        }
        Ok(())
    }

    pub(crate) fn remove(&mut self, bundle_id: &str) -> bool {
        self.local_sources.remove(bundle_id);
        self.bindings.remove(bundle_id).is_some()
    }

    pub(crate) fn remove_scene(&mut self, name: &str) {
        self.bindings.retain(|_, scene| scene != name);
        self.local_sources
            .retain(|id| self.bindings.contains_key(id));
        if self.manual_scene.as_deref() == Some(name) {
            self.manual_scene = None;
        }
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = RuleRow> + '_ {
        self.bindings.iter().map(|(id, scene)| RuleRow {
            bundle_id: id.clone(),
            scene: scene.clone(),
            local_source: self.local_sources.contains(id),
        })
    }

    pub(crate) fn from_rows(
        enabled: bool,
        rows: impl IntoIterator<Item = RuleRow>,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<Self, (usize, String)> {
        Self::validate_rows(
            enabled,
            rows.into_iter().map(Ok).enumerate(),
            presets,
            catalog,
        )
    }

    fn validate_rows(
        enabled: bool,
        rows: impl IntoIterator<Item = (usize, Result<RuleRow, String>)>,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<Self, (usize, String)> {
        let mut next = Self {
            enabled,
            ..Self::default()
        };
        let mut local_lines = BTreeMap::new();
        for (index, row) in rows {
            let row = row.map_err(|error| (index, error))?;
            let id = row.bundle_id.trim();
            if next.bindings.contains_key(id) {
                return Err((index, "Bundle ID 已有规则。".into()));
            }
            next.assign(id, &row.scene, presets)
                .map_err(|error| (index, error))?;
            if row.local_source {
                local_lines.insert(id.to_owned(), index);
                next.local_sources.insert(id.into());
            }
        }
        if enabled {
            next.validate_local_bindings(presets, catalog)
                .map_err(|(id, error)| (local_lines[id], error))?;
        }
        Ok(next)
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn from_editor(
        enabled: bool,
        text: &str,
        presets: &[Preset],
        catalog: &Catalog,
    ) -> Result<Self, String> {
        let rows = text.lines().enumerate().filter_map(|(index, line)| {
            if line.trim().is_empty() {
                return None;
            }
            let row = line.split_once('→').map(|(id, scene)| {
                let id = id.trim();
                let local = id.strip_prefix(LOCAL_PREFIX);
                RuleRow {
                    bundle_id: local.map_or(id, str::trim_start).into(),
                    scene: scene.trim().into(),
                    local_source: local.is_some(),
                }
            });
            Some((
                index,
                row.ok_or_else(|| "应使用 Bundle ID → 场景名称。".into()),
            ))
        });
        Self::validate_rows(enabled, rows, presets, catalog)
            .map_err(|(index, error)| format!("第 {} 行：{error}", index + 1))
    }

    #[cfg(test)]
    pub(crate) fn editor_text(&self) -> String {
        self.bindings
            .iter()
            .map(|(id, scene)| {
                let prefix = if self.local_sources.contains(id) {
                    LOCAL_PREFIX
                } else {
                    ""
                };
                format!("{prefix}{id} → {scene}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use crate::dictation_workflows::Workflows;

    fn preferences() -> Workflows {
        Workflows::load(Some(
            r#"{"presets":[
                {"name":"写作","source_id":"removed-source","language":"zh","dictionary_enabled":true},
                {"name":"聊天 → 简短","source_id":"other-source","language":"en","dictionary_enabled":false}
            ]}"#,
        ))
        .unwrap()
    }

    #[test]
    fn app_rules_legacy_disabled_exact_match_and_global_fallback() {
        use super::{AppRuleSelection, AppRules};

        let mut prefs = preferences();
        let rules = &mut prefs.app_rules;
        assert_eq!(*rules, AppRules::default());
        rules
            .assign("com.example.Editor", "写作", &prefs.presets)
            .unwrap();
        assert!(matches!(
            rules.selection(Some("com.example.Editor"), &prefs.presets),
            AppRuleSelection::Global
        ));
        rules.enabled = true;
        assert!(matches!(
            rules.selection(Some("com.example.Editor"), &prefs.presets),
            AppRuleSelection::Application { preset, local_source: false } if preset.name == "写作"
        ));
        for id in [
            None,
            Some(""),
            Some("Editor"),
            Some("com.example.editor"),
            Some("com.example.Editor.beta"),
            Some(" com.example.Editor"),
        ] {
            assert!(
                matches!(
                    rules.selection(id, &prefs.presets),
                    AppRuleSelection::Global
                ),
                "{id:?}"
            );
        }
        assert!(matches!(
            rules.selection(Some("com.example.Editor"), &[]),
            AppRuleSelection::Global
        ));
        let saved = serde_json::to_string(&prefs).unwrap();
        assert!(!saved.contains("local_sources"));
        let loaded = Workflows::load(Some(&saved)).unwrap();
        assert_eq!(loaded.app_rules, prefs.app_rules);
        assert!(matches!(
            loaded
                .app_rules
                .selection(Some("com.example.Editor"), &loaded.presets),
            AppRuleSelection::Application {
                local_source: false,
                ..
            }
        ));
    }

    #[test]
    fn app_rules_edit_roundtrip_validation_and_scene_removal() {
        use super::{AppRuleSelection, AppRules, Catalog, MAX_RULES};
        use crate::local_models::CHATGPT;

        let mut prefs = preferences();
        let catalog = Catalog::pending(CHATGPT);
        let rules = &mut prefs.app_rules;
        *rules = AppRules::from_editor(
            true,
            "com.example.Chat → 聊天 → 简短\n\ncom.example.Editor → 写作",
            &prefs.presets,
            &catalog,
        )
        .unwrap();
        assert_eq!(
            AppRules::from_rows(true, rules.rows(), &prefs.presets, &catalog)
                .unwrap()
                .editor_text(),
            rules.editor_text(),
        );
        assert!(
            AppRules::from_editor(
                true,
                "com.example.Chat → 写作\n本机 com.example.Chat → 写作",
                &prefs.presets,
                &catalog,
            )
            .unwrap_err()
            .contains("Bundle ID 已有规则")
        );
        assert!(
            rules
                .assign("https://example.com", "写作", &prefs.presets)
                .is_err()
        );
        assert!(
            rules
                .assign("com.example.Chat", "未知场景", &prefs.presets)
                .is_err()
        );
        assert!(matches!(
            rules.selection(Some("com.example.Chat"), &prefs.presets),
            AppRuleSelection::Application { preset, .. } if preset.name == "聊天 → 简短"
        ));
        for i in 2..MAX_RULES {
            rules
                .assign(&format!("com.example.App{i}"), "写作", &prefs.presets)
                .unwrap();
        }
        assert!(
            rules
                .assign("com.example.New", "写作", &prefs.presets)
                .is_err()
        );
        rules
            .assign("com.example.Editor", "聊天 → 简短", &prefs.presets)
            .unwrap();
        prefs.remove_preset(1);
        assert!(matches!(
            prefs
                .app_rules
                .selection(Some("com.example.Editor"), &prefs.presets),
            AppRuleSelection::Global
        ));
        assert!(!prefs.app_rules.remove("com.example.Chat"));
        assert!(prefs.app_rules.remove("com.example.App2"));
    }

    #[test]
    fn app_rules_opt_in_roundtrips_and_does_not_follow_reassignment() {
        use super::{AppRuleSelection, AppRules, Catalog};
        use crate::local_models::CHATGPT;

        const EDITOR: &str = "com.example.Editor";
        const RULES: &str = "本机 com.example.Chat → 写作\n本机 com.example.Editor → 写作";
        let mut prefs = preferences();
        let catalog = Catalog::pending(CHATGPT);
        // A user can disable a stale binding without losing it; saving it enabled is rejected.
        prefs.app_rules = AppRules::from_editor(false, RULES, &prefs.presets, &catalog).unwrap();
        assert!(
            AppRules::from_editor(true, RULES, &prefs.presets, &catalog)
                .unwrap_err()
                .contains("第 1 行")
        );
        let saved = serde_json::to_string(&prefs).unwrap();
        let mut loaded = Workflows::load(Some(&saved)).unwrap();
        assert_eq!(loaded.app_rules.editor_text(), RULES);
        assert_eq!(
            AppRules::from_rows(false, loaded.app_rules.rows(), &loaded.presets, &catalog).unwrap(),
            loaded.app_rules,
        );
        let mut rows: Vec<_> = loaded.app_rules.rows().collect();
        rows[0].local_source = false;
        assert_eq!(
            AppRules::from_rows(true, rows, &loaded.presets, &catalog)
                .unwrap_err()
                .0,
            1,
            "the stale local model is reported on the row that opts in",
        );
        let mut rows: Vec<_> = loaded.app_rules.rows().collect();
        rows[1].bundle_id = rows[0].bundle_id.clone();
        let (index, error) =
            AppRules::from_rows(false, rows, &loaded.presets, &catalog).unwrap_err();
        assert_eq!(index, 1);
        assert!(error.contains("Bundle ID 已有规则"));
        assert_eq!(loaded.app_rules.editor_text(), RULES);
        assert!(matches!(
            loaded.app_rules.selection(Some(EDITOR), &loaded.presets),
            AppRuleSelection::Global
        ));
        let rules = &mut loaded.app_rules;
        assert!(rules.set_enabled(true, &loaded.presets, &catalog).is_err());
        assert!(!rules.enabled);
        rules.enable_fixture();
        rules.assign(EDITOR, "写作", &loaded.presets).unwrap();
        assert!(matches!(
            rules.selection(Some(EDITOR), &loaded.presets),
            AppRuleSelection::Application {
                local_source: true,
                ..
            }
        ));
        rules
            .assign(EDITOR, "聊天 → 简短", &loaded.presets)
            .unwrap();
        assert!(matches!(
            rules.selection(Some(EDITOR), &loaded.presets),
            AppRuleSelection::Application {
                local_source: false,
                ..
            }
        ));
        assert!(rules.remove("com.example.Chat"));
        assert!(rules.local_sources.is_empty());
        loaded.app_rules = AppRules::from_editor(false, RULES, &loaded.presets, &catalog).unwrap();
        loaded.remove_preset(0);
        assert!(loaded.app_rules.editor_text().is_empty());
        assert!(loaded.app_rules.local_sources.is_empty());
    }
}
