//! Main-thread IPC dispatch. Native Controller is never moved to a socket thread.
use super::{interrupted_dictation::FragmentPlan, *};
use crate::{
    local_models::SessionSource,
    plugins::{FieldKind, Manifest, Source, Store},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver},
};
use voiceport_control::{
    Action, AppRulesRequest, DictionaryRequest, FileRequest, FirstRunRequest, Page,
    PreferencesRequest, Response, ScenesRequest,
    readiness::Hotkey,
    transport::{Pending, Server},
};

mod dictionary;
mod files;
#[cfg(debug_assertions)]
mod fixture;
#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(super) use fixture::Defaults as FixtureDefaults;
#[cfg(debug_assertions)]
pub use fixture::{
    isolated_audio_start_regression, isolated_control_regression,
    isolated_dictionary_exchange_regression, isolated_history_restart_regression,
    isolated_performance_baseline, isolated_update_regression,
};
mod gui_jobs;
mod history;
mod models;
mod product;

#[derive(Default)]
pub(super) struct Control {
    pub server: Option<Server>,
    window: Option<(product::Window, Pending)>,
    gui_instance: std::cell::OnceCell<uuid::Uuid>,
    microphone_operation: Option<String>,
    microphone_inventory: Option<product::MicrophoneInventory>,
    history_search: Option<history::PendingSearch>,
    history_overview: Option<history::PendingOverview>,
    models: models::ModelControl,
    files: files::FileControl,
    dictionary_import: Option<dictionary::ProposedImport>,
    scene_plan: Option<product::ScenePlan>,
    background: Option<Receiver<Completed>>,
    operation: Option<Operation>,
    probe: Option<super::control_probes::ProbeOperation>,
}
impl Control {
    pub(super) fn preparing(&self) -> bool {
        self.background.is_some()
    }
    fn start_operation(
        &mut self,
        c: &mut Controller,
        source: SessionSource,
        language: String,
        sample: bool,
    ) -> Response {
        let plugin = matches!(source, SessionSource::Plugin(_));
        let accepted = if sample {
            c.test_pinned(source, language)
        } else {
            c.start_pinned(source, language, false)
        };
        let Some(generation) = accepted else {
            return err(
                "invalid_state",
                "Source and language could not start a new session; no recording or upload started.",
            );
        };
        let id = uuid::Uuid::new_v4().to_string();
        self.operation = Some(Operation {
            id: id.clone(),
            generation,
            cancelled: false,
            plugin,
            sample,
            result: None,
        });
        let mut data = json!({"operation":id,"state":phase(c.state.phase),"delivery":"none"});
        if !sample && let Some(capture) = c.audio_capture_status() {
            data["capture_attempt"] = json!(capture.attempt);
        }
        Response::ok(data)
    }
}
struct Operation {
    id: String,
    generation: u64,
    cancelled: bool,
    plugin: bool,
    sample: bool,
    result: Option<Response>,
}
impl Operation {
    fn has_retained_text(&self) -> bool {
        !self.sample
            && self
                .result
                .as_ref()
                .and_then(|response| response.data["text"].as_str())
                .is_some_and(|text| !text.trim().is_empty())
    }

    fn retry_available(&self, c: &Controller) -> bool {
        !self.cancelled
            && !self.sample
            && self.generation == c.state.generation()
            && c.can_retry_recording()
    }
    fn fragment_plan(&self, c: &Controller) -> Option<FragmentPlan> {
        if self.cancelled || self.sample {
            return None;
        }
        FragmentPlan::read(c).filter(|plan| plan.generation == self.generation)
    }

    fn fragment(&self, c: &Controller) -> Response {
        match self.fragment_plan(c) {
            Some(plan) => Response::ok(self.fragment_data(&plan)),
            None => err(
                "invalid_state",
                "No usable interrupted recording belongs to this operation.",
            ),
        }
    }

    fn fragment_data(&self, plan: &FragmentPlan) -> Value {
        json!({
            "operation":self.id, "generation":plan.generation, "state":"fragment_available",
            "source":plan.source, "source_name":plan.source_name, "language":plan.language,
            "destination":product::destination_data(&plan.destination),
            "requires_accept_upload":plan.destination.requires_confirmation(),
            "confirmation":plan.confirmation, "incomplete":true, "delivery":"none",
        })
    }

    fn transcribe_fragment(
        &mut self,
        c: &mut Controller,
        confirmation: &str,
        accept_upload: bool,
    ) -> Response {
        let Some(plan) = self.fragment_plan(c) else {
            return err(
                "invalid_state",
                "No usable interrupted recording belongs to this operation.",
            );
        };
        if confirmation != plan.confirmation {
            return err(
                "invalid_state",
                "This confirmation does not match the retained recording.",
            );
        }
        if plan.destination.requires_confirmation() && !accept_upload {
            let mut response = err(
                "confirmation_required",
                "Explicit --accept-upload is required for this audio destination.",
            );
            response.data = self.fragment_data(&plan);
            return response;
        }
        if !c.transcribe_fragment(confirmation) {
            return err(
                "invalid_state",
                "The interrupted recording could not be submitted.",
            );
        }
        self.id = uuid::Uuid::new_v4().to_string();
        self.generation = c.state.generation();
        self.result = None;
        self.continuation_reply(c, true)
    }

    fn continuation_reply(&self, c: &Controller, incomplete: bool) -> Response {
        let mut data = json!({"operation":self.id,"state":phase(c.state.phase),"delivery":"none"});
        if incomplete {
            data["incomplete"] = json!(true);
        }
        if let Some(id) = c.trace_id(self.generation) {
            data["trace_id"] = json!(id);
            data["generation"] = json!(self.generation);
        }
        Response::ok(data)
    }

