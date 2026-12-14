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
    ffi::CStr,
    io::{self, Read},
    os::unix::{fs::MetadataExt, net::UnixStream},
    panic::{AssertUnwindSafe, catch_unwind},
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
    for hint in [
        TargetHint::Unavailable,
        TargetHint::Unconfirmed,
        TargetHint::Field,
    ] {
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
    for (height, warning, text) in [
        (900., TargetHint::Unavailable, "无法自动写入，可复制结果"),
        (869., TargetHint::Unconfirmed, "位置未确认，可能写不进"),
    ] {
        let hint = Some(warning);
        assert_eq!(warning.compact(), text);
        let bounds = Bounds {
            field: Some(rect(0., 0., 1440., height)),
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
    }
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
    for hint in [Some(TargetHint::Unconfirmed), None] {
        let frame = panel_frame(&screens, last, NSPoint::ZERO, hint).unwrap();
        assert_eq!(overlap(frame, rect(712., 833., 17., 34.)), 0.);
    }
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
        let mut vmm = [0; size_of::<libc::c_int>()];
        if read_sysctl(c"kern.hv_vmm_present", &mut vmm) != Some(vmm.len())
            || libc::c_int::from_ne_bytes(vmm) != 1
        {
            return Err("macOS virtual guest was not detected");
        }
        let mut boot = [0; 128];
        let uuid = read_sysctl(c"kern.bootsessionuuid", &mut boot)
            .and_then(|len| CStr::from_bytes_with_nul(&boot[..len]).ok());
        if boot_id.is_empty() || uuid.map(CStr::to_bytes) != Some(boot_id.as_bytes()) {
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
        // CGSession.h uses CFString keys. kCGSessionOnConsoleKey expands to
        // kCGSSessionOnConsoleKey. CGSessionCopyCurrentDictionary returns an owned value.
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
        let unlocked = dictionary
            .find(CFString::new("CGSSessionScreenIsLocked"))
            .is_none_or(|value| {
                value
                    .downcast::<CFBoolean>()
                    .is_some_and(|flag| !bool::from(flag))
            });
        session_uid == Some(i64::from(self.uid))
            && is_true("kCGSSessionOnConsoleKey")
            && is_true("kCGSessionLoginDoneKey")
            && unlocked
    }
}

fn read_sysctl(name: &CStr, buffer: &mut [u8]) -> Option<usize> {
    let mut len = buffer.len();
    // The two read-only queries need no child processes outside the runner's group.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && len <= buffer.len()).then_some(len)
}

fn refuse(reason: &str) -> ! {
    eprintln!("status-overlay-focus: refused before AppKit ({reason})");
    std::process::exit(UNAVAILABLE);
}

fn watch_launcher(path: &str) -> io::Result<()> {
    // The app may belong to LaunchServices rather than the wrapper's process
    // group. Give it a hard deadline and exit on loss of this run's socket.
    unsafe {
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
        libc::alarm(20);
    }
    let mut stream = UnixStream::connect(path)?;
    let mut byte = [0];
    stream.read_exact(&mut byte)?;
    if byte != [1] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid launch acknowledgement",
        ));
    }
    std::thread::Builder::new()
        .spawn(move || {
            let _ = stream.read_exact(&mut byte);
            // Exit only this process, even if its AppKit main thread is blocked.
            unsafe { libc::_exit(1) };
        })
        .map(drop)
}

