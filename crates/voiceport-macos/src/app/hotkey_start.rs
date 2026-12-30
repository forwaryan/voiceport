//! A shortcut keeps its key-down application across later AppKit activations.
use super::*;
use crate::{
    hotkey::{HotKeyEvent, KeyPress, Stroke, application_target},
    input_target::{self, ApplicationTarget, StartRoute},
    shortcut::ShortcutMode,
};
use serde_json::json;
use voiceport_control::trace::StopSource;

fn foreground() -> Option<ApplicationTarget> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .as_deref()
        .and_then(application_target)
}

/// A release may affect only the controller generation begun by its down edge.
#[derive(Clone, Copy)]
pub(super) struct HoldSession {
    stroke: Stroke,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum ReleaseAction {
    Ignore,
    CancelPreparation,
    StopRecording,
}

impl HoldSession {
    fn release(self, stroke: Stroke, generation: u64, phase: Phase) -> ReleaseAction {
        if self.stroke != stroke || self.generation != generation {
            return ReleaseAction::Ignore;
        }
        match phase {
            Phase::Permissions => ReleaseAction::CancelPreparation,
            Phase::Recording => ReleaseAction::StopRecording,
            _ => ReleaseAction::Ignore,
        }
    }
}

impl Delegate {
    pub(super) fn start_with_trace(&self, c: &mut Controller, start: impl FnOnce(&mut Controller)) {
        let previous_generation = c.state.generation();
        start(c);
        let generation = c.state.generation();
        if generation != previous_generation
            && let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut()
        {
            trace["session"] = generation.into();
        }
    }

    /// Consume releases before the controller polls permissions or the app
    /// retries a foreground handoff. Neither may begin after an observed up.
    pub(super) fn poll_shortcut(&self) -> bool {
        if self.ivars().shortcut_mode.get() == ShortcutMode::Hold {
            self.poll_held_events(self.active_shortcut_stroke());
            return true;
        }
        // A Toggle cancellation must run before either a foreground retry or
        // an already queued permission success can start the microphone.
        let pending = self.ivars().pending_hotkey.borrow().is_some();
        // A toggle received during a synchronous terminal check must be
        // consumed before the next idle check resolves its pending input.
        let before_delivery = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .is_some_and(Controller::poll_toggle_before_delivery);
        if pending || before_delivery {
            self.poll_toggle_shortcut();
            if let Some(press) = self.ivars().pending_hotkey.take() {
                self.route_hotkey(press, false, false);
            }
        }
        pending || before_delivery
    }

    fn active_shortcut_stroke(&self) -> Option<Stroke> {
        #[cfg(debug_assertions)]
        if let Some(stroke) = self.ivars().audio_fixture_stroke.get() {
            return stroke;
        }
        self.ivars()
            .hotkey
            .borrow()
            .as_ref()
            .and_then(|hotkey| hotkey.active_stroke(self.ivars().shortcut_binding.get()))
    }

    pub(super) fn hold_start_allowed(
        &self,
        generation: u64,
        sample: impl FnOnce() -> Option<Stroke>,
    ) -> bool {
        let Some(session) = self
            .ivars()
            .hold_session
            .get()
            .filter(|s| s.generation == generation)
        else {
            return true;
        };
        if sample() == Some(session.stroke) {
            return true;
        }
        self.ivars().hold_session.set(None);
        false
    }

    pub(super) fn poll_dictation(&self, controller: &mut Controller) {
        self.sync_first_run_practice(controller);
        controller.observe_shortcut(status_overlay::enabled);
        let mute_key = self.configured_mute_key();
        controller.poll_with_mute(
            |generation| self.hold_start_allowed(generation, || self.active_shortcut_stroke()),
            mute_key,
        );
        self.sync_first_run_practice(controller);
    }

    pub(super) fn poll_recording_ready_cue(&self) {
        let mut generation = None;
        self.with_controller(|c| generation = c.take_recording_ready_cue());
        let Some(generation) = generation else { return };
        if self.ivars().quitting.get() || !self.recording_ready_cue_enabled() {
            return;
        }
        // Key-up can reach the physical-state sample before Carbon delivers
        // its release edge. Leave that edge to the existing Hold stop path.
        if self.ivars().hold_session.get().is_some_and(|session| {
            session.generation == generation
                && self.active_shortcut_stroke() != Some(session.stroke)
        }) {
            return;
        }
        self.play_recording_ready_cue();
    }

