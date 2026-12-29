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
fn dictation_history_keeps_settled_delivery_failure_after_copy() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::new(1, Some(journal.clone()));
    trace.trigger(Origin::Shortcut, true);
    trace.record(Event::CaptureStarted);
    trace.record(Event::Transcription {
        state: TranscriptionState::Completed,
        reason: None,
        failure: None,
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
    assert_eq!(entry.stage, "delivery");
    assert_eq!(entry.outcome, "uncertain");
    assert_eq!(entry.reason, Some("readback"));
    assert_eq!(entry.target, Some("web_editor"));
    assert!(entry.failed);
    assert_eq!(entry.copy, Some((CopyKind::Final, Outcome::Completed)));
    let events = journal.query(trace.id()).unwrap().events;
    assert!(matches!(
        events[5].evidence,
        Evidence::Operation(Event::Delivery {
            observation: DeliveryObservation {
                receipt: DeliveryReceipt {
                    submitted_operations: 2,
                    confirmed_operations: 1,
                    ..
                },
                ..
            },
            settled: true,
            ..
        })
    ));
    assert!(matches!(
        events[6].evidence,
        Evidence::Operation(Event::Copied {
            kind: CopyKind::Final,
            outcome: Outcome::Completed
        })
    ));
}

#[test]
fn copied_delivery_summary_tracks_the_current_generation() {
    for (state, submitted, confirmed, stopped, outcome, failed) in [
        (
            DeliveryState::PartiallySent,
            1,
            1,
            true,
            "partially_sent",
            true,
        ),
        (DeliveryState::NotSent, 0, 0, true, "stopped", true),
        (DeliveryState::Confirmed, 1, 1, false, "completed", false),
        (DeliveryState::Submitted, 1, 0, false, "completed", false),
        (DeliveryState::NotSent, 0, 0, false, "completed", false),
    ] {
        let (dir, socket) = scope();
        let journal =
            crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
        let trace = Trace::new(1, Some(journal.clone()));
        trace.trigger(Origin::Shortcut, true);
        trace.record(Event::Delivery {
            observation: DeliveryObservation {
                receipt: DeliveryReceipt {
                    state,
                    submitted_operations: submitted,
                    confirmed_operations: confirmed,
                    stopped,
                },
                method: Some(DeliveryMethod::KeyboardFinal),
                route: None,
                progress: None,
                guard: failed.then_some(DeliveryGuard::FocusElementChanged),
                check: None,
            },
            settled: true,
            duration_ms: None,
        });
        let copy = Event::Copied {
            kind: CopyKind::Final,
            outcome: Outcome::Completed,
        };
        let failed_copy = Event::Copied {
            kind: CopyKind::Final,
            outcome: Outcome::Failed,
        };
        trace.record(failed_copy);
        let rows = dictation(&journal.records().unwrap());
        assert!(rows[0].failed);
        assert_eq!(rows[0].copy, Some((CopyKind::Final, Outcome::Failed)));
        assert_eq!(rows[0].stage, if failed { "delivery" } else { "copied" });
        trace.record(copy);
        let rows = dictation(&journal.records().unwrap());
        let entry = &rows[0];
        assert_eq!(entry.failed, failed);
        assert_eq!(entry.stage, if failed { "delivery" } else { "copied" });
        assert_eq!(entry.outcome, outcome);
        assert_eq!(
            entry.reason,
            Some(if failed {
                "focus_element_changed"
            } else {
                "final"
            })
        );
        assert_eq!(entry.copy, Some((CopyKind::Final, Outcome::Completed)));

        let retry = trace.continuing(2);
        retry.record(Event::RetryRequested { incomplete: false });
        retry.record(Event::ResultReady {
            kind: ResultKind::Retry,
        });
        trace.record(failed_copy);
        trace.record(copy);
        let rows = dictation(&journal.records().unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].stage, "result_ready");
        assert_eq!(rows[0].copy, None);
        assert_eq!(rows[0].reason, None);
        assert_eq!(rows[0].started_unix_ms, entry.started_unix_ms);
        assert!(!rows[0].failed);
        retry.record(copy);
        assert_eq!(dictation(&journal.records().unwrap())[0].stage, "copied");
    }
}

