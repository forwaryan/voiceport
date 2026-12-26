//! Native boundary. Nothing here captures a target until `capture` is called.
use super::model::{
    self, Failure, KeyboardPacing, PasteTarget, ReplacementFailure, Snapshot, Target,
    TerminalTarget, TextRange,
};
#[cfg(test)]
pub(super) mod acceptance_fixture;
mod acceptance_target;
mod clipboard;
mod focus;
mod modifiers;
mod orca_draft;
pub(crate) mod overlay_focus;
mod paste_key;
mod terminal_focus;
mod wechat;
use block2::RcBlock;
use core_foundation::{
    base::{CFEqual, CFGetTypeID, CFRange, CFRelease, CFTypeID, CFTypeRef, TCFType},
    boolean::{CFBooleanGetTypeID, kCFBooleanTrue},
    dictionary::CFDictionary,
    number::{CFNumber, CFNumberGetTypeID, CFNumberIsFloatType},
    string::{CFString, CFStringGetCharacters, CFStringGetLength, CFStringGetTypeID},
};
use objc2::{MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventType, NSPasteboard, NSPasteboardTypeString,
    NSRunningApplication, NSWorkspace,
};
use objc2_foundation::NSString;
use std::{
    cell::Cell,
    ffi::c_void,
    ptr::{self, NonNull},
    rc::Rc,
    time::{Duration, Instant},
};
use voiceport_control::trace::{DeliveryRoute, DeliveryTarget, RouteBasis, SnapshotComparison};

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn NSLog(format: &NSString, ...);
}

// AXUIElement / AXValue are CF objects. These declarations deliberately keep
// ownership explicit; successful Copy/Create calls are balanced by OwnedCf.
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> bool;
    fn AXUIElementCreateApplication(pid: libc::pid_t) -> CFTypeRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        key: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(element: CFTypeRef, key: CFTypeRef, result: *mut u8) -> i32;
    fn AXUIElementSetAttributeValue(element: CFTypeRef, key: CFTypeRef, value: CFTypeRef) -> i32;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetType(value: CFTypeRef) -> u32;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, result: *mut c_void) -> bool;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
    fn CGEventGetIntegerValueField(event: *const c_void, field: u32) -> i64;
    fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    fn CGEventKeyboardSetUnicodeString(event: CFTypeRef, length: usize, units: *const u16);
    fn CGEventKeyboardGetUnicodeString(
        event: CFTypeRef,
        capacity: usize,
        actual: *mut usize,
        units: *mut u16,
    );
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CFTypeRef, field: u32, value: i64);
    fn CGEventPostToPid(pid: libc::pid_t, event: CFTypeRef);
}
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

const AX_CF_RANGE: u32 = 4;
const AX_UNSUPPORTED: i32 = -25205;
const AX_NO_VALUE: i32 = -25212;
const ORCA: &str = crate::acceptance::ORCA;
const CODEX: &str = "com.openai.codex";
const MYFLICKER: &str = "com.kuaishou.codeflicker.editor";
const WECHAT: &str = "com.tencent.xinWeChat";
const EMPTY_CARET: TextRange = TextRange {
    location: 0,
    length: 0,
};

struct OwnedCf(CFTypeRef);
impl OwnedCf {
    fn new(value: CFTypeRef) -> Option<Self> {
        if value.is_null() {
            None
        } else {
            Some(Self(value))
        }
    }
    fn string(&self, limit: usize) -> Option<String> {
        unsafe {
            if CFGetTypeID(self.0) != CFStringGetTypeID() {
                return None;
            }
            let length = CFStringGetLength(self.0.cast());
            if length < 0 || length as usize > limit {
                return None;
            }
            let mut units = vec![0u16; length as usize];
            CFStringGetCharacters(
                self.0.cast(),
                CFRange {
                    location: 0,
                    length,
                },
                units.as_mut_ptr(),
            );
            // AX may return malformed UTF-16. Never silently replace surrogates.
            String::from_utf16(&units).ok()
        }
    }
}
impl Drop for OwnedCf {
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.0);
        }
    }
}

pub(super) fn main_thread() -> bool {
    unsafe { libc::pthread_main_np() != 0 }
}
pub(super) fn trusted() -> bool {
    main_thread() && unsafe { AXIsProcessTrusted() }
}
pub(super) fn secure_input() -> bool {
    // Unknown security state off the main thread fails closed.
    !main_thread() || unsafe { IsSecureEventInputEnabled() }
}

pub(super) fn request_accessibility() {
    if !main_thread() {
        return;
    }
    let key = CFString::new("AXTrustedCheckOptionPrompt");
    let yes = core_foundation::boolean::CFBoolean::true_value();
    let options = CFDictionary::from_CFType_pairs(&[(key, yes)]);
    // Called only from the explicit permission button; capture never prompts.
    unsafe {
        AXIsProcessTrustedWithOptions(options.as_CFTypeRef());
    }
}

pub(super) fn copy(text: &str, pasteboard: impl FnOnce() -> Retained<NSPasteboard>) -> bool {
    if !main_thread() {
        return false;
    }
    let board = pasteboard();
    board.clearContents();
    // Manual copy preserves newlines and control characters exactly.
    unsafe { board.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) }
}

fn check_input_access() -> Result<(), Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return Ok(());
    }
    if !main_thread() {
        return Err(Failure::MainThread);
    }
    if !trusted() {
        return Err(Failure::Accessibility);
    }
    if secure_input() {
        return Err(Failure::SecureInput);
    }
    Ok(())
}

fn frontmost_application() -> Result<Retained<NSRunningApplication>, Failure> {
    let app = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .ok_or(Failure::Focus)?;
    let pid = app.processIdentifier();
    if pid == unsafe { libc::getpid() } {
        return Err(Failure::Application);
    }
    if pid <= 0 {
        return Err(Failure::Focus);
    }
    Ok(app)
}

fn bundle_identifier(app: &NSRunningApplication) -> String {
    app.bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn frontmost() -> Result<(libc::pid_t, String), Failure> {
    #[cfg(test)]
    if let Some(pid) = acceptance_fixture::pid() {
        return Ok((pid, acceptance_fixture::bundle().into()));
    }
    let app = frontmost_application()?;
    Ok((app.processIdentifier(), bundle_identifier(&app)))
}

fn attribute(element: CFTypeRef, name: &str) -> Result<OwnedCf, i32> {
    #[cfg(test)]
    if let Some(value) = acceptance_fixture::attribute(element, name) {
        return value;
    }
    let key = CFString::new(name);
    let mut value = ptr::null();
    let result = unsafe { AXUIElementCopyAttributeValue(element, key.as_CFTypeRef(), &mut value) };
    // AX output is valid only on success, even if a transport error leaves a
    // non-null output. Never inspect or release unowned error output.
    if result != 0 {
        return Err(result);
    }
    OwnedCf::new(value).ok_or(AX_NO_VALUE)
}

fn settable(element: CFTypeRef, name: &str) -> Result<bool, Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return Ok(acceptance_fixture::owned_handle(element));
    }
    let key = CFString::new(name);
    let mut value = 0;
    let status = unsafe { AXUIElementIsAttributeSettable(element, key.as_CFTypeRef(), &mut value) };
    writable_result(status, value)
}

fn writable_result(status: i32, value: u8) -> Result<bool, Failure> {
    match status {
        0 if value <= 1 => Ok(value == 1),
        // Explicitly absent capability is known false, permitting the other
        // supported write path. Transport/permission failures remain unknown.
        AX_UNSUPPORTED | AX_NO_VALUE => Ok(false),
        _ => Err(Failure::Writable),
    }
}

fn enabled_result(status: i32, enabled: Option<bool>) -> Result<(), Failure> {
    match (status, enabled) {
        (0, Some(true)) | (AX_UNSUPPORTED, _) => Ok(()),
        // NSTextView omits optional AXEnabled. Its explicit selection/text
        // write capabilities are still required below. A known disabled value,
        // malformed boolean or AX transport/permission failure remains blocked.
        _ => Err(Failure::Disabled),
    }
}

fn set(element: CFTypeRef, name: &str, value: CFTypeRef) -> Result<(), Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        let value = OwnedCf(unsafe { core_foundation::base::CFRetain(value) });
        return acceptance_fixture::set(element, name, &value);
    }
    let key = CFString::new(name);
    if unsafe { AXUIElementSetAttributeValue(element, key.as_CFTypeRef(), value) } == 0 {
        Ok(())
    } else {
        Err(Failure::Write)
    }
}

fn focused(
    pid: libc::pid_t,
    shortcut: Option<&overlay_focus::ShortcutFocus>,
    window: Option<&OwnedCf>,
) -> Result<OwnedCf, Failure> {
    focus::resolve(pid, shortcut, window).map(|resolved| resolved.element)
}

fn history_role_safe(element: &OwnedCf) -> bool {
    let ordinary = |value: OwnedCf| {
        value
            .string(1_000)
            .is_some_and(|role| role != "AXSecureTextField")
    };
    attribute(element.0, "AXRole").is_ok_and(ordinary)
        && match attribute(element.0, "AXSubrole") {
            Ok(value) => ordinary(value),
            Err(AX_UNSUPPORTED | AX_NO_VALUE) => true,
            Err(_) => false,
        }
}

fn history_observation(
    expected: Option<&model::ApplicationTarget>,
    pid: libc::pid_t,
    bundle: &str,
    safe: bool,
) -> Option<super::HistoryFocus> {
    // Do not use an AX role if the application changed while we were reading it.
    let unchanged = safe
        && !secure_input()
        && NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .is_some_and(|app| app.processIdentifier() == pid && bundle_identifier(&app) == bundle);
    super::HistoryFocus::checked(expected, pid, bundle, unchanged)
}

/// Observe one application's identity and AX role without preparing delivery.
pub(super) fn history_focus(
    expected: Option<&model::ApplicationTarget>,
) -> Option<super::HistoryFocus> {
    if secure_input() {
        return None;
    }
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let pid = app.processIdentifier();
    let bundle = bundle_identifier(&app);
    let safe = pid == unsafe { libc::getpid() }
        || (pid > 0
            && trusted()
            && focused(pid, None, None).is_ok_and(|element| history_role_safe(&element)));
    history_observation(expected, pid, &bundle, safe)
}

/// Explicit diagnostic: reads only target metadata, never field text or permissions.
pub(super) fn diagnose_input() -> serde_json::Value {
    diagnose_input_impl(None)
}

/// Opt-in, content-free emptiness guard for controlled Orca write probes.
/// Report only whether the focused value is empty (or only the supplied
/// placeholder at caret 0/0) and AXNumberOfCharacters is integer zero.
pub(super) fn diagnose_input_empty(placeholder: &str) -> serde_json::Value {
    diagnose_input_impl(Some(placeholder))
}

fn diagnose_input_impl(placeholder: Option<&str>) -> serde_json::Value {
    let mut result = serde_json::json!({
        "mainThread": main_thread(), "accessibilityTrusted": trusted(),
        "secureInput": secure_input(),
    });
    if !main_thread() || !trusted() {
        return result;
    }
    let (pid, bundle) = match frontmost() {
        Ok(target) => target,
        Err(failure) => {
            result["failure"] = failure.message().into();
            return result;
        }
    };
    result["pid"] = pid.into();
    result["bundle"] = bundle.into();
    inspect_focus_with(pid, result, placeholder)
}

