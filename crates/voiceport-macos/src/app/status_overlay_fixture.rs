//! Native fixture for the production status panel, plus pure synthetic geometry.
use super::*;
use block2::RcBlock;
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::CFString,
};
use objc2::runtime::AnyObject;
use objc2_app_kit::NSApplicationActivationPolicy;
use objc2_foundation::{NSBundle, NSObject, NSRange, NSTimer};
use std::{
    cell::{Cell, RefCell},
    os::unix::fs::MetadataExt,
    panic::{AssertUnwindSafe, catch_unwind},
    process::Command,
    ptr::NonNull,
    time::{Duration, Instant},
};

pub(crate) fn verify_read_only_refresh() {
    let visible = rect(0., 0., 1440., 900.);
    let screens = [Screen {
        frame: visible,
        visible,
    }];
    let mut visibility = Visibility::default();
    let mut bounds = Bounds::default();
    let mut edge = EdgeWarning::default();
    let now = Instant::now();
    let mut tick = 0;
    crate::controller::stop_failure_regression::refusal_refresh(false, |snapshot| {
        let stage = visibility.observe(snapshot, true);
        if tick < 2 {
            let geometry = snapshot.focus.expect("passive field identity");
            assert!(!bounds.refresh_geometry(geometry, |r| Some(convert_rect(900., r))));
            assert!(bounds.caret.is_none() && bounds.marker.is_none());
            assert_eq!(
                bounds.field,
                Some(rect(0., 0., 1440., if tick == 0 { 900. } else { 860. }))
            );
            let frame = edge.frame(
                &screens,
                bounds,
                NSPoint::ZERO,
                snapshot,
                false,
                now + Duration::from_secs(tick * 3),
            );
            assert_eq!(frame, Some(rect(553., 872., WIDTH, SLIM_HEIGHT)));
            assert_eq!(
                panel_frame(&screens, bounds, NSPoint::ZERO, false).is_some(),
                tick == 1
            );
        } else {
            assert!(stage.is_none() && snapshot.focus.is_none());
        }
        tick += 1;
    });
    assert_eq!(tick, 4);
    let check_exclusion = |snapshot: Snapshot| {
        let field = rect(520., 818., 400., 82.);
        let geometry = snapshot.focus.unwrap();
        assert!(!geometry.matched && geometry.caret.is_none() && geometry.window.is_none());
        let mut bounds = Bounds::default();
        let initial = panel_frame(&screens, bounds, NSPoint::ZERO, false).unwrap();
        assert!(overlap(initial, field) > 0.);
        assert!(!bounds.refresh_geometry(geometry, |r| Some(convert_rect(900., r))));
        assert_eq!(bounds.field, Some(field));
        assert!(bounds.caret.is_none() && bounds.marker.is_none());
        let safe = panel_frame(&screens, bounds, NSPoint::ZERO, false).unwrap();
        assert_eq!(safe, rect(1092., 850., WIDTH, HEIGHT));
        assert_eq!(overlap(safe, padded(field)), 0.);
    };
    crate::controller::stop_failure_regression::window_refusal_refresh(check_exclusion);
    let mut visibility = Visibility::default();
    let mut frames = 0;
    crate::controller::stop_failure_regression::refusal_refresh(true, |snapshot| {
        let stage = visibility.observe(snapshot, true);
        if frames < 2 {
            assert!(stage.is_some());
            check_exclusion(snapshot);
        } else {
            assert!(stage.is_none() && snapshot.focus.is_none());
        }
        frames += 1;
    });
    assert_eq!(frames, 4);
    println!(
        "gui-delivery: read-only, anonymous field, same-tick Partial, focus dismissal and release passed"
    );
}

