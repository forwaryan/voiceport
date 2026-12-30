//! Optional shortcuts for copying, browsing saved dictations and muting a recording.
use super::*;
use crate::{hotkey::GlobalHotKey, shortcut::Shortcut};
use objc2::rc::Weak;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Copy,
    Recent,
    Mute,
}

impl Action {
    fn preference(self) -> &'static NSString {
        match self {
            Self::Copy => ns_string!("copyCurrentShortcut"),
            Self::Mute => ns_string!("holdMuteShortcut"),
            Self::Recent => ns_string!("recentDictationsShortcut"),
        }
    }

    fn state(self, iv: &Ivars) -> &RefCell<Binding> {
        match self {
            Self::Copy => &iv.copy_current,
            Self::Recent => &iv.recent_shortcut,
            Self::Mute => &iv.mute_shortcut,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct OptionalBindings {
    copy: Option<Shortcut>,
    recent: Option<Shortcut>,
    mute: Option<Shortcut>,
}

impl OptionalBindings {
    pub(super) fn check_dictation(self, key: Shortcut) -> Result<(), String> {
        if self.copy == Some(key) {
            return Err("该组合已用于复制本轮文字。".into());
        }
        if self.mute == Some(key) {
            return Err("该组合已用于临时静音。".into());
        }
        if self.recent == Some(key) {
            return Err("该组合已用于最近听写。".into());
        }
        Ok(())
    }

    fn check(self, action: Action, key: Shortcut, dictation: Shortcut) -> Result<(), String> {
        if key == dictation || key == Shortcut::REPASTE {
            return Err("该组合已用于听写或重贴，请换一组。".into());
        }
        match action {
            Action::Copy => Self { copy: None, ..self },
            Action::Mute => {
                if key.key_code() == u32::from(crate::shortcut::SPACE_KEY) {
                    return Err("空格用于结束录音，请为临时静音选择其他主键。".into());
                }
                Self { mute: None, ..self }
            }
            Action::Recent => Self {
                recent: None,
                ..self
            },
        }
        .check_dictation(key)
    }
}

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
        check: impl FnOnce(Shortcut) -> Result<(), String>,
        register: impl FnOnce(Shortcut) -> Result<Option<GlobalHotKey>, String>,
    ) -> Result<(), String> {
        check(candidate)?;
        if self.binding != Some(candidate) {
            let hotkey = register(candidate)?;
            self.hotkey = hotkey;
            self.binding = Some(candidate);
        }
        Ok(())
    }

    fn restore(
        &mut self,
        defaults: &NSUserDefaults,
        action: Action,
        check: impl FnOnce(Shortcut) -> Result<(), String>,
        register: impl FnOnce(Shortcut) -> Result<Option<GlobalHotKey>, String>,
    ) {
        let Some(saved) = defaults.stringForKey(action.preference()) else {
            return;
        };
        let result = Shortcut::load_optional(&saved.to_string())
            .ok_or_else(|| "快捷键设置无效，请重新选择。".to_string())
            .and_then(|key| self.replace(key, check, register));
        self.error = result.err();
    }

    fn save(
        &mut self,
        defaults: &NSUserDefaults,
        action: Action,
        key: Shortcut,
        check: impl FnOnce(Shortcut) -> Result<(), String>,
        register: impl FnOnce(Shortcut) -> Result<Option<GlobalHotKey>, String>,
    ) {
        self.error = self.replace(key, check, register).err();
        if self.error.is_none() {
            let saved = serde_json::to_string(&key).expect("shortcut serialization");
            unsafe {
                defaults.setObject_forKey(Some(&NSString::from_str(&saved)), action.preference())
            };
        }
    }

    fn disable(&mut self, defaults: &NSUserDefaults, action: Action) {
        *self = Self::default();
        defaults.removeObjectForKey(action.preference());
    }
}

impl Delegate {
    pub(super) fn optional_bindings(&self) -> OptionalBindings {
        let iv = self.ivars();
        OptionalBindings {
            copy: iv.copy_current.borrow().binding,
            recent: iv.recent_shortcut.borrow().binding,
            mute: iv.mute_shortcut.borrow().binding,
        }
    }

