//! Shortcut changes commit only after native registration succeeds.
use super::*;
use crate::shortcut::{Shortcut, ShortcutMode};

// A settings lock hides playback controls. Release the player before making
// the lock visible, without changing the failed attempt or its recording.
pub(super) fn acquire_settings_lock(c: &mut Controller, lock: &Cell<bool>) {
    c.stop_playback();
    lock.set(true);
}

fn try_lock_settings(slot: &RefCell<Option<Controller>>, lock: &Cell<bool>) -> bool {
    let Ok(mut slot) = slot.try_borrow_mut() else {
        return false;
    };
    let Some(c) = slot.as_mut() else {
        return false;
    };
    acquire_settings_lock(c, lock);
    true
}

pub(super) fn retained_shortcut_notice(error: &str, binding: Shortcut) -> String {
    format!("{error} 保留 {}。", binding.label())
}

impl Delegate {
    pub(super) fn try_lock_settings(&self, lock: &Cell<bool>) -> bool {
        try_lock_settings(&self.ivars().controller, lock)
    }

    pub(super) fn settings_locked(&self) -> bool {
        self.ivars().managing_sources.get()
            || self.ivars().managing_models.get()
            || self.ivars().editing_shortcut.get()
            || self.ivars().workflow_dialog.get()
    }

    pub(super) fn may_change_shortcut(&self) -> bool {
        self.ivars()
            .controller
            .borrow()
            .as_ref()
            .is_some_and(|c| !c.busy())
            && !self.settings_locked()
            && !self.ivars().quitting.get()
            && self.ivars().permission_rx.borrow().is_none()
            && self.ivars().pending_hotkey.borrow().is_none()
    }

    pub(super) fn change_shortcut_mode(&self) {
        if self.may_change_shortcut()
            && let Some(control) = self.ivars().shortcut_mode_control.get()
        {
            let mode = if control.indexOfSelectedItem() == 1 {
                ShortcutMode::Hold
            } else {
                ShortcutMode::Toggle
            };
            self.set_shortcut_mode(mode);
        }
        self.refresh();
    }

    pub(super) fn set_shortcut_mode(&self, mode: ShortcutMode) {
        if self.ivars().shortcut_mode.replace(mode) == mode {
            return;
        }
        self.suspend_space_stop();
        // An edge queued under the previous mode does not start a new mode.
        if let Some(rx) = self.ivars().hotkey_rx.borrow().as_ref() {
            while rx.try_recv().is_ok() {}
        }
        self.ivars().hold_session.set(None);
        unsafe {
            NSUserDefaults::standardUserDefaults().setObject_forKey(
                Some(&NSString::from_str(mode.preference())),
                &NSString::from_str(ShortcutMode::PREFERENCE),
            );
        }
    }

    pub(super) fn change_shortcut(&self) {
        if !self.may_change_shortcut() {
            self.refresh();
            return;
        }
        let index = self
            .ivars()
            .shortcut
            .get()
            .map(|c| c.indexOfSelectedItem())
            .unwrap_or(-1);
        let candidate = match index {
            0 => Some(Shortcut::DEFAULT),
            1 => Some(Shortcut::ALTERNATIVE),
            2 => self.record_shortcut(),
            _ => None,
        };
        let _ = self.finish_shortcut_change(candidate);
    }

    pub(super) fn open_shortcut_recorder(&self) {
        if self.may_change_shortcut() {
            let candidate = self.record_shortcut();
            let _ = self.finish_shortcut_change(candidate);
        }
    }

    fn record_shortcut(&self) -> Option<Shortcut> {
        if !self.try_lock_settings(&self.ivars().editing_shortcut) {
            return None;
        }
        // Drop the dictation registration and queue: neither a captured key nor
        // an event queued before the editor can later start dictation.
        self.ivars().hotkey.borrow_mut().take();
        self.ivars().repaste_hotkey.borrow_mut().take();
        self.ivars().hotkey_rx.borrow_mut().take();
        self.with_controller(|c| c.set_stop_shortcut(None));
        self.refresh();
        let copy = self.ivars().copy_current.borrow().binding;
        let value = crate::shortcut_recorder::record(
            self.mtm(),
            self.ivars().shortcut_binding.get(),
            move |candidate| {
                if copy == Some(candidate) {
                    return Err("该组合已用于复制本轮文字。".into());
                }
                let (tx, _rx) = std::sync::mpsc::channel();
                let mut probe = crate::hotkey::GlobalHotKey::new(tx);
                // Save rechecks registration before committing the preference.
                probe.register(candidate).map_err(|error| error.to_string())
            },
        );
        self.ivars().editing_shortcut.set(false);
        value
    }