#[test]
fn text_processing_failure_and_copy_retries_stay_in_their_generation() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let first = Trace::new(1, Some(journal.clone()));
    first.trigger(Origin::Shortcut, false);
    first.record(Event::TextProcessingFailed {
        failure: TextProcessingFailure::Http { http_status: 503 },
    });
    let retry = first.continuing(2);
    retry.record(Event::RetryRequested { incomplete: false });
    retry.record(Event::ResultReady {
        kind: ResultKind::Retry,
    });
    for outcome in [Outcome::Failed, Outcome::Completed] {
        first.record(Event::Copied {
            kind: CopyKind::Final,
            outcome,
        });
    }
    let rows = dictation(&journal.records().unwrap());
    assert_eq!(rows[0].stage, "result_ready");
    assert!(!rows[0].failed);
    assert_eq!(rows[0].copy, None);
    assert_eq!(rows[0].text_processing_http_status, None);
    assert_eq!(rows[0].reason, None);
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
            startup: None,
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
fn opening_failure_survives_sealing_and_either_release_order() {
    for release_first in [true, false] {
        let (dir, socket) = scope();
        let journal =
            crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
        let trace = Trace::new(1, Some(journal.clone()));
        trace.trigger(Origin::Shortcut, true);
        let fault = crate::trace::CaptureRecord {
            event: CaptureEvent::Failure,
            origin: Origin::Shortcut,
            stage: CaptureStage::InputNode,
            lane_held: true,
            outcome: CaptureFailure::Timeout,
            startup: None,
            system_error: None,
        };
        trace.capture(5, fault);
        let release = || {
            trace.capture(
                25,
                crate::trace::CaptureRecord {
                    event: CaptureEvent::Released,
                    stage: CaptureStage::Released,
                    lane_held: false,
                    ..fault
                },
            );
        };
        if release_first {
            release();
        }
        trace.record(Event::Transcription {
            state: TranscriptionState::NotStarted,
            reason: Some(DictationBlockReason::CaptureFailed),
            failure: None,
            duration_ms: None,
        });
        trace.record(Event::CaptureSealed {
            outcome: Outcome::Failed,
            summary: None,
            first_frame_ms: None,
        });
        if !release_first {
            release();
        }
        let records = journal.records().unwrap();
        let entries = dictation(&records);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].failed);
        assert_eq!(entries[0].stage, "capture_failure");
        assert_eq!(entries[0].outcome, "timeout");
        assert_eq!(entries[0].reason, Some("input_node"));
        let sealed = dictation(&records[records.len() - if release_first { 1 } else { 2 }..]);
        assert_eq!(sealed[0].stage, "capture_sealed");
        assert!(sealed[0].failed);
    }
}

fn connection_retry() -> Event {
    use crate::trace::{
        TranscriptionFailure, TranscriptionReason, TranscriptionSource, TranscriptionStage,
    };
    Event::ConnectionRetry {
        failure: TranscriptionFailure {
            source: TranscriptionSource::Chatgpt,
            stage: TranscriptionStage::Connect,
            reason: TranscriptionReason::Timeout,
            http_status: None,
        },
        duration_ms: Some(15_003),
    }
}

#[test]
fn connection_retry_survives_reopening_without_a_second_result() {
    use crate::trace::{Evidence, Journal};
    let (dir, socket) = scope();
    let root = dir.path().join("diagnostics");
    let trace = Trace::new(7, Some(Journal::for_socket_in(&socket, &root)));
    trace.trigger(Origin::Window, false);
    let retry = connection_retry();
    trace.record(retry);
    let rows = dictation(&Journal::for_socket_in(&socket, &root).records().unwrap());
    assert_eq!(rows[0].stage, "connection_retry");
    assert_eq!(rows[0].outcome, "retrying");
    trace.record(Event::Transcription {
        state: TranscriptionState::Completed,
        reason: None,
        failure: None,
        duration_ms: Some(16_000),
    });
    let id = trace.id();
    drop(trace);
    let records = Journal::for_socket_in(&socket, &root).records().unwrap();
    assert!(
        records
            .iter()
            .all(|record| record.attempt == id && record.generation == 7)
    );
    assert_eq!(records[1].evidence, Evidence::Operation(retry));
    let entries = dictation(&records);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].outcome, "completed");
    assert!(!entries[0].failed);
}

