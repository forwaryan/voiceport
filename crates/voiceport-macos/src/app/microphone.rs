//! The input-device page presents observations from the shared audio lane.
//! Only an explicit level-test action can request audio capture here.
use super::*;
use objc2::rc::Weak;
use objc2_app_kit::NSAutoresizingMaskOptions as Mask;
use std::time::Instant;

mod presentation;
use presentation::{Activity, Catalog, Choice};

#[cfg(debug_assertions)]
pub(in crate::app) mod fixture;

pub(super) fn preference(defaults: &NSUserDefaults) -> Option<String> {
    defaults
        .stringForKey(ns_string!("microphoneDeviceUID"))
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn set_preference(c: &mut Controller, uid: Option<String>) {
    let defaults = NSUserDefaults::standardUserDefaults();
    if let Some(uid) = &uid {
        unsafe {
            defaults.setObject_forKey(
                Some(&NSString::from_str(uid)),
                ns_string!("microphoneDeviceUID"),
            );
        }
    } else {
        defaults.removeObjectForKey(ns_string!("microphoneDeviceUID"));
    }
    c.microphone_uid = uid;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Neutral,
    Accent,
    Good,
    Warning,
    Bad,
}

struct Row {
    label: Retained<NSTextField>,
    dot: Retained<NSBox>,
    value: Retained<NSTextField>,
    style: Cell<Option<(Tone, bool)>>,
}

struct Controls {
    root: Retained<NSView>,
    selection: Retained<NSPopUpButton>,
    refresh: Retained<NSButton>,
    inventory: Retained<NSTextField>,
    system: Row,
    permission: Row,
    activity: Row,
    actual: Row,
    test: Retained<NSButton>,
    level: Retained<NSTextField>,
}

pub(super) struct State {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    was_visible: Cell<bool>,
    catalog: RefCell<Catalog>,
    rows: RefCell<Vec<Choice>>,
    test_id: RefCell<Option<String>>,
    test_start_error: RefCell<Option<String>>,
    level_idle: Cell<Option<bool>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    pub(super) struct Panel;
    unsafe impl NSObjectProtocol for Panel {}
    impl Panel {
        #[unsafe(method(refreshMicrophones:))]
        fn refresh_action(&self, _sender: Option<&AnyObject>) {
            self.request_snapshot();
        }

        #[unsafe(method(chooseMicrophone:))]
        fn choose_action(&self, _sender: Option<&AnyObject>) {
            let index = self.controls().selection.indexOfSelectedItem() as usize;
            let choice = self.ivars().rows.borrow().get(index).cloned();
            let catalog = self.ivars().catalog.borrow();
            let Some(owner) = self.ivars().owner.load() else { return };
            let allowed = self.visible() && selection_allowed(&owner);
            owner.with_controller(|c| {
                if !allowed || c.busy() || c.audio_input_busy() {
                    return;
                }
                match choice {
                    Some(Choice::System) => set_preference(c, None),
                    Some(Choice::Device(device)) if catalog.can_choose(&device.uid, Instant::now()) => {
                        set_preference(c, Some(device.uid));
                    }
                    _ => {}
                }
            });
            drop(catalog);
            self.refresh();
        }

        #[unsafe(method(testMicrophoneLevel:))]
        fn test_action(&self, _sender: Option<&AnyObject>) {
            let Some(owner) = self.ivars().owner.load() else { return };
            let allowed = self.visible() && selection_allowed(&owner);
            owner.with_controller(|c| {
                if self.owns_running_test(c) {
                    c.stop_microphone_test();
                } else if allowed && !c.busy() && !c.audio_input_busy() {
                    let previous = c.last_microphone_test_id().map(str::to_owned);
                    c.start_microphone_test();
                    let id = c.last_microphone_test_id().filter(|id| Some(*id) != previous.as_deref());
                    self.ivars().test_id.replace(id.map(str::to_owned));
                    self.ivars().test_start_error.replace(
                        id.is_none().then(|| c.microphone_test_status().to_owned()),
                    );
                }
            });
            self.refresh();
        }
    }
);

impl Panel {
    fn controls(&self) -> &Controls {
        self.ivars().controls.get().unwrap()
    }

    pub(super) fn view(&self) -> Retained<NSView> {
        self.controls().root.clone()
    }

    pub(super) fn tab_views(&self) -> [&NSView; 3] {
        let ui = self.controls();
        [&ui.selection, &ui.refresh, &ui.test]
    }

    fn visible(&self) -> bool {
        let root = &self.controls().root;
        !root.isHiddenOrHasHiddenAncestor()
            && root
                .window()
                .is_some_and(|w| w.isVisible() && !w.isMiniaturized())
    }

    fn stop_owned_test(&self, owner: &Delegate) {
        owner.with_controller(|c| {
            if self.owns_running_test(c) {
                c.stop_microphone_test();
            }
        });
    }

    fn owns_running_test(&self, c: &Controller) -> bool {
        c.microphone_test_id()
            .is_some_and(|running| Some(running) == self.ivars().test_id.borrow().as_deref())
    }

    fn request_snapshot(&self) {
        self.ivars().catalog.borrow_mut().request();
        self.refresh();
    }

    pub(super) fn refresh(&self) {
        let Some(owner) = self.ivars().owner.load() else {
            return;
        };
        let visible = self.visible();
        let was_visible = self.ivars().was_visible.replace(visible);
        if !visible {
            if was_visible {
                self.ivars().catalog.borrow_mut().suspend();
                self.stop_owned_test(&owner);
            }
            return;
        }
        self.refresh_visible(&owner, was_visible);
    }

    fn refresh_visible(&self, owner: &Delegate, was_visible: bool) {
        let ui = self.controls();
        let slot = owner.ivars().controller.borrow();
        let Some(c) = slot.as_ref() else {
            return;
        };
        let allowed = selection_allowed(owner);
        let mut catalog = self.ivars().catalog.borrow_mut();
        if !was_visible {
            catalog.request();
        }
        let can_read = allowed && c.state.phase != Phase::Permissions && !c.audio_input_busy();
        catalog.poll(can_read, || c.input_device_snapshot());
        let now = Instant::now();
        let (choices, index) = catalog.choices(c.microphone_uid.as_deref(), now);
        if *self.ivars().rows.borrow() != choices {
            ui.selection.removeAllItems();
            for row in &choices {
                ui.selection
                    .addItemWithTitle(&NSString::from_str(&row.label()));
            }
            self.ivars().rows.replace(choices);
        }
        if ui.selection.indexOfSelectedItem() != index as isize {
            ui.selection.selectItemAtIndex(index as isize);
        }

        let available = allowed && !c.busy() && !c.audio_input_busy();
        if ui.selection.isEnabled() != available {
            ui.selection.setEnabled(available);
        }
        let can_request = !catalog.requested();
        if ui.refresh.isEnabled() != can_request {
            ui.refresh.setEnabled(can_request);
        }
        let owns_test = self.owns_running_test(c);
        if ui.test.isEnabled() != (owns_test || available) {
            ui.test.setEnabled(owns_test || available);
        }
        let title = if owns_test {
            ns_string!("停止测试")
        } else {
            ns_string!("测试电平 · 10 秒")
        };
        if &*ui.test.title() != title {
            ui.test.setTitle(title);
        }

        let route = c.microphone_route();
        let activity = Activity::read(c, catalog.reading(), route.is_some());
        set_label(&ui.inventory, &catalog.note(now));
        let (system_label, system_value) = catalog.system_parts(now);
        let (tone, placeholder) = system_tone(&system_label, &system_value);
        set_row(&ui.system, &system_label, &system_value, tone, placeholder);
        let (permission_label, permission_value) = catalog.permission_parts(now);
        let (tone, placeholder) = permission_tone(&permission_label, &permission_value);
        set_row(
            &ui.permission,
            &permission_label,
            &permission_value,
            tone,
            placeholder,
        );
        let (activity_label, activity_value) = activity.parts();
        let (tone, placeholder) = activity_tone(&activity);
        set_row(
            &ui.activity,
            activity_label,
            activity_value,
            tone,
            placeholder,
        );
        let (actual_label, actual_value) = activity.actual_parts(route.as_deref());
        let (tone, placeholder) = actual_tone(actual_label, &actual_value);
        set_row(&ui.actual, actual_label, &actual_value, tone, placeholder);
        let test_id = self.ivars().test_id.borrow();
        let start_error = self.ivars().test_start_error.borrow();
        set_level(
            &ui.level,
            &presentation::test_result(c, test_id.as_deref(), start_error.as_deref(), now),
            &self.ivars().level_idle,
        );
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_refresh(&self, request: bool) -> bool {
        let Some(owner) = self.ivars().owner.load() else {
            return false;
        };
        if request {
            self.ivars().catalog.borrow_mut().request();
        }
        let was_visible = self.ivars().was_visible.replace(true);
        self.refresh_visible(&owner, was_visible);
        !self.ivars().catalog.borrow().requested()
    }

    pub(super) fn close(&self) {
        if let Some(owner) = self.ivars().owner.load() {
            self.stop_owned_test(&owner);
        }
    }
}

pub(super) fn selection_allowed(owner: &Delegate) -> bool {
    !owner.settings_locked()
        && !owner.ivars().quitting.get()
        && owner.ivars().permission_rx.borrow().is_none()
        && owner.ivars().pending_hotkey.borrow().is_none()
        && !owner.ivars().control.borrow().preparing()
}

fn tone_color(tone: Tone) -> Retained<NSColor> {
    match tone {
        Tone::Neutral => NSColor::secondaryLabelColor(),
        Tone::Accent => NSColor::controlAccentColor(),
        Tone::Good => NSColor::systemGreenColor(),
        Tone::Warning => NSColor::systemOrangeColor(),
        Tone::Bad => NSColor::systemRedColor(),
    }
}

fn system_tone(label: &str, value: &str) -> (Tone, bool) {
    if label.contains("旧快照") || value.starts_with("无法确认") {
        (Tone::Warning, false)
    } else if value == "尚未确认" {
        (Tone::Neutral, true)
    } else {
        (Tone::Accent, false)
    }
}

fn permission_tone(label: &str, value: &str) -> (Tone, bool) {
    if label.contains("旧快照") || value.starts_with("无法确认") {
        (Tone::Warning, false)
    } else {
        match value {
            "已允许" => (Tone::Good, false),
            "已拒绝，可在系统设置中更改" => (Tone::Bad, false),
            "尚未授权" | "受系统限制" => (Tone::Warning, false),
            _ => (Tone::Neutral, true),
        }
    }
}

fn activity_tone(activity: &Activity) -> (Tone, bool) {
    match activity {
        Activity::Idle => (Tone::Neutral, true),
        Activity::Recording | Activity::Testing => (Tone::Good, false),
        Activity::Reading | Activity::Opening | Activity::TestOpening => (Tone::Accent, false),
        Activity::Permission
        | Activity::Recovering
        | Activity::Stopping
        | Activity::Releasing
        | Activity::OtherWork => (Tone::Warning, false),
    }
}

fn actual_tone(label: &str, value: &str) -> (Tone, bool) {
    if value == "当前无录音输入" {
        (Tone::Neutral, true)
    } else if value.starts_with("等待替代设备") || label == "停止前的录音输入" {
        (Tone::Warning, false)
    } else {
        (Tone::Good, false)
    }
}

fn set_label(control: &NSTextField, value: &str) {
    if control.stringValue().to_string() != value {
        let value = NSString::from_str(value);
        control.setStringValue(&value);
        control.setToolTip(Some(&value));
    }
}

fn set_row(row: &Row, label: &str, value: &str, tone: Tone, placeholder: bool) {
    if row.label.stringValue().to_string() != label {
        row.label.setStringValue(&NSString::from_str(label));
    }
    if row.value.stringValue().to_string() != value {
        row.value.setStringValue(&NSString::from_str(value));
    }
    let full = format!("{label}：{value}");
    if row
        .value
        .toolTip()
        .is_none_or(|tip| tip.to_string() != full)
    {
        let text = NSString::from_str(&full);
        row.value.setToolTip(Some(&text));
        row.value.setAccessibilityLabel(Some(&text));
    }
    let style = (tone, placeholder);
    if row.style.get() != Some(style) {
        row.style.set(Some(style));
        row.dot.setFillColor(&tone_color(tone));
        let color = if placeholder {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        };
        row.value.setTextColor(Some(&color));
    }
}

fn set_level(control: &NSTextField, value: &str, idle_state: &Cell<Option<bool>>) {
    if control.stringValue().to_string() != value {
        let text = NSString::from_str(value);
        control.setStringValue(&text);
        control.setToolTip(Some(&text));
        control.setAccessibilityLabel(Some(&text));
    }
    let idle = value == presentation::TEST_DESCRIPTION;
    if idle_state.get() != Some(idle) {
        idle_state.set(Some(idle));
        control.setFont(Some(&NSFont::systemFontOfSize(if idle {
            11.
        } else {
            12.
        })));
        let color = if idle {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        };
        control.setTextColor(Some(&color));
    }
}

fn card(owner: &Delegate, root: &NSView, frame: NSRect, id: &NSString) -> Retained<NSView> {
    let card = NSView::initWithFrame(NSView::alloc(owner.mtm()), frame);
    card.setAccessibilityElement(false);
    card.setAccessibilityIdentifier(Some(id));
    root.addSubview(&card);
    let surface = owner.surface(&card, card.bounds());
    surface.setAccessibilityElement(false);
    surface.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
    card
}

const STATUS_LABEL_WIDTH: f64 = 132.;
const STATUS_DOT_GAP: f64 = 4.;
const STATUS_VALUE_GAP: f64 = 6.;

fn status_row(
    owner: &Delegate,
    card: &NSView,
    x: f64,
    y: f64,
    width: f64,
    label: &str,
    id: &NSString,
) -> Row {
    let label_field = owner.label(card, label, rect(x, y + 4., STATUS_LABEL_WIDTH, 16.), 12.);
    label_field.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label_field.setUsesSingleLineMode(true);
    label_field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label_field.setMaximumNumberOfLines(1);
    label_field.setAccessibilityElement(false);
    let dot_x = x + STATUS_LABEL_WIDTH + STATUS_DOT_GAP;
    let dot = NSBox::initWithFrame(NSBox::alloc(owner.mtm()), rect(dot_x, y + 8., 8., 8.));
    dot.setBoxType(NSBoxType::Custom);
    dot.setTitlePosition(NSTitlePosition::NoTitle);
    dot.setBorderWidth(0.);
    dot.setCornerRadius(4.);
    dot.setAccessibilityElement(false);
    card.addSubview(&dot);
    let value_x = dot_x + 8. + STATUS_VALUE_GAP;
    let value = owner.label(
        card,
        "",
        rect(value_x, y + 3., width - (value_x - x), 18.),
        13.,
    );
    value.setUsesSingleLineMode(true);
    value.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    value.setMaximumNumberOfLines(1);
    value.setAccessibilityIdentifier(Some(id));
    value.setAutoresizingMask(Mask::ViewWidthSizable);
    Row {
        label: label_field,
        dot,
        value,
        style: Cell::new(None),
    }
}

pub(super) fn build(owner: &Delegate, frame: NSRect) -> Retained<Panel> {
    let mtm = owner.mtm();
    let panel = Panel::alloc(mtm).set_ivars(State {
        owner: Weak::new(owner),
        controls: OnceCell::new(),
        was_visible: Cell::new(false),
        catalog: RefCell::default(),
        rows: RefCell::default(),
        test_id: RefCell::default(),
        test_start_error: RefCell::default(),
        level_idle: Cell::new(None),
    });
    let panel: Retained<Panel> = unsafe { msg_send![super(panel), init] };
    let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
    root.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
    let width = frame.size.width;
    let height = frame.size.height;
    let wide = Mask::ViewWidthSizable;
    let top_wide = Mask::ViewMinYMargin | wide;
    let heading = owner.label(
        &root,
        "听写输入偏好",
        rect(16., height - 32., width - 32., 22.),
        17.,
    );
    heading.setFont(Some(&NSFont::systemFontOfSize_weight(17., unsafe {
        NSFontWeightSemibold
    })));
    heading.setAutoresizingMask(top_wide);

    let card_width = width - 32.;
    let heading_width = card_width - 32.;
    let section_heading = |parent: &NSView, text: &str, y: f64, width: f64| {
        let heading = owner.label(parent, text, rect(16., y, width, 16.), 13.);
        heading.setFont(Some(&NSFont::systemFontOfSize_weight(13., unsafe {
            NSFontWeightSemibold
        })));
        heading.setAutoresizingMask(wide);
        heading
    };

    let card1_height = 80.;
    let card1 = card(
        owner,
        &root,
        rect(16., height - 40. - card1_height, card_width, card1_height),
        ns_string!("voiceport.microphone.device-card"),
    );
    card1.setAutoresizingMask(top_wide);
    let _ = section_heading(&card1, "输入设备", card1_height - 22., heading_width);
    let selection = owner.popup(
        &card1,
        &[],
        sel!(chooseMicrophone:),
        rect(16., 24., card_width - 152., 30.),
    );
    selection.setAutoresizingMask(wide);
    selection.setAccessibilityLabel(Some(ns_string!("听写麦克风偏好")));
    selection.setAccessibilityIdentifier(Some(ns_string!("voiceport.microphone.preference")));
    let refresh = owner.button(
        &card1,
        "刷新设备",
        sel!(refreshMicrophones:),
        card_width - 128.,
        23.,
        112.,
    );
    refresh.setAutoresizingMask(Mask::ViewMinXMargin);
    let inventory = owner.caption(&card1, "", rect(16., 6., card_width - 32., 14.));
    inventory.setAutoresizingMask(wide);
    inventory.setUsesSingleLineMode(true);
    inventory.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    inventory.setMaximumNumberOfLines(1);

    let card2_height = 127.;
    let card2_top = height - 40. - card1_height - 8.;
    let card2 = card(
        owner,
        &root,
        rect(16., card2_top - card2_height, card_width, card2_height),
        ns_string!("voiceport.microphone.status-card"),
    );
    card2.setAutoresizingMask(top_wide);
    let _ = section_heading(&card2, "当前状态", card2_height - 22., heading_width);
    let row_width = card_width - 32.;
    let system = status_row(
        owner,
        &card2,
        16.,
        77.,
        row_width,
        "系统默认输入",
        ns_string!("voiceport.microphone.system-input"),
    );
    let permission = status_row(
        owner,
        &card2,
        16.,
        53.,
        row_width,
        "麦克风授权",
        ns_string!("voiceport.microphone.permission"),
    );
    let activity = status_row(
        owner,
        &card2,
        16.,
        29.,
        row_width,
        "音频状态",
        ns_string!("voiceport.microphone.activity"),
    );
    let actual = status_row(
        owner,
        &card2,
        16.,
        5.,
        row_width,
        "实际录音输入",
        ns_string!("voiceport.microphone.actual-route"),
    );

    let card3_height = 129.;
    let card3_top = card2_top - card2_height - 8.;
    let card3 = card(
        owner,
        &root,
        rect(16., card3_top - card3_height, card_width, card3_height),
        ns_string!("voiceport.microphone.test-card"),
    );
    card3.setAutoresizingMask(wide);
    let _ = section_heading(&card3, "电平测试", 99., heading_width - 160.);
    let test = owner.button(
        &card3,
        "测试电平 · 10 秒",
        sel!(testMicrophoneLevel:),
        card_width - 168.,
        91.,
        152.,
    );
    test.setAutoresizingMask(Mask::ViewMinXMargin);
    test.setAccessibilityIdentifier(Some(ns_string!("voiceport.microphone.test")));
    let level = owner.label(&card3, "", rect(16., 7., card_width - 32., 80.), 12.);
    level.setAutoresizingMask(wide);
    level.setMaximumNumberOfLines(5);
    level.setAccessibilityIdentifier(Some(ns_string!("voiceport.microphone.level")));
    unsafe {
        selection.setTarget(Some(&*panel));
        refresh.setTarget(Some(&*panel));
        test.setTarget(Some(&*panel));
    }
    panel
        .ivars()
        .controls
        .set(Controls {
            root,
            selection,
            refresh,
            inventory,
            system,
            permission,
            activity,
            actual,
            test,
            level,
        })
        .ok();
    panel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_tones_cover_stale_unknown_and_stopping_states() {
        assert_eq!(
            system_tone("系统默认输入（旧快照）", "Synthetic input 1"),
            (Tone::Warning, false)
        );
        assert_eq!(
            system_tone("系统默认输入", "无法确认。读取失败"),
            (Tone::Warning, false)
        );
        assert_eq!(
            system_tone("系统默认输入", "尚未确认"),
            (Tone::Neutral, true)
        );
        assert_eq!(
            system_tone("系统默认输入", "Synthetic input 1"),
            (Tone::Accent, false)
        );
        assert_eq!(
            permission_tone("麦克风授权（旧快照）", "已允许"),
            (Tone::Warning, false)
        );
        assert_eq!(
            permission_tone("麦克风授权", "无法确认"),
            (Tone::Warning, false)
        );
        assert_eq!(permission_tone("麦克风授权", "已允许"), (Tone::Good, false));
        assert_eq!(
            permission_tone("麦克风授权", "已拒绝，可在系统设置中更改"),
            (Tone::Bad, false)
        );
        assert_eq!(
            permission_tone("麦克风授权", "尚未授权"),
            (Tone::Warning, false)
        );
        assert_eq!(
            permission_tone("麦克风授权", "受系统限制"),
            (Tone::Warning, false)
        );
        assert_eq!(
            permission_tone("麦克风授权", "尚未确认"),
            (Tone::Neutral, true)
        );
        assert_eq!(
            actual_tone("停止前的录音输入", "Synthetic input 1"),
            (Tone::Warning, false)
        );
        assert_eq!(
            actual_tone("实际录音输入", "当前无录音输入"),
            (Tone::Neutral, true)
        );
        assert_eq!(activity_tone(&Activity::Stopping), (Tone::Warning, false));
    }
}
