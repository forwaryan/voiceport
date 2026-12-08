use super::{Controller, Response, err, missing};
use crate::controller::recent_dictations::ApplicationFilter;
use serde_json::json;
use voiceport_control::HistoryRequest;

pub(super) fn dispatch(c: &mut Controller, request: HistoryRequest) -> Response {
    match request {
        HistoryRequest::List {
            limit,
            query,
            delivery,
            application,
        } if (1..=100).contains(&limit) => {
            let entries = c.search_recent_dictations(
                usize::from(limit),
                query.as_deref().unwrap_or(""),
                delivery,
                application
                    .as_deref()
                    .map_or(ApplicationFilter::Any, ApplicationFilter::Bundle),
            );
            Response::ok(json!({"enabled":true,"entries":entries}))
        }
        HistoryRequest::List { .. } => err(
            "invalid_request",
            "History limit must be between 1 and 100.",
        ),
        HistoryRequest::Show { id } => {
            if let Some(text) = c.read_recent_dictation(&id) {
                Response::ok(json!({"id":id,"text":text}))
            } else if c.recent_dictation_metadata(&id).is_some() {
                err(
                    "text_unavailable",
                    "Only metadata is retained for this entry.",
                )
            } else {
                missing()
            }
        }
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
    }
}
