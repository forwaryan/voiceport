//! Final-only compatibility input for controls without AX text editing APIs.
//! Bind metadata, never read field contents or the previous clipboard. Post one
//! ordinary Cmd+V to the original process; posting is not text acknowledgement.
use super::*;

const PASTE_TURN: Duration = Duration::from_millis(30);
const PASTE_DEADLINE: Duration = Duration::from_secs(1);
// Orca's regular terminal paste switches to deferred chunks above this size.
const XTERM_DIRECT_PASTE_BYTES: usize = 64 * 1024;
const COMMAND: u64 = 1 << 20;
fn paste_ready(elapsed: Duration, flags: u64) -> Result<bool, Failure> {
    let held = modifiers::held(flags);
    if elapsed >= PASTE_DEADLINE {
        return Err(if held {
            Failure::ModifiersHeld
        } else {
            Failure::PasteRequest
        });
    }
    Ok(elapsed >= PASTE_TURN && !held)
}

fn paste_events(key: u16) -> Result<(OwnedCf, OwnedCf, OwnedCf), Failure> {
    let source = OwnedCf::new(unsafe { CGEventSourceCreate(-1) }).ok_or(Failure::Event)?;
    let down = OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, key, true) })
        .ok_or(Failure::Event)?;
    let up = OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, key, false) })
        .ok_or(Failure::Event)?;
    for event in [&down, &up] {
        unsafe {
            // Do not set a Unicode override: AppKit may treat it as text input
            // instead of dispatching the Command key equivalent.
            CGEventSetFlags(event.0, COMMAND);
            CGEventSetIntegerValueField(event.0, 42, model::EVENT_TAG);
        }
    }
    Ok((source, down, up))
}

fn missing(status: i32) -> bool {
    matches!(status, AX_UNSUPPORTED | AX_NO_VALUE | -25208)
}

pub(super) fn missing_focus(failure: Failure) -> bool {
    matches!(failure, Failure::FocusRead(status) if missing(status))
}

fn optional_text(element: &OwnedCf, key: &str) -> Result<Option<String>, Failure> {
    match attribute(element.0, key) {
        Ok(value) => value.string(256).map(Some).ok_or(Failure::Role),
        Err(status) if missing(status) => Ok(None),
        Err(_) => Err(Failure::Focus),
    }
}

fn optional_boolean(element: &OwnedCf, key: &str) -> Result<Option<bool>, Failure> {
    match attribute(element.0, key) {
        Ok(value) => unsafe {
            if CFGetTypeID(value.0) != CFBooleanGetTypeID() {
                return Err(Failure::Disabled);
            }
            Ok(Some(CFEqual(value.0, kCFBooleanTrue.cast()) != 0))
        },
        Err(status) if missing(status) => Ok(None),
        Err(_) => Err(Failure::Disabled),
    }
}

fn optional_enabled(element: &OwnedCf, key: &str) -> Result<(), Failure> {
    if optional_boolean(element, key)? == Some(false) {
        return Err(Failure::Disabled);
    }
    Ok(())
}

fn paste_role(role: Option<&str>, editable: Option<bool>) -> bool {
    // Some canvas/Java/Electron editors expose a container instead of a text
    // field. Known buttons, links, tables and static text are not input targets.
    matches!(
        role,
        None | Some(
            "AXTextField"
                | "AXTextArea"
                | "AXComboBox"
                | "AXGroup"
                | "AXUnknown"
                | "AXWebArea"
                | "AXScrollArea"
                | "AXLayoutArea"
        )
    ) || (role == Some("AXCell") && editable == Some(true))
}

