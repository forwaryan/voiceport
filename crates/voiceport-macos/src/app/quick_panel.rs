//! Menu-bar dictation status and progressive source switching.
use super::*;
use objc2::{Message, rc::Weak};
use objc2_foundation::NSRectEdge;
use std::time::{Duration, Instant};

mod devices;
#[cfg(debug_assertions)]
pub(super) mod fixture;
mod history;
mod menu_recording;
mod readiness;
mod recovery;
mod recovery_model;
use readiness::{Action, Readiness};

#[cfg(debug_assertions)]
mod performance;
#[cfg(debug_assertions)]
pub(super) use performance::{
    finish_counting_detached, prepare_detached, refresh_detached, start_counting_detached,
};

const WIDTH: f64 = 320.;
const ROW_HEIGHT: f64 = 46.;
const VISIBLE_ROWS: usize = 4;
const SETTINGS_TOP: f64 = 66.;
const SETTING_HEIGHT: f64 = 18.;
const SETTINGS_INSET: f64 = 24.;
const LANGUAGE_WIDTH: f64 = 98.;
const ACTION_ROW_HEIGHT: f64 = 32.;
const STATUS_HEIGHT: f64 = 22.;
const CHROME_HEIGHT: f64 = 34.;
const HEADER_HEIGHT: f64 = SETTINGS_TOP + ACTION_ROW_HEIGHT + STATUS_HEIGHT + CHROME_HEIGHT;
const UPDATE_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const TOOLBAR_HEIGHT: f64 = 36.;
const SCREEN_MARGIN: f64 = 24.; // popover arrow and screen-edge clearance

#[derive(Debug, PartialEq)]
struct PanelLayout {
    document_height: f64,
    viewport_height: f64,
    history_y: f64,
    sources_y: f64,
    recovery_y: f64,
    header_y: f64,
}

impl PanelLayout {
    fn new(
        rows: usize,
        header_height: f64,
        toolbar_height: f64,
        history: f64,
        recovery: f64,
        visible_screen_height: f64,
    ) -> Self {
        let history_y = toolbar_height;
        let sources_y = history_y + history;
        let recovery_y = sources_y + rows as f64 * ROW_HEIGHT;
        let header_y = recovery_y + recovery;
        let document_height = header_y + header_height;
        let preferred_height =
            document_height - rows.saturating_sub(VISIBLE_ROWS) as f64 * ROW_HEIGHT;
        Self {
            document_height,
            viewport_height: preferred_height.min((visible_screen_height - SCREEN_MARGIN).max(1.)),
            history_y,
            sources_y,
            recovery_y,
            header_y,
        }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Delegate>]
    struct PanelActions;
    unsafe impl NSObjectProtocol for PanelActions {}
    unsafe impl NSPopoverDelegate for PanelActions {
        #[unsafe(method(popoverDidClose:))]
        fn did_close(&self, _notification: &NSNotification) {
            if let Some(owner) = self.ivars().load()
                && let Some(panel) = owner.ivars().quick_panel.get()
            {
                panel.dictation.closed();
                panel.clear_recovery();
                panel.history.reset();
            }
        }
    }
    impl PanelActions {
        #[unsafe(method(activateQuickPrimary:))]
        fn activate_primary(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load()
                && let Some(panel) = owner.ivars().quick_panel.get()
                && panel.is_shown()
            {
                owner.activate_quick_primary(panel, sender, |c, snapshot| {
                    panel.dictation.readiness(c, snapshot).action
                });
            }
        }

        #[unsafe(method(showQuickMicrophones:))]
        fn show_microphones(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.show_quick_microphones(sender);
            }
        }

        #[unsafe(method(chooseQuickMicrophone:))]
        fn choose_microphone(&self, sender: &NSMenuItem) {
            if let Some(owner) = self.ivars().load() {
                owner.choose_quick_microphone(sender);
            }
        }

        #[unsafe(method(toggleQuickSources:))]
        fn toggle_sources(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load()
                && let Some(panel) = owner.ivars().quick_panel.get()
                && panel.popover.isShown()
                && !panel.disclosure.isHidden()
                && std::ptr::eq(&*panel.disclosure, sender)
            {
                panel.toggle_source_list();
                owner.refresh();
            }
        }
    }
);

impl PanelActions {
    fn new(owner: &Delegate) -> Retained<Self> {
        let actions = Self::alloc(owner.mtm()).set_ivars(Weak::from_retained(&owner.retain()));
        unsafe { msg_send![super(actions), init] }
    }
}

define_class!(
    #[unsafe(super = NSButton)]
    #[thread_kind = MainThreadOnly]
    struct ScrollingButton;
    impl ScrollingButton {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if accepted {
                self.scrollRectToVisible(self.bounds());
            }
            accepted
        }
    }
);

impl ScrollingButton {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let button = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(button), initWithFrame: frame] }
    }
}

fn source_guidance(c: &Controller) -> Option<(Action, std::borrow::Cow<'_, str>)> {
    use crate::local_models::SessionSource;
    use voiceport_core::language::LANGUAGES;

    let Some(entry) = c
        .catalog
        .entries
        .iter()
        .find(|entry| entry.id == c.source_id)
    else {
        return Some((Action::Source, "已保存的来源不在当前列表中。".into()));
    };
    match &entry.source {
        Err(error) => Some((Action::Source, error.as_str().into())),
        Ok(SessionSource::Local(model)) if !model.kind.supports_language(&c.language) => {
            let example = LANGUAGES
                .iter()
                .find(|(code, _)| !code.is_empty() && model.kind.supports_language(code));
            let suggestion = example.map_or("自动检测", |(_, name)| name);
            Some((
                Action::Language,
                format!(
                    "当前模型不支持「{}」，可改选「{suggestion}」。",
                    language_name(&c.language)
                )
                .into(),
            ))
        }
        Ok(_) => None,
    }
}

fn language_name(language: &str) -> &str {
    voiceport_core::language::LANGUAGES
        .iter()
        .find(|(code, _)| *code == language)
        .map_or(language, |(_, name)| name)
}

pub(super) struct QuickPanel {
    popover: Retained<NSPopover>,
    dictation: menu_recording::Dictation,
    scroll: Retained<NSScrollView>,
    document: Retained<NSView>,
    layout: RefCell<Option<PanelLayout>>,
    screen_height: Cell<f64>,
    header: Retained<NSView>,
    chrome: Retained<NSView>,
    settings: Retained<NSBox>,
    settings_rules: [Retained<NSBox>; 2],
    current: Retained<NSTextField>,
    language: Retained<NSTextField>,
    status: Retained<NSTextField>,
    reason: Retained<NSTextField>,
    shortcut_caption: Retained<NSTextField>,
    shortcut: Retained<NSTextField>,
    device_caption: Retained<NSButton>,
    device_menu: RefCell<Option<Retained<NSMenu>>>,
    device: Retained<NSTextField>,
    update: Retained<NSButton>,
    next_update_refresh: Cell<Option<Instant>>,
    open: Retained<NSButton>,
    primary: RefCell<Option<(Action, Retained<NSButton>)>>,
    cancel: Retained<NSButton>,
    files: Retained<NSButton>,
    source_lock: Cell<Option<&'static str>>,
    recovery_slot: Retained<NSView>,
    recovery: recovery::ResultCard,
    recovery_actions: Retained<recovery::RecoveryActions>,
    history: history::History,
    toolbar: Retained<NSView>,
    disclosure: Retained<NSButton>,
    manage: Retained<NSButton>,
    expanded: Cell<bool>,
    actions: Retained<PanelActions>,
    sources: Retained<NSView>,
    source_notice: Retained<NSTextField>,
    rows: RefCell<Vec<SourceRow>>,
}