/// Explicit metadata-only inspection of a running application without activation.
/// This does not arm delivery or adopt a background application's focus.
pub(super) fn diagnose_application(pid: libc::pid_t) -> serde_json::Value {
    let result = serde_json::json!({
        "mainThread": main_thread(), "accessibilityTrusted": trusted(),
        "secureInput": secure_input(), "pid": pid,
        "bundle": NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .and_then(|app| app.bundleIdentifier()).map(|id| id.to_string()),
        "frontmost": frontmost().is_ok_and(|(current, _)| current == pid),
    });
    if !main_thread() || !trusted() || pid <= 0 || pid == unsafe { libc::getpid() } {
        return result;
    }
    inspect_focus(pid, result)
}

fn inspect_focus(pid: libc::pid_t, result: serde_json::Value) -> serde_json::Value {
    inspect_focus_with(pid, result, None)
}

fn inspect_focus_with(
    pid: libc::pid_t,
    mut result: serde_json::Value,
    placeholder: Option<&str>,
) -> serde_json::Value {
    let resolved = match focus::resolve(pid, None, None) {
        Ok(resolved) => resolved,
        Err(failure) => {
            if let Some(status) = failure.focus_status() {
                result["focusedElementAXError"] = status.into();
            }
            result["failure"] = failure.message().into();
            return result;
        }
    };
    result["focusSource"] = resolved.source.into();
    let element = resolved.element;
    result["bounds"] = focus::bounds(&element);
    // Custom web editors can put draft text in AXDescription. Only Orca's
    // dedicated terminal classification needs that attribute in diagnostics.
    let mut names = vec!["AXRole", "AXSubrole", "AXIdentifier"];
    if result["bundle"] == ORCA {
        names.push("AXDescription");
    }
    for name in names {
        match attribute(element.0, name) {
            Ok(value) => result[name] = value.string(1_000).into(),
            Err(status) => result[format!("{name}Error")] = status.into(),
        }
    }
    for name in ["AXEnabled", "AXEditable"] {
        match attribute(element.0, name) {
            Ok(value) => {
                result[format!("{name}IsBoolean")] =
                    (unsafe { CFGetTypeID(value.0) == CFBooleanGetTypeID() }).into();
                result[name] = (unsafe { CFEqual(value.0, kCFBooleanTrue.cast()) != 0 }).into();
            }
            Err(status) => result[format!("{name}Error")] = status.into(),
        }
    }
    for name in ["AXSelectedTextRange", "AXSelectedText", "AXValue"] {
        result[format!("{name}Settable")] = match settable(element.0, name) {
            Ok(value) => value.into(),
            Err(failure) => failure.message().into(),
        };
    }
    result["webContent"] = match focus::web_content(&element) {
        Ok(value) => value.into(),
        Err(failure) => failure.message().into(),
    };
    if let Some(placeholder) = placeholder {
        if result["bundle"] == ORCA {
            let empty = inspect_empty_target(&element, placeholder);
            if let Some(object) = result.as_object_mut()
                && let Some(fields) = empty.as_object()
            {
                object.extend(fields.clone());
            }
        } else {
            result["empty"] = false.into();
            result["emptyRefusal"] = "empty target guard requires Orca".into();
        }
    }
    result
}

fn inspect_empty_target(element: &OwnedCf, placeholder: &str) -> serde_json::Value {
    let mut result = serde_json::json!({
        "AXValueEmpty": false, "AXValuePlaceholderOnly": false,
        "AXSelectedTextRangeEmpty": false, "AXNumberOfCharactersZero": false,
        "empty": false,
    });
    let text = match attribute(element.0, "AXValue") {
        Ok(value) => match value.string(model::MAX_FIELD) {
            Some(text) => text,
            None => {
                result["AXValueError"] = "invalid or oversized string".into();
                return result;
            }
        },
        Err(status) => {
            result["AXValueError"] = status.into();
            return result;
        }
    };
    let selection = match attribute(element.0, "AXSelectedTextRange")
        .map_err(|_| Failure::Selection)
        .and_then(|value| selection_range(&value))
    {
        Ok(selection) => selection,
        Err(failure) => {
            result["AXSelectedTextRangeError"] = failure.message().into();
            return result;
        }
    };
    let character_count_zero = match attribute(element.0, "AXNumberOfCharacters") {
        Ok(value) => {
            let is_integer = unsafe {
                CFGetTypeID(value.0) == CFNumberGetTypeID()
                    && CFNumberIsFloatType(value.0.cast()) == 0
            };
            is_integer
                && unsafe { CFNumber::wrap_under_get_rule(value.0.cast()).to_i64() == Some(0) }
        }
        Err(status) => {
            result["AXNumberOfCharactersError"] = status.into();
            false
        }
    };
    let value_empty = text.is_empty();
    let placeholder_only = placeholder_visible(&text, placeholder);
    let selection_empty = selection
        == (TextRange {
            location: 0,
            length: 0,
        });
    let empty = (value_empty || placeholder_only) && selection_empty && character_count_zero;
    result["AXValueEmpty"] = value_empty.into();
    result["AXValuePlaceholderOnly"] = placeholder_only.into();
    result["AXSelectedTextRangeEmpty"] = selection_empty.into();
    result["AXNumberOfCharactersZero"] = character_count_zero.into();
    result["empty"] = empty.into();
    result
}

/// Only the dedicated synthetic fixture may receive the fixed self-test string.
pub(super) fn self_test_fixture_focused() -> bool {
    let Ok((pid, bundle)) = frontmost() else {
        return false;
    };
    if bundle != "io.github.forwaryan.voiceport.input-fixture" {
        return false;
    }
    let Ok(element) = focused(pid, None, None) else {
        return false;
    };
    attribute(element.0, "AXIdentifier")
        .ok()
        .and_then(|v| v.string(100))
        .as_deref()
        == Some("voiceport.input-self-test")
        && attribute(element.0, "AXValue")
            .ok()
            .and_then(|v| v.string(100))
            .as_deref()
            == Some("左|右")
}

pub(super) enum Captured {
    Ordinary(Box<dyn Target>),
    Keyboard(Box<dyn Target>, KeyboardPacing),
    Terminal(Box<dyn TerminalTarget>),
    ClipboardPaste(Box<dyn PasteTarget>),
    Preparing(Box<dyn Preparation>),
}

pub(super) trait Preparation {
    fn poll(&mut self) -> Result<Option<Captured>, Failure>;
}

/// Electron can build its native accessibility tree asynchronously after an
/// assistive client first reads the application role. Bind the original window
/// and observe user activity BEFORE that request; never adopt a later focus.
struct FocusPreparation {
    pid: libc::pid_t,
    bundle: String,
    window: OwnedCf,
    monitor: Option<UserMonitor>,
    started: Instant,
    _main_only: std::marker::PhantomData<Rc<()>>,
}

fn application_window(pid: libc::pid_t) -> Result<OwnedCf, Failure> {
    application_element(pid, "AXFocusedWindow")
}

fn application_attribute_error(key: &str, status: i32) -> Failure {
    match (key, status) {
        ("AXFocusedUIElement", -25204) => Failure::FocusedElementUnresponsive,
        _ => Failure::FocusRead(status),
    }
}

fn application_element(pid: libc::pid_t, key: &str) -> Result<OwnedCf, Failure> {
    #[cfg(test)]
    if let Some(element) = acceptance_fixture::application_element(pid, key) {
        return element;
    }
    let app = OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Focus)?;
    // Messaging timeouts belong to each AX object, including fresh receivers
    // created during validation; equal focus-resolver objects do not share them.
    if unsafe { AXUIElementSetMessagingTimeout(app.0, 0.25) } != 0 {
        return Err(Failure::Focus);
    }
    let element =
        attribute(app.0, key).map_err(|status| application_attribute_error(key, status))?;
    if unsafe { CFGetTypeID(element.0) != AXUIElementGetTypeID() } {
        return Err(Failure::Focus);
    }
    if unsafe { AXUIElementSetMessagingTimeout(element.0, 0.25) } != 0 {
        return Err(Failure::Focus);
    }
    Ok(element)
}

impl FocusPreparation {
    fn start(pid: libc::pid_t, bundle: String, monitor: UserMonitor) -> Result<Self, Failure> {
        let window = application_window(pid)?;
        if let Some(pin) = &monitor.shortcut {
            pin.bind_window(&window)?;
        }
        let preparation = Self {
            pid,
            bundle,
            window,
            monitor: Some(monitor),
            started: Instant::now(),
            _main_only: std::marker::PhantomData,
        };
        preparation.check()?;
        #[cfg(test)]
        if acceptance_fixture::active() {
            // Synthetic receivers need no Electron AX activation.
            return Ok(preparation);
        }
        let app =
            OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Focus)?;
        // A standard read, not AXManualAccessibility / AXEnhancedUserInterface
        // setters. Electron enables native APIs when an assistive client asks
        // for its application role. Do this once, only on explicit dictation.
        if attribute(app.0, "AXRole")
            .ok()
            .and_then(|value| value.string(100))
            .as_deref()
            != Some("AXApplication")
        {
            return Err(Failure::Role);
        }
        preparation.check()?;
        Ok(preparation)
    }

    fn check(&self) -> Result<(), Failure> {
        check_input_access()?;
        self.monitor
            .as_ref()
            .ok_or(Failure::Monitor)?
            .check("focusPreparation")?;
        let (pid, bundle) = frontmost()?;
        if pid != self.pid || bundle != self.bundle {
            return Err(Failure::FocusApplicationChanged);
        }
        let window = application_window(pid)?;
        if unsafe { CFEqual(window.0, self.window.0) } == 0 {
            return Err(Failure::FocusElementChanged);
        }
        Ok(())
    }
}

fn generic_clipboard_fallback(bundle: &str) -> bool {
    // Orca's hidden terminal transport needs its dedicated description and
    // append-only classification. Missing capabilities/focus must not bypass it.
    bundle != ORCA
}

fn waiting_for_focus(failure: Failure, elapsed: Duration) -> bool {
    failure == Failure::FocusRead(AX_NO_VALUE) && elapsed < Duration::from_secs(2)
}

impl Preparation for FocusPreparation {
    fn poll(&mut self) -> Result<Option<Captured>, Failure> {
        self.check()?;
        let shortcut = self.monitor.as_ref().and_then(|m| m.shortcut.as_deref());
        let element = match focused(self.pid, shortcut, Some(&self.window)) {
            Ok(element) => element,
            Err(failure) if waiting_for_focus(failure, self.started.elapsed()) => {
                return Ok(None);
            }
            Err(failure) if shortcut.is_some_and(|pin| pin.pinned()) => {
                return Err(failure);
            }
            Err(failure)
                if generic_clipboard_fallback(&self.bundle)
                    && clipboard::missing_focus(failure) =>
            {
                self.check()?;
                return clipboard::ClipboardTarget::capture(
                    self.pid,
                    self.bundle.clone(),
                    Err(failure),
                    self.monitor.take().ok_or(Failure::Monitor)?,
                    None,
                )
                .map(|target| Some(Captured::ClipboardPaste(Box::new(target))));
            }
            Err(failure) => return Err(failure),
        };
        self.check()?;
        let monitor = self.monitor.take().ok_or(Failure::Monitor)?;
        if let Some(focus) = &monitor.shortcut {
            focus.bind(&element)?;
        }
        captured_target(self.pid, self.bundle.clone(), element, monitor, false, None).map(Some)
    }
}

pub(super) fn keyboard_pacing(
    bundle: &str,
    role: &str,
    terminal: bool,
    web: bool,
) -> Option<KeyboardPacing> {
    if terminal {
        return None;
    }
    match (bundle, role) {
        (CODEX, _) => Some(KeyboardPacing::Chunked),
        (ORCA, "AXTextArea") => Some(KeyboardPacing::Chunked),
        (_, "AXTextField" | "AXTextArea" | "AXComboBox") if web => Some(KeyboardPacing::Chunked),
        _ => None,
    }
}

