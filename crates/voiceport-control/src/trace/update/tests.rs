use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

fn instance() -> (tempfile::TempDir, Journal) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        })
        .unwrap();
    let socket = dir.path().canonicalize().unwrap().join("control.sock");
    let journal = Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    (dir, journal)
}

#[test]
fn checked_reason_codes_are_fixed_and_optional_for_old_rows() {
    for (code, expected) in [
        (LookupFailure::Network, "network"),
        (LookupFailure::Timeout, "timeout"),
        (LookupFailure::HttpStatus, "http_status"),
        (LookupFailure::Parse, "parse"),
        (LookupFailure::Cli, "cli"),
        (LookupFailure::Unknown, "unknown"),
    ] {
        assert_eq!(serde_json::to_value(code).unwrap(), expected);
    }
    let (_dir, journal) = instance();
    let trace = Trace::start(Some(journal.clone()), Origin::ManualCheck, "1.0.0");
    trace.record(Event::Checked {
        outcome: CheckResult::LookupFailed,
        latest_version: None,
        reason: Some(LookupFailure::Network),
    });
    trace.record(Event::Checked {
        outcome: CheckResult::UpToDate,
        latest_version: None,
        reason: None,
    });
    let report = journal.query(trace.id()).unwrap();
    let failed = serde_json::to_value(&report.events[1]).unwrap();
    assert_eq!(failed["outcome"], "lookup_failed");
    assert_eq!(failed["reason"], "network");
    let success = serde_json::to_value(&report.events[2]).unwrap();
    assert_eq!(success["outcome"], "up_to_date");
    assert!(success.get("reason").is_none());
    let old = serde_json::json!({
        "schema": 1,
        "trace_id": trace.id(),
        "elapsed_ms": 1,
        "event": "checked",
        "outcome": "lookup_failed",
        "latest_version": null
    });
    let parsed: Record = serde_json::from_value(old).unwrap();
    assert!(matches!(
        parsed.event,
        Event::Checked {
            outcome: CheckResult::LookupFailed,
            reason: None,
            ..
        }
    ));
}

