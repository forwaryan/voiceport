//! Independent offscreen AppKit processes sharing only a private history profile.
use super::*;
use crate::{
    app::recent_dictations::workbench::{verify_restored_history, verify_search_recovery},
    audio::devices::fixture::Backend,
    delivery::model::Failure,
    local_models::{CHATGPT, Catalog},
    storage::Storage,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const BUNDLE: &str = "com.example.VoicePortFixture";
const CONFIRMED: &str = "Restart fixture confirmed 聽寫 🙂";
const WRITEBACK_PREFIX: &str = "已提交的前缀🙂";
const WRITEBACK_FULL: &str = "已提交的前缀🙂\n完整合成原稿，包括未投递的后半段。";

#[derive(Default)]
struct WritebackTerminal {
    moved: bool,
    posts: Vec<String>,
}

impl crate::delivery::model::TerminalTarget for std::rc::Rc<std::cell::RefCell<WritebackTerminal>> {
    fn current(&mut self) -> Result<(), Failure> {
        if self.borrow().moved {
            Err(Failure::FocusElementChanged)
        } else {
            Ok(())
        }
    }

    fn post(&mut self, text: &str) -> Result<(), crate::delivery::model::ReplacementFailure> {
        self.borrow_mut().posts.push(text.to_owned());
        Ok(())
    }

    fn end(&mut self) {}
}
const OLD_APP: &str = "com.example.Old";
fn long_body() -> String {
    "长篇听写，逐字核对🙂\n".repeat(10_000) + "末尾检索标记"
}
const HISTORY_FILE: &str = "recent-dictations-v2.sqlite3";
const LEGACY_FILE: &str = "recent-dictations-v1.json";
const POST_CLEAR: &str = "New dictation after independent clear";
const CONTESTED: &str = "Synthetic dictation settled while the profile was locked";
const RESUMED: &str = "Synthetic dictation settled after the lock was released";
const QUITTING: &str = "Synthetic dictation saved during graceful quit";
const DAMAGED: &[u8] = b"{bad synthetic tombstone";
const PEER_TIME_MS: u64 = 2_000;
const FIRST_UNDER_LOCK: &str = "First synthetic result in a profile initialized while locked";

fn run_phase(cli: &Path, profile: &Path, phase: &str) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg(cli)
        .args(["--history-restart", phase])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "VOICEPORT_SOURCES_PATH",
            profile.join("fixture-sources.json"),
        );
    if let Some(diagnostics) = std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH") {
        command.env("VOICEPORT_DIAGNOSTICS_PATH", diagnostics);
    }
    let status = command.status().unwrap();
    assert!(status.success(), "history restart phase {phase}: {status}");
}

fn profile_dir(phase: &str) -> &str {
    if phase.starts_with("first-profile-") {
        "fresh-profile"
    } else if phase.starts_with("downgrade-") {
        "rollback-profile"
    } else if phase.starts_with("writeback-") {
        "writeback-profile"
    } else {
        "profile"
    }
}

