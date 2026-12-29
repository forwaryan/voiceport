use super::*;
use crate::{
    controller::Controller,
    local_models::{CHATGPT, Model, ModelKind},
    plugins::{Source, Store},
};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs,
    os::unix::ffi::OsStrExt,
    time::{Duration, Instant},
};

#[cfg(target_arch = "aarch64")]
#[test]
#[ignore = "requires both Orca originals and the 36-second synthetic English boundary fixture"]
fn gguf_originals_long_queue_matches_file_including_tail() {
    use crate::local_audio::{MAX_PACKET_FRAMES, Packet, RATE, channel};
    let path = std::path::PathBuf::from(std::env::var_os("VOICEPORT_TEST_GGUF_LONG_WAV").unwrap());
    let mut samples = Vec::new();
    crate::audio::read_pcm(&path, |packet| {
        assert_eq!((packet.rate, packet.channels), (RATE as f64, 1));
        samples.extend(packet.samples);
        Ok(())
    })
    .unwrap();
    assert!((31 * RATE..=40 * RATE).contains(&samples.len()));
    let cancel = CancellationToken::new();
    let catalog = Catalog::system_models(CHATGPT, None);
    for d in crate::model_library::GGUF_MODELS {
        let SessionSource::Local(model) = catalog.snapshot(d.id).unwrap() else {
            panic!("local model required")
        };
        let (input, incoming) = channel();
        // Repack the 4096-frame file buffers to fit the entire fixture in the 128-packet queue.
        for chunk in samples.chunks(MAX_PACKET_FRAMES) {
            input
                .send(Packet {
                    rate: RATE as f64,
                    channels: 1,
                    samples: chunk.to_vec(),
                })
                .unwrap();
        }
        input.finish();
        let queued = crate::local_runtime::transcribe_live(&model, "en", incoming, &cancel, |_| {
            panic!("unexpected partial")
        })
        .unwrap();
        let file =
            crate::local_runtime::transcribe_file_classified(&model, "en", &path, &cancel, false)
                .unwrap();
        println!("{} long queue: {queued}\nfile: {}", d.id, file.text);
        assert_eq!(queued, file.text);
        let lower = queued.to_ascii_lowercase();
        let markers: Vec<_> = lower
            .split(|ch: char| !ch.is_alphabetic())
            .filter(|word| matches!(*word, "london" | "fox" | "train" | "dreams"))
            .collect();
        assert_eq!(markers, ["london", "fox", "train", "dreams"]);
    }
}

#[cfg(target_arch = "aarch64")]
#[test]
#[ignore = "requires both original Orca GGUF files and a synthetic English test WAV"]
fn gguf_originals_decode_queued_audio_and_app_file() {
    let wav = std::path::PathBuf::from(std::env::var_os("VOICEPORT_TEST_GGUF_WAV").unwrap());
    let root = crate::local_models::orca_model_root().unwrap();
    let cancel = CancellationToken::new();
    for d in crate::model_library::GGUF_MODELS {
        let catalog = Catalog::system_models(d.id, None);
        let SessionSource::Local(model) = catalog.snapshot(d.id).unwrap() else {
            panic!("local model required")
        };
        assert_eq!(model.encoder, root.join(d.directory).join(d.assets[0].name));
        assert!(!model.managed && !model.supports_subtitles());
        let plan = Plan::resolve(&catalog, d.id, "en").unwrap();
        assert_eq!(plan.target.destination, Destination::OnDevice);
        let file = Work {
            plan,
            cancel: cancel.clone(),
            custody: Custody::default(),
        }
        .execute(&mut Stage::Preparing, || Input::open(&wav), run_source)
        .unwrap();
        assert!(file.text.to_lowercase().contains("quick brown fox"));
        assert!(file.text.to_lowercase().contains("lazy dog"));
        let (prepared, assets) = crate::local_runtime::stage_app_model(&model, "en")
            .map_err(|e| e.message)
            .unwrap();
        assert_eq!(model, prepared);
        assets.verify().unwrap();
        let (input, incoming) = crate::local_audio::channel();
        crate::audio::read_pcm(&wav, |packet| input.send(packet)).unwrap();
        input.finish();
        let text =
            crate::local_runtime::transcribe_live(&prepared, "en", incoming, &cancel, |_| {
                panic!("unexpected partial")
            })
            .unwrap();
        assert_eq!(file.text, text);
        println!(
            "{} {}/{} app file = queued: {text}",
            d.id, d.directory, d.assets[0].name
        );
    }
}

impl Jobs {
    pub(crate) fn simulate_gguf_open_failure(&mut self) {
        self.use_test_transcriber(|plan, _, _, _| {
            let SessionSource::Local(model) = &plan.source else {
                panic!("expected local model")
            };
            let reason = crate::local_runtime::gguf::fixture::fail_open(model);
            Err(local_batch_error(
                crate::local_runtime::FileError::Unavailable(reason),
            ))
        });
    }
}

fn wav(directory: &Path) -> std::path::PathBuf {
    let path = directory.join("selected.wav");
    fs::write(&path, crate::plugin_runtime::sample()).unwrap();
    path
}

