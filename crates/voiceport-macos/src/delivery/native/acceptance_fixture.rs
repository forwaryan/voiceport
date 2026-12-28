//! Synthetic AppKit/AX inputs and a PID-addressed keyboard receiver.
use super::*;
use crate::acceptance::Preferences;
use core_foundation::number::CFNumber;
use objc2_app_kit::NSEventModifierFlags;
use objc2_foundation::NSPoint;
use std::cell::RefCell;

mod orca_routes;
mod selection;

const WINDOW: i64 = 10;
const OTHER_WINDOW: i64 = 11;
const COMPOSER: i64 = 100;
const OTHER_COMPOSER: i64 = 101;
const PARAGRAPH: i64 = 102;
const INLINE: i64 = 103;

type SelectedReadHook = (usize, fn(&mut State));

struct State {
    prefs: &'static Preferences,
    bundle: &'static str,
    range_error: Option<i32>,
    move_after_range: Option<TextRange>,
    on_selected_read: Option<SelectedReadHook>,
    input: Option<Rc<InputActivity>>,
    terminal_focus: Option<std::rc::Weak<terminal_focus::State>>,
    terminal_menu_focus: Option<(bool, Option<isize>)>,
    window: i64,
    focus: i64,
    missing_focus: i32,
    focus_reads: Option<Vec<String>>,
    switch_after_window_reads: Option<usize>,
    window_script: std::collections::VecDeque<i64>,
    last_paste_reads: Vec<i64>,
    empty_scans: usize,
    read_only: bool,
    field_bounds: Option<core_graphics::geometry::CGRect>,
    paste_counts: Option<Rc<Cell<(usize, usize)>>>,
    clipboard_checks: Cell<usize>,
    descendant_focus: bool,
    owner: i64,
    launch: f64,
    text: String,
    selection: TextRange,
    character_count: Option<i64>,
    body_reads: usize,
    role: &'static str,
    web: bool,
    dom_class: Option<&'static str>,
    class_error: Option<i32>,
    hid_input: [u32; 4],
    return_on_read: Option<(&'static str, usize)>,
    stop_on_read: bool,
    stop_at: Option<Instant>,
    terminal_round: usize,
    empty_paragraph_echo: bool,
    move_focus_on_paragraph_read: Option<usize>,
    unreadable: Option<&'static str>,
    echo: bool,
    delayed_echo: Option<Snapshot>,
    stale_text_once: Option<String>,
    focus_error: Option<i32>,
    drop_post: Option<usize>,
    move_window_after_read: Option<usize>,
    posts: usize,
    after_first_post: Option<fn()>,
    clipboard: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) struct Fixture;

impl Fixture {
    pub(crate) const STOP: model::StopShortcut = model::StopShortcut {
        key_code: 12,
        modifiers: 1 << 20,
    };

    pub(crate) fn new(prefs: &'static Preferences) -> Self {
        STATE.with_borrow_mut(|slot| {
            assert!(slot.is_none());
            *slot = Some(State {
                prefs,
                bundle: ORCA,
                range_error: None,
                move_after_range: None,
                on_selected_read: None,
                input: None,
                terminal_focus: None,
                terminal_menu_focus: None,
                window: WINDOW,
                focus: COMPOSER,
                missing_focus: AX_NO_VALUE,
                focus_reads: None,
                switch_after_window_reads: None,
                window_script: Default::default(),
                last_paste_reads: Vec::new(),
                empty_scans: 0,
                read_only: false,
                field_bounds: None,
                paste_counts: None,
                clipboard_checks: Cell::new(0),
                descendant_focus: false,
                owner: WINDOW,
                launch: 1.0,
                text: String::new(),
                selection: TextRange {
                    location: 0,
                    length: 0,
                },
                character_count: Some(0),
                body_reads: 0,
                role: "AXTextArea",
                web: true,
                dom_class: None,
                class_error: None,
                hid_input: [0; 4],
                return_on_read: None,
                stop_on_read: false,
                stop_at: None,
                terminal_round: 1,
                empty_paragraph_echo: false,
                move_focus_on_paragraph_read: None,
                unreadable: None,
                echo: true,
                delayed_echo: None,
                stale_text_once: None,
                focus_error: None,
                drop_post: None,
                move_window_after_read: None,
                posts: 0,
                after_first_post: None,
                clipboard: "untouched fixture clipboard".into(),
            });
        });
        Self
    }

