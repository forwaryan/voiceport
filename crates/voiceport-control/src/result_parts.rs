use crate::{Action, MAX_FRAME, Response, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::json;

const PART_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    version: u32,
    operation: String,
    incomplete: bool,
    bytes: usize,
    offset: usize,
    text: String,
}

pub(super) fn capture_attempt(
    data: &serde_json::Value,
    operation: &str,
) -> Option<crate::trace::TraceId> {
    if data["operation"] != operation {
        return None;
    }
    data["capture_attempt"].as_str()?.parse().ok()
}

fn malformed() -> Response {
    Response::error("protocol_error", "Invalid dictation result part.")
}

// The App caches one immutable ready result per operation. Retry and fragment
// transcription assign new IDs, so a part never reads the live GUI transcript.
pub fn part(result: &Response, offset: usize) -> Response {
    let data = &result.data;
    let Some(text) = data["text"].as_str().filter(|_| data["state"] == "ready") else {
        return Response::error("invalid_state", "No ready dictation result.");
    };
    let Some(tail) = text.get(offset..).filter(|s| !s.is_empty()) else {
        return Response::error("invalid_request", "Invalid dictation result offset.");
    };
    let (Some(operation), Some(incomplete)) =
        (data["operation"].as_str(), data["incomplete"].as_bool())
    else {
        return malformed();
    };
    let mut part = Part {
        version: PART_VERSION,
        operation: operation.into(),
        incomplete,
        bytes: text.len(),
        offset,
        text: String::new(),
    };
    // Include the entire response envelope. Each UTF-8 byte can expand to at
    // most six JSON bytes (a control character escaped as \u0000).
    let overhead = serde_json::to_vec(&Response::ok(json!(part)))
        .unwrap()
        .len();
    let end = tail.floor_char_boundary(MAX_FRAME.saturating_sub(overhead) / 6);
    if end == 0 {
        return malformed();
    }
    part.text.push_str(&tail[..end]);
    Response::ok(json!(part))
}

pub fn read(
    operation: String,
    mut call: impl FnMut(Action) -> Result<Response, Response>,
) -> Result<Response, Response> {
    let first = call(Action::Result {
        operation: operation.clone(),
    })?;
    if first
        .error
        .as_ref()
        .is_none_or(|e| e.code != "frame_too_large")
    {
        return Ok(first);
    }
    let mut text = String::new();
    let mut expected = None;
    loop {
        let reply = call(Action::ResultPart {
            operation: operation.clone(),
            offset: text.len(),
        })?;
        if let Some(error) = &reply.error {
            // An older App rejects the new request. Preserve its original error.
            return Ok(if text.is_empty() && error.code == "invalid_request" {
                first
            } else {
                reply
            });
        }
        let part: Part = serde_json::from_value(reply.data).map_err(|_| malformed())?;
        if reply.schema_version != VERSION
            || reply.status != "ok"
            || part.version != PART_VERSION
            || part.operation != operation
            || part.offset != text.len()
            || part.text.is_empty()
            || *expected.get_or_insert((part.bytes, part.incomplete))
                != (part.bytes, part.incomplete)
            || part.text.len() > part.bytes.saturating_sub(text.len())
        {
            return Err(malformed());
        }
        text.push_str(&part.text);
        if text.len() == part.bytes {
            let mut data = json!({"operation":operation, "state":"ready", "text":text,
                "empty":false, "incomplete":part.incomplete, "delivery":"none"});
            if let Some(attempt) = capture_attempt(&first.data, &operation) {
                data["capture_attempt"] = json!(attempt);
            }
            return Ok(Response::ok(data));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(text: String) -> Response {
        Response::ok(json!({"operation":"test-id", "state":"ready", "text":text,
            "empty":text.is_empty(), "incomplete":true, "delivery":"none"}))
    }

    #[test]
    fn short_results_and_legacy_errors_keep_original_shape() {
        for text in ["", "短句"] {
            let result = read("test-id".into(), |action| {
                assert!(matches!(action, Action::Result { .. }));
                Ok(ready(text.into()))
            })
            .unwrap();
            assert_eq!(result.data, ready(text.into()).data);
        }
        let legacy = read("test-id".into(), |action| {
            Ok(match action {
                Action::Result { .. } => Response::error("frame_too_large", "legacy"),
                Action::ResultPart { offset: 0, .. } => {
                    Response::error("invalid_request", "unknown command")
                }
                _ => unreachable!(),
            })
        })
        .unwrap();
        assert_eq!(legacy.error.unwrap().message, "legacy");
    }

    #[test]
    fn capture_attempt_requires_a_matching_operation_and_uuid() {
        let id = crate::trace::TraceId::new_v4();
        let mut data = json!({"operation":"test-id", "capture_attempt":id});
        assert_eq!(capture_attempt(&data, "test-id"), Some(id));
        assert_eq!(capture_attempt(&data, "other"), None);
        data["capture_attempt"] = json!("invalid");
        assert_eq!(capture_attempt(&data, "test-id"), None);
    }

    #[test]
    fn reject_mixed_or_incomplete_parts() {
        let result = ready("中".repeat(100_000));
        for (field, value) in [
            ("operation", json!("other")),
            ("version", json!(2)),
            ("offset", json!(0)),
            ("bytes", json!(300001)),
            ("incomplete", json!(false)),
            ("text", json!("")),
            ("schema_version", json!(2)),
        ] {
            let err = read("test-id".into(), |action| {
                Ok(match action {
                    Action::Result { .. } => Response::error("frame_too_large", "oversize"),
                    Action::ResultPart { offset, .. } => {
                        let mut reply = part(&result, offset);
                        if offset > 0 {
                            if field == "schema_version" {
                                reply.schema_version += 1;
                            } else {
                                reply.data[field] = value.clone();
                            }
                        }
                        reply
                    }
                    _ => unreachable!(),
                })
            })
            .err()
            .unwrap();
            assert_eq!(err.error.unwrap().code, "protocol_error");
        }
        for offset in [1, 300_000, usize::MAX] {
            assert_eq!(part(&result, offset).error.unwrap().code, "invalid_request");
        }
    }
}