#[test]
fn late_connection_retry_preserves_cancellation_but_allows_manual_retry() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::new(7, Some(journal.clone()));
    trace.trigger(Origin::Window, false);
    trace.record(Event::TranscriptionStarted);
    trace.record(Event::CancelRequested);
    trace.record(Event::Transcription {
        state: TranscriptionState::Cancelled,
        reason: Some(DictationBlockReason::Cancelled),
        failure: None,
        duration_ms: None,
    });
    let stopped = Event::Delivery {
        observation: DeliveryObservation {
            receipt: DeliveryReceipt {
                state: DeliveryState::NotSent,
                submitted_operations: 0,
                confirmed_operations: 0,
                stopped: true,
            },
            method: None,
            guard: None,
            check: None,
            route: None,
            progress: None,
        },
        settled: true,
        duration_ms: None,
    };
    trace.record(stopped);
    trace.record(connection_retry());
    let records = journal.records().unwrap();
    assert!(
        records
            .iter()
            .all(|r| r.attempt == trace.id() && r.generation == 7)
    );
    assert_eq!(records[4].evidence, Evidence::Operation(stopped));
    assert_eq!(records[5].evidence, Evidence::Operation(connection_retry()));
    // Older journals may have no delivery observation between cancellation and retry.
    let mut without_delivery = records.clone();
    without_delivery.remove(4);
    let cancelled = &dictation(&without_delivery)[0];
    assert_eq!(cancelled.stage, "transcription");
    assert_eq!(cancelled.outcome, "cancelled");
    assert_eq!(cancelled.reason, Some("cancelled"));
    assert!(!cancelled.failed);
    let entry = &dictation(&records)[0];
    assert_eq!(entry.stage, "delivery");
    assert_eq!(entry.outcome, "stopped");
    assert!(entry.failed);
    trace.record(Event::Copied {
        kind: CopyKind::Final,
        outcome: Outcome::Completed,
    });
    let copied = &dictation(&journal.records().unwrap())[0];
    assert_eq!(copied.outcome, "stopped");
    assert!(copied.failed);
    assert_eq!(copied.copy, Some((CopyKind::Final, Outcome::Completed)));

    trace
        .continuing(8)
        .record(Event::RetryRequested { incomplete: false });
    trace.record(connection_retry());
    let entries = dictation(&journal.records().unwrap());
    assert_eq!(entries[0].stage, "retry_requested");
    assert_eq!(entries[0].outcome, "retrying");
    assert!(!entries[0].failed);
    assert_eq!(entries[0].copy, None);
}

#[test]
fn capture_release_preserves_the_preceding_failure() {
    let (dir, socket) = scope();
    let journal = crate::trace::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::new(1, Some(journal.clone()));
    trace.trigger(Origin::Shortcut, true);
    trace.capture(
        5,
        crate::trace::CaptureRecord {
            event: CaptureEvent::Failure,
            origin: Origin::Shortcut,
            stage: CaptureStage::FirstFrame,
            lane_held: true,
            outcome: CaptureFailure::Timeout,
            startup: None,
            system_error: None,
        },
    );
    trace.capture(
        25,
        crate::trace::CaptureRecord {
            event: CaptureEvent::Released,
            origin: Origin::Shortcut,
            stage: CaptureStage::Released,
            lane_held: false,
            outcome: CaptureFailure::Timeout,
            startup: None,
            system_error: None,
        },
    );
    let entries = dictation(&journal.records().unwrap());
    assert_eq!(entries.len(), 1);
    assert!(entries[0].failed);
    assert_eq!(entries[0].stage, "capture_failure");
    assert_eq!(entries[0].outcome, "timeout");
    assert_eq!(entries[0].reason, Some("first_frame"));
    assert_eq!(entries[0].elapsed_ms, 25);
}

