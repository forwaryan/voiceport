//! Native Rust macOS application components.
#[cfg(target_os = "macos")]
mod acceptance;
#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod app_update;
#[cfg(target_os = "macos")]
mod cloud_models;
#[cfg(target_os = "macos")]
mod controller;
#[cfg(target_os = "macos")]
mod dictation_app_rules;
#[cfg(target_os = "macos")]
mod dictation_correction;
#[cfg(target_os = "macos")]
mod dictation_dictionary;
#[cfg(target_os = "macos")]
mod dictation_output;
#[cfg(target_os = "macos")]
mod dictation_workflows;
#[cfg(target_os = "macos")]
mod dictionary_exchange;
#[cfg(target_os = "macos")]
mod failed_recording_playback;
#[cfg(target_os = "macos")]
mod fallback;
#[cfg(target_os = "macos")]
mod file_acl;
#[cfg(target_os = "macos")]
mod file_transcript;
#[cfg(target_os = "macos")]
mod text_processing;
#[cfg(target_os = "macos")]
pub use file_transcript::FileTranscript;
#[cfg(target_os = "macos")]
mod file_transcription;
#[cfg(target_os = "macos")]
pub use file_transcription::export as file_export;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use file_transcription::{transcribe_local_batch, transcribe_local_file};
#[cfg(target_os = "macos")]
mod hotkey;
#[cfg(target_os = "macos")]
mod input_target;
#[cfg(target_os = "macos")]
mod keyboard_delivery_timer;
pub mod lifecycle;
pub mod local_audio;
pub mod local_models;
#[cfg(target_os = "macos")]
mod local_runtime;
#[cfg(target_os = "macos")]
pub mod model_library;
#[cfg(target_os = "macos")]
mod plugin_credentials;
#[cfg(target_os = "macos")]
mod plugin_process;
#[cfg(target_os = "macos")]
mod plugin_runtime;
#[cfg(target_os = "macos")]
pub mod plugins;
#[cfg(target_os = "macos")]
mod proxy;
#[cfg(target_os = "macos")]
mod selection_rewrite;
#[cfg(target_os = "macos")]
mod shortcut;
#[cfg(target_os = "macos")]
mod shortcut_recorder;
#[cfg(target_os = "macos")]
mod source_probe;
#[cfg(target_os = "macos")]
mod source_service;
#[cfg(target_os = "macos")]
mod source_tests;
#[cfg(target_os = "macos")]
mod status_icon;
#[cfg(target_os = "macos")]
mod status_overlay;
#[cfg(target_os = "macos")]
mod writeback;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use app::first_run_field_fixture;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use app::isolated_shortcut_regression;
#[cfg(target_os = "macos")]
pub use app::run;
#[cfg(all(target_os = "macos", debug_assertions))]
#[doc(hidden)]
pub use app::{
    isolated_audio_start_regression, isolated_control_regression, isolated_copy_current_regression,
    isolated_dictionary_exchange_regression, isolated_file_transcription_regression,
    isolated_history_restart_regression, isolated_performance_baseline,
    isolated_space_stop_regression, isolated_update_regression, isolated_writeback_regression,
};
#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub mod delivery;
#[cfg(target_os = "macos")]
pub mod storage;
