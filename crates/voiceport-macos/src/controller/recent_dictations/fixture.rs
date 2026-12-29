//! In-memory completion source and owned selection for the offscreen panel fixture.
use super::super::*;
use crate::delivery::model::{
    Failure as InputFailure, ReplacementFailure, Snapshot, Target, TextRange, byte_range,
};
use std::{cell::RefCell, rc::Rc};

pub(crate) fn open_private_history(controller: &mut Controller, sources: &std::path::Path) {
    controller.recent_dictations =
        super::RecentDictations::open(super::Store::for_sources(sources).unwrap());
}

pub(crate) struct SyntheticDictations {
    pub(crate) controller: Controller,
    completions: Sender<Completion>,
}

pub(crate) struct ReceiverState {
    pub(crate) snapshot: Snapshot,
    pub(crate) writes: usize,
    pub(crate) confirm: bool,
    pub(crate) failure: Option<InputFailure>,
}

pub(crate) struct SyntheticTarget(pub(crate) Rc<RefCell<ReceiverState>>);

/// A keyboard target that loses focus between the first readback and the next post.
pub(crate) struct StopAfterFirst(pub(crate) SyntheticTarget);

impl Target for StopAfterFirst {
    fn read(&mut self) -> Result<Snapshot, InputFailure> {
        self.0.read()
    }

    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure> {
        self.0.replace(range, text, expected)
    }

    fn ready(&mut self) -> Result<bool, InputFailure> {
        Ok(self.0.0.borrow().writes == 0)
    }
}

impl Target for SyntheticTarget {
    fn read(&mut self) -> Result<Snapshot, InputFailure> {
        let target = self.0.borrow();
        if let Some(failure) = target.failure {
            return Err(failure);
        }
        Ok(target.snapshot.clone())
    }

    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure> {
        assert_eq!(
            &self.read().map_err(ReplacementFailure::BeforeWrite)?,
            expected
        );
        let mut target = self.0.borrow_mut();
        let bytes = byte_range(&target.snapshot.text, range).unwrap();
        target.snapshot.text.replace_range(bytes, text);
        target.snapshot.selection = TextRange {
            location: range.location + text.encode_utf16().count(),
            length: 0,
        };
        target.writes += 1;
        Ok(())
    }

    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, InputFailure> {
        if !self.0.borrow().confirm {
            return Ok(false);
        }
        if &self.read()? == expected {
            Ok(true)
        } else {
            Err(InputFailure::Ownership)
        }
    }
}

impl SyntheticDictations {
    pub(crate) fn new() -> Self {
        let mut controller = Controller::new();
        controller.language = "zh".into();
        Self::with_controller(controller)
    }

    pub(crate) fn with_controller(mut controller: Controller) -> Self {
        let (completions, results) = mpsc::channel();
        let (jobs, _) = mpsc::sync_channel(1);
        controller.worker = Some(Worker { jobs, results });
        controller.recent_dictations.fixture_focus_safe = Some(true);
        Self {
            controller,
            completions,
        }
    }

    pub(crate) fn install_audio_input(&mut self, backend: crate::audio::devices::fixture::Backend) {
        self.controller.audio_lane.fixture = Some(backend);
    }

    pub(crate) fn reject_missing_scene_model(c: &mut Controller, missing_scene: bool) {
        c.workflows = Workflows::load(Some(
            r#"{"presets":[{"name":"写作","source_id":"orca:paraformer-bilingual-zh-en","language":"zh","dictionary_enabled":false}],"app_rules":{"enabled":true,"bindings":{"com.example.A":"写作","com.example.Editor":"写作"},"local_sources":["com.example.Editor"]}}"#,
        ))
        .unwrap();
        if missing_scene {
            c.workflows.presets.clear();
        }
        let target = ApplicationTarget {
            pid: 1,
            bundle: "com.example.Editor".into(),
        };
        assert!(
            c.prepare_start_with(StartProfile::gui(Some(&target)), true, |_| {
                panic!("invalid model reached input capture")
            })
            .is_none()
        );
    }

    pub(crate) fn retain_interrupted(c: &mut Controller, storage: &crate::storage::Storage) {
        let generation = c.state.begin().unwrap();
        c.begin_gui_receipt(generation, false);
        assert!(c.state.permissions(generation, true));
        c.settle_capture_failure(
            "synthetic interruption".into(),
            Some(Arc::new(storage.create_recording().unwrap())),
        );
    }

    pub(crate) fn set_completion_time(&mut self, elapsed: std::time::Duration) {
        self.controller.recent_dictations.fixture_completion_time = Some(elapsed);
    }

