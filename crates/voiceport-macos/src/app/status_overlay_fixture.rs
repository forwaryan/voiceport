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
    let mut tick = 0;
    let now = Instant::now();
    crate::controller::stop_failure_regression::refusal_refresh(false, |snapshot| {
        let stage = visibility.observe(snapshot, true);
        if tick < 2 {
            let geometry = snapshot.focus.expect("passive field identity");
            assert!(!bounds.refresh_geometry(geometry, |r| Some(convert_rect(900., r))));
            assert!(bounds.caret.is_none() && bounds.marker.is_none());
            let field = bounds.field.unwrap();
            assert_eq!(
                field,
                rect(0., 0., 1440., if tick == 0 { 900. } else { 860. })
            );
            let frame = edge
                .frame(
                    &screens,
                    bounds,
                    NSPoint::ZERO,
                    stage.unwrap(),
                    snapshot.hint,
                    now + Duration::from_secs(tick * 3),
                )
                .unwrap();
            assert_eq!(frame, rect(553., 872., 334., 24.));
            assert_eq!(
                panel_frame(&screens, bounds, NSPoint::ZERO, snapshot.hint).is_some(),
                tick == 1
            );
        } else {
            assert!(stage.is_none() && snapshot.focus.is_none());
            edge.end();
        }
        tick += 1;
    });
    assert_eq!(tick, 4);
    println!(
        "gui-delivery: read-only edge, normal layout after resize, focus dismissal and release passed"
    );

    // With snapshot.focus present the anchor skips the unbound AX fallback.
    // Start with empty bounds, just as on the first frame of a new generation.
    let check_exclusion = |snapshot: Snapshot| {
        let field = rect(520., 818., 400., 82.);
        let geometry = snapshot.focus.unwrap();
        assert!(!geometry.matched && geometry.caret.is_none() && geometry.window.is_none());
        let mut bounds = Bounds::default();
        let unsafe_frame = panel_frame(&screens, bounds, NSPoint::ZERO, snapshot.hint).unwrap();
        assert_eq!(overlap(unsafe_frame, field), 19706.);
        assert!(!bounds.refresh_geometry(geometry, |r| Some(convert_rect(900., r))));
        assert_eq!(bounds.field, Some(field));
        assert!(bounds.caret.is_none() && bounds.marker.is_none());
        let frame = EdgeWarning::default()
            .frame(
                &screens,
                bounds,
                NSPoint::ZERO,
                snapshot.stage.unwrap(),
                snapshot.hint,
                now,
            )
            .unwrap();
        assert_eq!(frame, rect(1092., 827., 334., 59.));
        assert_eq!(overlap(frame, field), 0.);
    };
    crate::controller::stop_failure_regression::window_refusal_refresh(check_exclusion);
    println!(
        "gui-delivery: window-only refusal avoided anonymous field on first and later frames, geometry only when enabled, cancel clean"
    );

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
        "gui-delivery: same-tick Partial and missing field kept exclusion only, no overlap or revival"
    );
}

#[test]
fn status_overlay_compact_warning_clears_large_read_only_fields() {
    let visible = rect(0., 0., 1440., 900.);
    let screens = [Screen {
        frame: visible,
        visible,
    }];
    for hint in [TargetHint::Unavailable, TargetHint::Field] {
        for (height, expected) in [(835., HEIGHT), (860., SLIM_HEIGHT)] {
            let bounds = Bounds {
                field: Some(rect(0., 0., 1440., height)),
                ..Bounds::default()
            };
            let frame = panel_frame(&screens, bounds, NSPoint::ZERO, Some(hint)).unwrap();
            assert_eq!(frame.size, NSSize::new(HINT_WIDTH, expected));
            assert!(frame.origin.y >= height + 8. && top(frame) <= top(visible));
        }
        let full = Bounds {
            field: Some(visible),
            ..Bounds::default()
        };
        assert!(panel_frame(&screens, full, NSPoint::ZERO, Some(hint)).is_none());
    }
    // Position hints ignore an oversized focused AX frame and stay at the top center.
    for height in [835., 860., 900.] {
        let bounds = Bounds {
            field: Some(rect(0., 0., 1440., height)),
            ..Bounds::default()
        };
        let frame = panel_frame(
            &screens,
            bounds,
            NSPoint::ZERO,
            Some(TargetHint::Unconfirmed),
        )
        .unwrap();
        assert_eq!(frame, rect(553., 827., HINT_WIDTH, HINT_HEIGHT));
    }
    assert!(TargetHint::Unavailable.compact().contains("无法自动写入"));
}