pub fn isolated_history_restart_regression(mtm: MainThreadMarker, cli: &Path, phase: Option<&str>) {
    const PHASES: &[&str] = &[
        "writeback-save",
        "writeback-restart",
        "write",
        "restore-and-clear",
        "empty",
        "saved-conflict",
        "fault",
        "migration-retry",
        "migration-diverged",
        "migration-fenced",
        "downgrade-write",
        "downgrade-restore",
        "chunk-clear",
        "legacy-migration",
        "legacy-damaged-clear",
        "damaged-clear",
        "legacy-missing-clear",
        "missing-clear",
        "concurrent",
        "repaste-storage-fault",
        "repaste-concurrent",
        "repaste-readback",
        "lock-contention",
        "lock-readback",
        "queue-merge",
        "queue-readback",
        "first-profile-lock",
        "first-profile-readback",
    ];
    let Some(phase) = phase else {
        let suite = tempfile::Builder::new()
            .prefix("vp-history-")
            .tempdir_in("/tmp")
            .unwrap();
        let suite = suite.path().canonicalize().unwrap();
        for name in [
            "profile",
            "fresh-profile",
            "rollback-profile",
            "writeback-profile",
        ] {
            let path = suite.join(name);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        for phase in PHASES {
            let profile = suite.join(profile_dir(phase));
            if *phase == "downgrade-restore" {
                // After v2 exits, model the independent v1 snapshot that the old
                // writer creates when its file is absent in this same profile.
                let legacy = profile.join(LEGACY_FILE);
                assert!(profile.join(HISTORY_FILE).is_file() && !legacy.exists());
                fs::copy(suite.join("migration-source.json"), &legacy).unwrap();
                fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
            }
            run_phase(cli, &profile, phase);
        }
        return;
    };
    assert!(
        PHASES.contains(&phase)
            || matches!(
                phase,
                "peer-add" | "peer-clear" | "peer-repaste" | "peer-newer" | "peer-availability"
            )
    );
    let sources = crate::plugins::default_path().unwrap();
    let root = sources.parent().unwrap();
    let suite = root.parent().unwrap();
    assert_eq!(suite.parent(), Some(Path::new("/private/tmp")));
    assert!(
        suite
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("vp-history-")
    );
    assert_eq!(
        sources,
        suite.join(profile_dir(phase)).join("fixture-sources.json")
    );
    let metadata = fs::symlink_metadata(root).unwrap();
    assert!(metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() });
    assert_eq!(metadata.mode() & 0o777, 0o700);
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    let socket = suite.join(format!("{phase}/control.sock"));
    let owner = Delegate::new(mtm);
    let defaults = Defaults::new();
    defaults
        .store
        .setBool_forKey(false, ns_string!("keepRecentDictations"));
    let history_file = root.join(HISTORY_FILE);
    let legacy = root.join(LEGACY_FILE);
    let mut startup_lock = None;
    if phase.starts_with("migration-") {
        let seed = suite.join("migration-source.json");
        if phase == "migration-retry" {
            assert_empty_snapshot(&history_file);
            fs::remove_file(&history_file).unwrap();
            let entries: Value =
                serde_json::from_slice(&fs::read(suite.join("pre-clear-fixture.json")).unwrap())
                    .unwrap();
            let snapshot =
                json!({"clearId":uuid::Uuid::new_v4().to_string(), "entries":[entries[0]]});
            fs::write(&seed, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let lock = fs::File::open(root).unwrap();
            lock.try_lock().unwrap();
            startup_lock = Some(lock);
        }
        let mut snapshot: Value = serde_json::from_slice(&fs::read(seed).unwrap()).unwrap();
        if phase == "migration-diverged" {
            snapshot["clearId"] = json!(uuid::Uuid::new_v4().to_string());
            snapshot["entries"][0]["metadata"]["id"] = json!(uuid::Uuid::new_v4().to_string());
        }
        fs::write(&legacy, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    } else if phase == "fault" {
        assert_empty_snapshot(&history_file);
        fs::remove_file(&history_file).unwrap();
        fs::write(&legacy, b"{bad synthetic JSON").unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    } else if matches!(
        phase,
        "legacy-migration"
            | "legacy-damaged-clear"
            | "damaged-clear"
            | "legacy-missing-clear"
            | "missing-clear"
    ) {
        assert_empty_snapshot(&history_file);
        fs::remove_file(&history_file).unwrap();
        let entries: Value =
            serde_json::from_slice(&fs::read(suite.join("pre-clear-fixture.json")).unwrap())
                .unwrap();
        let seed = if phase.starts_with("legacy-") {
            entries
        } else {
            json!({"clearId": null, "entries": entries})
        };
        fs::write(&legacy, serde_json::to_vec(&seed).unwrap()).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut controller = Delegate::load_controller_preferences(&defaults.store);
    controller.set_audio_capture_socket(&socket);
    controller.load_recent_dictations();
    let mut rig = SyntheticDictations::with_controller(controller);
    owner
        .ivars()
        .controller
        .replace(Some(std::mem::take(&mut rig.controller)));
    owner.ivars().control.borrow_mut().server = Some(Server::bind(&socket).unwrap());
    let fixture = Fixture { cli, socket, owner };
    let snapshot = root.join("expected.json");
    let list = || fixture.call(&["history", "list"], 0)["data"]["entries"].clone();
    let mut held_lock = None;
    match phase {
        "write" => {
            assert!(!history_file.exists());
            assert_eq!(list(), json!([]));
            let empty = fixture.call(&["history", "overview"], 0);
            assert_eq!(empty["data"]["characters"], 0);
            assert_eq!(empty["data"]["recordingMs"], Value::Null);
            with_rig(&fixture, &mut rig, |rig| {
                rig.set_completion_time(Duration::from_millis(PEER_TIME_MS))
            });
            for i in 0..11 {
                let bundle = if i < 6 { OLD_APP } else { BUNDLE };
                fixture.finish_gui_in_application(
                    &mut rig,
                    bundle,
                    &format!("Restart fixture {i}"),
                );
            }
            with_rig(&fixture, &mut rig, |rig| {
                let (g, _) = rig.begin_in_application(OLD_APP, false);
                rig.finish(g, &long_body());
            });
            with_rig(&fixture, &mut rig, |rig| {
                rig.set_focus_safe(false);
                let (unsafe_focus, _) = rig.begin(true, false);
                rig.finish(unsafe_focus, "excluded secure focus");
                rig.set_focus_safe(true);
                let (cli_session, _) = rig.begin(false, false);
                rig.finish(cli_session, "excluded CLI result");
                let (blank, _) = rig.begin(true, false);
                rig.finish(blank, " \n");
                let (cancelled, _) = rig.begin(true, false);
                rig.controller.cancel();
                rig.finish(cancelled, "excluded cancelled result");
                let (sensitive, target) = rig.begin_in_application(BUNDLE, true);
                target.borrow_mut().confirm = false;
                rig.finish(sensitive, "excluded late sensitivity");
                assert!(
                    !String::from_utf8_lossy(&fs::read(&history_file).unwrap())
                        .contains("excluded")
                );
                {
                    let mut target = target.borrow_mut();
                    target.confirm = true;
                    target.failure = Some(Failure::Sensitive);
                }
                rig.poll();
                assert!(
                    rig.controller
                        .search_recent_dictations(
                            5,
                            "excluded",
                            None,
                            crate::controller::recent_dictations::ApplicationFilter::Any,
                        )
                        .is_empty()
                );
                let (confirmed, target) = rig.begin_in_application(BUNDLE, true);
                target.borrow_mut().confirm = false;
                rig.finish(confirmed, CONFIRMED);
                assert!(
                    !String::from_utf8_lossy(&fs::read(&history_file).unwrap()).contains(CONFIRMED)
                );
                target.borrow_mut().confirm = true;
                rig.poll();
            });
            let entries = list();
            let entries = entries.as_array().unwrap();
            assert_eq!(entries.len(), 13);
            assert!(entries.iter().all(|e| e["createdAtUnixMs"] == PEER_TIME_MS));
            assert_eq!(entries[0]["delivery"]["state"], "confirmed");
            assert_eq!(entries[0]["applicationBundleId"], BUNDLE);
            assert!(entries[0]["source"].as_str().is_some());
            assert_eq!(entries[1]["textAvailable"], true);
            assert_eq!(
                fs::metadata(&history_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let bytes = fs::read(&history_file).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("excluded"));
            fs::write(snapshot, serde_json::to_vec(entries).unwrap()).unwrap();
            let mut seed: Vec<_> = entries[..2]
                .iter()
                .map(|entry| {
                    json!({
                        "metadata":entry, "text":null, "possibleDuplicate":false, "repasted":false
                    })
                })
                .collect();
            seed[0]["text"] = json!(CONFIRMED);
            seed[0]["repasted"] = json!(true);
            seed[1]["metadata"]["textAvailable"] = json!(false);
            seed[1]["possibleDuplicate"] = json!(true);
            fs::write(
                suite.join("pre-clear-fixture.json"),
                serde_json::to_vec(&seed).unwrap(),
            )
            .unwrap();
        }
        "writeback-save" => {
            assert_eq!(list(), json!([]));
            with_rig(&fixture, &mut rig, |rig| {
                let (generation, _) = rig.begin_in_application(BUNDLE, true);
                let terminal =
                    std::rc::Rc::new(std::cell::RefCell::new(WritebackTerminal::default()));
                rig.delivery()
                    .begin_fixture_terminal(Box::new(terminal.clone()))
                    .unwrap();
                rig.delivery().preview(WRITEBACK_PREFIX);
                rig.delivery().preview(WRITEBACK_PREFIX);
                rig.poll();
                assert_eq!(terminal.borrow().posts, [WRITEBACK_PREFIX]);
                assert_eq!(rig.delivery().receipt().confirmed_operations, 0);
                assert!(!rig.controller.dictation_saved(generation));
                assert!(rig.controller.list_recent_dictations(10).is_empty());

                terminal.borrow_mut().moved = true;
                rig.finish(generation, WRITEBACK_FULL);
                // Restoring focus and receiving the same callback cannot replay anything.
                terminal.borrow_mut().moved = false;
                rig.finish(generation, WRITEBACK_FULL);
                rig.poll();
                assert_eq!(terminal.borrow().posts, [WRITEBACK_PREFIX]);
                let receipt = rig.controller.gui_dictation_receipt().unwrap();
                assert_eq!(receipt.delivery.submitted_operations, 1);
                assert_eq!(receipt.delivery.confirmed_operations, 0);
                assert_eq!(receipt.failure_stage.as_deref(), Some("focus"));
                assert_eq!(
                    crate::writeback::WritebackOutcome::for_gui(&receipt),
                    Some(crate::writeback::WritebackOutcome::Uncertain)
                );
                assert!(rig.controller.dictation_saved(generation));
                assert_eq!(rig.controller.transcript, WRITEBACK_FULL);
            });
            let entries = list();
            assert_eq!(entries.as_array().unwrap().len(), 1);
            fs::write(snapshot, serde_json::to_vec(&entries).unwrap()).unwrap();
        }
        "writeback-restart" => {
            let entries = list();
            assert_eq!(
                entries,
                serde_json::from_slice::<Value>(&fs::read(snapshot).unwrap()).unwrap()
            );
            let id = entries[0]["id"].as_str().unwrap();
            assert_eq!(
                fixture.call(&["history", "show", id], 0)["data"]["text"],
                WRITEBACK_FULL
            );

            let durable = root.join("writeback-saved.sqlite3");
            fs::rename(&history_file, &durable).unwrap();
            fs::create_dir(&history_file).unwrap();
            with_rig(&fixture, &mut rig, |rig| {
                let (generation, receiver) = rig.begin_in_application(BUNDLE, true);
                receiver.borrow_mut().failure = Some(Failure::FocusElementChanged);
                let text = "Full draft when history is unavailable\nSecond line 🙂";
                rig.finish(generation, text);
                assert_eq!(receiver.borrow().writes, 0);
                assert!(!rig.controller.dictation_saved(generation));
                let copied = rig.controller.copy_latest_with(|body| {
                    assert_eq!(body, text);
                    true
                });
                assert_eq!(copied.data["copied"], true);
            });
            fs::remove_dir(&history_file).unwrap();
            fs::rename(durable, &history_file).unwrap();
        }
        "saved-conflict" => {
            use crate::controller::recent_dictations::fixture::set_saved_availability;
            assert_eq!(list(), json!([]));
            for _ in 0..2 {
                assert_eq!(fixture.finish_gui(&mut rig, CONFIRMED), 1);
                with_rig(&fixture, &mut rig, |rig| rig.poll());
            }
            let entries = list();
            assert_eq!(entries.as_array().unwrap().len(), 2);
            assert_ne!(entries[0]["id"], entries[1]["id"]);
            assert_eq!(entries[0]["delivery"]["state"], "confirmed");
            let id = entries[0]["id"].as_str().unwrap();
            fs::write(snapshot, serde_json::to_vec(&entries).unwrap()).unwrap();
            let protected = || {
                let slot = fixture.owner.ivars().controller.borrow();
                let c = slot.as_ref().unwrap();
                assert_eq!(c.transcript, CONFIRMED);
                c.has_unretrieved_dictation_text()
            };
            assert!(!protected());
            let displaced = root.join("saved-conflict.sqlite3");
            fs::rename(&history_file, &displaced).unwrap();
            assert!(protected());
            assert!(!history_file.exists());
            fs::rename(displaced, &history_file).unwrap();
            assert!(!protected());
            set_saved_availability(&sources, id, false);
            let conflict = fs::read(&history_file).unwrap();
            run_phase(cli, root, "peer-availability");
            assert!(protected());
            fixture.owner.verify_saved_conflict(|| {
                assert_eq!(fs::read(&history_file).unwrap(), conflict);
                set_saved_availability(&sources, id, true);
            });
            assert!(!protected());
            run_phase(cli, root, "peer-clear");
            assert!(protected());
            println!(
                "PASS saved-conflict: peer read intact, protected while unavailable, one isolated handoff after restore, protected after peer clear"
            );
        }
        "peer-availability" => {
            let expected: Value = serde_json::from_slice(&fs::read(snapshot).unwrap()).unwrap();
            assert_eq!(list(), expected);
            let id = expected[0]["id"].as_str().unwrap();
            let shown = fixture.call(&["history", "show", id], 0);
            assert_eq!(shown["data"], json!({"id": id, "text": CONFIRMED}));
        }
        "restore-and-clear" => {
            let entries = list();
            assert_eq!(
                entries,
                serde_json::from_slice::<Value>(&fs::read(snapshot).unwrap()).unwrap()
            );
            let id = entries[0]["id"].as_str().unwrap();
            let overview = fixture.call(&["history", "overview"], 0)["data"].clone();
            assert_eq!(overview["entries"], entries.as_array().unwrap().len());
            assert!(overview["characters"].as_u64().unwrap() > 0);
            assert_eq!(overview["days"].as_array().unwrap().len(), 140);
            assert!(!overview.to_string().contains(BUNDLE));
            assert!(!overview.to_string().contains(id));
            verify_pages(&fixture, &entries);
            let shown = fixture.call(&["history", "show", id], 0);
            assert_eq!(shown["data"]["text"], CONFIRMED);
            assert_eq!(
                fixture.call(
                    &[
                        "history",
                        "list",
                        "--query",
                        "CONFIRMED",
                        "--delivery",
                        "confirmed",
                        "--application",
                        BUNDLE
                    ],
                    0
                )["data"]["entries"],
                json!([entries[0]])
            );
            fixture.call(&["app", "open", "history"], 0);
            verify_restored_history(&fixture.owner, &entries, CONFIRMED);
            with_rig(&fixture, &mut rig, |rig| {
                assert_eq!(
                    rig.controller.recent_dictation_for_copy(id),
                    Some((None, CONFIRMED.to_owned(), None))
                );
                let copied = rig.controller.copy_latest_with(|text| text == CONFIRMED);
                assert_eq!(
                    copied.data,
                    json!({"generation":null,"copied":true,"possible_duplicate":false})
                );
                latest_output::verify_restored_repaste(&mut rig.controller, CONFIRMED);
            });
            verify_history_during_audio_fault(&fixture, &mut rig, root, &entries);
            let (generation, target) = with_rig(&fixture, &mut rig, |rig| {
                let (generation, target) = rig.begin_in_application(BUNDLE, true);
                target.borrow_mut().confirm = false;
                rig.finish(generation, "clear before late delivery receipt");
                (generation, target)
            });
            let pending = list();
            assert_eq!(pending[0]["delivery"]["state"], "awaitingConfirmation");
            assert!(
                entries
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|old| old["id"] != pending[0]["id"])
            );
            assert_eq!(pending[1]["id"], id);
            let cleared = fixture.call(&["history", "clear", "--confirm"], 0);
            assert_eq!(
                fixture.call(&["history", "overview"], 0)["data"]["entries"],
                0
            );
            assert_eq!(cleared["data"]["removed"], 14);
            assert_empty_snapshot(&history_file);
            target.borrow_mut().confirm = true;
            with_rig(&fixture, &mut rig, |rig| {
                rig.poll();
                assert!(
                    rig.controller
                        .gui_dictation_receipt()
                        .is_some_and(|r| r.generation == generation)
                );
            });
            assert_eq!(list(), json!([]));
            assert_empty_snapshot(&history_file);
        }
        "empty" => {
            assert_eq!(list(), json!([]));
            assert_empty_snapshot(&history_file);
            let old_socket = suite.join("restore-and-clear/control.sock");
            assert!(!old_socket.exists());
            let records = audio_start::journal(&old_socket);
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["attempt"], records[1]["attempt"]);
            assert_eq!(records[0]["event"], "failure");
            assert_eq!(records[1]["event"], "released");
            println!(
                "PASS restored profile: cleared history stayed empty and prior audio diagnostics survived exit"
            );
        }
        "fault" => {
            assert_eq!(list(), json!([]));
            assert_eq!(fs::read(&legacy).unwrap(), b"{bad synthetic JSON");
            assert_eq!(
                fixture.call(&["history", "list"], 0)["data"]["storageError"],
                true
            );
            fixture.call(&["history", "clear", "--confirm"], 0);
            assert!(!legacy.exists());
            assert_eq!(
                fixture.finish_gui(&mut rig, "rewrote malformed synthetic history"),
                1
            );
            // A startup that cannot resolve this profile must not claim to
            // clear its existing snapshot. The synthetic profile is repairable.
            fs::create_dir(&sources).unwrap();
            let mut unavailable = Controller::new();
            unavailable.load_recent_dictations();
            assert!(unavailable.clear_recent_dictations().is_err());
            assert!(history_file.is_file());
            fs::remove_dir(&sources).unwrap();

            let durable = root.join("displaced-snapshot.json");
            fs::rename(&history_file, &durable).unwrap();
            fs::create_dir(&history_file).unwrap();
            assert_eq!(
                fixture.finish_gui(&mut rig, "synthetic write failure stays usable"),
                1
            );
            let entries = list();
            assert_eq!(entries.as_array().unwrap().len(), 2);
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 1)["error"]["code"],
                "storage_error"
            );
            assert_eq!(list(), entries);
            fs::remove_dir(&history_file).unwrap();
            fs::rename(durable, &history_file).unwrap();
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 0)["data"]["removed"],
                2
            );
            assert_empty_snapshot(&history_file);
        }
        "migration-retry" => {
            let before = fixture.call(&["history", "list"], 0);
            assert_eq!(before["data"]["total"], 0);
            assert_eq!(before["data"]["storageError"], true);
            assert!(legacy.exists() && !history_file.exists());
            drop(startup_lock);
            assert_eq!(
                fixture.finish_gui(&mut rig, "Fixture added after contention"),
                1
            );
            let after = fixture.call(&["history", "list"], 0);
            let entries = &after["data"]["entries"];
            assert_eq!(after["data"]["total"], 2);
            assert!(after["data"].get("storageError").is_none());
            assert!(!legacy.exists());
            let original: Value =
                serde_json::from_slice(&fs::read(suite.join("migration-source.json")).unwrap())
                    .unwrap();
            assert_eq!(entries[1], original["entries"][0]["metadata"]);
            assert_ne!(entries[0]["id"], entries[1]["id"]);
            assert_eq!(
                &fixture.call(&["history", "list", "--query", "fixture"], 0)["data"]["entries"],
                entries
            );
            fixture.call(&["app", "open", "history"], 0);
            verify_search_recovery(&fixture.owner, entries, &history_file);
            println!(
                "PASS same-process migration retry: both IDs in CLI and workbench, search recovered"
            );
        }
        "migration-diverged" | "migration-fenced" => {
            let source = fs::read(&legacy).unwrap();
            let expected = if phase == "migration-diverged" { 2 } else { 0 };
            for n in 0..=1 {
                let reply = fixture.call(&["history", "list"], 0);
                assert_eq!(reply["data"]["total"], expected + n);
                assert_eq!(reply["data"]["storageError"], true);
                assert!(
                    reply["data"]["storageMessage"]
                        .as_str()
                        .unwrap()
                        .contains("旧版")
                );
                assert_eq!(fs::read(&legacy).unwrap(), source);
                if n == 0 {
                    assert_eq!(fixture.finish_gui(&mut rig, RESUMED), 1);
                }
            }
            fixture.call(&["history", "clear", "--confirm"], 0);
            assert_empty_snapshot(&history_file);
        }
        "downgrade-write" => {
            assert!(!history_file.exists() && !legacy.exists());
            assert_eq!(fixture.finish_gui(&mut rig, RESUMED), 1);
            fs::write(snapshot, serde_json::to_vec(&list()[0]).unwrap()).unwrap();
        }
        "downgrade-restore" => {
            let original: Value = serde_json::from_slice(&fs::read(snapshot).unwrap()).unwrap();
            let legacy_source = suite.join("migration-source.json");
            let source: Value = serde_json::from_slice(&fs::read(&legacy_source).unwrap()).unwrap();
            let entries = list();
            assert_eq!(entries, json!([original, source["entries"][0]["metadata"]]));
            assert!(!legacy.exists());
            for (index, text) in [RESUMED, CONFIRMED].into_iter().enumerate() {
                let id = entries[index]["id"].as_str().unwrap();
                assert_eq!(
                    fixture.call(&["history", "show", id], 0)["data"]["text"],
                    text
                );
            }
            fs::copy(legacy_source, &legacy).unwrap();
            fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(fixture.finish_gui(&mut rig, POST_CLEAR), 1);
            let after = list();
            assert_eq!(
                &after.as_array().unwrap()[1..],
                entries.as_array().unwrap().as_slice()
            );
            assert!(!legacy.exists());
            println!(
                "PASS CLI: v2 and simulated rollback v1 retained both IDs, receipts and bodies, replay did not duplicate"
            );
        }
        "chunk-clear" => {
            assert_eq!(fixture.finish_gui(&mut rig, CONFIRMED), 1);
            with_rig(&fixture, &mut rig, |rig| {
                let (g, _) = rig.begin_in_application(OLD_APP, false);
                rig.finish(g, &long_body());
            });
            let cached = list();
            let long = cached[0]["id"].as_str().unwrap();
            let short = cached[1]["id"].as_str().unwrap();
            assert_eq!(
                fixture.call(&["history", "show", long], 0)["data"]["text"],
                long_body()
            );
            let displaced = root.join("displaced-v2");
            fs::rename(&history_file, &displaced).unwrap();
            let unavailable = fixture.call(&["history", "show", short], 1);
            fs::rename(&displaced, &history_file).unwrap();
            assert_eq!(unavailable["error"]["code"], "storage_error");
            verify_clear_during_show(&fixture, root, long);
            for id in [short, long] {
                assert_eq!(
                    fixture.call(&["history", "show", id], 6)["error"]["code"],
                    "not_found"
                );
            }
            assert_empty_snapshot(&history_file);
        }
        "legacy-migration" => {
            let old = list();
            assert!(!legacy.exists());
            assert_eq!(
                fixture.call(&["history", "show", old[1]["id"].as_str().unwrap()], 1)["error"]["code"],
                "text_unavailable"
            );
            with_rig(&fixture, &mut rig, |rig| {
                let duplicate = rig
                    .controller
                    .repaste_latest_with(|_| panic!("legacy repaste reached input"));
                assert_eq!(duplicate.error.unwrap().code, "possible_duplicate");
            });
            // Simulate interruption after v2 publication and before v1 removal.
            fs::copy(suite.join("pre-clear-fixture.json"), &legacy).unwrap();
            fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(old.as_array().unwrap().len(), 2);
            assert_eq!(old[0]["createdAtUnixMs"], old[1]["createdAtUnixMs"]);
            assert_eq!(
                fixture.finish_gui(&mut rig, "New synthetic entry after legacy load"),
                1
            );
            let mut fresh = Controller::new();
            fresh.load_recent_dictations();
            let entries = fresh.list_recent_dictations(5);
            assert_eq!(entries.len(), 3);
            assert_eq!(serde_json::to_value(&entries[1..]).unwrap(), old);
            assert_eq!(
                fresh.read_recent_dictation(&entries[1].id).as_deref(),
                Some(CONFIRMED)
            );
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 0)["data"]["removed"],
                3
            );
        }
        "legacy-damaged-clear" | "damaged-clear" | "legacy-missing-clear" | "missing-clear" => {
            let original = list();
            assert_eq!(original.as_array().unwrap().len(), 2);
            let id = original[0]["id"].as_str().unwrap();
            assert_eq!(
                fixture.call(&["history", "show", id], 0)["data"]["text"],
                CONFIRMED
            );
            let target = with_rig(&fixture, &mut rig, |rig| {
                let (generation, target) = rig.begin_in_application(BUNDLE, true);
                target.borrow_mut().confirm = false;
                rig.finish(generation, "Never persist pre-clear late receipt");
                target
            });
            run_phase(cli, root, "peer-clear");
            let inode = fs::metadata(root).unwrap().ino();
            let missing = phase.ends_with("missing-clear");
            if missing {
                fs::remove_file(&history_file).unwrap();
            } else {
                fs::write(&history_file, DAMAGED).unwrap();
            }
            target.borrow_mut().confirm = true;
            with_rig(&fixture, &mut rig, |rig| rig.poll());
            assert_eq!(fs::metadata(root).unwrap().ino(), inode);
            if missing {
                assert_eq!(
                    fs::read(&history_file).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            } else {
                assert_eq!(fs::read(&history_file).unwrap(), DAMAGED);
            }
            // Do not silently discard a damaged database. A user clear is required.
            if !missing {
                fixture.call(&["history", "clear", "--confirm"], 0);
            }
            assert_eq!(
                fixture.finish_gui(&mut rig, "New synthetic dictation after repair"),
                1
            );
            let mut fresh = Controller::new();
            fresh.load_recent_dictations();
            let entries = fresh.list_recent_dictations(5);
            assert_eq!(entries.len(), 1);
            assert_eq!(
                fresh.read_recent_dictation(&entries[0].id).as_deref(),
                Some("New synthetic dictation after repair")
            );
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 0)["data"]["removed"],
                1
            );
        }
        "concurrent" => {
            assert_eq!(fixture.finish_gui(&mut rig, "Old synthetic dictation"), 1);
            let before = list();
            let detached = suite.join("detached-profile");
            fs::rename(root, &detached).unwrap();
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 1)["error"]["code"],
                "storage_error"
            );
            fs::create_dir(root).unwrap();
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 1)["error"]["code"],
                "storage_error"
            );
            fs::remove_dir(root).unwrap();
            fs::rename(detached, root).unwrap();
            assert_eq!(list(), before);
            let mut fresh = Controller::new();
            fresh.load_recent_dictations();
            assert_eq!(
                serde_json::to_value(fresh.list_recent_dictations(5)).unwrap(),
                before
            );

            run_phase(cli, root, "peer-add");
            let target = with_rig(&fixture, &mut rig, |rig| {
                let (generation, target) = rig.begin_in_application(BUNDLE, true);
                target.borrow_mut().confirm = false;
                rig.finish(generation, "Old pending dictation");
                target
            });
            run_phase(cli, root, "peer-clear");
            target.borrow_mut().confirm = true;
            with_rig(&fixture, &mut rig, |rig| rig.poll());
            assert_empty_snapshot(&history_file);
            assert_eq!(fixture.finish_gui(&mut rig, POST_CLEAR), 1);
            let mut fresh = Controller::new();
            fresh.load_recent_dictations();
            let entries = fresh.list_recent_dictations(5);
            assert_eq!(entries.len(), 1);
            assert_eq!(
                fresh.read_recent_dictation(&entries[0].id).as_deref(),
                Some(POST_CLEAR)
            );
        }
        "peer-add" => {
            assert_eq!(list().as_array().unwrap().len(), 1);
            assert_eq!(
                fixture.finish_gui(&mut rig, "Independent peer dictation"),
                1
            );
        }
        "peer-clear" => {
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 0)["data"]["removed"],
                2
            );
            assert_empty_snapshot(&history_file);
        }
        "repaste-storage-fault" | "repaste-concurrent" | "peer-repaste" | "repaste-readback" => {
            assert_eq!(list().as_array().unwrap().len(), 1);
            let peer = || run_phase(cli, root, "peer-repaste");
            latest_output::verify_persistent_menu(&fixture, root, POST_CLEAR, phase, peer);
        }
        "lock-contention" => {
            let lock = fs::File::open(root).unwrap();
            lock.try_lock().unwrap();
            let before = fs::read(&history_file).unwrap();
            assert_eq!(fixture.finish_gui(&mut rig, CONTESTED), 1);
            let entries = list();
            let id = entries[0]["id"].as_str().unwrap();
            assert_eq!(
                fixture.call(&["history", "show", id], 0)["data"]["text"],
                CONTESTED
            );
            assert_eq!(
                fixture.call(&["history", "clear", "--confirm"], 1)["error"]["code"],
                "storage_error"
            );
            assert_eq!(fs::read(&history_file).unwrap(), before);
            drop(lock);
            assert_eq!(fixture.finish_gui(&mut rig, RESUMED), 1);
            let lock = fs::File::open(root).unwrap();
            lock.try_lock().unwrap();
            let before_quit = fs::read(&history_file).unwrap();
            assert!(
                [CONTESTED, RESUMED]
                    .iter()
                    .all(|s| String::from_utf8_lossy(&before_quit).contains(s))
            );
            assert_eq!(fixture.finish_gui(&mut rig, QUITTING), 1);
            assert_eq!(fs::read(&history_file).unwrap(), before_quit);
            held_lock = Some(lock);
        }
        "lock-readback" => {
            let entries = list();
            assert_eq!(entries.as_array().unwrap().len(), 4);
            for (entry, text) in entries
                .as_array()
                .unwrap()
                .iter()
                .zip([QUITTING, RESUMED, CONTESTED, POST_CLEAR])
            {
                let id = entry["id"].as_str().unwrap();
                assert_eq!(
                    fixture.call(&["history", "show", id], 0)["data"]["text"],
                    text
                );
            }
        }
        "queue-merge" => {
            for queued_time in [PEER_TIME_MS - 1, PEER_TIME_MS] {
                fixture.call(&["history", "clear", "--confirm"], 0);
                let lock = fs::File::open(root).unwrap();
                lock.try_lock().unwrap();
                with_rig(&fixture, &mut rig, |rig| {
                    rig.set_completion_time(Duration::from_millis(queued_time))
                });
                assert_eq!(
                    fixture.finish_gui(&mut rig, "Older synthetic queued result"),
                    1
                );
                let queued = list();
                assert_eq!(queued[0]["createdAtUnixMs"], queued_time);
                let id = queued[0]["id"].as_str().unwrap();
                assert_eq!(
                    fixture.call(&["history", "show", id], 0)["data"]["text"],
                    "Older synthetic queued result"
                );
                assert_empty_snapshot(&history_file);
                drop(lock);
                run_phase(cli, root, "peer-newer");
                let mut peer = Controller::new();
                peer.load_recent_dictations();
                let rows = peer.list_recent_dictations(10);
                assert_eq!(rows.len(), 5);
                for (i, row) in rows.iter().rev().enumerate() {
                    assert_eq!(row.created_at_unix_ms, PEER_TIME_MS);
                    assert_eq!(
                        peer.read_recent_dictation(&row.id).unwrap(),
                        format!("Newer independent result {i}")
                    );
                }
                with_rig(&fixture, &mut rig, |rig| rig.poll());
                let mut fresh = Controller::new();
                fresh.load_recent_dictations();
                let merged = fresh.list_recent_dictations(10);
                assert_eq!(merged.len(), 6);
                assert_eq!(&merged[..5], rows.as_slice());
                assert_eq!(merged[5].id, id);
            }
        }
        "peer-newer" => {
            with_rig(&fixture, &mut rig, |rig| {
                rig.set_completion_time(Duration::from_millis(PEER_TIME_MS))
            });
            for i in 0..5 {
                assert_eq!(
                    fixture.finish_gui(&mut rig, &format!("Newer independent result {i}")),
                    1
                );
            }
        }
        "queue-readback" => {
            let entries = list();
            let entries = entries.as_array().unwrap();
            assert_eq!(entries.len(), 6);
            assert_eq!(
                fixture.call(&["history", "show", entries[5]["id"].as_str().unwrap()], 0)["data"]["text"],
                "Older synthetic queued result"
            );
            for (i, entry) in entries[..5].iter().rev().enumerate() {
                let id = entry["id"].as_str().unwrap();
                assert_eq!(
                    fixture.call(&["history", "show", id], 0)["data"]["text"],
                    format!("Newer independent result {i}")
                );
            }
        }
        "first-profile-lock" => {
            assert!(!history_file.exists());
            let lock = fs::File::open(root).unwrap();
            lock.try_lock().unwrap();
            let (generation, target) = with_rig(&fixture, &mut rig, |rig| {
                rig.begin_in_application(BUNDLE, true)
            });
            assert_empty_snapshot(&history_file);
            assert_eq!(list(), json!([]));
            drop(lock);
            with_rig(&fixture, &mut rig, |rig| {
                rig.finish(generation, FIRST_UNDER_LOCK)
            });
            assert_eq!(target.borrow().writes, 1);
            let entries = list();
            let id = entries[0]["id"].as_str().unwrap();
            assert_eq!(
                fixture.call(&["history", "show", id], 0)["data"]["text"],
                FIRST_UNDER_LOCK
            );
            assert_eq!(fixture.finish_gui(&mut rig, RESUMED), 1);
        }
        "first-profile-readback" => {
            let entries = list();
            let entries = entries.as_array().unwrap();
            assert_eq!(entries.len(), 2);
            for (entry, text) in entries.iter().zip([RESUMED, FIRST_UNDER_LOCK]) {
                let id = entry["id"].as_str().unwrap();
                assert_eq!(
                    fixture.call(&["history", "show", id], 0)["data"]["text"],
                    text
                );
            }
        }
        _ => panic!("unknown history restart phase"),
    }
    assert_eq!(fixture.call(&["app", "quit"], 0)["data"]["quitting"], true);
    if let Some(lock) = held_lock {
        assert_eq!(
            fixture
                .owner
                .should_terminate(sel!(applicationShouldTerminate:), &app),
            NSApplicationTerminateReply::TerminateLater
        );
        drop(lock);
    }
    assert_eq!(
        fixture
            .owner
            .should_terminate(sel!(applicationShouldTerminate:), &app),
        NSApplicationTerminateReply::TerminateNow
    );
    assert!(!fixture.socket.exists());
    println!(
        "PASS history restart phase {phase} (pid {})",
        std::process::id()
    );
}

