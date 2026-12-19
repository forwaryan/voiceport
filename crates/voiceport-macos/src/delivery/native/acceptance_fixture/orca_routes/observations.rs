use super::*;
use voiceport_control::trace::{DeliveryMethod, Event, Evidence, Journal, Trace};

pub(super) const MARKED: DeliveryRoute = DeliveryRoute {
    target: DeliveryTarget::Terminal,
    basis: RouteBasis::TerminalLabelWebFieldClass,
};
pub(super) const AMBIGUOUS: DeliveryRoute = DeliveryRoute {
    target: DeliveryTarget::AmbiguousWebField,
    basis: RouteBasis::UnmarkedEmptyFinalOnly,
};

pub(super) fn check_final(delivery: &Delivery, route: DeliveryRoute, text: &str, keyboard: bool) {
    let units = text.encode_utf16().count();
    let observation = delivery.trace_observation();
    assert_eq!(observation.route, Some(route));
    assert_eq!(
        observation.method,
        Some(if keyboard {
            DeliveryMethod::KeyboardFinal
        } else {
            DeliveryMethod::Terminal
        })
    );
    assert_eq!((observation.guard, observation.check), (None, None));
    assert_eq!(
        observation.progress,
        Some(DeliveryProgress {
            expected_utf16: Some(units),
            submitted_utf16: units,
            confirmed_utf16: keyboard.then_some(units),
            comparison: keyboard.then_some(SnapshotComparison::Matched),
            observed_prefix_utf16: None,
        })
    );
    assert_eq!(
        observation.receipt.state,
        if keyboard {
            DeliveryState::Confirmed
        } else {
            DeliveryState::Submitted
        }
    );
    assert!(!observation.receipt.stopped && !delivery.has_pending());
    if units == 100 {
        println!("final {observation:?}");
    }
}

pub(super) fn check_stop(delivery: &Delivery, marked: bool, stop: &str) {
    let observation = delivery.trace_observation();
    let (guard, comparison) = match stop {
        "focus" => (Some(DeliveryGuard::FocusElementChanged), None),
        "class" => (Some(DeliveryGuard::FocusUnknown), None),
        "userInput" => (Some(DeliveryGuard::UserInput), None),
        "cancel" => (None, None),
        "selection" => (
            Some(DeliveryGuard::Ownership),
            Some(SnapshotComparison::TextMatchedSelectionDiffers),
        ),
        "text" => (
            Some(DeliveryGuard::Ownership),
            Some(SnapshotComparison::PrefixMismatch),
        ),
        "lostEcho" => (
            Some(DeliveryGuard::Ownership),
            Some(SnapshotComparison::EchoLost),
        ),
        "lagging" => (
            Some(DeliveryGuard::Ownership),
            Some(SnapshotComparison::ShorterPrefix),
        ),
        _ => unreachable!(),
    };
    let posts = if matches!(stop, "lostEcho" | "lagging") {
        2
    } else {
        1
    };
    assert_eq!(
        observation.route,
        Some(if marked { MARKED } else { AMBIGUOUS })
    );
    assert_eq!(observation.method, Some(DeliveryMethod::Terminal));
    assert_eq!(observation.guard, guard);
    assert_eq!(observation.check, guard.map(|_| DeliveryCheck::PreWrite));
    assert_eq!(observation.receipt.state, DeliveryState::PartiallySent);
    assert_eq!(observation.receipt.submitted_operations, posts);
    assert_eq!(observation.receipt.confirmed_operations, 0);
    assert!(observation.receipt.stopped && !delivery.has_pending());
    assert_eq!(
        observation.progress,
        Some(DeliveryProgress {
            expected_utf16: Some(100),
            submitted_utf16: posts * 20,
            confirmed_utf16: None,
            comparison,
            observed_prefix_utf16: (stop == "lagging").then_some(20),
        })
    );
    println!("{stop} {observation:?}");
}

pub(super) fn verify_localized_terminal(label: &str, long: &str) {
    {
        let fixture = Fixture::field(label, "AXTextField", true, false);
        STATE.with_borrow_mut(|s| s.as_mut().unwrap().dom_class = Some("xterm-helper-textarea"));
        let mut delivery = fixture.begin();
        delivery.deliver(long, true);
        for _ in 0..5 {
            delivery.poll();
        }
        check_final(&delivery, MARKED, long, false);
        assert_eq!(fixture.readback().0, long);
        assert_eq!(fixture.readback().1, 5);
        assert_eq!(delivery.receipt().confirmed_operations, 0);
    }
    // Freeze only the AX view at the first chunk. The synthetic receiver
    // continues to append independently of the ownership check.
    let fixture = Fixture::field(label, "AXTextField", true, true);
    let mut delivery = fixture.begin();
    delivery.deliver(long, true);
    delivery.poll();
    STATE.with_borrow_mut(|s| {
        let state = s.as_mut().unwrap();
        state.delayed_echo = Some(Snapshot {
            text: state.text.clone(),
            selection: state.selection,
        });
    });
    delivery.poll();
    let before = fixture.readback();
    assert_eq!(before.0, long.chars().take(40).collect::<String>());
    assert_eq!(before.1, 2);
    delivery.poll();
    check_stop(&delivery, false, "lagging");
    let stopped = delivery.trace_observation();
    let exported = serde_json::to_string(&stopped).unwrap();
    for sentinel in [label, "一丁", "xterm-helper-textarea", ORCA, &before.2] {
        assert!(!exported.contains(sentinel));
    }
    delivery.deliver(long, true);
    delivery.preview("late");
    delivery.poll();
    assert_eq!(delivery.trace_observation(), stopped);
    assert_eq!(fixture.readback(), before);
}

