use super::invalid;
use std::{
    io::{IsTerminal, Read},
    path::PathBuf,
};
use voiceport_control::{
    Action, AppRulesRequest, DictionaryImportMode, DictionaryRequest, FileFormat, FileRequest,
    FirstRunCheck, FirstRunRequest, FirstRunStep, GuiJobsRequest, HistoryDelivery, HistoryRequest,
    MicrophoneRequest, ModelMutation, ModelPreview, ModelsRequest, OutputRule, Page,
    PreferencesRequest, Response, ScenesRequest, ShortcutRequest, UPDATE_CHECK_INTERVAL_HOURS,
    UpdateRequest,
};

pub(super) const GROUPS: &[&str] = &[
    "preferences",
    "shortcut",
    "first-run",
    "gui-jobs",
    "microphone",
    "models",
    "dictionary",
    "scenes",
    "app-rules",
    "history",
    "file",
];

pub(super) fn parse(words: &[&str]) -> Result<Action, Response> {
    Ok(match words {
        ["app", "update", rest @ ..] => Action::Update {
            request: match rest {
                ["plan"] => UpdateRequest::Plan,
                ["auto-check"] => UpdateRequest::AutoCheck { enabled: None },
                ["auto-check", enabled] => UpdateRequest::AutoCheck {
                    enabled: Some(boolean(enabled)?),
                },
                ["auto-check", "interval", hours] => UpdateRequest::AutoCheckInterval {
                    hours: hours
                        .parse()
                        .ok()
                        .filter(|hours| UPDATE_CHECK_INTERVAL_HOURS.contains(hours))
                        .ok_or_else(invalid)?,
                },
                ["download", id] => UpdateRequest::Download {
                    check_id: id.parse().map_err(|_| invalid())?,
                },
                ["install", id, tail @ ..] if tail.is_empty() || *tail == ["--confirm-restart"] => {
                    UpdateRequest::Install {
                        download_id: id.parse().map_err(|_| invalid())?,
                        confirm: !tail.is_empty(),
                    }
                }
                ["cancel-auto-install", id] => UpdateRequest::CancelAutoInstall {
                    download_id: id.parse().map_err(|_| invalid())?,
                },
                _ => return Err(invalid()),
            },
        },
        ["app", "capabilities"] => Action::Capabilities,
        ["app", "open", page] => Action::Open {
            page: match *page {
                "result" => Page::Result,
                "settings" => Page::Settings,
                "first-run" => Page::FirstRun,
                "permissions" => Page::Permissions,
                "sources" => Page::Sources,
                "source-tests" => Page::SourceTests,
                "models" => Page::Models,
                "microphone" => Page::Microphone,
                "shortcut" => Page::Shortcut,
                "dictionary" => Page::Dictionary,
                "scenes" => Page::Scenes,
                "app-rules" => Page::AppRules,
                "quick-panel" => Page::QuickPanel,
                "file" | "files" => Page::File,
                "history" => Page::History,
                "updates" => Page::Updates,
                "diagnostics" => Page::Diagnostics,
                _ => return Err(invalid()),
            },
        },
        ["sources", "destination", id] if positional(id) => {
            Action::SourcesDestination { id: (*id).into() }
        }
        ["models", "list"] => Action::ModelsList,
        ["models", "refresh"] => Action::ModelsRefresh,
        ["models", "open"] => Action::Open { page: Page::Models },
        ["models", rest @ ..] => Action::Models {
            request: models(rest)?,
        },
        ["preferences", rest @ ..] => Action::Preferences {
            request: preferences(rest)?,
        },
        ["gui-jobs", rest @ ..] => Action::GuiJobs {
            request: gui_jobs(rest)?,
        },
        ["first-run", rest @ ..] => Action::FirstRun {
            request: match rest {
                ["status"] => FirstRunRequest::Status,
                ["check-input"] => FirstRunRequest::CheckInput,
                [check, "start"] => FirstRunRequest::Start {
                    check: first_run_check(check)?,
                },
                [check, "result", operation] => FirstRunRequest::Result {
                    check: first_run_check(check)?,
                    operation: operation.parse().map_err(|_| invalid())?,
                },
                ["open", step] => FirstRunRequest::Open {
                    step: match *step {
                        "permissions" => FirstRunStep::Permissions,
                        "input" => FirstRunStep::Input,
                        "trial" => FirstRunStep::Trial,
                        "practice" => FirstRunStep::Practice,
                        _ => return Err(invalid()),
                    },
                },
                _ => return Err(invalid()),
            },
        },
        ["shortcut", rest @ ..] => Action::Shortcut {
            request: match rest {
                ["get"] => ShortcutRequest::Get,
                ["validate", binding] if positional(binding) && binding.len() <= 96 => {
                    ShortcutRequest::Validate {
                        binding: (*binding).into(),
                    }
                }
                ["set", binding, tail @ ..]
                    if positional(binding)
                        && binding.len() <= 96
                        && (tail.is_empty() || tail == ["--confirm"]) =>
                {
                    ShortcutRequest::Set {
                        binding: (*binding).into(),
                        confirm: !tail.is_empty(),
                    }
                }
                _ => return Err(invalid()),
            },
        },
        ["microphone", "open"] => Action::Open {
            page: Page::Microphone,
        },
        ["microphone", rest @ ..] => Action::Microphone {
            request: microphone(rest)?,
        },
        ["dictionary", rest @ ..] => Action::Dictionary {
            request: dictionary(rest)?,
        },
        ["scenes", rest @ ..] => Action::Scenes {
            request: scenes(rest)?,
        },
        ["app-rules", rest @ ..] => Action::AppRules {
            request: app_rules(rest)?,
        },
        ["dictation", "gui-result", generation, rest @ ..]
            if rest.is_empty() || *rest == ["--original"] =>
        {
            Action::GuiResult {
                generation: generation
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid)?,
                original: !rest.is_empty(),
            }
        }
        ["dictation", "copy-last"] => Action::CopyLastDictation,
        [
            "dictation",
            "paste-last",
            "--target-pid",
            pid,
            "--target-bundle",
            bundle,
        ]
        | [
            "dictation",
            "paste-last",
            "--target-bundle",
            bundle,
            "--target-pid",
            pid,
        ] if positional(bundle)
            && bundle.len() <= 255
            && !bundle.chars().any(char::is_whitespace) =>
        {
            Action::PasteLastDictation {
                target_pid: pid
                    .parse()
                    .ok()
                    .filter(|pid| *pid > 0)
                    .ok_or_else(invalid)?,
                target_bundle: (*bundle).into(),
            }
        }
        ["history", rest @ ..] => Action::History {
            request: history(rest)?,
        },
        ["file", "open"] => Action::Open { page: Page::File },
        ["file", rest @ ..] => Action::File {
            request: file(rest)?,
        },
        _ => return Err(invalid()),
    })
}