/// The gate runs before NSApplication is created. Only the dedicated guest may activate.
pub(crate) fn run(mtm: MainThreadMarker, boot_id: &str, session_id: &str, launch: &[String]) -> ! {
    let attest_only = match launch {
        [] => false,
        [mode] if mode == "--attest-aqua" => true,
        [mode, path] if mode == "--launch-socket" => {
            if watch_launcher(path).is_err() {
                refuse("the private launch supervisor was unavailable");
            }
            false
        }
        _ => refuse("invalid fixture launch mode"),
    };
    let console = match ConsoleSession::authorize(boot_id, session_id) {
        Ok(console) => console,
        Err(reason) => refuse(reason),
    };
    if attest_only {
        let desktop = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .is_some_and(|front| {
                front.isActive()
                    && front.activationPolicy() == NSApplicationActivationPolicy::Regular
                    && front.bundleIdentifier().is_some_and(|id| {
                        !matches!(
                            id.to_string().as_str(),
                            "" | "com.apple.loginwindow"
                                | "com.apple.SecurityAgent"
                                | "com.apple.ScreenSaver.Engine"
                                | "com.apple.screensaver"
                        )
                    })
            });
        if !desktop {
            refuse("the launcher has no active regular Aqua desktop application");
        }
        println!("status-overlay-focus: launcher Aqua session and fixture bundle verified");
        std::process::exit(0);
    }
    println!(
        "status-overlay-focus: isolated guest, active Aqua session and fixture bundle verified"
    );
    let app = NSApplication::sharedApplication(mtm);
    let initial = app.activationPolicy();
    let regular = NSApplicationActivationPolicy::Regular;
    let request = if !launch.is_empty() && initial == regular {
        "already-regular"
    } else if app.setActivationPolicy(regular) {
        "accepted"
    } else {
        "rejected"
    };
    let current = app.activationPolicy();
    println!(
        "status-overlay-focus: activation_policy initial={} current={} request={request}",
        initial.0, current.0
    );
    if request == "rejected" || current != regular {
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
            if inspection.check_previous_and_advance(&self.editor) {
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
            inspection.extra378.overlay.close();
            inspection.located.hud.close();
            inspection.edge_ticks.hud.close();
        }
        self.target.close();
    }
}

struct Inspection {
    extra378: Extra378,
    located: LocatedTicks,
    edge_ticks: EdgeTicks,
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
            extra378: Extra378::default(),
            located: LocatedTicks::default(),
            edge_ticks: EdgeTicks::default(),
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

    fn check_previous_and_advance(&mut self, editor: &NSTextView) -> bool {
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
            if !self.extra378.advance(self.mtm, self.target_frame) { return false; }
            if !self.located.advance(self.mtm, self.target_frame, editor) { return false; }
            if !self.edge_ticks.advance(self.mtm, self.target_frame) { return false; }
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
            assert!(!dot.isKeyWindow() && !dot.isMainWindow());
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
        match stage {
            Stage::Preparing => println!("status-overlay-focus: hint unconfirmed checked"),
            Stage::Capture(CaptureStage::Opening) => println!("status-overlay-focus: hint unavailable checked"),
            Stage::Capture(CaptureStage::Recording) if !reduce_motion => println!("status-overlay-focus: hint field checked"),
            Stage::Capture(CaptureStage::Recording) => println!("status-overlay-focus: hint field reduced motion checked"),
            _ => {}
        }
        println!(
            "status-overlay-focus: {stage:?} reduce_motion={reduce_motion} preserved native focus"
        );
        self.show_next();
        false
    }
}

// A second overlay keeps the original cancellation and close checks intact.
// Each ordered panel stays up across one real fixture tick and its focus checks.
#[derive(Default)]
struct Extra378 {
    next: usize,
    overlay: Overlay,
    expected: Option<(NSRect, Option<NSRect>)>,
}