#[cfg(target_arch = "aarch64")]
#[test]
fn gguf_removed_after_selection_fails_single_batch_and_app_without_text() {
    use crate::local_runtime::{FileError, transcribe_file_classified};
    let folder = tempfile::tempdir().unwrap();
    let selected = wav(folder.path());
    let entry = crate::local_runtime::gguf::removed_entry();
    let plan = Plan {
        target: Target {
            source: entry.id,
            source_name: entry.title,
            language: "en".into(),
            destination: Destination::OnDevice,
        },
        source: entry.source.unwrap(),
    };
    let SessionSource::Local(model) = &plan.source else {
        panic!("local model required")
    };
    let cancel = CancellationToken::new();
    let single = transcribe_local_input(&selected, &cancel, |audio| {
        transcribe_file_classified(model, "en", audio, &cancel, false).map_err(local_file_error)
    });
    let error = single.unwrap_err();
    assert_eq!(error.code, "source_unavailable");
    assert!(error.message.contains("Orca GGUF") && !error.message.contains("安装"));
    let paths = [selected.clone(), selected.clone()];
    let batch = transcribe_selected_batch(
        &paths,
        model.clone(),
        "en",
        &cancel,
        &AtomicBool::new(false),
        false,
    );
    assert_eq!(batch.as_ref().unwrap_err(), &error);
    let response = local_response(batch, &cancel).unwrap_err();
    assert!(response.data.is_null());
    assert_eq!(response.error.unwrap().code, error.code);
    let work = || Work {
        plan: plan.clone(),
        cancel: cancel.clone(),
        custody: Custody::default(),
    };
    for run in [run_source as Transcriber, run_local_batch_source] {
        assert_eq!(
            work()
                .execute(&mut Stage::Preparing, || Input::open(&selected), run)
                .unwrap_err(),
            error
        );
    }
    for message in ["decode failed", "GGUF transcript truncated"] {
        assert_eq!(
            local_file_error(FileError::Failed(message.into())),
            TRANSCRIPTION
        );
        assert_eq!(
            local_batch_error(FileError::Failed(message.into())),
            TRANSCRIPTION
        );
    }
    let result = work().execute(
        &mut Stage::Preparing,
        || Input::open(&selected),
        |_, _, token, _| {
            token.cancel();
            Err(error.clone())
        },
    );
    assert_eq!(result, Err(CANCELLED));
    let response = local_response::<FileTranscript>(Err(error), &cancel).unwrap_err();
    assert!(response.data.is_null());
    assert_eq!(response.error.unwrap().code, "cancelled");
}

fn http_catalog(endpoint: &str) -> Catalog {
    let store = Store::default();
    let plugin = store.plugin(crate::plugins::HTTP).unwrap();
    let source = Source {
        id: "remote-source".into(),
        name: "Synthetic HTTP".into(),
        enabled: true,
        plugin_id: plugin.id,
        plugin_version: plugin.version,
        config: BTreeMap::from([
            ("endpoint".into(), endpoint.into()),
            ("model".into(), "synthetic".into()),
        ]),
        credential_refs: BTreeMap::new(),
    };
    let session = crate::plugin_runtime::Snapshot::configured(&store, &source).unwrap();
    let mut catalog = Catalog::pending(CHATGPT);
    catalog.entries.push(crate::local_models::Entry {
        id: source.id,
        title: source.name,
        detail: String::new(),
        source: Ok(SessionSource::Plugin(Box::new(session))),
    });
    catalog
}

