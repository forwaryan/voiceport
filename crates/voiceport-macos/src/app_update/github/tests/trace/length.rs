use super::*;
use crate::app_update::HASH_MISMATCH;

// Run the same download result through the worker's production mapping. Stop
// before touching an installation even when the digest matches.
pub(super) fn check_failure(
    run: &Run,
    update: &Update,
    download: Result<Vec<u8>>,
    outcome: &str,
    reason: &str,
) {
    let Err((message, failure)) = verify_and_stage(update, &run.progress, download, |body| {
        assert_eq!(body, b"12345678");
        Err(("PRIVATE", Failure::Staging))
    }) else {
        panic!("synthetic staging must stop before installation");
    };
    match outcome {
        "invalid_asset" => assert_eq!(message, INVALID_DOWNLOAD),
        "cli_failure" => assert!(message.contains("CLI 下载失败")),
        "timed_out" => assert!(message.contains("重试后未收到数据")),
        "received" if reason == "verification" => assert_eq!(message, HASH_MISMATCH),
        "received" => assert_eq!(message, "PRIVATE"),
        _ => panic!("unexpected outcome {outcome}"),
    }
    run.trace.record(Event::Failed { reason: failure });
    let rows = run.rows();
    let end = rows
        .iter()
        .rposition(|r| r["stage"] == "attempt_finished")
        .unwrap();
    assert_eq!(rows[end]["outcome"], outcome);
    assert_eq!(rows[end]["total"], 8);
    assert_eq!(rows.last().unwrap()["reason"], reason);
    let events: Vec<_> = rows
        .iter()
        .filter_map(|r| r["event"].as_str())
        .filter(|&e| e != "transfer")
        .collect();
    let mut expected = vec!["download_started"];
    if outcome == "received" {
        expected.push("verification_started");
        if reason == "staging" {
            expected.push("digest_verified");
        }
    }
    expected.push("failed");
    assert_eq!(events, expected);
    assert_eq!(rows[end + 1]["event"], expected[1]);
    assert_eq!(run.progress.snapshot().verifying, outcome == "received");
    eprintln!(
        "route={} received={} outcome={outcome} reason={reason} events={events:?}",
        rows[end]["route"], rows[end]["received"]
    );

    // Cargo's macOS library tests do not build the separate CLI package.
    // When supplied, query this exact journal through the built CLI as well.
    if let Some(cli) = std::env::var_os("VOICEPORT_TEST_UPDATE_TRACE_CLI") {
        let socket = run._dir.path().join("control.sock");
        assert!(!socket.exists());
        let output = Command::new(cli)
            .env_clear()
            .env("HOME", run._dir.path())
            .env(
                "VOICEPORT_DIAGNOSTICS_PATH",
                run._dir.path().join("diagnostics"),
            )
            .args(["--json", "--socket"])
            .arg(socket)
            .args(["app", "update", "trace"])
            .arg(run.trace.id().to_string())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["data"]["events"].as_array().unwrap(), &rows);
        eprintln!("offline CLI matched {} {outcome} {reason}", run.trace.id());
    }
}

#[tokio::test]
async fn http_length_rejections_are_distinct_from_other_invalid_assets() {
    const SHORT: Reply = &[(0, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n12")];
    const LONG: Reply = &[(0, "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n123456789")];
    const EOF: Reply = &[(0, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n12")];
    const OVER: Reply = &[(0, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n123456789")];
    const TEXT: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 8\r\n\r\n12345678",
    )];
    const RANGE: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Range: bytes 0-1/8\r\nContent-Length: 2\r\n\r\n12",
    )];
    const TRUNCATED: Reply = &[(0, ARCHIVE_HEADER), (0, "12")];
    const WRONG_HASH: Reply = &[(0, ARCHIVE_HEADER), (0, "abcdefgh")];
    for (reply, outcome, reason) in [
        (SHORT, "invalid_asset", "length"),
        (LONG, "invalid_asset", "length"),
        (EOF, "invalid_asset", "length"),
        (OVER, "invalid_asset", "length"),
        (TEXT, "invalid_asset", "transfer"),
        (RANGE, "invalid_asset", "transfer"),
        (TRUNCATED, "invalid_asset", "transfer"),
        (WRONG_HASH, "received", "verification"),
        (VALID, "received", "staging"),
    ] {
        let run = Run::new();
        let (result, paths, last) =
            fixture_with_progress(Some(reply), VALID, TOTAL, None, run.progress.clone()).await;
        assert_eq!(paths, ["/download"]);
        assert_eq!(last.attempt, 1);
        let result = result.map_err(|error| public_download_message(error, &run.progress));
        check_failure(
            &run,
            &eight_byte_update(Source::Public),
            result,
            outcome,
            reason,
        );
    }
}

#[test]
fn cli_length_requires_a_size_rejection_or_successful_exit() {
    for (script, outcome, reason) in [
        ("printf 12", "invalid_asset", "length"),
        ("printf 123456789", "invalid_asset", "length"),
        ("printf 12; exit 1", "cli_failure", "transfer"),
        ("printf 12345678; exit 1", "cli_failure", "transfer"),
        ("printf abcdefgh", "received", "verification"),
        ("printf 12345678", "received", "staging"),
    ] {
        let run = Run::new();
        let home = run._dir.path();
        let gh = home.join("fixture-gh");
        fs::write(&gh, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
        let update = eight_byte_update(Source::Cli(gh));
        let result = download(home, &update, &run.progress);
        assert_eq!(run.progress.snapshot().attempt, 1);
        check_failure(&run, &update, result, outcome, reason);
        let rows = run.rows();
        let stages = stages(&rows);
        assert_eq!(
            stages.contains(&"cli_exited"),
            outcome == "received" || script == "printf 12"
        );
        assert_eq!(
            stages.contains(&"cli_exit_failed"),
            outcome == "cli_failure"
        );
    }
    let run = Run::new();
    let result = cli_attempts(
        8,
        &run.progress,
        || false,
        || Err(io::ErrorKind::InvalidData.into()),
    );
    check_failure(
        &run,
        &eight_byte_update(Source::Cli("/PRIVATE".into())),
        result,
        "invalid_asset",
        "transfer",
    );
}
