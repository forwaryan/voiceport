//! A mounted, offscreen AppKit window with synthetic focus, strokes and audio.
use super::*;
use crate::{
    audio::devices::fixture::Backend,
    controller::AudioFixtureAsr,
    hotkey::{HotKeyEvent, Stroke},
};

pub(in crate::app::first_run) fn run(
    delegate: &Delegate,
    backend: &Backend,
    asr: &AudioFixtureAsr,
) {
    let iv = delegate.ivars();
    let panel = iv.first_run.get().unwrap();
    let practice = &panel.practice;
    let app = NSApplication::sharedApplication(delegate.mtm());
    iv.shortcut_binding.set(Shortcut::ALTERNATIVE);
    let (tx, rx) = std::sync::mpsc::channel();
    iv.hotkey_rx.replace(Some(rx));
    let sequence = Cell::new(0);
    let press = || {
        sequence.set(sequence.get() + 1);
        KeyPress {
            stroke: Stroke::fixture_stroke(sequence.get()),
            at: Instant::now(),
            application: Some(NSRunningApplication::currentApplication()),
            target: None,
        }
    };
    let poll = |active| {
        iv.audio_fixture_stroke.set(Some(active));
        delegate.poll_shortcut();
        delegate.poll_toggle_shortcut();
    };
    let enqueue = |press, native_at| {
        if let Some(event) = delegate.classify_first_run_press(press, native_at) {
            tx.send(event).unwrap();
        }
    };
    let down = || {
        let event = press();
        let stroke = event.stroke;
        enqueue(event, event_time());
        poll(Some(stroke));
        stroke
    };
    let up = |stroke| {
        tx.send(HotKeyEvent::Release(stroke)).unwrap();
        poll(None);
    };
    let render = || {
        delegate.with_controller(|c| {
            let microphone = c.capture_permission_status().0;
            panel.render(
                readiness::Readiness {
                    instance: readiness::Instance::Matched,
                    microphone: if microphone == "authorized" {
                        Permission::Granted
                    } else {
                        Permission::Denied
                    },
                    speech: Permission::NotDetermined,
                    accessibility: Permission::Denied,
                    hotkey: if panel.practice_registered(delegate) {
                        Hotkey::Registered
                    } else {
                        Hotkey::Unknown
                    },
                    next_steps: Vec::new(),
                },
                c.automatic,
                false,
                &iv.shortcut_binding.get().label(),
                !c.busy(),
            );
            panel.render_trial(c, microphone, true);
            panel.render_practice(delegate, c);
        });
    };
    let click = || {
        unsafe { practice.button.performClick(None) };
        render();
    };
    let status = || practice.status.stringValue().to_string();
    let result = || panel.trial_text.string().to_string();
    let wait = |phase, predicate: &dyn Fn(&Controller) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ready = false;
            delegate.with_controller(|c| {
                delegate.poll_dictation(c);
                ready = c.state.phase == phase && predicate(c);
                assert!(
                    ready || Instant::now() < deadline,
                    "{phase:?}: {:?}, {}",
                    c.state.phase,
                    c.message
                );
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        render();
    };
    let recording = || {
        wait(Phase::Recording, &|c| c.capture_level().is_some());
        practice.exercise.get().unwrap().generation.unwrap()
    };
    let idle = || wait(Phase::Idle, &|c| !c.audio_input_busy());

    render();
    assert!(!practice.button.isEnabled());
    assert!(status().contains("请先注册听写快捷键"));
    delegate.toggle_first_run_practice(&practice.button);
    assert!(!practice.is_armed());
    practice.fixture_focused.set(Some(true));

    backend.set_authorized(false);
    render();
    assert!(!practice.button.isEnabled() && panel.trial.isEnabled());
    assert!(status().contains("请先授权麦克风"));
    delegate.toggle_first_run_practice(&practice.button);
    assert!(!practice.is_armed());
    backend.set_authorized(true);
    let mut source = String::new();
    delegate.with_controller(|c| source = std::mem::replace(&mut c.source_id, "missing".into()));
    render();
    assert!(!practice.button.isEnabled() && panel.trial.isEnabled());
    assert!(status().contains("来源不可用"));
    delegate.with_controller(|c| {
        c.source_id = source;
        c.language = "ja".into();
    });
    render();
    assert!(!practice.button.isEnabled() && panel.trial.isEnabled());
    assert!(status().contains("不支持所选语言"));
    delegate.with_controller(|c| c.language = "zh".into());
    render();
    assert!(practice.button.isEnabled());

    let old = press();
    let old_at = event_time();
    click();
    assert!(practice.is_armed() && !panel.trial.isEnabled());
    assert!(status().contains(&Shortcut::ALTERNATIVE.label()));
    assert!(status().contains("等待按下快捷键"));
    capture_layout(panel, unsafe { NSAppearanceNameAqua }, "light");
    let before = backend.counts();
    enqueue(old, old_at);
    poll(None);
    delegate.with_controller(|c| assert!(c.first_run_trial().is_none()));
    backend.set_authorized(false);
    down();
    render();
    assert!(!practice.is_armed() && !practice.button.isEnabled());
    assert_eq!(backend.counts(), before);
    asr.assert_no_job();
    backend.set_authorized(true);
    render();

    for mode in [ShortcutMode::Toggle, ShortcutMode::Hold] {
        iv.shortcut_mode.set(mode);
        click();
        if mode == ShortcutMode::Hold {
            let before = backend.counts();
            let tap = press();
            let stroke = tap.stroke;
            enqueue(tap, event_time());
            tx.send(HotKeyEvent::Release(stroke)).unwrap();
            poll(None);
            render();
            assert!(status().contains(RELEASED_EARLY));

            let stroke = down();
            delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Permissions));
            up(stroke);
            idle();
            assert!(status().contains(RELEASED_EARLY));

            down();
            iv.audio_fixture_stroke.set(Some(None));
            idle();
            assert!(status().contains(RELEASED_EARLY));
            assert_eq!(backend.counts(), before);
            asr.assert_no_job();
        }
        let stroke = down();
        if mode == ShortcutMode::Toggle {
            up(stroke);
        }
        let generation = recording();
        assert!(status().contains("正在录音"));
        if mode == ShortcutMode::Hold {
            capture_layout(panel, unsafe { NSAppearanceNameDarkAqua }, "dark");
            up(stroke);
        } else {
            assert!(status().contains("再按一次"));
            let second = down();
            up(second);
        }
        wait(Phase::Transcribing, &|c| !c.finalizing_capture());
        assert!(status().contains("正在本机转写"));
        asr.take_live_local(generation, true);
        asr.send_result(generation, Ok("Synthetic shortcut result"));
        wait(Phase::Ready, &|c| !c.audio_input_busy());
        assert!(!practice.is_armed() && panel.trial.isEnabled());
        assert!(status().contains("快捷键练习完成"));
        assert_eq!(result(), "Synthetic shortcut result");
        if mode == ShortcutMode::Hold {
            capture_layout(panel, unsafe { NSAppearanceNameDarkAqua }, "completed");
        }
        delegate.with_controller(|c| {
            assert_eq!(c.transcript, "Previous dictation");
            assert!(c.automatic && !c.has_recent_dictations());
            assert!(c.gui_dictation_receipt().is_none() && !c.has_retained_recording());
        });
        assert!(iv.last_start_trace.borrow().is_none());
        assert_eq!(backend.counts().2, backend.counts().3);
    }

    // Fresh strokes after practice use the normal route. Change only the
    // fixture controller's in-memory delivery flag to avoid target capture.
    delegate.with_controller(|c| c.automatic = false);
    for mode in [ShortcutMode::Hold, ShortcutMode::Toggle] {
        iv.shortcut_mode.set(mode);
        let stroke = down();
        delegate.with_controller(|c| {
            assert_eq!(c.state.phase, Phase::Permissions);
            assert!(c.first_run_trial().is_none());
        });
        assert_eq!(
            iv.last_start_trace.borrow().as_ref().unwrap()["outcome"],
            "panel_only"
        );
        if mode == ShortcutMode::Hold {
            up(stroke);
        } else {
            delegate.with_controller(Controller::cancel);
        }
        idle();
    }
    // The real menu action can start without resigning the first-run window.
    let menu_toggle = || {
        assert!(unsafe { app.sendAction_to_from(sel!(toggle:), Some(delegate), None) });
    };
    click();
    let armed_at = practice.exercise.get().unwrap().armed_at;
    let mut before = None;
    delegate.with_controller(|c| {
        before = Some((
            c.state.generation(),
            std::mem::replace(&mut c.source_id, "missing".into()),
        ));
    });
    let (generation, source) = before.unwrap();
    menu_toggle();
    delegate.with_controller(|c| {
        // A rejected GUI start can still allocate a session for its receipt.
        assert_ne!(c.state.generation(), generation);
        assert_eq!(c.state.phase, Phase::Failed);
        assert!(!c.busy() && c.first_run_trial().is_none());
        c.source_id.clone_from(&source);
    });
    assert!(matches!(
        delegate.classify_first_run_press(press(), event_time()),
        Some(HotKeyEvent::PracticePress(_, owner)) if owner == armed_at
    ));
    click();

    let mut outcomes = Vec::new();
    for phase in [Phase::Permissions, Phase::Recording] {
        click();
        let queued = delegate
            .classify_first_run_press(press(), event_time())
            .unwrap();
        assert!(matches!(queued, HotKeyEvent::PracticePress(..)));
        let delayed = press();
        let delayed_at = event_time();
        let resume = (phase == Phase::Permissions).then(|| backend.block_next_open());
        menu_toggle();
        let mut ordinary_generation = 0;
        delegate.with_controller(|c| {
            assert_eq!(c.state.phase, Phase::Permissions);
            assert!(c.first_run_trial().is_none());
            assert_eq!(c.source_id, source);
            assert_eq!(c.language, "zh");
            assert!(!c.automatic);
            ordinary_generation = c.state.generation();
        });
        {
            let trace = iv.last_start_trace.borrow();
            let trace = trace.as_ref().unwrap();
            assert_eq!(trace["origin"], "window_or_menu");
            assert_eq!(trace["session"], ordinary_generation);
        }
        wait(phase, &|c| match phase {
            Phase::Permissions => c.opening_microphone(),
            _ => c.capture_level().is_some(),
        });
        assert!(!practice.is_armed());
        assert!(status().contains("已开始普通听写"));
        tx.send(queued).unwrap();
        poll(None);
        delegate.with_controller(|c| assert_eq!(c.state.phase, phase));

        assert!(event_time() - delayed_at < START_DEADLINE.as_secs_f64());
        let routed = delegate.classify_first_run_press(delayed, delayed_at);
        let normal_route = matches!(routed, Some(HotKeyEvent::Press(_)));
        let rejected = routed.is_none();
        if let Some(event) = routed {
            tx.send(event).unwrap();
        }
        poll(None);
        let mut unchanged = false;
        delegate.with_controller(|c| {
            unchanged = c.state.phase == phase && c.state.generation() == ordinary_generation;
            println!(
                "menu takeover probe: {phase:?}, normal_route={normal_route}, after={:?}",
                c.state.phase
            );
        });
        outcomes.push(rejected && unchanged);
        if unchanged {
            // A synthetic press whose source time follows the real menu action.
            down();
        }
        if let Some(resume) = resume {
            resume.send(true).unwrap();
            idle();
            asr.assert_no_job();
        } else {
            wait(Phase::Transcribing, &|c| !c.finalizing_capture());
            asr.take_local_with_retry(ordinary_generation, true, true);
            asr.send_result(ordinary_generation, Ok(""));
            wait(Phase::Ready, &|c| !c.audio_input_busy());
        }
    }
    assert_eq!(
        outcomes,
        [true, true],
        "menu takeover let late practice presses stop ordinary capture"
    );
    println!(
        "shortcut practice repair: a fresh Toggle stopped ordinary menu recording; queued and first-callback old presses did not stop preparation or recording"
    );

    // The press occurred inside the armed window but Carbon first delivered it
    // after the explicit cancellation. The window is still focused.
    click();
    let armed_at = practice.exercise.get().unwrap().armed_at;
    let delayed_at = event_time();
    let delayed = press();
    click();
    assert!(!practice.is_armed() && status().contains("已取消快捷键练习"));
    assert!(delayed_at >= armed_at && delayed_at < event_time());
    assert!(event_time() - delayed_at < START_DEADLINE.as_secs_f64());
    let before = backend.counts();
    delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Ready));
    let routed = delegate.classify_first_run_press(delayed, delayed_at);
    let normal_route = matches!(routed, Some(HotKeyEvent::Press(_)));
    let rejected = routed.is_none();
    if let Some(event) = routed {
        tx.send(event).unwrap();
    }
    poll(None);
    delegate.with_controller(|c| {
        assert!(
            rejected && c.state.phase == Phase::Ready,
            "first Carbon callback after explicit cancel: normal_route={normal_route}, phase={:?}",
            c.state.phase
        );
    });
    assert_eq!(backend.counts(), before);
    asr.assert_no_job();
    down();
    delegate.with_controller(|c| {
        assert_eq!(c.state.phase, Phase::Permissions);
        assert!(c.first_run_trial().is_none());
        c.cancel();
    });
    idle();
    println!(
        "shortcut practice repair: explicit cancel rejected a short-delayed practice press; a new press still reached ordinary permission preparation"
    );

    // Carbon delivered this down more than 60 seconds after the exercise ended.
    // The ordinary Instant is clamped newer than the scope; the raw time is within it.
    let now = event_time();
    practice.ended.borrow_mut().push(RetiredExercise {
        interval: (now - 63.1)..(now - 61.1),
        reject_before: now - 63.1,
    });
    let before = backend.counts();
    let mapped_now = Instant::now();
    let delayed = KeyPress {
        at: mapped_now
            .checked_sub(Duration::from_secs(60))
            .unwrap_or(mapped_now),
        application: None,
        ..press()
    };
    assert!(
        delegate
            .classify_first_run_press(delayed, now - 62.1)
            .is_none()
    );
    poll(None);
    delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Idle));
    assert_eq!(backend.counts(), before);
    asr.assert_no_job();
    println!(
        "shortcut practice repair: the >60-second-old Carbon press did not start ordinary recording"
    );

    for foreign_app in [false, true] {
        click();
        let old = delegate
            .classify_first_run_press(press(), event_time())
            .unwrap();
        assert!(matches!(old, HotKeyEvent::PracticePress(..)));
        practice.fixture_focused.set(Some(false));
        let mut new = press();
        if foreign_app {
            new.application = None;
            new.target = Some(crate::input_target::ApplicationTarget {
                pid: 12345,
                bundle: "voiceport.fixture.foreign".into(),
            });
        }
        let new_at = event_time();
        let late_callback = KeyPress {
            application: new.application.clone(),
            target: new.target.clone(),
            ..press()
        };
        let late_at = event_time();
        let new = delegate.classify_first_run_press(new, new_at).unwrap();
        assert!(matches!(new, HotKeyEvent::Press(_)));
        assert!(
            practice.is_armed(),
            "AppKit has not notified the delegate yet"
        );
        let mut generation = 0;
        delegate.with_controller(|c| generation = c.state.generation());
        tx.send(old).unwrap();
        tx.send(new).unwrap();
        poll(None);
        assert!(!practice.is_armed());
        assert!(
            practice
                .ended
                .borrow()
                .iter()
                .any(|scope| scope.interval.contains(&new_at) && scope.interval.contains(&late_at))
        );
        assert!(matches!(
            delegate.classify_first_run_press(late_callback, late_at),
            Some(HotKeyEvent::Press(_))
        ));
        delegate.with_controller(|c| assert_eq!(c.state.generation(), generation));
        poll(None);
        delegate.with_controller(|c| {
            assert_eq!(c.state.phase, Phase::Permissions);
            assert!(c.state.generation() > generation && c.first_run_trial().is_none());
            c.cancel();
        });
        idle();
        practice.fixture_focused.set(Some(true));
        render();
    }
    println!(
        "shortcut practice repair: queued old practice presses were discarded; fresh other-window and external presses used ordinary routing before the loss callback"
    );
    let window_delegate: &ProtocolObject<dyn NSWindowDelegate> = ProtocolObject::from_ref(delegate);
    let app_delegate: &ProtocolObject<dyn NSApplicationDelegate> =
        ProtocolObject::from_ref(delegate);
    for foreign_app in [false, true] {
        click();
        let old_at = event_time();
        // Observe this exact practice window still focused after the old down.
        // The down has not reached Carbon classification yet.
        delegate.with_controller(|c| delegate.sync_first_run_practice(c));
        practice.fixture_focused.set(Some(false));
        let after_focus_loss = || {
            let mut event = press();
            if foreign_app {
                event.application = None;
                event.target = Some(crate::input_target::ApplicationTarget {
                    pid: 12345,
                    bundle: "voiceport.fixture.foreign".into(),
                });
            }
            event
        };
        let new_at = event_time();
        if foreign_app {
            let notification = unsafe {
                NSNotification::notificationWithName_object(
                    NSApplicationDidResignActiveNotification,
                    Some(&app),
                )
            };
            app_delegate.applicationDidResignActive(&notification);
        } else {
            let notification = unsafe {
                NSNotification::notificationWithName_object(
                    NSWindowDidResignKeyNotification,
                    Some(&panel.window),
                )
            };
            window_delegate.windowDidResignKey(&notification);
        }
        assert!(!practice.is_armed());
        assert!(event_time() - old_at < START_DEADLINE.as_secs_f64());
        let before = backend.counts();
        let old = delegate.classify_first_run_press(after_focus_loss(), old_at);
        let normal_route = matches!(old, Some(HotKeyEvent::Press(_)));
        let rejected = old.is_none();
        if let Some(event) = old {
            tx.send(event).unwrap();
        }
        poll(None);
        delegate.with_controller(|c| {
            let phase = c.state.phase;
            if phase == Phase::Permissions {
                c.cancel(); // Keep even the negative control before audio admission.
            }
            assert!(
                rejected && phase == Phase::Idle,
                "first callback after observed focus loss: normal_route={normal_route}, phase={phase:?}"
            );
        });
        assert_eq!(backend.counts(), before);
        asr.assert_no_job();

        // Both callbacks observe the same destination. The new press happened
        // after the synthetic focus switch but before the loss notification.
        let new = delegate
            .classify_first_run_press(after_focus_loss(), new_at)
            .unwrap();
        assert!(matches!(new, HotKeyEvent::Press(_)));
        tx.send(new).unwrap();
        poll(None);
        delegate.with_controller(|c| {
            assert_eq!(c.state.phase, Phase::Permissions);
            assert!(c.first_run_trial().is_none());
            c.cancel();
        });
        idle();
        practice.fixture_focused.set(Some(true));
        render();
    }
    println!(
        "shortcut practice repair: late old keys rejected after window and app resignation, new keys before the notification still reached ordinary preparation"
    );
    delegate.with_controller(|c| c.automatic = true);
    render();

    // Cancellation during capture drops late press and ASR callbacks.
    click();
    down();
    let generation = recording();
    let (incoming, token) = asr.take_live_local(generation, false);
    let queued = delegate
        .classify_first_run_press(press(), event_time())
        .unwrap();
    assert!(matches!(queued, HotKeyEvent::PracticePress(..)));
    click();
    assert!(token.is_cancelled());
    drop(incoming);
    asr.stale_reply(generation);
    idle();
    tx.send(queued).unwrap();
    poll(None);
    delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Idle));
    assert!(status().contains("已取消快捷键练习"));

    click();
    let unrelated = NSView::initWithFrame(NSView::alloc(delegate.mtm()), NSRect::ZERO);
    let resign = |object: &AnyObject| unsafe {
        NSNotification::notificationWithName_object(NSWindowDidResignKeyNotification, Some(object))
    };
    window_delegate.windowDidResignKey(&resign(&unrelated));
    assert!(practice.is_armed());
    window_delegate.windowDidResignKey(&resign(&panel.window));
    render();
    assert!(!practice.is_armed() && status().contains(LOST_FOCUS));

    click();
    down();
    let generation = recording();
    let (incoming, token) = asr.take_live_local(generation, false);
    practice.fixture_focused.set(Some(false));
    drop(incoming);
    asr.stale_reply(generation);
    idle();
    assert!(token.is_cancelled() && !practice.is_armed());
    assert!(status().contains(LOST_FOCUS));

    practice.fixture_focused.set(Some(true));
    click();
    down();
    let generation = recording();
    let (incoming, token) = asr.take_live_local(generation, false);
    let old_at = event_time();
    let old = press();
    delegate.with_controller(|c| delegate.sync_first_run_practice(c));
    panel.window.close();
    assert!(token.is_cancelled() && !practice.is_armed());
    assert!(delegate.classify_first_run_press(old, old_at).is_none());
    assert!(result().is_empty());
    drop(incoming);
    asr.stale_reply(generation);
    practice.fixture_focused.set(None);
    idle();
    delegate.toggle_first_run_practice(&practice.button);
    assert!(!practice.is_armed());
    practice.fixture_focused.set(Some(true)); // Synthetic re-entry, without ordering front.
    render();
    click();
    down();
    delegate.with_controller(|c| assert_eq!(c.state.phase, Phase::Permissions));
    let app_delegate: &ProtocolObject<dyn NSApplicationDelegate> =
        ProtocolObject::from_ref(delegate);
    assert_eq!(
        app_delegate.applicationShouldTerminate(&app),
        NSApplicationTerminateReply::TerminateNow
    );
    assert!(!practice.is_armed() && !app.isActive() && !panel.window.isKeyWindow());
    asr.assert_no_job();
    assert_eq!(backend.counts().2, backend.counts().3);
    println!(
        "shortcut practice: toggle, hold, early release, readiness, cancellation, key-window loss, close, synthetic re-entry, quit and normal route passed"
    );
}