#[test]
fn status_overlay_stays_centered_below_the_menu_bar_on_the_target_screen() {
    let screens = [
        Screen {
            frame: rect(0., 0., 1512., 982.),
            visible: rect(0., 61., 1512., 888.),
        },
        Screen {
            frame: rect(-800., 200., 800., 550.),
            visible: rect(-800., 200., 800., 522.),
        },
    ];
    let pointer = NSPoint::new(800., 400.);
    let field = rect(-620., 380., 500., 120.);
    let caret = rect(-370., 412., 0., 18.);
    let marker = marker_frame(&screens, Some(caret), Some(field)).unwrap();
    assert_eq!(marker.origin.x + 5., caret.origin.x);
    assert_eq!(marker.origin.y, top(caret) + 3.);
    assert_eq!(
        overlap(marker_frame(&screens, None, Some(field)).unwrap(), field),
        0.
    );
    assert!(marker_frame(&screens, None, None).is_none());
    let expected = rect(-567., 672., WIDTH, HEIGHT);
    for bounds in [
        Bounds {
            field: Some(field),
            caret: Some(caret),
            marker: Some(marker),
            ..Default::default()
        },
        Bounds {
            caret: Some(caret),
            window: Some(screens[0].frame),
            ..Default::default()
        },
        Bounds {
            window: Some(rect(-720., 300., 500., 300.)),
            ..Default::default()
        },
    ] {
        assert_eq!(
            panel_frame(&screens, bounds, pointer, false),
            Some(expected)
        );
    }
    let empty = Bounds::default();
    assert_eq!(
        panel_frame(&screens, empty, NSPoint::new(-500., 440.), false),
        Some(expected)
    );
    assert_eq!(
        panel_frame(&screens, empty, pointer, false),
        Some(rect(589., 899., WIDTH, HEIGHT))
    );
    assert_eq!(
        panel_frame(&screens, empty, pointer, true),
        Some(rect(589., 855., WIDTH, 80.))
    );
    assert_eq!(panel_frame(&[], empty, pointer, false), None);
}

#[test]
fn status_overlay_narrow_and_obstructed_screens_keep_the_centerline() {
    let layout = |width, height, bounds, expanded| {
        let visible = rect(0., 0., width, height);
        panel_frame(
            &[Screen {
                frame: visible,
                visible,
            }],
            bounds,
            NSPoint::ZERO,
            expanded,
        )
    };
    let empty = Bounds::default();
    assert_eq!(
        layout(300., 760., empty, false),
        Some(rect(14., 710., 272., HEIGHT))
    );
    assert_eq!(
        layout(200., 760., empty, true),
        Some(rect(4., 732., 192., SLIM_HEIGHT))
    );
    assert_eq!(layout(180., 760., empty, false), None);
    assert_eq!(
        layout(360., 54., empty, false),
        Some(rect(13., 26., WIDTH, SLIM_HEIGHT))
    );
    let mut bounds = Bounds::default();
    assert!(bounds.update_input(None, Some(rect(720., 853., 0., 18.))));
    assert!(!bounds.update_input(None, None));
    let safe = layout(1440., 900., bounds, false).unwrap();
    assert_eq!(overlap(safe, padded(bounds.caret.unwrap())), 0.);
    for blocked in [
        Bounds {
            field: Some(rect(0., 0., 1440., 900.)),
            ..empty
        },
        Bounds {
            marker: Some(rect(715., 858., 10., 10.)),
            ..empty
        },
    ] {
        let frame = layout(1440., 900., blocked, true);
        if let Some(marker) = blocked.marker {
            assert_eq!(overlap(frame.unwrap(), padded(marker)), 0.);
        } else {
            assert_eq!(frame, None);
        }
    }
    assert!(bounds.update_input(Some(rect(0., 0., 1440., 840.)), None));
    assert!(bounds.caret.is_none());
    assert_eq!(
        layout(1440., 900., bounds, true),
        Some(rect(553., 850., WIDTH, HEIGHT))
    );
}

#[test]
fn status_overlay_preview_is_bounded_and_flattens_line_breaks() {
    assert_eq!(preview_excerpt("  A\r\nB\nC  "), "A B C");
    let cluster = "👩‍💻";
    assert_eq!(
        preview_excerpt(&cluster.repeat(81)),
        format!("…{}", cluster.repeat(80))
    );
    assert_eq!(preview_excerpt(" \n "), "");
}