impl Extra378 {
    fn advance(&mut self, mtm: MainThreadMarker, target: NSRect) -> bool {
        const CASES: [(&str, f64, f64); 4] = [
            ("compact 334x36", 334., 36.),
            ("compact 334x24", 334., 24.),
            ("compact 180x59", 180., 59.),
            ("no target", 334., 59.),
        ];
        if self.next >= CASES.len() { return self.caret_tick(mtm, target); }
        if let Some((frame, field)) = self.expected.take() {
            let (name, width, height) = CASES[self.next];
            let panel = self.overlay.panel.as_ref().unwrap();
            let hud = panel.window.frame();
            assert!(panel.window.isVisible() && panel.window.ignoresMouseEvents());
            assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
            assert_eq!(hud, frame);
            assert_eq!(hud.size, NSSize::new(width, height));
            assert_eq!(overlap(hud, target), 0.);
            if let Some(field) = field { assert_eq!(overlap(hud, padded(field)), 0.); }
            let (stage, hint) = match self.next {
                0..=2 => ("正在录音", "无法自动写入，可复制结果"),
                    _ => ("未开始录音", "未能确认目标应用，请点好输入框后重试"),
            };
            let label = panel.hint.as_ref().unwrap();
            let view = panel.window.contentView().unwrap();
            for (node, text) in [(&*panel.label, stage), (&**label, hint)] {
                let obj: &AnyObject = node;
                assert!(!node.isHiddenOrHasHiddenAncestor());
                assert_eq!(node.stringValue().to_string(), text);
                assert_eq!(node.accessibilityLabel().unwrap().to_string(), text);
                assert_eq!(node.accessibilityRole().unwrap().to_string(), "AXStaticText");
                assert!(NSAccessibility::accessibilityChildren(&*view).is_some_and(|children|
                    children.iter().any(|child| std::ptr::eq(&*child, obj))));
                let box_ = node.frame();
                assert!(box_.origin.x >= 0. && box_.origin.y >= 0. && right(box_) <= width && top(box_) <= height);
                assert!(node.fittingSize().width <= box_.size.width);
                for bar in panel.bars.iter().filter(|b| !b.isHidden()) { assert_eq!(overlap(box_, bar.frame()), 0.); }
            }
            assert_eq!(overlap(panel.label.frame(), label.frame()), 0.);
            assert_eq!(panel.bars.iter().filter(|b| !b.isHidden()).count(), if self.next == 3 { 0 } else { 3 });
            assert!(self.overlay.marker.as_ref().is_none_or(|dot| !dot.isVisible()));
            if self.next == 3 {
                assert!(self.overlay.anchor.is_none() && self.overlay.notice_pointer.is_some());
                self.overlay.update_with_motion(mtm, Snapshot { generation: 11, origin_pid: None,
                    stage: None, hint: None, focus: None }, true, || panic!("unexpected level"), || false);
            } else {
                self.overlay.hide();
            }
            assert!(!self.overlay.panel.as_ref().unwrap().window.isVisible());
            assert!(self.overlay.marker.as_ref().is_none_or(|dot| !dot.isVisible()));
            println!("status-overlay-focus: layout {name} observed");
            self.next += 1;
            if self.next == CASES.len() { return false; }
        }
        let displays = screens(mtm);
        let s = displays[0].visible;
        assert!(s.size.width >= 850. && s.size.height >= 450.);
        let mut bounds = Bounds::default();
        if self.next == 3 {
            let snapshot = Snapshot { generation: 11, origin_pid: None, focus: None,
                stage: Some(Stage::StartRejected), hint: Some(TargetHint::NoTarget) };
            self.overlay.update_with_motion(mtm, snapshot, true, || panic!("rejection sampled audio"), || false);
            let expected = panel_frame(&displays, bounds, NSEvent::mouseLocation(), snapshot.hint).unwrap();
            self.expected = Some((expected, None));
            return false;
        }
        let hint = TargetHint::Unavailable;
            bounds.field = Some(match self.next {
                0 => rect(s.origin.x, s.origin.y, s.size.width, s.size.height-65.),
                1 => rect(s.origin.x, s.origin.y, s.size.width, s.size.height-40.),
                _ => rect(s.origin.x, s.origin.y, s.size.width-250., s.size.height),
            });
        let frame = panel_frame(&displays, bounds, NSEvent::mouseLocation(), Some(hint)).unwrap();
        self.overlay.present(mtm, Some(frame), Stage::Capture(CaptureStage::Recording), Some(3), Some(hint));
        self.expected = Some((frame, bounds.field));
        false
    }
}

