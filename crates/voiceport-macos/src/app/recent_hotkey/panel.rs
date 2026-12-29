use super::{LIMIT, Picker};
use crate::{
    app::*,
    hotkey::{KeyPress, application_target},
};
use objc2::runtime::Sel;
use std::{rc::Rc, time::Duration};

pub(in crate::app) struct Panel {
    window: Retained<NSPanel>,
    origin: Retained<NSRunningApplication>,
    search: Retained<NSSearchField>,
    rows: Vec<Retained<NSTextField>>,
    feedback: Retained<NSTextField>,
    picker: RefCell<Picker>,
}

#[derive(Debug, PartialEq)]
enum Command {
    Move(isize),
    Copy,
    Cancel,
}

fn command(selector: Sel, marked: bool) -> Option<Command> {
    if marked {
        return None;
    }
    if selector == sel!(moveUp:) {
        Some(Command::Move(-1))
    } else if selector == sel!(moveDown:) {
        Some(Command::Move(1))
    } else if selector == sel!(insertNewline:)
        || selector == sel!(insertNewlineIgnoringFieldEditor:)
    {
        Some(Command::Copy)
    } else if selector == sel!(cancelOperation:) {
        Some(Command::Cancel)
    } else {
        None
    }
}

impl Panel {
    fn new(owner: &Delegate, origin: Retained<NSRunningApplication>) -> Self {
        let mtm = owner.mtm();
        // A nonactivating panel leaves the originating application in front.
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            rect(0., 0., 480., 244.),
            NSWindowStyleMask::Titled | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("最近听写"));
        window.setLevel(NSFloatingWindowLevel);
        window.setExcludedFromWindowsMenu(true);
        window.setHidesOnDeactivate(false);
        window.center();
        let view = window.contentView().unwrap();
        let search =
            NSSearchField::initWithFrame(NSSearchField::alloc(mtm), rect(16., 201., 448., 28.));
        search.setPlaceholderString(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityLabel(Some(ns_string!("搜索听写正文")));
        unsafe { search.setDelegate(Some(ProtocolObject::from_ref(owner))) };
        view.addSubview(&search);
        let rows = (0..LIMIT)
            .map(|index| {
                let row = owner.label(
                    &view,
                    "",
                    rect(16., 169. - index as f64 * 32., 448., 26.),
                    14.,
                );
                row.setUsesSingleLineMode(true);
                row.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
                row.setAlignment(NSTextAlignment::Left);
                row
            })
            .collect();
        let feedback = owner.caption(&view, "", rect(16., 9., 448., 18.));
        Self {
            window,
            origin,
            search,
            rows,
            feedback,
            picker: RefCell::new(Picker::default()),
        }
    }

    fn active(&self) -> bool {
        self.window.isKeyWindow() && self.origin.isActive() && !Delivery::secure_input()
    }

    fn refresh(&self, c: &Controller) {
        let mut picker = self.picker.borrow_mut();
        if !picker.refresh(c, &self.search.stringValue().to_string()) {
            return;
        }
        let ids: Vec<_> = picker.ids.iter().map(String::as_str).collect();
        let previews = c.history_previews(&ids, 256);
        for (index, row) in self.rows.iter().enumerate() {
            let preview = previews.get(index);
            row.setHidden(preview.is_none());
            row.setStringValue(&NSString::from_str(
                preview.and_then(|p| p.as_deref()).unwrap_or("无法读取正文"),
            ));
        }
        self.highlight(&picker);
    }

    fn highlight(&self, picker: &Picker) {
        for (index, row) in self.rows.iter().enumerate() {
            let selected = index == picker.selected && index < picker.ids.len();
            row.setDrawsBackground(selected);
            row.setBackgroundColor(Some(&NSColor::selectedContentBackgroundColor()));
            let color = if selected {
                NSColor::alternateSelectedControlTextColor()
            } else {
                NSColor::labelColor()
            };
            row.setTextColor(Some(&color));
            row.setAccessibilitySelected(selected);
        }
        self.feedback
            .setStringValue(&NSString::from_str(picker.message));
    }
}