    pub(crate) fn set_focus_safe(&mut self, safe: bool) {
        self.controller.recent_dictations.fixture_focus_safe = Some(safe);
    }

    pub(crate) fn begin(
        &mut self,
        gui: bool,
        automatic: bool,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        self.begin_with_rule_target(gui, automatic, None)
    }

    pub(crate) fn begin_in_application(
        &mut self,
        bundle_id: &str,
        automatic: bool,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        let app = ApplicationTarget {
            pid: 42,
            bundle: bundle_id.into(),
        };
        self.begin_observed(true, automatic, Some(&app), Some(&app))
    }

    pub(in crate::controller) fn begin_with_rule_target(
        &mut self,
        gui: bool,
        automatic: bool,
        target: Option<&ApplicationTarget>,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        self.begin_observed(gui, automatic, target, target)
    }

    pub(crate) fn begin_observed(
        &mut self,
        gui: bool,
        automatic: bool,
        target: Option<&ApplicationTarget>,
        observed: Option<&ApplicationTarget>,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        let start = gui.then(|| {
            target.map_or(GuiStartOrigin::Frontmost, |app| {
                GuiStartOrigin::Shortcut(Some(app))
            })
        });
        self.begin_with_origin(start, automatic, observed)
    }

    pub(crate) fn begin_without_history(
        &mut self,
        automatic: bool,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        self.begin_with_origin(
            Some(GuiStartOrigin::FrontmostWithoutHistory),
            automatic,
            None,
        )
    }

    fn begin_with_origin(
        &mut self,
        start: Option<GuiStartOrigin<'_>>,
        automatic: bool,
        observed: Option<&ApplicationTarget>,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        let (generation, receiver) = self.begin_capture(start, automatic, observed);
        assert!(self.controller.state.transcribe());
        self.controller.active = Some(ActiveJob {
            text_receipt: None,
            generation,
            cancel: CancellationToken::new(),
            custody: Custody::default(),
            _recording: None,
        });
        (generation, receiver)
    }

    pub(super) fn begin_capture(
        &mut self,
        start: Option<GuiStartOrigin<'_>>,
        automatic: bool,
        observed: Option<&ApplicationTarget>,
    ) -> (u64, Rc<RefCell<ReceiverState>>) {
        let receiver = Rc::new(RefCell::new(ReceiverState {
            snapshot: Snapshot {
                text: "A|B".into(),
                selection: TextRange {
                    location: 1,
                    length: 1,
                },
            },
            writes: 0,
            confirm: true,
            failure: None,
        }));
        let controller = &mut self.controller;
        let (generation, _) = if let Some(start) = start {
            let safe = controller.recent_dictations.fixture_focus_safe.unwrap();
            let sample = |expected: Option<&ApplicationTarget>| {
                let (pid, bundle) = observed.map_or((1, ""), |app| (app.pid, app.bundle.as_str()));
                crate::delivery::HistoryFocus::checked(expected, pid, bundle, safe)
            };
            let previous = std::mem::replace(&mut controller.automatic, automatic);
            let prepared = controller.prepare_gui_start(
                start,
                None,
                |delivery, expected, original| {
                    original.history_focus = sample(expected);
                    let receiver = Box::new(SyntheticTarget(receiver.clone()));
                    if let Some(app) = observed {
                        delivery.begin_fixture_in_application(expected, app, receiver)
                    } else {
                        delivery.begin_fixture(receiver)
                    }
                },
                sample,
            );
            controller.automatic = previous;
            prepared
        } else {
            controller.prepare_start_with(
                StartProfile::Pinned(SessionSource::ChatGpt, "zh".into()),
                automatic,
                |delivery| delivery.begin_fixture(Box::new(SyntheticTarget(receiver.clone()))),
            )
        }
        .unwrap();
        controller
            .events_tx
            .send((
                generation,
                AudioEvent::Permissions {
                    microphone: true,
                    speech: false,
                },
            ))
            .unwrap();
        controller.poll_with_capture(|_| true, |_, _, _, _| Ok(false));
        (generation, receiver)
    }

    pub(crate) fn delivery(&mut self) -> &mut crate::delivery::Delivery {
        &mut self.controller.delivery
    }

    pub(crate) fn finish(&mut self, generation: u64, text: &str) {
        self.finish_with_timing(generation, text, None);
    }

    #[cfg(test)]
    pub(crate) fn fail_text_processing(&mut self, generation: u64, text: &str) {
        self.completions
            .send(Completion {
                processed: self.controller.recorded_output.prepare_text(text, |_| {
                    Some(Err(TextProcessingFailure::Http { http_status: 503 }))
                }),
                generation,
                elapsed: None,
                result: Ok(text.into()),
            })
            .unwrap();
        self.poll();
    }

