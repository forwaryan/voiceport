use super::*;
use crate::app::glass_probe::{capture, pump};
use std::path::Path;

pub(in crate::app) fn colors(owner: &Delegate) -> [(&'static str, Retained<NSColor>); 8] {
    let panel = owner.build_quick_panel();
    assert!(!panel.popover.isShown() && panel.scroll.window().is_none());
    [
        ("quick_scroll_fill", panel.scroll.backgroundColor()),
        ("quick_clip_fill", panel.scroll.contentView().backgroundColor()),
        ("quick_group_fill", panel.settings.fillColor()),
        ("quick_status", panel.status.textColor().unwrap()),
        ("current_source", panel.current.textColor().unwrap()),
        ("language", panel.language.textColor().unwrap()),
        ("shortcut_label", panel.shortcut_caption.textColor().unwrap()),
        ("mic_label", panel.device_caption.textColor().unwrap()),
    ]
}

pub(in crate::app) fn run(
    owner: &Delegate, workbench: &NSWindow, appearance: &NSAppearance, output: &Path, name: &str,
) {
    let panel = owner.build_quick_panel();
    let mut controller = Controller::new();
    controller.automatic = false;
    controller.catalog.entries[0].title = "合成语音模型".into();
    panel.set_device("跟随系统输入");
    panel.screen_height.set(640.);
    fixture::render(&panel, owner, &controller);
    panel.scroll_to_top();
    let anchor = NSView::initWithFrame(NSView::alloc(owner.mtm()), rect(430., 475., 24., 24.));
    let root = workbench.contentView().unwrap();
    root.addSubview(&anchor);
    panel.popover.setAppearance(Some(appearance));
    panel.popover.showRelativeToRect_ofView_preferredEdge(anchor.bounds(), &anchor, NSRectEdge::MinY);
    pump();
    let window = panel.scroll.window().unwrap();
    panel.relink_key_views();
    assert_eq!(panel.status.stringValue().to_string(), "就绪");
    let primary = panel.primary.borrow();
    let (action, button) = primary.as_ref().unwrap();
    assert_eq!(*action, Action::Start);
    assert!(button.isEnabled());
    assert_eq!(window.initialFirstResponder().as_deref(), Some(&****button));
    assert!(window.makeFirstResponder(Some(button)));
    assert!(unsafe { button.nextKeyView() }.is_some());
    assert!(window.makeFirstResponder(Some(&window)));
    println!("{name} quick primary=Start enabled=true first-responder and local key chain verified");
    capture(&window, output, &format!("{name}-quick"));
    panel.popover.close();
    anchor.removeFromSuperview();
    pump();
}
