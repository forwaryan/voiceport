//! Real CLI and production socket/Delegate routing in a fixture-owned AppKit process.
mod audio_start;
mod dictionary;
mod history_restart;
mod latest_output;
mod operations;
mod update;
pub use audio_start::{isolated_audio_start_regression, isolated_performance_baseline};
pub use dictionary::isolated_dictionary_exchange_regression;
pub use history_restart::isolated_history_restart_regression;

use super::*;
use crate::{
    controller::recent_dictations::fixture::SyntheticDictations,
    local_models::Entry,
    plugin_runtime::{Snapshot, sample},
};
use objc2::AnyThread;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SOURCE: &str = "fixture-file-http";
const HISTORY_TEXT: &str = "Synthetic GUI selection 聽寫 ΟΔΟΣ Straße AßB";
const FILE_TEXT: &str = "Synthetic file result";
const LIMIT: Duration = Duration::from_secs(8);

pub(in crate::app) struct Defaults {
    name: Retained<NSString>,
    pub(in crate::app) store: Retained<NSUserDefaults>,
}
impl Defaults {
    pub(in crate::app) fn new() -> Self {
        let name = NSString::from_str(&format!(
            "voiceport.control.fixture.{}",
            uuid::Uuid::new_v4()
        ));
        let store =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name)).unwrap();
        Self { name, store }
    }
}
impl Drop for Defaults {
    fn drop(&mut self) {
        self.store.removePersistentDomainForName(&self.name);
    }
}