// A synthetic external geometry binding on the existing guest's real active application.
// No external AX permission or real cross-process geometry is inferred from this fixture.
impl Extra378 {
    fn caret_tick(&mut self, mtm: MainThreadMarker, target: NSRect) -> bool {
        let main = screens(mtm)[0];
        let s = main.visible;
        let x = (s.origin.x + s.size.width / 2.).floor();
        let line = rect(x, top(s) - 59., 0., 18.);
        let dot_frame = rect(x - 5., top(s) - 38., 10., 10.);
        let hud = &mut self.overlay;
        if self.next == 4 {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication().unwrap();
            assert_eq!(app.processIdentifier(), std::process::id() as i32);
            hud.generation = Some(12);
            hud.anchor = Some(Anchor { application: app, focus: super::Focus::External(None),
                mouse_at_start: NSEvent::mouseLocation(), last_checked: None, bounds: Bounds::default(), matched: false });
        } else if self.next == 8 {
            assert!(!hud.marker.as_ref().unwrap().isVisible() && !hud.panel.as_ref().unwrap().window.isVisible());
            return true;
        } else {
            let anchor = hud.anchor.as_ref().unwrap();
            let panel = hud.panel.as_ref().unwrap();
            let dot = hud.marker.as_ref().unwrap();
            let frame = panel.window.frame();
            let visible = self.next == 5;
            assert!(panel.window.isVisible() && panel.window.ignoresMouseEvents());
            assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
            assert_eq!(overlap(frame, target), 0.);
            assert!(anchor.bounds.field.is_none() && anchor.bounds.caret == Some(line));
            assert_eq!(anchor.matched, visible);
            assert_eq!(dot.isVisible(), visible, "marker visibility changed or relit");
            assert_eq!(dot.frame(), dot_frame);
            assert!(dot.ignoresMouseEvents() && !dot.isKeyWindow() && !dot.isMainWindow());
            assert_eq!(overlap(frame, rect(x-8., line.origin.y-8., 17., 34.)), 0., "HUD obscured caret");
            if visible { assert_eq!(overlap(frame, padded(dot.frame())), 0.); }
            let (width, height) = if self.next == 7 { (180.,36.) } else { (334.,59.) };
            assert_eq!(frame, rect(right(s)-width-14., top(s)-height-14., width, height));
            let label = panel.hint.as_ref().map(|v| {
                assert!(!v.isHiddenOrHasHiddenAncestor());
                let text = v.stringValue().to_string();
                assert_eq!(v.accessibilityLabel().unwrap().to_string(), text);
                text
            });
            if self.next == 5 {
                assert_eq!(label.as_deref(), Some("已定位当前输入框，请保持光标位置"));
                if hud.marked_at.unwrap().elapsed() < MARK_TIME { return false; }
                println!("status-overlay-focus: layout caret marked hud=right14,top14,334x59 dot=visible,center-5,top38 observed");
            } else if self.next == 6 {
                assert_eq!(label.as_deref(), Some("未能确认输入位置，文字可能无法自动写入"));
                println!("status-overlay-focus: layout caret expired hud=right14,top14,334x59 dot=hidden,center-5,top38 observed");
            } else {
                assert!(label.is_none());
                println!("status-overlay-focus: layout caret next hud=right14,top14,180x36 dot=hidden,center-5,top38 observed");
                hud.close();
                self.next = 8;
                return false;
            }
        }
        let mut binding = crate::delivery::Geometry { matched: true, ..Default::default() };
        if self.next == 4 {
            let mut r = core_graphics::geometry::CGRect::default();
            r.origin.x = x;
            r.origin.y = top(main.frame) - top(line);
            r.size.height = 18.;
            binding.caret = Some(r);
        }
        let recording = self.next < 6;
        let snapshot = Snapshot { generation: 12, origin_pid: Some(std::process::id() as i32), focus: Some(binding),
            stage: Some(if recording { Stage::Capture(CaptureStage::Recording) } else { Stage::Transcribing }),
            hint: recording.then_some(TargetHint::Field) };
        hud.update_with_motion(mtm, snapshot, true, || Some(3), || false);
        self.next += 1;
        false
    }
}

// Geometry is supplied by this fixture. Window state and time are observed from AppKit.
#[derive(Default)]
struct EdgeTicks {
    hud: Overlay,
    case: usize,
    step: usize,
    started: Option<Instant>,
}

impl EdgeTicks {
    fn start(&mut self, generation: u64) {
        self.hud.close();
        self.hidden();
        let app = NSWorkspace::sharedWorkspace().frontmostApplication().unwrap();
        assert_eq!(app.processIdentifier(), std::process::id() as i32);
        self.hud = Overlay::default();
        self.hud.generation = Some(generation);
        self.hud.anchor = Some(Anchor {
            application: app, focus: super::Focus::External(None), mouse_at_start: NSEvent::mouseLocation(),
            last_checked: None, bounds: Bounds::default(), matched: false,
        });
    }

    fn hidden(&self) {
        assert!(self.hud.panel.as_ref().is_none_or(|p| !p.window.isVisible()));
        assert!(self.hud.marker.as_ref().is_none_or(|dot| !dot.isVisible()));
    }