#[test]
fn successful_release_or_transfer_keeps_no_stale_failure_reason() {
    let (dir, socket) = scope();
    let root = dir.path().join("diagnostics");
    let journal = crate::trace::Journal::for_socket_in(&socket, &root);
    let trace = Trace::new(1, Some(journal.clone()));
    trace.trigger(Origin::Shortcut, true);
    trace.capture(
        5,
        crate::trace::CaptureRecord {
            event: CaptureEvent::Released,
            origin: Origin::Shortcut,
            stage: CaptureStage::Released,
            lane_held: false,
            outcome: CaptureFailure::Timeout,
            startup: None,
            system_error: None,
        },
    );
    let entries = dictation(&journal.records().unwrap());
    assert_eq!(entries[0].stage, "capture_released");
    assert_eq!(entries[0].outcome, "released");
    assert!(!entries[0].failed);
    assert_eq!(entries[0].reason, None);

    let update_journal = update::Journal::for_socket_in(&socket, &root);
    let download =
        update::Trace::download(Some(update_journal.clone()), "1.0.0", "1.1.0", None, None);
    download.record(update::Event::Transfer {
        attempt: 1,
        route: DownloadRoute::Release,
        stage: TransferStage::AttemptFinished,
        outcome: Some(TransferOutcome::Received),
        received: 100,
        total: Some(100),
        last_progress_ms: Some(0),
        idle_ms: None,
    });
    download.record(update::Event::Ready);
    let entries = update(&update_journal.records().unwrap());
    let entry = entries
        .iter()
        .find(|entry| entry.trace_id == download.id())
        .unwrap();
    assert_eq!(entry.stage, "ready");
    assert_eq!(entry.outcome, "ready");
    assert!(!entry.failed);
    assert_eq!(entry.reason, None);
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
    assert_eq!(download_entry.reason, None);
    assert_eq!(download_entry.target, Some("release"));
    assert!(download_entry.failed);
}

#[test]
fn batch_history_does_not_attribute_failure_to_the_last_probe_route() {
    use crate::trace::operations::{Counts, Journal, Operation, Outcome, Reason, Trace};

    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let trace = Trace::start(Some(journal.clone()), Operation::SourceTest, None, Some(2));
    for event in [
        serde_json::json!({"event":"probe", "route":"plugin_http", "outcome":"failed", "reason":"probe_failed"}),
        serde_json::json!({"event":"probe", "route":"local_source", "outcome":"completed"}),
    ] {
        trace.record(serde_json::from_value(event).unwrap());
    }
    trace.finished(
        Outcome::Failed,
        None,
        Some(Reason::ProbeFailed),
        Some(Counts {
            total: 2,
            passed: 1,
            failed: 1,
            ..Counts::default()
        }),
    );
    let report = journal.query(trace.id()).unwrap();
    assert_eq!(report.events.len(), 4);
    for records in [&report.events[..], &report.events[2..]] {
        let entries = operations(records);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].failed);
        assert_eq!(entries[0].reason, Some("probe_failed"));
        assert_eq!(entries[0].target, None);
    }
}