struct SourceRow {
    id: String,
    button: Retained<NSButton>,
    reason: Retained<NSTextField>,
    title: String,
    detail: String,
    unavailable: Option<String>,
    lock_reason: Option<&'static str>,
}

impl QuickPanel {
    fn toggle_source_list(&self) {
        if self.expanded.replace(!self.expanded.get()) {
            for row in self.rows.borrow().iter() {
                self.move_focus(&row.button, &self.disclosure);
            }
        }
    }

    fn set_primary(&self, d: &Delegate, action: Option<Action>, settings_changed: bool) -> bool {
        if !settings_changed && self.primary.borrow().as_ref().map(|(action, _)| *action) == action
        {
            return false;
        }
        // AppKit can track a press while the refresh timer changes readiness.
        // A distinct sender keeps a press on the old action from invoking the new one.
        let next = action.map(|action| {
            let button = panel_button(
                d,
                &self.header,
                action.title(),
                sel!(activateQuickPrimary:),
                rect(16., SETTINGS_TOP, 154., 30.),
            );
            unsafe { button.setTarget(Some(&*self.actions)) };
            button.setControlSize(NSControlSize::Regular);
            if matches!(action, Action::Start | Action::Stop) {
                button.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
                button.setBezelColor(Some(&NSColor::controlAccentColor()));
            }
            button.setAccessibilityElement(true);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&button.title()));
            button.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.primary")));
            (action, button)
        });
        if let Some((_, previous)) = self.primary.replace(next) {
            self.move_focus(&previous, &self.open);
            set_button_enabled(&previous, false);
            previous.removeFromSuperview();
        }
        true
    }

    fn set_device(&self, value: &str) {
        if !set_quick_value(&self.device, "麦克风", value) {
            return;
        }
        self.device_caption.setHidden(value.is_empty());
        self.relink_key_views();
        single_line(&self.device);
        let cell = self.device.cell().expect("native device text cell");
        let size = self.device.frame().size;
        let height = if cell.cellSize().width > size.width {
            self.device.setMaximumNumberOfLines(0);
            self.device
                .setLineBreakMode(NSLineBreakMode::ByWordWrapping);
            cell.cellSizeForBounds(rect(0., 0., size.width, f64::MAX))
                .height
                .ceil()
                .max(SETTING_HEIGHT)
        } else {
            SETTING_HEIGHT
        };
        let delta = height - size.height;
        if delta == 0. {
            return;
        }
        self.device.setFrameSize(NSSize::new(size.width, height));
        let background = self.settings.frame().size;
        self.settings
            .setFrameSize(NSSize::new(background.width, background.height + delta));
        let shifted: [&NSView; 8] = [
            &self.current,
            &self.disclosure,
            &self.language,
            &self.shortcut_caption,
            &self.shortcut,
            &self.device_caption,
            &self.settings_rules[0],
            &self.settings_rules[1],
        ];
        for view in shifted {
            let origin = view.frame().origin;
            view.setFrameOrigin(NSPoint::new(origin.x, origin.y + delta));
        }
    }

    fn set_readiness(
        &self,
        d: &Delegate,
        readiness: &Readiness<'_>,
        can_cancel: bool,
        settings_changed: bool,
    ) -> bool {
        if set_label_text(&self.status, readiness.state) {
            self.status
                .setAccessibilityLabel(Some(&self.status.stringValue()));
        }
        if let Some(reason) = &readiness.reason
            && set_label_text(&self.reason, reason)
        {
            let text = self.reason.stringValue();
            self.reason.setAccessibilityLabel(Some(&text));
            self.reason.setToolTip(Some(&text));
            let width = self.reason.frame().size.width;
            let height = self
                .reason
                .cell()
                .expect("native status text cell")
                .cellSizeForBounds(rect(0., 0., width, f64::MAX))
                .height
                .ceil();
            self.reason.setFrameSize(NSSize::new(width, height));
        }
        let show_reason = readiness.reason.is_some();
        self.reason.setHidden(!show_reason);
        self.reason.setAccessibilityElement(show_reason);
        let changed = self.set_primary(d, readiness.action, settings_changed);
        let cancel_changed = self.cancel.isHidden() == can_cancel;
        if cancel_changed {
            self.move_focus(&self.cancel, &self.open);
            self.cancel.setHidden(!can_cancel);
            set_button_enabled(&self.cancel, can_cancel);
        }
        let manage_hidden = readiness.action == Some(Action::Add);
        let manage_changed = self.manage.isHidden() != manage_hidden;
        if manage_changed {
            if manage_hidden {
                self.move_focus(&self.manage, &self.open);
            }
            self.manage.setHidden(manage_hidden);
        }
        let settings_top = SETTINGS_TOP + self.device.frame().size.height - SETTING_HEIGHT;
        let action_row = readiness.action.is_some() || can_cancel;
        let reason_y = settings_top + if action_row { ACTION_ROW_HEIGHT } else { 0. };
        if let Some((_, button)) = self.primary.borrow().as_ref()
            && button.frame().origin.y != settings_top
        {
            button.setFrameOrigin(NSPoint::new(16., settings_top));
        }
        let cancel_x = if readiness.action.is_some() {
            174.
        } else {
            16.
        };
        let cancel_origin = NSPoint::new(cancel_x, settings_top);
        if self.cancel.frame().origin != cancel_origin {
            self.cancel.setFrameOrigin(cancel_origin);
        }
        let reason_height = if show_reason {
            self.reason.frame().size.height
        } else {
            0.
        };
        let status_y = reason_y + reason_height;
        let header_height = status_y + STATUS_HEIGHT + CHROME_HEIGHT;
        if self.reason.frame().origin.y != reason_y {
            self.reason.setFrameOrigin(NSPoint::new(16., reason_y));
        }
        if self.header.frame().size.height != header_height {
            self.header.setFrameSize(NSSize::new(WIDTH, header_height));
            self.status.setFrameOrigin(NSPoint::new(16., status_y));
            self.chrome
                .setFrameOrigin(NSPoint::new(0., status_y + STATUS_HEIGHT));
        }
        changed || cancel_changed || manage_changed
    }

    fn move_focus(&self, from: &NSButton, to: &NSButton) {
        if let Some(window) = self.document.window()
            && window.firstResponder().as_deref() == Some(&***from)
        {
            window.makeFirstResponder(Some(to));
        }
    }

    fn relink_key_views(&self) {
        let mut controls = Vec::new();
        if let Some((_, button)) = self.primary.borrow().as_ref() {
            controls.push(button.clone().into_super().into_super());
        }
        if !self.cancel.isHidden() {
            controls.push(self.cancel.clone().into_super().into_super());
        }
        if !self.update.isHidden() {
            controls.push(self.update.clone().into_super().into_super());
        }
        controls.push(self.open.clone().into_super().into_super());
        if !self.disclosure.isHidden() {
            controls.push(self.disclosure.clone().into_super().into_super());
            if self.expanded.get() {
                controls.extend(
                    self.rows
                        .borrow()
                        .iter()
                        .map(|row| row.button.clone().into_super().into_super()),
                );
            }
        }
        if !self.device_caption.isHidden() {
            controls.push(self.device_caption.clone().into_super().into_super());
        }
        self.append_recovery_key_views(&mut controls);
        self.history.append_key_views(&mut controls);
        for button in [&self.files, &self.manage] {
            if !button.isHidden() {
                controls.push(button.clone().into_super().into_super());
            }
        }
        for (view, next) in controls.iter().zip(controls.iter().cycle().skip(1)) {
            // All next views are retained by this panel's view hierarchy.
            unsafe { view.setNextKeyView(Some(next)) };
        }
        // The native key-view loop handles reverse traversal and skips
        // hidden/disabled controls without changing the user's system setting.
        if let Some(window) = self.document.window() {
            window.setAutorecalculatesKeyViewLoop(false);
            window.setInitialFirstResponder(controls.first().map(|view| &**view));
        }
    }

    fn layout_for(&self, rows: usize, history: f64, recovery: f64) -> PanelLayout {
        PanelLayout::new(
            rows,
            self.header.frame().size.height,
            self.toolbar.frame().size.height,
            history,
            recovery,
            self.screen_height.get(),
        )
    }

    fn position(&self, layout: PanelLayout) {
        let mut cached = self.layout.borrow_mut();
        if cached.as_ref() == Some(&layout) {
            return;
        }
        let visible = self.scroll.documentVisibleRect();
        let focused = self
            .document
            .window()
            .and_then(|window| window.firstResponder())
            .and_then(|responder| responder.downcast::<NSView>().ok())
            .filter(|view| {
                view.isDescendantOf(&self.document)
                    && objc2_foundation::NSContainsRect(
                        visible,
                        view.convertRect_toView(view.bounds(), Some(&self.document)),
                    )
            });
        let from_top = cached.as_ref().map_or(0., |previous| {
            (previous.document_height - visible.origin.y - visible.size.height).max(0.)
        });
        self.sources.setFrame(rect(
            0.,
            layout.sources_y,
            WIDTH,
            layout.recovery_y - layout.sources_y,
        ));
        self.history.view.setFrame(rect(
            0.,
            layout.history_y,
            WIDTH,
            layout.sources_y - layout.history_y,
        ));
        self.recovery_slot.setFrame(rect(
            0.,
            layout.recovery_y,
            WIDTH,
            layout.header_y - layout.recovery_y,
        ));
        self.header
            .setFrameOrigin(NSPoint::new(0., layout.header_y));
        self.document
            .setFrameSize(NSSize::new(WIDTH, layout.document_height));
        let viewport = NSSize::new(WIDTH, layout.viewport_height);
        self.popover.setContentSize(viewport);
        self.scroll.setFrameSize(viewport);
        // The same scroll surface holds all sections, so even if the recovery
        // slot fills a very short screen the sources and Add remain reachable.
        self.scroll_from_top(from_top);
        if let Some(view) = focused {
            view.scrollRectToVisible(view.bounds());
        }
        *cached = Some(layout);
    }

    fn scroll_from_top(&self, inset: f64) {
        let clip = self.scroll.contentView();
        let max_y = (self.document.bounds().size.height - clip.bounds().size.height).max(0.);
        clip.scrollToPoint(NSPoint::new(0., (max_y - inset).max(0.)));
        self.scroll.reflectScrolledClipView(&clip);
    }

    fn scroll_to_top(&self) {
        self.scroll_from_top(0.);
    }
}