fn wait(jobs: &mut Jobs) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while jobs.busy() {
        jobs.poll();
        assert!(Instant::now() < deadline, "job did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn unexpected(
    _: &Plan,
    _: &Path,
    _: &CancellationToken,
    _: &Custody,
) -> Result<FileTranscript, Error> {
    panic!("adapter dispatcher must remain unreachable");
}

#[cfg(target_arch = "aarch64")]
#[test]
fn standalone_file_fixture_validates_then_disposes_its_snapshot_on_success_and_cancel() {
    let folder = tempfile::tempdir().unwrap();
    let selected = wav(folder.path());
    let mut staged = None;
    let cancel = CancellationToken::new();
    let text = transcribe_local_input(&selected, &cancel, |audio| {
        assert_ne!(audio, selected);
        assert_eq!(fs::read(audio).unwrap(), crate::plugin_runtime::sample());
        staged = Some(audio.to_owned());
        Ok(FileTranscript::plain(" fixture transcript \n"))
    });
    assert_eq!(text.unwrap().text, "fixture transcript");
    assert!(!staged.take().unwrap().exists());
    let result = transcribe_local_input(&selected, &cancel, |audio| {
        staged = Some(audio.to_owned());
        cancel.cancel();
        Err(TRANSCRIPTION)
    });
    assert_eq!(result, Err(CANCELLED));
    assert!(!staged.unwrap().exists());
    assert!(selected.is_file());
}

#[cfg(target_arch = "aarch64")]
#[test]
fn standalone_file_fixture_rejects_missing_and_malformed_audio_before_recognition() {
    let folder = tempfile::tempdir().unwrap();
    let selected = folder.path().join("input.wav");
    let cancel = CancellationToken::new();
    let unexpected = |_: &Path| panic!("invalid audio must not reach recognition");
    assert_eq!(
        transcribe_local_input(&selected, &cancel, unexpected),
        Err(INVALID_FILE)
    );
    fs::write(&selected, b"RIFF\x10\0\0\0WAVEbroken").unwrap();
    assert_eq!(
        transcribe_local_input(&selected, &cancel, unexpected),
        Err(INVALID_AUDIO)
    );
    cancel.cancel();
    assert_eq!(
        transcribe_local_input(&selected, &cancel, unexpected),
        Err(CANCELLED)
    );
}

#[cfg(target_arch = "aarch64")]
#[test]
fn standalone_file_validates_the_second_channel_in_the_last_pcm_buffer() {
    let folder = tempfile::tempdir().unwrap();
    let selected = folder.path().join("float.wav");
    let frames = 4097_u32;
    let rate = 16_000_u32;
    let data_bytes = frames * 2 * 4;
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x12\0\0\0\x03\0\x02\0".to_vec();
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * 8).to_le_bytes());
    bytes.extend(b"\x08\0\x20\0\0\0fact\x04\0\0\0");
    bytes.extend(frames.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_bytes.to_le_bytes());
    let size = bytes.len() as u32 + data_bytes;
    bytes[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    bytes.resize(size as usize, 0);
    fs::write(&selected, &bytes).unwrap();
    let cancel = CancellationToken::new();
    assert_eq!(
        transcribe_local_input(&selected, &cancel, |_| Ok(FileTranscript::plain("fixture"))),
        Ok(FileTranscript::plain("fixture"))
    );

    bytes[size as usize - 4..].copy_from_slice(&f32::NAN.to_le_bytes());
    fs::write(&selected, bytes).unwrap();
    assert_eq!(
        transcribe_local_input(&selected, &cancel, |_| panic!(
            "non-finite audio reached recognition"
        )),
        Err(INVALID_AUDIO)
    );
}

#[cfg(target_arch = "aarch64")]
#[test]
fn standalone_batch_keeps_order_and_continues_after_a_bad_file() {
    let folder = tempfile::tempdir().unwrap();
    let first = wav(folder.path());
    let bad = folder.path().join("bad.wav");
    fs::write(&bad, b"RIFF\x10\0\0\0WAVEbroken").unwrap();
    let second = folder.path().join("next.wav");
    let original = crate::plugin_runtime::sample();
    let mut distinct = original.clone();
    *distinct.last_mut().unwrap() = 1;
    fs::write(&second, &distinct).unwrap();

    let mut snapshots: Vec<std::path::PathBuf> = Vec::new();
    let results = transcribe_local_batch_inputs(
        &[first.clone(), bad, second, first],
        &CancellationToken::new(),
        &AtomicBool::new(false),
        |audio| {
            assert!(snapshots.iter().all(|path| !path.exists()));
            snapshots.push(audio.to_owned());
            match fs::read(audio).unwrap() {
                bytes if bytes == original => Ok(FileTranscript::plain(" first \n")),
                bytes if bytes == distinct => Ok(FileTranscript::plain("next")),
                _ => panic!("invalid audio reached recognition"),
            }
        },
    );
    assert_eq!(
        results,
        Ok(vec![
            Ok(FileTranscript::plain("first")),
            Err(INVALID_AUDIO),
            Ok(FileTranscript::plain("next")),
            Ok(FileTranscript::plain("first"))
        ])
    );
    assert_eq!(snapshots.len(), 3);
    assert!(snapshots.iter().all(|path| !path.exists()));
}

#[cfg(target_arch = "aarch64")]
#[test]
fn standalone_batch_cancellation_cleans_the_current_file_and_stops() {
    let folder = tempfile::tempdir().unwrap();
    let first = wav(folder.path());
    let next = folder.path().join("next.wav");
    fs::copy(&first, &next).unwrap();
    let paths = [first, next];
    for delayed in [false, true] {
        let cancel = CancellationToken::new();
        let interrupted = AtomicBool::new(false);
        let mut snapshot = None;
        let result = transcribe_local_batch_inputs(&paths, &cancel, &interrupted, |audio| {
            assert!(
                snapshot.is_none(),
                "next file reached recognition after cancellation"
            );
            snapshot = Some(audio.to_owned());
            if delayed {
                interrupted.store(true, Ordering::SeqCst);
            } else {
                cancel.cancel();
            }
            Err(TRANSCRIPTION)
        });
        assert_eq!(result, Err(CANCELLED), "delayed receive: {delayed}");
        assert!(!snapshot.unwrap().exists());
    }
}