fn check_element(element: &OwnedCf) -> Result<Option<String>, Failure> {
    let role = optional_text(element, "AXRole")?;
    let subrole = optional_text(element, "AXSubrole")?;
    if role.as_deref() == Some("AXSecureTextField")
        || subrole.as_deref() == Some("AXSecureTextField")
    {
        return Err(Failure::Sensitive);
    }
    // Cells include both editable spreadsheet controls and static table data.
    // Only an explicit boolean declaration admits the former; absent metadata
    // must never turn an arbitrary selected cell into a paste target.
    let editable = optional_boolean(element, "AXEditable")?;
    if !paste_role(role.as_deref(), editable) {
        return Err(Failure::Role);
    }
    optional_enabled(element, "AXEnabled")?;
    if editable == Some(false) {
        return Err(Failure::Disabled);
    }
    Ok(role)
}

fn write_capability(element: &OwnedCf, key: &str) -> Result<bool, Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return settable(element.0, key);
    }
    let key = CFString::new(key);
    let mut value = 0;
    let status =
        unsafe { AXUIElementIsAttributeSettable(element.0, key.as_CFTypeRef(), &mut value) };
    if missing(status) {
        Ok(false)
    } else {
        writable_result(status, value)
    }
}

/// Only known absent capabilities select this backend. Permission/transport
/// errors, malformed content and errors after a write must never downgrade.
pub(super) fn needs_compatibility(
    element: &OwnedCf,
    shortcut: Option<&overlay_focus::ShortcutFocus>,
) -> Result<bool, Failure> {
    let role = check_element(element)?;
    if !matches!(
        role.as_deref(),
        Some("AXTextField" | "AXTextArea" | "AXComboBox")
    ) {
        return Ok(true);
    }
    if !write_capability(element, "AXSelectedTextRange")?
        || !(write_capability(element, "AXSelectedText")? || write_capability(element, "AXValue")?)
    {
        return Ok(true);
    }
    for key in ["AXValue", "AXSelectedTextRange"] {
        match attribute(element.0, key) {
            Ok(value) => {
                if key == "AXSelectedTextRange"
                    && let Some(pin) = shortcut
                {
                    pin.check_selection(selection_range(&value)?)?;
                }
            }
            Err(status) if missing(status) => return Ok(true),
            Err(_) => return Err(Failure::Focus),
        }
    }
    Ok(false)
}

fn shortcut_selection(
    pin: &overlay_focus::ShortcutFocus,
    value: Result<OwnedCf, i32>,
) -> Result<Option<TextRange>, Failure> {
    match value {
        Ok(value) => pin.check_selection(selection_range(&value)?)?,
        Err(status) if missing(status) && pin.selection().is_none() => {}
        Err(status) if missing(status) => return Err(Failure::Selection),
        Err(status) => return Err(Failure::FocusRead(status)),
    }
    Ok(pin.selection())
}

struct ClipboardFocus {
    window: OwnedCf,
    element: Option<OwnedCf>,
    selection: Option<TextRange>,
}

impl ClipboardFocus {
    fn validate(
        &self,
        pid: libc::pid_t,
        bundle: &str,
        shortcut: Option<&overlay_focus::ShortcutFocus>,
        current: impl FnOnce() -> Result<OwnedCf, Failure>,
    ) -> Result<Option<OwnedCf>, Failure> {
        let window = application_window(pid)?;
        if unsafe { CFEqual(window.0, self.window.0) } == 0 {
            return Err(Failure::FocusElementChanged);
        }
        if bundle == WECHAT && self.element.is_none() {
            wechat::check_window(&window)?;
        }
        match (&self.element, current()) {
            (Some(original), Ok(current)) => {
                if unsafe { CFEqual(original.0, current.0) } == 0 {
                    return Err(Failure::FocusElementChanged);
                }
                check_element(&current)?;
                if let Some(pin) = shortcut {
                    shortcut_selection(pin, attribute(current.0, "AXSelectedTextRange"))?;
                } else if let Some(original) = self.selection {
                    let range = attribute(current.0, "AXSelectedTextRange")
                        .map_err(|_| Failure::Selection)?;
                    if selection_range(&range)? != original {
                        return Err(Failure::Selection);
                    }
                }
                Ok(Some(current))
            }
            (None, Err(failure))
                if self.selection.is_none()
                    && !shortcut.is_some_and(|pin| pin.pinned())
                    && missing_focus(failure) =>
            {
                Ok(None)
            }
            (_, Err(failure)) => Err(failure),
            (None, Ok(current)) => {
                if let Some(pin) = shortcut {
                    // First evidence of a field prevents this window-only paste.
                    // Only a different identity proves that the user switched.
                    pin.bind(&current)?;
                    return Err(Failure::Focus);
                }
                Err(Failure::FocusElementChanged)
            }
        }
    }
}

