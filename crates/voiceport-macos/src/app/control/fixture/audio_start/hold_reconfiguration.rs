use super::*;
use crate::controller::AudioFixtureAsr;

pub(super) fn regression(fixture: &Fixture<'_>, backend: &Backend, asr: &AudioFixtureAsr) {
    let owner = &fixture.owner;
    owner.ivars().shortcut_mode.set(ShortcutMode::Hold);
    let (edges, incoming) = std::sync::mpsc::channel();
    owner.ivars().hotkey_rx.replace(Some(incoming));
    let press = |sequence| {
        let stroke = Stroke::fixture_stroke(sequence);
        owner.ivars().audio_fixture_stroke.set(Some(Some(stroke)));
        edges
            .send(HotKeyEvent::Press(KeyPress {
                binding: None,
                stroke,
                at: Instant::now(),
                application: None,
                target: None,
            }))
            .unwrap();
        phase(fixture, Phase::Recording);
        stroke
    };
    let release = |stroke| {
        owner.ivars().audio_fixture_stroke.set(Some(None));
        edges.send(HotKeyEvent::Release(stroke)).unwrap();
    };
    let continues_recording = || {
        let started = Instant::now();
        until(|| {
            owner.with_controller(|c| assert_eq!(c.state.phase, Phase::Recording, "{}", c.message));
            started.elapsed() >= Duration::from_millis(250)
        });
        asr.assert_no_job();
    };
    let finish = || {
        let mut generation = 0;
        owner.with_controller(|c| generation = c.state.generation());
        released(fixture);
        until(|| asr.complete(generation));
        phase(fixture, Phase::Ready);
        asr.assert_no_job();
    };
    let verify_stop = |source| {
        let status = fixture.call(&["status"], 0);
        let id = status["data"]["input"]["trace"]["trace_id"]
            .as_str()
            .unwrap();
        let trace = fixture.call(&["dictation", "trace", id], 0);
        let rows = trace["data"]["events"].as_array().unwrap();
        let position = |event| rows.iter().position(|row| row["event"] == event).unwrap();
        let stop = position("stop_requested");
        let sealed = position("capture_sealed");
        assert!(position("capture_started") < stop && stop < sealed);
        assert_eq!(rows[stop]["source"], source);
        assert_eq!(rows[sealed]["outcome"], "completed");
        assert!(rows[sealed]["summary"]["observed_frames"].as_u64().unwrap() > 0);
        assert!(rows.iter().all(|row| row["event"] != "overlay_hidden"));
    };

    let stroke = press(10);
    sampled(fixture);
    continues_recording();
    release(stroke);
    finish();
    verify_stop("shortcut_release");

    let stroke = press(11);
    owner.cancel_action(sel!(cancel:), None);
    phase(fixture, Phase::Idle);
    released(fixture);
    asr.assert_no_job();

    // The panel uses the same audio lane without owning a Hold stroke.
    owner.toggle_action(sel!(toggle:), None);
    phase(fixture, Phase::Recording);
    sampled(fixture);
    release(stroke);
    continues_recording();
    owner.toggle_action(sel!(toggle:), None);
    finish();
    verify_stop("ui_toggle");
    println!(
        "capture-stop trace: Hold release and UI toggle completed capture without a hide event"
    );

    for (sequence, replacement_change, expected_opens) in [
        (12, "none", 1),
        (13, "start", 2),
        (14, "late", 2),
        (15, "repeat", 2),
    ] {
        if replacement_change == "start" {
            backend.set_samples(0, 0.);
        }
        let stroke = press(sequence);
        if replacement_change != "start" {
            sampled(fixture);
        }
        let before = backend.counts();
        let resume_open = backend.block_next_open();
        // Earlier fixture cases leave device 1 at 48 kHz. Exercise a
        // notification with the same format before changing it in later cases.
        backend.reconfigure_open_input(if replacement_change == "none" {
            48_000
        } else {
            44_100
        });
        until(|| backend.counts().0 == before.0 + 1);
        match replacement_change {
            "start" => {
                backend.set_samples(1024, 0.125);
                backend.reconfigure_next_start_with_error(48_000);
            }
            "repeat" => {
                backend.reconfigure_next_start(48_000);
                backend.reconfigure_next_start(44_100);
            }
            _ => {}
        }
        let late_check =
            (replacement_change == "late").then(|| backend.block_next_final_default_id());
        resume_open.send(true).unwrap();
        if let Some((resume, entered)) = late_check {
            until(|| entered.try_recv().is_ok());
            backend.reconfigure_open_input(48_000);
            resume.send(()).unwrap();
        }

        if replacement_change == "repeat" {
            phase(fixture, Phase::Failed);
            released(fixture);
            assert_eq!(backend.counts().2, before.2);
            asr.assert_no_job();
            release(stroke);
        } else {
            until(|| {
                let mut recovered = false;
                owner.with_controller(|c| {
                    assert_ne!(
                        c.state.phase,
                        Phase::Failed,
                        "{replacement_change}: {}",
                        c.message
                    );
                    recovered = c
                        .microphone_route()
                        .is_some_and(|route| route.contains("已恢复录音"));
                });
                recovered
            });
            sampled(fixture);
            continues_recording();
            assert_eq!(backend.counts().2, before.2 + 1);
            release(stroke);
            finish();
        }
        assert_eq!(backend.counts().0, before.0 + expected_opens);
        println!(
            "audio-start Hold recovery: replacement={replacement_change}, opens={expected_opens}"
        );
    }
    owner.ivars().shortcut_mode.set(ShortcutMode::Toggle);
}

