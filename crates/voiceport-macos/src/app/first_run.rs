//! Read-only readiness plus explicit repairs and an AppKit-owned input check.
use super::*;
use crate::{
    audio::Recorder,
    local_models::{CHATGPT, SessionSource},
};
use objc2_foundation::NSURL;
use std::{
    path::Path,
    time::{Duration, Instant},
};
use voiceport_control::{
    FirstRunCheck, Response,
    readiness::{self, Hotkey, Permission},
};

mod field;
mod operations;
mod practice;

use practice::Practice;

const CHECKS_HEIGHT: f64 = 500.;
const LOCAL_HEIGHT: f64 = 170.;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum LoginFile {
    Present,
    Missing,
    Unusable,
    Unknown,
}

impl LoginFile {
    fn read(path: Option<&Path>) -> Self {
        match path.map(std::fs::metadata) {
            Some(Ok(info))
                if info.is_file()
                    && (1..=voiceport_core::auth::MAXIMUM_AUTH_BYTES).contains(&info.len()) =>
            {
                Self::Present
            }
            Some(Ok(_)) => Self::Unusable,
            Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            _ => Self::Unknown,
        }
    }
}

fn selected_local(c: &Controller) -> bool {
    c.catalog.snapshot(&c.source_id).is_ok_and(|s| s.is_local())
        || crate::model_library::ALL_MODELS
            .iter()
            .any(|m| m.id == c.source_id)
}

#[derive(Clone, Copy)]
pub(super) enum PermissionCheck {
    Microphone,
    Speech,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrialAction {
    Wait(&'static str),
    Microphone,
    Models(&'static str),
    Start,
    Stop,
}

fn trial_action(c: &Controller, microphone: &str, unlocked: bool) -> TrialAction {
    use TrialAction::*;
    if !selected_local(c) {
        return Wait("");
    }
    if c.first_run_trial().is_some() && !c.state.can_start() {
        return if c.state.phase == Phase::Recording {
            Stop
        } else {
            Wait("")
        };
    }
    if !unlocked || c.busy() || c.audio_input_busy() {
        return Wait("请先结束当前操作。");
    }
    if c.discovering() {
        return Wait("正在检查当前来源…");
    }
    match microphone {
        "authorized" => {}
        "notDetermined" | "denied" => return Microphone,
        _ => return Wait("麦克风授权当前不可用。"),
    }
    match c.catalog.snapshot(&c.source_id) {
        Ok(SessionSource::Local(model)) if !model.kind.supports_language(&c.language) => {
            Models("当前模型不支持所选语言。")
        }
        Ok(SessionSource::Local(_)) => Start,
        Ok(_) => Wait(""),
        Err(_) => Models("当前来源不可用，请检查已安装的模型与引擎。"),
    }
}

pub(super) fn selection_source(
    c: &Controller,
    unlocked: bool,
) -> Result<SessionSource, &'static str> {
    if !selected_local(c) {
        return Err("请先选择可用的本机语音模型。");
    }
    if c.first_run_trial().is_some() || c.has_retained_recording() {
        return Err("请先结束试用或处理保留的录音。");
    }
    match trial_action(c, c.capture_permission_status().0, unlocked) {
        TrialAction::Start => validated_local_source(c),
        TrialAction::Microphone => Err("请先在自检中允许使用麦克风。"),
        TrialAction::Wait("") => Err("请先选择可用的本机语音模型。"),
        TrialAction::Wait(message) | TrialAction::Models(message) => Err(message),
        TrialAction::Stop => Err("请先结束当前录音。"),
    }
}

fn start_trial(c: &mut Controller) -> Result<(), &'static str> {
    c.close_first_run_trial();
    c.start_first_run_trial(validated_local_source(c)?);
    Ok(())
}

fn validated_local_source(c: &Controller) -> Result<SessionSource, &'static str> {
    let Ok(SessionSource::Local(model)) = c.catalog.snapshot(&c.source_id) else {
        return Err("当前来源不可用。");
    };
    if model.validate().is_err() {
        return Err("本机模型不可用，请检查已安装的模型与引擎。");
    }
    Ok(SessionSource::Local(model))
}

pub(super) struct Panel {
    window: Retained<NSWindow>,
    source: Retained<NSTextField>,
    guidance: Retained<NSTextField>,
    source_settings: Retained<NSButton>,
    local_tools: Retained<NSView>,
    trial: Retained<NSButton>,
    trial_text: Retained<NSTextView>,
    trial_action: Cell<TrialAction>,
    practice: Practice,
    microphone: Retained<NSTextField>,
    speech: Retained<NSTextField>,
    accessibility: Retained<NSTextField>,
    shortcut: Retained<NSTextField>,
    repair_microphone: Retained<NSButton>,
    repair_speech: Retained<NSButton>,
    repair_accessibility: Retained<NSButton>,
    repair_shortcut: Retained<NSButton>,
    transcribe_only: Retained<NSButton>,
    field: Retained<NSTextView>,
    result: Retained<NSTextField>,
    updated: Cell<Option<Instant>>,
    input_check: Cell<Option<Result<(), &'static str>>>,
    checks: operations::Checks,
}

