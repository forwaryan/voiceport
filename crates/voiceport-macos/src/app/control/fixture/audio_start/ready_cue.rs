use super::*;
use crate::controller::AudioFixtureAsr;

pub(super) fn exercise(
    fixture: &Fixture<'_>,
    backend: &Backend,
    asr: &AudioFixtureAsr,
    probe: *const (),
    plays: fn() -> u32,
) {
    let owner = &fixture.owner;
    let defaults = Defaults::new();
    let cue = crate::app::recording_ready_cue::Fixture::new(defaults.store.clone(), probe);
    assert!(owner.ivars().recording_ready_cue_fixture.set(cue).is_ok());
    let poll_cue = || owner.poll_recording_ready_cue();
    let view = NSView::initWithFrame(NSView::alloc(owner.mtm()), rect(0., 0., 550., 450.));
    owner.build_settings_page(&view);
    let setting = owner.ivars().recording_ready_cue_switch.get().unwrap();
    let get = || fixture.call(&["preferences", "get"], 0)["data"]["recording_ready_cue"].clone();
    assert_eq!(get(), false);
    assert_eq!(setting.state(), NSControlStateValueOff);
    owner.toggle_action(sel!(toggle:), None);
    sampled(fixture);
    poll_cue();
    assert_eq!(plays(), 0, "disabled after the first admitted frame");
    let cancel = || {
        owner.cancel_action(sel!(cancel:), None);
        released(fixture);
        asr.assert_no_job();
    };
    cancel();

    let enable = || fixture.call(&["preferences", "set", "recording-ready-cue", "on"], 0);
    assert_eq!(enable()["data"]["recording_ready_cue"], true);
    assert_eq!(setting.state(), NSControlStateValueOn);
    setting.setState(NSControlStateValueOff);
    assert!(unsafe { setting.sendAction_to(setting.action(), setting.target().as_deref()) });
    assert_eq!(get(), false);
    enable();

    let stroke = Stroke::fixture_stroke(100);
    let (edges, incoming) = std::sync::mpsc::channel();
    owner.ivars().hotkey_rx.replace(Some(incoming));
    let press = || {
        edges
            .send(HotKeyEvent::Press(KeyPress {
                stroke,
                at: Instant::now(),
                application: None,
                target: None,
            }))
            .unwrap()
    };
    let release = || {
        owner.ivars().audio_fixture_stroke.set(Some(None));
        edges.send(HotKeyEvent::Release(stroke)).unwrap();
    };
    let stop = |mode| {
        if mode == ShortcutMode::Hold {
            release()
        } else {
            press()
        }
    };
    let start = |mode| {
        owner.ivars().shortcut_mode.set(mode);
        owner.ivars().audio_fixture_stroke.set(Some(Some(stroke)));
        press();
    };
    let finish = || {
        let mut generation = 0;
        owner.with_controller(|c| generation = c.state.generation());
        until(|| asr.complete(generation));
        phase(fixture, Phase::Ready);
        released(fixture);
    };
    let opens = backend.counts();
    let resume_open = backend.block_next_open();
    start(ShortcutMode::Hold);
    until(|| backend.counts().0 > opens.0);
    phase(fixture, Phase::Permissions);
    release();
    phase(fixture, Phase::Idle);
    resume_open.send(true).unwrap();
    released(fixture);
    poll_cue();
    assert_eq!(
        (backend.counts().2, plays()),
        (opens.2, 0),
        "released before tap admission"
    );

    for mode in [ShortcutMode::Hold, ShortcutMode::Toggle] {
        let before = plays();
        let (first_frame, entered) = backend.block_next_samples();
        start(mode);
        phase(fixture, Phase::Recording);
        until(|| entered.try_recv().is_ok());
        assert_eq!(fixture.call(&["status"], 0)["data"]["state"], "recording");
        assert_eq!(plays(), before, "capture opened without any frames");

        let (next_frame, entered) = backend.block_next_samples();
        first_frame.send(()).unwrap();
        entered
            .recv_timeout(LIMIT)
            .expect("audio progresses without the AppKit run loop");
        assert_eq!(plays(), before);
        until(|| plays() == before + 1);
        assert_eq!(fixture.call(&["status"], 0)["data"]["state"], "recording");
        let (third_frame, entered) = backend.block_next_samples();
        next_frame.send(()).unwrap();
        until(|| entered.try_recv().is_ok());
        poll_cue();
        assert_eq!(
            plays(),
            before + 1,
            "additional admitted frame cannot replay"
        );
        stop(mode);
        pump();
        third_frame.send(()).unwrap();
        finish();
        assert_eq!(plays(), before + 1);

        // The first frame is pending when the same tick sees the stop edge.
        let (first_frame, entered) = backend.block_next_samples();
        start(mode);
        phase(fixture, Phase::Recording);
        until(|| entered.try_recv().is_ok());
        let (next_frame, entered) = backend.block_next_samples();
        first_frame.send(()).unwrap();
        entered.recv_timeout(LIMIT).unwrap();
        stop(mode);
        owner.tick(sel!(tick:), None);
        next_frame.send(()).unwrap();
        finish();
        assert_eq!(plays(), before + 1);
    }

    let before = plays();
    let (first_frame, entered) = backend.block_next_samples();
    start(ShortcutMode::Hold);
    phase(fixture, Phase::Recording);
    until(|| entered.try_recv().is_ok());
    owner.ivars().audio_fixture_stroke.set(Some(None));
    first_frame.send(()).unwrap();
    sampled(fixture);
    owner.tick(sel!(tick:), None);
    assert_eq!(plays(), before, "physical release ahead of Carbon key-up");
    release();
    pump();
    finish();

    let pending_first_frame = || {
        let (first_frame, entered) = backend.block_next_samples();
        start(ShortcutMode::Toggle);
        phase(fixture, Phase::Recording);
        until(|| entered.try_recv().is_ok());
        let (next_frame, entered) = backend.block_next_samples();
        first_frame.send(()).unwrap();
        entered.recv_timeout(LIMIT).unwrap();
        next_frame
    };
    let next_frame = pending_first_frame();
    owner.cancel_action(sel!(cancel:), None);
    poll_cue();
    assert_eq!(plays(), before, "cancel with a pending first frame");
    next_frame.send(()).unwrap();
    released(fixture);

    #[cfg(target_arch = "aarch64")]
    {
        let next_frame = pending_first_frame();
        owner.with_controller(|c| {
            c.emit_fixture_audio_failure(c.state.generation(), "Synthetic writer failure")
        });
        owner.tick(sel!(tick:), None);
        phase(fixture, Phase::Failed);
        assert_eq!(
            plays(),
            before,
            "capture failure takes precedence over the pending cue"
        );
        next_frame.send(()).unwrap();
        released(fixture);
    }

    let next_frame = pending_first_frame();
    backend.reconfigure_open_input(48_000);
    poll_cue();
    assert_eq!(
        plays(),
        before,
        "an invalidated tap cannot signal readiness"
    );
    let opens = backend.counts().0;
    let reopen = backend.block_next_open();
    next_frame.send(()).unwrap();
    until(|| backend.counts().0 > opens);
    let (recovered_frame, entered) = backend.block_next_samples();
    reopen.send(true).unwrap();
    until(|| {
        let mut recovered = false;
        owner.with_controller(|c| {
            recovered = c
                .microphone_route()
                .is_some_and(|r| r.contains("已恢复录音"))
        });
        recovered
    });
    until(|| entered.try_recv().is_ok());
    let (next_frame, entered) = backend.block_next_samples();
    recovered_frame.send(()).unwrap();
    entered.recv_timeout(LIMIT).unwrap();
    poll_cue();
    assert_eq!(
        plays(),
        before,
        "confirmed replacement and its new frames cannot replay"
    );
    owner.cancel_action(sel!(cancel:), None);
    next_frame.send(()).unwrap();
    released(fixture);
    backend.set_samples(0, 0.);
    start(ShortcutMode::Toggle);
    phase(fixture, Phase::Recording);
    assert_eq!(
        plays(),
        before,
        "cancelled tap and its successor have no cue"
    );
    cancel();
    backend.set_samples(1024, 0.125);

    backend.set_authorized(false);
    start(ShortcutMode::Toggle);
    phase(fixture, Phase::Failed);
    backend.set_authorized(true);
    let fail = backend.block_next_open();
    let opens = backend.counts().0;
    start(ShortcutMode::Toggle);
    until(|| backend.counts().0 > opens);
    fail.send(false).unwrap();
    phase(fixture, Phase::Failed);
    released(fixture);
    poll_cue();
    assert_eq!(
        plays(),
        before,
        "permission and device failures did not submit an alert"
    );
    let cli = cli_start(fixture);
    sampled(fixture);
    poll_cue();
    fixture.call(&["dictation", "cancel", &cli], 0);
    released(fixture);
    assert_eq!(plays(), before);
    println!(
        "recording-ready-cue: {} AudioServicesPlayAlertSoundWithCompletion calls on main with ID 0x1000 and null completion; GUI/CLI, Hold/Toggle, early release, repeat, cancellation, failure and recovery passed",
        plays()
    );
}
