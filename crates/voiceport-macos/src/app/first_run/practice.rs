//! One local shortcut exercise owned by the focused first-run window.
use super::*;
use crate::{
    hotkey::{HotKeyEvent, KeyPress, event_time},
    input_target::START_DEADLINE,
    shortcut::{Shortcut, ShortcutMode},
};
use std::ops::Range;

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
mod fixture;
#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(super) use fixture::run as fixture;

const LOST_FOCUS: &str = "已离开自检窗口，快捷键练习已结束。";
const RELEASED_EARLY: &str = "已松开快捷键，未开始录音。请按住快捷键重试。";
const UNAVAILABLE: &str = "练习当前不可用，请检查下方就绪状态和所选本机模型。";

#[derive(Clone, Copy)]
struct Exercise {
    armed_at: f64,
    focused_through: f64,
    mode: ShortcutMode,
    shortcut: Shortcut,
    generation: Option<u64>,
}

enum End {
    Finish,
    Cancel,
    CancelByButton,
    MenuTakeover(f64),
    ContextLost,
}

struct RetiredExercise {
    interval: Range<f64>,
    reject_before: f64,
}

fn ordinary_recording(c: &Controller) -> bool {
    matches!(c.state.phase, Phase::Permissions | Phase::Recording) && c.first_run_trial().is_none()
}

pub(super) struct Practice {
    pub(super) button: Retained<NSButton>,
    status: Retained<NSTextField>,
    exercise: Cell<Option<Exercise>>,
    ended: RefCell<Vec<RetiredExercise>>,
    cancel_generation: Cell<Option<u64>>,
    pub(super) notice: Cell<Option<&'static str>>,
    #[cfg(debug_assertions)]
    fixture_focused: Cell<Option<bool>>,
}

impl Practice {
    pub(super) fn new(delegate: &Delegate, view: &NSView) -> Self {
        let status = delegate.label(view, "", rect(24., 491., 338., 49.), 13.);
        status.setAccessibilityIdentifier(Some(ns_string!("voiceport.first-run.practice-status")));
        let button = delegate.button(
            view,
            "练习快捷键",
            sel!(firstRunPractice:),
            369.,
            500.,
            167.,
        );
        button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        button.setEnabled(false);
        Self {
            button,
            status,
            exercise: Cell::new(None),
            ended: RefCell::new(Vec::new()),
            cancel_generation: Cell::new(None),
            notice: Cell::new(None),
            #[cfg(debug_assertions)]
            fixture_focused: Cell::new(None),
        }
    }

    pub(super) fn is_armed(&self) -> bool {
        self.exercise.get().is_some()
    }

    fn finish(&self, notice: &'static str, end: End) {
        let Some(exercise) = self.exercise.take() else {
            return;
        };
        let observed_end = match end {
            End::MenuTakeover(boundary) => boundary,
            _ => event_time(),
        };
        let reject_before = match end {
            End::CancelByButton | End::MenuTakeover(_) => observed_end,
            // AppKit tells us that focus was lost, not when input changed
            // ownership. The last focused observation is a lower bound.
            End::ContextLost => exercise.focused_through,
            End::Cancel | End::Finish => exercise.armed_at,
        };
        self.ended.borrow_mut().push(RetiredExercise {
            interval: exercise.armed_at..observed_end,
            reject_before,
        });
        self.notice.set((!notice.is_empty()).then_some(notice));
        if !matches!(end, End::Finish | End::MenuTakeover(_)) {
            self.cancel_generation.set(exercise.generation);
        }
    }

    fn apply_cancellation(&self, c: &mut Controller) {
        if self.cancel_generation.take() == Some(c.state.generation()) {
            c.close_first_run_trial();
        }
    }
}

impl Panel {
    pub(super) fn is_own_window(&self, notification: &NSNotification) -> bool {
        notification
            .object()
            .is_some_and(|object| std::ptr::eq(&*object, self.window.as_ref()))
    }