#[test]
fn helper_events_written_in_persistent_journal_keep_legacy_upgrade_history() {
    let (dir, journal) = instance();
    let socket = dir.path().canonicalize().unwrap().join("control.sock");
    let id = TraceId::new_v4();
    let legacy = socket.with_file_name("control.sock.update.jsonl");
    let rows = [
        serde_json::json!({
            "schema": 1, "trace_id": id, "elapsed_ms": 0,
            "event": "download_started", "current_version": "1.0.0",
            "target_version": "1.0.1", "check_id": null, "retry_of": null,
            "unix_ms": 1_700_000_000_000u64
        }),
        serde_json::json!({
            "schema": 1, "trace_id": id, "elapsed_ms": 10,
            "event": "handoff"
        }),
        serde_json::json!({
            "schema": 1, "trace_id": id, "elapsed_ms": 10,
            "event": "helper_started"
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
    let helper = journal.resume_install(id, "1.0.1").unwrap();
    helper.record(Event::Shutdown { acknowledged: true });
    helper.record(Event::Replaced);
    helper.record(Event::LaunchRequested);
    let raw = fs::read_to_string(journal.current_path()).unwrap();
    assert_eq!(raw.lines().count(), 3);
    assert_eq!(fs::read_to_string(&legacy).unwrap().lines().count(), 3);
    let report = journal.query(id).unwrap();
    assert!(report.start_retained);
    let elapsed: Vec<_> = report.events.iter().map(|row| row.elapsed_ms).collect();
    assert_eq!(&elapsed[..3], &[0, 10, 10]);
    assert!(elapsed[3..].iter().all(|&value| value >= 10));
    assert!(elapsed.windows(2).skip(2).all(|pair| pair[0] <= pair[1]));
    assert!(matches!(
        report.events[0].event,
        Event::DownloadStarted { .. }
    ));
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::LaunchRequested
    ));
    let records = journal.records().unwrap();
    assert_eq!(records.len(), 6);
    assert!(matches!(records[0].event, Event::DownloadStarted { .. }));
    assert!(matches!(
        records[3].event,
        Event::Shutdown { acknowledged: true }
    ));
}

#[test]
fn only_a_matching_retained_handoff_can_continue() {
    let (_dir, journal) = instance();
    let (_other_dir, other) = instance();
    let check = Trace::start(Some(journal.clone()), Origin::CliCheck, "1.0.0");
    let download = Trace::download(
        Some(journal.clone()),
        "1.0.0",
        "1.0.1",
        Some(check.id()),
        None,
    );
    download.record(Event::Ready);
    let install = Trace::install(Some(journal.clone()), "1.0.1", Some(download.id()));
    let id = install.id();
    assert_ne!(id, download.id());
    install.record(Event::Handoff);
    assert!(journal.resume_install(id, "1.0.1").is_none());
    install.record(Event::HelperStarted);
    drop(install);
    assert!(journal.resume_install(check.id(), "1.0.1").is_none());
    assert!(journal.resume_install(download.id(), "1.0.1").is_none());
    assert!(other.resume_install(id, "1.0.1").is_none());
    assert!(journal.resume_install(id, "1.0.2").is_none());
    let helper = journal.resume_install(id, "1.0.1").unwrap();
    helper.record(Event::Shutdown { acknowledged: true });
    helper.record(Event::Replaced);
    helper.record(Event::LaunchRequested);
    drop(helper); // Interrupted before readback. A later check cannot complete this operation.
    let later = Trace::start(Some(journal.clone()), Origin::AutomaticCheck, "1.0.1");
    assert_ne!(id, later.id());
    assert!(journal.resume_install(id, "1.0.1").is_none());
    let report = journal.query(id).unwrap();
    assert!(report.start_retained);
    assert!(
        matches!(report.events[0].event, Event::InstallStarted { download_id: Some(link), .. } if link == download.id())
    );
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::LaunchRequested
    ));
    assert!(
        report
            .events
            .iter()
            .all(|row| row.trace_id == id && !matches!(row.event, Event::RestartConfirmed))
    );
    assert!(
        report
            .events
            .windows(2)
            .all(|pair| pair[0].elapsed_ms <= pair[1].elapsed_ms)
    );
    assert_eq!(
        report
            .events
            .iter()
            .filter(|row| row.helper_elapsed_ms.is_some())
            .count(),
        3
    );
}

#[test]
fn samples_are_bounded_and_cannot_hide_terminal_evidence() {
    use TransferStage::*;
    let (_dir, journal) = instance();
    let private = "https://PRIVATE.invalid/a?sig=PRIVATE";
    let trace = Trace::download(Some(journal.clone()), private, private, None, None);
    let transfer = |stage| Event::Transfer {
        stage,
        route: DownloadRoute::GithubCli,
        outcome: (stage == AttemptFinished).then_some(TransferOutcome::Received),
        attempt: 1,
        received: u64::MAX,
        total: Some(u64::MAX),
        last_progress_ms: Some(u64::MAX),
        idle_ms: Some(u64::MAX),
    };
    let mut budget = Samples::default();
    assert!(budget.admit(&transfer(Progress), 0));
    assert!(!budget.admit(&transfer(Progress), 5999));
    for n in 1..100 {
        assert!(budget.admit(&transfer(Progress), n * 6000));
    }
    assert!(!budget.admit(&transfer(Progress), 600_000));
    for _ in 0..1000 {
        trace.record(transfer(FirstBody));
        trace.record(transfer(Progress));
        trace.record(transfer(Stalled));
    }
    trace.record(transfer(BodyComplete));
    trace.record(transfer(CliExited));
    trace.record(transfer(AttemptFinished));
    trace.record(Event::VerificationStarted);
    trace.record(Event::Failed {
        reason: Failure::Verification,
    });
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 2 + 1 + 16 + 5);
    assert!(matches!(
        rows.last().unwrap().event,
        Event::Failed {
            reason: Failure::Verification
        }
    ));
    let raw = fs::read_to_string(journal.0.current_path()).unwrap();
    assert!(!raw.contains("PRIVATE"));
    assert!(raw.lines().all(|line| line.len() < 1024));
    assert!(raw.lines().map(str::len).max().unwrap() * 150 < 64 * 1024);
    assert!(!trace.write_failed());
    // Filtering excess samples is not a write failure.
    trace.record(transfer(Resumed));
    assert!(!trace.write_failed());
    assert_eq!(journal.query(trace.id()).unwrap().events.len(), rows.len());
}

