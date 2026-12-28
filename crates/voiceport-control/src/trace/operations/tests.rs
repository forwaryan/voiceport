use super::*;
use std::fs;

fn journal(root: &Path) -> Journal {
    let socket = root.join("ipc/control.sock");
    Journal::for_socket_in(&socket, &root.join("diagnostics"))
}

#[test]
fn finished_without_failure_evidence_round_trips() {
    let old = serde_json::json!({
        "event": "finished",
        "outcome": "failed",
        "reason": "transcription_error"
    });
    let event: Event = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(event).unwrap(), old);
}

#[test]
fn records_fixed_operation_events_without_content_and_reads_legacy_sidecar() {
    let scope = tempfile::Builder::new()
        .prefix("vp-op-trace-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let journal = journal(root);
    let trace = Trace::start(
        Some(journal.clone()),
        Operation::FileTranscription,
        Some(Route::OnDevice),
        Some(1),
    );
    trace.stage(Stage::Working, None, None);
    trace.exported(false, Outcome::Failed, Some(Reason::ExportError));
    trace.finished(Outcome::Failed, None, Some(Reason::FileChanged), None);
    assert!(!trace.write_failed());
    let id = trace.id();
    let report = journal.query(id).unwrap();
    let events: Vec<_> = report
        .events
        .iter()
        .map(|row| (row.operation, &row.event))
        .collect();
    assert_eq!(report.trace_id, id);
    assert!(report.start_retained);
    assert!(matches!(
        events[0].1,
        Event::Started {
            route: Some(Route::OnDevice),
            count: Some(1),
            ..
        }
    ));
    assert!(matches!(
        events[1].1,
        Event::Stage {
            stage: Stage::Working,
            ..
        }
    ));
    assert!(matches!(
        events[2].1,
        Event::Export {
            batch: false,
            outcome: Outcome::Failed,
            reason: Some(Reason::ExportError)
        }
    ));
    assert!(matches!(
        events[3].1,
        Event::Finished {
            outcome: Outcome::Failed,
            reason: Some(Reason::FileChanged),
            ..
        }
    ));
    let saved = fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("PRIVATE"));
    let mut row: serde_json::Value = serde_json::from_str(saved.lines().last().unwrap()).unwrap();
    row["transcript"] = "PRIVATE transcript".into();
    row["text"] = "PRIVATE text".into();
    fs::write(
        journal.current_path(),
        format!("{saved}{row}\n{{\"schema\":1,\"trace_id\":\"{id}\",\"operation\":\"file_transcription\",\"elapsed_ms\":1,\"event\":\"broken\"}}\n{{"),
    )
    .unwrap();
    let after = journal.query(id).unwrap();
    assert_eq!(after.events.len(), 5);
    assert!(!serde_json::to_string(&after).unwrap().contains("PRIVATE"));

    // Old sidecar logs beside the socket remain readable.
    let legacy_socket = root.join("legacy.sock");
    let legacy = Journal::for_socket_in(&legacy_socket, &root.join("diagnostics"));
    let legacy_id = "11111111-1111-4111-8111-111111111111";
    let legacy_file = root.join("legacy.sock.operations.jsonl");
    let row = serde_json::json!({
        "schema": 1,
        "trace_id": legacy_id,
        "operation": "manual_copy",
        "elapsed_ms": 2,
        "event": "copy",
        "route": "dictation_page",
        "outcome": "completed",
        "PRIVATE": "hidden"
    });
    fs::write(&legacy_file, format!("{row}\n")).unwrap();
    fs::set_permissions(
        &legacy_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let legacy_read = legacy.query(legacy_id.parse().unwrap()).unwrap();
    assert_eq!(legacy_read.events.len(), 1);
    assert!(!legacy_read.start_retained);
    let json = serde_json::to_string(&legacy_read).unwrap();
    assert!(!json.contains("PRIVATE"));
    assert!(json.contains("dictation_page"));
}

#[test]
fn legacy_probe_events_keep_unknown_positions_absent() {
    for event in [
        serde_json::json!({"event":"stage", "stage":"probing", "route":"local_source"}),
        serde_json::json!({"event":"probe", "route":"local_source", "outcome":"failed", "reason":"probe_failed"}),
    ] {
        let decoded: Event = serde_json::from_value(event.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), event);
    }
}

#[test]
fn instances_are_isolated_and_errors_are_fixed() {
    let scope = tempfile::Builder::new()
        .prefix("vp-op-isolate-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let a = Journal::for_socket_in(&root.join("one/control.sock"), &root.join("diagnostics"));
    let b = Journal::for_socket_in(&root.join("two/control.sock"), &root.join("diagnostics"));
    let trace = Trace::start(None, Operation::ManualCopy, None, None);
    trace.copied(CopyRoute::DictationPage, Outcome::Completed, None, None);
    assert!(trace.write_failed());
    assert!(a.records().unwrap().is_empty());
    let trace = Trace::copy(Some(a.clone()), CopyRoute::QuickHistory, None);
    assert!(!trace.write_failed());
    assert_eq!(a.query(trace.id()).unwrap().events.len(), 2);
    assert_eq!(
        b.query(trace.id()).unwrap_err().error.unwrap().code,
        "not_found"
    );
    assert_eq!(file_error_reason("file_changed"), Reason::FileChanged);
    assert_eq!(file_error_reason("secret raw value"), Reason::Unknown);
    assert_eq!(Reason::Unknown.as_str(), "unknown");
    assert_eq!(Route::OnDevice.as_str(), "on_device");
    assert_eq!(Route::ChatGpt.as_str(), "chatgpt");
    assert_eq!(
        serde_json::to_string(&Route::ChatGpt).unwrap(),
        "\"chatgpt\""
    );
    assert_eq!(
        serde_json::from_str::<Route>("\"chatgpt\"").unwrap(),
        Route::ChatGpt
    );
    assert_eq!(CopyRoute::FileTranscription.as_str(), "file_transcription");
    assert_eq!(
        serde_json::to_string(&CopyRoute::WindowsTray).unwrap(),
        "\"windows_tray\""
    );
    assert_eq!(Operation::WindowsDictation.as_str(), "windows_dictation");
    assert_eq!(Stage::CleanupPending.as_str(), "cleanup_pending");
    assert_eq!(Outcome::TimedOut.as_str(), "timed_out");
}

#[test]
fn unclassified_probe_round_trips_without_failure_details() {
    let old = serde_json::json!({
        "event": "probe", "route": "plugin_http", "outcome": "failed", "reason": "probe_failed"
    });
    let event: Event = serde_json::from_value(old.clone()).unwrap();
    assert!(matches!(event, Event::Probe { failure: None, .. }));
    assert_eq!(serde_json::to_value(event).unwrap(), old);
}
