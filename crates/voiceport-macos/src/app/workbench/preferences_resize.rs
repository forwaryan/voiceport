//! Offscreen regression for a focused settings control during window resizing.
use super::*;

// A child of the host changes focus synchronously inside the host's super call.
define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct FocusOnResize;

    impl FocusOnResize {
        #[unsafe(method(resizeWithOldSuperviewSize:))]
        fn resize_with_superview(&self, old_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), resizeWithOldSuperviewSize: old_size] };
            if let Some(window) = self.window() {
                let sidebar = window.initialFirstResponder().unwrap();
                let accepted = window.makeFirstResponder(Some(&sidebar));
                println!("preferences_resize: child autoresize, sidebar accepted={accepted}");
            }
        }
    }
);

pub(super) fn verify(mtm: MainThreadMarker) {
    let owner = crate::app::Delegate::new(mtm);
    let window = owner.prepare_workbench(Some(Page::Settings));
    let root = window.contentView().unwrap();
    let button = owner.ivars().manage_models.get().unwrap();
    let scroll = button.enclosingScrollView().unwrap();
    let document = scroll.documentView().unwrap();
    let responder: &NSResponder = button;
    let assert_focused_and_visible = |size| {
        root.layoutSubtreeIfNeeded();
        assert_eq!(root.bounds().size, size);
        assert!(!window.isVisible());
        assert!(!button.isHiddenOrHasHiddenAncestor());
        assert_eq!(window.firstResponder().as_deref(), Some(responder));
        let frame = document.convertRect_fromView(button.bounds(), Some(button));
        let viewport = scroll.documentVisibleRect();
        assert!(
            frame.origin.x >= viewport.origin.x
                && frame.origin.y >= viewport.origin.y
                && frame.max().x <= viewport.max().x
                && frame.max().y <= viewport.max().y,
            "preferences_resize: model button {frame:?} clipped by {viewport:?} at {size:?}"
        );
        println!(
            "preferences_resize: focused model button {frame:?} inside {viewport:?} at {size:?}"
        );
    };

    let copy = owner.ivars().copy_current_control.get().unwrap();
    let feedback = owner.ivars().copy_current_feedback.get().unwrap();
    let iv = owner.ivars();
    let mute = iv.mute_shortcut_control.get().unwrap();
    let recent = iv.recent_shortcut_control.get().unwrap();
    let recent_feedback = iv.recent_shortcut_feedback.get().unwrap();
    let language_feedback = iv.language_feedback.get().unwrap();
    let shortcut_feedback = iv.shortcut_feedback.get().unwrap();
    use crate::shortcut::{COMMAND, CONTROL, OPTION, SHIFT, Shortcut};
    language_feedback.setStringValue(&NSString::from_str(
        crate::app::preferences::UNSUPPORTED_LANGUAGE,
    ));
    let key = Shortcut::new(121, CONTROL | OPTION | SHIFT | COMMAND).unwrap();
    let error = crate::hotkey::RegistrationError::Handler(-9878);
    let notice = crate::app::shortcut_editor::retained_shortcut_notice(&error.to_string(), key);
    shortcut_feedback.setStringValue(&NSString::from_str(&notice));
    let check_copy_row = |size| {
        root.layoutSubtreeIfNeeded();
        let iv = owner.ivars();
        let above = iv.shortcut.get().unwrap().frame();
        let below = iv.language.get().unwrap().frame();
        let frame = copy.frame();
        assert_eq!(root.bounds().size, size);
        assert_eq!(frame.origin.x, above.origin.x);
        assert_eq!(frame.origin.x, below.origin.x);
        assert!(frame.max().y < above.origin.y && frame.origin.y > below.max().y);
        assert_eq!(recent.frame().origin.x, frame.origin.x);
        assert!(recent.frame().max().y < frame.origin.y && recent.frame().origin.y > below.max().y);
        assert_eq!(mute.frame().origin.x, frame.origin.x);
        assert!(
            mute.frame().max().y < recent.frame().origin.y && mute.frame().origin.y > below.max().y
        );
        assert!(feedback.frame().max().x < frame.origin.x);
        assert!(feedback.frame().max().y <= iv.shortcut_feedback.get().unwrap().frame().origin.y);
        assert!(feedback.frame().origin.y >= iv.language_feedback.get().unwrap().frame().max().y);
        // A cell measured in its own short frame can report only the visible line.
        let section = unsafe { feedback.superview() }.unwrap();
        let controls = section.subviews();
        let mut fits = true;
        for label in [
            language_feedback,
            shortcut_feedback,
            feedback,
            recent_feedback,
            iv.mute_shortcut_feedback.get().unwrap(),
        ] {
            let bounds = label.bounds();
            for other in controls.iter() {
                if std::ptr::eq(&*other, &**label as &NSView)
                    || other.downcast_ref::<NSBox>().is_some()
                {
                    continue;
                }
                assert!(
                    !objc2_foundation::NSIntersectsRect(label.frame(), other.frame()),
                    "{} {:?} intersects {:?}",
                    label.stringValue(),
                    label.frame(),
                    other.frame()
                );
            }
            assert!(label.frame().max().x < frame.origin.x);
            let needed = label
                .cell()
                .unwrap()
                .cellSizeForBounds(rect(0., 0., bounds.size.width, 1000.))
                .height;
            println!(
                "preferences_resize: {} width={} needed={needed} available={}",
                label.stringValue(),
                bounds.size.width,
                bounds.size.height
            );
            fits &= needed <= bounds.size.height;
        }
        assert!(fits, "settings feedback clipped");
    };
    let large = NSSize::new(916., 800.);
    window.setContentSize(large);
    root.layoutSubtreeIfNeeded();
    assert!(window.makeFirstResponder(Some(button)));
    assert_focused_and_visible(large);
    check_copy_row(large);

    let small = NSSize::new(788., 440.);
    window.setContentSize(small);
    assert_focused_and_visible(small);
    check_copy_row(small);

    // Scroll away while the button still has focus, then shrink again.
    let medium = NSSize::new(916., 600.);
    window.setContentSize(medium);
    root.layoutSubtreeIfNeeded();
    check_copy_row(medium);
    let clip = scroll.contentView();
    clip.scrollToPoint(objc2_foundation::NSPoint::ZERO);
    scroll.reflectScrolledClipView(&clip);
    let assert_scrolled_away = |size| {
        root.layoutSubtreeIfNeeded();
        assert_eq!(root.bounds().size, size);
        assert_eq!(window.firstResponder().as_deref(), Some(responder));
        let viewport = scroll.documentVisibleRect();
        assert_eq!(viewport.origin.y, 0.);
        let frame = document.convertRect_fromView(button.bounds(), Some(button));
        assert!(frame.origin.y > viewport.max().y);
    };
    assert_scrolled_away(medium);
    window.setContentSize(small);
    assert_scrolled_away(small);
    println!("preferences_resize: manual scroll to top retained across a second shrink");

    // A responder change during resizing must not reveal the old button.
    window.setContentSize(large);
    assert_focused_and_visible(large);
    assert_eq!(scroll.documentVisibleRect().origin.y, 0.);
    let host = owner.ivars().workbench.get().unwrap().host();
    let frame = host.bounds();
    let probe: Retained<FocusOnResize> =
        unsafe { msg_send![FocusOnResize::alloc(mtm), initWithFrame: frame] };
    probe.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
    host.addSubview(&probe);
    assert_eq!(window.firstResponder().as_deref(), Some(responder));
    window.setContentSize(small);
    root.layoutSubtreeIfNeeded();
    assert_eq!(root.bounds().size, small);
    let sidebar = window.initialFirstResponder().unwrap();
    let sidebar_responder: &NSResponder = &sidebar;
    assert_eq!(window.firstResponder().as_deref(), Some(sidebar_responder));
    assert_eq!(scroll.documentVisibleRect().origin.y, 0.);
    println!("preferences_resize: sidebar took focus during resize, old button stayed offscreen");
    owner.refresh_optional_shortcuts(true);
    assert!(window.makeFirstResponder(Some(copy)));
    let copy_responder: &NSResponder = copy;
    assert_eq!(window.firstResponder().as_deref(), Some(copy_responder));
    assert!(objc2_foundation::NSContainsRect(
        scroll.documentVisibleRect(),
        document.convertRect_fromView(copy.bounds(), Some(copy)),
    ));
    println!("preferences_resize: copy shortcut row fits all three sizes and accepts focus");
    assert!(window.makeFirstResponder(Some(mute)));
    let mute_responder: &NSResponder = mute;
    assert_eq!(window.firstResponder().as_deref(), Some(mute_responder));
    assert!(objc2_foundation::NSContainsRect(
        scroll.documentVisibleRect(),
        document.convertRect_fromView(mute.bounds(), Some(mute)),
    ));
    assert!(window.makeFirstResponder(Some(recent)));
    let recent_responder: &NSResponder = recent;
    assert_eq!(window.firstResponder().as_deref(), Some(recent_responder));
    assert!(objc2_foundation::NSContainsRect(
        scroll.documentVisibleRect(),
        document.convertRect_fromView(recent.bounds(), Some(recent)),
    ));
    window.close();
}