    #[cfg(test)]
    pub(super) fn finish_with_cloud_text(&mut self, generation: u64, raw: &str, cloud: &str) {
        self.completions
            .send(Completion {
                processed: self
                    .controller
                    .recorded_output
                    .prepare_text(raw, |_| Some(Ok(cloud.into()))),
                generation,
                elapsed: None,
                result: Ok(raw.into()),
            })
            .unwrap();
        self.poll();
    }

    pub(crate) fn finish_with_timing(
        &mut self,
        generation: u64,
        text: &str,
        elapsed: Option<Duration>,
    ) {
        if elapsed.is_some() {
            self.controller
                .recent_dictations
                .capture_sealed(generation, Some(10_000));
        }
        self.completions
            .send(Completion {
                processed: self.controller.recorded_output.prepare_text(text, |_| None),
                generation,
                elapsed,
                result: Ok(text.to_owned()),
            })
            .unwrap();
        self.poll();
    }

    pub(crate) fn retry_after_confirmed_preview(&mut self, final_text: &str) {
        let (original, target) = self.begin_in_application("com.example.VoicePortRetry", true);
        self.controller
            .update_dictation_partial(original, "Synthetic preview".into());
        assert_eq!(target.borrow().writes, 1);

        self.fail_recording(original);
        assert_eq!(self.controller.state.phase, Phase::Failed);
        assert_eq!(
            self.controller
                .gui_dictation_receipt()
                .unwrap()
                .delivery
                .state,
            voiceport_control::DeliveryState::Confirmed
        );

        let (jobs, queued) = mpsc::sync_channel(1);
        let original_sender =
            std::mem::replace(&mut self.controller.worker.as_mut().unwrap().jobs, jobs);
        self.controller.retry();
        let job = queued.try_recv().unwrap();
        assert_ne!(job.generation, original);
        let generation = job.generation;
        drop(job);
        self.controller.worker.as_mut().unwrap().jobs = original_sender;
        self.finish(generation, final_text);
        assert_eq!(target.borrow().writes, 1);
    }

    pub(super) fn fail_recording(&mut self, generation: u64) {
        let folder = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::at(
            folder
                .path()
                .canonicalize()
                .unwrap()
                .join(crate::storage::NAMESPACE),
        );
        self.controller.recording = Some(Arc::new(storage.create_recording().unwrap()));
        self.completions
            .send(Completion {
                processed: None,
                generation,
                elapsed: None,
                result: Err(Failure::from("synthetic ASR failure".to_owned())),
            })
            .unwrap();
        self.poll();
    }

    pub(crate) fn finish_at(&mut self, generation: u64, text: &str, timestamp_ms: u64) {
        self.finish(generation, text);
        let entry = self
            .controller
            .recent_dictations
            .entries
            .front_mut()
            .unwrap();
        assert_eq!(entry.generation, Some(generation));
        entry.metadata.created_at_unix_ms = timestamp_ms;
    }

    pub(crate) fn poll(&mut self) {
        self.controller
            .poll_with_capture(|_| true, |_, _, _, _| panic!("unexpected capture"));
    }
}

// Only the isolated restart fixture uses this to change a single declaration
// under a live controller, without rewriting the body or updating its cache.
#[cfg(test)]
pub(crate) fn withdraw_saved(sources: &std::path::Path, id: &str) {
    let store = super::Store::for_sources(sources).unwrap();
    store.flush(std::iter::empty(), &[id.to_owned()]).unwrap();
}

pub(crate) fn set_saved_availability(sources: &std::path::Path, id: &str, available: bool) {
    let store = super::Store::for_sources(sources).unwrap();
    store
        .write(|db| {
            let mut saved = None;
            db.query(
                c"SELECT info, id FROM entries WHERE id=?",
                &[id],
                |info, _| {
                    saved = Some(serde_json::from_str::<super::Entry>(info).unwrap());
                    Ok(())
                },
            )?;
            let mut entry = saved.unwrap();
            assert_eq!(entry.metadata.id, id);
            assert_ne!(entry.metadata.text_available, available);
            entry.metadata.text_available = available;
            let info = serde_json::to_string(&entry).unwrap();
            assert_eq!(
                db.run(c"UPDATE entries SET info=? WHERE id=?", &[&info, id])?,
                1
            );
            Ok(())
        })
        .unwrap();
}