fn first_run_check(value: &str) -> Result<FirstRunCheck, Response> {
    match value {
        "trial" => Ok(FirstRunCheck::Trial),
        "practice" => Ok(FirstRunCheck::Practice),
        _ => Err(invalid()),
    }
}

fn gui_jobs(words: &[&str]) -> Result<GuiJobsRequest, Response> {
    use GuiJobsRequest::*;
    if words == ["list"] {
        return Ok(List);
    }
    let [verb, instance, rest @ ..] = words else {
        return Err(invalid());
    };
    let instance = instance.parse().map_err(|_| invalid())?;
    let generation = |value: &str| value.parse().ok().filter(|n| *n > 0).ok_or_else(invalid);
    Ok(match (*verb, rest) {
        ("batch-retry", [batch, revision, tail @ ..]) if matches!(tail, [] | ["--confirm"]) => {
            BatchRetry {
                instance,
                batch: batch.parse().map_err(|_| invalid())?,
                revision: revision.parse().map_err(|_| invalid())?,
                confirm: !tail.is_empty(),
            }
        }
        ("dictation-result", [g, tail @ ..]) if tail.is_empty() || *tail == ["--original"] => {
            DictationResult {
                instance,
                generation: generation(g)?,
                original: !tail.is_empty(),
            }
        }
        ("dictation-retry", [g, tail @ ..]) if retry_flags(tail) => DictationRetry {
            instance,
            generation: generation(g)?,
            confirm: tail.contains(&"--confirm"),
            accept_upload: tail.contains(&"--accept-upload"),
            accept_text_upload: tail.contains(&"--accept-text-upload"),
        },
        ("dictation-fragment", [g, token, tail @ ..])
            if positional(token) && recovery_flags(tail) =>
        {
            DictationFragment {
                instance,
                generation: generation(g)?,
                token: (*token).into(),
                confirm: tail.contains(&"--confirm"),
                accept_upload: tail.contains(&"--accept-upload"),
            }
        }
        ("file-status", [operation, g]) if positional(operation) => FileStatus {
            instance,
            operation: (*operation).into(),
            generation: generation(g)?,
        },
        ("file-result", [operation, g]) if positional(operation) => FileResult {
            instance,
            operation: (*operation).into(),
            generation: generation(g)?,
        },
        ("file-retry", [operation, g, tail @ ..])
            if positional(operation) && recovery_flags(tail) =>
        {
            FileRetry {
                instance,
                operation: (*operation).into(),
                generation: generation(g)?,
                confirm: tail.contains(&"--confirm"),
                accept_upload: tail.contains(&"--accept-upload"),
            }
        }
        _ => return Err(invalid()),
    })
}