#[test]
fn status_overlay_edge_warning_is_short_lived_and_preserves_exclusions() {
    let visible = rect(0., 0., 1440., 900.);
    let other = rect(-1440., 0., 1440., 900.);
    let screens = [
        Screen {
            frame: other,
            visible: other,
        },
        Screen {
            frame: visible,
            visible,
        },
    ];
    let pointer = NSPoint::new(-100., 400.);
    let now = Instant::now();
    let recording = Stage::Capture(CaptureStage::Recording);
    let warning = TargetHint::Unavailable;
    let hint = Some(warning);
    assert_eq!(warning.compact(), "无法自动写入，可复制结果");
    let bounds = Bounds {
        field: Some(rect(0., 0., 1440., 900.)),
        ..Bounds::default()
    };
    assert!(panel_frame(&screens, bounds, pointer, hint).is_none());
    let mut edge = EdgeWarning::default();
    let first = edge
        .frame(&screens, bounds, pointer, Stage::Preparing, hint, now)
        .unwrap();
    assert_eq!(first, rect(553., 872., 334., 24.));
    let caret = rect(720., 873., 0., 18.);
    let marker = rect(1200., 878., 10., 10.);
    let protected = Bounds {
        caret: Some(caret),
        marker: Some(marker),
        ..bounds
    };
    let safe = edge
        .frame(
            &screens,
            protected,
            pointer,
            recording,
            hint,
            now + Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(safe, rect(4., 872., 334., 24.));
    assert_eq!(
        overlap(safe, padded(caret)) + overlap(safe, padded(marker)),
        0.
    );
    assert!(
        edge.frame(&screens, bounds, pointer, recording, hint, now + MARK_TIME)
            .is_none()
    );
    assert!(
        edge.frame(
            &screens,
            bounds,
            pointer,
            recording,
            hint,
            now + MARK_TIME + MARK_TIME
        )
        .is_none()
    );
    for field in [None, Some(rect(0., 0., 1440., 860.))] {
        let clear = Bounds {
            field,
            window: Some(visible),
            ..Bounds::default()
        };
        let normal = panel_frame(&screens, clear, pointer, hint).unwrap();
        assert_eq!(
            edge.frame(&screens, clear, pointer, recording, hint, now + MARK_TIME),
            Some(normal)
        );
    }
    let mut next = EdgeWarning::default();
    assert!(
        next.frame(&screens, bounds, pointer, recording, hint, now)
            .is_some()
    );
    assert!(
        next.frame(&screens, bounds, pointer, Stage::Transcribing, None, now)
            .is_none()
    );
    assert!(
        next.frame(&screens, bounds, pointer, recording, hint, now)
            .is_none()
    );
    for other in [
        None,
        Some(TargetHint::Field),
        Some(TargetHint::Protected),
        Some(TargetHint::PanelOnly),
    ] {
        assert!(
            EdgeWarning::default()
                .frame(&screens, bounds, pointer, recording, other, now)
                .is_none()
        );
    }
    let unconfirmed = Some(TargetHint::Unconfirmed);
    let pinned = rect(553., 827., HINT_WIDTH, HINT_HEIGHT);
    assert_eq!(
        panel_frame(&screens, bounds, pointer, unconfirmed),
        Some(pinned)
    );
    assert_eq!(
        EdgeWarning::default().frame(&screens, bounds, pointer, recording, unconfirmed, now),
        Some(pinned)
    );
}

#[test]
fn status_overlay_uses_narrow_sides_and_avoids_standalone_caret_and_dot() {
    let visible = rect(0., 0., 1440., 900.);
    let screens = [Screen {
        frame: visible,
        visible,
    }];
    for (x, side) in [(250., 14.), (0., 1246.)] {
        let field = rect(x, 0., 1190., 900.);
        let bounds = Bounds {
            field: Some(field),
            ..Bounds::default()
        };
        let frame = panel_frame(
            &screens,
            bounds,
            NSPoint::ZERO,
            Some(TargetHint::Unavailable),
        )
        .unwrap();
        assert_eq!(frame, rect(side, 827., 180., 59.));
        assert_eq!(overlap(frame, padded(field)), 0.);
    }
    let caret = rect(720., 841., 0., 18.);
    let dot = marker_frame(&screens, Some(caret), None).unwrap();
    assert_eq!(dot, rect(715., 862., 10., 10.));
    let mut last = Bounds::default();
    assert!(last.update_input(None, Some(caret)));
    // The next observation has no AXSize and no longer asks for the caret.
    assert!(!last.update_input(None, None));
    assert_eq!(last.caret, Some(caret));
    let frame = panel_frame(&screens, last, NSPoint::ZERO, None).unwrap();
    assert_eq!(overlap(frame, rect(712., 833., 17., 34.)), 0.);
    let pinned = panel_frame(&screens, last, NSPoint::ZERO, Some(TargetHint::Unconfirmed)).unwrap();
    assert_eq!(pinned, rect(553., 827., HINT_WIDTH, HINT_HEIGHT));
    assert!(last.update_input(Some(rect(0., 0., 200., 80.)), None));
    assert!(last.caret.is_none());
    for (line, marker) in [
        (Some(caret), Some(dot)),
        (Some(caret), None),
        (None, Some(dot)),
    ] {
        let bounds = Bounds {
            caret: line,
            marker,
            ..Bounds::default()
        };
        let frame = panel_frame(&screens, bounds, NSPoint::ZERO, Some(TargetHint::Field)).unwrap();
        assert_eq!(frame, rect(1092., 827., 334., 59.));
        assert_eq!(overlap(frame, rect(712., 833., 17., 34.)), 0.);
        assert_eq!(overlap(frame, dot), 0.);
    }
}

#[test]
fn status_overlay_prefers_target_screen_and_leaves_the_input_clear() {
    let screens = [
        Screen {
            frame: rect(0., 0., 900., 600.),
            visible: rect(0., 20., 900., 552.),
        },
        Screen {
            frame: rect(-800., 200., 800., 550.),
            visible: rect(-800., 200., 800., 522.),
        },
    ];
    let field = rect(-620., 600., 500., 120.);
    // Pointer on the primary display, two fields on the secondary one.
    let other = rect(-620., 380., 500., 120.);
    for target in [field, other] {
        let caret = rect(-370., target.origin.y + 32., 0., 18.);
        let dot = marker_frame(&screens, Some(caret), Some(target)).unwrap();
        assert_eq!(dot.origin.x + 5., caret.origin.x);
        assert_eq!(dot.origin.y, top(caret) + 3.);
        let fallback = marker_frame(&screens, None, Some(target)).unwrap();
        assert_eq!(overlap(fallback, target), 0.);
        let hud = place_sized(
            &screens,
            Bounds {
                field: Some(target),
                ..Bounds::default()
            },
            NSPoint::new(400., 400.),
            NSSize::new(HINT_WIDTH, HINT_HEIGHT),
        )
        .unwrap();
        assert!(hud.origin.x < 0. && overlap(hud, target) == 0.);
    }
    assert!(marker_frame(&screens, None, None).is_none());
    let caret_only = Bounds {
        caret: Some(rect(-370., 632., 0., 18.)),
        window: Some(screens[0].frame),
        ..Bounds::default()
    };
    assert!(
        place(&screens, caret_only, NSPoint::new(400., 400.))
            .unwrap()
            .origin
            .x
            < 0.
    );
    let frame = place(
        &screens,
        Bounds {
            field: Some(field),
            ..Bounds::default()
        },
        NSPoint::new(400., 400.),
    )
    .unwrap();
    assert_eq!(overlap(frame, screens[1].visible), WIDTH * HEIGHT);
    assert_eq!(overlap(frame, field), 0.);
    assert_eq!(frame.origin.y, screens[1].visible.origin.y + MARGIN);
    assert_eq!(
        place(
            &screens,
            Bounds {
                field: Some(screens[1].visible),
                ..Bounds::default()
            },
            NSPoint::ZERO
        ),
        None
    );
    let window = rect(-720., 300., 500., 300.);
    let by_window = place(
        &screens,
        Bounds {
            field: None,
            window: Some(window),
            ..Bounds::default()
        },
        NSPoint::ZERO,
    )
    .unwrap();
    assert!(by_window.origin.x < 0.);
    let by_pointer = place(&screens, Bounds::default(), NSPoint::new(-500., 440.)).unwrap();
    assert!(by_pointer.origin.x < 0.);
    assert!(place(&[], Bounds::default(), NSPoint::ZERO).is_none());
}

#[test]
fn status_overlay_location_hints_stay_top_center_across_screens() {
    // Visible area excludes the 33 pt menu bar and 61 pt Dock on the primary screen.
    let frame = rect(0., 0., 1512., 982.);
    let visible = rect(0., 61., 1512., 888.);
    let screens = [Screen { frame, visible }];
    // Scrolled Terminal AXTextArea extends above its window and past the screen top.
    let field = convert_rect(
        982.,
        core_graphics::geometry::CGRect::new(
            &core_graphics::geometry::CGPoint::new(400., -2162.105),
            &core_graphics::geometry::CGSize::new(783., 3062.105),
        ),
    );
    let bounds = Bounds {
        field: Some(field),
        ..Bounds::default()
    };
    for hint in [TargetHint::Located, TargetHint::Unconfirmed] {
        let hud = panel_frame(&screens, bounds, NSPoint::new(800., 400.), Some(hint)).unwrap();
        assert_eq!(hud, rect(589., 876., HINT_WIDTH, HINT_HEIGHT));
        assert_eq!(
            hud.origin.x + hud.size.width / 2.,
            visible.origin.x + visible.size.width / 2.
        );
        assert_eq!(top(hud), top(visible) - MARGIN);
        assert_eq!(overlap(hud, rect(0., 949., 1512., 33.)), 0.);
    }
    // A full-width scrolled terminal previously left no non-overlapping slot
    // and hid the panel entirely.
    let wide = Bounds {
        field: Some(rect(0., 82., 1490., 3062.)),
        ..Bounds::default()
    };
    for hint in [TargetHint::Located, TargetHint::Unconfirmed] {
        assert_eq!(
            panel_frame(&screens, wide, NSPoint::new(800., 400.), Some(hint)),
            Some(rect(589., 876., HINT_WIDTH, HINT_HEIGHT))
        );
    }
    let other = Screen {
        frame: rect(-800., 200., 800., 550.),
        visible: rect(-800., 200., 800., 522.),
    };
    let screens = [
        Screen {
            frame: rect(0., 0., 900., 600.),
            visible: rect(0., 20., 900., 552.),
        },
        other,
    ];
    let scrolled = Bounds {
        field: Some(rect(-620., -900., 500., 4000.)),
        ..Bounds::default()
    };
    let hud = panel_frame(
        &screens,
        scrolled,
        NSPoint::new(400., 400.),
        Some(TargetHint::Located),
    )
    .unwrap();
    assert_eq!(hud, rect(-567., 649., HINT_WIDTH, HINT_HEIGHT));
    assert_eq!(
        panel_frame(
            &screens,
            Bounds::default(),
            NSPoint::new(-500., 440.),
            Some(TargetHint::Located)
        ),
        Some(hud)
    );
    let narrow = [Screen {
        frame: rect(0., 0., 300., 760.),
        visible: rect(0., 0., 300., 760.),
    }];
    assert_eq!(
        panel_frame(
            &narrow,
            Bounds::default(),
            NSPoint::ZERO,
            Some(TargetHint::Located)
        ),
        Some(rect(60., 687., WIDTH, HINT_HEIGHT))
    );
    let slim = [Screen {
        frame: rect(0., 0., 360., 760.),
        visible: rect(0., 0., 360., 760.),
    }];
    assert_eq!(
        panel_frame(
            &slim,
            Bounds::default(),
            NSPoint::ZERO,
            Some(TargetHint::Located)
        ),
        Some(rect(13., 732., HINT_WIDTH, SLIM_HEIGHT))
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
    (Stage::Transcribing, "正在转写", false, 0),
    (Stage::Delivering, "正在输入文字", false, 0),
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
        for (width, height) in [
            (WIDTH, HINT_HEIGHT),
            (HINT_WIDTH, HEIGHT),
            (HINT_WIDTH, SLIM_HEIGHT),
        ] {
            let frame = rect(0., 0., width, height);
            let mut panel = Panel::new(mtm, frame.size);
            assert!(panel.window.ignoresMouseEvents());
            assert!(!panel.window.canBecomeKeyWindow() && !panel.window.canBecomeMainWindow());
            for (stage, hint) in [
                (
                    Stage::Capture(CaptureStage::FirstFrame),
                    TargetHint::Unconfirmed,
                ),
                (
                    Stage::Capture(CaptureStage::Recording),
                    TargetHint::Unavailable,
                ),
                (Stage::Preparing, TargetHint::Unavailable),
                (
                    Stage::Capture(CaptureStage::Recording),
                    TargetHint::Unconfirmed,
                ),
                (Stage::StartRejected, TargetHint::NoTarget),
            ] {
                panel.configure(frame, stage, None, Some(hint));
                let label = panel.hint.as_ref().unwrap();
                assert_eq!(label.stringValue().to_string(), hint.compact());
                assert_eq!(
                    label.accessibilityLabel().unwrap().to_string(),
                    hint.compact()
                );
                assert_eq!(overlap(panel.label.frame(), label.frame()), 0.);
                assert!(label.fittingSize().width <= label.frame().size.width);
                assert!(panel.label.fittingSize().width <= panel.label.frame().size.width);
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
            },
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
        let expected = match stage {
            Stage::Preparing => Some(TargetHint::Unconfirmed),
            Stage::Capture(CaptureStage::Opening) => Some(TargetHint::Unavailable),
            Stage::Capture(CaptureStage::Recording) => Some(TargetHint::Field),
            _ => None,
        };
        assert_eq!(
            panel.hint.is_some(),
            expected.is_some(),
            "{stage:?} reduce_motion={reduce_motion}"
        );
        if let Some(expected) = expected {
            let label = panel.hint.as_ref().expect("missing input position hint");
            assert!(!label.isHiddenOrHasHiddenAncestor());
            let view = panel.window.contentView().unwrap();
            assert_eq!(
                label.accessibilityRole().unwrap().to_string(),
                "AXStaticText"
            );
            let element: &AnyObject = label;
            assert!(
                NSAccessibility::accessibilityChildren(&*view).is_some_and(|children| children
                    .iter()
                    .any(|child| std::ptr::eq(&*child, element)))
            );
            assert_eq!(label.stringValue().to_string(), expected.text());
            assert_eq!(
                label.accessibilityLabel().unwrap().to_string(),
                expected.text()
            );
            assert!(label.fittingSize().width <= label.frame().size.width);
        }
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

#[cfg(debug_assertions)]
#[path = "status_overlay_hosted_capture.rs"]
pub(crate) mod hosted_capture;
