//! Latch terminal focus changes even if the original field later returns.
use super::*;
use core_foundation::{
    base::CFRetain,
    runloop::{
        CFRunLoopAddSource, CFRunLoopGetMain, CFRunLoopSourceInvalidate, CFRunLoopSourceRef,
        kCFRunLoopCommonModes,
    },
};
use objc2_app_kit::{NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue};

const FOCUSED_WINDOW: &str = "AXFocusedWindowChanged";
const FOCUSED_ELEMENT: &str = "AXFocusedUIElementChanged";

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXObserverCreate(
        pid: libc::pid_t,
        callback: unsafe extern "C" fn(CFTypeRef, CFTypeRef, CFTypeRef, *mut c_void),
        observer: *mut CFTypeRef,
    ) -> i32;
    fn AXObserverAddNotification(
        observer: CFTypeRef,
        element: CFTypeRef,
        name: CFTypeRef,
        context: *mut c_void,
    ) -> i32;
    fn AXObserverGetRunLoopSource(observer: CFTypeRef) -> CFRunLoopSourceRef;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGPreflightPostEventAccess() -> bool;
    fn CGEventSourceCounterForEventType(state: i32, event: u32) -> u32;
}

/// Physical input observed independently of main-thread AppKit callbacks.
#[derive(Clone, Copy)]
pub(super) struct HidInput {
    at: Instant,
    counts: [u32; 4],
}

impl HidInput {
    pub(super) fn sample() -> Self {
        let at = Instant::now();
        #[cfg(test)]
        if let Some(counts) = acceptance_fixture::hid_input() {
            return Self { at, counts };
        }
        // LeftMouseDown, RightMouseDown, KeyDown, OtherMouseDown, HID system state.
        let counts =
            [1, 3, 10, 25].map(|event| unsafe { CGEventSourceCounterForEventType(1, event) });
        Self { at, counts }
    }

    pub(super) fn single_key_since(self, before: Self) -> bool {
        let mut expected = before.counts;
        expected[2] = expected[2].wrapping_add(1);
        self.counts == expected
    }

    pub(super) fn matches_press(self, before: Self, at: Instant) -> bool {
        before.at <= at && at <= self.at && self.single_key_since(before)
    }

    pub(super) fn check(self) -> Result<(), Failure> {
        self.check_against(Self::sample())
    }

    pub(super) fn check_against(self, other: Self) -> Result<(), Failure> {
        if self.counts != other.counts {
            return Err(Failure::UserInput);
        }
        Ok(())
    }
}

