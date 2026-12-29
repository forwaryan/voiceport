//! A retry owns the same sealed recording and language, but a new transcription generation.
use super::*;
use std::sync::Weak;

#[path = "failed_retry/diff.rs"]
pub(crate) mod diff;

pub(crate) const INITIAL_RETENTION: Duration = Duration::from_secs(60);
pub(crate) const RETRY_RETENTION: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub(crate) struct Deadline {
    until: Instant,
    #[cfg(test)]
    test_now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ComparisonStage {
    Ordinary,
    First,
    Waiting,
    Second,
}

pub(crate) struct Comparison {
    pub(super) session: u64,
    pub(super) first_generation: u64,
    pub(super) second_generation: u64,
    pub(crate) first: String,
    pub(crate) first_source: String,
}

pub(super) struct Retention {
    pub(super) stage: ComparisonStage,
    pub(super) deadline: Deadline,
    kept: bool,
    selected: Option<SessionSource>,
    original_context: Option<GuiResultContext>,
}

impl Retention {
    pub(super) fn new() -> Self {
        Self {
            deadline: Deadline {
                until: Instant::now() + INITIAL_RETENTION,
                #[cfg(test)]
                test_now: None,
            },
            stage: ComparisonStage::Ordinary,
            kept: false,
            selected: None,
            original_context: None,
        }
    }

    pub(super) fn begin_attempt(
        &mut self,
        selection: Option<(SessionSource, GuiResultContext)>,
        context: &mut GuiResultContext,
    ) {
        self.selected = selection.map(|(source, selected_context)| {
            let previous = std::mem::replace(context, selected_context);
            self.original_context.get_or_insert(previous);
            source
        });
        if self.selected.is_none()
            && let Some(original) = self.original_context.take()
        {
            *context = original;
        }
    }

    pub(super) fn expired(&self) -> bool {
        self.deadline.expired()
    }
}

impl Deadline {
    #[cfg(test)]
    fn expire_after_validation(&mut self) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let until = self.until;
        let first = AtomicBool::new(true);
        self.test_now = Some(Arc::new(move || {
            if first.swap(false, Ordering::Relaxed) {
                until - Duration::from_millis(1)
            } else {
                until
            }
        }));
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = &self.test_now {
            return now();
        }
        Instant::now()
    }

    fn expired(&self) -> bool {
        self.now() >= self.until
    }

    pub(crate) fn check(deadline: Option<&Self>, cancel: &CancellationToken) -> Result<(), String> {
        let Some(deadline) = deadline else {
            return Ok(());
        };
        if deadline.expired() {
            cancel.cancel();
            return Err("本轮录音已到期，已中止重试。".into());
        }
        crate::plugin_runtime::check(cancel)
    }
}

pub(crate) struct Choice {
    pub(crate) title: String,
    pub(crate) source: SessionSource,
    pub(crate) language: String,
    pub(crate) id: String,
    generation: u64,
    pub(crate) second: bool,
    pub(crate) until: Instant,
    recording: Weak<Recording>,
}

impl Controller {
    pub(crate) fn comparison(&self) -> Option<&Comparison> {
        let pair = self.comparison.as_ref()?;
        let receipt = self.gui_receipt.as_ref()?;
        (receipt.session == pair.session && receipt.generation == pair.second_generation
            && self.state.accepts(pair.second_generation)
            && receipt.transcription == TranscriptionState::Completed
            && matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == pair.second_generation)
            && self.raw_transcript.is_none() && !self.transcript.trim().is_empty()
            && !pair.first.trim().is_empty()).then_some(pair)
    }

    pub(crate) fn copy_comparison(
        &mut self,
        generation: u64,
        first: bool,
        write: impl FnOnce(&str) -> bool,
    ) -> Option<bool> {
        use voiceport_control::trace::{CopyKind, Outcome};
        let pair = self
            .comparison()
            .filter(|pair| pair.second_generation == generation)?;
        let (source, text) = if first {
            (pair.first_generation, pair.first.as_str())
        } else {
            (generation, self.transcript.as_str())
        };
        let copied = write(text);
        if copied && !first {
            self.copied_final_generation = Some(generation);
        }
        self.trace_copy(
            source,
            CopyKind::Final,
            if copied {
                Outcome::Completed
            } else {
                Outcome::Failed
            },
        );
        Some(copied)
    }

    pub(super) fn selected_retry_source(&self) -> Option<&SessionSource> {
        self.failed_retry.as_ref()?.selected.as_ref()
    }

    pub(crate) fn poll_failed_retry(&mut self) {
        if !self.failed_retry.as_ref().is_some_and(Retention::expired) {
            return;
        }
        self.playback.stop();
        self.state.retry_available = false;
        if self.active.is_some() {
            // Never release a worker's lease before it acknowledges cancellation.
            if self.state.phase == Phase::Transcribing && self.cleanup.is_none() {
                self.cancel();
            }
            return;
        }
        self.discard_recording();
        self.message = "本轮录音已到期，无法再重试。".into();
    }

    pub(crate) fn retry_kept(&self) -> bool {
        self.failed_retry.as_ref().is_some_and(|window| window.kept)
    }

    pub(crate) fn complete_failure(&self) -> bool {
        self.gui_dictation_receipt()
            .as_ref()
            .is_some_and(GuiDictationReceipt::allows_failed_retry)
            && self.failed_preview().is_none()
    }

    pub(crate) fn fallback_hint(&self) -> &'static str {
        if self.fallback.order().is_empty() {
            return "未配置备用模型，可手动选择可用来源。";
        }
        let preferred = self.fallback.candidates(
            &self.catalog,
            &self.gui_result_context.source_id,
            &self.recorded_language,
        );
        if preferred.is_empty() {
            "备用模型均不可用、与本轮语言不兼容或已是当前来源。请选择其他可用来源。"
        } else {
            "本机备用模型优先列出，请手动选择并确认去向。"
        }
    }

    pub(crate) fn comparison_offer(&self) -> Option<(u64, &Arc<Recording>)> {
        let window = self.failed_retry.as_ref()?;
        let receipt = self.gui_dictation_receipt()?;
        if window.stage != ComparisonStage::Waiting
            || window.expired()
            || !window.kept
            || window.selected.is_none()
            || self.busy()
            || self.active.is_some()
            || self.cleanup.is_some()
            || self.state.phase != Phase::Ready
            || !self.state.accepts(receipt.generation)
            || receipt.session == receipt.generation
            || receipt.transcription != TranscriptionState::Completed
            || receipt.block_reason != Some(BlockReason::RetryPanelOnly)
            || receipt.delivery.state != voiceport_control::DeliveryState::NotSent
            || receipt.delivery.submitted_operations != 0
            || receipt.delivery.confirmed_operations != 0
            || !matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == receipt.generation)
            || self.transcript.trim().is_empty()
            || self.raw_transcript.is_some()
            || self.gui_result_context.text_issue.is_some()
            || self.allow_delivery
        {
            return None;
        }
        Some((receipt.generation, self.recording.as_ref()?))
    }

    fn picker_recording(&self) -> Option<(u64, &Arc<Recording>, bool)> {
        if let Some((generation, recording)) = self.comparison_offer() {
            return Some((generation, recording, true));
        }
        let (generation, recording) = self.gui_failed_recording()?;
        self.complete_failure()
            .then_some((generation, recording, false))
    }

    pub(crate) fn retry_choices(&mut self, generation: u64) -> Vec<Choice> {
        self.poll_failed_retry();
        let Some((current, recording, second)) = self.picker_recording() else {
            return Vec::new();
        };
        if generation != current || recording.verify_playback_file().is_err() {
            return Vec::new();
        }
        let recording = Arc::downgrade(recording);
        let Some(window) = &mut self.failed_retry else {
            return Vec::new();
        };
        let now = window.deadline.now();
        if now >= window.deadline.until {
            return Vec::new();
        }
        if !window.kept {
            window.kept = true;
            window.deadline.until = now + RETRY_RETENTION;
        }
        self.playback.stop();
        let preferred = self.fallback.candidates(
            &self.catalog,
            &self.gui_result_context.source_id,
            &self.recorded_language,
        );
        let mut choices: Vec<_> = self
            .catalog
            .entries
            .iter()
            .filter_map(|entry| {
                let source = entry.current().ok()?;
                if second && entry.id == self.gui_result_context.source_id {
                    return None;
                }
                if let SessionSource::Local(model) = source
                    && !model.kind.supports_language(&self.recorded_language)
                {
                    return None;
                }
                Some(Choice {
                    title: entry.title.clone(),
                    source: source.clone(),
                    language: self.recorded_language.clone(),
                    id: entry.id.clone(),
                    generation,
                    second,
                    until: window.deadline.until,
                    recording: recording.clone(),
                })
            })
            .collect();
        // Stable sorting keeps all other choices, including the last source, in catalog order.
        choices.sort_by_key(|choice| {
            preferred
                .iter()
                .position(|id| *id == choice.id)
                .unwrap_or(usize::MAX)
        });
        choices
    }

    pub(crate) fn retry_choice(&mut self, choice: Choice) -> bool {
        self.retry_choice_with_comparison(choice, false)
    }

    pub(crate) fn retry_choice_with_comparison(&mut self, choice: Choice, compare: bool) -> bool {
        self.poll_failed_retry();
        let Some((current, recording, second)) = self.picker_recording() else {
            return false;
        };
        if current != choice.generation
            || !choice.recording.ptr_eq(&Arc::downgrade(recording))
            || choice.second != second
            || (second && choice.id == self.gui_result_context.source_id)
            || choice.language != self.recorded_language
            || !self.catalog.entries.iter().any(|entry| {
                entry.id == choice.id
                    && entry.title == choice.title
                    && entry.current() == Ok(&choice.source)
            })
            || recording.verify_playback_file().is_err()
        {
            return false;
        }
        let source = match choice.source.pin() {
            Ok(source) => source,
            Err(error) => {
                self.message = error;
                return false;
            }
        };
        if recording.verify_playback_file().is_err() || self.picker_recording().is_none() {
            return false;
        }
        let mut context =
            GuiResultContext::at_start(&source, &choice.language, &self.catalog, &choice.id, false);
        context.target = self.gui_result_context.target.clone();
        context.target_bundle_id = self.gui_result_context.target_bundle_id.clone();
        context.without_history = self.gui_result_context.without_history;
        if context.without_history
            && let Some(title) = &mut context.source
        {
            title.push_str(" · 本轮不留历史");
        }
        let Some(window) = self.failed_retry.as_mut() else {
            return false;
        };
        window.stage = if second {
            ComparisonStage::Second
        } else if compare {
            ComparisonStage::First
        } else {
            ComparisonStage::Ordinary
        };
        self.retry_retained(false, Some((source, context)))
    }
}