#[test]
fn status_overlay_edge_warning_stops_after_two_seconds_and_recovers_safe_layout() {
    let visible = rect(0., 0., 1440., 900.);
    let screens = [Screen {
        frame: visible,
        visible,
    }];
    let bounds = Bounds {
        field: Some(visible),
        ..Default::default()
    };
    let now = Instant::now();
    let mut edge = EdgeWarning::default();
    let mut snapshot = Snapshot {
        generation: 1,
        stage: Some(Stage::Capture(CaptureStage::Recording)),
        hint: Some(TargetHint::Unavailable),
        focus: None,
        wait: None,
        focus_guard: false,
        mute: crate::audio::MuteState::Open,
        origin_pid: Some(1),
    };
    let mut frame =
        |bounds, snapshot, time| edge.frame(&screens, bounds, NSPoint::ZERO, snapshot, false, time);
    assert!(frame(bounds, snapshot, now).is_some());
    assert!(frame(bounds, snapshot, now + MARK_TIME).is_none());
    assert!(frame(Bounds::default(), snapshot, now + MARK_TIME).is_some());
    assert!(frame(bounds, snapshot, now + MARK_TIME).is_none());
    snapshot.stage = Some(Stage::Transcribing);
    assert!(frame(bounds, snapshot, now).is_none());
    let mut edge = EdgeWarning::default();
    snapshot.stage = Some(Stage::Preparing);
    let top_caret = Bounds {
        caret: Some(rect(720., 875., 0., 18.)),
        ..bounds
    };
    let side = edge
        .frame(&screens, top_caret, NSPoint::ZERO, snapshot, false, now)
        .unwrap();
    assert_eq!(side, rect(1102., 872., WIDTH, SLIM_HEIGHT));
    assert_eq!(overlap(side, padded(top_caret.caret.unwrap())), 0.);
    let covered = Bounds {
        caret: Some(visible),
        ..bounds
    };
    assert!(
        edge.frame(&screens, covered, NSPoint::ZERO, snapshot, false, now)
            .is_none()
    );
}

#[test]
fn status_overlay_expansion_requires_a_current_offer_and_resets_on_hide() {
    let mut overlay = Overlay::default();
    let recording = Stage::Capture(CaptureStage::Recording);
    let snapshot = Snapshot {
        generation: 7,
        stage: Some(recording),
        hint: None,
        focus: None,
        wait: None,
        focus_guard: false,
        mute: crate::audio::MuteState::Open,
        origin_pid: Some(1),
    };
    overlay.fixture_assume_presented(snapshot);
    assert!(!overlay.expanded);
    assert_eq!(overlay.offer(snapshot, false), None);
    overlay.toggle_offer(overlay.offer(snapshot, true), 6);
    assert!(!overlay.expanded);
    overlay.toggle_offer(overlay.offer(snapshot, true), 7);
    assert!(overlay.expanded);
    overlay.toggle_offer(overlay.offer(snapshot, true), 7);
    assert!(!overlay.expanded);
    overlay.toggle_offer(overlay.offer(snapshot, true), 7);
    assert!(overlay.expanded);
    assert_eq!(
        overlay.offer(
            Snapshot {
                stage: Some(Stage::Transcribing),
                ..snapshot
            },
            true
        ),
        None
    );
    assert_eq!(
        overlay.offer(
            Snapshot {
                focus_guard: true,
                ..snapshot
            },
            true
        ),
        None
    );
    overlay.hide();
    assert!(!overlay.expanded);
    assert_eq!(overlay.offer(snapshot, true), None);
    overlay.fixture_assume_presented(Snapshot {
        generation: 8,
        ..snapshot
    });
    assert_eq!(overlay.offer(snapshot, true), None);
    let frame = Some(rect(0., 0., WIDTH, HEIGHT));
    assert_eq!(
        visible_level(None, recording, || panic!("hidden"), || false),
        None
    );
    assert_eq!(
        visible_level(frame, recording, || panic!("reduced motion"), || true),
        None
    );
    assert_eq!(
        visible_level(frame, Stage::Transcribing, || panic!("stopped"), || false),
        None
    );
    assert_eq!(
        visible_level(frame, recording, || Some(3), || false),
        Some(3)
    );
}

