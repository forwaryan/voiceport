use super::*;
use crate::app::update_ui::fixture_release as release;
use std::sync::mpsc::{self, TryRecvError};

const CHECK: &[&str] = &["app", "update", "check"];
const STATUS: &[&str] = &["app", "update", "status"];
const QUERY_FAILURE: &str = "合成夹具无法查询发行版本。";

fn status(fixture: &Fixture<'_>) -> Value {
    let reply = fixture.call(STATUS, 0);
    assert_eq!(reply["schema_version"], 1);
    reply["data"].clone()
}

fn wait_for(fixture: &Fixture<'_>, expected: &str) -> Value {
    let deadline = Instant::now() + LIMIT;
    loop {
        fixture.owner.update_tick();
        let result = status(fixture);
        if result["state"] == expected {
            assert_eq!(result["last_check_state"], expected);
            assert_eq!(result["busy"], false);
            return result;
        }
        assert_eq!(result["state"], "checking", "{result}");
        assert!(Instant::now() < deadline, "{result}");
    }
}

pub(super) fn verify(fixture: &Fixture<'_>, folder: &Path) -> [Value; 6] {
    #[cfg(target_arch = "aarch64")]
    fixture.owner.verify_scheduled_update();
    let installed = folder.join("Applications/VoicePort.app");
    let (requests, received) = mpsc::channel();
    fixture
        .owner
        .configure_update_fixture(folder.to_path_buf(), installed.clone(), requests);
    let version = env!("CARGO_PKG_VERSION");
    let capabilities = fixture.call(&["app", "capabilities"], 0);
    assert_eq!(
        capabilities["data"]["app_update"],
        json!([
            "check",
            "status",
            "plan",
            "auto-check",
            "download",
            "install",
            "cancel-auto-install"
        ])
    );
    assert_eq!(capabilities["data"]["version"], version);
    let cli_version = Command::new(fixture.cli)
        .args(["--json", "--version"])
        .output()
        .unwrap();
    assert!(cli_version.status.success());
    let cli_version: Value = serde_json::from_slice(&cli_version.stdout).unwrap();
    assert_eq!(cli_version["data"]["version"], version);
    assert_eq!(cli_version["schema_version"], 1);

    let read_only = || assert!(matches!(received.try_recv(), Err(TryRecvError::Empty)));
    let host = NSView::initWithFrame(NSView::alloc(fixture.owner.mtm()), rect(0., 0., 480., 360.));
    let (page, actions) = fixture.owner.build_update_page(host.bounds());
    host.addSubview(&page);
    fixture.owner.verify_update_trace_field(None);
    let initial = status(fixture);
    assert_eq!(initial["state"], "idle");
    assert_eq!(initial["trace"], Value::Null);
    assert_eq!(initial["current_version"], version);
    assert_eq!(initial["latest_version"], Value::Null);
    assert_eq!(initial["latest_version_stale"], false);
    assert_eq!(initial, status(fixture));
    read_only();
    let unsupported = fixture.call(CHECK, 7);
    assert_eq!(unsupported["error"]["code"], "unsupported");
    assert_eq!(unsupported["data"]["state"], "failed");
    fixture.verify_check_trace(&unsupported["data"], Some("unsupported_installation"), None);
    read_only();
    fs::create_dir_all(&installed).unwrap();
    let marker = installed.join("synthetic-install-marker");
    fs::write(&marker, b"old fixture bundle").unwrap();

    let begin = || {
        let started = fixture.call(CHECK, 0);
        assert_eq!(started["schema_version"], 1);
        assert_eq!(started["data"]["state"], "checking");
        assert_eq!(started["data"]["busy"], true);
        assert_eq!(started["data"], status(fixture));
        received.recv_timeout(LIMIT).unwrap()
    };
    let first = begin();
    let active = status(fixture);
    fixture.verify_check_trace(&active, None, None);
    let duplicate = fixture.call(CHECK, 4);
    assert_eq!(duplicate["error"]["code"], "busy");
    assert_eq!(duplicate["data"]["state"], "checking");
    assert_eq!(duplicate["data"], status(fixture));
    assert_eq!(duplicate["data"], active);
    first.send(Err(QUERY_FAILURE)).unwrap();
    let failed = wait_for(fixture, "failed");
    assert_eq!(failed["trace"], active["trace"]);
    let failure = fixture.verify_check_trace(&failed, Some("lookup_failed"), None);
    assert!(!failure.to_string().contains(QUERY_FAILURE));
    assert_eq!(failed["reason"], QUERY_FAILURE);
    assert_eq!(failed["latest_version"], Value::Null);
    fixture.owner.verify_update_release_link(true);
    read_only();

    let newer = "9000.1.0";
    let next = begin();
    let second = status(fixture);
    assert_ne!(active["trace"], second["trace"]);
    next.send(Ok(release(newer, true))).unwrap();
    let available = wait_for(fixture, "update_available");
    assert_eq!(available["trace"], second["trace"]);
    let success = fixture.verify_check_trace(&available, Some("update_available"), Some(newer));
    assert_eq!(available["latest_version"], newer);
    assert_eq!(available["latest_version_stale"], false);
    assert_eq!(available["reason"], Value::Null);
    assert_eq!(available, status(fixture));
    read_only();

    let moved = folder.join("Applications/Moved-private-fixture.app");
    fs::rename(&installed, &moved).unwrap();
    let refusal = fixture.call(CHECK, 7);
    let rejected = wait_for(fixture, "failed");
    assert_eq!(refusal["error"]["code"], "unsupported");
    assert_eq!(refusal["data"], rejected);
    assert_ne!(
        rejected["trace"]["trace_id"],
        available["trace"]["trace_id"]
    );
    assert_eq!(rejected["reason"], "请使用应用程序目录中的 VoicePort.app。");
    assert_eq!(rejected["latest_version"], newer);
    assert_eq!(rejected["latest_version_stale"], true);
    let invalid = fixture.verify_check_trace(&rejected, Some("unsupported_installation"), None);
    fixture.owner.verify_invalid_update_location(&host);
    read_only();
    fs::rename(&moved, &installed).unwrap();

    // A missing final row must not prevent recovery of the live offer.
    let pending_end = begin();
    let recovering = status(fixture);
    let recovery_id = recovering["trace"]["trace_id"].as_str().unwrap();
    let start_only = fixture.verify_check_trace(&recovering, None, None);
    let held = fs::File::open(
        voiceport_control::trace::update::Journal::for_socket(&fixture.socket).lock_path(),
    )
    .unwrap();
    held.try_lock().unwrap();
    pending_end.send(Ok(release(newer, true))).unwrap();
    let recovered = wait_for(fixture, "update_available");
    assert_eq!(recovered["trace"]["trace_id"], recovery_id);
    assert_eq!(recovered["trace"]["write_failed"], true);
    assert_eq!(recovered["latest_version_stale"], false);
    assert_eq!(recovered["reason"], Value::Null);
    fixture.owner.verify_update_trace_field(Some(recovery_id));
    let download = actions[1].downcast_ref::<NSButton>().unwrap();
    assert!(download.isEnabled() && !download.isHidden());
    let trace = &["app", "update", "trace", recovery_id];
    assert_eq!(fixture.call(trace, 4)["error"]["code"], "busy");
    drop(held);
    assert_eq!(fixture.call(trace, 0)["data"], start_only);
    println!(
        "PASS invalid location, rejected stale download, recovered offer and missing final trace row"
    );

    let refresh = begin();
    let checking = status(fixture);
    assert_eq!(checking["latest_version"], newer);
    assert_eq!(checking["latest_version_stale"], true);
    assert_eq!(checking["last_check_state"], "update_available");
    refresh.send(Err(QUERY_FAILURE)).unwrap();
    let stale = wait_for(fixture, "failed");
    assert_eq!(stale["latest_version"], newer);
    assert_eq!(stale["latest_version_stale"], true);
    assert_eq!(stale["reason"], QUERY_FAILURE);
    fixture.verify_check_trace(&stale, Some("lookup_failed"), None);
    assert!(download.isEnabled() && !download.isHidden());
    assert_eq!(
        fixture.owner.quick_update_badge_title(),
        Some(ns_string!("检查失败"))
    );
    assert_eq!(stale, status(fixture));
    read_only();

    drop(begin());
    let interrupted = wait_for(fixture, "failed");
    fixture.verify_check_trace(&interrupted, Some("interrupted"), None);

    // Losing the start to a busy journal must not prevent a successful check.
    let lock = fs::File::open(
        voiceport_control::trace::update::Journal::for_socket(&fixture.socket).lock_path(),
    )
    .unwrap();
    lock.try_lock().unwrap();
    let pending = begin();
    let partial = status(fixture);
    assert_eq!(partial["trace"]["write_failed"], true);
    drop(lock);
    pending.send(Ok(release(version, true))).unwrap();
    let current = wait_for(fixture, "up_to_date");
    assert_eq!(current["trace"], partial["trace"]);
    let id = current["trace"]["trace_id"].as_str().unwrap();
    fixture.owner.verify_update_trace_field(Some(id));
    let report = fixture.call(&["app", "update", "trace", id], 0);
    assert_eq!(report["data"]["start_retained"], false);
    assert_eq!(report["data"]["events"][0]["outcome"], "up_to_date");
    assert_eq!(current["latest_version"], version);
    assert_eq!(current["latest_version_stale"], false);
    assert_eq!(current["reason"], Value::Null);
    fixture.owner.verify_update_release_link(false);

    for origin in ["manual_check", "automatic_check"] {
        if origin == "manual_check" {
            let check = actions[0].downcast_ref::<NSButton>().unwrap();
            unsafe { check.performClick(None) };
        } else {
            fixture.owner.start_update_check(false);
        }
        received
            .recv_timeout(LIMIT)
            .unwrap()
            .send(Ok(release("0.0.1", true)))
            .unwrap();
        let local = wait_for(fixture, "local_newer");
        assert_eq!(local["latest_version"], "0.0.1");
        let id = local["trace"]["trace_id"].as_str().unwrap();
        fixture.owner.verify_update_trace_field(Some(id));
        let reply = fixture.call(&["app", "update", "trace", id], 0);
        assert_eq!(reply["data"]["events"][0]["origin"], origin);
        assert_eq!(reply["data"]["events"][1]["outcome"], "local_newer");
    }
    begin().send(Ok(release(newer, false))).unwrap();
    let incompatible = wait_for(fixture, "incompatible");
    assert_eq!(incompatible["latest_version"], newer);
    fixture.verify_check_trace(&incompatible, Some("incompatible"), Some(newer));
    assert_eq!(incompatible["reason"], "此版本缺少 macOS arm64 更新包。");
    fixture.owner.verify_update_release_link(true);
    begin().send(Ok(release(newer, true))).unwrap();
    let candidate = wait_for(fixture, "update_available");
    assert_eq!(candidate["trace"]["operation"], "check");
    drop(host);
    let [first_id, retry_id] = fixture.owner.verify_update_progress_views(newer, || {
        fs::rename(&installed, &moved).unwrap();
        let ready = fixture.call(CHECK, 7);
        assert_eq!(ready["data"]["state"], "ready_to_install");
        assert_eq!(ready["data"]["last_check_state"], "failed");
        fixture.verify_check_trace(&ready["data"], Some("unsupported_installation"), None);
        fs::rename(&moved, &installed).unwrap();
    });
    read_only();
    assert_eq!(fs::read(&marker).unwrap(), b"old fixture bundle");
    assert_eq!(fs::read_dir(&installed).unwrap().count(), 1);
    assert_eq!(
        fs::read_dir(folder.join("Applications")).unwrap().count(),
        1
    );
    assert!(!fixture.owner.ivars().quitting.get());
    assert!(fixture.owner.ivars().update_commit.borrow().is_none());
    println!(
        "PASS production update IPC: versions, explicit lookup, duplicate busy, cached stale after refresh failure, no update, local newer, incompatible release, read-only status and untouched fixture bundle"
    );
    let [first, retry] = [&first_id, &retry_id].map(|key| {
        let report = fixture.call(&["app", "update", "trace", key], 0)["data"].clone();
        assert_eq!(report["trace_id"], key.as_str());
        assert_eq!(
            report["events"][0]["check_id"],
            candidate["trace"]["trace_id"]
        );
        assert_eq!(report["events"][0]["event"], "download_started");
        assert!(!report.to_string().contains("合成夹具"));
        report
    });
    let stages: Vec<_> = first["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["stage"].as_str())
        .collect();
    assert_eq!(
        stages,
        [
            "attempt_started",
            "first_body",
            "progress",
            "stalled",
            "resumed",
            "body_complete",
            "attempt_finished"
        ]
    );
    assert_eq!(first["events"][0]["retry_of"], Value::Null);
    assert_eq!(
        first["events"].as_array().unwrap().last().unwrap()["event"],
        "failed"
    );
    assert_eq!(retry["events"][0]["retry_of"], first_id);
    let rows = retry["events"].as_array().unwrap();
    assert_eq!(rows[rows.len() - 2]["event"], "auto_install_cancelled");
    assert_eq!(rows.last().unwrap()["event"], "ready");
    println!(
        "PASS update operation IDs link the candidate, failure, manual retry and cancelled auto-install"
    );
    assert!(rows.iter().all(|row| row["trace_id"] == retry_id));
    assert_eq!(retry["install_ids"].as_array().unwrap().len(), 4);
    assert!(first.get("install_ids").is_none());
    [failure, success, invalid, start_only, first, retry]
}

pub(super) fn verify_manual_installs(fixture: &Fixture<'_>, other: &Fixture<'_>, download: &Value) {
    let source = &download["trace_id"];
    let ids = download["install_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 4);
    for (i, id) in ids.iter().enumerate() {
        assert!(!ids[..i].contains(id));
        let command = &["app", "update", "trace", id.as_str().unwrap()];
        let install = fixture.call(command, 0)["data"].clone();
        assert_eq!(other.call(command, 6)["error"]["code"], "not_found");
        assert_eq!(&install["trace_id"], id);
        let rows = install["events"].as_array().unwrap();
        assert!(rows.iter().all(|row| &row["trace_id"] == id));
        assert_eq!(rows[0]["event"], "install_started");
        assert_eq!(&rows[0]["download_id"], source);
        if i == 0 || i == 3 {
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[1]["event"], "handoff");
            assert_eq!(rows[2]["event"], "failed");
            assert_eq!(rows[2]["reason"], "handoff");
        } else {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1]["event"], "install_deferred");
        }
        println!("offline {source} -> {id} {}", rows.last().unwrap()["event"]);
    }
    println!(
        "PASS saved download ID locates one-click install, two deferrals and explicit discard after socket removal"
    );
}
