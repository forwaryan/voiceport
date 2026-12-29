//! Local automation commands. Parse completely before connecting; never retry mutations.
use serde_json::json;
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};
use voiceport_control::{Action, Response};
mod local_file;
mod product;

const GROUPS: &[&str] = &[
    "status",
    "app",
    "sources",
    "plugins",
    "dictation",
    "transcribe-local",
    "skills",
    "qq",
];
const GUIDES: &[(&str, &str)] = &[
    ("core", include_str!("../../../skills/voiceport/SKILL.md")),
    (
        "cli",
        include_str!("../../../skills/voiceport/references/cli.md"),
    ),
    (
        "workflows",
        include_str!("../../../skills/voiceport/references/workflows.md"),
    ),
    (
        "trace",
        include_str!("../../../skills/voiceport/references/operation-trace.md"),
    ),
    (
        "plugins",
        include_str!("../../../skills/voiceport-plugins/SKILL.md"),
    ),
    (
        "plugin-examples",
        include_str!("../../../skills/voiceport-plugins/references/examples.md"),
    ),
    (
        "plugin-protocol",
        include_str!("../../../docs/TRANSCRIPTION_PLUGINS.md"),
    ),
    (
        "plugin-template",
        include_str!("../../../skills/voiceport-plugins/templates/json_http_adapter.py"),
    ),
];
const HELP: &str = "voiceport [--json] [--socket ABSOLUTE_PATH] COMMAND

status | app status/capabilities/show/open/quit
app open files (aliases: app open file, file open)
app open history | app open updates | app open diagnostics
app update check/status/plan/auto-check/download/install/cancel-auto-install
app update auto-check [on|off|interval HOURS] (hours: 1, 6, 12, 24)
app update trace TRACE_ID (offline macOS diagnostics)
trace TRACE_ID (offline diagnostics across operations, dictation and update)
sources list/show/destination/add/update/remove/select/secret/test
sources probe ID|--all [--language CODE|auto] [--accept-upload]
sources probe-result/probe-cancel OPERATION
plugins list/show/import
dictation start/stop/retry/fragment/transcribe-fragment/cancel/result/gui-result/copy-last/paste-last
dictation trace TRACE_ID (offline macOS diagnostics)
preferences get/set
shortcut get/validate/set
first-run status/check-input/open/trial/practice
gui-jobs list/dictation-result/dictation-retry/dictation-fragment/file-status/file-result/file-retry/batch-retry
   GUI dictation retry requires --accept-text-upload when the original session uses OpenAI text processing.
microphone list/status/select/test-start/test-stop/open
models recommend [--language CODE|auto] [--preview any|live|after-stop]
models list/details/refresh/open/download/update/import/remove/install-engine/start/status/cancel
dictionary show/set/preview/import/import-preview/import-apply/import-cancel/export (post-transcription replacements)
   Use [整句] on its own line before an original → replacement pair for whole-phrase expansion.
dictionary output show/set/preview
 dictionary output processing [local|openai --accept-text-upload]
   OpenAI receives full GUI transcripts, including local dictation, after removal of one configured trailing stop phrase, except for local whole-phrase matches. Requires a separate key configured in Settings.
scenes list/add/remove/apply/preview/apply-plan
app-rules list/enable/set/remove/match/preview/local-source
history list/show/overview/clear/settings
file open/sources/plan/start/status/result/cancel/export
transcribe-local AUDIO [AUDIO ...] --model ID [--language CODE|auto]
    [--output-dir ABSOLUTE_DIR [--format text|markdown|srt]] (no App or socket)
qq doctor [--qq ABSOLUTE_APP_PATH] (offline installation check)
skills list | skills get [GUIDE]
Guides: core, cli, workflows, plugins, plugin-examples, plugin-protocol, plugin-template
--version

Use voiceport skills get cli for complete arguments.
App control requires the running macOS App at the chosen socket.
Use COMMAND --help or help COMMAND for offline group help.
Legacy help/host/demo/doctor/transcribe are also available.";
#[derive(Clone, Copy)]
enum TraceQuery {
    Dictation,
    Update,
    Any,
}

