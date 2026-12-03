//! Windowless acceptance uses the normal AppKit timer and Carbon/Controller lane.
#[cfg(target_arch = "aarch64")]
use super::*;

#[cfg(target_arch = "aarch64")]
pub(super) fn run(run_id: &str) -> Result<(), String> {
    use crate::{
        acceptance::Configuration,
        audio::Recorder,
        local_models::{Catalog, WHISPER, local_entry},
        shortcut::{Shortcut, ShortcutMode},
    };
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    use voiceport_control::transport::{Server, acceptance_path};

    if std::env::vars_os().any(|(name, _)| {
        let name = name.as_encoded_bytes();
        name.starts_with(b"DYLD_") || name == b"LD_LIBRARY_PATH"
    }) {
        return Err(
            "Dynamic-loader environment overrides are incompatible with acceptance.".into(),
        );
    }
    let config = Configuration::load(run_id)?.select()?;
    if NSBundle::mainBundle().bundleIdentifier().as_deref()
        != Some(ns_string!("io.github.forwaryan.voiceport"))
    {
        return Err("Expected the ordinary VoicePort bundle identity.".into());
    }
    if Recorder::microphone_permission_status() != "authorized" || !Delivery::trusted() {
        return Err("Existing microphone and Accessibility grants are required.".into());
    }
    if Delivery::secure_input() {
        return Err("Secure Input is enabled.".into());
    }
    let server =
        Server::bind_acceptance(&acceptance_path(), config.run_id()).map_err(|response| {
            response
                .error
                .map_or_else(|| "Control setup failed.".into(), |e| e.message)
        })?;
    let run_root = config
        .reserve_run()
        .map_err(|e| format!("Cannot reserve a new acceptance run: {e}"))?;
    let stage = tempfile::Builder::new()
        .prefix("assets-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(run_root)
        .map_err(|e| format!("Cannot stage acceptance assets: {e}"))?;
    let model =
        crate::local_runtime::acceptance_whisper(&config.root.join("speech-models"), stage.path())?;

    let mtm = MainThreadMarker::new().expect("VoicePort starts on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm);
    let mut controller = Controller::new();
    controller.acceptance = Some(&config.preferences);
    controller.source_id = WHISPER.into();
    controller.catalog = Catalog {
        entries: vec![local_entry(WHISPER, model)],
    };
    controller.language = "en".into();
    controller.automatic = true;
    controller.microphone_uid = Some(config.preferences.microphone_uid.clone());
    controller.set_recent_dictations_enabled(false);
    *delegate.ivars().controller.borrow_mut() = Some(controller);
    delegate.ivars().shortcut_mode.set(ShortcutMode::Toggle);
    delegate.ivars().shortcut_binding.set(Shortcut::DEFAULT);
    delegate.install_hotkey(Shortcut::DEFAULT)?;
    *delegate.ivars().acceptance_stage.borrow_mut() = Some(stage);
    delegate.ivars().control.borrow_mut().server = Some(server);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    delegate.install_timer();
    app.run();
    if let Some(timer) = delegate.ivars().timer.get() {
        timer.invalidate();
    }
    Ok(())
}

#[cfg(not(target_arch = "aarch64"))]
pub(super) fn run(_run_id: &str) -> Result<(), String> {
    Err("Acceptance requires the arm64 macOS product.".into())
}
