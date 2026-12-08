use super::*;
use block2::RcBlock;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use std::{path::PathBuf, ptr::NonNull, time::{Duration, Instant}};

const ID: &str = "org.voiceport.menu-daily-ci";
const SAMPLE: &str = "Synthetic capture result";

pub(super) fn run(path: PathBuf) -> ! {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    assert_eq!(NSBundle::mainBundle().bundleIdentifier().unwrap().to_string(), ID);
    assert!(test_build::active());
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    assert!(app.setActivationPolicy(NSApplicationActivationPolicy::Accessory));
    let d = Delegate::new(mtm);
    let storage = crate::storage::Storage::at(path.join("isolated-audio"));
    let mut c = Controller::new();
    c.automatic = true;
    let asr = c.install_audio_fixture(crate::audio::devices::fixture::Backend::new(storage));
    d.ivars().controller.replace(Some(c));
    d.ivars().audio_fixture_stroke.set(Some(None));
    let board = NSPasteboard::pasteboardWithUniqueName();
    let private_board = board.clone();
    assert!(d.ivars().latest_output_fixture.set(latest_output::Fixture {
        copy: Box::new(move |text| Delivery::copy_to_fixture_pasteboard(text, &private_board)),
        capture: Box::new(|_, _| Err("repaste disabled in hosted fixture".into())),
    }).is_ok());
    d.build_menu();
    let start = Instant::now();
    let previous = RefCell::new(String::new());
    let tick = RcBlock::new(move |timer: NonNull<NSTimer>| {
        if path.join("done").exists() || start.elapsed() > Duration::from_secs(75) {
            unsafe { timer.as_ref() }.invalidate();
            d.close_quick_panel();
            if let Some(window) = d.ivars().window.get() { window.orderOut(None); }
            if let Some(status) = d.ivars().status.get() { NSStatusBar::systemStatusBar().removeStatusItem(status); }
            board.clearContents();
            std::process::exit(if path.join("done").exists() { 0 } else { 78 });
        }
        d.poll_quick_dictation();
        let mut state = serde_json::Value::Null;
        d.with_controller(|c| {
            d.poll_dictation(c);
            if c.state.phase == Phase::Transcribing { asr.complete(c.state.generation()); }
            d.refresh_quick_panel(c, false);
            state = serde_json::json!({
                "pid": std::process::id(), "trusted": Delivery::trusted(), "phase": format!("{:?}",c.state.phase),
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
            previous.replace(state);
        }
    });
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, true, &tick) };
    app.run();
    std::process::exit(78);
}