impl Panel {
    fn new(delegate: &Delegate) -> Self {
        let mtm = delegate.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0., 0., 560., CHECKS_HEIGHT),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        let name = voiceport_core::test_build::application_name();
        window.setTitle(&NSString::from_str(&format!("{name} · 首次使用与自检")));
        let content = window.contentView().expect("first-run content view");
        let view = NSView::initWithFrame(NSView::alloc(mtm), content.bounds());
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        content.addSubview(&view);
        window.setDelegate(Some(ProtocolObject::from_ref(delegate)));
        let heading = delegate.label(&view, "听写就绪检查", rect(24., 454., 512., 28.), 21.);
        heading.setFont(Some(&NSFont::systemFontOfSize_weight(21., unsafe {
            NSFontWeightSemibold
        })));
        let source = delegate.label(&view, "", rect(24., 414., 350., 34.), 15.);
        let guidance = delegate.label(&view, "", rect(24., 382., 512., 34.), 12.);
        let source_settings = delegate.button(
            &view,
            "来源设置…",
            sel!(firstRunSourceSettings:),
            399.,
            420.,
            123.,
        );
        source_settings.setHidden(true);
        let local_tools =
            NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 560., LOCAL_HEIGHT));
        local_tools.setHidden(true);
        content.addSubview(&local_tools);
        delegate.surface(&local_tools, rect(24., 15., 512., 146.));
        delegate.label(
            &local_tools,
            "可选 · 本机试用",
            rect(38., 129., 307., 21.),
            15.,
        );
        let trial = delegate.button(
            &local_tools,
            "试一次仅转写",
            sel!(firstRunTrial:),
            369.,
            122.,
            153.,
        );
        trial.setEnabled(false);
        let practice = Practice::new(delegate, &local_tools);
        let scroll = NSTextView::scrollableTextView(mtm);
        scroll.setFrame(rect(38., 27., 315., 47.));
        scroll.setBorderType(NSBorderType::BezelBorder);
        let trial_text = scroll
            .documentView()
            .unwrap()
            .downcast::<NSTextView>()
            .unwrap();
        trial_text.setEditable(false);
        trial_text.setSelectable(true);
        trial_text.setAccessibilityLabel(Some(ns_string!("仅转写试用结果")));
        local_tools.addSubview(&scroll);
        delegate.surface(&view, rect(24., 191., 512., 188.));
        let row = |title, y, selector| {
            delegate.label(&view, title, rect(38., y + 12., 323., 20.), 13.);
            let status = delegate.caption(&view, "", rect(38., y - 4., 348., 18.));
            let repair = delegate.button(&view, "设置…", selector, 399., y, 123.);
            (status, repair)
        };
        let (microphone, repair_microphone) =
            row("麦克风 · 听写必需", 342., sel!(firstRunMicrophone:));
        let (accessibility, repair_accessibility) = row(
            "辅助功能 · 自动输入需要",
            298.,
            sel!(firstRunAccessibility:),
        );
        let (speech, repair_speech) = row("系统语音识别 · 可选预览", 254., sel!(firstRunSpeech:));
        let (shortcut, repair_shortcut) = row("全局快捷键", 210., sel!(firstRunShortcut:));
        repair_shortcut.setTitle(ns_string!("快捷键设置…"));
        repair_accessibility.setTitle(ns_string!("前往授权…"));

        delegate.label(&view, "原位输入自检", rect(24., 158., 512., 22.), 15.);
        delegate.caption(
            &view,
            "固定样例写入下方测试框。此项检查应用内投递，外部应用兼容性需另测。",
            rect(24., 134., 512., 23.),
        );
        let field = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(24., 82., 340., 48.));
        configure_field(&field);
        field.setAccessibilityLabel(Some(ns_string!("原位输入专用测试框")));
        field.setAccessibilityIdentifier(Some(ns_string!("voiceport.first-run.fixture")));
        view.addSubview(&field);
        let run_check = delegate.button(
            &view,
            "运行输入自检",
            sel!(runFirstRunCheck:),
            380.,
            89.,
            156.,
        );
        let result = delegate.caption(&view, "起始光标在 A 与 B 之间。", rect(24., 53., 512., 26.));
        result.setAccessibilityIdentifier(Some(ns_string!("voiceport.first-run.result")));
        let transcribe_only = delegate.button(
            &view,
            "改为仅转写",
            sel!(firstRunTranscribeOnly:),
            24.,
            13.,
            132.,
        );
        let close = delegate.button(&view, "完成", sel!(closeFirstRunChecks:), 428., 13., 108.);
        close.setKeyEquivalent(ns_string!("\u{1b}"));
        let key_views: [&NSView; 13] = [
            &source_settings,
            &repair_microphone,
            &repair_accessibility,
            &repair_speech,
            &repair_shortcut,
            &field,
            &run_check,
            &transcribe_only,
            &close,
            &trial,
            &practice.button,
            &practice.cancel,
            &trial_text,
        ];
        window.setAutorecalculatesKeyViewLoop(false);
        for (view, next) in key_views.iter().zip(key_views.iter().cycle().skip(1)) {
            unsafe {
                view.setNextKeyView(Some(next));
            }
        }
        window.setInitialFirstResponder(Some(&field));
        window.center();
        Self {
            window,
            source,
            guidance,
            source_settings,
            local_tools,
            trial,
            trial_text,
            trial_action: Cell::new(TrialAction::Wait("")),
            practice,
            microphone,
            speech,
            accessibility,
            shortcut,
            repair_microphone,
            repair_speech,
            repair_accessibility,
            repair_shortcut,
            transcribe_only,
            field,
            result,
            updated: Cell::new(None),
            input_check: Cell::new(None),
            checks: operations::Checks::default(),
        }
    }

    fn render(
        &self,
        readiness: readiness::Readiness,
        automatic: bool,
        uses_speech: bool,
        chord: &str,
        can_repair: bool,
    ) {
        set_label(&self.microphone, permission_label(readiness.microphone));
        let speech = if uses_speech {
            format!(
                "{} · ChatGPT 设备端预览",
                permission_label(readiness.speech)
            )
        } else {
            "当前来源不使用此权限".into()
        };
        set_label(&self.speech, &speech);
        let input_mode = if automatic {
            "自动输入已开启"
        } else {
            "仅转写"
        };
        set_label(
            &self.accessibility,
            &format!(
                "{} · {input_mode}",
                permission_label(readiness.accessibility)
            ),
        );
        set_label(
            &self.shortcut,
            &format!("{chord} · {}", hotkey_label(readiness.hotkey)),
        );
        render_permission_button(
            &self.repair_microphone,
            readiness.microphone,
            true,
            can_repair,
        );
        render_permission_button(
            &self.repair_speech,
            readiness.speech,
            uses_speech,
            can_repair,
        );
        self.repair_accessibility
            .setHidden(!automatic || readiness.accessibility != Permission::Denied);
        self.repair_accessibility.setEnabled(can_repair);
        self.repair_shortcut
            .setHidden(readiness.hotkey == Hotkey::Registered);
        self.repair_shortcut
            .setEnabled(can_repair && readiness.hotkey != Hotkey::Suspended);
        self.transcribe_only
            .setHidden(!automatic || readiness.accessibility != Permission::Denied);
        self.transcribe_only.setEnabled(can_repair);
        self.source_settings.setEnabled(can_repair);
    }

    fn render_source(&self, c: &Controller, readiness: &readiness::Readiness, login: LoginFile) {
        let source = quick_panel::selected_title(c);
        set_label(
            &self.source,
            &format!(
                "当前来源 · {}",
                if source.is_empty() {
                    "未选择"
                } else {
                    source
                }
            ),
        );
        let selected = c.catalog.snapshot(&c.source_id);
        let source_settings = selected.is_err() && !selected_local(c) && !c.discovering();
        self.source_settings.setHidden(!source_settings);
        let next = if c.busy() || c.audio_input_busy() {
            "请先结束当前操作。"
        } else if readiness.microphone != Permission::Granted
            || (c.automatic && readiness.accessibility != Permission::Granted)
        {
            "请处理下方必需权限。"
        } else if readiness.hotkey == Hotkey::Registered {
            "可开始普通听写。回到要听写的应用，使用下方快捷键。"
        } else {
            "可从菜单栏开始普通听写。快捷键状态见下方。"
        };
        let guidance = match selected {
            Ok(SessionSource::ChatGpt) => match login {
                LoginFile::Present => format!("已找到 Codex 登录文件，听写时验证登录。\n{next}"),
                LoginFile::Missing => {
                    "缺少 ChatGPT 登录文件。请在终端运行 codex login，使用 ChatGPT 文件登录。"
                        .into()
                }
                LoginFile::Unusable => {
                    "ChatGPT 登录文件不可用。请在终端运行 codex login，使用 ChatGPT 文件登录。"
                        .into()
                }
                LoginFile::Unknown => {
                    "无法确认 ChatGPT 登录文件状态。请检查 Codex 的文件登录配置。".into()
                }
            },
            _ if c.discovering() => "正在检查当前来源…".into(),
            Err(_) if c.source_id.is_empty() => "请在来源设置中选择转写来源。".into(),
            Err(error) => error,
            Ok(SessionSource::Local(model)) if !model.kind.supports_language(&c.language) => {
                "当前本机模型不支持所选语言。请调整识别语言或选用其他模型。".into()
            }
            Ok(_) => next.into(),
        };
        set_label(&self.guidance, &guidance);
    }

    fn render_trial(&self, c: &Controller, microphone: &str, unlocked: bool) {
        use TrialAction::*;
        let local = selected_local(c);
        if local == self.local_tools.isHidden() {
            let delta = if local { LOCAL_HEIGHT } else { -LOCAL_HEIGHT };
            let mut frame = self.window.frame();
            frame.origin.y -= delta;
            frame.size.height += delta;
            let visible = self.window.isVisible();
            if visible && let Some(screen) = self.window.screen() {
                let available = screen.visibleFrame();
                frame.origin.y = frame
                    .origin
                    .y
                    .max(available.origin.y)
                    .min(available.max().y - frame.size.height);
            }
            self.window.setFrame_display(frame, visible);
            self.local_tools.setHidden(!local);
        }
        if !local {
            self.trial_action.set(Wait(""));
            self.trial.setEnabled(false);
            self.practice.button.setEnabled(false);
            return;
        }
        if self.practice.is_running() {
            return;
        }
        let action = trial_action(c, microphone, unlocked);
        self.trial_action.set(action);
        let (title, guidance) = match action {
            Wait(reason) => ("试一次仅转写", reason),
            Microphone => ("准备麦克风权限…", "完成授权后回到此窗口。"),
            Models(reason) => ("打开语音模型…", reason),
            Start => (
                "试一次仅转写",
                "点击开始，在说完后点「停止并转写」。结果只保留在此窗口。",
            ),
            Stop => ("停止并转写", "正在录音，说完后点击停止。"),
        };
        if self.trial.title().to_string() != title {
            self.trial.setTitle(&NSString::from_str(title));
        }
        self.trial.setEnabled(!matches!(action, Wait(_)));
        let text = match (action, c.first_run_trial()) {
            (Start | Wait(_), Some(text)) if !text.trim().is_empty() => text,
            (Start | Wait(""), Some(_)) => &c.message,
            _ => guidance,
        };
        self.set_trial_text(text);
    }

    fn set_trial_text(&self, text: &str) {
        if self.trial_text.string().to_string() != text {
            self.trial_text.setString(&NSString::from_str(text));
        }
    }

    fn check_input(&self) -> Result<(), &'static str> {
        let result = field::check(&self.field);
        self.input_check.set(Some(result));
        let message = match result {
            Ok(()) => "通过 · 样例插入 A 与 B 之间，仅写入一次。模拟光标移动时已停止。".into(),
            Err(reason) => format!("自检未通过 · {reason}"),
        };
        set_label(&self.result, &message);
        result
    }
}