// Hold routing constant for this negative control. A receiver buffer and an
// AX snapshot are different observations, even for the same 100-unit input.
pub(super) fn verify_keyboard_trace(long: &str) {
    use SnapshotComparison::*;
    use std::os::unix::fs::PermissionsExt;
    let scope = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let journal = Journal::for_socket_in(
        &scope.path().join("control.sock"),
        &scope.path().join("diagnostics"),
    );
    // A delayed echo can resolve or be followed by a focus failure. Neither
    // outcome should inherit a timeout or the stale snapshot comparison.
    for recovered in [true, false] {
        let fixture = Fixture::field("PRIVATE_LABEL", "AXTextField", true, false);
        let mut delivery = fixture.begin();
        delivery.deliver(long, true);
        delivery.poll();
        assert_eq!(
            delivery.trace_observation().progress.unwrap().comparison,
            Some(Unchanged)
        );
        if recovered {
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().echo = true);
        } else {
            fixture.change_focus();
        }
        for _ in 0..5 {
            delivery.poll();
        }
        let observed = delivery.trace_observation();
        assert!(!delivery.has_pending());
        assert_eq!(
            observed.guard,
            (!recovered).then_some(DeliveryGuard::FocusElementChanged)
        );
        assert_eq!(
            observed.progress.unwrap().comparison,
            recovered.then_some(Matched)
        );
        assert_eq!(fixture.readback().1, if recovered { 5 } else { 1 });
    }
    let mut unchanged = None;
    for (case, comparison, guard) in [
        ("stale", Some(Unchanged), DeliveryGuard::Readback),
        ("drop", Some(Unchanged), DeliveryGuard::Readback),
        (
            "partial",
            Some(TextAndSelectionChanged),
            DeliveryGuard::Ownership,
        ),
        (
            "selection",
            Some(SelectionChanged),
            DeliveryGuard::Ownership,
        ),
        (
            "caret",
            Some(TextMatchedSelectionDiffers),
            DeliveryGuard::Readback,
        ),
        ("focus", None, DeliveryGuard::FocusElementChanged),
    ] {
        let stale = matches!(case, "stale" | "drop");
        let fixture = Fixture::field("PRIVATE_LABEL", "AXTextField", true, !stale);
        if case == "selection" {
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().text = "PRIVATE_BEFORE".into());
        }
        let mut delivery = fixture.begin();
        delivery.deliver(long, true);
        assert_eq!(
            fixture.readback().0,
            long.chars().take(20).collect::<String>()
                + if case == "selection" {
                    "PRIVATE_BEFORE"
                } else {
                    ""
                }
        );
        STATE.with_borrow_mut(|s| {
            let state = s.as_mut().unwrap();
            match case {
                "drop" => state.text.clear(),
                "partial" => {
                    state.text = long.chars().take(7).collect();
                    state.selection.location = 7;
                }
                "selection" => {
                    state.text = "PRIVATE_BEFORE".into();
                    state.selection.location = 1;
                }
                "caret" => state.selection.location = 0,
                "focus" => state.focus = OTHER_COMPOSER,
                _ => {}
            }
        });
        if guard == DeliveryGuard::Readback {
            delivery.poll();
            assert!(delivery.has_pending());
            // Cross the existing deadline in the test, never in trace collection.
            std::thread::sleep(READBACK_TIMEOUT);
        }
        delivery.poll();
        assert!(!delivery.has_pending());
        let before = fixture.readback();
        let reads = || STATE.with_borrow(|s| s.as_ref().unwrap().body_reads);
        let count = reads();
        let observation = delivery.trace_observation();
        assert_eq!(observation.method, Some(DeliveryMethod::KeyboardFinal));
        assert_eq!(observation.route.unwrap().basis, RouteBasis::WebAncestor);
        assert_eq!(
            observation.progress,
            Some(DeliveryProgress {
                expected_utf16: Some(100),
                submitted_utf16: 20,
                confirmed_utf16: Some(0),
                comparison,
                observed_prefix_utf16: None,
            })
        );
        assert_eq!(observation.check, Some(DeliveryCheck::Readback));
        assert_eq!(observation.guard, Some(guard));
        assert_eq!(observation.receipt.state, DeliveryState::Uncertain);
        assert_eq!(observation.receipt.submitted_operations, 1);
        assert_eq!(observation.receipt.confirmed_operations, 0);
        if stale {
            assert_eq!(observation, *unchanged.get_or_insert(observation));
        }
        let trace = Trace::new(1, Some(journal.clone()));
        let event = Event::Delivery {
            observation,
            settled: true,
            duration_ms: None,
        };
        trace.record(event);
        assert!(!trace.write_failed());
        let report = journal.query(trace.id()).unwrap();
        assert_eq!(report.events[0].evidence, Evidence::Operation(event));
        for value in [
            std::fs::read_to_string(journal.current_path()).unwrap(),
            serde_json::to_string(&report).unwrap(),
        ] {
            for sentinel in ["PRIVATE_", "untouched fixture clipboard", "一丁", ORCA] {
                assert!(!value.contains(sentinel));
            }
        }
        delivery.deliver(long, true);
        delivery.poll();
        assert_eq!(delivery.trace_observation(), observation);
        assert_eq!(reads(), count);
        assert_eq!(fixture.readback(), before);
        println!(
            "{case} {observation:?} synthetic_buffer_utf16={}",
            before.0.encode_utf16().count()
        );
    }
}
