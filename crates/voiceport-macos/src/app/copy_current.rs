//! Optional global shortcut for the current GUI result only.
use super::*;
use crate::{hotkey::GlobalHotKey, shortcut::Shortcut};
use objc2::rc::Weak;
use std::time::Instant;

fn preference_key() -> &'static NSString {
    ns_string!("copyCurrentShortcut")
}
const HELP: &str = "听写结束后 1 分钟内复制本轮完整终稿。";

#[derive(Default)]
pub(super) struct Binding {
    pub(super) binding: Option<Shortcut>,
    hotkey: Option<GlobalHotKey>,
    error: Option<String>,
}

impl Binding {
    pub(super) fn reconcile(&self) {
        if let (Some(key), Some(hotkey)) = (self.binding, &self.hotkey) {
            hotkey.active_stroke(key);
        }
    }

    fn replace(
        &mut self,
        candidate: Shortcut,
        dictation: Shortcut,
        register: impl FnOnce(Shortcut) -> Result<GlobalHotKey, String>,
    ) -> Result<(), String> {
        check_conflict(candidate, dictation)?;
        if self.binding != Some(candidate) || self.hotkey.is_none() {
            let hotkey = register(candidate)?;
            self.hotkey = Some(hotkey);
            self.binding = Some(candidate);
        }
        Ok(())
    }

    fn restore(
        &mut self,
        defaults: &NSUserDefaults,
        dictation: Shortcut,
        register: impl FnOnce(Shortcut) -> Result<GlobalHotKey, String>,
    ) {
        let Some(saved) = defaults.stringForKey(preference_key()) else {
            return;
        };
        let result = Shortcut::load_optional(&saved.to_string())
            .ok_or_else(|| "快捷键设置无效，请重新选择。".to_string())
            .and_then(|key| self.replace(key, dictation, register));
        self.error = result.err();
    }

    fn save(
        &mut self,
        defaults: &NSUserDefaults,
        key: Shortcut,
        dictation: Shortcut,
        register: impl FnOnce(Shortcut) -> Result<GlobalHotKey, String>,
    ) {
        self.error = self.replace(key, dictation, register).err();
        if self.error.is_none() {
            let saved = serde_json::to_string(&key).expect("shortcut serialization");
            unsafe {
                defaults.setObject_forKey(Some(&NSString::from_str(&saved)), preference_key())
            };
        }
    }

    fn disable(&mut self, defaults: &NSUserDefaults) {
        *self = Self::default();
        defaults.removeObjectForKey(preference_key());
    }
}

fn check_conflict(key: Shortcut, dictation: Shortcut) -> Result<(), String> {
    if key == dictation || key == Shortcut::REPASTE {
        return Err("该组合已用于听写或重贴，请换一组。".into());
    }
    Ok(())
}

impl Delegate {
    fn copy_current_hotkey(&self) -> GlobalHotKey {
        let owner = Weak::new(self);
        GlobalHotKey::on_event(move |event| {
            if let crate::hotkey::HotKeyEvent::Press(press) = event
                && let Some(owner) = owner.load()
            {
                owner.copy_current_pressed(press.at);
            }
        })
    }

    fn copy_current_pressed(&self, pressed: Instant) {
        let iv = self.ivars();
        if iv.quitting.get() || self.settings_locked() {
            return;
        }
        let preparing = iv.permission_rx.borrow().is_some()
            || iv.pending_hotkey.borrow().is_some()
            || iv
                .quick_panel
                .get()
                .is_some_and(quick_panel::QuickPanel::dictation_handoff_pending)
            || iv
                .control
                .try_borrow()
                .map_or(true, |control| control.preparing());
        self.with_controller(|c| {
            if preparing {
                c.current_copy_notice("正在准备听写，暂不能复制本轮文字。");
            } else {
                c.copy_current_with(pressed, |text| self.copy_dictation_text(text));
            }
        });
    }

    fn register_copy_current(&self, key: Shortcut) -> Result<GlobalHotKey, String> {
        let mut hotkey = self.copy_current_hotkey();
        hotkey.register(key).map_err(|error| error.to_string())?;
        Ok(hotkey)
    }

