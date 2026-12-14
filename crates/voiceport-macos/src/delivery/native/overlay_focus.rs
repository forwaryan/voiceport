//! Content-free focus pins and bounded geometry for the native status panel.
use super::*;
use core_graphics::geometry::CGRect;
use std::cell::OnceCell;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCopyParameterizedAttributeValue(
        owner: CFTypeRef,
        name: CFTypeRef,
        parameter: CFTypeRef,
        result: *mut CFTypeRef,
    ) -> i32;
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Geometry {
    pub field: Option<CGRect>,
    pub window: Option<CGRect>,
    pub caret: Option<CGRect>,
    pub matched: bool,
}

/// The monitor for one shortcut owns these identities. Polling uses fresh AX
/// receivers so its shorter timeout never changes a delivery handle.
#[derive(Default)]
pub struct ShortcutFocus {
    field: OnceCell<OwnedCf>,
    window: OnceCell<OwnedCf>,
    selection: Cell<Option<TextRange>>,
    writing: Cell<bool>,
    window_only_paste: Cell<bool>,
    failure: Cell<Option<Failure>>,
    pid: Cell<i32>,
    last_checked: Cell<Option<Instant>>,
    activity: OnceCell<Rc<InputActivity>>,
    geometry: Cell<Geometry>,
    positioned: Cell<Option<Instant>>,
}

impl ShortcutFocus {
    pub(crate) fn capture(pid: i32) -> Option<Rc<Self>> {
        if !trusted() || secure_input() || pid <= 0 || pid == unsafe { libc::getpid() } {
            return None;
        }
        let app = OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        // No tree walk, permissions prompt, field text or geometry in Carbon.
        let deadline = Instant::now() + Duration::from_millis(12);
        let field = element(&app, "AXFocusedUIElement", deadline);
        let window = element(&app, "AXFocusedWindow", deadline);
        let selection = field.as_ref().and_then(|field| {
            let value = initial_range(field, deadline)?;
            selection_range(&value).ok()
        });
        let focus = Self {
            selection: Cell::new(selection),
            ..Self::default()
        };
        if let Some(window) = window {
            let _ = focus.window.set(window);
        }
        if let Some(field) = field {
            let _ = focus.field.set(field);
        }
        Some(Rc::new(focus))
    }

