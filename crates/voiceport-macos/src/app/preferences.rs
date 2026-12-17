//! The existing settings stay in one native scroll view, grouped by task.
use super::*;

const HEADER_HEIGHT: f64 = 40.;
const SECTION_GAP: f64 = 10.;
const POPUP_WIDTH: f64 = 184.;

use NSAutoresizingMaskOptions as Resize;

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct SettingsDocument;

    impl SettingsDocument {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

pub(super) fn reveal_focused_control(view: &NSView) {
    if view
        .enclosingScrollView()
        .and_then(|scroll| scroll.documentView())
        .is_some_and(|doc| doc.downcast::<SettingsDocument>().is_ok())
    {
        view.scrollRectToVisible(view.bounds());
    }
}

fn pin_right(view: &NSView) {
    view.setAutoresizingMask(Resize::ViewMinXMargin);
}

pub(super) struct InputSlots {
    pub(super) self_check: Retained<NSView>,
    pub(super) input_device: Retained<NSView>,
}

fn anchor(
    parent: &NSView,
    mtm: MainThreadMarker,
    frame: NSRect,
    id: &NSString,
) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
    view.setAccessibilityIdentifier(Some(id));
    parent.addSubview(&view);
    view
}

impl Delegate {
    pub(super) fn build_settings_page(&self, page: &NSView) {
        let mtm = self.mtm();
        let bounds = page.bounds();
        let width = bounds.size.width;
        let height = bounds.size.height;
        let title = self.label(page, "偏好设置", rect(0., height - 30., width, 28.), 21.);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(21., unsafe {
            NSFontWeightSemibold
        })));
        title.setAutoresizingMask(Resize::ViewMinYMargin | Resize::ViewWidthSizable);

        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(0., 0., width, (height - HEADER_HEIGHT).max(1.)),
        );
        scroll.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.scroll")));
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(false);
        scroll.setScrollerStyle(NSScrollerStyle::Legacy);
        scroll.setDrawsBackground(false);
        scroll.setAutoresizingMask(Resize::ViewWidthSizable | Resize::ViewHeightSizable);
        page.addSubview(&scroll);
        let groups = [
            (
                234.,
                "听写与快捷键",
                ns_string!("voiceport.settings.dictation"),
                Self::build_dictation_preferences as fn(&Self, &NSView),
            ),
            (
                158.,
                "输入与权限",
                ns_string!("voiceport.settings.input"),
                Self::build_input_preferences,
            ),
            (
                132.,
                "词典、场景与输出",
                ns_string!("voiceport.settings.output"),
                Self::build_output_preferences,
            ),
            (
                106.,
                "来源与模型",
                ns_string!("voiceport.settings.sources"),
                Self::build_source_preferences,
            ),
        ];
        let document_height = groups
            .iter()
            .map(|group| group.0 + SECTION_GAP)
            .sum::<f64>();
        let frame = rect(0., 0., scroll.contentSize().width - 6., document_height);
        let doc: Retained<SettingsDocument> =
            unsafe { msg_send![SettingsDocument::alloc(mtm), initWithFrame: frame] };
        doc.setAutoresizingMask(Resize::ViewWidthSizable);
        scroll.setDocumentView(Some(&doc));

        let mut y = 0.;
        for (height, title, id, build) in groups {
            let section = self.section(&doc, y, height, title, id);
            build(self, &section);
            y += height + SECTION_GAP;
        }
    }

    fn section(
        &self,
        document: &NSView,
        y: f64,
        height: f64,
        title: &str,
        id: &NSString,
    ) -> Retained<NSView> {
        let width = document.bounds().size.width;
        let section = anchor(document, self.mtm(), rect(0., y, width, height), id);
        section.setAutoresizingMask(Resize::ViewWidthSizable);
        let background = self.surface(&section, section.bounds());
        background.setFillColor(&material::group_fill());
        background.setCornerRadius(8.);
        background.setAccessibilityElement(false);
        background.setAutoresizingMask(Resize::ViewWidthSizable);
        let heading = self.label(
            &section,
            title,
            rect(16., height - 30., width - 32., 22.),
            15.,
        );
        heading.setFont(Some(&NSFont::systemFontOfSize_weight(15., unsafe {
            NSFontWeightSemibold
        })));
        heading.setAutoresizingMask(Resize::ViewWidthSizable);
        section
    }

    fn build_dictation_preferences(&self, section: &NSView) {
        let right = section.bounds().size.width - 16.;
        let popup_x = right - POPUP_WIDTH;
        let caption_width = popup_x - 28.;
        self.label(section, "录音就绪提示音", rect(16., 171., 280., 20.), 13.);
        self.caption(
            section,
            "收到首个音频帧时播放系统提示音。",
            rect(16., 154., 295., 17.),
        );
        let ready = NSSwitch::initWithFrame(
            NSSwitch::alloc(self.mtm()),
            rect(right - 42., 158., 42., 28.),
        );
        pin_right(&ready);
        ready.setState(status_overlay::checked(self.recording_ready_cue_enabled()));
        unsafe {
            ready.setTarget(Some(self));
            ready.setAction(Some(sel!(setRecordingReadyCue:)));
        }
        ready.setAccessibilityLabel(Some(ns_string!("录音就绪提示音")));
        ready
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.recording-ready-cue")));
        section.addSubview(&ready);
        let _ = self.ivars().recording_ready_cue_switch.set(ready);

        self.label(section, "快捷键模式", rect(16., 126., 275., 20.), 13.);
        self.caption(
            section,
            "按住说话仅影响全局快捷键，菜单按钮仍可开始或停止。",
            rect(16., 109., caption_width, 17.),
        )
        .setAutoresizingMask(Resize::ViewWidthSizable);
        let mode = self.popup(
            section,
            &["按一下切换（默认）", "按住说话"],
            sel!(selectShortcutMode:),
            rect(popup_x, 112., POPUP_WIDTH, 30.),
        );
        pin_right(&mode);
        mode.setAccessibilityLabel(Some(ns_string!("快捷键模式")));
        mode.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcutMode")));
        mode.selectItemAtIndex(self.ivars().shortcut_mode.get().index());
        let _ = self.ivars().shortcut_mode_control.set(mode);

        self.label(section, "听写快捷键", rect(16., 81., 96., 20.), 13.);
        let help = self.button(
            section,
            "快捷键帮助…",
            sel!(showShortcutHelp:),
            108.,
            78.,
            110.,
        );
        help.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcut.help")));
        let _ = self.ivars().shortcut_help.set(help);
        let feedback = self.caption(
            section,
            "选择预设，或点自定义后试按组合键。",
            rect(16., 52., caption_width, 29.),
        );
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        let _ = self.ivars().shortcut_feedback.set(feedback);
        let shortcut = self.popup(
            section,
            &["⌃⌥空格", "⌃⇧空格", "自定义…"],
            sel!(cycleShortcut:),
            rect(popup_x, 67., POPUP_WIDTH, 30.),
        );
        pin_right(&shortcut);
        shortcut.setAccessibilityLabel(Some(ns_string!("听写快捷键")));
        shortcut.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcut")));
        let _ = self.ivars().shortcut.set(shortcut);

        self.label(section, "识别语言", rect(16., 31., 275., 20.), 13.);
        self.caption(
            section,
            "选择模型或服务支持的语言。",
            rect(16., 14., 275., 17.),
        );
        let language = self.popup(
            section,
            &voiceport_core::language::LANGUAGES
                .iter()
                .map(|(_, name)| *name)
                .collect::<Vec<_>>(),
            sel!(cycleLanguage:),
            rect(popup_x, 17., POPUP_WIDTH, 30.),
        );
        pin_right(&language);
        language.setAccessibilityLabel(Some(ns_string!("识别语言")));
        let _ = self.ivars().language.set(language);
    }

    fn build_output_preferences(&self, section: &NSView) {
        let iv = self.ivars();
        let width = section.bounds().size.width;
        for (setting, title, action, y) in [
            (
                &iv.dictionary_settings,
                "个人词典与输出",
                sel!(showPersonalDictionary:),
                69.,
            ),
            (
                &iv.preset_settings,
                "听写场景",
                sel!(showDictationPresets:),
                38.,
            ),
            (
                &iv.app_rules_settings,
                "应用输出规则",
                sel!(showDictationAppRules:),
                7.,
            ),
        ] {
            let separator = NSBox::initWithFrame(
                NSBox::alloc(self.mtm()),
                rect(16., y + 30., width - 32., 1.),
            );
            separator.setBoxType(NSBoxType::Separator);
            separator.setAutoresizingMask(Resize::ViewWidthSizable);
            section.addSubview(&separator);
            let chevron = self.icon(
                section,
                "chevron.right",
                rect(width - 29., y + 9., 12., 12.),
            );
            chevron.setAccessibilityElement(false);
            pin_right(&chevron);
            let button = self.button(section, title, action, 16., y, width - 32.);
            button.setFrameSize(NSSize::new(width - 32., 30.));
            button.setBordered(false);
            button.setContentTintColor(Some(&NSColor::labelColor()));
            button.setAlignment(NSTextAlignment::Left);
            button.setAutoresizingMask(Resize::ViewWidthSizable);
            let _ = setting.set(button);
        }
    }

    fn build_input_preferences(&self, section: &NSView) {
        let right = section.bounds().size.width - 16.;
        self.label(section, "自动输入到原光标", rect(16., 98., 300., 20.), 13.);
        self.caption(
            section,
            "停止后，将文字送回开始时的输入位置。",
            rect(16., 81., 330., 17.),
        );
        let automatic = NSSwitch::initWithFrame(
            NSSwitch::alloc(self.mtm()),
            rect(right - 42., 86., 42., 28.),
        );
        pin_right(&automatic);
        unsafe {
            automatic.setTarget(Some(self));
            automatic.setAction(Some(sel!(toggleAutomatic:)));
        }
        automatic.setAccessibilityLabel(Some(ns_string!("自动输入到原光标")));
        section.addSubview(&automatic);
        let _ = self.ivars().automatic.set(automatic);

        self.label(section, "辅助功能", rect(16., 56., 300., 20.), 13.);
        self.caption(
            section,
            "允许 VoicePort 将文字输入其他应用。",
            rect(16., 39., 330., 17.),
        );
        let accessibility = self.button(
            section,
            "未授权 · 设置",
            sel!(requestAccessibility:),
            right - 116.,
            46.,
            116.,
        );
        pin_right(&accessibility);
        accessibility.setAccessibilityLabel(Some(ns_string!("辅助功能未授权，前往系统设置")));
        let status = self.label(section, "已授权", rect(right - 116., 52., 116., 20.), 13.);
        status.setAlignment(NSTextAlignment::Right);
        status.setAccessibilityElement(true);
        status.setAccessibilityLabel(Some(ns_string!("辅助功能已授权")));
        status.setHidden(true);
        pin_right(&status);
        let _ = self.ivars().accessibility.set(accessibility);
        let _ = self.ivars().accessibility_status.set(status);
        if let Some(c) = self.ivars().controller.borrow().as_ref() {
            self.refresh_accessibility_preference(c.accessibility_trusted());
        }
        let prepare = self.button(
            section,
            "检查麦克风与语音权限…",
            sel!(preparePermissions:),
            16.,
            5.,
            200.,
        );
        prepare.setAlignment(NSTextAlignment::Left);

        // Integration points: each slot accepts its own button/control at local
        // (0, 0), without moving the other rows or adding to the shared shell.
        let device_x = right - 140.;
        let checks_x = (prepare.frame().max().x + device_x - 140.) / 2.;
        let _ = self.ivars().prepare_permissions.set(prepare);
        let slots = InputSlots {
            self_check: anchor(
                section,
                self.mtm(),
                rect(checks_x, 5., 140., 32.),
                ns_string!("voiceport.settings.input.selfCheckSlot"),
            ),
            input_device: anchor(
                section,
                self.mtm(),
                rect(device_x, 5., 140., 32.),
                ns_string!("voiceport.settings.input.deviceSlot"),
            ),
        };
        slots
            .self_check
            .setAutoresizingMask(Resize::ViewMinXMargin | Resize::ViewMaxXMargin);
        pin_right(&slots.input_device);
        self.button(
            &slots.self_check,
            "首次使用与自检…",
            sel!(showFirstRunChecks:),
            0.,
            0.,
            140.,
        )
        .setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.input.selfCheck")));
        self.button(
            &slots.input_device,
            "麦克风…",
            sel!(microphoneSettings:),
            0.,
            0.,
            140.,
        )
        .setAccessibilityIdentifier(Some(ns_string!("voiceport.microphone.open")));
        let _ = self.ivars().settings_input_slots.set(slots);
    }

    fn build_source_preferences(&self, section: &NSView) {
        let width = section.bounds().size.width;
        let current = self.label(
            section,
            "当前来源：正在读取…",
            rect(16., 42., width - 32., 22.),
            13.,
        );
        current.setAutoresizingMask(Resize::ViewWidthSizable);
        current.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        current.setAccessibilityElement(true);
        current.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.source.current")));
        let _ = self.ivars().source_current.set(current);
        if let Some(c) = self.ivars().controller.borrow().as_ref() {
            self.refresh_source_preference(c);
        }
        let sources = self.button(section, "打开转写来源…", sel!(showSources:), 16., 8., 132.);
        sources.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.source.open")));
        let _ = self.ivars().open_sources.set(sources);
        let models = self.button(section, "语音模型…", sel!(manageModels:), 154., 8., 100.);
        models.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.open")));
        let _ = self.ivars().manage_models.set(models);
    }

    pub(super) fn refresh_source_preference(&self, c: &Controller) {
        if let Some(label) = self.ivars().source_current.get() {
            let title = c
                .catalog
                .entries
                .iter()
                .find(|entry| entry.id == c.source_id)
                .map_or(c.source_id.as_str(), |entry| entry.title.as_str());
            let current = NSString::from_str(&format!("当前来源：{title}"));
            if *label.stringValue() != *current {
                label.setStringValue(&current);
                label.setAccessibilityLabel(Some(&current));
                label.setToolTip(Some(&current));
            }
        }
    }

    pub(super) fn show_shortcut_help(&self) {
        let Some(window) = self.ivars().window.get() else {
            return;
        };
        if self.ivars().quitting.get() || window.attachedSheet().is_some() {
            return;
        }
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("重贴最近听写"));
        let detail = if self.ivars().repaste_hotkey.borrow().is_some() {
            ns_string!(
                "在目标输入框放好光标或选区，再按 ⌃⌥⇧V 重贴最近听写。请检查原输入框里的文字。"
            )
        } else {
            ns_string!("⌃⌥⇧V 未注册。可从菜单栏右键菜单复制最近听写，再手动粘贴。")
        };
        alert.setInformativeText(detail);
        alert.addButtonWithTitle(ns_string!("好"));
        alert.beginSheetModalForWindow_completionHandler(window, None);
    }

    pub(super) fn refresh_accessibility_preference(&self, trusted: bool) {
        let iv = self.ivars();
        if let (Some(button), Some(status)) =
            (iv.accessibility.get(), iv.accessibility_status.get())
        {
            button.setHidden(trusted);
            status.setHidden(!trusted);
        }
    }
}