const BUNDLE_ID: &str = "org.voiceport.status-overlay-focus-fixture";
const UNAVAILABLE: i32 = 78;
const BASELINE_TIMEOUT: Duration = Duration::from_secs(5);
const SELECTION: NSRange = NSRange::new(1, 0);
const STAGES: [(Stage, &str, bool, usize); 9] = [
    (Stage::Preparing, "正在准备听写", false, 0),
    (
        Stage::Capture(CaptureStage::Opening),
        "正在打开麦克风",
        false,
        0,
    ),
    (
        Stage::Capture(CaptureStage::Recording),
        "正在录音",
        false,
        3,
    ),
    (Stage::Capture(CaptureStage::Recording), "正在录音", true, 0),
    (
        Stage::Capture(CaptureStage::Recovering),
        "正在恢复麦克风",
        false,
        0,
    ),
    (Stage::Capture(CaptureStage::Resumed), "正在录音", false, 3),
    (
        Stage::Capture(CaptureStage::Finalizing),
        "正在停止麦克风",
        false,
        0,
    ),
    (Stage::Transcribing, "正在识别", false, 0),
    (Stage::Delivering, "正在写入目标应用", false, 0),
];

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SessionGetInfo(session: u32, session_id: *mut u32, attributes: *mut u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

struct ConsoleSession {
    uid: u32,
    session_id: u32,
}

impl ConsoleSession {
    fn authorize(boot_id: &str, session_id: &str) -> Result<Self, &'static str> {
        if sysctl("kern.hv_vmm_present").as_deref() != Some("1") {
            return Err("macOS virtual guest was not detected");
        }
        if boot_id.is_empty() || sysctl("kern.bootsessionuuid").as_deref() != Some(boot_id) {
            return Err("guest boot UUID does not match the authorization");
        }
        let session_id = session_id.parse().map_err(|_| "invalid Aqua session ID")?;
        let console = Self {
            uid: unsafe { libc::geteuid() },
            session_id,
        };
        if !console.is_current() {
            return Err("the caller is outside the authorized active Aqua console session");
        }
        if NSBundle::mainBundle()
            .bundleIdentifier()
            .is_none_or(|id| id.to_string() != BUNDLE_ID)
        {
            return Err("the executable is outside the dedicated synthetic fixture bundle");
        }
        Ok(console)
    }

    fn is_current(&self) -> bool {
        // AuthSession.h: callerSecuritySession, sessionHasGraphicAccess and sessionIsRemote.
        const CALLER_SESSION: u32 = u32::MAX;
        const GRAPHIC_ACCESS: u32 = 0x0010;
        const REMOTE: u32 = 0x1000;
        let mut id = 0;
        let mut attributes = 0;
        let status = unsafe { SessionGetInfo(CALLER_SESSION, &mut id, &mut attributes) };
        if self.uid == 0
            || unsafe { libc::getuid() } != self.uid
            || status != 0
            || id != self.session_id
            || attributes & (GRAPHIC_ACCESS | REMOTE) != GRAPHIC_ACCESS
            || std::fs::metadata("/dev/console").map(|m| m.uid()).ok() != Some(self.uid)
        {
            return false;
        }
        let dictionary = unsafe { CGSessionCopyCurrentDictionary() };
        if dictionary.is_null() {
            return false;
        }
        // CGSession.h declares these keys as CFString and the return value is owned.
        let dictionary =
            unsafe { CFDictionary::<CFString, CFType>::wrap_under_create_rule(dictionary) };
        let session_uid = dictionary
            .find(CFString::new("kCGSSessionUserIDKey"))
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|number| number.to_i64());
        let is_true = |key| {
            dictionary
                .find(CFString::new(key))
                .and_then(|value| value.downcast::<CFBoolean>())
                .is_some_and(bool::from)
        };
        session_uid == Some(i64::from(self.uid))
            && is_true("kCGSessionOnConsoleKey")
            && is_true("kCGSessionLoginDoneKey")
    }
}