    fn settle(&mut self, c: &Controller) {
        if self.result.is_some() || c.busy() {
            return;
        }
        self.result = Some(if c.state.generation() != self.generation {
            err("not_found", "Operation was superseded by another session.")
        } else if self.cancelled && c.state.phase == Phase::Idle {
            err(
                "cancelled",
                "Operation cancelled; Controller released its active job.",
            )
        } else if c.state.phase == Phase::Ready {
            let mut data = json!({"operation":self.id,"state":"ready","text":c.transcript,"empty":c.transcript.is_empty(),"incomplete":c.fragment_generation(self.generation),"delivery":"none"});
            if !self.sample
                && let Some(capture) = c.audio_capture_status()
            {
                data["capture_attempt"] = json!(capture.attempt);
            }
            Response::ok(data)
        } else {
            let capture = c
                .audio_capture_status()
                .filter(|capture| capture.fault.is_some());
            let mut response = err(
                if self.plugin {
                    "plugin_error"
                } else {
                    "transcription_error"
                },
                capture
                    .as_ref()
                    .and_then(|capture| capture.fault.map(|fault| fault.message))
                    .unwrap_or(
                        "Operation failed. No service response body or credentials are included.",
                    ),
            );
            response.data = json!({"operation":self.id,"state":"failed","retry_available":self.retry_available(c),"fragment_available":self.fragment_plan(c).is_some(),"incomplete":c.fragment_generation(self.generation),"delivery":"none"});
            if let Some(id) = c.trace_id(self.generation) {
                response.data["trace_id"] = json!(id);
            }
            if let Some(failure) = c.transcription_failure(self.generation) {
                response.data["transcription_failure"] = json!(failure);
            }
            if let Some(capture) = capture {
                // Only store immutable fault details on the result. Live lane
                // ownership may change after settlement; consult `status`.
                response.data["capture_failure"] =
                    json!({"attempt": capture.attempt, "fault": capture.fault});
            }
            response
        });
    }
    fn result(&self, c: &Controller) -> Response {
        if let Some(mut response) = self.result.clone() {
            // A cached error may survive a later GUI session; never advertise
            // its new recording as retryable with this old operation ID.
            if response.data.get("retry_available").is_some() {
                response.data["retry_available"] = self.retry_available(c).into();
                response.data["fragment_available"] = self.fragment_plan(c).is_some().into();
            }
            response
        } else if self.generation != c.state.generation() {
            missing()
        } else {
            Response::ok(
                json!({"operation":self.id,"state":phase(c.state.phase),"busy":c.busy(),"pending":c.state.phase==Phase::Stopping,"warning":if c.state.phase==Phase::Stopping {Some("cancellation_pending")} else {None}}),
            )
        }
    }
    fn retry(&mut self, requested: &str, c: &mut Controller) -> Response {
        if self.id != requested {
            return missing();
        }
        if !self.retry_available(c) {
            return err(
                "invalid_state",
                "Only the retained failed recording of this CLI operation can be retried.",
            );
        }
        c.retry();
        if self.generation == c.state.generation() {
            return err("invalid_state", "Recording could not be retried.");
        }
        self.id = uuid::Uuid::new_v4().to_string();
        self.generation = c.state.generation();
        self.result = None;
        self.continuation_reply(c, false)
    }
}
struct Completed {
    pending: Pending,
    outcome: Outcome,
}
enum Outcome {
    Reply(Response, bool),
    Pinned(SessionSource, String, bool),
    PreparedFile(Box<files::Prepared>),
}
fn err(code: &str, message: &str) -> Response {
    Response::error(code, message)
}
fn busy() -> Response {
    err(
        "busy",
        "App is busy; inspect status before any further mutation.",
    )
}
fn missing() -> Response {
    err(
        "not_found",
        "The requested ID does not exist in this instance.",
    )
}
impl Delegate {
    pub(super) fn retained_cli_result_for_update(&self) -> Result<bool, &'static str> {
        let ivars = self.ivars();
        if ivars.cli_quit_at.get().is_some() {
            return Err("命令行已请求退出。请等退出完成后重新打开应用。");
        }
        let control = ivars
            .control
            .try_borrow()
            .map_err(|_| "命令行状态正在变化，请稍候。")?;
        if control.preparing()
            || control
                .operation
                .as_ref()
                .is_some_and(|op| op.result.is_none())
            || control
                .probe
                .as_ref()
                .is_some_and(|probe| probe.active_id().is_some())
        {
            return Err("命令行任务仍在处理。请等当前操作结束。");
        }
        Ok(control
            .operation
            .as_ref()
            .is_some_and(Operation::has_retained_text))
    }

    pub(super) fn control_path() -> Result<std::path::PathBuf, Response> {
        use voiceport_control::transport;
        if crate::acceptance::current().is_some() {
            Ok(transport::acceptance_path())
        } else if voiceport_core::test_build::active() {
            Ok(transport::test_path())
        } else {
            transport::path_from_env()
        }
    }

    pub(super) fn start_control(&self) -> Result<(), Response> {
        self.bind_control(&Self::control_path()?)
    }

    fn bind_control(&self, path: &std::path::Path) -> Result<(), Response> {
        self.ivars().control.borrow_mut().server = Some(Server::bind(path)?);
        self.ivars().update.borrow_mut().journal =
            Some(voiceport_control::trace::update::Journal::for_socket(path));
        Ok(())
    }
    fn try_set_source(&self, c: &mut Controller, id: String) -> Result<(), String> {
        let defaults = &NSUserDefaults::standardUserDefaults();
        #[cfg(debug_assertions)]
        let defaults = self
            .ivars()
            .source_defaults_fixture
            .get()
            .unwrap_or(defaults);
        Self::save_source(c, id, defaults)
    }
    fn save_source(
        c: &mut Controller,
        id: String,
        defaults: &NSUserDefaults,
    ) -> Result<(), String> {
        c.catalog.snapshot(&id)?;
        c.source_id = id;
        unsafe {
            defaults.setObject_forKey(
                Some(&NSString::from_str(&c.source_id)),
                ns_string!("transcriptionSource"),
            );
        }
        defaults.synchronize();
        Ok(())
    }
    pub(super) fn poll_control(&self) {
        // First settle an owned operation, before a later GUI session can expose a new transcript.
        let mut control = self.ivars().control.borrow_mut();
        if control.models.poll(self.ivars().quitting.get()) {
            self.ivars().managing_models.set(false);
            if !self.ivars().quitting.get() {
                self.with_controller(|c| c.refresh_catalog());
            }
        }
        if let Some(operation) = &mut control.operation
            && let Some(c) = self.ivars().controller.borrow().as_ref()
        {
            operation.settle(c);
        }
        if let Some(probe) = &mut control.probe
            && let Some(c) = self.ivars().controller.borrow().as_ref()
        {
            probe.settle(c);
        }
        let completion = control
            .background
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(completed) = completion {
            control.background = None;
            self.ivars().managing_sources.set(false);
            let response = match completed.outcome {
                Outcome::Reply(response, changed) => {
                    if changed {
                        self.with_controller(|c| c.refresh_catalog());
                    }
                    response
                }
                Outcome::PreparedFile(prepared) => {
                    if completed.pending.expired() {
                        err(
                            "timeout",
                            "Request expired before preparing the file receipt.",
                        )
                    } else if self.ivars().quitting.get() {
                        busy()
                    } else {
                        control.files.prepare(prepared)
                    }
                }
                Outcome::Pinned(source, language, sample) => {
                    if completed.pending.expired() {
                        err(
                            "timeout",
                            "Request expired before Controller dispatch; no recording or upload started.",
                        )
                    } else {
                        let mut reply = busy();
                        self.with_controller(|c| {
                            if c.busy()
                                || (!sample && c.audio_input_busy())
                                || self.ivars().quitting.get()
                                || self.ivars().pending_hotkey.borrow().is_some()
                            {
                                return;
                            }
                            reply = control.start_operation(c, source, language, sample);
                        });
                        reply
                    }
                }
            };
            completed.pending.respond(response);
        }
        self.poll_microphone_inventory(&mut control);
        if let Some(task) = control.history_overview.take() {
            let slot = self.ivars().controller.borrow();
            control.history_overview = task.poll(slot.as_ref(), self.ivars().quitting.get());
        }
        if let Some(search) = control.history_search.take() {
            let slot = self.ivars().controller.borrow();
            control.history_search = search.poll(slot.as_ref(), self.ivars().quitting.get());
        }
        // Process at most four bounded requests per UI tick.
        for _ in 0..4 {
            let Some(pending) = control.server.as_ref().and_then(Server::next) else {
                break;
            };
            if pending.expired() {
                pending.respond(err("timeout", "Request expired before dispatch."));
                continue;
            }
            self.dispatch_control(&mut control, pending);
            if let Some((window, pending)) = control.window.take() {
                // Native dialogs may run a nested AppKit event loop. Release the
                // controller and control borrows before any window action.
                drop(control);
                self.show_control_window(window, pending);
                return;
            }
        }
    }
    pub(super) fn hotkey_registration(&self) -> Hotkey {
        if self.ivars().editing_shortcut.get() {
            Hotkey::Suspended
        } else if self.ivars().hotkey.borrow().is_some() {
            Hotkey::Registered
        } else {
            self.ivars()
                .hotkey_registration_failure
                .get()
                .unwrap_or(Hotkey::Unknown)
        }
    }

    fn dispatch_control(&self, control: &mut Control, mut pending: Pending) {
        let action = std::mem::replace(&mut pending.request.action, Action::Status);
        let mut slot = self.ivars().controller.borrow_mut();
        let Some(c) = slot.as_mut() else {
            pending.respond(busy());
            return;
        };
        let locked = self.ivars().quitting.get()
            || self.ivars().permission_rx.borrow().is_some()
            || self.ivars().pending_hotkey.borrow().is_some()
            || self.settings_locked()
            || control.background.is_some();
        let unavailable = locked || c.discovering();
        let response = match action {
            Action::Status => {
                let (microphone, speech) = c.capture_permission_status();
                let hotkey = self.hotkey_registration();
                let mut status = json!({
                    "state": phase(c.state.phase),
                    "busy": c.busy() || locked,
                    "pending": c.state.phase == Phase::Stopping,
                    "audio_input_busy": c.audio_input_busy(),
                    "audio_capture": c.audio_capture_status(),
                    "audio_capture_log": c.audio_capture_log().and_then(std::path::Path::to_str),
                    "opening_microphone": c.opening_microphone(),
                    "warning": (c.state.phase == Phase::Stopping).then_some("cancellation_pending"),
                    "discovering": c.discovering(),
                    "source": c.source_id,
                    "language": c.language,
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "bundle_path": NSBundle::mainBundle().bundlePath().to_string(),
                    "socket": Self::control_path().ok(),
                    "permissions": {
                        "microphone": microphone,
                        "speech": speech,
                        "accessibility": c.accessibility_trusted(),
                    },
                    "hotkey": {"registration": hotkey},
                    "input": {
                        "automatic": c.automatic,
                        "method": c.input_method(),
                        "failure_stage": c.input_failure_stage(),
                        "start": self.ivars().last_start_trace.borrow().as_ref(),
                        "gui_receipt": c.gui_dictation_receipt(),
                        "gui_diagnostics": c.gui_dictation_diagnostics(),
                        "trace": c.current_gui_trace().map(|trace| json!({
                            "trace_id": trace.id(),
                            "generation": trace.generation(),
                            "write_failed": trace.write_failed(),
                        })),
                        "repaste": c.repaste_receipt(),
                    },
                    "operation": control.operation.as_ref().filter(|o| o.result.is_none()).map(|o| &o.id),
                    "source_probe": {
                        "operation": control.probe.as_ref().and_then(|probe| probe.active_id()),
                        "busy": c.source_tests.busy(),
                        "cleanup_pending": c.source_tests.cleanup_pending(),
                    },
                });
                if let Some(config) = crate::acceptance::current() {
                    status["acceptance"] = json!({
                        "profile": "acceptance_v1",
                        "run_id": config.run_id(),
                        "preference_domain": crate::acceptance::DOMAIN,
                        "data_root": config.run_root(),
                        "recordings": config.run_root().join("recordings"),
                        "bundle_id": NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string()),
                        "destination": {"kind": "on_device", "external_audio_possible": false},
                        "updates": "disabled",
                        "shortcut_mode": self.ivars().shortcut_mode.get().preference(),
                        "shortcut": self.ivars().shortcut_binding.get().label(),
                        "built_in_route_active": c.microphone_route().is_some(),
                    });
                }
                Response::ok(status)
            }
            Action::AcceptanceStatus { .. } => {
                err("instance_mismatch", "Invalid control launch identity.")
            }
            Action::SourcesProbeResult { operation } => match &mut control.probe {
                Some(probe) if probe.id == operation => probe.result(c),
                _ => missing(),
            },
            Action::SourcesProbeCancel { operation } => match &mut control.probe {
                Some(probe) if probe.id == operation => probe.cancel(c),
                _ => missing(),
            },
            Action::Result { operation } => match &control.operation {
                Some(op) if op.id == operation => op.result(c),
                _ => missing(),
            },
            Action::ResultPart { operation, offset } => match &control.operation {
                Some(op) if op.id == operation => match &op.result {
                    Some(result) => voiceport_control::result_parts::part(result, offset),
                    None => err("invalid_state", "No ready dictation result."),
                },
                _ => missing(),
            },
            Action::DictationFragment { operation } => match &control.operation {
                Some(op) if op.id == operation => op.fragment(c),
                _ => missing(),
            },
            Action::Cancel { operation } => {
                return self.finish_control_operation(control, pending, operation, c, false);
            }
            Action::DictationStop { operation } => {
                return self.finish_control_operation(control, pending, operation, c, true);
            }
            Action::ShowSettings => {
                drop(slot);
                self.show_window();
                self.select_page(true);
                pending.respond(Response::ok(json!({"shown":true,"page":"settings"})));
                return;
            }
            Action::Show => {
                drop(slot);
                self.show_window();
                pending.respond(Response::ok(json!({"shown":true})));
                return;
            }
            Action::Quit => {
                if locked || c.busy() {
                    busy()
                } else {
                    drop(slot);
                    pending.respond(Response::ok(json!({"quitting":true})));
                    // Defer termination outside the control borrow and let the IO worker
                    // publish its response before AppKit's process exit.
                    self.ivars().cli_quit_at.set(Some(
                        std::time::Instant::now() + std::time::Duration::from_millis(300),
                    ));
                    self.ivars().quitting.set(true);
                    return;
                }
            }
            Action::Capabilities => product::capabilities(),
            Action::FirstRun {
                request: FirstRunRequest::Status,
            } => self.first_run_snapshot(c),
            Action::FirstRun {
                request: FirstRunRequest::CheckInput,
            } => self.check_isolated_input(),
            Action::FirstRun {
                request: FirstRunRequest::Result { check, operation },
            } => self.first_run_check_result(c, check, operation),
            Action::FirstRun {
                request: FirstRunRequest::Start { check },
            } => {
                if unavailable || c.busy() {
                    busy()
                } else {
                    control.window = Some((product::Window::FirstRunStart(check), pending));
                    return;
                }
            }
            Action::FirstRun {
                request: FirstRunRequest::Open { step },
            } => {
                if self.ivars().quitting.get() {
                    busy()
                } else {
                    control.window = Some((product::Window::FirstRun(step), pending));
                    return;
                }
            }
            Action::Shortcut { request } => {
                let busy = unavailable || c.busy();
                drop(slot);
                pending.respond(self.control_shortcut(request, busy));
                return;
            }
            Action::UpdateCheck => self.control_update_check(),
            Action::UpdateStatus => Response::ok(self.update_snapshot()),
            Action::Update { request } => {
                control.window = Some((product::Window::Update(request), pending));
                return;
            }
            Action::CopyLastDictation | Action::PasteLastDictation { .. } if locked || c.busy() => {
                busy()
            }
            Action::CopyLastDictation => self.copy_latest_dictation(c),
            Action::PasteLastDictation {
                target_pid,
                target_bundle,
            } if target_pid > 0 && !target_bundle.is_empty() => self.paste_latest_dictation(
                c,
                crate::delivery::model::ApplicationTarget {
                    pid: target_pid,
                    bundle: target_bundle,
                },
            ),
            Action::PasteLastDictation { .. } => err(
                "invalid_request",
                "Provide a target PID and bundle identifier.",
            ),
            Action::History { .. } if self.ivars().quitting.get() => busy(),
            Action::History { request } => {
                history::dispatch(
                    c,
                    request,
                    pending,
                    &mut control.history_search,
                    &mut control.history_overview,
                );
                return;
            }
            Action::File { .. } if self.ivars().quitting.get() => busy(),
            Action::File {
                request:
                    FileRequest::Plan {
                        path,
                        source,
                        language,
                    },
            } => {
                if unavailable || c.busy() {
                    busy()
                } else {
                    control.files.clear_proposal();
                    match crate::file_transcription::Plan::resolve(&c.catalog, &source, &language) {
                        Ok(plan) => {
                            self.background_control(c, control, pending, move || {
                                match crate::file_transcription::Input::open(&path) {
                                    Ok(input) => Outcome::PreparedFile(Box::new(files::Prepared {
                                        input,
                                        plan,
                                    })),
                                    Err(error) => {
                                        Outcome::Reply(files::error_response(&error), false)
                                    }
                                }
                            });
                            return;
                        }
                        Err(error) => files::error_response(&error),
                    }
                }
            }
            Action::File { request } => control.files.dispatch(c, request, unavailable),
            Action::ModelsList => product::models(c),
            Action::Models { request } => {
                let was_running = control.models.running();
                let response = control.models.dispatch(c, request, unavailable);
                if !was_running && control.models.running() {
                    shortcut_editor::acquire_settings_lock(c, &self.ivars().managing_models);
                }
                response
            }
            Action::SourcesDestination { id } => product::destination(c, &id),
            Action::GuiJobs { request } => self.control_gui_jobs(control, c, request, unavailable),
            Action::GuiResult {
                generation,
                original,
            } => product::gui_result(c, generation, original),
            Action::Preferences {
                request: request @ PreferencesRequest::Get,
            } => self.control_preferences(c, request),
            Action::Dictionary {
                request:
                    request @ (DictionaryRequest::Show
                    | DictionaryRequest::ShowPage { .. }
                    | DictionaryRequest::Preview { .. }
                    | DictionaryRequest::TextProcessingShow
                    | DictionaryRequest::OutputShow
                    | DictionaryRequest::OutputPreview { .. }),
            } => self.control_dictionary(control, c, request),
            Action::Scenes {
                request: request @ (ScenesRequest::List | ScenesRequest::Preview { .. }),
            } => self.control_scenes(control, c, request),
            Action::AppRules {
                request:
                    request @ (AppRulesRequest::List
                    | AppRulesRequest::Match { .. }
                    | AppRulesRequest::Preview { .. }
                    | AppRulesRequest::LocalSource { .. }),
            } => self.control_app_rules(c, request, pending.deadline),
            Action::Microphone {
                request: voiceport_control::MicrophoneRequest::List,
            } => {
                self.begin_microphone_inventory(control, c, pending, None);
                return;
            }
            Action::Microphone {
                request: voiceport_control::MicrophoneRequest::Select { uid: Some(uid) },
            } => {
                if unavailable || c.busy() {
                    busy()
                } else {
                    self.begin_microphone_inventory(control, c, pending, Some(uid));
                    return;
                }
            }
            Action::Microphone { request } => {
                self.control_microphone(control, c, request, unavailable)
            }
            Action::Open { page }
                if !self.ivars().quitting.get()
                    && (matches!(
                        page,
                        Page::Result
                            | Page::Settings
                            | Page::FirstRun
                            | Page::Permissions
                            | Page::Microphone
                            | Page::QuickPanel
                            | Page::File
                            | Page::History
                            | Page::Updates
                            | Page::Diagnostics
                    ) || (matches!(page, Page::Models)
                        && self.ivars().model_manager.borrow().is_some())
                        || (matches!(page, Page::Sources)
                            && self.ivars().source_manager.borrow().is_some())) =>
            {
                control.window = Some((product::Window::Page(page), pending));
                return;
            }
            _ if locked || c.busy() || c.discovering() => busy(),
            Action::Open { page } => {
                control.window = Some((product::Window::Page(page), pending));
                return;
            }
            Action::Preferences { request } => self.control_preferences(c, request),
            Action::ModelsRefresh => {
                c.refresh_catalog();
                product::models(c)
            }
            Action::Dictionary { request } => self.control_dictionary(control, c, request),
            Action::Scenes {
                request: ScenesRequest::Apply { name },
            } => {
                match c
                    .workflows
                    .presets
                    .iter()
                    .find(|preset| preset.name == name)
                {
                    None => missing(),
                    Some(preset) if preset.source(&c.catalog).is_err() => err(
                        "invalid_config",
                        "The saved scene source or language is unavailable.",
                    ),
                    Some(_) => {
                        control.window = Some((product::Window::ApplyScene(name), pending));
                        return;
                    }
                }
            }
            Action::Scenes { request } => self.control_scenes(control, c, request),
            Action::AppRules { request } => self.control_app_rules(c, request, pending.deadline),
            Action::DictationTranscribeFragment {
                operation,
                confirmation,
                accept_upload,
            } => match &mut control.operation {
                Some(op) if op.id == operation => {
                    op.transcribe_fragment(c, &confirmation, accept_upload)
                }
                _ => missing(),
            },
            Action::DictationRetry { operation } => match &mut control.operation {
                Some(op) => op.retry(&operation, c),
                None => missing(),
            },
            Action::SourcesSelect { id } => {
                if !c.catalog.entries.iter().any(|e| e.id == id) {
                    missing()
                } else if self.try_set_source(c, id).is_err() {
                    err(
                        "invalid_config",
                        "Source is disabled or unavailable; selection was not changed.",
                    )
                } else {
                    Response::ok(json!({"source":c.source_id}))
                }
            }
            Action::SourcesProbe {
                source,
                language,
                accept_upload,
            } => {
                match super::control_probes::ProbeOperation::start(
                    c,
                    source,
                    language,
                    accept_upload,
                ) {
                    Ok(mut probe) => {
                        let response = probe.result(c);
                        control.probe = Some(probe);
                        response
                    }
                    Err(response) => response,
                }
            }
            Action::Test {
                source,
                accept_upload,
            } => {
                let snapshot = c.catalog.snapshot(&source);
                match snapshot {
                    Ok(SessionSource::Plugin(p)) if !accept_upload => {
                        let mut response = err(
                            "confirmation_required",
                            "Explicit --accept-upload is required to send the one-second synthetic silence to this destination.",
                        );
                        response.data = json!({"source":source,"endpoint":p.source.config.get("endpoint"),"program":p.manifest.program,"origin":p.manifest.origin,"sample":"one_second_silence","microphone":false,"delivery":"none"});
                        response
                    }
                    Ok(source @ SessionSource::Plugin(_)) => {
                        self.prepare_control(c, control, pending, source, String::new(), true);
                        return;
                    }
                    Ok(_) => err(
                        "unsupported",
                        "Synthetic source test supports configured plugin instances only.",
                    ),
                    Err(_) => err(
                        "invalid_config",
                        "Source is missing, disabled or unavailable.",
                    ),
                }
            }
            Action::DictationStart { source, language } => {
                if !voiceport_core::language::supported(&language) {
                    err("invalid_request", "Unsupported language.")
                } else if c.capture_permission_status().0 != "authorized" {
                    err(
                        "permission_denied",
                        "Microphone permission must already be granted in the App before CLI recording; no permission prompt was requested.",
                    )
                } else {
                    match c.catalog.snapshot(&source) {
                        Ok(source) => {
                            self.prepare_control(c, control, pending, source, language, false);
                            return;
                        }
                        Err(_) => err(
                            "invalid_config",
                            "Source is missing, disabled or unavailable.",
                        ),
                    }
                }
            }
            action => {
                let catalog: Vec<_> = c.catalog.entries.iter().map(source_listing).collect();
                self.background_control(c, control, pending, move || manage(action, catalog));
                return;
            }
        };
        pending.respond(response);
    }
    fn finish_control_operation(
        &self,
        control: &mut Control,
        pending: Pending,
        operation: String,
        c: &mut Controller,
        stop: bool,
    ) {
        let response = if let Some(op) = &mut control.operation {
            if op.id != operation {
                missing()
            } else if op.generation != c.state.generation()
                || (op.result.is_some() && (stop || op.fragment_plan(c).is_none()))
            {
                err("invalid_state", "Operation is no longer active.")
            } else if stop && c.state.phase != Phase::Recording && !c.opening_microphone() {
                err(
                    "invalid_state",
                    "Only a recording can be stopped; inspect status or cancel.",
                )
            } else {
                if stop && !c.opening_microphone() {
                    c.stop_with_source(voiceport_control::trace::StopSource::Control);
                } else {
                    op.cancelled = true;
                    op.result = None;
                    c.cancel();
                    op.generation = c.state.generation();
                }
                Response::ok(
                    json!({"operation":op.id,"state":phase(c.state.phase),"busy":c.busy(),"pending":c.state.phase==Phase::Stopping,"warning":if c.state.phase==Phase::Stopping {Some("cancellation_pending")} else {None}}),
                )
            }
        } else {
            missing()
        };
        pending.respond(response);
    }
    fn prepare_control(
        &self,
        c: &mut Controller,
        control: &mut Control,
        pending: Pending,
        source: SessionSource,
        language: String,
        sample: bool,
    ) {
        self.background_control(c, control, pending, move || match source.pin() {
            Ok(source) => Outcome::Pinned(source, language, sample),
            Err(_) => Outcome::Reply(
                err(
                    "credential_error",
                    "Cannot pin the source credentials; no upload or recording started.",
                ),
                false,
            ),
        });
    }
    fn background_control(
        &self,
        c: &mut Controller,
        control: &mut Control,
        pending: Pending,
        action: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        shortcut_editor::acquire_settings_lock(c, &self.ivars().managing_sources);
        let (tx, rx) = mpsc::sync_channel(1);
        control.background = Some(rx);
        let spawned = std::thread::Builder::new()
            .name("voiceport-control-config".into())
            .spawn(move || {
                let outcome = if pending.expired() {
                    Outcome::Reply(
                        err("timeout", "Request expired before background work."),
                        false,
                    )
                } else {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(action)).unwrap_or_else(
                        |_| {
                            Outcome::Reply(
                                err("internal_error", "Configuration worker failed."),
                                false,
                            )
                        },
                    )
                };
                let _ = tx.send(Completed { pending, outcome });
            });
        if spawned.is_err() {
            control.background = None;
            self.ivars().managing_sources.set(false);
        }
    }
}
pub(super) fn phase(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Permissions => "permissions",
        Phase::Recording => "recording",
        Phase::Transcribing => "transcribing",
        Phase::Delivering => "delivering",
        Phase::Stopping => "stopping",
        Phase::Ready => "ready",
        Phase::Failed => "failed",
    }
}
fn source_listing(entry: &crate::local_models::Entry) -> Value {
    json!({"id":entry.id,"name":entry.title,"available":entry.current().is_ok()})
}
fn manage(action: Action, catalog: Vec<Value>) -> Outcome {
    let mut changed = false;
    let result = (|| -> Result<Value, Response> {
        let path = crate::plugins::default_path()
            .map_err(|_| err("invalid_config", "Source path is invalid."))?;
        let mut store = Store::load(&path)
            .map_err(|_| err("invalid_config", "Source store cannot be loaded."))?;
        let config_error = |_| {
            err(
                "invalid_config",
                "Configuration validation or persistence failed; inspect configuration before retrying. No secrets or service body are included.",
            )
        };
        match action {
            Action::SourcesList => Ok(json!({"sources":store.sources,"catalog":catalog})),
            Action::SourcesShow { id } => store
                .sources
                .iter()
                .find(|s| s.id == id)
                .map(|s| json!(s))
                .ok_or_else(missing),
            Action::PluginsList => Ok(json!({"plugins":store.descriptors()})),
            Action::PluginsShow { id } => store
                .descriptors()
                .into_iter()
                .find(|p| p.id == id)
                .map(|p| json!(p))
                .ok_or_else(missing),
            Action::PluginsImport {
                manifest,
                accept_program,
            } => {
                let p: Manifest = serde_json::from_value(manifest)
                    .map_err(|_| err("invalid_config", "Manifest fields are invalid."))?;
                p.validate_external()
                    .and_then(|_| p.validate_program())
                    .map_err(config_error)?;
                if !accept_program {
                    let mut response = err(
                        "confirmation_required",
                        "Importing a local program requires --accept-program after reviewing its program, argv, origin and user-level execution risks. Import never executes it.",
                    );
                    response.data = json!({"manifest":p});
                    return Err(response);
                }
                store.import(p.clone()).map_err(config_error)?;
                changed = true; // Rename may have committed even if directory fsync fails.
                store.save(&path).map_err(config_error)?;
                Ok(json!({"imported":p,"executed":false}))
            }
            Action::SourcesSave {
                id,
                update,
                plugin,
                name,
                enabled,
                config,
                secrets,
            } => {
                let index = store.sources.iter().position(|s| s.id == id);
                if update && index.is_none() {
                    return Err(missing());
                }
                if !update && index.is_some() {
                    return Err(err("invalid_config", "Source ID already exists."));
                }
                let mut source = if let Some(i) = index {
                    store.sources[i].clone()
                } else {
                    let plugin = store
                        .plugin(
                            plugin
                                .as_deref()
                                .ok_or_else(|| err("invalid_request", "Plugin is required."))?,
                        )
                        .map_err(config_error)?;
                    Source {
                        id,
                        name: String::new(),
                        plugin_id: plugin.id,
                        plugin_version: plugin.version,
                        enabled: false,
                        config: BTreeMap::new(),
                        credential_refs: BTreeMap::new(),
                    }
                };
                if let Some(name) = name {
                    source.name = name;
                }
                if let Some(enabled) = enabled {
                    source.enabled = enabled;
                }
                for (key, value) in config {
                    if value.is_empty() {
                        source.config.remove(&key);
                    } else {
                        source.config.insert(key, value);
                    }
                }
                let descriptor = store.plugin(&source.plugin_id).map_err(config_error)?;
                let mut pending = vec![];
                for (field, value) in secrets {
                    if value.is_empty()
                        || value.len() > 8192
                        || !descriptor
                            .fields
                            .iter()
                            .any(|f| f.id == field && f.kind == FieldKind::Secret)
                    {
                        return Err(err(
                            "invalid_config",
                            "Secret input must name a declared secret field and respect the size bound.",
                        ));
                    }
                    source
                        .credential_refs
                        .insert(field.clone(), "pending-key-reference".into());
                    pending.push((field, value));
                }
                changed = true;
                crate::source_service::save_source(
                    &mut store,
                    &path,
                    index,
                    source.clone(),
                    pending,
                )
                .map_err(config_error)?;
                Ok(json!({"source":store.sources.iter().find(|s|s.id==source.id)}))
            }
            Action::SourcesRemove { id } => {
                if !store.sources.iter().any(|s| s.id == id) {
                    return Err(missing());
                }
                changed = true;
                crate::source_service::remove(&mut store, &path, &id).map_err(config_error)?;
                Ok(json!({"removed":id,"selection_fallback":false}))
            }
            Action::SourcesSecret { id, field, secret } => {
                let i = store
                    .sources
                    .iter()
                    .position(|s| s.id == id)
                    .ok_or_else(missing)?;
                let mut source = store.sources[i].clone();
                let plugin = store.plugin(&source.plugin_id).map_err(config_error)?;
                if !plugin
                    .fields
                    .iter()
                    .any(|f| f.id == field && f.kind == FieldKind::Secret)
                {
                    return Err(err("invalid_config", "Field is not a declared secret."));
                }
                let pending = if let Some(value) = secret {
                    if value.is_empty() || value.len() > 8192 {
                        return Err(err("invalid_request", "Secret size is invalid."));
                    }
                    source
                        .credential_refs
                        .insert(field.clone(), "pending-key-reference".into());
                    vec![(field, value)]
                } else {
                    source.credential_refs.remove(&field);
                    vec![]
                };
                changed = true;
                crate::source_service::save_source(&mut store, &path, Some(i), source, pending)
                    .map_err(config_error)?;
                Ok(json!({"source":id,"secret_updated":true}))
            }
            _ => Err(err("invalid_request", "Unknown management request.")),
        }
    })();
    Outcome::Reply(result.map(Response::ok).unwrap_or_else(|e| e), changed)
}