#[cfg(test)]
pub(in crate::controller) fn verify_refused_shortcut_history() {
    use super::{ApplicationFilter, RecentDictations, Store};
    use crate::delivery::{AcceptanceFixture, HistoryFocus};
    let profile = tempfile::tempdir().unwrap();
    let open = || {
        RecentDictations::open(Store::for_sources(&profile.path().join("sources.json")).unwrap())
    };
    let mut rig = SyntheticDictations::new();
    rig.controller.recent_dictations = open();
    rig.set_focus_safe(true);
    let app = ApplicationTarget {
        pid: crate::acceptance::tests::preferences().orca_pid,
        bundle: "com.example.Editor".into(),
    };
    // Fill the first page before the refusal moves the oldest entry to page two.
    for i in 1..=5 {
        rig.set_completion_time(Duration::from_secs(i));
        let (g, _) = rig.begin(true, false);
        rig.finish(g, &format!("历史 {i}"));
    }
    let prior = rig.controller.list_recent_dictations(5);
    assert_eq!(prior.len(), 5);
    rig.set_completion_time(Duration::from_secs(6));
    for (known, cancel) in [(true, false), (false, false), (true, true)] {
        let fixture = if known {
            AcceptanceFixture::read_only(82.)
        } else {
            AcceptanceFixture::window_only_refusal()
        };
        let counts = Rc::new(std::cell::Cell::new((0, 0)));
        let c = &mut rig.controller;
        c.automatic = true;
        let (generation, _) = c
            .prepare_gui_start(
                GuiStartOrigin::Shortcut(Some(&app)),
                None,
                |delivery, expected, original| {
                    // Simulate the original role check. A later readable field cannot grant history.
                    original.history_focus =
                        HistoryFocus::checked(expected, app.pid, &app.bundle, known);
                    fixture.begin_shortcut(delivery, original, counts.clone())
                },
                |_| None,
            )
            .unwrap();
        assert!(c.delivery.capture_failed());
        c.capture_started(generation, false, None, None);
        fixture.show_field(true);
        let now = Instant::now();
        c.observe_shortcut_at(now, || true);
        assert_eq!(
            c.overlay_snapshot().hint,
            Some(crate::status_overlay::TargetHint::Unavailable)
        );
        fixture.other_window(true);
        c.observe_shortcut_at(now + Duration::from_millis(300), || true);
        assert!(c.overlay_snapshot().stage.is_none());
        if cancel {
            c.cancel();
        } else {
            assert!(c.state.transcribe());
            c.active = Some(ActiveJob {
                text_receipt: None,
                generation,
                cancel: CancellationToken::new(),
                custody: Custody::default(),
                _recording: None,
            });
            let text = if known { "可找回" } else { "仅面板" };
            rig.finish(generation, text);
            let c = &mut rig.controller;
            assert_eq!(c.transcript, text);
            assert_eq!(
                c.visible_transcript
                    .and_then(VisibleTranscript::final_generation),
                Some(generation)
            );
            assert!(c.has_unretrieved_dictation_text());
            let latest = c.latest_result().unwrap();
            assert_eq!(latest.text, "可找回");
            assert_eq!(latest.generation == Some(generation), known);
            c.record_final_copy(generation, text);
            assert!(!c.has_unretrieved_dictation_text());
        }
        rig.poll();
        assert_eq!(rig.controller.list_recent_dictations(7).len(), 6);
        assert_eq!((counts.get(), fixture.readback().1), ((0, 0), 0));
    }
    let saved = rig.controller.list_recent_dictations(7);
    assert_eq!(&saved[1..], prior.as_slice());
    assert_eq!(saved[0].delivery.submitted_operations, 0);
    assert_eq!(
        saved[0].delivery_filter(),
        voiceport_control::HistoryDelivery::Failed
    );
    let mut reopened = Controller::new();
    reopened.recent_dictations = open();
    for offset in [0, 5] {
        let (total, page) = reopened.history_page(offset, 5, None, None, ApplicationFilter::Any);
        assert_eq!(total, 6);
        assert_eq!(page, saved[offset..(offset + 5).min(total)]);
    }
    assert_eq!(reopened.latest_result().unwrap().text, "可找回");
    assert_eq!(
        reopened.read_recent_dictation(&saved[5].id).as_deref(),
        Some("历史 1")
    );
    println!(
        "gui-delivery: refused shortcut kept eligible final once across history reopen and pages, unknown role and cancel excluded"
    );
}

pub(in crate::controller) fn fail_preview(rig: &mut SyntheticDictations, generation: u64) {
    rig.completions
        .send(Completion {
            processed: None,
            generation,
            elapsed: None,
            result: Err(Failure::from("synthetic failure".to_owned())),
        })
        .unwrap();
    rig.poll();
}

