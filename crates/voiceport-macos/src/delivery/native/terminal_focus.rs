//! Observe focus transitions that a final AX snapshot alone cannot see.
use super::*;
use core_foundation::base::CFRetain;
use core_foundation::runloop::{
    CFRunLoopAddSource, CFRunLoopGetMain, CFRunLoopSourceInvalidate, CFRunLoopSourceRef,
    kCFRunLoopCommonModes,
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

/// Use AppKit input observations across the session. Counters also detect HID
/// input during the synchronous final checks, before callbacks can run again.
pub(super) fn hid_input() -> [u32; 4] {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return [0; 4];
    }
    // LeftMouseDown, RightMouseDown, KeyDown, OtherMouseDown, HID system state.
    [1, 3, 10, 25].map(|event| unsafe { CGEventSourceCounterForEventType(1, event) })
}

pub(super) fn menu_holds_focus(menu: Option<&super::super::MenuInput>) -> bool {
    let Some(controls) = menu else { return false };
    #[cfg(test)]
    if let Some((own_app_frontmost, key_window)) = acceptance_fixture::menu_focus() {
        return permits_menu_focus(controls, own_app_frontmost, key_window);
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
    own_app_frontmost: bool,
    key_window: Option<isize>,
) -> bool {
    controls.holds_idle_focus(own_app_frontmost, key_window)
        || (own_app_frontmost && key_window.is_none() && controls.presenting_panel.get())
}

pub(super) struct State {
    window: OwnedCf,
    element: OwnedCf,
    failure: Cell<Option<Failure>>,
}

impl State {
    pub(super) fn invalidate(&self, failure: Failure) {
        if self.failure.get().is_none() {
            self.failure.set(Some(failure));
        }
    }

    pub(super) fn activated(
        &self,
        activated: Option<libc::pid_t>,
        target: libc::pid_t,
        own: libc::pid_t,
        approved_menu_focus: impl FnOnce() -> bool,
    ) {
        if activated != Some(target) && !(activated == Some(own) && approved_menu_focus()) {
            self.invalidate(Failure::FocusApplicationChanged);
        }
    }

    #[cfg(test)]
    pub(super) fn observe_fixture_focus(&self, element: &OwnedCf, window: bool) {
        let name = CFString::new(if window {
            FOCUSED_WINDOW
        } else {
            FOCUSED_ELEMENT
        });
        unsafe {
            focus_changed(
                ptr::null(),
                element.0,
                name.as_CFTypeRef(),
                ptr::from_ref(self).cast_mut().cast(),
            );
        }
    }
}

unsafe extern "C" fn focus_changed(
    _observer: CFTypeRef,
    element: CFTypeRef,
    notification: CFTypeRef,
    context: *mut c_void,
) {
    // Installed on the main run loop; Watch removes the source before dropping
    // its reference to State. AX owns both callback arguments for this call.
    let state = unsafe { &*context.cast::<State>() };
    let window =
        unsafe { CFEqual(notification, CFString::new(FOCUSED_WINDOW).as_CFTypeRef()) } != 0;
    let expected = if window {
        &state.window
    } else {
        &state.element
    };
    if element.is_null() || unsafe { CFEqual(element, expected.0) } == 0 {
        state.invalidate(Failure::FocusElementChanged);
    }
}

pub(super) struct Watch {
    state: Rc<State>,
    ax: Option<OwnedCf>,
    activation: Option<(Retained<NSNotificationCenter>, Retained<AnyObject>)>,
}

impl Watch {
    pub(super) fn start(
        pid: libc::pid_t,
        window: &OwnedCf,
        element: &OwnedCf,
        menu: Option<&super::super::MenuInput>,
    ) -> Result<Self, Failure> {
        let state = Rc::new(State {
            window: OwnedCf(unsafe { CFRetain(window.0) }),
            element: OwnedCf(unsafe { CFRetain(element.0) }),
            failure: Cell::new(None),
        });
        #[cfg(test)]
        if acceptance_fixture::install_terminal_focus(Rc::downgrade(&state)) {
            return Ok(Self {
                state,
                ax: None,
                activation: None,
            });
        }
        Self::check_access()?;
        let app =
            OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Monitor)?;
        let mut observer = ptr::null();
        if unsafe { AXObserverCreate(pid, focus_changed, &mut observer) } != 0 {
            return Err(Failure::Monitor);
        }
        let ax = OwnedCf::new(observer).ok_or(Failure::Monitor)?;
        let context = Rc::as_ptr(&state).cast_mut().cast();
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
        let activity = state.clone();
        let menu = menu.cloned();
        let activation = RcBlock::new(move |note: NonNull<NSNotification>| {
            let activated = unsafe { note.as_ref() }
                .userInfo()
                .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }))
                .and_then(|app| app.downcast::<NSRunningApplication>().ok())
                .map(|app| app.processIdentifier());
            let own = unsafe { libc::getpid() };
            activity.activated(activated, pid, own, || menu_holds_focus(menu.as_ref()));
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
        Ok(Self {
            state,
            ax: Some(ax),
            activation: Some((center, token.into())),
        })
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