#[cfg(target_os = "macos")]
fn query_any_trace(
    path: &std::path::Path,
    id: voiceport_control::trace::TraceId,
) -> Result<serde_json::Value, Response> {
    use voiceport_control::trace;
    let not_found = |error: &Response| {
        error
            .error
            .as_ref()
            .is_some_and(|failure| failure.code == "not_found")
    };
    match trace::operations::Journal::for_socket(path).query(id) {
        Ok(report) => {
            return Ok(json!({
                "trace_id": id,
                "kind": "operations",
                "start_retained": report.start_retained,
                "events": report.events,
            }));
        }
        Err(error) if not_found(&error) => {}
        Err(error) => return Err(error),
    }
    match trace::Journal::for_socket(path).query(id) {
        Ok(report) => {
            return Ok(json!({
                "trace_id": id,
                "kind": "dictation",
                "start_retained": report.trigger_retained,
                "trigger_retained": report.trigger_retained,
                "events": report.events,
            }));
        }
        Err(error) if not_found(&error) => {}
        Err(error) => return Err(error),
    }
    match trace::update::Journal::for_socket(path).query(id) {
        Ok(report) => Ok(json!({
            "trace_id": id,
            "kind": "update",
            "start_retained": report.start_retained,
            "download_ids": report.download_ids,
            "install_ids": report.install_ids,
            "events": report.events,
        })),
        Err(error) => Err(error),
    }
}

fn invalid() -> Response {
    Response::error(
        "invalid_arguments",
        "Invalid arguments. Run voiceport --help or voiceport skills get cli.",
    )
}
pub fn print_result(response: Response, json_output: bool) -> u8 {
    let exit = response.exit_code();
    write_result(
        &response,
        json_output,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
    .expect("write CLI result");
    exit
}

fn write_result(
    response: &Response,
    json_output: bool,
    stdout: &mut impl std::io::Write,
    stderr: &mut impl std::io::Write,
) -> std::io::Result<()> {
    if json_output {
        writeln!(
            stdout,
            "{}",
            serde_json::to_string(response).expect("response serializes")
        )
    } else if let Some(error) = &response.error {
        writeln!(stderr, "VoicePort: {}: {}", error.code, error.message)?;
        if !response.data.is_null() {
            writeln!(
                stdout,
                "{}",
                serde_json::to_string_pretty(&response.data).unwrap()
            )?;
        }
        Ok(())
    } else if let Some(text) = response.data.get("text").and_then(|v| v.as_str()) {
        write_text_result(response, text, stdout, stderr)
    } else {
        writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&response.data).unwrap()
        )
    }
}

fn write_text_result(
    response: &Response,
    text: &str,
    stdout: &mut impl std::io::Write,
    stderr: &mut impl std::io::Write,
) -> std::io::Result<()> {
    if let Some(error) = response.data["text_processing_error"].as_str() {
        writeln!(stderr, "VoicePort: 文字整理失败，以下为转写原文。{error}")?;
    }
    writeln!(stdout, "{text}")
}

fn is_group(arg: &OsString) -> bool {
    GROUPS
        .iter()
        .chain(product::GROUPS)
        .any(|group| arg == group)
}

/// None delegates the byte-preserving original command line to the portable CLI.
pub async fn run(raw: &[OsString]) -> Option<u8> {
    let managed = raw
        .iter()
        .any(|a| ["--json", "--socket", "--version"].iter().any(|f| a == f))
        || raw.first().is_some_and(is_group)
        || (raw.first().is_some_and(|a| a == "help") && raw.get(1).is_some_and(is_group));
    if !managed {
        return None;
    }
    let json_output = wants_json(raw);
    let args: Result<Vec<_>, _> = raw
        .iter()
        .map(|a| a.to_str().map(str::to_owned).ok_or(()))
        .collect();
    let response = match args {
        Ok(args) => execute(args).await,
        Err(_) => Err(invalid()),
    }
    .unwrap_or_else(|e| e);
    Some(print_result(response, json_output))
}

fn wants_json(raw: &[OsString]) -> bool {
    let mut flags = raw.iter();
    let mut json_output = false;
    while let Some(arg) = flags.next() {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            json_output = true;
        } else if arg.to_str().is_some_and(option_takes_value) {
            flags.next();
        }
    }
    json_output
}

fn take_options(args: &mut Vec<String>) -> Result<Option<PathBuf>, Response> {
    let mut socket = None;
    let mut seen_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => break,
            "--json" if !seen_json => {
                seen_json = true;
                args.remove(i);
            }
            "--socket" if socket.is_none() => {
                if i + 1 >= args.len() {
                    return Err(invalid());
                }
                socket = Some(PathBuf::from(args.remove(i + 1)));
                args.remove(i);
            }
            value if option_takes_value(value) => i += 2,
            _ => i += 1,
        }
    }
    Ok(socket)
}