#[cfg(test)]
fn failed_gui_recording(rig: &mut SyntheticDictations, gui: bool) -> (tempfile::TempDir, u64) {
    let (generation, _) = if gui {
        rig.begin_without_history(true)
    } else {
        rig.begin(false, false)
    };
    let folder = tempfile::tempdir().unwrap();
    let storage = crate::storage::Storage::at(
        folder
            .path()
            .canonicalize()
            .unwrap()
            .join(crate::storage::NAMESPACE),
    );
    let recording = storage.create_recording().unwrap();
    std::fs::write(recording.path(), b"synthetic").unwrap();
    recording.secure_audio_file().unwrap();
    recording.validate_finalized().unwrap();
    rig.controller.recording = Some(Arc::new(recording));
    rig.controller
        .update_dictation_partial(generation, "preview".into());
    fail_preview(rig, generation);
    (folder, generation)
}

#[cfg(test)]
pub(crate) fn playing_failed_gui_recording() -> (
    tempfile::TempDir,
    Controller,
    Rc<crate::failed_recording_playback::tests::Fake>,
) {
    use crate::failed_recording_playback::tests::{Fake, start};
    let mut rig = SyntheticDictations::new();
    let (folder, generation) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    let fake = Rc::new(Fake::default());
    start(
        &mut c.playback,
        generation,
        c.recording.as_ref().unwrap(),
        &fake,
    );
    (folder, rig.controller, fake)
}

#[test]
fn failed_recording_playback_stops_before_release_retry_and_replacement() {
    use crate::failed_recording_playback::tests::{Fake, start};
    for action in ["stop", "discard", "retry", "cancel", "replace", "rejected"] {
        let mut rig = SyntheticDictations::new();
        let (_folder, generation) = failed_gui_recording(&mut rig, true);
        let c = &mut rig.controller;
        let receipt = c.gui_dictation_receipt().unwrap();
        let recording = c.recording.as_ref().unwrap();
        let expected = Arc::downgrade(recording);
        let fake = Rc::new(Fake::default());
        start(&mut c.playback, generation, recording, &fake);
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
        assert!(!c.has_recent_dictations() && !c.has_latest_result());
        match action {
            "stop" => {
                c.toggle_failed_recording_playback(generation);
                assert!(c.can_retry_recording());
            }
            "discard" => assert_eq!(
                c.discard_gui_recording(generation, &expected),
                Some("已放弃本轮录音，无法再重试。")
            ),
            "retry" => {
                c.retry();
            }
            "cancel" => c.cancel(),
            "replace" => {
                rig.begin_without_history(false);
            }
            "rejected" => c.reject_start("synthetic rejection"),
            _ => unreachable!(),
        }
        assert_eq!(fake.stops.get(), 1, "{action}");
        assert!(!rig.controller.playback.playing(generation));
    }
}

#[test]
fn failed_recording_playback_rechecks_current_gui_failure_before_decoding() {
    let mut rig = SyntheticDictations::new();
    let (_folder, generation) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    c.toggle_failed_recording_playback(generation - 1);
    assert!(!c.playback_failed());
    c.gui_receipt.as_mut().unwrap().transcription = TranscriptionState::Pending;
    c.toggle_failed_recording_playback(generation);
    assert!(!c.playback_failed());
    c.gui_receipt.as_mut().unwrap().transcription = TranscriptionState::Failed;
    std::fs::remove_file(c.recording.as_ref().unwrap().path()).unwrap();
    c.toggle_failed_recording_playback(generation);
    assert!(c.playback_failed() && !c.is_playing_recording());
    assert!(c.can_retry_recording());
    let (_folder, cli) = failed_gui_recording(&mut rig, false);
    rig.controller.toggle_failed_recording_playback(cli);
    assert!(!rig.controller.playback_failed() && !rig.controller.is_playing_recording());
}

#[test]
fn discard_gui_recording_preserves_preview_risk_and_receipts_without_history() {
    let mut rig = SyntheticDictations::new();
    let (_folder, generation) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    // Off-main libtest cannot submit native input. Exercise a frozen receipt
    // from an attempt whose preview may already have reached the target.
    c.detach_gui_delivery();
    c.gui_receipt.as_mut().unwrap().delivery = voiceport_control::DeliveryReceipt {
        state: voiceport_control::DeliveryState::Uncertain,
        submitted_operations: 1,
        confirmed_operations: 0,
        stopped: true,
    };
    let receipt = c.gui_dictation_receipt().unwrap();
    let diagnostics = c.gui_dictation_diagnostics();
    let (_, recording) = c.gui_failed_recording().unwrap();
    let path = recording.path().to_owned();
    let expected = Arc::downgrade(recording);
    assert_eq!(
        c.discard_gui_recording(generation, &expected),
        Some("已放弃本轮录音，无法再重试。")
    );
    assert!(!path.parent().unwrap().exists() && expected.upgrade().is_none());
    assert_eq!(c.state.phase, Phase::Failed);
    assert_eq!(c.state.generation(), generation);
    assert!(!c.can_retry_recording() && c.gui_retry_offer().is_none());
    assert!(c.discard_gui_recording(generation, &expected).is_none());
    c.retry();
    assert!(c.active.is_none());
    assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
    assert_eq!(c.gui_dictation_diagnostics(), diagnostics);
    assert!(c.copy_failed_preview(generation, "preview", |text| text == "preview"));
    assert!(!c.has_recent_dictations() && !c.has_latest_result());
}

