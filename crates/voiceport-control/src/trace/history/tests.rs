use super::*;
use crate::trace::{
    DeliveryMethod, DeliveryObservation, DeliveryReceipt, DeliveryRoute, DeliveryTarget, Origin,
    RouteBasis, Trace, update,
};
use std::{fs, os::unix::fs::PermissionsExt};

fn scope() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = dir.path().join("control.sock");
    (dir, socket)
}

#[test]
fn dictation_history_keeps_latest_stage_and_fixed_reason() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::new(1, Some(journal.clone()));
    trace.trigger(Origin::Shortcut, true);
    trace.record(Event::CaptureStarted);
    trace.record(Event::Transcription {
        state: TranscriptionState::Completed,
        reason: None,
        duration_ms: Some(12),
    });
    trace.record(Event::ResultReady {
        kind: ResultKind::Final,
    });
    trace.record(Event::DeliveryStarted);
    trace.record(Event::Delivery {
        observation: DeliveryObservation {
            receipt: DeliveryReceipt {
                state: DeliveryState::Uncertain,
                submitted_operations: 2,
                confirmed_operations: 1,
                stopped: true,
            },
            method: Some(DeliveryMethod::KeyboardFinal),
            guard: Some(DeliveryGuard::Readback),
            check: Some(DeliveryCheck::Readback),
            route: Some(DeliveryRoute {
                target: DeliveryTarget::WebEditor,
                basis: RouteBasis::WebAncestor,
            }),
            progress: None,
        },
        settled: true,
        duration_ms: Some(51),
    });
    trace.record(Event::Copied {
        kind: CopyKind::Final,
        outcome: Outcome::Completed,
    });
    let entries = dictation(&journal.records().unwrap());
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.trace_id, trace.id());
    assert_eq!(entry.kind, "dictation");
    assert!(entry.started_unix_ms.is_some());
    assert_eq!(entry.stage, "copied");
    assert_eq!(entry.outcome, "completed");
    assert_eq!(entry.reason, Some("final"));
    assert_eq!(entry.target, Some("web_editor"));
    assert!(!entry.failed);
}

#[test]
fn dictation_history_marks_capture_failure_and_delivery_guard() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::new(1, Some(journal.clone()));
    trace.record(Event::Triggered {
        origin: Origin::Shortcut,
        automatic: true,
        unix_ms: Some(1_700_000_000_000),
    });
    trace.capture(
        5,
        crate::trace::CaptureRecord {
            event: CaptureEvent::Failure,
            origin: Origin::Shortcut,
            stage: CaptureStage::InputNode,
            lane_held: true,
            outcome: CaptureFailure::Timeout,
            system_error: None,
        },
    );
    let entries = dictation(&journal.records().unwrap());
    assert_eq!(entries[0].stage, "capture_failure");
    assert_eq!(entries[0].outcome, "timeout");
    assert_eq!(entries[0].reason, Some("input_node"));
    assert!(entries[0].failed);
    assert_eq!(entries[0].started_unix_ms, Some(1_700_000_000_000));
}

#[test]
fn update_history_exposes_lookup_reason_and_route() {
    let (dir, socket) = scope();
    let journal = update::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let check = update::Trace::start(Some(journal.clone()), update::Origin::ManualCheck, "1.0.0");
    check.record(update::Event::Checked {
        outcome: CheckResult::LookupFailed,
        latest_version: None,
        reason: Some(LookupFailure::Network),
    });
    let download = update::Trace::download(
        Some(journal.clone()),
        "1.0.0",
        "1.1.0",
        Some(check.id()),
        None,
    );
    download.record(update::Event::Transfer {
        attempt: 1,
        route: DownloadRoute::Release,
        stage: TransferStage::AttemptFinished,
        outcome: Some(TransferOutcome::TimedOut),
        received: 0,
        total: Some(100),
        last_progress_ms: None,
        idle_ms: Some(6000),
    });
    let entries = update(&journal.records().unwrap());
    assert_eq!(entries.len(), 2);
    let check_entry = entries.iter().find(|e| e.trace_id == check.id()).unwrap();
    assert_eq!(check_entry.operation, "check");
    assert_eq!(check_entry.stage, "checked");
    assert_eq!(check_entry.outcome, "lookup_failed");
    assert_eq!(check_entry.reason, Some("network"));
    assert!(check_entry.failed);
    assert!(check_entry.started_unix_ms.is_some());
    let download_entry = entries
        .iter()
        .find(|e| e.trace_id == download.id())
        .unwrap();
    assert_eq!(download_entry.operation, "download");
    assert_eq!(download_entry.stage, "transfer");
    assert_eq!(download_entry.outcome, "timed_out");
    assert_eq!(download_entry.reason, Some("attempt_finished"));
    assert_eq!(download_entry.target, Some("release"));
    assert!(download_entry.failed);
}