    pub(super) fn restore_copy_current_shortcut(&self, defaults: &NSUserDefaults) {
        let iv = self.ivars();
        iv.copy_current
            .borrow_mut()
            .restore(defaults, iv.shortcut_binding.get(), |key| {
                self.register_copy_current(key)
            });
    }

    pub(super) fn change_copy_current_shortcut(&self) {
        let iv = self.ivars();
        if !self.may_change_shortcut() {
            self.refresh();
            return;
        }
        let Some(control) = iv.copy_current_control.get() else {
            return;
        };
        if control.indexOfSelectedItem() == 0 {
            iv.copy_current
                .borrow_mut()
                .disable(&self.workflow_defaults());
        } else if self.try_lock_settings(&iv.editing_shortcut) {
            let current = iv.copy_current.borrow().binding;
            let label = current.map_or_else(|| "未设置".into(), Shortcut::label);
            let dictation = iv.shortcut_binding.get();
            let candidate = crate::shortcut_recorder::record_action(
                self.mtm(),
                "编辑复制本轮文字快捷键",
                &label,
                move |key| {
                    check_conflict(key, dictation)?;
                    if current == Some(key) {
                        return Ok(());
                    }
                    let (tx, _rx) = std::sync::mpsc::channel();
                    GlobalHotKey::new(tx)
                        .register(key)
                        .map_err(|error| error.to_string())
                },
            );
            iv.editing_shortcut.set(false);
            if let Some(key) = candidate
                && self.may_change_shortcut()
            {
                iv.copy_current.borrow_mut().save(
                    &self.workflow_defaults(),
                    key,
                    dictation,
                    |key| self.register_copy_current(key),
                );
            }
        }
        self.refresh();
    }

