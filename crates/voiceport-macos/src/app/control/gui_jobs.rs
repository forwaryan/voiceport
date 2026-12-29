//! GUI-owned operations stay outside the ordinary CLI job registry.
use super::*;
use voiceport_control::{GuiJobsRequest, trace::TraceId};

impl Delegate {
    pub(super) fn control_gui_jobs(
        &self,
        control: &Control,
        c: &mut Controller,
        request: GuiJobsRequest,
        locked: bool,
    ) -> Response {
        use GuiJobsRequest::*;
        let instance = *control.gui_instance.get_or_init(TraceId::new_v4);
        let requested = match &request {
            List => None,
            BatchRetry { instance, .. }
            | DictationResult { instance, .. }
            | DictationRetry { instance, .. }
            | DictationFragment { instance, .. }
            | FileStatus { instance, .. }
            | FileResult { instance, .. }
            | FileRetry { instance, .. } => Some(*instance),
        };
        if requested.is_some_and(|requested| requested != instance) {
            return err(
                "instance_mismatch",
                "The receipt belongs to another running App instance.",
            );
        }
        let page = self.ivars().file_page.get();
        let gui = c.gui_dictation_receipt().filter(|receipt| {
            c.state.accepts(receipt.generation)
                && control
                    .operation
                    .as_ref()
                    .is_none_or(|op| op.generation != receipt.generation)
        });
        let gui_generation = gui.as_ref().map(|receipt| receipt.generation);
        let locked = locked || self.file_sheet_open();
        let mut response = match request {
            List => Response::ok(json!({
                "pid": std::process::id(), "actions_blocked": locked || c.busy(),
                "dictation": gui.map(|receipt| json!({
                    "receipt": receipt,
                    "retry": FragmentPlan::read_gui_retry(c).map(|plan| recovery_plan(&plan)),
                    "fragment": FragmentPlan::read_gui(c).map(|plan| recovery_plan(&plan)),
                })),
                "files": page.map(|page| page.gui_job_snapshot(&c.file_jobs)),
            })),
            BatchRetry {
                batch,
                revision,
                confirm,
                ..
            } => page.map_or_else(missing, |page| {
                page.retry_cli_batch(c, batch, revision, confirm, locked)
            }),
            DictationResult {
                generation,
                original,
                ..
            } if gui_generation == Some(generation) => product::gui_result(c, generation, original),
            DictationRetry {
                generation,
                confirm,
                accept_upload,
                accept_text_upload,
                ..
            } if gui_generation == Some(generation) => recover_dictation(
                c,
                FragmentPlan::read_gui_retry(c),
                None,
                confirm,
                accept_upload,
                accept_text_upload,
                locked,
            ),
            DictationFragment {
                generation,
                token,
                confirm,
                accept_upload,
                ..
            } if gui_generation == Some(generation) => {
                let plan = FragmentPlan::read_gui(c).filter(|plan| plan.confirmation == token);
                recover_dictation(
                    c,
                    plan,
                    Some(token.as_str()),
                    confirm,
                    accept_upload,
                    false,
                    locked,
                )
            }
            FileStatus {
                ref operation,
                generation,
                ..
            }
            | FileResult {
                ref operation,
                generation,
                ..
            }
            | FileRetry {
                ref operation,
                generation,
                ..
            } => {
                let Some(page) = page.filter(|page| page.owns_gui_job(operation)) else {
                    return missing();
                };
                let Ok(status) = c.file_jobs.status(operation) else {
                    return missing();
                };
                if status.generation != generation {
                    return missing();
                }
                match request {
                    FileStatus { .. } => Response::ok(json!({"status": status})),
                    FileResult { .. } => {
                        let (_, text) = c
                            .file_jobs
                            .result(operation)
                            .expect("status of this operation was just read");
                        Response::ok(json!({"status": status, "text": text}))
                    }
                    FileRetry {
                        confirm,
                        accept_upload,
                        ..
                    } => {
                        if locked || c.busy() {
                            job_failure(
                                "busy",
                                "The App is busy. Read back the same operation before retrying.",
                                json!({"status": status}),
                            )
                        } else if let Some(plan) = page.retry_plan(status) {
                            if !confirm
                                || (plan.target.destination.requires_confirmation()
                                    && !accept_upload)
                            {
                                job_failure(
                                    "confirmation_required",
                                    "Confirm retry of this file with --confirm and any external destination with --accept-upload.",
                                    json!({"status": status}),
                                )
                            } else {
                                let previous = status.clone();
                                match page.retry_gui_job(c, plan, accept_upload) {
                                    Ok(status) => Response::ok(
                                        json!({"retry_of": previous.operation, "status": status}),
                                    ),
                                    Err(error) => job_failure(
                                        error.code,
                                        error.message,
                                        json!({"status": previous}),
                                    ),
                                }
                            }
                        } else {
                            job_failure(
                                "unsupported",
                                "This job cannot be safely retried through CLI. Review the file or batch in the App.",
                                json!({"status": status, "next": "app open files"}),
                            )
                        }
                    }
                    _ => unreachable!(),
                }
            }
            _ => missing(),
        };
        if response.data.is_object() {
            response.data["instance"] = json!(instance);
        }
        response
    }
}