    fn optional_hotkey(&self, action: Action) -> GlobalHotKey {
        let owner = Weak::new(self);
        GlobalHotKey::on_event(move |event| {
            if let crate::hotkey::HotKeyEvent::Press(press) = event
                && let Some(owner) = owner.load()
            {
                match action {
                    Action::Copy => owner.copy_current_pressed(press.at),
                    Action::Recent => owner.show_recent_hotkey(press),
                    Action::Mute => {}
                }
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

    fn register_optional(
        &self,
        action: Action,
        key: Shortcut,
    ) -> Result<Option<GlobalHotKey>, String> {
        let mut hotkey = self.optional_hotkey(action);
        hotkey.register(key).map_err(|error| error.to_string())?;
        Ok((!matches!(action, Action::Mute)).then_some(hotkey))
    }

    pub(super) fn restore_optional_shortcuts(&self, defaults: &NSUserDefaults) {
        let iv = self.ivars();
        for action in [Action::Copy, Action::Recent, Action::Mute] {
            let bindings = self.optional_bindings();
            action.state(iv).borrow_mut().restore(
                defaults,
                action,
                |key| bindings.check(action, key, iv.shortcut_binding.get()),
                |key| match action {
                    Action::Mute => Ok(None),
                    _ => self.register_optional(action, key),
                },
            );
        }
    }

    pub(super) fn change_optional_shortcut(&self, action: Action) {
        let iv = self.ivars();
        if !self.may_change_shortcut() {
            self.refresh();
            return;
        }
        let (control, title) = match action {
            Action::Copy => (&iv.copy_current_control, "编辑复制本轮文字快捷键"),
            Action::Recent => (&iv.recent_shortcut_control, "编辑最近听写快捷键"),
            Action::Mute => (&iv.mute_shortcut_control, "编辑临时静音快捷键"),
        };
        let Some(control) = control.get() else {
            return;
        };
        let state = action.state(iv);
        if control.indexOfSelectedItem() == 0 {
            state
                .borrow_mut()
                .disable(&self.workflow_defaults(), action);
        } else if self.try_lock_settings(&iv.editing_shortcut) {
            let current = state.borrow().binding;
            let label = current.map_or_else(|| "未设置".into(), Shortcut::label);
            let dictation = iv.shortcut_binding.get();
            let bindings = self.optional_bindings();
            let candidate =
                crate::shortcut_recorder::record_action(self.mtm(), title, &label, move |key| {
                    bindings.check(action, key, dictation)?;
                    if current == Some(key) {
                        return Ok(());
                    }
                    let (tx, _rx) = std::sync::mpsc::channel();
                    GlobalHotKey::new(tx)
                        .register(key)
                        .map_err(|error| error.to_string())
                });
            iv.editing_shortcut.set(false);
            if let Some(key) = candidate
                && self.may_change_shortcut()
            {
                let bindings = self.optional_bindings();
                state.borrow_mut().save(
                    &self.workflow_defaults(),
                    action,
                    key,
                    |key| bindings.check(action, key, iv.shortcut_binding.get()),
                    |key| self.register_optional(action, key),
                );
            }
        }
        self.refresh();
    }

    pub(super) fn refresh_optional_shortcuts(&self, idle: bool) {
        let iv = self.ivars();
        let enabled = idle && !self.settings_locked();
        iv.copy_current.borrow().refresh(
            &iv.copy_current_control,
            &iv.copy_current_feedback,
            "听写结束后 1 分钟内复制本轮完整终稿。",
            enabled,
        );
        iv.mute_shortcut.borrow().refresh(
            &iv.mute_shortcut_control,
            &iv.mute_shortcut_feedback,
            "切换模式录音时按住静音，松开继续。",
            enabled,
        );
        iv.recent_shortcut.borrow().refresh(
            &iv.recent_shortcut_control,
            &iv.recent_shortcut_feedback,
            "搜索最近听写，按回车复制全文。",
            enabled,
        );
    }
}

impl Binding {
    fn refresh(
        &self,
        control: &OnceCell<Retained<NSPopUpButton>>,
        feedback: &OnceCell<Retained<NSTextField>>,
        help: &str,
        enabled: bool,
    ) {
        let Some(control) = control.get() else {
            return;
        };
        let state = self;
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
        if control.isEnabled() != enabled {
            control.setEnabled(enabled);
        }
        let detail = state.error.as_deref().unwrap_or(help);
        if let Some(feedback) = feedback.get() {
            let detail = NSString::from_str(detail);
            if *feedback.stringValue() != *detail {
                feedback.setStringValue(&detail);
                feedback.setToolTip(Some(&detail));
            }
        }
    }
}

#[test]
fn recent_hotkey_conflicts_are_symmetric_and_prevent_registration() {
    let copy = Shortcut::ALTERNATIVE;
    let recent = Shortcut::parse_binding("Control+Option+K").unwrap();
    let bindings = OptionalBindings {
        copy: Some(copy),
        recent: Some(recent),
        mute: None,
    };
    for (action, key) in [(Action::Copy, recent), (Action::Recent, copy)] {
        assert!(bindings.check(action, key, Shortcut::DEFAULT).is_err());
        assert!(bindings.check_dictation(key).is_err());
    }
    let mut state = Binding::default();
    let check = |key| bindings.check(Action::Recent, key, Shortcut::DEFAULT);
    state
        .replace(recent, check, |_| Ok(Some(GlobalHotKey::on_press(|_| {}))))
        .unwrap();
    for key in [Shortcut::DEFAULT, Shortcut::REPASTE, copy] {
        assert!(state.replace(key, check, |_| panic!("occupied")).is_err());
    }
    let candidate = Shortcut::parse_binding("Control+Option+L").unwrap();
    assert!(
        state
            .replace(candidate, check, |_| Err("system conflict".into()))
            .is_err()
    );
    assert_eq!(state.binding, Some(recent));
}

#[cfg(test)]
#[test]
fn copy_current_registration_is_opt_in_and_preserves_the_old_binding_on_conflicts() {
    let mut state = Binding::default();
    let check = |key| OptionalBindings::default().check(Action::Copy, key, Shortcut::DEFAULT);
    assert!(state.hotkey.is_none() && state.binding.is_none());
    assert!(Shortcut::load_optional("invalid").is_none());
    assert!(Shortcut::load_optional(r#"{"modifiers":0,"key_code":0}"#).is_none());
    let key = Shortcut::ALTERNATIVE;
    let saved = serde_json::to_string(&key).unwrap();
    let restored = Shortcut::load_optional(&saved).unwrap();
    state
        .replace(restored, check, |_| {
            Ok(Some(GlobalHotKey::on_press(|_| {})))
        })
        .unwrap();
    for occupied in [Shortcut::DEFAULT, Shortcut::REPASTE] {
        assert!(
            state
                .replace(occupied, check, |_| panic!("unexpected registration"))
                .is_err()
        );
    }
    let candidate = Shortcut::parse_binding("Control+Option+K").unwrap();
    assert!(
        state
            .replace(candidate, check, |_| Err("occupied".into()))
            .is_err()
    );
    assert_eq!(state.binding, Some(key));
    assert!(state.hotkey.is_some());
    state
        .replace(key, check, |_| panic!("duplicate registration"))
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
    let action = Action::Copy;
    let check = |key| OptionalBindings::default().check(action, key, Shortcut::DEFAULT);
    let suite = NSString::from_str(&format!("voiceport.copy.fixture.{}", uuid::Uuid::new_v4()));
    let defaults =
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
    iv.copy_current
        .borrow_mut()
        .restore(&defaults, action, check, |_| panic!("default registration"));
    iv.copy_current
        .borrow_mut()
        .save(&defaults, action, key, check, |_| {
            Ok(Some(owner.optional_hotkey(action)))
        });
    let mut restored = Binding::default();
    restored.restore(&defaults, action, check, |_| {
        Ok(Some(owner.optional_hotkey(action)))
    });
    assert_eq!(restored.binding, Some(key));
    let other = Shortcut::parse_binding("Control+Option+K").unwrap();
    restored.save(&defaults, action, other, check, |_| Err("模拟占用".into()));
    assert_eq!(restored.binding, Some(key));
    assert_eq!(restored.error.as_deref(), Some("模拟占用"));
    assert_eq!(
        defaults
            .stringForKey(action.preference())
            .unwrap()
            .to_string(),
        serde_json::to_string(&key).unwrap()
    );
    restored.disable(&defaults, action);
    assert!(restored.hotkey.is_none() && defaults.objectForKey(action.preference()).is_none());
    let mute = Action::Mute;
    let check = |key| {
        owner
            .optional_bindings()
            .check(mute, key, Shortcut::DEFAULT)
    };
    let mut saved = Binding::default();
    saved.save(&defaults, mute, other, check, |_| Ok(None));
    let mut restored = Binding::default();
    restored.restore(&defaults, mute, check, |_| Ok(None));
    assert_eq!(restored.binding, Some(other));
    assert!(restored.hotkey.is_none());
    restored.disable(&defaults, mute);
    assert!(defaults.objectForKey(mute.preference()).is_none());
    defaults.removePersistentDomainForName(&suite);
    owner.refresh_optional_shortcuts(true);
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

#[test]
fn mute_conflicts_are_symmetric_and_space_is_reserved() {
    let mute = Shortcut::parse_binding("Control+Option+M").unwrap();
    let copy = Shortcut::parse_binding("Control+Option+C").unwrap();
    let recent = Shortcut::parse_binding("Control+Option+K").unwrap();
    let bindings = OptionalBindings {
        copy: Some(copy),
        recent: Some(recent),
        mute: Some(mute),
    };
    for key in [
        Shortcut::DEFAULT,
        Shortcut::REPASTE,
        Shortcut::ALTERNATIVE,
        copy,
        recent,
    ] {
        assert!(
            bindings
                .check(Action::Mute, key, Shortcut::DEFAULT)
                .is_err()
        );
    }
    assert!(
        bindings
            .check(Action::Mute, mute, Shortcut::DEFAULT)
            .is_ok()
    );
    let mut state = Binding::default();
    let check = |key| bindings.check(Action::Mute, key, Shortcut::DEFAULT);
    state.replace(mute, check, |_| Ok(None)).unwrap();
    assert_eq!(state.binding, Some(mute));
    assert!(state.hotkey.is_none());
    assert!(bindings.check_dictation(mute).is_err());
    for action in [Action::Copy, Action::Recent] {
        assert!(bindings.check(action, mute, Shortcut::DEFAULT).is_err());
    }
}
