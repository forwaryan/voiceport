use super::*;
use crate::app_update::{Staged, verify_and_stage};
use serde_json::Value;
use std::sync::Arc;
use voiceport_control::trace::update::{Event, Failure, Journal, Trace};

struct Run {
    _dir: tempfile::TempDir,
    journal: Journal,
    trace: Arc<Trace>,
    progress: DownloadProgress,
}

impl Run {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let journal = Journal::for_socket_in(
            &dir.path().join("control.sock"),
            &dir.path().join("diagnostics"),
        );
        let trace = Arc::new(Trace::download(
            Some(journal.clone()),
            "1.0.0",
            "1.0.1",
            None,
            None,
        ));
        let progress = DownloadProgress::traced(trace.clone());
        progress.set_total(Some(8));
        Self {
            _dir: dir,
            journal,
            trace,
            progress,
        }
    }

    fn rows(&self) -> Vec<Value> {
        self.trace.flush();
        let report = self.journal.query(self.trace.id()).unwrap();
        assert!(
            report.start_retained
                && report
                    .events
                    .iter()
                    .all(|row| row.trace_id == self.trace.id())
        );
        let raw = serde_json::to_string(&report.events).unwrap();
        for secret in ["PRIVATE", "127.0.0.1", "asset/", "/bin/", "12345678"] {
            assert!(!raw.contains(secret));
        }
        serde_json::from_str(&raw).unwrap()
    }
}

fn stages(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .filter_map(|row| row["stage"].as_str())
        .collect()
}

#[tokio::test]
async fn retry_keeps_both_attempts_even_before_one_ui_tick() {
    let run = Run::new();
    let (bytes, paths, _) = fixture_with_progress(
        Some(PARTIAL_STALL),
        VALID,
        TOTAL,
        None,
        run.progress.clone(),
    )
    .await;
    assert_eq!(
        paths,
        ["/download", "/repos/forwaryan/voiceport/releases/assets/23"]
    );
    assert_eq!(bytes.unwrap(), b"12345678");
    let rows = run.rows();
    let attempts = rows
        .iter()
        .filter(|r| r["stage"] == "attempt_finished")
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["route"], "release");
    assert_eq!(attempts[0]["outcome"], "timed_out");
    assert_eq!(attempts[0]["received"], 2);
    assert_eq!(attempts[1]["route"], "asset_api");
    assert_eq!(attempts[1]["outcome"], "received");
    assert_eq!(attempts[1]["received"], 8);
    for attempt in [1, 2] {
        let part = rows
            .iter()
            .filter(|r| r["attempt"] == attempt)
            .collect::<Vec<_>>();
        assert_eq!(part[0]["stage"], "attempt_started");
        assert_eq!(part[0]["received"], 0);
        assert_eq!(part[1]["stage"], "response_received");
        assert_eq!(
            part.iter().filter(|r| r["stage"] == "first_body").count(),
            1
        );
    }
    assert!(!stages(&rows).contains(&"stalled")); // No timer observed a two-second gap.
    assert!(!stages(&rows).contains(&"cli_started"));
}

async fn check_fallback(
    direct: Option<Reply>,
    asset: Reply,
    resolver: Option<ResolverFailure>,
    expected: (u64, u64),
) -> TransferOutcome {
    let run = Run::new();
    let reached_direct = direct.is_some() && resolver.is_none();
    let (result, paths, last) =
        fixture_with_progress(direct, asset, TOTAL, resolver, run.progress.clone()).await;
    assert_eq!(paths.len(), if reached_direct { 2 } else { 1 });
    assert_eq!(paths.last().unwrap(), &format!("/{}", asset_endpoint(23)));
    assert_eq!(result.is_ok(), expected.1 == 8);
    let first = run.progress.previous_attempt().unwrap();
    assert_eq!((first.received, last.received), expected);
    assert_eq!(
        run.progress.failure_progress().received,
        expected.0.max(expected.1)
    );
    let rows = run.rows();
    let ends: Vec<_> = rows
        .iter()
        .filter(|r| r["stage"] == "attempt_finished")
        .collect();
    assert_eq!(ends.len(), 2);
    for (row, snapshot) in ends.into_iter().zip([first, last]) {
        assert_eq!(row["attempt"], snapshot.attempt);
        assert_eq!(row["received"], snapshot.received);
        assert_eq!(row["outcome"], serde_json::json!(snapshot.outcome));
        if snapshot.received == 0 {
            assert!(row["last_progress_ms"].is_null());
            assert!(
                !rows
                    .iter()
                    .any(|r| r["attempt"] == snapshot.attempt && r["stage"] == "first_body")
            );
        }
    }
    assert_eq!(
        last.outcome,
        Some(if expected.1 == 0 {
            TransferOutcome::TimedOut
        } else {
            TransferOutcome::Received
        })
    );
    if let Err(error) = result {
        length::check_failure(
            &run,
            &eight_byte_update(Source::Public),
            Err(public_download_message(error, &run.progress)),
            "timed_out",
            "transfer",
        );
    }
    first.outcome.unwrap()
}

