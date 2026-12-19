use super::*;
use serde_json::json;

const VERSION: &str = "9.1.2";
const CASE: &str = "VOICEPORT_TEST_SYNTHETIC_HANDOFF";

fn private_dir() -> TempDir {
    Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap()
}

#[test]
fn helper_continues_only_the_handed_off_operation() {
    // Only the test binary is re-executed. No installer, real socket, launch or bundle is used.
    if let Ok(case) = std::env::var(CASE) {
        let socket = std::env::current_dir().unwrap().join("control.sock");
        let ack = confirmed_shutdown(io::stdin().lock(), 1500);
        let trace = helper_trace(&socket, VERSION, ack);
        if case == "interrupted" {
            assert!(!ack && trace.is_none());
            return;
        }
        let trace = trace.unwrap();
        assert!(ack);
        trace.record(Event::OldProcessExited);
        trace.record(Event::Replaced);
        if case == "lost-after-request" {
            trace.record(Event::LaunchRequested);
            return;
        }
        let app = Path::new("/PRIVATE.app");
        let status =
            json!({"socket":socket,"version":VERSION,"bundle_path":app,"pid":42,"text":"PRIVATE"});
        let launch = Err("PRIVATE unknown launch receipt");
        let confirmed = observe_launch(
            Some(&trace),
            launch,
            || match_update(&status, app, &socket, 41, VERSION),
            || true,
        );
        assert!(
            finish_launch(launch, confirmed.accepted(), || panic!(
                "unexpected recovery"
            ))
            .is_ok()
        );
        return;
    }
    let dir = private_dir();
    let socket = dir.path().join("control.sock");
    let diagnostics = dir.path().join("diagnostics");
    let journal = Journal::for_socket_in(&socket, &diagnostics);
    for (case, byte) in [
        ("confirmed", QUIT_ACK),
        ("manual", QUIT_ACK),
        ("interrupted", [0]),
        ("lost-after-request", QUIT_ACK),
    ] {
        let download = Trace::download(Some(journal.clone()), "9.1.1", VERSION, None, None);
        let source = download.id();
        if case == "manual" {
            download.record(Event::AutoInstallCancelled { refresh: false });
        }
        download.record(Event::Ready);
        let trace = if case == "manual" {
            Trace::install(Some(journal.clone()), VERSION, Some(source))
        } else {
            download
        };
        let id = trace.id();
        trace.record(Event::Handoff);
        let mut command = Command::new(std::env::current_exe().unwrap());
        bind_trace(&mut command, Some(&trace));
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::helper_continues_only_the_handed_off_operation");
        let mut child = command
            .current_dir(dir.path())
            .env(CASE, case)
            .env("VOICEPORT_DIAGNOSTICS_PATH", &diagnostics)
            .args(["--exact", &name])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        trace.record(Event::HelperStarted);
        drop(trace);
        child.stdin.take().unwrap().write_all(&byte).unwrap();
        assert!(child.wait().unwrap().success());
        let offline = Journal::for_socket_in(&socket, &diagnostics);
        let saved = offline.query(source).unwrap();
        let report = if case == "manual" {
            assert_eq!(saved.install_ids, [id]);
            assert!(matches!(saved.events.last().unwrap().event, Event::Ready));
            offline.query(saved.install_ids[0]).unwrap()
        } else {
            assert!(saved.install_ids.is_empty());
            saved
        };
        assert!(report.events.iter().all(|r| r.trace_id == id));
        let offset = if case == "manual" { 3 } else { 4 };
        let rows = &report.events[offset..];
        assert!(rows[0].helper_elapsed_ms.is_some());
        assert!(
            matches!(rows[0].event, Event::Shutdown {acknowledged} if acknowledged==(byte==QUIT_ACK))
        );
        if byte == QUIT_ACK {
            assert!(matches!(rows[1].event, Event::OldProcessExited));
            assert!(matches!(rows[2].event, Event::Replaced));
            if case == "lost-after-request" {
                assert_eq!(rows.len(), 4);
                assert!(matches!(rows[3].event, Event::LaunchRequested));
            } else {
                assert!(matches!(rows[3].event, Event::LaunchUncertain));
                assert!(matches!(rows[4].event, Event::RestartConfirmed));
                assert_eq!(rows.len(), 5);
            }
        } else {
            assert_eq!(rows.len(), 1);
        }
        assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE"));
        assert!(journal.resume_install(id, VERSION).is_none());
    }
}