    pub(super) fn attach(&self, pid: i32, activity: Rc<InputActivity>) -> Result<(), Failure> {
        self.activity
            .set(activity)
            .map_err(|_| Failure::FocusElementChanged)?;
        self.pid.set(pid);
        if self.window.get().is_some() {
            #[cfg(test)]
            if acceptance_fixture::active() {
                return self.bind_window(&application_window(pid)?);
            }
            let app =
                OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Focus)?;
            let current = element(
                &app,
                "AXFocusedWindow",
                Instant::now() + Duration::from_millis(10),
            )
            .ok_or(Failure::Focus)?;
            self.bind_window(&current)?;
        }
        Ok(())
    }

    pub(super) fn pinned(&self) -> bool {
        self.field.get().is_some()
    }

    pub(super) fn bind(&self, field: &OwnedCf) -> Result<(), Failure> {
        Self::bind_identity(&self.field, field)
    }

    // Carbon, delayed preparation, clipboard capture and observation share
    // the first known window, even when no field is exposed yet.
    pub(super) fn bind_window(&self, window: &OwnedCf) -> Result<(), Failure> {
        Self::bind_identity(&self.window, window)
    }

    fn bind_identity(slot: &OnceCell<OwnedCf>, current: &OwnedCf) -> Result<(), Failure> {
        let original =
            slot.get_or_init(|| OwnedCf(unsafe { core_foundation::base::CFRetain(current.0) }));
        if unsafe { CFEqual(original.0, current.0) } == 0 {
            return Err(Failure::FocusElementChanged);
        }
        Ok(())
    }

    pub(super) fn selection(&self) -> Option<TextRange> {
        self.selection.get()
    }

    // The first readable range becomes immutable until a submitted edit has
    // been acknowledged. Intermediate AX selection/text/caret steps belong to
    // the existing pending-write state machine, not to the HUD.
    pub(super) fn check_selection(&self, range: TextRange) -> Result<(), Failure> {
        if !self.writing.get() {
            if self.selection().is_some_and(|expected| expected != range) {
                self.failure.set(Some(Failure::Selection));
                return Err(Failure::Selection);
            }
            self.selection.set(Some(range));
        }
        Ok(())
    }

    pub(super) fn submitted(&self) {
        self.writing.set(true);
        self.geometry.set(Geometry::default());
    }
    pub(super) fn confirmed(&self, selection: TextRange) {
        self.selection.set(Some(selection));
        self.writing.set(false);
    }

    pub(super) fn check(&self) -> Result<(), Failure> {
        self.failure.get().map_or(Ok(()), Err)
    }

    pub(crate) fn lost_focus(&self) -> bool {
        matches!(
            self.failure.get(),
            Some(Failure::FocusApplicationChanged | Failure::FocusElementChanged)
        )
    }

    pub(super) fn bind_window_only_paste(&self) {
        self.window_only_paste.set(true);
    }

    // ClipboardFocus::validate can no longer accept either a present field or
    // a missing one once a field was seen on a fixed window-only route.
    pub(crate) fn paste_unavailable(&self) -> bool {
        self.window_only_paste.get() && self.pinned()
    }

    pub(crate) fn invalidated(&self) -> bool {
        self.paste_unavailable()
            || self.failure.get().is_some()
            || self
                .activity
                .get()
                .is_some_and(|activity| activity.first.get().is_some())
    }

    pub(crate) fn geometry(&self) -> Geometry {
        self.geometry.get()
    }

    pub(crate) fn observe(&self, now: Instant, display: bool, mark: bool) {
        if self.lost_focus()
            || self.last_checked.get().is_some_and(|last| {
                now.saturating_duration_since(last) < Duration::from_millis(300)
            })
        {
            return;
        }
        self.last_checked.set(Some(now));
        self.geometry.set(Geometry::default());
        let deadline = read_deadline();
        match current_focus(self.pid.get(), deadline) {
            Ok((field, window)) => self.compare(field, window, deadline, display, mark),
            Err(failure) => self.failure.set(Some(failure)),
        }
    }

    pub(crate) fn dismissal_watch(&self) -> DismissalWatch {
        let retain =
            |element: &OwnedCf| OwnedCf(unsafe { core_foundation::base::CFRetain(element.0) });
        DismissalWatch {
            pid: self.pid.get(),
            field: self.field.get().map(retain),
            window: self.window.get().map(retain),
            last_checked: Cell::new(self.last_checked.get()),
            lost: Cell::new(self.lost_focus()),
        }
    }

    fn compare(
        &self,
        field: Option<OwnedCf>,
        window: Option<OwnedCf>,
        deadline: Instant,
        display: bool,
        mark: bool,
    ) {
        if let Some(current) = &window
            && self.bind_window(current).is_err()
        {
            self.failure.set(Some(Failure::FocusElementChanged));
            return;
        }
        // Preparation can be paused while releasing the microphone. Preserve
        // the first observed control here even when the HUD is disabled.
        if let Some(field) = &field
            && let Err(failure) = self.bind(field)
        {
            self.failure.set(Some(failure));
            return;
        }
        // Keep watching identity after selection refusal. Never authorize
        // a replacement range or a new marker in that attempt.
        if self.failure.get().is_some() {
            return;
        }
        let range = field.as_ref().and_then(|field| {
            if self.writing.get() {
                None
            } else if self.selection().is_some() {
                read(field, "AXSelectedTextRange", deadline)
            } else {
                initial_range(field, deadline)
            }
        });
        let current = range.as_ref().and_then(|value| selection_range(value).ok());
        if let Some(current) = current
            && self.check_selection(current).is_err()
        {
            return;
        }
        if !display {
            return;
        }
        let matched = current.is_some()
            && !self.invalidated()
            && (self.window.get().is_none() || window.is_some());
        let bounds = |owner: &OwnedCf| focus::bounds_rect(|key| read(owner, key, deadline));
        let field_bounds = field.as_ref().and_then(bounds);
        let mut geometry = Geometry {
            matched,
            field: field_bounds,
            ..Geometry::default()
        };
        if matched
            && mark
            && current.is_some_and(|range| range.length == 0)
            && self
                .positioned
                .get()
                .is_none_or(|start| start.elapsed() < Duration::from_secs(2))
            && let (Some(field), Some(range)) = (field.as_ref(), range)
        {
            geometry.caret = caret_bounds(field, range, deadline);
        }
        if matched
            && mark
            && (geometry.field.is_some() || geometry.caret.is_some())
            && self.positioned.get().is_none()
        {
            self.positioned.set(Some(Instant::now()));
        }
        if geometry.field.is_none() {
            geometry.window = window.as_ref().and_then(bounds);
        }
        self.geometry.set(geometry);
    }
}