// Dispatch the actual CLI's three requests one by one so a peer can clear
// deterministically after the CLI has received the first complete chunk.
fn verify_clear_during_show(fixture: &Fixture<'_>, root: &Path, id: &str) {
    use voiceport_control::HistoryRequest;
    let mut child = fixture.spawn(&["history", "show", id]);
    let deadline = Instant::now() + LIMIT;
    let mut requests = 0;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out reading history chunks");
        }
        let mut control = fixture.owner.ivars().control.borrow_mut();
        let Some(pending) = control.server.as_ref().and_then(Server::next) else {
            thread::sleep(Duration::from_millis(2));
            continue;
        };
        let Action::History { request } = &pending.request.action else {
            panic!("unexpected CLI request")
        };
        match (requests, request) {
            (0, HistoryRequest::Show { id: got }) if got == id => (),
            (1, HistoryRequest::ShowPart { id: got, offset: 0 }) if got == id => (),
            (2, HistoryRequest::ShowPart { id: got, offset }) if got == id && *offset > 0 => {
                run_phase(fixture.cli, root, "peer-clear");
            }
            _ => panic!("unexpected chunk sequence"),
        }
        requests += 1;
        fixture.owner.dispatch_control(&mut control, pending);
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(requests, 3);
    assert_eq!(output.status.code(), Some(6));
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], "not_found");
    assert!(response["data"].is_null());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("长篇听写"));
    println!("PASS real CLI: peer clear between chunks returned not_found without partial output");
}