    pub(crate) fn stop_during_ax_read(&self) {
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().stop_on_read = true);
    }

    pub(crate) fn stop_press_time(&self) -> Instant {
        STATE.with_borrow(|slot| slot.as_ref().unwrap().stop_at.unwrap())
    }

    pub(crate) fn observe_stop(&self) {
        let input = input_activity().unwrap();
        let event = stop_key(Self::STOP.modifiers);
        input.observe(&event, MonitorScope::Global);
        assert!(input.first.get().is_none());
    }

    pub(crate) fn observe_return(&self) {
        let source = OwnedCf::new(unsafe { CGEventSourceCreate(-1) }).unwrap();
        let down = OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, 36, true) }).unwrap();
        input_activity()
            .unwrap()
            .observe(&appkit_event(&down), MonitorScope::Global);
    }

    pub(crate) fn observe_delivery_feedback() {
        let input = input_activity().unwrap();
        let (_source, down, _up) = unicode_events("S").unwrap();
        input.observe(&appkit_event(&down), MonitorScope::Global);
        assert!(input.first.get().is_none());
    }

    pub(crate) fn observe_unmatched_key() {
        // The same virtual key without the registered modifier still blocks.
        let input = input_activity().unwrap();
        let event = stop_key(0);
        input.observe(&event, MonitorScope::Global);
        // A later local delivery of an input observation cannot overwrite the first.
        input.observe(&event, MonitorScope::Local);
        let observed = input.first.get().unwrap();
        assert_eq!(observed.scope, MonitorScope::Global);
        assert_eq!(observed.kind, InputKind::KeyDown);
        assert_eq!(observed.source_state, SourceState::Unknown);
    }

    pub(crate) fn observe_local_click(&self) {
        let input = input_activity().unwrap();
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDown,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            0,
            1,
            1.0,
        ).unwrap();
        input.observe(&event, MonitorScope::Local);
        let observed = input.first.get().unwrap();
        assert_eq!(observed.scope, MonitorScope::Local);
        assert_eq!(observed.kind, InputKind::PointerDown);
    }

    pub(crate) fn take_focus_reads(&self) -> Vec<String> {
        STATE.with_borrow_mut(|slot| {
            slot.as_mut()
                .unwrap()
                .focus_reads
                .replace(Vec::new())
                .unwrap_or_default()
        })
    }

    pub(crate) fn change_focus(&self) {
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = OTHER_COMPOSER);
    }

    pub(crate) fn after_first_post(&self, action: fn()) {
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            assert_eq!(state.posts, 0);
            state.after_first_post = Some(action);
        });
    }

    pub(crate) fn report_stale_empty_text_once() {
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            assert_eq!(state.posts, 1);
            assert!(!state.text.is_empty());
            assert_eq!(state.selection.location, state.text.encode_utf16().count());
            state.stale_text_once = Some(String::new());
        });
    }

    pub(crate) fn stale_text_once(&self, text: &str) {
        STATE.with_borrow_mut(|slot| {
            slot.as_mut().unwrap().stale_text_once = Some(text.to_owned());
        });
    }

    pub(crate) fn select_first_character() {
        STATE.with_borrow_mut(|slot| {
            slot.as_mut().unwrap().selection = TextRange {
                location: 0,
                length: 1,
            };
        });
    }

    pub(crate) fn input_block_reported(&self) -> bool {
        input_activity().unwrap().reported.get()
    }

    pub(crate) fn readback(&self) -> (String, usize, String) {
        STATE.with_borrow(|slot| {
            let state = slot.as_ref().unwrap();
            (state.text.clone(), state.posts, state.clipboard.clone())
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        STATE.with_borrow_mut(|slot| {
            slot.take().expect("active acceptance fixture");
        });
    }
}

pub(super) fn bundle() -> &'static str {
    STATE.with_borrow(|slot| slot.as_ref().unwrap().bundle)
}

pub(super) fn pid() -> Option<i32> {
    STATE.with_borrow(|slot| slot.as_ref().map(|s| s.prefs.orca_pid))
}

pub(super) fn web_content(element: CFTypeRef) -> Option<bool> {
    STATE.with_borrow(|slot| {
        slot.as_ref().map(|state| {
            assert_eq!(handle(element), COMPOSER);
            state.web
        })
    })
}

pub(super) fn clipboard_count() -> isize {
    STATE.with_borrow(|slot| {
        let state = slot.as_ref().unwrap();
        state.clipboard_checks.set(state.clipboard_checks.get() + 1);
        0
    })
}

