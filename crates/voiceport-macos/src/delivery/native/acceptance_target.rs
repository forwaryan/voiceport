//! A private Orca target must advertise independently provisioned, per-run AX IDs.
use super::*;
use crate::acceptance::Preferences;
use core_foundation::number::{CFNumber, CFNumberGetTypeID, CFNumberIsFloatType};

pub(super) struct Binding {
    launch: f64,
    window: OwnedCf,
    prefs: &'static Preferences,
    pub(super) needs_empty: bool,
}

pub(super) fn launch_time(pid: i32) -> Result<f64, Failure> {
    application_launch(pid, ORCA)
}

pub(super) fn application_launch(pid: i32, bundle: &str) -> Result<f64, Failure> {
    #[cfg(test)]
    if let Some(result) = super::acceptance_fixture::launch_time(pid) {
        return result;
    }
    let app = frontmost_application()?;
    if app.processIdentifier() != pid
        || bundle_identifier(&app) != bundle
        || app.isTerminated()
        || !app.isFinishedLaunching()
        || app.isHidden()
    {
        return Err(Failure::FocusApplicationChanged);
    }
    app.launchDate()
        .map(|date| date.timeIntervalSinceReferenceDate())
        .filter(|time| time.is_finite())
        .ok_or(Failure::AcceptanceTarget)
}

fn matches(object: &OwnedCf, key: &str, expected: &str) -> bool {
    attribute(object.0, key)
        .ok()
        .and_then(|value| value.string(512))
        .as_deref()
        == Some(expected)
}

fn same(left: &OwnedCf, right: &OwnedCf) -> bool {
    unsafe { CFEqual(left.0, right.0) != 0 }
}

impl Binding {
    pub(super) fn validate(&self, element: &OwnedCf) -> Result<(), Failure> {
        if crate::acceptance::orca_terminal_label(&self.prefs.orca_composer_description) {
            return Err(Failure::AcceptanceTarget);
        }
        let pid = self.prefs.orca_pid;
        if launch_time(pid)? != self.launch {
            return Err(Failure::FocusApplicationChanged);
        }
        let current = application_element(pid, "AXFocusedUIElement")?;
        if !same(&current, element) {
            return Err(Failure::FocusElementChanged);
        }
        let owner = attribute(element.0, "AXWindow").map_err(|_| Failure::AcceptanceTarget)?;
        if !same(&owner, &self.window)
            || !same(&application_window(pid)?, &self.window)
            || !matches(&self.window, "AXTitle", &self.prefs.orca_window_title)
            || !matches(
                &self.window,
                "AXIdentifier",
                &format!("voiceport-acceptance-{}-window", self.prefs.run_id()),
            )
            || !matches(element, "AXRole", "AXTextArea")
            || !matches(
                element,
                "AXDescription",
                &self.prefs.orca_composer_description,
            )
            || !matches(
                element,
                "AXIdentifier",
                &format!("voiceport-acceptance-{}-composer", self.prefs.run_id()),
            )
        {
            return Err(Failure::AcceptanceTarget);
        }
        Ok(())
    }
}

pub(super) fn capture(
    expected: Option<&model::ApplicationTarget>,
    stop_shortcut: Option<model::StopShortcut>,
    prefs: &'static Preferences,
) -> Result<Captured, Failure> {
    let pid = prefs.orca_pid;
    model::verify_application(expected, pid, ORCA)?;
    let launch = launch_time(pid)?;
    let window = application_window(pid)?;
    let element = application_element(pid, "AXFocusedUIElement")?;
    let monitor = UserMonitor::start(stop_shortcut, None)?;
    let inner = NativeTarget {
        pid,
        bundle: ORCA.into(),
        element,
        field: OrcaField::Editor,
        terminal_window: None,
        monitor: Some(monitor),
        selection_binding: None,
        acceptance: Some(Binding {
            launch,
            window,
            prefs,
            needs_empty: true,
        }),
        pending: None,
        _main_only: std::marker::PhantomData,
    };
    let pacing = keyboard_pacing(ORCA, "AXTextArea", false, false).ok_or(Failure::Role)?;
    // ChunkedInput captures the single baseline via the same guarded read used
    // for submit and readback. No normalization of apparent placeholder text.
    Ok(Captured::Keyboard(
        Box::new(KeyboardTarget::new(inner, None, None)),
        pacing,
    ))
}

pub(super) fn require_zero_characters(element: &OwnedCf) -> Result<(), Failure> {
    let value =
        attribute(element.0, "AXNumberOfCharacters").map_err(|_| Failure::AcceptanceEmpty)?;
    let is_integer = unsafe {
        CFGetTypeID(value.0) == CFNumberGetTypeID() && CFNumberIsFloatType(value.0.cast()) == 0
    };
    if !is_integer {
        return Err(Failure::AcceptanceEmpty);
    }
    let number = unsafe { CFNumber::wrap_under_get_rule(value.0.cast()) };
    if number.to_i64() != Some(0) {
        return Err(Failure::AcceptanceEmpty);
    }
    Ok(())
}