#[test]
fn discard_gui_recording_keeps_retained_final_and_original_across_a_failed_attempt() {
    let mut rig = SyntheticDictations::new();
    rig.controller.workflows.dictionary_enabled = true;
    rig.controller.workflows.rules =
        crate::dictation_dictionary::parse_rules("北经 → 北京").unwrap();
    let (previous, _) = rig.begin_without_history(false);
    rig.finish(previous, "北经");
    let receipt = rig.controller.gui_dictation_receipt().unwrap();
    let (_folder, failed) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    // Model an attempt that left the prior result visible.
    c.transcript = "北京".into();
    c.raw_transcript = Some("北经".into());
    c.visible_transcript = Some(VisibleTranscript::Final(previous));
    c.retained_gui_result = Some(RetainedGuiResult {
        diagnostics: c.gui_diagnostics.projection(&receipt),
        receipt: receipt.clone(),
        context: Default::default(),
    });
    let expected = Arc::downgrade(c.recording.as_ref().unwrap());
    assert!(c.discard_gui_recording(failed, &expected).is_some());
    assert_eq!(c.transcript, "北京");
    assert_eq!(c.raw_transcript.as_deref(), Some("北经"));
    assert_eq!(c.raw_transcript_generation(), previous);
    assert_eq!(c.retained_gui_result().unwrap().receipt, receipt);
    assert!(!c.has_recent_dictations());
}

#[test]
fn discard_gui_recording_rechecks_generation_identity_and_exclusive_lease() {
    let mut rig = SyntheticDictations::new();
    let (_folder, generation) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    let shared = c.recording.clone().unwrap();
    let expected = Arc::downgrade(&shared);
    assert!(c.discard_gui_recording(generation - 1, &expected).is_none());
    assert!(
        c.discard_gui_recording(generation, &std::sync::Weak::new())
            .is_none()
    );
    assert!(
        c.discard_gui_recording(generation, &expected)
            .unwrap()
            .contains("仍在使用")
    );
    assert!(shared.path().exists() && c.can_retry_recording());
    drop(shared);
    c.gui_receipt.as_mut().unwrap().transcription = TranscriptionState::Pending;
    assert!(c.discard_gui_recording(generation, &expected).is_none());
    c.gui_receipt.as_mut().unwrap().transcription = TranscriptionState::Failed;
    c.state.phase = Phase::Stopping;
    assert!(c.discard_gui_recording(generation, &expected).is_none());
    c.state.phase = Phase::Failed;
    assert!(c.recording.as_ref().unwrap().path().exists());
    assert!(c.discard_gui_recording(generation, &expected).is_some());

    let (_next, cli) = failed_gui_recording(&mut rig, false);
    let c = &mut rig.controller;
    let recording = c.recording.as_ref().unwrap();
    let expected = Arc::downgrade(recording);
    assert!(c.discard_gui_recording(cli, &expected).is_none());
    assert!(c.can_retry_recording() && c.recording.as_ref().unwrap().path().exists());
}

#[test]
fn discard_gui_recording_reports_unconfirmed_removal_and_revokes_retry() {
    let mut rig = SyntheticDictations::new();
    let (_folder, generation) = failed_gui_recording(&mut rig, true);
    let c = &mut rig.controller;
    let recording = c.recording.as_ref().unwrap();
    let path = recording.path().to_owned();
    let expected = Arc::downgrade(recording);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"replacement").unwrap();
    assert!(
        c.discard_gui_recording(generation, &expected)
            .unwrap()
            .contains("无法确认")
    );
    assert_eq!(std::fs::read(path).unwrap(), b"replacement");
    assert!(!c.has_retained_recording() && !c.state.retry_available);
    assert_eq!(c.failed_preview(), Some((generation, "preview")));
}