fn wechat_window_fallback(bundle: &str, failure: Failure) -> bool {
    bundle == WECHAT
        && matches!(
            failure,
            Failure::FocusRead(AX_NO_VALUE | AX_UNSUPPORTED | -25208)
        )
}

fn placeholder_visible(text: &str, placeholder: &str) -> bool {
    !placeholder.is_empty() && text.strip_suffix('\n').unwrap_or(text) == placeholder
}

fn normalize_composer_placeholder(mut snapshot: Snapshot, placeholder: &str) -> Snapshot {
    // Orca's ProseMirror placeholder is CSS generated content: Chromium exposes
    // it as AXValue while the actual editable document and caret are empty.
    // Never select/delete that apparent text. Only normalize the empty caret;
    // subsequent writes are ordinary key events and must still be acknowledged.
    if placeholder_visible(&snapshot.text, placeholder)
        && snapshot.selection
            == (TextRange {
                location: 0,
                length: 0,
            })
    {
        snapshot.text.clear();
    }
    snapshot
}

pub(super) fn capture(
    expected: Option<&crate::delivery::model::ApplicationTarget>,
    stop_shortcut: Option<model::StopShortcut>,
    mut original_application: Option<&mut super::OriginalApplication>,
    acceptance: Option<&'static crate::acceptance::Preferences>,
    menu: Option<(Option<&overlay_focus::MenuFocus>, super::MenuInput)>,
) -> Result<Captured, Failure> {
    if !main_thread() {
        return Err(Failure::MainThread);
    }
    #[cfg(test)]
    if let Some(prefs) = acceptance.filter(|_| acceptance_fixture::active()) {
        return acceptance_target::capture(expected, stop_shortcut, prefs);
    }
    if !trusted() {
        return Err(Failure::Accessibility);
    }
    if secure_input() {
        return Err(Failure::SecureInput);
    }
    if let Some(prefs) = acceptance {
        return acceptance_target::capture(expected, stop_shortcut, prefs);
    }
    let menu_focus = match menu.as_ref() {
        Some((Some(focus), _)) if expected.is_some() => Some(*focus),
        Some(_) => return Err(Failure::Focus),
        None => None,
    };
    #[cfg(test)]
    let fixture =
        acceptance_fixture::pid().map(|pid| (pid, acceptance_fixture::bundle().into(), None));
    #[cfg(not(test))]
    let fixture: Option<(i32, String, Option<String>)> = None;
    let (pid, bundle, name) = match fixture {
        Some(identity) => identity,
        None => {
            let app = frontmost_application()?;
            let name = app.localizedName().map(|name| name.to_string());
            (app.processIdentifier(), bundle_identifier(&app), name)
        }
    };
    // The application selected by the start action must still be frontmost.
    model::verify_application(expected, pid, &bundle)?;
    // One monitor owns the session's immutable stop chord across capability
    // discovery, delayed focus and all clipboard fallback targets.
    let capture_input = (bundle == ORCA).then(|| {
        original_application
            .as_ref()
            .and_then(|application| application.shortcut.as_ref())
            .and_then(|focus| focus.capture_input)
            .unwrap_or_else(terminal_focus::HidInput::sample)
    });
    let mut monitor = UserMonitor::start(stop_shortcut, menu.map(|(_, controls)| controls))?;
    monitor.capture_input = capture_input;
    if let Some(original_application) = original_application.as_deref_mut() {
        if let Some(focus) = &original_application.shortcut {
            focus.attach(pid, monitor.activity.clone())?;
            monitor.shortcut = Some(focus.clone());
        }
        original_application.name = name
            .filter(|name| !name.trim().is_empty())
            .or_else(|| (!bundle.is_empty()).then(|| bundle.clone()));
    }
    capture_focus(
        pid,
        bundle,
        monitor,
        expected,
        original_application,
        menu_focus,
    )
}

fn capture_focus(
    pid: libc::pid_t,
    bundle: String,
    monitor: UserMonitor,
    expected: Option<&model::ApplicationTarget>,
    original_application: Option<&mut super::OriginalApplication>,
    menu_focus: Option<&overlay_focus::MenuFocus>,
) -> Result<Captured, Failure> {
    let element = match focused(pid, monitor.shortcut.as_deref(), None) {
        Ok(element) if menu_focus.is_none_or(|focus| focus.matches(&element)) => element,
        Ok(_) => return Err(Failure::FocusElementChanged),
        Err(failure)
            if menu_focus.is_some()
                || monitor
                    .shortcut
                    .as_ref()
                    .is_some_and(|focus| focus.pinned()) =>
        {
            return Err(failure);
        }
        Err(failure) if wechat_window_fallback(&bundle, failure) => {
            return clipboard::ClipboardTarget::capture(pid, bundle, Err(failure), monitor, None)
                .map(|target| Captured::ClipboardPaste(Box::new(target)));
        }
        Err(Failure::FocusRead(AX_NO_VALUE)) => {
            return FocusPreparation::start(pid, bundle, monitor)
                .map(|preparation| Captured::Preparing(Box::new(preparation)));
        }
        Err(failure)
            if generic_clipboard_fallback(&bundle) && clipboard::missing_focus(failure) =>
        {
            return clipboard::ClipboardTarget::capture(pid, bundle, Err(failure), monitor, None)
                .map(|target| Captured::ClipboardPaste(Box::new(target)));
        }
        Err(failure) => return Err(failure),
    };
    if let Some(focus) = &monitor.shortcut {
        focus.bind(&element)?;
    }
    if let Some(application) = original_application {
        application.history_focus =
            history_observation(expected, pid, &bundle, history_role_safe(&element));
    }
    captured_target(pid, bundle, element, monitor, false, menu_focus)
}

/// An explicit paste must prove the field and selection during the action.
/// The dictation compatibility routes cannot all provide that proof.
pub(super) fn capture_repaste(expected: &model::ApplicationTarget) -> Result<Captured, Failure> {
    if !main_thread() {
        return Err(Failure::MainThread);
    }
    if !trusted() {
        return Err(Failure::Accessibility);
    }
    if secure_input() {
        return Err(Failure::SecureInput);
    }
    let (pid, bundle) = frontmost()?;
    if expected.pid != pid || expected.bundle != bundle || bundle.is_empty() {
        return Err(Failure::FocusApplicationChanged);
    }
    let monitor = UserMonitor::start(None, None)?;
    let element = focused(pid, None, None)?;
    captured_target(pid, bundle, element, monitor, true, None)
}

#[derive(PartialEq, Eq)]
enum OrcaField {
    Editor,
    Terminal,
    Xterm,
    // The historical English label is sufficient to recognize a terminal.
    // A stalled class query cannot distinguish xterm from the legacy transport.
    TerminalClassUnavailable,
    // A localized name alone also matches ordinary web inputs. Bind the
    // original label but decide the route only after a guarded snapshot.
    Unmarked(String),
}

fn orca_terminal_web_field(element: &OwnedCf) -> Result<bool, Failure> {
    let role = attribute(element.0, "AXRole")
        .ok()
        .and_then(|value| value.string(100))
        .ok_or(Failure::Role)?;
    Ok(role == "AXTextField" && focus::web_content(element)?)
}

fn orca_field(element: &OwnedCf, description: &str) -> Result<OrcaField, Failure> {
    if !crate::acceptance::orca_terminal_label(description) {
        return Ok(OrcaField::Editor);
    }
    let english = description == "Terminal input";
    let fallback = || {
        if english {
            OrcaField::Terminal
        } else {
            OrcaField::Editor
        }
    };
    if !orca_terminal_web_field(element)? {
        return Ok(fallback());
    }
    match attribute(element.0, "AXDOMClassList") {
        Err(AX_UNSUPPORTED) if !english => Ok(OrcaField::Unmarked(description.to_owned())),
        Err(AX_UNSUPPORTED | AX_NO_VALUE) => Ok(fallback()),
        Err(-25204) if english => Ok(OrcaField::TerminalClassUnavailable),
        Err(_) => Err(Failure::Role),
        Ok(classes) => {
            use core_foundation::array::{CFArrayContainsValue, CFArrayGetCount, CFArrayGetTypeID};
            let marker = CFString::new("xterm-helper-textarea");
            // SAFETY: the owned array and search string outlive the comparison.
            unsafe {
                if CFGetTypeID(classes.0) != CFArrayGetTypeID() {
                    return Err(Failure::Role);
                }
                let array = classes.0.cast();
                let range = CFRange {
                    location: 0,
                    length: CFArrayGetCount(array),
                };
                if CFArrayContainsValue(array, range, marker.as_CFTypeRef()) != 0 {
                    Ok(OrcaField::Xterm)
                } else {
                    Ok(fallback())
                }
            }
        }
    }
}

fn captured_target(
    pid: libc::pid_t,
    bundle: String,
    element: OwnedCf,
    monitor: UserMonitor,
    repaste: bool,
    menu_focus: Option<&overlay_focus::MenuFocus>,
) -> Result<Captured, Failure> {
    let captured_at = Instant::now();
    // An unreadable Orca description cannot safely distinguish an editor from
    // its hidden terminal transport, so never fall back to document writes.
    let description = if bundle == ORCA {
        Some(
            attribute(element.0, "AXDescription")
                .ok()
                .and_then(|v| v.string(1_000))
                .ok_or(Failure::Role)?,
        )
    } else {
        None
    };
    let field = match description.as_deref() {
        Some(label) => orca_field(&element, label)?,
        None => OrcaField::Editor,
    };
    if repaste && field != OrcaField::Editor {
        return Err(Failure::Selection);
    }
    let single_event = matches!(
        field,
        OrcaField::Xterm | OrcaField::TerminalClassUnavailable
    );
    let capture_input = monitor.capture_input;
    if single_event && menu_focus.is_some_and(|focus| focus.input_during_capture) {
        return Err(Failure::UserInput);
    }
    // Fix the generic route before mutation, but never replace Orca's dedicated
    // keyboard/terminal validation with a less specific clipboard target.
    if !repaste
        && generic_clipboard_fallback(&bundle)
        && clipboard::needs_compatibility(&element, monitor.shortcut.as_deref())?
    {
        return clipboard::ClipboardTarget::capture(pid, bundle, Ok(element), monitor, menu_focus)
            .map(|target| Captured::ClipboardPaste(Box::new(target)));
    }
    let terminal_window = (field == OrcaField::Terminal)
        .then(|| application_window(pid).ok())
        .flatten();
    let mut target = NativeTarget {
        pid,
        bundle,
        element,
        field,
        terminal_window,
        // All targets are monitored before the first snapshot. Reuse the
        // preparation monitor without restarting it or losing invalidation.
        monitor: Some(monitor),
        selection_binding: None,
        acceptance: None,
        pending: None,
        _main_only: std::marker::PhantomData,
    };
    // The explicit action takes its initial selection snapshot in the owned
    // span or keyboard session. Do not read a second, replaceable baseline here.
    let initial = if !repaste {
        let initial = target.read()?;
        // A validated empty snapshot necessarily has a 0/0 selection. Drafts
        // and selected text keep the normal final-only web keyboard readback.
        if matches!(target.field, OrcaField::Unmarked(_)) && !initial.text.is_empty() {
            return Ok(Captured::Keyboard(
                Box::new(KeyboardTarget::new(
                    target,
                    Some(DeliveryRoute {
                        target: DeliveryTarget::WebEditor,
                        basis: RouteBasis::UnmarkedNonempty,
                    }),
                    None,
                )),
                KeyboardPacing::Chunked,
            ));
        }
        Some(initial)
    } else {
        None
    };
    if target.field != OrcaField::Editor {
        // Record the branch already taken. Revalidations must neither change
        // the capture evidence nor perform an extra AX query for diagnostics.
        let route = if matches!(target.field, OrcaField::Unmarked(_)) {
            DeliveryRoute {
                target: DeliveryTarget::AmbiguousWebField,
                basis: RouteBasis::UnmarkedEmptyFinalOnly,
            }
        } else {
            DeliveryRoute {
                target: DeliveryTarget::Terminal,
                basis: if target.field == OrcaField::Xterm {
                    RouteBasis::TerminalLabelWebFieldClass
                } else {
                    RouteBasis::TerminalLabel
                },
            }
        };
        let atomic = if single_event {
            let menu = target
                .monitor
                .as_ref()
                .and_then(|m| m.activity.menu.as_ref());
            Some(terminal_focus::Watch::start(pid, &target.element, menu)?)
        } else {
            None
        };
        let initial = initial.filter(|_| !matches!(target.field, OrcaField::Unmarked(_)));
        let mut terminal = OrcaTerminal {
            target,
            route,
            comparison: None,
            atomic,
            draft: OrcaDraft::Quartz,
            pending_key: None,
            final_input: None,
            expected: initial,
            pending: None,
            sent: String::new(),
            echoed: false,
        };
        terminal.current()?;
        if single_event && let Some(input) = capture_input {
            input.check()?;
            if let Some(cli) = orca_draft_cli(pid)? {
                terminal.draft = OrcaDraft::Binding(cli.begin(captured_at)?, input);
            }
        }
        Ok(Captured::Terminal(Box::new(terminal)))
    } else {
        let role = attribute(target.element.0, "AXRole")
            .ok()
            .and_then(|v| v.string(100))
            .ok_or(Failure::Role)?;
        let (pacing, route) = match keyboard_pacing(&target.bundle, &role, false, false) {
            Some(pacing) => (
                Some(pacing),
                DeliveryRoute {
                    target: DeliveryTarget::AppEditor,
                    basis: RouteBasis::AppRule,
                },
            ),
            None => (
                keyboard_pacing(
                    &target.bundle,
                    &role,
                    false,
                    focus::web_content(&target.element)?,
                ),
                DeliveryRoute {
                    target: DeliveryTarget::WebEditor,
                    basis: RouteBasis::WebAncestor,
                },
            ),
        };
        match pacing {
            Some(pacing) => {
                // Only Orca's AppEditor route exposes the composer placeholder
                // in AXValue. WebEditor controls may use AXDescription as an
                // ordinary label that happens to equal the draft text.
                let placeholder = if route.target == DeliveryTarget::AppEditor {
                    description
                } else {
                    None
                };
                Ok(Captured::Keyboard(
                    Box::new(KeyboardTarget::new(target, Some(route), placeholder)),
                    pacing,
                ))
            }
            None => Ok(Captured::Ordinary(Box::new(target))),
        }
    }
}