pub(super) fn record_copy(text: &str) {
    STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut().unwrap();
        let counts = state
            .paste_counts
            .as_ref()
            .expect("unexpected synthetic clipboard write");
        let (copies, posts) = counts.get();
        counts.set((copies + 1, posts));
        state.clipboard = text.to_owned();
    });
}

pub(super) fn before_paste() {
    STATE.with_borrow_mut(|s| {
        let state = s.as_mut().unwrap();
        assert!(state.window_script.is_empty());
        state.window_script = std::mem::take(&mut state.last_paste_reads).into();
    });
}

pub(super) fn record_paste() {
    STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut().unwrap();
        let counts = state
            .paste_counts
            .as_ref()
            .expect("unexpected synthetic paste request");
        let (copies, posts) = counts.get();
        counts.set((copies, posts + 1));
        if state.bundle == WECHAT && state.focus == COMPOSER {
            let range = model::byte_range(&state.text, state.selection).unwrap();
            state.text.replace_range(range, &state.clipboard);
            state.selection.location += state.clipboard.encode_utf16().count();
            state.selection.length = 0;
            state.posts += 1;
        }
    });
}

pub(super) fn active() -> bool {
    STATE.with_borrow(Option::is_some)
}

pub(super) fn install_input_activity(activity: Rc<InputActivity>) -> bool {
    STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return false;
        };
        state.input = Some(activity);
        true
    })
}

pub(super) fn install_terminal_focus(watch: std::rc::Weak<terminal_focus::State>) -> bool {
    STATE.with_borrow_mut(|slot| {
        let Some(state) = slot.as_mut() else {
            return false;
        };
        state.terminal_focus = Some(watch);
        true
    })
}

pub(super) fn terminal_menu_focus() -> Option<(bool, Option<isize>)> {
    STATE.with_borrow(|slot| slot.as_ref().and_then(|state| state.terminal_menu_focus))
}

fn input_activity() -> Option<Rc<InputActivity>> {
    STATE.with_borrow(|slot| slot.as_ref().and_then(|state| state.input.clone()))
}

fn stop_key(modifiers: u64) -> Retained<NSEvent> {
    let source = OwnedCf::new(unsafe { CGEventSourceCreate(-1) }).unwrap();
    let key =
        OwnedCf::new(unsafe { CGEventCreateKeyboardEvent(source.0, Fixture::STOP.key_code, true) })
            .unwrap();
    unsafe { CGEventSetFlags(key.0, modifiers) };
    appkit_event(&key)
}

fn appkit_event(event: &OwnedCf) -> Retained<NSEvent> {
    // The fixture owns this CGEvent for the duration of the AppKit conversion.
    NSEvent::eventWithCGEvent(unsafe { &*event.0.cast() }).unwrap()
}

pub(super) fn launch_time(pid: i32) -> Option<Result<f64, Failure>> {
    STATE.with_borrow(|slot| {
        slot.as_ref().map(|state| {
            if pid == state.prefs.orca_pid {
                Ok(state.launch)
            } else {
                Err(Failure::FocusApplicationChanged)
            }
        })
    })
}

fn owned(value: impl TCFType) -> OwnedCf {
    OwnedCf(std::mem::ManuallyDrop::new(value).as_CFTypeRef())
}

fn number(value: i64) -> OwnedCf {
    owned(CFNumber::from(value))
}

fn string(value: &str) -> OwnedCf {
    owned(CFString::new(value))
}

fn handle(value: CFTypeRef) -> i64 {
    assert_eq!(unsafe { CFGetTypeID(value) }, unsafe {
        core_foundation::number::CFNumberGetTypeID()
    });
    unsafe { CFNumber::wrap_under_get_rule(value.cast()) }
        .to_i64()
        .unwrap()
}

pub(super) fn owned_handle(element: CFTypeRef) -> bool {
    matches!(
        handle(element),
        WINDOW | OTHER_WINDOW | COMPOSER | OTHER_COMPOSER
    )
}

