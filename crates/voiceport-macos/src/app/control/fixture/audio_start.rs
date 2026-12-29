//! Real AppKit timer, local socket and CLI with a synthetic input and ASR worker.
use super::*;
use crate::{
    audio::{devices::fixture::Backend, inline_open_fixture},
    hotkey::{HotKeyEvent, KeyPress, Stroke},
    local_models::{CHATGPT, Catalog},
    shortcut::ShortcutMode,
    status_overlay::{CaptureStage, Stage, Visibility},
    storage::{NAMESPACE, Storage},
};
use objc2_foundation::NSDate;
use std::{collections::BTreeSet, os::unix::fs::PermissionsExt};

mod hold_reconfiguration;
mod performance;
mod ready_cue;
pub use performance::isolated_performance_baseline;

pub(super) fn pump() {
    let end = NSDate::dateWithTimeIntervalSinceNow(0.012);
    NSRunLoop::currentRunLoop().runUntilDate(&end);
}

pub(super) fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !predicate() {
        assert!(Instant::now() < deadline, "audio fixture deadline elapsed");
        pump();
    }
}

fn phase(fixture: &Fixture<'_>, expected: Phase) {
    until(|| {
        let mut matched = false;
        fixture
            .owner
            .with_controller(|c| matched = c.state.phase == expected);
        matched
    });
}

fn released(fixture: &Fixture<'_>) {
    until(|| {
        let mut idle = false;
        fixture
            .owner
            .with_controller(|c| idle = !c.audio_input_busy());
        idle
    });
}

fn sampled(fixture: &Fixture<'_>) {
    until(|| {
        let mut sampled = false;
        fixture
            .owner
            .with_controller(|c| sampled = c.capture_level().is_some());
        sampled
    });
}

pub(super) fn cli_start(fixture: &Fixture<'_>) -> String {
    cli_start_reply(fixture)["data"]["operation"]
        .as_str()
        .unwrap()
        .into()
}

fn cli_start_reply(fixture: &Fixture<'_>) -> Value {
    let reply = fixture.call(&["dictation", "start", "--source", CHATGPT], 0);
    assert_eq!(reply["data"]["state"], "permissions");
    assert_eq!(reply["data"]["delivery"], "none");
    reply
}

fn binding_retry(
    fixture: &Fixture<'_>,
    backend: &Backend,
    asr: &crate::controller::AudioFixtureAsr,
) {
    use objc2_core_audio::kAudioHardwareIllegalOperationError as REJECTED;
    use voiceport_control::CaptureSignal;

    let owner = &fixture.owner;
    let stroke = Stroke::fixture_stroke(270);
    let (edges, incoming) = std::sync::mpsc::channel();
    owner.ivars().hotkey_rx.replace(Some(incoming));
    owner.ivars().shortcut_mode.set(ShortcutMode::Toggle);
    let press = || {
        edges
            .send(HotKeyEvent::Press(KeyPress {
                binding: None,
                stroke,
                at: Instant::now(),
                application: None,
                target: None,
            }))
            .unwrap();
    };
    owner.with_controller(|c| c.microphone_uid = None);
    for revoke_permission in [true, false] {
        let before = backend.counts();
        backend.reject_next_binding(REJECTED);
        let (resume, rejected) = backend.block_rejected_binding();
        let operation = cli_start(fixture);
        until(|| rejected.try_recv().is_ok());
        if revoke_permission {
            backend.set_authorized(false);
        } else {
            backend.set_default(2);
        }
        resume.send(()).unwrap();
        phase(fixture, Phase::Failed);
        released(fixture);
        assert_eq!(
            backend.counts(),
            (before.0 + 1, before.1, before.2, before.3)
        );
        let status = fixture.call(&["status"], 0);
        let capture = &status["data"]["audio_capture"];
        let result = fixture.call(&["dictation", "result", &operation], 1);
        assert_eq!(result["data"]["capture_failure"]["fault"], capture["fault"]);
        assert!(result["data"].get("transcription_failure").is_none());
        assert_eq!(result["data"]["trace_id"], capture["attempt"]);
        assert_eq!(
            result["data"]["capture_failure"]["attempt"],
            capture["attempt"]
        );
        assert!(capture["fault"].get("system_error").is_none());
        let row = journal(&fixture.socket)
            .into_iter()
            .find(|row| row["attempt"] == capture["attempt"] && row["event"] == "failure")
            .unwrap();
        assert!(row.get("system_error").is_none());
        owner.with_controller(|c| {
            assert!(c.message.contains(if revoke_permission {
                "麦克风权限"
            } else {
                "麦克风已变化"
            }));
        });
        backend.set_authorized(true);
        backend.set_default(1);
        asr.assert_no_job();
    }
    println!(
        "audio-start binding retry: permission and identity verification omit the earlier native error"
    );
    backend.reject_next_binding(REJECTED);
    backend.reject_next_binding(REJECTED);
    let before = backend.counts();
    press();
    until(|| backend.counts().0 == before.0 + 2);
    phase(fixture, Phase::Failed);
    released(fixture);
    let status = fixture.call(&["status"], 0);
    let capture = &status["data"]["audio_capture"];
    let fault = &capture["fault"];
    assert_eq!(fault["stage"], "opening");
    assert_eq!(fault["outcome"], "failed");
    assert_eq!(fault["system_error"]["domain"], "NSOSStatusErrorDomain");
    assert_eq!(fault["system_error"]["code"], REJECTED);
    let logged = journal(&fixture.socket)
        .into_iter()
        .find(|record| record["attempt"] == capture["attempt"] && record["event"] == "failure")
        .unwrap();
    assert_eq!(logged["system_error"], fault["system_error"]);
    let trace = &status["data"]["input"]["trace"];
    assert_eq!(trace["trace_id"], capture["attempt"]);
    assert_eq!(trace["generation"], logged["generation"]);
    let rows = fixture.call(
        &["dictation", "trace", trace["trace_id"].as_str().unwrap()],
        0,
    );
    let rows = rows["data"]["events"].as_array().unwrap();
    assert_eq!(rows[0]["event"], "triggered");
    assert!(rows.contains(&logged));
    assert!(
        rows.iter()
            .all(|row| row["event"] != "transcription_started")
    );
    assert_eq!(
        backend.counts(),
        (before.0 + 2, before.1, before.2, before.3)
    );
    asr.assert_no_job();

    backend.reject_next_binding(REJECTED);
    let first = backend.block_next_open();
    let retry = backend.block_next_open();
    let baseline_references = backend.references();
    first.send(true).unwrap();
    press();
    until(|| backend.counts().0 == before.0 + 4);
    let mut cancelled_generation = 0;
    owner.with_controller(|c| cancelled_generation = c.state.generation());
    press();
    phase(fixture, Phase::Idle);
    owner.with_controller(|c| {
        assert!(!c.audio_input_busy());
        assert!(c.audio_release_notice().is_none());
    });
    let cancelled = fixture.call(&["status"], 0);
    assert_eq!(cancelled["data"]["audio_input_busy"], false);
    assert_eq!(cancelled["data"]["opening_microphone"], false);
    assert_eq!(cancelled["data"]["state"], "idle");
    assert!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
        "the released slot allows a microphone query before the blocked open returns"
    );
    retry.send(true).unwrap();
    until(|| backend.references() <= baseline_references);
    assert_eq!(
        backend.counts(),
        (before.0 + 4, before.1, before.2, before.3)
    );
    asr.assert_no_job();

    owner.with_controller(|c| c.microphone_uid = Some("fixture-2".into()));
    backend.reject_next_binding(REJECTED);
    press();
    phase(fixture, Phase::Recording);
    sampled(fixture);
    let mut generation = 0;
    owner.with_controller(|c| {
        generation = c.state.generation();
        assert_ne!(generation, cancelled_generation);
        assert!(
            c.capture_level()
                .is_some_and(|level| (1..4).contains(&level))
        );
        owner
            .ivars()
            .overlay
            .borrow_mut()
            .fixture_assume_presented(c.overlay_snapshot());
    });
    // Debug fixture refresh disables the HUD, without changing preferences or
    // displaying a real panel. Repeating the refresh must not log a second edge.
    owner.refresh();
    owner.refresh();
    let recording = fixture.call(&["status"], 0);
    let id = recording["data"]["input"]["trace"]["trace_id"]
        .as_str()
        .unwrap();
    let before_stop = fixture.call(&["dictation", "trace", id], 0);
    let rows = before_stop["data"]["events"].as_array().unwrap();
    let hidden: Vec<_> = rows
        .iter()
        .filter(|row| row["event"] == "overlay_hidden")
        .collect();
    assert_eq!(hidden.len(), 1);
    assert_eq!(hidden[0]["attempt"], id);
    assert_eq!(hidden[0]["generation"], generation);
    assert_eq!(hidden[0]["reason"], "disabled");
    assert_eq!(hidden[0]["recording"], true);
    assert!(rows.iter().all(|row| row["event"] != "stop_requested"));
    // The fixture freezes its periodic PCM at open; inject fresh PCM into
    // the live tap at the rate of fixture device 2 instead of changing it.
    for _ in 0..4 {
        backend.deliver_pcm(16_000.0, 960, 0.8);
    }
    owner.with_controller(|c| {
        assert_eq!(c.state.generation(), generation);
        assert_eq!(c.state.phase, Phase::Recording);
        assert_eq!(c.capture_level(), Some(4));
    });
    asr.stale_reply(cancelled_generation);
    press();
    until(|| asr.complete(generation));
    phase(fixture, Phase::Ready);
    released(fixture);
    owner.with_controller(|c| {
        let diagnostics = c.gui_dictation_diagnostics().unwrap();
        let capture = diagnostics.capture.unwrap();
        assert_eq!(capture.generation, generation);
        assert_eq!(capture.signal, CaptureSignal::Signal);
        assert!(diagnostics.timings.capture_first_frame_ms.is_some());
        assert_eq!(c.transcript, "Synthetic capture result");
        c.microphone_uid = None;
    });
    let finished = fixture.call(&["dictation", "trace", id], 0);
    let rows = finished["data"]["events"].as_array().unwrap();
    let position = |event| rows.iter().position(|row| row["event"] == event).unwrap();
    let stop = position("stop_requested");
    let sealed = position("capture_sealed");
    assert!(position("capture_started") < position("overlay_hidden"));
    assert!(position("overlay_hidden") < stop && stop < sealed);
    assert_eq!(rows[stop]["source"], "shortcut_toggle");
    assert_eq!(rows[sealed]["outcome"], "completed");
    assert!(rows[sealed]["summary"]["observed_frames"].as_u64().unwrap() > 0);
    assert_eq!(rows[position("transcription")]["state"], "completed");
    println!(
        "capture-stop trace: one offscreen hide, fresh PCM afterward, explicit stop and completed audio"
    );
    asr.assert_no_job();
    assert_eq!(
        backend.counts(),
        (before.0 + 6, before.1 + 1, before.2 + 1, before.3 + 1)
    );
    println!(
        "audio-start binding rejection: bounded retry, cancellation, release, one signal and ASR job"
    );
}