fn sysctl(name: &str) -> Option<String> {
    let result = Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    Some(std::str::from_utf8(&result.stdout).ok()?.trim().to_owned())
}

/// The gate runs before NSApplication is created. Only the dedicated guest may activate.
pub(crate) fn run(mtm: MainThreadMarker, boot_id: &str, session_id: &str) -> ! {
    let console = match ConsoleSession::authorize(boot_id, session_id) {
        Ok(console) => console,
        Err(reason) => {
            eprintln!("status-overlay-focus: refused before AppKit ({reason})");
            std::process::exit(UNAVAILABLE);
        }
    };
    println!(
        "status-overlay-focus: isolated guest, active Aqua session and fixture bundle verified"
    );
    let app = NSApplication::sharedApplication(mtm);
    if !app.setActivationPolicy(NSApplicationActivationPolicy::Regular) {
        eprintln!("status-overlay-focus: AppKit rejected the regular activation policy");
        std::process::exit(UNAVAILABLE);
    }

    let target_app = app.clone();
    let fixture = RefCell::new(None::<Fixture>);
    let tick = RcBlock::new(move |timer: NonNull<NSTimer>| {
        // Keep Rust assertion failures inside the Rust callback boundary.
        let result = catch_unwind(AssertUnwindSafe(|| {
            if !console.is_current() {
                eprintln!("status-overlay-focus: authorized Aqua session is no longer current");
                return Some(UNAVAILABLE);
            }
            let mut fixture = fixture.borrow_mut();
            if let Some(fixture) = fixture.as_mut() {
                return fixture.advance(mtm, &target_app);
            }
            match Fixture::new(mtm, &target_app) {
                Some(target) => {
                    *fixture = Some(target);
                    None
                }
                None => Some(UNAVAILABLE),
            }
        }));
        if let Ok(None) = result {
            return;
        }
        // The timer supplies a borrowed pointer valid during this call.
        unsafe { timer.as_ref() }.invalidate();
        if let Some(fixture) = fixture.borrow_mut().take() {
            fixture.close();
        }
        std::process::exit(result.unwrap_or(Some(1)).expect("terminal timer result"));
    });
    // NSTimer retains the block and runs it on this main thread's default run loop.
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, true, &tick) };
    app.run();
    eprintln!("status-overlay-focus: AppKit exited before the focus checks completed");
    std::process::exit(UNAVAILABLE);
}

struct Fixture {
    target: Retained<NSWindow>,
    editor: Retained<NSTextView>,
    starting: Instant,
    requested_key: bool,
    inspection: Option<Inspection>,
}

#[derive(Debug)]
struct Focus {
    active: bool,
    key_window_present: bool,
    key_window_is_target: bool,
    target_is_key: bool,
    ax_is_editor: bool,
    responder_is_editor: bool,
    caret_is_expected: bool,
}

impl Focus {
    fn is_positive(&self) -> bool {
        self.active
            && self.key_window_present
            && self.key_window_is_target
            && self.target_is_key
            && self.ax_is_editor
            && self.responder_is_editor
            && self.caret_is_expected
    }
}

