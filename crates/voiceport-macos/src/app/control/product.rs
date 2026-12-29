use super::{Control, Pending, Response, busy, err, missing};
use crate::{
    app::{
        Delegate, microphone, model_manager, source_manager::destination::Destination,
        status_overlay, workbench,
    },
    controller::{Controller, VisibleTranscript},
    dictation_app_rules::AppRuleSelection,
    dictation_dictionary::{format_rules, parse_rules},
    dictation_output::{OutputPipeline, OutputRules},
    dictation_workflows::{Preset, Workflows},
    local_models::SessionSource,
    model_library::ALL_MODELS as MODELS,
    shortcut::{Shortcut, ShortcutMode},
};
use objc2::DefinedClass;
use objc2_foundation::NSBundle;
use serde_json::{Value, json};
use voiceport_control::{
    AppRulesRequest, DictionaryRequest, FirstRunCheck, FirstRunStep, MicrophoneRequest, OutputRule,
    Page, PreferencesRequest, RecordingMode, ScenesRequest, ShortcutRequest, TranscriptionState,
    UpdateRequest,
};

pub(super) struct ScenePlan {
    id: String,
    preset: Preset,
    source: SessionSource,
    app_rules_enabled: bool,
    expires: std::time::Instant,
}

impl ScenePlan {
    fn snapshot(&self, state: &str) -> Value {
        let destination = Destination::for_session(&self.source);
        json!({
            "operation": self.id, "state": state, "scene": self.preset,
            "destination": destination.summary(), "destination_details": destination.details(),
            "requires_accept_upload": destination.requires_confirmation(),
            "suspends_app_matching": self.app_rules_enabled,
        })
    }
}

pub(super) enum Window {
    Page(Page),
    FirstRun(FirstRunStep),
    FirstRunStart(FirstRunCheck),
    Update(UpdateRequest),
    ApplyScene(String),
}

impl Delegate {
    pub(super) fn show_control_window(&self, window: Window, pending: Pending) {
        if pending.expired() {
            return pending.respond(err("timeout", "Request expired before opening the window."));
        }
        let page = match window {
            Window::ApplyScene(name) => {
                pending.respond(user_action(Page::Scenes, "confirm_scene_destination"));
                self.confirm_named_scene(&name);
                return;
            }
            Window::Update(request) => {
                pending.respond(self.control_update(request));
                return;
            }
            Window::FirstRunStart(check) => {
                pending.respond(self.start_first_run_check(check));
                return;
            }
            Window::FirstRun(step) => {
                self.show_first_run_checks();
                let next = match step {
                    FirstRunStep::Permissions => "review_and_use_native_permission_controls",
                    FirstRunStep::Input => "click_run_input_check_in_self_check_panel",
                    FirstRunStep::Trial => "start_and_stop_transcription_trial_with_microphone",
                    FirstRunStep::Practice => "focus_practice_control_and_press_space",
                };
                let mut response = user_action(Page::FirstRun, next);
                response.data["step"] = json!(step);
                response.data["readback"] = json!("first-run status");
                pending.respond(response);
                return;
            }
            Window::Page(page) => page,
        };
        let response = match page {
            Page::Result | Page::Settings => {
                self.show_window();
                self.select_page(matches!(page, Page::Settings));
                shown(page)
            }
            Page::Shortcut => {
                pending.respond(user_action(page, "record_and_save_shortcut"));
                self.open_shortcut_recorder();
                return;
            }
            Page::FirstRun | Page::Permissions => {
                self.show_first_run_checks();
                user_action(page, "use_first_run_permission_or_input_controls")
            }
            Page::Models => {
                let existing = self.ivars().model_manager.borrow().clone();
                match existing {
                    Some(manager) => manager.bring_forward(),
                    None => {
                        if model_manager::show(self).is_err() {
                            return pending.respond(err(
                                "invalid_state",
                                "The model manager could not be opened.",
                            ));
                        }
                    }
                }
                user_action(page, "choose_native_model_operation")
            }
            Page::Sources => {
                self.open_source_manager();
                if self.ivars().source_manager.borrow().is_none() {
                    err("invalid_state", "The source manager could not be opened.")
                } else {
                    shown(page)
                }
            }
            Page::SourceTests => {
                crate::app::source_probes::show(self);
                user_action(page, "choose_and_approve_source_test")
            }
            Page::Microphone => {
                self.show_workbench_page(workbench::Page::Device);
                shown(page)
            }
            Page::QuickPanel => {
                self.show_quick_panel();
                shown(page)
            }
            Page::File => {
                self.show_file_transcription();
                user_action(page, "choose_audio_file")
            }
            Page::History => {
                self.show_workbench_page(workbench::Page::History);
                shown(page)
            }
            Page::Updates => {
                self.show_workbench_page(workbench::Page::Updates);
                shown(page)
            }
            Page::Diagnostics => {
                self.show_workbench_page(workbench::Page::Diagnostics);
                shown(page)
            }
            Page::Dictionary | Page::Scenes | Page::AppRules => {
                pending.respond(user_action(page, "complete_native_dialog"));
                match page {
                    Page::Dictionary => self.show_dictionary(),
                    Page::Scenes => self.show_presets(),
                    Page::AppRules => self.show_app_rules(),
                    _ => unreachable!(),
                }
                return;
            }
        };
        pending.respond(response);
    }