pub(super) struct ClipboardTarget {
    pid: libc::pid_t,
    bundle: String,
    focus: ClipboardFocus,
    monitor: UserMonitor,
    initial_clipboard: isize,
    owned_clipboard: Option<isize>,
    prepared_at: Option<Instant>,
    attempted: bool,
    xterm: Option<terminal_focus::Watch>,
    pending_xterm: Option<(String, [u32; 4])>,
}

fn clipboard_count() -> isize {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return acceptance_fixture::clipboard_count();
    }
    NSPasteboard::generalPasteboard().changeCount()
}

impl ClipboardTarget {
    pub(super) fn capture(
        pid: libc::pid_t,
        bundle: String,
        element: Option<OwnedCf>,
        monitor: UserMonitor,
        menu_focus: Option<&overlay_focus::MenuFocus>,
    ) -> Result<Self, Failure> {
        if !generic_clipboard_fallback(&bundle) {
            return Err(Failure::Role);
        }
        Self::capture_bound(pid, bundle, element, monitor, menu_focus, false)
    }

    pub(super) fn capture_xterm(
        pid: libc::pid_t,
        bundle: String,
        element: OwnedCf,
        monitor: UserMonitor,
        menu_focus: Option<&overlay_focus::MenuFocus>,
    ) -> Result<Self, Failure> {
        Self::capture_bound(pid, bundle, Some(element), monitor, menu_focus, true)
    }

    fn capture_bound(
        pid: libc::pid_t,
        bundle: String,
        element: Option<OwnedCf>,
        monitor: UserMonitor,
        menu_focus: Option<&overlay_focus::MenuFocus>,
        xterm: bool,
    ) -> Result<Self, Failure> {
        let window = application_window(pid)?;
        if let Some(pin) = &monitor.shortcut {
            pin.bind_window(&window)?;
        }
        let selection = if let Some(menu) = menu_focus {
            Some(menu.selection_in(&window)?)
        } else if let (Some(pin), Some(field)) = (&monitor.shortcut, &element) {
            shortcut_selection(pin, attribute(field.0, "AXSelectedTextRange"))?
        } else if xterm {
            let field = element.as_ref().ok_or(Failure::Focus)?;
            match attribute(field.0, "AXSelectedTextRange") {
                Ok(value) => Some(selection_range(&value)?),
                Err(status) if missing(status) => None,
                Err(status) => return Err(Failure::FocusRead(status)),
            }
        } else {
            None
        };
        let xterm = if xterm {
            Some(terminal_focus::Watch::start(
                pid,
                &window,
                element.as_ref().ok_or(Failure::Focus)?,
                monitor.activity.menu.as_ref(),
            )?)
        } else {
            None
        };
        let target = Self {
            pid,
            bundle,
            focus: ClipboardFocus {
                window,
                element,
                selection,
            },
            monitor,
            initial_clipboard: clipboard_count(),
            owned_clipboard: None,
            prepared_at: None,
            attempted: false,
            xterm,
            pending_xterm: None,
        };
        target.validate()?;
        if target.focus.element.is_none()
            && let Some(pin) = &target.monitor.shortcut
        {
            pin.bind_window_only_paste();
        }
        Ok(target)
    }

    fn validate(&self) -> Result<(), Failure> {
        self.validate_target()?;
        self.check_clipboard()
    }

