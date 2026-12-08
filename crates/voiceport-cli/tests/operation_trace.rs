#![cfg(target_os = "macos")]

use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use voiceport_control::{
    DeliveryReceipt, DeliveryState,
    trace::{
        DeliveryCheck, DeliveryGuard, DeliveryMethod, DeliveryObservation, Event, Journal, Origin,
        Trace,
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
    let socket = scope.path().join("control.sock");
    let trace = Trace::new(8, Some(Journal::for_socket(&socket)));
    trace.trigger(Origin::Shortcut, true);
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
        },
        settled: true,
        duration_ms: Some(41),
    });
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
    assert_eq!(
        query(&socket.with_file_name("other.sock"), &id, 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(
        query(&socket, "../control.sock", 2)["error"]["code"],
        "invalid_arguments"
    );
}