    pub(super) fn control_shortcut(&self, request: ShortcutRequest, locked: bool) -> Response {
        let binding = |shortcut: Shortcut| {
            json!({
                "label": shortcut.label(), "key_code": shortcut.key_code(),
                "modifiers": shortcut.modifiers(),
            })
        };
        let current = || {
            json!({
                "binding": binding(self.ivars().shortcut_binding.get()),
                "registration": self.hotkey_registration(),
                "presets": {
                    "default": binding(Shortcut::DEFAULT),
                    "alternative": binding(Shortcut::ALTERNATIVE),
                },
            })
        };
        let (input, confirm) = match request {
            ShortcutRequest::Get => return Response::ok(current()),
            ShortcutRequest::Validate { binding } => (binding, None),
            ShortcutRequest::Set { binding, confirm } => (binding, Some(confirm)),
        };
        let failure = |code, message| {
            let mut response = err(code, message);
            response.data = current();
            response
        };
        let candidate = match Shortcut::parse_binding(&input) {
            Ok(candidate) => candidate,
            Err(message) => return failure("invalid_request", message),
        };
        let Some(confirm) = confirm else {
            let mut data = current();
            data["candidate"] = binding(candidate);
            data["state"] = json!("validated");
            return Response::ok(data);
        };
        if !confirm {
            let mut response = failure(
                "confirmation_required",
                "Confirm the shortcut change with --confirm.",
            );
            response.data["candidate"] = binding(candidate);
            return response;
        }
        if locked {
            return failure("busy", "The current App operation blocks shortcut changes.");
        }
        match self.finish_shortcut_change(Some(candidate)) {
            Ok(()) => {
                let mut data = current();
                data["state"] = json!("applied");
                Response::ok(data)
            }
            Err(message) => failure("shortcut_registration_failed", &message),
        }
    }

    pub(super) fn control_preferences(
        &self,
        c: &mut Controller,
        request: PreferencesRequest,
    ) -> Response {
        match request {
            PreferencesRequest::Get => {}
            PreferencesRequest::Language { language } => {
                if !voiceport_core::language::supported(&language) {
                    return err("invalid_request", "Unsupported speech language code.");
                }
                let selected = c.catalog.snapshot(&c.source_id);
                if !selected
                    .as_ref()
                    .map_or(true, |source| source_allows(source, &language))
                {
                    return err(
                        "invalid_config",
                        "The selected source does not support that language.",
                    );
                }
                self.set_language(c, language);
            }
            PreferencesRequest::AutomaticInput { enabled } => self.set_automatic_input(c, enabled),
            PreferencesRequest::StatusOverlay { enabled } => status_overlay::set_enabled(enabled),
            PreferencesRequest::RecordingReadyCue { enabled } => {
                self.set_recording_ready_cue(enabled)
            }
            PreferencesRequest::RecordingMode { mode } => self.set_shortcut_mode(match mode {
                RecordingMode::Toggle => ShortcutMode::Toggle,
                RecordingMode::Hold => ShortcutMode::Hold,
            }),
        }
        Response::ok(json!({
            "source": c.source_id, "language": language_code(&c.language),
            "languages": voiceport_core::language::LANGUAGES.iter().map(|(code, label)| json!({"code": language_code(code), "label":label})).collect::<Vec<_>>(),
            "automatic_input": c.automatic, "status_overlay": status_overlay::enabled(),
            "recording_mode": self.ivars().shortcut_mode.get().preference(),
            "recording_ready_cue": self.recording_ready_cue_enabled(),
            "shortcut": {"label": self.ivars().shortcut_binding.get().label(), "registration": self.hotkey_registration()},
        }))
    }

    pub(super) fn begin_microphone_inventory(
        &self,
        control: &mut Control,
        c: &Controller,
        pending: Pending,
        select: Option<String>,
    ) {
        if control.microphone_inventory.is_some() || c.audio_input_busy() {
            pending.respond(busy());
            return;
        }
        match c.read_microphones() {
            Ok(query) => {
                control.microphone_inventory = Some(MicrophoneInventory {
                    pending,
                    query,
                    select,
                    generation: c.state.generation(),
                    preferred: c.microphone_uid.clone(),
                })
            }
            Err(_) => pending.respond(err(
                "device_error",
                "Could not enumerate microphone devices.",
            )),
        }
    }