fn retry_flags(words: &[&str]) -> bool {
    let mut audio_flags = words.to_vec();
    if let Some(index) = audio_flags
        .iter()
        .position(|&word| word == "--accept-text-upload")
    {
        audio_flags.remove(index);
    }
    recovery_flags(&audio_flags)
}

fn recovery_flags(words: &[&str]) -> bool {
    matches!(
        words,
        [] | ["--confirm"]
            | ["--accept-upload"]
            | ["--confirm", "--accept-upload"]
            | ["--accept-upload", "--confirm"]
    )
}

fn positional(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('-')
}

fn boolean(value: &str) -> Result<bool, Response> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(invalid()),
    }
}

fn language(value: &str) -> Result<String, Response> {
    match value {
        "auto" => Ok(String::new()),
        code if !code.is_empty() && voiceport_core::language::supported(code) => Ok(code.into()),
        _ => Err(invalid()),
    }
}

fn absolute_path(value: &str) -> Result<PathBuf, Response> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(invalid());
    }
    Ok(path)
}

fn models(words: &[&str]) -> Result<ModelsRequest, Response> {
    if let ["recommend", options @ ..] = words {
        let mut requested_language = None;
        let mut preview = None;
        let mut pairs = options.chunks_exact(2);
        for pair in &mut pairs {
            match pair {
                ["--language", code] if requested_language.is_none() => {
                    requested_language = Some(language(code)?);
                }
                ["--preview", mode] if preview.is_none() => {
                    preview = Some(match *mode {
                        "any" => ModelPreview::Any,
                        "live" => ModelPreview::Live,
                        "after-stop" => ModelPreview::AfterStop,
                        _ => return Err(invalid()),
                    });
                }
                _ => return Err(invalid()),
            }
        }
        if !pairs.remainder().is_empty() {
            return Err(invalid());
        }
        return Ok(ModelsRequest::Recommend {
            language: requested_language,
            preview: preview.unwrap_or_default(),
        });
    }
    let mutation = match words {
        ["download", id] if positional(id) => ModelMutation::Download { id: (*id).into() },
        ["update", id] if positional(id) => ModelMutation::Update { id: (*id).into() },
        ["import", id, directory] if positional(id) => ModelMutation::Import {
            id: (*id).into(),
            directory: absolute_path(directory)?,
        },
        ["remove", id] if positional(id) => ModelMutation::Remove { id: (*id).into() },
        ["install-engine"] => ModelMutation::InstallEngine,
        _ => {
            return match words {
                ["details", id] if positional(id) => {
                    Ok(ModelsRequest::Details { id: (*id).into() })
                }
                ["status", operation] if positional(operation) => Ok(ModelsRequest::Status {
                    operation: (*operation).into(),
                }),
                ["cancel", operation] if positional(operation) => Ok(ModelsRequest::Cancel {
                    operation: (*operation).into(),
                }),
                ["start", operation, rest @ ..]
                    if positional(operation) && (rest.is_empty() || *rest == ["--confirm"]) =>
                {
                    Ok(ModelsRequest::Start {
                        operation: (*operation).into(),
                        confirm: !rest.is_empty(),
                    })
                }
                _ => Err(invalid()),
            };
        }
    };
    Ok(ModelsRequest::Plan { mutation })
}

fn preferences(words: &[&str]) -> Result<PreferencesRequest, Response> {
    use PreferencesRequest::*;
    Ok(match words {
        ["get"] => Get,
        ["set", "language", code] => Language {
            language: language(code)?,
        },
        ["set", "automatic-input", enabled] => AutomaticInput {
            enabled: boolean(enabled)?,
        },
        ["set", "status-overlay", enabled] => StatusOverlay {
            enabled: boolean(enabled)?,
        },
        ["set", "recording-ready-cue", enabled] => RecordingReadyCue {
            enabled: boolean(enabled)?,
        },
        ["set", "recording-mode", "toggle"] => RecordingMode {
            mode: voiceport_control::RecordingMode::Toggle,
        },
        ["set", "recording-mode", "hold"] => RecordingMode {
            mode: voiceport_control::RecordingMode::Hold,
        },
        _ => return Err(invalid()),
    })
}

