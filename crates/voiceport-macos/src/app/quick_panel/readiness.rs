use super::*;
use crate::{
    delivery::model::ApplicationTarget, dictation_app_rules::AppRuleSelection,
    dictation_workflows::Preset,
};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Start,
    Stop,
    Add,
    Source,
    Language,
    Refresh,
    AppRule,
    Checks,
}

impl Action {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Start => "开始听写",
            Self::Stop => "停止并转写",
            Self::Add => "添加转写方式…",
            Self::Source => "更换来源",
            Self::Language => "调整语言",
            Self::Refresh => "打开转写来源…",
            Self::AppRule => "检查应用规则…",
            Self::Checks => "首次使用与自检…",
        }
    }
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_app_rule_rechecks_the_same_file_after_a_digest_read_error() {
    check_gguf_rule(crate::local_runtime::gguf::fixture::Stage::ReadError);
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_app_rule_reopens_after_bad_directory_swap_and_remembers_recovery() {
    check_gguf_rule(crate::local_runtime::gguf::fixture::Stage::Session(false));
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_app_rule_keeps_load_failure_through_one_post_open_stat_error() {
    check_gguf_rule(crate::local_runtime::gguf::fixture::Stage::LoadThenStatError);
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_app_rule_retries_only_the_failed_replacement_after_restoring_the_original() {
    for stat_error in [false, true] {
        check_gguf_rule(crate::local_runtime::gguf::fixture::Stage::Replacement {
            loaded: false,
            stat_error,
        });
    }
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_app_rule_rejects_a_loaded_replacement_after_restoring_the_original() {
    for stat_error in [false, true] {
        check_gguf_rule(crate::local_runtime::gguf::fixture::Stage::Replacement {
            loaded: true,
            stat_error,
        });
    }
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
fn check_gguf_rule(stage: crate::local_runtime::gguf::fixture::Stage) {
    use crate::{
        audio::devices::fixture::Backend,
        local_models::{CHATGPT, SessionSource},
        local_runtime::gguf::fixture::{Fixture, Stage},
        storage::{NAMESPACE, Storage},
    };
    let fixture = Fixture::new();
    let mut c = Controller::new();
    let backend = Backend::new(Storage::at(
        fixture.root.path().canonicalize().unwrap().join(NAMESPACE),
    ));
    let asr = c.install_audio_fixture(backend.clone());
    c.language = "en".into();
    let target = c.bind_fixture_editor(&fixture.entry().id);
    c.catalog.entries.push(fixture.entry());
    let saved = serde_json::to_string(&c.workflows).unwrap();
    let route = |c: &mut Controller| c.fixture_gui_route(Some(&target));
    let action = |c: &Controller| {
        let panel = Readiness::idle(c, true, || "authorized", || (false, Some(target.clone())));
        let preset = panel.local_preset.unwrap();
        assert_eq!(preset.source_id, fixture.entry().id);
        assert_eq!(preset.language, "zh");
        panel.action
    };
    let refresh = |c: &mut Controller| {
        let revision = c.catalog_revision;
        c.fixture_catalog_refresh().send(c.catalog.clone()).unwrap();
        c.poll_with_capture(
            |_| panic!("unexpected start"),
            |_, _, _, _| panic!("unexpected capture"),
        );
        assert_eq!(c.catalog_revision, revision + 1);
    };
    let read_error = matches!(stage, Stage::ReadError);
    let swap = matches!(stage, Stage::Session(false));
    if read_error {
        // A session opened before the read error must not release the failed rule.
        assert!(fixture.with_session(true, || route(&mut c)).is_some());
    }
    assert_eq!(action(&c), Some(Action::Start));
    assert!(fixture.with_stage(stage, || route(&mut c)).is_none());
    let generation = c.state.generation();
    let issue = c.app_source_issue().unwrap().1.to_owned();
    refresh(&mut c);
    let needs_reopen = match stage {
        Stage::Replacement { loaded, .. } => {
            // A was selected at preflight. The session check saw B. A is back
            // and must need only its own digest, even if B still owes a reopen.
            assert!(c.failed_app_rule().is_none());
            fixture.recheck(|| panic!("A inherited B's retry")).unwrap();
            refresh(&mut c);
            assert_eq!(action(&c), Some(Action::Start));
            assert_eq!(c.state.generation(), generation);
            if !loaded {
                assert!(issue.contains("无法打开 Orca GGUF"));
                fixture.swap_replacement();
            }
            !loaded
        }
        Stage::ReadError => {
            assert_eq!(action(&c), Some(Action::AppRule));
            assert!(issue.contains("未找到可读的 Orca GGUF"));
            fixture
                .recheck(|| panic!("unexpected session retry"))
                .unwrap();
            false
        }
        _ => {
            assert_eq!(action(&c), Some(Action::AppRule));
            true
        }
    };
    if needs_reopen {
        let mut retries = 0;
        if swap {
            fixture.swap_bad_digest();
        }
        assert!(
            fixture
                .recheck(|| {
                    retries += 1;
                    false
                })
                .is_err()
        );
        refresh(&mut c);
        for _ in 0..10 {
            assert_eq!(action(&c), Some(Action::AppRule));
            assert!(c.catalog.snapshot(&fixture.entry().id).is_err());
        }
        assert_eq!(retries, 1);
        assert_eq!(c.state.generation(), generation);
        fixture
            .recheck(|| {
                retries += 1;
                true
            })
            .unwrap();
        assert_eq!(retries, 2);
        if matches!(stage, Stage::Replacement { .. }) {
            refresh(&mut c);
            assert_eq!(action(&c), Some(Action::Start));
            fixture.swap_replacement();
            fixture
                .recheck(|| panic!("unexpected reopen of A"))
                .unwrap();
        }
    }
    refresh(&mut c);
    assert_eq!(action(&c), Some(Action::Start));
    if swap {
        // Returning to the already recovered identity must retain its Opened proof.
        fixture.swap_bad_digest();
        fixture
            .recheck(|| panic!("lost successful reopen"))
            .unwrap();
        refresh(&mut c);
        assert_eq!(action(&c), Some(Action::Start));
    }
    assert!(c.failed_app_rule().is_none());
    assert_eq!(c.app_source_issue().unwrap().1, issue);
    assert_eq!(c.state.generation(), generation);
    assert_eq!(
        fixture.with_session(true, || route(&mut c)),
        Some((SessionSource::Local(fixture.model.clone()), "zh".into()))
    );
    assert_eq!(action(&c), Some(Action::Start));
    assert_eq!(c.source_id, CHATGPT);
    assert_eq!(c.language, "en");
    assert_eq!(c.state.generation(), generation);
    assert_eq!(serde_json::to_string(&c.workflows).unwrap(), saved);
    assert!(!c.has_recent_dictations());
    asr.assert_no_job();
    assert_eq!(backend.counts(), (0, 0, 0, 0));
}

#[cfg(test)]
#[test]
fn gguf_app_rule_recovers_only_after_a_later_session_on_the_same_model() {
    use crate::local_models::{CHATGPT, SessionSource};
    use crate::local_runtime::gguf::fixture::{Fixture, fail_open};
    let fixture = Fixture::new();
    let mut c = Controller::new();
    let entry = fixture.entry();
    let target = c.bind_fixture_editor(&entry.id);
    c.catalog.entries.push(entry);
    let action = |c: &Controller| {
        let panel = Readiness::idle(c, true, || "authorized", || (false, Some(target.clone())));
        let preset = panel.local_preset.unwrap();
        assert_eq!(preset.source_id, fixture.entry().id);
        assert_eq!(preset.language, "zh");
        panel.action
    };
    assert_eq!(action(&c), Some(Action::Start));
    assert!(
        fixture
            .with_session(false, || c.fixture_gui_route(Some(&target)))
            .is_none()
    );
    let generation = c.state.generation();
    let issue = c.app_source_issue().unwrap().1.to_owned();
    assert!(issue.contains("GGUF"));
    assert_eq!(action(&c), Some(Action::AppRule));
    // Rebuilding the list and retrying the same failed session do not count as recovery.
    assert!(fixture.refresh(false).is_err());
    *c.catalog
        .entries
        .iter_mut()
        .find(|entry| entry.id == fixture.entry().id)
        .unwrap() = fixture.entry();
    assert_eq!(action(&c), Some(Action::AppRule));
    assert_eq!(c.state.generation(), generation);
    fixture.refresh(true).unwrap();
    assert_eq!(action(&c), Some(Action::Start));
    assert!(c.failed_app_rule().is_none());
    assert_eq!(c.app_source_issue().unwrap().1, issue);
    assert_eq!(c.state.generation(), generation);
    let route = fixture.with_session(true, || c.fixture_gui_route(Some(&target)));
    assert_eq!(
        route,
        Some((SessionSource::Local(fixture.model.clone()), "zh".into()))
    );
    assert_eq!(c.source_id, CHATGPT);
    fail_open(&fixture.model);
    assert_eq!(action(&c), Some(Action::AppRule));
    assert_eq!(c.state.generation(), generation);
}

pub(super) struct Readiness<'a> {
    pub state: &'static str,
    pub action: Option<Action>,
    pub reason: Option<Cow<'a, str>>,
    pub local_preset: Option<&'a Preset>,
}

impl<'a> Readiness<'a> {
    #[cfg(debug_assertions)]
    pub(super) fn read(c: &'a Controller, snapshot: &menu_surface::Snapshot) -> Self {
        Self::project(
            c,
            snapshot,
            || c.capture_permission_status().0,
            || {
                let app = NSWorkspace::sharedWorkspace().frontmostApplication();
                let own_app = app
                    .as_ref()
                    .is_some_and(|app| app.processIdentifier() == std::process::id() as i32);
                (
                    own_app,
                    app.as_deref().and_then(crate::hotkey::application_target),
                )
            },
        )
    }

    pub(super) fn project(
        c: &'a Controller,
        snapshot: &menu_surface::Snapshot,
        microphone: impl FnOnce() -> &'static str,
        frontmost: impl FnOnce() -> (bool, Option<ApplicationTarget>),
    ) -> Self {
        let recording = c.state.phase == Phase::Recording;
        if recording || !snapshot.idle || !snapshot.can_toggle {
            return Self {
                state: if recording || snapshot.appearance == StatusAppearance::Working {
                    snapshot.state
                } else {
                    "当前操作尚未结束"
                },
                action: (recording && snapshot.can_toggle).then_some(Action::Stop),
                reason: c.active_app_rule().map(Cow::Borrowed),
                local_preset: None,
            };
        }
        Self::idle(c, snapshot.trusted, microphone, frontmost)
    }

    pub(super) fn idle(
        c: &'a Controller,
        trusted: bool,
        microphone: impl FnOnce() -> &'static str,
        frontmost: impl FnOnce() -> (bool, Option<ApplicationTarget>),
    ) -> Self {
        let mut panel = Self {
            state: "就绪",
            action: Some(Action::Start),
            reason: None,
            local_preset: None,
        };
        if c.discovering() {
            return panel.with_state("正在检查来源…", None, None);
        }
        if c.catalog_refresh_failed() {
            return panel.with_state("来源检查未完成", Some(Action::Refresh), None);
        }

        let (own_app, target) = if c.automatic || c.workflows.app_rules.enabled {
            frontmost()
        } else {
            (false, None)
        };
        // Preview the rules for the application's bound start target. The
        // Controller still validates the source and input position on Start.
        match c.app_rule_for_target(target.as_ref()) {
            AppRuleSelection::Application {
                preset,
                local_source: true,
            } => {
                panel.local_preset = Some(preset);
                // A rejected start can know about resource changes before discovery.
                // The Controller revalidates the binding and its resources on read.
                let issue = c
                    .failed_app_rule()
                    .filter(|rule| {
                        target
                            .as_ref()
                            .is_some_and(|app| app.bundle == rule.bundle_id)
                    })
                    .map(|rule| rule.issue)
                    .or_else(|| match preset.source(&c.catalog) {
                        Ok(source) if source.is_local() => None,
                        Ok(_) => Some("应用规则仅可选择 VoicePort 的本机模型。".into()),
                        Err(error) => Some(error),
                    });
                if let Some(issue) = issue {
                    return panel.with_state(
                        "应用规则来源不可用",
                        Some(Action::AppRule),
                        Some(issue.into()),
                    );
                }
            }
            AppRuleSelection::MissingLocalScene(name) => {
                return panel.with_state(
                    "应用规则来源不可用",
                    Some(Action::AppRule),
                    Some(format!("场景「{name}」已不存在。").into()),
                );
            }
            _ if c.source_id.is_empty() || c.catalog.entries.is_empty() => {
                return panel.with_state("待设置 · 请选择转写来源", Some(Action::Add), None);
            }
            _ => {
                if let Some((action, reason)) = source_guidance(c) {
                    return panel.with_state("当前来源不可用", Some(action), Some(reason));
                }
            }
        }

        let microphone_issue = match microphone() {
            "notDetermined" => Some("VoicePort 尚未取得麦克风授权。"),
            "denied" => Some("麦克风访问被拒绝，请在系统设置中授权。"),
            "restricted" | "unavailable" => Some("当前系统无法提供麦克风访问。"),
            _ => None,
        };
        if let Some(reason) = microphone_issue {
            panel.with_state(
                "权限待检查 · 麦克风",
                Some(Action::Checks),
                Some(reason.into()),
            )
        } else if c.automatic && !trusted {
            panel.with_state(
                "权限待检查 · 辅助功能",
                Some(Action::Checks),
                Some("自动输入需要辅助功能授权。也可在自检中改为仅转写。".into()),
            )
        } else if c.automatic && own_app {
            panel.with_state(
                "自动输入已开启",
                None,
                Some("在要输入的应用里点击输入框，再按听写快捷键。".into()),
            )
        } else {
            panel
        }
    }

    fn with_state(
        mut self,
        state: &'static str,
        action: Option<Action>,
        reason: Option<Cow<'a, str>>,
    ) -> Self {
        self.state = state;
        self.action = action;
        self.reason = reason;
        self
    }
}
