//! Offscreen regression for a focused settings control during window resizing.
use super::*;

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

    let large = NSSize::new(916., 800.);
    window.setContentSize(large);
    root.layoutSubtreeIfNeeded();
    assert!(window.makeFirstResponder(Some(button)));
    assert_focused_and_visible(large);

    let small = NSSize::new(788., 440.);
    window.setContentSize(small);
    assert_focused_and_visible(small);

    // Scrolling away from the focused button must not trigger another reveal.
    let clip = scroll.contentView();
    clip.scrollToPoint(objc2_foundation::NSPoint::ZERO);
    scroll.reflectScrolledClipView(&clip);
    root.layoutSubtreeIfNeeded();
    assert_eq!(scroll.documentVisibleRect().origin.y, 0.);
    assert_eq!(window.firstResponder().as_deref(), Some(responder));
    println!("preferences_resize: manual scroll to top retained");
    window.close();
}