    pub(super) fn poll_microphone_inventory(&self, control: &mut Control) {
        let Some(inventory) = &control.microphone_inventory else {
            return;
        };
        let expired = inventory.pending.expired();
        let result = if expired {
            None
        } else {
            inventory.query.poll()
        };
        if !expired && result.is_none() {
            return;
        }
        let inventory = control.microphone_inventory.take().unwrap();
        let reply = if expired {
            err(
                "timeout",
                "Request expired while reading microphone devices.",
            )
        } else if let Some(Ok(devices)) = result {
            let mut reply = busy();
            self.with_controller(|c| {
                if let Some(uid) = inventory.select {
                    if self.ivars().quitting.get() || c.busy() || self.settings_locked()
                        || control.preparing() || self.ivars().permission_rx.borrow().is_some()
                        || self.ivars().pending_hotkey.borrow().is_some()
                        || !c.state.accepts(inventory.generation) || c.microphone_uid != inventory.preferred
                    {
                        return;
                    }
                    if !devices.iter().any(|device| device.uid == uid) {
                        reply = missing();
                        return;
                    }
                    microphone::set_preference(c, Some(uid));
                    reply = microphone_status(c, control.microphone_operation.as_deref());
                } else {
                    reply = Response::ok(json!({
                        "devices": devices.iter().map(|d| json!({"uid":d.uid,"name":d.name,"label":d.label()})).collect::<Vec<_>>(),
                        "preferred_uid": c.microphone_uid,
                    }));
                }
            });
            reply
        } else {
            err("device_error", "Could not enumerate microphone devices.")
        };
        inventory.pending.respond(reply);
    }

    pub(super) fn control_microphone(
        &self,
        control: &mut Control,
        c: &mut Controller,
        request: MicrophoneRequest,
        locked: bool,
    ) -> Response {
        use MicrophoneRequest::*;
        match request {
            Status => microphone_status(c, control.microphone_operation.as_deref()),
            TestStop { operation } => {
                if control.microphone_operation.as_deref() != Some(&operation) {
                    return missing();
                }
                if c.microphone_test_id() == Some(operation.as_str()) {
                    c.stop_microphone_test();
                }
                microphone_status(c, Some(&operation))
            }
            _ if locked
                || c.busy()
                || c.audio_input_busy()
                || control.microphone_inventory.is_some() =>
            {
                busy()
            }
            Select { uid: None } => {
                microphone::set_preference(c, None);
                microphone_status(c, control.microphone_operation.as_deref())
            }
            List | Select { uid: Some(_) } => {
                unreachable!("inventory requests are dispatched separately")
            }
            TestStart { confirm } => {
                if !confirm {
                    return err(
                        "confirmation_required",
                        "Confirm the local microphone level test.",
                    );
                }
                if c.capture_permission_status().0 != "authorized" {
                    return err(
                        "permission_denied",
                        "Allow VoicePort microphone access in the first-run panel before testing.",
                    );
                }
                let Some(trace_id) = c.start_microphone_test() else {
                    return busy();
                };
                let Some(operation) = c.microphone_test_id() else {
                    let mut response =
                        err("device_error", "Could not start the microphone level test.");
                    response.data = json!({"trace_id": trace_id});
                    return response;
                };
                control.microphone_operation = Some(operation.into());
                microphone_status(c, Some(operation))
            }
        }
    }

    pub(super) fn control_dictionary(
        &self,
        control: &mut Control,
        c: &mut Controller,
        request: DictionaryRequest,
    ) -> Response {
        match request {
            DictionaryRequest::Show => {}
            DictionaryRequest::Set { rules, enabled } => {
                if rules.len() > 24_000 {
                    return err("invalid_config", "Dictionary exceeds the CLI input limit.");
                }
                let Ok(rules) = parse_rules(&rules) else {
                    return err(
                        "invalid_config",
                        "Invalid dictionary rules. Use one original → replacement pair per line. Put [整句] on its own line before a whole phrase.",
                    );
                };
                let mut next = c.workflows.clone();
                next.replace_rules(rules);
                next.dictionary_enabled = enabled;
                if self.commit_workflows(c, next).is_err() {
                    return err("invalid_config", "Could not save dictionary settings.");
                }
            }
            DictionaryRequest::Preview { text } => {
                return output_preview(&c.workflows, &text, false);
            }
            DictionaryRequest::OutputPreview { text } => {
                return output_preview(&c.workflows, &text, true);
            }
            DictionaryRequest::TextProcessingShow => return text_processing_status(c),
            DictionaryRequest::TextProcessingOpenAi {
                accept_text_upload: false,
            } => {
                return err(
                    "confirmation_required",
                    "OpenAI receives full GUI transcripts after removal of any configured trailing stop phrase, except for local whole-phrase matches. Explicit text upload consent is required.",
                );
            }
            DictionaryRequest::TextProcessingLocal
            | DictionaryRequest::TextProcessingOpenAi {
                accept_text_upload: true,
            } => {
                let enable = matches!(request, DictionaryRequest::TextProcessingOpenAi { .. });
                return match self.set_text_processing(c, enable, "") {
                    Ok(()) => text_processing_status(c),
                    Err(error) => err("invalid_config", &error),
                };
            }
            DictionaryRequest::OutputShow => {
                return Response::ok(json!(c.workflows.output_rules));
            }
            DictionaryRequest::OutputSet { rule, enabled } => {
                let mut next = c.workflows.clone();
                match rule {
                    OutputRule::TrimEdges => next.output_rules.trim_edges = enabled,
                    OutputRule::NormalizeNewlines => next.output_rules.normalize_newlines = enabled,
                }
                if self.commit_workflows(c, next).is_err() {
                    return err("invalid_config", "Could not save output settings.");
                }
                return Response::ok(json!(c.workflows.output_rules));
            }
            request => return self.control_dictionary_exchange(control, c, request),
        }
        let response = Response::ok(json!({
            "enabled":c.workflows.dictionary_enabled,
            "rules":format_rules(&c.workflows.rules),
            "stage":"post_transcription",
        }));
        if serde_json::to_vec(&response)
            .is_ok_and(|data| data.len() <= voiceport_control::MAX_FRAME)
        {
            response
        } else {
            err(
                "frame_too_large",
                "Read the saved rules with dictionary show --offset 0, then follow next_offset and revision.",
            )
        }
    }