#[test]
fn same_origin_file_consent_names_and_dispatches_only_the_selected_source() {
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut c = Controller::new();
    c.catalog = http_catalog("https://example.invalid/first?key=synthetic");
    let mut other = c.catalog.entries[1].clone();
    other.id = "other".into();
    let Ok(SessionSource::Plugin(plugin)) = &mut other.source else {
        unreachable!();
    };
    plugin.source.id = other.id.clone();
    plugin.source.config.insert(
        "endpoint".into(),
        "https://example.invalid/second?key=synthetic".into(),
    );
    c.catalog.entries.push(other);
    c.file_jobs.use_test_transcriber(|plan, _, _, _| {
        let SessionSource::Plugin(plugin) = &plan.source else {
            unreachable!();
        };
        Ok(FileTranscript::plain(plugin.source.id.clone()))
    });
    for id in ["remote-source", "other"] {
        let plan = Plan::resolve(&c.catalog, id, "en").unwrap();
        assert_eq!(plan.target.source_name, "Synthetic HTTP");
        assert_eq!(
            plan.target.confirmation_detail(),
            format!("来源标识：{id}\n音频去向：https://example.invalid · English")
        );
        let before = c.file_jobs.generation;
        let input = Input::open(&path).unwrap();
        let rejected = c
            .start_prepared_file(input.clone(), plan.clone(), false)
            .unwrap_err();
        assert_eq!(rejected.code, "confirmation_required");
        assert_eq!(c.file_jobs.generation, before);
        let status = c.start_prepared_file(input, plan, true).unwrap();
        wait(&mut c.file_jobs);
        assert_eq!(c.file_jobs.result(&status.operation).unwrap().1, Some(id));
        assert_eq!(c.file_jobs.generation, before + 1);
    }
}

#[test]
fn missing_source_confirmation_target_and_config_change_do_not_dispatch() {
    let folder = tempfile::tempdir().unwrap();
    let input = wav(folder.path());
    let mut c = Controller::new();
    c.file_jobs.use_test_transcriber(unexpected);
    c.catalog = http_catalog("https://example.invalid/api/audio?synthetic-secret=1");
    assert_eq!(
        Plan::resolve(&c.catalog, "missing", "en").err(),
        Some(UNAVAILABLE)
    );
    let mut nonbatch = c.catalog.entries[1].source.clone().unwrap();
    if let SessionSource::Plugin(session) = &mut nonbatch {
        session.manifest.capabilities.batch = false;
    }
    c.catalog.entries.push(crate::local_models::Entry {
        id: "streaming-only".into(),
        title: "Streaming Only".into(),
        detail: String::new(),
        source: Ok(nonbatch),
    });
    assert_eq!(
        Plan::resolve(&c.catalog, "streaming-only", "en")
            .err()
            .unwrap()
            .code,
        "unsupported_source"
    );
    assert!(
        !sources(&c.catalog, "en")
            .iter()
            .any(|target| target.source == "streaming-only")
    );
    let plan = Plan::resolve(&c.catalog, "remote-source", "auto").unwrap();
    let response = c
        .start_prepared_file(Input::open(&input).unwrap(), plan, false)
        .unwrap_err();
    assert_eq!(response.code, "confirmation_required");
    let encoded = serde_json::to_value(&response).unwrap();
    assert_eq!(encoded["target"]["source"], "remote-source");
    assert_eq!(encoded["target"]["language"], "");
    assert_eq!(encoded["target"]["destination"]["kind"], "http");
    assert_eq!(
        encoded["target"]["destination"]["origin"],
        "https://example.invalid"
    );
    assert!(!encoded.to_string().contains("synthetic-secret"));
    assert_eq!(c.file_jobs.generation, 0);
    assert!(!c.file_jobs.busy());
    let plan = Plan::resolve(&c.catalog, "remote-source", "en").unwrap();
    c.catalog = http_catalog("https://example.invalid/different-private-path");
    assert_eq!(
        c.start_prepared_file(Input::open(&input).unwrap(), plan, true)
            .unwrap_err()
            .code,
        "source_changed"
    );
    assert_eq!(c.file_jobs.generation, 0);
    assert_eq!(c.source_id, CHATGPT);
    assert_eq!(fs::read(input).unwrap(), crate::plugin_runtime::sample());
}

#[test]
fn validates_file_type_size_codec_duration_and_source_mutation_before_adapter() {
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let dir = folder.path().join("directory.wav");
    let link = folder.path().join("link.wav");
    let fifo = folder.path().join("stream.wav");
    fs::create_dir(&dir).unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let fifo_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);
    for rejected in [
        dir.as_path(),
        link.as_path(),
        fifo.as_path(),
        Path::new("selected.wav"),
    ] {
        assert_eq!(Input::open(rejected).err(), Some(INVALID_FILE));
    }
    assert_eq!(
        Input::open(&folder.path().join("audio.ogg")).err(),
        Some(INVALID_AUDIO)
    );
    let sparse = folder.path().join("oversized.wav");
    File::create(&sparse)
        .unwrap()
        .set_len(MAXIMUM_AUDIO_BYTES + 1)
        .unwrap();
    assert_eq!(Input::open(&sparse).err(), Some(TOO_LARGE));
    let pending = Input::open(&path).unwrap();
    let invalid = b"Not a WAV file!";
    fs::write(&path, invalid).unwrap();
    let mut jobs = Jobs::default();
    jobs.use_test_transcriber(unexpected);
    let start = |jobs: &mut Jobs, input: Input| {
        jobs.start(
            input,
            Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap(),
            true,
        )
        .unwrap()
    };
    let changed = start(&mut jobs, pending);
    wait(&mut jobs);
    assert_eq!(
        jobs.status(&changed.operation).unwrap().error,
        Some(CHANGED)
    );
    let mislabeled = start(&mut jobs, Input::open(&path).unwrap());
    wait(&mut jobs);
    assert_eq!(
        jobs.status(&mislabeled.operation).unwrap().error,
        Some(INVALID_AUDIO)
    );
    assert_eq!(fs::read(&path).unwrap(), invalid);
    let header_only = b"RIFF\xff\xff\xff\x7fWAVEgarbage";
    fs::write(&path, header_only).unwrap();
    let bad_codec = start(&mut jobs, Input::open(&path).unwrap());
    wait(&mut jobs);
    assert_eq!(
        jobs.status(&bad_codec.operation).unwrap().error,
        Some(INVALID_AUDIO)
    );
    assert_eq!(fs::read(&path).unwrap(), header_only);
    let mut too_long = crate::plugin_runtime::sample();
    let audio_bytes = (181 * 16_000 * 2) as u32;
    too_long.resize(44 + audio_bytes as usize, 0);
    too_long[4..8].copy_from_slice(&(36 + audio_bytes).to_le_bytes());
    too_long[40..44].copy_from_slice(&audio_bytes.to_le_bytes());
    fs::write(&path, &too_long).unwrap();
    let long = start(&mut jobs, Input::open(&path).unwrap());
    wait(&mut jobs);
    assert_eq!(
        jobs.status(&long.operation).unwrap().error,
        Some(INVALID_AUDIO)
    );
    assert_eq!(fs::read(&path).unwrap(), too_long);
}