#[tokio::test]
async fn no_body_on_either_route_never_borrows_progress() {
    // A bound, non-listening port can refuse the connection or time out.
    let observed = check_fallback(None, VALID, None, (0, 8)).await;
    assert!(matches!(
        observed,
        TransferOutcome::Connection | TransferOutcome::TimedOut
    ));
}

#[tokio::test]
async fn connection_refused_is_preserved_before_fallback() {
    let refused = Some(ResolverFailure(libc::ECONNREFUSED));
    assert_eq!(
        check_fallback(Some(VALID), VALID, refused, (0, 8)).await,
        TransferOutcome::Connection
    );
}

#[tokio::test]
async fn timeout_before_a_zero_byte_retry_preserves_both_attempts() {
    assert_eq!(
        check_fallback(Some(PARTIAL_STALL), NO_BODY, None, (2, 0)).await,
        TransferOutcome::TimedOut
    );
}

#[test]
fn ui_sampling_races_the_same_download_without_losing_milestones() {
    let run = Run::new();
    let p = &run.progress;
    let gate = std::sync::Barrier::new(2);
    let (tx, rx) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let sync = &gate;
        scope.spawn(move || {
            p.begin_attempt(DownloadRoute::Release);
            p.set_total(Some(10_000));
            p.received(1);
            sync.wait();
            for n in 2..=10_000 {
                p.received(n);
            }
            p.finish_attempt(TransferOutcome::Received);
            tx.send(()).unwrap();
        });
        gate.wait();
        for _ in 0..128 {
            p.sample(Instant::now());
        }
        rx.recv_timeout(TOTAL).unwrap();
    });
    let rows = run.rows();
    assert_eq!(
        stages(&rows),
        [
            "attempt_started",
            "first_body",
            "progress",
            "body_complete",
            "attempt_finished"
        ]
    );
    assert_eq!(rows.last().unwrap()["received"], 10_000);
    assert!(!run.trace.write_failed());
}

#[test]
fn busy_journal_does_not_hold_up_a_real_transfer() {
    let run = Run::new();
    let lock = fs::File::open(run.journal.lock_path()).unwrap();
    lock.try_lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let progress = run.progress.clone();
        scope.spawn(move || {
            let mut command = Command::new("/usr/bin/printf");
            command.env_clear().arg("12345678");
            let result = cli_archive(&mut command, 8, &progress, IDLE, TOTAL);
            progress.sample(Instant::now());
            tx.send(result).unwrap();
        });
        let result = rx.recv_timeout(TOTAL);
        drop(lock);
        assert_eq!(result.unwrap().unwrap(), b"12345678");
    });
    assert!(run.trace.write_failed());
    assert_eq!(
        run.progress.snapshot().outcome,
        Some(TransferOutcome::Received)
    );
    run.progress.verifying();
    let rows = run.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["event"], "verification_started");
}

#[test]
fn a_full_wakeup_slot_keeps_the_first_body_and_deadline() {
    let run = Run::new();
    let (result, _) = scheduled_with_progress(
        &[(2, 1, 266), (4, 2, 266), (8, 3, 266)],
        run.progress.clone(),
    );
    assert_eq!(result.unwrap(), b"12345678");
    let rows = run.rows();
    assert_eq!(
        stages(&rows),
        [
            "attempt_started",
            "first_body",
            "body_complete",
            "attempt_finished"
        ]
    );
    assert_eq!(rows[2]["received"], 2);
    assert_eq!(rows[3]["received"], 8);
    let first = rows[2]["last_progress_ms"].as_u64().unwrap();
    assert_eq!(rows[3]["last_progress_ms"], first + 2);
    assert_eq!(rows[4]["outcome"], "received");
    let run = Run::new();
    let (result, _) = scheduled_with_progress(&[(2, 1, 1), (8, 3, 900)], run.progress.clone());
    assert!(result.is_err());
    let rows = run.rows();
    assert_eq!(
        stages(&rows),
        ["attempt_started", "first_body", "attempt_finished"]
    );
    assert_eq!(rows[3]["outcome"], "deadline");
    assert_eq!(rows[3]["received"], 2);
}