struct Fixture<'a> {
    cli: &'a Path,
    socket: PathBuf,
    owner: Retained<Delegate>,
}
impl Fixture<'_> {
    fn verify_check_trace(
        &self,
        snapshot: &Value,
        outcome: Option<&str>,
        latest: Option<&str>,
    ) -> Value {
        let id = snapshot["trace"]["trace_id"].as_str().unwrap();
        assert_eq!(snapshot["trace"]["write_failed"], false);
        self.owner.verify_update_trace_field(Some(id));
        let reply = self.call(&["app", "update", "trace", id], 0);
        let report = &reply["data"];
        assert_eq!(report["trace_id"], id);
        assert_eq!(report["start_retained"], true);
        let rows = report["events"].as_array().unwrap();
        assert!(rows.iter().all(|row| row["trace_id"] == id));
        assert_eq!(rows[0]["event"], "started");
        assert_eq!(rows[0]["origin"], "cli_check");
        assert_eq!(rows[0]["current_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(rows.len(), if outcome.is_some() { 2 } else { 1 });
        if let Some(expected) = outcome {
            assert!(
                rows[1]["elapsed_ms"].as_u64().unwrap() >= rows[0]["elapsed_ms"].as_u64().unwrap()
            );
            assert_eq!(rows[1]["event"], "checked");
            assert_eq!(rows[1]["outcome"], expected);
            assert_eq!(rows[1]["latest_version"], json!(latest));
            if expected == "lookup_failed" {
                assert_eq!(rows[1]["reason"], "unknown");
            } else {
                assert!(rows[1].get("reason").is_none());
            }
        }
        report.clone()
    }

    fn spawn(&self, words: &[&str]) -> Child {
        self.spawn_with_stdin(words, Stdio::null())
    }

    fn spawn_with_stdin(&self, words: &[&str], stdin: Stdio) -> Child {
        Command::new(self.cli)
            .arg("--json")
            .arg("--socket")
            .arg(&self.socket)
            .args(words)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn call(&self, words: &[&str], expected: i32) -> Value {
        self.read_reply(self.spawn(words), words, expected)
    }

    fn call_with_input(&self, words: &[&str], input: &str, expected: i32) -> Value {
        let mut child = self.spawn_with_stdin(words, Stdio::piped());
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        self.read_reply(child, words, expected)
    }

    fn read_reply(&self, mut child: Child, words: &[&str], expected: i32) -> Value {
        // A bounded control response can still exceed a child pipe's capacity.
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let stdout_reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let stderr_reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let deadline = Instant::now() + LIMIT;
        while child.try_wait().unwrap().is_none() {
            if self.owner.ivars().timer.get().is_some() {
                audio_start::pump();
            } else {
                self.owner.with_controller(|c| c.file_jobs.poll());
                self.owner.poll_control();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CLI did not return for {words:?}");
            }
            thread::sleep(Duration::from_millis(2));
        }
        let status = child.wait().unwrap();
        let stdout = stdout_reader.join().unwrap();
        let stderr = stderr_reader.join().unwrap();
        assert_eq!(
            status.code(),
            Some(expected),
            "{words:?}: {}",
            String::from_utf8_lossy(&stdout)
        );
        assert!(stderr.is_empty(), "{words:?}: {stderr:?}");
        serde_json::from_slice(&stdout).unwrap()
    }

    fn finish_gui(&self, rig: &mut SyntheticDictations, text: &str) -> usize {
        self.finish_gui_in_application(rig, "com.example.VoicePortFixture", text)
    }

    fn finish_gui_in_application(
        &self,
        rig: &mut SyntheticDictations,
        application: &str,
        text: &str,
    ) -> usize {
        let mut slot = self.owner.ivars().controller.borrow_mut();
        let c = slot.as_mut().unwrap();
        std::mem::swap(c, &mut rig.controller);
        let (generation, receiver) = rig.begin_in_application(application, true);
        rig.finish(generation, text);
        std::mem::swap(c, &mut rig.controller);
        receiver.borrow().writes
    }

    fn plan(&self, input: &Path) -> String {
        let reply = self.call(
            &[
                "file",
                "plan",
                input.to_str().unwrap(),
                "--source",
                SOURCE,
                "--language",
                "en",
            ],
            0,
        );
        let data = &reply["data"];
        assert_eq!(data["state"], "planned");
        assert_eq!(data["target"]["destination"]["kind"], "http");
        assert_eq!(data["target"]["destination"]["loopback"], true);
        assert_eq!(data["delivery"], "none");
        data["operation"].as_str().unwrap().to_owned()
    }

    fn lose_start_reply(&self, operation: &str) {
        let mut child = self.spawn(&["file", "start", operation, "--confirm"]);
        let mut c = self.owner.ivars().control.borrow_mut();
        let deadline = Instant::now() + Duration::from_secs(3);
        let pending = loop {
            if let Some(pending) = c.server.as_ref().and_then(Server::next) {
                break pending;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("confirmed start did not reach the socket");
            }
            thread::sleep(Duration::from_millis(2));
        };
        // The request reached the App. Disconnect the caller before dispatch so
        // it cannot see the reply even though the operation gets accepted.
        child.kill().unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.stdout.is_empty());
        self.owner.dispatch_control(&mut c, pending);
    }

    fn wait_for(&self, job: &str, expected: &str) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            let reply = self.call(&["file", "status", job], 0);
            let data = &reply["data"];
            assert_eq!(data["delivery"], "none");
            if data["state"] == expected {
                return reply;
            }
            assert!(
                matches!(data["state"].as_str(), Some("working" | "cancelling")),
                "{data}"
            );
            assert!(Instant::now() < deadline, "{data}");
        }
    }
}

fn http_request(connection: &mut TcpStream) -> Vec<u8> {
    connection.set_nonblocking(false).unwrap();
    connection.set_read_timeout(Some(LIMIT)).unwrap();
    let mut reader = BufReader::new(connection);
    let mut headers = String::new();
    loop {
        let offset = headers.len();
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        if headers[offset..] == *"\r\n" {
            break;
        }
    }
    let length = headers
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let mut request = headers.into_bytes();
    request.extend(body);
    request
}