fn verify_history_during_audio_fault(
    fixture: &Fixture<'_>,
    rig: &mut SyntheticDictations,
    root: &Path,
    entries: &Value,
) {
    let backend = Backend::new(Storage::at(root.join("capture")));
    with_rig(fixture, rig, |rig| {
        rig.install_audio_input(backend.clone());
        rig.controller.catalog = Catalog {
            entries: vec![Entry {
                id: CHATGPT.into(),
                title: "Synthetic source".into(),
                detail: String::new(),
                source: Ok(SessionSource::ChatGpt),
            }],
        };
    });
    let status = || fixture.call(&["status"], 0)["data"].clone();
    let repaste = status()["input"]["repaste"].clone();
    assert_eq!(repaste["delivery"]["state"], "confirmed");
    let list = || fixture.call(&["history", "list"], 0)["data"]["entries"].clone();
    let history_file = root.join(HISTORY_FILE);
    let stored = fs::read(&history_file).unwrap();
    let baseline_references = backend.references();
    let resume = backend.block_next_open();
    let operation = audio_start::cli_start(fixture);
    let poll_until = |matches: &dyn Fn(&Controller) -> bool| {
        audio_start::until(|| {
            let mut done = false;
            fixture.owner.with_controller(|c| {
                c.poll_with_start_gate(|_| true);
                done = matches(c);
            });
            done
        });
    };
    poll_until(&|_| backend.counts().0 == 1);
    let opening = status();
    assert_eq!(opening["state"], "permissions");
    assert_eq!(opening["audio_capture"]["stage"], "input_node");
    assert_eq!(opening["input"]["repaste"], repaste);
    assert_eq!(&list(), entries);

    poll_until(&|c| c.state.phase == Phase::Failed);
    let failed = status();
    let capture = &failed["audio_capture"];
    assert_eq!(failed["busy"], false);
    assert_eq!(failed["audio_input_busy"], false);
    assert_eq!(failed["input"]["repaste"], repaste);
    assert_eq!(capture["attempt"], opening["audio_capture"]["attempt"]);
    assert_eq!(capture["stage"], "released");
    assert_eq!(capture["fault"]["stage"], "input_node");
    assert_eq!(capture["fault"]["outcome"], "timeout");
    assert_eq!(capture["lane_held"], false);
    let journal = voiceport_control::trace::Journal::for_socket(&fixture.socket);
    let path = journal.current_path();
    assert_eq!(failed["audio_capture_log"].as_str(), path.to_str());
    let result = fixture.call(&["dictation", "result", &operation], 1);
    assert_eq!(result["data"]["capture_failure"]["fault"], capture["fault"]);
    assert_eq!(&list(), entries);
    assert_eq!(fs::read(&history_file).unwrap(), stored);
    let records = audio_start::journal(&fixture.socket);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["attempt"], capture["attempt"]);
    assert_eq!(records[1]["attempt"], capture["attempt"]);
    assert_eq!(records[0]["event"], "failure");
    assert_eq!(records[0]["lane_held"], true);
    assert_eq!(records[1]["event"], "released");
    assert_eq!(records[1]["lane_held"], false);
    assert_eq!(backend.counts(), (1, 0, 0, 0));

    let blocked_references = backend.references();
    assert!(blocked_references > baseline_references);
    resume.send(true).unwrap();
    audio_start::until(|| backend.references() < blocked_references);
    let released = status();
    assert_eq!(released["audio_input_busy"], false);
    assert_eq!(released["audio_capture"]["stage"], "released");
    assert_eq!(released["audio_capture"]["attempt"], capture["attempt"]);
    assert_eq!(released["audio_capture"]["fault"], capture["fault"]);
    assert_eq!(audio_start::journal(&fixture.socket), records);
    assert_eq!(backend.counts(), (1, 0, 0, 0));
    println!("PASS restored profile: status, repaste receipt, history and audio failure coexist");
}