    fn poll_held_events(&self, active: Option<Stroke>) {
        let pending_at_entry = self
            .ivars()
            .pending_hotkey
            .borrow()
            .as_ref()
            .map(|p| p.stroke);
        loop {
            let event = self
                .ivars()
                .hotkey_rx
                .borrow()
                .as_ref()
                .and_then(|rx| rx.try_recv().ok());
            match event {
                Some(HotKeyEvent::Press(press)) if active == Some(press.stroke) => {
                    self.handle_press(press, true);
                }
                Some(HotKeyEvent::Release(stroke)) => self.handle_release(stroke),
                Some(HotKeyEvent::Press(_)) => {} // Already released before this tick.
                None => break,
            }
        }
        let pending_now = self
            .ivars()
            .pending_hotkey
            .borrow()
            .as_ref()
            .map(|p| p.stroke);
        if pending_at_entry == pending_now
            && let Some(event) = self.ivars().pending_hotkey.take()
        {
            if active == Some(event.stroke) {
                self.route_hotkey(event, false, true);
            } else {
                self.cancel_hotkey_handoff("released_before_start", "已松开快捷键，未开始录音。");
            }
        }
    }

    pub(super) fn poll_toggle_shortcut(&self) {
        if self.ivars().shortcut_mode.get() != ShortcutMode::Toggle {
            return;
        }
        if let Some(hotkey) = self.ivars().hotkey.borrow().as_ref() {
            hotkey.active_stroke(self.ivars().shortcut_binding.get());
        }
        // Two distinct toggles can both arrive while the controller is still
        // idle. Cancel that pending pair before either can request permissions.
        let mut pending: Option<KeyPress> = None;
        loop {
            let event = self
                .ivars()
                .hotkey_rx
                .borrow()
                .as_ref()
                .and_then(|rx| rx.try_recv().ok());
            let Some(event) = event else {
                break;
            };
            let HotKeyEvent::Press(press) = event else {
                continue;
            };
            if let Some(first) = pending.take() {
                if first.stroke != press.stroke
                    && first
                        .binding
                        .as_ref()
                        .zip(press.binding.as_ref())
                        .is_some_and(|(a, b)| {
                            a.start
                                && b.start
                                && a.generation == b.generation
                                && a.automatic == b.automatic
                        })
                {
                    continue;
                }
                self.handle_press(first, false);
            }
            if self.ivars().pending_hotkey.borrow().is_some() {
                self.handle_press(press, false);
            } else {
                pending = Some(press);
            }
        }
        if let Some(press) = pending {
            self.handle_press(press, false);
        }
    }

    fn press_current(&self, event: &KeyPress) -> bool {
        event.binding.as_ref().is_none_or(|binding| {
            self.ivars().controller.try_borrow().is_ok_and(|slot| {
                slot.as_ref().is_some_and(|c| {
                    c.state.accepts(binding.generation)
                        && if binding.start {
                            !c.busy() && c.automatic == binding.automatic
                        } else {
                            c.shortcut_can_stop()
                        }
                })
            })
        })
    }

    fn handle_press(&self, event: KeyPress, held_mode: bool) {
        if !self.press_current(&event) {
            return;
        }
        if self.ivars().quitting.get()
            || self.settings_locked()
            || self.ivars().permission_rx.borrow().is_some()
            || (held_mode && event.at.elapsed() >= input_target::START_DEADLINE)
        {
            return;
        }
        if self.ivars().pending_hotkey.borrow().is_some() {
            if !held_mode {
                self.ivars().pending_hotkey.take();
                self.reject_hotkey("cancelled_handoff", "已取消返回输入位置。");
            }
            return;
        }
        let mut start = false;
        let mut automatic = false;
        self.with_controller(|c| {
            if c.shortcut_can_stop() {
                if !held_mode {
                    if c.state.phase == Phase::Permissions && !c.opening_microphone() {
                        c.cancel();
                    } else {
                        c.stop_from_toggle(event.binding.as_ref().map(|_| event.at));
                    }
                    self.sync_space_stop(c);
                }
            } else {
                start = !c.busy();
                automatic = c.automatic;
            }
        });
        if !start {
            return;
        }
        *self.ivars().last_start_trace.borrow_mut() = Some(json!({
            "origin":"hotkey", "captured_pid":null, "captured_bundle":null,
            "dispatch_pid":null, "outcome":"checking",
        }));
        if !automatic {
            let issue = if event.at.elapsed() >= input_target::START_DEADLINE {
                Some((
                    "expired_keypress",
                    "本次按键等待过久，已停止启动，请重新开始。",
                ))
            } else if event
                .application
                .as_ref()
                .is_none_or(|app| app.isTerminated())
            {
                Some(("target_exited", "按键时的目标应用已退出或无法确认。"))
            } else {
                None
            };
            self.with_controller(|c| {
                let captured = event.target.as_ref();
                // Dropping a known local binding would authorize the global source.
                if let Some((code, message)) = issue
                    && c.requires_app_local_source(captured)
                {
                    self.reject_hotkey_start(c, code, message);
                    return;
                }
                if let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut() {
                    trace["outcome"] = "panel_only".into();
                }
                let target = captured.filter(|_| issue.is_none());
                self.start_from_press(c, event.stroke, held_mode, |c| {
                    c.start_from_shortcut(target)
                })
            });
            return;
        }
        self.route_hotkey(event, true, held_mode);
    }