#[test]
fn requested_launch_needs_a_matching_live_instance_and_replacement() {
    let dir = private_dir();
    let socket = dir.path().join("control.sock");
    let journal = Journal::for_socket_in(&socket, &dir.path().join("diagnostics"));
    let app = Path::new("/PRIVATE.app");
    let valid = json!({"version":VERSION,"pid":42,"bundle_path":app,"socket":socket});
    for (field, value) in [
        ("version", json!("9.1.1")),
        ("pid", json!(41)),
        ("pid", json!(-1)),
        ("pid", json!(1)),
        ("pid", json!(i64::from(i32::MAX) + 1)),
        ("absent_socket", json!(null)),
        ("bundle_path", json!("/wrong.app")),
        ("socket", json!("/wrong.sock")),
        ("socket", json!(null)),
        ("replacement", json!(null)),
        ("missing", json!(null)),
        ("valid", json!(null)),
    ] {
        let trace = Trace::install(Some(journal.clone()), VERSION, None);
        let mut reply = valid.clone();
        if field == "absent_socket" {
            reply.as_object_mut().unwrap().remove("socket");
        } else {
            reply[field] = value;
        }
        let confirmed = observe_launch(
            Some(&trace),
            Ok(()),
            || {
                if field == "missing" {
                    return None;
                }
                match_update(&reply, app, &socket, 41, VERSION)
            },
            || field != "replacement",
        );
        let compatible =
            matches!(field, "socket" | "absent_socket") || (field == "pid" && reply[field] != 41);
        assert_eq!(confirmed.accepted(), field == "valid" || compatible);
        let receipt = private_dir();
        let result = finish_launch(Ok(()), confirmed.accepted(), || Err("synthetic rollback"));
        write_receipt(receipt.path(), result.map(|_| confirmed));
        let text = fs::read_to_string(receipt.path().join("update-result.txt")).unwrap();
        assert_eq!(text.starts_with("新版已启动"), field == "valid");
        assert_eq!(text.starts_with("未能确认"), compatible);
        assert_eq!(text.trim() == "synthetic rollback", !confirmed.accepted());
        println!("{field}: {confirmed:?} {}", text.trim());
        let rows = journal.query(trace.id()).unwrap().events;
        assert!(matches!(rows[1].event, Event::LaunchRequested));
        assert_eq!(
            matches!(rows[2].event, Event::RestartConfirmed),
            field == "valid"
        );
        assert_eq!(
            matches!(rows[2].event, Event::RestartUnconfirmed),
            field != "valid"
        );
    }
}

#[test]
fn uncertain_request_without_readback_cannot_confirm_or_blindly_retry() {
    let dir = private_dir();
    let journal = Journal::for_socket_in(
        &dir.path().join("control.sock"),
        &dir.path().join("diagnostics"),
    );
    let trace = Trace::install(Some(journal.clone()), VERSION, None);
    let launch = Err("PRIVATE timeout");
    let matched = observe_launch(Some(&trace), launch, || None, || panic!("no live bundle"));
    assert_eq!(matched, LaunchEvidence::Missing);
    assert_eq!(
        finish_launch(launch, matched.accepted(), || panic!("no rollback")),
        Err(MANUAL_RECOVERY)
    );
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[1].event, Event::LaunchUncertain));
    assert!(matches!(rows[2].event, Event::RestartUnconfirmed));
}

#[test]
fn synthetic_staging_classifies_extraction_and_identity_failures() {
    let home = private_dir();
    let target = fixture_target(home.path());
    assert!(matches!(
        stage(&target, VERSION, b"not a zip"),
        Err((_, Failure::Extraction))
    ));
    fs::rename(&target.app, home.path().join("moved")).unwrap();
    assert!(matches!(
        stage(&target, VERSION, b"not a zip"),
        Err((_, Failure::InstallationIdentity))
    ));
}

#[test]
fn rejected_handoff_keeps_the_package_and_records_no_launch() {
    let dir = private_dir();
    let journal = Journal::for_socket_in(
        &dir.path().join("control.sock"),
        &dir.path().join("diagnostics"),
    );
    let trace = Trace::install(Some(journal.clone()), VERSION, None);
    let mut staged = Staged::fixture(VERSION);
    assert!(
        staged
            .handoff(&dir.path().join("absent.app"), Some(&trace))
            .is_err()
    );
    assert!(staged.directory.path().exists());
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[1].event, Event::Handoff));
    assert!(matches!(
        rows[2].event,
        Event::Failed {
            reason: Failure::Handoff
        }
    ));
}

#[test]
fn a_failed_or_absent_journal_cannot_change_the_install_decision() {
    let trace = Trace::install(None, VERSION, None);
    assert!(trace.write_failed());
    for journal in [Some(&trace), None] {
        for observed in [LaunchEvidence::Compatible, LaunchEvidence::Confirmed] {
            let evidence = observe_launch(journal, Ok(()), || Some(observed), || true);
            assert_eq!(evidence, observed);
            assert!(
                finish_launch(Ok(()), evidence.accepted(), || panic!(
                    "unexpected rollback"
                ))
                .is_ok()
            );
            let dir = private_dir();
            write_receipt(dir.path(), Ok(evidence));
            write_receipt(dir.path(), Err("must not overwrite"));
            let message = fs::read_to_string(dir.path().join("update-result.txt")).unwrap();
            assert_eq!(
                message.starts_with("新版已启动"),
                evidence == LaunchEvidence::Confirmed
            );
            assert_eq!(
                message.starts_with("未能确认"),
                evidence == LaunchEvidence::Compatible
            );
        }
    }
}