pub(super) fn stop_while_reopening(
    fixture: &Fixture<'_>,
    backend: &Backend,
    asr: &AudioFixtureAsr,
) {
    #[derive(Debug)]
    enum Case {
        Start,
        Late,
        Preferred,
        Fallback,
        StopDuringFallback,
        FallbackFinalDefaultChanged,
        FallbackFinalDefaultNotified,
        PreferredUidChanged,
        FallbackUidChanged,
        RetryUidChanged,
        LateUidChanged,
        RouteChanged,
    }
    let owner = &fixture.owner;
    for case in [
        Case::Start,
        Case::Late,
        Case::Preferred,
        Case::Fallback,
        Case::StopDuringFallback,
        Case::FallbackFinalDefaultChanged,
        Case::FallbackFinalDefaultNotified,
        Case::FallbackUidChanged,
        Case::RetryUidChanged,
        Case::LateUidChanged,
        Case::PreferredUidChanged,
        Case::RouteChanged,
    ] {
        let fallback_stop = matches!(
            case,
            Case::StopDuringFallback
                | Case::FallbackFinalDefaultChanged
                | Case::FallbackFinalDefaultNotified
                | Case::FallbackUidChanged
        );
        let preferred = fallback_stop
            || matches!(
                case,
                Case::Preferred | Case::Fallback | Case::PreferredUidChanged
            );
        backend.set_default(if preferred { 2 } else { 1 });
        owner.with_controller(|c| c.microphone_uid = preferred.then(|| "fixture-1".into()));
        let operation = cli_start(fixture);
        phase(fixture, Phase::Recording);
        sampled(fixture);

        let before = backend.counts();
        let first_open = backend.block_next_open();
        let second_open = backend.block_next_open();
        backend.reconfigure_open_input(44_100);
        until(|| backend.counts().0 == before.0 + 1);
        backend.reconfigure_next_start(48_000);
        first_open.send(true).unwrap();
        until(|| backend.counts().0 == before.0 + 2);
        let stop = || {
            let reply = fixture.call(&["dictation", "stop", &operation], 0);
            assert_eq!(reply["data"]["state"], "transcribing");
        };
        if !fallback_stop && !matches!(case, Case::Fallback) {
            stop();
        }
        if matches!(
            case,
            Case::Late | Case::RouteChanged | Case::RetryUidChanged | Case::LateUidChanged
        ) {
            let (resume, entered) = backend.block_next_final_default_id();
            if matches!(case, Case::RetryUidChanged) {
                backend.reconfigure_next_start(44_100);
            }
            second_open.send(true).unwrap();
            until(|| entered.try_recv().is_ok());
            if matches!(case, Case::RetryUidChanged | Case::LateUidChanged) {
                backend.replace_device_uid(1);
            } else {
                backend.reconfigure_open_input(44_100);
            }
            if matches!(case, Case::RouteChanged) {
                backend.set_default(2);
                assert!(backend.notify_default_changed());
                backend.set_default(1);
            }
            resume.send(()).unwrap();
        } else {
            let fallback = fallback_stop.then(|| backend.block_next_default_details());
            if matches!(case, Case::PreferredUidChanged) {
                backend.replace_device_uid(1);
            }
            backend.reconfigure_next_start(44_100);
            second_open.send(true).unwrap();
            if let Some((resume, entered)) = fallback {
                until(|| entered.try_recv().is_ok());
                if matches!(case, Case::FallbackUidChanged) {
                    backend.replace_device_uid(2);
                }
                stop();
                // The next combined identity lookup has grabbed the numeric
                // default ID, but has not read that device's details yet.
                let final_details = (!matches!(case, Case::FallbackUidChanged))
                    .then(|| backend.block_next_default_query());
                resume.send(()).unwrap();
                if let Some((resume, entered)) = final_details {
                    until(|| entered.try_recv().is_ok());
                    if matches!(
                        case,
                        Case::FallbackFinalDefaultChanged | Case::FallbackFinalDefaultNotified
                    ) {
                        backend.set_default(1);
                    }
                    if matches!(case, Case::FallbackFinalDefaultNotified) {
                        assert!(backend.notify_default_changed());
                    }
                    resume.send(()).unwrap();
                }
            }
        }

        if !matches!(case, Case::Fallback) {
            phase(fixture, Phase::Failed);
            released(fixture);
            let result = fixture.call(&["dictation", "result", &operation], 1);
            let fragment = !matches!(
                case,
                Case::RouteChanged
                    | Case::FallbackFinalDefaultChanged
                    | Case::FallbackFinalDefaultNotified
                    | Case::FallbackUidChanged
                    | Case::RetryUidChanged
                    | Case::LateUidChanged
                    | Case::PreferredUidChanged
            );
            assert_eq!(result["data"]["fragment_available"], fragment, "{case:?}");
            if fragment {
                fixture.call(&["dictation", "fragment", &operation], 0);
                fixture.call(&["dictation", "cancel", &operation], 0);
            }
            assert_eq!(backend.counts().0, before.0 + 2);
            assert_eq!(backend.counts().2, before.2);
            println!(
                "audio-start Stop during retry: case={case:?}, fragment={fragment}, no extra open, tap or ASR"
            );
        } else {
            until(|| {
                let mut recovered = false;
                owner.with_controller(|c| {
                    assert_ne!(c.state.phase, Phase::Failed, "{}", c.message);
                    recovered = c
                        .microphone_route()
                        .is_some_and(|route| route.contains("Synthetic input 2"));
                });
                recovered
            });
            assert_eq!(backend.counts().0, before.0 + 3);
            assert_eq!(backend.counts().2, before.2 + 1);
            fixture.call(&["dictation", "cancel", &operation], 0);
            released(fixture);
            println!(
                "audio-start retry while recording: preferred exhausted, verified default attached once"
            );
        }
        asr.assert_no_job();
        backend.replace_device_uid(0);
    }
    backend.set_default(1);
    owner.with_controller(|c| c.microphone_uid = None);
}
