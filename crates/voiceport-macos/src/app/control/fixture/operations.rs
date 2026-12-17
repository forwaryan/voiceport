//! Product CLI checks on a private socket, defaults suite, and synthetic update transport.
use super::*;

pub(super) fn verify(mtm: MainThreadMarker, cli: &Path) {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let root = root.path().canonicalize().unwrap();
    let socket = root.join("ipc/control.sock");
    let defaults = Defaults::new();
    let owner = Delegate::new(mtm);
    owner
        .ivars()
        .dictionary_fixture_defaults
        .set(defaults.store.clone())
        .unwrap();
    let mut rig = SyntheticDictations::with_controller(Delegate::load_controller_preferences(
        &defaults.store,
    ));
    install_source(
        &mut rig.controller,
        "http://127.0.0.1:9/fixture?probe=private-fixture",
    );
    rig.controller.source_id = SOURCE.into();
    owner
        .ivars()
        .controller
        .replace(Some(std::mem::take(&mut rig.controller)));
    owner.bind_control(&socket).unwrap();
    let fixture = Fixture { cli, socket, owner };
    let call = |words: &[&str], code| fixture.call(words, code)["data"].clone();

    assert_eq!(
        call(&["shortcut", "validate", "Control+Shift+Space"], 0)["candidate"]["key_code"],
        49
    );
    assert_eq!(
        call(&["shortcut", "get"], 0),
        call(&["shortcut", "set", "alternative"], 5)
            .as_object()
            .map(|data| {
                let mut data = data.clone();
                data.remove("candidate");
                Value::Object(data)
            })
            .unwrap()
    );
    if std::env::var_os("VOICEPORT_FIXTURE_NATIVE_SHORTCUTS").is_some() {
        verify_shortcut_registration(&fixture, &defaults.store);
    }
    let first_run = call(&["first-run", "status"], 0);
    assert_eq!(first_run["source"], SOURCE);
    assert!(first_run["native_input"].is_null());
    assert_eq!(
        call(&["first-run", "check-input"], 0),
        json!({"scope":"isolated_app_text_view", "state":"passed"})
    );
    for step in ["permissions", "input", "trial", "practice"] {
        let opened = call(&["first-run", "open", step], 0);
        assert_eq!(opened["step"], step);
        assert_eq!(opened["state"], "user_action_required");
        assert_eq!(opened["readback"], "first-run status");
    }
    assert!(call(&["first-run", "status"], 0)["native_input"].is_null());

    let add_scene = |name| {
        call(
            &[
                "scenes",
                "add",
                name,
                "--source",
                SOURCE,
                "--language",
                "en",
                "--dictionary",
                "on",
            ],
            0,
        )
    };
    add_scene("Synthetic");
    let preview = call(&["scenes", "preview", "Synthetic"], 0);
    let id = preview["operation"].as_str().unwrap();
    assert_eq!(preview["requires_accept_upload"], true);
    assert!(!preview.to_string().contains("private-fixture"));
    assert_eq!(call(&["scenes", "apply-plan", id, "--confirm"], 5), preview);
    call(&["scenes", "remove", "Synthetic", "--confirm"], 0);
    assert!(
        fixture.call(
            &["scenes", "apply-plan", id, "--confirm", "--accept-upload"],
            1
        )["error"]["code"]
            == "invalid_state"
    );
    add_scene("Synthetic");
    let preview = call(&["scenes", "preview", "Synthetic"], 0);
    let id = preview["operation"].as_str().unwrap();
    fixture.owner.with_controller(|c| {
        install_source(c, "http://127.0.0.1:9/changed-path?probe=private-fixture");
    });
    assert_eq!(
        fixture.call(
            &["scenes", "apply-plan", id, "--confirm", "--accept-upload"],
            1
        )["error"]["code"],
        "invalid_state"
    );
    let preview = call(&["scenes", "preview", "Synthetic"], 0);
    assert!(!preview.to_string().contains("changed-path"));
    let id = preview["operation"].as_str().unwrap();
    assert_eq!(
        call(
            &["scenes", "apply-plan", id, "--confirm", "--accept-upload"],
            0
        )["state"],
        "applied"
    );
    assert_eq!(call(&["preferences", "get"], 0)["language"], "en");
    assert_eq!(call(&["dictionary", "show"], 0)["enabled"], true);
    assert_eq!(
        fixture.call(
            &["scenes", "apply-plan", id, "--confirm", "--accept-upload"],
            6
        )["error"]["code"],
        "not_found"
    );

    let bundle = "com.example.SyntheticEditor";
    call(&["app-rules", "set", bundle, "Synthetic"], 0);
    assert_eq!(
        call(&["app-rules", "local-source", bundle], 0)["local_source"],
        false
    );
    assert_eq!(
        call(
            &[
                "app-rules",
                "local-source",
                bundle,
                "Synthetic",
                "on",
                "--confirm"
            ],
            2
        )["local_source"],
        false
    );
    call(&["app-rules", "enable", "on"], 0);
    let effective = call(&["app-rules", "preview", bundle], 0);
    assert_eq!(effective["source"], SOURCE);
    assert_eq!(effective["language"], "en");
    assert_eq!(effective["selection"], "scene");
    assert_eq!(effective["destination"]["kind"], "loopback_http");
    #[cfg(target_arch = "aarch64")]
    {
        let location = root.join("models");
        fs::create_dir(&location).unwrap();
        let (catalog, _) = crate::local_runtime::fixture_catalog(&location);
        fixture.owner.with_controller(|c| {
            c.catalog.entries.extend(
                catalog
                    .entries
                    .into_iter()
                    .filter(|e| e.id == crate::local_models::PARAFORMER),
            );
        });
        call(
            &[
                "scenes",
                "add",
                "Local",
                "--source",
                crate::local_models::PARAFORMER,
                "--language",
                "en",
                "--dictionary",
                "off",
            ],
            0,
        );
        call(&["app-rules", "set", bundle, "Local"], 0);
        assert_eq!(
            call(&["app-rules", "local-source", bundle, "Local", "on"], 5)["local_source"],
            false
        );
        let enabled = call(
            &[
                "app-rules",
                "local-source",
                bundle,
                "Local",
                "on",
                "--confirm",
            ],
            0,
        );
        assert_eq!(enabled["local_source"], true);
        assert_eq!(enabled["effective"]["destination"]["kind"], "on_device");
        assert_eq!(
            call(
                &[
                    "app-rules",
                    "local-source",
                    bundle,
                    "Local",
                    "off",
                    "--confirm"
                ],
                0
            )["local_source"],
            false
        );
    }

    fixture.finish_gui(&mut rig, "synthetic GUI result");
    let jobs = call(&["gui-jobs", "list"], 0);
    assert!(!jobs.to_string().contains("synthetic GUI result"));
    let instance = jobs["instance"].as_str().unwrap();
    let generation = jobs["dictation"]["receipt"]["generation"]
        .as_u64()
        .unwrap()
        .to_string();
    assert_eq!(
        call(&["gui-jobs", "dictation-result", instance, &generation], 0)["text"],
        "synthetic GUI result"
    );
    assert_eq!(
        fixture.call(
            &[
                "gui-jobs",
                "dictation-result",
                &uuid::Uuid::new_v4().to_string(),
                &generation
            ],
            1
        )["error"]["code"],
        "instance_mismatch"
    );
    assert_eq!(
        fixture.call(
            &[
                "gui-jobs",
                "dictation-retry",
                instance,
                &generation,
                "--confirm"
            ],
            6
        )["error"]["code"],
        "not_found"
    );
    assert!(call(&["gui-jobs", "list"], 0)["files"].is_null());

    let installed = root.join("Applications/VoicePort.app");
    fs::create_dir_all(&installed).unwrap();
    let (checks, receiver) = mpsc::channel();
    fixture
        .owner
        .configure_update_fixture(root.clone(), installed, checks);
    let downloads = fixture
        .owner
        .configure_cli_update_fixture(defaults.store.clone());
    assert_eq!(
        call(&["app", "update", "auto-check"], 0)["automatic_checks"],
        json!({"enabled":false, "supported":true, "interval_hours":12})
    );
    assert_eq!(
        call(&["app", "update", "auto-check", "interval", "6"], 0)["automatic_checks"],
        json!({"enabled":false, "supported":true, "interval_hours":6})
    );
    assert_eq!(
        call(&["app", "update", "auto-check"], 0)["automatic_checks"]["interval_hours"],
        6
    );
    assert_eq!(receiver.try_recv().unwrap_err(), mpsc::TryRecvError::Empty);
    assert_eq!(
        call(&["app", "update", "auto-check", "on"], 0)["automatic_checks"]["enabled"],
        true
    );
    assert!(
        defaults
            .store
            .boolForKey(ns_string!("automaticallyCheckForUpdates"))
    );
    assert_eq!(
        call(&["app", "update", "auto-check", "off"], 0)["automatic_checks"]["enabled"],
        false
    );
    assert!(
        !defaults
            .store
            .boolForKey(ns_string!("automaticallyCheckForUpdates"))
    );
    let plan = || call(&["app", "update", "plan"], 0)["plan"].clone();
    let wait = |expected| {
        let deadline = Instant::now() + LIMIT;
        loop {
            fixture.owner.update_tick();
            let result = plan();
            if result["state"] == expected {
                break result;
            }
            assert!(
                Instant::now() < deadline,
                "unexpected update plan: {result}"
            );
        }
    };
    let check_release = |version| {
        call(&["app", "update", "check"], 0);
        receiver
            .recv_timeout(LIMIT)
            .unwrap()
            .send(Ok(super::super::super::update_ui::fixture_release(
                version, true,
            )))
            .unwrap();
        wait("available")
    };
    let offer = check_release("9000.2.0");
    let check = offer["check_id"].as_str().unwrap();
    assert_eq!(
        fixture.call(
            &[
                "app",
                "update",
                "download",
                &uuid::Uuid::new_v4().to_string()
            ],
            6
        )["error"]["code"],
        "not_found"
    );
    let downloading = call(&["app", "update", "download", check], 0);
    let id = downloading["plan"]["download_id"].as_str().unwrap();
    assert_eq!(downloading["plan"]["auto_install_pending"], false);
    downloads
        .recv_timeout(LIMIT)
        .unwrap()
        .send(Ok(crate::app_update::Staged::fixture("9000.2.0")))
        .unwrap();
    let ready = wait("ready_to_install");
    assert_eq!(ready["download_id"], id);
    assert_eq!(ready["auto_install_pending"], false);
    assert_eq!(call(&["app", "update", "install", id], 5)["plan"], ready);
    let install = &["app", "update", "install", id, "--confirm-restart"];
    assert!(ready["restart_blocked"].is_string());
    assert_eq!(fixture.call(install, 4)["data"]["plan"], ready);
    assert_eq!(
        call(&["gui-jobs", "dictation-result", instance, &generation], 0)["text"],
        "synthetic GUI result"
    );

    // The staged fixture can reach handoff preflight with an idle controller.
    // Its synthetic bundle cannot spawn an install helper or restart the App.
    fixture
        .owner
        .ivars()
        .controller
        .replace(Some(Controller::new()));
    let rejected = fixture.call(install, 1);
    assert_eq!(rejected["error"]["code"], "update_install_failed");
    assert_eq!(rejected["data"]["plan"]["state"], "ready_to_install");
    assert_eq!(rejected["data"]["plan"]["download_id"], id);

    check_release("9000.3.0");
    let (native_done, _) = fixture.owner.begin_fixture_download();
    let armed = plan();
    assert_eq!(armed["state"], "downloading");
    assert_eq!(armed["auto_install_pending"], true);
    let native_id = armed["download_id"].as_str().unwrap();
    assert_eq!(
        fixture.call(&["app", "update", "cancel-auto-install", id], 6)["data"]["plan"],
        armed
    );
    assert_eq!(
        call(&["app", "update", "cancel-auto-install", native_id], 0)["plan"]["auto_install_pending"],
        false
    );
    native_done
        .send(Ok(crate::app_update::Staged::fixture("9000.3.0")))
        .unwrap();
    let ready = wait("ready_to_install");
    assert_eq!(ready["download_id"], native_id);
    assert_eq!(ready["auto_install_pending"], false);
    assert!(!fixture.owner.ivars().quitting.get());
    assert!(fixture.owner.ivars().update_commit.borrow().is_none());
    verify_file_jobs(&fixture, &root);
    println!(
        "PASS isolated product CLI shortcut validation, first-run handoff, scene confirmation, App rule routing, GUI receipts and update plans"
    );
}