#[cfg(debug_assertions)]
pub(crate) mod fixture {
    use super::*;
    use crate::local_models::{Entry, Model, ModelKind, WHISPER, title};
    use crate::plugins::{HTTP, Source, Store};
    use recent_dictations::fixture::{SyntheticDictations, fail_preview};

    pub(super) fn local(kind: ModelKind) -> SessionSource {
        SessionSource::Local(Model {
            managed: false,
            kind,
            directory: "/fixture".into(),
            runtime: "/fixture".into(),
            encoder: "/fixture".into(),
            decoder: "/fixture".into(),
            tokens: "/fixture".into(),
            joiner: None,
        })
    }

    pub(super) fn pending() -> (tempfile::TempDir, SyntheticDictations, u64, Receiver<Job>) {
        pending_for_target(None)
    }

    pub(super) fn pending_for_target(
        target: Option<&ApplicationTarget>,
    ) -> (tempfile::TempDir, SyntheticDictations, u64, Receiver<Job>) {
        let mut rig = SyntheticDictations::new();
        let (generation, _) = match target {
            Some(app) => rig.begin_with_rule_target(true, false, Some(app)),
            None => rig.begin_without_history(false),
        };
        let folder = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::at(
            folder
                .path()
                .canonicalize()
                .unwrap()
                .join(crate::storage::NAMESPACE),
        );
        let audio = storage.create_recording().unwrap();
        std::fs::write(audio.path(), crate::plugin_runtime::sample()).unwrap();
        audio.secure_audio_file().unwrap();
        audio.validate_finalized().unwrap();
        rig.controller.recording = Some(Arc::new(audio));
        let c = &mut rig.controller;
        let (jobs, queue) = mpsc::sync_channel(1);
        c.worker.as_mut().unwrap().jobs = jobs;
        c.catalog.entries = vec![
            Entry {
                id: "local".into(),
                title: "Local".into(),
                detail: String::new(),
                source: Ok(local(ModelKind::Paraformer)),
            },
            Entry {
                id: "cloud".into(),
                title: "ChatGPT".into(),
                detail: String::new(),
                source: Ok(SessionSource::ChatGpt),
            },
            Entry {
                id: "missing".into(),
                title: "Missing".into(),
                detail: String::new(),
                source: Err("unavailable".into()),
            },
        ];
        (folder, rig, generation, queue)
    }

    pub(crate) struct Collision {
        pub(crate) controller: Controller,
        pub(crate) generation: u64,
        pub(super) queue: Receiver<Job>,
        _folder: tempfile::TempDir,
    }

    impl Collision {
        #[cfg(test)]
        pub(crate) fn expire_after_validation(&mut self) {
            self.controller
                .failed_retry
                .as_mut()
                .unwrap()
                .deadline
                .expire_after_validation();
        }

        #[cfg(test)]
        pub(crate) fn assert_job_started(&self, generation: u64) {
            assert_eq!(self.queue.try_recv().unwrap().generation, generation);
        }

        pub(crate) fn assert_no_job(&self) {
            assert!(matches!(self.queue.try_recv(), Err(TryRecvError::Empty)));
        }
    }