pub(super) fn selected_title(c: &Controller) -> &str {
    c.catalog
        .entries
        .iter()
        .find(|e| e.id == c.source_id)
        .map_or(c.source_id.as_str(), |e| e.title.as_str())
}

impl Delegate {
    pub(super) fn close_quick_panel(&self) {
        if let Some(panel) = self.ivars().quick_panel.get() {
            panel.popover.close();
        }
    }
    pub(super) fn toggle_quick_panel(&self) {
        if self.ivars().quitting.get() {
            return;
        }
        let Some(button) = self.ivars().status.get().and_then(|s| s.button(self.mtm())) else {
            return;
        };
        let app = NSApplication::sharedApplication(self.mtm());
        if let Some(event) = app.currentEvent()
            && event.r#type() == NSEventType::RightMouseUp
            && let Some(menu) = self.ivars().context_menu.get()
        {
            self.close_quick_panel();
            self.ivars().context_menu_visible.set(true);
            self.prepare_context_menu();
            NSMenu::popUpContextMenu_withEvent_forView(menu, &event, &button);
            self.ivars().context_menu_visible.set(false);
            return;
        }
        if self
            .ivars()
            .quick_panel
            .get()
            .is_some_and(|panel| panel.popover.isShown())
        {
            self.close_quick_panel();
        } else {
            self.present_quick_panel(true);
        }
    }
    pub(super) fn hide_workbench_for_quick_panel(&self) {
        // Ordering out the window does not send a close or minimize notification.
        if let Some(window) = self.ivars().window.get() {
            self.clear_workbench_history();
            window.orderOut(None);
        }
    }
    pub(super) fn show_quick_panel(&self) {
        self.present_quick_panel(false);
    }

