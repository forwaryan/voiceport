//! Menu actions may give VoicePort focus. Only return to the application and
//! input position observed before the status item presented the popover.
use super::*;
use crate::{
    delivery::{MenuControls, MenuFocus, MenuInput},
    input_target::{self, ApplicationTarget, StartRoute},
};
use std::rc::Rc;

struct Origin {
    app: Retained<NSRunningApplication>,
    target: ApplicationTarget,
    focus: Option<MenuFocus>,
}

impl Origin {
    fn capture(automatic: bool) -> Option<Self> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let target = crate::hotkey::application_target(&app)?;
        if target.pid == std::process::id() as i32 {
            return None;
        }
        let focus = automatic.then(|| MenuFocus::capture(target.pid)).flatten();
        Some(Self { app, target, focus })
    }

    fn route(&self, since: Instant) -> StartRoute {
        if self.app.isTerminated() {
            return StartRoute::Reject("target_exited");
        }
        let current = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .as_deref()
            .and_then(crate::hotkey::application_target);
        input_target::route(
            std::process::id() as i32,
            Some(&self.target),
            current.as_ref(),
            since.elapsed(),
        )
    }

    fn activate(&self, mtm: MainThreadMarker) -> bool {
        let app = NSApplication::sharedApplication(mtm);
        if app.respondsToSelector(sel!(yieldActivationToApplication:)) {
            app.yieldActivationToApplication(&self.app);
        }
        self.app
            .activateWithOptions(NSApplicationActivationOptions::empty())
    }
}

struct Recording {
    generation: u64,
    origin: Rc<Origin>,
    controls: MenuInput,
}

#[derive(PartialEq, Eq)]
struct StartSettings {
    source: crate::local_models::SessionSource,
    language: String,
    automatic: bool,
    microphone: Option<String>,
    application_rule: bool,
}

impl StartSettings {
    fn read(c: &Controller, readiness: &Readiness<'_>) -> Result<Option<Self>, String> {
        if readiness.action != Some(Action::Start) {
            return Ok(None);
        }
        let (source_id, language) = readiness
            .local_preset
            .map_or((&c.source_id, &c.language), |preset| {
                (&preset.source_id, &preset.language)
            });
        Ok(Some(Self {
            source: c.catalog.snapshot(source_id)?,
            language: language.clone(),
            automatic: c.automatic,
            microphone: c.microphone_uid.clone(),
            application_rule: readiness.local_preset.is_some(),
        }))
    }

    fn confirm(
        c: &Controller,
        readiness: &Readiness<'_>,
        shown: Option<Self>,
    ) -> Result<bool, String> {
        if matches!(readiness.action, Some(Action::Source | Action::AppRule)) {
            return Err(readiness
                .reason
                .as_deref()
                .unwrap_or(readiness.state)
                .to_owned());
        }
        let current = Self::read(c, readiness)?;
        Ok(shown.is_some() && shown == current)
    }
}

#[cfg(test)]
#[test]
fn gguf_idle_panel_and_stale_start_follow_removal_replacement_and_recovery() {
    let fixture = crate::local_runtime::gguf::fixture::Fixture::new();
    let mut c = Controller::new();
    c.automatic = false;
    let entry = fixture.entry();
    c.source_id = entry.id.clone();
    c.catalog.entries.push(entry);
    let generation = c.state.generation();
    let idle = || {
        Readiness::idle(
            &c,
            true,
            || "authorized",
            || panic!("unexpected focus query"),
        )
    };
    let ready = idle();
    assert_eq!(ready.action, Some(Action::Start));
    let dictation = Dictation::default();
    assert!(dictation.rendered(&c, &ready).unwrap());
    let shown = dictation.shown_settings.take().unwrap();
    std::fs::remove_file(&fixture.model.encoder).unwrap();
    // A stale projection must also fail during binding and final handoff.
    assert!(dictation.rendered(&c, &ready).unwrap_err().contains("GGUF"));
    assert!(
        StartSettings::confirm(&c, &ready, Some(shown))
            .unwrap_err()
            .contains("GGUF")
    );
    let blocked = || {
        let panel = Readiness::idle(
            &c,
            true,
            || panic!("unexpected permission query"),
            || panic!("unexpected focus query"),
        );
        assert_eq!(panel.state, "当前来源不可用");
        assert_eq!(panel.action, Some(Action::Source));
        let reason = panel.reason.as_deref().unwrap();
        assert!(reason.contains("GGUF"));
        assert_eq!(
            StartSettings::confirm(&c, &panel, None).unwrap_err(),
            reason
        );
    };
    blocked();
    fixture.replace();
    blocked();
    fixture.refresh(true).unwrap();
    let restored = idle();
    assert_eq!(restored.state, "就绪");
    assert_eq!(restored.action, Some(Action::Start));
    assert!(dictation.rendered(&c, &restored).unwrap());
    assert!(StartSettings::confirm(&c, &restored, dictation.shown_settings.take()).unwrap());
    assert_eq!(c.state.generation(), generation);
    assert_eq!(c.source_id, fixture.entry().id);
}