    pub(super) fn refresh_copy_current_shortcut(&self, idle: bool) {
        let iv = self.ivars();
        let Some(control) = iv.copy_current_control.get() else {
            return;
        };
        let state = iv.copy_current.borrow();
        let title = state.binding.map_or_else(
            || "自定义…".into(),
            |key| format!("{} · 自定义…", key.label()),
        );
        if let Some(item) = control.itemAtIndex(1)
            && item.title().to_string() != title
        {
            item.setTitle(&NSString::from_str(&title));
        }
        let index = isize::from(state.binding.is_some());
        if control.indexOfSelectedItem() != index {
            control.selectItemAtIndex(index);
        }
        let enabled = idle && !self.settings_locked();
        if control.isEnabled() != enabled {
            control.setEnabled(enabled);
        }
        let detail = state.error.as_deref().unwrap_or(HELP);
        if let Some(feedback) = iv.copy_current_feedback.get() {
            let detail = NSString::from_str(detail);
            if *feedback.stringValue() != *detail {
                feedback.setStringValue(&detail);
                feedback.setToolTip(Some(&detail));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn copy_current_registration_is_opt_in_and_preserves_the_old_binding_on_conflicts() {
    let mut state = Binding::default();
    assert!(state.hotkey.is_none() && state.binding.is_none());
    assert!(Shortcut::load_optional("invalid").is_none());
    assert!(Shortcut::load_optional(r#"{"modifiers":0,"key_code":0}"#).is_none());
    let key = Shortcut::ALTERNATIVE;
    let saved = serde_json::to_string(&key).unwrap();
    let restored = Shortcut::load_optional(&saved).unwrap();
    state
        .replace(restored, Shortcut::DEFAULT, |_| {
            Ok(GlobalHotKey::on_press(|_| {}))
        })
        .unwrap();
    for occupied in [Shortcut::DEFAULT, Shortcut::REPASTE] {
        assert!(
            state
                .replace(occupied, Shortcut::DEFAULT, |_| panic!(
                    "unexpected registration"
                ))
                .is_err()
        );
    }
    let candidate = Shortcut::parse_binding("Control+Option+K").unwrap();
    assert!(
        state
            .replace(candidate, Shortcut::DEFAULT, |_| Err("occupied".into()))
            .is_err()
    );
    assert_eq!(state.binding, Some(key));
    assert!(state.hotkey.is_some());
    state
        .replace(key, Shortcut::DEFAULT, |_| panic!("duplicate registration"))
        .unwrap();
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn isolated_copy_current_regression(mtm: MainThreadMarker) {
    use crate::{
        controller::recent_dictations::fixture::{
            StopAfterFirst, SyntheticDictations, SyntheticTarget,
        },
        delivery::model::Failure,
        hotkey::{KeyPress, Stroke},
    };
    use objc2::AnyThread;
    use std::rc::Rc;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    let owner = Delegate::new(mtm);
    let iv = owner.ivars();
    let copies = Rc::new(RefCell::new(Vec::new()));
    let received = copies.clone();
    let fixture = latest_output::Fixture {
        capture: Box::new(|_, _| panic!("unexpected input capture")),
        copy: Box::new(move |text| {
            received.borrow_mut().push(text.to_owned());
            true
        }),
    };
    assert!(iv.latest_output_fixture.set(fixture).is_ok());
    let window = owner.prepare_workbench(Some(workbench::Page::Settings));
    window.setContentSize(window.contentMinSize());
    let popup = iv.copy_current_control.get().unwrap();
    assert_eq!(popup.titleOfSelectedItem().unwrap().to_string(), "未设置");
    assert!(iv.copy_current.borrow().hotkey.is_none());
    let key = Shortcut::ALTERNATIVE;
    let suite = NSString::from_str(&format!("voiceport.copy.fixture.{}", uuid::Uuid::new_v4()));
    let defaults =
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
    iv.copy_current
        .borrow_mut()
        .restore(&defaults, Shortcut::DEFAULT, |_| {
            panic!("default registration")
        });
    iv.copy_current
        .borrow_mut()
        .save(&defaults, key, Shortcut::DEFAULT, |_| {
            Ok(owner.copy_current_hotkey())
        });
    let mut restored = Binding::default();
    restored.restore(&defaults, Shortcut::DEFAULT, |_| {
        Ok(owner.copy_current_hotkey())
    });
    assert_eq!(restored.binding, Some(key));
    let other = Shortcut::parse_binding("Control+Option+K").unwrap();
    restored.save(&defaults, other, Shortcut::DEFAULT, |_| {
        Err("模拟占用".into())
    });
    assert_eq!(restored.binding, Some(key));
    assert_eq!(restored.error.as_deref(), Some("模拟占用"));
    assert_eq!(
        defaults.stringForKey(preference_key()).unwrap().to_string(),
        serde_json::to_string(&key).unwrap()
    );
    restored.disable(&defaults);
    assert!(restored.hotkey.is_none() && defaults.objectForKey(preference_key()).is_none());
    defaults.removePersistentDomainForName(&suite);
    owner.refresh_copy_current_shortcut(true);
    assert!(
        popup
            .titleOfSelectedItem()
            .unwrap()
            .to_string()
            .contains(&key.label())
    );
    assert!(owner.install_hotkey(key).is_err());
    assert!(iv.hotkey.borrow().is_none());
    let mut rig = SyntheticDictations::new();
    let (generation, target) = rig.begin_without_history(false);
    rig.finish(generation, "合成终稿🙂\n第二行");
    let receipt = rig.controller.gui_dictation_receipt().unwrap();
    let page = iv.dictation_result.get().unwrap();
    let mut snapshot = workbench::snapshot(
        dictation_page::ResultDetails {
            receipt: &receipt,
            diagnostics: None,
            progress: None,
            source: None,
            target: None,
        },
        None,
    );
    snapshot.original = &rig.controller.transcript;
    page.refresh(snapshot);
    page.toggle_edit();
    page.result.setString(ns_string!("临时副本"));
    assert!(page.result.isEditable());
    *iv.controller.borrow_mut() = Some(rig.controller);
    owner.build_context_menu();
    let press = || {
        let state = iv.copy_current.borrow();
        let hotkey = state.hotkey.as_ref().unwrap();
        let stroke = Stroke::fixture_stroke(1);
        hotkey.fixture_press(KeyPress {
            stroke,
            at: Instant::now(),
            binding: None,
            application: None,
            target: None,
        });
        hotkey.fixture_release(stroke);
        owner.with_controller(|c| {
            owner.refresh_menu_snapshot(c, false);
        });
        owner.prepare_context_menu();
        iv.menu_output_notice.get().unwrap().title().to_string()
    };
    assert_eq!(press(), "已复制本轮文字。");
    assert_eq!(copies.borrow().as_slice(), ["合成终稿🙂\n第二行"]);
    assert_eq!(page.result.string().to_string(), "临时副本");
    assert!(page.result.isEditable());
    assert_eq!(target.borrow().writes, 0);
    owner.with_controller(|c| assert_eq!(c.gui_dictation_receipt().unwrap(), receipt));
    owner.with_controller(|c| c.reject_start("合成拒绝"));
    assert!(press().contains("完整终稿"));
    assert_eq!(copies.borrow().len(), 1);

    // Delivery requires the main thread even for a synthetic target.
    let mut rig = SyntheticDictations::new();
    let (generation, target) = rig.begin_in_application("com.example.Editor", true);
    target.borrow_mut().confirm = false;
    rig.finish(generation, "完整正文\n末尾");
    let pending = rig.controller.gui_dictation_receipt().unwrap();
    assert_eq!(
        pending.delivery.state,
        voiceport_control::DeliveryState::AwaitingConfirmation
    );
    *iv.controller.borrow_mut() = Some(rig.controller);
    assert!(press().contains("尚未结束"));
    assert_eq!(copies.borrow().len(), 1);
    owner.with_controller(|c| {
        assert_eq!(c.gui_dictation_receipt().unwrap(), pending);
        c.cancel();
    });
    assert!(press().contains("取消"));
    assert_eq!(copies.borrow().len(), 1);
    // Stop after one confirmed keyboard chunk, leaving an untouched suffix.
    let mut rig = SyntheticDictations::new();
    let (generation, target) = rig.begin_without_history(true);
    rig.delivery()
        .begin_fixture_keyboard(Box::new(StopAfterFirst(SyntheticTarget(target.clone()))))
        .unwrap();
    let prefix = format!("{}🙂", "甲".repeat(18));
    let remaining = "  e\u{301}补写内容  ";
    let full = format!("{prefix}{remaining}");
    rig.finish(generation, &full);
    target.borrow_mut().failure = Some(Failure::FocusElementChanged);
    rig.poll();
    let c = &rig.controller;
    let receipt = c.gui_dictation_receipt().unwrap();
    let split = c.supplement().unwrap();
    assert_eq!(
        (split.confirmed, split.remaining),
        (prefix.as_str(), remaining)
    );
    page.refresh(dictation_page::Snapshot {
        original: &full,
        ..workbench::snapshot(
            dictation_page::ResultDetails {
                receipt: &receipt,
                progress: c.gui_delivery_progress(&receipt),
                diagnostics: None,
                source: None,
                target: None,
            },
            None,
        )
    });
    page.update_supplement(Some(split));
    assert!(page.copy_remaining.isEnabled());
    *iv.controller.borrow_mut() = Some(rig.controller);
    copies.borrow_mut().clear();
    for _ in 0..2 {
        assert_eq!(press(), "已复制 · 已部分写入");
        unsafe { page.copy_remaining.performClick(None) };
        owner.with_controller(|c| {
            assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
            assert_eq!(c.supplement().unwrap().remaining, remaining);
        });
    }
    assert_eq!(
        copies.borrow().as_slice(),
        [full.as_str(), remaining, full.as_str(), remaining]
    );
    assert_eq!(target.borrow().writes, 1);
    assert_eq!(target.borrow().snapshot.text, format!("A{prefix}B"));
    println!(
        "copy_current: partial delivery, full and remaining alternated twice, original receipt and single target write preserved"
    );
    assert!(!window.isVisible() && !app.isActive());
    println!(
        "copy_current: offscreen settings, shortcut listener, synthetic clipboard, original receipt and retained draft passed"
    );
}