    fn present_quick_panel(&self, status_click: bool) {
        if self.ivars().quitting.get() {
            return;
        }
        let Some(button) = self.ivars().status.get().and_then(|s| s.button(self.mtm())) else {
            return;
        };
        let panel = self
            .ivars()
            .quick_panel
            .get_or_init(|| self.build_quick_panel());
        if !panel.popover.isShown() {
            let controller = self.ivars().controller.try_borrow().ok();
            panel
                .dictation
                .opened(status_click, controller.as_deref().and_then(Option::as_ref));
        }
        // Activating an accessory app can bring its existing windows forward.
        // The status icon presents only the quick panel, even after a full-window visit.
        self.hide_workbench_for_quick_panel();
        if let Some(screen) = button.window().and_then(|window| window.screen()) {
            panel.screen_height.set(screen.visibleFrame().size.height);
        }
        if !panel.popover.isShown() {
            self.prepare_quick_panel(panel);
            panel.scroll_to_top();
            #[allow(deprecated)]
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
            panel.popover.showRelativeToRect_ofView_preferredEdge(
                button.bounds(),
                &button,
                NSRectEdge::MinY,
            );
            // The popover is the only visible window on a normal launch.
            // Make it key explicitly so activation and Escape target this surface.
            if let Some(controller) = panel.popover.contentViewController()
                && let Some(window) = controller.view().window()
            {
                panel.dictation.panel_window(window.windowNumber());
                window.makeKeyAndOrderFront(None);
                if let Some(c) = self.ivars().controller.borrow().as_ref() {
                    self.refresh_quick_panel(c, true);
                }
                // Pointer opening leaves focus clear while Tab can enter the key chain.
                panel.relink_key_views();
                window.makeFirstResponder(Some(&window));
                panel.scroll_to_top();
            }
        }
    }
    fn prepare_quick_panel(&self, panel: &QuickPanel) {
        // Start each showing with compact disclosures. The first render uses
        // only data already on the main thread; the tick starts due queries.
        panel.expanded.set(false);
        if let Ok(slot) = self.ivars().controller.try_borrow()
            && let Some(c) = slot.as_ref()
        {
            self.refresh_quick_panel(c, true);
        }
    }

    pub(super) fn select_quick_source(&self, sender: &NSButton) {
        let Some(panel) = self.ivars().quick_panel.get() else {
            return;
        };
        if panel.popover.isShown() {
            self.choose_quick_source(panel, sender);
        }
    }

    fn choose_quick_source(&self, panel: &QuickPanel, sender: &NSButton) {
        if !panel.expanded.get() || !self.quick_actions_unlocked() {
            return;
        }
        let Some(id) = panel.source_for_sender(sender) else {
            return;
        };
        let can_select_source = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .is_some_and(|c| can_select(c, &id));
        if can_select_source {
            self.request_dictation_source(&id);
            if self
                .ivars()
                .controller
                .borrow()
                .as_ref()
                .is_some_and(|c| c.source_id == id)
            {
                panel.expanded.set(false);
                // The source refresh may already have removed the selected row.
                if panel.popover.isShown()
                    && let Some(window) = panel.disclosure.window()
                {
                    window.makeFirstResponder(Some(&panel.disclosure));
                }
            }
        }
        self.refresh();
    }
    fn activate_quick_primary(
        &self,
        panel: &QuickPanel,
        sender: &NSButton,
        read_action: impl FnOnce(&Controller, &menu_surface::Snapshot) -> Option<Action>,
    ) {
        let action = panel
            .primary
            .borrow()
            .as_ref()
            .filter(|(_, button)| std::ptr::eq(&**button, sender))
            .map(|(action, _)| *action);
        let Some(action) = action.filter(|_| sender.isEnabled()) else {
            return;
        };
        let current = self.ivars().controller.borrow().as_ref().and_then(|c| {
            let snapshot = menu_surface::Snapshot::read(self, c, c.accessibility_trusted());
            read_action(c, &snapshot)
        });
        if current != Some(action) {
            self.refresh();
            return;
        }
        match action {
            Action::Start | Action::Stop => {
                panel.dictation.act(self, action);
                self.refresh();
            }
            Action::Add => unsafe { msg_send![self, quickManageSources: sender] },
            Action::Refresh => unsafe { msg_send![self, refreshModels: sender] },
            Action::Source
                if !panel.disclosure.isHidden()
                    && panel.is_shown()
                    && self.ivars().controller.borrow().as_ref().is_some_and(|c| {
                        c.catalog
                            .entries
                            .iter()
                            .any(|entry| entry.id != c.source_id)
                    }) =>
            {
                panel.expanded.set(true);
                self.refresh();
                if let Some(window) = panel.disclosure.window() {
                    window.makeFirstResponder(Some(&panel.disclosure));
                }
            }
            Action::Source => self.open_quick_setting(&self.ivars().source),
            Action::Language => self.open_quick_setting(&self.ivars().language),
            Action::AppRule => self.show_app_rules(),
            Action::Checks => self.show_first_run_checks(),
        }
    }

