use super::*;
use crate::controller::AudioFixtureAsr;

pub(super) fn exercise(fixture: &Fixture<'_>, backend: &Backend, asr: &AudioFixtureAsr) {
    let owner = &fixture.owner;
    let defaults = Defaults::new();
    assert!(
        owner
            .ivars()
            .recording_ready_cue_fixture
            .set(crate::app::recording_ready_cue::Fixture {
                defaults: defaults.store.clone(),
                plays: Cell::new(0),
            })
            .is_ok()
    );
    let plays = &owner
        .ivars()
        .recording_ready_cue_fixture
        .get()
        .unwrap()
        .plays;
    let view = NSView::initWithFrame(NSView::alloc(owner.mtm()), rect(0., 0., 550., 450.));
    owner.build_settings_page(&view);
    let setting = owner.ivars().recording_ready_cue_switch.get().unwrap();
    let get = || fixture.call(&["preferences", "get"], 0)["data"]["recording_ready_cue"].clone();
    assert_eq!(get(), false);
    assert_eq!(setting.state(), NSControlStateValueOff);
    owner.toggle_action(sel!(toggle:), None);
    sampled(fixture);
    assert_eq!(plays.get(), 0);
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
    for mode in [ShortcutMode::Hold, ShortcutMode::Toggle] {
        let before = plays.get();
        let (first_frame, entered) = backend.block_next_samples();
        start(mode);
        phase(fixture, Phase::Recording);
        until(|| entered.try_recv().is_ok());
        assert_eq!(fixture.call(&["status"], 0)["data"]["state"], "recording");
        assert_eq!(plays.get(), before, "capture opened without any frames");

        let (next_frame, entered) = backend.block_next_samples();
        first_frame.send(()).unwrap();
        entered
            .recv_timeout(LIMIT)
            .expect("audio progresses without the AppKit run loop");
        assert_eq!(plays.get(), before);
        until(|| plays.get() == before + 1);
        assert_eq!(fixture.call(&["status"], 0)["data"]["state"], "recording");
        let (third_frame, entered) = backend.block_next_samples();
        next_frame.send(()).unwrap();
        until(|| entered.try_recv().is_ok());
        assert_eq!(plays.get(), before + 1);
        stop(mode);
        pump();
        third_frame.send(()).unwrap();
        finish();
        assert_eq!(plays.get(), before + 1);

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
        assert_eq!(plays.get(), before + 1);
    }

    let before = plays.get();
    let (first_frame, entered) = backend.block_next_samples();
    start(ShortcutMode::Hold);
    phase(fixture, Phase::Recording);
    until(|| entered.try_recv().is_ok());
    owner.ivars().audio_fixture_stroke.set(Some(None));
    first_frame.send(()).unwrap();
    sampled(fixture);
    owner.tick(sel!(tick:), None);
    assert_eq!(
        plays.get(),
        before,
        "physical release ahead of Carbon key-up"
    );
    release();
    pump();
    finish();

    for invalidate in [false, true] {
        let (first_frame, entered) = backend.block_next_samples();
        start(ShortcutMode::Toggle);
        phase(fixture, Phase::Recording);
        until(|| entered.try_recv().is_ok());
        let (next_frame, entered) = backend.block_next_samples();
        first_frame.send(()).unwrap();
        entered.recv_timeout(LIMIT).unwrap();
        if invalidate {
            backend.reconfigure_open_input(48_000);
            owner.tick(sel!(tick:), None);
            assert_eq!(
                plays.get(),
                before,
                "an invalidated tap cannot signal readiness"
            );
        }
        owner.cancel_action(sel!(cancel:), None);
        next_frame.send(()).unwrap();
        released(fixture);
        assert_eq!(
            plays.get(),
            before,
            "cancelled capture cannot signal readiness"
        );
    }
    backend.set_samples(0, 0.);
    start(ShortcutMode::Toggle);
    phase(fixture, Phase::Recording);
    assert_eq!(
        plays.get(),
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
    let cli = cli_start(fixture);
    sampled(fixture);
    fixture.call(&["dictation", "cancel", &cli], 0);
    released(fixture);
    assert_eq!(plays.get(), before);
    println!(
        "recording-ready-cue: isolated GUI/CLI settings, Hold/Toggle, first frame, repeat, stop, cancel, stale, denied, device failure and CLI exclusion passed"
    );
}