#[test]
fn live_and_file_are_exclusive_cancellation_discards_late_result_and_ids_do_not_alias() {
    use std::sync::{Mutex, OnceLock};
    type Channels = (mpsc::Sender<()>, mpsc::Receiver<()>);
    static GATE: OnceLock<Mutex<Option<Channels>>> = OnceLock::new();
    fn slow(
        _: &Plan,
        _: &Path,
        cancel: &CancellationToken,
        _: &Custody,
    ) -> Result<FileTranscript, Error> {
        let (entered, released) = GATE.get().unwrap().lock().unwrap().take().unwrap();
        entered.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(cancel.is_cancelled());
        // A decoder that doesn't honor the cancellation still returns a late result.
        Ok(FileTranscript::plain("stale late completion"))
    }
    fn success(
        _: &Plan,
        _: &Path,
        _: &CancellationToken,
        _: &Custody,
    ) -> Result<FileTranscript, Error> {
        Ok(FileTranscript::plain("fresh result"))
    }
    let (entered, wait_for_entry) = mpsc::channel();
    let (release_worker, released) = mpsc::channel();
    GATE.get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .replace((entered, released));
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut c = Controller::new();
    c.file_jobs.use_test_transcriber(slow);
    let start = |c: &mut Controller| {
        let plan = Plan::resolve(&c.catalog, CHATGPT, "en").unwrap();
        c.start_prepared_file(Input::open(&path).unwrap(), plan, true)
    };
    c.state.phase = crate::lifecycle::Phase::Recording;
    assert_eq!(start(&mut c).unwrap_err(), BUSY);
    c.state.phase = crate::lifecycle::Phase::Idle;
    let first = start(&mut c).unwrap();
    wait_for_entry.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(c.busy());
    assert!(
        c.start_pinned_with_permissions(SessionSource::ChatGpt, "en".into(), true, || panic!(
            "capture must not be attempted"
        ))
        .is_none()
    );
    assert_eq!(start(&mut c).unwrap_err(), BUSY);
    assert_eq!(
        c.file_jobs.cancel("no-other-operation").unwrap_err(),
        MISSING
    );
    assert_eq!(
        c.file_jobs.cancel(&first.operation).unwrap().state,
        State::Cancelling
    );
    assert_eq!(
        c.file_jobs.cancel(&first.operation).unwrap().state,
        State::Cancelling
    );
    assert_eq!(c.file_jobs.result(&first.operation).unwrap().1, None);
    assert_eq!(start(&mut c).unwrap_err(), BUSY);
    release_worker.send(()).unwrap();
    wait(&mut c.file_jobs);
    assert_eq!(
        c.file_jobs.status(&first.operation).unwrap().state,
        State::Cancelled
    );
    assert_eq!(c.file_jobs.result(&first.operation).unwrap().1, None);
    c.file_jobs.use_test_transcriber(success);
    let second = start(&mut c).unwrap();
    assert_ne!(first.operation, second.operation);
    assert_eq!(first.generation + 1, second.generation);
    assert_eq!(
        c.file_jobs.cancel(&first.operation).unwrap().state,
        State::Cancelled
    );
    wait(&mut c.file_jobs);
    assert_eq!(
        c.file_jobs.result(&second.operation).unwrap().1,
        Some("fresh result")
    );
    assert_eq!(c.file_jobs.result(&first.operation).unwrap().1, None);
    c.file_jobs.keep_for_page(&second.operation);
    for _ in 0..=RECEIPTS {
        start(&mut c).unwrap();
        wait(&mut c.file_jobs);
    }
    assert_eq!(c.file_jobs.completed.len(), RECEIPTS);
    assert_eq!(c.file_jobs.status(&first.operation).unwrap_err(), MISSING);
    assert_eq!(
        c.file_jobs.result(&second.operation).unwrap().1,
        Some("fresh result")
    );
    assert_eq!(c.state.generation(), 0);
    assert_eq!(c.input_method(), None);
}