struct KeyboardTarget {
    inner: NativeTarget,
    route: Option<DeliveryRoute>,
    comparison: Option<SnapshotComparison>,
    pending: Option<PendingWrite>,
    // Only set after a transient focus read. Preserve the last observation
    // if the next timer turn comes too late to read again.
    focus_retry_expiry: Option<Failure>,
    // Only true for a pending write whose final preflight saw this placeholder.
    submitted_from_empty_mf: bool,
    modifiers: modifiers::ReleaseWait,
    placeholder: Option<String>,
}

impl KeyboardTarget {
    fn new(inner: NativeTarget, route: Option<DeliveryRoute>, placeholder: Option<String>) -> Self {
        Self {
            inner,
            route,
            comparison: None,
            pending: None,
            focus_retry_expiry: None,
            submitted_from_empty_mf: false,
            modifiers: modifiers::ReleaseWait::default(),
            placeholder,
        }
    }

    fn physical_modifiers() -> u64 {
        #[cfg(test)]
        if acceptance_fixture::active() {
            return 0;
        }
        modifiers::physical()
    }

    fn post(&mut self, text: &str, expected: &Snapshot) -> Result<bool, Failure> {
        let events = unicode_events(text)?;
        let empty_paragraph = self.check_before_post(expected)?;
        #[cfg(test)]
        if acceptance_fixture::active() {
            return acceptance_fixture::post(self.inner.pid, text).map(|()| empty_paragraph);
        }
        let (_source, down, up) = events;
        unsafe {
            CGEventPostToPid(self.inner.pid, down.0);
            CGEventPostToPid(self.inner.pid, up.0);
        }
        Ok(empty_paragraph)
    }

    fn check_snapshot(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        let (current, empty_paragraph) = self.snapshot()?;
        if current != *expected {
            self.comparison = Some(current.compared_with(expected));
            return Err(Failure::Ownership);
        }
        Ok(empty_paragraph)
    }

    fn check_before_post(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        let empty_paragraph = self.check_snapshot(expected)?;
        // Structural AX reads can take several round trips after the snapshot
        // validated focus. Recheck the bound field before sending to a PID.
        if empty_paragraph {
            self.inner.validate()?;
        }
        if modifiers::held(Self::physical_modifiers()) {
            return Err(Failure::ModifiersHeld);
        }
        // CGEventPostToPid accepts a process, so recheck the bound objects as
        // the final guard. AppKit can still change focus after the check.
        if let Some(binding) = &self.inner.acceptance {
            binding.validate(&self.inner.element)?;
        }
        Ok(empty_paragraph)
    }

    fn mf_empty_paragraph(&self, text: &str) -> bool {
        self.inner.bundle == MYFLICKER
            && self
                .route
                .is_some_and(|route| route.basis == RouteBasis::WebAncestor)
            && text == "\n"
            && focus::empty_mf_paragraph(&self.inner.element)
    }

    fn normalize_snapshot(&self, mut snapshot: Snapshot) -> (Snapshot, bool) {
        // Chromium exposes the sole empty Lexical paragraph as AXValue="\n".
        // Do not include that generated character in the expected draft.
        let empty_paragraph =
            snapshot.selection == EMPTY_CARET && self.mf_empty_paragraph(&snapshot.text);
        if empty_paragraph {
            snapshot.text.clear();
        }
        if let Some(placeholder) = self.placeholder.as_deref() {
            snapshot = normalize_composer_placeholder(snapshot, placeholder);
        }
        (snapshot, empty_paragraph)
    }

    fn snapshot(&self) -> Result<(Snapshot, bool), Failure> {
        let snapshot = self.inner.raw_snapshot()?;
        model::byte_range(&snapshot.text, snapshot.selection).ok_or(Failure::Selection)?;
        Ok(self.normalize_snapshot(snapshot))
    }

    fn read_for_confirm(&self, pending: &PendingWrite) -> Result<Snapshot, Failure> {
        let mut snapshot = self.inner.raw_snapshot()?;
        // The old synthetic newline can outlive the empty AX tree. It can
        // appear with the old caret or with the exact new caret (a torn read).
        // Neither snapshot can confirm this write.
        if self.submitted_from_empty_mf
            && snapshot.text == "\n"
            && (snapshot.selection == EMPTY_CARET || snapshot.selection == pending.next.selection)
        {
            snapshot.text.clear();
        }
        if model::byte_range(&snapshot.text, snapshot.selection).is_none()
            && !self.torn_readback(pending, &snapshot)
        {
            return Err(Failure::Selection);
        }
        // Do not reinterpret newly observed text as an empty draft after
        // submission. Only the preflight's known placeholder may be stale.
        Ok(match self.placeholder.as_deref() {
            Some(placeholder) => normalize_composer_placeholder(snapshot, placeholder),
            None => snapshot,
        })
    }

    fn torn_readback(&self, pending: &PendingWrite, current: &Snapshot) -> bool {
        let WriteStep::Text { before } = &pending.step else {
            return false;
        };
        // AXValue and AXSelectedTextRange are separate reads. A key event
        // processed between them leaves the pre-write text (or an empty
        // composer's generated placeholder) beside the post-write caret.
        if current.selection != pending.next.selection {
            return false;
        }
        current.text == before.text
            || (before.text.is_empty()
                && before.selection
                    == (TextRange {
                        location: 0,
                        length: 0,
                    })
                && self
                    .placeholder
                    .as_deref()
                    .is_some_and(|placeholder| placeholder_visible(&current.text, placeholder)))
    }
}

impl Target for KeyboardTarget {
    fn route(&self) -> Option<DeliveryRoute> {
        self.route
    }

    fn comparison(&self) -> Option<SnapshotComparison> {
        self.comparison
    }

    fn ready(&mut self) -> Result<bool, Failure> {
        self.inner.validate()?;
        self.modifiers
            .ready(Instant::now(), Self::physical_modifiers())
    }

    fn read(&mut self) -> Result<Snapshot, Failure> {
        self.snapshot().map(|(snapshot, _)| snapshot)
    }

    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure> {
        use ReplacementFailure::BeforeWrite;
        self.comparison = None;
        if self.pending.is_some() || range != expected.selection {
            return Err(BeforeWrite(Failure::Write));
        }
        self.check_snapshot(expected).map_err(BeforeWrite)?;
        let bytes =
            model::byte_range(&expected.text, range).ok_or(BeforeWrite(Failure::Selection))?;
        let mut next = expected.clone();
        next.text.replace_range(bytes, text);
        next.selection = TextRange {
            location: range.location + text.encode_utf16().count(),
            length: 0,
        };
        // Keyboard delivery never sets AX text, uses the clipboard or sends Return.
        self.submitted_from_empty_mf = self.post(text, expected).map_err(BeforeWrite)?;
        if let Some(pin) = self.inner.shortcut() {
            pin.submitted();
        }
        if let Some(binding) = &mut self.inner.acceptance {
            binding.needs_empty = false;
        }
        self.focus_retry_expiry = None;
        self.pending = Some(PendingWrite {
            step: WriteStep::Text {
                before: expected.clone(),
            },
            next,
            deadline: Instant::now() + READBACK_TIMEOUT,
        });
        Ok(())
    }

    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        let Some(pending) = self.pending.take() else {
            return Err(Failure::Write);
        };
        if &pending.next != expected {
            return Err(Failure::Ownership);
        }
        if let Some(reason) = self.focus_retry_expiry
            && Instant::now() >= pending.deadline
        {
            return Err(reason);
        }
        self.comparison = None;
        let current = match self.read_for_confirm(&pending) {
            Err(error @ Failure::FocusedElementUnresponsive)
                if self.inner.bundle == ORCA
                    && (self.inner.acceptance.is_some()
                        || self
                            .route
                            .is_some_and(|r| r.target == DeliveryTarget::AppEditor))
                    && Instant::now() < pending.deadline =>
            {
                // AXCannotComplete says nothing about event reception. Keep
                // the original write and deadline. The next timer turn must
                // validate the same element and read the entire snapshot.
                self.focus_retry_expiry = Some(error);
                self.pending = Some(pending);
                return Ok(false);
            }
            result => result?,
        };
        let now = Instant::now();
        if self.focus_retry_expiry.is_some() && now >= pending.deadline {
            return Err(Failure::ReadbackTimeout);
        }
        let action = match pending.observe(&current, now) {
            Ok(action) => action,
            Err(Failure::Ownership) if self.torn_readback(&pending, &current) => {
                if let WriteStep::Text { before } = &pending.step {
                    self.comparison = Some(current.compared_with(before));
                }
                if now >= pending.deadline {
                    return Err(Failure::ReadbackTimeout);
                }
                if self.focus_retry_expiry.is_some() {
                    self.focus_retry_expiry = Some(Failure::ReadbackTimeout);
                }
                self.pending = Some(pending);
                return Ok(false);
            }
            Err(error) => {
                if let WriteStep::Text { before } = &pending.step {
                    self.comparison = Some(if current == *before {
                        SnapshotComparison::Unchanged
                    } else if current.text == expected.text {
                        SnapshotComparison::TextMatchedSelectionDiffers
                    } else {
                        current.compared_with(before)
                    });
                }
                return Err(error);
            }
        };
        match action {
            ConfirmationAction::Done => {
                if let Some(pin) = self.inner.shortcut() {
                    pin.confirmed(expected.selection);
                }
                Ok(true)
            }
            ConfirmationAction::Wait | ConfirmationAction::SetCaret => {
                self.comparison = Some(if action == ConfirmationAction::Wait {
                    SnapshotComparison::Unchanged
                } else {
                    SnapshotComparison::TextMatchedSelectionDiffers
                });
                // Normal typing owns caret movement too. Observe it; never
                // repair a rich editor with an AX selection write.
                if self.focus_retry_expiry.is_some() {
                    self.focus_retry_expiry = Some(Failure::ReadbackTimeout);
                }
                self.pending = Some(pending);
                Ok(false)
            }
            ConfirmationAction::SubmitText => Err(Failure::Write),
        }
    }

    fn abandon(&mut self) {
        self.pending = None;
    }
}