    fn open_quick_setting(&self, picker: &OnceCell<Retained<NSPopUpButton>>) {
        self.show_workbench_page(workbench::Page::Settings);
        let picker = picker.get();
        if let (Some(window), Some(picker)) = (self.ivars().window.get(), picker) {
            window.makeFirstResponder(Some(picker));
            // The native pop-up owns its menu and targets the live settings delegate.
            unsafe { picker.performClick(None) };
        }
    }
    fn quick_actions_unlocked(&self) -> bool {
        let iv = self.ivars();
        !iv.quitting.get()
            && !self.settings_locked()
            && iv.permission_rx.borrow().is_none()
            && iv.pending_hotkey.borrow().is_none()
            && !iv
                .quick_panel
                .get()
                .is_some_and(QuickPanel::dictation_handoff_pending)
    }
    fn build_quick_panel(&self) -> QuickPanel {
        let mtm = self.mtm();
        let height = HEADER_HEIGHT + TOOLBAR_HEIGHT;
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., WIDTH, height));
        // Keep text contrast stable over the popover's native backdrop.
        scroll.setBackgroundColor(&material::floating_fill());
        scroll.setDrawsBackground(true);
        scroll.setHasVerticalScroller(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setAccessibilityLabel(Some(ns_string!("VoicePort 快捷面板")));
        let document = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, height));
        scroll.setDocumentView(Some(&document));
        let section = |y, height| {
            let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., y, WIDTH, height));
            document.addSubview(&view);
            view
        };
        let header = section(TOOLBAR_HEIGHT, HEADER_HEIGHT);
        let chrome = NSView::initWithFrame(
            NSView::alloc(mtm),
            rect(0., HEADER_HEIGHT - CHROME_HEIGHT, WIDTH, CHROME_HEIGHT),
        );
        header.addSubview(&chrome);
        let recovery_slot = section(TOOLBAR_HEIGHT, 0.);
        let history = history::History::new(self, section(TOOLBAR_HEIGHT, 0.));
        let toolbar = section(0., TOOLBAR_HEIGHT);
        let sources = section(0., 0.);
        sources.setHidden(true);
        let source_notice = self.caption(&sources, "", rect(16., 0., WIDTH - 32., SETTING_HEIGHT));
        source_notice.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        source_notice.setHidden(true);
        source_notice.setAccessibilityElement(false);
        let actions = PanelActions::new(self);

        let icon = self.icon(&chrome, "waveform.circle.fill", rect(16., 7., 19., 19.));
        icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        let brand_width = if test_build::active() { 135. } else { 74. };
        let brand = self.label(
            &chrome,
            test_build::application_name(),
            rect(42., 6., brand_width, 21.),
            14.,
        );
        brand.setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
        let update = panel_button(
            self,
            &chrome,
            "",
            sel!(updateVoicePort:),
            rect(121., 6., 62., 22.),
        );
        update.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        update.setFont(Some(&NSFont::systemFontOfSize(10.)));
        update.setHidden(true);
        update.setAccessibilityHelp(Some(ns_string!("打开工作台的软件更新页面")));
        update.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.update")));
        let open = panel_button(
            self,
            &chrome,
            "打开完整界面",
            sel!(showWindow:),
            rect(WIDTH - 118., 4., 102., 26.),
        );
        open.setAccessibilityLabel(Some(ns_string!("打开 VoicePort 完整界面")));
        open.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.open")));

        let separator = NSBox::initWithFrame(NSBox::alloc(mtm), rect(16., 0., WIDTH - 32., 1.));
        separator.setBoxType(NSBoxType::Separator);
        chrome.addSubview(&separator);
        let status = self.label(
            &header,
            "",
            rect(
                16.,
                SETTINGS_TOP + ACTION_ROW_HEIGHT,
                WIDTH - 32.,
                STATUS_HEIGHT,
            ),
            16.,
        );
        single_line(&status);
        status.setFont(Some(&NSFont::boldSystemFontOfSize(16.)));
        status.setAccessibilityElement(true);
        status.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        status.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.state")));
        let reason = self.label(&header, "", rect(16., SETTINGS_TOP, WIDTH - 32., 0.), 12.);
        reason.setTextColor(Some(&NSColor::secondaryLabelColor()));
        reason.setHidden(true);
        reason.setAccessibilityElement(false);
        reason.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        reason.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.reason")));
        let cancel = panel_button(
            self,
            &header,
            "取消",
            sel!(cancel:),
            rect(174., SETTINGS_TOP, 64., 30.),
        );
        cancel.setAccessibilityLabel(Some(ns_string!("取消听写")));
        cancel.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.cancel")));
        cancel.setHidden(true);
        cancel.setEnabled(false);

        let settings = self.surface(&header, rect(12., 2., WIDTH - 24., SETTINGS_TOP - 4.));
        settings.setFillColor(&material::group_fill());
        settings.setAccessibilityElement(false);
        let separator = |parent: &NSView, x, y| {
            let rule = NSBox::initWithFrame(NSBox::alloc(mtm), rect(x, y, WIDTH - 2. * x, 1.));
            rule.setBoxType(NSBoxType::Separator);
            rule.setAccessibilityElement(false);
            parent.addSubview(&rule);
            rule
        };
        let settings_rules = [23., 43.].map(|y| separator(&header, SETTINGS_INSET, y));
        separator(&toolbar, 16., 35.);
        let current = self.label(
            &header,
            "",
            rect(SETTINGS_INSET, 44., 170., SETTING_HEIGHT),
            11.,
        );
        let language = self.label(
            &header,
            "",
            rect(198., 44., LANGUAGE_WIDTH, SETTING_HEIGHT),
            11.,
        );
        language.setAlignment(NSTextAlignment::Right);
        let setting_row = |caption, y| {
            let caption = self.label(
                &header,
                caption,
                rect(SETTINGS_INSET, y, 38., SETTING_HEIGHT),
                11.,
            );
            caption.setAccessibilityElement(false);
            let value = self.label(
                &header,
                "",
                rect(64., y, WIDTH - SETTINGS_INSET - 64., SETTING_HEIGHT),
                11.,
            );
            value.setAlignment(NSTextAlignment::Right);
            (caption, value)
        };
        let (shortcut_caption, shortcut) = setting_row("快捷键", 24.);
        let device_caption = panel_button(
            self,
            &header,
            "麦克风",
            sel!(showQuickMicrophones:),
            rect(15., 3., 48., 20.),
        );
        device_caption.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        device_caption.setFont(Some(&NSFont::systemFontOfSize(11.)));
        device_caption.setAccessibilityLabel(Some(ns_string!("切换麦克风")));
        device_caption
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.choose-microphone")));
        device_caption.setHidden(true);
        unsafe { device_caption.setTarget(Some(&*actions)) };
        let device = self.label(
            &header,
            "",
            rect(64., 4., WIDTH - SETTINGS_INSET - 64., SETTING_HEIGHT),
            11.,
        );
        device.setAlignment(NSTextAlignment::Right);
        for (label, id) in [
            (&current, ns_string!("voiceport.quick.current")),
            (&language, ns_string!("voiceport.quick.language")),
            (&shortcut, ns_string!("voiceport.quick.shortcut")),
            (&device, ns_string!("voiceport.quick.device")),
        ] {
            single_line(label);
            label.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
            label.setAccessibilityIdentifier(Some(id));
            label.setAccessibilityElement(false);
            label.setHidden(true);
        }
        let files = panel_button(
            self,
            &toolbar,
            "转写音频文件…",
            sel!(showFileTranscription:),
            rect(12., 4., 148., 28.),
        );
        files.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.files")));
        let manage = panel_button(
            self,
            &toolbar,
            "添加转写方式…",
            sel!(quickManageSources:),
            rect(160., 4., 148., 28.),
        );
        manage.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.add")));
        for button in [&open, &files, &manage] {
            button.setBordered(false);
            button.setContentTintColor(Some(&NSColor::labelColor()));
        }
        let disclosure = panel_button(
            self,
            &header,
            "",
            sel!(toggleQuickSources:),
            rect(SETTINGS_INSET - 4., 43., 174., 20.),
        );
        disclosure.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        disclosure.setAlignment(NSTextAlignment::Left);
        disclosure.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        disclosure.setFont(Some(&NSFont::systemFontOfSize(11.)));
        disclosure.setImagePosition(NSCellImagePosition::ImageRight);
        disclosure.setImage(symbol_image("chevron.down", 9.).as_deref());
        disclosure.setHidden(true);
        disclosure.setAccessibilityElement(false);
        disclosure.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        disclosure.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.more-sources")));
        disclosure.setAccessibilityHelp(Some(ns_string!("展开后用 Tab 或滚动查看其他来源")));
        unsafe { disclosure.setTarget(Some(&*actions)) };

        let controller =
            NSViewController::initWithNibName_bundle(NSViewController::alloc(mtm), None, None);
        controller.setView(&scroll);
        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        // A close animation must not turn the next status click into another close.
        popover.setAnimates(false);
        popover.setDelegate(Some(ProtocolObject::from_ref(&*actions)));
        popover.setContentViewController(Some(&controller));
        popover.setContentSize(NSSize::new(WIDTH, height));
        QuickPanel {
            popover,
            dictation: menu_recording::Dictation::default(),
            scroll,
            document,
            layout: RefCell::new(None),
            screen_height: Cell::new(f64::INFINITY),
            header,
            chrome,
            settings,
            settings_rules,
            current,
            language,
            status,
            reason,
            shortcut_caption,
            shortcut,
            device_caption,
            device_menu: RefCell::default(),
            device,
            update,
            next_update_refresh: Cell::new(None),
            open,
            primary: RefCell::new(None),
            cancel,
            files,
            source_lock: Cell::new(None),
            recovery_slot,
            recovery: recovery::ResultCard::default(),
            recovery_actions: recovery::RecoveryActions::new(self),
            history,
            toolbar,
            disclosure,
            manage,
            expanded: Cell::new(false),
            actions,
            sources,
            source_notice,
            rows: RefCell::new(Vec::new()),
        }
    }

    pub(super) fn refresh_quick_panel(&self, c: &Controller, opening: bool) {
        let iv = self.ivars();
        let Some(panel) = iv
            .quick_panel
            .get()
            .filter(|panel| opening || panel.is_shown())
        else {
            return;
        };
        let fresh =
            opening.then(|| menu_surface::Snapshot::read(self, c, c.accessibility_trusted()));
        let cached = iv.menu_snapshot.borrow();
        if let Some(snapshot) = fresh.as_ref().or(cached.as_ref()) {
            let device = iv.menu_device.borrow().label(c.microphone_uid.as_deref());
            panel.set_device(&device);
            panel.refresh_update(self, opening, Instant::now());
            panel.refresh_contents(self, c, snapshot, &panel.dictation.readiness(c, snapshot));
        }
    }
}