    fn handle_release(&self, stroke: Stroke) {
        if self
            .ivars()
            .pending_hotkey
            .borrow()
            .as_ref()
            .is_some_and(|p| p.stroke == stroke)
            && self.ivars().shortcut_mode.get() == ShortcutMode::Hold
        {
            self.ivars().pending_hotkey.take();
            self.cancel_hotkey_handoff("released_before_start", "已松开快捷键，未开始录音。");
        }
        if let Some(session) = self
            .ivars()
            .hold_session
            .get()
            .filter(|s| s.stroke == stroke)
        {
            self.ivars().hold_session.set(None);
            self.with_controller(|c| {
                match session.release(stroke, c.state.generation(), c.state.phase) {
                    ReleaseAction::CancelPreparation => c.cancel_released_shortcut(),
                    ReleaseAction::StopRecording => c.stop_with_source(StopSource::ShortcutRelease),
                    ReleaseAction::Ignore => {}
                }
            });
        }
    }

    pub(super) fn cancel_shortcut_session(&self) -> bool {
        self.ivars().hold_session.set(None);
        if self.ivars().pending_hotkey.take().is_none() {
            return false;
        }
        self.cancel_hotkey_handoff("cancelled_handoff", "已取消返回输入位置，未开始录音。");
        true
    }

    fn cancel_hotkey_handoff(&self, code: &str, message: &str) {
        if let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut() {
            trace["outcome"] = code.into();
        }
        self.with_controller(|c| c.message = message.into());
    }

    fn start_from_press(
        &self,
        c: &mut Controller,
        stroke: Stroke,
        held_mode: bool,
        start: impl FnOnce(&mut Controller),
    ) {
        let before = c.state.generation();
        self.start_with_trace(c, start);
        let generation = c.state.generation();
        if held_mode && generation != before && c.state.phase == Phase::Permissions {
            self.ivars()
                .hold_session
                .set(Some(HoldSession { stroke, generation }));
        }
    }

    fn reject_hotkey(&self, code: &str, message: &str) {
        self.with_controller(|c| self.reject_hotkey_start(c, code, message));
    }

    fn reject_hotkey_start(&self, c: &mut Controller, code: &str, message: &str) {
        if let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut() {
            trace["outcome"] = code.into();
        }
        self.start_with_trace(c, |c| {
            if matches!(
                code,
                "missing_keypress_target"
                    | "target_exited"
                    | "focus_changed_after_keypress"
                    | "activation_denied"
                    | "self_at_keypress"
            ) {
                c.reject_shortcut_target(message);
            } else {
                c.reject_start(message);
            }
        });
    }