fn verify_shortcut_registration(fixture: &Fixture<'_>, defaults: &NSUserDefaults) {
    use crate::{hotkey::GlobalHotKey, shortcut::Shortcut};
    let owner = &fixture.owner;
    let original = "Command+Control+Option+Shift+F17";
    let occupied = "Command+Control+Option+Shift+F18";
    let (tx, rx) = mpsc::channel();
    let mut blocker = GlobalHotKey::new(tx.clone());
    blocker
        .register(Shortcut::parse_binding(occupied).unwrap())
        .unwrap();
    // Keep this fixture from registering the product's usual repaste chord.
    owner
        .ivars()
        .repaste_hotkey
        .replace(Some(GlobalHotKey::new(tx)));
    let change = |binding, code| fixture.call(&["shortcut", "set", binding, "--confirm"], code);
    let initial = change(original, 0);
    assert_eq!(initial["data"]["binding"]["key_code"], 64);
    assert_eq!(initial["data"]["registration"], "registered");
    let key = ns_string!("dictationShortcut");
    let saved = defaults.stringForKey(key).unwrap();
    let rejected = change(occupied, 1);
    assert_eq!(rejected["error"]["code"], "shortcut_registration_failed");
    assert_eq!(rejected["data"]["binding"], initial["data"]["binding"]);
    assert_eq!(rejected["data"]["registration"], "registered");
    assert_eq!(defaults.stringForKey(key).unwrap(), saved);
    assert_eq!(
        fixture.call(&["shortcut", "get"], 0)["data"],
        rejected["data"]
    );
    blocker.unregister();
    let changed = change(occupied, 0);
    assert_eq!(changed["data"]["binding"]["key_code"], 79);
    assert_ne!(defaults.stringForKey(key).unwrap(), saved);
    assert!(rx.try_recv().is_err());
    owner.ivars().hotkey.borrow_mut().take();
    owner.ivars().hotkey_rx.borrow_mut().take();
    owner.ivars().repaste_hotkey.borrow_mut().take();
    println!(
        "PASS native CLI shortcut set, occupied chord refusal, original registration and private preference preserved, successful replacement"
    );
}