impl Delegate {
    pub(super) fn poll_quick_dictation(&self) {
        if let Some(panel) = self.ivars().quick_panel.get() {
            panel.dictation.poll(self);
        }
    }

    pub(super) fn cancel_quick_handoff(&self) -> bool {
        self.ivars()
            .quick_panel
            .get()
            .is_some_and(|panel| panel.dictation.cancel())
    }
}

impl QuickPanel {
    pub(super) fn dictation_handoff_pending(&self) -> bool {
        self.dictation.pending()
    }

    pub(super) fn is_shown(&self) -> bool {
        self.popover.isShown()
    }

    fn refresh_update(&self, delegate: &Delegate, opening: bool, now: Instant) {
        if !opening
            && self
                .next_update_refresh
                .get()
                .is_some_and(|next| now < next)
        {
            return;
        }
        self.next_update_refresh
            .set(Some(now + UPDATE_REFRESH_INTERVAL));
        let title = delegate.quick_update_badge_title();
        if let Some(title) = title
            && !self.update.title().isEqualToString(title)
        {
            self.update.setTitle(title);
            let label = NSString::from_str(&format!("软件更新：{title}"));
            self.update.setAccessibilityLabel(Some(&label));
            self.update.setToolTip(Some(&label));
        }
        let hidden = title.is_none();
        if self.update.isHidden() != hidden {
            if hidden
                && let Some(window) = self.document.window()
                && window.firstResponder().as_deref() == Some(&****self.update)
            {
                window.makeFirstResponder(Some(&self.open));
            }
            self.update.setHidden(hidden);
            self.relink_key_views();
        }
    }