#[test]
fn upload_wav_keeps_audio_but_strips_original_container_chunks() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source.wav");
    let marker = b"private-metadata";
    let mut original = crate::plugin_runtime::sample();
    original.extend_from_slice(b"JUNK");
    original.extend_from_slice(&(marker.len() as u32).to_le_bytes());
    original.extend_from_slice(marker);
    let riff_length = (original.len() - 8) as u32;
    original[4..8].copy_from_slice(&riff_length.to_le_bytes());
    fs::write(&path, &original).unwrap();
    let upload = stage_upload_wav(&path, &CancellationToken::new()).unwrap();
    let upload_bytes = fs::read(upload).unwrap();
    assert_eq!(upload_bytes, crate::plugin_runtime::sample());
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn local_language_capability_matches_the_real_model_and_has_no_upload_gate() {
    let mut catalog = Catalog::pending(CHATGPT);
    catalog.entries.push(crate::local_models::Entry {
        id: "local".into(),
        title: "Local".into(),
        detail: String::new(),
        source: Ok(SessionSource::Local(Model {
            managed: false,
            kind: ModelKind::ParakeetUnified,
            directory: "/synthetic".into(),
            runtime: "/synthetic".into(),
            encoder: "/synthetic".into(),
            decoder: "/synthetic".into(),
            joiner: None,
            tokens: "/synthetic".into(),
        })),
    });
    assert_eq!(
        Plan::resolve(&catalog, "local", "zh").err().unwrap().code,
        "unsupported_language"
    );
    assert!(
        !Plan::resolve(&catalog, "local", "en")
            .unwrap()
            .target
            .destination
            .requires_confirmation()
    );
}

#[test]
fn file_status_tracks_late_export_write_failure_only_for_the_matching_job() {
    use std::os::unix::fs::PermissionsExt;

    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let journal =
        operations::Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
    let path = wav(root);
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    jobs.use_test_transcriber(|_, _, _, _| Ok(FileTranscript::plain("PRIVATE transcript")));
    let start = |jobs: &mut Jobs| {
        let plan = Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap();
        let job = jobs.start(Input::open(&path).unwrap(), plan, true).unwrap();
        let (status, trace) = jobs.status_with_trace(&job.operation).unwrap();
        assert_eq!(status.trace_id, trace.id());
        assert!(!trace.write_failed());
        wait(jobs);
        job.operation
    };
    let first = start(&mut jobs);
    let second = start(&mut jobs);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(journal.lock_path())
        .unwrap();
    lock.try_lock().unwrap();
    jobs.export(&first, &root.join("result.txt"), ExportFormat::Text)
        .unwrap();
    drop(lock);
    let (status, trace) = jobs.status_with_trace(&first).unwrap();
    assert_eq!(status.state, State::Ready);
    assert_eq!(status.trace_id, trace.id());
    assert!(trace.write_failed());
    let report = journal.query(trace.id()).unwrap();
    assert!(
        !report
            .events
            .iter()
            .any(|row| matches!(row.event, operations::Event::Export { .. }))
    );
    let (status, trace) = jobs.status_with_trace(&second).unwrap();
    assert_eq!(status.trace_id, trace.id());
    assert!(!trace.write_failed());
}

#[test]
fn operations_trace_records_file_failure_ready_export_without_text() {
    use std::os::unix::fs::PermissionsExt;
    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = scope.path().join("control.sock");
    let journal = operations::Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    let start = |jobs: &mut Jobs| {
        let plan = Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap();
        jobs.start(Input::open(&path).unwrap(), plan, true).unwrap()
    };
    jobs.use_test_transcriber(|_, _, _, _| Ok(FileTranscript::plain("PRIVATE transcript")));
    let first = start(&mut jobs);
    wait(&mut jobs);
    let status = jobs.status(&first.operation).unwrap();
    assert_eq!(status.state, State::Ready);
    assert_eq!(status.trace_id, first.trace_id);
    jobs.export(
        &first.operation,
        &folder.path().join("private-name.txt"),
        ExportFormat::Text,
    )
    .unwrap();
    let report = journal.query(first.trace_id).unwrap();
    assert!(matches!(
        report.events[0].event,
        operations::Event::Started {
            route: Some(operations::Route::ChatGpt),
            count: Some(1),
            ..
        }
    ));
    for stage in [operations::Stage::Preparing, operations::Stage::Working] {
        assert!(report.events.iter().any(
            |row| matches!(row.event, operations::Event::Stage { stage: found, .. } if found == stage)
        ));
    }
    assert!(report.events.iter().any(|row| matches!(
        row.event,
        operations::Event::Finished {
            outcome: operations::Outcome::Completed,
            stage: Some(operations::Stage::Ready),
            reason: None,
            ..
        }
    )));
    assert!(report.events.iter().any(|row| matches!(
        row.event,
        operations::Event::Export {
            batch: false,
            outcome: operations::Outcome::Completed,
            reason: None,
        }
    )));

    jobs.use_test_transcriber(|_, _, _, _| Err(Error::new("invalid_audio", "PRIVATE detail")));
    let second = start(&mut jobs);
    wait(&mut jobs);
    assert_eq!(jobs.status(&second.operation).unwrap().state, State::Failed);
    let report = journal.query(second.trace_id).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: operations::Outcome::Failed,
            stage: Some(Stage::Transcribing),
            reason: Some(operations::Reason::InvalidAudio),
            ..
        }
    ));

    // Same reason, but the adapter must never run for a malformed header.
    fs::write(&path, b"PRIVATE invalid header").unwrap();
    jobs.use_test_transcriber(unexpected);
    let bad_header = start(&mut jobs);
    wait(&mut jobs);
    let report = journal.query(bad_header.trace_id).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: operations::Outcome::Failed,
            stage: Some(Stage::Preparing),
            reason: Some(operations::Reason::InvalidAudio),
            ..
        }
    ));
    fs::write(&path, b"RIFF\x04\x00\x00\x00WAVE").unwrap();
    let bad_pcm = start(&mut jobs);
    wait(&mut jobs);
    let report = journal.query(bad_pcm.trace_id).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: operations::Outcome::Failed,
            stage: Some(Stage::CheckingInput),
            reason: Some(operations::Reason::InvalidAudio),
            ..
        }
    ));

    let saved = fs::read_to_string(journal.current_path()).unwrap();
    for private in ["PRIVATE", "selected.wav", "private-name.txt"] {
        assert!(!saved.contains(private), "leaked {private}");
    }
    assert!(saved.contains("\"route\":\"chatgpt\""));
}