impl Delegate {
    pub(super) fn show_first_run_if_new(&self, seen: bool) {
        if !seen && !self.ivars().show_models_on_launch.get() {
            self.show_first_run_checks();
        }
    }

    pub(super) fn open_first_run_setting(&self, picker: &OnceCell<Retained<NSPopUpButton>>) {
        self.show_workbench_page(workbench::Page::Settings);
        if let (Some(window), Some(picker)) = (self.ivars().window.get(), picker.get()) {
            window.makeFirstResponder(Some(picker));
            preferences::reveal_focused_control(picker);
        }
        self.close_first_run_checks();
    }

    pub(super) fn show_first_run_checks(&self) {
        self.close_quick_panel();
        let panel = self.ivars().first_run.get_or_init(|| Panel::new(self));
        panel.updated.set(None);
        #[cfg(debug_assertions)]
        if NSApplication::sharedApplication(self.mtm()).activationPolicy()
            == NSApplicationActivationPolicy::Prohibited
        {
            return;
        }
        panel.window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        NSUserDefaults::standardUserDefaults()
            .setBool_forKey(true, ns_string!("didShowFirstRunChecks"));
        self.refresh();
    }

    pub(super) fn close_first_run_checks(&self) {
        if let Some(panel) = self.ivars().first_run.get() {
            panel.window.close();
        }
    }

