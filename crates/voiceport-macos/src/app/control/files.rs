//! CLI ownership around the App's file transcription service.
use super::{Response, err, missing};
use crate::{
    controller::Controller,
    file_transcription::{self as files, Input, Plan, Status},
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use voiceport_control::FileRequest;

pub(super) struct Prepared {
    pub input: Input,
    pub plan: Plan,
}

struct Proposal {
    id: String,
    target: files::Target,
    state: ProposalState,
}

enum ProposalState {
    Planned(Box<Prepared>),
    Cancelled,
    Rejected(Response),
}

#[derive(Default)]
pub(super) struct FileControl {
    proposal: Option<Proposal>,
    started: VecDeque<(String, String)>,
}

impl FileControl {
    pub(super) fn clear_proposal(&mut self) {
        self.proposal = None;
    }

    pub(super) fn prepare(&mut self, prepared: Box<Prepared>) -> Response {
        let proposal = Proposal {
            id: uuid::Uuid::new_v4().to_string(),
            target: prepared.plan.target.clone(),
            state: ProposalState::Planned(prepared),
        };
        let reply = proposal.status();
        self.proposal = Some(proposal);
        reply
    }

    pub(super) fn dispatch(
        &mut self,
        c: &mut Controller,
        request: FileRequest,
        locked: bool,
    ) -> Response {
        match request {
            FileRequest::Sources { language } => {
                if !voiceport_core::language::supported(&language) {
                    return err("invalid_request", "Unsupported speech language code.");
                }
                Response::ok(json!({"sources":files::sources(&c.catalog, &language)}))
            }
            FileRequest::Status { operation } => self.status(c, &operation),
            FileRequest::Result { operation } => {
                let Some(id) = self.job_id(&operation) else {
                    return self.status(c, &operation);
                };
                match c.file_jobs.result(id) {
                    Ok((status, text)) => {
                        let mut data = serialize_status(status);
                        if let Some(text) = text {
                            data["text"] = json!(text);
                            data["empty"] = json!(text.is_empty());
                        }
                        if matches!(status.state, files::State::Failed | files::State::Cancelled)
                            && let Some(error) = &status.error
                        {
                            let mut reply = error_response(error);
                            reply.data = data;
                            return reply;
                        }
                        Response::ok(data)
                    }
                    Err(e) => error_response(&e),
                }
            }
            FileRequest::Cancel { operation } => {
                if let Some(id) = self.job_id(&operation) {
                    return match c.file_jobs.cancel(id) {
                        Ok(status) => Response::ok(serialize_status(&status)),
                        Err(e) => error_response(&e),
                    };
                }
                let Some(proposal) = self
                    .proposal
                    .as_mut()
                    .filter(|proposal| proposal.id == operation)
                else {
                    return missing();
                };
                if matches!(proposal.state, ProposalState::Planned(_)) {
                    proposal.state = ProposalState::Cancelled;
                }
                proposal.status()
            }
            FileRequest::Start { operation, confirm } => self.start(c, &operation, confirm, locked),
            FileRequest::Export {
                operation,
                path,
                format,
            } => {
                let Some(id) = self.job_id(&operation) else {
                    return missing();
                };
                if locked || c.busy() {
                    return super::busy();
                }
                let mut reply = match c.file_jobs.export(id, &path, format) {
                    Ok(()) => Response::ok(
                        json!({"operation":id,"exported":true,"format":format.extension(),"delivery":"none"}),
                    ),
                    Err(e) => error_response(&e),
                };
                if let Ok(status) = c.file_jobs.status(id) {
                    reply.data["trace_id"] = json!(status.trace_id);
                }
                reply
            }
            FileRequest::Plan { .. } => {
                unreachable!("The bounded background worker opens the file")
            }
        }
    }

    fn status(&self, c: &Controller, operation: &str) -> Response {
        if let Some(id) = self.job_id(operation) {
            return match c.file_jobs.status_with_trace(id) {
                Ok((status, trace)) => {
                    let mut data = serialize_status(status);
                    data["trace_write_failed"] = json!(trace.write_failed());
                    Response::ok(data)
                }
                Err(e) => error_response(&e),
            };
        }
        self.proposal
            .as_ref()
            .filter(|proposal| proposal.id == operation)
            .map_or_else(missing, Proposal::status)
    }

    fn start(
        &mut self,
        c: &mut Controller,
        operation: &str,
        confirm: bool,
        locked: bool,
    ) -> Response {
        if self.job_id(operation).is_some() {
            return self.status(c, operation);
        }
        let Some(proposal) = self
            .proposal
            .as_mut()
            .filter(|proposal| proposal.id == operation)
        else {
            return missing();
        };
        if !matches!(proposal.state, ProposalState::Planned(_)) {
            return proposal.status();
        }
        if !confirm {
            let mut reply = err(
                "confirmation_required",
                "Review the prepared file and destination, then use --confirm.",
            );
            reply.data = proposal.status().data;
            return reply;
        }
        if locked || c.busy() {
            return super::busy();
        }
        let ProposalState::Planned(prepared) =
            std::mem::replace(&mut proposal.state, ProposalState::Cancelled)
        else {
            unreachable!()
        };
        match c.start_prepared_file(prepared.input, prepared.plan, true) {
            Ok(status) => {
                // The Controller retains four completed jobs plus one active job.
                self.started
                    .push_front((operation.into(), status.operation.clone()));
                self.started.truncate(5);
                self.proposal = None;
                Response::ok(serialize_status(&status))
            }
            Err(error) => {
                let mut reply = error_response(&error);
                reply.data = proposal.data("failed");
                if let Some(id) = error.trace_id {
                    reply.data["trace_id"] = json!(id);
                }
                proposal.state = ProposalState::Rejected(reply.clone());
                reply
            }
        }
    }

    fn job_id(&self, operation: &str) -> Option<&str> {
        self.started
            .iter()
            .find(|(proposal, job)| proposal == operation || job == operation)
            .map(|(_, job)| job.as_str())
    }
}

impl Proposal {
    fn data(&self, state: &str) -> Value {
        json!({"operation":self.id,"state":state,"target":self.target,"delivery":"none"})
    }

    fn status(&self) -> Response {
        match &self.state {
            ProposalState::Planned(_) => Response::ok(self.data("planned")),
            ProposalState::Cancelled => Response::ok(self.data("cancelled")),
            ProposalState::Rejected(response) => response.clone(),
        }
    }
}

fn serialize_status(status: &Status) -> Value {
    serde_json::to_value(status).expect("file status is serializable")
}

pub(super) fn error_response(error: &files::Error) -> Response {
    let mut reply = err(error.code, error.message);
    if let Some(target) = &error.target {
        reply.data = json!({"target":target});
    }
    reply
}

#[test]
fn failed_file_worker_start_keeps_the_trace_on_the_rejected_proposal() {
    use crate::local_models::{CHATGPT, Catalog};
    use std::os::unix::fs::PermissionsExt;
    use voiceport_control::trace::operations::{Event, Journal, Outcome, Reason};

    let scope = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let journal = Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
    let path = root.join("private-input.wav");
    std::fs::write(&path, crate::plugin_runtime::sample()).unwrap();
    let mut c = Controller::new();
    c.catalog = Catalog::pending(CHATGPT);
    c.file_jobs.bind_operations(journal.clone());
    c.file_jobs.fail_next_worker_start = true;
    let mut control = FileControl::default();
    let plan = Plan::resolve(&c.catalog, CHATGPT, "").unwrap();
    let prepared = control.prepare(Box::new(Prepared {
        input: Input::open(&path).unwrap(),
        plan,
    }));
    let id = prepared.data["operation"].as_str().unwrap();
    assert!(
        control
            .start(&mut c, id, false, false)
            .data
            .get("trace_id")
            .is_none()
    );
    assert!(journal.records().unwrap().is_empty());
    let failed = control.start(&mut c, id, true, false);
    assert_eq!(failed.error.as_ref().unwrap().code, "transcription_error");
    assert_eq!(failed.data["state"], "failed");
    assert_eq!(failed.data["operation"], id);
    assert!(!c.file_jobs.has_active());
    assert_eq!(control.status(&c, id).data, failed.data);
    assert_eq!(control.start(&mut c, id, true, false).data, failed.data);
    let rows = journal.records().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|row| json!(row.trace_id) == failed.data["trace_id"])
    );
    assert!(matches!(
        rows.last().unwrap().event,
        Event::Finished {
            outcome: Outcome::Failed,
            reason: Some(Reason::ThreadStartFailed),
            ..
        }
    ));
    assert!(
        !std::fs::read_to_string(journal.current_path())
            .unwrap()
            .contains("private-input")
    );
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;
    use crate::local_models::{Catalog, Model, ModelKind, WHISPER, local_entry};
    use std::{
        fs,
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };
    use voiceport_control::FileFormat;

    #[test]
    #[ignore = "explicit Tiny 2.0.1 test using private synthesized en.wav and en-late.wav"]
    fn missing_subtitles_keep_full_file_and_control_results() {
        let root = PathBuf::from(std::env::var_os("VOICEPORT_TEST_FILE_SUBTITLES_ROOT").unwrap());
        assert!(root.is_absolute());
        let model = Model::discover(
            root.join("models/whisper-tiny"),
            &root.join("models/runtime-2.0.1"),
            ModelKind::Whisper,
        )
        .unwrap();
        let mut c = Controller::new();
        c.catalog = Catalog {
            entries: vec![local_entry(WHISPER, model)],
        };
        let plan = Plan::resolve(&c.catalog, WHISPER, "en").unwrap();
        let out = tempfile::tempdir().unwrap();
        let full = "The quick brown fox jumps over the lazy dog. This is a second sentence with a very clear pause.";
        for (entry, file, timed) in [
            ("single", "en-late.wav", false),
            ("batch-row", "en-late.wav", false),
            ("control", "en-late.wav", false),
            ("control-normal", "en.wav", true),
        ] {
            let path = root.join(file);
            let mut control = FileControl::default();
            let operation = match entry {
                "single" => {
                    c.file_jobs
                        .start(Input::open(&path).unwrap(), plan.clone(), false)
                        .unwrap()
                        .operation
                }
                "batch-row" => {
                    c.file_jobs
                        .start_local_path(0, path, plan.clone())
                        .unwrap()
                        .operation
                }
                _ => {
                    let prepared = control.prepare(Box::new(Prepared {
                        input: Input::open(&path).unwrap(),
                        plan: plan.clone(),
                    }));
                    let operation = prepared.data["operation"].as_str().unwrap().to_owned();
                    let start = control.dispatch(
                        &mut c,
                        FileRequest::Start {
                            operation: operation.clone(),
                            confirm: true,
                        },
                        false,
                    );
                    assert_eq!(start.data["state"], "working");
                    operation
                }
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            while c.file_jobs.has_active() {
                assert!(
                    Instant::now() < deadline,
                    "file recognition did not settle: {entry}"
                );
                c.file_jobs.poll();
                thread::sleep(Duration::from_millis(5));
            }
            let controlled = entry.starts_with("control");
            if controlled {
                let reply = control.dispatch(
                    &mut c,
                    FileRequest::Result {
                        operation: operation.clone(),
                    },
                    false,
                );
                assert_eq!(reply.data["state"], "ready");
                assert_eq!(reply.data["text"], full);
            } else {
                let (status, text) = c.file_jobs.result(&operation).unwrap();
                assert_eq!(status.state, files::State::Ready);
                assert_eq!(text, Some(full));
            }
            for format in [FileFormat::Text, FileFormat::Markdown, FileFormat::Srt] {
                let path = out.path().join(format!("{entry}.{}", format.extension()));
                let error = if controlled {
                    control
                        .dispatch(
                            &mut c,
                            FileRequest::Export {
                                operation: operation.clone(),
                                path: path.clone(),
                                format,
                            },
                            false,
                        )
                        .error
                        .map(|error| error.code)
                } else {
                    c.file_jobs
                        .export(&operation, &path, format)
                        .err()
                        .map(|error| error.code.to_owned())
                };
                if format == FileFormat::Srt && !timed {
                    assert_eq!(error.as_deref(), Some("missing_timestamps"));
                    assert!(!path.exists());
                } else {
                    assert!(error.is_none(), "{entry}: {error:?}");
                    let saved = fs::read_to_string(path).unwrap();
                    match format {
                        FileFormat::Text => assert_eq!(saved, full),
                        FileFormat::Markdown => assert!(saved.contains(full)),
                        FileFormat::Srt => {
                            assert!(saved.contains("00:00:00,000 --> 00:00:07,000"));
                            assert!(saved.contains("00:00:09,000 --> 00:00:13,000"));
                            assert!(
                                saved
                                    .contains("This is a second sentence with a very clear pause.")
                            );
                        }
                    }
                }
            }
            println!("PASS {entry}: full text, TXT/Markdown, expected SRT (available={timed})");
        }
    }
}
