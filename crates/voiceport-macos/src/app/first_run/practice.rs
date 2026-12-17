//! The first-run window owns practice from the focused AppKit control onward.
use super::*;
use crate::shortcut::ShortcutMode;
use objc2::rc::Weak;
use objc2_app_kit::NSEventModifierFlags;

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
mod fixture;
#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(super) use fixture::run as fixture;

const LOST_FOCUS: &str = "焦点已离开，练习已取消。";
const RELEASED_EARLY: &str = "已在录音开始前松开。请按住空格重试。";
const SPACE_KEY_CODE: u16 = 49;

fn event_uptime() -> f64 {
    // NSEvent timestamps use uptime in seconds.
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) } == 0 {
        time.tv_sec as f64 + time.tv_nsec as f64 / 1_000_000_000.
    } else {
        f64::INFINITY
    }
}

pub(super) struct PracticeButtonIvars {
    owner: Weak<Delegate>,
    focused_since: Cell<Option<f64>>,
    down_at: Cell<Option<f64>>,
}

define_class!(
    #[unsafe(super = NSButton)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PracticeButtonIvars]
    pub(super) struct PracticeButton;

    impl PracticeButton {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            self.isEnabled()
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if accepted && let Some(owner) = self.ivars().owner.load()
                && owner.ivars().first_run.get().is_some_and(|panel| panel.practice_focused(&owner))
            {
                self.resume_keys();
            }
            accepted
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if accepted {
                self.ivars().focused_since.set(None);
                if self.ivars().down_at.take().is_some()
                    && let Some(owner) = self.ivars().owner.load()
                    && owner.ivars().first_run.get().is_some_and(|panel| {
                        panel.practice.exercise.get().is_some_and(|exercise| exercise.mode == ShortcutMode::Hold)
                    })
                {
                    owner.cancel_first_run_practice(LOST_FOCUS);
                }
            }
            accepted
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let modifiers = NSEventModifierFlags::Control | NSEventModifierFlags::Option
                | NSEventModifierFlags::Command | NSEventModifierFlags::Shift
                | NSEventModifierFlags::Function;
            if event.keyCode() != SPACE_KEY_CODE {
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
                return;
            }
            if event.modifierFlags().intersects(modifiers) {
                if let Some(next) = unsafe { self.nextResponder() } {
                    next.keyDown(event);
                }
                return;
            }
            if self.isEnabled() && !event.isARepeat() && self.ivars().down_at.get().is_none()
                && let Some(owner) = self.key_owner(event)
            {
                self.ivars().down_at.set(Some(event.timestamp()));
                owner.press_first_run_practice();
            }
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            if event.keyCode() != SPACE_KEY_CODE {
                let _: () = unsafe { msg_send![super(self), keyUp: event] };
                return;
            }
            // Modifiers may change after down. Only this control's press can be released.
            if self.ivars().down_at.get().is_some_and(|down| event.timestamp() >= down)
                && let Some(owner) = self.key_owner(event)
            {
                self.ivars().down_at.set(None);
                owner.release_first_run_practice();
            }
        }
    }
);

impl PracticeButton {
    fn new(delegate: &Delegate, view: &NSView) -> Retained<Self> {
        let button = Self::alloc(delegate.mtm()).set_ivars(PracticeButtonIvars {
            owner: Weak::new(delegate),
            focused_since: Cell::new(None),
            down_at: Cell::new(None),
        });
        let button: Retained<Self> =
            unsafe { msg_send![super(button), initWithFrame: rect(369., 89., 153., 26.)] };
        button.setButtonType(NSButtonType::MomentaryPushIn);
        button.setBezelStyle(NSBezelStyle::Push);
        button.setTitle(ns_string!("开始练习"));
        unsafe {
            button.setTarget(Some(delegate));
            button.setAction(Some(sel!(firstRunPractice:)));
        }
        button.setAccessibilityIdentifier(Some(ns_string!("voiceport.first-run.practice")));
        button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        button.setEnabled(false);
        view.addSubview(&button);
        button
    }

    fn resume_keys(&self) {
        if self.ivars().focused_since.get().is_none() {
            self.ivars().focused_since.set(Some(event_uptime()));
        }
    }

    fn suspend_keys(&self) {
        self.ivars().focused_since.set(None);
        self.ivars().down_at.set(None);
    }

    fn key_owner(&self, event: &NSEvent) -> Option<Retained<Delegate>> {
        let owner = self.ivars().owner.load()?;
        let panel = owner.ivars().first_run.get()?;
        (event.windowNumber() == panel.window.windowNumber()
            && panel.practice_has_key_focus(&owner)
            && self
                .ivars()
                .focused_since
                .get()
                .is_some_and(|since| event.timestamp() >= since))
        .then_some(owner)
    }
}

#[derive(Clone, Copy)]
struct Exercise {
    generation: u64,
    mode: ShortcutMode,
}

pub(super) struct Practice {
    pub(super) button: Retained<PracticeButton>,
    pub(super) cancel: Retained<NSButton>,
    status: Retained<NSTextField>,
    exercise: Cell<Option<Exercise>>,
    cancel_generation: Cell<Option<u64>>,
    pub(super) notice: Cell<Option<&'static str>>,
    #[cfg(debug_assertions)]
    fixture_focused: Cell<Option<bool>>,
}