    fn validate_target(&self) -> Result<(), Failure> {
        check_input_access()?;
        self.monitor.check("clipboard")?;
        if let Some(watch) = &self.xterm {
            watch.check()?;
        }
        let (pid, bundle) = frontmost()?;
        if pid != self.pid || bundle != self.bundle {
            return Err(Failure::FocusApplicationChanged);
        }
        let shortcut = self.monitor.shortcut.as_deref();
        let element = self.focus.validate(pid, &bundle, shortcut, || {
            focused(pid, shortcut, Some(&self.focus.window))
        })?;
        if self.xterm.is_some() {
            let element = element.ok_or(Failure::Focus)?;
            let window = attribute(element.0, "AXWindow").map_err(|_| Failure::Focus)?;
            if unsafe { CFEqual(window.0, self.focus.window.0) } == 0 {
                return Err(Failure::FocusElementChanged);
            }
            let label = optional_text(&element, "AXDescription")?.ok_or(Failure::Role)?;
            if orca_field(&element, &label)? != OrcaField::Xterm {
                return Err(Failure::FocusElementChanged);
            }
        }
        Ok(())
    }

    fn check_clipboard(&self) -> Result<(), Failure> {
        let expected = self.owned_clipboard.unwrap_or(self.initial_clipboard);
        if expected < 0 || clipboard_count() != expected {
            return Err(Failure::ClipboardChanged);
        }
        Ok(())
    }
}

impl PasteTarget for ClipboardTarget {
    fn check(&mut self) -> Result<(), Failure> {
        self.validate()
    }

    fn check_idle(&mut self) -> Result<(), Failure> {
        if let Some(watch) = &self.xterm
            && terminal_focus::menu_holds_focus(self.monitor.activity.menu.as_ref())
        {
            check_input_access()?;
            self.monitor.check("clipboard")?;
            watch.check()?;
            return self.check_clipboard();
        }
        self.validate()
    }

    fn prepare(&mut self, text: &str) -> Result<(), Failure> {
        if self.prepared_at.is_some() || self.attempted {
            return Err(Failure::Ended);
        }
        let hid = self.xterm.as_ref().map(|_| terminal_focus::hid_input());
        self.validate()?;
        if let Some(hid) = hid {
            if text.len() > XTERM_DIRECT_PASTE_BYTES || text.trim().is_empty() {
                return Err(Failure::Content);
            }
            // Leave the clipboard alone while waiting for the user's shortcut
            // modifiers to be released. Commit it only on the posting turn.
            self.pending_xterm = Some((text.to_owned(), hid));
        } else {
            self.claim_clipboard(text)?;
            self.validate()?;
        }
        self.prepared_at = Some(Instant::now());
        Ok(())
    }

    fn ready(&mut self) -> Result<bool, Failure> {
        self.validate()?;
        let elapsed = self.prepared_at.ok_or(Failure::PasteRequest)?.elapsed();
        #[cfg(test)]
        if acceptance_fixture::active() {
            return Ok(true);
        }
        paste_ready(elapsed, modifiers::physical())
    }

    fn paste(&mut self) -> Result<(), Failure> {
        if self.attempted || !self.ready()? {
            return Err(Failure::PasteRequest);
        }
        #[cfg(test)]
        if acceptance_fixture::active() {
            acceptance_fixture::before_paste();
            return self.finish_paste(|_| acceptance_fixture::record_paste());
        }
        // Allocate both events before either is sent. No Return, Delete or
        // synthetic mouse event; plain text was sanitized by the shared policy.
        let key = paste_key::current().ok_or(Failure::Event)?;
        let (_source, down, up) = paste_events(key)?;
        self.finish_paste(|pid| unsafe {
            CGEventPostToPid(pid, down.0);
            CGEventPostToPid(pid, up.0);
        })
    }

    fn abandon(&mut self) {
        self.prepared_at = None;
        self.pending_xterm = None;
        // If the text reached the pasteboard, leave it available for recovery.
        // An attempted restore could replace a newer clipboard owner's data.
    }
}