fn loopback(listener: TcpListener, requests: mpsc::Sender<Vec<u8>>, finish: Receiver<()>) {
    listener.set_nonblocking(true).unwrap();
    for index in 0..4 {
        let deadline = Instant::now() + LIMIT;
        let mut connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "missing loopback request {index}"
                    );
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("loopback accept: {e}"),
            }
        };
        requests.send(http_request(&mut connection)).unwrap();
        if index == 3 {
            finish.recv_timeout(LIMIT).unwrap();
        } else {
            let body = format!(r#"{{"text":"{FILE_TEXT}"}}"#);
            write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    }
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

fn install_source(c: &mut Controller, endpoint: &str) {
    let source = Source {
        id: SOURCE.into(),
        name: "Synthetic loopback".into(),
        plugin_id: crate::plugins::HTTP.into(),
        plugin_version: "1".into(),
        enabled: true,
        config: BTreeMap::from([
            ("endpoint".into(), endpoint.into()),
            ("model".into(), "fixture-file".into()),
        ]),
        credential_refs: BTreeMap::new(),
    };
    let snapshot = Snapshot::configured(&Store::default(), &source).unwrap();
    c.catalog.entries.retain(|entry| entry.id != SOURCE);
    c.catalog.entries.push(Entry {
        id: source.id,
        title: source.name,
        detail: String::new(),
        source: Ok(SessionSource::Plugin(Box::new(snapshot))),
    });
}

fn synthetic_audio(folder: &Path) -> [PathBuf; 3] {
    let wav = folder.join("private-fixture.wav");
    fs::write(&wav, sample()).unwrap();
    let m4a = folder.join("private-fixture.m4a");
    assert!(
        Command::new("/usr/bin/afconvert")
            .args(["-f", "m4af", "-d", "aac"])
            .arg(&wav)
            .arg(&m4a)
            .status()
            .unwrap()
            .success()
    );
    // MPEG-1 Layer III, 128 kb/s, 44.1 kHz. Zeroed side information
    // declares no main data and decodes to silence.
    let mut frame = [0u8; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    let mp3 = folder.join("private-fixture.mp3");
    fs::write(&mp3, frame.repeat(40)).unwrap();
    [wav, m4a, mp3]
}

pub fn isolated_control_regression(mtm: MainThreadMarker, cli: &Path) {
    run_control(mtm, cli, false);
}

pub fn isolated_update_regression(mtm: MainThreadMarker, cli: &Path) {
    run_control(mtm, cli, true);
}

fn run_control(mtm: MainThreadMarker, cli: &Path, updates_only: bool) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let socket = folder.join("ipc/control.sock");
    // The diagnostics page resolves the same instance as the bound socket.
    unsafe { std::env::set_var("VOICEPORT_CONTROL_SOCKET", &socket) };
    let owner = Delegate::new(mtm);
    let defaults = Defaults::new();
    defaults
        .store
        .setBool_forKey(false, ns_string!("keepRecentDictations"));
    let mut rig = SyntheticDictations::with_controller(Delegate::load_controller_preferences(
        &defaults.store,
    ));
    owner
        .ivars()
        .controller
        .replace(Some(std::mem::take(&mut rig.controller)));
    owner.bind_control(&socket).unwrap();
    let fixture = Fixture { cli, socket, owner };
    if updates_only {
        let reports = update::verify(&fixture, &folder);
        fixture.owner.ivars().control.borrow_mut().server.take();
        assert!(!fixture.socket.exists());
        let other = Fixture {
            cli,
            socket: fixture.socket.with_file_name("second.sock"),
            owner: fixture.owner.clone(),
        };
        for report in reports {
            let id = report["trace_id"].as_str().unwrap();
            let command = &["app", "update", "trace", id];
            let offline = fixture.call(command, 0)["data"].clone();
            assert_eq!(offline, report);
            if offline["events"][0]["retry_of"].is_string() {
                update::verify_manual_installs(&fixture, &other, &offline);
            }
            assert_eq!(other.call(command, 6)["error"]["code"], "not_found");
        }
        println!("PASS update check traces from the page and CLI before and after socket removal");
        return;
    }
    operations::verify(mtm, cli);
    let call = |words: &[&str], exit| fixture.call(words, exit);
    let capabilities = call(&["app", "capabilities"], 0);
    assert_eq!(
        capabilities["data"]["app_open_workbench"],
        json!(["file", "history", "updates", "diagnostics"])
    );
    assert_eq!(
        capabilities["data"]["history_filters"],
        json!(["query", "delivery", "application"])
    );
    let update_before_open = call(&["app", "update", "status"], 0);
    for (name, page) in [
        ("history", workbench::Page::History),
        ("updates", workbench::Page::Updates),
        ("diagnostics", workbench::Page::Diagnostics),
    ] {
        assert_eq!(
            call(&["app", "open", name], 0)["data"],
            json!({"shown":true,"page":name})
        );
        assert_eq!(
            fixture
                .owner
                .ivars()
                .workbench
                .get()
                .unwrap()
                .selected_page(),
            Some(page)
        );
        assert!(!fixture.owner.ivars().window.get().unwrap().isVisible());
    }
    assert_eq!(call(&["app", "update", "status"], 0), update_before_open);
    assert_eq!(
        call(&["history", "list"], 0)["data"],
        json!({"enabled":true,"entries":[],"offset":0,"total":0})
    );
    latest_output::verify(&fixture, &mut rig);
    crate::app::diagnostics::fixture_verify(&fixture.owner, &fixture.socket);
    assert_eq!(call(&["history", "list"], 0)["data"]["entries"], json!([]));
    assert_eq!(call(&["history", "settings"], 0)["data"]["enabled"], true);
    let pressed = crate::delivery::model::ApplicationTarget {
        pid: 42,
        bundle: "com.example.A".into(),
    };
    let switched = crate::delivery::model::ApplicationTarget {
        pid: 42,
        bundle: "com.example.B".into(),
    };
    let relaunched = crate::delivery::model::ApplicationTarget {
        pid: 43,
        ..pressed.clone()
    };
    fixture.owner.with_controller(|c| {
        std::mem::swap(c, &mut rig.controller);
        for (automatic, observed, safe) in [
            (false, Some(&switched), true),
            (true, Some(&switched), true),
            (false, Some(&relaunched), true),
            (false, Some(&pressed), false),
            (false, None, true),
        ] {
            rig.set_focus_safe(safe);
            let (generation, receiver) =
                rig.begin_observed(true, automatic, Some(&pressed), observed);
            rig.set_focus_safe(true);
            rig.finish(generation, "panel result must not be disclosed by history");
            assert_eq!(receiver.borrow().writes, 0);
            assert_eq!(
                rig.controller.transcript,
                "panel result must not be disclosed by history"
            );
        }
        std::mem::swap(c, &mut rig.controller);
    });
    assert_eq!(
        call(&["history", "list"], 0)["data"],
        json!({"enabled":true,"entries":[],"offset":0,"total":0})
    );
    fixture.finish_gui(&mut rig, "expired");
    let oldest = call(&["history", "list"], 0)["data"]["entries"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for n in 0..4 {
        fixture.finish_gui(&mut rig, &format!("bounded entry {n}"));
    }
    fixture.finish_gui_in_application(&mut rig, "com.example.Editor", "bounded entry 4 AS marker");
    assert_eq!(
        call(&["history", "show", &oldest], 0)["data"]["text"],
        "expired"
    );
    fixture.finish_gui(&mut rig, &"x".repeat(17 * 1024));
    let metadata = call(&["history", "list", "--limit", "1"], 0);
    let oversized = &metadata["data"]["entries"][0];
    assert_eq!(oversized["textAvailable"], true);
    assert_eq!(
        call(&["history", "show", oversized["id"].as_str().unwrap()], 0)["data"]["text"],
        "x".repeat(17 * 1024)
    );
    assert_eq!(fixture.finish_gui(&mut rig, HISTORY_TEXT), 1);
    let history = call(&["history", "list"], 0);
    assert_eq!(history["data"]["entries"].as_array().unwrap().len(), 8);
    assert!(!history.to_string().contains(HISTORY_TEXT));
    let entry = &history["data"]["entries"][0];
    assert_eq!(entry["applicationBundleId"], "com.example.VoicePortFixture");
    assert!(entry["source"].as_str().unwrap().contains("ChatGPT"));
    let id = entry["id"].as_str().unwrap();
    // The final sigma matches all three forms; a full ß can match ss.
    for query in [
        "  gUi SELECTION 聽寫  ",
        "Σ",
        "σ",
        "ς",
        "STRASSE",
        "ASSB",
        "SS",
    ] {
        let filtered = call(
            &[
                "history",
                "list",
                "--delivery",
                "confirmed",
                "--limit",
                "1",
                "--query",
                query,
            ],
            0,
        );
        assert_eq!(
            filtered["data"],
            json!({"enabled":true,"entries":[history["data"]["entries"][0].clone()],"offset":0,"total":1}),
            "query: {query:?}"
        );
        assert!(!filtered.to_string().contains(HISTORY_TEXT));
    }
    for words in [
        ["history", "list", "--delivery", "failed"],
        ["history", "list", "--delivery", "not-sent"],
        ["history", "list", "--query", "not present"],
    ] {
        assert_eq!(
            call(&words, 0)["data"],
            json!({"enabled":true,"entries":[],"offset":0,"total":0})
        );
    }
    for (bundle, expected) in [
        (
            "com.example.Editor",
            vec![history["data"]["entries"][2].clone()],
        ),
        ("com.example.editor", vec![]),
    ] {
        let filtered = call(
            &[
                "history",
                "list",
                "--limit",
                "1",
                "--application",
                bundle,
                "--query",
                "bounded",
                "--delivery",
                "confirmed",
            ],
            0,
        );
        assert_eq!(
            filtered["data"],
            json!({"enabled":true,"entries":expected,"offset":0,"total":expected.len()})
        );
        assert!(!filtered.to_string().contains("AS marker"));
    }
    for query in ["bounded", "as"] {
        let older = call(&["history", "list", "--limit", "1", "--query", query], 0);
        assert_eq!(
            older["data"]["entries"],
            json!([history["data"]["entries"][2].clone()]),
            "query {query:?} must match the older entry, not half of the newer AßB"
        );
    }
    assert_eq!(
        call(&["history", "show", id], 0)["data"]["text"],
        HISTORY_TEXT
    );
    assert_eq!(
        call(&["history", "clear"], 5)["error"]["code"],
        "confirmation_required"
    );
    for words in [
        &["history", "settings", "off"][..],
        &["history", "settings", "off", "--confirm"][..],
    ] {
        let rejected = call(words, 2);
        assert_eq!(rejected["error"]["code"], "invalid_request");
        assert!(
            rejected["error"]["message"]
                .as_str()
                .unwrap()
                .contains("history clear --confirm")
        );
    }
    assert_eq!(
        call(&["history", "settings", "on"], 0)["data"],
        json!({"enabled":true})
    );
    assert_eq!(call(&["history", "list"], 0), history);

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!(
        "http://{}/full/transcriptions",
        listener.local_addr().unwrap()
    );
    let (requests, received) = mpsc::channel();
    let (finish, finished) = mpsc::channel();
    fixture
        .owner
        .with_controller(|c| install_source(c, &endpoint));
    let dictation_state = || {
        let slot = fixture.owner.ivars().controller.borrow();
        let c = slot.as_ref().unwrap();
        json!({
            "generation":c.state.generation(), "text":c.transcript, "method":c.input_method(),
            "gui_receipt":c.gui_dictation_receipt(), "source":c.source_id, "language":c.language,
        })
    };
    let before = dictation_state();
    let generation = before["generation"].as_u64().unwrap();
    assert_eq!(
        call(&["dictation", "gui-result", &generation.to_string()], 0)["data"]["text"],
        HISTORY_TEXT
    );
    assert_eq!(
        call(
            &["dictation", "gui-result", &(generation - 1).to_string()],
            6
        )["error"]["code"],
        "not_found"
    );
    assert_eq!(
        call(&["file", "sources", "--language", "en"], 0)["data"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["source"] == SOURCE)
            .unwrap()["destination"]["origin"],
        endpoint.trim_end_matches("/full/transcriptions")
    );
    let audio = synthetic_audio(&folder);
    let original = audio.each_ref().map(|path| fs::read(path).unwrap());
    let invalidated = fixture.plan(&audio[0]);
    assert_eq!(
        call(
            &[
                "file",
                "plan",
                folder.join("missing.wav").to_str().unwrap(),
                "--source",
                SOURCE
            ],
            1,
        )["error"]["code"],
        "invalid_file"
    );
    assert_eq!(
        call(&["file", "start", &invalidated, "--confirm"], 6)["error"]["code"],
        "not_found"
    );
    let stale = fixture.plan(&audio[0]);
    fixture
        .owner
        .with_controller(|c| install_source(c, &format!("{endpoint}/changed")));
    assert_eq!(
        call(&["file", "start", &stale, "--confirm"], 1)["error"]["code"],
        "source_changed"
    );
    assert_eq!(
        call(&["file", "status", &stale], 1)["data"]["state"],
        "failed"
    );
    fixture
        .owner
        .with_controller(|c| install_source(c, &endpoint));
    let proposal = fixture.plan(&audio[0]);
    assert_eq!(
        call(&["file", "start", &proposal], 5)["data"]["state"],
        "planned"
    );
    listener.set_nonblocking(true).unwrap();
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    let server = thread::spawn(move || loopback(listener, requests, finished));
    fixture.lose_start_reply(&proposal);
    let ready = fixture.wait_for(&proposal, "ready");
    // This fixture binds the control server without the App's operations journal.
    assert_eq!(ready["data"]["trace_write_failed"], true);
    let canonical = ready["data"]["operation"].as_str().unwrap().to_owned();
    let by_job = call(&["file", "status", &canonical], 0);
    assert_eq!(by_job["data"]["trace_id"], ready["data"]["trace_id"]);
    assert_eq!(by_job["data"]["trace_write_failed"], true);
    assert_ne!(canonical, proposal);
    assert_eq!(
        call(&["file", "start", &proposal, "--confirm"], 0)["data"]["operation"],
        canonical
    );
    for path in &audio[1..] {
        let proposal = fixture.plan(path);
        assert_eq!(
            call(&["file", "start", &proposal, "--confirm"], 0)["data"]["state"],
            "working"
        );
        let ready = fixture.wait_for(&proposal, "ready");
        let job = ready["data"]["operation"].as_str().unwrap();
        assert_eq!(call(&["file", "result", job], 0)["data"]["text"], FILE_TEXT);
    }
    let result = call(&["file", "result", &canonical], 0);
    assert_eq!(result["data"]["text"], FILE_TEXT);
    assert_eq!(result["data"]["delivery"], "none");
    let output = folder.join("result.md");
    let export = [
        "file",
        "export",
        &canonical,
        "--output",
        output.to_str().unwrap(),
        "--format",
        "markdown",
    ];
    let trace_id = call(&["file", "status", &canonical], 0)["data"]["trace_id"].clone();
    assert!(trace_id.is_string());
    let saved = call(&export, 0);
    assert_eq!(saved["data"]["exported"], true);
    assert_eq!(saved["data"]["trace_id"], trace_id);
    let markdown = fs::read_to_string(&output).unwrap();
    assert!(markdown.contains(FILE_TEXT));
    let mut alias = export;
    alias[2] = &proposal;
    let collision = call(&alias, 1);
    assert_eq!(collision["status"], "error");
    assert_eq!(collision["error"]["code"], "export_error");
    assert_eq!(collision["data"]["trace_id"], trace_id);
    let mut missing = export;
    missing[2] = &invalidated;
    let unknown = call(&missing, 6);
    assert_eq!(unknown["error"]["code"], "not_found");
    assert!(unknown["data"].get("trace_id").is_none());
    assert_eq!(fs::read_to_string(output).unwrap(), markdown);
    let cancel = fixture.plan(&audio[0]);
    assert_eq!(
        call(&["file", "start", &cancel, "--confirm"], 0)["data"]["state"],
        "working"
    );
    for _ in 0..4 {
        let request = received.recv_timeout(LIMIT).unwrap();
        let request = String::from_utf8_lossy(&request);
        assert!(request.starts_with("POST /full/transcriptions HTTP/1.1"));
        assert!(request.contains("fixture-file"));
        assert!(request.contains("name=\"language\"\r\n\r\nen"));
        assert!(request.contains("filename=\"dictation.wav\""));
        assert!(!request.contains("private-fixture"));
    }
    assert_eq!(call(&["app", "quit"], 4)["error"]["code"], "busy");
    assert_eq!(
        call(&["file", "cancel", &cancel], 0)["data"]["state"],
        "cancelling"
    );
    fixture.wait_for(&cancel, "cancelled");
    assert_eq!(
        call(&["file", "result", &cancel], 130)["data"]["state"],
        "cancelled"
    );
    finish.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(
        audio.each_ref().map(|path| fs::read(path).unwrap()),
        original
    );
    assert_eq!(call(&["history", "list"], 0), history);
    assert_eq!(
        call(&["history", "show", id], 0)["data"]["text"],
        HISTORY_TEXT
    );
    assert_eq!(dictation_state(), before);
    // The updater's idle restart assertions require a fresh controller. Keep
    // this fixture's unexported file results and dictation intact.
    {
        let updates = tempfile::tempdir_in("/tmp").unwrap();
        let folder = updates.path().canonicalize().unwrap();
        let socket = folder.join("ipc/control.sock");
        let owner = Delegate::new(mtm);
        owner.ivars().controller.replace(Some(Controller::new()));
        owner.bind_control(&socket).unwrap();
        update::verify(&Fixture { cli, socket, owner }, &folder);
    }
    assert_eq!(call(&["history", "list"], 0), history);
    assert_eq!(call(&["file", "result", &canonical], 0), result);
    assert_eq!(dictation_state(), before);
    assert_eq!(
        call(&["history", "clear", "--confirm"], 0)["data"]["removed"],
        8
    );
    assert_eq!(
        call(&["history", "show", id], 6)["error"]["code"],
        "not_found"
    );
    fixture.finish_gui(&mut rig, "retained through shutdown");
    assert_eq!(call(&["app", "quit"], 0)["data"]["quitting"], true);
    assert_eq!(
        call(&["app", "update", "check"], 4)["data"]["state"],
        "quitting"
    );
    assert_eq!(call(&["history", "list"], 4)["error"]["code"], "busy");
    assert_eq!(
        fixture
            .owner
            .should_terminate(sel!(applicationShouldTerminate:), &app),
        NSApplicationTerminateReply::TerminateNow
    );
    fixture.owner.with_controller(|c| {
        assert_eq!(c.list_recent_dictations(5).len(), 1);
    });
    assert!(!fixture.socket.exists());
    println!(
        "PASS real CLI -> same-UID socket -> Delegate/Controller: history always-on/legacy settings/metadata/explicit text/full retention/clear/quit; production loopback WAV/M4A/MP3, source change, pre-consent silence, lost start reply, export no-clobber, cancel release, GUI/history/input unchanged"
    );
}