async fn execute(mut args: Vec<String>) -> Result<Response, Response> {
    let socket = take_options(&mut args)?;
    if args.as_slice() == ["--version"] {
        let mut version = json!({"version":env!("CARGO_PKG_VERSION"),"control_schema":1});
        if voiceport_core::test_build::active() {
            version["build_profile"] = "test".into();
        }
        return Ok(Response::ok(version));
    }
    if args.is_empty()
        || matches!(args.as_slice(), [s] if matches!(s.as_str(), "help" | "--help" | "-h"))
    {
        return Ok(Response::ok(json!({"text":HELP})));
    }
    if socket.is_some()
        && (args[0] == "transcribe-local"
            || matches!(args.as_slice(), [help, group] if help == "help" && group == "transcribe-local"))
    {
        return Err(invalid());
    }
    if let Some(text) = contextual_help(&args) {
        return Ok(Response::ok(json!({"text":text})));
    }
    if args[0] == "transcribe-local" {
        return local_file::execute(&args[1..]).await;
    }
    if args[0] == "skills" {
        return match args.get(1).map(String::as_str) {
            Some("list") if args.len() == 2 => Ok(Response::ok(
                json!({"version":env!("CARGO_PKG_VERSION"),"skills":GUIDES.iter().map(|(name, _)| *name).collect::<Vec<_>>()}),
            )),
            Some("get") if (2..=3).contains(&args.len()) => {
                let guide = args.get(2).map_or("core", String::as_str);
                let text = GUIDES
                    .iter()
                    .find_map(|(name, text)| (*name == guide).then_some(*text))
                    .ok_or_else(invalid)?;
                Ok(Response::ok(
                    json!({"version":env!("CARGO_PKG_VERSION"),"guide":guide,"text":text}),
                ))
            }
            _ => Err(invalid()),
        };
    }
    if args[0] == "qq" {
        if socket.is_some() {
            return Err(invalid());
        }
        let words: Vec<_> = args.iter().map(String::as_str).collect();
        return match words.as_slice() {
            ["qq", "doctor"] => crate::qq::doctor(None),
            ["qq", "doctor", "--qq", path] => crate::qq::doctor(Some(path)),
            _ => Err(invalid()),
        };
    }
    let trace = match args.as_slice() {
        [group, verb, rest @ ..] if group == "dictation" && verb == "trace" => {
            Some((TraceQuery::Dictation, rest))
        }
        [app, group, verb, rest @ ..] if app == "app" && group == "update" && verb == "trace" => {
            Some((TraceQuery::Update, rest))
        }
        [verb, rest @ ..] if verb == "trace" => Some((TraceQuery::Any, rest)),
        _ => None,
    };
    if let Some((kind, rest)) = trace {
        let [id] = rest else {
            return Err(invalid());
        };
        let id = id
            .parse::<voiceport_control::trace::TraceId>()
            .map_err(|_| invalid())?;
        #[cfg(target_os = "macos")]
        {
            let path = control_path(socket)?;
            use voiceport_control::trace;
            let report = match kind {
                TraceQuery::Dictation => json!(trace::Journal::for_socket(&path).query(id)?),
                TraceQuery::Update => json!(trace::update::Journal::for_socket(&path).query(id)?),
                TraceQuery::Any => query_any_trace(&path, id)?,
            };
            return Ok(Response::ok(report));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = kind;
            #[cfg(windows)]
            if matches!(kind, TraceQuery::Any) {
                use voiceport_control::trace::operations;
                let report = operations::Journal::for_default().query(id)?;
                return Ok(Response::ok(json!({
                    "trace_id": id,
                    "kind": "operations",
                    "start_retained": report.start_retained,
                    "events": report.events,
                })));
            }
            return Err(Response::error(
                "unsupported",
                match kind {
                    TraceQuery::Update => "Update traces are available on macOS.",
                    TraceQuery::Dictation => "Dictation traces are available on macOS.",
                    TraceQuery::Any => "This trace is available on macOS or the Windows desktop.",
                },
            ));
        }
    }
    let expectation = status_expectation(&args)?;
    let action = if expectation.is_some() {
        Action::Status
    } else {
        parse(&args)?
    };
    #[cfg(target_os = "macos")]
    {
        use voiceport_control::transport;
        let response = control_path(socket).and_then(|path| match action {
            Action::History {
                request: voiceport_control::HistoryRequest::Show { id },
            } => product::history_show(&path, id),
            Action::Result { operation } => {
                voiceport_control::result_parts::read(operation, |action| {
                    transport::call(&path, action)
                })
            }
            other => transport::call(&path, other),
        });
        if let Some((bundle, pid)) = expectation {
            let attach = |mut response: Response| {
                let readiness = voiceport_control::readiness::assess(&bundle, pid, &response);
                if let Some(data) = response.data.as_object_mut() {
                    data.insert("readiness".into(), json!(readiness));
                } else {
                    response.data = json!({"readiness": readiness});
                }
                response
            };
            response.map(&attach).map_err(attach)
        } else {
            response
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (socket, action, expectation);
        Err(Response::error(
            "unsupported",
            "App control is supported only on macOS. Portable host/demo/doctor/transcribe remain available.",
        ))
    }
}
#[cfg(target_os = "macos")]
fn control_path(socket: Option<PathBuf>) -> Result<PathBuf, Response> {
    use voiceport_control::transport;
    if voiceport_core::test_build::active() {
        let test_path = transport::test_path();
        if socket.is_some_and(|path| path != test_path) {
            return Err(Response::error(
                "invalid_arguments",
                "VoicePort Test only connects to its dedicated control socket.",
            ));
        }
        Ok(test_path)
    } else {
        socket.map_or_else(transport::path_from_env, Ok)
    }
}

/// The acceptance CLI has one read-only entry and never resolves other paths.
#[cfg(target_os = "macos")]
pub fn acceptance_status(run_id: &str, raw: &[OsString]) -> u8 {
    use voiceport_control::{readiness, transport};
    let words: Option<Vec<_>> = raw.iter().map(|word| word.to_str()).collect();
    let response = (|| {
        let Some(
            [
                "--json",
                "status",
                "--expect-bundle",
                bundle,
                "--expect-pid",
                pid,
            ],
        ) = words.as_deref()
        else {
            return Err(invalid());
        };
        let bundle = std::path::Path::new(bundle);
        let pid = pid.parse::<u32>().ok().filter(|pid| *pid > 0);
        let Some(pid) = pid.filter(|_| bundle.is_absolute()) else {
            return Err(invalid());
        };
        let path = transport::acceptance_path();
        let mut response = transport::call(
            &path,
            Action::AcceptanceStatus {
                run_id: run_id.into(),
                pid,
            },
        )?;
        if response.error.is_some() {
            return Err(response);
        }
        let receipt = readiness::assess(bundle, Some(pid), &response);
        if receipt.instance != readiness::Instance::Matched
            || response.data["acceptance"]["run_id"].as_str() != Some(run_id)
            || response.data["socket"].as_str() != path.to_str()
        {
            return Err(Response::error(
                "instance_mismatch",
                "Acceptance status identity did not match.",
            ));
        }
        response.data["readiness"] = json!(receipt);
        Ok(response)
    })();
    print_result(response.unwrap_or_else(|err| err), true)
}

pub fn help() -> &'static str {
    HELP
}
fn status_expectation(args: &[String]) -> Result<Option<(PathBuf, Option<u32>)>, Response> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let rest = match words.as_slice() {
        ["status", rest @ ..] | ["app", "status", rest @ ..] if !rest.is_empty() => rest,
        _ => return Ok(None),
    };
    let mut bundle = None;
    let mut pid = None;
    for pair in rest.chunks(2) {
        match pair {
            ["--expect-bundle", value] if bundle.is_none() => {
                let path = PathBuf::from(value);
                if !path.is_absolute() {
                    return Err(invalid());
                }
                bundle = Some(path);
            }
            ["--expect-pid", value] if pid.is_none() => {
                pid = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|pid| *pid != 0)
                        .ok_or_else(invalid)?,
                );
            }
            _ => return Err(invalid()),
        }
    }
    Ok(Some((bundle.ok_or_else(invalid)?, pid)))
}