    pub(super) fn finish_shortcut_change(&self, candidate: Option<Shortcut>) -> Result<(), String> {
        if self.ivars().quitting.get() {
            self.refresh();
            return Err("VoicePort is quitting.".into());
        }
        let defaults = self.workflow_defaults();
        let mut outcome = Ok(());
        if let Some(candidate) = candidate {
            match self.install_hotkey(candidate) {
                Ok(()) => {
                    self.ivars().shortcut_binding.set(candidate);
                    self.ivars().hold_session.set(None);
                    *self.ivars().shortcut_notice.borrow_mut() =
                        Some(format!("已保存：{}", candidate.label()));
                    unsafe {
                        defaults.setObject_forKey(
                            Some(&NSString::from_str(
                                &serde_json::to_string(&candidate).expect("shortcut serialization"),
                            )),
                            ns_string!("dictationShortcut"),
                        );
                    }
                    defaults.setBool_forKey(
                        candidate == Shortcut::ALTERNATIVE,
                        ns_string!("alternativeShortcut"),
                    );
                    self.with_controller(|c| {
                        c.message = format!("快捷键已设为 {}。", candidate.label())
                    });
                }
                Err(error) => {
                    *self.ivars().shortcut_notice.borrow_mut() = Some(retained_shortcut_notice(
                        &error,
                        self.ivars().shortcut_binding.get(),
                    ));
                    self.with_controller(|c| c.message = format!("{error} 已保留原快捷键设置。"));
                    outcome = Err(error);
                }
            }
        }
        // Cancel or failed candidate registration restores the prior binding.
        // If a different app took it during editing, report the actual failure.
        let needs_restore = self.ivars().hotkey.borrow().is_none()
            && (!test_build::active()
                || defaults
                    .objectForKey(ns_string!("dictationShortcut"))
                    .is_some());
        if needs_restore
            && let Err(error) = self.install_hotkey(self.ivars().shortcut_binding.get())
        {
            *self.ivars().hotkey_error.borrow_mut() = Some(error.clone());
            *self.ivars().shortcut_notice.borrow_mut() =
                Some("原快捷键也无法恢复，请重新选择。".into());
            self.with_controller(|c| c.message = format!("{error} 请重新选择快捷键。"));
        }
        self.install_repaste_shortcut();
        self.refresh();
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::recent_dictations::fixture::playing_failed_gui_recording;

    #[test]
    fn failed_recording_playback_stops_on_foreground_and_background_settings_locks() {
        for foreground in [true, false] {
            let (_folder, controller, player) = playing_failed_gui_recording();
            let slot = RefCell::new(Some(controller));
            let lock = Cell::new(false);
            let receipt = slot
                .borrow()
                .as_ref()
                .unwrap()
                .gui_dictation_receipt()
                .unwrap();
            assert!(slot.borrow().as_ref().unwrap().is_playing_recording());
            if foreground {
                let held = slot.borrow();
                assert!(!try_lock_settings(&slot, &lock));
                assert!(!lock.get() && player.stops.get() == 0);
                drop(held);
                assert!(try_lock_settings(&slot, &lock));
            } else {
                let mut held = slot.borrow_mut();
                acquire_settings_lock(held.as_mut().unwrap(), &lock);
            }
            assert!(lock.get());
            assert_eq!(player.stops.get(), 1);
            assert_eq!(std::rc::Rc::strong_count(&player), 1);
            let mut held = slot.borrow_mut();
            let c = held.as_mut().unwrap();
            assert!(!c.is_playing_recording() && !c.playback_failed());
            assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
            lock.set(false);
            c.poll();
            assert!(!c.is_playing_recording());
            let (generation, recording) = c.gui_failed_recording().unwrap();
            assert_eq!(generation, receipt.generation);
            assert_eq!(std::sync::Arc::strong_count(recording), 1);
            assert!(recording.path().exists() && c.gui_retry_offer().is_some());
        }
    }
}