// Selection replacement requires an exact, directly writable AX range. Never
// use the keyboard, clipboard or whole-field fallback used by dictation.
pub(super) fn capture_selection(controls: super::MenuInput) -> Result<Box<dyn Target>, Failure> {
    check_input_access()?;
    let (pid, bundle) = frontmost()?;
    if bundle.is_empty() {
        return Err(Failure::Application);
    }
    let monitor = UserMonitor::start(None, Some(controls))?;
    let launch = acceptance_target::application_launch(pid, &bundle)?;
    let window = application_window(pid)?;
    let element = focused(pid, None, Some(&window))?;
    Ok(Box::new(NativeTarget {
        pid,
        bundle,
        element,
        field: OrcaField::Editor,
        terminal_window: None,
        monitor: Some(monitor),
        selection_binding: Some((window, launch)),
        acceptance: None,
        pending: None,
        _main_only: std::marker::PhantomData,
    }))
}

struct NativeTarget {
    selection_binding: Option<(OwnedCf, f64)>,
    pid: libc::pid_t,
    bundle: String,
    element: OwnedCf,
    field: OrcaField,
    terminal_window: Option<OwnedCf>,
    monitor: Option<UserMonitor>,
    acceptance: Option<acceptance_target::Binding>,
    pending: Option<PendingWrite>,
    // AX/AppKit work and destruction stay on the main thread.
    _main_only: std::marker::PhantomData<Rc<()>>,
}

const READBACK_TIMEOUT: Duration = Duration::from_millis(800);

enum WriteStep {
    Selection {
        before: Snapshot,
        selected: Snapshot,
        text: String,
    },
    Text {
        before: Snapshot,
    },
    Caret {
        before: Snapshot,
    },
}

struct PendingWrite {
    step: WriteStep,
    next: Snapshot,
    deadline: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum ConfirmationAction {
    Done,
    Wait,
    SubmitText,
    SetCaret,
}

impl PendingWrite {
    fn observe(&self, current: &Snapshot, now: Instant) -> Result<ConfirmationAction, Failure> {
        if current == &self.next {
            return Ok(ConfirmationAction::Done);
        }
        let action = match &self.step {
            WriteStep::Selection { selected, .. } if current == selected => {
                ConfirmationAction::SubmitText
            }
            WriteStep::Selection { before, .. } if current == before => ConfirmationAction::Wait,
            WriteStep::Text { before } | WriteStep::Caret { before } if current == before => {
                ConfirmationAction::Wait
            }
            WriteStep::Text { before }
                if current.text == self.next.text && current.selection == before.selection =>
            {
                ConfirmationAction::SetCaret
            }
            _ => return Err(Failure::Ownership),
        };
        if now >= self.deadline {
            return Err(Failure::ReadbackTimeout);
        }
        Ok(action)
    }
}

impl NativeTarget {
    fn shortcut(&self) -> Option<&overlay_focus::ShortcutFocus> {
        self.monitor.as_ref()?.shortcut.as_deref()
    }

    fn check_field(&self) -> Result<(), Failure> {
        if self.bundle == ORCA {
            let description = attribute(self.element.0, "AXDescription")
                .ok()
                .and_then(|v| v.string(1_000))
                .ok_or(Failure::Role)?;
            let matched = if self.field == OrcaField::TerminalClassUnavailable {
                // A later successful class read cannot change this attempt's
                // one-event route. Recheck the evidence we actually captured.
                description == "Terminal input" && orca_terminal_web_field(&self.element)?
            } else {
                let current = orca_field(&self.element, &description)?;
                if self.field == OrcaField::Terminal
                    && current == OrcaField::TerminalClassUnavailable
                {
                    // The optional class read timed out on the original English
                    // web field. Preserve its existing, readback-guarded route.
                    let original = self.terminal_window.as_ref().ok_or(Failure::Focus)?;
                    let window = application_window(self.pid)?;
                    let owner =
                        attribute(self.element.0, "AXWindow").map_err(|_| Failure::Focus)?;
                    unsafe {
                        CFEqual(original.0, window.0) != 0 && CFEqual(original.0, owner.0) != 0
                    }
                } else {
                    current == self.field
                }
            };
            if !matched {
                return Err(Failure::Focus);
            }
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), Failure> {
        check_input_access()?;
        if let Some(monitor) = &self.monitor {
            monitor.check("focusedField")?;
        }
        if let Some(binding) = &self.acceptance {
            binding.validate(&self.element)?;
        } else {
            let (pid, bundle) = frontmost()?;
            if pid != self.pid || bundle != self.bundle {
                return Err(Failure::FocusApplicationChanged);
            }
            let current = focused(pid, self.shortcut(), None)?;
            if unsafe { CFEqual(current.0, self.element.0) } == 0 {
                return Err(Failure::FocusElementChanged);
            }
        }
        self.check_field()?;
        let role = attribute(self.element.0, "AXRole")
            .ok()
            .and_then(|v| v.string(100))
            .ok_or(Failure::Role)?;
        if role == "AXSecureTextField" {
            return Err(Failure::Sensitive);
        }
        if !matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox") {
            return Err(Failure::Role);
        }
        match attribute(self.element.0, "AXSubrole") {
            Ok(value) => {
                let subrole = value.string(1_000).ok_or(Failure::Sensitive)?;
                if subrole == "AXSecureTextField" {
                    return Err(Failure::Sensitive);
                }
            }
            // Chromium deliberately omits this attribute on ordinary fields.
            Err(AX_UNSUPPORTED | AX_NO_VALUE) => {}
            Err(_) => return Err(Failure::Sensitive),
        }
        let (status, enabled) = match attribute(self.element.0, "AXEnabled") {
            Ok(value) => (0, unsafe {
                (CFGetTypeID(value.0) == CFBooleanGetTypeID())
                    .then(|| CFEqual(value.0, kCFBooleanTrue.cast()) != 0)
            }),
            Err(status) => (status, None),
        };
        enabled_result(status, enabled)?;
        if let Some((window, launch)) = &self.selection_binding {
            let owner = attribute(self.element.0, "AXWindow").map_err(|_| Failure::Focus)?;
            let current = application_window(self.pid)?;
            if acceptance_target::application_launch(self.pid, &self.bundle)? != *launch
                || unsafe { CFEqual(window.0, current.0) == 0 || CFEqual(window.0, owner.0) == 0 }
            {
                return Err(Failure::FocusElementChanged);
            }
            if clipboard::optional_boolean(&self.element, "AXEditable")? == Some(false)
                || keyboard_pacing(
                    &self.bundle,
                    &role,
                    false,
                    focus::web_content(&self.element)?,
                )
                .is_some()
                || !settable(self.element.0, "AXSelectedText")?
            {
                return Err(Failure::Writable);
            }
        }
        if !settable(self.element.0, "AXSelectedTextRange")? {
            return Err(Failure::Writable);
        }
        if !settable(self.element.0, "AXSelectedText")? && !settable(self.element.0, "AXValue")? {
            return Err(Failure::Writable);
        }
        Ok(())
    }

    fn selection_value(range: TextRange) -> Result<OwnedCf, Failure> {
        let location = isize::try_from(range.location).map_err(|_| Failure::Selection)?;
        let length = isize::try_from(range.length).map_err(|_| Failure::Selection)?;
        let raw = CFRange { location, length };
        OwnedCf::new(unsafe { AXValueCreate(AX_CF_RANGE, (&raw as *const CFRange).cast()) })
            .ok_or(Failure::Selection)
    }
}

fn selection_range(value: &OwnedCf) -> Result<TextRange, Failure> {
    let mut raw = CFRange {
        location: -1,
        length: -1,
    };
    unsafe {
        if CFGetTypeID(value.0) != AXValueGetTypeID()
            || AXValueGetType(value.0) != AX_CF_RANGE
            || !AXValueGetValue(value.0, AX_CF_RANGE, (&mut raw as *mut CFRange).cast())
        {
            return Err(Failure::Selection);
        }
    }
    Ok(TextRange {
        location: usize::try_from(raw.location).map_err(|_| Failure::Selection)?,
        length: usize::try_from(raw.length).map_err(|_| Failure::Selection)?,
    })
}

impl NativeTarget {
    fn current_range(&self) -> Result<TextRange, Failure> {
        let value =
            attribute(self.element.0, "AXSelectedTextRange").map_err(|_| Failure::Selection)?;
        selection_range(&value)
    }

    // AX reads text and range independently. The caller must check that they
    // form a valid pair before using the snapshot for any write.
    fn raw_snapshot(&self) -> Result<Snapshot, Failure> {
        self.validate()?;
        let require_empty = self
            .acceptance
            .as_ref()
            .is_some_and(|binding| binding.needs_empty);
        if require_empty {
            acceptance_target::require_zero_characters(&self.element)?;
        }
        let text = attribute(self.element.0, "AXValue")
            .ok()
            .and_then(|v| v.string(model::MAX_FIELD))
            .ok_or(Failure::Content)?;
        let selection = self.current_range()?;
        if let Some(pin) = self.shortcut() {
            pin.check_selection(selection)?;
        }
        if require_empty && (!text.is_empty() || selection.location != 0 || selection.length != 0) {
            return Err(Failure::AcceptanceEmpty);
        }
        Ok(Snapshot { text, selection })
    }