#[cfg(test)]
mod operation_tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn gguf_removed_source_cannot_be_saved_or_listed_as_available() {
        use crate::local_models::WHISPER;
        let prefs = fixture::Defaults::new();
        let mut c = Controller::new();
        let entry = crate::local_runtime::gguf::removed_entry();
        let id = entry.id.clone();
        assert_eq!(source_listing(&entry)["available"], false);
        c.catalog.entries.push(entry);
        c.source_id = WHISPER.into();
        unsafe {
            prefs.store.setObject_forKey(
                Some(&NSString::from_str(WHISPER)),
                ns_string!("transcriptionSource"),
            );
        }
        assert!(Delegate::save_source(&mut c, id.clone(), &prefs.store).is_err());
        assert_eq!(c.source_id, WHISPER);
        assert_eq!(
            Delegate::load_controller_preferences(&prefs.store).source_id,
            WHISPER
        );
        let data = product::models(&c).data;
        let row = data["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["available"], false);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn gguf_selection_survives_reload_and_unavailable_discovery() {
        use crate::local_models::{Catalog, GGUF_SENSEVOICE, GGUF_WHISPER, WHISPER};
        let prefs = fixture::Defaults::new();
        let empty = tempfile::tempdir().unwrap();
        for id in [WHISPER, GGUF_WHISPER, GGUF_SENSEVOICE] {
            // Simulate an earlier session that saved the selection before removal.
            unsafe {
                prefs.store.setObject_forKey(
                    Some(&NSString::from_str(id)),
                    ns_string!("transcriptionSource"),
                );
            }
            let mut restored = Delegate::load_controller_preferences(&prefs.store);
            restored.catalog =
                Catalog::discover(empty.path(), empty.path(), &restored.source_id, "aarch64");
            assert_eq!(restored.source_id, id);
            assert!(restored.catalog.snapshot(id).is_err());
            assert_eq!(
                Delegate::load_controller_preferences(&prefs.store).source_id,
                id
            );
        }
    }

    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires both original Orca GGUF files in an isolated HOME"]
    fn gguf_originals_reopen_with_an_independent_onnx_choice() {
        use crate::{
            local_models::{Catalog, WHISPER},
            model_library::{GGUF_MODELS, MODELS, Paths},
        };
        let prefs = fixture::Defaults::new();
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: temp.path().into(),
        };
        // Synthetic ONNX catalog entry only. No fake engine is executed.
        let tiny = MODELS.iter().find(|d| d.id == WHISPER).unwrap();
        std::fs::create_dir(paths.model(tiny)).unwrap();
        for asset in tiny.assets {
            std::fs::File::create(paths.model(tiny).join(asset.name))
                .unwrap()
                .set_len(asset.bytes)
                .unwrap();
        }
        std::fs::create_dir(paths.runtime()).unwrap();
        std::fs::write(
            paths.runtime().join("package.json"),
            br#"{"version":"2.0.1"}"#,
        )
        .unwrap();
        for name in ["libsherpa-onnx-c-api.dylib", "libonnxruntime.dylib"] {
            std::fs::write(
                paths.runtime().join(name),
                [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1],
            )
            .unwrap();
        }
        let mut c = Controller::new();
        c.catalog = Catalog::system_models(WHISPER, Some(&paths));
        Delegate::save_source(&mut c, WHISPER.to_owned(), &prefs.store).unwrap();
        for id in std::iter::once(WHISPER).chain(GGUF_MODELS.iter().map(|d| d.id)) {
            c.catalog = Catalog::system_models(&c.source_id, Some(&paths));
            assert_eq!(
                Delegate::load_controller_preferences(&prefs.store).source_id,
                c.source_id
            );
            assert!(c.catalog.snapshot(id).unwrap().is_local());
            Delegate::save_source(&mut c, id.to_owned(), &prefs.store).unwrap();
            c = Delegate::load_controller_preferences(&prefs.store);
            c.catalog = Catalog::system_models(&c.source_id, Some(&paths));
            assert_eq!(c.source_id, id);
            let rows = product::models(&c).data;
            let available = rows["models"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["available"] == true)
                .collect::<Vec<_>>();
            assert!(available.iter().any(|row| row["id"] == WHISPER));
            assert_eq!(
                available
                    .iter()
                    .filter(|row| row["format"] == "gguf" && row["read_only"] == true)
                    .count(),
                2
            );
            assert_eq!(
                available
                    .iter()
                    .find(|row| row["selected"] == true)
                    .unwrap()["id"],
                id
            );
        }
    }
    #[test]
    fn completed_cli_text_can_still_be_retained_after_a_new_gui_session() {
        let mut c = Controller::new();
        c.state.phase = Phase::Ready;
        c.transcript = "synthetic CLI result".into();
        let mut op = Operation {
            id: "previous-cli".into(),
            generation: c.state.generation(),
            cancelled: false,
            plugin: false,
            sample: false,
            result: None,
        };
        assert!(!op.has_retained_text());
        op.settle(&c);
        c.state.begin().unwrap();
        c.transcript.clear();
        assert!(op.has_retained_text());
        op.sample = true;
        assert!(!op.has_retained_text());
    }

    #[test]
    fn rejected_start_never_registers_or_replaces_an_operation() {
        for previous_operation in [false, true] {
            crate::controller::tests::check_control_start_rejection(|c, source, generation| {
                let mut control = Control::default();
                if previous_operation {
                    control.operation = Some(Operation {
                        id: "previous-cli".into(),
                        generation,
                        cancelled: false,
                        plugin: false,
                        sample: false,
                        result: None,
                    });
                }
                let response = control.start_operation(c, source, "ja".into(), false);
                assert_eq!(
                    response.error.as_ref().map(|error| error.code.as_str()),
                    Some("invalid_state"),
                    "rejected {:?} start must not claim an operation: {response:?}",
                    c.state.phase,
                );
                assert!(response.data.get("operation").is_none());
                assert!(response.data.get("capture_attempt").is_none());
                assert!(response.data.get("text").is_none());
                if previous_operation {
                    let old = control.operation.as_ref().unwrap();
                    assert_eq!(old.id, "previous-cli");
                    assert_eq!(old.generation, generation);
                    assert!(old.result.is_none());
                } else {
                    assert!(control.operation.is_none());
                }
            });
        }
    }
    #[test]
    fn retry_owns_only_the_matching_failed_recording_and_gets_a_new_id() {
        crate::controller::tests::check_control_retry(|c, generation| {
            let mut op = Operation {
                id: "failed-cli".into(),
                generation,
                cancelled: false,
                plugin: true,
                sample: false,
                result: None,
            };
            op.settle(c);
            let failure = op.result(c);
            assert_eq!(failure.error.unwrap().code, "plugin_error");
            assert_eq!(failure.data["retry_available"], true);
            assert_eq!(failure.data["trace_id"], json!(c.trace_id(generation)));
            assert_eq!(
                failure.data["transcription_failure"],
                json!({"source":"on_device", "stage":"recognition", "reason":"local"})
            );
            assert!(
                !serde_json::to_string(&failure.data)
                    .unwrap()
                    .contains("text")
            );
            assert_eq!(op.retry("other-id", c).error.unwrap().code, "not_found");
            for reason in ["sample", "cancelled", "superseded"] {
                op.sample = reason == "sample";
                op.cancelled = reason == "cancelled";
                op.generation = generation + u64::from(reason == "superseded");
                assert_eq!(op.result(c).data["retry_available"], false);
                assert_eq!(
                    op.retry("failed-cli", c).error.unwrap().code,
                    "invalid_state"
                );
                assert_eq!(c.state.generation(), generation);
            }
            op.sample = false;
            op.cancelled = false;
            op.generation = generation;
            let response = op.retry("failed-cli", c);
            assert!(response.error.is_none());
            assert_ne!(response.data["operation"], "failed-cli");
            assert_eq!(response.data["trace_id"], failure.data["trace_id"]);
            assert_eq!(response.data["generation"], c.state.generation());
            assert_ne!(op.generation, generation);
            assert_eq!(response.data["delivery"], "none");
            assert!(op.result.is_none());
            assert_eq!(op.generation, c.state.generation());
            assert_eq!(op.retry("failed-cli", c).error.unwrap().code, "not_found");
            let current = op.id.clone();
            assert_eq!(op.retry(&current, c).error.unwrap().code, "invalid_state");
        });
    }
    #[test]
    fn superseded_uncached_operation_never_reports_the_gui_state_or_text() {
        let mut c = Controller::new();
        let mut op = Operation {
            id: "old-cli".into(),
            generation: c.state.generation(),
            cancelled: false,
            plugin: false,
            sample: false,
            result: None,
        };
        c.state.begin().unwrap();
        c.transcript = "PRIVATE_GUI_TEXT".into();
        let response = op.result(&c);
        assert_eq!(response.error.unwrap().code, "not_found");
        assert_eq!(
            op.retry("old-cli", &mut c).error.unwrap().code,
            "invalid_state"
        );
        assert!(!op.retry_available(&c));
    }
}
