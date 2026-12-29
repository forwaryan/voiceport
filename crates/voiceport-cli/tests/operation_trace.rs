#![cfg(target_os = "macos")]

use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use voiceport_control::{
    DeliveryReceipt, DeliveryState,
    trace::{
        DeliveryCheck, DeliveryGuard, DeliveryMethod, DeliveryObservation, DeliveryProgress,
        DeliveryRoute, DeliveryTarget, Event, Journal, Origin, RouteBasis, Trace,
    },
};

fn query(socket: &Path, id: &str, expected: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_voiceport"))
        .arg("--json")
        .arg("--socket")
        .arg(socket)
        .args(["dictation", "trace", id])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(expected), "{:?}", output);
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn dictation_trace_exports_typed_records_without_a_running_app() {
    let scope = tempfile::Builder::new()
        .prefix("vp-cli-trace-")
        .tempdir_in("/private/tmp")
        .unwrap();
    fs::set_permissions(scope.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let diagnostics = scope.path().join("diagnostics");
    // This integration test binary runs one test and spawns the CLI with the
    // inherited environment. Keep every journal write inside the fixture.
    unsafe { std::env::set_var("VOICEPORT_DIAGNOSTICS_PATH", &diagnostics) };
    let socket = scope.path().join("control.sock");
    let trace = Trace::new(8, Some(Journal::for_socket(&socket)));
    trace.trigger(Origin::Shortcut, true);
    use voiceport_control::trace::{
        TranscriptionFailure, TranscriptionReason, TranscriptionSource, TranscriptionStage,
    };
    use voiceport_control::{DictationBlockReason, TranscriptionState};
    let failed = Trace::new(7, Some(Journal::for_socket(&socket)));
    failed.record(Event::Transcription {
        state: TranscriptionState::Failed,
        reason: Some(DictationBlockReason::TranscriptionFailed),
        failure: Some(TranscriptionFailure {
            source: TranscriptionSource::HttpPlugin,
            stage: TranscriptionStage::Response,
            reason: TranscriptionReason::Http,
            http_status: Some(503),
        }),
        duration_ms: Some(5015),
    });
    let failed_id = failed.id().to_string();
    drop(failed);
    let result = query(&socket, &failed_id, 0);
    assert_eq!(
        result["data"]["events"][0]["failure"],
        serde_json::json!({
            "source": "http_plugin", "stage": "response", "reason": "http", "http_status": 503
        })
    );
    trace.record(Event::Delivery {
        observation: DeliveryObservation {
            receipt: DeliveryReceipt {
                state: DeliveryState::Uncertain,
                submitted_operations: 2,
                confirmed_operations: 1,
                stopped: true,
            },
            method: Some(DeliveryMethod::KeyboardFinal),
            guard: Some(DeliveryGuard::FocusReadCannotComplete),
            check: Some(DeliveryCheck::Readback),
            route: Some(DeliveryRoute {
                target: DeliveryTarget::WebEditor,
                basis: RouteBasis::WebAncestor,
            }),
            progress: Some(DeliveryProgress {
                expected_utf16: Some(100),
                submitted_utf16: 40,
                confirmed_utf16: Some(20),
                comparison: None,
                observed_prefix_utf16: None,
            }),
        },
        settled: true,
        duration_ms: Some(41),
    });
    assert!(!trace.write_failed());
    let journal = Journal::for_socket(&socket);
    let persisted = fs::read_to_string(journal.current_path()).unwrap();
    assert_eq!(persisted.lines().count(), 3);
    for line in persisted.lines() {
        let _: voiceport_control::trace::Record = serde_json::from_str(line).unwrap();
    }
    assert_eq!(journal.query(trace.id()).unwrap().events.len(), 2);
    let id = trace.id().to_string();
    drop(trace);

    assert!(!socket.exists());
    let response = query(&socket, &id, 0);
    assert_eq!(response["data"]["trace_id"], id);
    assert_eq!(response["data"]["events"][0]["origin"], "shortcut");
    let delivery = &response["data"]["events"][1];
    assert_eq!(delivery["generation"], 8);
    assert_eq!(delivery["event"], "delivery");
    assert_eq!(delivery["guard"], "focus_read_cannot_complete");
    assert_eq!(delivery["check"], "readback");
    assert_eq!(delivery["receipt"]["submittedOperations"], 2);
    assert_eq!(delivery["receipt"]["confirmedOperations"], 1);
    assert_eq!(delivery["route"]["target"], "web_editor");
    assert_eq!(delivery["route"]["basis"], "web_ancestor");
    assert_eq!(delivery["progress"]["expected_utf16"], 100);
    assert_eq!(delivery["progress"]["submitted_utf16"], 40);
    assert_eq!(delivery["progress"]["confirmed_utf16"], 20);
    assert!(delivery["progress"]["comparison"].is_null());
    assert_eq!(
        query(&socket.with_file_name("other.sock"), &id, 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(
        query(&socket, "../control.sock", 2)["error"]["code"],
        "invalid_arguments"
    );

    // Keep process spawning separate from journal writes. A concurrent CLI
    // launch can leave the nonblocking journal lock briefly busy on macOS.
    check_text_processing_trace(&socket);
    check_legacy_and_unverified_rows(&scope.path().join("legacy.sock"));
    check_update_trace(&socket);
    check_operations_trace(&socket);
}

fn check_text_processing_trace(socket: &Path) {
    use voiceport_control::TranscriptionState;
    use voiceport_control::trace::{CopyKind, Outcome, ResultKind, TextProcessingFailure};
    for (failure, reason) in [
        (TextProcessingFailure::Http { http_status: 503 }, "http"),
        (TextProcessingFailure::Timeout, "timeout"),
        (TextProcessingFailure::Refused, "refused"),
    ] {
        let trace = Trace::new(9, Some(Journal::for_socket(socket)));
        trace.record(Event::Transcription {
            state: TranscriptionState::Completed,
            reason: None,
            failure: None,
            duration_ms: None,
        });
        trace.record(Event::ResultReady {
            kind: ResultKind::Final,
        });
        trace.record(Event::TextProcessingFailed { failure });
        trace.record(Event::Copied {
            kind: CopyKind::Final,
            outcome: Outcome::Completed,
        });
        let id = trace.id().to_string();
        drop(trace);
        let response = query(socket, &id, 0);
        let events = response["data"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|row| row["generation"] == 9));
        assert_eq!(events[0]["state"], "completed");
        assert_eq!(events[1]["event"], "result_ready");
        assert_eq!(events[2]["event"], "text_processing_failed");
        assert_eq!(events[2]["reason"], reason);
        if reason == "http" {
            assert_eq!(events[2]["http_status"], 503);
        } else {
            assert!(events[2].get("http_status").is_none());
        }
        assert_eq!(events[3]["event"], "copied");
        assert_eq!(events[3]["outcome"], "completed");
    }
}

fn check_update_trace(socket: &Path) {
    use voiceport_control::trace::update::{CheckResult, Event, Journal, Origin, Trace};
    let journal = Journal::for_socket(socket);
    let file = journal.current_path().to_path_buf();
    let private = "https://user:PRIVATE@example.invalid/path?signature=PRIVATE";
    let trace = Trace::start(Some(journal), Origin::CliCheck, private);
    let id = trace.id().to_string();
    let read = |id: &str, code| {
        let output = Command::new(env!("CARGO_BIN_EXE_voiceport"))
            .args(["--json", "--socket"])
            .arg(socket)
            .args(["app", "update", "trace", id])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(read(&id, 0)["data"]["events"][0]["origin"], "cli_check");
    trace.record(Event::Checked {
        outcome: CheckResult::UpdateAvailable,
        latest_version: Some("1.2.3".to_string().try_into().unwrap()),
        reason: None,
    });
    drop(trace);
    let saved = fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("PRIVATE"));
    let mut row: Value = serde_json::from_str(saved.lines().last().unwrap()).unwrap();
    row["headers"] = private.into();
    let mut bad = row.clone();
    bad["latest_version"] = private.into();
    fs::write(&file, format!("{saved}{row}\n{bad}\n{{")).unwrap();
    let reply = read(&id, 0);
    assert!(!reply.to_string().contains("PRIVATE"));
    let report = &reply["data"];
    assert_eq!(report["trace_id"], id);
    assert_eq!(report["start_retained"], true);
    assert_eq!(report["events"].as_array().unwrap().len(), 3);
    assert_eq!(report["events"][1]["latest_version"], "1.2.3");
    assert_eq!(query(socket, &id, 6)["error"]["code"], "not_found");
    assert_eq!(read("../invalid", 2)["error"]["code"], "invalid_arguments");
    assert!(!socket.exists());

    let journal = Journal::for_socket(socket);
    let download = Trace::download(
        Some(journal.clone()),
        private,
        "1.2.3",
        id.parse().ok(),
        None,
    );
    let operation = download.id();
    let key = operation.to_string();
    download.record(Event::Ready);
    download.record(Event::Handoff);
    download.record(Event::HelperStarted);
    drop(download);
    let before = read(&key, 0);
    assert_eq!(before["data"]["events"][0]["check_id"], id);
    assert_eq!(before["data"]["events"][3]["event"], "helper_started");
    let helper = journal.resume_install(operation, "1.2.3").unwrap();
    helper.record(Event::Shutdown { acknowledged: true });
    helper.record(Event::LaunchRequested);
    helper.record(Event::RestartUnconfirmed);
    drop(helper);
    let after = read(&key, 0);
    assert_eq!(after["data"]["trace_id"], key);
    assert_eq!(after["data"]["start_retained"], true);
    assert_eq!(after["data"]["events"][6]["event"], "restart_unconfirmed");
    assert!(!after.to_string().contains("PRIVATE"));
    let manual_source = Trace::download(Some(journal.clone()), "1.1.1", "1.2.3", None, None);
    let saved = manual_source.id();
    manual_source.record(Event::AutoInstallCancelled { refresh: false });
    manual_source.record(Event::Ready);
    let start = || Trace::install(Some(journal.clone()), "1.2.3", Some(saved));
    let deferred = start();
    deferred.record(Event::InstallDeferred);
    let lost = start();
    lost.record(Event::Handoff);
    lost.record(Event::HelperStarted);
    let interrupted = journal.resume_install(lost.id(), "1.2.3").unwrap();
    interrupted.record(Event::Shutdown { acknowledged: true });
    interrupted.record(Event::LaunchRequested);
    let report = read(&saved.to_string(), 0);
    let data = &report["data"];
    assert_eq!(
        data["install_ids"],
        serde_json::json!([deferred.id(), lost.id()])
    );
    assert!(
        data["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["trace_id"] == saved.to_string())
    );
    assert_eq!(data["events"][2]["event"], "ready");
    let key = data["install_ids"][1].as_str().unwrap();
    let incomplete = read(key, 0);
    assert_eq!(incomplete["data"]["events"][4]["event"], "launch_requested");
    assert!(!incomplete.to_string().contains("restart_confirmed"));
    assert_eq!(read(&saved.to_string(), 0), report);
    let linked = read(&id, 0);
    assert_eq!(linked["data"]["events"], reply["data"]["events"]);
    assert_eq!(
        linked["data"]["download_ids"],
        serde_json::json!([operation])
    );
    let generic = Command::new(env!("CARGO_BIN_EXE_voiceport"))
        .args(["--json", "--socket"])
        .arg(socket)
        .args(["trace", &id])
        .output()
        .unwrap();
    assert!(generic.status.success());
    let generic: Value = serde_json::from_slice(&generic.stdout).unwrap();
    assert_eq!(generic["data"]["kind"], "update");
    assert_eq!(
        generic["data"]["download_ids"],
        linked["data"]["download_ids"]
    );
    assert!(!socket.exists());

    // Old /tmp update journals remain readable through the offline CLI.
    let legacy_socket = socket.with_file_name("legacy-update.sock");
    let legacy_id = "11111111-1111-4111-8111-111111111111";
    let legacy_file = legacy_socket.with_file_name("legacy-update.sock.update.jsonl");
    let legacy_row = serde_json::json!({
        "schema": 1,
        "trace_id": legacy_id,
        "elapsed_ms": 1,
        "event": "started",
        "origin": "cli_check",
        "current_version": "1.0.0"
    });
    fs::write(&legacy_file, format!("{legacy_row}\n")).unwrap();
    fs::set_permissions(&legacy_file, fs::Permissions::from_mode(0o600)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_voiceport"))
        .args(["--json", "--socket"])
        .arg(&legacy_socket)
        .args(["app", "update", "trace", legacy_id])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let legacy_reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(legacy_reply["data"]["events"][0]["origin"], "cli_check");
    assert_eq!(legacy_reply["data"]["start_retained"], true);
}

fn check_legacy_and_unverified_rows(socket: &Path) {
    let journal = Journal::for_socket(socket);
    let id = Trace::new(1, Some(journal.clone())).id().to_string();
    let old = serde_json::json!({
        "schema":1, "attempt":id, "generation":1, "elapsed_ms":800,
        "event":"delivery", "method":"keyboard_final", "settled":true,
        "guard":"readback", "check":"readback", "duration_ms":800,
        "receipt":{"state":"uncertain","stopped":true,"submittedOperations":1,"confirmedOperations":0}
    });
    let mut timeout = old.clone();
    timeout["generation"] = 2.into();
    timeout["route"] =
        serde_json::json!({"target":"web_editor","basis":"web_ancestor","label":"PRIVATE_LABEL"});
    timeout["progress"] = serde_json::json!({
        "expected_utf16":100,"submitted_utf16":20,"confirmed_utf16":0,
        "comparison":"unchanged","text":"PRIVATE_TEXT"
    });
    let terminal = serde_json::json!({
        "schema":1, "attempt":id, "generation":3, "elapsed_ms":1400,
        "event":"delivery", "method":"terminal", "settled":true,
        "guard":null, "check":null, "duration_ms":400,
        "receipt":{"state":"submitted","stopped":false,"submittedOperations":5,"confirmedOperations":0},
        "route":{"target":"terminal","basis":"terminal_label_web_field_class"},
        "progress":{"expected_utf16":100,"submitted_utf16":100,"confirmed_utf16":null,
                    "comparison":null,"observed_prefix_utf16":null}
    });
    let mut no_echo = terminal.clone();
    no_echo["generation"] = 4.into();
    no_echo["route"] =
        serde_json::json!({"target":"ambiguous_web_field","basis":"unmarked_empty_final_only"});
    let mut lagging = no_echo.clone();
    lagging["generation"] = 5.into();
    lagging["check"] = "pre_write".into();
    lagging["guard"] = "ownership".into();
    lagging["receipt"] = serde_json::json!({"state":"partiallySent","stopped":true,
                                            "submittedOperations":2,"confirmedOperations":0});
    lagging["progress"]["submitted_utf16"] = 40.into();
    lagging["progress"]["comparison"] = "shorter_prefix".into();
    lagging["progress"]["observed_prefix_utf16"] = 20.into();
    let parent = journal.current_path().parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        journal.current_path(),
        format!("{old}\n{timeout}\n{terminal}\n{no_echo}\n{lagging}\n"),
    )
    .unwrap();
    fs::set_permissions(journal.current_path(), fs::Permissions::from_mode(0o600)).unwrap();
    let reply = query(socket, &id, 0);
    let rows = reply["data"]["events"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["receipt"], old["receipt"]);
    assert!(rows[0]["route"].is_null() && rows[0]["progress"].is_null());
    assert_eq!(rows[1]["progress"]["confirmed_utf16"], 0);
    assert_eq!(rows[1]["progress"]["comparison"], "unchanged");
    assert_eq!(rows[2], terminal);
    assert_eq!(rows[3], no_echo);
    assert_eq!(rows[4], lagging);
    assert!(!reply.to_string().contains("PRIVATE_"));

    // Old /tmp dictation journals remain readable through the offline CLI.
    let legacy_socket = socket.with_file_name("legacy-dictation.sock");
    let legacy_id = "22222222-2222-4222-8222-222222222222";
    let legacy_file = legacy_socket.with_file_name("legacy-dictation.sock.audio-capture.jsonl");
    let legacy_row = serde_json::json!({
        "schema": 1,
        "attempt": legacy_id,
        "generation": 1,
        "elapsed_ms": 1,
        "event": "triggered",
        "origin": "shortcut",
        "automatic": true,
        "unix_ms": 1
    });
    fs::write(&legacy_file, format!("{legacy_row}\n")).unwrap();
    fs::set_permissions(&legacy_file, fs::Permissions::from_mode(0o600)).unwrap();
    let reply = query(&legacy_socket, legacy_id, 0);
    assert_eq!(reply["data"]["events"][0]["event"], "triggered");
    assert_eq!(reply["data"]["trigger_retained"], true);
}

fn check_operations_trace(socket: &Path) {
    use voiceport_control::trace::operations::{
        Journal, Operation, Outcome, Reason, Route, Stage, Trace,
    };
    let journal = Journal::for_socket(socket);
    let file = journal.current_path().to_path_buf();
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
    let id = trace.id().to_string();
    drop(trace);
    let read = |socket: &Path, id: &str, code| {
        let output = Command::new(env!("CARGO_BIN_EXE_voiceport"))
            .args(["--json", "--socket"])
            .arg(socket)
            .args(["trace", id])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let reply = read(socket, &id, 0);
    let data = &reply["data"];
    assert_eq!(data["kind"], "operations");
    assert_eq!(data["trace_id"], id);
    assert_eq!(data["start_retained"], true);
    let events = data["events"].as_array().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["event"], "started");
    assert_eq!(events[0]["operation"], "file_transcription");
    assert_eq!(events[0]["route"], "on_device");
    assert_eq!(events[0]["count"], 1);
    assert_eq!(events[1]["stage"], "working");
    assert_eq!(events[2]["event"], "export");
    assert_eq!(events[2]["batch"], false);
    assert_eq!(events[2]["reason"], "export_error");
    assert_eq!(events[3]["outcome"], "failed");
    assert_eq!(events[3]["reason"], "file_changed");
    assert_eq!(query(socket, &id, 6)["error"]["code"], "not_found");
    assert_eq!(
        read(socket, "../invalid", 2)["error"]["code"],
        "invalid_arguments"
    );
    assert_eq!(
        read(&socket.with_file_name("other.sock"), &id, 6)["error"]["code"],
        "not_found"
    );

    // Unknown fields in damaged or foreign rows never re-enter CLI output.
    let saved = fs::read_to_string(&file).unwrap();
    let mut row: Value = serde_json::from_str(saved.lines().last().unwrap()).unwrap();
    row["transcript"] = "PRIVATE transcript".into();
    row["clipboard"] = "PRIVATE clipboard".into();
    let mut bad = row.clone();
    bad["event"] = "stage".into();
    bad["stage"] = "PRIVATE stage".into();
    fs::write(&file, format!("{saved}{row}\n{bad}\n{{")).unwrap();
    let after = read(socket, &id, 0);
    assert!(!after.to_string().contains("PRIVATE"));
    assert_eq!(after["data"]["events"].as_array().unwrap().len(), 5);
    assert_eq!(after["data"]["kind"], "operations");

    // Old sidecar operation logs beside the socket remain readable.
    let legacy_socket = socket.with_file_name("legacy-operations.sock");
    let legacy_id = "22222222-2222-4222-8222-222222222222";
    let legacy_file = legacy_socket.with_file_name("legacy-operations.sock.operations.jsonl");
    let legacy_row = serde_json::json!({
        "schema": 1,
        "trace_id": legacy_id,
        "operation": "manual_copy",
        "elapsed_ms": 3,
        "event": "copy",
        "route": "dictation_page",
        "outcome": "completed"
    });
    fs::write(&legacy_file, format!("{legacy_row}\n")).unwrap();
    fs::set_permissions(&legacy_file, fs::Permissions::from_mode(0o600)).unwrap();
    let legacy = read(&legacy_socket, legacy_id, 0);
    assert_eq!(legacy["data"]["kind"], "operations");
    assert_eq!(legacy["data"]["start_retained"], false);
    assert_eq!(legacy["data"]["events"][0]["route"], "dictation_page");
    assert!(!legacy_socket.exists());
}
