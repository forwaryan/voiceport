//! Mounted offscreen AppKit controls, native selectors and synthetic PCM/ASR.
use super::*;
use crate::{
    audio::devices::fixture::Backend,
    controller::AudioFixtureAsr,
    hotkey::{HotKeyEvent, KeyPress, Stroke},
};
use voiceport_control::{Action, FirstRunRequest, Page, trace::TraceId, transport};

pub(in crate::app::first_run) fn run(
    delegate: &Delegate,
    backend: &Backend,
    asr: &AudioFixtureAsr,
) {
    let iv = delegate.ivars();
    let panel = iv.first_run.get().unwrap();
    let practice = &panel.practice;
    let window = &panel.window;
    let app = NSApplication::sharedApplication(delegate.mtm());
    let socket_dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = socket_dir
        .path()
        .canonicalize()
        .unwrap()
        .join("ipc/control.sock");
    iv.control.borrow_mut().server = Some(transport::Server::bind(&socket).unwrap());
    iv.audio_fixture_stroke.set(Some(None));
    practice.fixture_focused.set(Some(true));

    let cli = |action, args: &[&str], exit| control(delegate, &socket, action, args, exit);
    let check_verb = |check| match check {
        FirstRunCheck::Trial => "trial",
        FirstRunCheck::Practice => "practice",
    };
    let start_check = |check, exit| {
        cli(
            Action::FirstRun {
                request: FirstRunRequest::Start { check },
            },
            &["first-run", check_verb(check), "start"],
            exit,
        )
    };
    let read_check = |check, id: &str, exit| {
        cli(
            Action::FirstRun {
                request: FirstRunRequest::Result {
                    check,
                    operation: id.parse::<TraceId>().unwrap(),
                },
            },
            &["first-run", check_verb(check), "result", id],
            exit,
        )
    };
    let start_cli = |exit| {
        cli(
            Action::DictationStart {
                source: "synthetic-local".into(),
                language: "zh".into(),
            },
            &[
                "dictation",
                "start",
                "--source",
                "synthetic-local",
                "--language",
                "zh",
            ],
            exit,
        )
    };
    let render = || {
        delegate.with_controller(|c| {
            let (mic, _) = c.capture_permission_status();
            panel.render(
                readiness::Readiness {
                    instance: readiness::Instance::Matched,
                    microphone: if mic == "authorized" {
                        Permission::Granted
                    } else {
                        Permission::Denied
                    },
                    speech: Permission::NotDetermined,
                    accessibility: Permission::Denied,
                    hotkey: Hotkey::Conflict,
                    next_steps: Vec::new(),
                },
                c.automatic,
                false,
                "⌃⌥空格",
                !c.busy(),
            );
            panel.render_trial(c, mic, delegate.trial_unlocked());
            panel.render_practice(delegate, c, mic, delegate.trial_unlocked());
        })
    };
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
    let idle = || wait(Phase::Idle, &|c| !c.audio_input_busy());
    let recording = || {
        wait(Phase::Recording, &|c| c.capture_level().is_some());
        practice.exercise.get().unwrap().generation
    };
    let status = || practice.status.stringValue().to_string();
    let result = || panel.trial_text.string().to_string();
    let menu =
        |selector| assert!(unsafe { app.sendAction_to_from(selector, Some(delegate), None) });
    let open = |page, arg| {
        let reply = cli(Action::Open { page }, &["app", "open", arg], 0);
        assert_eq!(reply.status, "ok");
        assert_eq!(
            reply.data["next"],
            "use_first_run_permission_or_input_controls"
        );
        assert!(std::ptr::eq(iv.first_run.get().unwrap(), panel));
    };
    let event = |kind, modifiers, repeated, window_number, timestamp| {
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, NSPoint::ZERO, modifiers, timestamp, window_number, None,
            ns_string!(" "), ns_string!(" "), repeated, SPACE_KEY_CODE,
        ).unwrap()
    };
    let did_close = Cell::new(false);
    let dispatch = |event: &NSEvent| {
        if did_close.get() {
            // The prohibited application never orders the closed window back on screen.
            // Deliver the retained NSWindow's local event to its actual first responder.
            let responder = window.firstResponder().unwrap();
            match event.r#type() {
                NSEventType::KeyDown => responder.keyDown(event),
                NSEventType::KeyUp => responder.keyUp(event),
                _ => unreachable!(),
            }
        } else {
            window.sendEvent(event);
        }
    };
    let key = |kind, repeated| {
        let event = event(
            kind,
            NSEventModifierFlags::empty(),
            repeated,
            window.windowNumber(),
            event_uptime(),
        );
        dispatch(&event);
    };
    let down = || key(NSEventType::KeyDown, false);
    let up = || key(NSEventType::KeyUp, false);
    let tap = || {
        down();
        up();
    };
    let focus = || assert!(window.makeFirstResponder(Some(&practice.button)));
    let focus_gained = || {
        practice.fixture_focused.set(Some(true));
        let delegate: &ProtocolObject<dyn NSWindowDelegate> = ProtocolObject::from_ref(delegate);
        let notification = unsafe {
            NSNotification::notificationWithName_object(
                NSWindowDidBecomeKeyNotification,
                Some(window),
            )
        };
        delegate.windowDidBecomeKey(&notification);
    };

    menu(sel!(showFirstRunChecks:));
    open(Page::FirstRun, "first-run");
    render();
    assert!(
        practice.button.isEnabled(),
        "practice is independent of the global registration conflict"
    );
    assert!(window.makeFirstResponder(Some(&panel.field)));
    tap();
    assert!(!practice.is_running());
    focus();

    backend.set_authorized(false);
    let before_denied = backend.counts();
    assert_eq!(
        start_check(FirstRunCheck::Trial, 1).error.unwrap().code,
        "permission_required"
    );
    assert_eq!(backend.counts(), before_denied);
    down(); // Stale ready UI cannot request a permission or start capture.
    up();
    render();
    assert!(!practice.button.isEnabled() && status().contains("请先授权麦克风"));
    backend.set_authorized(true);
    delegate.with_controller(|c| c.language = "ja".into());
    render();
    assert!(!practice.button.isEnabled() && status().contains("不支持所选语言"));
    delegate.with_controller(|c| c.language = "zh".into());
    render();
    let before = backend.counts();
    for (flags, window_number) in [
        (
            NSEventModifierFlags::Control | NSEventModifierFlags::Option,
            window.windowNumber(),
        ),
        (NSEventModifierFlags::empty(), window.windowNumber() + 1),
    ] {
        window.sendEvent(&event(
            NSEventType::KeyDown,
            flags,
            false,
            window_number,
            event_uptime(),
        ));
    }
    key(NSEventType::KeyDown, true);
    assert!(!practice.is_running());
    assert_eq!(backend.counts(), before);
    asr.assert_no_job();

    let run_trial = |outcome, phase, expected, text_available| {
        let before = backend.counts();
        let trial = start_check(FirstRunCheck::Trial, 0);
        let id = trial.data["operation"].as_str().unwrap();
        assert_eq!(trial.data["state"], "awaiting_native_start");
        assert_eq!(read_check(FirstRunCheck::Trial, id, 0).data, trial.data);
        assert_eq!(
            read_check(FirstRunCheck::Practice, id, 6)
                .error
                .unwrap()
                .code,
            "not_found"
        );
        assert_eq!(
            start_check(FirstRunCheck::Practice, 4).error.unwrap().code,
            "busy"
        );
        assert_eq!(backend.counts(), before);
        asr.assert_no_job();
        unsafe { panel.trial.performClick(None) };
        wait(Phase::Recording, &|c| c.capture_level().is_some());
        let active = read_check(FirstRunCheck::Trial, id, 0);
        assert_eq!(active.data["state"], "recording");
        let generation = active.data["generation"].as_u64().unwrap();
        unsafe { panel.trial.performClick(None) };
        wait(Phase::Transcribing, &|c| !c.finalizing_capture());
        asr.take_live_local(generation, true);
        asr.send_result(generation, outcome);
        wait(phase, &|c| !c.audio_input_busy());
        let finished = read_check(FirstRunCheck::Trial, id, 0);
        assert_eq!(finished.data["state"], expected);
        assert_eq!(finished.data["text_available_in_panel"], text_available);
        assert!(
            !finished
                .data
                .to_string()
                .contains("Synthetic operation trial")
        );
        id.to_owned()
    };
    run_trial(Ok(""), Phase::Ready, "empty", false);
    run_trial(
        Err("Synthetic operation trial failure"),
        Phase::Failed,
        "failed",
        false,
    );
    let trial_id = run_trial(
        Ok("Synthetic operation trial"),
        Phase::Ready,
        "passed",
        true,
    );
    assert_eq!(result(), "Synthetic operation trial");

    iv.shortcut_mode.set(ShortcutMode::Hold);
    let stale = start_check(FirstRunCheck::Practice, 0);
    iv.shortcut_mode.set(ShortcutMode::Toggle);
    render();
    focus();
    tap();
    assert_eq!(
        read_check(
            FirstRunCheck::Practice,
            stale.data["operation"].as_str().unwrap(),
            0
        )
        .data["state"],
        "configuration_changed"
    );
    asr.assert_no_job();
    let before = backend.counts();

    for mode in [ShortcutMode::Hold, ShortcutMode::Toggle] {
        iv.shortcut_mode.set(mode);
        render();
        if mode == ShortcutMode::Hold {
            unsafe { practice.button.performClick(None) };
            assert!(
                !practice.is_running(),
                "Hold activation focuses the Space control"
            );
            tap();
            idle();
            assert!(status().contains(RELEASED_EARLY));
            assert_eq!(backend.counts(), before);
            asr.assert_no_job();
        }
        let before_handoff = backend.counts();
        let operation = start_check(FirstRunCheck::Practice, 0);
        let id = operation.data["operation"].as_str().unwrap();
        assert_eq!(operation.data["state"], "awaiting_native_start");
        assert_eq!(backend.counts(), before_handoff);
        asr.assert_no_job();
        focus();
        down();
        assert_phase(delegate, Phase::Permissions);
        render();
        assert!(!panel.trial.isEnabled() && !practice.cancel.isHidden());
        let generation = recording();
        let active = read_check(FirstRunCheck::Practice, id, 0);
        assert_eq!(active.data["state"], "recording");
        assert_eq!(active.data["generation"], generation);
        key(NSEventType::KeyDown, true);
        down();
        assert_phase(delegate, Phase::Recording);
        let rejected = start_cli(4);
        assert_eq!(rejected.error.unwrap().code, "busy");
        if mode == ShortcutMode::Hold {
            capture_layout(panel, unsafe { NSAppearanceNameDarkAqua }, "dark");
            up();
        } else {
            up();
            assert_phase(delegate, Phase::Recording);
            tap();
        }
        wait(Phase::Transcribing, &|c| !c.finalizing_capture());
        assert!(status().contains("正在本机转写"));
        asr.take_live_local(generation, true);
        asr.send_result(generation, Ok("Synthetic practice result"));
        wait(Phase::Ready, &|c| !c.audio_input_busy());
        assert_eq!(result(), "Synthetic practice result");
        let passed = read_check(FirstRunCheck::Practice, id, 0);
        assert_eq!(passed.data["state"], "passed");
        assert_eq!(passed.data["text_available_in_panel"], true);
        assert!(
            !passed
                .data
                .to_string()
                .contains("Synthetic practice result")
        );
        let states = cli(
            Action::FirstRun {
                request: FirstRunRequest::Status,
            },
            &["first-run", "status"],
            0,
        );
        assert_eq!(states.data["checks"]["practice"], passed.data);
        assert_eq!(states.data["checks"]["trial"]["operation"], trial_id);
        assert_eq!(states.data["checks"]["trial"]["state"], "passed");
        assert_eq!(
            states.data["checks"]["trial"]["text_available_in_panel"],
            false
        );
        assert!(
            status().contains("练习完成") && practice.cancel.isHidden() && panel.trial.isEnabled()
        );
        delegate.with_controller(|c| {
            assert_eq!(c.transcript, "Previous dictation");
            assert!(c.automatic && !c.has_recent_dictations());
            assert!(
                c.gui_dictation_receipt().is_none()
                    && !c.has_retained_recording()
                    && !c.state.retry_available
            );
        });
        assert!(iv.last_start_trace.borrow().is_none());
        assert_eq!(backend.counts().2, backend.counts().3);
    }
    capture_layout(panel, unsafe { NSAppearanceNameAqua }, "completed");
    println!(
        "window practice: Hold down/up and early release, Toggle start/stop and repeat rejection, readiness, local result with PCM/ASR"
    );

    // Native button activation starts Toggle. The cancel button remains reachable during capture.
    let operation = start_check(FirstRunCheck::Practice, 0);
    let cancel_id = operation.data["operation"].as_str().unwrap();
    unsafe { practice.button.performClick(None) };
    let interrupted = recording();
    let (incoming, token) = asr.take_live_local(interrupted, false);
    let old_down = event(
        NSEventType::KeyDown,
        NSEventModifierFlags::empty(),
        false,
        window.windowNumber(),
        event_uptime(),
    );
    unsafe { practice.cancel.performClick(None) };
    assert!(token.is_cancelled());
    drop(incoming);
    asr.stale_reply(interrupted);
    idle();
    assert!(status().contains("已取消练习") && !result().contains("Late"));
    assert_eq!(
        read_check(FirstRunCheck::Practice, cancel_id, 0).data["state"],
        "cancelled"
    );
    println!(
        "PASS first-run trial and practice receipts, exact operation, native start, result isolation, configuration change and cancellation"
    );
    focus();
    window.sendEvent(&old_down);
    assert_phase(delegate, Phase::Idle);

    // Changing the window's first responder while holding cancels that press.
    iv.shortcut_mode.set(ShortcutMode::Hold);
    render();
    focus();
    down();
    assert_phase(delegate, Phase::Permissions);
    assert!(window.makeFirstResponder(Some(&panel.trial_text)));
    idle();
    assert!(status().contains(LOST_FOCUS));

    iv.shortcut_mode.set(ShortcutMode::Toggle);
    render();
    focus();
    tap();
    assert_phase(delegate, Phase::Permissions);
    let window_delegate: &ProtocolObject<dyn NSWindowDelegate> = ProtocolObject::from_ref(delegate);
    let unrelated = NSView::initWithFrame(NSView::alloc(delegate.mtm()), NSRect::ZERO);
    let resign = |object: &AnyObject| unsafe {
        NSNotification::notificationWithName_object(NSWindowDidResignKeyNotification, Some(object))
    };
    window_delegate.windowDidResignKey(&resign(&unrelated));
    assert_phase(delegate, Phase::Permissions);
    practice.fixture_focused.set(Some(false));
    window_delegate.windowDidResignKey(&resign(window));
    idle();
    assert!(status().contains(LOST_FOCUS));
    focus_gained();

    tap();
    let interrupted = recording();
    let (incoming, token) = asr.take_live_local(interrupted, false);
    let old_up = event(
        NSEventType::KeyUp,
        NSEventModifierFlags::empty(),
        false,
        window.windowNumber(),
        event_uptime(),
    );
    let old_down = event(
        NSEventType::KeyDown,
        NSEventModifierFlags::empty(),
        false,
        window.windowNumber(),
        event_uptime(),
    );
    window.close();
    did_close.set(true);
    assert!(token.is_cancelled() && result().is_empty());
    // Reopen before the cancellation completion. It reuses the AppKit panel.
    practice.fixture_focused.set(Some(false));
    open(Page::Permissions, "permissions");
    focus_gained();
    dispatch(&old_down);
    assert!(!practice.is_running());
    drop(incoming);
    asr.stale_reply(interrupted);
    idle();
    focus();
    dispatch(&old_down);
    assert_phase(delegate, Phase::Idle);

    iv.shortcut_mode.set(ShortcutMode::Hold);
    down();
    assert!(
        practice.button.ivars().down_at.get().is_some(),
        "fresh down after close: window={}, control enabled={}, focused={}, since={:?}",
        window.windowNumber(),
        practice.button.isEnabled(),
        panel.practice_has_key_focus(delegate),
        practice.button.ivars().focused_since.get()
    );
    assert_phase(delegate, Phase::Permissions);
    dispatch(&old_up);
    assert_phase(delegate, Phase::Permissions);
    up();
    idle();
    assert!(status().contains(RELEASED_EARLY));

    // A rejected local start neither consumes the pending ordinary handoff nor acquires audio.
    let mut sequence = 0;
    let mut ordinary_press = || {
        sequence += 1;
        KeyPress {
            binding: None,
            stroke: Stroke::fixture_stroke(sequence),
            at: Instant::now(),
            application: Some(NSRunningApplication::currentApplication()),
            target: None,
        }
    };
    let pending = ordinary_press();
    let pending_stroke = pending.stroke;
    *iv.pending_hotkey.borrow_mut() = Some(pending);
    let before = backend.counts();
    tap();
    assert_eq!(
        iv.pending_hotkey.borrow().as_ref().unwrap().stroke,
        pending_stroke
    );
    assert_phase(delegate, Phase::Idle);
    assert_eq!(backend.counts(), before);
    iv.pending_hotkey.take();

    delegate.with_controller(|c| c.automatic = false);
    iv.shortcut_mode.set(ShortcutMode::Toggle);
    render();
    menu(sel!(toggle:));
    assert_phase(delegate, Phase::Permissions);
    dispatch(&old_down);
    tap();
    assert_phase(delegate, Phase::Permissions);
    wait(Phase::Recording, &|c| c.capture_level().is_some());
    tap();
    assert_phase(delegate, Phase::Recording);
    let ordinary_generation = iv.last_start_trace.borrow().as_ref().unwrap()["session"]
        .as_u64()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    iv.hotkey_rx.replace(Some(rx));
    tx.send(HotKeyEvent::Press(ordinary_press())).unwrap();
    delegate.poll_toggle_shortcut();
    wait(Phase::Transcribing, &|c| !c.finalizing_capture());
    asr.take_local_with_retry(ordinary_generation, true, true);
    asr.send_result(ordinary_generation, Ok("Synthetic ordinary result"));
    wait(Phase::Ready, &|c| !c.audio_input_busy());
    delegate.with_controller(|c| assert_eq!(c.transcript, "Synthetic ordinary result"));
    assert!(!result().contains("Synthetic ordinary result"));

    let started = start_cli(0);
    let operation = started.data["operation"].as_str().unwrap().to_owned();
    assert_eq!(started.data["delivery"], "none");
    wait(Phase::Recording, &|c| c.capture_level().is_some());
    tap();
    assert_phase(delegate, Phase::Recording);
    let mut generation = 0;
    delegate.with_controller(|c| {
        generation = c.state.generation();
        assert!(c.first_run_trial().is_none());
    });
    let stop = cli(
        Action::DictationStop {
            operation: operation.clone(),
        },
        &["dictation", "stop", &operation],
        0,
    );
    assert_eq!(stop.status, "ok");
    wait(Phase::Transcribing, &|c| !c.finalizing_capture());
    asr.take_local_with_retry(generation, true, true);
    asr.send_result(generation, Ok("Synthetic CLI result"));
    wait(Phase::Ready, &|c| !c.audio_input_busy());
    assert!(!result().contains("Synthetic CLI result"));

    render();
    focus();
    tap();
    assert_phase(delegate, Phase::Permissions);
    let app_delegate: &ProtocolObject<dyn NSApplicationDelegate> =
        ProtocolObject::from_ref(delegate);
    practice.fixture_focused.set(Some(false));
    let notification = unsafe {
        NSNotification::notificationWithName_object(
            NSApplicationDidResignActiveNotification,
            Some(&*app),
        )
    };
    app_delegate.applicationDidResignActive(&notification);
    idle();
    assert!(status().contains(LOST_FOCUS));
    focus_gained();
    tap();
    assert_phase(delegate, Phase::Permissions);
    assert_eq!(
        app_delegate.applicationShouldTerminate(&app),
        NSApplicationTerminateReply::TerminateNow
    );
    assert!(!practice.is_running() && !app.isActive() && !window.isKeyWindow());
    asr.assert_no_job();
    assert_eq!(backend.counts().2, backend.counts().3);
    println!(
        "window practice: cancel, responder and window loss, close/re-entry, delayed native keys, fresh ordinary Toggle, menu and CLI entry, pending handoff rejection and capture release"
    );
}