    pub(super) fn first_run_window_will_close(&self, notification: &NSNotification) -> bool {
        let Some(panel) = self.ivars().first_run.get() else {
            return false;
        };
        if !panel.is_own_window(notification) {
            return false;
        }
        self.with_controller(|c| panel.checks.cancel(c));
        self.first_run_practice_lost_focus("");
        panel.practice.notice.set(None);
        if self.ivars().selection.borrow().is_none() {
            self.with_controller(Controller::close_first_run_trial);
        }
        panel.set_trial_text("");
        true
    }

    pub(super) fn run_first_run_trial(&self, sender: &NSButton) {
        if self.ivars().selection.borrow().is_some() {
            return;
        }
        let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|p| std::ptr::eq(&*p.trial, sender))
        else {
            return;
        };
        let unlocked = self.trial_unlocked();
        if panel.practice.is_running() {
            return;
        }
        panel.practice.notice.set(None);
        let mut repair = None;
        self.with_controller(|c| {
            let action = trial_action(c, c.capture_permission_status().0, unlocked);
            if action != panel.trial_action.get() {
                return;
            }
            match action {
                TrialAction::Wait(_) => {}
                TrialAction::Stop => c.stop(),
                TrialAction::Start => {
                    if !panel.checks.allow_native_start(
                        c,
                        FirstRunCheck::Trial,
                        self.ivars().shortcut_mode.get(),
                    ) {
                        return;
                    }
                    if let Err(reason) = start_trial(c) {
                        repair = Some(TrialAction::Models(reason));
                    }
                    panel.checks.native_started(c, FirstRunCheck::Trial);
                }
                _ => {
                    c.close_first_run_trial();
                    repair = Some(action);
                }
            }
        });
        match repair {
            Some(TrialAction::Microphone) => {
                self.prepare_permission_check(PermissionCheck::Microphone)
            }
            Some(TrialAction::Models(_)) => self.manage_models_action(sel!(manageModels:), None),
            _ => {}
        }
        panel.updated.set(None);
        self.refresh();
    }

    pub(super) fn run_first_run_check(&self) {
        let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|panel| panel.window.isVisible())
        else {
            return;
        };
        panel.window.makeFirstResponder(Some(&panel.field));
        let _ = panel.check_input();
    }

    fn first_run_readiness(
        &self,
        c: &Controller,
        microphone: &str,
        speech: &str,
        trusted: bool,
    ) -> readiness::Readiness {
        let bundle = NSBundle::mainBundle().bundlePath().to_string();
        let pid = std::process::id();
        let status = Response::ok(serde_json::json!({
            "bundle_path": bundle, "pid": pid, "source": c.source_id,
            "permissions": {"microphone": microphone, "speech": speech, "accessibility": trusted},
            "hotkey": {"registration": self.hotkey_registration()},
            "input": {"automatic": c.automatic},
        }));
        readiness::assess(Path::new(&bundle), Some(pid), &status)
    }

    pub(super) fn first_run_snapshot(&self, c: &Controller) -> Response {
        use serde_json::json;
        let (microphone, speech) = c.capture_permission_status();
        let panel = self.ivars().first_run.get();
        let trial = c
            .first_run_trial()
            .filter(|_| self.ivars().selection.borrow().is_none());
        let login = (c.source_id == CHATGPT)
            .then(|| LoginFile::read(voiceport_core::auth::default_path().ok().as_deref()));
        Response::ok(json!({
            "pid": std::process::id(), "source": c.source_id,
            "source_configured": c.catalog.snapshot(&c.source_id).is_ok(), "login_file_metadata": login,
            "readiness": self.first_run_readiness(c, microphone, speech, c.accessibility_trusted()),
            "checks": {
                "trial": panel.and_then(|panel| panel.checks.snapshot(c, FirstRunCheck::Trial, None)),
                "practice": panel.and_then(|panel| panel.checks.snapshot(c, FirstRunCheck::Practice, None)),
            },
            "native_input": panel.and_then(|panel| panel.input_check.get()).map(|result| match result {
                Ok(()) => json!({"state": "passed"}),
                Err(reason) => json!({"state": "failed", "reason": reason}),
            }),
            "trial": {"local_source_selected": selected_local(c),
                "state": trial.map(|_| control::phase(c.state.phase)),
                "text_available": trial.is_some_and(|text| !text.trim().is_empty())},
            "practice": {"running": panel.is_some_and(|panel| panel.practice.is_running()),
                "notice": panel.and_then(|panel| panel.practice.notice.get())},
        }))
    }

    pub(super) fn check_isolated_input(&self) -> Response {
        let field =
            NSTextView::initWithFrame(NSTextView::alloc(self.mtm()), rect(0., 0., 300., 48.));
        let (mut response, state) = match field::check(&field) {
            Ok(()) => (Response::ok(serde_json::Value::Null), "passed"),
            Err(reason) => (Response::error("input_self_check_failed", reason), "failed"),
        };
        response.data = serde_json::json!({"scope": "isolated_app_text_view", "state": state});
        response
    }

    pub(super) fn refresh_first_run(&self, c: &Controller, trusted: bool) {
        let Some(panel) = self
            .ivars()
            .first_run
            .get()
            .filter(|panel| panel.window.isVisible())
        else {
            return;
        };
        let now = Instant::now();
        if panel
            .updated
            .get()
            .is_some_and(|previous| now.duration_since(previous) < Duration::from_millis(500))
        {
            return;
        }
        panel.updated.set(Some(now));
        let (microphone, speech) = c.capture_permission_status();
        let readiness = self.first_run_readiness(c, microphone, speech, trusted);
        let login = if c.source_id == CHATGPT {
            LoginFile::read(voiceport_core::auth::default_path().ok().as_deref())
        } else {
            LoginFile::Unknown
        };
        panel.render_source(c, &readiness, login);
        panel.render(
            readiness,
            c.automatic,
            c.uses_system_speech(),
            &self.ivars().shortcut_binding.get().label(),
            self.can_prepare_permissions() && !c.busy(),
        );
        let unlocked = self.trial_unlocked();
        if self.ivars().selection.borrow().is_some() {
            panel.trial.setEnabled(false);
            panel
                .trial_text
                .setString(ns_string!("请先结束选区语音替换。"));
            panel.practice.button.setEnabled(false);
            return;
        }
        panel.render_trial(c, microphone, unlocked);
        if !panel.local_tools.isHidden() {
            panel.render_practice(self, c, microphone, unlocked);
        }
    }

    pub(super) fn trial_unlocked(&self) -> bool {
        self.can_prepare_permissions() && !self.ivars().control.borrow().preparing()
    }

    pub(super) fn can_prepare_permissions(&self) -> bool {
        !self.ivars().quitting.get()
            && self.ivars().permission_rx.borrow().is_none()
            && self.ivars().pending_hotkey.borrow().is_none()
            && !self.settings_locked()
    }

    pub(super) fn prepare_permission_check(&self, check: PermissionCheck) {
        if !self.can_prepare_permissions() {
            return;
        }
        let Ok(slot) = self.ivars().controller.try_borrow() else {
            return;
        };
        let Some(c) = slot.as_ref().filter(|c| !c.busy()) else {
            return;
        };
        let use_speech = c.uses_system_speech();
        let (status, pane, message) = match check {
            PermissionCheck::Microphone => (
                Recorder::permission_status().0,
                "Privacy_Microphone",
                "正在准备麦克风权限；不会开始录音。",
            ),
            PermissionCheck::Speech if use_speech => (
                Recorder::permission_status().1,
                "Privacy_SpeechRecognition",
                "正在准备预览权限；不会开始录音。",
            ),
            PermissionCheck::Speech => return,
        };
        drop(slot);
        if status == "denied" {
            let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            return;
        }
        if status != "notDetermined" {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        *self.ivars().permission_rx.borrow_mut() = Some(receiver);
        self.with_controller(|c| c.message = message.into());
        self.refresh();
        match check {
            PermissionCheck::Speech => Recorder::request_speech_preview(sender),
            PermissionCheck::Microphone => {
                Recorder::request_permissions_for_source(0, sender, false)
            }
        }
    }

    pub(super) fn request_first_run_accessibility(&self) {
        let can_request = self.can_prepare_permissions()
            && self
                .ivars()
                .controller
                .try_borrow()
                .is_ok_and(|slot| slot.as_ref().is_some_and(|c| !c.busy() && c.automatic));
        if can_request && !Delivery::trusted() {
            Delivery::request_accessibility();
        }
    }

    pub(super) fn transcribe_only_from_first_run(&self) {
        if !self.can_prepare_permissions() {
            return;
        }
        self.with_controller(|c| {
            if !c.busy() && c.automatic {
                c.automatic = false;
                NSUserDefaults::standardUserDefaults()
                    .setBool_forKey(false, ns_string!("automaticPaste"));
            }
        });
        if let Some(panel) = self.ivars().first_run.get() {
            panel.updated.set(None);
        }
        self.refresh();
    }
}

