//! Isolated, one-shot hosted capture using the Item 23 LaunchServices entry.
use super::*;
use crate::{
    audio::devices::fixture::Backend,
    controller::{AudioFixtureAsr, Controller},
    lifecycle::Phase,
    local_models::{CHATGPT, Catalog, Entry, SessionSource},
    storage::{NAMESPACE, Storage},
};
use std::{
    ffi::CStr,
    io::{self, Read},
    os::unix::net::UnixStream,
};
use voiceport_control::trace::{Event, Evidence, Journal, Outcome, StopSource, TraceId};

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
    let fixture = RefCell::new(None::<CaptureFixture>);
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
            match CaptureFixture::new(mtm, &target_app) {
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

struct CaptureFixture {
    target: Fixture,
    capture: Option<Capture>,
}

impl CaptureFixture {
    fn new(mtm: MainThreadMarker, app: &NSApplication) -> Option<Self> {
        Some(Self {
            target: Fixture::new(mtm, app)?,
            capture: None,
        })
    }

    fn advance(&mut self, mtm: MainThreadMarker, app: &NSApplication) -> Option<i32> {
        if !self.target.requested_key && app.isActive() {
            self.target.target.makeKeyWindow();
            self.target.requested_key = true;
        }
        let focus = self.target.focus(app);
        if let Some(capture) = &mut self.capture {
            assert!(focus.is_positive());
            if capture.advance(mtm) {
                println!("item487 combined native and synthetic assertions passed");
                return Some(0);
            }
        } else if focus.is_positive() {
            println!("item487 native_focus_baseline=true");
            self.capture = Some(Capture::new());
        } else if self.target.starting.elapsed() >= BASELINE_TIMEOUT {
            return Some(UNAVAILABLE);
        }
        None
    }

    fn close(mut self) {
        if let Some(capture) = self.capture.take() {
            capture.close();
        }
        self.target.close();
    }
}

#[derive(Clone, Copy)]
enum Step {
    WaitForPcm,
    Withdraw,
    Inject,
    Stop,
    Seal,
}

struct Capture {
    controller: Controller,
    backend: Backend,
    asr: AudioFixtureAsr,
    overlay: Overlay,
    journal: Journal,
    attempt: TraceId,
    generation: u64,
    step: Step,
    root: tempfile::TempDir,
}

impl Capture {
    fn new() -> Self {
        assert_eq!(
            std::env::var("VOICEPORT_DIAGNOSTICS_PATH").as_deref(),
            Ok("disabled")
        );
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().canonicalize().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.join("control.sock");
        let backend = Backend::new(Storage::at(directory.join(NAMESPACE)));
        backend.set_default(2);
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
        let asr = controller.install_audio_fixture(backend.clone());
        controller.set_audio_capture_socket(&socket);
        controller.start_from_shortcut(None);
        let generation = controller.state.generation();
        let attempt = controller.trace_id(generation).unwrap();
        Self {
            controller,
            backend,
            asr,
            overlay: Overlay::default(),
            journal: Journal::for_socket(&socket),
            attempt,
            generation,
            step: Step::WaitForPcm,
            root,
        }
    }

    fn advance(&mut self, mtm: MainThreadMarker) -> bool {
        let controller = &mut self.controller;
        controller.poll();
        assert_eq!(controller.state.generation(), self.generation);
        match self.step {
            Step::WaitForPcm => {
                if controller.state.phase != Phase::Recording
                    || controller.capture_level().is_none()
                {
                    return false;
                }
                let mut snapshot = controller.overlay_snapshot();
                assert!(matches!(snapshot.stage, Some(Stage::Capture(_))));
                assert_eq!(snapshot.generation, self.generation);
                assert!(controller.capture_level().is_some_and(|level| level < 4));
                // The only target is the already verified, synthetic editor in this app.
                snapshot.origin_pid = Some(std::process::id() as i32);
                assert_eq!(
                    self.overlay
                        .update(mtm, snapshot, true, || controller.capture_level()),
                    None
                );
                self.step = Step::Withdraw;
            }
            Step::Withdraw => {
                let panel = self.overlay.panel.as_ref().unwrap();
                assert!(panel.window.isVisible());
                assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
                println!("item487 native_panel_visible=true");
                let reason = self
                    .overlay
                    .update(mtm, controller.overlay_snapshot(), false, || None);
                assert_eq!(reason, Some(OverlayHideReason::Disabled));
                controller.trace_overlay_hidden(reason.unwrap());
                self.step = Step::Inject;
            }
            Step::Inject => {
                assert!(!self.overlay.panel.as_ref().unwrap().window.isVisible());
                println!("item487 native_panel_withdrawn=true");
                let rows = self.journal.query(self.attempt).unwrap().events;
                assert!(rows.iter().all(|row| row.generation == self.generation));
                assert!(rows.iter().any(|row| matches!(
                    row.evidence,
                    Evidence::Operation(Event::OverlayHidden {
                        reason: OverlayHideReason::Disabled,
                        recording: true
                    })
                )));
                assert!(rows.iter().all(|row| !matches!(
                    row.evidence,
                    Evidence::Operation(Event::StopRequested { .. })
                )));
                assert_eq!(controller.state.phase, Phase::Recording);
                assert!(controller.capture_level().is_some_and(|level| level < 4));
                for _ in 0..4 {
                    self.backend.deliver_pcm(16_000.0, 960, 0.8);
                }
                assert_eq!(controller.capture_level(), Some(4));
                println!("item487 fresh_pcm_after_withdrawal=true stop_before_pcm=false");
                self.step = Step::Stop;
            }
            Step::Stop => {
                assert_eq!(controller.state.phase, Phase::Recording);
                controller.toggle();
                self.step = Step::Seal;
            }
            Step::Seal => {
                self.asr.complete(self.generation);
                if controller.state.phase != Phase::Ready || controller.audio_input_busy() {
                    return false;
                }
                let report = self.journal.query(self.attempt).unwrap();
                let rows = &report.events;
                assert!(rows.iter().all(|row| row.attempt == self.attempt && row.generation == self.generation));
                let locate = |predicate: fn(Evidence) -> bool| {
                    rows.iter().position(|row| predicate(row.evidence)).unwrap()
                };
                let start = locate(|e| matches!(e, Evidence::Operation(Event::CaptureStarted)));
                let hide = locate(|e| {
                    matches!(
                        e,
                        Evidence::Operation(Event::OverlayHidden {
                            recording: true,
                            ..
                        })
                    )
                });
                let stop = locate(|e| {
                    matches!(
                        e,
                        Evidence::Operation(Event::StopRequested {
                            source: StopSource::UiToggle
                        })
                    )
                });
                let seal = locate(|e| match e {
                    Evidence::Operation(Event::CaptureSealed {
                        outcome: Outcome::Completed,
                        summary: Some(summary),
                        first_frame_ms: Some(_),
                    }) => summary.observed_frames.is_some_and(|frames| frames > 0),
                    _ => false,
                });
                assert!(start < hide && hide < stop && stop < seal);
                println!("item487 same_attempt=true stop_source=ui_toggle sealed_pcm=true");
                return true;
            }
        }
        false
    }

    fn close(mut self) {
        self.overlay.close();
        self.controller.cancel();
        drop(self.controller);
        self.root.close().unwrap();
    }
}