impl Fixture {
    fn new(mtm: MainThreadMarker, app: &NSApplication) -> Option<Self> {
        assert!(
            app.isRunning(),
            "the normal AppKit event loop must be running"
        );
        let Some(screen) = NSScreen::screens(mtm).firstObject() else {
            eprintln!("status-overlay-focus: no NSScreen / WindowServer fixture surface");
            return None;
        };
        let safe = screen.visibleFrame();
        let target_frame = rect(safe.origin.x + 36., safe.origin.y + 70., 360., 160.);
        let target = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                target_frame,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { target.setReleasedWhenClosed(false) };
        let editor = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 360., 160.));
        editor.setString(ns_string!("左|右"));
        target.setTitle(ns_string!("VoicePort isolated overlay focus fixture"));
        target.setContentView(Some(&editor));
        assert!(target.makeFirstResponder(Some(&editor)));
        editor.setSelectedRange(SELECTION);
        let eligible = target.canBecomeKeyWindow();
        println!("status-overlay-focus: app_event_loop=true target_can_become_key={eligible}");
        if !eligible {
            target.close();
            return None;
        }
        target.orderFront(None);
        // This is the fixture's only activation request. The guest gate precedes it,
        // and AppKit's real async result is verified before showing the panel.
        #[allow(deprecated)] // The test also supports macOS 13.
        app.activateIgnoringOtherApps(true);
        Some(Self {
            target,
            editor,
            starting: Instant::now(),
            requested_key: false,
            inspection: None,
        })
    }

    fn focus(&self, app: &NSApplication) -> Focus {
        let key_window = app.keyWindow();
        let app_obj: &NSObject = app;
        let editor_obj: &AnyObject = &self.editor;
        let editor_responder: &NSResponder = &self.editor;
        Focus {
            active: app.isActive(),
            key_window_present: key_window.is_some(),
            key_window_is_target: key_window
                .as_deref()
                .is_some_and(|key| std::ptr::eq(key, &*self.target)),
            target_is_key: self.target.isKeyWindow(),
            ax_is_editor: NSObjectNSAccessibility::accessibilityFocusedUIElement(app_obj)
                .as_deref()
                .is_some_and(|focus| std::ptr::eq(focus, editor_obj)),
            responder_is_editor: self
                .target
                .firstResponder()
                .as_deref()
                .is_some_and(|current| std::ptr::eq(current, editor_responder)),
            caret_is_expected: NSTextInputClient::selectedRange(&*self.editor) == SELECTION,
        }
    }

    fn advance(&mut self, mtm: MainThreadMarker, app: &NSApplication) -> Option<i32> {
        if !self.requested_key && app.isActive() {
            self.target.makeKeyWindow();
            self.requested_key = true;
            println!("status-overlay-focus: fixture requested key window after becoming active");
        }
        let focus = self.focus(app);
        if let Some(inspection) = self.inspection.as_mut() {
            assert!(
                focus.is_positive(),
                "focus changed after overlay step {}: {focus:?}",
                inspection.next_step
            );
            assert_eq!(self.editor.string().to_string(), "左|右");
            assert_eq!(NSEvent::mouseLocation(), inspection.pointer);
            if inspection.check_previous_and_advance() {
                println!(
                    "status-overlay-focus: passed positive native key/AX baseline and all overlay transitions"
                );
                return Some(0);
            }
        } else if focus.is_positive() {
            println!("status-overlay-focus: positive native baseline {focus:?}");
            let mut inspection = Inspection::new(mtm, self.target.frame());
            inspection.show_next();
            self.inspection = Some(inspection);
        } else if self.starting.elapsed() >= BASELINE_TIMEOUT {
            eprintln!(
                "status-overlay-focus: native baseline unavailable after activation request: {focus:?}"
            );
            return Some(UNAVAILABLE);
        }
        None
    }

    fn close(mut self) {
        if let Some(inspection) = &mut self.inspection {
            inspection.overlay.close();
        }
        self.target.close();
    }
}

struct Inspection {
    mtm: MainThreadMarker,
    overlay: Overlay,
    target_frame: NSRect,
    pointer: NSPoint,
    next_step: usize,
}