    fn read(&self, target: NSRect, expected: NSRect, stage: &str, warning: &str) {
        let p = self.hud.panel.as_ref().unwrap();
        let w = &p.window;
        let r = w.frame();
        assert!(w.isVisible() && w.ignoresMouseEvents());
        assert!(w.styleMask().contains(NSWindowStyleMask::NonactivatingPanel));
        assert!(!w.canBecomeKeyWindow() && !w.canBecomeMainWindow() && !w.isKeyWindow() && !w.isMainWindow());
        assert!(self.hud.marker.as_ref().is_none_or(|dot| !dot.isVisible()));
        assert_eq!(r.size, expected.size);
        assert!((r.origin.x-expected.origin.x).abs() <= 0.5 && (r.origin.y-expected.origin.y).abs() <= 0.5);
        assert_eq!(overlap(r, target), 0.);
        let view = w.contentView().unwrap();
        let hint = p.hint.as_ref().unwrap();
        for (label, text) in [(&*p.label,stage), (&**hint,warning)] {
            let obj: &AnyObject = label;
            assert!(!label.isHiddenOrHasHiddenAncestor());
            assert_eq!(label.stringValue().to_string(), text);
            assert_eq!(label.accessibilityLabel().unwrap().to_string(), text);
            assert_eq!(label.accessibilityRole().unwrap().to_string(), "AXStaticText");
            assert!(NSAccessibility::accessibilityChildren(&*view).is_some_and(|nodes|
                nodes.iter().any(|child| std::ptr::eq(&*child, obj))));
            let b = label.frame();
            assert!(b.origin.x >= 0. && b.origin.y >= 0. && right(b) <= r.size.width && top(b) <= r.size.height);
            assert!(label.fittingSize().width <= b.size.width);
            for bar in p.bars.iter().filter(|v| !v.isHidden()) { assert_eq!(overlap(b, bar.frame()), 0.); }
        }
        assert_eq!(overlap(hint.frame(), p.label.frame()), 0.);
        assert_eq!(p.bars.iter().filter(|v| !v.isHidden()).count(), if stage == "正在录音" {3} else {0});
    }