    pub(super) fn control_app_rules(
        &self,
        c: &mut Controller,
        request: AppRulesRequest,
        deadline: std::time::Instant,
    ) -> Response {
        match request {
            AppRulesRequest::List => return Response::ok(json!(c.workflows.app_rules)),
            AppRulesRequest::Preview { bundle_id } => {
                return app_rule_preview(c, bundle_id.as_deref());
            }
            AppRulesRequest::LocalSource { bundle_id } => {
                return app_rule_local_source(c, &bundle_id);
            }
            AppRulesRequest::SetLocalSource {
                bundle_id,
                scene,
                enabled,
                confirm,
            } => {
                let failure = |code, message| {
                    let mut reply = err(code, message);
                    reply.data = app_rule_local_source(c, &bundle_id).data;
                    reply
                };
                if !confirm {
                    return failure(
                        "confirmation_required",
                        "Confirm the local-model preference for this bundle and scene with --confirm.",
                    );
                }
                let mut next = c.workflows.clone();
                if let Err(message) = next.app_rules.set_local_source(
                    &bundle_id,
                    &scene,
                    enabled,
                    &next.presets,
                    &c.catalog,
                ) {
                    return failure("invalid_config", &message);
                }
                if std::time::Instant::now() >= deadline {
                    return failure(
                        "timeout",
                        "Request expired before saving the local-model preference.",
                    );
                }
                return match self.commit_workflows(c, next) {
                    Ok(()) => app_rule_local_source(c, &bundle_id),
                    Err(message) => err("invalid_config", &message),
                };
            }
            AppRulesRequest::Match { bundle_id } => {
                let rules = &c.workflows.app_rules;
                let (selection, scene) =
                    match rules.selection(bundle_id.as_deref(), &c.workflows.presets) {
                        AppRuleSelection::Global => ("global", None),
                        AppRuleSelection::Application { preset, .. } => {
                            ("scene", Some(preset.name.as_str()))
                        }
                        AppRuleSelection::MissingLocalScene(name) => ("scene", Some(name)),
                        AppRuleSelection::Manual(name) => ("manual", Some(name)),
                    };
                return Response::ok(json!({
                    "enabled": rules.enabled,
                    "selection": selection,
                    "scene": scene,
                }));
            }
            _ => {}
        }
        let mut next = c.workflows.clone();
        match request {
            AppRulesRequest::Enable { enabled } => {
                if let Err(message) = next
                    .app_rules
                    .set_enabled(enabled, &next.presets, &c.catalog)
                {
                    return err("invalid_config", &message);
                }
            }
            AppRulesRequest::Set { bundle_id, scene } => {
                if let Err(message) = next.app_rules.assign(&bundle_id, &scene, &next.presets) {
                    return err("invalid_config", &message);
                }
            }
            AppRulesRequest::Remove { bundle_id } => {
                if !next.app_rules.remove(&bundle_id) {
                    return missing();
                }
            }
            _ => unreachable!("readback and opted-in writes return earlier"),
        }
        if std::time::Instant::now() >= deadline {
            return err(
                "timeout",
                "Application output rules request expired before saving.",
            );
        }
        if self.commit_workflows(c, next).is_err() {
            return err("invalid_config", "Could not save application output rules.");
        }
        Response::ok(json!(c.workflows.app_rules))
    }

