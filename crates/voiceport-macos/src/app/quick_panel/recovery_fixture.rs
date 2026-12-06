//! Offscreen AppKit checks for current-result actions and their private clipboard.
use super::*;
use crate::{
    controller::recent_dictations::fixture::SyntheticDictations, delivery::model::Failure,
};

pub(in crate::app::quick_panel) fn copy_current_result(mtm: MainThreadMarker) {
    const FIRST: &str = "合成听写🙂\n第一轮\t正文";
    const SECOND: &str = "第二轮 · Synthetic dictation";

    let app = NSApplication::sharedApplication(mtm);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    assert!(!app.isActive());
    let d = Delegate::new(mtm);
    let panel = d.ivars().quick_panel.get_or_init(|| d.build_quick_panel());
    let board = NSPasteboard::pasteboardWithUniqueName();
    assert_ne!(&*board.name(), unsafe { NSPasteboardNameGeneral });
    panel
        .recovery
        .fixture_pasteboard
        .set(board.clone())
        .unwrap();
    let read = || board.stringForType(unsafe { NSPasteboardTypeString });
    let render = || d.with_controller(|c| super::super::fixture::render(panel, &d, c));
    let buttons = || {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        (card.show.clone(), card.copy.clone())
    };
    // Send even a disabled or detached button's callback to exercise the action guards.
    let send = |button: &NSButton| {
        assert!(unsafe {
            app.sendAction_to_from(
                button.action().unwrap(),
                Some(&*panel.recovery_actions),
                Some(button),
            )
        });
    };

    let mut rig = SyntheticDictations::new();
    let (first, target) = rig.begin(true, true);
    target.borrow_mut().confirm = false;
    rig.finish(first, FIRST);
    d.ivars().controller.replace(Some(rig.controller));
    render();
    let (show, copy) = buttons();
    assert!(!show.isEnabled() && !copy.isEnabled());
    let initial = board.changeCount();
    send(&copy);
    assert_eq!(board.changeCount(), initial);
    assert!(read().is_none());

    rig.controller = d.ivars().controller.take().unwrap();
    target.borrow_mut().failure = Some(Failure::FocusElementChanged);
    target.borrow_mut().confirm = true;
    rig.poll();
    d.ivars().controller.replace(Some(rig.controller));
    render();
    assert!(!copy.isHidden() && copy.isEnabled());
    assert!(!show.isHidden() && show.isEnabled());
    // An ordinary AppKit button click runs copyQuickText: with the body collapsed.
    unsafe { copy.performClick(None) };
    assert_eq!(read().unwrap().to_string(), FIRST);
    {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert!(card.scroll.isHidden() && card.text.string().is_empty());
        assert_eq!(card.feedback.stringValue().to_string(), "文字已复制");
    }
    assert!(!copy.isEnabled());
    let copied = board.changeCount();
    send(&copy);
    unsafe { show.performClick(None) };
    {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert!(!card.scroll.isHidden() && card.text.isSelectable());
        assert_eq!(card.text.string().to_string(), FIRST);
    }
    assert_eq!(board.changeCount(), copied);

    panel.clear_recovery();
    render();
    let (reopened_show, reopened_copy) = buttons();
    assert!(reopened_show.isEnabled() && !reopened_copy.isEnabled());
    send(&reopened_copy);
    assert_eq!(board.changeCount(), copied);

    rig.controller = d.ivars().controller.take().unwrap();
    let (empty, _) = rig.begin(true, false);
    rig.finish(empty, " \t\n");
    d.ivars().controller.replace(Some(rig.controller));
    send(&reopened_copy);
    render();
    assert!(panel.fixture_recovery_is_empty());
    assert_eq!(board.changeCount(), copied);

    rig.controller = d.ivars().controller.take().unwrap();
    let (second, _) = rig.begin(true, false);
    rig.finish(second, SECOND);
    d.ivars().controller.replace(Some(rig.controller));
    render();
    let (_, second_copy) = buttons();
    assert!(!second_copy.isHidden() && second_copy.isEnabled());
    send(&copy);
    assert_eq!(board.changeCount(), copied);
    unsafe { second_copy.performClick(None) };
    assert_eq!(read().unwrap().to_string(), SECOND);
    assert!(!second_copy.isEnabled());
    assert!(!panel.popover.isShown() && !app.isActive());
    board.clearContents();
    assert!(read().is_none());
    println!(
        "quick-panel fixture: waiting recovery and once-per-generation copy verified via AppKit buttons and a private pasteboard; both exact transcripts, independent reveal, empty result and stale senders"
    );
}
