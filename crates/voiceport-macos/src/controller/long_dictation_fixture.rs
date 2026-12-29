// OS main thread, production GUI result handling and Orca routing. Only the
// completion, AX target, input activity and keyboard receiver are synthetic.
fn long_dictation() {
    use crate::{
        delivery::{AcceptanceFixture, model::TextRange},
        status_overlay::{CaptureStage, Stage, Visibility},
    };
    use crate::delivery::model::unicode_chunks;
    use std::os::unix::fs::PermissionsExt;
    use voiceport_control::{
        DeliveryState,
        trace::{
            DeliveryCheck, DeliveryGuard, DeliveryMethod, DeliveryTarget, Event, Evidence, Journal,
            SnapshotComparison,
        },
    };

    for (route, raw, expected) in [
        ("editor", "评审清单", "检查边界和回归"),
        ("terminal", "评审清单", "检查边界和回归"),
        ("xterm", "评审清单", "检查边界和回归"),
        ("xterm", "请发评审清单", "请发评审清单"),
        ("blocked", "评审清单", "检查边界和回归"),
    ] {
        let receiver = match route {
            "editor" => AcceptanceFixture::orca_receiver(false),
            "terminal" => AcceptanceFixture::orca_receiver(true),
            _ => AcceptanceFixture::orca_terminal_without_echo(),
        };
        let clipboard = receiver.readback().2;
        let mut c = Controller::new();
        c.workflows.dictionary_enabled = true;
        c.workflows.rules = crate::dictation_dictionary::parse_rules(
            "[整句]\n评审清单 → 检查边界和回归",
        ).unwrap();
        let (generation, _) = c.prepare_start_with(StartProfile::gui(None), true, |delivery| {
            receiver.capture_into(delivery)
        }).unwrap();
        c.capture_started(generation, false, None, None);
        c.update_dictation_partial(generation, "评审清单".into());
        assert_eq!(receiver.readback().1, 0);
        c.workflows.rules.clear();
        assert!(c.state.transcribe());
        if route == "blocked" {
            receiver.change_focus();
        }
        super::dictation_workflow_tests::complete(&mut c, generation, raw);
        assert_eq!(c.transcript, expected);
        assert_eq!(c.raw_transcript.as_deref(), (raw != expected).then_some(raw));
        let (received, posts, after_clipboard) = receiver.readback();
        assert_eq!(after_clipboard, clipboard);
        if route == "blocked" {
            assert_eq!((received.as_str(), posts), ("", 0));
            assert_eq!(c.delivery.receipt().state, DeliveryState::NotSent);
            assert!(c.has_unretrieved_dictation_text());
        } else {
            assert_eq!((received.as_str(), posts), (expected, 1), "{route}");
            assert_eq!(c.delivery.receipt().submitted_operations, 1);
        }
    }
    println!("PASS whole phrase: frozen rules, editor, terminal, xterm, non-match, blocked recovery");

    let scope = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let journal = Journal::for_socket_in(
        &scope.path().join("control.sock"),
        &scope.path().join("diagnostics"),
    );
    let chunk_prefix = |text: &str, chunks: usize| -> String {
        unicode_chunks(text).into_iter().take(chunks).collect()
    };
    let chunk_count = |text: &str| unicode_chunks(text).len();
    let run = |case: &str, text: &str, at: usize| {
        let terminal_case = case.strip_prefix("shortcut-terminal-");
        let terminal = case == "terminal" || terminal_case.is_some();
        let refused_xterm = matches!(terminal_case, Some("xterm-return" | "xterm-pane"));
        let no_echo = terminal_case == Some("no-echo") || refused_xterm;
        let receiver = if no_echo {
            AcceptanceFixture::orca_terminal_without_echo()
        } else {
            AcceptanceFixture::orca_receiver(terminal)
        };
        let draft = "左🙂草稿右";
        let selected = TextRange {
            location: 3,
            length: 2,
        };
        if case != "terminal" && !no_echo {
            receiver.edit(draft, selected);
        }
        let clipboard = receiver.readback().2;
        let mut c = Controller::new();
        c.language = "zh".into();
        c.gui_traces.bind(journal.clone());
        c.use_keyboard_delivery_timer();
        let shortcut = case.starts_with("shortcut-");
        let paste_counts = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
        let (generation, _) = if shortcut {
            let app = ApplicationTarget {
                pid: crate::acceptance::tests::preferences().orca_pid,
                bundle: crate::acceptance::ORCA.into(),
            };
            receiver.field_bounds(100., 100., 400., 60.);
            c.prepare_gui_start(
                GuiStartOrigin::Shortcut(Some(&app)),
                None,
                |delivery, _, original| {
                    receiver.begin_shortcut(delivery, original, paste_counts.clone())
                },
                |_| None,
            )
        } else {
            c.prepare_start_with(StartProfile::gui(None), true, |delivery| {
                receiver.capture_into(delivery)
            })
        }
        .unwrap();
        let trace = c.trace_id(generation).unwrap();
        c.capture_started(generation, false, None, None);
        let first_sample = Instant::now();
        let observation_interval = Duration::from_millis(300);
        let mut visibility = Visibility::default();
        let recording = shortcut.then(|| {
            c.observe_shortcut_at(first_sample, || true);
            let snapshot = c.overlay_snapshot();
            assert!(
                snapshot
                    .focus
                    .is_some_and(|g| g.matched && g.field.is_some())
            );
            assert_eq!(
                visibility.observe(snapshot, true),
                Some(Stage::Capture(CaptureStage::Recording))
            );
            snapshot
        });
        assert!(c.state.transcribe());
        c.active = Some(ActiveJob {
text_receipt: None,
            generation,
            cancel: CancellationToken::new(),
            custody: Custody::default(),
            _recording: None,
        });
        let (jobs, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        let complete = || {
            outgoing
                .send(Completion {
processed: None,
                    generation,
                    elapsed: None,
                    result: Ok(text.into()),
                })
                .unwrap();
        };
        match terminal_case {
            Some("dropped") => receiver.drop_post(1),
            Some("xterm-return") => receiver.observe_return(),
            Some("xterm-pane") => receiver.change_focus(),
            _ => {}
        }
        complete();
        c.poll();
        if refused_xterm {
            assert_eq!(receiver.readback().1, 0);
            assert!(receiver.readback().0.is_empty());
            assert!(!c.delivery.has_pending());
        } else if no_echo {
            assert_eq!(receiver.readback().0, text);
            assert_eq!(receiver.readback().1, 1);
            assert_eq!(c.delivery.receipt().submitted_operations, 1);
            assert_eq!(receiver.selection(), TextRange {
                location: text.encode_utf16().count(),
                length: 0,
            });
            assert!(!c.delivery.has_pending());
        } else if let Some(scenario) = terminal_case {
            let first = crate::delivery::model::unicode_chunks(text)[0];
            let received = format!("左🙂{first}右");
            let caret = TextRange {
                location: selected.location + first.encode_utf16().count(),
                length: 0,
            };
            assert_eq!(receiver.readback().1, 1);
            assert_eq!(c.delivery.receipt().submitted_operations, 1);
            if scenario == "dropped" {
                assert_eq!(receiver.readback().0, draft);
                assert_eq!(receiver.selection(), selected);
            } else {
                assert_eq!(receiver.readback().0, received);
                assert_eq!(receiver.selection(), caret);
            }
            match scenario {
                "moved" | "invalid" => receiver.edit(
                    &received,
                    TextRange {
                        location: if scenario == "moved" { 1 } else { 2 },
                        length: 0,
                    },
                ),
                "selected" => AcceptanceFixture::select_first_character(),
                "lagging" | "caret-lagging" | "late" | "hidden" => {
                    receiver.delay_echo(Some(crate::delivery::model::Snapshot {
                        text: if scenario == "caret-lagging" {
                            received
                        } else {
                            draft.into()
                        },
                        selection: selected,
                    }));
                }
                _ => {}
            }
            if matches!(
                scenario,
                "lagging" | "caret-lagging" | "late" | "hidden" | "dropped"
            ) {
                let waiting = c.delivery.receipt();
                let before_wait = (receiver.readback(), receiver.selection());
                c.poll();
                assert_eq!(c.delivery.receipt(), waiting);
                assert_eq!((receiver.readback(), receiver.selection()), before_wait);
                if matches!(scenario, "late" | "hidden" | "dropped") {
                    std::thread::sleep(Duration::from_millis(810));
                }
                if matches!(scenario, "lagging" | "caret-lagging" | "late") {
                    receiver.delay_echo(None);
                }
            }
        }
        if case == "dropped" {
            receiver.drop_post(at);
        }
        if !terminal {
            assert!(c.keyboard_delivery_pending());
            for _ in 0..at {
                c.poll_keyboard_delivery();
            }
            assert_eq!(receiver.readback().1, at);
        }
        if at > 0 {
            let receipt = c.delivery.receipt();
            assert_eq!(
                (receipt.submitted_operations, receipt.confirmed_operations),
                (at, at - 1)
            );
            let received = at - usize::from(case == "dropped");
            let prefix = chunk_prefix(text, received);
            assert!(receiver.readback().0 == format!("左🙂{prefix}右"));
            assert_eq!(
                receiver.selection(),
                TextRange {
                    location: selected.location + prefix.encode_utf16().count(),
                    length: 0,
                }
            );
            let focus_query = ["AXFocusedUIElement"];
            let status = match case {
                "denied" => -25211,
                "invalid" => -25202,
                _ => -25204,
            };
            if case == "shortcut-hud-first" {
                // An observer due before the timer sees the one-shot fault.
                receiver.fail_focus_read(
                    status,
                    &["AXFocusedUIElement", "AXFocusedWindow", "AXPosition"],
                    || c.observe_shortcut_at(first_sample + observation_interval, || true),
                );
                assert_eq!(c.delivery.receipt(), receipt);
                c.poll_keyboard_delivery();
                assert_eq!(
                    (
                        c.delivery.receipt().submitted_operations,
                        c.delivery.receipt().confirmed_operations,
                        receiver.readback().1,
                    ),
                    (at + 1, at, at + 1)
                );
            } else {
                receiver.fail_focus_read(status, &focus_query, || {
                    c.poll_keyboard_delivery();
                });
                assert_eq!(receiver.readback().1, at);
                assert_eq!(c.delivery.receipt().confirmed_operations, at - 1);
                if c.keyboard_delivery_pending() {
                    assert_eq!(c.delivery.receipt(), receipt);
                    assert_eq!(
                        c.delivery.trace_observation().progress.unwrap().comparison,
                        None
                    );
                }
            }
            match case {
                "switched" => receiver.change_focus(),
                "shortcut-switched" => {
                    let delivering = c.overlay_snapshot();
                    assert_eq!(
                        visibility.observe(delivering, true),
                        Some(Stage::Delivering)
                    );
                    let at_a = (receiver.readback(), receiver.selection());
                    receiver.change_focus();
                    c.observe_shortcut_at(first_sample + observation_interval, || true);
                    assert!(c.shortcut_focus.upgrade().unwrap().lost_focus());
                    assert!(visibility.observe(c.overlay_snapshot(), true).is_none());
                    assert_eq!(c.delivery.receipt(), receipt);
                    assert_eq!((receiver.readback(), receiver.selection()), at_a);
                    receiver.show_field(true);
                    c.observe_shortcut_at(first_sample + 2 * observation_interval, || true);
                    assert!(c.overlay_snapshot().stage.is_none());
                    assert!(visibility.observe(delivering, true).is_none());
                    assert!(visibility.observe(recording.unwrap(), true).is_none());
                    assert!(c.keyboard_delivery_pending());
                }
                "activity" => receiver.observe_local_click(),
                "prefix" => receiver.edit(
                    &format!("左🙂改{}右", &prefix['一'.len_utf8()..]),
                    receiver.selection(),
                ),
                "left" => receiver.edit(&format!("改🙂{prefix}右"), receiver.selection()),
                "right" => receiver.edit(&format!("左🙂{prefix}改"), receiver.selection()),
                "caret" => AcceptanceFixture::select_first_character(),
                "unreadable" => {
                    // A second failed read must not restart the original 800 ms.
                    std::thread::sleep(Duration::from_millis(400));
                    receiver.fail_focus_read(status, &focus_query, || {
                        c.poll_keyboard_delivery();
                    });
                    assert_eq!(c.delivery.receipt(), receipt);
                    std::thread::sleep(Duration::from_millis(420));
                }
                "expired" | "delayed" => {
                    // The receiver got the event. AX still reports the prior snapshot.
                    let before = chunk_prefix(text, at - 1);
                    let before_units = before.encode_utf16().count();
                    receiver.delay_echo(Some(crate::delivery::model::Snapshot {
                        text: format!("左🙂{before}右"),
                        selection: TextRange {
                            location: 3 + before_units,
                            length: 0,
                        },
                    }));
                    c.poll_keyboard_delivery();
                    assert_eq!(c.delivery.receipt(), receipt);
                    assert_eq!(
                        c.delivery.trace_observation().progress.unwrap().comparison,
                        Some(SnapshotComparison::Unchanged)
                    );
                    if case == "expired" {
                        std::thread::sleep(Duration::from_millis(810));
                    }
                    receiver.delay_echo(None);
                }
                "dropped" if c.keyboard_delivery_pending() => {
                    c.poll_keyboard_delivery();
                    assert_eq!(c.delivery.receipt(), receipt);
                    std::thread::sleep(Duration::from_millis(810));
                }
                _ => {}
            }
        } else if case == "draft" {
            receiver.edit("左🙂新稿右", selected);
        } else if case == "selection" {
            AcceptanceFixture::select_first_character();
        }
        let before = (receiver.readback(), receiver.selection());
        for _ in 0..=text.chars().count() {
            if !c.delivery.has_pending() {
                break;
            }
            if terminal {
                c.poll();
            } else {
                c.poll_keyboard_delivery();
            }
        }
        assert!(!c.delivery.has_pending(), "{case}");
        let observation = c.delivery.trace_observation();
        if matches!(case, "switched" | "shortcut-switched") {
            assert!(c.delivery.original_focus_unavailable());
        }
        assert_eq!(paste_counts.get(), (0, 0));
        let receipt = observation.receipt;
        let after = receiver.readback();
        assert_eq!(after.2, clipboard);
        assert_eq!(after.1, receipt.submitted_operations);
        let gui = c.gui_dictation_receipt().unwrap();
        assert_eq!(gui.delivery, receipt);
        assert_eq!(c.gui_delivery_progress(&gui), observation.progress);
        assert_eq!(c.gui_traces.settled_delivery(generation), Some(observation));
        let mut stale = gui.clone();
        stale.generation += 1;
        assert_eq!(c.gui_delivery_progress(&stale), None);
        assert!(
            matches!(c.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
        );
        assert!(c.transcript == text && c.has_unretrieved_dictation_text());
        let report = journal.query(trace).unwrap();
        assert_eq!(report.trace_id, trace);
        assert!(
            report
                .events
                .iter()
                .any(|event| event.generation == generation
                    && matches!(event.evidence, Evidence::Operation(Event::Delivery {
                observation: actual, settled: true, ..
            }) if actual == observation))
        );
        for exported in [
            serde_json::to_string(&report).unwrap(),
            std::fs::read_to_string(journal.current_path()).unwrap(),
        ] {
            for sentinel in [
                "PRIVATE_BOT",
                "Terminal input",
                "左",
                "右",
                "草稿",
                "一丁",
                "🙂",
                &clipboard,
                crate::acceptance::ORCA,
            ] {
                assert!(!exported.contains(sentinel));
            }
        }
        // Late callbacks must not revive a failed write or append a second final.
        complete();
        c.poll();
        c.poll_keyboard_delivery();
        assert_eq!(c.delivery.trace_observation(), observation);
        assert!(receiver.readback() == after);
        let inserted = match case {
            "terminal" => Some(after.0.as_str()),
            "shortcut-terminal-no-echo" if after.0 == text => Some(after.0.as_str()),
            "shortcut-terminal-xterm-return" | "shortcut-terminal-xterm-pane" => Some(after.0.as_str()),
            "shortcut-terminal-dropped" if after.0 == draft => Some(""),
            _ => after
                .0
                .strip_prefix("左🙂")
                .and_then(|s| s.strip_suffix('右'))
                .filter(|s| text.starts_with(s)),
        };
        println!(
            "{case} at={at} submitted={} confirmed={} received_utf16={:?} check={:?} guard={:?}",
            receipt.submitted_operations,
            receipt.confirmed_operations,
            inserted.map(|s| s.encode_utf16().count()),
            observation.check,
            observation.guard
        );
        if terminal {
            assert_eq!(observation.method, Some(DeliveryMethod::Terminal));
            assert_eq!(observation.route.unwrap().target, DeliveryTarget::Terminal);
            assert_eq!(receipt.confirmed_operations, 0);
            assert_eq!(observation.progress.unwrap().confirmed_utf16, None);
            if let Some(scenario) = terminal_case {
                println!(
                    "{case} receiver={:?} selection={:?} final_preserved=true",
                    after.0,
                    receiver.selection()
                );
                if refused_xterm {
                    assert_eq!(receipt.state, DeliveryState::NotSent);
                    assert_eq!(receipt.submitted_operations, 0);
                } else if scenario == "no-echo" {
                    assert_eq!(after.0, text);
                    assert_eq!(receipt.state, DeliveryState::Submitted);
                    assert_eq!(receipt.submitted_operations, 1);
                    assert_eq!(observation.progress.unwrap().submitted_utf16, text.encode_utf16().count());
                } else if matches!(scenario, "advance" | "lagging" | "caret-lagging") {
                    assert_eq!(after.0, format!("左🙂{text}右"));
                    assert_eq!(after.1, crate::delivery::model::unicode_chunks(text).len());
                    assert_eq!(
                        receiver.selection(),
                        TextRange {
                            location: 3 + text.encode_utf16().count(),
                            length: 0,
                        }
                    );
                    assert_eq!(receipt.state, DeliveryState::Submitted);
                } else {
                    assert!(receipt.stopped);
                    assert_eq!((after, receiver.selection()), before);
                    assert_eq!(receipt.state, DeliveryState::PartiallySent);
                    assert_eq!(receipt.submitted_operations, 1);
                    assert_eq!(observation.check, Some(DeliveryCheck::PreWrite));
                    let progress = observation.progress.unwrap();
                    assert_eq!(progress.submitted_utf16, 20);
                    assert_eq!(
                        progress.comparison,
                        match scenario {
                            "moved" | "selected" =>
                                Some(SnapshotComparison::TextMatchedSelectionDiffers),
                            "late" => Some(SnapshotComparison::Matched),
                            "hidden" | "dropped" => {
                                Some(SnapshotComparison::Unchanged)
                            }
                            _ => None,
                        }
                    );
                }
            } else {
                assert_eq!(receipt.state, DeliveryState::Submitted);
                assert_eq!(after.1, 9);
                assert!(after.0 == text);
            }
        } else {
            assert_eq!(observation.method, Some(DeliveryMethod::KeyboardFinal));
            assert_eq!(observation.route.unwrap().target, DeliveryTarget::AppEditor);
            if receipt.stopped {
                assert!((after, receiver.selection()) == before);
                assert_eq!(
                    observation.check,
                    Some(if at == 0 {
                        DeliveryCheck::PreWrite
                    } else {
                        DeliveryCheck::Readback
                    })
                );
                assert_eq!(
                    receipt.state,
                    if at == 0 {
                        DeliveryState::NotSent
                    } else {
                        DeliveryState::Uncertain
                    }
                );
                assert_eq!(
                    (receipt.submitted_operations, receipt.confirmed_operations),
                    (at, at.saturating_sub(1))
                );
                if at > 0 {
                    let confirmed = chunk_prefix(text, at - 1).encode_utf16().count();
                    let submitted = chunk_prefix(text, at).encode_utf16().count();
                    let remaining = text.encode_utf16().count() - submitted;
                    let counts = crate::writeback::writeback_counts(receipt, observation.progress);
                    assert_eq!(counts, format!("已确认 {confirmed} · 已提交但无法确认 {} · 尚未提交 {remaining}（UTF-16 单元）", submitted - confirmed));
                }
            } else {
                let units = text.encode_utf16().count();
                assert!(after.0 == format!("左🙂{text}右"));
                assert_eq!(
                    receiver.selection(),
                    TextRange {
                        location: 3 + units,
                        length: 0
                    }
                );
                assert_eq!(receipt.state, DeliveryState::Confirmed);
                assert_eq!(after.1, chunk_count(text));
                assert_eq!(receipt.confirmed_operations, after.1);
                assert_eq!(observation.progress.unwrap().confirmed_utf16, Some(units));
            }
        }
        observation
    };

    let long: String = ('一'..).take(168).collect();
    run("terminal", &long, 0);
    let terminal_text = format!("🙂{}", long.chars().take(40).collect::<String>());
    let cases = [
        ("shortcut-terminal-advance", None),
        ("shortcut-terminal-lagging", None),
        ("shortcut-terminal-caret-lagging", None),
        ("shortcut-terminal-moved", Some(DeliveryGuard::Ownership)),
        ("shortcut-terminal-selected", Some(DeliveryGuard::Ownership)),
        ("shortcut-terminal-invalid", Some(DeliveryGuard::Selection)),
        ("shortcut-terminal-late", Some(DeliveryGuard::Readback)),
        ("shortcut-terminal-hidden", Some(DeliveryGuard::Readback)),
        ("shortcut-terminal-no-echo", None),
        ("shortcut-terminal-dropped", Some(DeliveryGuard::Readback)),
    ];
    let long_xterm_text = format!("{}🙂", "界".repeat(1449));
    let actual = cases.map(|(scenario, _)| {
        let text = if scenario == "shortcut-terminal-no-echo" {
            &long_xterm_text
        } else {
            &terminal_text
        };
        (scenario, run(scenario, text, 0).guard)
    });
    assert_eq!(actual, cases);
    let final_text = "中 English🙂".repeat(6);
    for (case, guard) in [
        ("shortcut-terminal-xterm-return", DeliveryGuard::UserInput),
        ("shortcut-terminal-xterm-pane", DeliveryGuard::FocusElementChanged),
    ] {
        assert_eq!(run(case, &final_text, 0).guard, Some(guard));
    }
    run("bot", &long, 0);
    for (case, comparison) in [
        ("draft", SnapshotComparison::TextChanged),
        ("selection", SnapshotComparison::SelectionChanged),
    ] {
        let stopped = run(case, &long[..93 * '一'.len_utf8()], 0);
        assert_eq!(stopped.guard, Some(DeliveryGuard::Ownership));
        assert_eq!(stopped.progress.unwrap().comparison, Some(comparison));
    }
    let at = 5;
    let missing = run("dropped", &long, at);
    for case in ["resume", "shortcut-resume", "shortcut-hud-first"] {
        assert_eq!(
            run(case, &long, at).receipt.state,
            DeliveryState::Confirmed
        );
    }
    assert_eq!(missing.guard, Some(DeliveryGuard::Readback));
    assert_eq!(
        missing.progress.unwrap().comparison,
        Some(SnapshotComparison::Unchanged)
    );
    assert_eq!(
        run("delayed", &long, at).receipt.state,
        DeliveryState::Confirmed
    );
    for (case, guard) in [
        ("switched", DeliveryGuard::FocusElementChanged),
        ("shortcut-switched", DeliveryGuard::FocusElementChanged),
        ("activity", DeliveryGuard::UserInput),
        ("prefix", DeliveryGuard::Ownership),
        ("left", DeliveryGuard::Ownership),
        ("right", DeliveryGuard::Ownership),
        ("caret", DeliveryGuard::Ownership),
        ("unreadable", DeliveryGuard::FocusReadCannotComplete),
        ("expired", DeliveryGuard::Readback),
        ("denied", DeliveryGuard::FocusRead),
        ("invalid", DeliveryGuard::FocusRead),
    ] {
        assert_eq!(run(case, &long, at).guard, Some(guard), "{case}");
    }
    let mixed = format!("🧭{long}e\u{301}𠀀");
    let mixed_chunks = chunk_count(&mixed);
    for at in [1, mixed_chunks - 1, mixed_chunks] {
        assert_eq!(
            run("resume", &mixed, at).receipt.state,
            DeliveryState::Confirmed
        );
    }
}