#[test]
fn stall_requires_partial_live_bytes_and_recovery_requires_progress() {
    let run = Run::new();
    let p = &run.progress;
    p.begin_attempt(DownloadRoute::Release);
    let at = Instant::now();
    let gap = Duration::from_secs(2);
    p.sample(at + gap); // No body.
    p.received_at(1, at + gap);
    p.sample(at + 2 * gap - Duration::from_millis(1));
    assert!(!stages(&run.rows()).contains(&"stalled"));
    p.sample(at + 2 * gap);
    p.sample(at + 2 * gap);
    p.received_at(1, at + 2 * gap);
    p.received_at(3, at + 2 * gap);
    p.sample(at + 3 * gap);
    p.received_at(8, at + 3 * gap);
    p.sample(at + 4 * gap); // All expected bytes, process result still unknown.
    assert_eq!(p.snapshot().percent(), Some(99));
    p.finish_attempt(TransferOutcome::Received);
    p.verifying();
    p.sample(at + 5 * gap);
    let rows = run.rows();
    assert_eq!(
        stages(&rows),
        [
            "attempt_started",
            "first_body",
            "stalled",
            "resumed",
            "progress",
            "stalled",
            "resumed",
            "body_complete",
            "attempt_finished"
        ]
    );
    assert_eq!(rows[3]["idle_ms"], 2000);
    assert_eq!(rows[6]["idle_ms"], 2000);
    assert_eq!(rows[7]["received"], 8);
    assert_eq!(rows.last().unwrap()["event"], "verification_started");
}

#[test]
fn old_snapshots_and_nonempty_ui_fallback_never_replace_a_zero_byte_retry() {
    let run = Run::new();
    let p = &run.progress;
    p.begin_attempt(DownloadRoute::GithubCli);
    p.received(4);
    let mut late = p.snapshot();
    assert!(p.finish_attempt(TransferOutcome::TimedOut));
    late.received_at(8, Instant::now());
    p.publish(late);
    assert_eq!(p.snapshot().received, 4);
    p.begin_attempt(DownloadRoute::GithubCli);
    p.publish(late);
    assert!(!p.finish_attempt(TransferOutcome::Connection));
    p.sample(Instant::now() + Duration::from_secs(5));
    assert_eq!(p.failure_progress().received, 4);
    let rows = run.rows();
    assert_eq!(
        stages(&rows),
        [
            "attempt_started",
            "first_body",
            "attempt_finished",
            "attempt_started",
            "attempt_finished"
        ]
    );
    assert_eq!(rows[3]["received"], 4);
    assert_eq!(rows[5]["attempt"], 2);
    assert_eq!(rows[5]["received"], 0);
    assert_eq!(rows[5]["outcome"], "connection");
    assert!(rows[5]["last_progress_ms"].is_null());
}

mod length;

fn eight_byte_update(source: Source) -> Update {
    Update {
        version: "1.0.1".into(),
        tag: "PRIVATE".into(),
        asset_name: "PRIVATE".into(),
        id: 23,
        digest: ring::digest::digest(&ring::digest::SHA256, b"12345678")
            .as_ref()
            .try_into()
            .unwrap(),
        bytes: 8,
        source,
    }
}

#[test]
fn complete_stdout_requires_successful_exit_then_independent_verification() {
    let bytes = b"12345678";
    let update = eight_byte_update(Source::Cli("/PRIVATE".into()));
    for case in ["exit", "digest", "stage", "valid"] {
        let run = Run::new();
        let mut command = Command::new("/bin/sh");
        command.env_clear().arg("-c").arg(if case == "exit" {
            "printf 12345678; exit 1"
        } else {
            "printf 12345678"
        });
        let result = cli_archive(&mut command, 8, &run.progress, IDLE, TOTAL);
        let rows = run.rows();
        assert_eq!(
            stages(&rows),
            [
                "attempt_started",
                "cli_started",
                "first_body",
                "body_complete",
                if case == "exit" {
                    "cli_exit_failed"
                } else {
                    "cli_exited"
                },
                "attempt_finished"
            ]
        );
        if case == "exit" {
            assert!(result.is_err());
            assert_eq!(rows.last().unwrap()["outcome"], "cli_failure");
            continue;
        }
        let mut input = result.unwrap();
        if case == "digest" {
            input[0] ^= 1;
        }
        let staging = verify_and_stage(&update, &run.progress, Ok(input), |body| {
            assert_eq!(body, bytes);
            if case == "stage" {
                Err(("PRIVATE", Failure::Staging))
            } else {
                Ok(Staged::fixture("1.0.1"))
            }
        });
        match staging {
            Ok(_) => {
                assert_eq!(case, "valid");
                run.trace.record(Event::Ready);
            }
            Err((_, reason)) => {
                assert!(matches!(
                    (case, &reason),
                    ("digest", Failure::Verification) | ("stage", Failure::Staging)
                ));
                run.trace.record(Event::Failed { reason });
            }
        }
        let rows = run.rows();
        assert_eq!(rows[7]["event"], "verification_started");
        assert_eq!(rows[8]["event"] == "digest_verified", case != "digest");
        assert_eq!(
            rows.last().unwrap()["event"],
            if case == "valid" { "ready" } else { "failed" }
        );
    }
}