    fn practice_focused(&self, delegate: &Delegate) -> bool {
        #[cfg(debug_assertions)]
        if let Some(focused) = self.practice.fixture_focused.get() {
            return focused;
        }
        let app = NSApplication::sharedApplication(delegate.mtm());
        self.window.isVisible()
            && app.isActive()
            && app
                .keyWindow()
                .as_deref()
                .is_some_and(|window| std::ptr::eq(window, &*self.window))
    }

    fn practice_registered(&self, delegate: &Delegate) -> bool {
        #[cfg(debug_assertions)]
        if self.practice.fixture_focused.get().is_some() {
            return true;
        }
        delegate.hotkey_registration() == Hotkey::Registered
    }

    pub(super) fn render_practice(&self, delegate: &Delegate, c: &Controller) {
        let practice = &self.practice;
        let exercise = practice.exercise.get();
        let shortcut = delegate.ivars().shortcut_binding.get().label();
        let mode = delegate.ivars().shortcut_mode.get();
        let instruction = match mode {
            ShortcutMode::Toggle => "按一次开始，再按一次结束",
            ShortcutMode::Hold => "按住说话，松开结束",
        };
        let (title, enabled, status) = if let Some(exercise) = exercise {
            let status = match (exercise.generation, c.state.phase, exercise.mode) {
                (None, _, _) => practice.notice.get().unwrap_or("等待按下快捷键。"),
                (_, Phase::Permissions, _) => "正在打开麦克风…",
                (_, Phase::Recording, ShortcutMode::Toggle) => "正在录音，再按一次快捷键结束。",
                (_, Phase::Recording, ShortcutMode::Hold) => "正在录音，松开快捷键结束。",
                (_, Phase::Stopping, _) => "正在释放录音…",
                _ => "正在本机转写…",
            };
            let text = if exercise.generation.is_none() {
                format!("{shortcut} · {instruction}\n{status}")
            } else {
                status.into()
            };
            self.trial.setEnabled(false);
            self.set_trial_text("本机转写结果会显示在这里。");
            ("取消快捷键练习", true, text)
        } else {
            let registered = self.practice_registered(delegate);
            let action = self.trial_action.get();
            let reason = if !registered {
                "请先注册听写快捷键。"
            } else {
                match action {
                    TrialAction::Start => "结果只保留在此窗口。",
                    TrialAction::Microphone => "请先授权麦克风。",
                    TrialAction::Wait("") | TrialAction::Stop => "请先结束当前试录。",
                    TrialAction::Wait(reason) | TrialAction::Models(reason) => reason,
                }
            };
            let text = format!(
                "{shortcut} · {instruction}\n{}",
                practice.notice.get().unwrap_or(reason)
            );
            (
                "练习快捷键",
                registered && action == TrialAction::Start,
                text,
            )
        };
        set_label(&practice.status, &status);
        if practice.button.title().to_string() != title {
            practice.button.setTitle(&NSString::from_str(title));
        }
        practice.button.setEnabled(enabled);
    }
}

impl Delegate {
    pub(in crate::app) fn toggle_first_run_practice(&self, sender: &NSButton) {
        let Some(panel) = self.ivars().first_run.get().filter(|panel| {
            std::ptr::eq(&*panel.practice.button, sender) && panel.practice_focused(self)
        }) else {
            return;
        };
        if panel.practice.is_armed() {
            panel
                .practice
                .finish("已取消快捷键练习。", End::CancelByButton);
            self.with_controller(|c| panel.practice.apply_cancellation(c));
        } else {
            self.with_controller(|c| {
                let unlocked =
                    self.can_prepare_permissions() && !self.ivars().control.borrow().preparing();
                if panel.practice_registered(self)
                    && trial_action(c, c.capture_permission_status().0, unlocked)
                        == TrialAction::Start
                {
                    c.close_first_run_trial();
                    panel.practice.notice.set(None);
                    let armed_at = event_time();
                    panel.practice.exercise.set(Some(Exercise {
                        armed_at,
                        focused_through: armed_at,
                        mode: self.ivars().shortcut_mode.get(),
                        shortcut: self.ivars().shortcut_binding.get(),
                        generation: None,
                    }));
                }
            });
        }
        panel.updated.set(None);
        self.refresh();
    }