// After a terminal refusal the session and its input monitors are gone. Keep
// only the original identities needed to dismiss the still-recording HUD.
pub(crate) struct DismissalWatch {
    pid: i32,
    field: Option<OwnedCf>,
    window: Option<OwnedCf>,
    last_checked: Cell<Option<Instant>>,
    lost: Cell<bool>,
}

impl DismissalWatch {
    pub(crate) fn lost_focus(&self) -> bool {
        self.lost.get()
    }

    pub(crate) fn observe(&self, now: Instant) {
        if self.lost_focus()
            || self.last_checked.get().is_some_and(|last| {
                now.saturating_duration_since(last) < Duration::from_millis(300)
            })
        {
            return;
        }
        self.last_checked.set(Some(now));
        let changed = |original: &Option<OwnedCf>, current: Option<OwnedCf>| {
            original
                .as_ref()
                .zip(current)
                .is_some_and(|(a, b)| unsafe { CFEqual(a.0, b.0) == 0 })
        };
        self.lost
            .set(match current_focus(self.pid, read_deadline()) {
                Ok((field, window)) => changed(&self.field, field) || changed(&self.window, window),
                Err(failure) => failure == Failure::FocusApplicationChanged,
            });
    }
}

fn current_focus(
    pid: i32,
    deadline: Instant,
) -> Result<(Option<OwnedCf>, Option<OwnedCf>), Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return Ok((focused(pid).ok(), application_window(pid).ok()));
    }
    let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return Ok((None, None));
    };
    if front.processIdentifier() <= 0 {
        return Ok((None, None));
    }
    if front.processIdentifier() != pid {
        return Err(Failure::FocusApplicationChanged);
    }
    if !trusted() || secure_input() {
        return Ok((None, None));
    }
    let Some(app) = OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }) else {
        return Ok((None, None));
    };
    let field = element(&app, "AXFocusedUIElement", deadline);
    let window = element(&app, "AXFocusedWindow", deadline);
    Ok((field, window))
}