impl Practice {
    pub(super) fn new(delegate: &Delegate, view: &NSView) -> Self {
        let status = delegate.label(view, "", rect(38., 76., 315., 51.), 12.);
        status.setAccessibilityIdentifier(Some(ns_string!("voiceport.first-run.practice-status")));
        let button = PracticeButton::new(delegate, view);
        let cancel = delegate.button(
            view,
            "取消练习",
            sel!(cancelFirstRunPractice:),
            369.,
            54.,
            153.,
        );
        cancel.setHidden(true);
        Self {
            button,
            cancel,
            status,
            exercise: Cell::new(None),
            cancel_generation: Cell::new(None),
            notice: Cell::new(None),
            #[cfg(debug_assertions)]
            fixture_focused: Cell::new(None),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.exercise.get().is_some()
    }

    fn finish(&self, notice: &'static str) {
        self.exercise.set(None);
        self.notice.set((!notice.is_empty()).then_some(notice));
    }

    fn cancel(&self, notice: &'static str) {
        if let Some(exercise) = self.exercise.get() {
            self.cancel_generation.set(Some(exercise.generation));
            self.finish(notice);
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
        self.window.isVisible() && self.window.isKeyWindow() && app.isActive()
    }

    fn practice_has_key_focus(&self, delegate: &Delegate) -> bool {
        let button: &NSResponder = &self.practice.button;
        self.practice_focused(delegate)
            && self
                .window
                .firstResponder()
                .is_some_and(|responder| std::ptr::eq(&*responder, button))
    }

    pub(super) fn render_practice(
        &self,
        delegate: &Delegate,
        c: &Controller,
        microphone: &str,
        unlocked: bool,
    ) {
        let practice = &self.practice;
        let exercise = practice.exercise.get();
        let mode = exercise.map_or(delegate.ivars().shortcut_mode.get(), |e| e.mode);
        let (instruction, help) = match mode {
            ShortcutMode::Hold => (
                "按住模式 · 聚焦按钮，按住空格说话，松开结束。",
                "点击或使用 Tab 聚焦按钮。按住空格录音，松开后转写。",
            ),
            ShortcutMode::Toggle => (
                "切换模式 · 点击或聚焦后按空格，再操作一次结束。",
                "点击或聚焦后按空格开始录音。再操作一次结束录音并转写。",
            ),
        };
        let (title, enabled, status) = if exercise.is_some() {
            self.trial.setEnabled(false);
            self.set_trial_text("本机转写结果会显示在这里。");
            match c.state.phase {
                Phase::Permissions if mode == ShortcutMode::Toggle => {
                    ("停止练习", true, "正在打开麦克风…")
                }
                Phase::Permissions => ("按住空格练习", true, "正在打开麦克风…"),
                Phase::Recording if mode == ShortcutMode::Toggle => {
                    ("停止练习", true, "正在录音。")
                }
                Phase::Recording => ("按住空格练习", true, "正在录音，松开空格结束。"),
                Phase::Stopping => ("练习处理中", false, "正在释放录音…"),
                _ => ("练习处理中", false, "正在本机转写…"),
            }
        } else {
            let action = trial_action(c, microphone, unlocked);
            let reason = match action {
                TrialAction::Start => "结果保留在此窗口。",
                TrialAction::Microphone => "请先授权麦克风。",
                TrialAction::Wait("") | TrialAction::Stop => "请先结束当前试录。",
                TrialAction::Wait(reason) | TrialAction::Models(reason) => reason,
            };
            let title = if mode == ShortcutMode::Hold {
                "按住空格练习"
            } else {
                "开始练习"
            };
            (
                title,
                action == TrialAction::Start,
                practice.notice.get().unwrap_or(reason),
            )
        };
        set_label(&practice.status, &format!("{instruction}\n{status}"));
        if practice.button.title().to_string() != title {
            practice.button.setTitle(&NSString::from_str(title));
        }
        if practice
            .button
            .accessibilityHelp()
            .is_none_or(|old| old.to_string() != help)
        {
            practice
                .button
                .setAccessibilityHelp(Some(&NSString::from_str(help)));
        }
        practice.button.setEnabled(enabled);
        practice.cancel.setHidden(exercise.is_none());
    }
}

impl Delegate {
    pub(in crate::app) fn activate_first_run_practice(&self, sender: &NSButton) {
        let Some(panel) = self.ivars().first_run.get().filter(|panel| {
            std::ptr::eq(panel.practice.button.as_ref(), sender) && panel.practice_focused(self)
        }) else {
            return;
        };
        panel
            .window
            .makeFirstResponder(Some(&panel.practice.button));
        let mode = panel
            .practice
            .exercise
            .get()
            .map_or(self.ivars().shortcut_mode.get(), |e| e.mode);
        if mode == ShortcutMode::Toggle {
            self.press_first_run_practice();
        }
    }

    fn press_first_run_practice(&self) {
        let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|panel| panel.practice_has_key_focus(self))
        else {
            return;
        };
        let practice = &panel.practice;
        let unlocked = self.trial_unlocked();
        self.with_controller(|c| {
            self.sync_first_run_practice(c);
            if let Some(exercise) = practice.exercise.get() {
                if exercise.mode == ShortcutMode::Toggle {
                    Self::stop_first_run_practice(practice, c, "已在录音开始前结束练习。");
                }
                return;
            }
            if trial_action(c, c.capture_permission_status().0, unlocked) != TrialAction::Start {
                return;
            }
            if !panel.checks.allow_native_start(
                c,
                FirstRunCheck::Practice,
                self.ivars().shortcut_mode.get(),
            ) {
                practice
                    .notice
                    .set(Some("来源、语言或模式已变化，请重新开始。"));
                return;
            }
            if let Err(reason) = start_trial(c) {
                practice.notice.set(Some(reason));
            } else if c.first_run_trial().is_some() {
                practice.notice.set(None);
                practice.exercise.set(Some(Exercise {
                    mode: self.ivars().shortcut_mode.get(),
                    generation: c.state.generation(),
                }));
            } else {
                practice.notice.set(Some("未能开始练习，请查看就绪状态。"));
            }
            panel.checks.native_started(c, FirstRunCheck::Practice);
        });
        panel.updated.set(None);
        self.refresh();
    }

    fn stop_first_run_practice(
        practice: &Practice,
        c: &mut Controller,
        early_notice: &'static str,
    ) {
        match c.state.phase {
            Phase::Permissions => {
                practice.cancel(early_notice);
                practice.apply_cancellation(c);
            }
            Phase::Recording => c.stop(),
            _ => {}
        }
    }

    fn release_first_run_practice(&self) {
        let Some(panel) = self.ivars().first_run.get() else {
            return;
        };
        self.with_controller(|c| {
            self.sync_first_run_practice(c);
            if panel
                .practice
                .exercise
                .get()
                .is_some_and(|e| e.mode == ShortcutMode::Hold)
            {
                Self::stop_first_run_practice(&panel.practice, c, RELEASED_EARLY);
            }
        });
        panel.updated.set(None);
        self.refresh();
    }

    pub(in crate::app) fn cancel_first_run_practice_by_button(&self, sender: &NSButton) {
        if let Some(panel) = self.ivars().first_run.get().filter(|panel| {
            std::ptr::eq(&*panel.practice.cancel, sender) && panel.practice_focused(self)
        }) {
            self.first_run_practice_lost_focus("已取消练习。");
            panel.window.makeFirstResponder(Some(&panel.trial_text));
            self.refresh();
        }
    }

    pub(in crate::app) fn first_run_practice_focus_gained(
        &self,
        notification: Option<&NSNotification>,
    ) {
        if let Some(panel) = self.ivars().first_run.get().filter(|panel| {
            notification.is_none_or(|n| panel.is_own_window(n))
                && panel.practice_has_key_focus(self)
        }) {
            panel.practice.button.resume_keys();
        }
    }

    pub(in crate::app) fn first_run_window_did_resign_key(&self, notification: &NSNotification) {
        if self
            .ivars()
            .first_run
            .get()
            .is_some_and(|panel| panel.is_own_window(notification))
        {
            self.first_run_practice_lost_focus(LOST_FOCUS);
        }
    }

    pub(in crate::app) fn first_run_app_did_resign_active(&self) {
        self.first_run_practice_lost_focus(LOST_FOCUS);
    }

    pub(super) fn first_run_practice_lost_focus(&self, notice: &'static str) {
        if let Some(panel) = self.ivars().first_run.get() {
            panel.practice.button.suspend_keys();
            self.cancel_first_run_practice(notice);
        }
    }

    pub(in crate::app) fn cancel_first_run_practice(&self, notice: &'static str) {
        if let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|panel| panel.practice.is_running())
        {
            panel.practice.cancel(notice);
            self.with_controller(|c| panel.practice.apply_cancellation(c));
            panel.updated.set(None);
        }
    }

    pub(in crate::app) fn sync_first_run_practice(&self, c: &mut Controller) {
        let Some(panel) = self.ivars().first_run.get() else {
            return;
        };
        let practice = &panel.practice;
        practice.apply_cancellation(c);
        panel.checks.sync(c);
        let Some(exercise) = practice.exercise.get() else {
            return;
        };
        if c.state.generation() != exercise.generation || c.first_run_trial().is_none() {
            practice.finish("练习已结束。");
        } else if c.state.can_start() {
            practice.finish(match c.state.phase {
                Phase::Ready
                    if c.first_run_trial()
                        .is_some_and(|text| !text.trim().is_empty()) =>
                {
                    "练习完成。"
                }
                Phase::Ready => "练习结束，未识别到语音。",
                _ => "练习失败，请查看下方原因。",
            });
        } else if !panel.practice_focused(self) {
            practice.button.suspend_keys();
            practice.cancel(LOST_FOCUS);
            practice.apply_cancellation(c);
        } else {
            return;
        }
        panel.updated.set(None);
    }
}