    #[cfg(test)]
    pub(crate) fn same_origin() -> Collision {
        let mut fixture = collision();
        let entries = &mut fixture.controller.catalog.entries;
        let mut other = entries
            .iter()
            .find(|entry| entry.id == "custom")
            .unwrap()
            .clone();
        other.id = "other".into();
        let Ok(SessionSource::Plugin(plugin)) = &mut other.source else {
            unreachable!();
        };
        plugin.source.id = other.id.clone();
        plugin.source.config.insert(
            "endpoint".into(),
            "https://example.invalid/other-path?key=synthetic".into(),
        );
        entries.push(other);
        fixture
    }

    pub(crate) fn collision() -> Collision {
        let (folder, mut rig, generation, queue) = pending();
        let c = &mut rig.controller;
        let manifest = Store::default().plugin(HTTP).unwrap();
        let name = title(WHISPER);
        let custom = SessionSource::Plugin(Box::new(crate::plugin_runtime::Snapshot {
            source: Source {
                id: "custom".into(),
                name: name.into(),
                plugin_id: manifest.id.clone(),
                plugin_version: manifest.version.clone(),
                enabled: true,
                config: [(
                    "endpoint".into(),
                    "https://example.invalid/path?key=synthetic".into(),
                )]
                .into(),
                credential_refs: Default::default(),
            },
            manifest,
            secrets: None,
        }));
        c.catalog.entries = vec![
            Entry {
                id: CHATGPT.into(),
                title: title(CHATGPT).into(),
                detail: String::new(),
                source: Ok(SessionSource::ChatGpt),
            },
            Entry {
                id: WHISPER.into(),
                title: name.into(),
                detail: String::new(),
                source: Ok(local(ModelKind::Whisper)),
            },
            Entry {
                id: "custom".into(),
                title: name.into(),
                detail: String::new(),
                source: Ok(custom),
            },
        ];
        c.fallback =
            crate::fallback::Policy::load(&serde_json::to_string(&[WHISPER]).unwrap()).unwrap();
        fail_preview(&mut rig, generation);
        Collision {
            controller: rig.controller,
            generation,
            queue,
            _folder: folder,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{local, pending};
    use super::*;
    use crate::local_models::{Entry, ModelKind, PARAFORMER, SENSEVOICE, WHISPER, WHISPER_TURBO};
    use recent_dictations::fixture::{SyntheticDictations, fail_preview};

    fn failed() -> (tempfile::TempDir, SyntheticDictations, u64, Receiver<Job>) {
        let (folder, mut rig, generation, queue) = pending();
        fail_preview(&mut rig, generation);
        (folder, rig, generation, queue)
    }

    fn scene_failure() -> (tempfile::TempDir, SyntheticDictations, u64, Receiver<Job>) {
        let (folder, mut rig, generation, queue) = pending();
        let c = &mut rig.controller;
        c.catalog.entries[0].id = PARAFORMER.into();
        for (id, kind) in [
            (WHISPER, ModelKind::Whisper),
            (SENSEVOICE, ModelKind::SenseVoice),
            (WHISPER_TURBO, ModelKind::WhisperTurbo),
        ] {
            c.catalog.entries.push(Entry {
                id: id.into(),
                title: id.into(),
                detail: String::new(),
                source: Ok(local(kind)),
            });
        }
        c.source_id = WHISPER.into();
        c.recorded_language = "ja".into();
        c.recorded_source = c.catalog.snapshot(SENSEVOICE).unwrap();
        c.gui_result_context = GuiResultContext::at_start(
            &c.recorded_source,
            &c.recorded_language,
            &c.catalog,
            SENSEVOICE,
            true,
        );
        c.fallback = crate::fallback::Policy::load(
            &serde_json::to_string(&[PARAFORMER, SENSEVOICE, WHISPER_TURBO, WHISPER]).unwrap(),
        )
        .unwrap();
        fail_preview(&mut rig, generation);
        rig.controller.language = "en".into();
        (folder, rig, generation, queue)
    }

    fn ids(choices: &[Choice]) -> Vec<&str> {
        choices.iter().map(|choice| choice.id.as_str()).collect()
    }

    fn first_draft() -> (
        tempfile::TempDir,
        SyntheticDictations,
        Receiver<Job>,
        Instant,
    ) {
        let (dir, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let first = c.retry_choices(generation).remove(0);
        let deadline = first.until;
        assert!(c.retry_choice_with_comparison(first, true));
        let job = queue.try_recv().unwrap();
        let next = job.generation;
        drop(job);
        rig.finish(next, " 你好👩🏽‍💻\n");
        assert!(queue.try_recv().is_err());
        assert!(rig.controller.comparison().is_none());
        assert_eq!(rig.controller.comparison_offer().unwrap().0, next);
        (dir, rig, queue, deadline)
    }

    #[test]
    fn comparison_requires_two_separately_confirmed_raw_results_and_exact_copy_receipts() {
        let (_folder, mut rig, queue, deadline) = first_draft();
        let c = &mut rig.controller;
        let first = c.state.generation();
        let previous = c.gui_dictation_receipt().unwrap();
        let (_dir, journal) = dictation_workflow_tests::trace_scope();
        c.gui_traces.bind(journal.clone());
        c.gui_traces.begin(first, Origin::Window, false);
        let mut choices = c.retry_choices(first);
        assert_eq!(ids(&choices), ["cloud"]);
        let choice = choices.remove(0);
        assert_eq!(choice.until, deadline);
        let stale = c.retry_choices(first).remove(0);
        assert!(c.retry_choice(choice));
        assert!(!c.retry_choice(stale));
        let job = queue.try_recv().unwrap();
        assert_eq!(job.retry_deadline.as_ref().unwrap().until, deadline);
        assert!(job.text_processing.is_none() && job.output.is_identity());
        let generation = job.generation;
        let path = job.recording.as_ref().unwrap().path().to_owned();
        drop(job);
        assert!(c.comparison().is_none() && !c.allow_delivery);
        rig.finish(generation, "您好👩🏽‍💻\n");
        let c = &mut rig.controller;
        assert!(!path.exists() && !c.has_retained_recording());
        assert!(c.retry_choices(generation).is_empty());
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.session, previous.session);
        assert_eq!(receipt.delivery, previous.delivery);
        assert_eq!(c.comparison().unwrap().first, " 你好👩🏽‍💻\n");
        assert!(c.list_recent_dictations(10).is_empty() && !c.has_latest_result());
        assert_eq!(
            c.copy_comparison(generation, true, |s| s == " 你好👩🏽‍💻\n"),
            Some(true)
        );
        assert_ne!(c.copied_final_generation, Some(generation));
        assert_eq!(c.copy_comparison(generation, false, |_| false), Some(false));
        assert_ne!(c.copied_final_generation, Some(generation));
        assert_eq!(
            c.copy_comparison(generation, false, |s| s == "您好👩🏽‍💻\n"),
            Some(true)
        );
        assert_eq!(c.copied_final_generation, Some(generation));
        assert_eq!(c.copy_comparison(first, true, |_| panic!("stale")), None);
        let events = journal
            .query(c.trace_id(generation).unwrap())
            .unwrap()
            .events;
        let copies: Vec<_> = events
            .into_iter()
            .filter_map(|row| match row.evidence {
                voiceport_control::trace::Evidence::Operation(TraceEvent::Copied {
                    kind,
                    outcome,
                }) => Some((row.generation, kind, outcome)),
                _ => None,
            })
            .collect();
        use voiceport_control::trace::{CopyKind, Outcome};
        assert_eq!(
            copies,
            [
                (first, CopyKind::Final, Outcome::Completed),
                (generation, CopyKind::Final, Outcome::Failed),
                (generation, CopyKind::Final, Outcome::Completed)
            ]
        );
        // The fixture has no streaming capture worker. Start a panel-only, non-streaming capture.
        c.source_id = "cloud".into();
        let (next, _) = rig.begin_without_history(false);
        assert_ne!(next, generation);
        assert!(rig.controller.comparison.is_none());
        assert_eq!(
            rig.controller
                .copy_comparison(generation, false, |_| panic!("cross-round")),
            None
        );
    }

    fn completed_pair() -> (tempfile::TempDir, SyntheticDictations, Receiver<Job>, u64) {
        let (dir, mut rig, queue, _) = first_draft();
        let c = &mut rig.controller;
        let choice = c.retry_choices(c.state.generation()).remove(0);
        assert!(c.retry_choice(choice));
        let old = queue.try_recv().unwrap().generation;
        rig.finish(old, "second");
        assert!(rig.controller.supplement().is_none());
        (dir, rig, queue, old)
    }

    #[test]
    fn rejected_gui_start_keeps_only_the_previous_visible_second_draft() {
        let (_dir, mut rig, queue, old) = completed_pair();
        let c = &mut rig.controller;
        c.reject_start("synthetic rejection");
        assert_ne!(c.state.generation(), old);
        assert!(c.comparison.is_none());
        assert_eq!(c.transcript, "second");
        assert_eq!(c.retained_gui_result().unwrap().receipt.generation, old);
        assert_eq!(c.copy_comparison(old, true, |_| panic!("stale copy")), None);
        rig.finish(old, "late");
        assert!(rig.controller.comparison.is_none());
        assert_eq!(rig.controller.transcript, "second");
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn pinned_start_drops_both_comparison_access_and_the_first_body_at_generation_change() {
        for permission in ["authorized", "denied"] {
            let (_dir, mut rig, queue, old) = completed_pair();
            let c = &mut rig.controller;
            assert_eq!(c.comparison().unwrap().first, " 你好👩🏽‍💻\n");
            assert!(
                c.start_pinned_with_permissions(
                    SessionSource::ChatGpt,
                    "invalid".into(),
                    false,
                    || panic!("rejected before allocation")
                )
                .is_none()
            );
            assert_eq!(c.state.generation(), old);
            assert!(c.comparison().is_some());
            let next = c
                .start_pinned_with_permissions(SessionSource::ChatGpt, "zh".into(), false, || {
                    (permission, "denied")
                })
                .unwrap();
            assert_ne!(next, old);
            assert!(c.comparison.is_none());
            assert!(c.comparison_offer().is_none());
            assert_eq!(c.copy_comparison(old, true, |_| panic!("stale copy")), None);
            c.poll_with_capture(
                |g| g == next,
                |_, _, g, local| {
                    assert_eq!(g, next);
                    assert!(local.is_none());
                    Ok(false)
                },
            );
            rig.finish(old, "late");
            let c = &rig.controller;
            assert!(c.comparison.is_none() && !c.has_recent_dictations());
            assert_eq!(c.state.generation(), next);
            if permission == "authorized" {
                assert_eq!(c.state.phase, Phase::Recording);
                assert!(c.transcript.is_empty() && c.visible_transcript.is_none());
            } else {
                assert_eq!(c.state.phase, Phase::Failed);
                assert_eq!(c.transcript, "second");
            }
            assert!(queue.try_recv().is_err());
        }
    }

    #[test]
    fn comparison_keeps_one_eligible_history_entry_and_never_persists_the_pair() {
        let target = ApplicationTarget {
            pid: 17,
            bundle: "com.example.Synthetic".into(),
        };
        let (_dir, mut rig, generation, queue) = fixture::pending_for_target(Some(&target));
        fail_preview(&mut rig, generation);
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        assert!(c.retry_choice_with_comparison(choice, true));
        let first = queue.try_recv().unwrap().generation;
        rig.finish(first, "first");
        let c = &mut rig.controller;
        let choice = c.retry_choices(first).remove(0);
        assert!(c.retry_choice(choice));
        let second = queue.try_recv().unwrap().generation;
        rig.finish(second, "second");
        let c = &rig.controller;
        let history = c.list_recent_dictations(10);
        assert_eq!(history.len(), 1);
        assert_eq!(
            c.read_recent_dictation(&history[0].id).as_deref(),
            Some("first")
        );
        assert_eq!(c.latest_result().unwrap().text, "second");
        assert_eq!(c.comparison().unwrap().first, "first");
    }

    #[test]
    fn comparison_cancel_and_expiry_release_the_same_lease_at_each_stage() {
        for stage in 0..3 {
            for expire in [false, true] {
                let (_folder, mut rig, generation, queue) = failed();
                let c = &mut rig.controller;
                let choice = c.retry_choices(generation).remove(0);
                let deadline = choice.until;
                let path = c.recording.as_ref().unwrap().path().to_owned();
                assert!(c.retry_choice_with_comparison(choice, true));
                let mut job = queue.try_recv().unwrap();
                if stage > 0 {
                    let next = job.generation;
                    drop(job);
                    rig.finish(next, "first");
                    let choice = rig.controller.retry_choices(next).remove(0);
                    if stage == 1 {
                        let c = &mut rig.controller;
                        if expire {
                            c.failed_retry.as_mut().unwrap().deadline.test_now =
                                Some(Arc::new(move || deadline));
                            assert!(!c.retry_choice(choice));
                        } else {
                            assert!(c.discard_gui_recording(next, &choice.recording).is_some());
                            assert!(!c.retry_choice(choice));
                        }
                        assert_eq!(c.transcript, "first");
                        assert!(!path.exists() && c.comparison().is_none());
                        assert!(queue.try_recv().is_err());
                        continue;
                    }
                    assert!(rig.controller.retry_choice(choice));
                    job = queue.try_recv().unwrap();
                }
                let c = &mut rig.controller;
                if expire {
                    c.failed_retry.as_mut().unwrap().deadline.test_now =
                        Some(Arc::new(move || deadline));
                    c.poll();
                } else {
                    c.cancel();
                }
                assert!(job.cancel.is_cancelled() && path.exists());
                let next = job.generation;
                drop(job);
                rig.finish(next, "late");
                let c = &rig.controller;
                assert!(
                    !path.exists() && c.comparison().is_none() && c.comparison_offer().is_none()
                );
                assert_ne!(c.transcript, "late");
            }
        }
    }

    #[test]
    fn comparison_never_uses_empty_or_failed_text_and_repeated_attempts_start_fresh() {
        let (_dir, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        let deadline = choice.until;
        assert!(c.retry_choice_with_comparison(choice, true));
        let next = queue.try_recv().unwrap().generation;
        fail_preview(&mut rig, next);
        let c = &mut rig.controller;
        let choice = c.retry_choices(next).remove(0);
        assert_eq!(choice.until, deadline);
        assert!(c.retry_choice(choice));
        let next = queue.try_recv().unwrap().generation;
        rig.finish(next, "ordinary");
        assert!(!rig.controller.has_retained_recording() && rig.controller.comparison().is_none());
        for body in ["", "  \n"] {
            let (_dir, mut rig, queue, _) = first_draft();
            let c = &mut rig.controller;
            let choice = c.retry_choices(c.state.generation()).remove(0);
            assert!(c.retry_choice(choice));
            let next = queue.try_recv().unwrap().generation;
            rig.finish(next, body);
            assert!(
                rig.controller.comparison().is_none() && !rig.controller.has_retained_recording()
            );
        }
        let (_dir, mut rig, queue, _) = first_draft();
        let c = &mut rig.controller;
        let choice = c.retry_choices(c.state.generation()).remove(0);
        assert!(c.retry_choice(choice));
        let next = queue.try_recv().unwrap().generation;
        fail_preview(&mut rig, next);
        assert!(rig.controller.comparison().is_none() && !rig.controller.has_retained_recording());
        assert_eq!(rig.controller.transcript, " 你好👩🏽‍💻\n");
    }

    #[test]
    fn only_original_gui_chatgpt_job_may_retry_a_connection_timeout() {
        let (_folder, mut rig, generation, queue) = pending();
        let c = &mut rig.controller;
        c.active = None; // Replace the fixture's placeholder with a production submission.
        c.recorded_source = SessionSource::ChatGpt;
        c.submit();
        let first = queue.try_recv().unwrap();
        assert!(first.retry_connection);
        let recording = first.recording.unwrap();
        fail_preview(&mut rig, generation);
        let c = &mut rig.controller;
        assert!(c.fallback_hint().contains("未配置"));
        c.retry();
        let manual = queue.try_recv().unwrap();
        assert!(!manual.retry_connection);
        assert!(Arc::ptr_eq(&recording, manual.recording.as_ref().unwrap()));
        assert!(!c.allow_delivery);
    }

    #[test]
    fn empty_order_keeps_catalog_order_and_missing_models_recover_their_rank() {
        let (_folder, mut rig, generation, queue) = scene_failure();
        let c = &mut rig.controller;
        let policy = std::mem::take(&mut c.fallback);
        assert_eq!(
            ids(&c.retry_choices(generation)),
            ["cloud", WHISPER, SENSEVOICE, WHISPER_TURBO]
        );
        c.fallback = policy;
        let mut choices = c.retry_choices(generation);
        assert_eq!(ids(&choices), [WHISPER_TURBO, WHISPER, "cloud", SENSEVOICE]);
        let stale = choices.remove(0);
        let index = c
            .catalog
            .entries
            .iter()
            .position(|e| e.id == WHISPER_TURBO)
            .unwrap();
        let saved = std::mem::replace(&mut c.catalog.entries[index].source, Err("missing".into()));
        assert!(!c.retry_choice(stale));
        assert_eq!(
            ids(&c.retry_choices(generation)),
            [WHISPER, "cloud", SENSEVOICE]
        );
        c.catalog.entries[index].source = saved;
        assert_eq!(
            ids(&c.retry_choices(generation)),
            [WHISPER_TURBO, WHISPER, "cloud", SENSEVOICE]
        );
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn successive_failures_rank_against_each_attempt_and_cli_restores_the_scene() {
        let (_folder, mut rig, mut generation, queue) = scene_failure();
        let original = rig.controller.recorded_source.clone();
        let bundle = Some("com.example.Editor".to_owned());
        rig.controller.gui_result_context.target_bundle_id = bundle.clone();
        for (expected, selected) in [
            ([WHISPER_TURBO, WHISPER, "cloud", SENSEVOICE], WHISPER_TURBO),
            ([SENSEVOICE, WHISPER, "cloud", WHISPER_TURBO], WHISPER),
        ] {
            let c = &mut rig.controller;
            let choices = c.retry_choices(generation);
            assert_eq!(ids(&choices), expected);
            assert!(queue.try_recv().is_err());
            let choice = choices
                .into_iter()
                .find(|choice| choice.id == selected)
                .unwrap();
            assert!(c.retry_choice(choice));
            let job = queue.try_recv().unwrap();
            assert_eq!(job.language, "ja");
            assert_eq!(c.gui_result_context.source_id, selected);
            assert_eq!(c.gui_result_context.target_bundle_id, bundle);
            assert_eq!(c.recorded_source, original);
            generation = job.generation;
            drop(job);
            fail_preview(&mut rig, generation);
        }
        let c = &mut rig.controller;
        assert_eq!(
            ids(&c.retry_choices(generation)),
            [SENSEVOICE, WHISPER_TURBO, "cloud", WHISPER]
        );
        assert_eq!(c.gui_retry_offer().unwrap(), (generation, &original, "ja"));
        c.retry();
        let job = queue.try_recv().unwrap();
        assert_eq!(job.source, original);
        assert_eq!(job.language, "ja");
        assert_eq!(c.gui_result_context.source_id, SENSEVOICE);
        assert_eq!(c.gui_result_context.target_bundle_id, bundle);
        assert_eq!(c.source_id, WHISPER);
        assert_eq!(c.language, "en");
        assert!(c.selected_retry_source().is_none());
    }

    #[test]
    fn same_origin_retry_checks_the_selected_snapshot_and_deadline() {
        for id in ["custom", "other"] {
            let mut fixture = fixture::same_origin();
            let generation = fixture.generation;
            let select = |c: &mut Controller| {
                c.retry_choices(generation)
                    .into_iter()
                    .find(|choice| choice.id == id)
                    .unwrap()
            };
            let c = &mut fixture.controller;
            let stale = select(c);
            let entry = c
                .catalog
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .unwrap();
            let Ok(SessionSource::Plugin(plugin)) = &mut entry.source else {
                unreachable!();
            };
            plugin.source.config.insert(
                "endpoint".into(),
                "https://example.invalid/changed?key=synthetic".into(),
            );
            assert!(!c.retry_choice(stale));
            fixture.assert_no_job();
            let c = &mut fixture.controller;
            let choice = select(c);
            let expected = choice.source.clone();
            assert!(c.retry_choice(choice));
            let job = fixture.queue.try_recv().unwrap();
            let SessionSource::Plugin(actual) = job.source else {
                unreachable!();
            };
            let SessionSource::Plugin(expected) = expected else {
                unreachable!();
            };
            assert_eq!(actual.source, expected.source);
            assert_eq!(actual.source.id, id);
            fixture.assert_no_job();

            let mut expired = fixture::same_origin();
            let choice = select(&mut expired.controller);
            let until = choice.until;
            expired
                .controller
                .failed_retry
                .as_mut()
                .unwrap()
                .deadline
                .test_now = Some(Arc::new(move || until));
            assert!(!expired.controller.retry_choice(choice));
            expired.assert_no_job();
        }
    }

    #[test]
    fn cancelling_the_picker_revokes_staged_choices_without_starting_a_job() {
        let (_folder, mut rig, generation, queue) = scene_failure();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        let path = c.recording.as_ref().unwrap().path().to_owned();
        assert!(
            c.discard_gui_recording(generation, &choice.recording)
                .is_some()
        );
        assert!(!path.exists());
        assert!(!c.retry_choice(choice));
        assert!(c.retry_choices(generation).is_empty());
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn confirmed_cleanup_starts_the_first_retention_window_only_after_release() {
        let (_folder, mut rig, generation, queue) = pending();
        let c = &mut rig.controller;
        let path = c.recording.as_ref().unwrap().path().to_owned();
        c.block_cleanup("synthetic plugin failure".into());
        assert!(c.failed_retry.is_none() && c.gui_failed_recording().is_none());
        let (sender, receiver) = mpsc::sync_channel(1);
        c.cleanup.as_mut().unwrap().observation = Some(receiver);
        sender.send(true).unwrap();
        c.poll();
        assert!(c.gui_failed_recording().is_some());
        let window = c.failed_retry.as_mut().unwrap();
        assert!(!window.kept && !window.expired());
        window.deadline.until = Instant::now();
        assert!(c.retry_choices(generation).is_empty());
        c.poll();
        assert!(!path.exists() && c.gui_failed_recording().is_none());
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn failed_selection_keeps_original_source_and_processing_for_cli_retry() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let original = c.recorded_source.clone();
        let original_context = c.gui_result_context.source.clone();
        let (policy, snapshot) = crate::text_processing::synthetic_policy();
        c.text_processing = policy;
        c.recorded_text_processing = Some(snapshot);
        c.workflows.output_rules.stop_phrase = Some(crate::dictation_output::StopPhrase::Chinese);
        c.recorded_output =
            Arc::new(OutputPipeline::compile(&[], c.workflows.output_rules).unwrap());
        let pipeline = c.recorded_output.clone();
        let choice = c.retry_choices(generation).remove(0);
        assert_ne!(choice.source, original);
        assert!(c.retry_choice(choice));
        let job = queue.try_recv().unwrap();
        assert!(job.source.is_local() && job.text_processing.is_none() && job.output.is_identity());
        let next = job.generation;
        let job_source = job.source.trace_source();
        drop(job);
        fail_preview(&mut rig, next);
        let c = &mut rig.controller;
        assert!(
            c.gui_result_context
                .source
                .as_ref()
                .unwrap()
                .contains("Local")
        );
        assert_eq!(c.transcription_failure(next).unwrap().source, job_source);
        assert_eq!(c.gui_retry_offer().unwrap(), (next, &original, "zh"));
        assert!(c.gui_retry_sends_text());
        c.retry();
        let job = queue.try_recv().unwrap();
        assert_eq!(job.source, original);
        assert!(job.text_processing.is_some() && Arc::ptr_eq(&job.output, &pipeline));
        assert_eq!(c.gui_result_context.source, original_context);
        assert!(!c.allow_delivery);
    }

    #[test]
    fn manual_retry_correction_uses_only_the_original_application() {
        const A: &str = "com.example.Editor";
        const B: &str = "com.example.Chat";
        for original in [Some(A), None] {
            let mut frontmost = ApplicationTarget {
                pid: 42,
                bundle: A.into(),
            };
            let (_folder, mut rig, generation, queue) =
                fixture::pending_for_target(original.map(|_| &frontmost));
            fail_preview(&mut rig, generation);
            assert_eq!(
                rig.controller
                    .gui_result_context
                    .target_bundle_id
                    .as_deref(),
                original
            );
            frontmost.bundle = B.into();
            let choice = rig.controller.retry_choices(generation).remove(0);
            assert!(rig.controller.retry_choice(choice));
            let job = queue.try_recv().unwrap();
            assert!(job.source.is_local() && job.output.is_identity());
            let next = job.generation;
            drop(job);
            rig.finish(next, "北经");
            let c = &mut rig.controller;
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.generation, next);
            assert_eq!(receipt.transcription, TranscriptionState::Completed);
            assert_eq!(receipt.delivery.submitted_operations, 0);
            let target = c.gui_result_context.target_bundle_id.as_deref();
            assert_eq!(target, original);
            let correction = crate::dictation_correction::add_correction(
                &c.workflows.rules,
                target,
                &c.transcript,
                Some("北京"),
            );
            if original.is_none() {
                assert!(correction.is_err());
                assert!(c.workflows.rules.is_empty());
                continue;
            }
            c.workflows.rules = correction.unwrap().unwrap();
            assert_eq!(c.workflows.rules[0].bundle_id.as_deref(), Some(A));
            for (app, expected) in [
                (Some(A), "北京"),
                (Some(frontmost.bundle.as_str()), "北经"),
                (None, "北经"),
            ] {
                let pipeline = c.workflows.output_for_target(true, Default::default(), app);
                assert_eq!(pipeline.process("北经").final_text(), expected);
            }
        }
    }

    #[test]
    fn manual_choice_reuses_sealed_audio_and_language_once_without_delivery_or_processing() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let (_dir, journal) = dictation_workflow_tests::trace_scope();
        c.gui_traces.bind(journal.clone());
        c.gui_traces.begin(generation, Origin::Window, false);
        let (policy, snapshot) = crate::text_processing::synthetic_policy();
        c.text_processing = policy;
        c.recorded_text_processing = Some(snapshot);
        let preferred = c.source_id.clone();
        c.workflows.output_rules.stop_phrase = Some(crate::dictation_output::StopPhrase::Chinese);
        c.recorded_output =
            Arc::new(OutputPipeline::compile(&[], c.workflows.output_rules).unwrap());
        let audio = Arc::downgrade(c.recording.as_ref().unwrap());
        let path = c.recording.as_ref().unwrap().path().to_owned();
        c.language = "ja".into();
        let mut choices = c.retry_choices(generation);
        assert_eq!(choices.len(), 2);
        let stale = choices.remove(1);
        let choice = choices.remove(0);
        let expected = choice.source.clone();
        assert!(c.retry_choice(choice));
        assert!(!c.retry_choice(stale));
        let job = queue.try_recv().unwrap();
        assert_eq!(job.source, expected);
        assert_eq!(job.language, "zh");
        assert!(audio.ptr_eq(&Arc::downgrade(job.recording.as_ref().unwrap())));
        assert!(
            job.incoming.is_none() && job.text_processing.is_none() && job.output.is_identity()
        );
        assert!(!job.incomplete && !c.allow_delivery);
        assert_eq!(c.source_id, preferred);
        assert!(queue.try_recv().is_err());
        let next = job.generation;
        assert_ne!(next, generation);
        drop(job);
        rig.finish(
            next,
            "原话，  不改写。听写结束。
",
        );
        let c = &rig.controller;
        assert_eq!(
            c.transcript,
            "原话，  不改写。听写结束。
"
        );
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.session, generation);
        assert_eq!(receipt.delivery.submitted_operations, 0);
        assert_eq!(receipt.block_reason, Some(BlockReason::RetryPanelOnly));
        assert!(!path.exists() && !c.has_recent_dictations());
        let events = journal.query(c.trace_id(next).unwrap()).unwrap().events;
        assert!(events.iter().any(|row| row.generation == next));
        assert!(!events.iter().any(|row| matches!(
            row.evidence,
            voiceport_control::trace::Evidence::Operation(TraceEvent::TextProcessingFailed { .. })
        )));
        assert!(!voiceport_control::trace::history::dictation(&events)[0].failed);
    }

    #[test]
    fn rejects_changed_source_replaced_audio_preview_and_prior_delivery() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        c.catalog.entries[0].source = Ok(SessionSource::ChatGpt);
        assert!(!c.retry_choice(choice));
        let choice = c.retry_choices(generation).remove(0);
        c.visible_transcript = Some(VisibleTranscript::Preview(generation));
        c.transcript = "partial".into();
        assert!(!c.retry_choice(choice));
        c.visible_transcript = None;
        c.gui_receipt
            .as_mut()
            .unwrap()
            .delivery
            .submitted_operations = 1;
        assert!(c.retry_choices(generation).is_empty());
        c.gui_receipt
            .as_mut()
            .unwrap()
            .delivery
            .submitted_operations = 0;
        let choice = c.retry_choices(generation).remove(0);
        std::fs::write(c.recording.as_ref().unwrap().path(), b"changed").unwrap();
        assert!(!c.retry_choice(choice));
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn reopening_picker_keeps_the_first_deadline_and_rejects_submission_at_expiry() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let path = c.recording.as_ref().unwrap().path().to_owned();
        let start = Instant::now();
        c.failed_retry.as_mut().unwrap().deadline.test_now = Some(Arc::new(move || start));
        let first = c.retry_choices(generation).remove(0);
        assert_eq!(first.until, start + Duration::from_secs(300));
        c.failed_retry.as_mut().unwrap().deadline.test_now =
            Some(Arc::new(move || first.until - Duration::from_millis(1)));
        let reopened = c.retry_choices(generation).remove(0);
        assert_eq!(reopened.until, first.until);
        assert!(path.exists());
        c.failed_retry.as_mut().unwrap().deadline.test_now = Some(Arc::new(move || first.until));
        assert!(!c.retry_choice(reopened));
        assert!(!path.exists() && !c.has_retained_recording());
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn retry_expiring_between_validation_and_enqueue_never_reaches_the_worker() {
        let (_folder, mut rig, _, queue) = failed();
        let c = &mut rig.controller;
        let path = c.recording.as_ref().unwrap().path().to_owned();
        c.failed_retry
            .as_mut()
            .unwrap()
            .deadline
            .expire_after_validation();
        c.retry();
        assert!(queue.try_recv().is_err());
        assert!(c.active.is_none() && !path.exists() && !c.has_retained_recording());
        assert_eq!(
            c.gui_dictation_receipt().unwrap().transcription,
            TranscriptionState::Cancelled
        );
    }

    #[test]
    fn retry_expiring_in_queue_is_cancelled_before_worker_start() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        let until = choice.until;
        let expired = Arc::new(AtomicBool::new(false));
        let clock = expired.clone();
        c.failed_retry.as_mut().unwrap().deadline.test_now = Some(Arc::new(move || {
            if clock.load(Ordering::Relaxed) {
                until
            } else {
                until - Duration::from_millis(1)
            }
        }));
        assert!(c.retry_choice(choice));
        let job = queue.try_recv().unwrap();
        assert!(job.source.is_local() && job.text_processing.is_none());
        let path = job.recording.as_ref().unwrap().path().to_owned();
        let cancel = job.cancel.clone();
        expired.store(true, Ordering::Relaxed);
        let worker = Worker::new().unwrap();
        worker.jobs.send(job).unwrap();
        let completion = worker.results.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(cancel.is_cancelled() && completion.processed.is_none());
        assert!(
            completion
                .result
                .as_ref()
                .err()
                .unwrap()
                .message
                .contains("已到期")
        );
        assert!(path.exists());
        c.worker = Some(worker);
        c.deferred_completion = Some(completion);
        c.poll();
        assert!(c.active.is_none() && !path.exists() && !c.has_retained_recording());
        assert_eq!(
            c.gui_dictation_receipt().unwrap().transcription,
            TranscriptionState::Cancelled
        );
    }

    #[test]
    fn retry_text_transport_respects_expiry_even_without_a_controller_poll() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for expired in [false, true] {
            let (_folder, mut rig, _, queue) = failed();
            let c = &mut rig.controller;
            let (policy, snapshot) = crate::text_processing::synthetic_policy();
            c.text_processing = policy;
            c.recorded_text_processing = Some(snapshot);
            let window = c.failed_retry.as_mut().unwrap();
            let until = window.deadline.until;
            let crossed = Arc::new(AtomicBool::new(false));
            let clock = crossed.clone();
            window.deadline.test_now = Some(Arc::new(move || {
                if clock.load(Ordering::Relaxed) {
                    until
                } else {
                    until - Duration::from_millis(1)
                }
            }));
            c.retry();
            let mut job = queue.try_recv().unwrap();
            crossed.store(expired, Ordering::Relaxed);
            let mut calls = 0;
            let processed = job.prepare_text("synthetic", |pending, generation, _, cancel| {
                pending.process_with(generation, cancel, |_| async {
                    calls += 1;
                    Ok("processed".into())
                })
            });
            assert_eq!(calls, usize::from(!expired));
            assert_eq!(job.cancel.is_cancelled(), expired);
            let generation = job.generation;
            drop(job);
            rig.finish(generation, "synthetic");
            assert_eq!(rig.controller.transcript == "synthetic", !expired);
            assert!(!rig.controller.has_retained_recording());
            assert!(!rig.controller.has_recent_dictations());
            let expected = if expired {
                Err(TextProcessingFailure::Cancelled)
            } else {
                Ok("processed".into())
            };
            assert_eq!(processed, Some(expected));
        }
    }

    #[test]
    fn expiry_revokes_staged_choices_and_releases_the_lease_without_extending_on_failure() {
        for keep in [false, true] {
            let (_folder, mut rig, generation, queue) = scene_failure();
            let c = &mut rig.controller;
            let path = c.recording.as_ref().unwrap().path().to_owned();
            let initial = c.failed_retry.as_ref().unwrap().deadline.until;
            if keep {
                let choice = c.retry_choices(generation).remove(0);
                let extended = c.failed_retry.as_ref().unwrap().deadline.until;
                assert!(extended > initial);
                assert!(c.retry_choice(choice));
                let next = queue.try_recv().unwrap().generation;
                fail_preview(&mut rig, next);
                assert_eq!(
                    rig.controller.failed_retry.as_ref().unwrap().deadline.until,
                    extended
                );
            }
            let c = &mut rig.controller;
            let choice = keep.then(|| c.retry_choices(c.state.generation()).remove(0));
            c.failed_retry.as_mut().unwrap().deadline.until = Instant::now();
            if let Some(choice) = choice {
                assert!(!c.retry_choice(choice));
            }
            c.poll();
            assert!(!path.exists() && !c.has_retained_recording() && !c.can_retry_recording());
            assert!(queue.try_recv().is_err());
        }
    }
    #[test]
    fn completion_rechecks_expiry_within_one_poll_before_releasing_the_job() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for crosses_deadline in [false, true] {
            let (_folder, mut rig, generation, queue) = failed();
            let c = &mut rig.controller;
            let choice = c.retry_choices(generation).remove(0);
            let until = choice.until;
            assert!(c.retry_choice(choice));
            let job = queue.try_recv().unwrap();
            let path = job.recording.as_ref().unwrap().path().to_owned();
            let generation = job.generation;
            let cancel = job.cancel.clone();
            drop(job);
            let first_read = AtomicBool::new(true);
            c.failed_retry.as_mut().unwrap().deadline.test_now = Some(Arc::new(move || {
                if first_read.swap(false, Ordering::Relaxed) || !crosses_deadline {
                    until - Duration::from_millis(1)
                } else {
                    until
                }
            }));
            rig.finish(generation, "retry result");
            let c = &rig.controller;
            assert!(c.active.is_none() && !path.exists() && !c.has_retained_recording());
            assert_eq!(cancel.is_cancelled(), crosses_deadline);
            assert_eq!(
                matches!(c.visible_transcript, Some(VisibleTranscript::Final(id)) if id == generation),
                !crosses_deadline
            );
            assert_eq!(c.transcript == "retry result", !crosses_deadline);
            assert_eq!(
                c.gui_dictation_receipt().unwrap().transcription,
                if crosses_deadline {
                    TranscriptionState::Cancelled
                } else {
                    TranscriptionState::Completed
                }
            );
        }
    }

