use super::{Controller, Pending, Response, busy, err, missing};
use crate::controller::recent_dictations::{
    ApplicationFilter,
    overview::OverviewTask,
    search::{HistorySearch, Matches},
};
use serde_json::json;
use voiceport_control::{HistoryDelivery, HistoryRequest};

struct List {
    limit: usize,
    offset: usize,
    delivery: Option<HistoryDelivery>,
    application: Option<String>,
}

impl List {
    fn reply(&self, c: &Controller, matches: Option<&Matches>) -> Response {
        let (total, entries) = c.history_page(
            self.offset,
            self.limit,
            matches,
            self.delivery,
            self.application
                .as_deref()
                .map_or(ApplicationFilter::Any, ApplicationFilter::Bundle),
        );
        let mut data = json!({"enabled":true,"entries":entries,"total":total,"offset":self.offset});
        if let Some(message) = c.history_storage_warning() {
            data["storageError"] = json!(true);
            data["storageMessage"] = json!(message);
        }
        Response::ok(data)
    }
}

pub(super) struct PendingSearch {
    pending: Pending,
    list: List,
    query: String,
    search: HistorySearch,
}

impl PendingSearch {
    pub(super) fn poll(mut self, controller: Option<&Controller>, quitting: bool) -> Option<Self> {
        let Some(c) = controller.filter(|_| !quitting && !self.pending.expired()) else {
            self.pending.respond(busy());
            return None;
        };
        if !self.search.current(c, &self.query) {
            self.search = HistorySearch::new(c, &self.query);
        }
        let reply = match self.search.poll() {
            None => return Some(self),
            Some(Ok(ids)) => self.list.reply(c, Some(ids)),
            Some(Err(_)) => storage_error(),
        };
        self.pending.respond(reply);
        None
    }
}

pub(super) struct PendingOverview {
    pending: Pending,
    task: OverviewTask,
}

impl PendingOverview {
    pub(super) fn poll(self, controller: Option<&Controller>, quitting: bool) -> Option<Self> {
        let Some(c) = controller.filter(|_| !quitting && !self.pending.expired()) else {
            self.pending.respond(busy());
            return None;
        };
        let reply = match self.task.poll(c) {
            None => return Some(self),
            Some(Ok(summary)) => Response::ok(json!(summary)),
            Some(Err(_)) => storage_error(),
        };
        self.pending.respond(reply);
        None
    }
}

fn storage_error() -> Response {
    err("storage_error", "Could not read local dictation history.")
}

pub(super) fn dispatch(
    c: &mut Controller,
    request: HistoryRequest,
    pending: Pending,
    search: &mut Option<PendingSearch>,
    overview: &mut Option<PendingOverview>,
) {
    let response = match request {
        HistoryRequest::List {
            limit,
            offset,
            query,
            delivery,
            application,
        } if (1..=100).contains(&limit) => {
            let list = List {
                limit: limit.into(),
                offset: offset.unwrap_or_default() as usize,
                delivery,
                application,
            };
            if let Some(query) = query.filter(|q| !q.trim().is_empty()) {
                if search.is_some() {
                    return pending.respond(busy());
                }
                *search = Some(PendingSearch {
                    pending,
                    list,
                    search: HistorySearch::new(c, &query),
                    query,
                });
                return;
            }
            list.reply(c, None)
        }
        HistoryRequest::List { .. } => err(
            "invalid_request",
            "History limit must be between 1 and 100.",
        ),
        HistoryRequest::Overview if overview.is_some() => busy(),
        HistoryRequest::Overview => match OverviewTask::start(c) {
            Ok(task) => {
                *overview = Some(PendingOverview { pending, task });
                return;
            }
            Err(_) => storage_error(),
        },
        HistoryRequest::Show { id } => show(c, id, None),
        HistoryRequest::ShowPart { id, offset } => show(c, id, Some(offset)),
        HistoryRequest::Clear { confirm: true } => match c.clear_recent_dictations() {
            Ok(removed) => Response::ok(json!({"enabled":true,"removed":removed})),
            Err(_) => err(
                "storage_error",
                "Could not clear recent dictations from local storage.",
            ),
        },
        HistoryRequest::Clear { confirm: false } => err(
            "confirmation_required",
            "Confirm clearing recent dictations with --confirm.",
        ),
        HistoryRequest::Settings {
            enabled: Some(false),
            ..
        } => err(
            "invalid_request",
            "Recent dictation is always on. Use history clear --confirm to remove retained entries.",
        ),
        HistoryRequest::Settings { .. } => Response::ok(json!({"enabled":true})),
    };
    pending.respond(response);
}

fn show(c: &Controller, id: String, offset: Option<usize>) -> Response {
    let Some(meta) = c.recent_dictation_metadata(&id) else {
        return missing();
    };
    if !meta.text_available {
        return match c.history_metadata_retained(&id) {
            Ok(true) => err(
                "text_unavailable",
                "Only metadata is retained for this entry.",
            ),
            Ok(false) => missing(),
            Err(_) => storage_error(),
        };
    }
    // For a normal show keep the original shape. If it cannot fit, the CLI
    // requests smaller chunks. A byte may expand to six bytes of JSON.
    let start = offset.unwrap_or_default();
    let limit = if offset.is_none() {
        voiceport_control::MAX_FRAME
    } else {
        40 * 1024
    };
    let (text, bytes) = match c.history_text_chunk(&id, start, limit) {
        Ok(Some(chunk)) if !chunk.0.is_empty() => chunk,
        Ok(None) => return missing(),
        Err(e) if e.kind() != std::io::ErrorKind::InvalidInput => return storage_error(),
        _ => return err("invalid_request", "Invalid history text offset."),
    };
    if offset.is_none() && text.len() < bytes {
        return err(
            "frame_too_large",
            "This history entry requires chunked reading.",
        );
    }
    let mut data = json!({"id":id,"text":text});
    if offset.is_some() {
        data["offset"] = json!(start);
        data["bytes"] = json!(bytes);
    }
    if let Some(risk) = c.history_write_risk(&id) {
        data["writeRisk"] = json!(risk);
    }
    Response::ok(data)
}