struct Handoff {
    generation: u64,
    since: Instant,
    action: Action,
    origin: Option<Rc<Origin>>,
    settings: Option<StartSettings>,
}

pub(super) struct PanelPresentation(MenuInput);

impl Drop for PanelPresentation {
    fn drop(&mut self) {
        self.0.presenting_panel.set(false);
    }
}

#[derive(Default)]
pub(super) struct Dictation {
    origin: RefCell<Option<Rc<Origin>>>,
    shown_settings: RefCell<Option<StartSettings>>,
    recording: RefCell<Option<Recording>>,
    waiting: RefCell<Option<Handoff>>,
}

impl Dictation {
    pub(super) fn opened(&self, status_click: bool, c: Option<&Controller>) {
        let origin = status_click
            .then(|| Origin::capture(c.is_some_and(|c| c.automatic && !c.busy())))
            .flatten();
        self.origin.replace(origin.map(Rc::new));
    }

    pub(super) fn closed(&self) {
        self.origin.take();
        self.shown_settings.take();
        self.panel_window(0);
    }

    pub(super) fn begin_panel_presentation(&self) -> Option<PanelPresentation> {
        let controls = self.recording.borrow().as_ref()?.controls.clone();
        if controls.presenting_panel.replace(true) {
            return None;
        }
        Some(PanelPresentation(controls))
    }

