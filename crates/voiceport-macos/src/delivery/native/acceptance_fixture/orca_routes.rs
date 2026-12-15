//! Run the normal captured_target path with a synthetic focused element. The
//! receiver records each event independently of what its AX transport echoes.
use super::*;
use crate::delivery::{Delivery, model::DeliveryState};
use voiceport_control::trace::{DeliveryCheck, DeliveryGuard, DeliveryProgress};

mod observations;

impl Fixture {
    fn field(label: &str, role: &'static str, web: bool, echo: bool) -> Self {
        let mut prefs = crate::acceptance::tests::preferences();
        prefs.orca_composer_description = label.into();
        let fixture = Self::new(Box::leak(Box::new(prefs)));
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.role = role;
            state.web = web;
            state.echo = echo;
        });
        fixture
    }

    fn capture(&self, repaste: bool) -> Result<Captured, Failure> {
        captured_target(
            pid().unwrap(),
            ORCA.into(),
            number(COMPOSER),
            UserMonitor::start(None, None)?,
            repaste,
            None,
        )
    }

    fn begin(&self) -> Delivery {
        let mut delivery = Delivery::new();
        delivery.begin_with_capture(|| self.capture(false)).unwrap();
        delivery
    }

    fn verify_orca_previews(long: &str) {
        for (label, class, ambiguous) in [
            ("终端输入设置", None, false),
            ("终端输入", Some("search"), false),
            ("终端输入", None, true),
            ("終端機輸入", None, true),
        ] {
            for (text, location, length, expected) in [
                ("左草稿右", 1, 2, format!("左{long}右")),
                ("左草稿右", 1, 0, format!("左{long}草稿右")),
                ("", 0, 0, long.to_owned()),
            ] {
                let fixture = Self::field(label, "AXTextField", true, true);
                let selection = TextRange { location, length };
                STATE.with_borrow_mut(|s| {
                    let state = s.as_mut().unwrap();
                    state.dom_class = class;
                    state.text = text.into();
                    state.character_count = Some(text.encode_utf16().count() as i64);
                    state.selection = selection;
                });
                let before = fixture.readback();
                let route = if ambiguous && text.is_empty() {
                    observations::AMBIGUOUS
                } else {
                    DeliveryRoute {
                        target: DeliveryTarget::WebEditor,
                        basis: if ambiguous {
                            RouteBasis::UnmarkedNonempty
                        } else {
                            RouteBasis::WebAncestor
                        },
                    }
                };
                let mut delivery = fixture.begin();
                delivery.preview("共同前缀甲");
                delivery.preview("共同前缀乙");
                delivery.poll();
                delivery.clear();
                let after = fixture.readback();
                let caret = STATE.with_borrow(|s| s.as_ref().unwrap().selection);
                println!(
                    "{label:?} class={class:?} initial={text:?} {selection:?} cancel posts={} after={:?} {caret:?}",
                    after.1, after.0
                );
                assert_eq!((after, caret), (before, selection));
                let cancelled = delivery.trace_observation();
                assert_eq!(cancelled.route, Some(route));
                assert!(cancelled.receipt.stopped && cancelled.guard.is_none());
                assert_eq!(cancelled.progress.unwrap().expected_utf16, None);
                assert_eq!(cancelled.progress.unwrap().submitted_utf16, 0);

                // A separate session can replace only the original selection,
                // and only with the final result, even if Stop flushes a preview.
                let (method, confirmed, state) = if ambiguous && text.is_empty() {
                    ("terminal", 0, DeliveryState::Submitted)
                } else {
                    ("keyboard_final", 5, DeliveryState::Confirmed)
                };
                let mut delivery = fixture.begin();
                assert_eq!(delivery.method(), Some(method));
                delivery.preview("共同前缀甲");
                delivery.preview("共同前缀乙");
                delivery.finish_preview();
                delivery.poll();
                assert_eq!(fixture.readback().1, 0);
                delivery.deliver(long, true);
                for _ in 0..6 {
                    delivery.poll();
                }
                delivery.deliver(long, true);
                delivery.poll();
                let (text, posts, _) = fixture.readback();
                let receipt = delivery.receipt();
                assert_eq!(text, expected);
                assert_eq!((posts, receipt.submitted_operations), (5, 5));
                assert_eq!(
                    (receipt.confirmed_operations, receipt.state),
                    (confirmed, state)
                );
                assert!(!receipt.stopped && !delivery.has_pending());
                observations::check_final(&delivery, route, long, confirmed == 5);
                println!("{label:?} {method} submitted={posts} confirmed={confirmed} exact=true");
            }
        }
    }

    pub(crate) fn verify_orca_routes() {
        // Distinct characters catch dropped, duplicated and reordered chunks.
        let long: String = ('一'..).take(100).collect();
        Self::verify_orca_previews(&long);
        observations::verify_keyboard_trace(&long);
        let mixed = format!(
            "{}🙂e\u{301}中文\r\n后段\t\u{1b}\u{2028}结尾",
            "甲".repeat(19)
        );
        let sanitized = format!("{}🙂e\u{301}中文 后段   结尾", "甲".repeat(19));
        for (label, role, method) in [
            ("Terminal input", "AXTextField", "terminal"),
            ("终端输入", "AXTextField", "terminal"),
            ("終端機輸入", "AXTextField", "terminal"),
            ("终端输入设置", "AXTextField", "keyboard_final"),
            ("Terminal input ", "AXTextField", "keyboard_final"),
            ("搜索", "AXTextField", "keyboard_final"),
            ("聊天编辑框", "AXTextArea", "keyboard_final"),
            ("终端输入", "AXTextArea", "keyboard_final"),
        ] {
            let terminal = method == "terminal";
            let state = if terminal {
                DeliveryState::Submitted
            } else {
                DeliveryState::Confirmed
            };
            for (raw, expected, chunks) in [(&long, &long, 5), (&mixed, &sanitized, 2)] {
                let fixture = Self::field(label, role, true, !terminal);
                let (_, _, initial_clipboard) = fixture.readback();
                let mut delivery = fixture.begin();
                let count = if role == "AXTextArea" {
                    expected.chars().count()
                } else {
                    chunks
                };
                if terminal && label != "Terminal input" {
                    delivery.preview("初稿甲");
                    delivery.preview("初稿乙");
                    delivery.finish_preview();
                    delivery.poll();
                    assert_eq!(fixture.readback().1, 0);
                }
                delivery.deliver(raw, true);
                delivery.deliver("late final", true);
                delivery.preview("late preview");
                for _ in 0..=count {
                    if !delivery.has_pending() {
                        break;
                    }
                    delivery.poll();
                }
                let receipt = delivery.receipt();
                let (text, posts, clipboard) = fixture.readback();
                println!(
                    "{label:?} {role} method={:?} submitted={} confirmed={} received={} state={:?}",
                    delivery.method(),
                    receipt.submitted_operations,
                    receipt.confirmed_operations,
                    text.chars().count(),
                    receipt.state
                );
                assert_eq!(&text, expected);
                assert_eq!(clipboard, initial_clipboard);
                assert_eq!((posts, receipt.submitted_operations), (count, count));
                assert_eq!(
                    receipt.confirmed_operations,
                    if terminal { 0 } else { count }
                );
                assert_eq!(receipt.state, state);
                assert_eq!(delivery.method(), Some(method));
                let (target, basis) = match (terminal, label, role) {
                    (true, "Terminal input", _) => {
                        (DeliveryTarget::Terminal, RouteBasis::TerminalLabel)
                    }
                    (true, _, _) => (
                        DeliveryTarget::AmbiguousWebField,
                        RouteBasis::UnmarkedEmptyFinalOnly,
                    ),
                    (_, _, "AXTextArea") => (DeliveryTarget::AppEditor, RouteBasis::AppRule),
                    _ => (DeliveryTarget::WebEditor, RouteBasis::WebAncestor),
                };
                observations::check_final(
                    &delivery,
                    DeliveryRoute { target, basis },
                    expected,
                    !terminal,
                );
                assert!(!receipt.stopped && !delivery.has_pending());
                delivery.deliver(raw, true);
                delivery.poll();
                assert_eq!(fixture.readback(), (text, posts, clipboard));
                if terminal {
                    assert!(matches!(fixture.capture(true), Err(Failure::Selection)));
                }
            }
        }
        for label in ["Terminal input", "终端输入", "終端機輸入"] {
            // Even a fixture with matching private IDs and a bypassed preference
            // parser must never accept a terminal as the private composer.
            let fixture = Self::field(label, "AXTextArea", true, true);
            let prefs = STATE.with_borrow(|s| s.as_ref().unwrap().prefs);
            let mut delivery = Delivery::new();
            assert!(
                delivery
                    .begin_in_application_reporting(None, None, Some(prefs))
                    .is_err()
            );
            assert_eq!(fixture.readback().1, 0);
        }
        {
            let fixture = Self::field("终端输入", "AXTextField", false, true);
            assert!(matches!(fixture.capture(false), Ok(Captured::Ordinary(_))));
        }
        {
            let fixture = Self::field("终端输入", "AXSecureTextField", true, true);
            assert!(matches!(fixture.capture(false), Err(Failure::Sensitive)));
            assert_eq!(fixture.readback().1, 0);
        }
        {
            let fixture = Self::field("终端输入", "AXTextField", true, true);
            STATE.with_borrow_mut(|s| {
                s.as_mut().unwrap().dom_class = Some("not-xterm-helper-textarea")
            });
            assert!(matches!(
                fixture.capture(false),
                Ok(Captured::Keyboard(_, KeyboardPacing::Chunked))
            ));
        }
        for (key, failure) in [
            ("AXValue", Failure::Content),
            ("AXSelectedTextRange", Failure::Selection),
        ] {
            let fixture = Self::field("終端機輸入", "AXTextField", true, true);
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().unreadable = Some(key));
            assert_eq!(fixture.capture(false).err(), Some(failure));
            assert_eq!(fixture.readback().1, 0);
        }
        {
            let fixture = Self::field("终端输入", "AXTextField", true, true);
            Self::select_first_character(); // invalid selection in an empty snapshot
            assert!(matches!(fixture.capture(false), Err(Failure::Selection)));
            assert_eq!(fixture.readback().1, 0);
        }
        {
            let fixture = Self::field("終端機輸入", "AXTextField", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver(&long, true);
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().text = "新草稿".into());
            delivery.poll();
            assert_eq!(delivery.failure_stage(), Some("ownership"));
            assert_eq!(fixture.readback().1, 0);
        }
        for label in ["终端输入", "終端機輸入"] {
            observations::verify_localized_terminal(label, &long);
            let fixture = Self::field(label, "AXTextField", true, false);
            STATE
                .with_borrow_mut(|s| s.as_mut().unwrap().dom_class = Some("xterm-helper-textarea"));
            let mut delivery = fixture.begin();
            delivery.preview("共同前缀甲");
            delivery.preview("共同前缀乙");
            delivery.poll();
            assert_eq!(fixture.readback().0, "共同前缀");
            delivery.clear();
            assert_eq!(fixture.readback().1, 1);
            let cancelled = delivery.trace_observation();
            assert_eq!(cancelled.route, Some(observations::MARKED));
            assert!(cancelled.receipt.stopped && cancelled.guard.is_none());
            assert_eq!(
                cancelled.progress,
                Some(DeliveryProgress {
                    submitted_utf16: 4,
                    ..Default::default()
                })
            );
        }
        for (marked, stop) in [
            (true, "focus"),
            (true, "userInput"),
            (true, "cancel"),
            (true, "class"),
            (false, "focus"),
            (false, "userInput"),
            (false, "cancel"),
            (false, "class"),
            (false, "selection"),
            (false, "text"),
            (false, "lostEcho"),
        ] {
            let fixture = Self::field(
                "终端输入",
                "AXTextField",
                true,
                matches!(stop, "selection" | "text" | "lostEcho"),
            );
            if marked {
                STATE.with_borrow_mut(|s| {
                    s.as_mut().unwrap().dom_class = Some("xterm-helper-textarea")
                });
            }
            let mut delivery = fixture.begin();
            assert_eq!(delivery.method(), Some("terminal"));
            delivery.deliver(&long, true);
            delivery.poll();
            assert_eq!(
                fixture.readback().0,
                long.chars().take(20).collect::<String>()
            );
            match stop {
                "focus" => fixture.change_focus(),
                "userInput" => fixture.observe_local_click(),
                "cancel" => delivery.clear(),
                "selection" => Self::select_first_character(),
                "text" => STATE.with_borrow_mut(|s| s.as_mut().unwrap().text.push('改')),
                "lostEcho" => {
                    delivery.poll(); // observe the first echo before it disappears
                    assert_eq!(fixture.readback().1, 2);
                    STATE.with_borrow_mut(|s| s.as_mut().unwrap().echo = false);
                }
                _ => STATE.with_borrow_mut(|s| s.as_mut().unwrap().dom_class = Some("search")),
            }
            let before_stop = fixture.readback();
            delivery.poll();
            assert_eq!(
                delivery.failure_stage(),
                match stop {
                    "cancel" => None,
                    "userInput" => Some("userInput"),
                    "selection" | "text" | "lostEcho" => Some("ownership"),
                    _ => Some("focus"),
                }
            );
            assert!(delivery.receipt().stopped && !delivery.has_pending());
            observations::check_stop(&delivery, marked, stop);
            delivery.deliver(&long, true);
            delivery.poll();
            assert_eq!(fixture.readback(), before_stop);
        }
    }

    pub(crate) fn orca_receiver(terminal: bool) -> Self {
        if terminal {
            Self::field("Terminal input", "AXTextField", true, false)
        } else {
            Self::field("PRIVATE_BOT", "AXTextArea", true, true)
        }
    }

    pub(crate) fn capture_into(&self, delivery: &mut Delivery) -> Result<(), String> {
        delivery.begin_with_capture(|| self.capture(false))
    }

    pub(crate) fn fail_focus_read(&self, status: i32, poll: impl FnOnce()) {
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            assert_eq!(
                (state.focus, state.window, state.owner),
                (COMPOSER, WINDOW, WINDOW)
            );
            assert!(state.focus_error.replace(status).is_none());
            assert!(state.focus_reads.replace(Vec::new()).is_none());
        });
        poll();
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            assert!(state.focus_error.take().is_none());
            let reads = state.focus_reads.take().unwrap();
            if status == -25204 {
                assert_eq!(reads, ["AXFocusedUIElement"]);
            }
        });
    }

    pub(crate) fn delay_echo(&self, snapshot: Option<Snapshot>) {
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().delayed_echo = snapshot);
    }

    pub(crate) fn drop_post(&self, operation: usize) {
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().drop_post = Some(operation));
    }

    pub(crate) fn edit(&self, text: &str, selection: TextRange) {
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            state.text = text.into();
            state.character_count = Some(text.encode_utf16().count() as i64);
            state.selection = selection;
        });
    }

    pub(crate) fn selection(&self) -> TextRange {
        STATE.with_borrow(|s| s.as_ref().unwrap().selection)
    }
}