fn option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "--socket"
            | "--expect-bundle"
            | "--expect-pid"
            | "--target-pid"
            | "--target-bundle"
            | "--qq"
            | "--plugin"
            | "--name"
            | "--enabled"
            | "--set"
            | "--secret-stdin"
            | "--source"
            | "--model"
            | "--language"
            | "--preview"
            | "--dictionary"
            | "--device"
            | "--limit"
            | "--offset"
            | "--revision"
            | "--query"
            | "--delivery"
            | "--application"
            | "--output"
            | "--output-dir"
            | "--format"
    )
}
/// Reuse the embedded reference so group help stays version-matched and offline.
fn contextual_help(args: &[String]) -> Option<String> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let is_help = |word: &str| matches!(word, "help" | "--help" | "-h");
    let path = match words.as_slice() {
        ["help", path @ ..] if !path.is_empty() => path,
        [path @ .., flag] if is_help(flag) && !path.is_empty() => path,
        _ => return None,
    };
    let (group, rest) = match path {
        ["app", "update", rest @ ..] => ("app update", rest),
        ["dictionary", "output", rest @ ..] => ("dictionary output", rest),
        ["first-run", "trial" | "practice", "start" | "result"] => ("first-run", &[][..]),
        [group, rest @ ..] => (*group, rest),
        [] => return None,
    };
    let (group, verbs, section): (&str, &[&str], &str) = match group {
        "status" => ("status", &[], "App commands (macOS)"),
        "app" => (
            "app",
            &["status", "show", "quit", "open", "capabilities"],
            "App commands (macOS)",
        ),
        "app update" => (
            "app update",
            &[
                "check",
                "status",
                "trace",
                "plan",
                "auto-check",
                "download",
                "install",
                "cancel-auto-install",
            ],
            "App commands (macOS)",
        ),
        "sources" => (
            "sources",
            &[
                "list",
                "show",
                "add",
                "update",
                "remove",
                "select",
                "secret",
                "test",
                "probe",
                "probe-result",
                "probe-cancel",
                "destination",
            ],
            "Sources and plugins",
        ),
        "plugins" => (
            "plugins",
            &["list", "show", "import"],
            "Sources and plugins",
        ),
        "dictation" => (
            "dictation",
            &[
                "start",
                "stop",
                "retry",
                "fragment",
                "transcribe-fragment",
                "cancel",
                "result",
                "gui-result",
                "trace",
                "copy-last",
                "paste-last",
            ],
            "Dictation and test operations",
        ),
        "preferences" => ("preferences", &["get", "set"], "Preferences"),
        "gui-jobs" => (
            "gui-jobs",
            &[
                "list",
                "dictation-result",
                "dictation-retry",
                "dictation-fragment",
                "file-status",
                "file-result",
                "file-retry",
                "batch-retry",
            ],
            "GUI jobs",
        ),
        "first-run" => (
            "first-run",
            &["status", "check-input", "open", "trial", "practice"],
            "First-run checks",
        ),
        "shortcut" => ("shortcut", &["get", "validate", "set"], "Shortcut"),
        "microphone" => (
            "microphone",
            &[
                "list",
                "status",
                "select",
                "test-start",
                "test-stop",
                "open",
            ],
            "Microphone",
        ),
        "models" => (
            "models",
            &[
                "list",
                "recommend",
                "details",
                "refresh",
                "open",
                "download",
                "update",
                "import",
                "remove",
                "install-engine",
                "start",
                "status",
                "cancel",
            ],
            "Local models",
        ),
        "dictionary" => (
            "dictionary",
            &[
                "show",
                "set",
                "preview",
                "output",
                "import",
                "import-preview",
                "import-apply",
                "import-cancel",
                "export",
            ],
            "Dictionary and scenes",
        ),
        "dictionary output" => (
            "dictionary output",
            &["show", "set", "preview", "processing"],
            "Dictionary and scenes",
        ),
        "scenes" => (
            "scenes",
            &["list", "add", "remove", "apply", "preview", "apply-plan"],
            "Dictionary and scenes",
        ),
        "app-rules" => (
            "app-rules",
            &[
                "list",
                "enable",
                "set",
                "remove",
                "match",
                "preview",
                "local-source",
            ],
            "Application output rules",
        ),
        "history" => (
            "history",
            &["list", "show", "overview", "clear", "settings"],
            "Recent dictation",
        ),
        "file" => (
            "file",
            &[
                "open", "sources", "plan", "start", "status", "result", "cancel", "export",
            ],
            "Single-file transcription",
        ),
        "transcribe-local" => (
            "transcribe-local",
            &[],
            "Standalone local file transcription",
        ),
        "qq" => ("qq", &["doctor"], "QQ installation diagnostics (macOS)"),
        "skills" => ("skills", &["list", "get"], "Offline commands"),
        _ => return None,
    };
    if !matches!(rest, [] | [_]) || rest.first().is_some_and(|verb| !verbs.contains(verb)) {
        return None;
    }
    let reference = GUIDES.iter().find(|(name, _)| *name == "cli")?.1;
    let heading = format!("## {section}\n");
    let content = reference.split_once(&heading)?.1.split("\n## ").next()?;
    let socket_option = if group == "transcribe-local" {
        ""
    } else {
        " [--socket ABSOLUTE_PATH]"
    };
    Some(format!(
        "voiceport [--json]{socket_option} {group}\n\n{}",
        content.trim()
    ))
}
fn parse(args: &[String]) -> Result<Action, Response> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let action = match words.as_slice() {
        ["status"] | ["app", "status"] => Action::Status,
        ["app", "show"] => Action::Show,
        ["app", "show", "--settings"] => Action::ShowSettings,
        ["app", "quit"] => Action::Quit,
        ["app", "update", "check"] => Action::UpdateCheck,
        ["app", "update", "status"] => Action::UpdateStatus,
        ["sources", "list"] => Action::SourcesList,
        ["sources", "show", id] => Action::SourcesShow { id: (*id).into() },
        ["sources", "remove", id] => Action::SourcesRemove { id: (*id).into() },
        ["sources", "select", id] => Action::SourcesSelect { id: (*id).into() },
        ["sources", "probe-result", operation] => Action::SourcesProbeResult {
            operation: (*operation).into(),
        },
        ["sources", "probe-cancel", operation] => Action::SourcesProbeCancel {
            operation: (*operation).into(),
        },
        ["sources", "probe", rest @ ..] => return probe(rest),
        ["sources", "test", source] => Action::Test {
            source: (*source).into(),
            accept_upload: false,
        },
        ["sources", "test", source, "--accept-upload"] => Action::Test {
            source: (*source).into(),
            accept_upload: true,
        },
        ["sources", "secret", id, field, "--remove"] => Action::SourcesSecret {
            id: (*id).into(),
            field: (*field).into(),
            secret: None,
        },
        ["sources", "secret", id, field, "--stdin"] => Action::SourcesSecret {
            id: (*id).into(),
            field: (*field).into(),
            secret: Some(secret_stdin()?),
        },
        ["plugins", "list"] => Action::PluginsList,
        ["plugins", "show", id] => Action::PluginsShow { id: (*id).into() },
        ["plugins", "import", path] => import(path, false)?,
        ["plugins", "import", path, "--accept-program"] => import(path, true)?,
        ["dictation", "start", rest @ ..] => {
            let (mut source, mut language) = (None, None);
            let mut pairs = rest.chunks_exact(2);
            for pair in &mut pairs {
                match pair {
                    ["--source", value] if source.is_none() && !value.is_empty() => {
                        source = Some(*value)
                    }
                    ["--language", value]
                        if language.is_none()
                            && (*value == "auto"
                                || (!value.is_empty()
                                    && voiceport_core::language::supported(value))) =>
                    {
                        language = Some(*value)
                    }
                    _ => return Err(invalid()),
                }
            }
            if !pairs.remainder().is_empty() {
                return Err(invalid());
            }
            Action::DictationStart {
                source: source.ok_or_else(invalid)?.into(),
                language: language
                    .filter(|value| *value != "auto")
                    .unwrap_or_default()
                    .into(),
            }
        }
        ["dictation", "stop", operation] => Action::DictationStop {
            operation: (*operation).into(),
        },
        ["dictation", "retry", operation] if !operation.is_empty() => Action::DictationRetry {
            operation: (*operation).into(),
        },
        ["dictation", "fragment", operation] if !operation.is_empty() => {
            Action::DictationFragment {
                operation: (*operation).into(),
            }
        }
        [
            "dictation",
            "transcribe-fragment",
            operation,
            "--confirm",
            confirmation,
            upload @ ..,
        ] if !operation.is_empty()
            && !confirmation.is_empty()
            && !confirmation.starts_with('-')
            && matches!(upload, [] | ["--accept-upload"]) =>
        {
            Action::DictationTranscribeFragment {
                operation: (*operation).into(),
                confirmation: (*confirmation).into(),
                accept_upload: !upload.is_empty(),
            }
        }
        ["dictation", "cancel", operation] => Action::Cancel {
            operation: (*operation).into(),
        },
        ["dictation", "result", operation] => Action::Result {
            operation: (*operation).into(),
        },
        ["sources", verb @ ("add" | "update"), id, rest @ ..] => {
            return source(id, *verb == "update", rest);
        }
        _ => return product::parse(&words),
    };
    Ok(action)
}
fn probe(rest: &[&str]) -> Result<Action, Response> {
    let (mut target, mut language, mut accept_upload) = (None, None, false);
    let mut index = 0;
    while index < rest.len() {
        match rest[index] {
            "--accept-upload" if !accept_upload => accept_upload = true,
            "--source" if target.is_none() => {
                index += 1;
                let value = *rest
                    .get(index)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(invalid)?;
                target = Some(Some(value));
            }
            "--language" if language.is_none() => {
                index += 1;
                let value = *rest.get(index).ok_or_else(invalid)?;
                if value != "auto"
                    && (value.is_empty() || !voiceport_core::language::supported(value))
                {
                    return Err(invalid());
                }
                language = Some(value);
            }
            value
                if target.is_none()
                    && (value == "--all" || (!value.is_empty() && !value.starts_with('-'))) =>
            {
                target = Some((value != "--all").then_some(value))
            }
            _ => return Err(invalid()),
        }
        index += 1;
    }
    let target = target.ok_or_else(invalid)?;
    Ok(Action::SourcesProbe {
        source: target.map(str::to_owned),
        language: language
            .filter(|value| *value != "auto")
            .unwrap_or_default()
            .into(),
        accept_upload,
    })
}
fn source(id: &str, update: bool, rest: &[&str]) -> Result<Action, Response> {
    let (mut plugin, mut name, mut enabled) = (None, None, None);
    let mut config = BTreeMap::new();
    let mut secret_field = None;
    let mut secrets_json = false;
    let mut index = 0;
    while index < rest.len() {
        if rest[index] == "--secrets-stdin" && secret_field.is_none() && !secrets_json {
            secrets_json = true;
            index += 1;
            continue;
        }
        let pair = rest.get(index..index + 2).ok_or_else(invalid)?;
        match pair {
            ["--plugin", value] if plugin.is_none() && !update => plugin = Some((*value).into()),
            ["--name", value] if name.is_none() => name = Some((*value).into()),
            ["--enabled", value] if enabled.is_none() => {
                enabled = Some(match *value {
                    "true" => true,
                    "false" => false,
                    _ => return Err(invalid()),
                })
            }
            ["--secret-stdin", field] if secret_field.is_none() && !secrets_json => {
                secret_field = Some(*field)
            }
            ["--set", value] => {
                let (key, value) = value.split_once('=').ok_or_else(invalid)?;
                if config.insert(key.into(), value.into()).is_some() {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
        index += 2;
    }
    if !update && (plugin.is_none() || name.is_none()) {
        return Err(invalid());
    }
    Ok(Action::SourcesSave {
        id: id.into(),
        update,
        plugin,
        name,
        enabled,
        config,
        secrets: match secret_field {
            Some(field) => BTreeMap::from([(field.into(), secret_stdin()?)]),
            None if secrets_json => {
                let values: BTreeMap<String, String> = serde_json::from_str(&input_stdin(110_000)?).map_err(|_| Response::error("missing_secret", "Expected a JSON object of secret field names and string values on stdin."))?;
                if values.is_empty()
                    || values.len() > 12
                    || values.values().any(|v| v.is_empty() || v.len() > 8192)
                {
                    return Err(Response::error(
                        "missing_secret",
                        "Secret input exceeds field/count/size bounds.",
                    ));
                }
                values
            }
            None => BTreeMap::new(),
        },
    })
}
fn secret_stdin() -> Result<String, Response> {
    input_stdin(8192)
}
fn input_stdin(limit: u64) -> Result<String, Response> {
    use std::io::{IsTerminal, Read};
    if std::io::stdin().is_terminal() {
        return Err(Response::error(
            "missing_secret",
            "Pipe secret input on stdin; an interactive terminal is not read.",
        ));
    }
    let mut secret = String::new();
    std::io::stdin()
        .take(limit + 1)
        .read_to_string(&mut secret)
        .map_err(|_| Response::error("missing_secret", "Cannot read secret input."))?;
    let secret = secret.trim_end_matches(['\r', '\n']);
    if secret.is_empty() || secret.len() as u64 > limit {
        return Err(Response::error(
            "missing_secret",
            "Supply nonempty secret input within the documented byte limit on stdin; never put it in argv.",
        ));
    }
    Ok(secret.into())
}
fn import(path: &str, accept_program: bool) -> Result<Action, Response> {
    use std::io::Read;
    let path = PathBuf::from(path);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|_| Response::error("invalid_config", "Cannot inspect manifest file."))?;
    if !metadata.is_file() || metadata.len() > 32768 {
        return Err(Response::error(
            "invalid_config",
            "Manifest must be a regular file up to 32768 bytes; symlinks are rejected.",
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(32769).read_to_end(&mut bytes))
        .map_err(|_| invalid())?;
    if bytes.len() > 32768 {
        return Err(invalid());
    }
    let manifest = serde_json::from_slice(&bytes)
        .map_err(|_| Response::error("invalid_config", "Manifest JSON is invalid."))?;
    Ok(Action::PluginsImport {
        manifest,
        accept_program,
    })
}

#[cfg(test)]
mod text_processing_tests {
    use super::*;

    fn gui_result_actions() -> [Action; 2] {
        let instance = "12345678-1234-4234-8234-123456789abc";
        [
            vec!["dictation", "gui-result", "5"],
            vec!["gui-jobs", "dictation-result", instance, "5"],
        ]
        .map(|words| {
            let args: Vec<_> = words.into_iter().map(str::to_owned).collect();
            parse(&args).unwrap()
        })
    }

    #[test]
    fn both_gui_result_commands_report_failure_on_stderr_and_keep_original_on_stdout() {
        for action in gui_result_actions() {
            assert!(matches!(
                action,
                Action::GuiResult { .. } | Action::GuiJobs { .. }
            ));
            let original = "原文第一行\n第二行";
            for failure in [None, Some("OpenAI 服务不可用")] {
                let response =
                    Response::ok(json!({"text": original, "text_processing_error": failure}));
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                write_result(&response, false, &mut stdout, &mut stderr).unwrap();
                assert_eq!(stdout, format!("{original}\n").as_bytes());
                let warning = String::from_utf8(stderr).unwrap();
                if let Some(message) = failure {
                    assert!(warning.contains("文字整理失败") && warning.contains(message));
                } else {
                    assert!(warning.is_empty());
                }
            }
        }
    }

    #[test]
    fn both_gui_result_commands_report_oversized_processing_failure_in_text_and_json() {
        for action in gui_result_actions() {
            let mut response = Response::error(
                "output_too_large",
                "文字整理失败。Use the native result panel.",
            );
            response.data = json!({"text_processing_error":"服务不可用", "next":"app open result"});
            match action {
                Action::GuiResult { generation: 5, .. } => {}
                Action::GuiJobs {
                    request:
                        voiceport_control::GuiJobsRequest::DictationResult {
                            instance,
                            generation: 5,
                            ..
                        },
                } => {
                    response.data["instance"] = json!(instance);
                }
                _ => panic!("unexpected result action"),
            }
            for json_output in [false, true] {
                let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
                write_result(&response, json_output, &mut stdout, &mut stderr).unwrap();
                let mut data: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
                let warning = if json_output {
                    assert!(stderr.is_empty());
                    let message = data["error"]["message"].as_str().unwrap().to_owned();
                    data = data["data"].take();
                    message
                } else {
                    String::from_utf8(stderr).unwrap()
                };
                assert!(warning.contains("文字整理失败") && warning.contains("result panel"));
                assert_eq!(data, response.data);
                assert!(data["text"].is_null());
            }
        }
    }

    #[test]
    fn text_consent_is_a_flag_before_json() {
        let mut args: Vec<_> = [
            "dictionary",
            "output",
            "processing",
            "openai",
            "--accept-text-upload",
            "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert!(wants_json(
            &args.iter().map(OsString::from).collect::<Vec<_>>()
        ));
        assert!(take_options(&mut args).unwrap().is_none());
        assert!(matches!(
            parse(&args),
            Ok(Action::Dictionary {
                request: voiceport_control::DictionaryRequest::TextProcessingOpenAi {
                    accept_text_upload: true
                }
            })
        ));
    }
}