fn verify_file_jobs(fixture: &Fixture<'_>, root: &Path) {
    let file = root.join("private-single-input.wav");
    let audio = crate::plugin_runtime::sample();
    fs::write(&file, &audio).unwrap();
    let owner = &fixture.owner;
    owner.select_cli_file_fixture(&[&file]);
    owner.start_cli_file_fixture();
    let read = || {
        owner.refresh_file_page();
        fixture.call(&["gui-jobs", "list"], 0)["data"].clone()
    };
    let wait = |done: &dyn Fn(&Value) -> bool| {
        let deadline = Instant::now() + LIMIT;
        loop {
            let data = read();
            if done(&data["files"]) {
                break data;
            }
            assert!(
                Instant::now() < deadline,
                "unexpected GUI file jobs: {data}"
            );
        }
    };
    let failed = wait(&|files| files["status"]["state"] == "failed");
    assert!(!failed.to_string().contains("private-single-input"));
    assert_eq!(failed["files"]["retry_possible"], true);
    let instance = failed["instance"].as_str().unwrap();
    let status = &failed["files"]["status"];
    let operation = status["operation"].as_str().unwrap();
    let generation = status["generation"].as_u64().unwrap().to_string();
    assert_eq!(
        fixture.call(&["file", "result", operation], 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(
        fixture.call(
            &["gui-jobs", "file-result", instance, operation, &generation],
            0
        )["data"]["text"],
        Value::Null
    );
    let retry = [
        "gui-jobs",
        "file-retry",
        instance,
        operation,
        &generation,
        "--confirm",
    ];
    assert_eq!(
        fixture.call(&retry, 5)["error"]["code"],
        "confirmation_required"
    );
    owner.complete_cli_file_fixture();
    let mut confirmed = retry.to_vec();
    confirmed.push("--accept-upload");
    let accepted = fixture.call(&confirmed, 0);
    assert_eq!(accepted["data"]["retry_of"], operation);
    let started = &accepted["data"]["status"];
    let new_operation = started["operation"].as_str().unwrap();
    let new_generation = started["generation"].as_u64().unwrap().to_string();
    assert_ne!(new_operation, operation);
    assert_ne!(new_generation, generation);
    wait(&|files| files["status"]["state"] == "ready");
    let result = fixture.call(
        &[
            "gui-jobs",
            "file-result",
            instance,
            new_operation,
            &new_generation,
        ],
        0,
    );
    assert_eq!(result["data"]["text"], "合成音频结果\nSynthetic transcript");
    assert_eq!(result["data"]["status"]["delivery"], "none");
    assert_eq!(fixture.call(&confirmed, 6)["error"]["code"], "not_found");
    assert_eq!(fs::read(&file).unwrap(), audio);

    let changed_file = root.join("private-changed-input.wav");
    fs::write(&changed_file, &audio).unwrap();
    owner.select_cli_file_fixture(&[&changed_file]);
    owner.start_cli_file_fixture();
    let failed = wait(&|files| files["status"]["state"] == "failed");
    let previous = &failed["files"]["status"];
    let operation = previous["operation"].as_str().unwrap();
    let generation = previous["generation"].as_u64().unwrap().to_string();
    fs::write(&changed_file, b"changed after the original attempt").unwrap();
    let accepted = fixture.call(
        &[
            "gui-jobs",
            "file-retry",
            instance,
            operation,
            &generation,
            "--confirm",
            "--accept-upload",
        ],
        0,
    );
    let changed = wait(&|files| files["status"]["state"] == "failed");
    assert_eq!(
        changed["files"]["status"]["operation"],
        accepted["data"]["status"]["operation"]
    );
    assert_eq!(changed["files"]["status"]["error"]["code"], "file_changed");
    assert_eq!(changed["files"]["retry_possible"], false);

    let bad_file = root.join("private-batch-input.wav");
    fs::write(&bad_file, b"invalid audio").unwrap();
    let retry_file = root.join("private-retry.wav");
    let original_directory = root.join("original-batch-directory");
    let hidden_directory = root.join("hidden-batch-directory");
    fs::create_dir(&original_directory).unwrap();
    let replaced_file = original_directory.join("private-replaced.wav");
    let mut failing_audio = audio.clone();
    *failing_audio.last_mut().unwrap() = 127;
    fs::write(&retry_file, &failing_audio).unwrap();
    fs::write(&replaced_file, &failing_audio).unwrap();
    let cancelled_file = root.join("cancelled.wav");
    let mut cancelled_audio = audio.clone();
    *cancelled_audio.last_mut().unwrap() = 126;
    fs::write(&cancelled_file, &cancelled_audio).unwrap();
    owner.select_cli_file_fixture(&[
        &bad_file,
        &retry_file,
        &replaced_file,
        &file,
        &cancelled_file,
    ]);
    let selected = read();
    let id = selected["files"]["batch"].as_str().unwrap();
    let retry_batch = |instance, id, revision, confirm, exit| {
        let mut args = vec!["gui-jobs", "batch-retry", instance, id, revision];
        if confirm {
            args.push("--confirm");
        }
        fixture.call(&args, exit)
    };
    assert_eq!(selected["files"]["settled"], false);
    assert_eq!(
        retry_batch(
            instance,
            id,
            selected["files"]["revision"].as_str().unwrap(),
            true,
            4
        )["error"]["code"],
        "busy"
    );
    owner.start_cli_file_fixture();
    let active = fixture.call(&["gui-jobs", "list"], 0);
    assert_eq!(active["data"]["files"]["settled"], false);
    assert_eq!(
        retry_batch(
            instance,
            id,
            active["data"]["files"]["revision"].as_str().unwrap(),
            true,
            4
        )["error"]["code"],
        "busy"
    );
    wait(&|files| files["rows"][3]["state"] == "ready");
    owner.cancel_cli_batch_fixture();
    let batch = wait(&|files| files["settled"] == true);
    assert!(!batch.to_string().contains("private-batch-input"));
    assert_eq!(batch["files"]["rows"][0]["state"], "failed");
    let row = &batch["files"]["rows"][0]["status"];
    let operation = row["operation"].as_str().unwrap();
    let generation = row["generation"].as_u64().unwrap().to_string();
    let refused = fixture.call(
        &[
            "gui-jobs",
            "file-retry",
            instance,
            operation,
            &generation,
            "--confirm",
        ],
        7,
    );
    assert_eq!(refused["data"]["next"], "app open files");
    assert_eq!(read(), batch);
    let files = &batch["files"];
    let revision = files["revision"].as_str().unwrap();
    let foreign = "ba043fc0-7c13-4d62-a98c-0a9dfb607be9";
    assert_eq!(
        retry_batch(foreign, id, revision, true, 1)["error"]["code"],
        "instance_mismatch"
    );
    assert_eq!(
        retry_batch(instance, foreign, revision, true, 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(
        retry_batch(instance, id, foreign, true, 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(
        retry_batch(instance, id, revision, false, 5)["error"]["code"],
        "confirmation_required"
    );
    assert_eq!(files["rows"][4]["state"], "cancelled");
    assert_eq!(files["rows"][1]["retry_possible"], true);
    assert_eq!(files["rows"][2]["retry_possible"], true);
    assert_eq!(files["rows"][0]["retry_possible"], false);

    let mut local_entry = None;
    owner.with_controller(|c| local_entry = c.catalog.entries.pop());
    assert_eq!(
        retry_batch(instance, id, revision, true, 1)["error"]["code"],
        "source_changed"
    );
    owner.with_controller(|c| c.catalog.entries.push(local_entry.take().unwrap()));

    // Moving only the parent preserves the failed row's original open file and identity.
    fs::rename(&original_directory, &hidden_directory).unwrap();
    let reduced = read();
    let reduced_files = &reduced["files"];
    assert_eq!(reduced_files["rows"][1]["retry_possible"], true);
    assert_eq!(reduced_files["rows"][2]["retry_possible"], false);
    let reduced_revision = reduced_files["revision"].as_str().unwrap();
    let preview = retry_batch(instance, id, reduced_revision, false, 5);
    assert_eq!(preview["error"]["code"], "confirmation_required");
    assert_eq!(&preview["data"]["files"], reduced_files);

    fs::rename(&hidden_directory, &original_directory).unwrap();
    // No second read before confirming. The handler must detect the expansion itself.
    let refusal = retry_batch(instance, id, reduced_revision, true, 6);
    assert_eq!(refusal["error"]["code"], "not_found");
    let expanded = read();
    assert_eq!(expanded["files"], refusal["data"]["files"]);
    assert_eq!(expanded["files"]["rows"][2]["retry_possible"], true);
    let expanded_revision = expanded["files"]["revision"].as_str().unwrap();
    assert_ne!(expanded_revision, reduced_revision);
    assert_ne!(expanded_revision, revision);
    assert_eq!(
        expanded["files"]["rows"][1]["status"],
        files["rows"][1]["status"]
    );
    assert_eq!(
        expanded["files"]["rows"][2]["status"],
        files["rows"][2]["status"]
    );
    // A fresh listing by another CLI process cannot expand the first reader's confirmation.
    assert_eq!(
        retry_batch(instance, id, reduced_revision, true, 6)["error"]["code"],
        "not_found"
    );

    fs::rename(&replaced_file, root.join("previous.wav")).unwrap();
    fs::write(&replaced_file, &failing_audio).unwrap();
    let shrunk = retry_batch(instance, id, expanded_revision, true, 6);
    assert_eq!(shrunk["error"]["code"], "not_found");
    let shrunk_files = &shrunk["data"]["files"];
    assert_eq!(shrunk_files["rows"][2]["retry_possible"], false);
    let revision = shrunk_files["revision"].as_str().unwrap();
    assert_ne!(
        revision, reduced_revision,
        "a later preview of the same rows is a new revision"
    );
    assert_eq!(&read()["files"], shrunk_files);
    owner.complete_cli_file_fixture();
    let accepted = retry_batch(instance, id, revision, true, 0);
    assert_eq!(accepted["data"]["retry_of_revision"], revision);
    assert_eq!(accepted["data"]["retried_rows"], json!([1]));
    let settled = wait(&|files| files["settled"] == true);
    let retried = &settled["files"];
    assert_eq!(retried["rows"][1]["state"], "ready");
    assert_ne!(retried["revision"], revision);
    assert_ne!(
        retried["rows"][1]["status"]["operation"],
        files["rows"][1]["status"]["operation"]
    );
    assert_eq!(retried["rows"][0], files["rows"][0]);
    assert_eq!(retried["rows"][2]["status"], files["rows"][2]["status"]);
    assert_eq!(
        &retried["rows"].as_array().unwrap()[3..],
        &files["rows"].as_array().unwrap()[3..]
    );
    assert_eq!(
        retry_batch(instance, id, revision, true, 6)["error"]["code"],
        "not_found"
    );
    let revision = retried["revision"].as_str().unwrap();
    assert_eq!(
        retry_batch(instance, id, revision, true, 7)["error"]["code"],
        "unsupported"
    );
    let row = &retried["rows"][1]["status"];
    let operation = row["operation"].as_str().unwrap();
    assert_eq!(
        fixture.call(&["file", "result", operation], 6)["error"]["code"],
        "not_found"
    );
    assert_eq!(fs::read(&retry_file).unwrap(), failing_audio);
    println!(
        "PASS GUI file receipt isolation, confirmed single and failed-only batch retry, original input/configuration and untouched rows"
    );
}