fn operation_trace_failures(
    fixture: &Fixture<'_>,
    backend: &Backend,
    asr: &crate::controller::AudioFixtureAsr,
) {
    let owner = &fixture.owner;
    let (edges, incoming) = std::sync::mpsc::channel();
    owner.ivars().hotkey_rx.replace(Some(incoming));
    owner.ivars().shortcut_mode.set(ShortcutMode::Toggle);
    let press = |sequence| {
        edges
            .send(HotKeyEvent::Press(KeyPress {
                binding: None,
                stroke: Stroke::fixture_stroke(sequence),
                at: Instant::now(),
                application: None,
                target: None,
            }))
            .unwrap();
    };
    let status = || fixture.call(&["status"], 0)["data"].clone();
    let export = |id: &str| fixture.call(&["dictation", "trace", id], 0)["data"].clone();
    owner.with_controller(|c| c.automatic = false);

    backend.set_samples(0, 0.);
    press(400);
    phase(fixture, Phase::Recording);
    phase(fixture, Phase::Failed);
    released(fixture);
    let failed = status();
    let id = failed["input"]["trace"]["trace_id"].as_str().unwrap();
    assert_eq!(failed["audio_capture"]["attempt"], id);
    let frame_failure = export(id);
    let rows = frame_failure["events"].as_array().unwrap();
    let fault = rows.iter().find(|row| row["event"] == "failure").unwrap();
    let progress = &fault["startup"];
    assert!(progress["attached_ms"].is_u64());
    assert!(progress["first_frame_ms"].is_null());
    assert_eq!(fault["generation"], failed["audio_capture"]["generation"]);
    assert!(rows.iter().any(|row| row["event"] == "capture_started"));
    assert!(
        rows.iter()
            .any(|row| row["event"] == "failure" && row["stage"] == "first_frame")
    );
    assert!(
        rows.iter()
            .all(|row| row["event"] != "transcription_started")
    );
    asr.assert_no_job();

    backend.set_samples(1024, 0.125);
    press(401);
    phase(fixture, Phase::Recording);
    sampled(fixture);
    let started = status();
    let trace = &started["input"]["trace"];
    let id = trace["trace_id"].as_str().unwrap();
    let generation = trace["generation"].as_u64().unwrap();
    press(402);
    until(|| asr.fail(generation));
    phase(fixture, Phase::Failed);
    released(fixture);
    let transcription = export(id);
    let rows = transcription["events"].as_array().unwrap();
    assert!(
        !transcription
            .to_string()
            .contains("Synthetic transcription failure")
    );
    let position = |event| rows.iter().position(|row| row["event"] == event).unwrap();
    assert!(position("stop_requested") < position("capture_sealed"));
    assert!(position("capture_sealed") < position("transcription_started"));
    assert_eq!(
        rows[position("transcription")]["reason"],
        "transcription_failed"
    );
    assert_eq!(rows[position("recovery_available")]["incomplete"], false);
    let jobs = fixture.call(&["gui-jobs", "list"], 0);
    let jobs = &jobs["data"];
    let instance = jobs["instance"].as_str().unwrap();
    let old_generation = generation.to_string();
    assert_eq!(jobs["dictation"]["retry"]["generation"], generation);
    assert_eq!(jobs["dictation"]["retry"]["source"], CHATGPT);
    assert_eq!(jobs["dictation"]["retry"]["destination"]["kind"], "chatgpt");
    let retry = [
        "gui-jobs",
        "dictation-retry",
        instance,
        &old_generation,
        "--confirm",
    ];
    assert_eq!(
        fixture.call(&retry, 5)["error"]["code"],
        "confirmation_required"
    );
    asr.assert_no_job();
    let mut confirmed = retry.to_vec();
    confirmed.push("--accept-upload");
    let accepted = fixture.call(&confirmed, 0);
    assert_eq!(accepted["data"]["retry_of_generation"], generation);
    let retried = status();
    let retry = &retried["input"]["trace"];
    assert_eq!(retry["trace_id"], id);
    let retried_generation = retry["generation"].as_u64().unwrap();
    assert!(retried_generation > generation);
    assert_eq!(accepted["data"]["generation"], retried_generation);
    assert_eq!(fixture.call(&confirmed, 6)["error"]["code"], "not_found");
    asr.stale_reply(generation);
    until(|| asr.complete(retried_generation));
    phase(fixture, Phase::Ready);
    let read = fixture.call(
        &[
            "gui-jobs",
            "dictation-result",
            instance,
            &retried_generation.to_string(),
        ],
        0,
    );
    assert_eq!(read["data"]["text"], "Synthetic capture result");
    let retried = export(id);
    let rows = retried["events"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["event"] == "retry_requested" && row["generation"] == retried_generation));
    assert!(rows.iter().any(|row| row["event"] == "result_ready"
        && row["kind"] == "retry"
        && row["generation"] == retried_generation));
    assert_eq!(
        &rows[..transcription["events"].as_array().unwrap().len()],
        transcription["events"].as_array().unwrap()
    );

    press(405);
    phase(fixture, Phase::Recording);
    sampled(fixture);
    let active = status();
    let cancelled_id = active["input"]["trace"]["trace_id"].as_str().unwrap();
    assert_ne!(cancelled_id, id);
    assert_eq!(active["audio_input_busy"], true);
    owner.cancel_action(objc2::sel!(cancel:), None);
    phase(fixture, Phase::Idle);
    released(fixture);
    let cancelled = status();
    assert_eq!(cancelled["pid"], active["pid"]);
    assert_eq!(cancelled["audio_input_busy"], false);
    assert_eq!(cancelled["input"]["trace"]["trace_id"], cancelled_id);
    assert_eq!(
        cancelled["input"]["gui_receipt"]["transcription"],
        "cancelled"
    );
    let cancelled = export(cancelled_id);
    let cancelled_rows = cancelled["events"].as_array().unwrap();
    let event = |name| {
        cancelled_rows
            .iter()
            .find(|row| row["event"] == name)
            .unwrap()
    };
    assert_eq!(event("transcription")["state"], "cancelled");
    let sealed = event("capture_sealed");
    assert_eq!(sealed["outcome"], "cancelled");
    assert_eq!(sealed["summary"]["signal"], "unknown");
    assert_eq!(sealed["summary"]["callbacks"], serde_json::Value::Null);
    assert_eq!(
        sealed["summary"]["observed_frames"],
        serde_json::Value::Null
    );
    assert_eq!(sealed["first_frame_ms"], serde_json::Value::Null);
    assert_eq!(
        event("cancel_requested")["generation"],
        sealed["generation"]
    );
    assert!(cancelled_rows.iter().all(|row| !matches!(
        row["event"].as_str(),
        Some("released" | "transcription_started" | "result_ready" | "delivery_started" | "copied")
    )));
    assert_eq!(export(id), retried);
    asr.assert_no_job();

    let journal_lock = voiceport_control::trace::Journal::for_socket(&fixture.socket)
        .lock_path()
        .to_path_buf();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(journal_lock)
        .unwrap();
    held.try_lock().unwrap();
    press(403);
    phase(fixture, Phase::Recording);
    sampled(fixture);
    let started = status();
    let trace = &started["input"]["trace"];
    assert_eq!(trace["write_failed"], true);
    let generation = trace["generation"].as_u64().unwrap();
    press(404);
    until(|| asr.complete(generation));
    phase(fixture, Phase::Ready);
    released(fixture);
    assert_eq!(
        status()["input"]["gui_receipt"]["transcription"],
        "completed"
    );
    owner.with_controller(|c| assert_eq!(c.transcript, "Synthetic capture result"));
    drop(held);
    assert_eq!(
        fixture.call(
            &["dictation", "trace", trace["trace_id"].as_str().unwrap()],
            6
        )["error"]["code"],
        "not_found"
    );
    println!(
        "operation trace: first-frame fault, ASR failure and same-ID GUI CLI retry, cancellation and prior trace, and locked journal degradation passed"
    );

    press(406);
    phase(fixture, Phase::Recording);
    sampled(fixture);
    let before = backend.counts().0;
    let fail = backend.block_next_open();
    backend.set_default(2);
    backend.disconnect(1);
    until(|| backend.counts().0 == before + 1);
    fail.send(false).unwrap();
    phase(fixture, Phase::Failed);
    released(fixture);
    let offer = fixture.call(&["gui-jobs", "list"], 0);
    let fragment = &offer["data"]["dictation"]["fragment"];
    let generation = fragment["generation"].as_u64().unwrap().to_string();
    let token = fragment["token"].as_str().unwrap();
    assert_eq!(fragment["source"], CHATGPT);
    assert_eq!(fragment["requires_accept_upload"], true);
    let mut args = vec![
        "gui-jobs",
        "dictation-fragment",
        instance,
        &generation,
        token,
        "--confirm",
    ];
    assert_eq!(
        fixture.call(&args, 5)["error"]["code"],
        "confirmation_required"
    );
    args.push("--accept-upload");
    args[4] = "stale";
    assert_eq!(fixture.call(&args, 6)["error"]["code"], "not_found");
    asr.assert_no_job();
    args[4] = token;
    let accepted = fixture.call(&args, 0);
    let generation = accepted["data"]["generation"].as_u64().unwrap();
    let language = fragment["language"].as_str().unwrap();
    until(|| {
        asr.complete_checked(
            generation,
            true,
            if language == "auto" { "" } else { language },
        )
    });
    phase(fixture, Phase::Ready);
    let read = fixture.call(
        &[
            "gui-jobs",
            "dictation-result",
            instance,
            &generation.to_string(),
        ],
        0,
    );
    assert_eq!(read["data"]["text"], "Synthetic capture result");
    assert_eq!(fixture.call(&args, 6)["error"]["code"], "not_found");
    println!(
        "GUI fragment: pinned route, stale token, upload consent, panel-only recovery and explicit result passed"
    );
}

fn baseline_comparison(fixture: &Fixture<'_>, backend: &Backend) {
    let opens = backend.counts().0;
    let resume = backend.block_next_open();
    let socket = fixture.socket.clone();
    let observed = backend.clone();
    let client = thread::spawn(move || {
        let deadline = Instant::now() + LIMIT;
        while observed.counts().0 == opens {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let started = Instant::now();
        let result = voiceport_control::transport::call(&socket, Action::Status);
        let duration = started.elapsed();
        resume.send(true).unwrap();
        (result, duration)
    });
    let completed = std::rc::Rc::new(Cell::new(false));
    let called = completed.clone();
    let input = backend.clone();
    let block = block2::RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| {
        inline_open_fixture(input.clone());
        called.set(true);
    });
    let timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.01, false, &block) };
    until(|| completed.get());
    timer.invalidate();
    let (reply, duration) = client.join().unwrap();
    assert_eq!(reply.unwrap_err().error.unwrap().code, "timeout");
    assert!(duration >= Duration::from_secs(4));
    println!("audio-start inline comparison: status timed out at {duration:?}");
    fixture.call(&["status"], 0);
}

pub(super) fn journal(socket: &Path) -> Vec<Value> {
    let journal = voiceport_control::trace::Journal::for_socket(socket);
    let path = journal.current_path();
    let metadata = std::fs::symlink_metadata(path).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    assert!(metadata.len() <= 1024 * 1024);
    std::fs::read_to_string(path)
        .unwrap()
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| matches!(record["event"].as_str(), Some("failure" | "released")))
        .inspect(|record| {
            let fields = record.as_object().unwrap();
            let mut expected = BTreeSet::from([
                "schema",
                "event",
                "attempt",
                "generation",
                "origin",
                "stage",
                "elapsed_ms",
                "app_version",
                "lane_held",
                "outcome",
            ]);
            assert_eq!(record["app_version"], env!("CARGO_PKG_VERSION"));
            if let Some(build) = fields.get("app_build") {
                expected.insert("app_build");
                assert!(build.as_u64().is_some());
            }
            if let Some(startup) = fields.get("startup") {
                expected.insert("startup");
                assert_eq!(record["event"], "failure");
                assert_eq!(startup.as_object().unwrap().len(), 6);
                assert!(matches!(
                    startup["selection"].as_str(),
                    Some("preferred" | "default" | "fallback")
                ));
                for key in [
                    "selected_ms",
                    "node_ready_ms",
                    "engine_ready_ms",
                    "attached_ms",
                    "first_frame_ms",
                ] {
                    assert!(startup[key].is_u64() || startup[key].is_null());
                }
            }
            if let Some(error) = fields.get("system_error") {
                expected.insert("system_error");
                assert_eq!(error.as_object().unwrap().len(), 2);
                assert_eq!(error["domain"], "NSOSStatusErrorDomain");
                assert!(error["code"].as_i64().is_some());
                assert_eq!(record["event"], "failure");
                assert_eq!(record["outcome"], "failed");
            }
            assert_eq!(
                fields.keys().map(String::as_str).collect::<BTreeSet<_>>(),
                expected
            );
            assert_eq!(record["schema"], 1);
            assert!(uuid::Uuid::parse_str(record["attempt"].as_str().unwrap()).is_ok());
        })
        .collect()
}