impl ClipboardTarget {
    fn claim_clipboard(&mut self, text: &str) -> Result<(), Failure> {
        #[cfg(test)]
        if acceptance_fixture::active() {
            return self.replace_contents(
                clipboard_count,
                acceptance_fixture::clear_clipboard,
                || {
                    acceptance_fixture::record_copy(text);
                    true
                },
            );
        }
        // Convert the payload before acquiring the shared pasteboard.
        let text = NSString::from_str(text);
        let board = NSPasteboard::generalPasteboard();
        self.replace_contents(
            || board.changeCount(),
            || board.clearContents(),
            || unsafe { board.setString_forType(&text, NSPasteboardTypeString) },
        )
    }

    fn replace_contents(
        &mut self,
        change_count: impl Fn() -> isize,
        clear: impl FnOnce() -> isize,
        write: impl FnOnce() -> bool,
    ) -> Result<(), Failure> {
        if self.initial_clipboard < 0 || change_count() != self.initial_clipboard {
            return Err(Failure::ClipboardChanged);
        }
        let count = clear();
        self.owned_clipboard = Some(count);
        // Clearing is unconditional. A generation jump can reveal an
        // intervening owner after its contents have already been cleared.
        if count < 0
            || (self.xterm.is_some() && self.initial_clipboard.checked_add(1) != Some(count))
            || change_count() != count
        {
            return Err(Failure::ClipboardChanged);
        }
        if !write() {
            return Err(Failure::Clipboard);
        }
        Ok(())
    }

