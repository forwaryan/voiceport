//! Native AppKit shell. Diagnostic paths precede controller and device creation.
use crate::{
    controller::Controller, delivery::Delivery, keyboard_delivery_timer::KeyboardDeliveryTimer,
    lifecycle::Phase,
};
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSBundle, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer, NSUserDefaults, ns_string,
};
use std::cell::{Cell, OnceCell, RefCell};
use voiceport_core::test_build;
mod acceptance;
mod control;
#[cfg(debug_assertions)]
pub use control::{
    isolated_audio_start_regression, isolated_control_regression,
    isolated_dictionary_exchange_regression, isolated_history_restart_regression,
    isolated_performance_baseline, isolated_update_regression,
};
mod control_probes;
mod copy_current;
#[cfg(debug_assertions)]
pub use copy_current::isolated_copy_current_regression;
mod diagnostics;
mod dictation_correction;
mod dictation_page;
mod dictation_workflows;
mod failed_retry;
mod fallback;
mod file_transcription;
mod interrupted_dictation;
#[cfg(debug_assertions)]
pub use file_transcription::isolated_file_transcription_regression;
mod first_run;
mod hotkey_start;
mod latest_output;
mod manual_copy;
mod material;
mod menu_surface;
#[doc(hidden)]
pub use first_run::first_run_field_fixture;
mod microphone;
mod model_manager;
mod picker;
mod preferences;
mod quick_panel;
mod recent_dictations;
mod recent_hotkey;
mod recording_ready_cue;
mod selection;
mod shortcut_editor;
mod source_manager;
mod source_page;
mod source_probes;
mod space_stop;
mod status_overlay;
mod update_ui;
mod workbench;

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn isolated_space_stop_regression(mtm: MainThreadMarker) {
    space_stop::isolated_regression(mtm);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn isolated_writeback_regression(
    mtm: MainThreadMarker,
    observation: voiceport_control::trace::DeliveryObservation,
    text: &str,
) {
    use voiceport_control::{GuiDictationReceipt, TranscriptionState};
    let app = NSApplication::sharedApplication(mtm);
    let policy = app.activationPolicy();
    if policy != NSApplicationActivationPolicy::Prohibited {
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    }
    assert!(!app.isActive() && app.keyWindow().is_none());
    let d = Delegate::new(mtm);
    let window = d.prepare_workbench(Some(workbench::Page::Result));
    let page = d.ivars().dictation_result.get().unwrap();
    let receipt = GuiDictationReceipt {
        session: 1,
        generation: 1,
        automatic: true,
        transcription: TranscriptionState::Completed,
        delivery: observation.receipt,
        method: Some("terminal".into()),
        failure_stage: Some("orcaDraft".into()),
        block_reason: None,
    };
    let result = dictation_page::ResultDetails {
        receipt: &receipt,
        progress: observation.progress,
        diagnostics: None,
        source: None,
        target: None,
    };
    let expected = "已确认 未知 · 已提交但无法确认 未知 · 尚未提交 未知（UTF-16 单元）";
    page.refresh(dictation_page::Snapshot {
        original: text,
        ..workbench::snapshot(result, None)
    });
    let guidance = page.guidance.stringValue().to_string();
    assert!(guidance.contains(expected) && !guidance.contains(text));
    assert_eq!(page.copy.title().to_string(), "复制全文");
    assert_eq!(page.copy(|body| body == text), Some((1, text.to_owned())));
    assert_eq!(page.guidance.stringValue().to_string(), guidance);
    quick_panel::verify_writeback(&d, &receipt, observation.progress, expected, text);
    quick_panel::verify_supplement(&d, page);
    assert!(!window.isVisible() && !app.isActive());
    window.close();
    if app.activationPolicy() != policy {
        app.setActivationPolicy(policy);
    }
    println!("guarded draft lost-reply: both offscreen prompts retained unknown counts");
}

#[doc(hidden)]
pub fn isolated_shortcut_regression(mtm: MainThreadMarker) {
    hotkey_start::isolated_event_regression(mtm);
    #[cfg(debug_assertions)]
    {
        space_stop::isolated_regression(mtm);
        workbench::isolated_regression(mtm);
        failed_retry::isolated_regression(mtm);
        diagnostics::isolated_regression(mtm);
        source_page::fixture::native(mtm);
        microphone::fixture::native(mtm);
        dictation_workflows::isolated_dictionary_preview(mtm);
        menu_surface::isolated_recovery_regression(mtm);
        quick_panel::fixture::verify_preferences_shortcut(mtm);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusAppearance {
    Ready,
    Recording,
    Working,
    Attention,
}
#[derive(Default)]
struct Ivars {
    controller: RefCell<Option<Controller>>,
    control: RefCell<control::Control>,
    status: OnceCell<Retained<NSStatusItem>>,
    quick_panel: OnceCell<quick_panel::QuickPanel>,
    selection: RefCell<Option<selection::Panel>>,
    first_run: OnceCell<first_run::Panel>,
    context_menu: OnceCell<Retained<NSMenu>>,
    context_menu_visible: Cell<bool>,
    menu_snapshot: RefCell<Option<menu_surface::Snapshot>>,
    menu_device: RefCell<menu_surface::DeviceRefresh>,
    menu_toggle: OnceCell<Retained<NSMenuItem>>,
    menu_without_history: OnceCell<Retained<NSMenuItem>>,
    menu_state: OnceCell<Retained<NSMenuItem>>,
    menu_recovery: RefCell<Option<(menu_surface::Recovery, Retained<NSMenuItem>)>>,
    menu_shortcut: OnceCell<Retained<NSMenuItem>>,
    menu_copy: OnceCell<Retained<NSMenuItem>>,
    menu_output_notice: OnceCell<Retained<NSMenuItem>>,
    overlay: RefCell<status_overlay::Overlay>,
    overlay_menu: OnceCell<Retained<NSMenuItem>>,
    overlay_preview_menu: OnceCell<Retained<NSMenuItem>>,
    overlay_preview_generation: Cell<Option<u64>>,
    update: RefCell<update_ui::UpdateUi>,
    update_item: OnceCell<Retained<NSMenuItem>>,
    update_install_item: OnceCell<Retained<NSMenuItem>>,
    update_commit: RefCell<Option<std::process::ChildStdin>>,
    acceptance_stage: RefCell<Option<tempfile::TempDir>>,
    status_appearance: Cell<Option<StatusAppearance>>,
    workbench: OnceCell<Retained<workbench::Workbench>>,
    dictation_result: OnceCell<dictation_page::Page>,
    file_page: OnceCell<file_transcription::Page>,
    history_page: OnceCell<Retained<recent_dictations::workbench::HistoryPage>>,
    overview_page: OnceCell<Retained<recent_dictations::overview::Page>>,
    source_page: OnceCell<Retained<source_page::Page>>,
    diagnostics_page: OnceCell<Retained<diagnostics::Page>>,
    window: OnceCell<Retained<NSWindow>>,
    show_window_on_launch: Cell<bool>,
    show_models_on_launch: Cell<bool>,
    text_processing_settings: OnceCell<Retained<NSButton>>,
    dictionary_settings: OnceCell<Retained<NSButton>>,
    preset_settings: OnceCell<Retained<NSButton>>,
    app_rules_settings: OnceCell<Retained<NSButton>>,
    workflow_dialog: Cell<bool>,
    #[cfg(debug_assertions)]
    dictionary_fixture_defaults: OnceCell<Retained<NSUserDefaults>>,
    automatic: OnceCell<Retained<NSSwitch>>,
    recording_ready_cue_switch: OnceCell<Retained<NSSwitch>>,
    #[cfg(debug_assertions)]
    recording_ready_cue_fixture: OnceCell<recording_ready_cue::Fixture>,
    language: OnceCell<Retained<NSPopUpButton>>,
    language_feedback: OnceCell<Retained<NSTextField>>,
    legacy_language_invalid: Cell<bool>,
    source_current: OnceCell<Retained<NSTextField>>,
    fallback_panel: OnceCell<fallback::Panel>,
    preference_source_labels: RefCell<source_page::SourceLabels>,
    open_sources: OnceCell<Retained<NSButton>>,
    manage_models: OnceCell<Retained<NSButton>>,
    managing_models: Cell<bool>,
    model_manager: RefCell<Option<Retained<model_manager::Manager>>>,
    microphone_panel: OnceCell<Retained<microphone::Panel>>,
    managing_sources: Cell<bool>,
    source_manager: RefCell<Option<Retained<source_manager::Manager>>>,
    source_probe_panel: RefCell<Option<Retained<source_probes::Panel>>>,
    shortcut: OnceCell<Retained<NSPopUpButton>>,
    recent_panel: RefCell<Option<std::rc::Rc<recent_hotkey::Panel>>>,
    mute_shortcut: RefCell<copy_current::Binding>,
    mute_shortcut_control: OnceCell<Retained<NSPopUpButton>>,
    mute_shortcut_feedback: OnceCell<Retained<NSTextField>>,
    mute_listener: RefCell<Option<space_stop::hold_mute::Registration>>,
    recent_shortcut: RefCell<copy_current::Binding>,
    recent_shortcut_control: OnceCell<Retained<NSPopUpButton>>,
    recent_shortcut_feedback: OnceCell<Retained<NSTextField>>,
    copy_current: RefCell<copy_current::Binding>,
    copy_current_control: OnceCell<Retained<NSPopUpButton>>,
    copy_current_feedback: OnceCell<Retained<NSTextField>>,
    shortcut_mode_control: OnceCell<Retained<NSPopUpButton>>,
    settings_input_slots: OnceCell<preferences::InputSlots>,
    shortcut_feedback: OnceCell<Retained<NSTextField>>,
    shortcut_notice: RefCell<Option<String>>,
    timer: OnceCell<Retained<NSTimer>>,
    keyboard_delivery_timer: KeyboardDeliveryTimer,
    quitting: Cell<bool>,
    cli_quit_at: Cell<Option<std::time::Instant>>,
    shutdown_started: Cell<bool>,
    shortcut_binding: Cell<crate::shortcut::Shortcut>,
    editing_shortcut: Cell<bool>,
    hotkey: RefCell<Option<crate::hotkey::GlobalHotKey>>,
    space_stop: RefCell<Option<space_stop::Registration>>,
    repaste_hotkey: RefCell<Option<crate::hotkey::GlobalHotKey>>,
    #[cfg(debug_assertions)]
    latest_output_fixture: OnceCell<latest_output::Fixture>,
    hotkey_rx: RefCell<Option<std::sync::mpsc::Receiver<crate::hotkey::HotKeyEvent>>>,
    pending_hotkey: RefCell<Option<crate::hotkey::KeyPress>>,
    hold_session: Cell<Option<hotkey_start::HoldSession>>,
    #[cfg(debug_assertions)]
    audio_fixture_stroke: Cell<Option<Option<crate::hotkey::Stroke>>>,
    #[cfg(debug_assertions)]
    source_defaults_fixture: OnceCell<Retained<NSUserDefaults>>,
    shortcut_mode: Cell<crate::shortcut::ShortcutMode>,
    last_start_trace: RefCell<Option<serde_json::Value>>,
    permission_rx: RefCell<Option<std::sync::mpsc::Receiver<(u64, crate::audio::AudioEvent)>>>,
    prepare_permissions: OnceCell<Retained<NSButton>>,
    capture_permission_feedback: OnceCell<Retained<NSTextField>>,
    accessibility_feedback: OnceCell<Retained<NSTextField>>,
    accessibility: OnceCell<Retained<NSButton>>,
    shortcut_help: OnceCell<Retained<NSButton>>,
    hotkey_error: RefCell<Option<String>>,
    hotkey_registration_failure: Cell<Option<voiceport_control::readiness::Hotkey>>,
}
define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSControlTextEditingDelegate for Delegate {
        #[unsafe(method(controlTextDidChange:))]
        fn recent_query_changed(&self, _notification: &NSNotification) {
            self.poll_recent_hotkey();
        }
        #[unsafe(method(control:textView:doCommandBySelector:))]
        unsafe fn control_text_view_do_command_by_selector(
            &self, control: &NSControl, editor: &NSTextView, selector: objc2::runtime::Sel,
        ) -> bool {
            self.recent_command(control, editor, selector)
        }
    }
    unsafe impl NSTextFieldDelegate for Delegate {}
    unsafe impl NSSearchFieldDelegate for Delegate {}
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, notification: &NSNotification) {
            if !self.first_run_window_will_close(notification) {
                self.clear_workbench_history();
            }
        }
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, notification: &NSNotification) {
            self.first_run_practice_focus_gained(Some(notification));
        }
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, notification: &NSNotification) {
            self.first_run_window_did_resign_key(notification);
        }
        #[unsafe(method(windowDidMiniaturize:))]
        fn workbench_did_miniaturize(&self, _notification: &NSNotification) {
            self.clear_workbench_history();
        }
    }
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _notification: &NSNotification) {
            if crate::acceptance::current().is_some() { return; }
            self.build_menu();
            if self.ivars().show_window_on_launch.get() {
                self.show_window();
            } else {
                self.refresh();
                let seen = NSUserDefaults::standardUserDefaults()
                    .boolForKey(ns_string!("didShowFirstRunChecks"));
                self.show_first_run_if_new(seen);
            }
        }
        #[unsafe(method(applicationDidBecomeActive:))]
        fn application_did_become_active(&self, _notification: &NSNotification) {
            self.first_run_practice_focus_gained(None);
        }
        #[unsafe(method(applicationDidResignActive:))]
        fn application_did_resign_active(&self, _notification: &NSNotification) {
            self.first_run_app_did_resign_active();
        }
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            self.with_controller(|c| c.stop_playback());
            self.ivars().acceptance_stage.borrow_mut().take();
            if let Some(mut commit) = self.ivars().update_commit.borrow_mut().take() {
                use std::io::Write;
                let _ = commit.write_all(&crate::app_update::QUIT_ACK);
            }
        }
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            if crate::acceptance::current().is_none() { self.show_quick_panel(); }
            false
        }
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_window_closed(&self, _app: &NSApplication) -> bool {
            false
        }
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            self.ivars().quitting.set(true);
            self.close_recent_hotkey();
            self.with_controller(|c| c.stop_playback());
            self.ivars().mute_listener.borrow_mut().take();
            self.ivars().space_stop.borrow_mut().take();
            self.cancel_first_run_practice("");
            self.close_quick_panel();
            self.close_selection();
            self.close_file_sheet();
            if let Ok(mut overlay) = self.ivars().overlay.try_borrow_mut() { overlay.close(); }
            let manager = self.ivars().source_manager.borrow().clone();
            if let Some(manager) = manager { manager.close_for_shutdown(); }
            let probes = self.ivars().source_probe_panel.borrow().clone();
            if let Some(probes) = probes { probes.close(); }
            let models = self.ivars().model_manager.borrow().clone();
            if let Some(models) = models { models.shutdown(); }
            // Idle shutdown can finish synchronously. Reentrant termination
            // must wait until the controller borrow and any worker lease end.
            if let Ok(mut slot) = self.ivars().controller.try_borrow_mut() {
                if let Some(c) = slot.as_mut() {
                    c.file_jobs.cancel_for_shutdown();
                    if !self.ivars().shutdown_started.replace(true) {
                        c.discard_recent_dictation_candidate();
                        c.cancel();
                    }
                    if self.selection_write_pending() || c.busy() || !c.finish_recent_dictation_saves() {
                        return NSApplicationTerminateReply::TerminateLater;
                    }
                }
                if self.settings_locked() { return NSApplicationTerminateReply::TerminateLater; }
                self.ivars().control.borrow_mut().server.take();
                return NSApplicationTerminateReply::TerminateNow;
            }
            NSApplicationTerminateReply::TerminateLater
        }
    }
    impl Delegate {
        #[unsafe(method(preparePermissions:))]
        fn prepare_permissions_action(&self, _sender: Option<&AnyObject>) {
            let next = self.ivars().controller.borrow().as_ref()
                .and_then(first_run::next_capture_permission);
            if let Some((check, _)) = next {
                self.prepare_permission_check(check);
            }
        }
        #[unsafe(method(showFirstRunChecks:))]
        fn show_first_run_action(&self, _sender: Option<&AnyObject>) { self.show_first_run_checks(); }
        #[unsafe(method(closeFirstRunChecks:))]
        fn close_first_run_action(&self, _sender: Option<&AnyObject>) { self.close_first_run_checks(); }
        #[unsafe(method(runFirstRunCheck:))]
        fn run_first_run_action(&self, _sender: Option<&AnyObject>) { self.run_first_run_check(); }
        #[unsafe(method(firstRunTrial:))]
        fn first_run_trial_action(&self, sender: &NSButton) { self.run_first_run_trial(sender); }
        #[unsafe(method(firstRunPractice:))]
        fn first_run_practice_action(&self, sender: &NSButton) { self.activate_first_run_practice(sender); }
        #[unsafe(method(cancelFirstRunPractice:))]
        fn cancel_first_run_practice_action(&self, sender: &NSButton) {
            self.cancel_first_run_practice_by_button(sender);
        }
        #[unsafe(method(firstRunMicrophone:))]
        fn first_run_microphone_action(&self, _sender: Option<&AnyObject>) {
            self.prepare_permission_check(first_run::PermissionCheck::Microphone);
        }
        #[unsafe(method(firstRunSpeech:))]
        fn first_run_speech_action(&self, _sender: Option<&AnyObject>) {
            self.prepare_permission_check(first_run::PermissionCheck::Speech);
        }
        #[unsafe(method(firstRunAccessibility:))]
        fn first_run_accessibility_action(&self, _sender: Option<&AnyObject>) {
            self.request_first_run_accessibility();
        }
        #[unsafe(method(firstRunShortcut:))]
        fn first_run_shortcut_action(&self, _sender: Option<&AnyObject>) {
            self.open_first_run_setting(&self.ivars().shortcut);
        }
        #[unsafe(method(firstRunSourceSettings:))]
        fn first_run_source_settings_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Sources);
            self.close_first_run_checks();
        }
        #[unsafe(method(firstRunTranscribeOnly:))]
        fn first_run_transcribe_only_action(&self, _sender: Option<&AnyObject>) {
            self.transcribe_only_from_first_run();
        }
        #[unsafe(method(startSelectionReplacement:))]
        fn start_selection_action(&self, _sender: &NSMenuItem) { self.start_selection(); }
        #[unsafe(method(startSelectionRewrite:))]
        fn start_rewrite_action(&self, _sender: &NSMenuItem) { self.start_rewrite(); }
        #[unsafe(method(startSelectionTranslation:))]
        fn start_translation_action(&self, _sender: &NSMenuItem) { self.start_translation(); }
        #[unsafe(method(selectionAction:))]
        fn selection_action(&self, sender: &NSButton) { self.handle_selection(sender); }
        #[unsafe(method(toggle:))]
        fn toggle_action(&self, _sender: Option<&AnyObject>) {
            self.toggle_dictation(false);
        }
        #[unsafe(method(startWithoutHistory:))]
        fn start_without_history_action(&self, _sender: &NSMenuItem) {
            self.toggle_dictation(true);
        }
        #[unsafe(method(cancel:))]
        fn cancel_action(&self, _sender: Option<&AnyObject>) {
            if !self.close_selection() && !self.cancel_quick_handoff() && !self.cancel_shortcut_session() {
                self.with_controller(|c| {
                    c.cancel();
                    self.sync_space_stop(c);
                });
            }
            self.refresh();
        }
        #[unsafe(method(retry:))]
        fn retry_action(&self, sender: &NSButton) {
            if self.settings_locked() || self.ivars().quitting.get() { return; }
            let Some(page) = self.ivars().dictation_result.get() else { return; };
            let Some(generation) = page.retry_generation(sender) else { return; };
            let mut fragment = None;
            self.with_controller(|c| {
                fragment = interrupted_dictation::FragmentPlan::read_gui(c)
                    .filter(|plan| plan.generation == generation);
            });
            if let Some(plan) = fragment { self.confirm_interrupted_dictation(plan); }
            else { self.choose_failed_retry(generation); }
            self.refresh();
        }
        #[unsafe(method(toggleFailedRecordingPlayback:))]
        fn toggle_failed_recording_playback(&self, sender: &NSButton) {
            let Some(page) = self.ivars().dictation_result.get() else { return; };
            let Some(generation) = page.playback_generation(sender) else { return; };
            if self.settings_locked() || self.ivars().quitting.get() { return; }
            self.with_controller(|c| {
                if c.is_playing_recording() || c.gui_dictation_receipt().as_ref().is_some_and(dictation_page::retry_allowed) {
                    c.toggle_failed_recording_playback(generation);
                }
            });
            self.refresh();
        }
        #[unsafe(method(discardGuiRecording:))]
        fn discard_gui_recording_action(&self, sender: &NSButton) {
            let Some(page) = self.ivars().dictation_result.get() else { return; };
            let Some(generation) = page.discard_generation(sender) else { return; };
            if self.settings_locked() || self.ivars().quitting.get() { return; }
            let mut expected = None;
            self.with_controller(|c| {
                if let Some((current, recording)) = c.gui_failed_recording().or_else(|| c.comparison_offer())
                    && current == generation
                {
                    expected = Some(std::sync::Arc::downgrade(recording));
                }
            });
            let Some(expected) = expected else { return; };
            let alert = self.workflow_alert(
                "放弃本轮录音？",
                "放弃后无法再重试这段录音。已显示的文字和投递记录会保留。原输入框可能已有实时文字，请先核对。",
                &["取消", "放弃录音"],
            );
            if alert.runModal() != NSAlertSecondButtonReturn
                || self.settings_locked() || self.ivars().quitting.get()
            { return; }
            let mut feedback = None;
            self.with_controller(|c| {
                feedback = c.discard_gui_recording(generation, &expected);
            });
            self.refresh();
            if let Some(message) = feedback {
                page.show_feedback(message);
            }
        }
        #[unsafe(method(showContextRecovery:))]
        fn context_recovery_action(&self, sender: &NSMenuItem) {
            self.show_context_recovery(sender);
        }
        #[unsafe(method(copyText:))]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            if self.ivars().quitting.get() { return; }
            self.with_controller(|c| { if !c.busy() { self.copy_latest_dictation(c); } });
            self.refresh();
        }
        #[unsafe(method(showQuickPanel:))]
        fn quick_panel_action(&self, _sender: Option<&AnyObject>) { self.toggle_quick_panel(); }
        #[unsafe(method(quickManageSources:))]
        fn quick_manage_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Sources);
            self.open_source_manager();
        }
        #[unsafe(method(showWindow:))]
        fn show_action(&self, _sender: Option<&AnyObject>) { self.show_window(); }

        #[unsafe(method(showFileTranscription:))]
        fn show_file_action(&self, _sender: Option<&AnyObject>) { self.show_file_transcription(); }
        #[unsafe(method(chooseFileTranscription:))]
        fn choose_file_action(&self, _sender: Option<&AnyObject>) { self.choose_file_transcription(); }
        #[unsafe(method(selectFileTranscriptionSource:))]
        fn select_file_source_action(&self, _sender: Option<&AnyObject>) { self.select_file_transcription_source(); }
        #[unsafe(method(startFileTranscription:))]
        fn start_file_action(&self, _sender: Option<&AnyObject>) { self.start_file_transcription(); }
        #[unsafe(method(cancelFileTranscription:))]
        fn cancel_file_action(&self, _sender: Option<&AnyObject>) { self.cancel_file_transcription(); }
        #[unsafe(method(exportFileTranscriptionText:))]
        fn export_file_text_action(&self, _sender: Option<&AnyObject>) {
            self.export_file_transcription(crate::file_transcription::ExportFormat::Text);
        }
        #[unsafe(method(exportFileTranscriptionMarkdown:))]
        fn export_file_markdown_action(&self, _sender: Option<&AnyObject>) {
            self.export_file_transcription(crate::file_transcription::ExportFormat::Markdown);
        }
        #[unsafe(method(exportFileTranscriptionSrt:))]
        fn export_file_srt_action(&self, _sender: Option<&AnyObject>) {
            self.export_file_transcription(crate::file_transcription::ExportFormat::Srt);
        }
        #[unsafe(method(exportFileBatch:))]
        fn export_file_batch_action(&self, _sender: Option<&AnyObject>) { self.export_file_batch(); }
        #[unsafe(method(showPreferences:))]
        fn preferences_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Settings);
        }
        #[unsafe(method(toggleDictationDiagnostics:))]
        fn toggle_dictation_diagnostics(&self, _sender: Option<&AnyObject>) {
            if let Some(page) = self.ivars().dictation_result.get() { page.toggle_details(); }
            self.refresh();
        }
        #[unsafe(method(editDictationCopy:))]
        fn edit_dictation_copy(&self, _sender: Option<&AnyObject>) {
            if let Some(page) = self.ivars().dictation_result.get() { page.toggle_edit(); }
            self.refresh();
        }
        #[unsafe(method(correctDictationWord:))]
        fn correct_dictation_word(&self, _sender: Option<&AnyObject>) {
            self.workflow_dialog(|| self.correct_selected_word());
        }
        #[unsafe(method(copyDictationRemaining:))]
        fn copy_dictation_remaining(&self, sender: &NSButton) {
            if let Some(page) = self.ivars().dictation_result.get()
                && !self.ivars().quitting.get()
            {
                self.with_controller(|c| {
                    page.copy_remaining(sender, c.state.generation(), c.supplement(), |text| {
                        self.copy_dictation_text(text)
                    });
                });
            }
        }
        #[unsafe(method(copyDictationResult:))]
        fn copy_dictation_result(&self, _sender: Option<&AnyObject>) {
            if let Some(page) = self.ivars().dictation_result.get() {
                self.with_controller(|c| {
                    if let Some(generation) = page.preview_generation() {
                        page.copy(|text| c.copy_failed_preview(generation, text, |preview| {
                            self.copy_dictation_text(preview)
                        }));
                    } else if let Some((generation, text)) = page.copy(|text| self.copy_dictation_text(text)) {
                        c.record_final_copy(generation, &text);
                    }
                });
            }
        }
        #[unsafe(method(requestAccessibility:))]
        fn accessibility_action(&self, _sender: Option<&AnyObject>) { self.request_first_run_accessibility(); }
        #[unsafe(method(toggleDictationOverlay:))]
        fn dictation_overlay_action(&self, _sender: Option<&AnyObject>) {
            status_overlay::set_enabled(!status_overlay::enabled());
            self.refresh();
        }
        #[unsafe(method(toggleDictationOverlayPreview:))]
        fn dictation_overlay_preview_action(&self, _sender: Option<&AnyObject>) {
            let Some(generation) = self.ivars().overlay_preview_generation.take() else { return; };
            self.with_controller(|c| {
                if let Ok(mut overlay) = self.ivars().overlay.try_borrow_mut() {
                    overlay.toggle_preview(c, generation);
                }
            });
            self.refresh();
        }
        #[unsafe(method(setRecordingReadyCue:))]
        fn recording_ready_cue_action(&self, sender: &NSSwitch) {
            if self.ivars().quitting.get() || self.settings_locked() { return; }
            self.with_controller(|c| {
                if !c.busy() && !c.discovering() {
                    self.set_recording_ready_cue(sender.state() == NSControlStateValueOn);
                }
            });
            self.refresh();
        }
        #[unsafe(method(toggleAutomatic:))]
        fn automatic_action(&self, _sender: Option<&AnyObject>) {
            if self.settings_locked() { return; }
            self.with_controller(|c| self.set_automatic_input(c, !c.automatic));
            self.refresh();
        }
        #[unsafe(method(showSources:))]
        fn show_sources_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Sources);
        }
        #[unsafe(method(manageSources:))]
        fn manage_sources_action(&self, _sender: Option<&AnyObject>) {
            self.open_source_manager();
        }
        #[unsafe(method(testSource:))]
        fn test_source_action(&self, _sender: Option<&AnyObject>) {
            if !self.ivars().quitting.get() && self.ivars().permission_rx.borrow().is_none() && !self.settings_locked() {
                source_probes::show(self);
            }
            self.refresh();
        }
        #[unsafe(method(microphoneSettings:))]
        fn microphone_settings_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Device);
        }
        #[unsafe(method(selectFallbackModel:))]
        fn select_fallback_model(&self, _sender: Option<&AnyObject>) { self.refresh(); }
        #[unsafe(method(toggleFallbackModel:))]
        fn toggle_fallback_model(&self, _sender: Option<&AnyObject>) { self.edit_fallback(None); }
        #[unsafe(method(moveFallbackUp:))]
        fn move_fallback_up(&self, _sender: Option<&AnyObject>) { self.edit_fallback(Some(crate::fallback::Edit::Up)); }
        #[unsafe(method(moveFallbackDown:))]
        fn move_fallback_down(&self, _sender: Option<&AnyObject>) { self.edit_fallback(Some(crate::fallback::Edit::Down)); }
        #[unsafe(method(manageModels:))]
        fn manage_models_action(&self, _sender: Option<&AnyObject>) {
            let existing = self.ivars().model_manager.borrow().clone();
            if let Some(manager) = existing { manager.bring_forward(); return; }
            let idle = self.ivars().controller.borrow().as_ref().is_some_and(|c| !c.busy() && !c.discovering());
            if self.ivars().quitting.get() || !idle || self.settings_locked() || self.ivars().permission_rx.borrow().is_some() || self.ivars().pending_hotkey.borrow().is_some() || self.ivars().control.borrow().preparing() { return; }
            if let Err(error) = model_manager::show(self) { self.with_controller(|c| c.message = error); }
            self.refresh();
        }
        #[unsafe(method(refreshModels:))]
        fn refresh_models_action(&self, _sender: Option<&AnyObject>) {
            if self.ivars().permission_rx.borrow().is_none() && !self.settings_locked() { self.with_controller(|c| c.refresh_catalog()); }
            self.refresh();
        }
        #[unsafe(method(cycleLanguage:))]
        fn language_action(&self, _sender: Option<&AnyObject>) {
            self.choose_preference_language();
        }
        #[unsafe(method(showTextProcessing:))]
        fn text_processing_action(&self, _sender: Option<&AnyObject>) { self.show_text_processing(); }
        #[unsafe(method(showPersonalDictionary:))]
        fn dictionary_action(&self, _sender: Option<&AnyObject>) { self.show_dictionary(); }
        #[unsafe(method(showDictationPresets:))]
        fn presets_action(&self, _sender: Option<&AnyObject>) { self.show_presets(); }
        #[unsafe(method(showDictationAppRules:))]
        fn app_rules_action(&self, _sender: Option<&AnyObject>) { self.show_app_rules(); }
        #[unsafe(method(showOriginalTranscript:))]
        fn original_action(&self, _sender: Option<&AnyObject>) { self.show_original_transcript(); }
        #[unsafe(method(showShortcutHelp:))]
        fn shortcut_help_action(&self, _sender: Option<&AnyObject>) { self.show_shortcut_help(); }
        #[unsafe(method(cycleShortcut:))]
        fn shortcut_action(&self, _sender: Option<&AnyObject>) {
            self.change_shortcut();
        }
        #[unsafe(method(selectCopyCurrentShortcut:))]
        fn copy_current_shortcut_action(&self, _sender: Option<&AnyObject>) {
            self.change_optional_shortcut(copy_current::Action::Copy);
        }
        #[unsafe(method(selectRecentShortcut:))]
        fn recent_shortcut_action(&self, _sender: Option<&AnyObject>) {
            self.change_optional_shortcut(copy_current::Action::Recent);
        }
        #[unsafe(method(selectMuteShortcut:))]
        fn mute_shortcut_action(&self, _sender: Option<&AnyObject>) {
            self.change_optional_shortcut(copy_current::Action::Mute);
        }
        #[unsafe(method(selectShortcutMode:))]
        fn shortcut_mode_action(&self, _sender: Option<&AnyObject>) {
            self.change_shortcut_mode();
        }
        #[unsafe(method(updateVoicePort:))]
        fn update_voiceport_action(&self, _sender: Option<&AnyObject>) {
            self.show_workbench_page(workbench::Page::Updates);
        }
        #[unsafe(method(installOfferedVoicePortUpdate:))]
        fn install_offered_voiceport_action(&self, sender: &NSMenuItem) {
            self.install_offered_update(sender);
        }
        #[unsafe(method(refreshVoicePortUpdate:))]
        fn refresh_voiceport_action(&self, _sender: Option<&AnyObject>) { self.start_update_check(true); }
        #[unsafe(method(pollKeyboardDelivery:))]
        fn poll_keyboard_delivery(&self, timer: &NSTimer) {
            let iv = self.ivars();
            if let Some((generation, early)) = iv.keyboard_delivery_timer.fire(timer, &iv.controller, iv.quitting.get()) {
                self.ensure_keyboard_delivery_timer(generation, early);
            }
        }
        #[unsafe(method(tick:))]
        fn tick(&self, _sender: Option<&AnyObject>) {
            if self.ivars().controller.try_borrow().is_err() {
                return;
            }
            self.poll_space_stop();
            let toggle_handled = self.poll_shortcut();
            self.poll_quick_dictation();
            let permission_reply = self.ivars().permission_rx.borrow().as_ref().and_then(|rx| rx.try_recv().ok());
            if let Some((_, crate::audio::AudioEvent::Permissions { .. })) = permission_reply {
                self.ivars().permission_rx.borrow_mut().take();
                let (microphone, speech) = crate::audio::Recorder::permission_status();
                self.with_controller(|c| c.message = format!("权限检查：麦克风{}；{}；辅助功能{}。未开始录音。", if microphone == "authorized" { "已允许" } else { "未允许" }, if !c.uses_system_speech() { "此来源无需系统语音识别权限" } else if speech == "authorized" { "系统语音识别已允许" } else { "系统语音识别未允许（无设备端预览）" }, if Delivery::trusted() { "已允许" } else { "未允许" }));
            }
            self.with_controller(|c| {
                if self.ivars().quitting.get() && !self.ivars().shutdown_started.get() {
                    c.discard_recent_dictation_candidate();
                    c.file_jobs.cancel_for_shutdown();
                    c.cancel(); self.ivars().shutdown_started.set(true);
                }
                c.use_keyboard_delivery_timer();
                self.poll_dictation(c);
                self.poll_selection(c);
                self.sync_space_stop(c);
                if c.keyboard_delivery_pending() {
                    self.ensure_keyboard_delivery_timer(c.state.generation(), false);
                }
            });
            if !toggle_handled { self.poll_toggle_shortcut(); }
            if crate::acceptance::current().is_some() {
                self.poll_control();
                self.finish_shutdown_if_ready();
                return;
            }
            if self.ivars().show_models_on_launch.get()
                && self.ivars().controller.borrow().as_ref().is_some_and(|c| !c.busy() && !c.discovering()) {
                self.ivars().show_models_on_launch.set(false);
                self.manage_models_action(sel!(manageModels:), None);
            }
            self.poll_control();
            self.poll_recording_ready_cue();
            if let Some(hotkey) = self.ivars().repaste_hotkey.borrow().as_ref() {
                hotkey.active_stroke(crate::shortcut::Shortcut::REPASTE);
            }
            self.ivars().copy_current.borrow().reconcile();
            self.ivars().recent_shortcut.borrow().reconcile();
            self.poll_recent_hotkey();
            self.update_tick();
            self.poll_menu_device();
            if self.ivars().cli_quit_at.get().is_some_and(|at| std::time::Instant::now() >= at) {
                self.ivars().cli_quit_at.set(None);
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
            self.refresh();
            self.refresh_file_page();
            let probes = self.ivars().source_probe_panel.borrow().clone();
            if let Some(probes) = probes { probes.refresh(); }
            let sources = self.ivars().source_manager.borrow().clone();
            if let Some(sources) = sources { sources.refresh_diagnostics(); }
            let models = self.ivars().model_manager.borrow().clone();
            if let Some(models) = models { models.refresh(); }
            if let Some(microphone) = self.ivars().microphone_panel.get() {
                if self.ivars().quitting.get() { microphone.close(); } else { microphone.refresh(); }
            }
            if self.ivars().quitting.get() {
                if self.ivars().editing_shortcut.get() { NSApplication::sharedApplication(self.mtm()).abortModal(); }
                let manager = self.ivars().source_manager.borrow().clone();
                if let Some(manager) = manager { manager.close_for_shutdown(); }
                self.finish_shutdown_if_ready();
            }
        }
    }
);
impl Delegate {
    fn finish_shutdown_if_ready(&self) {
        let stopped = self.ivars().quitting.get()
            && self.ivars().shutdown_started.get()
            && self
                .ivars()
                .controller
                .try_borrow_mut()
                .is_ok_and(|mut slot| {
                    slot.as_mut()
                        .is_none_or(|c| !c.busy() && c.finish_recent_dictation_saves())
                });
        if stopped
            && !self.selection_write_pending()
            && !self.settings_locked()
            && self.ivars().cli_quit_at.get().is_none()
        {
            self.ivars().control.borrow_mut().server.take();
            NSApplication::sharedApplication(self.mtm()).replyToApplicationShouldTerminate(true);
        }
    }

    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }
    fn set_automatic_input(&self, c: &mut Controller, enabled: bool) {
        c.automatic = enabled;
        NSUserDefaults::standardUserDefaults()
            .setBool_forKey(enabled, ns_string!("automaticPaste"));
    }

    fn set_language(&self, c: &mut Controller, language: String) {
        c.language = language;
        self.ivars().legacy_language_invalid.set(false);
        unsafe {
            NSUserDefaults::standardUserDefaults().setObject_forKey(
                Some(&NSString::from_str(&c.language)),
                ns_string!("language"),
            );
        }
    }

    fn open_source_manager(&self) {
        let manager = self.ivars().source_manager.borrow().clone();
        if let Some(manager) = manager {
            manager.bring_forward();
            return;
        }
        let idle = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .is_some_and(|c| !c.busy() && !c.discovering());
        if self.ivars().quitting.get()
            || !idle
            || self.ivars().permission_rx.borrow().is_some()
            || self.ivars().editing_shortcut.get()
            || self.ivars().managing_models.get()
            || self.ivars().managing_sources.get()
            || !self.try_lock_settings(&self.ivars().managing_sources)
        {
            return;
        }
        if let Err(error) = source_manager::manage(self) {
            self.ivars().managing_sources.set(false);
            self.with_controller(|c| c.message = format!("无法打开来源管理：{error}"));
        }
        // The retained manager releases admission in windowWillClose.
        self.refresh();
    }

    fn with_controller(&self, action: impl FnOnce(&mut Controller)) {
        if let Ok(mut slot) = self.ivars().controller.try_borrow_mut()
            && let Some(controller) = slot.as_mut()
        {
            action(controller);
        }
    }
    pub(super) fn record_manual_copy(
        &self,
        route: voiceport_control::trace::operations::CopyRoute,
    ) {
        self.with_controller(|controller| controller.record_manual_copy(route));
    }
    fn menu_item(
        &self,
        title: &str,
        action: objc2::runtime::Sel,
        key: &str,
    ) -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.mtm()),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        if action != sel!(terminate:) {
            unsafe {
                item.setTarget(Some(self));
            }
        }
        item
    }
    fn toggle_dictation(&self, without_history: bool) {
        let iv = self.ivars();
        if iv.permission_rx.borrow().is_none()
            && !self.settings_locked()
            && iv.pending_hotkey.borrow().is_none()
        {
            self.with_controller(|c| {
                if !c.busy() && c.state.phase != Phase::Recording {
                    if without_history
                        && (iv.quitting.get()
                            || self.selection_write_pending()
                            || c.audio_release_notice().is_some()
                            || iv
                                .quick_panel
                                .get()
                                .is_some_and(quick_panel::QuickPanel::dictation_handoff_pending))
                    {
                        return;
                    }
                    *iv.last_start_trace.borrow_mut() = Some(serde_json::json!({
                        "origin":"window_or_menu", "outcome":"ui_start",
                        "dispatch_pid":null,
                    }));
                    self.start_with_trace(
                        c,
                        if without_history {
                            Controller::start_without_history
                        } else {
                            Controller::toggle
                        },
                    );
                } else if !without_history {
                    c.toggle();
                    self.sync_space_stop(c);
                }
            });
        }
        self.refresh();
    }
    fn build_context_menu(&self) {
        let mtm = self.mtm();
        let _ = self.ivars().update.borrow().running_version();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let name = test_build::application_name();
        let heading = self.menu_item(&format!("{name} · 就绪"), sel!(showWindow:), "");
        heading.setEnabled(false);
        menu.addItem(&heading);
        let _ = self.ivars().menu_state.set(heading);
        let shortcut = self.menu_item(
            "⌃⌥空格 · 开始听写 · 录音中按空格结束",
            sel!(showWindow:),
            "",
        );
        shortcut.setEnabled(false);
        menu.addItem(&shortcut);
        let _ = self.ivars().menu_shortcut.set(shortcut);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        for (title, action, symbol) in [
            ("打开结果与设置…", sel!(showWindow:), "macwindow"),
            ("开始听写", sel!(toggle:), "mic"),
            (
                "选区语音替换…",
                sel!(startSelectionReplacement:),
                "text.cursor",
            ),
            ("选区语音改写…", sel!(startSelectionRewrite:), "pencil"),
            ("选区翻译…", sel!(startSelectionTranslation:), "globe"),
            ("复制最近听写", sel!(copyText:), "doc.on.doc"),
        ] {
            let item = self.menu_item(title, action, "");
            item.setImage(symbol_image(symbol, 15.).as_deref());
            menu.addItem(&item);
            if action == sel!(toggle:) {
                let _ = self.ivars().menu_toggle.set(item);
                let once =
                    self.menu_item("开始听写（本轮不留历史）", sel!(startWithoutHistory:), "");
                once.setImage(symbol_image("mic", 15.).as_deref());
                once.setToolTip(Some(ns_string!(
                    "沿用当前转写和输入设置，可在结果页手动复制。"
                )));
                menu.addItem(&once);
                let _ = self.ivars().menu_without_history.set(once);
            } else if action == sel!(copyText:) {
                let _ = self.ivars().menu_copy.set(item);
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let output_notice = self.menu_item("", sel!(showWindow:), "");
        output_notice.setEnabled(false);
        output_notice.setHidden(true);
        menu.addItem(&output_notice);
        let _ = self.ivars().menu_output_notice.set(output_notice);
        let overlay = self.menu_item("显示听写提示", sel!(toggleDictationOverlay:), "");
        overlay.setState(status_overlay::checked(status_overlay::enabled()));
        menu.addItem(&overlay);
        let _ = self.ivars().overlay_menu.set(overlay);
        let preview = self.menu_item("显示本轮实时预览", sel!(toggleDictationOverlayPreview:), "");
        preview.setHidden(true);
        menu.addItem(&preview);
        let _ = self.ivars().overlay_preview_menu.set(preview);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let update = self.menu_item("软件更新…", sel!(updateVoicePort:), "");
        menu.addItem(&update);
        let _ = self.ivars().update_item.set(update);
        if !self.updates_disabled() {
            let install = self.menu_item("", sel!(installOfferedVoicePortUpdate:), "");
            install.setImage(symbol_image("arrow.down.circle", 15.).as_deref());
            install.setToolTip(Some(ns_string!("下载、校验，并在可以安全退出时安装新版")));
            install.setHidden(true);
            install.setEnabled(false);
            menu.addItem(&install);
            let _ = self.ivars().update_install_item.set(install);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&self.menu_item(&format!("退出 {name}"), sel!(terminate:), ""));
        let _ = self.ivars().context_menu.set(menu);
    }

    fn build_menu(&self) {
        let mtm = self.mtm();
        self.build_context_menu();
        // A fixed, compact slot avoids shifting neighboring menu extras as
        // recording and processing states change. Template images follow macOS.
        let status = NSStatusBar::systemStatusBar().statusItemWithLength(28.);
        let name = test_build::application_name();
        status.setAutosaveName(Some(if test_build::active() {
            ns_string!("VoicePortTestStatusItem")
        } else {
            ns_string!("VoicePortStatusItem")
        }));
        if let Some(button) = status.button(mtm) {
            self.update_status_icon(&button, StatusAppearance::Ready);
            button.setAccessibilityIdentifier(Some(ns_string!("voiceport.menu-bar")));
            button.setAccessibilityLabel(Some(&NSString::from_str(&format!("{name} · 就绪"))));
            button.setToolTip(Some(&NSString::from_str(&format!(
                "{name} · 点击选择转写方式"
            ))));
            unsafe {
                button.setTarget(Some(self));
                button.setAction(Some(sel!(showQuickPanel:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        }
        status.setVisible(true);
        let _ = self.ivars().status.set(status);

        let main_menu = NSMenu::new(mtm);
        let application_item = NSMenuItem::new(mtm);
        application_item.setSubmenu(Some(&self.application_menu(name)));
        main_menu.addItem(&application_item);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&main_menu));
    }

    fn application_menu(&self, name: &str) -> Retained<NSMenu> {
        let mtm = self.mtm();
        let application_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(name));
        application_menu.addItem(&self.menu_item("设置…", sel!(showPreferences:), ","));
        application_menu.addItem(&self.menu_item(
            "转写音频文件…",
            sel!(chooseFileTranscription:),
            "o",
        ));
        application_menu.addItem(&NSMenuItem::separatorItem(mtm));
        application_menu.addItem(&self.menu_item(&format!("退出 {name}"), sel!(terminate:), "q"));
        application_menu
    }
    fn update_status_icon(&self, button: &NSStatusBarButton, appearance: StatusAppearance) {
        if self.ivars().status_appearance.get() == Some(appearance) {
            return;
        }
        let image = crate::status_icon::image();
        button.setTitle(ns_string!(""));
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        let tint = (appearance == StatusAppearance::Recording).then(NSColor::systemRedColor);
        button.setContentTintColor(tint.as_deref());
        self.ivars().status_appearance.set(Some(appearance));
    }
    fn load_controller_preferences(defaults: &NSUserDefaults) -> Controller {
        let mut controller = Controller::new();
        if test_build::active() {
            controller.automatic = false;
        }
        controller.microphone_uid = microphone::preference(defaults);
        if defaults
            .objectForKey(ns_string!("automaticPaste"))
            .is_some()
        {
            controller.automatic = defaults.boolForKey(ns_string!("automaticPaste"));
        }
        controller.language = defaults
            .stringForKey(ns_string!("language"))
            .map(|s| s.to_string())
            .filter(|s| voiceport_core::language::supported(s))
            .unwrap_or_default();
        controller.source_id = defaults
            .stringForKey(ns_string!("transcriptionSource"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| crate::local_models::CHATGPT.into());
        dictation_workflows::load(&mut controller, defaults);
        fallback::load(&mut controller, defaults);
        controller
    }

    fn initialize(&self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let mut controller = Self::load_controller_preferences(&defaults);
        self.ivars().legacy_language_invalid.set(
            defaults.objectForKey(ns_string!("language")).is_some()
                && defaults
                    .stringForKey(ns_string!("language"))
                    .is_none_or(|code| !voiceport_core::language::supported(&code.to_string())),
        );
        if let Ok(path) = Self::control_path() {
            controller.set_audio_capture_socket(&path);
        }
        if crate::acceptance::current().is_none() {
            controller.load_recent_dictations();
        }
        controller.catalog = crate::local_models::Catalog::pending(&controller.source_id);
        controller.refresh_catalog();
        let saved = defaults
            .stringForKey(ns_string!("dictationShortcut"))
            .map(|s| s.to_string());
        let shortcut = crate::shortcut::Shortcut::load(
            saved.as_deref(),
            defaults.boolForKey(ns_string!("alternativeShortcut")),
        );
        self.ivars().shortcut_binding.set(shortcut);
        let mode = defaults
            .stringForKey(&NSString::from_str(
                crate::shortcut::ShortcutMode::PREFERENCE,
            ))
            .map(|v| v.to_string());
        self.ivars()
            .shortcut_mode
            .set(crate::shortcut::ShortcutMode::load(mode.as_deref()));
        *self.ivars().controller.borrow_mut() = Some(controller);
        let _ = crate::storage::cleanup_expired();
        if (!test_build::active() || saved.is_some())
            && let Err(message) = self.install_hotkey(shortcut)
        {
            *self.ivars().hotkey_error.borrow_mut() = Some(message.clone());
            self.with_controller(|c| c.message = message);
        }
        self.install_repaste_shortcut();
        self.restore_optional_shortcuts(&defaults);
        self.install_timer();
    }
    fn ensure_keyboard_delivery_timer(&self, generation: u64, confirm_single_chunk_early: bool) {
        if !self.ivars().quitting.get() {
            // SAFETY: The selector points to the main-thread Delegate callback above.
            unsafe {
                self.ivars().keyboard_delivery_timer.arm(
                    (self, sel!(pollKeyboardDelivery:)),
                    generation,
                    confirm_single_chunk_early,
                );
            }
        }
    }

    fn install_timer(&self) {
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.1,
                self,
                sel!(tick:),
                None,
                true,
            )
        };
        // TerminateLater and native panels run a modal loop. The shutdown
        // poll must keep running there, as well as while a menu is tracking.
        unsafe {
            let run_loop = NSRunLoop::currentRunLoop();
            run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
            run_loop.addTimer_forMode(&timer, NSModalPanelRunLoopMode);
            run_loop.addTimer_forMode(&timer, NSEventTrackingRunLoopMode);
        }
        let _ = self.ivars().timer.set(timer);
    }
    fn dictation_hotkey(
        &self,
        tx: std::sync::mpsc::Sender<crate::hotkey::HotKeyEvent>,
        capture: impl Fn(i32) -> Option<std::rc::Rc<crate::delivery::ShortcutFocus>> + 'static,
    ) -> crate::hotkey::GlobalHotKey {
        let owner = objc2::rc::Weak::new(self);
        crate::hotkey::GlobalHotKey::on_event(move |mut event| {
            // Pin focus on the Carbon edge, before the 100 ms AppKit poll or a handoff.
            if let crate::hotkey::HotKeyEvent::Press(press) = &mut event {
                let Some(owner) = owner.load() else {
                    return;
                };
                let (generation, start, automatic) = {
                    let Ok(mut slot) = owner.ivars().controller.try_borrow_mut() else {
                        return;
                    };
                    let Some(c) = slot.as_mut() else {
                        return;
                    };
                    let start = !c.busy();
                    if start && c.audio_input_busy() {
                        // A late device release cannot turn this edge into a start.
                        c.message = crate::audio::worker::AUDIO_BUSY.into();
                        return;
                    }
                    if !start && !c.shortcut_can_stop() {
                        return;
                    }
                    (c.state.generation(), start, c.automatic)
                };
                let focus = press
                    .target
                    .as_ref()
                    .filter(|_| start && automatic && crate::acceptance::current().is_none())
                    .and_then(|target| capture(target.pid));
                press.binding = Some(crate::hotkey::PressBinding {
                    generation,
                    start,
                    automatic,
                    focus,
                });
            }
            let _ = tx.send(event);
        })
    }

    fn install_hotkey(&self, shortcut: crate::shortcut::Shortcut) -> Result<(), String> {
        self.optional_bindings().check_dictation(shortcut)?;
        if self.ivars().hotkey.borrow().is_some() && shortcut == self.ivars().shortcut_binding.get()
        {
            return Ok(());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut hotkey = self.dictation_hotkey(tx, crate::delivery::ShortcutFocus::capture);
        hotkey.register(shortcut).map_err(|error| {
            self.ivars()
                .hotkey_registration_failure
                .set(Some(error.state()));
            error.to_string()
        })?;
        self.ivars().hotkey_registration_failure.set(None);
        // Commit only after Carbon accepted the candidate. Dropping the old
        // owner and queue discards stale presses from the previous binding.
        *self.ivars().hotkey.borrow_mut() = Some(hotkey);
        *self.ivars().hotkey_rx.borrow_mut() = Some(rx);
        self.with_controller(|c| c.set_stop_shortcut(Some(shortcut.stop_chord())));
        self.ivars().hotkey_error.borrow_mut().take();
        Ok(())
    }
    fn button(
        &self,
        view: &NSView,
        title: &str,
        action: objc2::runtime::Sel,
        x: f64,
        y: f64,
        width: f64,
    ) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        button.setFrame(rect(x, y, width, 32.));
        button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "voiceport.{}",
            action.name().to_string_lossy()
        ))));
        view.addSubview(&button);
        button
    }
    fn label(&self, view: &NSView, text: &str, frame: NSRect, size: f64) -> Retained<NSTextField> {
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.mtm());
        label.setFrame(frame);
        label.setFont(Some(&NSFont::systemFontOfSize(size)));
        label.setTextColor(Some(&NSColor::labelColor()));
        view.addSubview(&label);
        label
    }
    fn caption(&self, view: &NSView, text: &str, frame: NSRect) -> Retained<NSTextField> {
        let label = self.label(view, text, frame, 11.);
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        label
    }
    fn surface(&self, view: &NSView, frame: NSRect) -> Retained<NSBox> {
        let card = NSBox::initWithFrame(NSBox::alloc(self.mtm()), frame);
        card.setBoxType(NSBoxType::Custom);
        card.setTitlePosition(NSTitlePosition::NoTitle);
        card.setCornerRadius(10.);
        card.setBorderWidth(0.5);
        card.setBorderColor(&NSColor::separatorColor());
        card.setFillColor(&NSColor::controlBackgroundColor());
        view.addSubview(&card);
        card
    }
    fn icon(&self, view: &NSView, symbol: &str, frame: NSRect) -> Retained<NSImageView> {
        let image = NSImageView::initWithFrame(NSImageView::alloc(self.mtm()), frame);
        image.setImage(symbol_image(symbol, frame.size.height).as_deref());
        image.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        view.addSubview(&image);
        image
    }
    fn popup(
        &self,
        view: &NSView,
        titles: &[&str],
        action: objc2::runtime::Sel,
        frame: NSRect,
    ) -> Retained<NSPopUpButton> {
        let popup =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.mtm()), frame, false);
        for title in titles {
            popup.addItemWithTitle(&NSString::from_str(title));
        }
        unsafe {
            popup.setTarget(Some(self));
            popup.setAction(Some(action));
        }
        popup.setFont(Some(&NSFont::systemFontOfSize(12.)));
        view.addSubview(&popup);
        popup
    }
    fn select_page(&self, settings: bool) {
        if let Some(workbench) = self.ivars().workbench.get() {
            workbench.select(if settings {
                workbench::Page::Settings
            } else {
                workbench::Page::Result
            });
        }
    }
    fn build_workbench(
        &self,
        language: workbench::Language,
    ) -> (Retained<NSWindow>, Retained<workbench::Workbench>) {
        use workbench::Page;
        let mtm = self.mtm();
        let (window, shell) = workbench::Workbench::build(mtm, language);
        let frame = shell.page_bounds();
        let view = file_transcription::DropArea::new(self, frame);
        let result = self
            .ivars()
            .dictation_result
            .get_or_init(|| dictation_page::Page::build(mtm, self, &view));
        shell.mount(Page::Result, result.view(), &result.key_views());
        let settings = NSView::initWithFrame(NSView::alloc(mtm), shell.settings_bounds());
        self.build_settings_page(&settings);
        let iv = self.ivars();
        let slots = iv.settings_input_slots.get().expect("settings input slots");
        let fallback = iv.fallback_panel.get().expect("fallback panel");
        let self_check = slots.self_check.subviews().firstObject().unwrap();
        let input_device = slots.input_device.subviews().firstObject().unwrap();
        shell.mount(
            Page::Settings,
            &settings,
            &[
                iv.recording_ready_cue_switch.get().unwrap(),
                iv.shortcut_mode_control.get().unwrap(),
                iv.shortcut.get().unwrap(),
                iv.shortcut_help.get().unwrap(),
                iv.copy_current_control.get().unwrap(),
                iv.recent_shortcut_control.get().unwrap(),
                iv.mute_shortcut_control.get().unwrap(),
                iv.language.get().unwrap(),
                iv.automatic.get().unwrap(),
                iv.accessibility.get().unwrap(),
                iv.prepare_permissions.get().unwrap(),
                &self_check,
                &input_device,
                iv.text_processing_settings.get().unwrap(),
                iv.dictionary_settings.get().unwrap(),
                iv.preset_settings.get().unwrap(),
                iv.app_rules_settings.get().unwrap(),
                iv.open_sources.get().unwrap(),
                iv.manage_models.get().unwrap(),
                &fallback.popup,
                &fallback.toggle,
                &fallback.up,
                &fallback.down,
            ],
        );
        let history = iv
            .history_page
            .get_or_init(|| recent_dictations::workbench::HistoryPage::build(self, frame));
        shell.mount(Page::History, history, &history.key_views());
        let overview = iv
            .overview_page
            .get_or_init(|| recent_dictations::overview::Page::build(self, frame));
        shell.mount(Page::Overview, overview, &overview.key_views());
        let files = self.file_page_with_bounds(frame);
        shell.mount(Page::Files, &files.content_view(), &files.key_views());
        let sources = iv
            .source_page
            .get_or_init(|| source_page::Page::build(self, frame));
        shell.mount(Page::Sources, sources, &sources.key_views());
        let device = iv
            .microphone_panel
            .get_or_init(|| microphone::build(self, frame));
        shell.mount(Page::Device, &device.view(), &device.tab_views());
        let (updates, keys) = self.build_update_page(frame);
        shell.mount(Page::Updates, &updates, &keys.each_ref().map(|key| &**key));
        let diagnostics = iv
            .diagnostics_page
            .get_or_init(|| diagnostics::Page::build(self, frame));
        shell.mount(Page::Diagnostics, diagnostics, &diagnostics.key_views());
        shell.select(Page::default());
        (window, shell)
    }
    fn show_window(&self) {
        self.present_workbench(None);
    }
    fn show_workbench_page(&self, page: workbench::Page) {
        self.present_workbench(Some(page));
    }
    fn prepare_workbench(&self, page: Option<workbench::Page>) -> &NSWindow {
        let iv = self.ivars();
        let window = iv.window.get_or_init(|| {
            let (window, shell) = self.build_workbench(workbench::Language::preferred());
            window.setDelegate(Some(ProtocolObject::from_ref(self)));
            window.center();
            let _ = iv.workbench.set(shell);
            window
        });
        if let Some(page) = page {
            iv.workbench
                .get()
                .expect("workbench for window")
                .select(page);
        }
        window
    }
    fn present_workbench(&self, page: Option<workbench::Page>) {
        if self.ivars().quitting.get() {
            return;
        }
        self.close_quick_panel();
        let window = self.prepare_workbench(page);
        // The offscreen fixture can exercise native actions through page selection.
        #[cfg(debug_assertions)]
        if NSApplication::sharedApplication(self.mtm()).activationPolicy()
            == NSApplicationActivationPolicy::Prohibited
        {
            return;
        }
        window.makeKeyAndOrderFront(None);
        self.refresh();
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
    }
    fn clear_workbench_history(&self) {
        if let Some(history) = self.ivars().history_page.get() {
            history.clear_display();
        }
        if let Some(overview) = self.ivars().overview_page.get() {
            overview.clear_display();
        }
    }
    fn refresh(&self) {
        self.refresh_opened_update_page();
        if let Some(diagnostics) = self.ivars().diagnostics_page.get() {
            diagnostics.refresh_if_visible();
        }
        let Ok(slot) = self.ivars().controller.try_borrow() else {
            return;
        };
        let Some(c) = slot.as_ref() else {
            return;
        };
        #[cfg(debug_assertions)]
        let overlay_enabled =
            self.ivars().audio_fixture_stroke.get().is_none() && status_overlay::enabled();
        #[cfg(not(debug_assertions))]
        let overlay_enabled = status_overlay::enabled();
        // This also samples newly accepted presses, before the first HUD frame.
        c.observe_shortcut(|| overlay_enabled);
        if let Ok(mut overlay) = self.ivars().overlay.try_borrow_mut() {
            if self.ivars().quitting.get() {
                overlay.close();
            } else {
                overlay.refresh(self.mtm(), c, overlay_enabled);
            }
        }
        if self.ivars().context_menu_visible.get() {
            self.apply_overlay_menu();
            self.apply_preview_menu(c, false);
        }
        let trusted = c.accessibility_trusted();
        let snapshot = self.refresh_menu_snapshot(c, trusted);
        self.refresh_quick_panel(c, false);
        self.refresh_first_run(c, trusted);
        if !self
            .ivars()
            .window
            .get()
            .is_some_and(|window| window.isVisible() && !window.isMiniaturized())
        {
            return;
        }
        let preparing_permissions = self.ivars().permission_rx.borrow().is_some();
        let returning_to_input = self.ivars().pending_hotkey.borrow().is_some();
        self.refresh_permission_preferences(c, trusted);
        let recording = c.state.phase == Phase::Recording;
        let state_text = snapshot.state;
        let shortcut = snapshot.shortcut.as_str();
        let mode = self.ivars().shortcut_mode.get();
        let shortcut_instruction = mode.instruction();
        let hotkey_failed = self.ivars().hotkey_error.borrow().is_some();
        let idle = snapshot.idle;
        if let Some(history) = self.ivars().history_page.get() {
            history.refresh(c);
        }
        if let Some(overview) = self.ivars().overview_page.get() {
            overview.refresh(c);
        }
        if let Some(sources) = self.ivars().source_page.get()
            && !sources.isHiddenOrHasHiddenAncestor()
        {
            sources.refresh(c, idle);
        }
        for button in [
            self.ivars().text_processing_settings.get(),
            self.ivars().dictionary_settings.get(),
            self.ivars().preset_settings.get(),
            self.ivars().app_rules_settings.get(),
        ]
        .into_iter()
        .flatten()
        {
            button.setEnabled(idle);
        }
        if let Some(button) = self.ivars().manage_models.get() {
            button.setEnabled((idle && !c.discovering()) || self.ivars().managing_models.get());
        }
        self.refresh_source_preference(c);
        self.refresh_fallback_panel(c, idle);
        if let Some(page) = self.ivars().dictation_result.get() {
            let release_notice = c.audio_release_notice();
            let capture_stage = c.capture_stage();
            let receipt = c.gui_dictation_receipt();
            let diagnostics = c.gui_dictation_diagnostics();
            let origin = c.visible_transcript.map(|source| match source {
                crate::controller::VisibleTranscript::Preview(generation) => {
                    dictation_page::TranscriptOrigin {
                        generation,
                        final_text: false,
                        incomplete: false,
                    }
                }
                crate::controller::VisibleTranscript::Final(generation) => {
                    dictation_page::TranscriptOrigin {
                        generation,
                        final_text: true,
                        incomplete: false,
                    }
                }
                crate::controller::VisibleTranscript::Incomplete(generation) => {
                    dictation_page::TranscriptOrigin {
                        generation,
                        final_text: true,
                        incomplete: true,
                    }
                }
            });
            let context = c.gui_result_context();
            let activity_title = release_notice
                .or_else(|| capture_stage.map(|stage| stage.title()))
                .or_else(|| {
                    (!c.state.can_start()
                        || preparing_permissions
                        || returning_to_input
                        || c.source_tests.busy())
                    .then_some(state_text)
                });
            let rule_title = c.active_app_rule().map(|rule| {
                let state = activity_title.unwrap_or(state_text);
                match c.active_app_source() {
                    Some((title, _)) => format!("{state} · {title} · {rule}"),
                    None => format!("{state} · {rule}"),
                }
            });
            let comparison = if self.settings_locked() || self.ivars().quitting.get() {
                None
            } else if c.comparison_offer().is_some() {
                Some(dictation_page::ComparisonAction::ChooseSecond)
            } else if c.comparison().is_some() && idle {
                Some(dictation_page::ComparisonAction::Show)
            } else {
                None
            };
            page.refresh_with_comparison(
                dictation_page::Snapshot {
                    attempt: receipt
                        .as_ref()
                        .map(|receipt| dictation_page::ResultDetails {
                            receipt,
                            progress: c.gui_delivery_progress(receipt),
                            diagnostics: diagnostics.as_ref(),
                            source: context.source.as_deref(),
                            target: context.target.as_deref(),
                        }),
                    retained: c
                        .retained_gui_result()
                        .map(|result| dictation_page::ResultDetails {
                            receipt: &result.receipt,
                            progress: None,
                            diagnostics: Some(&result.diagnostics),
                            source: result.context.source.as_deref(),
                            target: result.context.target.as_deref(),
                        }),
                    active_generation: c.state.generation(),
                    origin,
                    original: &c.transcript,
                    raw_available: c.raw_transcript.is_some(),
                    can_open_raw: idle,
                    shortcut: &format!(
                        "{shortcut}  {}",
                        if hotkey_failed {
                            "快捷键未注册"
                        } else {
                            shortcut_instruction
                        }
                    ),
                    activity: dictation_page::Activity {
                        title: rule_title.as_deref().or(activity_title),
                        source_issue: c.app_source_issue().or_else(|| {
                            c.audio_capture_fault().map(|fault| {
                                (
                                    crate::audio::capture_trace::failure_title(fault.stage),
                                    fault.message,
                                )
                            })
                        }),
                        recording,
                        can_toggle: !preparing_permissions
                            && !returning_to_input
                            && !self.settings_locked()
                            && (recording || (!c.busy() && release_notice.is_none())),
                        can_cancel: (c.busy() && !c.file_jobs.busy())
                            || returning_to_input
                            || (!self.settings_locked() && c.gui_fragment_retained()),
                        can_transcribe_fragment: !self.settings_locked()
                            && interrupted_dictation::FragmentPlan::read_gui(c).is_some(),
                        playing: c.is_playing_recording(),
                        playback_failed: c.playback_failed(),
                        can_discard: !self.settings_locked()
                            && !self.ivars().quitting.get()
                            && (c.gui_failed_recording().is_some()
                                || c.comparison_offer().is_some()),
                        retry_kept: c.retry_kept(),
                        can_retry: !self.settings_locked()
                            && !self.ivars().quitting.get()
                            && c.gui_failed_recording().is_some(),
                    },
                },
                c.failed_preview().is_some(),
                |generation| c.trace_id(generation),
                comparison,
            );
            page.update_supplement(if idle && !self.ivars().quitting.get() {
                c.supplement()
            } else {
                None
            });
        }
        if let Some(control) = self.ivars().automatic.get() {
            let state = if c.automatic {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            };
            if control.state() != state {
                control.setState(state);
            }
            if control.isEnabled() != idle {
                control.setEnabled(idle);
            }
        }
        if let Some(control) = self.ivars().recording_ready_cue_switch.get() {
            control.setEnabled(idle && !c.discovering());
        }
        self.refresh_language_preferences(c, idle);
        self.refresh_optional_shortcuts(idle);
        if let Some(label) = self.ivars().shortcut_feedback.get() {
            let notice = self.ivars().shortcut_notice.borrow();
            let text = notice.as_deref().unwrap_or(if hotkey_failed {
                "快捷键不可用，请换一组或点自定义。"
            } else {
                "选择预设，或点自定义后试按组合键。"
            });
            label.setStringValue(&NSString::from_str(text));
            label.setToolTip(Some(&NSString::from_str(&c.message)));
        }
        if let Some(control) = self.ivars().shortcut_mode_control.get() {
            if control.indexOfSelectedItem() != mode.index() {
                control.selectItemAtIndex(mode.index());
            }
            if control.isEnabled() != idle {
                control.setEnabled(idle);
            }
        }
        if let Some(control) = self.ivars().shortcut.get() {
            let selected = self.ivars().shortcut_binding.get().preset_index();
            if let Some(item) = control.itemAtIndex(2) {
                let title = if selected == 2 {
                    format!("{shortcut} · 自定义…")
                } else {
                    "自定义…".into()
                };
                if item.title().to_string() != title {
                    item.setTitle(&NSString::from_str(&title));
                }
            }
            if control.indexOfSelectedItem() != selected {
                control.selectItemAtIndex(selected);
            }
            control.setToolTip(Some(&NSString::from_str(if hotkey_failed {
                "快捷键未注册，请选择另一组。"
            } else {
                shortcut_instruction
            })));
            if control.isEnabled() != idle {
                control.setEnabled(idle);
            }
        }
    }
}
fn symbol_image(name: &str, size: f64) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let configuration =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(size, unsafe {
            NSFontWeightRegular
        });
    let image = image
        .imageWithSymbolConfiguration(&configuration)
        .unwrap_or(image);
    image.setTemplate(true);
    image.setSize(NSSize::new(size, size));
    Some(image)
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn run() {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    match voiceport_control::acceptance::parse(&raw, test_build::active()) {
        Ok(Some((run_id, []))) => {
            if let Err(error) = acceptance::run(run_id) {
                eprintln!("VoicePort Acceptance: {error}");
                std::process::exit(1);
            }
            return;
        }
        Ok(None)
            if raw
                .first()
                .is_some_and(|arg| arg == "--apply-staged-update")
                && raw[1..]
                    .iter()
                    .any(|arg| arg == voiceport_control::acceptance::FLAG) =>
        {
            eprintln!("VoicePort: invalid acceptance startup arguments.");
            std::process::exit(2);
        }
        Ok(None) => {}
        _ => {
            eprintln!("VoicePort: invalid acceptance startup arguments.");
            std::process::exit(2);
        }
    }
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if let Some((mode, args)) = arguments.split_first()
        && mode == "--apply-staged-update"
    {
        if let Err(error) = crate::app_update::apply(args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(debug_assertions)]
    if let [flag, directory] = arguments.as_slice()
        && flag == "--device-fixture"
    {
        let mtm = MainThreadMarker::new().expect("fixture starts on the main thread");
        objc2::rc::autoreleasepool(|_| {
            microphone::fixture::run(mtm, std::path::Path::new(directory))
        });
        return;
    }
    #[cfg(debug_assertions)]
    if let [flag, directory, rest @ ..] = arguments.as_slice()
        && matches!(
            flag.as_str(),
            "--quick-panel-fixture" | "--quick-panel-readiness-fixture" | "--history-fixture"
        )
        && rest.len() <= 1
    {
        let mtm = MainThreadMarker::new().expect("fixture starts on the main thread");
        objc2::rc::autoreleasepool(|_| {
            quick_panel::fixture::run(
                mtm,
                std::path::Path::new(directory),
                rest.first().map(std::path::Path::new),
                flag == "--quick-panel-readiness-fixture",
                flag == "--history-fixture",
            )
        });
        return;
    }
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "{} Rust macOS\n  --show-window             Explicitly open results and settings (skip the first-run window)\n  --show-models             Open the local speech model library\n  --smoke-test              Build menu and exit without recording or network\n  --check-input-permission  Print input authorization JSON for this execution context\n  --diagnose-input          Inspect focused input metadata without writing\n  --input-self-test         Write fixed text only to the dedicated development fixture\n  --help                   Show this help",
            test_build::application_name()
        );
        return;
    }
    if arguments.iter().any(|a| {
        !matches!(
            a.as_str(),
            "--smoke-test"
                | "--check-input-permission"
                | "--show-window"
                | "--show-models"
                | "--diagnose-input"
                | "--input-self-test"
        )
    }) {
        eprintln!("Unknown option; use --help");
        std::process::exit(2);
    }
    let mtm = MainThreadMarker::new().expect("VoicePort starts on the main thread");
    if arguments
        .iter()
        .any(|a| a == "--diagnose-input" || a == "--input-self-test")
    {
        let report = if arguments.iter().any(|a| a == "--input-self-test") {
            Delivery::input_self_test()
        } else {
            Delivery::diagnose_input()
        };
        println!("{report}");
        return;
    }
    if arguments.iter().any(|a| a == "--check-input-permission") {
        let bundle = NSBundle::mainBundle();
        let version = bundle
            .objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))
            .and_then(|o| o.downcast::<NSString>().ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
        let (microphone, speech) = crate::audio::Recorder::permission_status();
        println!(
            "{}",
            serde_json::json!({"accessibilityTrusted":Delivery::trusted(),"secureInput":Delivery::secure_input(),"microphone":microphone,"speech":speech,"bundlePath":bundle.bundlePath().to_string(),"version":version,"implementation":"rust"})
        );
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let smoke = arguments.iter().any(|a| a == "--smoke-test");
    // A menu bar utility can still present a normal settings window without
    // occupying the Dock or replacing the foreground app's application menu.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm);
    delegate
        .ivars()
        .show_window_on_launch
        .set(arguments.iter().any(|a| a == "--show-window"));
    delegate
        .ivars()
        .show_models_on_launch
        .set(arguments.iter().any(|a| a == "--show-models"));
    if smoke {
        delegate.build_menu();
        println!("VoicePort Rust app launched: menu ready, no recording or network");
        return;
    }
    if let Err(response) = delegate.start_control() {
        if let Some(error) = response.error {
            eprintln!("VoicePort control: {}: {}", error.code, error.message);
        }
        std::process::exit(1);
    }
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    delegate.initialize();
    app.run();
    if let Some(timer) = delegate.ivars().timer.get() {
        timer.invalidate();
    }
}