/// Check the production settings view at its current size without changing the scroll position.
#[cfg(debug_assertions)]
pub(super) fn assert_layout(delegate: &Delegate, page: &NSView) -> Retained<NSScrollView> {
    use std::collections::BTreeSet;
    fn contains(outer: NSRect, inner: NSRect) -> bool {
        outer.origin.x <= inner.origin.x
            && outer.origin.y <= inner.origin.y
            && outer.max().x >= inner.max().x
            && outer.max().y >= inner.max().y
    }
    fn assert_button_title_fits(button: &NSButton) {
        let title = button.title();
        let needed = button.cell().unwrap().cellSize().width;
        assert!(
            button.frame().size.width >= needed,
            "{title} button is narrower than its native cell ({needed} points)"
        );
    }
    fn assert_row_spacing(views: &[&NSView]) {
        for pair in views.windows(2) {
            assert!(pair[1].frame().origin.x - pair[0].frame().max().x >= 4.);
        }
    }
    fn identifier(view: &NSView) -> String {
        NSAccessibility::accessibilityIdentifier(view)
            .unwrap()
            .to_string()
    }
    let size = page.bounds().size;
    let scroll = page
        .subviews()
        .lastObject()
        .unwrap()
        .downcast::<NSScrollView>()
        .unwrap();
    let doc = scroll.documentView().unwrap();
    let sections = doc.subviews();
    assert_eq!(sections.len(), 4);
    let clip = scroll.contentView();
    assert!(scroll.hasVerticalScroller() && !scroll.hasHorizontalScroller());
    assert_eq!(
        scroll.frame(),
        rect(0., 0., size.width, size.height - HEADER_HEIGHT)
    );
    assert_eq!(clip.bounds().size.width - doc.frame().size.width, 6.);
    let mut ids = BTreeSet::new();
    for section in sections.iter() {
        let local_bounds = section.bounds();
        assert!(contains(doc.bounds(), section.frame()));
        ids.insert(identifier(&section));
        for child in section.subviews().iter() {
            assert!(
                contains(local_bounds, child.frame()),
                "child {:?} outside {:?}",
                child.frame(),
                local_bounds
            );
            if let Some(button) = child.downcast_ref::<NSButton>() {
                assert_button_title_fits(button);
            }
        }
    }
    assert_eq!(
        ids,
        [
            "voiceport.settings.dictation",
            "voiceport.settings.input",
            "voiceport.settings.output",
            "voiceport.settings.sources"
        ]
        .map(str::to_string)
        .into_iter()
        .collect()
    );
    for index in 1..sections.len() {
        let previous = sections.objectAtIndex(index - 1).frame();
        let current = sections.objectAtIndex(index).frame();
        assert_eq!(current.origin.y - previous.max().y, SECTION_GAP);
    }
    let iv = delegate.ivars();
    let mode = iv.shortcut_mode_control.get().unwrap();
    for popup in [iv.shortcut.get().unwrap(), iv.language.get().unwrap()] {
        assert_eq!(popup.frame().origin.x, mode.frame().origin.x);
        assert_eq!(popup.frame().size.width, mode.frame().size.width);
    }
    let source_link = iv.open_sources.get().unwrap();
    assert_eq!(source_link.action(), Some(sel!(showSources:)));
    assert_eq!(identifier(source_link), "voiceport.settings.source.open");
    let slots = iv.settings_input_slots.get().unwrap();
    assert_row_spacing(&[
        iv.prepare_permissions.get().unwrap(),
        &slots.self_check,
        &slots.input_device,
    ]);
    assert_row_spacing(&[source_link, iv.manage_models.get().unwrap()]);
    assert_eq!(
        identifier(&slots.self_check),
        "voiceport.settings.input.selfCheckSlot"
    );
    assert_eq!(
        identifier(&slots.input_device),
        "voiceport.settings.input.deviceSlot"
    );
    for (slot, title, id, action) in [
        (
            &slots.self_check,
            "首次使用与自检…",
            "voiceport.settings.input.selfCheck",
            sel!(showFirstRunChecks:),
        ),
        (
            &slots.input_device,
            "麦克风…",
            "voiceport.microphone.open",
            sel!(microphoneSettings:),
        ),
    ] {
        assert_eq!(slot.subviews().len(), 1);
        let button = slot
            .subviews()
            .objectAtIndex(0)
            .downcast::<NSButton>()
            .unwrap();
        assert_eq!(button.title().to_string(), title);
        assert_button_title_fits(&button);
        assert_eq!(identifier(&button), id);
        assert_eq!(button.frame(), slot.bounds());
        assert_eq!(button.action(), Some(action));
        assert!(delegate.respondsToSelector(action));
        assert!(
            button
                .target()
                .as_deref()
                .is_some_and(|target| std::ptr::eq(target, &***delegate))
        );
    }
    assert!(delegate.ivars().dictionary_settings.get().is_some());
    assert!(delegate.ivars().preset_settings.get().is_some());
    assert!(delegate.ivars().app_rules_settings.get().is_some());

    scroll
}