#[track_caller]
fn assert_phase(delegate: &Delegate, phase: Phase) {
    let slot = delegate.ivars().controller.borrow();
    assert_eq!(slot.as_ref().unwrap().state.phase, phase);
}

fn control(
    delegate: &Delegate,
    socket: &Path,
    action: Action,
    args: &[&str],
    exit: i32,
) -> Response {
    let cli = std::env::var_os("VOICEPORT_FIRST_RUN_CLI");
    let socket = socket.to_owned();
    let args: Vec<_> = args.iter().map(|word| word.to_string()).collect();
    let client = std::thread::spawn(move || {
        if let Some(cli) = cli {
            let output = std::process::Command::new(cli)
                .args(["--json", "--socket"])
                .arg(socket)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(exit),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(output.stderr.is_empty());
            serde_json::from_slice(&output.stdout).unwrap()
        } else {
            match transport::call(&socket, action) {
                Ok(response) | Err(response) => response,
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    while !client.is_finished() {
        delegate.poll_control();
        assert!(Instant::now() < deadline, "CLI fixture dispatch timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    client.join().unwrap()
}

fn capture_layout(panel: &Panel, name: &NSAppearanceName, evidence: &str) {
    let window = &panel.window;
    let content = window.contentView().unwrap();
    let app = NSApplication::sharedApplication(window.mtm());
    let practice = &panel.practice;
    let button: &NSView = &practice.button;
    let accessibility_button: &NSButton = &practice.button;
    assert!(!app.isActive() && !window.isKeyWindow() && !window.isVisible());
    assert_eq!(content.bounds().size.width, 560.);
    assert_eq!(button.window().as_deref(), Some(window.as_ref()));
    assert_eq!(
        NSAccessibility::accessibilityRole(accessibility_button).as_deref(),
        Some(unsafe { NSAccessibilityButtonRole })
    );
    assert_eq!(
        NSAccessibility::accessibilityTitle(accessibility_button),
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
    let cancel_view: &NSView = &practice.cancel;
    assert_eq!(
        unsafe { button.nextKeyView() }.as_deref(),
        Some(cancel_view)
    );
    assert_eq!(
        unsafe { cancel_view.nextKeyView() }.as_deref(),
        Some(result_view)
    );
    if app.isFullKeyboardAccessEnabled() && practice.cancel.isHidden() {
        assert!(window.makeFirstResponder(Some(&panel.trial_text)));
        window.selectPreviousKeyView(None);
        let button_responder: &NSResponder = button;
        assert_eq!(window.firstResponder().as_deref(), Some(button_responder));
        window.selectNextKeyView(None);
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&*panel.trial_text as &NSResponder)
        );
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