pub(super) fn application_element(pid: i32, key: &str) -> Option<Result<OwnedCf, Failure>> {
    STATE.with_borrow_mut(|slot| {
        slot.as_mut().map(|state| {
            assert_eq!(pid, state.prefs.orca_pid);
            if let Some(reads) = &mut state.focus_reads {
                reads.push(key.into());
            }
            if key == "AXFocusedUIElement"
                && state.focus == COMPOSER
                && let Some(status) = state.focus_error.take()
            {
                return Err(application_attribute_error(key, status));
            }
            let handle = match key {
                "AXFocusedWindow" if !state.window_script.is_empty() => {
                    let value = state.window_script.pop_front().unwrap();
                    if value == 0 {
                        return Err(Failure::FocusRead(AX_NO_VALUE));
                    }
                    value
                }
                "AXFocusedWindow" if state.window == 0 => {
                    return Err(Failure::FocusRead(AX_NO_VALUE));
                }
                "AXFocusedWindow" => {
                    let window = state.window;
                    if let Some(remaining) = &mut state.switch_after_window_reads {
                        *remaining -= 1;
                        if *remaining == 0 {
                            state.switch_after_window_reads = None;
                            state.window = OTHER_WINDOW;
                            state.owner = OTHER_WINDOW;
                            state.focus = OTHER_COMPOSER;
                        }
                    }
                    window
                }
                "AXFocusedUIElement" if state.focus == 0 || state.descendant_focus => {
                    return Err(Failure::FocusRead(state.missing_focus));
                }
                "AXFocusedUIElement" => state.focus,
                _ => panic!("unexpected application attribute {key}"),
            };
            Ok(number(handle))
        })
    })
}

pub(super) fn hid_input() -> Option<[u32; 4]> {
    STATE.with_borrow(|slot| slot.as_ref().map(|state| state.hid_input))
}

impl State {
    fn consume_terminal_return(&mut self) {
        // A receiver can advance its draft before the main-thread monitor runs.
        self.hid_input[2] += 1;
        self.terminal_round += 1;
    }
}

