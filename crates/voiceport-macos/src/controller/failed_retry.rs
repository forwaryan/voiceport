//! A retry owns the same sealed recording and language, but a new transcription generation.
use super::*;
use std::sync::Weak;

pub(super) struct Retention {
    until: Instant,
    kept: bool,
}

impl Retention {
    pub(super) fn new() -> Self {
        Self {
            until: Instant::now() + Duration::from_secs(60),
            kept: false,
        }
    }

    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.until
    }
}

pub(crate) struct Choice {
    pub(crate) title: String,
    pub(crate) source: SessionSource,
    pub(crate) language: String,
    id: String,
    generation: u64,
    recording: Weak<Recording>,
}

impl Controller {
    pub(super) fn poll_failed_retry(&mut self) {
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

    pub(crate) fn retry_choices(&mut self, generation: u64) -> Vec<Choice> {
        let Some((current, recording)) = self.gui_failed_recording() else {
            return Vec::new();
        };
        if generation != current
            || !self.complete_failure()
            || recording.verify_playback_file().is_err()
        {
            return Vec::new();
        }
        let recording = Arc::downgrade(recording);
        let Some(window) = &mut self.failed_retry else {
            return Vec::new();
        };
        if window.expired() {
            return Vec::new();
        }
        if !window.kept {
            window.kept = true;
            window.until = Instant::now() + Duration::from_secs(300);
        }
        self.playback.stop();
        self.catalog.entries.iter().filter_map(|entry| {
            let source = entry.current().ok()?;
            if matches!(source, SessionSource::Local(model) if !model.kind.supports_language(&self.recorded_language)) {
                return None;
            }
            Some(Choice {
                title: entry.title.clone(),
                source: source.clone(),
                language: self.recorded_language.clone(),
                id: entry.id.clone(),
                generation,
                recording: recording.clone(),
            })
        }).collect()
    }

    pub(crate) fn retry_choice(&mut self, choice: Choice) -> bool {
        let Some((current, recording)) = self.gui_failed_recording() else {
            return false;
        };
        if current != choice.generation
            || !choice.recording.ptr_eq(&Arc::downgrade(recording))
            || !self.complete_failure()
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
        if !self.can_retry_recording() || recording.verify_playback_file().is_err() {
            return false;
        }
        let mut context =
            GuiResultContext::at_start(&source, &choice.language, &self.catalog, &choice.id, false);
        context.target = self.gui_result_context.target.take();
        context.without_history = self.gui_result_context.without_history;
        if context.without_history
            && let Some(title) = &mut context.source
        {
            title.push_str(" · 本轮不留历史");
        }
        self.gui_result_context = context;
        self.recorded_source = source;
        self.recorded_app_assets = None;
        self.recorded_text_processing = None;
        self.recorded_output = Arc::default();
        self.recorded_menu = None;
        self.retry_retained(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_models::{Entry, Model, ModelKind};
    use recent_dictations::fixture::{SyntheticDictations, fail_preview};

    fn failed() -> (tempfile::TempDir, SyntheticDictations, u64, Receiver<Job>) {
        let mut rig = SyntheticDictations::new();
        let (generation, _) = rig.begin_without_history(false);
        let folder = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::at(
            folder
                .path()
                .canonicalize()
                .unwrap()
                .join(crate::storage::NAMESPACE),
        );
        let audio = storage.create_recording().unwrap();
        std::fs::write(audio.path(), b"synthetic").unwrap();
        audio.secure_audio_file().unwrap();
        audio.validate_finalized().unwrap();
        rig.controller.recording = Some(Arc::new(audio));
        fail_preview(&mut rig, generation);
        let c = &mut rig.controller;
        let (jobs, queue) = mpsc::sync_channel(1);
        c.worker.as_mut().unwrap().jobs = jobs;
        let local = |kind| {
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
        };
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

    #[test]
    fn manual_choice_reuses_sealed_audio_and_language_once_without_delivery_or_processing() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let preferred = c.source_id.clone();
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
            "原话，  不改写。
",
        );
        let c = &rig.controller;
        assert_eq!(
            c.transcript,
            "原话，  不改写。
"
        );
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.session, generation);
        assert_eq!(receipt.delivery.submitted_operations, 0);
        assert_eq!(receipt.block_reason, Some(BlockReason::RetryPanelOnly));
        assert!(!path.exists() && !c.has_recent_dictations());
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
    fn expiry_revokes_staged_choices_and_releases_the_lease_without_extending_on_failure() {
        for keep in [false, true] {
            let (_folder, mut rig, generation, queue) = failed();
            let c = &mut rig.controller;
            let path = c.recording.as_ref().unwrap().path().to_owned();
            let initial = c.failed_retry.as_ref().unwrap().until;
            if keep {
                let choice = c.retry_choices(generation).remove(0);
                let extended = c.failed_retry.as_ref().unwrap().until;
                assert!(extended > initial);
                assert!(c.retry_choice(choice));
                let next = queue.try_recv().unwrap().generation;
                fail_preview(&mut rig, next);
                assert_eq!(
                    rig.controller.failed_retry.as_ref().unwrap().until,
                    extended
                );
            }
            let c = &mut rig.controller;
            let choice = keep.then(|| c.retry_choices(c.state.generation()).remove(0));
            c.failed_retry.as_mut().unwrap().until = Instant::now();
            if let Some(choice) = choice {
                assert!(!c.retry_choice(choice));
            }
            c.poll();
            assert!(!path.exists() && !c.has_retained_recording() && !c.can_retry_recording());
            assert!(queue.try_recv().is_err());
        }
    }
    #[test]
    fn expiry_during_retry_cancels_and_waits_for_worker_release() {
        let (_folder, mut rig, generation, queue) = failed();
        let c = &mut rig.controller;
        let choice = c.retry_choices(generation).remove(0);
        assert!(c.retry_choice(choice));
        let job = queue.try_recv().unwrap();
        let path = job.recording.as_ref().unwrap().path().to_owned();
        let next = job.generation;
        c.failed_retry.as_mut().unwrap().until = Instant::now();
        c.poll();
        assert!(job.cancel.is_cancelled() && path.exists());
        assert_eq!(c.state.phase, Phase::Stopping);
        drop(job);
        rig.finish(next, "late result");
        assert!(!path.exists() && !rig.controller.has_retained_recording());
        assert!(!rig.controller.has_latest_result());
        assert_ne!(rig.controller.transcript, "late result");
    }
}