    fn snapshot(&self) -> Result<Snapshot, Failure> {
        let snapshot = self.raw_snapshot()?;
        let bytes =
            model::byte_range(&snapshot.text, snapshot.selection).ok_or(Failure::Selection)?;
        if self.selection_binding.is_some() && !bytes.is_empty() {
            let selected = attribute(self.element.0, "AXSelectedText")
                .ok()
                .and_then(|value| value.string(model::MAX_TEXT))
                .ok_or(Failure::Selection)?;
            if selected != snapshot.text[bytes] {
                return Err(Failure::Ownership);
            }
        }
        Ok(snapshot)
    }
}

impl Target for NativeTarget {
    fn read(&mut self) -> Result<Snapshot, Failure> {
        self.snapshot()
    }

    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure> {
        use ReplacementFailure::{BeforeWrite, Uncertain};
        if self.pending.is_some() {
            return Err(BeforeWrite(Failure::Write));
        }
        if self.read().map_err(BeforeWrite)? != *expected {
            return Err(BeforeWrite(Failure::Ownership));
        }
        let bytes =
            model::byte_range(&expected.text, range).ok_or(BeforeWrite(Failure::Selection))?;
        let mut next_text = expected.text.clone();
        next_text.replace_range(bytes, text);
        let caret = TextRange {
            location: range.location + text.encode_utf16().count(),
            length: 0,
        };
        let next = Snapshot {
            text: next_text,
            selection: caret,
        };
        let deadline = Instant::now() + READBACK_TIMEOUT;
        let selected_text = settable(self.element.0, "AXSelectedText").map_err(BeforeWrite)?;
        if self.selection_binding.is_some() && (!selected_text || expected.selection != range) {
            return Err(BeforeWrite(Failure::Writable));
        }
        if !selected_text && !settable(self.element.0, "AXValue").map_err(BeforeWrite)? {
            return Err(BeforeWrite(Failure::Writable));
        }
        if selected_text && expected.selection != range {
            let selection = Self::selection_value(range).map_err(BeforeWrite)?;
            if self.read().map_err(BeforeWrite)? != *expected {
                return Err(BeforeWrite(Failure::Ownership));
            }
            set(self.element.0, "AXSelectedTextRange", selection.0).map_err(Uncertain)?;
            if let Some(pin) = self.shortcut() {
                pin.submitted();
            }
            self.pending = Some(PendingWrite {
                step: WriteStep::Selection {
                    before: expected.clone(),
                    selected: Snapshot {
                        text: expected.text.clone(),
                        selection: range,
                    },
                    text: text.to_owned(),
                },
                next,
                deadline,
            });
            return Ok(());
        }
        let (attribute, replacement) = if selected_text {
            ("AXSelectedText", text)
        } else {
            ("AXValue", next.text.as_str())
        };
        let value = CFString::new(replacement);
        if self.read().map_err(BeforeWrite)? != *expected {
            return Err(BeforeWrite(Failure::Ownership));
        }
        if self.selection_binding.is_some() {
            // AXSelectedText can be identical at another offset. Recheck identity
            // and the exact range after reading it, immediately before the setter.
            self.validate().map_err(BeforeWrite)?;
            let current = self.current_range().map_err(BeforeWrite)?;
            if current != range {
                return Err(BeforeWrite(Failure::Ownership));
            }
        }
        set(self.element.0, attribute, value.as_CFTypeRef()).map_err(Uncertain)?;
        if let Some(pin) = self.shortcut() {
            pin.submitted();
        }
        self.pending = Some(PendingWrite {
            step: WriteStep::Text {
                before: expected.clone(),
            },
            next,
            deadline,
        });
        Ok(())
    }

    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        let Some(mut pending) = self.pending.take() else {
            return if self.read()? == *expected {
                Ok(true)
            } else {
                Err(Failure::Ownership)
            };
        };
        if pending.next != *expected {
            return Err(Failure::Ownership);
        }
        // Poll on a subsequent AppKit timer turn; no sleep, nested run loop,
        // repeated text submission or silent acceptance of unrelated changes.
        let current = self.read()?;
        match pending.observe(&current, Instant::now())? {
            ConfirmationAction::Done => {
                if let Some(pin) = self.shortcut() {
                    pin.confirmed(expected.selection);
                }
                return Ok(true);
            }
            ConfirmationAction::Wait => {}
            ConfirmationAction::SubmitText => {
                let WriteStep::Selection { text, .. } = &pending.step else {
                    return Err(Failure::Write);
                };
                if self.read()? != current {
                    return Err(Failure::Ownership);
                }
                set(
                    self.element.0,
                    "AXSelectedText",
                    CFString::new(text).as_CFTypeRef(),
                )?;
                pending.step = WriteStep::Text { before: current };
            }
            ConfirmationAction::SetCaret if self.selection_binding.is_some() => {
                return Err(Failure::Ownership);
            }
            ConfirmationAction::SetCaret => {
                let selection = Self::selection_value(pending.next.selection)?;
                if self.read()? != current {
                    return Err(Failure::Ownership);
                }
                set(self.element.0, "AXSelectedTextRange", selection.0)?;
                pending.step = WriteStep::Caret { before: current };
            }
        }
        self.pending = Some(pending);
        Ok(false)
    }

    fn abandon(&mut self) {
        self.pending = None;
    }
}

fn unicode_events(raw: &str) -> Result<(OwnedCf, OwnedCf, OwnedCf), Failure> {
    let units: Vec<u16> = raw.encode_utf16().collect();
    if units.is_empty() || units.len() > 20 || model::automatic(raw) != raw {
        return Err(Failure::Event);
    }
    build_unicode_events(&units)
}

fn xterm_unicode_events(raw: &str) -> Result<(OwnedCf, OwnedCf, OwnedCf), Failure> {
    let units: Vec<u16> = raw.encode_utf16().collect();
    if units.is_empty() || units.len() > model::XTERM_MAX_UTF16 || model::xterm_text(raw) != raw {
        return Err(Failure::Event);
    }
    let events = build_unicode_events(&units)?;
    let mut stored = vec![0; units.len()];
    for event in [&events.1, &events.2] {
        let mut actual = 0;
        unsafe {
            CGEventKeyboardGetUnicodeString(
                event.0,
                stored.len(),
                &mut actual,
                stored.as_mut_ptr(),
            );
        }
        if actual != units.len() || stored != units {
            return Err(Failure::Event);
        }
    }
    Ok(events)
}

fn build_unicode_events(units: &[u16]) -> Result<(OwnedCf, OwnedCf, OwnedCf), Failure> {
    // kCGEventSourceStatePrivate = -1. The direct C ABI avoids the Rust
    // wrapper's optional OS-version feature gate for CGEventPostToPid.
    let source = OwnedCf::new(unsafe { CGEventSourceCreate(-1) }).ok_or(Failure::Event)?;
    let down = OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, 0, true) })
        .ok_or(Failure::Event)?;
    let up = OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, 0, false) })
        .ok_or(Failure::Event)?;
    for event in [&down, &up] {
        unsafe {
            CGEventKeyboardSetUnicodeString(event.0, units.len(), units.as_ptr());
            CGEventSetFlags(event.0, 0);
            CGEventSetIntegerValueField(event.0, 42, model::EVENT_TAG);
        }
    }
    Ok((source, down, up))
}

fn orca_draft_cli(pid: i32) -> Result<Option<orca_draft::Cli>, Failure> {
    #[cfg(test)]
    if acceptance_fixture::active() {
        return Ok(orca_draft::FIXTURE_CLI.take());
    }
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .filter(|app| bundle_identifier(app) == ORCA)
        .ok_or(Failure::DraftUnavailable)?;
    let bundle = app
        .bundleURL()
        .and_then(|url| url.path())
        .ok_or(Failure::DraftUnavailable)?;
    let home = objc2_foundation::NSHomeDirectory().to_string().into();
    let mut cli = orca_draft::Cli::packaged(std::path::Path::new(&bundle.to_string()), home, pid);
    if voiceport_core::test_build::active()
        && let Some(profile) = std::env::var_os("VOICEPORT_TEST_ORCA_PROFILE")
    {
        let profile = std::path::PathBuf::from(profile);
        if !profile.is_absolute() {
            return Err(Failure::DraftUnavailable);
        }
        cli.home = profile.clone();
        cli.profile = profile;
    }
    Ok(Some(cli))
}

enum OrcaDraft {
    Quartz,
    Binding(
        orca_draft::Operation<Result<orca_draft::Discovery, Failure>>,
        terminal_focus::HidInput,
    ),
    Bound(Box<orca_draft::Bound>),
    Sending(orca_draft::Operation<Result<(), ReplacementFailure>>),
    Ended,
}

impl OrcaDraft {
    fn ready(&mut self) -> Result<bool, Failure> {
        match self {
            Self::Quartz => Ok(true),
            Self::Bound(binding) => binding.check_expiry().map(|()| true),
            Self::Binding(operation, starting_input) => {
                starting_input.check()?;
                let Some(result) = operation.poll(Err(Failure::DraftUnavailable)) else {
                    return Ok(false);
                };
                *self = match result? {
                    orca_draft::Discovery::Unsupported => Self::Quartz,
                    orca_draft::Discovery::Bound(binding) => {
                        binding.check_expiry()?;
                        Self::Bound(binding)
                    }
                };
                Ok(true)
            }
            Self::Sending(_) | Self::Ended => Err(Failure::Ended),
        }
    }
}

struct OrcaTerminal {
    target: NativeTarget,
    route: DeliveryRoute,
    comparison: Option<(SnapshotComparison, Option<usize>)>,
    atomic: Option<terminal_focus::Watch>,
    draft: OrcaDraft,
    // A single key down during idle AX or binding may precede its Carbon
    // callback. No write can proceed until the current recording accepts it.
    pending_key: Option<(terminal_focus::HidInput, terminal_focus::HidInput)>,
    final_input: Option<terminal_focus::HidInput>,
    // Legacy terminals also pin a snapshot for continuation after each event.
    expected: Option<Snapshot>,
    pending: Option<(Snapshot, Instant)>,
    sent: String,
    echoed: bool,
}

impl TerminalTarget for OrcaTerminal {
    fn single_event(&self) -> bool {
        self.atomic.is_some()
    }

    fn route(&self) -> Option<DeliveryRoute> {
        Some(self.route)
    }

    fn failed_comparison(&self) -> Option<(SnapshotComparison, Option<usize>)> {
        self.comparison
    }

    fn allows_preview(&self) -> bool {
        self.target.field == OrcaField::Terminal
    }

    fn current(&mut self) -> Result<(), Failure> {
        self.ready().map(|_| ())
    }

    fn confirm_stop(&mut self, at: Instant) {
        let Some(monitor) = self.target.monitor.as_ref() else {
            return;
        };
        if monitor.activity.stop_shortcut.is_none()
            || monitor.activity.first.get().is_some()
            || self.final_input.is_some()
        {
            return;
        }
        let now = terminal_focus::HidInput::sample();
        let interval = self.pending_key.or(match &self.draft {
            OrcaDraft::Binding(_, start) => Some((*start, now)),
            _ => None,
        });
        if let Some((before, after)) = interval
            && after.matches_press(before, at)
            && after.check_against(now).is_ok()
        {
            self.pending_key = None;
            if let OrcaDraft::Binding(_, start) = &mut self.draft {
                *start = now;
            }
        }
    }

    fn prepare_final(&mut self) -> Result<(), Failure> {
        if self.single_event() {
            // Stop and menu controls have settled. Keep the first sample until
            // dispatch, including the queue turn and every synchronous AX read.
            self.final_input = Some(terminal_focus::HidInput::sample());
        }
        self.current()
    }

    fn ready(&mut self) -> Result<bool, Failure> {
        if self.pending_key.is_some() {
            return Err(Failure::UserInput);
        }
        let input = self
            .final_input
            .or_else(|| self.single_event().then(terminal_focus::HidInput::sample));
        let result = self.readiness();
        if let Some(input) = input {
            input.check()?;
        }
        Ok(result? && self.draft.ready()?)
    }

    fn idle(&mut self) -> Result<(), Failure> {
        let monitor = self.target.monitor.as_ref().ok_or(Failure::Monitor)?;
        if terminal_focus::menu_holds_focus(monitor.activity.menu.as_ref()) {
            check_input_access()?;
            if let Some(watch) = &self.atomic {
                watch.check()?;
            }
            monitor.check("terminal")?;
            return self.draft.ready().map(|_| ());
        }
        if !self.single_event()
            || monitor.activity.stop_shortcut.is_none()
            || self.final_input.is_some()
        {
            return self.current();
        }
        if self.pending_key.is_some() {
            return Err(Failure::UserInput);
        }
        let before = match &self.draft {
            OrcaDraft::Binding(_, start) => *start,
            _ => terminal_focus::HidInput::sample(),
        };
        self.readiness()?;
        let after = terminal_focus::HidInput::sample();
        if after.single_key_since(before) {
            self.pending_key = Some((before, after));
            return Ok(());
        }
        before.check_against(after)?;
        self.draft.ready().map(|_| ())
    }

