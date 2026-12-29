//! The existing settings stay in one native scroll view, grouped by task.
use super::*;

const HEADER_HEIGHT: f64 = 40.;
const SECTION_GAP: f64 = 10.;
const POPUP_WIDTH: f64 = 184.;
pub(super) const UNSUPPORTED_LANGUAGE: &str =
    "当前来源不支持已保存的语言。请选择可用语言，或在「转写来源」页改选来源。";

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
                300.,
                "听写与快捷键",
                ns_string!("voiceport.settings.dictation"),
                Self::build_dictation_preferences as fn(&Self, &NSView),
            ),
            (
                185.,
                "输入与权限",
                ns_string!("voiceport.settings.input"),
                Self::build_input_preferences,
            ),
            (
                163.,
                "词典、场景与输出",
                ns_string!("voiceport.settings.output"),
                Self::build_output_preferences,
            ),
            (
                174.,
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
        let heading_width = if id == ns_string!("voiceport.settings.dictation") {
            width - 204.
        } else if id == ns_string!("voiceport.settings.sources") {
            width - 272.
        } else {
            width - 32.
        };
        let heading = self.label(
            &section,
            title,
            rect(16., height - 30., heading_width, 22.),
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
        // Keep the cue alongside the heading so the added shortcut does not
        // push the model controls below the large window's top viewport.
        let cue = self.label(
            section,
            "录音就绪提示音",
            rect(right - 160., 271., 110., 20.),
            13.,
        );
        pin_right(&cue);
        let hint = ns_string!("收到首个音频帧时播放系统提示音。");
        cue.setToolTip(Some(hint));
        let ready = NSSwitch::initWithFrame(
            NSSwitch::alloc(self.mtm()),
            rect(right - 42., 267., 42., 28.),
        );
        pin_right(&ready);
        ready.setToolTip(Some(hint));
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

        self.label(section, "快捷键模式", rect(16., 252., 275., 20.), 13.);
        self.caption(
            section,
            "切换模式：录音中按空格结束。按住说话：松开结束。",
            rect(16., 235., caption_width, 17.),
        )
        .setAutoresizingMask(Resize::ViewWidthSizable);
        let mode = self.popup(
            section,
            &["按一下切换（默认）", "按住说话"],
            sel!(selectShortcutMode:),
            rect(popup_x, 234., POPUP_WIDTH, 30.),
        );
        pin_right(&mode);
        mode.setAccessibilityLabel(Some(ns_string!("快捷键模式")));
        mode.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcutMode")));
        mode.selectItemAtIndex(self.ivars().shortcut_mode.get().index());
        let _ = self.ivars().shortcut_mode_control.set(mode);

        self.label(section, "听写快捷键", rect(16., 202., 96., 20.), 13.);
        let help = self.button(
            section,
            "快捷键帮助…",
            sel!(showShortcutHelp:),
            108.,
            202.,
            110.,
        );
        help.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcut.help")));
        let _ = self.ivars().shortcut_help.set(help);
        let feedback = self.caption(
            section,
            "选择预设，或点自定义后试按组合键。",
            rect(16., 172., caption_width, 30.),
        );
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        let _ = self.ivars().shortcut_feedback.set(feedback);
        let shortcut = self.popup(
            section,
            &["⌃⌥空格", "⌃⇧空格", "自定义…"],
            sel!(cycleShortcut:),
            rect(popup_x, 190., POPUP_WIDTH, 30.),
        );
        pin_right(&shortcut);
        shortcut.setAccessibilityLabel(Some(ns_string!("听写快捷键")));
        shortcut.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.shortcut")));
        let _ = self.ivars().shortcut.set(shortcut);

        self.label(section, "复制本轮文字", rect(16., 152., 170., 20.), 13.);
        let copy = self.popup(
            section,
            &["未设置", "自定义…"],
            sel!(selectCopyCurrentShortcut:),
            rect(popup_x, 139., POPUP_WIDTH, 30.),
        );
        pin_right(&copy);
        copy.setAccessibilityLabel(Some(ns_string!("复制本轮文字快捷键")));
        copy.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.copyCurrentShortcut")));
        let _ = self.ivars().copy_current_control.set(copy);
        let feedback = self.caption(section, "", rect(16., 135., caption_width, 17.));
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        let _ = self.ivars().copy_current_feedback.set(feedback);
        self.label(section, "最近听写", rect(16., 110., 170., 20.), 13.);
        let recent = self.popup(
            section,
            &["未设置", "自定义…"],
            sel!(selectRecentShortcut:),
            rect(popup_x, 97., POPUP_WIDTH, 30.),
        );
        pin_right(&recent);
        recent.setAccessibilityLabel(Some(ns_string!("最近听写快捷键")));
        recent.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.recentShortcut")));
        let _ = self.ivars().recent_shortcut_control.set(recent);
        let feedback = self.caption(section, "", rect(16., 93., caption_width, 17.));
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        let _ = self.ivars().recent_shortcut_feedback.set(feedback);
        self.label(section, "临时静音", rect(16., 68., 170., 20.), 13.);
        let mute = self.popup(
            section,
            &["未设置", "自定义…"],
            sel!(selectMuteShortcut:),
            rect(popup_x, 55., POPUP_WIDTH, 30.),
        );
        pin_right(&mute);
        mute.setAccessibilityLabel(Some(ns_string!("临时静音快捷键")));
        mute.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.muteShortcut")));
        let _ = self.ivars().mute_shortcut_control.set(mute);
        let feedback = self.caption(section, "", rect(16., 51., caption_width, 17.));
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        let _ = self.ivars().mute_shortcut_feedback.set(feedback);
        self.refresh_optional_shortcuts(false);

        self.label(section, "识别语言", rect(16., 30., 275., 20.), 13.);
        let language_feedback = self.caption(section, "", rect(16., 0., caption_width, 30.));
        language_feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        language_feedback
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.languageStatus")));
        let _ = self.ivars().language_feedback.set(language_feedback);
        let language = self.popup(
            section,
            &voiceport_core::language::LANGUAGES
                .iter()
                .map(|(_, name)| *name)
                .collect::<Vec<_>>(),
            sel!(cycleLanguage:),
            rect(popup_x, 12., POPUP_WIDTH, 30.),
        );
        pin_right(&language);
        language.setAccessibilityLabel(Some(ns_string!("识别语言")));
        language.menu().unwrap().setAutoenablesItems(false);
        let _ = self.ivars().language.set(language);
    }

    pub(super) fn choose_preference_language(&self) {
        if self.settings_locked() || self.ivars().quitting.get() {
            return;
        }
        let Some(control) = self.ivars().language.get() else {
            return;
        };
        let selected = control.indexOfSelectedItem();
        self.with_controller(|c| {
            if c.busy() || c.discovering() || selected < 0 {
                return;
            }
            let language = voiceport_core::language::code(selected as usize);
            if source_page::language_allowed(c, language) {
                self.set_language(c, language.into());
            }
        });
        self.refresh();
    }

    pub(super) fn refresh_language_preferences(&self, c: &Controller, idle: bool) {
        let Some(control) = self.ivars().language.get() else {
            return;
        };
        let source = c.catalog.snapshot(&c.source_id);
        let supports = |language| {
            source.as_ref().map_or(true, |source| {
                source_page::supports_language(source, language)
            })
        };
        source_page::sync_language_menu(control, source.as_ref().ok(), &c.language);
        let enabled = idle && !c.discovering();
        if control.isEnabled() != enabled {
            control.setEnabled(enabled);
        }
        let feedback = self.ivars().language_feedback.get().unwrap();
        let message = if !supports(&c.language) {
            UNSUPPORTED_LANGUAGE
        } else if self.ivars().legacy_language_invalid.get() {
            "旧语言设置无法识别。请重新选择识别语言以修复偏好。"
        } else if c.discovering() {
            "正在检查当前来源。"
        } else if source.is_err() {
            "当前来源不可用。请在「转写来源」页选择或修复来源。"
        } else if matches!(source, Ok(crate::local_models::SessionSource::Local(_))) {
            "当前模型支持所选语言。灰色选项不可用。"
        } else {
            "语言支持范围以所选服务为准。"
        };
        if feedback.stringValue().to_string() != message {
            feedback.setStringValue(&NSString::from_str(message));
        }
    }

    fn build_output_preferences(&self, section: &NSView) {
        let iv = self.ivars();
        let width = section.bounds().size.width;
        for (setting, title, action, y) in [
            (
                &iv.text_processing_settings,
                "文字处理",
                sel!(showTextProcessing:),
                100.,
            ),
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
        self.label(section, "自动输入到原光标", rect(16., 125., 300., 20.), 13.);
        self.caption(
            section,
            "停止后，将文字送回开始时的输入位置。",
            rect(16., 108., 330., 17.),
        );
        let automatic = NSSwitch::initWithFrame(
            NSSwitch::alloc(self.mtm()),
            rect(right - 42., 113., 42., 28.),
        );
        pin_right(&automatic);
        unsafe {
            automatic.setTarget(Some(self));
            automatic.setAction(Some(sel!(toggleAutomatic:)));
        }
        automatic.setAccessibilityLabel(Some(ns_string!("自动输入到原光标")));
        section.addSubview(&automatic);
        let _ = self.ivars().automatic.set(automatic);

        self.label(section, "辅助功能", rect(16., 83., 300., 20.), 13.);
        let accessibility_feedback = self.caption(section, "", rect(16., 66., 330., 17.));
        accessibility_feedback.setAccessibilityElement(true);
        accessibility_feedback
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.accessibilityStatus")));
        let _ = self
            .ivars()
            .accessibility_feedback
            .set(accessibility_feedback);
        let accessibility = self.button(
            section,
            "未授权 · 设置",
            sel!(requestAccessibility:),
            right - 116.,
            73.,
            116.,
        );
        pin_right(&accessibility);
        accessibility.setAccessibilityLabel(Some(ns_string!("辅助功能未授权，前往系统设置")));
        accessibility.setHidden(true);
        let _ = self.ivars().accessibility.set(accessibility);
        let prepare = self.button(
            section,
            "授权麦克风…",
            sel!(preparePermissions:),
            16.,
            32.,
            200.,
        );
        prepare.setAlignment(NSTextAlignment::Left);
        let feedback = self.caption(section, "", rect(16., 5., right - 16., 25.));
        feedback.setAutoresizingMask(Resize::ViewWidthSizable);
        feedback.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.settings.capturePermissionStatus"
        )));
        let _ = self.ivars().capture_permission_feedback.set(feedback);

        // Integration points: each slot accepts its own button/control at local
        // (0, 0), without moving the other rows or adding to the shared shell.
        let device_x = right - 140.;
        let checks_x = (prepare.frame().max().x + device_x - 140.) / 2.;
        let _ = self.ivars().prepare_permissions.set(prepare);
        let slots = InputSlots {
            self_check: anchor(
                section,
                self.mtm(),
                rect(checks_x, 32., 140., 32.),
                ns_string!("voiceport.settings.input.selfCheckSlot"),
            ),
            input_device: anchor(
                section,
                self.mtm(),
                rect(device_x, 32., 140., 32.),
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

    pub(super) fn refresh_permission_preferences(&self, c: &Controller, trusted: bool) {
        let iv = self.ivars();
        let (microphone, speech) = c.capture_permission_status();
        let enabled = self.can_prepare_permissions() && !c.busy();
        if let Some(button) = iv.prepare_permissions.get() {
            let action = first_run::next_capture_permission(c);
            button.setHidden(action.is_none());
            button.setEnabled(enabled && action.is_some());
            if let Some((_, title)) = action
                && button.title().to_string() != title
            {
                button.setTitle(&NSString::from_str(title));
            }
        }
        if let Some(feedback) = iv.capture_permission_feedback.get() {
            let microphone = first_run::capture_permission_label(microphone);
            let message = if c.uses_system_speech() {
                let speech = first_run::capture_permission_label(speech);
                format!("麦克风 · {microphone}，系统语音预览 · {speech}（可选）")
            } else {
                format!("麦克风 · {microphone}，此来源无需系统语音识别")
            };
            if feedback.stringValue().to_string() != message {
                feedback.setStringValue(&NSString::from_str(&message));
            }
        }
        self.refresh_accessibility_preference(c.automatic, trusted, enabled);
    }

    pub(super) fn refresh_accessibility_preference(
        &self,
        automatic: bool,
        trusted: bool,
        enabled: bool,
    ) {
        if let Some(button) = self.ivars().accessibility.get() {
            let missing = automatic && !trusted;
            button.setHidden(!missing);
            button.setEnabled(enabled && missing);
            let feedback = self.ivars().accessibility_feedback.get().unwrap();
            let text = match (automatic, trusted) {
                (false, _) => "仅转写，无需辅助功能权限。",
                (true, true) => "已授权，可将文字输入其他应用。",
                (true, false) => "未授权，自动输入需要此权限。",
            };
            if feedback.stringValue().to_string() != text {
                feedback.setStringValue(&NSString::from_str(text));
                feedback
                    .setAccessibilityLabel(Some(&NSString::from_str(&format!("辅助功能：{text}"))));
            }
        }
    }

    fn build_source_preferences(&self, section: &NSView) {
        let width = section.bounds().size.width;
        let current = self.label(
            section,
            "当前来源：正在读取…",
            rect(16., 114., width - 32., 22.),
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
        let sources = self.button(
            section,
            "打开转写来源…",
            sel!(showSources:),
            width - 254.,
            137.,
            132.,
        );
        pin_right(&sources);
        sources.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.source.open")));
        let _ = self.ivars().open_sources.set(sources);
        let models = self.button(
            section,
            "语音模型…",
            sel!(manageModels:),
            width - 116.,
            137.,
            100.,
        );
        pin_right(&models);
        models.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.open")));
        let _ = self.ivars().manage_models.set(models);
        self.build_fallback_panel(section);
    }

    pub(super) fn refresh_source_preference(&self, c: &Controller) {
        if let Some(button) = self.ivars().text_processing_settings.get() {
            use crate::text_processing::Policy;
            let title = match c.text_processing {
                Policy::OpenAi { .. } => ns_string!("文字处理 · OpenAI（整句口令在本机展开）"),
                Policy::Invalid => ns_string!("文字处理 · 请重新配置"),
                _ => ns_string!("文字处理 · 仅本机规则"),
            };
            if *button.title() != *title {
                button.setTitle(title);
            }
        }
        if let Some(label) = self.ivars().source_current.get() {
            let mut labels = self.ivars().preference_source_labels.borrow_mut();
            labels.refresh(&c.catalog, &c.source_id);
            let title = labels.current_title(&c.catalog, &c.source_id);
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
        self.suspend_space_stop();
        alert.beginSheetModalForWindow_completionHandler(window, None);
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
    let copy = iv.copy_current_control.get().unwrap();
    assert_eq!(identifier(copy), "voiceport.settings.copyCurrentShortcut");
    assert_eq!(copy.action(), Some(sel!(selectCopyCurrentShortcut:)));
    let recent = iv.recent_shortcut_control.get().unwrap();
    assert_eq!(identifier(recent), "voiceport.settings.recentShortcut");
    assert_eq!(recent.action(), Some(sel!(selectRecentShortcut:)));
    let mute = iv.mute_shortcut_control.get().unwrap();
    assert_eq!(identifier(mute), "voiceport.settings.muteShortcut");
    assert_eq!(mute.action(), Some(sel!(selectMuteShortcut:)));
    for popup in [
        iv.shortcut.get().unwrap(),
        copy,
        recent,
        mute,
        iv.language.get().unwrap(),
    ] {
        assert_eq!(popup.frame().origin.x, mode.frame().origin.x);
        assert_eq!(popup.frame().size.width, mode.frame().size.width);
    }
    let source_link = iv.open_sources.get().unwrap();
    assert_eq!(source_link.action(), Some(sel!(showSources:)));
    assert_eq!(identifier(source_link), "voiceport.settings.source.open");
    let panel = iv.fallback_panel.get().unwrap();
    let fallback = &panel.popup;
    let section = sections
        .iter()
        .find(|view| identifier(view) == "voiceport.settings.sources")
        .unwrap();
    assert!(fallback.isDescendantOf(&section));
    assert!(panel.summary.isDescendantOf(&section));
    assert_eq!(
        panel.summary.frame().max().x,
        section.bounds().max().x - 16.
    );
    assert_row_spacing(&[fallback, &panel.toggle, &panel.up, &panel.down]);
    assert_eq!(identifier(fallback), "voiceport.settings.fallback.models");
    assert_eq!(fallback.action(), Some(sel!(selectFallbackModel:)));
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
