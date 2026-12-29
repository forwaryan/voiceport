//! Focused native recorder. Never posts keyboard events or requests permission.
use crate::shortcut::{COMMAND, CONTROL, OPTION, SHIFT, Shortcut};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use std::cell::{Cell, OnceCell};

type ShortcutCheck = dyn Fn(Shortcut) -> Result<(), String>;

#[derive(Default)]
struct RecorderIvars {
    candidate: Cell<Option<Shortcut>>,
    label: OnceCell<Retained<NSTextField>>,
    save: OnceCell<Retained<NSButton>>,
    check: OnceCell<Box<ShortcutCheck>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = RecorderIvars]
    struct Recorder;
    unsafe impl NSObjectProtocol for Recorder {}
    impl Recorder {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { true }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if let Some(window) = self.window() { window.makeFirstResponder(Some(self)); }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.capture(event) {
                unsafe { let _: () = msg_send![super(self), keyDown: event]; }
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            // Command combinations normally go to application menus first.
            // Only consume them while the recorder itself owns keyboard focus.
            if self.window().is_some_and(|w| w.firstResponder().is_some_and(|r| {
                std::ptr::eq(&*r as *const NSResponder, self as *const Self as *const NSResponder)
            })) { self.capture(event) } else { false }
        }
    }
);

impl Recorder {
    fn new(
        mtm: MainThreadMarker,
        save: Retained<NSButton>,
        check: impl Fn(Shortcut) -> Result<(), String> + 'static,
    ) -> Retained<Self> {
        let recorder = Self::alloc(mtm).set_ivars(RecorderIvars::default());
        let recorder: Retained<Self> = unsafe {
            msg_send![super(recorder), initWithFrame: NSRect::new(NSPoint::new(0., 0.), NSSize::new(340., 74.))]
        };
        recorder.setAccessibilityLabel(Some(ns_string!("快捷键录入区域")));
        let label =
            NSTextField::wrappingLabelWithString(ns_string!("请在键盘上按下新的组合键…"), mtm);
        label.setAccessibilityElement(true);
        label.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        label.setAccessibilityIdentifier(Some(ns_string!("voiceport.shortcut.recorder.feedback")));
        label.setFrame(NSRect::new(NSPoint::new(10., 8.), NSSize::new(320., 58.)));
        label.setAlignment(NSTextAlignment::Center);
        label.setFont(Some(&NSFont::systemFontOfSize(14.)));
        recorder.addSubview(&label);
        let _ = recorder.ivars().label.set(label);
        save.setEnabled(false);
        let _ = recorder.ivars().save.set(save);
        let _ = recorder.ivars().check.set(Box::new(check));
        recorder
    }

    fn capture(&self, event: &NSEvent) -> bool {
        if event.r#type() != NSEventType::KeyDown {
            return false;
        }
        let flags = event.modifierFlags();
        let mut modifiers = 0;
        for (flag, bit) in [
            (NSEventModifierFlags::Control, CONTROL),
            (NSEventModifierFlags::Option, OPTION),
            (NSEventModifierFlags::Shift, SHIFT),
            (NSEventModifierFlags::Command, COMMAND),
        ] {
            if flags.contains(flag) {
                modifiers |= bit;
            }
        }
        // Leave dialog navigation (including Shift–Tab) to AppKit. Validate
        // modified chords even with a reserved key, so Save can't keep a stale candidate.
        if modifiers & (CONTROL | OPTION | COMMAND) == 0
            && matches!(event.keyCode(), 36 | 48 | 53 | 76)
        {
            return false;
        }
        if event.isARepeat() {
            return true;
        }
        let (candidate, message) = match Shortcut::new(event.keyCode(), modifiers) {
            Ok(shortcut) => match self.ivars().check.get().expect("recorder initialized")(shortcut)
            {
                Ok(()) => (
                    Some(shortcut),
                    format!("{}\n已识别；可保存，或继续试按另一组。", shortcut.label()),
                ),
                Err(reason) => (None, format!("{}\n{reason}", shortcut.label())),
            },
            Err(reason) => (None, reason.into()),
        };
        self.ivars().candidate.set(candidate);
        if let Some(save) = self.ivars().save.get() {
            save.setEnabled(candidate.is_some());
        }
        if let Some(label) = self.ivars().label.get() {
            label.setStringValue(&NSString::from_str(&message));
        }
        true
    }
}