    fn advance(&mut self, mtm: MainThreadMarker, target: NSRect) -> bool {
        let screen = screens(mtm)[0];
        let s = screen.visible;
        let short = rect(s.origin.x + (s.size.width-334.)/2., top(s)-28., 334., 24.);
        let side = rect(right(s)-338., top(s)-28., 334., 24.);
        let regular = rect(short.origin.x, top(s)-73., 334., 59.);
        let smaller = rect(s.origin.x,s.origin.y,s.size.width,s.size.height-40.);
        let caret = rect(s.origin.x + s.size.width/2., top(s)-25., 0., 18.);
        let ax = |r: NSRect| {
            let mut a = core_graphics::geometry::CGRect::default();
            a.origin.x = r.origin.x;
            a.origin.y = top(screen.frame)-top(r);
            a.size.width = r.size.width;
            a.size.height = r.size.height;
            a
        };
        let generation = 30 + self.case as u64;
        let (name, hint, text, long) = match self.case {
            0 => ("unavailable",TargetHint::Unavailable,"无法自动写入，可复制结果","无法自动写入，请从面板复制或点好输入框后重试"),
            1 => ("unconfirmed",TargetHint::Unconfirmed,"位置未确认，可能写不进","未能确认输入位置，文字可能无法自动写入"),
            _ => return true,
        };
        let snap = |stage: Option<Stage>, field: Option<NSRect>, point: Option<NSRect>| Snapshot {
            generation, origin_pid: Some(std::process::id() as i32), stage,
            hint: stage.filter(|stage| *stage != Stage::Transcribing).map(|_|hint),
            focus: Some(crate::delivery::Geometry { window: Some(ax(s)), field: field.map(ax),
                caret: point.map(ax), matched: false }),
        };
        let recording = Some(Stage::Capture(CaptureStage::Recording));
        let full = snap(recording,Some(s),None);
        let show = |hud: &mut Overlay, snapshot| hud.update_with_motion(mtm,snapshot,true,||Some(3),||false);
        let begin = |hud: &Overlay| match &hud.edge {
            EdgeWarning::Visible(start) => *start,
            _ => panic!("edge interval missing"),
        };
        match self.step {
            0 => {
                self.start(generation);
                show(&mut self.hud,snap(Some(Stage::Preparing),Some(s),None));
            }
            1 => {
                self.read(target,short,"正在准备听写",text);
                self.started = Some(begin(&self.hud));
                let b = self.hud.anchor.as_ref().unwrap().bounds;
                assert_eq!(b.field,Some(s));
                assert_eq!(b.window,Some(s));
                assert!(panel_frame(&[screen],b,NSPoint::ZERO,Some(hint)).is_none());
                println!("status-overlay-focus: edge {name} first 334x24 observed");
                show(&mut self.hud,snap(recording,Some(s),Some(caret)));
            }
            2 => {
                self.read(target,side,"正在录音",text);
                assert_eq!(Some(begin(&self.hud)),self.started);
                assert_eq!(overlap(self.hud.panel.as_ref().unwrap().window.frame(),padded(caret)),0.);
                if begin(&self.hud).elapsed() < MARK_TIME { return false; }
                println!("status-overlay-focus: edge {name} recording caret clear observed");
                show(&mut self.hud,full);
            }
            3 => {
                self.hidden();
                assert!(matches!(&self.hud.edge,EdgeWarning::Ended));
                show(&mut self.hud,full);
            }
            4 => {
                self.hidden();
                println!("status-overlay-focus: edge {name} expired and stayed hidden");
                self.start(generation+10);
                show(&mut self.hud,Snapshot {generation:generation+10,..full});
            }
            5 => {
                self.read(target,short,"正在录音",text);
                self.started=Some(begin(&self.hud));
                show(&mut self.hud,Snapshot {generation:generation+10,..snap(recording,Some(smaller),None)});
            }
            6 => {
                self.read(target,short,"正在录音",text);
                assert!(self.started.unwrap().elapsed()<MARK_TIME);
                let b = self.hud.anchor.as_ref().unwrap().bounds;
                assert_eq!((b.field,b.window),(Some(smaller),Some(s)));
                assert_eq!(overlap(self.hud.panel.as_ref().unwrap().window.frame(),padded(smaller)),0.);
                assert!(matches!(&self.hud.edge,EdgeWarning::Ended));
                assert_eq!(panel_frame(&[screen],b,NSPoint::ZERO,Some(hint)),Some(short));
                show(&mut self.hud,Snapshot {generation:generation+10,..full});
            }
            7 => {
                self.hidden();
                println!("status-overlay-focus: edge {name} supplied shrink ordinary priority observed");
                self.start(generation+20);
                show(&mut self.hud,Snapshot {generation:generation+20,..snap(recording,None,None)});
            }
            8 => {
                self.read(target,regular,"正在录音",long);
                let b = self.hud.anchor.as_ref().unwrap().bounds;
                assert_eq!((b.field,b.window),(None,Some(s)));
                assert!(matches!(&self.hud.edge,EdgeWarning::Unused));
                println!("status-overlay-focus: edge {name} window only ordinary observed");
                show(&mut self.hud,Snapshot {generation:generation+20,..full});
            }
            9 => {
                self.read(target,short,"正在录音",text);
                show(&mut self.hud,Snapshot {generation:generation+20,..snap(Some(Stage::Transcribing),Some(s),None)});
            }
            10 => {
                self.hidden();
                show(&mut self.hud,Snapshot {generation:generation+20,..full});
                self.hidden();
                self.start(generation+30);
                show(&mut self.hud,Snapshot {generation:generation+30,..full});
            }
            11 => {
                self.read(target,short,"正在录音",text);
                show(&mut self.hud,Snapshot {generation:generation+30,stage:None,hint:None,..full});
                self.hidden();
                show(&mut self.hud,Snapshot {generation:generation+30,..full});
            }
            12 => {
                self.hidden();
                self.start(generation+40);
                show(&mut self.hud,Snapshot {generation:generation+40,..full});
            }
            13 => {
                self.read(target,short,"正在录音",text);
                show(&mut self.hud,Snapshot {generation:generation+41,stage:None,hint:None,..full});
                show(&mut self.hud,Snapshot {generation:generation+40,..full});
                self.hidden();
                self.start(generation+50);
                show(&mut self.hud,Snapshot {generation:generation+50,..full});
            }
            14 => {
                self.read(target,short,"正在录音",text);
                self.hud.close();
                show(&mut self.hud,Snapshot {generation:generation+51,..full});
            }
            15 => {
                self.hidden();
                assert!(self.hud.anchor.is_none());
                println!("status-overlay-focus: edge {name} stop cancel generation close clean");
                self.step=0;
                self.case+=1;
                return false;
            }
            _ => unreachable!(),
        }
        self.step+=1;
        false
    }
}

// The original editor remains first responder. Feed its actual insertion rectangle
// on every tick, including both updates after expiry. No cross-process AX claim.
#[derive(Default)]
struct LocatedTicks {
    hud: Overlay,
    start: Option<Instant>,
    caret: Option<NSRect>,
    pre: bool,
    expired: u8,
}