    #[test]
    fn expiry_during_retry_cancels_and_waits_for_worker_release() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        let choice_deadline = choice.until;
        assert!(c.retry_choice(choice));
        let job = queue.try_recv().unwrap();
        let path = job.recording.as_ref().unwrap().path().to_owned();
        let next = job.generation;
        c.failed_retry.as_mut().unwrap().deadline.test_now =
            Some(Arc::new(move || choice_deadline));
        c.poll();
        assert!(job.cancel.is_cancelled() && path.exists());
        assert_eq!(c.state.phase, Phase::Stopping);
        drop(job);
        rig.finish(next, "late result");
        assert!(!path.exists() && !rig.controller.has_retained_recording());
        assert!(!rig.controller.has_latest_result());
        assert_ne!(rig.controller.transcript, "late result");
    }
    fn http_retry() -> (fixture::Collision, Job, GuiDictationReceipt) {
        let mut fixture = fixture::collision();
        let c = &mut fixture.controller;
        let entry = c
            .catalog
            .entries
            .iter_mut()
            .find(|e| e.id == "custom")
            .unwrap();
        let Ok(SessionSource::Plugin(plugin)) = &mut entry.source else {
            unreachable!()
        };
        plugin
            .source
            .config
            .insert("model".into(), "synthetic".into());
        let choice = c
            .retry_choices(fixture.generation)
            .into_iter()
            .find(|ch| ch.id == "custom")
            .unwrap();
        let original = c.gui_dictation_receipt().unwrap();
        assert!(c.retry_choice(choice));
        let job = fixture.queue.try_recv().unwrap();
        (fixture, job, original)
    }

    #[test]
    fn http_retry_expires_after_start_without_poll() {
        let (_fixture, mut job, _) = http_retry();
        job.start().unwrap();
        let deadline = job.retry_deadline.as_mut().unwrap();
        let until = deadline.until;
        deadline.test_now = Some(Arc::new(move || until));
        let SessionSource::Plugin(plugin) = &job.source else {
            unreachable!()
        };
        let result = plugin.execute(
            crate::plugin_runtime::sample(),
            &job.language,
            job.plugin_dispatch(),
            &job.custody,
        );
        assert!(result.unwrap_err().message.contains("已到期"));
        assert!(job.cancel.is_cancelled());
    }

    #[test]
    fn http_retry_worker_checks_expiry_and_preserves_the_original_receipt() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // One second of silence decodes in four packets of at most 4096 frames.
        // Clock reads occur at start, before opening, per packet, after conversion,
        // at execute and HTTP entry, then immediately before send.
        for expire_at in [1, 2, 4, 7, 10, usize::MAX] {
            let (mut fixture, mut job, original) = http_retry();
            let c = &mut fixture.controller;
            let path = job.recording.as_ref().unwrap().path().to_owned();
            let cancel = job.cancel.clone();
            let generation = job.generation;
            let deadline = job.retry_deadline.as_mut().unwrap();
            let until = deadline.until;
            let reads = Arc::new(AtomicUsize::new(0));
            let clock = reads.clone();
            deadline.test_now = Some(Arc::new(move || {
                if clock.fetch_add(1, Ordering::Relaxed) + 1 >= expire_at {
                    until
                } else {
                    until - Duration::from_millis(1)
                }
            }));
            c.failed_retry.as_mut().unwrap().deadline = deadline.clone();
            let worker = Worker::new().unwrap();
            worker.jobs.send(job).unwrap();
            let completion = worker.results.recv_timeout(Duration::from_secs(2)).unwrap();
            let expired = expire_at != usize::MAX;
            assert_eq!(reads.load(Ordering::Relaxed), expire_at.min(10));
            assert_eq!(cancel.is_cancelled(), expired);
            assert!(completion.processed.is_none() && path.exists());
            if expired {
                assert!(
                    completion
                        .result
                        .as_ref()
                        .unwrap_err()
                        .message
                        .contains("已到期")
                );
            } else {
                assert_eq!(completion.result.as_ref().unwrap(), "synthetic response");
            }
            c.worker = Some(worker);
            c.deferred_completion = Some(completion);
            c.poll();
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.session, original.session);
            assert_eq!(receipt.generation, generation);
            assert_ne!(receipt.generation, original.generation);
            assert_eq!(receipt.delivery, original.delivery);
            assert_eq!(receipt.method, original.method);
            assert_eq!(receipt.failure_stage, original.failure_stage);
            assert!(c.active.is_none() && !path.exists());
            if expired {
                assert_eq!(receipt.transcription, TranscriptionState::Cancelled);
                assert!(!c.has_latest_result());
            } else {
                assert_eq!(receipt.transcription, TranscriptionState::Completed);
                assert_eq!(receipt.block_reason, Some(BlockReason::RetryPanelOnly));
                assert_eq!(c.transcript, "synthetic response");
            }
        }
    }

    #[test]
    fn http_retry_cancelled_after_start_never_sends() {
        let (_fixture, job, _) = http_retry();
        job.start().unwrap();
        job.cancel.cancel();
        let SessionSource::Plugin(plugin) = &job.source else {
            unreachable!()
        };
        let result = plugin.transcribe(
            job.recording.as_ref().unwrap().path(),
            &job.language,
            job.plugin_dispatch(),
            &job.custody,
        );
        assert_eq!(result.unwrap_err().message, "转写已取消。");
    }
}
