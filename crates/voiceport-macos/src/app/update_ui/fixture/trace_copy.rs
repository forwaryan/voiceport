use super::*;
use objc2::Message;
use objc2_foundation::NSRange;

// Keep all commands in the hidden window. Even the positive control never
// forwards copy: to the system pasteboard.
define_class!(
    #[unsafe(super = NSTextView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<usize>]
    struct CountingEditor;
    unsafe impl NSObjectProtocol for CountingEditor {}
    unsafe impl NSWindowDelegate for CountingEditor {
        #[unsafe(method_id(windowWillReturnFieldEditor:toObject:))]
        fn editor(&self, _window: &NSWindow, _client: Option<&AnyObject>) -> Option<Retained<AnyObject>> {
            Some(self.retain().into())
        }
    }
    impl CountingEditor {
        #[unsafe(method(copy:))]
        fn count_copy(&self, _sender: Option<&AnyObject>) {
            self.ivars().set(self.ivars().get() + 1);
        }
    }
);

pub(super) fn verify(host: &NSView, field: &NSTextField) {
    let mtm = host.mtm();
    assert!(field.window().is_none());
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            host.bounds(),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            true,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    let editor = CountingEditor::alloc(mtm).set_ivars(Cell::new(0));
    let editor: Retained<CountingEditor> =
        unsafe { msg_send![super(editor), initWithFrame: field.bounds()] };
    editor.setFieldEditor(true);
    window.setDelegate(Some(ProtocolObject::from_ref(&*editor)));
    let original = window.contentView();
    window.setContentView(Some(host));
    assert!(!window.isVisible());
    let select = |target: &NSTextField| {
        let text: &NSText = &editor;
        let responder: &NSResponder = &editor;
        window.makeFirstResponder(Some(target));
        unsafe { target.selectText(None) };
        // A window which is never made key may require explicit cell selection.
        if target.currentEditor().as_deref() != Some(text)
            || window.firstResponder().as_deref() != Some(responder)
        {
            target.abortEditing();
            let cell = target.cell().unwrap();
            unsafe {
                cell.selectWithFrame_inView_editor_delegate_start_length(
                    target.bounds(),
                    target,
                    text,
                    Some(target),
                    0,
                    target.stringValue().len_utf16() as isize,
                );
            }
        }
        assert_eq!(target.currentEditor().as_deref(), Some(text));
        assert_eq!(window.firstResponder().as_deref(), Some(responder));
        assert_eq!(editor.string(), target.stringValue());
    };
    select(field);
    let key = |flags| {
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, flags, 1., window.windowNumber(), None,
            ns_string!("c"), ns_string!("c"), false, 8,
        ).unwrap()
    };
    let cmd = NSEventModifierFlags::Command;
    editor.setSelectedRange(NSRange::new(0, 0));
    assert!(!window.performKeyEquivalent(&key(cmd)));
    editor.setSelectedRange(NSRange::new(0, 36));
    assert_eq!(NSText::selectedRange(&editor), NSRange::new(0, 36));
    assert!(!window.performKeyEquivalent(&key(cmd | NSEventModifierFlags::Shift)));
    assert_eq!(editor.ivars().get(), 0);
    let handled = window.performKeyEquivalent(&key(cmd));
    let copies = editor.ivars().get();
    field.abortEditing();
    // The same shared editor can now belong to a different field.
    let other = NSTextField::textFieldWithString(ns_string!("Other"), mtm);
    other.setFrame(field.frame());
    host.addSubview(&other);
    select(&other);
    editor.setSelectedRange(NSRange::new(0, 5));
    assert!(field.currentEditor().is_none());
    assert!(!window.performKeyEquivalent(&key(cmd)));
    assert_eq!(editor.ivars().get(), copies);
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    unsafe {
        let item = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Copy"),
            Some(sel!(copy:)),
            ns_string!("c"),
        );
        item.setTarget(Some(&editor));
        item.setKeyEquivalentModifierMask(cmd);
        item.setEnabled(true);
    }
    assert!(menu.performKeyEquivalent(&key(cmd)));
    assert_eq!(editor.ivars().get(), copies + 1);
    other.abortEditing();
    other.removeFromSuperview();
    window.makeFirstResponder(None);
    window.setDelegate(None);
    window.setContentView(original.as_deref());
    assert!(!window.isVisible());
    println!(
        "Trace ID selection=36, window handled={handled}, copy: count={copies}, positive control=1"
    );
    assert_eq!((handled, copies), (true, 1));
}