    fn finish_paste(&mut self, post: impl FnOnce(libc::pid_t)) -> Result<(), Failure> {
        // Recheck after constructing both events, immediately before posting.
        if !self.ready()? {
            return Err(Failure::PasteRequest);
        }
        self.attempted = true;
        self.prepared_at = None;
        if let Some((text, hid)) = self.pending_xterm.take() {
            if terminal_focus::hid_input() != hid {
                return Err(Failure::UserInput);
            }
            self.claim_clipboard(&text)?;
            self.validate_target()?;
            if frontmost()?.0 != self.pid {
                return Err(Failure::FocusApplicationChanged);
            }
            self.check_clipboard()?;
            if terminal_focus::hid_input() != hid {
                return Err(Failure::UserInput);
            }
            #[cfg(test)]
            let fixture = acceptance_fixture::active();
            #[cfg(not(test))]
            let fixture = false;
            if !fixture && modifiers::held(modifiers::physical()) {
                return Err(Failure::ModifiersHeld);
            }
        }
        post(self.pid);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_overlay_first_generic_range_survives_capability_checks_and_paste() {
        let prefs = Box::leak(Box::new(crate::acceptance::tests::preferences()));
        let _fixture = acceptance_fixture::Fixture::new(prefs);
        let field = focused(prefs.orca_pid, None, None).unwrap();
        let pin = overlay_focus::ShortcutFocus::default();
        assert!(!needs_compatibility(&field, Some(&pin)).unwrap());
        assert_eq!(
            pin.selection(),
            Some(TextRange {
                location: 0,
                length: 0
            })
        );
        acceptance_fixture::Fixture::select_first_character();
        assert_eq!(
            needs_compatibility(&field, Some(&pin)),
            Err(Failure::Selection)
        );

        let pin = overlay_focus::ShortcutFocus::default();
        assert_eq!(shortcut_selection(&pin, Err(AX_UNSUPPORTED)), Ok(None));
        assert_eq!(
            shortcut_selection(&pin, Err(-25204)),
            Err(Failure::FocusRead(-25204))
        );
        assert!(pin.selection().is_none());
        let read = || attribute(field.0, "AXSelectedTextRange");
        let seen = shortcut_selection(&pin, read()).unwrap();
        assert!(seen.is_some());
        assert_eq!(
            shortcut_selection(&pin, Err(AX_NO_VALUE)),
            Err(Failure::Selection)
        );
        assert_eq!(shortcut_selection(&pin, read()), Ok(seen));
    }

    #[test]
    fn menu_paste_preserves_original_selection_until_post() {
        preserve_selection(false);
    }

    #[test]
    fn status_overlay_shortcut_paste_preserves_original_selection_until_post() {
        preserve_selection(true);
    }

    fn preserve_selection(shortcut: bool) {
        struct Paste {
            focus: ClipboardFocus,
            pin: Option<overlay_focus::ShortcutFocus>,
            pid: libc::pid_t,
            copies: Rc<Cell<usize>>,
            posts: Rc<Cell<usize>>,
        }
        impl PasteTarget for Paste {
            fn check(&mut self) -> Result<(), Failure> {
                self.focus
                    .validate(self.pid, "com.example.Editor", self.pin.as_ref(), || {
                        application_element(self.pid, "AXFocusedUIElement")
                    })
                    .map(|_| ())
            }
            fn prepare(&mut self, _: &str) -> Result<(), Failure> {
                self.copies.set(self.copies.get() + 1);
                Ok(())
            }
            fn ready(&mut self) -> Result<bool, Failure> {
                Ok(true)
            }
            fn paste(&mut self) -> Result<(), Failure> {
                self.posts.set(self.posts.get() + 1);
                Ok(())
            }
            fn abandon(&mut self) {}
        }

        for change in [None, Some("before-copy"), Some("before-post")] {
            let prefs = Box::leak(Box::new(crate::acceptance::tests::preferences()));
            let _fixture = acceptance_fixture::Fixture::new(prefs);
            let pid = prefs.orca_pid;
            let element = application_element(pid, "AXFocusedUIElement").unwrap();
            let pin = shortcut.then(overlay_focus::ShortcutFocus::default);
            let selection = if let Some(pin) = &pin {
                shortcut_selection(pin, attribute(element.0, "AXSelectedTextRange"))
                    .unwrap()
                    .unwrap()
            } else {
                selection_range(&attribute(element.0, "AXSelectedTextRange").unwrap()).unwrap()
            };
            let copies = Rc::new(Cell::new(0));
            let posts = Rc::new(Cell::new(0));
            let mut paste = model::MenuPaste::capture(Paste {
                pin,
                focus: ClipboardFocus {
                    window: application_window(pid).unwrap(),
                    element: Some(element),
                    selection: Some(selection),
                },
                pid,
                copies: copies.clone(),
                posts: posts.clone(),
            })
            .unwrap();
            if change == Some("before-copy") {
                acceptance_fixture::Fixture::select_first_character();
                assert_eq!(paste.submit("合成结果"), Err(Failure::Selection));
                assert_eq!(copies.get(), 0);
            } else {
                paste.submit("合成结果").unwrap();
                assert_eq!(copies.get(), 1);
                if change == Some("before-post") {
                    acceptance_fixture::Fixture::select_first_character();
                    assert_eq!(paste.poll(), Err(Failure::Selection));
                } else {
                    assert_eq!(paste.poll(), Ok(true));
                }
            }
            assert_eq!(posts.get(), usize::from(change.is_none()), "{change:?}");
            assert_eq!(paste.receipt().submitted_operations, posts.get());
            assert!(!paste.has_pending());
        }
    }

    #[test]
    fn paste_waits_for_each_conflicting_modifier_and_resumes_after_release() {
        let elapsed = Duration::from_millis(100);
        for held in [
            1 << 17,
            1 << 18,
            1 << 19,
            COMMAND,
            1 << 23,
            (1 << 17) | (1 << 18) | (1 << 19) | COMMAND | (1 << 23),
        ] {
            assert_eq!(paste_ready(elapsed, held), Ok(false));
            assert_eq!(paste_ready(elapsed + PASTE_TURN, 0), Ok(true));
        }
    }

    #[test]
    fn lock_and_keypad_flags_do_not_delay_paste_or_skip_the_clipboard_turn() {
        let harmless = (1 << 16) | (1 << 21);
        assert_eq!(paste_ready(Duration::ZERO, harmless), Ok(false));
        assert_eq!(
            paste_ready(PASTE_TURN - Duration::from_millis(1), harmless),
            Ok(false)
        );
        assert_eq!(paste_ready(PASTE_TURN, harmless), Ok(true));
        assert_eq!(paste_ready(PASTE_TURN, harmless | COMMAND), Ok(false));
    }

    #[test]
    fn held_modifiers_timeout_without_allowing_a_late_paste() {
        let last_turn = PASTE_DEADLINE - Duration::from_millis(1);
        assert_eq!(paste_ready(last_turn, COMMAND), Ok(false));
        assert_eq!(paste_ready(last_turn, 0), Ok(true));
        assert_eq!(
            paste_ready(PASTE_DEADLINE, COMMAND),
            Err(Failure::ModifiersHeld)
        );
        // Releasing after the deadline never reopens the request.
        assert_eq!(paste_ready(PASTE_DEADLINE, 0), Err(Failure::PasteRequest));
        assert_eq!(
            paste_ready(PASTE_DEADLINE + PASTE_TURN, COMMAND),
            Err(Failure::ModifiersHeld)
        );
        assert_eq!(Failure::ModifiersHeld.stage(), "modifiers");
        assert!(!Failure::ModifiersHeld.blocks_recording());
    }

    #[test]
    fn paste_events_use_the_resolved_physical_key_without_posting_anything() {
        unsafe extern "C" {
            fn CGEventGetFlags(event: CFTypeRef) -> u64;
            fn CGEventGetType(event: CFTypeRef) -> u32;
        }
        // US and ordinary Dvorak use different physical keys for Command+V.
        for key in [9, 47] {
            let (_source, down, up) = paste_events(key).unwrap();
            for (event, kind) in [(down, 10), (up, 11)] {
                unsafe {
                    assert_eq!(CGEventGetType(event.0), kind);
                    assert_eq!(CGEventGetFlags(event.0), COMMAND);
                    assert_eq!(CGEventGetIntegerValueField(event.0, 9), i64::from(key));
                    assert_eq!(CGEventGetIntegerValueField(event.0, 42), model::EVENT_TAG);
                }
            }
        }
    }

    #[test]
    fn missing_capabilities_do_not_include_transport_or_permission_errors() {
        for status in [AX_UNSUPPORTED, AX_NO_VALUE, -25208] {
            assert!(missing_focus(Failure::FocusRead(status)));
        }
        for failure in [
            Failure::FocusRead(-25204),
            Failure::FocusRead(-25211),
            Failure::Accessibility,
            Failure::Sensitive,
            Failure::Content,
            Failure::ReadbackTimeout,
            Failure::Write,
        ] {
            assert!(!missing_focus(failure));
        }
    }

    #[test]
    fn custom_editors_are_candidates_but_known_nontext_controls_are_not() {
        for role in [
            None,
            Some("AXTextArea"),
            Some("AXGroup"),
            Some("AXUnknown"),
            Some("AXWebArea"),
            Some("AXScrollArea"),
        ] {
            assert!(paste_role(role, None));
        }
        for role in [
            "AXButton",
            "AXStaticText",
            "AXLink",
            "AXTable",
            "AXSecureTextField",
        ] {
            for editable in [None, Some(false), Some(true)] {
                assert!(!paste_role(Some(role), editable));
            }
        }
    }

    #[test]
    fn cells_require_an_explicit_editable_declaration() {
        assert!(paste_role(Some("AXCell"), Some(true)));
        assert!(!paste_role(Some("AXCell"), Some(false)));
        assert!(!paste_role(Some("AXCell"), None));
        // An editable flag does not admit unknown roles or table containers.
        assert!(!paste_role(Some("CustomRole"), Some(true)));
        assert!(!paste_role(Some("AXRow"), Some(true)));
        assert!(!paste_role(Some("AXTable"), Some(true)));
    }
}