pub(super) fn attribute(element: CFTypeRef, name: &str) -> Option<Result<OwnedCf, i32>> {
    STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut()?;
        if state.stop_on_read && name == "AXIdentifier" {
            state.stop_on_read = false;
            state.stop_at = Some(Instant::now());
            state.hid_input[2] += 1;
        }
        if let Some((key, remaining)) = &mut state.return_on_read
            && name == *key
        {
            *remaining -= 1;
            if *remaining == 0 {
                state.return_on_read = None;
                state.consume_terminal_return();
            }
        }
        if let Some(reads) = &mut state.focus_reads {
            reads.push(name.into());
        }
        if state.unreadable == Some(name) {
            return Some(Err(AX_NO_VALUE));
        }
        let value = match (handle(element), name) {
            (COMPOSER, "AXEditable") if state.read_only => {
                owned(core_foundation::boolean::CFBoolean::false_value())
            }
            (COMPOSER | OTHER_COMPOSER, "AXPosition") if state.field_bounds.is_some() => {
                let point = state.field_bounds.unwrap().origin;
                OwnedCf::new(unsafe { AXValueCreate(1, std::ptr::from_ref(&point).cast()) })
                    .unwrap()
            }
            (COMPOSER | OTHER_COMPOSER, "AXSize") if state.field_bounds.is_some() => {
                let size = state.field_bounds.unwrap().size;
                OwnedCf::new(unsafe { AXValueCreate(2, std::ptr::from_ref(&size).cast()) }).unwrap()
            }
            (WINDOW | OTHER_WINDOW, "AXChildren") if state.descendant_focus => {
                owned(core_foundation::array::CFArray::from_CFTypes(&[
                    CFNumber::from(state.focus),
                ]))
            }
            (COMPOSER | OTHER_COMPOSER, "AXFocused") if state.descendant_focus => {
                owned(core_foundation::boolean::CFBoolean::true_value())
            }
            (WINDOW | OTHER_WINDOW, "AXChildren") => {
                state.empty_scans += 1;
                return Some(Err(AX_UNSUPPORTED));
            }
            (WINDOW | OTHER_WINDOW, "AXRole") if state.bundle == WECHAT => string("AXWindow"),
            (WINDOW | OTHER_WINDOW, "AXTitle") if state.bundle == WECHAT => string("WeChat"),
            (WINDOW | OTHER_WINDOW, "AXTitle") => string(&state.prefs.orca_window_title),
            (WINDOW, "AXIdentifier") => string(&format!(
                "voiceport-acceptance-{}-window",
                state.prefs.run_id()
            )),
            (OTHER_WINDOW, "AXIdentifier") => string("other-window"),
            (COMPOSER | OTHER_COMPOSER, "AXDescription") => {
                string(&state.prefs.orca_composer_description)
            }
            (COMPOSER, "AXIdentifier") => string(&format!(
                "voiceport-acceptance-{}-composer",
                state.prefs.run_id()
            )),
            (OTHER_COMPOSER, "AXIdentifier") => string("other-composer"),
            (COMPOSER | OTHER_COMPOSER, "AXRole") => string(state.role),
            (COMPOSER, "AXChildren") if state.empty_paragraph_echo => {
                owned(core_foundation::array::CFArray::from_CFTypes(&[
                    CFNumber::from(PARAGRAPH),
                ]))
            }
            (PARAGRAPH, "AXChildren") => {
                if let Some(remaining) = &mut state.move_focus_on_paragraph_read {
                    *remaining -= 1;
                    if *remaining == 0 {
                        state.move_focus_on_paragraph_read = None;
                        state.focus = OTHER_COMPOSER;
                    }
                }
                if state.text.is_empty() {
                    owned(core_foundation::array::CFArray::<CFNumber>::from_CFTypes(
                        &[],
                    ))
                } else {
                    // A draft with real text or a newline exposes inline
                    // content, unlike the empty Lexical paragraph.
                    owned(core_foundation::array::CFArray::from_CFTypes(&[
                        CFNumber::from(INLINE),
                    ]))
                }
            }
            (PARAGRAPH, "AXDOMClassList") => {
                owned(core_foundation::array::CFArray::from_CFTypes(&[
                    CFString::new("chat-input-paragraph"),
                ]))
            }
            (COMPOSER, "AXDOMClassList") => {
                if let Some(error) = state.class_error {
                    return Some(Err(error));
                }
                let Some(class) = state.dom_class else {
                    return Some(Err(AX_UNSUPPORTED));
                };
                owned(core_foundation::array::CFArray::from_CFTypes(&[
                    CFString::new(class),
                ]))
            }
            (COMPOSER | OTHER_COMPOSER, "AXWindow") => number(state.owner),
            (COMPOSER | OTHER_COMPOSER, "AXNumberOfCharacters") => {
                return Some(state.character_count.map(number).ok_or(AX_UNSUPPORTED));
            }
            (COMPOSER | OTHER_COMPOSER, "AXSelectedText") => {
                let Some(range) = model::byte_range(&state.text, state.selection) else {
                    return Some(Err(AX_NO_VALUE));
                };
                let selected = string(&state.text[range]);
                if let Some((read, change)) = state.on_selected_read
                    && read == state.body_reads
                {
                    state.on_selected_read = None;
                    change(state);
                }
                selected
            }
            (COMPOSER | OTHER_COMPOSER, "AXValue") => {
                state.body_reads += 1;
                if let Some(text) = state.stale_text_once.take() {
                    string(&text)
                } else if !state.echo {
                    string("")
                } else if let Some(snapshot) = &state.delayed_echo {
                    string(&snapshot.text)
                } else if state.empty_paragraph_echo && state.text.is_empty() {
                    string("\n")
                } else {
                    string(&state.text)
                }
            }
            (COMPOSER | OTHER_COMPOSER, "AXSelectedTextRange") if !state.echo => {
                NativeTarget::selection_value(TextRange {
                    location: 0,
                    length: 0,
                })
                .unwrap()
            }
            (COMPOSER | OTHER_COMPOSER, "AXSelectedTextRange") => {
                if let Some(error) = state.range_error {
                    return Some(Err(error));
                }
                if state.move_window_after_read == Some(state.body_reads) {
                    state.window = OTHER_WINDOW;
                    state.owner = OTHER_WINDOW;
                }
                let selection = state
                    .delayed_echo
                    .as_ref()
                    .map_or(state.selection, |s| s.selection);
                if let Some(next) = state.move_after_range.take() {
                    state.selection = next;
                }
                NativeTarget::selection_value(selection).unwrap()
            }
            _ => return Some(Err(AX_UNSUPPORTED)),
        };
        Some(Ok(value))
    })
}

pub(super) fn set(element: CFTypeRef, name: &str, value: &OwnedCf) -> Result<(), Failure> {
    assert_eq!(handle(element), COMPOSER);
    match name {
        "AXSelectedTextRange" => {
            let selection = selection_range(value)?;
            STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().selection = selection);
            Ok(())
        }
        "AXSelectedText" => post(pid().unwrap(), &value.string(100).unwrap()),
        _ => panic!("unexpected synthetic setter"),
    }
}