pub(crate) fn record(
    mtm: MainThreadMarker,
    current: Shortcut,
    check: impl Fn(Shortcut) -> Result<(), String> + 'static,
) -> Option<Shortcut> {
    record_action(mtm, "编辑听写快捷键", &current.label(), check)
}

pub(crate) fn record_action(
    mtm: MainThreadMarker,
    title: &str,
    current: &str,
    check: impl Fn(Shortcut) -> Result<(), String> + 'static,
) -> Option<Shortcut> {
    let (alert, recorder) = build_alert(mtm, title, current, check);
    let response = alert.runModal();
    accepted_candidate(response, recorder.ivars().candidate.get())
}

fn build_alert(
    mtm: MainThreadMarker,
    title: &str,
    current: &str,
    check: impl Fn(Shortcut) -> Result<(), String> + 'static,
) -> (Retained<NSAlert>, Retained<Recorder>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(&format!(
        "当前：{current}\n请按住 Control、Option 或 Command，再按一个键；可加 Shift。\n试按不会执行操作。按 Esc 或点击取消可保留原设置。"
    )));
    let recorder = Recorder::new(mtm, alert.addButtonWithTitle(ns_string!("保存")), check);
    let cancel = alert.addButtonWithTitle(ns_string!("取消"));
    cancel.setKeyEquivalent(ns_string!("\u{1b}"));
    alert.setAccessoryView(Some(&recorder));
    // AppKit attaches the accessory during layout; establish focus afterwards.
    alert.layout();
    let window = alert.window();
    window.setInitialFirstResponder(Some(&recorder));
    window.makeFirstResponder(Some(&recorder));
    (alert, recorder)
}