impl Inspection {
    fn new(mtm: MainThreadMarker, target_frame: NSRect) -> Self {
        // Measure the actual native labels without ordering extra test panels in.
        for (width, height) in [(MIN_WIDTH, SLIM_HEIGHT), (WIDTH, HEIGHT), (WIDTH, 80.)] {
            let frame = rect(0., 0., width, height);
            let mut panel = Panel::new(mtm, frame.size);
            assert!(panel.window.ignoresMouseEvents());
            assert!(!panel.window.canBecomeKeyWindow() && !panel.window.canBecomeMainWindow());
            if let Some(field) = &panel.preview {
                assert_eq!(panel.window.sharingType(), NSWindowSharingType::None);
                assert_eq!(field.maximumNumberOfLines(), 2);
                panel.set_preview(Some("本轮预览"));
                assert_eq!(field.stringValue().to_string(), "本轮预览");
                panel.hide();
                assert_eq!(field.stringValue().length(), 0);
                assert_eq!(field.accessibilityLabel().unwrap().length(), 0);
            }
            let name = ns_string!("很长的目标应用名称 · Very Long Application Name");
            panel.configure(frame, Stage::Preparing, None, None, None);
            assert_eq!(panel.target.stringValue().to_string(), "目标未确认");
            panel.configure(
                frame,
                Stage::Preparing,
                None,
                Some(ns_string!("新应用")),
                None,
            );
            assert_eq!(
                panel.target.accessibilityLabel().unwrap().to_string(),
                "新应用"
            );
            let mut wait = Snapshot {
                generation: 1,
                stage: Some(Stage::Delivering),
                hint: None,
                focus: None,
                wait: None,
                focus_guard: false,
                mute: crate::audio::MuteState::Open,
                origin_pid: Some(1),
            };
            use voiceport_control::DeliveryState;
            for (preparing, delivery, expected) in [
                (true, DeliveryState::Waiting, "正在准备目标"),
                (false, DeliveryState::AwaitingConfirmation, "等待原框确认"),
                (false, DeliveryState::Waiting, "正在写入目标应用"),
            ] {
                wait.show_wait(Duration::from_secs(123456), preparing, delivery);
                panel.configure(frame, Stage::Delivering, None, Some(name), wait.wait);
                let full = wait.wait.unwrap().text();
                assert_eq!(panel.label.accessibilityLabel().unwrap().to_string(), full);
                assert_eq!(
                    panel.label.stringValue().to_string(),
                    if width == MIN_WIDTH { expected } else { &full }
                );
                assert!(panel.label.fittingSize().width <= panel.label.frame().size.width);
            }
            for outcome in [
                Outcome::Written,
                Outcome::Copy,
                Outcome::Partial,
                Outcome::Submitted,
                Outcome::Unconfirmed,
                Outcome::Empty,
                Outcome::Failed,
            ] {
                panel.configure(frame, Stage::Result(outcome), None, Some(name), None);
                assert_eq!(panel.label.stringValue().to_string(), outcome.title());
                assert!(panel.label.fittingSize().width <= panel.label.frame().size.width);
            }
            for (stage, _, _, count) in STAGES {
                panel.configure(
                    frame,
                    stage,
                    (count > 0).then_some(count as u8),
                    Some(name),
                    None,
                );
                assert_eq!(
                    panel.target.accessibilityLabel().unwrap().to_string(),
                    name.to_string()
                );
                assert_eq!(overlap(panel.label.frame(), panel.target.frame()), 0.);
                assert!(panel.label.fittingSize().width <= panel.label.frame().size.width);
                assert_eq!(panel.target.maximumNumberOfLines(), 1);
                let lit = panel.bars.iter().filter(|bar| !bar.isHidden());
                assert_eq!(lit.clone().count(), count);
                assert!(
                    lit.into_iter()
                        .all(|bar| overlap(panel.target.frame(), bar.frame()) == 0.)
                );
            }
        }
        Self {
            mtm,
            overlay: Overlay::default(),
            target_frame,
            pointer: NSEvent::mouseLocation(),
            next_step: 0,
        }
    }