    pub(super) fn panel_window(&self, window: isize) {
        if let Some(recording) = self.recording.borrow().as_ref() {
            recording.controls.panel_window.set(window);
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.waiting.borrow().is_some()
    }

    pub(super) fn cancel(&self) -> bool {
        let mut waiting = self.waiting.borrow_mut();
        if waiting
            .as_ref()
            .is_some_and(|wait| wait.action == Action::Start)
        {
            waiting.take();
            true
        } else {
            false
        }
    }

    fn stop_focus_allowed(&self, d: &Delegate, generation: u64) -> bool {
        let key_window = NSApplication::sharedApplication(d.mtm())
            .keyWindow()
            .map(|window| window.windowNumber());
        self.recording.borrow().as_ref().is_some_and(|recording| {
            recording.generation == generation
                && recording.controls.holds_idle_focus(true, key_window)
        })
    }

    pub(super) fn readiness<'a>(
        &self,
        c: &'a Controller,
        snapshot: &menu_surface::Snapshot,
    ) -> Readiness<'a> {
        Self::project(c, snapshot, self.origin.borrow().as_deref())
    }

    fn project<'a>(
        c: &'a Controller,
        snapshot: &menu_surface::Snapshot,
        origin: Option<&Origin>,
    ) -> Readiness<'a> {
        let mut readiness = Readiness::project(
            c,
            snapshot,
            || c.capture_permission_status().0,
            || (false, origin.map(|origin| origin.target.clone())),
        );
        if readiness.action == Some(Action::Start)
            && c.automatic
            && origin.is_none_or(|origin| origin.focus.is_none())
        {
            readiness.reason = Some("无法确认原输入位置，文字将保留在面板。".into());
        }
        readiness
    }

    pub(super) fn rendered(
        &self,
        c: &Controller,
        readiness: &Readiness<'_>,
    ) -> Result<bool, String> {
        let settings = StartSettings::read(c, readiness).inspect_err(|_| {
            self.shown_settings.take();
        })?;
        if *self.shown_settings.borrow() == settings {
            return Ok(false);
        }
        self.shown_settings.replace(settings);
        Ok(true)
    }

    pub(super) fn act(&self, d: &Delegate, action: Action) {
        let mut generation = None;
        d.with_controller(|c| generation = Some(c.state.generation()));
        let Some(generation) = generation else { return };
        let (origin, settings) = match action {
            Action::Start => (self.origin.borrow().clone(), self.shown_settings.take()),
            Action::Stop => (
                self.recording
                    .borrow()
                    .as_ref()
                    .filter(|recording| recording.generation == generation)
                    .map(|recording| recording.origin.clone()),
                None,
            ),
            _ => return,
        };
        let wait = Handoff {
            generation,
            since: Instant::now(),
            action,
            origin,
            settings,
        };
        let Some(origin) = wait.origin.as_ref() else {
            self.complete(d, wait, StartRoute::Reject("missing_keypress_target"));
            return;
        };
        let route = origin.route(wait.since);
        if action == Action::Stop
            && route == StartRoute::RestoreCapturedApplication
            && let Some(recording) = self.recording.borrow().as_ref()
            && recording.generation == generation
        {
            recording.controls.restoring_for_stop.set(true);
        }
        let route = if route == StartRoute::RestoreCapturedApplication
            && action == Action::Stop
            && !self.stop_focus_allowed(d, generation)
        {
            StartRoute::Reject("different_voiceport_window")
        } else {
            route
        };
        d.close_quick_panel();
        let route = if route == StartRoute::RestoreCapturedApplication {
            origin.route(wait.since)
        } else {
            route
        };
        match route {
            StartRoute::RestoreCapturedApplication
                if (action != Action::Stop || self.stop_focus_allowed(d, generation))
                    && origin.activate(d.mtm()) =>
            {
                self.waiting.replace(Some(wait));
            }
            _ => self.complete(d, wait, route),
        }
    }

    pub(super) fn poll(&self, d: &Delegate) {
        if self.recording.borrow().is_some() {
            d.with_controller(|c| {
                let finished = self.recording.borrow().as_ref().is_some_and(|recording| {
                    recording.generation != c.state.generation()
                        || (!recording.controls.restoring_for_stop.get()
                            && !matches!(c.state.phase, Phase::Permissions | Phase::Recording))
                });
                if finished && let Some(recording) = self.recording.take() {
                    recording.controls.panel_window.set(0);
                    recording.controls.restoring_for_stop.set(false);
                }
            });
        }
        let Some(wait) = self.waiting.take() else {
            return;
        };
        let route = wait
            .origin
            .as_ref()
            .map_or(StartRoute::Reject("missing_keypress_target"), |origin| {
                origin.route(wait.since)
            });
        if route == StartRoute::RestoreCapturedApplication
            && (wait.action != Action::Stop || self.stop_focus_allowed(d, wait.generation))
        {
            self.waiting.replace(Some(wait));
        } else {
            self.complete(d, wait, route);
        }
    }

    fn complete(&self, d: &Delegate, wait: Handoff, route: StartRoute) {
        let Handoff {
            action,
            generation,
            origin,
            settings,
            ..
        } = wait;
        if action == Action::Start && d.ivars().quitting.get() {
            return;
        }
        d.with_controller(|c| {
            if c.state.generation() != generation {
                return;
            }
            if action == Action::Stop {
                let menu_recording = self.recording.take().filter(|r| r.generation == generation);
                if let Some(recording) = &menu_recording {
                    recording.controls.panel_window.set(0);
                    recording.controls.restoring_for_stop.set(false);
                }
                c.stop_from_menu(origin.as_ref().and_then(|_| route.menu_stop_failure()));
                return;
            }
            let snapshot = menu_surface::Snapshot::read(d, c, c.accessibility_trusted());
            let readiness = Self::project(c, &snapshot, origin.as_deref());
            match StartSettings::confirm(c, &readiness, settings) {
                Ok(true) => {}
                Ok(false) => return,
                Err(reason) => {
                    c.message = format!("当前来源不可用，未开始录音。{reason}");
                    return;
                }
            }
            let status = d.ivars().status.get()
                .and_then(|item| item.button(d.mtm()))
                .and_then(|button| button.window())
                .map_or(0, |window| window.windowNumber());
            let controls = Rc::new(MenuControls {
                status_window: status,
                ..MenuControls::default()
            });
            let focus = origin.as_ref().filter(|_| route == StartRoute::Direct).and_then(|origin| origin.focus.as_ref());
            let target = origin.as_ref().map(|origin| &origin.target);
            *d.ivars().last_start_trace.borrow_mut() = Some(serde_json::json!({
                "trigger": "menu", "outcome": if focus.is_some() { "checking_original_input" } else { "panel_result" }
            }));
            d.start_with_trace(c, |c| c.start_from_menu(target, focus, &controls));
            if c.state.phase == Phase::Permissions && c.automatic && focus.is_some()
                && let Some(origin) = origin
            {
                self.recording.replace(Some(Recording { generation: c.state.generation(), origin, controls }));
            }
        });
    }
}
