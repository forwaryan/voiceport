//! Synthetic AppKit/AX inputs and a PID-addressed keyboard receiver.
use super::*;
use crate::acceptance::Preferences;
use core_foundation::number::CFNumber;
use std::cell::RefCell;

const WINDOW: i64 = 10;
const OTHER_WINDOW: i64 = 11;
const COMPOSER: i64 = 100;
const OTHER_COMPOSER: i64 = 101;

struct State {
    prefs: &'static Preferences,
    window: i64,
    focus: i64,
    owner: i64,
    launch: f64,
    text: String,
    selection: TextRange,
    character_count: Option<i64>,
    body_reads: usize,
    move_window_after_read: Option<usize>,
    posts: usize,
    clipboard: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) struct Fixture;

impl Fixture {
    pub(crate) fn new(prefs: &'static Preferences) -> Self {
        STATE.with_borrow_mut(|slot| {
            assert!(slot.is_none());
            *slot = Some(State {
                prefs,
                window: WINDOW,
                focus: COMPOSER,
                owner: WINDOW,
                launch: 1.0,
                text: String::new(),
                selection: TextRange {
                    location: 0,
                    length: 0,
                },
                character_count: Some(0),
                body_reads: 0,
                move_window_after_read: None,
                posts: 0,
                clipboard: "untouched fixture clipboard".into(),
            });
        });
        Self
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

pub(super) fn active() -> bool {
    STATE.with_borrow(Option::is_some)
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
    STATE.with_borrow(|slot| {
        slot.as_ref().map(|state| {
            assert_eq!(pid, state.prefs.orca_pid);
            let handle = match key {
                "AXFocusedWindow" => state.window,
                "AXFocusedUIElement" => state.focus,
                _ => panic!("unexpected application attribute {key}"),
            };
            Ok(number(handle))
        })
    })
}

pub(super) fn attribute(element: CFTypeRef, name: &str) -> Option<Result<OwnedCf, i32>> {
    STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut()?;
        let value = match (handle(element), name) {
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
            (COMPOSER | OTHER_COMPOSER, "AXRole") => string("AXTextArea"),
            (COMPOSER | OTHER_COMPOSER, "AXWindow") => number(state.owner),
            (COMPOSER | OTHER_COMPOSER, "AXNumberOfCharacters") => {
                return Some(state.character_count.map(number).ok_or(AX_UNSUPPORTED));
            }
            (COMPOSER | OTHER_COMPOSER, "AXValue") => {
                state.body_reads += 1;
                string(&state.text)
            }
            (COMPOSER | OTHER_COMPOSER, "AXSelectedTextRange") => {
                if state.move_window_after_read == Some(state.body_reads) {
                    state.window = OTHER_WINDOW;
                    state.owner = OTHER_WINDOW;
                }
                NativeTarget::selection_value(state.selection).unwrap()
            }
            _ => return Some(Err(AX_UNSUPPORTED)),
        };
        Some(Ok(value))
    })
}

pub(super) fn post(pid: i32, text: &str) -> Result<(), Failure> {
    STATE.with_borrow_mut(|slot| {
        let state = slot.as_mut().unwrap();
        assert_eq!(pid, state.prefs.orca_pid);
        assert_eq!(
            (state.window, state.focus, state.owner),
            (WINDOW, COMPOSER, WINDOW)
        );
        let range = model::byte_range(&state.text, state.selection).ok_or(Failure::Selection)?;
        state.text.replace_range(range, text);
        state.selection.location += text.encode_utf16().count();
        state.selection.length = 0;
        state.character_count = Some(state.text.encode_utf16().count() as i64);
        state.posts += 1;
        Ok(())
    })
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