#[test]
fn file_trace_keeps_plugin_failure_evidence_without_changing_the_error_reply() {
    use crate::plugin_process::Failure;
    use std::os::unix::fs::PermissionsExt;
    use voiceport_control::trace::TranscriptionSource;
    use voiceport_core::RequestFailure;

    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let journal =
        operations::Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
    let path = wav(root);
    let catalog = http_catalog("http://127.0.0.1:1/private");
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    fn plugin_error(request: RequestFailure) -> Error {
        let mut failure = Failure::request(TranscriptionSource::HttpPlugin, request);
        failure.message = "PRIVATE adapter detail".into();
        Error::from_plugin(failure)
    }
    let cases: [(Transcriber, serde_json::Value); 2] = [
        (
            |_, _, _, _| {
                Err(plugin_error(RequestFailure::Connect(
                    voiceport_core::Error::Network,
                )))
            },
            serde_json::json!({"source":"http_plugin","stage":"connect","reason":"connection"}),
        ),
        (
            |_, _, _, _| {
                Err(plugin_error(RequestFailure::Response(
                    voiceport_core::Error::Service(503),
                )))
            },
            serde_json::json!({"source":"http_plugin","stage":"response","reason":"http","http_status":503}),
        ),
    ];
    for (transcriber, expected) in cases {
        jobs.use_test_transcriber(transcriber);
        let plan = Plan::resolve(&catalog, "remote-source", "").unwrap();
        let started = jobs.start(Input::open(&path).unwrap(), plan, true).unwrap();
        wait(&mut jobs);
        let status = jobs.status(&started.operation).unwrap();
        assert_eq!(status.state, State::Failed);
        assert_eq!(
            serde_json::to_value(&status.error).unwrap(),
            serde_json::to_value(TRANSCRIPTION).unwrap()
        );
        let report = journal.query(started.trace_id).unwrap();
        assert_eq!(report.events.len(), 4);
        let event = serde_json::to_value(report.events.last().unwrap().event).unwrap();
        assert_eq!(event["event"], "finished");
        assert_eq!(event["reason"], "transcription_error");
        assert_eq!(event["failure"], expected);
    }
    let saved = fs::read_to_string(journal.current_path()).unwrap();
    for private in [
        "PRIVATE",
        "127.0.0.1",
        "remote-source",
        "selected.wav",
        "Synthetic HTTP",
    ] {
        assert!(!saved.contains(private));
    }
}

fn panicking_transcriber(
    _: &Plan,
    _: &Path,
    _: &CancellationToken,
    _: &Custody,
) -> Result<FileTranscript, Error> {
    panic!("PRIVATE panic detail")
}

#[test]
fn operations_trace_marks_file_worker_panic_with_fixed_reason() {
    use std::os::unix::fs::PermissionsExt;
    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = scope.path().join("control.sock");
    let journal = operations::Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    jobs.use_test_transcriber(panicking_transcriber);
    let plan = Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap();
    let status = jobs.start(Input::open(&path).unwrap(), plan, true).unwrap();
    wait(&mut jobs);
    assert_eq!(jobs.status(&status.operation).unwrap().state, State::Failed);
    let report = journal.query(status.trace_id).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: Outcome::Failed,
            stage: Some(Stage::Transcribing),
            reason: Some(Reason::ThreadPanicked),
            ..
        }
    ));
    let saved = fs::read_to_string(journal.current_path()).unwrap();
    for private in ["PRIVATE", "selected.wav"] {
        assert!(!saved.contains(private), "leaked {private}");
    }
}

