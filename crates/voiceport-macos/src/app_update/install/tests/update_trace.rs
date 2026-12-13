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
        assert!(finish_launch(launch, confirmed, || panic!("unexpected recovery")).is_ok());
        return;
    }
    let dir = private_dir();
    let socket = dir.path().join("control.sock");
    let journal = Journal::for_socket(&socket);
    for (case, byte) in [
        ("confirmed", QUIT_ACK),
        ("interrupted", [0]),
        ("lost-after-request", QUIT_ACK),
    ] {
        let trace = Trace::download(Some(journal.clone()), "9.1.1", VERSION, None, None);
        let id = trace.id();
        trace.record(Event::Ready);
        trace.record(Event::Handoff);
        let mut command = Command::new(std::env::current_exe().unwrap());
        bind_trace(&mut command, Some(&trace));
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::helper_continues_only_the_handed_off_operation");
        let mut child = command
            .current_dir(dir.path())
            .env(CASE, case)
            .args(["--exact", &name])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        trace.record(Event::HelperStarted);
        drop(trace);
        child.stdin.take().unwrap().write_all(&byte).unwrap();
        assert!(child.wait().unwrap().success());
        let report = Journal::for_socket(&socket).query(id).unwrap();
        let rows = &report.events;
        assert!(rows.iter().all(|r| r.trace_id == id));
        assert!(rows[4].helper_elapsed_ms.is_some());
        assert!(
            matches!(rows[4].event, Event::Shutdown { acknowledged } if acknowledged == (byte==QUIT_ACK))
        );
        if byte == QUIT_ACK {
            assert!(matches!(rows[5].event, Event::OldProcessExited));
            assert!(matches!(rows[6].event, Event::Replaced));
            if case == "lost-after-request" {
                assert_eq!(rows.len(), 8);
                assert!(matches!(rows[7].event, Event::LaunchRequested));
            } else {
                assert!(matches!(rows[7].event, Event::LaunchUncertain));
                assert!(matches!(rows[8].event, Event::RestartConfirmed));
                assert_eq!(rows.len(), 9);
            }
        } else {
            assert_eq!(rows.len(), 5);
        }
        assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE"));
        assert!(journal.resume_install(id, VERSION).is_none());
    }
}

#[test]
fn requested_launch_needs_a_matching_live_instance_and_replacement() {
    let dir = private_dir();
    let socket = dir.path().join("control.sock");
    let journal = Journal::for_socket(&socket);
    let app = Path::new("/PRIVATE.app");
    let valid = json!({"version":VERSION,"pid":42,"bundle_path":app,"socket":socket});
    for (field, value) in [
        ("version", json!("9.1.1")),
        ("pid", json!(41)),
        ("pid", json!(-1)),
        ("bundle_path", json!("/wrong.app")),
        ("socket", json!("/wrong.sock")),
        ("socket", json!(null)),
        ("replacement", json!(null)),
        ("missing", json!(null)),
        ("valid", json!(null)),
    ] {
        let trace = Trace::install(Some(journal.clone()), VERSION, None);
        let mut reply = valid.clone();
        reply[field] = value;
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
        // The additional instance evidence must never change rollback policy.
        assert_eq!(
            confirmed,
            matches!(field, "valid" | "socket") || (field == "pid" && reply[field] == -1)
        );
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
    let journal = Journal::for_socket(&dir.path().join("control.sock"));
    let trace = Trace::install(Some(journal.clone()), VERSION, None);
    let launch = Err("PRIVATE timeout");
    let matched = observe_launch(Some(&trace), launch, || None, || panic!("no live bundle"));
    assert!(!matched);
    assert_eq!(
        finish_launch(launch, matched, || panic!("no rollback")),
        Err(MANUAL_RECOVERY)
    );
    let rows = journal.query(trace.id()).unwrap().events;
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[1].event, Event::LaunchUncertain));
    assert!(matches!(rows[2].event, Event::RestartUnconfirmed));
}

#[test]
fn rejected_handoff_keeps_the_package_and_records_no_launch() {
    let dir = private_dir();
    let journal = Journal::for_socket(&dir.path().join("control.sock"));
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