#[test]
fn failed_preview_copies_only_the_visible_attempt_without_delivery_or_history() {
    use std::os::unix::fs::PermissionsExt;

    const PREVIEW: &str = "  预览🙂\n第二行  ";
    let scope = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let journal = operations::Journal::for_socket_in(
        &scope.path().join("control.sock"),
        &scope.path().join("diagnostics"),
    );
    let mut rig = SyntheticDictations::new();
    rig.controller.bind_operation_journal(journal.clone());
    let (generation, target) = rig.begin_in_application("com.example.Editor", true);
    rig.controller
        .update_dictation_partial(generation, PREVIEW.into());
    assert!(rig.controller.failed_preview().is_none());
    let writes = target.borrow().writes;
    fail_preview(&mut rig, generation);
    let c = &mut rig.controller;
    let receipt = c.gui_dictation_receipt().unwrap();
    assert_eq!(c.failed_preview(), Some((generation, PREVIEW)));
    assert!(!c.copy_failed_preview(generation, "stale", |_| panic!("stale text")));
    assert!(!c.copy_failed_preview(generation, PREVIEW, |_| false));
    assert!(journal.records().unwrap().is_empty());
    let source = c.trace_id(generation).unwrap();
    let mut copied = Vec::new();
    assert!(c.copy_failed_preview(generation, PREVIEW, |text| {
        copied.push(text.to_owned());
        true
    }));
    assert_eq!(copied, [PREVIEW]);
    assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
    assert_eq!(target.borrow().writes, writes);
    assert!(c.has_unretrieved_dictation_text());
    assert!(!c.has_latest_result());
    assert!(!c.has_recent_dictations());
    assert!(c.raw_transcript.is_none());

    let (next, _) = rig.begin(true, false);
    assert!(rig.controller.transcript.is_empty());
    assert!(rig.controller.failed_preview().is_none());
    rig.controller
        .update_dictation_partial(next, PREVIEW.into());
    fail_preview(&mut rig, next);
    let c = &mut rig.controller;
    assert_eq!(c.failed_preview(), Some((next, PREVIEW)));
    assert!(!c.copy_failed_preview(generation, PREVIEW, |_| panic!("stale generation")));
    let next_source = c.trace_id(next).unwrap();
    assert_ne!(next_source, source);
    assert!(c.copy_failed_preview(next, PREVIEW, |_| true));
    let rows = journal.records().unwrap();
    assert_eq!(rows.len(), 4);
    for (pair, expected) in rows.chunks_exact(2).zip([source, next_source]) {
        assert_eq!(pair[0].trace_id, pair[1].trace_id);
        assert_ne!(pair[1].trace_id, expected);
        assert!(matches!(
            pair[1].event,
            operations::Event::Copy {
                route: CopyRoute::DictationPage,
                outcome: OperationOutcome::Completed,
                source: Some(id),
                ..
            } if id == expected
        ));
    }
    let saved = std::fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("预览") && !saved.contains("第二行"));
    c.cancel();
    assert!(c.failed_preview().is_none());
}

#[test]
fn failed_preview_expires_on_retry_even_if_the_same_text_is_still_visible() {
    let mut rig = SyntheticDictations::new();
    let (generation, _) = rig.begin(true, false);
    let recording = tempfile::tempdir().unwrap();
    let storage = crate::storage::Storage::at(
        recording
            .path()
            .canonicalize()
            .unwrap()
            .join(crate::storage::NAMESPACE),
    );
    rig.controller.recording = Some(Arc::new(storage.create_recording().unwrap()));
    rig.controller
        .update_dictation_partial(generation, "preview".into());
    fail_preview(&mut rig, generation);
    let c = &mut rig.controller;
    assert_eq!(c.failed_preview(), Some((generation, "preview")));
    let (jobs, queued) = mpsc::sync_channel(1);
    c.worker.as_mut().unwrap().jobs = jobs;
    c.retry();
    let retry = queued.try_recv().unwrap();
    assert_eq!(c.transcript, "preview");
    assert!(c.failed_preview().is_none());
    assert!(!c.copy_failed_preview(generation, "preview", |_| panic!("stale preview")));
    let next = retry.generation;
    drop(retry);
    fail_preview(&mut rig, next);
    assert!(rig.controller.failed_preview().is_none());
    assert!(!rig.controller.has_recent_dictations());
}

#[test]
fn failed_preview_excludes_blank_capture_failure_and_empty_final() {
    let mut rig = SyntheticDictations::new();
    let (generation, _) = rig.begin(true, false);
    rig.controller
        .update_dictation_partial(generation, " \n ".into());
    fail_preview(&mut rig, generation);
    let c = &mut rig.controller;
    assert!(c.failed_preview().is_none());
    c.transcript = "preview".into();
    c.gui_receipt.as_mut().unwrap().block_reason = Some(BlockReason::CaptureFailed);
    assert!(c.failed_preview().is_none());

    let mut rig = SyntheticDictations::new();
    let (generation, _) = rig.begin(true, false);
    rig.controller
        .update_dictation_partial(generation, "preview".into());
    rig.finish(generation, "");
    assert!(rig.controller.transcript.is_empty());
    assert!(rig.controller.failed_preview().is_none());
}