#[test]
fn operations_trace_shutdown_writes_one_cancelling_and_finished() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Mutex, OnceLock};
    type Channels = (mpsc::Sender<()>, mpsc::Receiver<()>);
    static SHUTDOWN_GATE: OnceLock<Mutex<Option<Channels>>> = OnceLock::new();
    fn blocked_for_shutdown(
        _: &Plan,
        _: &Path,
        cancel: &CancellationToken,
        _: &Custody,
    ) -> Result<FileTranscript, Error> {
        let (entered, released) = SHUTDOWN_GATE.get().unwrap().lock().unwrap().take().unwrap();
        entered.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(cancel.is_cancelled());
        Ok(FileTranscript::plain("PRIVATE late transcript"))
    }
    let (entered, wait_for_entry) = mpsc::channel();
    let (release_worker, released) = mpsc::channel();
    SHUTDOWN_GATE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .replace((entered, released));
    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = scope.path().join("control.sock");
    let journal = operations::Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    jobs.use_test_transcriber(blocked_for_shutdown);
    let plan = Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap();
    let status = jobs.start(Input::open(&path).unwrap(), plan, true).unwrap();
    wait_for_entry.recv_timeout(Duration::from_secs(5)).unwrap();
    jobs.cancel_for_shutdown();
    jobs.cancel_for_shutdown();
    assert_eq!(
        jobs.status(&status.operation).unwrap().state,
        State::Cancelling
    );
    let report = journal.query(status.trace_id).unwrap();
    assert_eq!(
        report
            .events
            .iter()
            .filter(|row| matches!(
                row.event,
                operations::Event::Stage {
                    stage: operations::Stage::Cancelling,
                    ..
                }
            ))
            .count(),
        1
    );
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: Outcome::Cancelled,
            reason: Some(Reason::Shutdown),
            ..
        }
    ));
    release_worker.send(()).unwrap();
    wait(&mut jobs);
    assert_eq!(
        jobs.status(&status.operation).unwrap().state,
        State::Cancelled
    );
    let report = journal.query(status.trace_id).unwrap();
    assert_eq!(
        report
            .events
            .iter()
            .filter(|row| matches!(row.event, operations::Event::Finished { .. }))
            .count(),
        1
    );
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: Outcome::Cancelled,
            reason: Some(Reason::Shutdown),
            ..
        }
    ));
    let saved = fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("PRIVATE"));
}

#[test]
fn operations_trace_repeat_shutdown_does_not_append_cleanup_after_finished() {
    use crate::plugin_process::cleanup_fixture::PendingChild;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Mutex, OnceLock};
    type Channels = (
        mpsc::Sender<()>,
        mpsc::Receiver<()>,
        mpsc::Sender<PendingChild>,
    );
    static SHUTDOWN_CLEANUP_GATE: OnceLock<Mutex<Option<Channels>>> = OnceLock::new();
    fn blocked_with_unresolved(
        _: &Plan,
        _: &Path,
        cancel: &CancellationToken,
        custody: &Custody,
    ) -> Result<FileTranscript, Error> {
        let (entered, released, children) = SHUTDOWN_CLEANUP_GATE
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .take()
            .unwrap();
        entered.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(cancel.is_cancelled());
        children
            .send(PendingChild::in_custody(custody.clone()))
            .unwrap();
        Ok(FileTranscript::plain("PRIVATE late transcript"))
    }
    let (entered, wait_for_entry) = mpsc::channel();
    let (release_worker, released) = mpsc::channel();
    let (children, unresolved_children) = mpsc::channel();
    SHUTDOWN_CLEANUP_GATE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .replace((entered, released, children));
    let scope = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = scope.path().join("control.sock");
    let journal = operations::Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
    let folder = tempfile::tempdir().unwrap();
    let path = wav(folder.path());
    let mut jobs = Jobs::default();
    jobs.bind_operations(journal.clone());
    jobs.use_test_transcriber(blocked_with_unresolved);
    let plan = Plan::resolve(&Catalog::pending(CHATGPT), CHATGPT, "").unwrap();
    let status = jobs.start(Input::open(&path).unwrap(), plan, true).unwrap();
    wait_for_entry.recv_timeout(Duration::from_secs(5)).unwrap();
    jobs.cancel_for_shutdown();
    release_worker.send(()).unwrap();
    let pending = unresolved_children
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        jobs.poll();
        if jobs.status(&status.operation).unwrap().error.as_ref() == Some(&CLEANUP) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unresolved cleanup was not observed"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    jobs.cancel_for_shutdown();
    let report = journal.query(status.trace_id).unwrap();
    assert!(
        report.events.iter().all(|row| !matches!(
            row.event,
            operations::Event::Stage {
                stage: operations::Stage::CleanupPending,
                ..
            }
        )),
        "finished trace must not gain a later cleanup stage"
    );
    assert!(matches!(
        report.events.last().unwrap().event,
        operations::Event::Finished {
            outcome: Outcome::Cancelled,
            reason: Some(Reason::Shutdown),
            ..
        }
    ));
    assert_eq!(
        report
            .events
            .iter()
            .filter(|row| matches!(row.event, operations::Event::Finished { .. }))
            .count(),
        1
    );
    let saved = fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("PRIVATE"));
    drop(pending);
}