    pub(super) fn control_scenes(
        &self,
        control: &mut Control,
        c: &mut Controller,
        request: ScenesRequest,
    ) -> Response {
        let mut next = c.workflows.clone();
        match request {
            ScenesRequest::List => return Response::ok(json!({"scenes":next.presets})),
            ScenesRequest::Add {
                name,
                source,
                language,
                dictionary_enabled,
            } => {
                let preset = Preset {
                    name,
                    source_id: source,
                    language,
                    dictionary_enabled,
                    output_rules: next.output_rules,
                };
                if preset.source(&c.catalog).is_err() || next.add_preset(preset).is_err() {
                    return err(
                        "invalid_config",
                        "Scene has an invalid name, unavailable source, unsupported language, duplicate name or exceeds the scene limit.",
                    );
                }
            }
            ScenesRequest::Remove { name, confirm } => {
                let Some(index) = next.presets.iter().position(|preset| preset.name == name) else {
                    return missing();
                };
                if !confirm {
                    return err(
                        "confirmation_required",
                        "Confirm removal of the named scene with --confirm.",
                    );
                }
                next.remove_preset(index);
            }
            ScenesRequest::Preview { name } => {
                let Some(preset) = next.presets.iter().find(|preset| preset.name == name) else {
                    return missing();
                };
                let source = match preset.source(&c.catalog) {
                    Ok(source) => source,
                    Err(message) => return err("invalid_config", &message),
                };
                let plan = ScenePlan {
                    id: uuid::Uuid::new_v4().to_string(),
                    preset: preset.clone(),
                    source,
                    app_rules_enabled: next.app_rules.enabled,
                    expires: std::time::Instant::now() + std::time::Duration::from_secs(300),
                };
                let reply = Response::ok(plan.snapshot("preview"));
                control.scene_plan = Some(plan);
                return reply;
            }
            ScenesRequest::ApplyPlan {
                operation,
                confirm,
                accept_upload,
            } => {
                let Some(plan) = control
                    .scene_plan
                    .as_ref()
                    .filter(|plan| plan.id == operation)
                else {
                    return missing();
                };
                if plan.expires <= std::time::Instant::now()
                    || next.app_rules.enabled != plan.app_rules_enabled
                    || !next.presets.contains(&plan.preset)
                    || plan.preset.source(&c.catalog).as_ref() != Ok(&plan.source)
                {
                    control.scene_plan = None;
                    return scene_failure(
                        c,
                        "invalid_state",
                        "Scene or source changed or the preview expired. Create a new preview.",
                    );
                }
                let destination = Destination::for_session(&plan.source);
                if matches!(
                    destination,
                    Destination::Unknown | Destination::HttpNotConfigured
                ) {
                    let mut response = err(
                        "invalid_config",
                        "VoicePort could not determine the audio destination. Review the source settings before applying this scene.",
                    );
                    response.data = plan.snapshot("preview");
                    response.data["next"] = json!("app open sources");
                    return response;
                }
                if !confirm || (destination.requires_confirmation() && !accept_upload) {
                    let mut response = err(
                        "confirmation_required",
                        "Confirm this scene with --confirm and acknowledge an external audio destination with --accept-upload.",
                    );
                    response.data = plan.snapshot("preview");
                    return response;
                }
                let plan = control.scene_plan.take().unwrap();
                return match Self::commit_preset(
                    c,
                    &plan.preset,
                    &plan.source,
                    next,
                    &self.workflow_defaults(),
                ) {
                    Ok(()) => Response::ok(plan.snapshot("applied")),
                    Err(message) => scene_failure(c, "invalid_config", &message),
                };
            }
            ScenesRequest::Apply { .. } => unreachable!("handled as a named native confirmation"),
        }
        if self.commit_workflows(c, next).is_err() {
            return err("invalid_config", "Could not save scenes.");
        }
        Response::ok(json!({"scenes":c.workflows.presets}))
    }
}

fn app_rule_local_source(c: &Controller, bundle_id: &str) -> Response {
    let Some(row) = c
        .workflows
        .app_rules
        .rows()
        .find(|row| row.bundle_id == bundle_id)
    else {
        return missing();
    };
    Response::ok(json!({
        "bundle_id": row.bundle_id, "scene": row.scene, "local_source": row.local_source,
        "effective": app_rule_preview(c, Some(bundle_id)).data,
    }))
}