    fn final_event_text(&self, raw: &str) -> Result<String, Failure> {
        if matches!(self.draft, OrcaDraft::Bound(_)) {
            if raw.len() > orca_draft::MAX_TEXT_BYTES {
                return Err(Failure::Content);
            }
            return Ok(raw.to_owned());
        }
        model::quartz_final_text(raw)
    }

    fn start_submission(&mut self, raw: &str) -> Result<bool, ReplacementFailure> {
        use ReplacementFailure::BeforeWrite;
        if matches!(self.draft, OrcaDraft::Quartz) {
            return self.post(raw).map(|()| true);
        }
        self.check_before_post().map_err(BeforeWrite)?;
        self.check_final_input().map_err(BeforeWrite)?;
        // Consume the binding before crossing the write boundary.
        let OrcaDraft::Bound(binding) = std::mem::replace(&mut self.draft, OrcaDraft::Ended) else {
            return Err(BeforeWrite(Failure::DraftUnavailable));
        };
        self.draft = OrcaDraft::Sending(binding.submit(raw.to_owned())?);
        Ok(false)
    }

    fn poll_submission(&mut self) -> Result<bool, ReplacementFailure> {
        let unknown = ReplacementFailure::Uncertain(Failure::DraftUnknown);
        let OrcaDraft::Sending(operation) = &self.draft else {
            return Err(unknown);
        };
        let Some(result) = operation.poll(Err(unknown)) else {
            return Ok(false);
        };
        self.draft = OrcaDraft::Ended;
        result?;
        if let Some(pin) = self.target.shortcut() {
            pin.submitted();
        }
        Ok(true)
    }

    fn post(&mut self, raw: &str) -> Result<(), ReplacementFailure> {
        use ReplacementFailure::BeforeWrite;
        if !matches!(self.draft, OrcaDraft::Quartz) {
            return Err(BeforeWrite(Failure::DraftUnavailable));
        }
        if self.single_event() {
            self.post_events(raw)?;
            if let Some(pin) = self.target.shortcut() {
                pin.submitted();
            }
            return Ok(());
        }
        if !self.ready().map_err(BeforeWrite)? {
            return Err(BeforeWrite(Failure::ReadbackTimeout));
        }
        let mut next = self.expected.clone();
        if let Some(next) = &mut next {
            let bytes = model::byte_range(&next.text, next.selection)
                .ok_or(BeforeWrite(Failure::Selection))?;
            next.text.replace_range(bytes, raw);
            next.selection.location += raw.encode_utf16().count();
            next.selection.length = 0;
        }
        self.post_events(raw)?;
        if let Some(pin) = self.target.shortcut() {
            pin.submitted();
        }
        // This snapshot only guards continuation. Posting does not establish
        // that the terminal or its program received the event.
        if let Some(next) = next {
            self.pending = Some((next, Instant::now() + READBACK_TIMEOUT));
        } else {
            self.sent.push_str(raw);
        }
        Ok(())
    }

    fn end(&mut self) {
        self.draft = OrcaDraft::Ended;
        self.atomic = None;
        self.final_input = None;
        self.target.monitor = None;
    }
}

impl OrcaTerminal {
    fn readiness(&mut self) -> Result<bool, Failure> {
        self.target
            .monitor
            .as_ref()
            .ok_or(Failure::Monitor)?
            .check("terminal")?;
        if let Some(watch) = &self.atomic {
            watch.check_target(self.target.pid)?;
        }
        let snapshot = if self.pending.is_some() {
            self.target.raw_snapshot()?
        } else {
            self.target.read()?
        };
        self.target.check_field()?;
        if let Some(before) = &self.expected {
            let comparison = snapshot.compared_with(before);
            let unchanged = comparison == SnapshotComparison::Unchanged;
            if let Some((next, deadline)) = &self.pending {
                let timed_out = Instant::now() >= *deadline;
                let exact = snapshot == *next;
                let text_matched = snapshot.text == next.text;
                // AX may mix old and new attributes. An exact mix can wait
                // even if that range would split a scalar in the sampled text.
                let waiting = unchanged
                    || (text_matched && snapshot.selection == before.selection)
                    || (comparison == SnapshotComparison::SelectionChanged
                        && snapshot.selection == next.selection);
                if exact || !waiting {
                    model::byte_range(&snapshot.text, snapshot.selection)
                        .ok_or(Failure::Selection)?;
                }
                if exact {
                    if timed_out {
                        self.comparison = Some((SnapshotComparison::Matched, None));
                        return Err(Failure::ReadbackTimeout);
                    }
                    if let Some(pin) = self.target.shortcut() {
                        pin.confirmed(snapshot.selection);
                    }
                    self.expected = Some(snapshot);
                    self.pending = None;
                    return Ok(true);
                }
                if waiting && !timed_out {
                    return Ok(false);
                }
                self.comparison = Some((
                    if text_matched && !unchanged {
                        SnapshotComparison::TextMatchedSelectionDiffers
                    } else {
                        comparison
                    },
                    None,
                ));
                return Err(if waiting {
                    Failure::ReadbackTimeout
                } else {
                    Failure::Ownership
                });
            }
            if !unchanged {
                self.comparison = Some((comparison, None));
                return Err(Failure::Ownership);
            }
            return Ok(true);
        }
        // An unmarked xterm helper can stay empty. If a field does echo, it
        // must retain exactly our prefix with the caret at its end from then on.
        if self.echoed || !snapshot.text.is_empty() {
            if snapshot.text != self.sent
                || snapshot.selection.length != 0
                || snapshot.selection.location != self.sent.encode_utf16().count()
            {
                self.comparison = Some(if snapshot.text == self.sent {
                    (SnapshotComparison::TextMatchedSelectionDiffers, None)
                } else if snapshot.text.is_empty() {
                    (SnapshotComparison::EchoLost, None)
                } else if self.sent.starts_with(&snapshot.text) {
                    (
                        SnapshotComparison::ShorterPrefix,
                        Some(snapshot.text.encode_utf16().count()),
                    )
                } else {
                    (SnapshotComparison::PrefixMismatch, None)
                });
                return Err(Failure::Ownership);
            }
            self.echoed = true;
        }
        Ok(true)
    }

    fn check_before_post(&mut self) -> Result<(), Failure> {
        self.current()?;
        if !self.allows_preview() && modifiers::held(KeyboardTarget::physical_modifiers()) {
            return Err(Failure::ModifiersHeld);
        }
        Ok(())
    }

    fn check_final_input(&self) -> Result<(), Failure> {
        let (pid, bundle) = frontmost()?;
        if pid != self.target.pid || bundle != self.target.bundle {
            return Err(Failure::FocusApplicationChanged);
        }
        self.final_input.ok_or(Failure::Monitor)?.check()
    }

    fn post_events(&mut self, raw: &str) -> Result<(), ReplacementFailure> {
        use ReplacementFailure::BeforeWrite;
        let single_event = self.single_event();
        let (_source, down, up) = if single_event {
            xterm_unicode_events(raw)
        } else {
            unicode_events(raw)
        }
        .map_err(BeforeWrite)?;
        // Clear or cancel before the first event. After that boundary, the
        // paired key-up always follows, with no focus retry or segment replay.
        self.check_before_post().map_err(BeforeWrite)?;
        if single_event {
            self.check_final_input().map_err(BeforeWrite)?;
        }
        #[cfg(test)]
        if acceptance_fixture::active() {
            return acceptance_fixture::post(self.target.pid, raw)
                .map_err(ReplacementFailure::Uncertain);
        }
        unsafe {
            CGEventPostToPid(self.target.pid, down.0);
            CGEventPostToPid(self.target.pid, up.0);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorScope {
    Global,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    KeyDown,
    PointerDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceState {
    CombinedSession,
    HidSystem,
    Unknown,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputObservation {
    scope: MonitorScope,
    kind: InputKind,
    source_state: SourceState,
}

struct InputActivity {
    stop_shortcut: Option<model::StopShortcut>,
    menu: Option<super::MenuInput>,
    first: Cell<Option<InputObservation>>,
    reported: Cell<bool>,
}

impl InputActivity {
    fn observe(&self, event: &NSEvent, scope: MonitorScope) {
        if self.first.get().is_some() {
            return;
        }
        if scope == MonitorScope::Local
            && let Some(controls) = &self.menu
        {
            let status = controls.status_window;
            let panel = controls.panel_window.get();
            let window = event.windowNumber();
            if window > 0
                && ((event.r#type() == NSEventType::LeftMouseDown
                    && (window == status || window == panel))
                    || (window == panel
                        && event.r#type() == NSEventType::KeyDown
                        && matches!(event.keyCode(), 36 | 48 | 49 | 53 | 76)
                        && !event.modifierFlags().intersects(
                            objc2_app_kit::NSEventModifierFlags::Command
                                | objc2_app_kit::NSEventModifierFlags::Control
                                | objc2_app_kit::NSEventModifierFlags::Option,
                        )))
            {
                return;
            }
        }
        let kind = match event.r#type() {
            NSEventType::KeyDown => InputKind::KeyDown,
            NSEventType::LeftMouseDown
            | NSEventType::RightMouseDown
            | NSEventType::OtherMouseDown => InputKind::PointerDown,
            _ => return,
        };
        let quartz = event.CGEvent();
        let raw = quartz.as_deref().map(|event| ptr::from_ref(event).cast());
        let tag = raw.map_or(0, |raw| unsafe { CGEventGetIntegerValueField(raw, 42) });
        let key_down = kind == InputKind::KeyDown;
        // keyCode is meaningful only for keyboard events. The raw fields are
        // used for the existing exemptions and are never retained or logged.
        let key = if key_down { event.keyCode() } else { 0 };
        if !model::invalidates_input(
            tag,
            key_down,
            key,
            event.modifierFlags().0 as u64,
            self.stop_shortcut,
        ) {
            return;
        }
        // The event carries a state-table identifier, not the argument used
        // to create its source. Private state may have an opaque identifier.
        let source_state = match raw.map(|raw| unsafe { CGEventGetIntegerValueField(raw, 45) }) {
            Some(0) => SourceState::CombinedSession,
            Some(1) => SourceState::HidSystem,
            Some(_) => SourceState::Unknown,
            None => SourceState::Unavailable,
        };
        self.first.set(Some(InputObservation {
            scope,
            kind,
            source_state,
        }));
    }

    fn check(&self, guard: &'static str) -> Result<(), Failure> {
        let Some(InputObservation {
            scope,
            kind,
            source_state,
        }) = self.first.get()
        else {
            return Ok(());
        };
        if !self.reported.replace(true) {
            let message = NSString::from_str(&format!(
                "VoicePort delivery invalidated guard={guard} monitor={scope:?} event={kind:?} source_state={source_state:?}"
            ));
            unsafe {
                NSLog(
                    objc2_foundation::ns_string!("%@"),
                    &*message as *const NSString,
                )
            };
        }
        Err(Failure::UserInput)
    }
}

/// Both AppKit callbacks run on the main thread. The global monitor excludes
/// this process; the local pass-through monitor covers events in VoicePort.
struct UserMonitor {
    shortcut: Option<Rc<overlay_focus::ShortcutFocus>>,
    capture_input: Option<terminal_focus::HidInput>,
    handles: Option<(Retained<AnyObject>, Retained<AnyObject>)>,
    activity: Rc<InputActivity>,
}

fn user_input_event_mask() -> NSEventMask {
    // Scrolling a transcript does not edit the terminal's pending input. If a
    // scroll does change focus, content or selection, current() still rejects
    // that target before posting any more text.
    NSEventMask::KeyDown
        | NSEventMask::LeftMouseDown
        | NSEventMask::RightMouseDown
        | NSEventMask::OtherMouseDown
}

impl UserMonitor {
    fn start(
        stop_shortcut: Option<model::StopShortcut>,
        menu: Option<super::MenuInput>,
    ) -> Result<Self, Failure> {
        let activity = Rc::new(InputActivity {
            stop_shortcut,
            menu,
            first: Cell::new(None),
            reported: Cell::new(false),
        });
        #[cfg(test)]
        if acceptance_fixture::install_input_activity(activity.clone()) {
            return Ok(Self {
                shortcut: None,
                capture_input: None,
                handles: None,
                activity,
            });
        }
        if !main_thread() {
            return Err(Failure::MainThread);
        }
        let mask = user_input_event_mask();
        let global_activity = activity.clone();
        let global_block = RcBlock::new(move |event: NonNull<NSEvent>| {
            global_activity.observe(unsafe { event.as_ref() }, MonitorScope::Global);
        });
        let global = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global_block)
            .ok_or(Failure::Monitor)?;
        let local_activity = activity.clone();
        let local_block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            local_activity.observe(unsafe { event.as_ref() }, MonitorScope::Local);
            event.as_ptr()
        });
        let local =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local_block) };
        let Some(local) = local else {
            unsafe {
                NSEvent::removeMonitor(&global);
            }
            return Err(Failure::Monitor);
        };
        Ok(Self {
            shortcut: None,
            capture_input: None,
            handles: Some((global, local)),
            activity,
        })
    }

    fn check(&self, guard: &'static str) -> Result<(), Failure> {
        if let Some(focus) = &self.shortcut {
            focus.check()?;
        }
        self.activity.check(guard)
    }
}