fn verify_pages(fixture: &Fixture<'_>, all: &Value) {
    let entries = all.as_array().unwrap();
    for offset in [0, 5, 10, 13] {
        let page = fixture.call(
            &[
                "history",
                "list",
                "--offset",
                &offset.to_string(),
                "--limit",
                "5",
            ],
            0,
        );
        let data = &page["data"];
        assert_eq!(data["offset"], offset);
        assert_eq!(data["total"], entries.len());
        assert_eq!(
            data["entries"],
            json!(&entries[offset..(offset + 5).min(entries.len())])
        );
        println!(
            "PASS CLI history list --offset {offset} --limit 5 returned {} of {}",
            data["entries"].as_array().unwrap().len(),
            data["total"]
        );
    }
    let filtered = fixture.call(
        &[
            "history",
            "list",
            "--offset",
            "5",
            "--limit",
            "1",
            "--query",
            "  RESTART fixture  ",
            "--application",
            OLD_APP,
            "--delivery",
            "confirmed",
        ],
        0,
    );
    assert_eq!(filtered["data"]["total"], 6);
    assert_eq!(filtered["data"]["entries"], json!([entries[12]]));
    let oldest = entries[12]["id"].as_str().unwrap();
    assert_eq!(
        fixture.call(&["history", "show", oldest], 0)["data"]["text"],
        "Restart fixture 0"
    );
    let long = fixture.call(
        &[
            "history",
            "list",
            "--query",
            "末尾检索标记",
            "--delivery",
            "not-sent",
        ],
        0,
    );
    assert_eq!(long["data"]["entries"], json!([entries[1]]));
    let body = fixture.call(&["history", "show", entries[1]["id"].as_str().unwrap()], 0);
    assert!(body["data"]["text"] == long_body());
    println!(
        "PASS real CLI history show restored {} UTF-8 bytes verbatim, oldest and filtered pages retained",
        long_body().len()
    );
}

fn assert_empty_snapshot(path: &Path) {
    let mut fresh = Controller::new();
    fresh.load_recent_dictations();
    assert!(!fresh.history_storage_error());
    assert!(fresh.list_recent_dictations(1).is_empty());
    assert!(!path.with_file_name(LEGACY_FILE).exists());
    assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
}

fn with_rig<R>(
    fixture: &Fixture<'_>,
    rig: &mut SyntheticDictations,
    run: impl FnOnce(&mut SyntheticDictations) -> R,
) -> R {
    let mut slot = fixture.owner.ivars().controller.borrow_mut();
    let c = slot.as_mut().unwrap();
    std::mem::swap(c, &mut rig.controller);
    let result = run(rig);
    std::mem::swap(c, &mut rig.controller);
    result
}