    fn refresh_contents(
        &self,
        d: &Delegate,
        c: &Controller,
        snapshot: &menu_surface::Snapshot,
        readiness: &Readiness<'_>,
    ) {
        #[cfg(debug_assertions)]
        if !self.is_shown() {
            performance::count_hidden_refresh();
        }
        let start_settings_changed = self.dictation.rendered(c, readiness);
        let controls_changed =
            self.set_readiness(d, readiness, snapshot.can_cancel, start_settings_changed);
        let device_enabled =
            snapshot.idle && !c.audio_input_busy() && microphone::selection_allowed(d);
        if !device_enabled && self.device_caption.isEnabled() {
            self.move_focus(&self.device_caption, &self.open);
        }
        set_button_enabled(&self.device_caption, device_enabled);
        let recovery_height = self.update_recovery(d, c, snapshot.idle);
        let (history_height, history_changed) = self.history.update(d, c, snapshot.idle);
        let active_source = c.active_app_source();
        let (caption, title, language) = if let Some((title, language)) = active_source {
            ("本轮来源", title, language)
        } else if c.discovering() {
            ("当前来源", "检查中", c.language.as_str())
        } else if c.catalog_refresh_failed() {
            ("当前来源", "待重新检查", c.language.as_str())
        } else {
            let (caption, id, language) = readiness.local_preset.map_or(
                ("当前来源", c.source_id.as_str(), c.language.as_str()),
                |preset| {
                    (
                        "应用规则来源",
                        preset.source_id.as_str(),
                        preset.language.as_str(),
                    )
                },
            );
            let title = c
                .catalog
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .map_or(
                    if readiness.action == Some(Action::Add) {
                        "未配置来源"
                    } else {
                        "不可用"
                    },
                    |entry| entry.title.as_str(),
                );
            (caption, title, language)
        };
        let current_changed = set_label_text(&self.current, &format!("{caption}：{title}"));
        if set_label_text(
            &self.language,
            &format!("语言：{}", language_name(language)),
        ) {
            set_setting_name(&self.language, Some(&self.language.stringValue()));
            let measured = self
                .language
                .cell()
                .expect("native language text cell")
                .cellSize()
                .width;
            let width = measured.ceil().clamp(LANGUAGE_WIDTH, WIDTH / 2.);
            let left = WIDTH - SETTINGS_INSET - width;
            let y = self.language.frame().origin.y;
            self.language.setFrame(rect(left, y, width, SETTING_HEIGHT));
            self.current
                .setFrameSize(NSSize::new(left - SETTINGS_INSET - 4., SETTING_HEIGHT));
            self.disclosure
                .setFrameSize(NSSize::new(left - SETTINGS_INSET, 20.));
        }
        use voiceport_control::readiness::Hotkey;
        let shortcut_help = match d.hotkey_registration() {
            Hotkey::Registered => d.ivars().shortcut_mode.get().instruction(),
            Hotkey::Conflict | Hotkey::RegistrationFailed => "未注册，请在设置中更换",
            Hotkey::Suspended => "正在编辑，已暂停",
            Hotkey::Unknown => "注册状态待确认",
        };
        set_quick_value(
            &self.shortcut,
            "快捷键",
            &format!("{} · {shortcut_help}", snapshot.shortcut),
        );
        let lock_reason = if c.discovering() {
            Some("正在检查来源，请稍候")
        } else if c.catalog_refresh_failed() {
            Some("来源检查未完成，请重新检查")
        } else if !snapshot.idle {
            Some("当前有任务或设置操作，请完成后再更换来源")
        } else {
            None
        };
        if lock_reason.is_some() && self.manage.isEnabled() {
            self.move_focus(&self.manage, &self.open);
        }
        set_button_enabled(&self.manage, lock_reason.is_none());
        if self.source_lock.replace(lock_reason) != lock_reason {
            let disabled = lock_reason.map(NSString::from_str);
            self.manage.setToolTip(disabled.as_deref());
            self.manage.setAccessibilityHelp(disabled.as_deref());
        }

        let show_selector = !c.catalog.entries.is_empty()
            && active_source.is_none()
            && readiness.local_preset.is_none()
            && readiness.action != Some(Action::AppRule);
        let disclosure_changed = self.disclosure.isHidden() == show_selector;
        if !show_selector {
            self.move_focus(&self.disclosure, &self.open);
            if self.expanded.replace(false) {
                for row in self.rows.borrow().iter() {
                    self.move_focus(&row.button, &self.open);
                }
            }
        }
        let source_name = self.current.stringValue();
        if self.current.isHidden() != show_selector || (!show_selector && current_changed) {
            set_setting_name(&self.current, (!show_selector).then_some(&source_name));
        }
        if disclosure_changed {
            self.disclosure.setHidden(!show_selector);
            self.disclosure.setAccessibilityElement(show_selector);
        }
        if show_selector && (current_changed || disclosure_changed) {
            self.disclosure
                .setTitle(&NSString::from_str(&format!("切换来源：{title}")));
            self.disclosure.setToolTip(Some(&source_name));
            self.disclosure
                .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "切换转写来源，{source_name}"
                ))));
        }
        let expanded = self.expanded.get();
        let (row_count, notice, changed) = if expanded {
            let mut alternatives = c.catalog.entries.iter().filter(|e| e.id != c.source_id);
            let row_count = alternatives.clone().count();
            let notice = match lock_reason {
                Some(reason) if row_count == 0 => Some(reason),
                None if !alternatives
                    .any(|entry| source_unavailable(entry, &c.language).is_none()) =>
                {
                    Some("没有其他可用来源，可添加转写方式。")
                }
                _ => None,
            };
            (
                row_count,
                notice,
                self.update_source_rows(d, c, row_count, lock_reason),
            )
        } else {
            (0, None, false)
        };
        if let Some(notice) = notice {
            if set_label_text(&self.source_notice, notice) || self.source_notice.isHidden() {
                set_setting_name(&self.source_notice, Some(&self.source_notice.stringValue()));
            }
            let y = row_count as f64 * ROW_HEIGHT + (ROW_HEIGHT - SETTING_HEIGHT) / 2.;
            if self.source_notice.frame().origin.y != y {
                self.source_notice.setFrameOrigin(NSPoint::new(16., y));
            }
        } else if !self.source_notice.isHidden() {
            set_setting_name(&self.source_notice, None);
        }
        if self.sources.isHidden() == expanded {
            self.sources.setHidden(!expanded);
        }
        if self.disclosure.isAccessibilityExpanded() != expanded {
            self.disclosure.setAccessibilityExpanded(expanded);
            let symbol = if expanded {
                "chevron.up"
            } else {
                "chevron.down"
            };
            self.disclosure
                .setImage(symbol_image(symbol, 9.).as_deref());
        }

        let layout = self.layout_for(
            row_count + usize::from(notice.is_some()),
            history_height,
            recovery_height,
        );
        if controls_changed
            || disclosure_changed
            || changed
            || history_changed
            || self.layout.borrow().as_ref() != Some(&layout)
        {
            self.position(layout);
            self.relink_key_views();
        }
    }

    fn source_for_sender(&self, sender: &NSButton) -> Option<String> {
        self.rows
            .borrow()
            .iter()
            .find(|row| std::ptr::eq(&*row.button, sender) && row.button.isEnabled())
            .map(|row| row.id.clone())
    }

    fn update_source_rows(
        &self,
        d: &Delegate,
        c: &Controller,
        count: usize,
        lock_reason: Option<&'static str>,
    ) -> bool {
        let alternatives = c
            .catalog
            .entries
            .iter()
            .filter(|entry| entry.id != c.source_id);
        let mut rows = self.rows.borrow_mut();
        let reordered = !rows
            .iter()
            .map(|row| &row.id)
            .eq(alternatives.clone().map(|entry| &entry.id));
        if reordered {
            let mut prior: std::collections::HashMap<_, _> =
                rows.drain(..).map(|row| (row.id.clone(), row)).collect();
            rows.extend(alternatives.clone().map(|entry| {
                prior
                    .remove(&entry.id)
                    .unwrap_or_else(|| SourceRow::new(d, &self.sources, &entry.id))
            }));
            for row in prior.into_values() {
                if let Some(window) = row.button.window()
                    && window.firstResponder().as_deref() == Some(&****row.button)
                {
                    window.makeFirstResponder(Some(&self.disclosure));
                }
                row.button.removeFromSuperview();
                row.reason.removeFromSuperview();
            }
        }
        for (index, (row, entry)) in rows.iter_mut().zip(alternatives).enumerate() {
            let unavailable = source_unavailable(entry, &c.language);
            if row.button.isEnabled() && (lock_reason.is_some() || unavailable.is_some()) {
                self.move_focus(&row.button, &self.disclosure);
            }
            row.update(
                entry,
                (count - index - 1) as f64 * ROW_HEIGHT,
                unavailable,
                lock_reason,
            );
        }
        reordered
    }
}

impl SourceRow {
    fn new(d: &Delegate, parent: &NSView, id: &str) -> Self {
        let button = panel_button(
            d,
            parent,
            "",
            sel!(selectQuickSource:),
            rect(16., 0., WIDTH - 32., 30.),
        );
        button.setBordered(false);
        button.setAlignment(NSTextAlignment::Left);
        button.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        button.setFont(Some(&NSFont::systemFontOfSize(13.)));
        button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "voiceport.quick.source.{id}"
        ))));
        let reason = d.caption(parent, "", rect(16., 0., WIDTH - 32., 17.));
        single_line(&reason);
        reason.setHidden(true);
        Self {
            id: id.to_owned(),
            button,
            reason,
            title: String::new(),
            detail: String::new(),
            unavailable: None,
            lock_reason: None,
        }
    }

    fn update(
        &mut self,
        entry: &crate::local_models::Entry,
        y: f64,
        unavailable: Option<&str>,
        lock_reason: Option<&'static str>,
    ) {
        if self.title != entry.title || self.unavailable.as_deref() != unavailable {
            self.button.setTitle(&NSString::from_str(&entry.title));
            let label = if unavailable.is_some() {
                format!("{}，不可用", entry.title)
            } else {
                format!("切换到 {}", entry.title)
            };
            self.button
                .setAccessibilityLabel(Some(&NSString::from_str(&label)));
            self.reason.setHidden(unavailable.is_none());
            if let Some(reason) = unavailable {
                let text = NSString::from_str(&format!("不可用：{reason}"));
                self.reason.setStringValue(&text);
                self.reason.setToolTip(Some(&text));
            }
        }
        if self.title != entry.title
            || self.detail != entry.detail
            || self.unavailable.as_deref() != unavailable
            || self.lock_reason != lock_reason
        {
            let reason = unavailable.or(lock_reason);
            set_button_enabled(&self.button, reason.is_none());
            let tooltip = format!("{}\n{}", entry.title, reason.unwrap_or(&entry.detail));
            self.button.setToolTip(Some(&NSString::from_str(&tooltip)));
            self.button
                .setAccessibilityHelp(reason.map(NSString::from_str).as_deref());
            self.title.clone_from(&entry.title);
            self.detail.clone_from(&entry.detail);
            self.unavailable = unavailable.map(str::to_owned);
            self.lock_reason = lock_reason;
        }
        let button_y = y + if unavailable.is_some() { 16. } else { 7. };
        if self.button.frame().origin.y != button_y {
            self.button.setFrameOrigin(NSPoint::new(16., button_y));
        }
        if self.reason.frame().origin.y != y + 2. {
            self.reason.setFrameOrigin(NSPoint::new(16., y + 2.));
        }
    }
}