fn quit_during_release(cli: &Path) {
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    let root = folder.path().canonicalize().unwrap();
    let storage = Storage::at(root.join(NAMESPACE));
    let other = storage.create_recording().unwrap();
    let payload = b"other synthetic recording";
    std::fs::write(other.path(), payload).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg(cli)
        .arg("--audio-start-quit-child")
        .arg(&root)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let exit = loop {
        if let Some(exit) = child.try_wait().unwrap() {
            break exit;
        }
        if started.elapsed() >= LIMIT {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("AppKit Quit child exceeded {LIMIT:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(exit.success(), "AppKit Quit child: {exit}");
    let remaining = std::fs::read_dir(storage.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        remaining,
        [
            other
                .path()
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_owned(),
            "owner.json".into()
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(std::fs::read(other.path()).unwrap(), payload);
    assert!(other.path().with_file_name("session.json").is_file());
    assert!(other.path().with_file_name("lease").is_file());
    let socket = root.join("ipc/control.sock");
    assert!(!socket.exists());
    let records = journal(&socket);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["event"], "failure");
    assert_eq!(record["stage"], "releasing");
    assert_eq!(record["outcome"], "timeout");
    assert_eq!(record["lane_held"], true);
    let output = std::process::Command::new(cli)
        .arg("--json")
        .arg("--socket")
        .arg(&socket)
        .args(["dictation", "trace", record["attempt"].as_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["data"]["trigger_retained"], false);
    let events = response["data"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["event"], "capture_started");
    assert_eq!(events[1]["event"], "stop_requested");
    assert_eq!(events[1]["source"], "control");
    assert_eq!(events[1]["attempt"], record["attempt"]);
    assert_eq!(events[1]["generation"], record["generation"]);
    assert!(events[2]["startup"]["first_frame_ms"].is_u64());
    assert_eq!(&events[2..], &records);
    let restarted_socket = Server::bind(&socket).unwrap();
    assert_eq!(journal(&socket), records);
    drop(restarted_socket);
    println!(
        "audio-start Quit parent: child exit={exit}, elapsed={:?}; private journal survived exit and socket rebind with no release event",
        started.elapsed()
    );
    drop(other);
    folder.close().unwrap();
    assert!(!root.exists());
    println!("audio-start Quit parent: synthetic root removed after readback");
}

pub fn isolated_audio_start_regression(
    mtm: MainThreadMarker,
    cli: &Path,
    quit_child_root: Option<&Path>,
    alert_probe: *const (),
    alert_count: fn() -> u32,
) {
    let app = NSApplication::sharedApplication(mtm);
    let folder = quit_child_root.is_none().then(|| {
        quit_during_release(cli);
        tempfile::tempdir_in("/tmp").unwrap()
    });
    let root = quit_child_root
        .unwrap_or_else(|| folder.as_ref().unwrap().path())
        .canonicalize()
        .unwrap();
    let socket = root.join("ipc/control.sock");
    let storage = Storage::at(root.join(NAMESPACE));
    let backend = Backend::new(storage.clone());
    let owner = Delegate::new(mtm);
    let (updates, _) = std::sync::mpsc::channel();
    owner.configure_update_fixture(root.clone(), root.join("unused.app"), updates);
    owner.ivars().audio_fixture_stroke.set(Some(None));
    let mut controller = Controller::new();
    controller.automatic = false;
    controller.source_id = CHATGPT.into();
    controller.catalog = Catalog {
        entries: vec![Entry {
            id: CHATGPT.into(),
            title: "Synthetic source".into(),
            detail: String::new(),
            source: Ok(SessionSource::ChatGpt),
        }],
    };
    controller.transcript = "Previous result".into();
    let asr = controller.install_audio_fixture(backend.clone());
    owner.ivars().control.borrow_mut().server = Some(Server::bind(&socket).unwrap());
    controller.set_audio_capture_socket(&socket);
    owner.ivars().controller.replace(Some(controller));
    owner.install_timer();
    let fixture = Fixture { cli, socket, owner };
    if quit_child_root.is_some() {
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        sampled(&fixture);
        let before = backend.counts();
        let (_keep_blocked, entered) = backend.block_next_release();
        let stopped = fixture.call(&["dictation", "stop", &operation], 0);
        assert_eq!(stopped["data"]["state"], "transcribing");
        until(|| entered.try_recv().is_ok());
        assert_eq!(backend.counts().3, before.3);
        let status_started = Instant::now();
        let status = fixture.call(&["status"], 0);
        let status_latency = status_started.elapsed();
        assert!(status_latency < Duration::from_secs(2));
        assert_eq!(status["data"]["audio_input_busy"], true);
        assert_eq!(status["data"]["state"], "transcribing");
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 3);
        asr.assert_no_job();
        phase(&fixture, Phase::Failed);
        let status = fixture.call(&["status"], 0);
        let capture = &status["data"]["audio_capture"];
        assert_eq!(capture["fault"]["stage"], "releasing");
        assert_eq!(capture["lane_held"], true);
        println!(
            "audio-start Quit child: Stop timed out in release, IPC={status_latency:?}; requesting AppKit termination"
        );
        app.setDelegate(Some(ProtocolObject::from_ref(&*fixture.owner)));
        app.terminate(None);
        panic!("AppKit Quit did not exit the fixture");
    }
    baseline_comparison(&fixture, &backend);

    // Same blocked initialization, with actual CLI requests through Delegate::tick.
    let first = backend.counts();
    let baseline_references = backend.references();
    let resume = backend.block_next_open();
    let operation = cli_start(&fixture);
    until(|| backend.counts().0 > first.0);
    let started = Instant::now();
    let status = fixture.call(&["status"], 0);
    let duration = started.elapsed();
    assert!(duration < Duration::from_secs(2));
    assert_eq!(status["data"]["state"], "permissions");
    assert_eq!(status["data"]["opening_microphone"], true);
    assert_eq!(status["data"]["audio_input_busy"], true);
    assert_eq!(
        fixture.call(&["microphone", "status"], 0)["data"]["active_route"],
        Value::Null
    );
    assert_eq!(
        fixture.call(&["microphone", "list"], 4)["error"]["code"],
        "busy"
    );
    for _ in 0..3 {
        assert_eq!(
            fixture.call(&["dictation", "start", "--source", CHATGPT], 4)["error"]["code"],
            "busy"
        );
    }
    assert_eq!(backend.counts().0, first.0 + 1);
    assert_eq!(
        fixture.call(&["dictation", "stop", &operation], 0)["data"]["state"],
        "idle"
    );
    assert_eq!(
        fixture.call(&["dictation", "result", &operation], 130)["error"]["code"],
        "cancelled"
    );
    let stopped = fixture.call(&["status"], 0);
    assert_eq!(stopped["data"]["audio_input_busy"], false);
    assert_eq!(stopped["data"]["opening_microphone"], false);
    assert_eq!(stopped["data"]["state"], "idle");
    let cancelled_attempt = status["data"]["audio_capture"]["attempt"].as_str().unwrap();
    assert_eq!(
        fixture.call(&["dictation", "trace", cancelled_attempt], 6)["error"]["code"],
        "not_found"
    );
    assert!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
        "cancelling the CLI opening releases the slot while the native open stays blocked"
    );
    resume.send(true).unwrap();
    until(|| backend.references() <= baseline_references);
    assert!(
        !fixture.call(&["status"], 0)["data"]["audio_input_busy"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(backend.counts(), (first.0 + 1, first.1, first.2, first.3));
    fixture
        .owner
        .with_controller(|c| assert_eq!(c.transcript, "Previous result"));
    assert!(!storage.path().exists());
    asr.assert_no_job();
    println!(
        "audio-start asynchronous: status replied in {duration:?}; repeat, stop and late return checked"
    );

    // After Prepared was accepted, pause in the last default-route query.
    // Both cancellation and expiry must revoke the already-created cache and
    // abandon the slot while the worker still finishes its native call.
    for cancel in [true, false] {
        let first = backend.counts();
        let baseline_references = backend.references();
        let resume_open = backend.block_next_open();
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 == first.0 + 1);
        let (resume_query, entered) = backend.block_next_default_query();
        resume_open.send(true).unwrap();
        until(|| entered.try_recv().is_ok());
        assert_eq!(backend.counts().2, first.2);
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 2);
        let started = Instant::now();
        let status = fixture.call(&["status"], 0);
        let latency = started.elapsed();
        assert!(latency < Duration::from_secs(2));
        assert_eq!(status["data"]["opening_microphone"], true);
        assert_eq!(status["data"]["audio_capture"]["stage"], "starting");
        let (expected, stage) = if cancel {
            assert_eq!(
                fixture.call(&["dictation", "stop", &operation], 0)["data"]["state"],
                "idle"
            );
            assert_eq!(
                fixture.call(&["dictation", "result", &operation], 130)["error"]["code"],
                "cancelled"
            );
            (Phase::Idle, "cancel")
        } else {
            phase(&fixture, Phase::Failed);
            let result = fixture.call(&["dictation", "result", &operation], 1);
            assert_eq!(result["data"]["retry_available"], false);
            assert_eq!(
                result["data"]["capture_failure"]["fault"]["stage"],
                "starting"
            );
            assert_eq!(result["error"]["message"], "启动录音超时，本轮未开始录音。");
            let failed = fixture.call(&["status"], 0);
            assert_eq!(failed["data"]["audio_input_busy"], false);
            let capture = &failed["data"]["audio_capture"];
            assert_eq!(capture["stage"], "released");
            assert_eq!(capture["lane_held"], false);
            assert_eq!(capture["fault"]["stage"], "starting");
            assert_eq!(capture["fault"]["outcome"], "timeout");
            let attempt = capture["attempt"].as_str().unwrap();
            let trace = fixture.call(&["dictation", "trace", attempt], 0);
            assert!(
                trace["data"]["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| {
                        row["event"] != "stop_requested" && row["event"] != "capture_sealed"
                    })
            );
            (Phase::Failed, "timeout")
        };
        if cancel {
            let cancelled = fixture.call(&["status"], 0);
            assert_eq!(cancelled["data"]["audio_input_busy"], false);
            assert_eq!(cancelled["data"]["opening_microphone"], false);
            assert!(
                fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
                "cancelling a starting capture abandons the slot before the worker returns"
            );
        } else {
            assert_eq!(
                fixture.call(&["microphone", "list"], 0)["data"]["devices"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
        resume_query.send(()).unwrap();
        if !cancel {
            until(|| backend.counts().3 == first.3 + 1);
        }
        until(|| backend.references() <= baseline_references);
        phase(&fixture, expected);
        assert_eq!(
            backend.counts(),
            (first.0 + 1, first.1 + 1, first.2, first.3 + 1)
        );
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
        fixture
            .owner
            .with_controller(|c| assert_eq!(c.transcript, "Previous result"));
        asr.assert_no_job();
        println!(
            "audio-start post-commit {stage}: IPC={latency:?}, no late attachment, cache or ASR"
        );
    }

    // Actual Hold edge routing, with a synthetic HUD/HID sample and no registration.
    let owner = &fixture.owner;
    owner.ivars().shortcut_mode.set(ShortcutMode::Hold);
    let (edges, incoming) = std::sync::mpsc::channel();
    owner.ivars().hotkey_rx.replace(Some(incoming));
    let listener = owner.dictation_hotkey(edges, |_| panic!("panel-only fixture cannot capture"));
    let stroke = Stroke::fixture_stroke(1);
    owner.ivars().audio_fixture_stroke.set(Some(Some(stroke)));
    let first = backend.counts();
    let resume = backend.block_next_open();
    listener.fixture_press(KeyPress {
        binding: None,
        stroke,
        at: Instant::now(),
        application: None,
        target: None,
    });
    until(|| backend.counts().0 > first.0);
    let mut visibility = Visibility::default();
    let mut opening = None;
    owner.with_controller(|c| {
        let snapshot = c.overlay_snapshot();
        assert_eq!(snapshot.stage, Some(Stage::Capture(CaptureStage::Opening)));
        assert_eq!(visibility.observe(snapshot, true), snapshot.stage);
        assert_eq!(c.audio_release_notice(), None);
        opening = Some(snapshot);
    });
    owner.ivars().audio_fixture_stroke.set(Some(None));
    listener.fixture_release(stroke);
    phase(&fixture, Phase::Idle);
    owner.with_controller(|c| {
        assert_eq!(visibility.observe(c.overlay_snapshot(), true), None);
        assert_eq!(visibility.observe(opening.unwrap(), true), None);
        assert!(!c.audio_input_busy());
        assert_eq!(c.audio_release_notice(), None);
    });
    let cancelled = fixture.call(&["status"], 0);
    assert_eq!(cancelled["data"]["state"], "idle");
    assert_eq!(cancelled["data"]["opening_microphone"], false);
    assert_eq!(cancelled["data"]["audio_input_busy"], false);
    assert!(cancelled["data"]["audio_capture"].is_null());
    assert!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
        "the released slot allows a microphone query before the blocked open returns"
    );
    let total_records = journal(&fixture.socket).len();
    let held_references = backend.references();
    resume.send(true).unwrap();
    until(|| backend.references() < held_references);
    owner.with_controller(|c| {
        assert_eq!(c.audio_release_notice(), None);
        assert_eq!(c.overlay_snapshot().stage, None);
        assert_eq!(c.transcript, "Previous result");
        assert!(!c.audio_input_busy());
    });
    assert_eq!(journal(&fixture.socket).len(), total_records);
    assert_eq!(backend.counts(), (first.0 + 1, first.1, first.2, first.3));
    asr.assert_no_job();
    owner.ivars().shortcut_mode.set(ShortcutMode::Toggle);
    println!("audio-start Hold: key-up cancelled during initialization with zero attachment");

    let first = backend.counts();
    let baseline_references = backend.references();
    let resume = backend.block_next_open();
    let toggle = || {
        listener.fixture_press(KeyPress {
            binding: None,
            stroke,
            at: Instant::now(),
            application: None,
            target: None,
        })
    };
    toggle();
    until(|| backend.counts().0 > first.0);
    toggle();
    phase(&fixture, Phase::Idle);
    let cancelled = fixture.call(&["status"], 0);
    assert_eq!(cancelled["data"]["audio_input_busy"], false);
    assert_eq!(cancelled["data"]["opening_microphone"], false);
    assert_eq!(cancelled["data"]["state"], "idle");
    assert!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
        "the released slot allows a microphone query before the blocked open returns"
    );
    resume.send(true).unwrap();
    until(|| backend.references() <= baseline_references);
    assert_eq!(backend.counts(), (first.0 + 1, first.1, first.2, first.3));
    asr.assert_no_job();
    println!("audio-start Toggle: second shortcut cancelled during initialization");

    // Cancellation during a blocked input-node open releases the shared slot
    // before the late worker returns. The next capture can start immediately,
    // and the orphaned return cannot clear its reservation or add diagnostics.
    backend.set_samples(1024, 0.125);
    let first = backend.counts();
    let baseline_references = backend.references();
    let old_open = backend.block_next_open();
    toggle();
    until(|| backend.counts().0 == first.0 + 1);
    let opening = fixture.call(&["status"], 0);
    assert_eq!(opening["data"]["state"], "permissions");
    assert_eq!(opening["data"]["opening_microphone"], true);
    assert_eq!(opening["data"]["audio_input_busy"], true);
    assert_eq!(opening["data"]["audio_capture"]["stage"], "input_node");
    assert_eq!(opening["data"]["audio_capture"]["origin"], "shortcut");
    let attempt = opening["data"]["audio_capture"]["attempt"]
        .as_str()
        .unwrap()
        .to_owned();
    let trace_id = opening["data"]["input"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(trace_id, attempt);
    toggle();
    phase(&fixture, Phase::Idle);
    let cancelled = fixture.call(&["status"], 0);
    assert_eq!(cancelled["data"]["state"], "idle");
    assert_eq!(cancelled["data"]["opening_microphone"], false);
    assert_eq!(cancelled["data"]["audio_input_busy"], false);
    assert!(cancelled["data"]["audio_capture"].is_null());
    assert_eq!(cancelled["data"]["input"]["trace"]["trace_id"], trace_id);
    let trace = fixture.call(&["dictation", "trace", &trace_id], 0);
    let rows = trace["data"]["events"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["event"] == "triggered"));
    let stopped = rows
        .iter()
        .find(|row| row["event"] == "stop_requested")
        .expect("the second shortcut must request stop while opening");
    assert_eq!(stopped["source"], "shortcut_toggle");
    assert!(rows.iter().any(|row| row["event"] == "cancel_requested"));
    let sealed = rows
        .iter()
        .find(|row| row["event"] == "capture_sealed")
        .expect("opening cancel must seal the GUI capture");
    assert_eq!(sealed["outcome"], "cancelled");
    assert_eq!(sealed["summary"]["signal"], "unknown");
    assert_eq!(sealed["first_frame_ms"], Value::Null);
    assert!(rows.iter().all(|row| row["event"] != "capture_started"));
    assert!(
        rows.iter()
            .all(|row| row["event"] != "transcription_started")
    );
    assert!(rows.iter().all(|row| row["event"] != "released"));
    let total_records = journal(&fixture.socket).len();
    assert_eq!(
        journal(&fixture.socket)
            .iter()
            .filter(|row| row["attempt"] == attempt.as_str())
            .count(),
        0,
        "ordinary opening cancel writes no failure or released record"
    );
    assert!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"].is_array(),
        "the released slot allows a microphone query before the blocked open returns"
    );

    let next_open = backend.block_next_open();
    toggle();
    until(|| backend.counts().0 == first.0 + 2);
    let next = fixture.call(&["status"], 0);
    assert_eq!(next["data"]["opening_microphone"], true);
    assert_eq!(next["data"]["audio_input_busy"], true);
    assert_eq!(next["data"]["audio_capture"]["stage"], "input_node");
    let next_attempt = next["data"]["audio_capture"]["attempt"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(next_attempt, attempt);
    let next_generation = next["data"]["input"]["trace"]["generation"]
        .as_u64()
        .unwrap();
    let both_blocked = backend.references();
    old_open.send(true).unwrap();
    until(|| backend.references() < both_blocked);
    let still = fixture.call(&["status"], 0);
    assert_eq!(still["data"]["audio_input_busy"], true);
    assert_eq!(still["data"]["opening_microphone"], true);
    assert_eq!(
        still["data"]["audio_capture"]["attempt"],
        next_attempt.as_str()
    );
    assert_eq!(still["data"]["audio_capture"]["stage"], "input_node");
    assert_eq!(
        still["data"]["input"]["trace"]["generation"],
        next_generation
    );
    assert_eq!(journal(&fixture.socket).len(), total_records);
    next_open.send(true).unwrap();
    phase(&fixture, Phase::Recording);
    sampled(&fixture);
    owner.cancel_action(sel!(cancel:), None);
    phase(&fixture, Phase::Idle);
    released(&fixture);
    until(|| backend.references() <= baseline_references);
    assert_eq!(
        backend.counts(),
        (first.0 + 2, first.1 + 1, first.2 + 1, first.3 + 1)
    );
    assert_eq!(journal(&fixture.socket).len(), total_records);
    asr.assert_no_job();
    println!(
        "audio-start opening cancel: released slot, started next capture and ignored late return; attempt={attempt}"
    );
    // The admitted capture cleared the previous result; restore the shared
    // fixture baseline before the remaining checks.
    owner.with_controller(|c| c.transcript = "Previous result".into());

    // Same shortcut, no return until after the real startup deadline. v0.3.32
    // only surfaced its generic wait error while the audio lane stayed held.
    // The deadline yields the slot immediately and ignores the late return.
    use crate::audio::capture_trace::Stage as AudioStage;
    let first = backend.counts();
    let baseline_references = backend.references();
    let resume = backend.block_next_open();
    toggle();
    until(|| backend.counts().0 > first.0);
    let opening = fixture.call(&["status"], 0);
    assert_eq!(opening["data"]["audio_capture"]["stage"], "input_node");
    assert_eq!(opening["data"]["audio_capture"]["origin"], "shortcut");
    assert_eq!(opening["data"]["permissions"]["microphone"], "authorized");
    let attempt = opening["data"]["audio_capture"]["attempt"]
        .as_str()
        .unwrap();
    phase(&fixture, Phase::Failed);
    let failed = fixture.call(&["status"], 0);
    let failure = &failed["data"]["audio_capture"];
    assert_eq!(failed["data"]["busy"], false);
    assert_eq!(failed["data"]["audio_input_busy"], false);
    assert_eq!(failure["attempt"], attempt);
    assert_eq!(failure["stage"], "released");
    assert_eq!(failure["lane_held"], false);
    assert_eq!(failure["fault"]["stage"], "input_node");
    assert_eq!(failure["fault"]["outcome"], "timeout");
    assert!(failure["fault"].get("system_error").is_none());
    let trace_journal = voiceport_control::trace::Journal::for_socket(&fixture.socket);
    let path = trace_journal.current_path();
    assert_eq!(failed["data"]["audio_capture_log"].as_str(), path.to_str());
    let records = || {
        journal(&fixture.socket)
            .into_iter()
            .filter(|record| record["attempt"] == attempt)
            .collect::<Vec<_>>()
    };
    let finished = records();
    assert_eq!(finished.len(), 2);
    assert_eq!(finished[0]["event"], "failure");
    assert_eq!(finished[0]["stage"], "input_node");
    assert_eq!(finished[0]["origin"], "shortcut");
    assert_eq!(finished[0]["lane_held"], true);
    assert_eq!(finished[0]["outcome"], "timeout");
    assert_eq!(finished[0]["elapsed_ms"], failure["fault"]["elapsed_ms"]);
    assert_eq!(finished[1]["event"], "released");
    assert_eq!(finished[1]["stage"], "released");
    assert_eq!(finished[1]["lane_held"], false);
    assert!(finished[1]["elapsed_ms"].as_u64() >= finished[0]["elapsed_ms"].as_u64());
    let exported = fixture.call(&["dictation", "trace", attempt], 0);
    let rows = exported["data"]["events"].as_array().unwrap();
    let position = |event| rows.iter().position(|row| row["event"] == event).unwrap();
    let fault = position("failure");
    let release = position("released");
    let progress = &rows[fault]["startup"];
    assert_eq!(progress["selection"], failure["startup"]["selection"]);
    assert!(progress["node_ready_ms"].is_null());
    assert!(progress["first_frame_ms"].is_null());
    assert!(fault < release);
    assert_eq!(rows[fault], finished[0]);
    assert_eq!(rows[release], finished[1]);
    assert!(rows.iter().all(|row| !matches!(
        row["event"].as_str(),
        Some("capture_started" | "stop_requested")
    )));
    let sealed = &rows[position("capture_sealed")];
    assert_eq!(sealed["outcome"], "failed");
    assert_eq!(sealed["first_frame_ms"], Value::Null);
    assert_eq!(sealed["summary"]["observed_frames"], Value::Null);
    let mut transcription = rows.iter().filter(|row| row["event"] == "transcription");
    let result = transcription.next().unwrap();
    assert_eq!(result["state"], "not_started");
    assert_eq!(result["reason"], "capture_failed");
    assert!(transcription.next().is_none());
    assert_eq!(backend.counts(), (first.0 + 1, first.1, first.2, first.3));
    println!("capture-stop trace: startup timeout without attachment, frames, stop or ASR");
    let total_records = journal(&fixture.socket).len();
    owner.with_controller(|c| {
        assert_eq!(
            Some(c.message.as_str()),
            failure["fault"]["message"].as_str()
        );
        assert!(c.message.contains("等待输入节点超时"));
        assert_eq!(
            c.overlay_snapshot().stage,
            Some(Stage::CaptureFailed(AudioStage::InputNode))
        );
        assert!(c.audio_release_notice().is_none());
        assert_eq!(c.transcript, "Previous result");
    });
    // A new shortcut may start while the old input-node call is still blocked.
    let next_resume = backend.block_next_open();
    toggle();
    until(|| backend.counts().0 == first.0 + 2);
    let next = fixture.call(&["status"], 0);
    let next_capture = &next["data"]["audio_capture"];
    assert_eq!(next["data"]["opening_microphone"], true);
    assert_eq!(next["data"]["audio_input_busy"], true);
    assert_ne!(next_capture["attempt"], attempt);
    assert_eq!(next_capture["stage"], "input_node");
    assert_eq!(next_capture["origin"], "shortcut");
    let next_attempt = next_capture["attempt"].as_str().unwrap().to_owned();
    let mut next_generation = 0;
    owner.with_controller(|c| {
        next_generation = c.state.generation();
        assert!(c.audio_release_notice().is_none());
    });
    // Let the orphaned worker return while the new reservation is still held.
    let both_blocked_references = backend.references();
    resume.send(true).unwrap();
    until(|| backend.references() < both_blocked_references);
    assert_eq!(backend.counts(), (first.0 + 2, first.1, first.2, first.3));
    let still = fixture.call(&["status"], 0);
    assert_eq!(
        still["data"]["audio_capture"]["attempt"],
        next_attempt.as_str()
    );
    assert_eq!(still["data"]["audio_capture"]["stage"], "input_node");
    assert_eq!(still["data"]["audio_input_busy"], true);
    assert_eq!(still["data"]["opening_microphone"], true);
    assert_eq!(records(), finished);
    assert_eq!(journal(&fixture.socket).len(), total_records);
    // The new attempt completes without duplicate release or stale failure.
    next_resume.send(true).unwrap();
    phase(&fixture, Phase::Recording);
    sampled(&fixture);
    let recording = fixture.call(&["status"], 0);
    assert_eq!(
        recording["data"]["audio_capture"]["attempt"],
        next_attempt.as_str()
    );
    owner.with_controller(|c| assert_eq!(c.state.generation(), next_generation));
    let startup = &recording["data"]["audio_capture"]["startup"];
    assert!(startup["first_frame_ms"].is_u64());
    assert!(startup["attached_ms"].as_u64() <= startup["first_frame_ms"].as_u64());
    owner.cancel_action(sel!(cancel:), None);
    phase(&fixture, Phase::Idle);
    released(&fixture);
    until(|| backend.references() <= baseline_references);
    assert_eq!(
        backend.counts(),
        (first.0 + 2, first.1 + 1, first.2 + 1, first.3 + 1)
    );
    assert_eq!(journal(&fixture.socket).len(), total_records);
    owner.with_controller(|c| assert!(c.audio_release_notice().is_none()));
    asr.assert_no_job();
    println!(
        "audio-start diagnosed input-node stall; released slot, started next attempt while old worker stayed blocked, and ignored its late return; attempt={attempt}"
    );

    // A worker whose blocked native open returns immediately after timeout
    // cancellation must not race the fault record: input_node/timeout remains
    // first, followed by the same attempt's release.
    let race_first = backend.counts();
    let race_baseline = backend.references();
    backend.block_next_open_until_abandon();
    toggle();
    phase(&fixture, Phase::Failed);
    let raced = fixture.call(&["status"], 0);
    let race_capture = &raced["data"]["audio_capture"];
    assert_eq!(raced["data"]["audio_input_busy"], false);
    assert_eq!(race_capture["stage"], "released");
    assert_eq!(race_capture["lane_held"], false);
    assert_eq!(race_capture["fault"]["stage"], "input_node");
    assert_eq!(race_capture["fault"]["outcome"], "timeout");
    let raced_attempt = race_capture["attempt"].as_str().unwrap().to_owned();
    let race_rows = journal(&fixture.socket)
        .into_iter()
        .filter(|record| record["attempt"] == raced_attempt.as_str())
        .collect::<Vec<_>>();
    assert_eq!(race_rows.len(), 2);
    assert_eq!(race_rows[0]["event"], "failure");
    assert_eq!(race_rows[0]["stage"], "input_node");
    assert_eq!(race_rows[0]["origin"], "shortcut");
    assert_eq!(race_rows[0]["lane_held"], true);
    assert_eq!(race_rows[0]["outcome"], "timeout");
    assert_eq!(
        race_rows[0]["elapsed_ms"],
        race_capture["fault"]["elapsed_ms"]
    );
    assert_eq!(race_rows[1]["event"], "released");
    assert_eq!(race_rows[1]["stage"], "released");
    assert_eq!(race_rows[1]["lane_held"], false);
    assert!(race_rows[1]["elapsed_ms"].as_u64() >= race_rows[0]["elapsed_ms"].as_u64());
    owner.with_controller(|c| {
        assert!(c.message.contains("等待输入节点超时"));
        assert_eq!(
            c.overlay_snapshot().stage,
            Some(Stage::CaptureFailed(AudioStage::InputNode))
        );
        assert!(c.audio_release_notice().is_none());
    });
    assert_eq!(
        backend.counts(),
        (race_first.0 + 1, race_first.1, race_first.2, race_first.3)
    );
    until(|| backend.references() <= race_baseline);
    asr.assert_no_job();
    println!(
        "audio-start late return during timeout abandon kept input_node fault and ordered release; attempt={raced_attempt}"
    );
    let opened_before_denial = backend.counts().0;

    backend.set_authorized(false);
    toggle();
    until(|| {
        let mut denied = false;
        owner.with_controller(|c| {
            denied = c
                .audio_capture_fault()
                .is_some_and(|f| f.stage == AudioStage::Permission)
        });
        denied
    });
    let denied = fixture.call(&["status"], 0);
    assert_eq!(
        denied["data"]["audio_capture"]["fault"]["outcome"],
        "denied"
    );
    assert_eq!(denied["data"]["audio_input_busy"], false);
    assert_ne!(denied["data"]["audio_capture"]["attempt"], attempt);
    assert_eq!(backend.counts().0, opened_before_denial);
    backend.set_authorized(true);

    hold_reconfiguration::regression(&fixture, &backend, &asr);
    hold_reconfiguration::stop_while_reopening(&fixture, &backend, &asr);

    // Run the GUI start through recovery and stop, advancing the same overlay
    // projection used by Delegate::refresh without opening a desktop window.
    let mut stage = |expected| {
        let mut snapshot = None;
        until(|| {
            owner.with_controller(|c| snapshot = Some(c.overlay_snapshot()));
            snapshot.unwrap().stage == expected
        });
        let snapshot = snapshot.unwrap();
        assert_eq!(visibility.observe(snapshot, true), expected);
        snapshot.generation
    };
    let resume = backend.block_next_open();
    owner.toggle_action(sel!(toggle:), None);
    let generation = stage(Some(Stage::Capture(CaptureStage::Opening)));
    resume.send(true).unwrap();
    assert_eq!(
        stage(Some(Stage::Capture(CaptureStage::Recording))),
        generation
    );
    sampled(&fixture);
    owner.with_controller(|c| assert!(c.capture_level().is_some_and(|level| level > 0)));
    let resume = backend.block_next_open();
    backend.set_samples(320, 0.0);
    backend.set_default(2);
    backend.disconnect(1);
    assert_eq!(
        stage(Some(Stage::Capture(CaptureStage::Recovering))),
        generation
    );
    owner.with_controller(|c| assert_eq!(c.capture_level(), None, "stale level during recovery"));
    resume.send(true).unwrap();
    assert_eq!(
        stage(Some(Stage::Capture(CaptureStage::Resumed))),
        generation
    );
    owner.with_controller(|c| {
        assert!(
            c.capture_level().is_none_or(|level| level == 0),
            "stale level after recovery"
        );
    });
    sampled(&fixture);
    owner.with_controller(|c| assert_eq!(c.capture_level(), Some(0)));
    backend.set_samples(1024, 0.125);
    let (resume, entered) = backend.block_next_release();
    owner.toggle_action(sel!(toggle:), None);
    assert_eq!(
        stage(Some(Stage::Capture(CaptureStage::Finalizing))),
        generation
    );
    until(|| entered.try_recv().is_ok());
    asr.assert_no_job();
    resume.send(true).unwrap();
    assert_eq!(stage(Some(Stage::Transcribing)), generation);
    until(|| asr.complete(generation));
    phase(&fixture, Phase::Ready);
    assert_eq!(
        stage(Some(Stage::Result(crate::status_overlay::Outcome::Copy))),
        generation
    );
    released(&fixture);
    backend.disconnect(0);
    backend.set_default(1);
    println!(
        "audio-start GUI overlay: opening, recovery, finalization and transcribing share one generation"
    );

    // Double-check the permission and device context after a delayed open.
    for permission_changes in [true, false] {
        let first = backend.counts();
        let resume = backend.block_next_open();
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 > first.0);
        if permission_changes {
            backend.set_authorized(false);
        } else {
            backend.set_default(2);
        }
        resume.send(true).unwrap();
        phase(&fixture, Phase::Failed);
        released(&fixture);
        assert_eq!(backend.counts().2, first.2);
        assert_eq!(
            fixture.call(&["dictation", "result", &operation], 1)["data"]["retry_available"],
            false
        );
        backend.set_authorized(true);
        backend.set_default(1);
    }
    for after_final_id in [false, true] {
        let first = backend.counts();
        let resume = backend.block_next_open();
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 == first.0 + 1);
        let (permit, entered) = if after_final_id {
            backend.block_next_final_default_id()
        } else {
            backend.block_next_default_query()
        };
        resume.send(true).unwrap();
        until(|| entered.try_recv().is_ok());
        assert_eq!(backend.counts().1, first.1 + 1);
        assert_eq!(backend.counts().2, first.2);
        backend.set_default(2);
        if after_final_id {
            // The last ID read has already captured 1. Only the notification
            // can reject it, even if the default has already returned to 1.
            assert!(backend.notify_default_changed());
            backend.set_default(1);
        }
        let status = fixture.call(&["microphone", "status"], 0);
        assert_eq!(status["data"]["permission"], "authorized");
        assert_eq!(status["data"]["active_route"], Value::Null);
        permit.send(()).unwrap();
        phase(&fixture, Phase::Failed);
        released(&fixture);
        assert_eq!(backend.counts().2, first.2);
        assert_eq!(
            fixture.call(&["dictation", "result", &operation], 1)["data"]["retry_available"],
            false
        );
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
        asr.assert_no_job();
        backend.set_default(1);
        println!(
            "audio-start default snapshot: after_final_id={after_final_id}, zero attachments and zero ASR jobs"
        );
    }
    asr.assert_no_job();
    let fail = backend.block_next_open();
    let operation = cli_start(&fixture);
    fail.send(false).unwrap();
    phase(&fixture, Phase::Failed);
    released(&fixture);
    asr.assert_no_job();
    assert_eq!(
        fixture.call(&["dictation", "result", &operation], 1)["data"]["retry_available"],
        false
    );
    println!(
        "audio-start failure: startup timeout, revoked permission, changed default and native-open failure checked"
    );

    // Production route selection, fallback and format conversion, plus real AAC finalization.
    assert_eq!(
        fixture.call(&["microphone", "list"], 0)["data"]["devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    owner.with_controller(|c| c.microphone_uid = Some("fixture-1".into()));
    let before = backend.counts();
    let resume = backend.block_next_open();
    let started = cli_start_reply(&fixture);
    let operation = started["data"]["operation"].as_str().unwrap().to_owned();
    let attempt = started["data"]["capture_attempt"].as_str().unwrap();
    assert_ne!(attempt, operation);
    assert_ne!(attempt, raced_attempt);
    until(|| backend.counts().0 == before.0 + 1);
    backend.set_default(2);
    assert!(!backend.notify_default_changed());
    resume.send(true).unwrap();
    phase(&fixture, Phase::Recording);
    let status = fixture.call(&["microphone", "status"], 0);
    assert!(
        status["data"]["active_route"]
            .as_str()
            .is_some_and(|route| route.contains("Synthetic input 1"))
    );
    sampled(&fixture);
    backend.disconnect(1);
    until(|| {
        let mut recovered = false;
        owner.with_controller(|c| {
            recovered = c
                .microphone_route()
                .is_some_and(|r| r.contains("已恢复录音") && r.contains("Synthetic input 2"))
        });
        recovered
    });
    // A default change delivered after attachment leaves a healthy input active.
    backend.disconnect(0);
    backend.set_default(1);
    assert!(backend.notify_default_changed());
    let status = fixture.call(&["microphone", "status"], 0);
    assert!(
        status["data"]["active_route"]
            .as_str()
            .is_some_and(|route| route.contains("Synthetic input 2"))
    );
    let gui_trace = fixture.call(&["dictation", "trace", &raced_attempt], 0);
    let recording = fixture.call(&["status"], 0);
    assert_eq!(recording["data"]["state"], "recording");
    assert_eq!(recording["data"]["operation"], operation);
    let capture = &recording["data"]["audio_capture"];
    assert_eq!(capture["attempt"], attempt);
    let generation = capture["generation"].as_u64().unwrap();
    assert_eq!(
        fixture.call(&["dictation", "stop", &operation], 0)["data"]["state"],
        "transcribing"
    );
    assert_eq!(
        fixture.call(&["dictation", "stop", &operation], 1)["error"]["code"],
        "invalid_state"
    );
    released(&fixture);
    until(|| {
        owner.with_controller(|c| assert_ne!(c.state.phase, Phase::Failed, "{}", c.message));
        asr.complete(generation)
    });
    phase(&fixture, Phase::Ready);
    let result = fixture.call(&["dictation", "result", &operation], 0);
    assert_eq!(result["data"]["text"], "Synthetic capture result");
    assert_eq!(result["data"]["capture_attempt"], attempt);
    asr.assert_no_job();
    let trace = fixture.call(&["dictation", "trace", attempt], 0);
    assert_eq!(trace["data"]["trace_id"], attempt);
    let rows = trace["data"]["events"].as_array().unwrap();
    for row in rows {
        assert_eq!(row["attempt"], attempt);
        assert_eq!(row["generation"], generation);
    }
    let event = |name| rows.iter().find(|row| row["event"] == name).unwrap();
    assert_eq!(event("stop_requested")["source"], "control");
    let progress = event("capture_progress");
    assert_eq!(progress["selection"], "preferred");
    assert_eq!(
        progress["first_frame_ms"],
        capture["startup"]["first_frame_ms"]
    );
    assert!(progress["first_frame_ms"].is_u64());
    let sealed = event("capture_sealed");
    assert_eq!(sealed["outcome"], "completed");
    assert!(sealed["first_frame_ms"].is_u64());
    assert!(sealed["summary"]["observed_frames"].as_u64().unwrap() > 0);
    assert_eq!(
        fixture.call(&["dictation", "trace", &raced_attempt], 0),
        gui_trace
    );
    println!("capture-stop trace: CLI stop source and nonzero sealed capture share one attempt");
    println!(
        "audio-start success: preferred input, different-rate fallback/recovery and one finalized AAC ASR submission checked"
    );

    owner.with_controller(|c| c.microphone_uid = None);
    for (changed, revoke_permission, during_route_check, after_final_id) in [
        ("permission during open", true, false, false),
        ("default input during open", false, false, false),
        ("permission during route verification", true, true, false),
        ("default input after ID before details", false, true, false),
        ("default notification after final ID", false, true, true),
    ] {
        backend.disconnect(0);
        backend.set_default(1);
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        sampled(&fixture);
        let before = backend.counts();
        let resume = backend.block_next_open();
        backend.set_default(2);
        backend.disconnect(1);
        until(|| backend.counts().0 == before.0 + 1);
        let resume_query = if during_route_check {
            let (resume_query, entered) = if after_final_id {
                backend.block_next_final_default_id()
            } else {
                backend.block_next_default_query()
            };
            resume.send(true).unwrap();
            until(|| entered.try_recv().is_ok());
            assert_eq!(backend.counts().1, before.1 + 1);
            Some(resume_query)
        } else {
            None
        };
        if revoke_permission {
            backend.set_authorized(false);
        } else {
            // Both inputs are valid. The opened replacement (2) is stale.
            backend.disconnect(0);
            backend.set_default(1);
            if after_final_id {
                assert!(backend.notify_default_changed());
            }
        }
        let status = fixture.call(&["microphone", "status"], 0);
        let expected_permission = if revoke_permission {
            "denied"
        } else {
            "authorized"
        };
        assert_eq!(status["data"]["permission"], expected_permission);
        assert_eq!(status["data"]["active_route"], Value::Null);
        match resume_query {
            Some(resume_query) => resume_query.send(()).unwrap(),
            None => resume.send(true).unwrap(),
        }
        phase(&fixture, Phase::Failed);
        released(&fixture);
        assert_eq!(backend.counts().2, before.2);
        let status = fixture.call(&["microphone", "status"], 0);
        assert_eq!(status["data"]["active_route"], Value::Null);
        let result = fixture.call(&["dictation", "result", &operation], 1);
        assert_eq!(result["data"]["retry_available"], false);
        fixture.owner.with_controller(|c| {
            let reason = if revoke_permission {
                "麦克风权限"
            } else {
                "麦克风已变化"
            };
            assert!(c.message.contains(reason), "{}", c.message);
        });
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
        asr.assert_no_job();
        backend.set_authorized(true);
        println!(
            "audio-start recovery: changed {changed}, zero replacement attachments and zero ASR jobs"
        );
    }

    let operation = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    let (resume, entered) = backend.block_next_release();
    fixture.call(&["dictation", "stop", &operation], 0);
    until(|| entered.try_recv().is_ok());
    assert_eq!(
        fixture.call(&["status"], 0)["data"]["state"],
        "transcribing"
    );
    phase(&fixture, Phase::Failed);
    let result = fixture.call(&["dictation", "result", &operation], 1);
    let stage = &result["data"]["capture_failure"]["fault"]["stage"];
    assert_eq!(stage, "releasing");
    assert_eq!(result["data"]["retry_available"], false);
    owner.with_controller(|c| {
        assert_eq!(
            Some(c.message.as_str()),
            result["error"]["message"].as_str()
        );
        assert!(c.message.contains("等待麦克风释放超时"));
    });
    assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
    resume.send(true).unwrap();
    released(&fixture);
    assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 1);
    asr.assert_no_job();
    println!(
        "audio-start stop: stalled release kept IPC responsive; cache revoked before release and no late finalization"
    );

    backend.disconnect(0);
    backend.set_default(1);
    let operation = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    sampled(&fixture);
    let (resume_check, checking) = backend.block_next_matches();
    until(|| checking.try_recv().is_ok());
    let status = fixture.call(&["status"], 0);
    assert_eq!(status["data"]["audio_capture"]["stage"], "checking_input");
    phase(&fixture, Phase::Failed);
    let result = fixture.call(&["dictation", "result", &operation], 1);
    let fault = &result["data"]["capture_failure"]["fault"];
    assert_eq!(fault["stage"], "checking_input");
    assert_eq!(fault["outcome"], "timeout");
    owner.with_controller(|c| assert!(c.audio_input_busy()));
    resume_check.send(()).unwrap();
    released(&fixture);
    asr.assert_no_job();
    println!(
        "audio-start input check: timed out before recovery; released after the check returned"
    );

    let operation = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    let first = backend.counts();
    let resume = backend.block_next_open();
    backend.set_default(2);
    backend.disconnect(1);
    until(|| backend.counts().0 > first.0);
    assert_eq!(fixture.call(&["status"], 0)["data"]["state"], "recording");
    assert_eq!(
        fixture.call(&["microphone", "status"], 0)["data"]["active_route"],
        Value::Null
    );
    phase(&fixture, Phase::Failed);
    owner.with_controller(|c| assert!(c.message.contains("等待麦克风恢复超时")));
    let error = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(
        error["data"]["capture_failure"]["fault"]["stage"],
        "recovering"
    );
    resume.send(true).unwrap();
    released(&fixture);
    assert_eq!(backend.counts().2, first.2);
    assert_eq!(
        fixture.call(&["dictation", "result", &operation], 1)["data"]["retry_available"],
        false
    );
    asr.assert_no_job();
    println!("audio-start recovery timeout: no late replacement attachment or ASR");

    let cache_count = || std::fs::read_dir(storage.path()).unwrap().count();
    let prepare = || {
        backend.set_authorized(true);
        backend.disconnect(0);
        backend.set_default(1);
    };
    for (frames, amplitude, revoke_permission) in [
        (0, 0., false),
        (1024, 0., false),
        (1024, 0.0001, false),
        (1024, 0.125, true),
    ] {
        prepare();
        backend.set_samples(frames, amplitude);
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        if frames > 0 {
            sampled(&fixture);
        }
        if revoke_permission {
            backend.set_authorized(false);
        }
        backend.disconnect(1);
        // No replacement device is available. Zero/low signal or permission loss
        // must not leave a usable offer even though capture had been admitted.
        phase(&fixture, Phase::Failed);
        released(&fixture);
        let result = fixture.call(&["dictation", "result", &operation], 1);
        assert_eq!(result["data"]["retry_available"], false);
        assert_eq!(result["data"]["fragment_available"], false);
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
    }
    backend.set_samples(1024, 0.125);

    prepare();
    let start = fixture.call(
        &[
            "dictation",
            "start",
            "--source",
            CHATGPT,
            "--language",
            "fr",
        ],
        0,
    );
    let operation = start["data"]["operation"].as_str().unwrap();
    phase(&fixture, Phase::Recording);
    sampled(&fixture);
    let before = backend.counts();
    let fail = backend.block_next_open();
    backend.set_default(2);
    backend.disconnect(1);
    until(|| backend.counts().0 == before.0 + 1);
    fail.send(false).unwrap();
    phase(&fixture, Phase::Failed);
    released(&fixture);
    assert_eq!(backend.counts().2, before.2);
    assert_eq!(cache_count(), 2);
    asr.assert_no_job();
    let result = fixture.call(&["dictation", "result", operation], 1);
    assert_eq!(result["data"]["fragment_available"], true);
    assert_eq!(result["data"]["retry_available"], false);
    let offer = fixture.call(&["dictation", "fragment", operation], 0);
    let data = &offer["data"];
    let interrupted_generation = data["generation"].as_u64().unwrap();
    let token = data["confirmation"].as_str().unwrap();
    assert_eq!(data["source"], CHATGPT);
    assert_eq!(data["language"], "fr");
    assert_eq!(data["destination"]["kind"], "chatgpt");
    assert_eq!(data["requires_accept_upload"], true);
    fixture.call(&["dictation", "retry", operation], 1);
    fixture.call(
        &[
            "dictation",
            "transcribe-fragment",
            operation,
            "--confirm",
            "stale",
            "--accept-upload",
        ],
        1,
    );
    let unconfirmed = fixture.call(
        &[
            "dictation",
            "transcribe-fragment",
            operation,
            "--confirm",
            token,
        ],
        5,
    );
    assert_eq!(unconfirmed["error"]["code"], "confirmation_required");
    asr.assert_no_job();

    let accepted = fixture.call(
        &[
            "dictation",
            "transcribe-fragment",
            operation,
            "--confirm",
            token,
            "--accept-upload",
        ],
        0,
    );
    assert_eq!(accepted["data"]["incomplete"], true);
    let attempt = accepted["data"]["operation"].as_str().unwrap();
    assert_ne!(operation, attempt);
    fixture.call(&["dictation", "fragment", operation], 6);
    let mut generation = 0;
    owner.with_controller(|c| generation = c.state.generation());
    assert_ne!(generation, interrupted_generation);
    assert_eq!(accepted["data"]["generation"], generation);
    assert_eq!(
        accepted["data"]["trace_id"],
        result["data"]["capture_failure"]["attempt"]
    );
    asr.stale_reply(interrupted_generation);
    pump();
    phase(&fixture, Phase::Transcribing);
    until(|| asr.complete_checked(generation, true, "fr"));
    phase(&fixture, Phase::Ready);
    let result = fixture.call(&["dictation", "result", attempt], 0);
    assert_eq!(result["data"]["incomplete"], true);
    assert_eq!(result["data"]["delivery"], "none");
    owner.with_controller(|c| {
        assert!(matches!(c.visible_transcript, Some(crate::controller::VisibleTranscript::Incomplete(g)) if g == generation));
        let response = c.repaste_latest_with(|_| panic!("incomplete result attempted to capture a paste target"));
        assert_eq!(response.error.unwrap().code, "invalid_state");
        let copy = c.copy_latest_with(|text| text == "Synthetic capture result");
        assert_eq!(copy.data["incomplete"], true);
    });
    assert_eq!(cache_count(), 1);

    // A healthy later dictation accepts its own Stop and yields a complete result.
    prepare();
    let next = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    sampled(&fixture);
    fixture.call(&["dictation", "stop", &next], 0);
    released(&fixture);
    owner.with_controller(|c| generation = c.state.generation());
    until(|| asr.complete(generation));
    phase(&fixture, Phase::Ready);
    let result = fixture.call(&["dictation", "result", &next], 0);
    assert_eq!(result["data"]["incomplete"], false);
    fixture.call(
        &[
            "dictation",
            "transcribe-fragment",
            &next,
            "--confirm",
            token,
            "--accept-upload",
        ],
        1,
    );
    assert_eq!(cache_count(), 1);

    // Stop while the first replacement is opening can keep the original
    // audio only if the replacement checks settle within the recovery deadline.
    enum Reopen {
        Stop,
        OpenFailed,
        Cancel,
        PermissionRevoked,
        DefaultChanged,
        TimedOut,
    }
    for case in [
        Reopen::Stop,
        Reopen::OpenFailed,
        Reopen::Cancel,
        Reopen::PermissionRevoked,
        Reopen::DefaultChanged,
        Reopen::TimedOut,
    ] {
        prepare();
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        sampled(&fixture);
        let before = backend.counts();
        let resume = backend.block_next_open();
        backend.set_default(2);
        backend.disconnect(1);
        until(|| backend.counts().0 == before.0 + 1);
        let opening = Instant::now();
        let cancel = matches!(case, Reopen::Cancel);
        if matches!(case, Reopen::TimedOut) {
            // Make the later Stop deadline distinct from the recovery deadline.
            until(|| opening.elapsed() >= Duration::from_millis(1500));
        }
        fixture.call(
            &[
                "dictation",
                if cancel { "cancel" } else { "stop" },
                &operation,
            ],
            0,
        );
        let rejection = match case {
            Reopen::PermissionRevoked => {
                backend.set_authorized(false);
                Some("麦克风权限")
            }
            Reopen::DefaultChanged => {
                let (resume_id, entered) = backend.block_next_final_default_id();
                resume.send(true).unwrap();
                until(|| entered.try_recv().is_ok());
                backend.disconnect(0);
                backend.set_default(1);
                assert!(backend.notify_default_changed());
                resume_id.send(()).unwrap();
                Some("麦克风已变化")
            }
            Reopen::TimedOut => {
                until(|| opening.elapsed() >= crate::audio::worker::WAIT);
                Some("等待麦克风恢复超时")
            }
            Reopen::Stop | Reopen::OpenFailed | Reopen::Cancel => None,
        };
        if !matches!(case, Reopen::DefaultChanged) {
            resume.send(!matches!(case, Reopen::OpenFailed)).unwrap();
        }
        released(&fixture);
        phase(&fixture, if cancel { Phase::Idle } else { Phase::Failed });
        assert_eq!(backend.counts().0, before.0 + 1);
        assert_eq!(backend.counts().2, before.2);
        asr.assert_no_job();
        if let Some(reason) = rejection {
            owner.with_controller(|c| assert!(c.message.contains(reason), "{}", c.message));
        }
        if matches!(case, Reopen::Stop | Reopen::OpenFailed) {
            let result = fixture.call(&["dictation", "result", &operation], 1);
            assert_eq!(result["data"]["fragment_available"], true);
            assert_eq!(result["data"]["retry_available"], false);
            let offer = fixture.call(&["dictation", "fragment", &operation], 0);
            assert_eq!(offer["data"]["incomplete"], true);
            assert_eq!(cache_count(), 2);
            fixture.call(&["dictation", "cancel", &operation], 0);
        }
        fixture.call(&["dictation", "fragment", &operation], 1);
        assert_eq!(cache_count(), 1);
    }
    println!(
        "audio-start first reopen: Stop retained only original audio; Cancel, permission, route and deadline failures discarded it"
    );

    // Stop or Cancel can race a second disconnect's native teardown. A Stop
    // settles the one verified lease and a Cancel invalidates the pending reply.
    for cancel in [false, true] {
        prepare();
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        sampled(&fixture);
        backend.set_default(2);
        backend.disconnect(1);
        until(|| {
            let mut recovered = false;
            owner.with_controller(|c| {
                recovered = c
                    .microphone_route()
                    .is_some_and(|route| route.contains("已恢复录音"))
            });
            recovered
        });
        let opens = backend.counts().0;
        let (resume, entered) = backend.block_next_release();
        backend.disconnect(2);
        until(|| entered.try_recv().is_ok());
        fixture.call(
            &[
                "dictation",
                if cancel { "cancel" } else { "stop" },
                &operation,
            ],
            0,
        );
        resume.send(true).unwrap();
        released(&fixture);
        phase(&fixture, if cancel { Phase::Idle } else { Phase::Failed });
        assert_eq!(backend.counts().0, opens);
        asr.assert_no_job();
        if cancel {
            fixture.call(&["dictation", "fragment", &operation], 1);
        } else {
            let confirmation = fixture.call(&["dictation", "fragment", &operation], 0);
            assert_eq!(confirmation["data"]["incomplete"], true);
            fixture.call(&["dictation", "cancel", &operation], 0);
            fixture.call(&["dictation", "result", &operation], 130);
            fixture.call(&["dictation", "fragment", &operation], 1);
        }
        assert_eq!(cache_count(), 1);
    }
    println!(
        "audio-start fragments: signal and permission admission, explicit consent, stale reply, Stop/Cancel and cleanup checked"
    );

    prepare();
    let first = backend.counts();
    backend.reconfigure_next_start(44_100);
    backend.reconfigure_next_start(48_000);
    let operation = cli_start(&fixture);
    let mut generation = 0;
    until(|| {
        let mut recording = false;
        owner.with_controller(|c| {
            assert_ne!(
                c.state.phase,
                Phase::Failed,
                "startup reconfiguration: {}",
                c.message
            );
            recording = c.state.phase == Phase::Recording;
            generation = c.state.generation();
        });
        recording
    });
    assert_eq!(
        backend.counts(),
        (first.0 + 3, first.1 + 3, first.2 + 1, first.3 + 2)
    );
    assert!(
        fixture.call(&["microphone", "status"], 0)["data"]["active_route"]
            .as_str()
            .is_some_and(|route| route.contains("Synthetic input 1"))
    );
    sampled(&fixture);
    fixture.call(&["dictation", "stop", &operation], 0);
    released(&fixture);
    until(|| asr.complete(generation));
    phase(&fixture, Phase::Ready);
    assert_eq!(
        fixture.call(&["dictation", "result", &operation], 0)["data"]["text"],
        "Synthetic capture result"
    );
    asr.assert_no_job();
    assert_eq!(cache_count(), 1);
    println!(
        "audio-start reconfiguration: two changes before admission, same input opened three times, one admitted tap and one finalized AAC job"
    );

    for (failure, expected_opens) in [
        ("default changed", 1),
        ("permission revoked", 1),
        ("repeat", 3),
    ] {
        prepare();
        let before = backend.counts();
        let resume = backend.block_next_open();
        backend.reconfigure_next_start(32_000);
        owner.toggle_action(sel!(toggle:), None);
        until(|| backend.counts().0 == before.0 + 1);
        match failure {
            "default changed" => backend.set_default(2),
            "permission revoked" => backend.set_authorized(false),
            _ => {
                backend.reconfigure_next_start(48_000);
                backend.reconfigure_next_start(44_100);
            }
        }
        resume.send(true).unwrap();
        phase(&fixture, Phase::Failed);
        released(&fixture);
        assert_eq!(backend.counts().0, before.0 + expected_opens, "{failure}");
        assert_eq!(backend.counts().2, before.2, "{failure}");
        assert_eq!(backend.counts().3, before.3 + expected_opens, "{failure}");
        owner.with_controller(|c| {
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.generation, c.state.generation());
            assert_eq!(
                receipt.transcription,
                voiceport_control::TranscriptionState::NotStarted
            );
            assert_eq!(
                receipt.block_reason,
                Some(voiceport_control::DictationBlockReason::CaptureFailed)
            );
            assert!(!c.state.retry_available);
        });
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
        println!(
            "audio-start reconfiguration guard: {failure}, {expected_opens} opens, not_started and no admission or ASR"
        );
    }

    let mut startup_regressions = Vec::new();
    for after_final_id in [false, true] {
        prepare();
        let first = backend.counts();
        let resume_open = backend.block_next_open();
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 == first.0 + 1);
        let (resume, entered) = if after_final_id {
            backend.block_next_final_default_id()
        } else {
            backend.block_next_default_query()
        };
        resume_open.send(true).unwrap();
        until(|| entered.try_recv().is_ok());
        assert_eq!(cache_count(), 2, "writer prepared before route validation");
        assert_eq!(backend.counts().2, first.2);
        backend.reconfigure_open_input(if after_final_id { 48_000 } else { 24_000 });
        resume.send(()).unwrap();
        let mut state = Phase::Idle;
        let mut generation = 0;
        until(|| {
            owner.with_controller(|c| {
                state = c.state.phase;
                generation = c.state.generation();
            });
            matches!(state, Phase::Failed | Phase::Recording)
        });
        println!(
            "audio-start late reconfiguration: final_id={after_final_id}, opens={}, state={state:?}",
            backend.counts().0 - first.0
        );
        if state == Phase::Failed {
            startup_regressions.push("late reconfiguration rejected");
        } else {
            assert_eq!(backend.counts().0, first.0 + 2);
            assert_eq!(backend.counts().2, first.2 + 1);
            assert_eq!(backend.counts().3, first.3 + 1);
            sampled(&fixture);
            fixture.call(&["dictation", "stop", &operation], 0);
            until(|| asr.complete(generation));
            phase(&fixture, Phase::Ready);
            assert_eq!(
                fixture.call(&["dictation", "result", &operation], 0)["data"]["text"],
                "Synthetic capture result"
            );
        }
        released(&fixture);
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
    }
    for return_to_default in [false, true] {
        prepare();
        // Exercise both the system default and the fallback from a missing UID.
        owner.with_controller(|c| c.microphone_uid = return_to_default.then(|| "missing".into()));
        let first = backend.counts();
        let resume_open = backend.block_next_open();
        backend.reconfigure_next_start(32_000);
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 == first.0 + 1);
        let (resume, entered) = backend.block_next_default_query();
        resume_open.send(true).unwrap();
        until(|| entered.try_recv().is_ok());
        backend.set_default(2);
        if return_to_default {
            assert!(backend.notify_default_changed());
            backend.set_default(1);
            assert!(backend.notify_default_changed());
        }
        // The persistent change is readable even without a notification.
        resume.send(()).unwrap();
        let mut state = Phase::Idle;
        until(|| {
            owner.with_controller(|c| state = c.state.phase);
            matches!(state, Phase::Failed | Phase::Recording)
        });
        let opened = backend.counts().0 - first.0;
        let attached = backend.counts().2 - first.2;
        println!(
            "audio-start default during retry details: returned={return_to_default}, opens={opened}, attached={attached}"
        );
        if (opened, attached) != (1, 0) {
            startup_regressions.push("stale default reopened");
        }
        if state == Phase::Recording {
            fixture.call(&["dictation", "cancel", &operation], 0);
        }
        released(&fixture);
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
    }
    assert!(startup_regressions.is_empty(), "{startup_regressions:?}");
    owner.with_controller(|c| c.microphone_uid = None);

    prepare();
    let first = backend.counts();
    let (resume, entered) = backend.block_next_default_query();
    let operation = cli_start(&fixture);
    until(|| entered.try_recv().is_ok());
    for id in [2, 1] {
        backend.set_default(id);
        assert!(backend.notify_default_changed());
    }
    resume.send(()).unwrap();
    phase(&fixture, Phase::Failed);
    released(&fixture);
    assert_eq!(backend.counts(), first);
    assert_eq!(cache_count(), 1);
    assert_eq!(
        fixture.call(&["dictation", "result", &operation], 1)["data"]["retry_available"],
        false
    );
    asr.assert_no_job();
    println!("audio-start initial default lookup: delivered A-B-A, no open or admission");

    prepare();
    let first = backend.counts();
    let resume_open = backend.block_next_open();
    backend.reconfigure_next_start(32_000);
    cli_start(&fixture);
    until(|| backend.counts().0 == first.0 + 1);
    let (resume, entered) = backend.block_next_final_default_id();
    resume_open.send(true).unwrap();
    until(|| entered.try_recv().is_ok());
    assert_eq!(backend.counts().3, first.3 + 1);
    backend.set_authorized(false);
    resume.send(()).unwrap();
    phase(&fixture, Phase::Failed);
    released(&fixture);
    assert_eq!(backend.counts().0, first.0 + 1);
    assert_eq!(backend.counts().2, first.2);
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    println!("audio-start restart ID read: revoked permission blocked the second open");

    for revoke_permission in [false, true] {
        prepare();
        let first = backend.counts();
        let baseline_references = backend.references();
        let resume_open = backend.block_next_open();
        let operation = cli_start(&fixture);
        until(|| backend.counts().0 == first.0 + 1);
        let (resume, entered) = backend.block_next_final_default_id();
        resume_open.send(true).unwrap();
        until(|| entered.try_recv().is_ok());
        assert_eq!(cache_count(), 2);
        backend.reconfigure_open_input(32_000);
        if revoke_permission {
            backend.set_authorized(false);
        } else {
            fixture.call(&["dictation", "cancel", &operation], 0);
        }
        resume.send(()).unwrap();
        phase(
            &fixture,
            if revoke_permission {
                Phase::Failed
            } else {
                Phase::Idle
            },
        );
        until(|| backend.references() <= baseline_references);
        released(&fixture);
        assert_eq!(
            backend.counts(),
            (first.0 + 1, first.1 + 1, first.2, first.3 + 1)
        );
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
        println!(
            "audio-start late reconfiguration: revoked={revoke_permission}, no restart, attachment or ASR"
        );
    }

    prepare();
    let first = backend.counts();
    let resume_open = backend.block_next_open();
    let start = fixture.call(&["microphone", "test-start", "--confirm"], 0);
    let test = &start["data"]["test"];
    let operation = test["operation"].as_str().unwrap();
    assert_eq!(test["pending"], true);
    until(|| backend.counts().0 == first.0 + 1);
    let (resume, entered) = backend.block_next_final_default_id();
    resume_open.send(true).unwrap();
    until(|| entered.try_recv().is_ok());
    assert_eq!(cache_count(), 1);
    assert_eq!(backend.counts().2, first.2);
    backend.reconfigure_open_input(24_000);
    resume.send(()).unwrap();
    until(|| {
        let status = fixture.call(&["microphone", "status"], 0);
        let test = &status["data"]["test"];
        assert_eq!(test["operation"], operation);
        assert_eq!(test["recorded"], false);
        assert_eq!(test["uploaded"], false);
        assert!(test["pending"] == true || test["running"] == true, "{test}");
        test["running"] == true
            && test["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("-18 dBFS"))
    });
    assert_eq!(
        backend.counts(),
        (first.0 + 2, first.1 + 2, first.2 + 1, first.3 + 1)
    );
    let stopped = fixture.call(&["microphone", "test-stop", operation], 0);
    let test = &stopped["data"]["test"];
    assert_eq!(test["running"], false);
    assert_eq!(test["operation"], operation);
    assert_eq!(test["observed_operation"], operation);
    assert_eq!(test["trace_write_failed"], false);
    assert_eq!(test["observed_trace_write_failed"], false);
    assert_eq!(test["detail"], "电平测试已停止。");
    assert_eq!(test["observed_detail"], test["detail"]);
    released(&fixture);
    assert_eq!(backend.counts().3, first.3 + 2);
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    println!("audio-start level test: two opens, one measured input, no cache or ASR");

    prepare();
    let first = backend.counts();
    let (resume, entered) = backend.block_next_samples();
    fixture.owner.with_controller(|c| {
        c.start_microphone_test();
    });
    until(|| entered.try_recv().is_ok());
    let pending = fixture.call(&["microphone", "status"], 0);
    let test = &pending["data"]["test"];
    let observed = test["observed_operation"].as_str().unwrap();
    assert_eq!(test["operation"], operation);
    assert_ne!(observed, operation);
    assert!(test["trace_write_failed"].is_null());
    assert_eq!(test["observed_trace_write_failed"], false);
    assert!(test["detail"].is_null());
    assert!(test["observed_detail"].is_string());
    assert_eq!(test["device_in_test"], false);
    assert_eq!(
        backend.counts(),
        (first.0 + 1, first.1 + 1, first.2 + 1, first.3)
    );
    backend.notify_engine_configuration();
    resume.send(()).unwrap();
    until(|| {
        let status = fixture.call(&["microphone", "status"], 0);
        let test = &status["data"]["test"];
        assert!(test["fault"].is_null(), "{test}");
        assert_eq!(test["operation"], operation);
        assert_eq!(test["observed_operation"], observed);
        assert!(test["detail"].is_null());
        assert_eq!(test["running"], false);
        assert_eq!(test["pending"], false);
        assert_eq!(test["recorded"], false);
        assert_eq!(test["uploaded"], false);
        test["device_in_test"] == true
            && test["startup_revalidated"] == true
            && test["observed_detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("-18 dBFS"))
    });
    let repeated_stop = fixture.call(&["microphone", "test-stop", operation], 0);
    let test = &repeated_stop["data"]["test"];
    assert_eq!(test["operation"], operation);
    assert!(test["detail"].is_null());
    assert_eq!(test["running"], false);
    assert_eq!(test["pending"], false);
    assert_eq!(test["observed_operation"], observed);
    assert_eq!(test["device_in_test"], true);
    assert!(
        test["observed_detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("-18 dBFS"))
    );
    let stop = fixture.call(&["microphone", "test-stop", observed], 6);
    assert_eq!(stop["error"]["code"], "not_found");
    backend.set_authorized(false);
    until(|| {
        let status = fixture.call(&["microphone", "status"], 0);
        let test = &status["data"]["test"];
        test["device_in_test"] == false
            && test["fault"]["stage"] == "checking_input"
            && test["fault"]["reason"] == "permission_denied"
            && test["startup_revalidated"] == true
    });
    released(&fixture);
    assert_eq!(
        backend.counts(),
        (first.0 + 1, first.1 + 1, first.2 + 1, first.3 + 1)
    );
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    println!(
        "audio-start level test after attachment: same engine, read-only GUI observation, permission loss and release"
    );

    prepare();
    backend.set_samples(0, 0.);
    let operation = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    let status = fixture.call(&["status"], 0);
    assert_eq!(status["data"]["audio_capture"]["stage"], "first_frame");
    phase(&fixture, Phase::Failed);
    let result = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["stage"],
        "first_frame"
    );
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["outcome"],
        "timeout"
    );
    released(&fixture);
    asr.assert_no_job();

    let first = backend.counts();
    let operation = cli_start(&fixture);
    phase(&fixture, Phase::Recording);
    fixture.call(&["dictation", "stop", &operation], 0);
    phase(&fixture, Phase::Failed);
    released(&fixture);
    assert_eq!(
        backend.counts(),
        (first.0 + 1, first.1 + 1, first.2 + 1, first.3 + 1)
    );
    let result = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(result["data"]["retry_available"], false);
    assert_eq!(result["data"]["fragment_available"], false);
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["outcome"],
        "failed"
    );
    println!("audio-start immediate stop: admitted input with zero frames did not submit ASR");

    prepare();
    backend.set_samples(1024, 0.125);
    let (finish_write, writing) = backend.block_first_frame_write();
    let operation = cli_start(&fixture);
    until(|| writing.try_recv().is_ok());
    let started = Instant::now();
    let status = fixture.call(&["status"], 0);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(status["data"]["audio_capture"]["stage"], "checking_input");
    phase(&fixture, Phase::Failed);
    let result = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["stage"],
        "first_frame"
    );
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["outcome"],
        "timeout"
    );
    assert_eq!(
        fixture.call(&["status"], 0)["data"]["audio_capture"]["lane_held"],
        true
    );
    assert_eq!(cache_count(), 1);
    finish_write.send(()).unwrap();
    released(&fixture);
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    println!(
        "audio-start blocked first write: controller timed out, late return did not publish first PCM or submit ASR"
    );

    prepare();
    let first = backend.counts();
    let (finish_write, writing) = backend.block_first_frame_write();
    let operation = cli_start(&fixture);
    until(|| writing.try_recv().is_ok());
    backend.notify_engine_configuration();
    finish_write.send(()).unwrap();
    // Take no Stop action. Recovery must settle instead of opening a new
    // tap on a recording whose first write could not be committed.
    phase(&fixture, Phase::Failed);
    released(&fixture);
    assert_eq!(
        backend.counts(),
        (first.0 + 1, first.1 + 1, first.2 + 1, first.3 + 1)
    );
    let result = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["stage"],
        "recovering"
    );
    assert_eq!(
        result["data"]["capture_failure"]["fault"]["outcome"],
        "failed"
    );
    assert_eq!(result["data"]["fragment_available"], false);
    assert_eq!(result["data"]["retry_available"], false);
    assert_eq!(cache_count(), 1);
    asr.assert_no_job();
    println!(
        "audio-start first-write reconfiguration: failed before opening a replacement, without Stop or ASR"
    );

    use objc2_core_audio::kAudioHardwareIllegalOperationError as REJECTED;
    for revoke_permission in [true, false] {
        prepare();
        let operation = cli_start(&fixture);
        phase(&fixture, Phase::Recording);
        sampled(&fixture);
        let before = backend.counts();
        backend.reject_next_binding(REJECTED);
        let (resume, entered) = backend.block_final_recovery_check();
        backend.set_default(2);
        backend.disconnect(1);
        until(|| entered.try_recv().is_ok());
        assert_eq!(backend.counts().0, before.0 + 1);
        if revoke_permission {
            backend.set_authorized(false);
        }
        resume.send(()).unwrap();
        phase(&fixture, Phase::Failed);
        released(&fixture);
        assert_eq!(backend.counts().2, before.2);
        let status = fixture.call(&["status"], 0);
        let capture = &status["data"]["audio_capture"];
        assert_eq!(capture["fault"]["stage"], "recovering");
        assert_eq!(capture["fault"]["outcome"], "failed");
        let result = fixture.call(&["dictation", "result", &operation], 1);
        assert_eq!(result["data"]["capture_failure"]["fault"], capture["fault"]);
        assert_eq!(result["data"]["fragment_available"], false);
        let record = journal(&fixture.socket)
            .into_iter()
            .find(|row| row["attempt"] == capture["attempt"] && row["event"] == "failure")
            .unwrap();
        if revoke_permission {
            owner.with_controller(|c| assert!(c.message.contains("麦克风权限"), "{}", c.message));
            assert!(capture["fault"].get("system_error").is_none());
            assert!(record.get("system_error").is_none());
        } else {
            let system_error = json!({"domain": "NSOSStatusErrorDomain", "code": REJECTED});
            assert_eq!(capture["fault"]["system_error"], system_error);
            assert_eq!(record["system_error"], system_error);
        }
        assert_eq!(cache_count(), 1);
        asr.assert_no_job();
    }
    println!(
        "audio-start recovery verification: final permission failure had no native code, final binding rejection retained it"
    );

    prepare();
    ready_cue::exercise(&fixture, &backend, &asr, alert_probe, alert_count);

    prepare();
    binding_retry(&fixture, &backend, &asr);
    operation_trace_failures(&fixture, &backend, &asr);

    prepare();
    let first = backend.counts();
    let _keep_init_blocked_until_process_exit = backend.block_next_open();
    cli_start(&fixture);
    until(|| backend.counts().0 > first.0);
    phase(&fixture, Phase::Failed);
    let status = fixture.call(&["status"], 0);
    let capture = &status["data"]["audio_capture"];
    assert_eq!(capture["fault"]["stage"], "input_node");
    assert_eq!(capture["fault"]["outcome"], "timeout");
    assert_eq!(capture["stage"], "released");
    assert_eq!(capture["lane_held"], false);
    assert_eq!(status["data"]["audio_input_busy"], false);
    let records: Vec<_> = journal(&fixture.socket)
        .into_iter()
        .filter(|record| record["attempt"] == capture["attempt"])
        .collect();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["event"], "failure");
    assert_eq!(records[0]["lane_held"], true);
    assert_eq!(records[1]["event"], "released");
    assert_eq!(records[1]["lane_held"], false);
    println!(
        "audio-start quitting with timed-out input-node stall still blocked; attempt={}",
        capture["attempt"].as_str().unwrap()
    );
    assert_eq!(
        owner.should_terminate(sel!(applicationShouldTerminate:), &app),
        NSApplicationTerminateReply::TerminateNow
    );
    owner.ivars().timer.get().unwrap().invalidate();
    owner.with_controller(|c| assert!(!c.busy() && !c.audio_input_busy()));
    asr.assert_no_job();
    assert_eq!(backend.counts().2, first.2);
    folder.unwrap().close().unwrap();
    assert!(!root.exists());
    println!(
        "audio-start shutdown: TerminateNow and isolated storage removed while initialization was still blocked after timeout released the slot"
    );
    app.setDelegate(Some(ProtocolObject::from_ref(&**owner)));
    app.terminate(None);
    panic!("fixture process should exit while the native call is blocked");
}