#[test]
fn contention_drops_an_admitted_event_without_stopping_the_update() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (_dir, journal) = instance();
    let trace = Trace::download(Some(journal.clone()), "1.0.0", "1.1.0", None, None);
    trace.record(Event::Ready);
    trace.record(Event::WaitingForInstall);
    assert!(!trace.write_failed());
    let before = journal.query(trace.id()).unwrap().events;
    assert_eq!(before.len(), 3);
    assert!(matches!(before[2].event, Event::WaitingForInstall));
    let lock = fs::File::open(journal.0.current_path().with_extension("lock")).unwrap();
    lock.try_lock().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let operation = &trace;
        scope.spawn(move || {
            operation.record(Event::WaitingForInstall);
            tx.send(operation.write_failed()).unwrap();
        });
        let outcome = rx.recv_timeout(Duration::from_secs(2));
        drop(lock);
        assert_eq!(outcome, Ok(true));
    });
    assert_eq!(
        journal.query(trace.id()).unwrap().events.len(),
        before.len()
    );
    trace.record(Event::WaitingForInstall);
    trace.record(Event::Handoff);
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 5);
    assert!(matches!(rows[3].event, Event::WaitingForInstall));
    assert!(matches!(rows[4].event, Event::Handoff));
    assert!(trace.write_failed()); // Earlier evidence is still missing.
}

#[test]
fn rotated_or_incomplete_handoffs_never_create_a_new_origin() {
    let (_dir, journal) = instance();
    let broken = Trace::install(Some(journal.clone()), "1.2.3", None);
    broken.record(Event::HelperStarted);
    assert!(journal.resume_install(broken.id(), "1.2.3").is_none());
    let operation = Trace::download(Some(journal.clone()), "1.0.0", "1.2.3", None, None);
    let id = operation.id();
    let rotate = || {
        let path = journal.0.current_path();
        let previous = path.with_added_extension("previous");
        let last = fs::read(&previous).ok();
        for _ in 0..600 {
            let _ = Trace::start(Some(journal.clone()), Origin::CliCheck, "1.0.0");
            if fs::read(&previous).ok() != last {
                return;
            }
        }
        panic!("rotation missing");
    };
    rotate();
    operation.record(Event::Handoff);
    operation.record(Event::HelperStarted);
    assert!(journal.resume_install(id, "1.2.3").is_some());
    rotate();
    let partial = journal.query(id).unwrap();
    assert!(!partial.start_retained);
    assert_eq!(partial.events.len(), 2);
    assert!(journal.resume_install(id, "1.2.3").is_none());
    rotate();
    assert_eq!(journal.query(id).unwrap_err().exit_code(), 6);
}

#[test]
fn first_install_wait_after_stall_recovery_budget() {
    let (_dir, journal) = instance();
    let trace = Trace::download(Some(journal.clone()), "1.0.0", "1.1.0", None, None);
    for _ in 0..8 {
        for stage in [TransferStage::Stalled, TransferStage::Resumed] {
            trace.enqueue(Event::Transfer {
                attempt: 1,
                route: DownloadRoute::Release,
                stage,
                outcome: None,
                received: 1,
                total: Some(8),
                last_progress_ms: Some(1),
                idle_ms: Some(2000),
            });
        }
    }
    trace.record(Event::Ready);
    for _ in 0..1000 {
        trace.enqueue(Event::WaitingForInstall);
    }
    trace.record(Event::Handoff);
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 20);
    assert!(matches!(rows[17].event, Event::Ready));
    assert!(matches!(rows[18].event, Event::WaitingForInstall));
    assert!(matches!(rows[19].event, Event::Handoff));
    assert!(!trace.write_failed());
}