#[cfg(test)]
pub(in crate::controller) fn verify_update_result_protection() {
    update_waits_for_confirmed_delivery_and_the_exact_saved_result();
    update_protects_uncertain_unsaved_and_cleared_results();
}

#[cfg(test)]
fn update_waits_for_confirmed_delivery_and_the_exact_saved_result() {
    use super::{RecentDictations, Store};
    let profile = tempfile::tempdir().unwrap();
    let store = || Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let mut rig = SyntheticDictations::new();
    rig.controller.recent_dictations = RecentDictations::open(store());
    rig.set_focus_safe(true);
    let (first, target) = rig.begin_in_application("com.example.Editor", true);
    target.borrow_mut().confirm = false;
    rig.finish(first, "same text");
    assert!(rig.controller.has_unretrieved_dictation_text());
    let directory = std::fs::File::open(profile.path()).unwrap();
    directory.try_lock().unwrap();
    target.borrow_mut().confirm = true;
    rig.poll();
    assert_eq!(target.borrow().writes, 1);
    assert!(rig.controller.has_unretrieved_dictation_text());
    drop(directory);
    rig.poll();
    assert!(!rig.controller.has_unretrieved_dictation_text());
    let saved = store().load().unwrap().entries[0].metadata.id.clone();

    let (next, _) = rig.begin_in_application("com.example.Editor", true);
    rig.finish(next, "same text");
    rig.poll();
    assert!(!rig.controller.has_unretrieved_dictation_text());
    let current = &rig.controller.recent_dictations.entries[0];
    assert_eq!(current.generation, Some(next));
    assert!(current.text.is_none());
    store()
        .flush(
            std::iter::empty(),
            std::slice::from_ref(&current.metadata.id),
        )
        .unwrap();
    assert_eq!(store().text(&saved).unwrap(), "same text");
    assert!(rig.controller.has_unretrieved_dictation_text());
    rig.controller.record_final_copy(next, "same text");
    assert!(!rig.controller.has_unretrieved_dictation_text());
}

#[cfg(test)]
fn update_protects_uncertain_unsaved_and_cleared_results() {
    use super::{RecentDictations, Store};
    let profile = tempfile::tempdir().unwrap();
    let store = || Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let mut rig = SyntheticDictations::new();
    let (g, _) = rig.begin_in_application("com.example.Editor", true);
    rig.finish(g, "memory only");
    assert!(rig.controller.has_unretrieved_dictation_text());
    rig.controller.recent_dictations = RecentDictations::open(store());
    rig.set_focus_safe(true);
    let (g, _) = rig.begin_in_application("com.example.Editor", true);
    rig.finish(g, "saved");
    rig.poll();
    let c = &mut rig.controller;
    assert!(!c.has_unretrieved_dictation_text());
    c.raw_transcript = Some("original".into());
    assert!(c.has_unretrieved_raw_transcript());
    c.record_raw_copy(g, "original");
    assert!(!c.has_unretrieved_raw_transcript());
    c.recent_dictations.entries[0].metadata.delivery.state =
        voiceport_control::DeliveryState::Submitted;
    c.recent_dictations.save_entry(0, super::SaveEntry::Update);
    assert!(c.has_unretrieved_dictation_text());
    c.recent_dictations.entries[0].metadata.delivery.state =
        voiceport_control::DeliveryState::Confirmed;
    let directory = std::fs::File::open(profile.path()).unwrap();
    directory.try_lock().unwrap();
    c.recent_dictations.save_entry(0, super::SaveEntry::Update);
    assert!(c.has_unretrieved_dictation_text());
    drop(directory);
    c.flush_recent_dictations();
    assert!(!c.has_unretrieved_dictation_text());
    let id = c.recent_dictations.entries[0].metadata.id.clone();
    let replace_body = |body: &str| {
        store()
            .write(|db| {
                assert_eq!(
                    db.run(c"UPDATE bodies SET body=? WHERE id=?", &[body, &id])?,
                    1
                );
                Ok(())
            })
            .unwrap();
    };
    replace_body("different text");
    assert!(c.has_unretrieved_dictation_text());
    c.recent_dictations.save_entry(0, super::SaveEntry::Update);
    // A late receipt cannot repair a mismatched body.
    assert!(c.has_unretrieved_dictation_text());
    replace_body("saved");
    assert!(!c.has_unretrieved_dictation_text());
    store().clear_with_visible(None).unwrap();
    assert!(c.has_unretrieved_dictation_text());
}
