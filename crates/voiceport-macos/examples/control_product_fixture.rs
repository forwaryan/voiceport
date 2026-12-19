#[cfg(all(target_os = "macos", debug_assertions))]
mod alert_probe {
    use std::sync::atomic::{AtomicU32, Ordering};

    static PLAYS: AtomicU32 = AtomicU32::new(0);

    pub fn plays() -> u32 {
        PLAYS.load(Ordering::Relaxed)
    }

    // Resolve the exact native symbol from the signed test executable itself.
    // The production App does not link this probe and no sound is emitted here.
    #[unsafe(no_mangle)]
    pub extern "C" fn AudioServicesPlayAlertSoundWithCompletion(
        id: u32,
        completion: Option<&block2::DynBlock<dyn Fn()>>,
    ) {
        assert!(objc2::MainThreadMarker::new().is_some());
        assert_eq!(id, 0x1000); // kSystemSoundID_UserPreferredAlert in AudioServices.h
        assert!(completion.is_none());
        PLAYS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(all(target_os = "macos", debug_assertions))]
fn main() {
    let _diagnostics = if std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH").is_none() {
        let directory = tempfile::Builder::new()
            .prefix("vp-fixture-diagnostics-")
            .tempdir_in("/private/tmp")
            .unwrap();
        unsafe {
            std::env::set_var("VOICEPORT_DIAGNOSTICS_PATH", directory.path());
        }
        Some(directory)
    } else {
        None
    };
    let mut args = std::env::args_os().skip(1);
    let cli =
        std::path::PathBuf::from(args.next().expect("absolute path to a built voiceport CLI"));
    assert!(cli.is_absolute());
    let mtm = objc2::MainThreadMarker::new().unwrap();
    match args.next().as_deref() {
        None => voiceport_macos::isolated_control_regression(mtm, &cli),
        Some(mode) if mode == "--updates" => {
            assert!(args.next().is_none());
            voiceport_macos::isolated_update_regression(mtm, &cli);
        }
        Some(mode) if mode == "--history-restart" => {
            let phase = args.next();
            assert!(args.next().is_none());
            voiceport_macos::isolated_history_restart_regression(
                mtm,
                &cli,
                phase.as_deref().map(|phase| phase.to_str().unwrap()),
            );
        }
        Some(mode) if mode == "--dictionary" => {
            assert!(args.next().is_none());
            voiceport_macos::isolated_dictionary_exchange_regression(mtm, &cli);
        }
        Some(mode) if mode == "--audio-start" => {
            assert!(args.next().is_none());
            voiceport_macos::isolated_audio_start_regression(
                mtm,
                &cli,
                None,
                alert_probe::AudioServicesPlayAlertSoundWithCompletion as *const (),
                alert_probe::plays,
            );
        }
        Some(mode) if mode == "--audio-start-quit-child" => {
            let root = std::path::PathBuf::from(args.next().expect("parent fixture directory"));
            assert!(root.is_absolute() && args.next().is_none());
            voiceport_macos::isolated_audio_start_regression(
                mtm,
                &cli,
                Some(&root),
                alert_probe::AudioServicesPlayAlertSoundWithCompletion as *const (),
                alert_probe::plays,
            );
        }
        _ => panic!("unknown fixture mode"),
    }
}

#[cfg(not(all(target_os = "macos", debug_assertions)))]
fn main() {
    eprintln!("This fixture requires a debug build on macOS.");
    std::process::exit(1);
}
