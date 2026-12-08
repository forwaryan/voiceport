use super::*;
use block2::RcBlock;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use std::{path::PathBuf, ptr::NonNull, time::{Duration, Instant}};

const ID: &str = "org.voiceport.menu-daily-r2-ci";
const SAMPLE: &str = "Synthetic capture result";

fn require(value: bool, stage: &str) {
    if !value {
        eprintln!("unavailable {stage}");
        std::process::exit(78);
    }
}

pub(super) fn attest(expected: &std::path::Path) {
    let exe = expected.canonicalize().ok();
    let bundle = NSBundle::mainBundle();
    let declared = bundle.executablePath().map(|value| PathBuf::from(value.to_string()));
    require(bundle.bundleIdentifier().is_some_and(|value| value.to_string() == ID), "candidate_bundle_self");
    require(exe.is_some() && declared.and_then(|p| p.canonicalize().ok()) == exe
            && std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()) == exe
            && test_build::active(), "candidate_executable_self");
    eprintln!("stage candidate_attested");
}

pub(super) fn run(path: PathBuf, expected: PathBuf) -> ! {
    std::panic::set_hook(Box::new(|info| {
        let line = info.location().map_or(0, |location| location.line());
        eprintln!("stage candidate_panic_line={line}");
    }));
    eprintln!("stage candidate_entry");
    require(std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"), "candidate_runner");
    attest(&expected);
    require(path.is_dir() && path.join("target.key").is_file() && !path.join("done").exists(), "candidate_supervised_state");
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    require(app.activationPolicy() == NSApplicationActivationPolicy::Accessory
        || app.setActivationPolicy(NSApplicationActivationPolicy::Accessory), "candidate_accessory");
    eprintln!("stage candidate_accessory");
    let d = Delegate::new(mtm);
    let storage = crate::storage::Storage::at(path.join("isolated-audio"));
    let mut c = Controller::new();
    c.automatic = true;
    let asr = c.install_audio_fixture(crate::audio::devices::fixture::Backend::new(storage));
    d.ivars().controller.replace(Some(c));
    d.ivars().audio_fixture_stroke.set(Some(None));
    eprintln!("stage candidate_audio_fixture");
    let board = NSPasteboard::pasteboardWithUniqueName();
    let private_board = board.clone();
    assert!(d.ivars().latest_output_fixture.set(latest_output::Fixture {
        copy: Box::new(move |text| Delivery::copy_to_fixture_pasteboard(text, &private_board)),
        capture: Box::new(|_, _| Err("repaste disabled in hosted fixture".into())),
    }).is_ok());
    eprintln!("stage candidate_private_copy");
    d.build_menu();
    eprintln!("stage candidate_status_item");
    let start = Instant::now();
    let previous = RefCell::new(String::new());
    let tick = RcBlock::new(move |timer: NonNull<NSTimer>| {
        if path.join("done").exists() || start.elapsed() > Duration::from_secs(75) {
            unsafe { timer.as_ref() }.invalidate();
            d.close_quick_panel();
            if let Some(window) = d.ivars().window.get() { window.orderOut(None); }
            if let Some(status) = d.ivars().status.get() { NSStatusBar::systemStatusBar().removeStatusItem(status); }
            board.clearContents();
            if path.join("done").exists() {
                eprintln!("stage candidate_cleaned");
                std::process::exit(0);
            }
            require(false, "candidate_watchdog");
        }
        d.poll_quick_dictation();
        let mut state = serde_json::Value::Null;
        d.with_controller(|c| {
            d.poll_dictation(c);
            if c.state.phase == Phase::Transcribing { asr.complete(c.state.generation()); }
            d.refresh_quick_panel(c, false);
            state = serde_json::json!({
                "pid": std::process::id(), "trusted": c.accessibility_trusted(), "phase": format!("{:?}",c.state.phase),
                "generation": c.state.generation(), "sample_retained": c.transcript == SAMPLE,
                "receipt": c.gui_dictation_receipt(),
            });
        });
        state["copy"] = serde_json::json!(board.stringForType(unsafe { NSPasteboardTypeString }).is_some_and(|t| t.to_string() == SAMPLE));
        state["frontmost"] = serde_json::json!(NSWorkspace::sharedWorkspace().frontmostApplication().is_some_and(|a| a.processIdentifier() == std::process::id() as i32));
        state["workbench"] = serde_json::json!(d.ivars().window.get().is_some_and(|w| w.isVisible() && w.isKeyWindow()));
        let state = state.to_string();
        if state != *previous.borrow() {
            std::fs::write(path.join("state.next"), &state).unwrap();
            std::fs::rename(path.join("state.next"), path.join("state.json")).unwrap();
            if previous.borrow().is_empty() { eprintln!("stage candidate_ready"); }
            previous.replace(state);
        }
    });
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, true, &tick) };
    app.run();
    std::process::exit(78);
}