fn microphone(words: &[&str]) -> Result<MicrophoneRequest, Response> {
    use MicrophoneRequest::*;
    Ok(match words {
        ["list"] => List,
        ["status"] => Status,
        ["select", "--system"] => Select { uid: None },
        ["select", "--device", uid] if positional(uid) => Select {
            uid: Some((*uid).into()),
        },
        ["test-start", "--confirm"] => TestStart { confirm: true },
        ["test-start"] => {
            return Err(Response::error(
                "confirmation_required",
                "Use --confirm after the user authorizes a local microphone level test.",
            ));
        }
        ["test-stop", operation] if positional(operation) => TestStop {
            operation: (*operation).into(),
        },
        _ => return Err(invalid()),
    })
}

fn dictionary(words: &[&str]) -> Result<DictionaryRequest, Response> {
    use DictionaryRequest::*;
    Ok(match words {
        ["show"] => Show,
        ["show", "--offset", offset, options @ ..] => ShowPage {
            offset: offset.parse().map_err(|_| invalid())?,
            revision: match options {
                [] => None,
                ["--revision", revision] if positional(revision) => Some((*revision).into()),
                _ => return Err(invalid()),
            },
        },
        ["set", enabled, "--stdin"] => Set {
            enabled: boolean(enabled)?,
            rules: stdin_text()?,
        },
        ["preview", "--stdin"] => Preview {
            text: stdin_text()?,
        },
        ["import", path, options @ ..] => Import {
            path: absolute_path(path)?,
            mode: match options {
                [] | ["--merge"] => DictionaryImportMode::Merge,
                ["--replace"] => DictionaryImportMode::Replace,
                _ => return Err(invalid()),
            },
        },
        ["import-preview", operation, offset] if positional(operation) => ImportPreview {
            operation: (*operation).into(),
            offset: offset.parse().map_err(|_| invalid())?,
        },
        ["import-apply", operation, "--confirm"] if positional(operation) => ImportApply {
            operation: (*operation).into(),
            confirm: true,
        },
        ["import-cancel", operation] if positional(operation) => ImportCancel {
            operation: (*operation).into(),
        },
        ["export", "--output", path] => Export {
            path: absolute_path(path)?,
        },
        ["output", "show"] => OutputShow,
        ["output", "processing"] => TextProcessingShow,
        ["output", "processing", "local"] => TextProcessingLocal,
        ["output", "processing", "openai", "--accept-text-upload"] => TextProcessingOpenAi {
            accept_text_upload: true,
        },
        ["output", "set", rule, enabled] => OutputSet {
            rule: match *rule {
                "trim-edges" => OutputRule::TrimEdges,
                "normalize-newlines" => OutputRule::NormalizeNewlines,
                _ => return Err(invalid()),
            },
            enabled: boolean(enabled)?,
        },
        ["output", "preview", "--stdin"] => OutputPreview {
            text: stdin_text()?,
        },
        _ => return Err(invalid()),
    })
}

fn stdin_text() -> Result<String, Response> {
    const LIMIT: u64 = 24_000;
    let stdin = std::io::stdin();
    let failure = || {
        Response::error(
            "invalid_arguments",
            "Supply UTF-8 text of at most 24000 bytes through a pipe or file on stdin.",
        )
    };
    if stdin.is_terminal() {
        return Err(failure());
    }
    let mut result = String::new();
    stdin
        .take(LIMIT + 1)
        .read_to_string(&mut result)
        .map_err(|_| failure())?;
    if result.len() as u64 > LIMIT {
        return Err(failure());
    }
    Ok(result)
}