fn configure_field(field: &NSTextView) {
    field.setEditable(false);
    field.setSelectable(true);
    field.setRichText(false);
    field.setDrawsBackground(true);
    field.setBackgroundColor(&NSColor::textBackgroundColor());
    field.setTextColor(Some(&NSColor::textColor()));
    field.setFont(Some(&NSFont::systemFontOfSize(17.)));
    field.setTextContainerInset(NSSize::new(8., 12.));
    field::reset(field);
}

fn set_label(label: &NSTextField, text: &str) {
    if label.stringValue().to_string() != text {
        label.setStringValue(&NSString::from_str(text));
    }
}

pub(super) fn next_capture_permission(c: &Controller) -> Option<(PermissionCheck, &'static str)> {
    let (microphone, speech) = c.capture_permission_status();
    match (microphone, speech, c.uses_system_speech()) {
        ("notDetermined", _, _) => Some((PermissionCheck::Microphone, "授权麦克风…")),
        ("denied", _, _) => Some((PermissionCheck::Microphone, "麦克风系统设置…")),
        (_, "notDetermined", true) => Some((PermissionCheck::Speech, "授权语音预览…")),
        (_, "denied", true) => Some((PermissionCheck::Speech, "语音预览系统设置…")),
        _ => None,
    }
}

pub(super) fn capture_permission_label(status: &str) -> &'static str {
    permission_label(match status {
        "authorized" => Permission::Granted,
        "denied" => Permission::Denied,
        "restricted" => Permission::Restricted,
        "notDetermined" => Permission::NotDetermined,
        "unavailable" => Permission::Unavailable,
        _ => Permission::Unknown,
    })
}

fn permission_label(status: Permission) -> &'static str {
    match status {
        Permission::Granted => "已授权",
        Permission::Denied => "已拒绝或未授权",
        Permission::Restricted => "受系统限制",
        Permission::NotDetermined => "尚未询问",
        Permission::Unavailable => "系统接口不可用",
        Permission::Unknown => "状态未知",
    }
}

fn hotkey_label(status: Hotkey) -> &'static str {
    match status {
        Hotkey::Registered => "已注册",
        Hotkey::Conflict => "注册冲突 · 已被占用",
        Hotkey::RegistrationFailed => "注册失败",
        Hotkey::Suspended => "编辑中 · 已暂停",
        Hotkey::Unknown => "注册状态未知",
    }
}

fn can_request_or_open(status: Permission) -> bool {
    matches!(status, Permission::NotDetermined | Permission::Denied)
}

fn render_permission_button(button: &NSButton, status: Permission, relevant: bool, enabled: bool) {
    button.setHidden(!relevant || !can_request_or_open(status));
    button.setEnabled(enabled);
    let title = if status == Permission::NotDetermined {
        "请求授权…"
    } else {
        "系统设置…"
    };
    if button.title().to_string() != title {
        button.setTitle(&NSString::from_str(title));
    }
}

