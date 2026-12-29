use super::*;
use crate::trace::{CaptureEvent, CaptureFailure, CaptureStage, Origin, StopSource};
use std::os::unix::fs::{PermissionsExt, symlink};

fn scope() -> (tempfile::TempDir, PathBuf) {
    let base = if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    };
    let dir = tempfile::Builder::new()
        .prefix("vp-trace-")
        .tempdir_in(base)
        .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.path().join("control.sock");
    (dir, socket)
}

fn diagnostics(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("diagnostics")
}

fn trigger(trace: &Trace) {
    trace.trigger(Origin::Shortcut, true);
}

#[test]
fn inherited_descriptors_do_not_extend_a_completed_journal_operation() {
    let (_dir, socket) = scope();
    let journal = Journal::sidecar(&socket, ".update");
    journal.append(1u8).unwrap();
    // A duplicate shares the same open file description as an inherited fd.
    let writer = JournalLock::writer(&journal.lock).unwrap();
    let _writer_copy = writer.0.try_clone().unwrap();
    let read = || journal.rows(|_: &u8| true);
    assert_eq!(read().unwrap_err().exit_code(), 4);
    drop(writer);
    assert_eq!(read().unwrap(), [1]);

    let reader = JournalLock::reader(&journal.lock).unwrap().unwrap();
    let _reader_copy = reader.0.try_clone().unwrap();
    assert_eq!(
        journal.append(2u8).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(reader);
    journal.append(2u8).unwrap();
    assert_eq!(read().unwrap(), [1, 2]);
}

#[test]
fn persisted_capture_and_operation_records_keep_their_original_generation() {
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let journal = Journal::for_socket_in(&socket, &root);
    let first = Trace::new(1, Some(journal.clone()));
    trigger(&first);
    assert!(first.capture(
        first.elapsed_ms(),
        CaptureRecord {
            event: CaptureEvent::Failure,
            origin: Origin::Shortcut,
            stage: CaptureStage::FirstFrame,
            lane_held: true,
            outcome: CaptureFailure::Timeout,
            startup: None,
            system_error: None,
        }
    ));
    let second = Trace::new(2, Some(journal));
    trigger(&second);
    let release = first.clone();
    std::thread::spawn(move || {
        assert!(release.capture(
            release.elapsed_ms(),
            CaptureRecord {
                event: CaptureEvent::Released,
                origin: Origin::Shortcut,
                stage: CaptureStage::Released,
                lane_held: false,
                outcome: CaptureFailure::Timeout,
                startup: None,
                system_error: None,
            }
        ));
    })
    .join()
    .unwrap();
    first.continuing(3).record(Event::CancelRequested);
    let (first, second) = (first.id(), second.id());

    let reopened = Journal::for_socket_in(&socket, &root);
    let report = reopened.query(first).unwrap();
    assert!(report.trigger_retained);
    assert_eq!(
        report
            .events
            .iter()
            .map(|row| row.generation)
            .collect::<Vec<_>>(),
        [1, 1, 1, 3]
    );
    assert!(
        report
            .events
            .windows(2)
            .all(|pair| pair[0].elapsed_ms <= pair[1].elapsed_ms)
    );
    assert!(matches!(
        report.events[2].evidence,
        Evidence::Capture(CaptureRecord {
            event: CaptureEvent::Released,
            ..
        })
    ));
    assert_eq!(reopened.query(second).unwrap().events.len(), 1);
    assert_eq!(
        Journal::for_socket_in(&socket.with_file_name("other.sock"), &root)
            .query(first)
            .unwrap_err()
            .exit_code(),
        6
    );
    assert!(reopened.current_path().starts_with(&root));
    assert_eq!(
        fs::metadata(reopened.current_path()).unwrap().mode() & 0o777,
        0o600
    );
}

#[test]
fn updates_keep_their_ids_under_contention_and_rotate_separately() {
    use crate::trace::update::{CheckResult, Event, Journal, Origin, Trace};
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let audio = super::Journal::for_socket_in(&socket, &root);
    let dictation = super::Trace::new(1, Some(audio.clone()));
    trigger(&dictation);
    let journal = Journal::for_socket_in(&socket, &root);
    let start = |origin| Trace::start(Some(journal.clone()), origin, "1.0.0");
    let first = start(Origin::ManualCheck);
    let second = start(Origin::AutomaticCheck);
    let id = first.id();
    let finish = |trace: &Trace, outcome| {
        trace.record(Event::Checked {
            outcome,
            latest_version: None,
            reason: None,
        });
    };
    std::thread::scope(|s| {
        s.spawn(|| finish(&first, CheckResult::Interrupted));
        finish(&second, CheckResult::LookupFailed);
    });
    for (trace, expected) in [(&first, "interrupted"), (&second, "lookup_failed")] {
        let rows = journal.query(trace.id()).unwrap().events;
        assert_eq!(rows.len(), 2);
        assert_eq!(serde_json::json!(rows[1])["outcome"], expected);
    }
    let lock = open_private(journal.lock_path(), false).unwrap();
    lock.try_lock().unwrap();
    let missing = start(Origin::CliCheck);
    assert!(missing.write_failed());
    assert_eq!(journal.query(id).unwrap_err().exit_code(), 4);
    drop(lock);
    finish(&missing, CheckResult::UpToDate);
    assert!(!journal.query(missing.id()).unwrap().start_retained);
    for _ in 0..1000 {
        assert!(!start(Origin::CliCheck).write_failed());
    }
    let previous = journal.current_path().with_added_extension("previous");
    for path in [journal.current_path(), previous.as_path()] {
        let meta = fs::metadata(path).unwrap();
        assert!(meta.len() <= BATCH_LIMIT);
        assert_eq!(meta.mode() & 0o777, 0o600);
    }
    assert_eq!(journal.query(id).unwrap_err().exit_code(), 6);
    assert!(audio.query(dictation.id()).unwrap().trigger_retained);
}

#[test]
fn legacy_transcription_failure_remains_unknown_and_private_fields_are_not_replayed() {
    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let attempt = Trace::new(1, Some(journal.clone()));
    let mut row = serde_json::json!({
        "schema": 1, "attempt": attempt.id(), "generation": 1,
        "elapsed_ms": 5015, "event": "transcription", "state": "failed",
        "reason": "transcription_failed", "duration_ms": 5015,
        "message": "synthetic-private-url"
    });
    journal.append(&row).unwrap();
    row["failure"] = serde_json::json!({"source": "synthetic-private-url", "stage":"request", "reason":"timeout"});
    journal.append(row).unwrap();
    let report = journal.query(attempt.id()).unwrap();
    assert_eq!(report.events.len(), 1);
    let exported = serde_json::to_value(report).unwrap();
    assert!(exported["events"][0].get("failure").is_none());
    assert_eq!(exported["events"][0]["reason"], "transcription_failed");
    assert!(!exported.to_string().contains("synthetic-private-url"));
}

#[test]
fn text_processing_export_accepts_only_fixed_reasons_and_status() {
    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let attempt = Trace::new(1, Some(journal.clone()));
    let mut row = serde_json::json!({
        "schema": 1, "attempt": attempt.id(), "generation": 1, "elapsed_ms": 4,
        "event": "text_processing_failed", "reason": "http", "http_status": 503,
        "response": "synthetic-private", "url": "synthetic-private", "key": "synthetic-private"
    });
    journal.append(&row).unwrap();
    row["reason"] = serde_json::json!("synthetic-private");
    journal.append(row).unwrap();
    let export = serde_json::to_value(journal.query(attempt.id()).unwrap()).unwrap();
    assert_eq!(export["events"].as_array().unwrap().len(), 1);
    assert_eq!(export["events"][0]["http_status"], 503);
    assert!(!export.to_string().contains("synthetic-private"));
}

#[test]
fn stop_and_overlay_diagnostics_preserve_schema_one_and_operation_history() {
    use crate::trace::{Outcome, OverlayHideReason};
    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let attempt = Trace::new(1, Some(journal.clone()));
    trigger(&attempt);
    let row = |source| {
        let mut value = serde_json::json!({
            "schema": 1, "attempt": attempt.id(), "generation": 1,
            "event": "stop_requested", "elapsed_ms": 1
        });
        if let Some(source) = source {
            value["source"] = serde_json::json!(source);
        }
        value
    };
    journal.append(row(None)).unwrap();
    journal.append(row(Some("future_source"))).unwrap();
    attempt.record(Event::StopRequested {
        source: StopSource::Menu,
    });
    attempt.record(Event::CaptureSealed {
        outcome: Outcome::Completed,
        summary: None,
        first_frame_ms: None,
    });
    attempt.record(Event::OverlayHidden {
        reason: OverlayHideReason::FocusGuard,
        recording: false,
    });
    let rows = journal.query(attempt.id()).unwrap().events;
    assert_eq!(rows.len(), 6);
    for (row, source) in
        rows[1..4]
            .iter()
            .zip([StopSource::Unknown, StopSource::Unknown, StopSource::Menu])
    {
        assert_eq!(row.schema, 1);
        assert_eq!(
            row.evidence,
            Evidence::Operation(Event::StopRequested { source })
        );
    }
    assert_eq!(serde_json::json!(rows[5])["reason"], "focus_guard");
    assert_eq!(
        crate::trace::history::dictation(&rows)[0].stage,
        "capture_sealed"
    );
}

#[test]
fn rotates_with_a_fixed_byte_bound_and_preserves_the_previous_batch() {
    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let first = Trace::new(1, Some(journal.clone()));
    trigger(&first);
    let traffic = Trace::new(2, Some(journal.clone()));
    for _ in 0..(DICTATION_BATCH_LIMIT / 100) {
        if journal.previous.exists() {
            break;
        }
        traffic.record(Event::StopRequested {
            source: StopSource::Unknown,
        });
        assert!(!traffic.write_failed());
    }
    assert!(journal.query(first.id()).unwrap().trigger_retained);
    let first_batch = fs::metadata(&journal.previous).unwrap().len();
    assert!(first_batch > BATCH_LIMIT);
    let reopened = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let retained = reopened.query(traffic.id()).unwrap().events;
    assert_eq!(retained.len(), journal.records().unwrap().len() - 1);
    assert!(retained.len() > 1000);
    for _ in 0..(DICTATION_BATCH_LIMIT / 100) {
        traffic.record(Event::StopRequested {
            source: StopSource::Unknown,
        });
    }
    assert!(fs::metadata(journal.current_path()).unwrap().len() <= DICTATION_BATCH_LIMIT);
    assert!(fs::metadata(&journal.previous).unwrap().len() <= DICTATION_BATCH_LIMIT);
    assert_eq!(journal.query(first.id()).unwrap_err().exit_code(), 6);
    assert!(!journal.query(traffic.id()).unwrap().trigger_retained);
}

#[test]
fn lock_contention_and_unsafe_files_fail_without_destroying_evidence() {
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let journal = Journal::for_socket_in(&socket, &root);
    let first = Trace::new(1, Some(journal.clone()));
    trigger(&first);
    let lock = open_private(&journal.lock, true).unwrap();
    lock.try_lock().unwrap();
    let other = first.clone();
    std::thread::spawn(move || {
        other.record(Event::StopRequested {
            source: StopSource::Unknown,
        })
    })
    .join()
    .unwrap();
    assert!(first.write_failed());
    assert_eq!(journal.query(first.id()).unwrap_err().exit_code(), 4);
    drop(lock);
    assert_eq!(journal.query(first.id()).unwrap().events.len(), 1);

    let outside = dir.path().join("unrelated");
    fs::write(&outside, "keep").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    let socket = dir.path().join("symlink.sock");
    let journal = Journal::for_socket_in(&socket, &root);
    fs::create_dir_all(journal.current_path().parent().unwrap()).unwrap();
    fs::set_permissions(
        journal.current_path().parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    symlink(&outside, journal.current_path()).unwrap();
    let trace = Trace::new(1, Some(journal.clone()));
    trigger(&trace);
    assert!(trace.write_failed());
    assert_eq!(
        journal.query(trace.id()).unwrap_err().error.unwrap().code,
        "trace_unavailable"
    );
    let hard_link = Journal::for_socket_in(&dir.path().join("linked.sock"), &root);
    fs::create_dir_all(hard_link.current_path().parent().unwrap()).unwrap();
    fs::set_permissions(
        hard_link.current_path().parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::hard_link(&outside, hard_link.current_path()).unwrap();
    let trace = Trace::new(2, Some(hard_link));
    trigger(&trace);
    assert!(trace.write_failed());
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep");

    let parent = journal.current_path().parent().unwrap().to_path_buf();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        journal.query(trace.id()).unwrap_err().error.unwrap().code,
        "trace_unavailable"
    );
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn sanitizes_legacy_rows_and_recovers_after_a_torn_append() {
    let (dir, socket) = scope();
    let journal = Journal::for_socket_in(&socket, &diagnostics(&dir));
    let trace = Trace::new(1, Some(journal.clone()));
    let row = serde_json::json!({
        "schema": 1, "event": "failure", "attempt": trace.id(), "generation": 1,
        "origin": "shortcut", "stage": "first_frame", "elapsed_ms": 100,
        "lane_held": true, "outcome": "timeout", "text": "SYNTHETIC_PRIVATE_VALUE"
    });
    let parent = journal.current_path().parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    let mut file = open_private(journal.current_path(), true).unwrap();
    writeln!(file, "{row}").unwrap();
    file.write_all(b"{\"torn\":").unwrap();
    drop(file);
    assert_eq!(journal.query(trace.id()).unwrap().events.len(), 1);
    trace.record(Event::CancelRequested);
    let report = journal.query(trace.id()).unwrap();
    assert_eq!(report.events.len(), 2);
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("SYNTHETIC_PRIVATE_VALUE")
    );
}

#[test]
fn persistent_journal_reads_legacy_sidecar_rows_but_writes_only_to_app_data() {
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let journal = Journal::for_socket_in(&socket, &root);
    let legacy_trace = Trace::new(1, Some(journal.clone()));
    let legacy = socket.with_file_name("control.sock.audio-capture.jsonl");
    let row = serde_json::json!({
        "schema": 1, "event": "failure", "attempt": legacy_trace.id(), "generation": 1,
        "origin": "shortcut", "stage": "first_frame", "elapsed_ms": 100,
        "lane_held": true, "outcome": "timeout"
    });
    fs::write(&legacy, format!("{row}\n")).unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(journal.query(legacy_trace.id()).unwrap().events.len(), 1);

    let current = Trace::new(2, Some(journal.clone()));
    current.record(Event::CancelRequested);
    assert!(journal.current_path().starts_with(&root));
    assert_eq!(fs::read_to_string(&legacy).unwrap().lines().count(), 1);
    assert_eq!(journal.query(current.id()).unwrap().events.len(), 1);
    // A persistent journal with other rows still merges the legacy history.
    assert_eq!(journal.query(legacy_trace.id()).unwrap().events.len(), 1);
    let records = journal.records().unwrap();
    assert_eq!(
        records
            .iter()
            .map(|record| record.attempt)
            .collect::<Vec<_>>(),
        [legacy_trace.id(), current.id()]
    );
}

#[test]
fn dictation_query_and_records_merge_legacy_and_persistent_events_in_order() {
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let journal = Journal::for_socket_in(&socket, &root);
    let trace = Trace::new(1, Some(journal.clone()));
    let id = trace.id();
    let legacy = socket.with_file_name("control.sock.audio-capture.jsonl");
    let rows = [
        serde_json::json!({
            "schema": 1, "event": "failure", "attempt": id, "generation": 1,
            "origin": "shortcut", "stage": "first_frame", "elapsed_ms": 100,
            "lane_held": true, "outcome": "timeout"
        }),
        serde_json::json!({
            "schema": 1, "attempt": id, "generation": 1, "elapsed_ms": 101,
            "event": "triggered", "origin": "shortcut", "automatic": true,
            "unix_ms": 1_700_000_000_000u64
        }),
    ];
    let contents = rows
        .iter()
        .map(|row| row.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&legacy, contents).unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    trace.record(Event::CancelRequested);
    let report = journal.query(id).unwrap();
    assert!(report.trigger_retained);
    assert_eq!(report.events.len(), 3);
    assert!(matches!(
        report.events[0].evidence,
        Evidence::Capture(CaptureRecord {
            event: CaptureEvent::Failure,
            ..
        })
    ));
    assert!(matches!(
        report.events[1].evidence,
        Evidence::Operation(Event::Triggered { .. })
    ));
    assert!(matches!(
        report.events[2].evidence,
        Evidence::Operation(Event::CancelRequested)
    ));
    assert_eq!(journal.records().unwrap().len(), 3);
}

#[test]
fn version_is_captured_at_write_time_and_old_rows_stay_unknown() {
    let (dir, socket) = scope();
    let root = diagnostics(&dir);
    let journal = Journal::for_socket_in(&socket, &root).with_app_build(Some(73));
    let trace = Trace::new(1, Some(journal.clone()));
    let mut old = serde_json::json!({
        "schema": 1, "attempt": trace.id(), "generation": 1,
        "elapsed_ms": 0, "event": "cancel_requested"
    });
    journal.append(&old).unwrap();
    old["app_version"] = "private text".into();
    journal.append(&old).unwrap();
    trigger(&trace);
    let report = Journal::for_socket_in(&socket, &root)
        .query(trace.id())
        .unwrap();
    let rows = serde_json::json!(report.events);
    assert_eq!(report.events.len(), 2);
    assert!(rows[0].get("app_version").is_none());
    assert!(rows[0].get("app_build").is_none());
    assert_eq!(rows[1]["app_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(rows[1]["app_build"], 73);
    assert!(!rows.to_string().contains("private text"));
}