fn recovery_plan(plan: &FragmentPlan) -> Value {
    json!({
        "generation": plan.generation, "token": (!plan.confirmation.is_empty()).then_some(&plan.confirmation),
        "source": plan.source, "language": plan.language,
        "destination": product::destination_data(&plan.destination),
        "requires_accept_upload": plan.destination.requires_confirmation(),
        "requires_accept_text_upload": plan.sends_text,
        "text_destination": plan.sends_text.then_some(crate::text_processing::ENDPOINT),
    })
}

fn job_failure(code: &str, message: &str, data: Value) -> Response {
    let mut response = err(code, message);
    response.data = data;
    response
}

fn recover_dictation(
    c: &mut Controller,
    plan: Option<FragmentPlan>,
    fragment: Option<&str>,
    confirm: bool,
    accept_upload: bool,
    accept_text_upload: bool,
    locked: bool,
) -> Response {
    if locked || c.busy() {
        return busy();
    }
    let Some(plan) = plan else {
        return missing();
    };
    let data = recovery_plan(&plan);
    if plan.sends_text && !accept_text_upload {
        return job_failure(
            "confirmation_required",
            "The original session sends the full transcript to OpenAI after removal of any configured trailing stop phrase, except for local whole-phrase matches. Confirm with --accept-text-upload.",
            data,
        );
    }
    if !confirm || (plan.destination.requires_confirmation() && !accept_upload) {
        return job_failure(
            "confirmation_required",
            "Confirm this retry with --confirm and any external destination with --accept-upload.",
            data,
        );
    }
    let started = if let Some(token) = fragment {
        c.transcribe_fragment(token)
    } else {
        c.retry()
    };
    let attempt = c.gui_dictation_receipt();
    // Cancelling a rejected dispatch invalidates its generation in the lifecycle.
    // Report the attempt's identity alongside its receipt, even on failure.
    let generation = attempt
        .as_ref()
        .map_or(c.state.generation(), |r| r.generation);
    let state = phase(c.state.phase);
    let receipt = json!({"retry_of_generation": plan.generation, "generation": generation, "state": state,
        "receipt": attempt});
    if !started {
        return job_failure(
            "invalid_state",
            "The recording could not start transcription. Review its status in VoicePort.",
            receipt,
        );
    }
    Response::ok(receipt)
}

#[test]
fn gui_retry_reports_only_a_job_that_reached_the_queue() {
    use crate::controller::failed_retry::fixture::collision;
    for expired in [false, true] {
        let mut fixture = collision();
        let plan = FragmentPlan::read_gui_retry(&fixture.controller).unwrap();
        let path = fixture
            .controller
            .gui_failed_recording()
            .unwrap()
            .1
            .path()
            .to_owned();
        if expired {
            fixture.expire_after_validation();
        }
        let response = recover_dictation(
            &mut fixture.controller,
            Some(plan),
            None,
            true,
            true,
            true,
            false,
        );
        let generation = fixture.generation + 1;
        if expired {
            assert_eq!(
                response.error.as_ref().map(|error| error.code.as_str()),
                Some("invalid_state")
            );
            assert_eq!(response.data["state"], "idle");
            assert_eq!(response.data["receipt"]["transcription"], "cancelled");
            assert_eq!(fixture.controller.state.generation(), generation + 1);
            fixture.assert_no_job();
            assert!(!path.exists() && !fixture.controller.has_retained_recording());
        } else {
            assert!(response.error.is_none());
            assert_eq!(response.data["state"], "transcribing");
            assert_eq!(response.data["receipt"]["transcription"], "pending");
            fixture.assert_job_started(generation);
            assert!(path.exists());
        }
        assert_eq!(response.data["retry_of_generation"], fixture.generation);
        assert_eq!(response.data["generation"], generation);
        assert_eq!(response.data["receipt"]["generation"], generation);
    }
}

#[test]
fn text_processing_retry_requires_independent_consent_before_dispatch() {
    let mut c = Controller::new();
    let plan = FragmentPlan {
        generation: 1,
        confirmation: String::new(),
        source: "local".into(),
        source_name: "本机".into(),
        language: "zh".into(),
        destination: super::super::source_manager::destination::Destination::OnDevice,
        sends_text: true,
    };
    let result = recover_dictation(&mut c, Some(plan), None, true, true, false, false);
    assert_eq!(result.error.unwrap().code, "confirmation_required");
    assert_eq!(result.data["requires_accept_text_upload"], true);
    assert_eq!(
        result.data["text_destination"],
        crate::text_processing::ENDPOINT
    );
    assert!(c.state.can_start());
}