pub(super) fn post(pid: i32, text: &str) -> Result<(), Failure> {
    let action = STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut().unwrap();
        assert_eq!(pid, state.prefs.orca_pid);
        assert_eq!(
            (state.window, state.focus, state.owner),
            (WINDOW, COMPOSER, WINDOW)
        );
        // Submission can succeed without the editor receiving the event.
        if state.drop_post == Some(state.posts + 1) {
            state.posts += 1;
            return Ok(None);
        }
        let range = model::byte_range(&state.text, state.selection).ok_or(Failure::Selection)?;
        state.text.replace_range(range, text);
        state.selection.location += text.encode_utf16().count();
        state.selection.length = 0;
        state.character_count = Some(state.text.encode_utf16().count() as i64);
        state.posts += 1;
        Ok(state.after_first_post.take())
    })?;
    // Interleave after the synthetic field received the first write and
    // before the writer can observe its readback, even within the same tick.
    if let Some(action) = action {
        action();
    }
    Ok(())
}

// Run on the real OS main thread via the existing stop_failure harness.
pub(crate) fn reject(case: &str, prefs: &'static Preferences) {
    let fixture = Fixture::new(prefs);
    let mut delivery = crate::delivery::Delivery::new();
    let begin = |delivery: &mut crate::delivery::Delivery| {
        delivery.begin_in_application_reporting(None, None, Some(prefs))
    };
    match case {
        "acceptance-draft" => {
            for (text, count, range) in [
                (
                    "AB",
                    Some(2),
                    TextRange {
                        location: 1,
                        length: 0,
                    },
                ),
                (
                    "AB",
                    Some(2),
                    TextRange {
                        location: 0,
                        length: 2,
                    },
                ),
                (
                    "",
                    Some(0),
                    TextRange {
                        location: 0,
                        length: 1,
                    },
                ),
                (
                    "",
                    None,
                    TextRange {
                        location: 0,
                        length: 0,
                    },
                ),
                (
                    prefs.orca_composer_description.as_str(),
                    Some(0),
                    TextRange {
                        location: 0,
                        length: 0,
                    },
                ),
            ] {
                STATE.with_borrow_mut(|slot| {
                    let state = slot.as_mut().unwrap();
                    state.text = text.into();
                    state.character_count = count;
                    state.selection = range;
                    state.body_reads = 0;
                });
                assert!(
                    begin(&mut delivery)
                        .unwrap_err()
                        .contains("acceptanceEmpty")
                );
                assert_eq!(fixture.readback().0, text);
                if count != Some(0) {
                    STATE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().body_reads, 0));
                }
            }
        }
        "acceptance-other-window" => {
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.window = OTHER_WINDOW;
                state.focus = OTHER_COMPOSER;
                state.owner = OTHER_WINDOW;
                state.text = "other draft".into();
            });
            assert!(
                begin(&mut delivery)
                    .unwrap_err()
                    .contains("acceptanceTarget")
            );
            STATE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().body_reads, 0));
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.window = WINDOW;
                state.owner = WINDOW;
            });
            assert!(
                begin(&mut delivery)
                    .unwrap_err()
                    .contains("acceptanceTarget")
            );
            STATE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().body_reads, 0));
        }
        "acceptance-window-changed" => {
            begin(&mut delivery).unwrap();
            let reads = STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.window = OTHER_WINDOW;
                state.owner = OTHER_WINDOW;
                state.body_reads
            });
            delivery.deliver("X", true);
            assert_eq!(delivery.failure_stage(), Some("acceptanceTarget"));
            assert_eq!(delivery.receipt().state, model::DeliveryState::NotSent);
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                assert_eq!(state.body_reads, reads);
                state.window = WINDOW;
                state.owner = WINDOW;
            });
            begin(&mut delivery).unwrap();
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                // verify, check, replace, and finally the pre-post snapshot.
                state.move_window_after_read = Some(state.body_reads + 4);
            });
            delivery.deliver("X", true);
            assert_eq!(delivery.failure_stage(), Some("acceptanceTarget"));
            assert_eq!(delivery.receipt().state, model::DeliveryState::NotSent);
            STATE.with_borrow(|slot| {
                let state = slot.as_ref().unwrap();
                assert_eq!(Some(state.body_reads), state.move_window_after_read);
                assert_eq!(state.focus, COMPOSER);
            });
        }
        _ => panic!("unexpected case {case}"),
    }
    assert_eq!(fixture.readback().1, 0);
    println!("{case}: zero synthetic keyboard posts");
}
