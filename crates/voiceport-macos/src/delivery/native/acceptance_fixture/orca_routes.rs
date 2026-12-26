//! Run the normal captured_target path with a synthetic focused element. The
//! receiver records each event independently of what its AX transport echoes.
use super::*;
use crate::delivery::{Delivery, model::DeliveryState};
use voiceport_control::trace::{
    DeliveryCheck, DeliveryGuard, DeliveryProgress, SnapshotComparison,
};

mod guarded_draft;
mod observations;

impl Fixture {
    pub(crate) fn shortcut_terminal() -> Self {
        let fixture = Self::field("Terminal input", "AXTextField", true, true);
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.text = "甲乙丙".into();
            state.character_count = Some(3);
        });
        fixture
    }

    pub(crate) fn missing_field(delayed: bool, switch: bool) -> Self {
        let fixture = Self::field("编辑框", "AXTextArea", false, true);
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.bundle = "com.example.Editor";
            state.focus = 0;
            state.missing_focus = if delayed { AX_NO_VALUE } else { AX_UNSUPPORTED };
            // Return W1 on both sides of the real empty descendant search.
            state.switch_after_window_reads = switch.then_some(2);
        });
        fixture
    }

    pub(crate) fn read_only(height: f64) -> Self {
        let fixture = Self::missing_field(false, false);
        fixture.show_field(true);
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().read_only = true);
        fixture.resize_read_only(height);
        fixture
    }

    pub(crate) fn resize_read_only(&self, height: f64) {
        self.field_bounds(0., 900. - height, 1440., height);
    }

    pub(crate) fn field_bounds(&self, x: f64, y: f64, width: f64, height: f64) {
        use core_graphics::geometry::{CGPoint, CGRect, CGSize};
        let rect = CGRect::new(&CGPoint::new(x, y), &CGSize::new(width, height));
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().field_bounds = Some(rect));
    }

    pub(crate) fn hide_window(&self) {
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().window = 0);
    }

    pub(crate) fn window_only_refusal() -> Self {
        let fixture = Self::missing_field(false, false);
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().missing_focus = -25204);
        fixture
    }

    pub(crate) fn other_window(&self, changed: bool) {
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.window = if changed { OTHER_WINDOW } else { WINDOW };
            state.owner = state.window;
        });
    }

    pub(crate) fn show_field(&self, visible: bool) {
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().focus = if visible { COMPOSER } else { 0 });
    }

    pub(crate) fn expose_focus_as_descendant(&self) {
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().descendant_focus = true);
    }

    pub(crate) fn begin_shortcut(
        &self,
        delivery: &mut Delivery,
        original: &mut crate::delivery::OriginalApplication,
        counts: Rc<Cell<(usize, usize)>>,
    ) -> Result<(), String> {
        let pin = Rc::new(overlay_focus::ShortcutFocus::default());
        STATE.with_borrow(|slot| {
            let state = slot.as_ref().unwrap();
            if state.read_only && state.window == 0 {
                pin.bind(&number(state.focus)).unwrap();
            } else if state.bundle == ORCA || state.read_only || state.missing_focus == -25204 {
                pin.bind_window(&number(state.window)).unwrap();
            }
        });
        original.shortcut = Some(pin.clone());
        delivery.begin_with_capture(|| {
            let pid = pid().unwrap();
            let mut monitor = UserMonitor::start(None, None)?;
            pin.attach(pid, monitor.activity.clone())?;
            monitor.shortcut = Some(pin);
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().paste_counts = Some(counts));
            capture_focus(pid, bundle().into(), monitor, None, None, None)
        })
    }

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
            bundle().into(),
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

    fn pinned(&self, pin: &Rc<overlay_focus::ShortcutFocus>) -> Result<Captured, Failure> {
        let pid = pid().unwrap();
        let mut monitor = UserMonitor::start(None, None)?;
        pin.attach(pid, monitor.activity.clone())?;
        monitor.shortcut = Some(pin.clone());
        let field = focused(pid, Some(pin), None)?;
        pin.bind(&field)?;
        captured_target(pid, bundle().into(), field, monitor, false, None)
    }

    fn verify_shortcut_windows(display: bool) {
        let set_window = |id| STATE.with_borrow_mut(|s| s.as_mut().unwrap().window = id);
        for delayed in [false, true] {
            for change in ["known", "first", "return", "gap"] {
                let fixture = Self::field("编辑框", "AXTextArea", false, true);
                let pid = pid().unwrap();
                let pin = Rc::new(overlay_focus::ShortcutFocus::default());
                let mut monitor = UserMonitor::start(None, None).unwrap();
                if change == "known" {
                    pin.bind_window(&number(WINDOW)).unwrap();
                }
                pin.attach(pid, monitor.activity.clone()).unwrap();
                monitor.shortcut = Some(pin.clone());
                STATE.with_borrow_mut(|slot| {
                    let state = slot.as_mut().unwrap();
                    state.bundle = "com.example.Editor";
                    state.focus = 0;
                });
                let counts = Rc::new(Cell::new((0, 0)));
                let mut delivery = Delivery::new();
                delivery
                    .begin_with_capture(|| {
                        Ok(if delayed {
                            Captured::Preparing(Box::new(FocusPreparation::start(
                                pid,
                                bundle().into(),
                                monitor,
                            )?))
                        } else {
                            let target = clipboard::ClipboardTarget::capture(
                                pid,
                                bundle().into(),
                                Err(Failure::FocusRead(AX_UNSUPPORTED)),
                                monitor,
                                None,
                            )?;
                            STATE.with_borrow_mut(|s| {
                                s.as_mut().unwrap().paste_counts = Some(counts.clone())
                            });
                            Captured::ClipboardPaste(Box::new(target))
                        })
                    })
                    .unwrap();
                delivery.finish_preview();
                let now = Instant::now();
                if matches!(change, "return" | "gap") {
                    pin.observe(now, display, false);
                }
                let allowed = change == "gap";
                set_window(if allowed { 0 } else { OTHER_WINDOW });
                pin.observe(now + Duration::from_millis(300), display, false);
                assert_eq!(
                    pin.check(),
                    if allowed {
                        Ok(())
                    } else {
                        Err(Failure::FocusElementChanged)
                    },
                    "{change}"
                );
                set_window(WINDOW);
                pin.observe(now + Duration::from_millis(600), display, false);
                if delayed {
                    STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = COMPOSER);
                    delivery.poll();
                }
                delivery.deliver("测", true);
                delivery.poll();
                let copied = usize::from(!delayed && allowed);
                assert_eq!(
                    counts.get(),
                    (copied, copied),
                    "copies and paste requests for {change}"
                );
                assert_eq!(fixture.readback().1, usize::from(delayed && allowed));
                assert_eq!(
                    delivery.receipt().submitted_operations,
                    usize::from(allowed)
                );
                assert_eq!(delivery.failure_stage(), (!allowed).then_some("focus"));
                assert!(!delivery.has_pending());
            }
        }
    }

    fn verify_window_rechecks() {
        // W1 from the route's precheck, then the two reads bracketing an
        // empty tree scan. Mismatches on entry can stop before the scan.
        for delayed in [true, false] {
            for (reads, changed) in [
                (vec![WINDOW, OTHER_WINDOW], true),
                (vec![WINDOW, WINDOW, OTHER_WINDOW], true),
                (vec![WINDOW, WINDOW, WINDOW], false),
            ] {
                let fixture = Self::missing_field(delayed, false);
                let mut delivery = Delivery::new();
                let counts = Rc::new(Cell::new((0, 0)));
                fixture
                    .begin_shortcut(&mut delivery, &mut Default::default(), counts.clone())
                    .unwrap();
                let scans = STATE.with_borrow(|s| s.as_ref().unwrap().empty_scans);
                let full_scan = reads.len() == 3;
                if delayed {
                    STATE.with_borrow_mut(|s| s.as_mut().unwrap().window_script = reads.into());
                    delivery.poll();
                    // Even a return to W1 with a valid field cannot undo W2.
                    fixture.show_field(true);
                    delivery.poll();
                    delivery.deliver("测", true);
                } else {
                    STATE.with_borrow_mut(|s| s.as_mut().unwrap().last_paste_reads = reads);
                    delivery.deliver("测", true);
                    assert_eq!(counts.get(), (1, 0));
                    delivery.poll();
                }
                STATE.with_borrow(|s| {
                    let state = s.as_ref().unwrap();
                    assert!(state.window_script.is_empty() && state.last_paste_reads.is_empty());
                    assert!(state.empty_scans >= scans + usize::from(full_scan));
                });
                assert_eq!(delivery.original_focus_unavailable(), changed);
                assert_eq!(
                    counts.get(),
                    (usize::from(!delayed), usize::from(!delayed && !changed))
                );
                assert_eq!(
                    delivery.receipt().submitted_operations,
                    usize::from(!changed)
                );
                if changed {
                    assert_eq!(delivery.receipt().state, model::DeliveryState::NotSent);
                }
                assert_eq!(fixture.readback().1, usize::from(delayed && !changed));
                assert!(!delivery.has_pending());
            }
        }
        {
            let fixture = Self::missing_field(false, false);
            let mut delivery = Delivery::new();
            let counts = Rc::new(Cell::new((0, 0)));
            fixture
                .begin_shortcut(&mut delivery, &mut Default::default(), counts.clone())
                .unwrap();
            STATE.with_borrow_mut(|s| {
                s.as_mut().unwrap().window_script = [WINDOW, OTHER_WINDOW].into()
            });
            delivery.deliver("测", true);
            delivery.poll();
            assert!(delivery.original_focus_unavailable());
            assert_eq!(counts.get(), (0, 0));
            assert_eq!(
                (
                    delivery.receipt().submitted_operations,
                    fixture.readback().1
                ),
                (0, 0)
            );
        }
        let fixture = Self::missing_field(true, false);
        let mut delivery = Delivery::new();
        let counts = Rc::new(Cell::new((0, 0)));
        fixture
            .begin_shortcut(&mut delivery, &mut Default::default(), counts.clone())
            .unwrap();
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().window_script = [WINDOW, WINDOW, 0].into());
        delivery.poll();
        assert!(delivery.preparing_input() && !delivery.original_focus_unavailable());
        fixture.show_field(true);
        delivery.poll();
        delivery.deliver("测", true);
        assert_eq!(counts.get(), (0, 0));
        assert_eq!(fixture.readback().1, 1);
        println!(
            "window rechecks: changed before copy 0/0, changed after copy 1/0, same window 1/1"
        );
    }

    fn verify_stop_during_read() {
        for case in [
            "matched",
            "carbon-only",
            "no-press",
            "stale-press",
            "late-press",
            "unmatched",
            "click",
            "edit",
            "focus",
            "extra-key",
            "extra-click",
            "final",
        ] {
            let fixture = Self::orca_terminal_without_echo();
            if case == "edit" {
                STATE.with_borrow_mut(|s| s.as_mut().unwrap().echo = true);
            }
            let mut delivery = Delivery::new();
            let chord = crate::shortcut::Shortcut::DEFAULT.stop_chord();
            delivery.set_stop_shortcut(Some(chord));
            delivery.begin().unwrap();
            let origin = Instant::now();
            fixture.stop_during_ax_read();
            delivery.poll();
            let at = fixture.stop_press_time();
            let activity = input_activity().unwrap();
            if case != "carbon-only" {
                let event = OwnedCf::new(unsafe {
                    CGEventCreateKeyboardEvent(ptr::null(), chord.key_code, true)
                })
                .unwrap();
                let flags = if case == "unmatched" {
                    0
                } else {
                    chord.modifiers
                };
                unsafe { CGEventSetFlags(event.0, flags) };
                activity.observe(&appkit_event(&event), MonitorScope::Global);
                assert_eq!(activity.first.get().is_some(), case == "unmatched");
            }
            match case {
                "click" => fixture.observe_local_click(),
                "edit" => fixture.edit(
                    "用户草稿",
                    TextRange {
                        location: 4,
                        length: 0,
                    },
                ),
                "focus" => fixture.change_focus(),
                "extra-key" => STATE.with_borrow_mut(|s| s.as_mut().unwrap().hid_input[2] += 1),
                "extra-click" => STATE.with_borrow_mut(|s| s.as_mut().unwrap().hid_input[0] += 1),
                _ => {}
            }
            match case {
                "no-press" => {
                    delivery.poll();
                }
                "stale-press" => delivery.confirm_shortcut_stop(origin),
                "late-press" => delivery.confirm_shortcut_stop(Instant::now()),
                _ => delivery.confirm_shortcut_stop(at),
            }
            if case == "final" {
                fixture.stop_during_ax_read();
            }
            delivery.deliver("终稿", true);
            delivery.poll();
            delivery.deliver("重复", true);
            delivery.poll();
            let (text, posts, _) = fixture.readback();
            let expected = usize::from(matches!(case, "matched" | "carbon-only"));
            assert_eq!(posts, expected, "{case}");
            assert_eq!(delivery.receipt().submitted_operations, expected, "{case}");
            assert_eq!(delivery.receipt().confirmed_operations, 0);
            assert_eq!(
                text,
                if expected == 1 {
                    "终稿"
                } else if case == "edit" {
                    "用户草稿"
                } else {
                    ""
                },
                "{case}"
            );
            if expected == 0 {
                assert!(delivery.trace_observation().guard.is_some(), "{case}");
            }
            println!(
                "phase=idle_ax case={case} edge_us={} elapsed_us={} posts={posts} guard={:?}",
                at.duration_since(origin).as_micros(),
                origin.elapsed().as_micros(),
                delivery.trace_observation().guard
            );
        }
    }

    pub(crate) fn compare_xterm_shortcut() {
        Self::verify_stop_during_read();
        let baseline = false;
        let sample = "中 English🙂";
        for (units, text) in [
            (4, "中A🙂".to_owned()),
            (55, sample.repeat(5)),
            (66, sample.repeat(6)),
            (110, sample.repeat(10)),
            (
                1451,
                format!("{}中A🙂", sample.repeat(131)) + &"尾".repeat(6),
            ),
        ] {
            assert_eq!(text.encode_utf16().count(), units);
            let fixture = Self::orca_terminal_without_echo();
            let selection = TextRange {
                location: 3,
                length: 2,
            };
            fixture.edit("左🙂旧稿右", selection);
            let mut delivery = Delivery::new();
            let mut original = crate::delivery::OriginalApplication::default();
            let pin = Rc::new(overlay_focus::ShortcutFocus::default());
            pin.bind_window(&number(WINDOW)).unwrap();
            original.shortcut = Some(pin);
            delivery
                .begin_in_application_reporting(None, Some(&mut original), None)
                .unwrap();
            delivery.deliver(&text, true);
            delivery.poll();
            let expected = if baseline {
                model::unicode_chunks(&text)[0]
            } else {
                &text
            };
            let (received, posts, _) = fixture.readback();
            assert_eq!(received, format!("左🙂{expected}右"));
            assert_eq!(
                fixture.selection(),
                TextRange {
                    location: selection.location + expected.encode_utf16().count(),
                    length: 0,
                }
            );
            assert_eq!(posts, 1);
            if baseline && expected != text {
                std::thread::sleep(READBACK_TIMEOUT);
            }
            delivery.poll();
            let observation = delivery.trace_observation();
            let receipt = observation.receipt;
            assert_eq!(
                observation.guard,
                (baseline && expected != text).then_some(DeliveryGuard::Readback)
            );
            assert_eq!(
                receipt.state,
                if baseline && expected != text {
                    DeliveryState::PartiallySent
                } else {
                    DeliveryState::Submitted
                }
            );
            assert_eq!(receipt.confirmed_operations, 0);
            assert!(!delivery.has_pending());
            delivery.deliver(&text, true);
            delivery.poll();
            assert_eq!(fixture.readback().0, received);
            assert_eq!(fixture.readback().1, 1);
            assert_eq!(
                STATE.with_borrow(|slot| slot.as_ref().unwrap().clipboard_checks.get()),
                0
            );
            println!(
                "shortcut xterm baseline={baseline} final_utf16={units} received_utf16={} posts={posts} confirmed=0 guard={:?}",
                expected.encode_utf16().count(),
                observation.guard
            );
        }
    }

    fn verify_xterm_without_clipboard() {
        let text = "中 English🙂".repeat(6);
        for label in ["Terminal input", "终端输入", "終端機輸入"] {
            for (shortcut, early_return) in [(false, false), (true, false), (true, true)] {
                let fixture = Self::field(label, "AXTextField", true, false);
                let paste_calls = Rc::new(Cell::new((0, 0)));
                STATE.with_borrow_mut(|slot| {
                    let state = slot.as_mut().unwrap();
                    state.dom_class = Some("xterm-helper-textarea");
                    state.descendant_focus = shortcut;
                    state.paste_counts = Some(paste_calls.clone());
                });
                let mut delivery = Delivery::new();
                if shortcut {
                    fixture
                        .begin_shortcut(&mut delivery, &mut Default::default(), paste_calls.clone())
                        .unwrap();
                } else {
                    let pid = pid().unwrap();
                    let app = model::ApplicationTarget {
                        pid,
                        bundle: ORCA.into(),
                    };
                    let focus = overlay_focus::MenuFocus::capture(pid).unwrap();
                    let controls = Rc::new(crate::delivery::MenuControls::default());
                    delivery
                        .begin_from_menu(
                            Some(&app),
                            &mut Default::default(),
                            Some(&focus),
                            controls.clone(),
                        )
                        .unwrap();
                    let watch = STATE.with_borrow(|slot| {
                        slot.as_ref()
                            .unwrap()
                            .terminal_focus
                            .as_ref()
                            .unwrap()
                            .upgrade()
                            .unwrap()
                    });
                    let own = unsafe { libc::getpid() };
                    controls.presenting_panel.set(true);
                    STATE.with_borrow_mut(|slot| {
                        slot.as_mut().unwrap().terminal_menu_focus = Some((true, None))
                    });
                    watch.activated(
                        Some(own),
                        pid,
                        own,
                        terminal_focus::menu_holds_focus(Some(&controls)),
                    );
                    delivery.poll();
                    controls.panel_window.set(17);
                    controls.presenting_panel.set(false);
                    STATE.with_borrow_mut(|slot| {
                        slot.as_mut().unwrap().terminal_menu_focus = Some((true, Some(17)))
                    });
                    delivery.preview("等待终稿");
                    delivery.preview("等待终稿改写");
                    delivery.poll();
                    delivery.finish_preview();
                    assert_eq!(fixture.readback().1, 0);
                    STATE.with_borrow_mut(|slot| {
                        slot.as_mut().unwrap().terminal_menu_focus = Some((false, None))
                    });
                    watch.activated(Some(pid), pid, own, false);
                }
                // A different application copies while dictation is waiting for its final text.
                STATE.with_borrow_mut(|slot| {
                    slot.as_mut().unwrap().clipboard = "new external clipboard".into();
                });
                if early_return {
                    fixture.observe_return();
                }
                delivery.deliver(&text, true);
                delivery.poll();
                assert_eq!(paste_calls.get(), (0, 0), "{label} shortcut={shortcut}");
                assert_eq!(delivery.method(), Some("terminal"));
                let (received, posts, clipboard) = fixture.readback();
                assert_eq!(clipboard, "new external clipboard");
                STATE.with_borrow(|slot| {
                    assert_eq!(slot.as_ref().unwrap().clipboard_checks.get(), 0);
                });
                if early_return {
                    assert_eq!(delivery.failure_stage(), Some("userInput"));
                    assert_eq!((received.as_str(), posts), ("", 0));
                    assert!(!delivery.has_pending());
                } else {
                    assert_eq!((received.as_str(), posts), (text.as_str(), 1));
                    observations::check_final(&delivery, observations::MARKED, &text, false);
                }
                assert_eq!(delivery.receipt().confirmed_operations, 0);
            }
        }
    }

    pub(crate) fn verify_xterm_guards() {
        use DeliveryGuard::*;
        let text = "中 English🙂".repeat(6);
        for (change, guard) in [
            ("return", UserInput),
            ("input", UserInput),
            ("pane", FocusElementChanged),
            ("pane-away-back", FocusElementChanged),
            ("window-away-back", FocusElementChanged),
            ("app-away-back", FocusApplicationChanged),
            ("application-launch", FocusApplicationChanged),
            ("field-owner", FocusElementChanged),
            ("field-identifier", FocusElementChanged),
            ("caret", Selection),
            ("draft", Ownership),
            ("limit", Content),
        ] {
            let fixture = Self::field("终端输入", "AXTextField", true, true);
            STATE.with_borrow_mut(|slot| {
                slot.as_mut().unwrap().dom_class = Some("xterm-helper-textarea")
            });
            fixture.edit(
                "左🙂右",
                TextRange {
                    location: 3,
                    length: 0,
                },
            );
            let mut delivery = Delivery::new();
            fixture
                .begin_shortcut(&mut delivery, &mut Default::default(), Default::default())
                .unwrap();
            delivery.preview("先显示预览");
            delivery.preview("先显示预览再改");
            delivery.finish_preview();
            assert_eq!(fixture.readback().1, 0);
            let final_text = if change == "limit" {
                format!("{}🙂", "中".repeat(1450))
            } else {
                text.clone()
            };
            if change != "return" {
                delivery.deliver(&final_text, true);
            }
            match change {
                "return" => {
                    fixture.observe_return();
                    delivery.deliver(&final_text, true);
                }
                "input" => Self::observe_unmatched_key(),
                "pane" => fixture.change_focus(),
                "pane-away-back" | "window-away-back" | "app-away-back" => {
                    let watch = STATE.with_borrow(|slot| {
                        slot.as_ref()
                            .unwrap()
                            .terminal_focus
                            .as_ref()
                            .unwrap()
                            .upgrade()
                            .unwrap()
                    });
                    if change == "app-away-back" {
                        let pid = pid().unwrap();
                        let own = unsafe { libc::getpid() };
                        watch.activated(Some(own), pid, own, false);
                        watch.activated(Some(pid), pid, own, false);
                    } else {
                        let window = change == "window-away-back";
                        let (other, original) = if window {
                            (OTHER_WINDOW, WINDOW)
                        } else {
                            (OTHER_COMPOSER, COMPOSER)
                        };
                        watch.observe_focus(number(other).0, window);
                        watch.observe_focus(number(original).0, window);
                    }
                }
                "application-launch" => {
                    STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().launch += 1.)
                }
                "field-owner" => {
                    STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().owner = OTHER_WINDOW)
                }
                "field-identifier" => STATE.with_borrow_mut(|slot| {
                    slot.as_mut().unwrap().unreadable = Some("AXIdentifier")
                }),
                "caret" => fixture.edit(
                    "左🙂右",
                    TextRange {
                        location: 1,
                        length: 0,
                    },
                ),
                "draft" => fixture.edit(
                    "左🙂新右",
                    TextRange {
                        location: 3,
                        length: 0,
                    },
                ),
                "limit" => {}
                _ => unreachable!(),
            }
            let before = (fixture.readback(), fixture.selection());
            delivery.poll();
            let observation = delivery.trace_observation();
            assert_eq!(observation.guard, Some(guard), "{change}");
            assert_eq!(
                observation.receipt.state,
                DeliveryState::NotSent,
                "{change}"
            );
            assert_eq!(observation.receipt.submitted_operations, 0);
            assert_eq!(observation.receipt.confirmed_operations, 0);
            assert!(!delivery.has_pending());
            delivery.deliver(&final_text, true);
            delivery.poll();
            assert_eq!((fixture.readback(), fixture.selection()), before);
            assert_eq!(fixture.readback().1, 0);
            println!("xterm guard {change}: {guard:?}, submitted=0, confirmed=0");
        }
        let fixture = Self::orca_terminal_without_echo();
        let mut delivery = fixture.begin();
        delivery.deliver("中\r\nEnglish\r🙂\n👩‍💻\t甲\u{2028}乙\u{2029}尾\u{1b}!", true);
        delivery.poll();
        let expected = "中 English 🙂 👩‍💻 甲 乙 尾 !";
        assert_eq!(fixture.readback().0, expected);
        assert_eq!(fixture.readback().1, 1);
        observations::check_final(&delivery, observations::MARKED, expected, false);
    }

    fn verify_terminal_input_order() {
        let text = "中 English🙂".repeat(6);
        for (menu, phase) in [
            (false, "pinned capture"),
            (false, "capture"),
            (false, "final"),
            (false, "queued"),
            (false, "first AX read"),
            (false, "second AX read"),
            (true, "pinned capture"),
            (true, "first AX read"),
        ] {
            let fixture = Self::orca_terminal_without_echo();
            let mut delivery = Delivery::new();
            let mut original = crate::delivery::OriginalApplication::default();
            let on_read = |attribute, read| {
                STATE.with_borrow_mut(|slot| {
                    slot.as_mut().unwrap().return_on_read = Some((attribute, read));
                });
            };
            let on_identifier = |read| on_read("AXIdentifier", read);
            let pinned_capture = phase == "pinned capture";
            let capture = if menu {
                if pinned_capture {
                    on_read("AXSelectedTextRange", 1);
                }
                let app = model::ApplicationTarget {
                    pid: pid().unwrap(),
                    bundle: ORCA.into(),
                };
                let focus = overlay_focus::MenuFocus::capture(app.pid).unwrap();
                delivery.begin_from_menu(
                    Some(&app),
                    &mut original,
                    Some(&focus),
                    Default::default(),
                )
            } else {
                let mut focus = overlay_focus::ShortcutFocus::default();
                focus.capture_input = Some(terminal_focus::HidInput::sample());
                let focus = Rc::new(focus);
                focus.bind_window(&number(WINDOW)).unwrap();
                original.shortcut = Some(focus);
                if pinned_capture {
                    STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().consume_terminal_return());
                } else if phase == "capture" {
                    on_identifier(1);
                }
                delivery.begin_in_application_reporting(None, Some(&mut original), None)
            };
            assert_eq!(
                capture.is_err(),
                pinned_capture || phase == "capture",
                "menu={menu} {phase}"
            );
            if phase == "final" {
                on_identifier(1);
            }
            delivery.deliver(&text, true);
            match phase {
                "queued" => STATE.with_borrow_mut(|slot| {
                    slot.as_mut().unwrap().consume_terminal_return();
                }),
                "first AX read" => on_identifier(1),
                "second AX read" => on_identifier(2),
                _ => {}
            }
            delivery.poll();
            STATE.with_borrow(|slot| {
                let state = slot.as_ref().unwrap();
                assert_eq!(state.terminal_round, 2, "{phase}");
                assert!(state.return_on_read.is_none(), "{phase}");
                assert!(
                    state.input.as_ref().unwrap().first.get().is_none(),
                    "{phase}"
                );
                assert_eq!((state.text.as_str(), state.posts), ("", 0), "{phase}");
            });
            assert_eq!(delivery.receipt().state, DeliveryState::NotSent, "{phase}");
            assert_eq!(delivery.receipt().submitted_operations, 0, "{phase}");
            assert_eq!(
                delivery.trace_observation().guard,
                Some(DeliveryGuard::UserInput),
                "{phase}"
            );
            // The ordinary Return observer arrives only after this run-loop turn.
            fixture.observe_return();
            delivery.deliver(&text, true);
            delivery.poll();
            assert_eq!(fixture.readback().1, 0);
            assert!(!delivery.has_pending());
            println!(
                "Return during {phase} menu={menu}: receiver_round=2 received=0 posts=0 guard=UserInput"
            );
        }
    }

    fn verify_english_terminal_class_error() {
        for (class_error, recovered, echo, text) in [
            (None, false, true, "终稿".to_owned()),
            (Some(-25204), false, true, "终稿".to_owned()),
            (Some(-25204), false, false, "中 English🙂".repeat(6)),
            (Some(-25204), true, false, "中 English🙂".repeat(5)),
        ] {
            let fixture = Self::field("Terminal input", "AXTextField", true, echo);
            if echo {
                fixture.edit(
                    "左旧右",
                    TextRange {
                        location: 1,
                        length: 1,
                    },
                );
            }
            STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().class_error = class_error);
            let mut delivery = Delivery::new();
            delivery
                .begin_in_application_reporting(None, None, None)
                .unwrap();
            let basis = delivery.trace_observation().route.unwrap().basis;
            assert_eq!(basis, RouteBasis::TerminalLabel);
            if recovered {
                STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().class_error = None);
            }
            if class_error.is_some() {
                for candidate in ["预览", "预览更改"] {
                    delivery.preview(candidate);
                    delivery.poll();
                }
                delivery.finish_preview();
                assert_eq!(fixture.readback().1, 0);
            }
            delivery.deliver(&text, true);
            delivery.poll();
            if class_error.is_none() {
                delivery.poll();
            }
            let expected = if echo {
                format!("左{text}右")
            } else {
                text.clone()
            };
            assert_eq!(fixture.readback().0, expected);
            assert_eq!(
                fixture.selection(),
                TextRange {
                    location: usize::from(echo) + text.encode_utf16().count(),
                    length: 0,
                }
            );
            assert_eq!(fixture.readback().1, 1);
            assert_eq!(delivery.receipt().state, DeliveryState::Submitted);
            assert_eq!(delivery.receipt().confirmed_operations, 0);
            assert!(!delivery.has_pending());
            assert_eq!(
                STATE.with_borrow(|slot| slot.as_ref().unwrap().clipboard_checks.get()),
                0
            );
            println!(
                "legacy English class_error={class_error:?} recovered={recovered} echo={echo} received_utf16={} posts=1",
                text.encode_utf16().count()
            );
        }
        for fail_after_queue in [false, true] {
            let fixture = Self::field("Terminal input", "AXTextField", true, true);
            fixture.edit(
                "左旧右",
                TextRange {
                    location: 1,
                    length: 1,
                },
            );
            let mut delivery = fixture.begin();
            if fail_after_queue {
                delivery.deliver("终稿", true);
                assert!(delivery.has_pending());
            }
            STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().class_error = Some(-25204));
            if !fail_after_queue {
                delivery.deliver("终稿", true);
            }
            delivery.poll();
            delivery.poll();
            let (text, posts, _) = fixture.readback();
            assert_eq!(
                (text.as_str(), posts),
                ("左终稿右", 1),
                "after queue: {fail_after_queue}"
            );
            assert_eq!(
                fixture.selection(),
                TextRange {
                    location: 3,
                    length: 0
                }
            );
            assert_eq!(delivery.receipt().state, DeliveryState::Submitted);
            assert!(!delivery.has_pending());
        }
        for move_window in [false, true] {
            let fixture = Self::field("Terminal input", "AXTextField", true, true);
            fixture.edit(
                "左旧右",
                TextRange {
                    location: 1,
                    length: 1,
                },
            );
            let mut delivery = fixture.begin();
            delivery.deliver("终稿", true);
            STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().class_error = Some(-25204));
            if move_window {
                fixture.other_window(true);
            } else {
                fixture.edit(
                    "左旧右",
                    TextRange {
                        location: 0,
                        length: 0,
                    },
                );
            }
            delivery.poll();
            assert_eq!(fixture.readback().1, 0);
            assert_eq!(delivery.receipt().state, DeliveryState::NotSent);
        }
        let fixture = Self::orca_terminal_without_echo();
        let mut delivery = fixture.begin();
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().class_error = Some(-25204));
        delivery.deliver("中 English🙂", true);
        delivery.poll();
        assert_eq!(fixture.readback().1, 0);
        assert_eq!(delivery.receipt().state, DeliveryState::NotSent);
    }

    fn verify_xterm_dropped_submission() {
        let fixture = Self::orca_terminal_without_echo();
        fixture.drop_post(1);
        let mut delivery = fixture.begin();
        for _ in 0..2 {
            delivery.deliver("中A🙂", true);
            delivery.poll();
        }
        assert_eq!(
            (fixture.readback().0.as_str(), fixture.readback().1),
            ("", 1)
        );
        assert_eq!(delivery.receipt().state, DeliveryState::Submitted);
        assert_eq!(delivery.receipt().submitted_operations, 1);
        assert_eq!(delivery.receipt().confirmed_operations, 0);
        assert!(!delivery.has_pending());
        println!("xterm dropped short: received=0 posts=1 confirmed=0 replay=0");
    }

    fn verify_system_terminal_compatibility() {
        let fixture = Self::field("Terminal", "AXTextArea", false, true);
        let paste_calls = Rc::new(Cell::new((0, 0)));
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.bundle = "com.apple.Terminal";
            state.unreadable = Some("AXSelectedTextRange");
            state.paste_counts = Some(paste_calls.clone());
        });
        let text = "中 English🙂".repeat(6);
        let mut delivery = fixture.begin();
        assert_eq!(delivery.method(), Some("clipboard_final"));
        delivery.preview("预览留在面板");
        delivery.poll();
        assert_eq!(paste_calls.get(), (0, 0));
        for _ in 0..2 {
            delivery.deliver(&text, true);
            delivery.poll();
        }
        assert_eq!(paste_calls.get(), (1, 1));
        let (_, keyboard_posts, clipboard) = fixture.readback();
        assert_eq!(clipboard, text);
        assert_eq!(keyboard_posts, 0);
        assert_eq!(delivery.receipt().state, DeliveryState::Submitted);
        assert_eq!(delivery.receipt().confirmed_operations, 0);
        println!("system Terminal fixture: one copy, one paste request, zero keyboard text events");
    }

    pub(crate) fn verify_orca_routes() {
        Self::verify_terminal_input_order();
        Self::verify_english_terminal_class_error();
        Self::verify_xterm_dropped_submission();
        Self::verify_xterm_without_clipboard();
        Self::verify_xterm_guards();
        Self::verify_system_terminal_compatibility();
        Self::verify_window_rechecks();
        for display in [false, true] {
            Self::verify_shortcut_windows(display);
        }
        // The native range editor may move the caret only after the write
        // state machine confirms it. No real AX setter or key is used here.
        for moved in [false, true] {
            let fixture = Self::field("编辑框", "AXTextArea", false, true);
            let pin = Rc::new(overlay_focus::ShortcutFocus::default());
            let pid = pid().unwrap();
            pin.bind(&number(COMPOSER)).unwrap();
            let mut monitor = UserMonitor::start(None, None).unwrap();
            pin.attach(pid, monitor.activity.clone()).unwrap();
            monitor.shortcut = Some(pin.clone());
            let mut delivery = Delivery::new();
            delivery
                .begin_fixture(Box::new(NativeTarget {
                    pid,
                    bundle: ORCA.into(),
                    element: number(COMPOSER),
                    field: OrcaField::Editor,
                    terminal_window: None,
                    monitor: Some(monitor),
                    selection_binding: None,
                    acceptance: None,
                    pending: None,
                    _main_only: std::marker::PhantomData,
                }))
                .unwrap();
            delivery.preview("预览");
            assert_eq!(
                pin.selection(),
                Some(TextRange {
                    location: 2,
                    length: 0
                })
            );
            if moved {
                Self::select_first_character();
            }
            pin.observe(Instant::now(), true, true);
            assert_eq!(pin.geometry().matched, !moved);
            delivery.deliver("完成了", true);
            delivery.poll();
            let (text, writes, _) = fixture.readback();
            assert_eq!(
                (text.as_str(), writes),
                if moved {
                    ("预览", 1)
                } else {
                    ("完成了", 2)
                }
            );
            assert_eq!(delivery.failure_stage(), moved.then_some("selection"));
        }
        // The first valid generic range comes from capability discovery, before
        // NativeTarget reads its initial snapshot. Both ranges are valid UTF-16.
        for moved in [false, true] {
            let fixture = Self::field("输入框", "AXTextField", false, true);
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.bundle = "com.example.Editor";
                state.text = "甲乙丙".into();
                state.selection = TextRange {
                    location: 1,
                    length: 0,
                };
                state.move_after_range = moved.then_some(TextRange {
                    location: 2,
                    length: 1,
                });
            });
            let pin = Rc::new(overlay_focus::ShortcutFocus::default());
            let mut delivery = Delivery::new();
            assert_eq!(
                delivery
                    .begin_with_capture(|| fixture.pinned(&pin))
                    .is_err(),
                moved
            );
            assert_eq!(
                pin.selection(),
                Some(TextRange {
                    location: 1,
                    length: 0
                })
            );
            assert_eq!(
                delivery.target_hint(true),
                if moved {
                    crate::status_overlay::TargetHint::Unavailable
                } else {
                    crate::status_overlay::TargetHint::Field
                }
            );
            delivery.deliver("测", true);
            delivery.poll();
            let (text, posts, _) = fixture.readback();
            assert_eq!(
                (text.as_str(), posts),
                if moved {
                    ("甲乙丙", 0)
                } else {
                    ("甲测乙丙", 1)
                }
            );
            assert_eq!(delivery.failure_stage(), moved.then_some("selection"));
        }
        // Formal clipboard capture and validation, without creating a pasteboard
        // or submitting a key. A transient communication error cannot opt out.
        for error in [Some(AX_UNSUPPORTED), Some(AX_NO_VALUE), Some(-25204), None] {
            let fixture = Self::field("兼容框", "AXGroup", false, true);
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.bundle = "com.example.Editor";
                state.text = "甲乙丙".into();
                state.range_error = error;
            });
            let pin = Rc::new(overlay_focus::ShortcutFocus::default());
            let capture = fixture.pinned(&pin);
            if error == Some(-25204) {
                assert!(matches!(capture, Err(Failure::FocusRead(-25204))));
            } else {
                let Captured::ClipboardPaste(mut paste) = capture.unwrap() else {
                    unreachable!()
                };
                assert!(paste.check().is_ok());
                STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().range_error = None);
                paste.check().unwrap();
                assert!(pin.selection().is_some());
                STATE
                    .with_borrow_mut(|slot| slot.as_mut().unwrap().range_error = Some(AX_NO_VALUE));
                assert_eq!(paste.check(), Err(Failure::Selection));
                STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().range_error = None);
                paste.check().unwrap();
                Self::select_first_character();
                assert_eq!(paste.check(), Err(Failure::Selection));
            }
            assert_eq!(fixture.readback().1, 0);
        }
        // Start with no field, sample A while preparation is suspended at Stop,
        // then exercise the actual preparation poll with a transient gap or B.
        for change in ["same", "gap", "field", "range"] {
            let fixture = Self::field("编辑框", "AXTextArea", true, true);
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.text = "甲乙丙".into();
                state.character_count = Some(3);
                state.focus = 0;
            });
            let pin = Rc::new(overlay_focus::ShortcutFocus::default());
            let pid = pid().unwrap();
            let mut monitor = UserMonitor::start(None, None).unwrap();
            pin.attach(pid, monitor.activity.clone()).unwrap();
            monitor.shortcut = Some(pin.clone());
            let mut delivery = Delivery::new();
            delivery
                .begin_with_capture(|| {
                    Ok(Captured::Preparing(Box::new(FocusPreparation::start(
                        pid,
                        ORCA.into(),
                        monitor,
                    )?)))
                })
                .unwrap();
            delivery.poll();
            assert!(delivery.preparing_input());
            delivery.finish_preview();
            STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = COMPOSER);
            let now = Instant::now();
            pin.observe(now, false, false);
            assert!(pin.pinned() && pin.selection().is_some());
            if change == "field" {
                fixture.change_focus();
            }
            if change == "range" {
                Self::select_first_character();
            }
            if change == "gap" {
                STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = 0);
                pin.observe(now + Duration::from_millis(300), false, false);
                delivery.poll();
                assert!(delivery.preparing_input() && pin.check().is_ok());
                STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = COMPOSER);
            }
            delivery.poll();
            let expected = matches!(change, "same" | "gap");
            assert!(!delivery.preparing_input());
            assert_eq!(delivery.failure_stage().is_none(), expected, "{change}");
            assert_eq!(
                delivery.target_hint(true),
                if expected {
                    crate::status_overlay::TargetHint::Field
                } else {
                    crate::status_overlay::TargetHint::Unavailable
                }
            );
            delivery.deliver("测", true);
            delivery.poll();
            assert_eq!(fixture.readback().1, usize::from(expected));
        }
        // Switch before capture, between initial read and acquisition of the
        // actual keyboard span, or after Stop. Nothing may rebase onto B.
        for display in [false, true] {
            for change in [
                "none",
                "before",
                "baseline",
                "field",
                "selection",
                "selection_then_field",
                "none",
            ] {
                let fixture = Self::field("编辑框", "AXTextArea", true, true);
                STATE.with_borrow_mut(|slot| {
                    let state = slot.as_mut().unwrap();
                    state.text = "甲乙丙".into();
                    state.character_count = Some(3);
                });
                let pin = Rc::new(overlay_focus::ShortcutFocus::default());
                pin.bind(&number(COMPOSER)).unwrap();
                pin.check_selection(TextRange {
                    location: 0,
                    length: 0,
                })
                .unwrap();
                if change == "before" {
                    fixture.change_focus();
                }
                let mut delivery = Delivery::new();
                let start = delivery.begin_with_capture(|| {
                    let captured = fixture.pinned(&pin)?;
                    if change == "baseline" {
                        Self::select_first_character();
                    }
                    Ok(captured)
                });
                assert_eq!(start.is_err(), matches!(change, "before" | "baseline"));
                delivery.finish_preview();
                let now = Instant::now();
                pin.observe(now, display, false);
                if change == "field" {
                    fixture.change_focus();
                }
                if matches!(change, "selection" | "selection_then_field") {
                    Self::select_first_character();
                }
                pin.observe(now + Duration::from_millis(300), display, false);
                if matches!(change, "selection" | "selection_then_field") {
                    assert_eq!(pin.check(), Err(Failure::Selection));
                    assert!(pin.invalidated() && !pin.lost_focus() && !pin.geometry().matched);
                    STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().focus = 0);
                    pin.observe(now + Duration::from_millis(600), display, true);
                    assert_eq!(pin.check(), Err(Failure::Selection));
                    if change == "selection_then_field" {
                        fixture.change_focus();
                        pin.observe(now + Duration::from_millis(900), display, true);
                    }
                }
                if matches!(change, "field" | "selection_then_field") {
                    assert!(pin.lost_focus());
                }
                STATE.with_borrow_mut(|slot| {
                    let state = slot.as_mut().unwrap();
                    state.focus = COMPOSER;
                    state.selection = TextRange {
                        location: 0,
                        length: 0,
                    };
                });
                pin.observe(now + Duration::from_millis(1200), display, true);
                if change == "selection_then_field" {
                    assert!(pin.lost_focus() && !pin.geometry().matched);
                }
                let weak = Rc::downgrade(&pin);
                drop(pin);
                delivery.deliver("测", true);
                delivery.poll();
                let posts = usize::from(change == "none");
                assert_eq!(fixture.readback().1, posts, "{change}");
                assert_eq!(
                    fixture.readback().0,
                    if posts == 1 {
                        "测甲乙丙"
                    } else {
                        "甲乙丙"
                    }
                );
                assert_eq!(delivery.receipt().submitted_operations, posts);
                assert_eq!(
                    delivery.failure_stage(),
                    match change {
                        "none" => None,
                        "field" | "before" | "selection_then_field" => Some("focus"),
                        _ => Some("selection"),
                    }
                );
                assert!(weak.upgrade().is_none());
            }
        }
        // Distinct characters catch dropped, duplicated and reordered chunks.
        let long: String = ('一'..).take(100).collect();
        Self::verify_orca_previews(&long);
        observations::verify_terminal_ax_transitions();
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
                let fixture =
                    Self::field(label, role, true, !terminal || label == "Terminal input");
                let (_, _, initial_clipboard) = fixture.readback();
                let mut delivery = fixture.begin();
                use crate::status_overlay::TargetHint;
                assert_eq!(
                    delivery.target_hint(true),
                    match (terminal, label) {
                        (true, "Terminal input") => TargetHint::Located,
                        (true, _) => TargetHint::Unconfirmed,
                        (false, _) => TargetHint::Field,
                    }
                );
                let count = chunks;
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
            assert!(fixture.readback().0.is_empty());
            delivery.clear();
            assert_eq!(fixture.readback().1, 0);
            let cancelled = delivery.trace_observation();
            assert_eq!(cancelled.route, Some(observations::MARKED));
            assert!(cancelled.receipt.stopped && cancelled.guard.is_none());
            assert_eq!(cancelled.receipt.submitted_operations, 0);
        }
        for stop in [
            "focus",
            "userInput",
            "cancel",
            "class",
            "selection",
            "text",
            "lostEcho",
        ] {
            let fixture = Self::field(
                "终端输入",
                "AXTextField",
                true,
                matches!(stop, "selection" | "text" | "lostEcho"),
            );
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
            observations::check_stop(&delivery, stop);
            delivery.deliver(&long, true);
            delivery.poll();
            assert_eq!(fixture.readback(), before_stop);
        }
        Self::verify_mf_empty_paragraph();
        Self::verify_web_editor_label_not_placeholder();
        Self::verify_keyboard_torn_readback();
    }

    fn verify_mf_empty_paragraph() {
        const BUNDLE: &str = "com.kuaishou.codeflicker.editor";
        let route = DeliveryRoute {
            target: DeliveryTarget::WebEditor,
            basis: RouteBasis::WebAncestor,
        };
        // A real empty paragraph has no text in the receiver but AX reports
        // a bare newline and an empty selection at offset zero. A genuine
        // newline in a draft has no empty-paragraph structure and must remain.
        for (bundle, draft, location, outcome) in [
            (BUNDLE, "", 0, "confirmed"),
            (BUNDLE, "\n", 0, "confirmed"),
            (BUNDLE, "\n", 1, "confirmed"),
            (BUNDLE, "草稿\n后缀", 2, "confirmed"),
            (BUNDLE, "", 0, "changed"),
            (BUNDLE, "", 0, "focus"),
            (BUNDLE, "", 0, "preflight_focus"),
            (BUNDLE, "", 0, "torn"),
            (BUNDLE, "", 0, "no_echo"),
            ("com.example.Editor", "", 0, "unmatched"),
        ] {
            let fixture = Self::field("编辑框", "AXTextArea", true, true);
            let probes_structure = draft == "\n" && location == 0;
            STATE.with_borrow_mut(|s| {
                let state = s.as_mut().unwrap();
                state.bundle = bundle;
                state.text = draft.into();
                state.selection.location = location;
                state.empty_paragraph_echo = true;
                state.focus_reads = probes_structure.then(Vec::new);
            });
            let text = "甲乙丙丁戊己庚辛壬癸".repeat(4) + "🙂";
            let mut delivery = fixture.begin();
            assert_eq!(delivery.method(), Some("keyboard_final"));
            if outcome == "preflight_focus" {
                // Enqueue check, poll pre-write check, replace check, then the
                // final snapshot before posting. Move focus during that read.
                STATE.with_borrow_mut(|s| {
                    s.as_mut().unwrap().move_focus_on_paragraph_read = Some(4)
                });
            }
            delivery.deliver(&text, true);
            if probes_structure {
                let reads = fixture.take_focus_reads();
                assert!(
                    reads.iter().any(|name| name == "AXDOMClassList"),
                    "real newline draft must reach the paragraph structure check: {reads:?}"
                );
            }
            assert_eq!(
                fixture.readback().1,
                usize::from(outcome != "preflight_focus")
            );
            match outcome {
                "changed" => STATE.with_borrow_mut(|s| s.as_mut().unwrap().text.insert(0, '改')),
                "focus" => fixture.change_focus(),
                "no_echo" => {
                    STATE.with_borrow_mut(|s| {
                        s.as_mut().unwrap().delayed_echo = Some(Snapshot {
                            text: "\n".into(),
                            selection: EMPTY_CARET,
                        })
                    });
                    delivery.poll();
                    assert!(delivery.has_pending());
                    std::thread::sleep(READBACK_TIMEOUT);
                }
                "torn" => {
                    fixture.stale_text_once("\n");
                    delivery.poll();
                    assert!(delivery.has_pending());
                    assert_eq!(
                        (
                            fixture.readback().1,
                            delivery.receipt().confirmed_operations
                        ),
                        (1, 0)
                    );
                }
                _ => {}
            }
            for _ in 0..4 {
                delivery.poll();
            }
            let receipt = delivery.receipt();
            let (received, posts, clipboard) = fixture.readback();
            assert_eq!(clipboard, "untouched fixture clipboard");
            if matches!(outcome, "confirmed" | "torn") {
                observations::check_final(&delivery, route, &text, true);
                let (left, right) = draft.split_at(
                    model::byte_range(
                        draft,
                        TextRange {
                            location,
                            length: 0,
                        },
                    )
                    .unwrap()
                    .start,
                );
                assert_eq!(received, format!("{left}{text}{right}"), "{draft:?}");
                assert_eq!(
                    (
                        posts,
                        receipt.submitted_operations,
                        receipt.confirmed_operations
                    ),
                    (3, 3, 3)
                );
            } else {
                let queued = usize::from(outcome != "preflight_focus");
                assert_eq!(
                    receipt.state,
                    if queued == 0 {
                        DeliveryState::NotSent
                    } else {
                        DeliveryState::Uncertain
                    },
                    "{outcome}"
                );
                assert!(receipt.stopped && !delivery.has_pending());
                assert_eq!(
                    (
                        posts,
                        receipt.submitted_operations,
                        receipt.confirmed_operations
                    ),
                    (queued, queued, 0)
                );
                assert_eq!(
                    delivery.trace_observation().guard,
                    Some(match outcome {
                        "focus" | "preflight_focus" => DeliveryGuard::FocusElementChanged,
                        "no_echo" => DeliveryGuard::Readback,
                        _ => DeliveryGuard::Ownership,
                    })
                );
            }
            // Even if AX catches up after a timeout, this delivery stays stopped.
            if outcome == "no_echo" {
                STATE.with_borrow_mut(|s| s.as_mut().unwrap().delayed_echo = None);
            }
            delivery.deliver(&text, true);
            delivery.poll();
            assert_eq!(fixture.readback().1, posts);
        }
    }

    fn verify_web_editor_label_not_placeholder() {
        let label = "普通标签";
        let route = DeliveryRoute {
            target: DeliveryTarget::WebEditor,
            basis: RouteBasis::WebAncestor,
        };
        for role in ["AXTextField", "AXComboBox"] {
            let fixture = Self::field(label, role, true, true);
            STATE.with_borrow_mut(|s| {
                let state = s.as_mut().unwrap();
                state.text = label.into();
                state.character_count = Some(label.encode_utf16().count() as i64);
                state.selection = TextRange {
                    location: 0,
                    length: 0,
                };
            });
            let mut delivery = fixture.begin();
            delivery.deliver("新", true);
            assert_eq!(fixture.readback().1, 1);
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (1, 1)
            );
            assert!(!receipt.stopped && !delivery.has_pending());
            let (text, posts, _) = fixture.readback();
            assert_eq!((text.as_str(), posts), ("新普通标签", 1));
            observations::check_final(&delivery, route, "新", true);
        }
        println!("orca web editor description equal to draft preserved");
    }

    fn verify_keyboard_torn_readback() {
        let placeholder = "随心输入，@ 引用文件，/ 使用命令";
        let route = DeliveryRoute {
            target: DeliveryTarget::AppEditor,
            basis: RouteBasis::AppRule,
        };
        // AXValue and AXSelectedTextRange are separate reads. A key event
        // processed between them can leave an empty composer's generated
        // placeholder beside the post-write caret; wait for the next readback
        // instead of stopping ownership.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver("甲乙", true);
            assert_eq!(fixture.readback().1, 1);
            fixture.stale_text_once(&format!("{placeholder}\n"));
            delivery.poll();
            let waiting = delivery.trace_observation();
            assert!(!waiting.receipt.stopped && delivery.has_pending());
            assert_eq!(waiting.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    waiting.receipt.submitted_operations,
                    waiting.receipt.confirmed_operations
                ),
                (1, 0)
            );
            assert_eq!(
                waiting.progress.unwrap().comparison,
                Some(SnapshotComparison::TextAndSelectionChanged)
            );
            assert_eq!(fixture.readback().1, 1);
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (1, 1)
            );
            assert!(!receipt.stopped && !delivery.has_pending());
            assert_eq!(fixture.readback().0, "甲乙");
            observations::check_final(&delivery, route, "甲乙", true);
        }
        // The same split read on a non-empty composer leaves the pre-write
        // text beside the post-write caret.
        {
            let fixture = Self::field("编辑框", "AXTextArea", true, true);
            STATE.with_borrow_mut(|s| {
                let state = s.as_mut().unwrap();
                state.text = "草稿".into();
                state.character_count = Some(2);
                state.selection = TextRange {
                    location: 2,
                    length: 0,
                };
            });
            let mut delivery = fixture.begin();
            delivery.deliver("甲乙", true);
            assert_eq!(fixture.readback().1, 1);
            fixture.stale_text_once("草稿");
            delivery.poll();
            assert!(!delivery.receipt().stopped && delivery.has_pending());
            assert_eq!(
                delivery.trace_observation().progress.unwrap().comparison,
                Some(SnapshotComparison::SelectionChanged)
            );
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (1, 1)
            );
            assert_eq!(fixture.readback().0, "草稿甲乙");
            observations::check_final(&delivery, route, "甲乙", true);
        }
        // A real foreign text and selection change still stops ownership.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver("甲乙", true);
            fixture.edit(
                "改",
                TextRange {
                    location: 1,
                    length: 0,
                },
            );
            delivery.poll();
            assert_eq!(delivery.failure_stage(), Some("ownership"));
            let stopped = delivery.trace_observation();
            assert_eq!(stopped.guard, Some(DeliveryGuard::Ownership));
            assert_eq!(stopped.check, Some(DeliveryCheck::Readback));
            assert_eq!(stopped.receipt.state, DeliveryState::Uncertain);
            assert!(stopped.receipt.stopped && !delivery.has_pending());
            assert_eq!(
                (
                    stopped.receipt.submitted_operations,
                    stopped.receipt.confirmed_operations
                ),
                (1, 0)
            );
            assert_eq!(fixture.readback().0, "改");
            delivery.deliver("甲乙", true);
            delivery.poll();
            assert_eq!(fixture.readback().1, 1);
            assert_eq!(fixture.readback().0, "改");
        }
        // A stale placeholder with an unexpected caret is not a split read.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver("甲乙", true);
            fixture.stale_text_once(placeholder);
            STATE.with_borrow_mut(|s| {
                s.as_mut().unwrap().selection = TextRange {
                    location: 1,
                    length: 0,
                };
            });
            delivery.poll();
            assert_eq!(delivery.failure_stage(), Some("ownership"));
            assert_eq!(
                delivery.trace_observation().guard,
                Some(DeliveryGuard::Ownership)
            );
            assert_eq!(fixture.readback().1, 1);
        }
        // A split read that never resolves times out as readback without
        // resending the first chunk.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver("甲乙", true);
            fixture.stale_text_once(placeholder);
            delivery.poll();
            assert!(!delivery.receipt().stopped && delivery.has_pending());
            std::thread::sleep(READBACK_TIMEOUT + std::time::Duration::from_millis(20));
            fixture.stale_text_once(placeholder);
            delivery.poll();
            assert_eq!(delivery.failure_stage(), Some("readback"));
            let stopped = delivery.trace_observation();
            assert_eq!(stopped.guard, Some(DeliveryGuard::Readback));
            assert_eq!(stopped.check, Some(DeliveryCheck::Readback));
            assert_eq!(stopped.receipt.state, DeliveryState::Uncertain);
            assert!(stopped.receipt.stopped && !delivery.has_pending());
            assert_eq!(
                (
                    stopped.receipt.submitted_operations,
                    stopped.receipt.confirmed_operations
                ),
                (1, 0)
            );
            assert_eq!(fixture.readback().0, "甲乙");
            assert_eq!(fixture.readback().1, 1);
        }
        let first = "甲".repeat(20);
        let second = "乙".repeat(10);
        let text = format!("{first}{second}");
        // A multi-chunk result whose first chunk sees the placeholder split
        // snapshot recovers and continues with the remaining chunk.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver(&text, true);
            assert_eq!(fixture.readback().1, 1);
            fixture.stale_text_once(&format!("{placeholder}\n"));
            delivery.poll();
            let waiting = delivery.trace_observation();
            assert!(!waiting.receipt.stopped && delivery.has_pending());
            assert_eq!(waiting.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    waiting.receipt.submitted_operations,
                    waiting.receipt.confirmed_operations
                ),
                (1, 0)
            );
            assert_eq!(
                waiting.progress.unwrap().comparison,
                Some(SnapshotComparison::TextAndSelectionChanged)
            );
            assert_eq!(fixture.readback().1, 1);
            delivery.poll();
            let midway = delivery.trace_observation();
            assert!(!midway.receipt.stopped && delivery.has_pending());
            assert_eq!(midway.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    midway.receipt.submitted_operations,
                    midway.receipt.confirmed_operations
                ),
                (2, 1)
            );
            assert_eq!(fixture.readback().1, 2);
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (2, 2)
            );
            assert!(!receipt.stopped && !delivery.has_pending());
            assert_eq!(fixture.readback().0, text);
            observations::check_final(&delivery, route, &text, true);
        }
        // A split read on a later chunk of an empty-composer result leaves the
        // confirmed prior text beside the post-write caret; wait without
        // resending and finish on the next readback.
        {
            let fixture = Self::field(placeholder, "AXTextArea", true, true);
            let mut delivery = fixture.begin();
            delivery.deliver(&text, true);
            delivery.poll();
            let midway = delivery.trace_observation();
            assert_eq!(midway.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    midway.receipt.submitted_operations,
                    midway.receipt.confirmed_operations
                ),
                (2, 1)
            );
            assert_eq!(fixture.readback().1, 2);
            fixture.stale_text_once(&first);
            delivery.poll();
            let waiting = delivery.trace_observation();
            assert!(!waiting.receipt.stopped && delivery.has_pending());
            assert_eq!(waiting.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    waiting.receipt.submitted_operations,
                    waiting.receipt.confirmed_operations
                ),
                (2, 1)
            );
            assert_eq!(
                waiting.progress.unwrap().comparison,
                Some(SnapshotComparison::SelectionChanged)
            );
            assert_eq!(fixture.readback().1, 2);
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (2, 2)
            );
            assert!(!receipt.stopped && !delivery.has_pending());
            assert_eq!(fixture.readback().0, text);
            observations::check_final(&delivery, route, &text, true);
        }
        // A later chunk in a non-empty draft keeps the prior draft and chunk
        // beside the post-write caret on a split read, then recovers.
        {
            let fixture = Self::field("编辑框", "AXTextArea", true, true);
            STATE.with_borrow_mut(|s| {
                let state = s.as_mut().unwrap();
                state.text = "草稿".into();
                state.character_count = Some(2);
                state.selection = TextRange {
                    location: 2,
                    length: 0,
                };
            });
            let mut delivery = fixture.begin();
            delivery.deliver(&text, true);
            delivery.poll();
            let midway = delivery.trace_observation();
            assert_eq!(midway.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    midway.receipt.submitted_operations,
                    midway.receipt.confirmed_operations
                ),
                (2, 1)
            );
            assert_eq!(fixture.readback().1, 2);
            fixture.stale_text_once(&format!("草稿{first}"));
            delivery.poll();
            let waiting = delivery.trace_observation();
            assert!(!waiting.receipt.stopped && delivery.has_pending());
            assert_eq!(waiting.receipt.state, DeliveryState::AwaitingConfirmation);
            assert_eq!(
                (
                    waiting.receipt.submitted_operations,
                    waiting.receipt.confirmed_operations
                ),
                (2, 1)
            );
            assert_eq!(
                waiting.progress.unwrap().comparison,
                Some(SnapshotComparison::SelectionChanged)
            );
            assert_eq!(fixture.readback().1, 2);
            delivery.poll();
            let receipt = delivery.receipt();
            assert_eq!(receipt.state, DeliveryState::Confirmed);
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (2, 2)
            );
            assert!(!receipt.stopped && !delivery.has_pending());
            assert_eq!(fixture.readback().0, format!("草稿{text}"));
            observations::check_final(&delivery, route, &text, true);
        }
        println!(
            "keyboard torn readback: placeholder and draft recover on first and later chunks; foreign changes stop"
        );
    }

    pub(crate) fn orca_receiver(terminal: bool) -> Self {
        if terminal {
            Self::field("Terminal input", "AXTextField", true, true)
        } else {
            Self::field("PRIVATE_BOT", "AXTextArea", true, true)
        }
    }

    pub(crate) fn orca_terminal_without_echo() -> Self {
        let fixture = Self::field("终端输入", "AXTextField", true, false);
        STATE.with_borrow_mut(|slot| {
            slot.as_mut().unwrap().dom_class = Some("xterm-helper-textarea");
        });
        fixture
    }

    pub(crate) fn compatible_receiver() -> Self {
        let fixture = Self::field("兼容框", "AXGroup", false, true);
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().bundle = "com.example.Editor");
        fixture
    }

    pub(crate) fn wechat_receiver(empty: bool) -> Self {
        let fixture = Self::field("兼容框", "AXGroup", false, true);
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.bundle = WECHAT;
            state.missing_focus = AX_NO_VALUE;
            state.text = if empty { "" } else { "A|B" }.into();
            state.selection = TextRange {
                location: usize::from(!empty),
                length: usize::from(!empty),
            };
        });
        fixture
    }

    pub(crate) fn capture_into(&self, delivery: &mut Delivery) -> Result<(), String> {
        delivery.begin_with_capture(|| self.capture(false))
    }

    pub(crate) fn fail_focus_read(
        &self,
        status: i32,
        expected_reads: &[&str],
        read: impl FnOnce(),
    ) {
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            assert_eq!(
                (state.focus, state.window, state.owner),
                (COMPOSER, WINDOW, WINDOW)
            );
            assert!(state.focus_error.replace(status).is_none());
            assert!(state.focus_reads.replace(Vec::new()).is_none());
        });
        read();
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            assert!(state.focus_error.take().is_none());
            let reads = state.focus_reads.take().unwrap();
            assert!(
                reads
                    .iter()
                    .map(String::as_str)
                    .eq(expected_reads.iter().copied()),
                "unexpected focus reads: {reads:?}"
            );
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