fn scenes(words: &[&str]) -> Result<ScenesRequest, Response> {
    use ScenesRequest::*;
    Ok(match words {
        ["list"] => List,
        [
            "add",
            name,
            "--source",
            source,
            "--language",
            code,
            "--dictionary",
            enabled,
        ] if positional(name) && positional(source) => Add {
            name: (*name).into(),
            source: (*source).into(),
            language: language(code)?,
            dictionary_enabled: boolean(enabled)?,
        },
        ["remove", name, rest @ ..]
            if positional(name) && (rest.is_empty() || *rest == ["--confirm"]) =>
        {
            Remove {
                name: (*name).into(),
                confirm: !rest.is_empty(),
            }
        }
        ["preview", name] if positional(name) => Preview {
            name: (*name).into(),
        },
        ["apply-plan", operation, rest @ ..]
            if positional(operation)
                && matches!(
                    rest,
                    [] | ["--confirm"]
                        | ["--accept-upload"]
                        | ["--confirm", "--accept-upload"]
                        | ["--accept-upload", "--confirm"]
                ) =>
        {
            ApplyPlan {
                operation: (*operation).into(),
                confirm: rest.contains(&"--confirm"),
                accept_upload: rest.contains(&"--accept-upload"),
            }
        }
        ["apply", name] if positional(name) => Apply {
            name: (*name).into(),
        },
        _ => return Err(invalid()),
    })
}

fn app_rules(words: &[&str]) -> Result<AppRulesRequest, Response> {
    use AppRulesRequest::*;
    let [verb, values @ ..] = words else {
        return Err(invalid());
    };
    let values = match *verb {
        "set" | "remove" | "match" => values.strip_prefix(&["--"]).unwrap_or(values),
        _ => values,
    };
    Ok(match (*verb, values) {
        ("list", []) => List,
        ("enable", [value]) => Enable {
            enabled: boolean(value)?,
        },
        ("set", [id, scene]) if !id.is_empty() && !scene.is_empty() => Set {
            bundle_id: (*id).into(),
            scene: (*scene).into(),
        },
        ("remove", [id]) if !id.is_empty() => Remove {
            bundle_id: (*id).into(),
        },
        ("preview", []) => Preview { bundle_id: None },
        ("preview", [id]) if positional(id) => Preview {
            bundle_id: Some((*id).into()),
        },
        ("local-source", [id]) if positional(id) => LocalSource {
            bundle_id: (*id).into(),
        },
        ("local-source", [id, scene, value, rest @ ..])
            if positional(id)
                && positional(scene)
                && (rest.is_empty() || *rest == ["--confirm"]) =>
        {
            SetLocalSource {
                bundle_id: (*id).into(),
                scene: (*scene).into(),
                enabled: boolean(value)?,
                confirm: !rest.is_empty(),
            }
        }
        ("match", []) => Match { bundle_id: None },
        ("match", [id]) if !id.is_empty() => Match {
            bundle_id: Some((*id).into()),
        },
        _ => return Err(invalid()),
    })
}

// Preserve the original show request and output on both sides of an upgrade.
// Only an explicitly requested entry may be reassembled across IPC frames.
#[cfg(target_os = "macos")]
pub(super) fn history_show(path: &std::path::Path, id: String) -> Result<Response, Response> {
    use voiceport_control::transport;
    let call = |request| transport::call(path, Action::History { request });
    let first = call(HistoryRequest::Show { id: id.clone() })?;
    if first
        .error
        .as_ref()
        .is_none_or(|e| e.code != "frame_too_large")
    {
        return Ok(first);
    }
    let malformed = || Response::error("protocol_error", "Incomplete history reply.");
    let mut text = String::new();
    let mut expected = None;
    let mut risk = None;
    loop {
        let part = call(HistoryRequest::ShowPart {
            id: id.clone(),
            offset: text.len(),
        })?;
        if part.error.is_some() {
            return Ok(part);
        }
        let data = part.data;
        let bytes = data["bytes"].as_u64().ok_or_else(malformed)?;
        let chunk = data["text"].as_str().ok_or_else(malformed)?;
        if data["id"] != id
            || data["offset"] != text.len()
            || chunk.is_empty()
            || *expected.get_or_insert(bytes) != bytes
            || text.len() + chunk.len() > bytes as usize
        {
            return Err(malformed());
        }
        if let Some(value) = data.get("writeRisk") {
            if !matches!(
                value.as_str(),
                Some("partial" | "uncertain" | "possibleDuplicate")
            ) {
                return Err(malformed());
            }
            risk = Some(value.clone());
        }
        text.push_str(chunk);
        if text.len() == bytes as usize {
            let mut data = serde_json::json!({"id":id,"text":text});
            if let Some(risk) = risk {
                data["writeRisk"] = risk;
            }
            return Ok(Response::ok(data));
        }
    }
}