fn capture_layout(panel: &Panel, name: &NSAppearanceName, evidence: &str) {
    let window = &panel.window;
    let content = window.contentView().unwrap();
    let app = NSApplication::sharedApplication(window.mtm());
    let practice = &panel.practice;
    let button: &NSView = &practice.button;
    assert!(!app.isActive() && !window.isKeyWindow() && !window.isVisible());
    assert_eq!(content.bounds().size.width, 560.);
    assert_eq!(button.window().as_deref(), Some(window.as_ref()));
    assert_eq!(
        NSAccessibility::accessibilityRole(&*practice.button).as_deref(),
        Some(unsafe { NSAccessibilityButtonRole })
    );
    assert_eq!(
        NSAccessibility::accessibilityTitle(&*practice.button),
        Some(practice.button.title())
    );
    assert_eq!(
        NSAccessibility::accessibilityIdentifier(&*practice.status)
            .unwrap()
            .to_string(),
        "voiceport.first-run.practice-status"
    );
    assert_eq!(
        NSAccessibility::accessibilityLabel(&*panel.trial_text)
            .unwrap()
            .to_string(),
        "仅转写试用结果"
    );
    assert_eq!(
        unsafe { panel.trial.nextKeyView() }.as_deref(),
        Some(button)
    );
    let result_view: &NSView = &panel.trial_text;
    assert_eq!(
        unsafe { button.nextKeyView() }.as_deref(),
        Some(result_view)
    );
    if app.isFullKeyboardAccessEnabled() {
        assert!(window.makeFirstResponder(Some(&panel.trial_text)));
        window.selectPreviousKeyView(None);
        let button_responder: &NSResponder = button;
        assert_eq!(window.firstResponder().as_deref(), Some(button_responder));
    }
    window.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    let bounds = content.bounds();
    // The view capture does not include the window server's background.
    let background = NSBox::initWithFrame(NSBox::alloc(window.mtm()), bounds);
    background.setBoxType(NSBoxType::Custom);
    background.setTitlePosition(NSTitlePosition::NoTitle);
    background.setBorderWidth(0.);
    background.setFillColor(&NSColor::windowBackgroundColor());
    background.setAccessibilityElement(false);
    content.addSubview_positioned_relativeTo(&background, NSWindowOrderingMode::Below, None);
    content.layoutSubtreeIfNeeded();
    content.display();
    let bitmap = content
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .unwrap();
    content.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    background.removeFromSuperview();
    let corner = bitmap.colorAtX_y(0, 0);
    assert!(
        corner
            .as_ref()
            .is_some_and(|color| color.alphaComponent() == 1.)
    );
    assert!((0..bitmap.pixelsHigh()).step_by(8).any(|y| {
        (0..bitmap.pixelsWide())
            .step_by(8)
            .any(|x| bitmap.colorAtX_y(x, y) != corner)
    }));
    assert!(!app.isActive() && !window.isKeyWindow() && !window.isVisible());
    if let Some(directory) = std::env::var_os("VOICEPORT_FIRST_RUN_EVIDENCE") {
        use std::io::Write;
        let path = Path::new(&directory).join(format!("{evidence}.png"));
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &objc2_foundation::NSDictionary::new(),
            )
        }
        .unwrap();
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .unwrap()
            .write_all(&png.to_vec())
            .unwrap();
    }
    println!(
        "first-run {evidence}: {}×{} offscreen bitmap, mounted AX controls, keyboard loop, full keyboard access={}",
        bitmap.pixelsWide(),
        bitmap.pixelsHigh(),
        app.isFullKeyboardAccessEnabled()
    );
}