    pub(in crate::app) fn first_run_window_did_resign_key(&self, notification: &NSNotification) {
        if self
            .ivars()
            .first_run
            .get()
            .is_some_and(|panel| panel.is_own_window(notification))
        {
            self.cancel_first_run_practice(LOST_FOCUS);
        }
    }

    pub(in crate::app) fn first_run_app_did_resign_active(&self) {
        self.cancel_first_run_practice(LOST_FOCUS);
    }

    pub(in crate::app) fn cancel_first_run_practice(&self, notice: &'static str) {
        if let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|panel| panel.practice.is_armed())
        {
            panel.practice.finish(notice, End::ContextLost);
            self.with_controller(|c| panel.practice.apply_cancellation(c));
            panel.updated.set(None);
        }
    }

    pub(in crate::app) fn start_toggle_with_practice_handoff(&self, c: &mut Controller) {
        // Unlike a focus-loss notification, this action controls the handoff.
        // Sample before starting ordinary capture, while practice still owns focus.
        let handoff = self.ivars().first_run.get().and_then(|panel| {
            let exercise = panel.practice.exercise.get()?;
            panel
                .practice_focused(self)
                .then(|| (panel, exercise.armed_at, event_time()))
        });
        let generation = c.state.generation();
        self.start_with_trace(c, Controller::toggle);
        if c.state.generation() != generation
            && ordinary_recording(c)
            && let Some((panel, armed_at, boundary)) = handoff
            && panel
                .practice
                .exercise
                .get()
                .is_some_and(|e| e.armed_at == armed_at)
        {
            panel.practice.finish(
                "已开始普通听写，快捷键练习已结束。",
                End::MenuTakeover(boundary),
            );
            panel.updated.set(None);
        }
    }

    pub(in crate::app) fn sync_first_run_practice(&self, c: &mut Controller) {
        let Some(panel) = self.ivars().first_run.get() else {
            return;
        };
        let practice = &panel.practice;
        practice.apply_cancellation(c);
        let Some(mut exercise) = practice.exercise.get() else {
            return;
        };
        let observed_at = event_time();
        let (notice, end) = if !panel.practice_focused(self) {
            (LOST_FOCUS, End::ContextLost)
        } else if !self.can_prepare_permissions()
            || !panel.practice_registered(self)
            || exercise.mode != self.ivars().shortcut_mode.get()
            || exercise.shortcut != self.ivars().shortcut_binding.get()
        {
            (UNAVAILABLE, End::Cancel)
        } else if let Some(generation) = exercise.generation {
            if c.state.generation() != generation || c.first_run_trial().is_none() {
                ("快捷键练习已结束。", End::Finish)
            } else if c.state.can_start() {
                (
                    match c.state.phase {
                        Phase::Ready
                            if c.first_run_trial()
                                .is_some_and(|text| !text.trim().is_empty()) =>
                        {
                            "快捷键练习完成。"
                        }
                        Phase::Ready => "练习结束，未识别到语音。",
                        _ => "练习失败，请查看下方原因。",
                    },
                    End::Finish,
                )
            } else {
                exercise.focused_through = observed_at;
                practice.exercise.set(Some(exercise));
                return;
            }
        } else if ordinary_recording(c) {
            ("已开始普通听写，快捷键练习已结束。", End::Finish)
        } else {
            exercise.focused_through = observed_at;
            practice.exercise.set(Some(exercise));
            return;
        };
        practice.finish(notice, end);
        practice.apply_cancellation(c);
        panel.updated.set(None);
    }

    /// Stamp ownership at Carbon ingress, before any later window notification
    /// or timer can change which session is allowed to handle the press.
    pub(in crate::app) fn classify_first_run_press(
        &self,
        event: KeyPress,
        native_at: f64,
    ) -> Option<HotKeyEvent> {
        let Some(panel) = self.ivars().first_run.get() else {
            return Some(HotKeyEvent::Press(event));
        };
        let practice = &panel.practice;
        let expired = event_time() - native_at >= START_DEADLINE.as_secs_f64();
        let retired_press = {
            let mut ended = practice.ended.borrow_mut();
            let retired_press = ended.iter().any(|scope| {
                scope.interval.contains(&native_at) && (native_at < scope.reject_before || expired)
            });
            // Accepted Carbon source timestamps increase within a registration.
            // A newly installed registration starts at the current Carbon time.
            ended.retain(|scope| scope.interval.end > native_at);
            retired_press
        };
        if retired_press {
            return None;
        }
        if let Some(exercise) = practice.exercise.get() {
            let own_window = panel.practice_focused(self)
                && event
                    .application
                    .as_ref()
                    .is_none_or(|app| app.processIdentifier() as u32 == std::process::id());
            if own_window
                && !self
                    .ivars()
                    .controller
                    .try_borrow()
                    .is_ok_and(|slot| slot.as_ref().is_some_and(ordinary_recording))
            {
                return (native_at >= exercise.armed_at)
                    .then_some(HotKeyEvent::PracticePress(event, exercise.armed_at));
            }
            // A delayed Carbon callback can observe a new foreground app.
            if native_at >= exercise.armed_at
                && (expired || (!own_window && native_at < exercise.focused_through))
            {
                return None;
            }
        }
        // A fresh press observed in another app or window is ordinary even
        // if AppKit has not delivered the focus-loss callback yet.
        Some(HotKeyEvent::Press(event))
    }

    pub(in crate::app) fn first_run_practice_press(
        &self,
        event: &KeyPress,
        armed_at: f64,
        held: bool,
        still_down: bool,
    ) {
        let Some(panel) = self.ivars().first_run.get() else {
            return;
        };
        let practice = &panel.practice;
        self.with_controller(|c| {
            self.sync_first_run_practice(c);
            let Some(mut exercise) = practice.exercise.get().filter(|e| e.armed_at == armed_at)
            else {
                return;
            };
            panel.updated.set(None);
            if held && !still_down {
                if exercise.generation.is_none() {
                    practice.notice.set(Some(RELEASED_EARLY));
                }
                return;
            }
            if event.at.elapsed() >= START_DEADLINE {
                if exercise.generation.is_none() {
                    practice
                        .notice
                        .set(Some("按键等待过久，请重新按下快捷键。"));
                }
                return;
            }
            if exercise.generation.is_some() {
                if !held && c.first_run_trial().is_some() {
                    if c.state.phase == Phase::Permissions {
                        practice.finish("已在录音开始前结束练习。", End::Cancel);
                        practice.apply_cancellation(c);
                    } else if c.state.phase == Phase::Recording {
                        c.stop();
                    }
                }
                return;
            }
            let unlocked = !self.ivars().control.borrow().preparing();
            if trial_action(c, c.capture_permission_status().0, unlocked) != TrialAction::Start {
                // An earlier short stroke may still be releasing audio.
                if !c.busy() && !c.audio_input_busy() {
                    practice.finish(UNAVAILABLE, End::Finish);
                }
                return;
            }
            let Ok(SessionSource::Local(model)) = c.catalog.snapshot(&c.source_id) else {
                return;
            };
            if model.validate().is_err() {
                practice.finish("本机模型不可用，请检查已安装的模型与引擎。", End::Finish);
                return;
            }
            c.start_first_run_trial(SessionSource::Local(model));
            if c.first_run_trial().is_some() {
                let generation = c.state.generation();
                exercise.generation = Some(generation);
                practice.exercise.set(Some(exercise));
                practice.notice.set(None);
                if held {
                    self.ivars()
                        .hold_session
                        .set(Some(hotkey_start::HoldSession::new(
                            event.stroke,
                            generation,
                        )));
                }
            } else {
                practice.finish(UNAVAILABLE, End::Finish);
            }
        });
    }

    pub(in crate::app) fn first_run_practice_released_early(&self, generation: u64) {
        if let Some(panel) = self.ivars().first_run.get()
            && let Some(mut exercise) = panel.practice.exercise.get()
            && exercise.generation == Some(generation)
        {
            exercise.generation = None;
            panel.practice.exercise.set(Some(exercise));
            panel.practice.notice.set(Some(RELEASED_EARLY));
            panel.updated.set(None);
        }
    }
}