impl Drop for UserMonitor {
    fn drop(&mut self) {
        // Delivery is !Send and can only acquire monitors on the main thread.
        if let Some((global, local)) = &self.handles {
            unsafe {
                NSEvent::removeMonitor(global);
                NSEvent::removeMonitor(local);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_foundation::{base::kCFAllocatorDefault, string::CFStringCreateWithCharacters};

    fn snapshot(text: &str, location: usize, length: usize) -> Snapshot {
        Snapshot {
            text: text.into(),
            selection: TextRange { location, length },
        }
    }

    #[test]
    fn keyboard_compatibility_keeps_codex_and_orca_terminal_routes_separate() {
        assert_eq!(
            keyboard_pacing(CODEX, "AXTextArea", false, false),
            Some(KeyboardPacing::Chunked)
        );
        assert_eq!(
            keyboard_pacing(ORCA, "AXTextArea", false, false),
            Some(KeyboardPacing::Chunked)
        );
        assert_eq!(keyboard_pacing(ORCA, "AXTextArea", true, false), None);
        assert_eq!(keyboard_pacing(ORCA, "AXTextField", false, false), None);
        assert_eq!(
            keyboard_pacing("com.tencent.xinWeChat", "AXTextArea", false, false),
            None
        );
        assert_eq!(
            keyboard_pacing("test.editor", "AXTextArea", false, false),
            None
        );
    }

    #[test]
    fn readable_web_fields_use_acknowledged_keys_without_overriding_other_routes() {
        for role in ["AXTextArea", "AXTextField", "AXComboBox"] {
            assert_eq!(
                keyboard_pacing("test.browser", role, false, true),
                Some(KeyboardPacing::Chunked)
            );
            assert_eq!(keyboard_pacing("test.browser", role, false, false), None);
        }
        for role in ["AXButton", "AXCell", "AXSecureTextField", "AXWebArea"] {
            assert_eq!(keyboard_pacing("test.browser", role, false, true), None);
        }
        assert_eq!(keyboard_pacing(ORCA, "AXTextArea", true, true), None);
        assert_eq!(
            keyboard_pacing(ORCA, "AXTextArea", false, true),
            Some(KeyboardPacing::Chunked)
        );
        assert_eq!(
            keyboard_pacing(CODEX, "AXTextArea", false, true),
            Some(KeyboardPacing::Chunked)
        );
    }

    #[test]
    fn generic_clipboard_never_replaces_orca_routes() {
        for status in [AX_NO_VALUE, AX_UNSUPPORTED, -25208] {
            let missing = Failure::FocusRead(status);
            assert!(!(generic_clipboard_fallback(ORCA) && clipboard::missing_focus(missing)));
            assert!(generic_clipboard_fallback("test.custom") && clipboard::missing_focus(missing));
        }
        // The same bundle policy also gates capability-based fallback and the
        // ClipboardTarget constructor, including asynchronously prepared focus.
        assert!(!generic_clipboard_fallback(ORCA));
        assert!(generic_clipboard_fallback(CODEX));
    }

    #[test]
    fn wechat_window_fallback_only_handles_known_missing_focus_support() {
        for status in [AX_NO_VALUE, AX_UNSUPPORTED, -25208] {
            assert!(wechat_window_fallback(WECHAT, Failure::FocusRead(status)));
            assert!(!wechat_window_fallback(CODEX, Failure::FocusRead(status)));
        }
        for failure in [
            Failure::Accessibility,
            Failure::SecureInput,
            Failure::Sensitive,
            Failure::FocusRead(-25204),
            Failure::FocusRead(-25211),
            Failure::FocusElementChanged,
        ] {
            assert!(!wechat_window_fallback(WECHAT, failure));
        }
    }

    #[test]
    fn composer_placeholder_is_empty_only_at_an_empty_caret() {
        let placeholder = "随心输入，@ 引用文件，/ 使用命令";
        for value in [placeholder.to_owned(), format!("{placeholder}\n")] {
            assert_eq!(
                normalize_composer_placeholder(snapshot(&value, 0, 0), placeholder),
                snapshot("", 0, 0)
            );
        }
        for original in [
            snapshot(placeholder, 1, 0),
            snapshot(placeholder, 0, 2),
            snapshot(&format!("{placeholder}正文"), 0, 0),
            snapshot(&format!("正文{placeholder}"), 0, 0),
            snapshot("正文", 0, 0),
        ] {
            assert_eq!(
                normalize_composer_placeholder(original.clone(), placeholder),
                original
            );
        }
        assert_eq!(
            normalize_composer_placeholder(snapshot("\n", 0, 0), ""),
            snapshot("\n", 0, 0)
        );
    }

    #[test]
    fn readback_observation_waits_for_each_step_without_repeating_text() {
        let now = Instant::now();
        let before = snapshot("abc", 3, 0);
        let selected = snapshot("abc", 1, 1);
        let next = snapshot("a新c", 2, 0);
        let mut pending = PendingWrite {
            step: WriteStep::Selection {
                before: before.clone(),
                selected: selected.clone(),
                text: "新".into(),
            },
            next: next.clone(),
            deadline: now + READBACK_TIMEOUT,
        };
        assert_eq!(pending.observe(&before, now), Ok(ConfirmationAction::Wait));
        assert_eq!(
            pending.observe(&selected, now),
            Ok(ConfirmationAction::SubmitText)
        );
        pending.step = WriteStep::Text {
            before: selected.clone(),
        };
        assert_eq!(
            pending.observe(&selected, now),
            Ok(ConfirmationAction::Wait)
        );
        let text_updated = snapshot("a新c", 1, 1);
        assert_eq!(
            pending.observe(&text_updated, now),
            Ok(ConfirmationAction::SetCaret)
        );
        pending.step = WriteStep::Caret {
            before: text_updated.clone(),
        };
        assert_eq!(
            pending.observe(&text_updated, now),
            Ok(ConfirmationAction::Wait)
        );
        assert_eq!(pending.observe(&next, now), Ok(ConfirmationAction::Done));
    }

    #[test]
    fn readback_observation_rejects_foreign_changes_and_times_out_without_a_write() {
        let now = Instant::now();
        let before = snapshot("abc", 0, 0);
        let next = snapshot("新abc", 1, 0);
        let pending = PendingWrite {
            step: WriteStep::Text {
                before: before.clone(),
            },
            next: next.clone(),
            deadline: now,
        };
        assert_eq!(pending.observe(&before, now), Err(Failure::ReadbackTimeout));
        assert_eq!(
            pending.observe(&snapshot("用户编辑", 4, 0), now),
            Err(Failure::Ownership)
        );
        assert_eq!(
            pending.observe(&snapshot("新abc", 3, 0), now),
            Err(Failure::Ownership)
        );
        assert_eq!(pending.observe(&next, now), Ok(ConfirmationAction::Done));
    }

    #[test]
    fn preparation_waits_only_for_missing_focus_within_its_deadline() {
        let missing = Failure::FocusRead(AX_NO_VALUE);
        assert!(waiting_for_focus(missing, Duration::ZERO));
        assert!(waiting_for_focus(missing, Duration::from_millis(1999)));
        assert!(!waiting_for_focus(missing, Duration::from_secs(2)));
        for failure in [
            Failure::FocusRead(-25204),
            Failure::FocusRead(-25211),
            Failure::Accessibility,
            Failure::SecureInput,
            Failure::UserInput,
            Failure::FocusApplicationChanged,
            Failure::FocusElementChanged,
        ] {
            assert!(!waiting_for_focus(failure, Duration::ZERO));
        }
    }

    #[test]
    fn terminal_monitor_allows_scroll_but_still_observes_typing_and_clicks() {
        let mask = user_input_event_mask();
        assert!(!mask.contains(NSEventMask::ScrollWheel));
        for event in [
            NSEventMask::KeyDown,
            NSEventMask::LeftMouseDown,
            NSEventMask::RightMouseDown,
            NSEventMask::OtherMouseDown,
        ] {
            assert!(mask.contains(event));
        }
    }

    #[test]
    fn capability_transport_failures_are_unknown_but_unsupported_is_known_false() {
        assert_eq!(writable_result(0, 0), Ok(false));
        assert_eq!(writable_result(0, 1), Ok(true));
        for status in [AX_UNSUPPORTED, AX_NO_VALUE] {
            assert_eq!(writable_result(status, 0), Ok(false));
            assert_eq!(writable_result(status, 255), Ok(false));
        }
        for (status, value) in [(0, 2), (0, 255), (-25202, 1), (-25211, 0), (-25204, 1)] {
            assert_eq!(writable_result(status, value), Err(Failure::Writable));
        }
    }

    #[test]
    fn optional_enabled_attribute_does_not_reject_native_text_views() {
        assert_eq!(enabled_result(AX_UNSUPPORTED, None), Ok(()));
        assert_eq!(enabled_result(0, Some(true)), Ok(()));
        for (status, enabled) in [
            (0, Some(false)),
            (0, None),
            (AX_NO_VALUE, None),
            (-25204, None),
            (-25211, None),
        ] {
            assert_eq!(enabled_result(status, enabled), Err(Failure::Disabled));
        }
    }

    #[test]
    fn failed_native_allocation_does_not_release_a_null_pointer() {
        assert!(OwnedCf::new(ptr::null()).is_none());
    }

    #[test]
    fn native_string_decoder_rejects_unpaired_utf16_without_reading_any_target() {
        for units in [&[0xd800u16][..], &[0xdc00][..], &[0xd800, 0x0041][..]] {
            let raw = unsafe {
                CFStringCreateWithCharacters(
                    kCFAllocatorDefault,
                    units.as_ptr(),
                    units.len() as isize,
                )
            };
            let value = OwnedCf::new(raw.cast()).unwrap();
            assert!(value.string(100).is_none());
        }
        let text = CFString::new("A😀中");
        let value =
            OwnedCf::new(unsafe { core_foundation::base::CFRetain(text.as_CFTypeRef()) }).unwrap();
        assert_eq!(value.string(4).as_deref(), Some("A😀中"));
        assert!(value.string(3).is_none());
    }
}