#[test]
fn status_overlay_never_rebinds_same_window_fields_after_key_down() {
    use core_foundation::number::CFNumber;
    let field = |id: i32| {
        OwnedCf(unsafe { core_foundation::base::CFRetain(CFNumber::from(id).as_CFTypeRef()) })
    };
    let first = ShortcutFocus::default();
    first.bind(&field(1)).unwrap();
    first.bind(&field(1)).unwrap();
    assert_eq!(first.bind(&field(2)), Err(Failure::FocusElementChanged));
    first.compare(None, None, read_deadline(), false, false);
    assert!(first.check().is_ok());
    first.compare(Some(field(2)), None, read_deadline(), false, false);
    assert_eq!(first.check(), Err(Failure::FocusElementChanged));
    let next = ShortcutFocus::default();
    next.bind(&field(2)).unwrap();
    assert!(next.check().is_ok());
    let initial = TextRange {
        location: 1,
        length: 2,
    };
    let preview = TextRange {
        location: 4,
        length: 0,
    };
    next.check_selection(initial).unwrap();
    next.submitted();
    next.check_selection(preview).unwrap();
    assert_eq!(next.selection(), Some(initial));
    next.confirmed(preview);
    next.check_selection(preview).unwrap();
    assert_eq!(next.check_selection(initial), Err(Failure::Selection));
    assert_eq!(next.check(), Err(Failure::Selection));
}

fn caret_bounds(field: &OwnedCf, range: OwnedCf, deadline: Instant) -> Option<CGRect> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return None;
    }
    let name = CFString::new("AXBoundsForRange");
    let mut result = ptr::null();
    let timeout = deadline
        .checked_duration_since(Instant::now())?
        .min(Duration::from_millis(10))
        .as_secs_f32();
    // Only the temporary observation handle receives this timeout.
    unsafe {
        if timeout == 0.
            || AXUIElementSetMessagingTimeout(field.0, timeout) != 0
            || AXUIElementCopyParameterizedAttributeValue(
                field.0,
                name.as_CFTypeRef(),
                range.0,
                &mut result,
            ) != 0
        {
            return None;
        }
        let value = OwnedCf::new(result)?;
        let mut rect = CGRect::default();
        const AX_RECT: u32 = 3;
        if CFGetTypeID(value.0) != AXValueGetTypeID()
            || AXValueGetType(value.0) != AX_RECT
            || !AXValueGetValue(value.0, AX_RECT, (&mut rect as *mut CGRect).cast())
        {
            return None;
        }
        (Instant::now() < deadline
            && rect.origin.x.is_finite()
            && rect.origin.y.is_finite()
            && (0.0..=8.).contains(&rect.size.width)
            && (1.0..=200.).contains(&rect.size.height))
        .then_some(rect)
    }
}

pub(crate) struct OverlayFocus {
    app: OwnedCf,
    window: Option<OwnedCf>,
    field: Option<OwnedCf>,
}

fn initial_range(field: &OwnedCf, deadline: Instant) -> Option<OwnedCf> {
    let role = read(field, "AXRole", deadline)?.string(100)?;
    if role == "AXSecureTextField" {
        return None;
    }
    match bounded_attribute(field, "AXSubrole", deadline)? {
        Ok(subrole) if subrole.string(100)? != "AXSecureTextField" => {}
        Err(AX_UNSUPPORTED | AX_NO_VALUE) => {}
        _ => return None,
    }
    read(field, "AXSelectedTextRange", deadline)
}

fn read(owner: &OwnedCf, key: &str, deadline: Instant) -> Option<OwnedCf> {
    bounded_attribute(owner, key, deadline)?.ok()
}

fn bounded_attribute(
    owner: &OwnedCf,
    key: &str,
    deadline: Instant,
) -> Option<Result<OwnedCf, i32>> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return acceptance_fixture::attribute(owner.0, key);
    }
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let timeout = remaining.min(Duration::from_millis(15)).as_secs_f32();
    if timeout == 0. || unsafe { AXUIElementSetMessagingTimeout(owner.0, timeout) } != 0 {
        return None;
    }
    let result = attribute(owner.0, key);
    (Instant::now() < deadline).then_some(result)
}

fn element(owner: &OwnedCf, key: &str, deadline: Instant) -> Option<OwnedCf> {
    let value = read(owner, key, deadline)?;
    (unsafe { CFGetTypeID(value.0) == AXUIElementGetTypeID() }).then_some(value)
}