fn app_rule_preview(c: &Controller, bundle_id: Option<&str>) -> Response {
    let rules = &c.workflows.app_rules;
    let own_id = NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|id| id.to_string());
    let (selection, scene, source, language, local) = match rules.selection(
        bundle_id.filter(|id| Some(*id) != own_id.as_deref()),
        &c.workflows.presets,
    ) {
        AppRuleSelection::Global => ("global", None, &c.source_id, &c.language, None),
        AppRuleSelection::Manual(name) => ("manual", Some(name), &c.source_id, &c.language, None),
        AppRuleSelection::Application {
            preset,
            local_source: false,
        } => (
            "scene",
            Some(preset.name.as_str()),
            &c.source_id,
            &c.language,
            None,
        ),
        AppRuleSelection::Application {
            preset,
            local_source: true,
        } => (
            "scene",
            Some(preset.name.as_str()),
            &preset.source_id,
            &preset.language,
            Some(preset),
        ),
        AppRuleSelection::MissingLocalScene(name) => {
            return Response::ok(json!({
                "enabled": rules.enabled, "selection": "scene", "scene": name,
                "state": "unavailable", "reason": "missing_local_scene",
                "source": null, "language": null, "destination": null,
            }));
        }
    };
    let resolved = match local {
        Some(preset) => preset
            .app_local_model(&c.catalog)
            .map(SessionSource::Local)
            .map_err(|(_, message)| message),
        None => c.catalog.snapshot(source),
    }
    .and_then(|source| {
        if let SessionSource::Local(model) = &source {
            model.validate()?;
            if model.managed
                && let Some(definition) = MODELS.iter().find(|entry| entry.kind == model.kind)
            {
                definition.validate_assets(&model.directory)?;
            }
        }
        Ok(source)
    });
    let issue = c
        .failed_app_rule()
        .filter(|issue| Some(issue.bundle_id.as_str()) == bundle_id);
    let state = match (&resolved, &issue) {
        (Err(_), _) if c.discovering() => "checking",
        (Err(_), _) | (_, Some(_)) => "unavailable",
        (Ok(SessionSource::Local(_)), None) => "requires_model_start_check",
        _ => "configured",
    };
    Response::ok(json!({
        "enabled": rules.enabled, "selection": selection, "scene": scene, "state": state,
        "source": source, "language": language_code(language),
        "reason": issue.map(|issue| issue.issue).or_else(|| resolved.as_ref().err().cloned()),
        "destination": resolved.ok().filter(|_| state != "unavailable").map(|source| destination_data(&Destination::for_session(&source))),
    }))
}

fn scene_failure(c: &Controller, code: &str, message: &str) -> Response {
    let mut response = err(code, message);
    response.data = json!({
        "source": c.source_id, "language": language_code(&c.language),
        "dictionary_enabled": c.workflows.dictionary_enabled, "output_rules": c.workflows.output_rules,
    });
    response
}

fn text_processing_status(c: &Controller) -> Response {
    use crate::text_processing::{ENDPOINT, MODEL, Policy};
    let mode = match c.text_processing {
        Policy::Local | Policy::Disabled { .. } => "local",
        Policy::OpenAi { .. } => "openai",
        Policy::Invalid => "invalid",
    };
    Response::ok(json!({
        "mode":mode, "key_configured":c.text_processing.reference().is_some(),
        "openai_endpoint":ENDPOINT, "model":MODEL,
        "scope":"gui_dictation_and_retry", "sends_full_transcript":mode=="openai"
    }))
}

fn output_preview(workflows: &Workflows, text: &str, staged: bool) -> Response {
    if text.len() > 24_000 {
        return err(
            "invalid_request",
            "Dictionary preview exceeds the input limit.",
        );
    }
    let pipeline = if staged {
        workflows.output_for_session(workflows.dictionary_enabled, workflows.output_rules)
    } else {
        // Legacy preview tests the dictionary even when disabled for dictation.
        match OutputPipeline::compile(&workflows.rules, OutputRules::default()) {
            Ok(pipeline) => pipeline,
            Err(_) => return err("invalid_config", "Invalid saved dictionary rules."),
        }
    };
    let stages = pipeline.process_final(text);
    if stages.after_dictionary.len() > 32_000 {
        return err(
            "output_too_large",
            "Dictionary preview exceeds the output limit.",
        );
    }
    if staged {
        Response::ok(json!({
            "original": stages.original,
            "after_dictionary": stages.after_dictionary,
            "text": stages.final_text(),
            "changed": stages.final_text() != text,
        }))
    } else {
        Response::ok(json!({"text":stages.final_text(), "changed":stages.final_text() != text}))
    }
}

#[cfg(test)]
#[test]
fn dictation_output_preview_respects_toggle_and_preserves_legacy_shape() {
    let mut workflows = Workflows {
        rules: parse_rules("vp → VoicePort").unwrap(),
        output_rules: OutputRules {
            trim_edges: true,
            normalize_newlines: true,
            ..Default::default()
        },
        ..Workflows::default()
    };
    let sample = "\r\n vp\r\n\r\n🙂 \r\n";
    let replaced = "\r\n VoicePort\r\n\r\n🙂 \r\n";
    assert_eq!(
        output_preview(&workflows, sample, false).data,
        json!({"text":replaced, "changed":true})
    );
    assert_eq!(
        output_preview(&workflows, sample, true).data,
        json!({"original":sample, "after_dictionary":sample, "text":"vp\n\n🙂", "changed":true})
    );
    workflows.dictionary_enabled = true;
    assert_eq!(
        output_preview(&workflows, sample, true).data,
        json!({"original":sample, "after_dictionary":replaced, "text":"VoicePort\n\n🙂", "changed":true})
    );
    let oversized_input = "a".repeat(24_001);
    assert_eq!(
        output_preview(&workflows, &oversized_input, true)
            .error
            .unwrap()
            .code,
        "invalid_request"
    );
    let expanded = format!("a → {}", "b".repeat(512));
    workflows.rules = parse_rules(&expanded).unwrap();
    assert_eq!(
        output_preview(&workflows, &"a ".repeat(100), true)
            .error
            .unwrap()
            .code,
        "output_too_large"
    );
}