#[test]
fn worker_enqueues_while_the_ui_writer_is_occupied() {
    let (_dir, journal) = instance();
    let trace = Trace::download(Some(journal.clone()), "1.0.0", "1.1.0", None, None);
    let writer = trace.writer.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let operation = &trace;
        scope.spawn(move || {
            operation.enqueue(Event::VerificationStarted);
            operation.enqueue(Event::DigestVerified);
            tx.send(()).unwrap();
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(writer);
        assert_eq!(result, Ok(()));
    });
    assert_eq!(journal.query(trace.id()).unwrap().events.len(), 1);
    trace.record(Event::Ready);
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 4);
    assert!(matches!(rows[1].event, Event::VerificationStarted));
    assert!(matches!(rows[2].event, Event::DigestVerified));
    assert!(matches!(rows[3].event, Event::Ready));
    assert!(!trace.write_failed());
}

#[test]
fn retained_download_links_follow_only_explicit_check_and_retry_ids() {
    let (_dir, journal) = instance();
    let check = Trace::start(Some(journal.clone()), Origin::CliCheck, "1.0.0");
    let start = |check_id, retry_of| {
        Trace::download(Some(journal.clone()), "1.0.0", "1.1.0", check_id, retry_of)
    };
    let first = start(Some(check.id()), None);
    let unrelated = start(None, None);
    let retry = start(Some(check.id()), Some(first.id()));
    let report = journal.query(check.id()).unwrap();
    assert_eq!(report.download_ids, [first.id(), retry.id()]);
    assert_eq!(report.events.len(), 1);
    assert_eq!(
        journal.query(first.id()).unwrap().download_ids,
        [retry.id()]
    );
    assert!(
        journal
            .query(unrelated.id())
            .unwrap()
            .download_ids
            .is_empty()
    );
    assert!(journal.query(retry.id()).unwrap().download_ids.is_empty());

    let path = journal.current_path();
    let raw = fs::read_to_string(path).unwrap();
    let retained = raw.lines().skip(1).collect::<Vec<_>>().join("\n");
    fs::write(path, format!("{retained}\n{retained}\n")).unwrap();
    let partial = journal.query(check.id()).unwrap();
    assert!(!partial.start_retained && partial.events.is_empty());
    assert_eq!(partial.download_ids, [first.id(), retry.id()]);
    let (_dir, other) = instance();
    assert_eq!(other.query(check.id()).unwrap_err().exit_code(), 6);
}

#[test]
fn only_explicit_retained_install_links_survive_rotation_or_missing_rows() {
    let (_dir, journal) = instance();
    let (_other_dir, other) = instance();
    let download = Trace::download(Some(journal.clone()), "1.0.0", "1.1.0", None, None);
    let id = download.id();
    let lock = fs::File::open(journal.0.current_path().with_extension("lock")).unwrap();
    lock.try_lock().unwrap();
    let missing = Trace::install(Some(journal.clone()), "1.1.0", Some(id));
    drop(lock);
    missing.record(Event::InstallDeferred);
    assert!(missing.write_failed());
    assert!(!journal.query(missing.id()).unwrap().start_retained);
    assert!(journal.query(id).unwrap().install_ids.is_empty());
    let other_attempt = Trace::install(Some(other.clone()), "1.1.0", Some(id));
    assert!(journal.query(id).unwrap().install_ids.is_empty());
    assert_eq!(other.query(id).unwrap().install_ids, [other_attempt.id()]);
    let install = Trace::install(Some(journal.clone()), "1.1.0", Some(id));
    install.record(Event::Handoff);
    let report = journal.query(id).unwrap();
    assert_eq!(report.install_ids, [install.id()]);
    assert_eq!(report.events.len(), 1);
    let path = journal.0.current_path();
    let raw = fs::read_to_string(path).unwrap();
    let retained = raw.lines().skip(1).collect::<Vec<_>>().join("\n");
    fs::write(path, format!("{retained}\n{{")).unwrap();
    let partial = journal.query(id).unwrap();
    assert!(!partial.start_retained && partial.events.is_empty());
    assert_eq!(partial.install_ids, [install.id()]);
    assert!(journal.resume_install(id, "1.1.0").is_none());
    assert!(journal.resume_install(install.id(), "1.1.0").is_none());
    assert_eq!(other.query(install.id()).unwrap_err().exit_code(), 6);
}
