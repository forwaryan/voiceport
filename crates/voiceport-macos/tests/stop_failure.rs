//! Native failure regression on the OS main thread, without capture or permissions.
//! Include the production modules so their cfg(test) fixtures can reach private
//! state; all Stop/poll, native writer and storage methods remain the real ones.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/acceptance.rs"]
mod acceptance;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/audio.rs"]
mod audio;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/controller.rs"]
mod controller;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/dictation_app_rules.rs"]
mod dictation_app_rules;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/dictation_dictionary.rs"]
mod dictation_dictionary;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/dictation_output.rs"]
mod dictation_output;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/dictation_workflows.rs"]
mod dictation_workflows;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/failed_recording_playback.rs"]
mod failed_recording_playback;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/file_acl.rs"]
mod file_acl;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)] // Its libtest-only imports are inert in this harness.
#[path = "../src/file_transcript.rs"]
mod file_transcript;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/hotkey.rs"]
mod hotkey;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/input_target.rs"]
mod input_target;
#[cfg(target_os = "macos")]
#[path = "../src/keyboard_delivery_timer.rs"]
mod keyboard_delivery_timer;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/local_audio.rs"]
mod local_audio;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/local_models.rs"]
mod local_models;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/writeback.rs"]
mod writeback;
#[cfg(target_os = "macos")]
use file_transcript::FileTranscript;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/local_runtime.rs"]
mod local_runtime;
// Use the source directory as the module root so each plugin module's nested
// test file resolves normally, rather than resolving both as src/tests.rs.
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src"]
mod plugin_dependencies {
    pub(crate) mod delivery;
    pub(crate) mod fallback;
    pub(crate) mod file_transcription;
    pub(crate) mod model_library;
    pub(crate) mod plugin_credentials;
    pub(crate) mod plugin_process;
    pub(crate) mod plugin_runtime;
    pub(crate) mod source_probe;
    pub(crate) mod source_tests;
    pub(crate) mod text_processing;
}
#[cfg(target_os = "macos")]
use plugin_dependencies::{
    delivery, fallback, file_transcription, model_library, plugin_credentials, plugin_process,
    plugin_runtime, source_probe, source_tests, text_processing,
};
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/app/material.rs"]
mod material;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)] // Its libtest-only imports are inert in this harness.
#[path = "../src/proxy.rs"]
mod proxy;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/shortcut.rs"]
mod shortcut;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/status_overlay.rs"]
mod status_overlay;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/app/status_overlay.rs"]
mod status_overlay_panel;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/storage.rs"]
mod storage;
#[cfg(target_os = "macos")]
use voiceport_macos::{lifecycle, plugins};

#[cfg(target_os = "macos")]
fn main() {
    let main_thread = objc2::MainThreadMarker::new()
        .expect("stop_failure must execute on the actual OS main thread");
    println!("stop_failure: os_main_thread=true");
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|flag| flag == "--status-overlay-focus")
    {
        let [_, consent, boot_id, session_id] = args.as_slice() else {
            eprintln!(
                "status-overlay-focus: refused before AppKit (isolated VM authorization required)"
            );
            std::process::exit(78);
        };
        if consent != "--authorized-isolated-vm" {
            eprintln!(
                "status-overlay-focus: refused before AppKit (isolated VM authorization required)"
            );
            std::process::exit(78);
        }
        objc2::rc::autoreleasepool(|_| {
            status_overlay_panel::fixture::run(main_thread, boot_id, session_id)
        });
    }
    let cases: Vec<&str> = match args.as_slice() {
        [] => vec![
            "zero",
            "stop-first",
            "poll-first",
            "retry",
            "cancel",
            "local-stop-failure",
            "cli-session",
            "acceptance-draft",
            "acceptance-other-window",
            "acceptance-window-changed",
            "orca-xterm-shortcut",
            "orca-input-routes",
            "orca-guarded-draft",
            "orca-long-dictation",
            "shortcut-terminal-hint",
            "acceptance-start-stop",
            "gui-delivery",
            "final-delivery-fast",
            "keyboard-timer-input-activity",
        ],
        [flag, case] if flag == "--case" => vec![case],
        _ => panic!("expected no arguments or --case followed by a fixture name"),
    };
    for case in cases {
        objc2::rc::autoreleasepool(|_| {
            controller::stop_failure_regression::run(
                case,
                main_thread,
                |c, presented| {
                    let mut overlay = status_overlay_panel::Overlay::default();
                    overlay.fixture_assume_presented(presented);
                    overlay.refresh(main_thread, c, true);
                    overlay.refresh(main_thread, c, true);
                },
                |observation, text| {
                    #[cfg(debug_assertions)]
                    voiceport_macos::isolated_writeback_regression(main_thread, observation, text);
                    #[cfg(not(debug_assertions))]
                    let _ = (observation, text);
                },
            );
            if case == "gui-delivery" {
                status_overlay_panel::fixture::verify_read_only_refresh();
            }
        });
    }
    println!("stop_failure: all selected cases passed; 0 failed");
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("stop_failure: macOS-only native regression; not exercised on this platform");
}