    fn update(&mut self, generation: u64, stage: Option<Stage>, reduce_motion: bool) -> bool {
        let sampled = Cell::new(false);
        self.overlay.update_with_motion(
            self.mtm,
            Snapshot {
                generation,
                stage,
                origin_pid: Some(std::process::id() as i32),
                hint: match stage {
                    Some(Stage::Preparing) => Some(TargetHint::Unconfirmed),
                    Some(Stage::Capture(CaptureStage::Opening)) => Some(TargetHint::Unavailable),
                    Some(Stage::Capture(CaptureStage::Recording)) => Some(TargetHint::Field),
                    _ => None,
                },
                focus: None,
                focus_guard: false,
                mute: crate::audio::MuteState::Open,
                wait: None,
            },
            None,
            true,
            || {
                sampled.set(true);
                Some(3)
            },
            || reduce_motion,
        );
        sampled.get()
    }

    fn show_next(&mut self) {
        if let Some(&(stage, _, reduce_motion, bars)) = STAGES.get(self.next_step) {
            assert_eq!(self.update(1, Some(stage), reduce_motion), bars > 0);
        } else {
            let recording = Some(Stage::Capture(CaptureStage::Recording));
            match self.next_step - STAGES.len() {
                0 => {
                    assert!(!self.update(2, None, false)); // Cancel invalidates generation 1.
                    assert!(!self.update(1, recording, false));
                }
                1 => {
                    assert!(self.update(3, recording, false));
                    assert!(self.overlay.panel.as_ref().unwrap().window.isVisible());
                    self.overlay.close();
                    assert!(!self.update(4, recording, false));
                }
                _ => unreachable!(),
            }
        }
        self.next_step += 1;
    }

    fn check_previous_and_advance(&mut self) -> bool {
        let panel = self.overlay.panel.as_ref().unwrap();
        let Some(&(stage, text, reduce_motion, bars)) = STAGES.get(self.next_step - 1) else {
            assert!(!panel.window.isVisible());
            assert!(
                self.overlay
                    .marker
                    .as_ref()
                    .is_none_or(|dot| !dot.isVisible())
            );
            if self.next_step == STAGES.len() + 1 {
                self.show_next();
                return false;
            }
            println!(
                "status-overlay-focus: cancellation and quit preserved key window, AX identity, responder and caret"
            );
            return true;
        };
        assert!(panel.window.isVisible());
        assert!(
            panel
                .window
                .styleMask()
                .contains(NSWindowStyleMask::NonactivatingPanel)
        );
        assert!(panel.window.ignoresMouseEvents());
        assert!(!panel.window.canBecomeKeyWindow() && !panel.window.canBecomeMainWindow());
        assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
        assert_eq!(overlap(panel.window.frame(), self.target_frame), 0.);
        assert_eq!(panel.label.stringValue().to_string(), text);
        assert_eq!(panel.label.accessibilityLabel().unwrap().to_string(), text);
        assert!(panel.label.fittingSize().width <= panel.label.frame().size.width);
        assert!(!panel.target.isHiddenOrHasHiddenAncestor());
        let view = panel.window.contentView().unwrap();
        let element: &AnyObject = &panel.target;
        assert!(
            NSAccessibility::accessibilityChildren(&*view).is_some_and(|children| children
                .iter()
                .any(|child| std::ptr::eq(&*child, element)))
        );
        assert!(
            !panel
                .target
                .accessibilityLabel()
                .unwrap()
                .to_string()
                .is_empty()
        );
        if stage == Stage::Capture(CaptureStage::Recording) {
            let dot = self.overlay.marker.as_ref().unwrap();
            assert!(dot.isVisible() && dot.ignoresMouseEvents());
            assert!(!dot.canBecomeKeyWindow() && !dot.canBecomeMainWindow());
        } else {
            assert!(
                self.overlay
                    .marker
                    .as_ref()
                    .is_none_or(|dot| !dot.isVisible())
            );
        }
        assert_eq!(
            panel.bars.iter().filter(|bar| !bar.isHidden()).count(),
            bars
        );
        println!(
            "status-overlay-focus: {stage:?} reduce_motion={reduce_motion} preserved native focus"
        );
        self.show_next();
        false
    }
}
