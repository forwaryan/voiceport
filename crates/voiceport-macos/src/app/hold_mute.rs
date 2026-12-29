//! A recording-scoped listener. Only a verified native release may resume audio.
use super::*;
use crate::{
    audio::{HoldMute, MuteState},
    hotkey::{self, GlobalHotKey, HotKeyEvent, Stroke},
    shortcut::Shortcut,
};
use objc2::rc::Weak;

#[derive(Clone)]
struct Session {
    generation: u64,
    origin_pid: Option<i32>,
    mute: HoldMute,
}

impl Session {
    fn matches(&self, generation: Option<u64>, foreground: Option<i32>, focus_lost: bool) -> bool {
        generation == Some(self.generation)
            && self.origin_pid.is_some()
            && self.origin_pid == foreground
            && !focus_lost
    }

    fn observe(
        &self,
        generation: Option<u64>,
        foreground: Option<i32>,
        focus_lost: bool,
        listener_valid: bool,
    ) {
        // A normal application switch while recording does not itself start a
        // mute. Once a hold starts, losing its target makes release ambiguous.
        if !listener_valid
            || generation != Some(self.generation)
            || (self.mute.state() == MuteState::Held
                && !self.matches(generation, foreground, focus_lost))
        {
            self.mute.interrupt();
        }
    }

    fn release(&self, stroke: Stroke, valid: bool, key_up: bool) {
        if valid && key_up {
            self.mute.release(stroke);
        } else {
            self.mute.interrupt();
        }
    }
}

pub(in crate::app) struct Registration {
    session: Session,
    key: Shortcut,
    native: GlobalHotKey,
}

impl Registration {
    pub(super) fn install(
        owner: &Delegate,
        c: &Controller,
        generation: u64,
        key: Shortcut,
    ) -> Option<Self> {
        let mute = c.hold_mute(generation)?;
        let session = Session {
            generation,
            origin_pid: c.overlay_snapshot().origin_pid,
            mute,
        };
        let callback = session.clone();
        let owner = Weak::new(owner);
        let mut native = GlobalHotKey::on_event(move |event| {
            if let HotKeyEvent::Press(press) = &event {
                callback.mute.press(press.stroke);
            }
            let valid = owner.load().is_some_and(|owner| {
                owner.ivars().controller.try_borrow().is_ok_and(|slot| {
                    slot.as_ref().is_some_and(|c| {
                        let snapshot = c.overlay_snapshot();
                        callback.matches(
                            owner.space_stop_generation(c),
                            foreground(),
                            snapshot.focus_guard,
                        )
                    })
                })
            });
            match event {
                HotKeyEvent::Press(press) => {
                    if !valid || press.target.map(|target| target.pid) != callback.origin_pid {
                        callback.mute.interrupt();
                    }
                }
                HotKeyEvent::Release(stroke) => {
                    callback.release(stroke, valid, hotkey::mute_key_up(key))
                }
            }
        });
        session.mute.arm(key);
        if native.register(key).is_err() || !native.mute_listener_valid(key) {
            session.mute.interrupt();
            return None;
        }
        session.mute.listener_ready();
        Some(Self {
            session,
            key,
            native,
        })
    }

    pub(super) fn generation(&self) -> u64 {
        self.session.generation
    }

    pub(super) fn check(&self, c: &Controller, generation: Option<u64>) {
        self.session.observe(
            generation,
            foreground(),
            c.overlay_snapshot().focus_guard,
            self.native.mute_listener_valid(self.key),
        );
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.session.mute.interrupt();
    }
}

fn foreground() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            generation: 7,
            origin_pid: Some(42),
            mute: HoldMute::default(),
        }
    }

    #[test]
    fn mute_focus_loss_and_listener_failure_are_sticky_only_in_the_current_round() {
        let first = session();
        first.observe(Some(7), Some(99), false, true);
        assert_eq!(first.mute.state(), MuteState::Open);
        let stroke = Stroke::fixture_stroke(1);
        for (generation, pid, lost, valid) in [
            (Some(7), Some(42), true, true),
            (Some(7), Some(99), false, true),
            (Some(7), None, false, true),
            (Some(7), Some(42), false, false),
            (Some(8), Some(42), false, true),
            (None, Some(42), false, true),
        ] {
            let active = session();
            active.mute.press(stroke);
            active.observe(generation, pid, lost, valid);
            active.release(stroke, true, true);
            assert_eq!(active.mute.state(), MuteState::Interrupted);
        }
        first.observe(Some(7), Some(42), false, false);
        assert_eq!(first.mute.state(), MuteState::Interrupted);
        assert_eq!(session().mute.state(), MuteState::Open);
    }

    #[test]
    fn mute_requires_physical_up_and_matching_native_release() {
        let stroke = Stroke::fixture_stroke(1);
        let active = session();
        active.mute.press(stroke);
        active.release(Stroke::fixture_stroke(2), true, true);
        assert_eq!(active.mute.state(), MuteState::Held);
        active.release(stroke, true, true);
        assert_eq!(active.mute.state(), MuteState::Open);
        for (valid, up) in [(false, true), (true, false)] {
            let active = session();
            active.mute.press(stroke);
            active.release(stroke, valid, up);
            active.release(stroke, true, true);
            assert_eq!(active.mute.state(), MuteState::Interrupted);
        }
    }
}