    fn route_hotkey(&self, event: KeyPress, first: bool, held_mode: bool) {
        if !first && !self.press_current(&event) {
            return;
        }
        if self.ivars().quitting.get()
            || self.settings_locked()
            || self.ivars().permission_rx.borrow().is_some()
        {
            self.reject_hotkey("busy", "当前操作尚未结束。");
            return;
        }
        if event
            .application
            .as_ref()
            .is_none_or(|app| app.isTerminated())
        {
            self.reject_hotkey("target_exited", "按键时的目标应用已退出或无法确认。");
            return;
        }
        let current = foreground();
        match input_target::route(
            std::process::id() as i32,
            event.target.as_ref(),
            current.as_ref(),
            event.at.elapsed(),
        ) {
            StartRoute::Direct => {
                if let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut() {
                    trace["outcome"] = if first {
                        "direct"
                    } else {
                        "restored_keypress_target"
                    }
                    .into();
                }
                if let Some(target) = event.target {
                    self.with_controller(|c| {
                        self.start_from_press(c, event.stroke, held_mode, |c| {
                            c.start_from_press(
                                &target,
                                event.binding.and_then(|binding| binding.focus),
                            )
                        });
                    });
                }
            }
            StartRoute::RestoreCapturedApplication => {
                if crate::acceptance::current().is_some() {
                    self.reject_hotkey(
                        "acceptance_target_changed",
                        "Acceptance requires the designated composer to remain frontmost.",
                    );
                    return;
                }
                if first {
                    self.close_quick_panel();
                    if let Some(window) = self.ivars().window.get() {
                        window.orderOut(None);
                    }
                    let own = NSApplication::sharedApplication(self.mtm());
                    let target = event
                        .application
                        .as_ref()
                        .expect("checked target application");
                    if own.respondsToSelector(sel!(yieldActivationToApplication:)) {
                        own.yieldActivationToApplication(target);
                    }
                    if !target.activateWithOptions(NSApplicationActivationOptions::empty()) {
                        self.reject_hotkey("activation_denied", "无法返回按键时的输入应用。");
                        return;
                    }
                    if let Some(trace) = self.ivars().last_start_trace.borrow_mut().as_mut() {
                        trace["outcome"] = "waiting_for_keypress_target".into();
                    }
                    self.with_controller(|c| {
                        c.message = "正在返回按下快捷键时的输入位置，尚未开始录音。".into()
                    });
                }
                // Activation is asynchronous. Wait for the exact captured PID
                // and bundle on another tick; never activate it a second time.
                *self.ivars().pending_hotkey.borrow_mut() = Some(event);
            }
            StartRoute::ApplicationChanged => self.reject_hotkey(
                "focus_changed_after_keypress",
                "按键后的前台应用已改变或无法确认，已停止本次启动。",
            ),
            StartRoute::Reject(code) => self.reject_hotkey(
                code,
                match code {
                    "self_at_keypress" => "按下快捷键时 VoicePort 仍在前台，请返回目标输入框。",
                    "expired_keypress" => "本次按键等待过久，已停止启动，请重新开始。",
                    _ => "按键后的前台应用已改变或无法确认，已停止本次启动。",
                },
            ),
        }
    }
}

/// Synthetic input through the same delegate queue as Carbon. The injected
/// accepted start creates a controller generation but never requests audio.
pub(super) fn isolated_event_regression(mtm: MainThreadMarker) {
    let delegate = Delegate::new(mtm);
    delegate.ivars().shortcut_mode.set(ShortcutMode::Hold);
    *delegate.ivars().controller.borrow_mut() = Some(Controller::new());
    let (tx, rx) = std::sync::mpsc::channel();
    *delegate.ivars().hotkey_rx.borrow_mut() = Some(rx);
    let stroke = Stroke::fixture_stroke(1);
    let old_stroke = Stroke::fixture_stroke(0);
    let press = || KeyPress {
        binding: None,
        stroke,
        at: std::time::Instant::now(),
        application: None,
        target: None,
    };
    #[cfg(debug_assertions)]
    {
        use std::rc::Rc;
        // Exercise the registered listener before queue consumption, without
        // registering a system shortcut or touching a foreground application.
        let (sender, events) = std::sync::mpsc::channel();
        let pin = Rc::new(crate::delivery::ShortcutFocus::default());
        let observed = pin.clone();
        let hotkey = delegate.dictation_hotkey(sender, move |pid| {
            assert_eq!(pid, 42);
            Some(observed.clone())
        });
        for automatic in [true, false] {
            delegate.with_controller(|c| c.automatic = automatic);
            let mut down = press();
            down.target = Some(ApplicationTarget {
                pid: 42,
                bundle: "test.editor".into(),
            });
            hotkey.fixture_press(down);
            let HotKeyEvent::Press(queued) = events.try_recv().unwrap() else {
                unreachable!()
            };
            assert_eq!(
                queued
                    .binding
                    .unwrap()
                    .focus
                    .is_some_and(|focus| Rc::ptr_eq(&focus, &pin)),
                automatic
            );
        }
        delegate.with_controller(|c| c.automatic = true);
        let guard = Delegate::new(mtm);
        let mut c = Controller::new();
        c.automatic = true;
        let generation = c.state.begin().unwrap();
        assert!(c.state.permissions(generation, true));
        guard.ivars().controller.replace(Some(c));
        let (tx, rx) = std::sync::mpsc::channel();
        let listener = guard.dictation_hotkey(tx, |_| panic!("busy press must not capture"));
        listener.fixture_press(press());
        let HotKeyEvent::Press(stop) = rx.try_recv().unwrap() else {
            unreachable!()
        };
        assert!(guard.press_current(&stop));
        guard.with_controller(|c| assert!(c.state.transcribe()));
        listener.fixture_press(press());
        guard.with_controller(|c| assert!(c.state.complete(generation, true, false)));
        assert!(rx.try_recv().is_err()); // A busy press cannot turn into a new start.
        assert!(!guard.press_current(&stop));
        guard.with_controller(|c| {
            let new = c.state.begin().unwrap();
            assert!(c.state.permissions(new, true));
        });
        guard.handle_press(stop, false);
        guard.with_controller(|c| assert_eq!(c.state.phase, Phase::Recording));
        guard.with_controller(|c| c.state.cancel(true));
        listener.fixture_press(press());
        assert!(rx.try_recv().is_err());
        guard.with_controller(|c| c.state.cancel(false));
        listener.fixture_press(press());
        let HotKeyEvent::Press(fresh) = rx.try_recv().unwrap() else {
            unreachable!()
        };
        assert!(guard.press_current(&fresh));
        guard.with_controller(|c| {
            assert!(c.state.begin().is_some());
        });
        guard.handle_press(fresh, false);
        guard.with_controller(|c| assert_eq!(c.state.phase, Phase::Permissions));
        guard.ivars().shortcut_mode.set(ShortcutMode::Toggle);
        guard.ivars().hotkey_rx.replace(Some(rx));
        guard.with_controller(|c| {
            c.state.cancel(false);
            c.automatic = false;
            c.language = "zh".into();
        });
        let toggle = |id| {
            let mut edge = press();
            edge.stroke = Stroke::fixture_stroke(id);
            listener.fixture_press(edge);
            listener.fixture_release(Stroke::fixture_stroke(id));
        };
        toggle(10);
        toggle(11);
        guard.poll_toggle_shortcut();
        guard.with_controller(|c| {
            assert_eq!(c.state.phase, Phase::Idle);
            assert!(c.gui_dictation_receipt().is_none());
            assert!(!c.audio_input_busy());
            c.automatic = true;
            c.transcript = "已有结果".into();
        });
        // An unbound press cannot start capture, even with the panel closed.
        toggle(12);
        guard.poll_toggle_shortcut();
        guard.with_controller(|c| {
            use crate::status_overlay::{Stage, TargetHint, Visibility};
            assert_eq!(c.state.phase, Phase::Failed);
            assert!(!c.audio_input_busy());
            assert_eq!(c.transcript, "已有结果");
            let snapshot = c.overlay_snapshot();
            assert_eq!(snapshot.stage, Some(Stage::StartRejected));
            assert_eq!(snapshot.hint, Some(TargetHint::NoTarget));
            assert!(snapshot.focus.is_none() && snapshot.origin_pid.is_none());
            assert!(Visibility::default().observe(snapshot, false).is_none());
            assert_eq!(
                Visibility::default().observe(snapshot, true),
                snapshot.stage
            );
        });
    }
    let promised = |c: &mut Controller| {
        assert!(c.state.begin().is_some());
    };

    // A complete short tap already released before the timer must not start,
    // nor attempt a foreground lookup (the synthetic press has no target).
    tx.send(HotKeyEvent::Press(press())).unwrap();
    tx.send(HotKeyEvent::Release(stroke)).unwrap();
    delegate.poll_held_events(None);
    delegate.with_controller(|c| assert_eq!(c.state.generation(), 0));
    assert!(delegate.ivars().last_start_trace.borrow().is_none());

    // A held focus handoff is abandoned on up before it can be retried.
    *delegate.ivars().pending_hotkey.borrow_mut() = Some(press());
    *delegate.ivars().last_start_trace.borrow_mut() =
        Some(json!({"outcome":"waiting_for_keypress_target"}));
    tx.send(HotKeyEvent::Release(stroke)).unwrap();
    delegate.poll_held_events(None);
    assert!(delegate.ivars().pending_hotkey.borrow().is_none());
    assert_eq!(
        delegate.ivars().last_start_trace.borrow().as_ref().unwrap()["outcome"],
        "released_before_start"
    );

    // Route release through the actual controller cancellation path, with no
    // recorder or captured target. A stale edge must not cancel preparation.
    delegate.with_controller(|c| delegate.start_from_press(c, stroke, true, promised));
    let generation = delegate.ivars().hold_session.get().unwrap().generation;
    tx.send(HotKeyEvent::Release(old_stroke)).unwrap();
    delegate.poll_held_events(Some(stroke));
    delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Permissions));
    tx.send(HotKeyEvent::Release(stroke)).unwrap();
    delegate.poll_held_events(None);
    delegate.with_controller(|c| {
        assert_eq!(c.state.phase, Phase::Idle);
        assert_ne!(c.state.generation(), generation);
        assert!(!c.state.permissions(generation, true));
    });
    assert!(delegate.ivars().hold_session.get().is_none());

    // The first sample sees the press, but launch must use the latest sample
    // when Controller consumes the actual synthetic permission event.
    for release_while_preparing in [true, false] {
        let active = Cell::new(Some(stroke));
        let captures = Cell::new(0);
        delegate.with_controller(|c| {
            assert_eq!(active.get(), Some(stroke));
            delegate.start_from_press(c, stroke, true, |c| {
                assert!(
                    c.start_pinned_with_permissions(
                        crate::local_models::SessionSource::ChatGpt,
                        String::new(),
                        false,
                        || {
                            if release_while_preparing {
                                active.set(None);
                            }
                            ("authorized", "denied")
                        },
                    )
                    .is_some()
                );
            });
            if !release_while_preparing {
                active.set(None);
            }
            c.poll_with_capture(
                |generation| delegate.hold_start_allowed(generation, || active.get()),
                |_, _, _, _| {
                    captures.set(captures.get() + 1);
                    Ok(false)
                },
            );
            assert_eq!(
                captures.get(),
                0,
                "release before permission consumption entered capture"
            );
            assert_eq!(c.state.phase, Phase::Idle);
            assert!(!c.busy() && !c.can_retry_recording());
        });
        assert!(delegate.ivars().hold_session.get().is_none());
    }

    // A kept press can start. A stale release cannot stop it, and the matching
    // release reaches Stop (the synthetic recorder owns no audio to transcribe).
    for held_mode in [true, false] {
        delegate.with_controller(|c| {
            delegate.start_from_press(c, stroke, held_mode, |c| {
                assert!(
                    c.start_pinned_with_permissions(
                        crate::local_models::SessionSource::ChatGpt,
                        String::new(),
                        false,
                        || ("authorized", "denied"),
                    )
                    .is_some()
                );
            });
            let mut captures = 0;
            c.poll_with_capture(
                |generation| {
                    delegate.hold_start_allowed(generation, || {
                        assert!(held_mode, "toggle must not query HID");
                        Some(stroke)
                    })
                },
                |_, _, _, _| {
                    captures += 1;
                    Ok(false)
                },
            );
            assert_eq!(captures, 1);
            assert_eq!(c.state.phase, Phase::Recording);
        });
        delegate.handle_release(old_stroke);
        delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Recording));
        delegate.handle_release(stroke);
        delegate.with_controller(|c| {
            if held_mode {
                assert_ne!(c.state.phase, Phase::Recording);
            } else {
                assert_eq!(c.state.phase, Phase::Recording);
                c.stop();
            }
            assert!(!c.busy() && !c.can_retry_recording());
        });
    }
    println!(
        "shortcut_permission_boundary: pre/post-queue release blocked with zero capture or transcription, kept hold and unchanged toggle controls passed"
    );

    // Explicit Cancel before handoff is terminal and does not start anything.
    *delegate.ivars().pending_hotkey.borrow_mut() = Some(press());
    assert!(delegate.cancel_shortcut_session());
    assert!(!delegate.cancel_shortcut_session());
    println!(
        "shortcut_events: synthetic queue verified short tap, released foreground handoff, preparation cancellation and stale release; no system input or recording"
    );
    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    app_local_toggle_regression(mtm);
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
fn app_local_toggle_regression(mtm: MainThreadMarker) {
    use crate::{
        audio::devices::fixture::Backend,
        dictation_app_rules::AppRules,
        dictation_workflows::{Preset, Workflows},
        local_models::{CHATGPT, PARAFORMER, title},
        local_runtime::fixture_catalog,
        storage::{NAMESPACE, Storage},
    };
    use std::time::{Duration, Instant};
    use voiceport_control::{DictationBlockReason, TranscriptionState};

    let _application = NSApplication::sharedApplication(mtm);
    let running = NSRunningApplication::currentApplication();
    assert!(!running.isTerminated());
    let temp = tempfile::tempdir().unwrap();
    let (catalog, _) = fixture_catalog(temp.path());
    let storage = Storage::at(temp.path().canonicalize().unwrap().join(NAMESPACE));
    let captured = ApplicationTarget {
        pid: i32::MAX,
        bundle: "com.example.Editor".into(),
    };
    let other = ApplicationTarget {
        bundle: "com.example.Other".into(),
        ..captured.clone()
    };
    let mut workflows = Workflows::load(Some(
        &json!({"presets":[{
            "name":"本机编辑", "source_id":PARAFORMER, "language":"zh", "dictionary_enabled":false
        }]})
        .to_string(),
    ))
    .unwrap();
    workflows.app_rules = AppRules::from_editor(
        true,
        "本机 com.example.Editor → 本机编辑",
        &workflows.presets,
        &catalog,
    )
    .unwrap();
    let manual_scene = Preset {
        name: "手动".into(),
        source_id: CHATGPT.into(),
        language: "en".into(),
        dictionary_enabled: false,
        output_rules: Default::default(),
    };
    let deadline = input_target::START_DEADLINE;
    for (target, age, application, manual, expected) in [
        (
            Some(&captured),
            Duration::ZERO,
            Some(&running),
            false,
            Ok("场景「本机编辑」"),
        ),
        (
            Some(&captured),
            deadline,
            Some(&running),
            false,
            Err("expired_keypress"),
        ),
        (
            Some(&captured),
            Duration::ZERO,
            None,
            false,
            Err("target_exited"),
        ),
        (None, deadline, None, false, Ok("全局规则")),
        (
            Some(&other),
            deadline,
            Some(&running),
            false,
            Ok("全局规则"),
        ),
        (
            Some(&captured),
            deadline,
            Some(&running),
            true,
            Ok("手动场景「手动」"),
        ),
    ] {
        let delegate = Delegate::new(mtm);
        delegate.ivars().shortcut_mode.set(ShortcutMode::Toggle);
        let mut controller = Controller::new();
        controller.automatic = false;
        controller.language = "en".into();
        controller.catalog = catalog.clone();
        controller.workflows = workflows.clone();
        if manual {
            controller
                .workflows
                .add_preset(manual_scene.clone())
                .unwrap();
            controller.workflows.apply_preset_output(&manual_scene);
        }
        let backend = Backend::new(storage.clone());
        let asr = controller.install_audio_fixture(backend.clone());
        delegate.ivars().controller.replace(Some(controller));
        let (tx, rx) = std::sync::mpsc::channel();
        delegate.ivars().hotkey_rx.replace(Some(rx));
        let listener = delegate.dictation_hotkey(tx, |_| panic!("panel-only must not capture"));
        if target.is_none() {
            let toggle = |id| {
                let stroke = Stroke::fixture_stroke(id);
                listener.fixture_press(KeyPress {
                    binding: None,
                    stroke,
                    at: Instant::now(),
                    application: None,
                    target: None,
                });
                listener.fixture_release(stroke);
            };
            toggle(5);
            delegate.poll_toggle_shortcut();
            let mut cancelled = 0;
            delegate.with_controller(|c| {
                assert_eq!(c.state.phase, Phase::Permissions);
                cancelled = c.state.generation();
            });
            toggle(6);
            assert!(delegate.poll_shortcut());
            delegate.with_controller(|c| {
                c.poll_with_capture(
                    |_| true,
                    |_, _, _, _| panic!("cancelled permission opened audio"),
                );
                assert_eq!(c.state.phase, Phase::Idle);
                assert!(!c.audio_input_busy() && !c.busy());
                assert!(!c.state.permissions(cancelled, true));
            });
            toggle(7);
            delegate.poll_toggle_shortcut();
            delegate.with_controller(|c| {
                assert!(!c.state.permissions(cancelled, true));
                c.poll_with_capture(|_| true, |_, _, _, _| Ok(false));
                assert_eq!(c.state.phase, Phase::Recording);
            });
            toggle(8);
            delegate.poll_toggle_shortcut();
            delegate.with_controller(|c| {
                assert_ne!(c.state.phase, Phase::Recording);
                assert!(!c.audio_input_busy());
            });
            assert_eq!(backend.counts(), (0, 0, 0, 0));
            asr.assert_no_job();
        }
        listener.fixture_press(KeyPress {
            binding: None,
            at: Instant::now() - age,
            stroke: Stroke::fixture_stroke(1),
            application: application.cloned(),
            target: target.cloned(),
        });
        delegate.poll_toggle_shortcut();
        delegate.with_controller(|c| match expected {
            Err(code) => {
                assert_eq!(c.state.phase, Phase::Failed);
                assert_eq!(
                    delegate.ivars().last_start_trace.borrow().as_ref().unwrap()["outcome"],
                    code
                );
                let receipt = c.gui_dictation_receipt().unwrap();
                assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
                assert_eq!(
                    receipt.block_reason,
                    Some(DictationBlockReason::StartRejected)
                );
                c.poll_with_capture(
                    |_| true,
                    |_, _, _, _| panic!("rejected shortcut entered capture"),
                );
            }
            Ok(rule) => {
                assert_eq!(c.state.phase, Phase::Permissions);
                assert_eq!(c.active_app_rule(), Some(rule));
                let local = rule == "场景「本机编辑」";
                assert_eq!(
                    c.active_app_source(),
                    local.then(|| (title(PARAFORMER), "zh"))
                );
                if !local {
                    assert!(
                        c.gui_result_context()
                            .source
                            .as_ref()
                            .unwrap()
                            .starts_with("ChatGPT · English")
                    );
                }
                let mut admitted = false;
                c.poll_with_capture(
                    |_| true,
                    |_, speech, _, incoming| {
                        assert!(!speech);
                        assert_eq!(incoming.is_some(), local);
                        admitted = true;
                        Err("synthetic probe stops before opening a capture device".into())
                    },
                );
                assert!(admitted);
                assert_eq!(
                    c.gui_dictation_receipt().unwrap().block_reason,
                    Some(DictationBlockReason::CaptureFailed)
                );
            }
        });
        assert_eq!(backend.counts(), (0, 0, 0, 0));
        asr.assert_no_job();
    }
    println!(
        "app-local shortcut: known stale or unavailable targets refused before capture; fresh local, unknown, unmatched and manual controls passed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::Lifecycle;

    #[test]
    fn shortcut_release_during_preparation_invalidates_queued_permission() {
        let stroke = Stroke::fixture_stroke(1);
        let mut session = Lifecycle::default();
        let generation = session.begin().unwrap();
        let hold = HoldSession { stroke, generation };
        assert_eq!(
            hold.release(stroke, generation, session.phase),
            ReleaseAction::CancelPreparation
        );
        session.cancel(false);
        assert!(!session.permissions(generation, true));
        assert_eq!(session.phase, Phase::Idle);
    }

    #[test]
    fn shortcut_only_matching_release_stops_active_generation() {
        let stroke = Stroke::fixture_stroke(1);
        let mut session = Lifecycle::default();
        let generation = session.begin().unwrap();
        assert!(session.permissions(generation, true));
        let hold = HoldSession { stroke, generation };
        assert_eq!(
            hold.release(Stroke::fixture_stroke(2), generation, session.phase),
            ReleaseAction::Ignore
        );
        assert_eq!(
            hold.release(stroke, generation, session.phase),
            ReleaseAction::StopRecording
        );
        session.transcribe(); // manual stop, maximum duration, or end of audio
        for phase in [
            session.phase,
            Phase::Delivering,
            Phase::Ready,
            Phase::Failed,
        ] {
            assert_eq!(
                hold.release(stroke, generation, phase),
                ReleaseAction::Ignore
            );
        }
        session.cancel(false);
        let next_generation = session.begin().unwrap();
        assert!(session.permissions(next_generation, true));
        assert_eq!(
            hold.release(stroke, next_generation, session.phase),
            ReleaseAction::Ignore
        );
    }
}