fn panel_button(
    d: &Delegate,
    view: &NSView,
    title: &str,
    action: objc2::runtime::Sel,
    frame: NSRect,
) -> Retained<NSButton> {
    let button = ScrollingButton::new(d.mtm(), frame);
    button.setTitle(&NSString::from_str(title));
    button.setBezelStyle(NSBezelStyle::Push);
    button.setControlSize(NSControlSize::Small);
    unsafe {
        button.setTarget(Some(d));
        button.setAction(Some(action));
    }
    view.addSubview(&button);
    button.into_super()
}

fn single_line(label: &NSTextField) {
    label.setMaximumNumberOfLines(1);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
}

fn set_label_text(label: &NSTextField, text: &str) -> bool {
    let text = NSString::from_str(text);
    if label.stringValue().isEqualToString(&text) {
        return false;
    }
    label.setStringValue(&text);
    true
}

fn set_setting_name(label: &NSTextField, name: Option<&NSString>) {
    label.setHidden(name.is_none());
    label.setAccessibilityElement(name.is_some());
    label.setAccessibilityLabel(name);
    label.setToolTip(name);
}

fn set_quick_value(label: &NSTextField, caption: &str, value: &str) -> bool {
    if !set_label_text(label, value) {
        return false;
    }
    let name = (!value.is_empty()).then(|| NSString::from_str(&format!("{caption}：{value}")));
    set_setting_name(label, name.as_deref());
    true
}

fn set_button_enabled(button: &NSButton, enabled: bool) {
    if button.isEnabled() != enabled {
        button.setEnabled(enabled);
    }
}

fn source_unavailable<'a>(
    entry: &'a crate::local_models::Entry,
    language: &str,
) -> Option<&'a str> {
    match &entry.source {
        Err(error) => Some(error),
        Ok(source) if !source_page::supports_language(source, language) => {
            Some("不支持当前听写语言，请在设置中更改语言。")
        }
        Ok(_) => None,
    }
}

fn can_select(c: &Controller, id: &str) -> bool {
    !c.busy()
        && !c.discovering()
        && !c.catalog_refresh_failed()
        && c.catalog
            .entries
            .iter()
            .any(|entry| entry.id == id && source_unavailable(entry, &c.language).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_caps_long_lists_and_keeps_recovery_above_source_actions() {
        let compact = PanelLayout::new(0, HEADER_HEIGHT, TOOLBAR_HEIGHT, 0., 0., 720.);
        assert_eq!(compact.document_height, compact.viewport_height);
        let long = PanelLayout::new(40, HEADER_HEIGHT, TOOLBAR_HEIGHT, 0., 0., 720.);
        assert_eq!(
            long.viewport_height,
            compact.viewport_height + 4. * ROW_HEIGHT
        );
        assert_eq!(
            long.document_height,
            compact.document_height + 40. * ROW_HEIGHT
        );

        let small = PanelLayout::new(40, HEADER_HEIGHT, TOOLBAR_HEIGHT, 0., 104., 260.);
        assert_eq!(small.viewport_height, 260. - SCREEN_MARGIN);
        assert_eq!(small.header_y, small.recovery_y + 104.);
        assert_eq!(small.sources_y, TOOLBAR_HEIGHT);
        assert_eq!(small.recovery_y, small.sources_y + 40. * ROW_HEIGHT);
        assert!(small.viewport_height >= HEADER_HEIGHT);
    }

    #[test]
    fn guidance_uses_selected_id_and_its_availability_diagnostic() {
        let mut c = Controller::new();
        assert!(source_guidance(&c).is_none());
        let mut unavailable = c.catalog.entries[0].clone();
        unavailable.id = "unavailable".into();
        unavailable.source = Err("未找到模型文件。".into());
        c.catalog.entries.push(unavailable);
        c.source_id = "unavailable".into();
        assert_eq!(
            source_guidance(&c),
            Some((Action::Source, "未找到模型文件。".into()))
        );
        c.catalog.entries.pop();
        assert_eq!(
            source_guidance(&c),
            Some((Action::Source, "已保存的来源不在当前列表中。".into()))
        );
        assert_eq!(c.source_id, "unavailable");
    }

    #[test]
    fn guidance_names_an_incompatible_language_and_a_supported_choice() {
        use crate::local_models::{Model, ModelKind, SessionSource};

        let mut c = Controller::new();
        c.catalog.entries[0].source = Ok(SessionSource::Local(Model {
            managed: false,
            kind: ModelKind::ParakeetUnified,
            directory: Default::default(),
            runtime: Default::default(),
            encoder: Default::default(),
            decoder: Default::default(),
            joiner: None,
            tokens: Default::default(),
        }));
        c.language = "zh".into();
        assert_eq!(
            source_guidance(&c),
            Some((
                Action::Language,
                "当前模型不支持「中文」，可改选「English」。".into()
            ))
        );
        assert!(!can_select(&c, crate::local_models::CHATGPT));
        for language in ["en", ""] {
            c.language = language.into();
            assert!(source_guidance(&c).is_none());
            assert!(can_select(&c, crate::local_models::CHATGPT));
        }
        assert_eq!(language_name(""), "自动检测");
    }

    #[test]
    fn selection_uses_available_stable_ids_and_respects_task_locks() {
        let mut c = Controller::new();
        let mut other = c.catalog.entries[0].clone();
        other.id = "other".into();
        c.catalog.entries.push(other);
        assert!(can_select(&c, "other"));
        assert!(!can_select(&c, "missing"));
        c.catalog.entries[1].source = Err("disabled".into());
        assert!(!can_select(&c, "other"));
        c.source_id = "other".into();
        assert_eq!(selected_title(&c), c.catalog.entries[1].title);
        c.catalog.entries[1].title = "Renamed source".into();
        assert_eq!(selected_title(&c), "Renamed source");
        c.source_id = "removed".into();
        assert_eq!(selected_title(&c), "removed");
        c.state.phase = Phase::Recording;
        assert!(!can_select(&c, crate::local_models::CHATGPT));
    }
}