pub(super) fn menu_holds_focus(menu: Option<&super::super::MenuInput>) -> bool {
    let Some(controls) = menu else { return false };
    #[cfg(test)]
    if let Some((frontmost, window)) = acceptance_fixture::terminal_menu_focus() {
        return permits_menu_focus(controls, frontmost, window);
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let own_app_frontmost = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .is_some_and(|app| app.processIdentifier() == unsafe { libc::getpid() });
    let key_window = NSApplication::sharedApplication(mtm)
        .keyWindow()
        .map(|window| window.windowNumber());
    permits_menu_focus(controls, own_app_frontmost, key_window)
}

fn permits_menu_focus(
    controls: &super::super::MenuControls,
    frontmost: bool,
    key_window: Option<isize>,
) -> bool {
    controls.holds_idle_focus(frontmost, key_window)
        || (frontmost && key_window.is_none() && controls.presenting_panel.get())
}

pub(super) struct State {
    window: OwnedCf,
    element: OwnedCf,
    failure: Cell<Option<Failure>>,
}

impl State {
    fn invalidate(&self, failure: Failure) {
        if self.failure.get().is_none() {
            self.failure.set(Some(failure));
        }
    }

    pub(super) fn activated(&self, current: Option<i32>, target: i32, own: i32, menu: bool) {
        if current != Some(target) && !(current == Some(own) && menu) {
            self.invalidate(Failure::FocusApplicationChanged);
        }
    }

    pub(super) fn observe_focus(&self, actual: CFTypeRef, window: bool) {
        let expected = if window { &self.window } else { &self.element };
        if actual.is_null() || unsafe { CFEqual(actual, expected.0) } == 0 {
            self.invalidate(Failure::FocusElementChanged);
        }
    }
}

unsafe extern "C" fn focus_changed(
    _observer: CFTypeRef,
    element: CFTypeRef,
    notification: CFTypeRef,
    context: *mut c_void,
) {
    // The main run-loop source is invalidated before Watch releases State.
    let state = unsafe { &*context.cast::<State>() };
    let window =
        unsafe { CFEqual(notification, CFString::new(FOCUSED_WINDOW).as_CFTypeRef()) } != 0;
    state.observe_focus(element, window);
}

pub(super) struct Watch {
    state: Rc<State>,
    ax: Option<OwnedCf>,
    activation: Option<(Retained<NSNotificationCenter>, Retained<AnyObject>)>,
    launch: f64,
    identifier: Option<String>,
}

impl Watch {
    pub(super) fn start(
        pid: libc::pid_t,
        element: &OwnedCf,
        menu: Option<&super::super::MenuInput>,
    ) -> Result<Self, Failure> {
        let window = application_window(pid)?;
        let state = Rc::new(State {
            window,
            element: OwnedCf(unsafe { CFRetain(element.0) }),
            failure: Cell::new(None),
        });
        let mut watch = Self {
            state,
            ax: None,
            activation: None,
            launch: acceptance_target::launch_time(pid)?,
            identifier: field_identifier(element)?,
        };
        #[cfg(test)]
        if acceptance_fixture::install_terminal_focus(Rc::downgrade(&watch.state)) {
            watch.check_target(pid)?;
            return Ok(watch);
        }
        Self::check_access()?;
        let app =
            OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Monitor)?;
        let mut observer = ptr::null();
        if unsafe { AXObserverCreate(pid, focus_changed, &mut observer) } != 0 {
            return Err(Failure::Monitor);
        }
        let ax = OwnedCf::new(observer).ok_or(Failure::Monitor)?;
        let context = Rc::as_ptr(&watch.state).cast_mut().cast();
        for name in [FOCUSED_WINDOW, FOCUSED_ELEMENT] {
            let name = CFString::new(name);
            if unsafe { AXObserverAddNotification(ax.0, app.0, name.as_CFTypeRef(), context) } != 0
            {
                return Err(Failure::Monitor);
            }
        }
        let source = unsafe { AXObserverGetRunLoopSource(ax.0) };
        if source.is_null() {
            return Err(Failure::Monitor);
        }
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let activity = watch.state.clone();
        let menu = menu.cloned();
        let activation = RcBlock::new(move |note: NonNull<NSNotification>| {
            let current = unsafe { note.as_ref() }
                .userInfo()
                .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }))
                .and_then(|app| app.downcast::<NSRunningApplication>().ok())
                .map(|app| app.processIdentifier());
            let own = unsafe { libc::getpid() };
            activity.activated(
                current,
                pid,
                own,
                current == Some(own) && menu_holds_focus(menu.as_ref()),
            );
        });
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &activation,
            )
        };
        unsafe { CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes) };
        watch.ax = Some(ax);
        watch.activation = Some((center, token.into()));
        watch.check_target(pid)?;
        Ok(watch)
    }

    fn check_access() -> Result<(), Failure> {
        if !unsafe { CGPreflightListenEventAccess() } {
            return Err(Failure::Monitor);
        }
        if !unsafe { CGPreflightPostEventAccess() } {
            return Err(Failure::Event);
        }
        Ok(())
    }

    pub(super) fn check(&self) -> Result<(), Failure> {
        if self.ax.is_some() {
            Self::check_access()?;
        }
        self.state.failure.get().map_or(Ok(()), Err)
    }

    pub(super) fn check_target(&self, pid: i32) -> Result<(), Failure> {
        self.check()?;
        if acceptance_target::launch_time(pid)? != self.launch {
            return Err(Failure::FocusApplicationChanged);
        }
        let window = application_window(pid)?;
        let owner = attribute(self.state.element.0, "AXWindow").map_err(|_| Failure::Focus)?;
        if unsafe { CFEqual(window.0, self.state.window.0) } == 0
            || unsafe { CFEqual(owner.0, self.state.window.0) } == 0
            || field_identifier(&self.state.element)? != self.identifier
        {
            return Err(Failure::FocusElementChanged);
        }
        Ok(())
    }
}

fn field_identifier(element: &OwnedCf) -> Result<Option<String>, Failure> {
    match attribute(element.0, "AXIdentifier") {
        Ok(value) => value.string(1_000).map(Some).ok_or(Failure::Focus),
        Err(AX_UNSUPPORTED | AX_NO_VALUE) => Ok(None),
        Err(status) => Err(Failure::FocusRead(status)),
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(ax) = &self.ax {
            unsafe { CFRunLoopSourceInvalidate(AXObserverGetRunLoopSource(ax.0)) };
        }
        if let Some((center, token)) = &self.activation {
            unsafe { center.removeObserver(token) };
        }
    }
}