#[test]
fn operations_history_aggregates_fixed_stage_reason_and_route() {
    let (dir, socket) = scope();
    let journal =
        crate::trace::operations::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    use crate::trace::operations::{
        CopyRoute, Counts, Event as OperationEvent, Operation, Outcome as OperationOutcome,
        Reason as OperationReason, Route, Stage,
    };
    let file = crate::trace::operations::Trace::start(
        Some(journal.clone()),
        Operation::FileTranscription,
        Some(Route::OnDevice),
        Some(2),
    );
    file.stage(Stage::Working, None, None);
    file.exported(
        true,
        OperationOutcome::Failed,
        Some(OperationReason::ExportError),
    );
    file.finished(
        OperationOutcome::Completed,
        None,
        None,
        Some(Counts {
            total: 2,
            passed: 1,
            failed: 1,
            ..Counts::default()
        }),
    );
    let copy = crate::trace::operations::Trace::copy(
        Some(journal.clone()),
        CopyRoute::DictationPage,
        Some(file.id()),
    );
    let probe = crate::trace::operations::Trace::start(
        Some(journal.clone()),
        Operation::SourceTest,
        None,
        Some(1),
    );
    probe.record(OperationEvent::Probe {
        probe_index: None,
        route: Route::PluginHttp,
        outcome: OperationOutcome::TimedOut,
        reason: Some(OperationReason::ProbeFailed),
        failure: None,
    });
    probe.finished(
        OperationOutcome::TimedOut,
        Some(Stage::Probing),
        Some(OperationReason::Timeout),
        Some(Counts {
            total: 1,
            timed_out: 1,
            ..Counts::default()
        }),
    );
    let entries = operations(&journal.records().unwrap());
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].trace_id, probe.id());
    let file_entry = entries.iter().find(|e| e.trace_id == file.id()).unwrap();
    assert_eq!(file_entry.kind, "operations");
    assert_eq!(file_entry.operation, "file_transcription");
    assert!(file_entry.started_unix_ms.is_some());
    assert_eq!(file_entry.stage, "finished");
    assert_eq!(file_entry.outcome, "completed");
    assert!(!file_entry.failed);
    assert_eq!(file_entry.reason, None);
    assert_eq!(file_entry.target, Some("on_device"));
    let copy_entry = entries.iter().find(|e| e.trace_id == copy.id()).unwrap();
    assert_eq!(copy_entry.operation, "manual_copy");
    assert_eq!(copy_entry.stage, "copied");
    assert_eq!(copy_entry.outcome, "completed");
    assert_eq!(copy_entry.target, Some("dictation_page"));
    assert!(!copy_entry.failed);
    let probe_entry = entries.iter().find(|e| e.trace_id == probe.id()).unwrap();
    assert_eq!(probe_entry.operation, "source_test");
    assert_eq!(probe_entry.stage, "probing");
    assert_eq!(probe_entry.outcome, "timed_out");
    assert_eq!(probe_entry.reason, Some("timeout"));
    assert_eq!(probe_entry.target, Some("plugin_http"));
    assert!(probe_entry.failed);
}

#[test]
fn failed_file_keeps_its_cause_after_export_without_a_transcript() {
    use crate::trace::operations::{Operation, Outcome, Reason, Stage, Trace};

    let (dir, socket) = scope();
    let journal =
        crate::trace::operations::Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let file = Trace::start(
        Some(journal.clone()),
        Operation::FileTranscription,
        None,
        None,
    );
    file.finished(
        Outcome::Failed,
        Some(Stage::CheckingInput),
        Some(Reason::InvalidAudio),
        None,
    );
    file.exported(false, Outcome::Failed, Some(Reason::InvalidState));
    file.exported(false, Outcome::Failed, Some(Reason::InvalidState));
    let records = journal.records().unwrap();
    let entry = &operations(&records)[0];
    assert!(entry.failed);
    assert_eq!(entry.stage, "checking_input");
    assert_eq!(entry.reason, Some("invalid_audio"));
    assert_eq!(entry.elapsed_ms, records.last().unwrap().elapsed_ms);

    let export_only = &operations(&records[records.len() - 1..])[0];
    assert_eq!(export_only.stage, "exported");
    assert_eq!(export_only.reason, Some("invalid_state"));

    let ready = Trace::start(
        Some(journal.clone()),
        Operation::FileTranscription,
        None,
        None,
    );
    ready.finished(Outcome::Completed, None, None, None);
    ready.exported(false, Outcome::Failed, Some(Reason::ExportError));
    let entry = &operations(&journal.records().unwrap())[0];
    assert_eq!(entry.trace_id, ready.id());
    assert!(entry.failed);
    assert_eq!(entry.stage, "exported");
    assert_eq!(entry.reason, Some("export_error"));
}
