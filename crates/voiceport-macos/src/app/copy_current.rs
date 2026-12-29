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
        GlobalHotKey::on_press(move |press| {
            if let Some(owner) = owner.load() {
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

    fn register_copy_current(&self, key: Shortcut) -> Result<(), String> {
        let iv = self.ivars();
        iv.copy_current
            .borrow_mut()
            .replace(key, iv.shortcut_binding.get(), |key| {
                let mut hotkey = self.copy_current_hotkey();
                hotkey.register(key).map_err(|error| error.to_string())?;
                Ok(hotkey)
            })
    }

    pub(super) fn restore_copy_current_shortcut(&self, defaults: &NSUserDefaults) {
        if test_build::active() {
            return;
        }
        let Some(saved) = defaults.stringForKey(preference_key()) else {
            return;
        };
        let result = Shortcut::load_optional(&saved.to_string())
            .ok_or_else(|| "快捷键设置无效，请重新选择。".to_string())
            .and_then(|key| self.register_copy_current(key));
        self.ivars().copy_current.borrow_mut().error = result.err();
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
            *iv.copy_current.borrow_mut() = Binding::default();
            self.workflow_defaults()
                .removeObjectForKey(preference_key());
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
                let result = self.register_copy_current(key);
                if result.is_ok() {
                    let saved = serde_json::to_string(&key).expect("shortcut serialization");
                    unsafe {
                        self.workflow_defaults()
                            .setObject_forKey(Some(&NSString::from_str(&saved)), preference_key())
                    };
                }
                iv.copy_current.borrow_mut().error = result.err();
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
        control.setEnabled(idle && !self.settings_locked());
        let detail = state.error.as_deref().unwrap_or(HELP);
        if let Some(feedback) = iv.copy_current_feedback.get() {
            feedback.setStringValue(&NSString::from_str(detail));
            feedback.setToolTip(Some(&NSString::from_str(detail)));
        }
    }
}