/// Run offline assertions against the same AppKit panel without ordering it front.
#[doc(hidden)]
pub fn first_run_field_fixture() -> Result<(), &'static str> {
    let mtm = MainThreadMarker::new().ok_or("first-run fixture requires the main thread")?;
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    assert_eq!(
        NSApplication::sharedApplication(mtm).activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    #[cfg(debug_assertions)]
    source_fixture(mtm);
    let delegate = Delegate::new(mtm);
    let panel = Panel::new(&delegate);
    assert!(!panel.window.isVisible());
    let readiness = |microphone, speech, accessibility, hotkey| readiness::Readiness {
        instance: readiness::Instance::Matched,
        microphone,
        speech,
        accessibility,
        hotkey,
        next_steps: Vec::new(),
    };
    panel.render(
        readiness(
            Permission::NotDetermined,
            Permission::Denied,
            Permission::Denied,
            Hotkey::Conflict,
        ),
        true,
        true,
        "⌃⌥空格",
        true,
    );
    assert_eq!(panel.microphone.stringValue().to_string(), "尚未询问");
    assert_eq!(panel.repair_microphone.title().to_string(), "请求授权…");
    assert_eq!(panel.repair_speech.title().to_string(), "系统设置…");
    assert!(panel.speech.stringValue().to_string().contains("ChatGPT"));
    assert!(
        panel
            .shortcut
            .stringValue()
            .to_string()
            .contains("注册冲突")
    );
    for action in [
        &panel.repair_microphone,
        &panel.repair_speech,
        &panel.repair_accessibility,
        &panel.repair_shortcut,
        &panel.transcribe_only,
    ] {
        assert!(!action.isHidden() && action.isEnabled());
    }
    panel.render(
        readiness(
            Permission::Granted,
            Permission::Denied,
            Permission::Denied,
            Hotkey::Registered,
        ),
        false,
        false,
        "⌃⌥空格",
        true,
    );
    assert_eq!(panel.microphone.stringValue().to_string(), "已授权");
    assert!(
        panel
            .speech
            .stringValue()
            .to_string()
            .contains("当前来源不使用")
    );
    assert!(
        panel
            .accessibility
            .stringValue()
            .to_string()
            .contains("仅转写")
    );
    assert!(panel.shortcut.stringValue().to_string().contains("已注册"));
    for action in [
        &panel.repair_microphone,
        &panel.repair_speech,
        &panel.repair_accessibility,
        &panel.repair_shortcut,
        &panel.transcribe_only,
    ] {
        assert!(action.isHidden());
    }
    panel.check_input()?;
    panel.check_input()?;
    assert!(panel.result.stringValue().to_string().starts_with("通过"));
    assert!(!panel.window.isVisible());
    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    {
        trial_fixture(&delegate, panel, Phase::Recording);
        // Close each offscreen window once. A closed window is never reopened
        // or ordered front by this fixture.
        let delegate = Delegate::new(mtm);
        trial_fixture(&delegate, Panel::new(&delegate), Phase::Transcribing);
        println!(
            "first-run trial: readiness, PCM and stop, same- and cross-poll failures, close and stale reply passed"
        );
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn source_fixture(mtm: MainThreadMarker) {
    use crate::{
        audio::devices::fixture::Backend,
        storage::{NAMESPACE, Storage},
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let login_path = root.join("auth.json");
    let store = Storage::at(root.join(NAMESPACE));
    let backend = Backend::new(store);
    let delegate = Delegate::new(mtm);
    let mut controller = Controller::new();
    let asr = controller.install_audio_fixture(backend.clone());
    delegate.ivars().controller.replace(Some(controller));

    delegate.show_first_run_if_new(true);
    assert!(delegate.ivars().first_run.get().is_none());
    delegate.ivars().show_models_on_launch.set(true);
    delegate.show_first_run_if_new(false);
    assert!(delegate.ivars().first_run.get().is_none());
    delegate.ivars().show_models_on_launch.set(false);
    delegate.show_first_run_if_new(false);
    let panel = delegate
        .ivars()
        .first_run
        .get()
        .expect("clean first launch");
    let guidance = || panel.guidance.stringValue().to_string();
    let render = |microphone, accessibility, hotkey| {
        delegate.with_controller(|c| {
            let readiness = readiness::Readiness {
                instance: readiness::Instance::Matched,
                microphone,
                speech: Permission::NotDetermined,
                accessibility,
                hotkey,
                next_steps: Vec::new(),
            };
            panel.render_source(c, &readiness, LoginFile::read(Some(&login_path)));
            panel.render(
                readiness,
                c.automatic,
                c.uses_system_speech(),
                "⌃⌥空格",
                true,
            );
            panel.render_trial(c, c.capture_permission_status().0, true);
        });
    };
    render(
        Permission::NotDetermined,
        Permission::Denied,
        Hotkey::Registered,
    );
    assert_eq!(panel.source.stringValue().to_string(), "当前来源 · ChatGPT");
    assert!(guidance().contains("codex login"));
    assert!(!panel.repair_microphone.isHidden());
    assert!(!panel.repair_accessibility.isHidden());
    assert!(panel.source_settings.isHidden());
    assert!(panel.trial.isHiddenOrHasHiddenAncestor());
    assert!(panel.practice.button.isHiddenOrHasHiddenAncestor());
    unsafe { panel.trial.performClick(None) };
    assert!(!panel.window.isVisible());
    assert!(delegate.ivars().model_manager.borrow().is_none());
    assert!(delegate.ivars().permission_rx.borrow().is_none());
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    asr.assert_no_job();

    // The check uses metadata only, even when the file has no usable contents.
    std::fs::write(&login_path, "synthetic marker").unwrap();
    render(Permission::Granted, Permission::Denied, Hotkey::Conflict);
    assert!(guidance().contains("处理下方必需权限"));
    assert!(!panel.repair_accessibility.isHidden());
    assert!(!panel.repair_shortcut.isHidden());
    render(Permission::Granted, Permission::Granted, Hotkey::Registered);
    assert!(guidance().contains("可开始普通听写"));
    assert!(guidance().contains("听写时验证登录"));
    assert!(!panel.repair_speech.isHidden()); // Preview stays optional.
    for button in [
        &panel.repair_microphone,
        &panel.repair_accessibility,
        &panel.repair_shortcut,
    ] {
        assert!(button.isHidden());
    }
    assert!(panel.local_tools.isHidden());
    delegate.with_controller(|c| c.automatic = false);
    render(Permission::Granted, Permission::Denied, Hotkey::Conflict);
    assert!(guidance().contains("可从菜单栏开始普通听写"));
    assert!(panel.repair_accessibility.isHidden());
    let app = NSApplication::sharedApplication(mtm);
    let toggle =
        || assert!(unsafe { app.sendAction_to_from(sel!(toggle:), Some(&*delegate), None) });
    let until = |check: &dyn Fn(&Controller) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ready = false;
            delegate.with_controller(|c| {
                delegate.poll_dictation(c);
                ready = check(c);
                assert!(
                    ready || Instant::now() < deadline,
                    "ordinary dictation: {}",
                    c.message
                );
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    toggle();
    until(&|c| c.state.phase == Phase::Recording && c.capture_level().is_some());
    toggle();
    until(&|c| asr.complete(c.state.generation()));
    until(&|c| c.state.phase == Phase::Ready && !c.audio_input_busy());
    delegate.with_controller(|c| {
        assert_eq!(c.transcript, "Synthetic capture result");
        assert!(c.first_run_trial().is_none());
    });
    asr.assert_no_job();

    delegate.with_controller(|c| {
        c.source_id = "removed-configured-source".into();
        c.catalog = crate::local_models::Catalog::pending(&c.source_id);
    });
    render(Permission::Granted, Permission::Denied, Hotkey::Conflict);
    assert!(panel.local_tools.isHidden());
    assert!(!panel.source_settings.isHidden());
    assert!(panel.repair_speech.isHidden());
    // These are production controls and selectors. Prohibited keeps them offscreen.
    unsafe { panel.source_settings.performClick(None) };
    let iv = delegate.ivars();
    let window = iv.window.get().unwrap();
    assert!(!window.isVisible());
    let focused = |picker: &NSResponder| {
        window
            .firstResponder()
            .is_some_and(|responder| std::ptr::eq(&*responder, picker))
    };
    assert_eq!(
        iv.workbench.get().unwrap().selected_page(),
        Some(workbench::Page::Sources)
    );
    unsafe { panel.repair_shortcut.performClick(None) };
    assert!(focused(iv.shortcut.get().unwrap()));
    assert!(iv.model_manager.borrow().is_none());
    let checks = iv
        .settings_input_slots
        .get()
        .unwrap()
        .self_check
        .subviews()
        .objectAtIndex(0)
        .downcast::<NSButton>()
        .unwrap();
    unsafe { checks.performClick(None) };
    assert!(std::ptr::eq(iv.first_run.get().unwrap(), panel));
    assert!(iv.model_manager.borrow().is_none());
    println!(
        "first-run source: clean launch, ChatGPT login metadata and permissions, ordinary dictation and settings routes passed"
    );
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
fn trial_fixture(delegate: &Delegate, panel: Panel, close_phase: Phase) {
    use crate::{
        audio::devices::fixture::Backend,
        local_models::{self, Model, ModelKind},
        storage::{NAMESPACE, Storage},
    };
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let runtime = root.join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::write(runtime.join("package.json"), br#"{"version":"1.12.37"}"#).unwrap();
    for name in local_models::runtime_libraries("1.12.37").unwrap() {
        fs::write(runtime.join(name), [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]).unwrap();
    }
    for name in ["encoder.int8.onnx", "decoder.int8.onnx", "tokens.txt"] {
        fs::write(root.join(name), b"synthetic").unwrap();
    }
    let model = Model::discover(root.clone(), &runtime, ModelKind::Paraformer).unwrap();
    let store = Storage::at(root.join(NAMESPACE));
    let backend = Backend::new(store.clone());
    let mut c = Controller::new();
    let asr = c.install_audio_fixture(backend.clone());
    c.transcript = "Previous dictation".into();
    let render = |c: &Controller| panel.render_trial(c, c.capture_permission_status().0, true);
    let shown = || panel.trial_text.string().to_string();
    let compact = panel.window.frame();
    c.source_id = local_models::PARAFORMER.into();
    render(&c);
    assert!(!panel.local_tools.isHidden());
    assert_eq!(
        panel.window.frame().size.height,
        compact.size.height + LOCAL_HEIGHT
    );
    assert_eq!(panel.trial.title().to_string(), "打开语音模型…");
    assert!(shown().contains("来源不可用"));
    c.source_id = CHATGPT.into();
    render(&c);
    assert!(panel.local_tools.isHidden());
    assert_eq!(panel.window.frame(), compact);
    c.source_id = "synthetic-local".into();
    c.catalog
        .entries
        .push(local_models::local_entry(&c.source_id, model));
    c.language = "ja".into();
    render(&c);
    assert!(shown().contains("不支持所选语言"));
    c.language = "zh".into();
    render(&c);
    assert_eq!(panel.trial.title().to_string(), "试一次仅转写");
    delegate.ivars().first_run.set(panel).ok().unwrap();
    delegate.ivars().controller.replace(Some(c));
    let panel = delegate.ivars().first_run.get().unwrap();
    let render = || {
        delegate.with_controller(|c| panel.render_trial(c, c.capture_permission_status().0, true))
    };
    let click = || unsafe { panel.trial.performClick(None) };
    let shown = || panel.trial_text.string().to_string();
    let until = |phase, check: &dyn Fn(&Controller) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ready = false;
            delegate.with_controller(|c| {
                delegate.poll_dictation(c);
                ready = c.state.phase == phase && check(c);
                assert!(
                    ready || Instant::now() < deadline,
                    "trial did not reach {phase:?}: {:?}, {}",
                    c.state.phase,
                    c.message
                );
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    backend.set_authorized(false);
    click(); // A stale ready button must not start after permission is revoked.
    until(Phase::Idle, &|_| true);
    render();
    assert_eq!(panel.trial.title().to_string(), "准备麦克风权限…");
    render(); // Return without a grant: the same repair stays available.
    assert_eq!(panel.trial.title().to_string(), "准备麦克风权限…");
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    asr.assert_no_job();
    backend.set_authorized(true);
    let start = || {
        let attached = backend.counts().2;
        render();
        assert_eq!(panel.trial.title().to_string(), "试一次仅转写");
        click();
        until(Phase::Recording, &|c| c.capture_level().is_some());
        assert_eq!(backend.counts().2, attached + 1);
        render();
        assert_eq!(panel.trial.title().to_string(), "停止并转写");
        assert!(!shown().contains("Synthetic capture result"));
        let mut generation = 0;
        delegate.with_controller(|c| generation = c.state.generation());
        generation
    };
    let stop = || {
        click();
        until(Phase::Transcribing, &|c| !c.finalizing_capture());
    };
    let settled = |phase, result| {
        until(phase, &|c| !c.audio_input_busy());
        delegate.with_controller(|c| {
            assert_eq!(c.first_run_trial(), result);
            assert_eq!(c.transcript, "Previous dictation");
            assert!(c.automatic && !c.has_recent_dictations());
            assert!(c.gui_dictation_receipt().is_none() && !c.has_retained_recording());
            assert!(!c.state.retry_available);
        });
        asr.assert_no_job();
        let (_, _, attached, released) = backend.counts();
        assert_eq!(attached, released);
        let entries: Vec<_> = fs::read_dir(store.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["owner.json"]);
        assert!(store.path().join("owner.json").is_file());
    };
    for (outcome, expected) in [
        (Ok("Synthetic capture result"), "Synthetic capture result"),
        (Ok(""), "没有识别到语音。"),
        (Err("合成模型执行失败。"), "合成模型执行失败。 请重新试录。"),
    ] {
        let generation = start();
        stop();
        asr.take_live_local(generation, true);
        asr.send_result(generation, outcome);
        let phase = if outcome.is_ok() {
            Phase::Ready
        } else {
            Phase::Failed
        };
        settled(phase, Some(outcome.unwrap_or_default()));
        render();
        assert_eq!(shown(), expected);
    }
    use crate::{local_audio::TRIAL_RECEIVER_DISCONNECTED, local_runtime::TRANSCRIPTION_CANCELLED};
    let model_error = "合成识别器载入失败。";
    let overflow = "本地转写音频队列已满。";
    let disconnect_receiver = || {
        let generation = start();
        let (incoming, cancel) = asr.take_live_local(generation, false);
        drop(incoming);
        until(Phase::Stopping, &|_| cancel.is_cancelled());
        render();
        assert_eq!(shown(), "本地转写线程已断开。 请重新试录。");
        generation
    };
    for (outcome, expected) in [
        (Ok("Late result"), TRIAL_RECEIVER_DISCONNECTED),
        (Err(TRANSCRIPTION_CANCELLED), TRIAL_RECEIVER_DISCONNECTED),
        (Err(model_error), model_error),
    ] {
        let generation = disconnect_receiver();
        // The capture failure has already been polled, with no ASR completion queued.
        asr.send_result(generation, outcome);
        settled(Phase::Failed, Some(""));
        render();
        assert_eq!(shown(), format!("{expected} 请重新试录。"));
    }
    let generation = disconnect_receiver();
    delegate.with_controller(Controller::close_first_run_trial);
    asr.send_result(generation, Err(model_error));
    settled(Phase::Idle, None);
    delegate.with_controller(|c| assert_eq!(c.message, "听写已取消。"));

    for (audio_error, asr_error, expected) in [
        (TRIAL_RECEIVER_DISCONNECTED, model_error, model_error),
        (
            TRIAL_RECEIVER_DISCONNECTED,
            TRANSCRIPTION_CANCELLED,
            TRIAL_RECEIVER_DISCONNECTED,
        ),
        (overflow, model_error, overflow),
    ] {
        let generation = start();
        let (incoming, cancel) = asr.take_live_local(generation, false);
        delegate.with_controller(|c| c.emit_fixture_audio_failure(generation, audio_error));
        asr.send_result(generation, Err(asr_error));
        // Both queues contain their same-generation failure before the first poll.
        settled(Phase::Failed, Some(""));
        assert!(cancel.is_cancelled());
        drop(incoming);
        render();
        assert_eq!(shown(), format!("{expected} 请重新试录。"));
    }

    let generation = start();
    if close_phase == Phase::Transcribing {
        stop();
    }
    let (incoming, cancel) = asr.take_live_local(generation, close_phase == Phase::Transcribing);
    panel.window.close();
    assert_eq!(shown(), "", "closed during {close_phase:?}");
    assert!(cancel.is_cancelled(), "closed during {close_phase:?}");
    delegate.with_controller(|c| assert!(c.first_run_trial().is_none()));
    drop(incoming);
    asr.stale_reply(generation);
    settled(Phase::Idle, None);
    assert!(shown().is_empty());

    let next = start();
    stop();
    asr.take_live_local(next, true);
    asr.stale_reply(generation);
    until(Phase::Transcribing, &|c| c.first_run_trial() == Some(""));
    render();
    assert!(!shown().contains("Late result"));
    asr.send_result(next, Ok(""));
    settled(Phase::Ready, Some(""));

    if close_phase == Phase::Recording {
        delegate.with_controller(Controller::close_first_run_trial);
        selection::fixture(delegate, &asr, &until);
        let practice_delegate = Delegate::new(delegate.mtm());
        practice_delegate
            .ivars()
            .controller
            .replace(delegate.ivars().controller.take());
        practice_delegate
            .ivars()
            .first_run
            .set(Panel::new(&practice_delegate))
            .ok()
            .unwrap();
        practice::fixture(&practice_delegate, &backend, &asr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_rejects_external_source_before_recording() {
        let mut c = Controller::new();
        c.source_id = CHATGPT.into();
        let generation = c.state.generation();
        assert_eq!(
            selection_source(&c, true).err(),
            Some("请先选择可用的本机语音模型。")
        );
        assert_eq!(c.state.generation(), generation);
        assert_eq!(c.source_id, CHATGPT);
        assert!(c.first_run_trial().is_none());
    }

    #[test]
    fn first_run_distinguishes_conflict_from_other_registration_failures() {
        assert!(hotkey_label(Hotkey::Conflict).contains("冲突"));
        for status in [
            Hotkey::Registered,
            Hotkey::RegistrationFailed,
            Hotkey::Suspended,
            Hotkey::Unknown,
        ] {
            assert!(!hotkey_label(status).contains("冲突"));
        }
    }

    #[test]
    fn first_run_permission_repair_requires_a_requestable_or_denied_status() {
        assert!(can_request_or_open(Permission::NotDetermined));
        assert!(can_request_or_open(Permission::Denied));
        for status in [
            Permission::Granted,
            Permission::Restricted,
            Permission::Unavailable,
            Permission::Unknown,
        ] {
            assert!(!can_request_or_open(status));
        }
    }
}