fn accepted_candidate(response: NSModalResponse, candidate: Option<Shortcut>) -> Option<Shortcut> {
    (response == NSAlertFirstButtonReturn)
        .then_some(candidate)
        .flatten()
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn regression(mtm: MainThreadMarker) {
    let _app = NSApplication::sharedApplication(mtm);
    let occupied = Shortcut::new(38, CONTROL | OPTION).unwrap();
    let (alert, recorder) = build_alert(
        mtm,
        "编辑听写快捷键",
        &Shortcut::DEFAULT.label(),
        move |shortcut| {
            if shortcut == occupied {
                Err("全局快捷键已被占用。".into())
            } else {
                Ok(())
            }
        },
    );
    let buttons = alert.buttons();
    let save = buttons.objectAtIndex(0);
    let cancel = buttons.objectAtIndex(1);
    let label = recorder.ivars().label.get().unwrap();
    let window = alert.window();
    assert!(!window.isVisible() && !window.isKeyWindow());
    let capture_view: &NSResponder = &recorder;
    assert_eq!(window.firstResponder().as_deref(), Some(capture_view));
    assert_eq!(cancel.keyEquivalent().to_string(), "\u{1b}");
    assert_eq!(save.keyEquivalent().to_string(), "\r");
    let event = |code, flags, repeat| {
        let chars = match code {
            36 => ns_string!("\r"),
            48 => ns_string!("\t"),
            53 => ns_string!("\u{1b}"),
            76 => ns_string!("\u{03}"),
            _ => ns_string!("k"),
        };
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, flags, 0., window.windowNumber(), None,
            chars, chars, repeat, code,
        ).expect("synthetic local key event")
    };
    assert_eq!(
        NSAccessibility::accessibilityIdentifier(&**label).as_deref(),
        Some(ns_string!("voiceport.shortcut.recorder.feedback"))
    );
    assert_eq!(
        NSAccessibility::accessibilityRole(&**label).as_deref(),
        Some(unsafe { NSAccessibilityStaticTextRole })
    );
    assert!(!save.isEnabled());
    let flags = NSEventModifierFlags::Control | NSEventModifierFlags::Option;
    assert!(recorder.capture(&event(40, flags, false)));
    assert_eq!(
        recorder.ivars().candidate.get(),
        Some(Shortcut::new(40, CONTROL | OPTION).unwrap())
    );
    assert!(save.isEnabled());
    assert!(
        recorder
            .ivars()
            .label
            .get()
            .unwrap()
            .stringValue()
            .to_string()
            .contains("⌃⌥K")
    );
    assert_eq!(
        accepted_candidate(NSAlertSecondButtonReturn, recorder.ivars().candidate.get()),
        None
    );
    assert!(
        accepted_candidate(NSAlertFirstButtonReturn, recorder.ivars().candidate.get()).is_some()
    );
    assert!(recorder.capture(&event(38, flags, false)));
    assert!(
        recorder
            .ivars()
            .label
            .get()
            .unwrap()
            .stringValue()
            .to_string()
            .contains("已被占用")
    );
    assert!(!save.isEnabled());
    assert!(recorder.capture(&event(40, flags, false)));
    // Bare and Shift-only input invalidate the prior candidate and disable Save.
    for flags in [NSEventModifierFlags::empty(), NSEventModifierFlags::Shift] {
        assert!(recorder.capture(&event(40, flags, false)));
        assert!(recorder.ivars().candidate.get().is_none());
        assert!(!save.isEnabled());
    }
    for code in [36, 48, 53, 76] {
        assert!(recorder.capture(&event(40, flags, false)));
        assert!(!recorder.capture(&event(code, NSEventModifierFlags::empty(), false)));
        if code == 48 {
            assert!(!recorder.capture(&event(code, NSEventModifierFlags::Shift, false)));
        }
        assert!(save.isEnabled(), "navigation must preserve the candidate");
        // Send the modified key through the actual responder methods.
        match code {
            53 => assert!(recorder.performKeyEquivalent(&event(
                code,
                NSEventModifierFlags::Command,
                false,
            ))),
            48 => recorder.keyDown(&event(code, NSEventModifierFlags::Option, false)),
            _ => recorder.keyDown(&event(code, NSEventModifierFlags::Control, false)),
        }
        assert!(
            recorder.ivars().candidate.get().is_none(),
            "reserved key {code} left a stale candidate"
        );
        assert!(!save.isEnabled());
        assert_eq!(
            accepted_candidate(NSAlertFirstButtonReturn, recorder.ivars().candidate.get()),
            None
        );
        let reason = label.stringValue().to_string();
        assert!(reason.contains("保留用于操作窗口") && reason.contains("请选择"));
    }
    // The alert is not resizable. Check the actual wrapping cell in the
    // production alert at its native compact width in both appearances.
    for name in unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] } {
        window.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
        window.contentView().unwrap().layoutSubtreeIfNeeded();
        assert_eq!(&*label.effectiveAppearance().name(), name);
        let ax_value = NSAccessibility::accessibilityValue(&**label)
            .unwrap()
            .downcast::<NSString>()
            .unwrap();
        assert_eq!(&*ax_value, &*label.stringValue());
        let frame = label.frame();
        let needed = label.cell().unwrap().cellSizeForBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(frame.size.width, 1000.),
        ));
        assert!(
            needed.height <= frame.size.height,
            "{name}: {needed:?} > {frame:?}"
        );
        assert!(frame.max().x <= recorder.bounds().max().x);
        assert!(frame.max().y <= recorder.bounds().max().y);
        assert_eq!(window.firstResponder().as_deref(), Some(capture_view));
    }
    // Command events take the native key-equivalent path while focused.
    assert!(recorder.performKeyEquivalent(&event(40, NSEventModifierFlags::Command, false)));
    assert_eq!(
        recorder.ivars().candidate.get(),
        Some(Shortcut::new(40, COMMAND).unwrap())
    );
    assert!(recorder.capture(&event(0, flags, true)));
    assert_eq!(
        recorder.ivars().candidate.get(),
        Some(Shortcut::new(40, COMMAND).unwrap())
    );
    assert!(save.isEnabled());
    assert_eq!(
        accepted_candidate(NSAlertFirstButtonReturn, recorder.ivars().candidate.get()),
        Some(Shortcut::new(40, COMMAND).unwrap())
    );
    assert!(window.makeFirstResponder(Some(&*save)));
    assert!(!recorder.performKeyEquivalent(&event(40, NSEventModifierFlags::Command, false)));
    assert!(!window.isVisible() && !window.isKeyWindow());
    println!(
        "shortcut_recorder: native focus, reserved-key rejection, retry/save, navigation, AX and compact Aqua/Dark Aqua layout passed; no window shown or key posted"
    );
}