#[cfg(all(test, debug_assertions))]
#[test]
fn without_history_blocks_cli_result_and_original_for_the_current_generation_only() {
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    let mut rig = SyntheticDictations::new();
    rig.controller.workflows.output_rules.trim_edges = true;
    for failed in [false, true] {
        let (generation, _) = rig.begin_without_history(false);
        if failed {
            rig.fail_text_processing(generation, " PRIVATE_TEXT ");
        } else {
            rig.finish(generation, " PRIVATE_TEXT ");
        }
        for original in [false, true] {
            let reply = gui_result(&rig.controller, generation, original);
            assert!(reply.data.is_null());
            assert_eq!(reply.error.unwrap().code, "not_found");
        }
    }
    let (next, _) = rig.begin(true, false);
    rig.finish(next, " normal ");
    assert_eq!(
        gui_result(&rig.controller, next, false).data["text"],
        "normal"
    );
    assert_eq!(
        gui_result(&rig.controller, next, true).data["text"],
        " normal "
    );
}

#[cfg(all(test, debug_assertions))]
#[test]
fn dictation_output_empty_result_does_not_expose_original_via_cli() {
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    let mut rig = SyntheticDictations::new();
    rig.controller.workflows.output_rules.trim_edges = true;
    let (generation, _) = rig.begin(true, false);
    rig.finish(generation, " \r\n\u{3000}");
    for original in [false, true] {
        let reply = gui_result(&rig.controller, generation, original);
        assert!(reply.error.is_none());
        assert_eq!(reply.data["empty"], true);
        assert_eq!(reply.data["text"], "");
    }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn text_processing_oversized_gui_result_preserves_failure_and_panel_guidance() {
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    for failed in [false, true] {
        let mut rig = SyntheticDictations::new();
        let (generation, _) = rig.begin(true, false);
        let raw = "原".repeat(10_667);
        if failed {
            rig.fail_text_processing(generation, &raw);
        } else {
            rig.finish(generation, &raw);
        }
        for original in [false, true] {
            let reply = gui_result(&rig.controller, generation, original);
            let error = reply.error.unwrap();
            assert_eq!(error.code, "output_too_large");
            assert!(error.message.contains("result panel"));
            assert_eq!(error.message.contains("文字整理失败"), failed);
            assert!(reply.data["text"].is_null());
            if failed {
                assert_eq!(reply.data["text_processing_error"], rig.controller.message);
                assert_eq!(reply.data["next"], "app open result");
            } else {
                assert!(reply.data.is_null());
            }
        }
    }
}

pub(super) fn capabilities() -> Response {
    let updates: &[&str] =
        if voiceport_core::test_build::active() || crate::acceptance::current().is_some() {
            &["status", "plan", "auto-check"]
        } else {
            &[
                "check",
                "status",
                "plan",
                "auto-check",
                "download",
                "install",
                "cancel-auto-install",
            ]
        };
    Response::ok(json!({
        "control_schema":voiceport_control::VERSION, "version":env!("CARGO_PKG_VERSION"),
        "user_scope":"effective_user", "platform":"macos",
        "app_update":updates,
        "shortcut":["get","validate","set"],
        "first_run":["status","check-input","open","trial","practice"],
        "gui_jobs":["list","dictation-result","dictation-retry","dictation-fragment","file-status","file-result","file-retry","batch-retry"],
        "text_processing":["show","local","openai"],
        "scenes_plan":["preview","apply-plan"],
        "app_rule_local_source":["preview","local-source"],
        "app_open_workbench":[Page::File, Page::History, Page::Updates, Page::Diagnostics],
        "history_overview":true,
        "history_filters":["query","delivery","application"],
        "history_pagination":{"offset":true,"default_limit":20,"max_limit":100},
        "dictionary_exchange":["import","import-preview","import-apply","import-cancel","export"],
        "dictionary_output":["show","set","preview"],
        "dictation_output":["copy-last","paste-last"],
        "dictation_recovery":["fragment","transcribe-fragment"],
        "groups":["app","status","sources","plugins","dictation","preferences","shortcut","first-run","gui-jobs","microphone","models","dictionary","scenes","app-rules","history","file"],
    }))
}

fn shown(page: Page) -> Response {
    Response::ok(json!({"shown":true,"page":page}))
}

fn user_action(page: Page, next: &str) -> Response {
    Response::ok(json!({"page":page,"state":"user_action_required","next":next}))
}

fn language_code(code: &str) -> &str {
    if code.is_empty() { "auto" } else { code }
}

fn source_allows(source: &SessionSource, language: &str) -> bool {
    match source {
        SessionSource::Local(model) => model.kind.supports_language(language),
        _ => true,
    }
}

pub(super) fn destination(c: &Controller, source_id: &str) -> Response {
    if !c.catalog.entries.iter().any(|entry| entry.id == source_id) {
        return missing();
    }
    let Ok(source) = c.catalog.snapshot(source_id) else {
        return err("invalid_config", "The source is disabled or unavailable.");
    };
    let descriptor = source.descriptor();
    let configuration = match &source {
        SessionSource::Plugin(snapshot) => Some(&snapshot.source),
        _ => None,
    };
    let destination = Destination::configured(Some(&descriptor), configuration);
    Response::ok(json!({
        "source":source_id, "destination":destination_data(&destination),
        "languages":voiceport_core::language::LANGUAGES.iter().filter(|(code, _)| source_allows(&source, code)).map(|(code, _)| language_code(code)).collect::<Vec<_>>(),
        "external_audio_possible": !matches!(destination, Destination::OnDevice),
    }))
}

pub(super) fn destination_data(destination: &Destination) -> Value {
    let (kind, origin) = match destination {
        Destination::OnDevice => ("on_device", None),
        Destination::ChatGpt => ("chatgpt", None),
        Destination::LoopbackHttp(origin) => ("loopback_http", Some(origin)),
        Destination::RemoteHttp(origin) => ("remote_http", Some(origin)),
        Destination::HttpNotConfigured => ("http_not_configured", None),
        Destination::ExternalProgram => ("external_program", None),
        Destination::Unknown => ("unknown", None),
    };
    json!({"kind":kind,"origin":origin})
}

pub(super) fn models(c: &Controller) -> Response {
    let entries: Vec<Value> = MODELS.iter().map(|model| {
        json!({"id":model.id, "name":model.name, "languages":model.languages, "bytes":model.bytes(),
            "read_only": model.kind.gguf(), "format": if model.kind.gguf() { "gguf" } else { "onnx" },
            "available":c.catalog.snapshot(model.id).is_ok(),"selected":c.source_id == model.id})
    }).collect();
    Response::ok(json!({"models":entries,"discovering":c.discovering()}))
}

pub(super) fn gui_result(c: &Controller, generation: u64, original: bool) -> Response {
    let Some(receipt) = c
        .gui_dictation_receipt()
        .filter(|r| r.generation == generation && c.state.generation() == generation)
    else {
        return missing();
    };
    if c.gui_result_context().without_history {
        return missing();
    }
    let text = match receipt.transcription {
        TranscriptionState::Empty => "",
        TranscriptionState::Completed if matches!(c.visible_transcript, Some(VisibleTranscript::Final(current) | VisibleTranscript::Incomplete(current)) if current == generation) => {
            if original {
                c.raw_transcript.as_deref().unwrap_or(&c.transcript)
            } else {
                &c.transcript
            }
        }
        _ => {
            return err(
                "invalid_state",
                "The requested GUI generation has no retained final result.",
            );
        }
    };
    let issue = &c.gui_result_context().text_issue;
    if text.len() > 32_000 {
        let panel = "Use the native result panel to read this long transcript.";
        if let Some(issue) = issue {
            let mut response = err(
                "output_too_large",
                &format!("文字整理失败。{issue} {panel}"),
            );
            response.data = json!({"text_processing_error":issue, "next":"app open result"});
            return response;
        }
        return err("output_too_large", panel);
    }
    Response::ok(
        json!({"generation":generation,"original":original,"text":text,"empty":text.is_empty(),"receipt":receipt,"incomplete":c.fragment_generation(generation),"text_processing_error":issue}),
    )
}

pub(super) struct MicrophoneInventory {
    pending: Pending,
    query: crate::audio::worker::Inventory,
    select: Option<String>,
    generation: u64,
    preferred: Option<String>,
}

fn microphone_status(c: &Controller, operation: Option<&str>) -> Response {
    let running = c.microphone_test_measuring();
    let owned = c.microphone_test_running() && c.microphone_test_id() == operation;
    let observed = c.last_microphone_test_id();
    Response::ok(json!({
        "preferred_uid":c.microphone_uid, "active_route":c.microphone_route(),
        "permission":c.capture_permission_status().0,
        "test":{
            "operation":operation, "running":owned && running, "pending":owned && !running, "device_in_test":running,
            "detail":c.microphone_test_detail(operation),
            "trace_id":c.microphone_test_trace_id(operation).map(|id| id.to_string()),
            "trace_write_failed":c.microphone_test_trace_write_failed(operation),
            "observed_operation":observed,
            "observed_trace_id":c.microphone_test_trace_id(observed).map(|id| id.to_string()),
            "observed_trace_write_failed":c.microphone_test_trace_write_failed(observed),
            "observed_detail":c.microphone_test_detail(observed),
            "fault":c.microphone_test_fault(observed),
            "startup_revalidated":c.microphone_test_revalidated(observed),
            "recorded":false,"uploaded":false
        },
    }))
}