fn read_deadline() -> Instant {
    Instant::now() + Duration::from_millis(45)
}

/// Identity and caret only. Opening a menu never reads the field's value.
pub(crate) struct MenuFocus {
    focus: OverlayFocus,
    selection: TextRange,
}

impl MenuFocus {
    pub(crate) fn capture(pid: i32) -> Option<Self> {
        let focus = OverlayFocus::capture(pid)?;
        focus.window.as_ref()?;
        let field = focus.field.as_ref()?;
        let deadline = read_deadline();
        let role = read(field, "AXRole", deadline)?.string(100)?;
        let secure = read(field, "AXSubrole", deadline)
            .and_then(|value| value.string(100))
            .is_some_and(|value| value == "AXSecureTextField");
        if secure || !matches!(role.as_str(), "AXTextArea" | "AXTextField" | "AXComboBox") {
            return None;
        }
        let selection = selection_range(&read(field, "AXSelectedTextRange", deadline)?).ok()?;
        Some(Self { focus, selection })
    }

    pub(super) fn selection_in(&self, window: &OwnedCf) -> Result<TextRange, Failure> {
        if self
            .focus
            .window
            .as_ref()
            .is_some_and(|original| unsafe { CFEqual(original.0, window.0) != 0 })
        {
            Ok(self.selection)
        } else {
            Err(Failure::FocusElementChanged)
        }
    }

    pub(super) fn matches(&self, field: &OwnedCf) -> bool {
        let Some(original) = self.focus.field.as_ref() else {
            return false;
        };
        let deadline = read_deadline();
        (unsafe { CFEqual(original.0, field.0) != 0 })
            && self.focus.matches(deadline)
            && read(field, "AXSelectedTextRange", deadline)
                .and_then(|now| selection_range(&now).ok())
                == Some(self.selection)
    }
}

impl OverlayFocus {
    /// A rejected control is an exclusion area only. Never mark or deliver to it.
    pub(crate) fn exclusion(pid: i32) -> Option<CGRect> {
        if !trusted() || secure_input() || pid <= 0 || pid == unsafe { libc::getpid() } {
            return None;
        }
        let deadline = read_deadline();
        let app = OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        let field = element(&app, "AXFocusedUIElement", deadline)?;
        focus::bounds_rect(|key| read(&field, key, deadline))
    }

    pub(crate) fn capture(pid: i32) -> Option<Self> {
        // Do not start a tree scan, prompt, or read field values. In-process
        // focus is read directly by AppKit instead of sending AX IPC to self.
        if !trusted() || secure_input() || pid <= 0 || pid == unsafe { libc::getpid() } {
            return None;
        }
        let app = OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        let deadline = read_deadline();
        let window = element(&app, "AXFocusedWindow", deadline);
        let field = element(&app, "AXFocusedUIElement", deadline);
        (window.is_some() || field.is_some()).then_some(Self { app, window, field })
    }

    fn matches(&self, deadline: Instant) -> bool {
        [
            (&self.window, "AXFocusedWindow"),
            (&self.field, "AXFocusedUIElement"),
        ]
        .into_iter()
        .all(|(original, key)| {
            original.as_ref().is_none_or(|original| {
                element(&self.app, key, deadline)
                    .is_some_and(|now| unsafe { CFEqual(original.0, now.0) != 0 })
            })
        })
    }

    pub(crate) fn observe(&self) -> Option<(Option<CGRect>, Option<CGRect>)> {
        let deadline = read_deadline();
        if !trusted() || secure_input() || !self.matches(deadline) {
            return None;
        }

        // Window bounds are a screen hint, never evidence of the input area.
        let bounds = |owner: &OwnedCf| focus::bounds_rect(|key| read(owner, key, deadline));
        let field = self.field.as_ref().and_then(bounds);
        let window = if field.is_none() {
            self.window.as_ref().and_then(bounds)
        } else {
            None
        };
        Some((field, window))
    }
}