impl LocatedTicks {
    fn advance(&mut self, mtm: MainThreadMarker, target: NSRect, editor: &NSTextView) -> bool {
        let hud = &mut self.hud;
        if self.expired == 2 {
            assert!(!hud.marker.as_ref().unwrap().isVisible());
            assert!(!hud.panel.as_ref().unwrap().window.isVisible());
            return true;
        }
        assert_eq!(MARK_TIME, Duration::from_secs(2));
        assert_eq!(NSTextInputClient::selectedRange(editor), SELECTION);
        let mut actual = NSRange::new(usize::MAX, 0);
        let caret: NSRect = unsafe {
            objc2::msg_send![editor, firstRectForCharacterRange: SELECTION, actualRange: &mut actual as *mut NSRange]
        };
        assert_eq!(actual, SELECTION);
        assert!(caret.size.height > 0. && caret.size.width >= 0.);
        assert!((target.origin.x..=right(target)).contains(&caret.origin.x));
        assert!(caret.origin.y >= target.origin.y && top(caret) <= top(target));
        assert_eq!(*self.caret.get_or_insert(caret), caret);
        let pid = std::process::id() as i32;
        if self.start.is_none() {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication().unwrap();
            assert_eq!(app.processIdentifier(), pid);
            hud.generation = Some(13);
            hud.anchor = Some(Anchor { application: app, focus: super::Focus::External(None),
                mouse_at_start: NSEvent::mouseLocation(), last_checked: None, bounds: Bounds::default(), matched: false });
        }
        let mut r = core_graphics::geometry::CGRect::default();
        r.origin.x = caret.origin.x;
        r.origin.y = top(screens(mtm)[0].frame) - top(caret);
        r.size.width = caret.size.width;
        r.size.height = caret.size.height;
        let snapshot = Snapshot { generation: 13, origin_pid: Some(pid),
            focus: Some(crate::delivery::Geometry { matched: true, caret: Some(r), ..Default::default() }),
            stage: Some(Stage::Capture(CaptureStage::Recording)), hint: Some(TargetHint::Field) };
        let before = Instant::now();
        hud.update_with_motion(mtm, snapshot, true, || Some(3), || false);
        let marked = hud.marked_at.expect("no native mark");
        assert_eq!(*self.start.get_or_insert(marked), marked);
        assert_eq!(hud.generation, Some(13));
        let anchor = hud.anchor.as_ref().unwrap();
        assert!(anchor.matched && anchor.application.isActive());
        assert_eq!(anchor.application.processIdentifier(), pid);
        assert_eq!(anchor.bounds.caret, Some(caret));
        let panel = hud.panel.as_ref().unwrap();
        let dot = hud.marker.as_ref().unwrap();
        assert!(panel.window.isVisible() && panel.window.ignoresMouseEvents());
        assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
        assert!(dot.ignoresMouseEvents() && !dot.isKeyWindow() && !dot.isMainWindow());
        assert_eq!(overlap(panel.window.frame(), target), 0.);
        assert_eq!(panel.label.stringValue().to_string(), "正在录音");
        let label = panel.hint.as_ref().unwrap();
        assert!(!label.isHiddenOrHasHiddenAncestor() && !panel.label.isHiddenOrHasHiddenAncestor());
        assert_eq!(label.stringValue().to_string(), "已定位当前输入框，请保持光标位置");
        assert_eq!(label.accessibilityLabel().unwrap().to_string(), label.stringValue().to_string());
        let visible = dot.isVisible();
        if marked.elapsed() < MARK_TIME {
            assert!(visible);
            let d = dot.frame();
            assert_eq!(d.size, NSSize::new(10.,10.));
            assert!((d.origin.x - (caret.origin.x - 5.)).abs() <= 0.5);
            assert!((d.origin.y - (top(caret) + 3.)).abs() <= 0.5);
            if !self.pre && before > marked {
                println!("status-overlay-focus: located recording before two seconds native dot visible");
                self.pre = true;
            }
        } else if before.saturating_duration_since(marked) > MARK_TIME {
            assert!(self.pre && !visible);
            self.expired += 1;
            if self.expired == 1 {
                println!("status-overlay-focus: located recording after two seconds native dot hidden");
            } else {
                println!("status-overlay-focus: located recording next tick native dot still hidden");
                hud.close();
            }
        }
        false
    }
}