impl Delegate {
    fn recent_available(&self) -> bool {
        let iv = self.ivars();
        self.may_change_shortcut()
            && !iv.context_menu_visible.get()
            && iv.selection.borrow().is_none()
            && !iv
                .quick_panel
                .get()
                .is_some_and(|p| p.dictation_handoff_pending())
            && iv
                .control
                .try_borrow()
                .is_ok_and(|control| !control.preparing())
            && NSApplication::sharedApplication(self.mtm())
                .modalWindow()
                .is_none()
            && !Delivery::secure_input()
    }

    pub(in crate::app) fn show_recent_hotkey(&self, press: KeyPress) {
        if self.ivars().recent_panel.borrow().is_some() {
            self.close_recent_hotkey();
            return;
        }
        let Some(origin) = press.application.filter(|origin| origin.isActive()) else {
            return;
        };
        if !self.recent_available()
            || press.at.elapsed() > Duration::from_millis(250)
            || press.target.is_none()
            || application_target(&origin) != press.target
        {
            return;
        }
        let panel = Rc::new(Panel::new(self, origin));
        self.with_controller(|c| panel.refresh(c));
        if !panel.origin.isActive() || Delivery::secure_input() {
            return;
        }
        *self.ivars().recent_panel.borrow_mut() = Some(panel.clone());
        panel.window.makeKeyAndOrderFront(None);
        if !panel.window.makeFirstResponder(Some(&*panel.search)) || !panel.active() {
            self.close_recent_hotkey();
        }
    }

    pub(in crate::app) fn close_recent_hotkey(&self) {
        let panel = self.ivars().recent_panel.borrow_mut().take();
        if let Some(panel) = panel {
            panel.window.orderOut(None);
        }
    }

    pub(in crate::app) fn poll_recent_hotkey(&self) {
        let Some(panel) = self.ivars().recent_panel.borrow().clone() else {
            return;
        };
        if !panel.active() || !self.recent_available() {
            self.close_recent_hotkey();
            return;
        }
        self.with_controller(|c| panel.refresh(c));
    }

    pub(in crate::app) fn recent_command(
        &self,
        control: &NSControl,
        editor: &NSTextView,
        selector: Sel,
    ) -> bool {
        let Some(panel) = self.ivars().recent_panel.borrow().clone() else {
            return false;
        };
        let search: &NSControl = &panel.search;
        if !std::ptr::eq(search, control) {
            return false;
        }
        let Some(action) = command(selector, NSTextInputClient::hasMarkedText(editor)) else {
            return false;
        };
        if action == Command::Cancel || !panel.active() || !self.recent_available() {
            self.close_recent_hotkey();
            return true;
        }
        let mut close = false;
        self.with_controller(|c| {
            let mut picker = panel.picker.borrow_mut();
            match action {
                Command::Move(step) => picker.move_selection(step),
                Command::Copy => {
                    close = picker.copy(
                        c,
                        &editor.string().to_string(),
                        Delivery::secure_input(),
                        |text| panel.active() && self.copy_dictation_text(text),
                    );
                }
                Command::Cancel => unreachable!(),
            }
            panel.highlight(&picker);
        });
        if close {
            self.close_recent_hotkey();
        }
        true
    }
}

#[test]
fn recent_hotkey_commands_leave_composition_and_unrelated_keys_to_appkit() {
    for (selector, expected) in [
        (sel!(moveUp:), Command::Move(-1)),
        (sel!(moveDown:), Command::Move(1)),
        (sel!(insertNewline:), Command::Copy),
        (sel!(cancelOperation:), Command::Cancel),
    ] {
        assert_eq!(command(selector, false), Some(expected));
        assert_eq!(command(selector, true), None);
    }
    assert_eq!(command(sel!(moveLeft:), false), None);
}