fn history(words: &[&str]) -> Result<HistoryRequest, Response> {
    use HistoryRequest::*;
    Ok(match words {
        ["overview"] => Overview,
        ["list", filters @ ..] => {
            let (mut limit, mut query, mut delivery, mut application) = (None, None, None, None);
            let mut offset = None;
            for pair in filters.chunks(2) {
                match pair {
                    ["--limit", value] if limit.is_none() => {
                        limit = Some(
                            value
                                .parse()
                                .ok()
                                .filter(|n| (1..=100).contains(n))
                                .ok_or_else(invalid)?,
                        );
                    }
                    ["--offset", value] if offset.is_none() => {
                        offset = Some(value.parse().map_err(|_| invalid())?);
                    }
                    ["--query", value] if query.is_none() => query = Some((*value).into()),
                    ["--application", value] if application.is_none() && positional(value) => {
                        application = Some((*value).into());
                    }
                    ["--delivery", value] if delivery.is_none() => {
                        delivery = Some(match *value {
                            "confirmed" => HistoryDelivery::Confirmed,
                            "failed" => HistoryDelivery::Failed,
                            "uncertain" => HistoryDelivery::Uncertain,
                            "not-sent" => HistoryDelivery::NotSent,
                            "pending" => HistoryDelivery::Pending,
                            _ => return Err(invalid()),
                        });
                    }
                    _ => return Err(invalid()),
                }
            }
            List {
                limit: limit.unwrap_or(20),
                offset,
                query,
                delivery,
                application,
            }
        }
        ["show", id] if positional(id) => Show { id: (*id).into() },
        ["clear"] => Clear { confirm: false },
        ["clear", "--confirm"] => Clear { confirm: true },
        ["settings"] => Settings {
            enabled: None,
            confirm: false,
        },
        ["settings", enabled] => Settings {
            enabled: Some(boolean(enabled)?),
            confirm: false,
        },
        ["settings", "off", "--confirm"] => Settings {
            enabled: Some(false),
            confirm: true,
        },
        _ => return Err(invalid()),
    })
}

fn file(words: &[&str]) -> Result<FileRequest, Response> {
    use FileRequest::*;
    Ok(match words {
        ["sources"] => Sources {
            language: String::new(),
        },
        ["sources", "--language", code] => Sources {
            language: language(code)?,
        },
        ["plan", path, "--source", source, rest @ ..] if positional(source) => Plan {
            path: absolute_path(path)?,
            source: (*source).into(),
            language: match rest {
                [] => String::new(),
                ["--language", code] => language(code)?,
                _ => return Err(invalid()),
            },
        },
        ["start", operation, rest @ ..]
            if positional(operation) && (rest.is_empty() || *rest == ["--confirm"]) =>
        {
            Start {
                operation: (*operation).into(),
                confirm: !rest.is_empty(),
            }
        }
        ["status", operation] if positional(operation) => Status {
            operation: (*operation).into(),
        },
        ["result", operation] if positional(operation) => Result {
            operation: (*operation).into(),
        },
        ["cancel", operation] if positional(operation) => Cancel {
            operation: (*operation).into(),
        },
        ["export", operation, "--output", path, rest @ ..] if positional(operation) => Export {
            operation: (*operation).into(),
            path: absolute_path(path)?,
            format: match rest {
                [] => FileFormat::Text,
                ["--format", format] => format.parse().map_err(|_| invalid())?,
                _ => return Err(invalid()),
            },
        },
        _ => return Err(invalid()),
    })
}

#[test]
fn text_processing_requires_explicit_text_consent() {
    assert!(retry_flags(&["--confirm", "--accept-text-upload"]));
    assert!(!recovery_flags(&["--confirm", "--accept-text-upload"]));
    assert!(!retry_flags(&[
        "--accept-text-upload",
        "--accept-text-upload"
    ]));
    assert!(matches!(
        dictionary(&["output", "processing"]),
        Ok(DictionaryRequest::TextProcessingShow)
    ));
    assert!(matches!(
        dictionary(&["output", "processing", "local"]),
        Ok(DictionaryRequest::TextProcessingLocal)
    ));
    assert!(dictionary(&["output", "processing", "openai"]).is_err());
    assert!(dictionary(&["output", "processing", "openai", "--accept-upload"]).is_err());
    assert!(matches!(
        dictionary(&["output", "processing", "openai", "--accept-text-upload"]),
        Ok(DictionaryRequest::TextProcessingOpenAi {
            accept_text_upload: true
        })
    ));
}
