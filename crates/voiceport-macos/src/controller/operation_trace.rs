//! Bind each trace to the generation which owns the evidence. GUI results and
//! workers keep their identity when a new attempt starts.
use std::collections::VecDeque;
use voiceport_control::trace::{
    DeliveryObservation, Event, Journal, Origin, Trace, TranscriptionFailure,
};

const RECENT_ATTEMPTS: usize = 256;

#[derive(Default)]
pub(super) struct GuiTraces {
    journal: Option<Journal>,
    attempts: VecDeque<Attempt>,
}

struct Attempt {
    trace: Trace,
    delivery: Option<(DeliveryObservation, bool)>,
    transcription_failure: Option<TranscriptionFailure>,
}

impl GuiTraces {
    pub(super) fn bind(&mut self, journal: Journal) {
        self.journal = Some(journal);
    }

    pub(super) fn journal(&self) -> Option<Journal> {
        self.journal.clone()
    }

    pub(super) fn begin(&mut self, generation: u64, origin: Origin, automatic: bool) {
        let trace = Trace::new(generation, self.journal());
        trace.trigger(origin, automatic);
        self.add(trace);
    }

    pub(super) fn continue_from(&mut self, previous: u64, generation: u64) {
        if let Some(trace) = self.get(previous) {
            self.add(trace.continuing(generation));
        }
    }

    pub(super) fn add(&mut self, trace: Trace) {
        if self.attempts.len() == RECENT_ATTEMPTS {
            self.attempts.pop_front();
        }
        self.attempts.push_back(Attempt {
            trace,
            delivery: None,
            transcription_failure: None,
        });
    }

    pub(super) fn get(&self, generation: u64) -> Option<&Trace> {
        self.attempts.iter().rev().find_map(|attempt| {
            (attempt.trace.generation() == generation).then_some(&attempt.trace)
        })
    }

    pub(super) fn record(&self, generation: u64, event: Event) {
        if let Some(trace) = self.get(generation) {
            trace.record(event);
        }
    }

    pub(super) fn record_failure(
        &mut self,
        generation: u64,
        failure: TranscriptionFailure,
        duration_ms: Option<u64>,
    ) {
        if let Some(attempt) = self
            .attempts
            .iter_mut()
            .rev()
            .find(|attempt| attempt.trace.generation() == generation)
            && attempt.transcription_failure.is_none()
        {
            attempt.transcription_failure = Some(failure);
            attempt.trace.record(Event::Transcription {
                state: voiceport_control::TranscriptionState::Failed,
                reason: Some(voiceport_control::DictationBlockReason::TranscriptionFailed),
                failure: Some(failure),
                duration_ms,
            });
        }
    }
    pub(super) fn failure(&self, generation: u64) -> Option<TranscriptionFailure> {
        self.attempts
            .iter()
            .rev()
            .find(|attempt| attempt.trace.generation() == generation)?
            .transcription_failure
    }

    pub(super) fn settled_delivery(&self, generation: u64) -> Option<DeliveryObservation> {
        let attempt = self
            .attempts
            .iter()
            .rev()
            .find(|a| a.trace.generation() == generation)?;
        let (observation, settled) = attempt.delivery?;
        settled.then_some(observation)
    }

    pub(super) fn observe_delivery(
        &mut self,
        generation: u64,
        observation: DeliveryObservation,
        settled: bool,
        duration_ms: Option<u64>,
    ) {
        let Some(attempt) = self
            .attempts
            .back_mut()
            .filter(|attempt| attempt.trace.generation() == generation)
        else {
            return;
        };
        let receipt = observation.receipt;
        let significant = if let Some((previous, was_settled)) = attempt.delivery {
            (settled && (!was_settled || observation != previous))
                || observation.guard != previous.guard
                || observation.check != previous.check
                || (receipt.stopped && !previous.receipt.stopped)
                || (receipt.submitted_operations > 0 && previous.receipt.submitted_operations == 0)
                || (receipt.confirmed_operations > 0 && previous.receipt.confirmed_operations == 0)
        } else {
            settled
                || observation.guard.is_some()
                || receipt.stopped
                || receipt.submitted_operations > 0
        };
        // Long finals can contain hundreds of segments. Persist first
        // submission, first confirmation, changes of guard, and settlement.
        if significant {
            attempt.trace.record(Event::Delivery {
                observation,
                settled,
                duration_ms,
            });
            attempt.delivery = Some((observation, settled));
        }
    }
}

#[cfg(all(test, debug_assertions))]
impl super::recent_dictations::fixture::SyntheticDictations {
    // The test thread cannot run AppKit delivery. Feed the settled receipt to
    // both production consumers before checking copy and history persistence.
    pub(crate) fn settle_synthetic_delivery(
        &mut self,
        journal: Journal,
        state: voiceport_control::DeliveryState,
    ) -> u64 {
        use voiceport_control::{
            DeliveryReceipt, DeliveryState,
            trace::{DeliveryGuard, DeliveryMethod},
        };
        self.controller.gui_traces.bind(journal);
        let (generation, target) = self.begin(true, false);
        self.finish(generation, "合成终稿");
        assert_eq!(target.borrow().writes, 0);
        let failed = state != DeliveryState::Confirmed;
        let receipt = DeliveryReceipt {
            state,
            submitted_operations: if state == DeliveryState::Uncertain {
                2
            } else {
                usize::from(state != DeliveryState::NotSent)
            },
            confirmed_operations: usize::from(state != DeliveryState::NotSent),
            stopped: failed,
        };
        let c = &mut self.controller;
        c.gui_receipt.as_mut().unwrap().delivery = receipt;
        c.gui_traces.observe_delivery(
            generation,
            DeliveryObservation {
                receipt,
                method: Some(DeliveryMethod::KeyboardFinal),
                guard: failed.then_some(DeliveryGuard::FocusElementChanged),
                check: None,
                route: None,
                progress: None,
            },
            true,
            None,
        );
        c.observe_recent_dictation();
        generation
    }
}

#[cfg(test)]
mod tests {
    #[cfg(debug_assertions)]
    #[test]
    fn copying_the_visible_result_preserves_delivery_failure_and_counts() {
        use super::super::{
            dictation_workflow_tests::trace_scope, recent_dictations::fixture::SyntheticDictations,
        };
        use voiceport_control::{
            DeliveryState,
            trace::{CopyKind, Evidence, Outcome, history},
        };
        for state in [
            DeliveryState::Confirmed,
            DeliveryState::Uncertain,
            DeliveryState::PartiallySent,
            DeliveryState::NotSent,
        ] {
            let (_dir, journal) = trace_scope();
            let mut rig = SyntheticDictations::new();
            let generation = rig.settle_synthetic_delivery(journal.clone(), state);
            let c = &mut rig.controller;
            let failed = state != DeliveryState::Confirmed;
            let receipt = c.gui_dictation_receipt().unwrap().delivery;
            let id = c.trace_id(generation).unwrap();
            let before = history::dictation(&journal.query(id).unwrap().events);
            assert_eq!(
                c.copy_latest_with(|text| {
                    assert_eq!(text, "合成终稿");
                    false
                })
                .error
                .unwrap()
                .code,
                "clipboard_error"
            );
            let first = history::dictation(&journal.query(id).unwrap().events);
            assert!(first[0].failed);
            assert_eq!(first[0].copy, Some((CopyKind::Final, Outcome::Failed)));
            assert_eq!(first[0].stage, if failed { "delivery" } else { "copied" });
            assert_eq!(c.gui_dictation_receipt().unwrap().delivery, receipt);
            assert!(
                c.copy_latest_with(|text| text == "合成终稿")
                    .error
                    .is_none()
            );
            assert_eq!(c.gui_dictation_receipt().unwrap().delivery, receipt);
            let events = journal.query(id).unwrap().events;
            let copies: Vec<_> = events
                .iter()
                .filter_map(|row| match row.evidence {
                    Evidence::Operation(super::Event::Copied { kind, outcome }) => {
                        Some((row.generation, kind, outcome))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                copies,
                [
                    (generation, CopyKind::Final, Outcome::Failed),
                    (generation, CopyKind::Final, Outcome::Completed)
                ]
            );
            let after = history::dictation(&events);
            assert_eq!(after[0].copy, Some((CopyKind::Final, Outcome::Completed)));
            assert_eq!(after[0].failed, failed);
            if failed {
                assert_eq!(after[0].stage, "delivery");
                assert_eq!(after[0].outcome, before[0].outcome);
                assert_eq!(after[0].reason, Some("focus_element_changed"));
            } else {
                assert_eq!(after[0].stage, "copied");
            }
        }
    }

    #[test]
    fn delivery_milestones_follow_the_live_generation_and_copy_follows_the_result() {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use voiceport_control::{
            DeliveryReceipt, DeliveryState,
            trace::{
                CopyKind, DeliveryCheck, DeliveryGuard, DeliveryMethod, DeliveryProgress, Evidence,
                Outcome,
            },
        };

        let scope = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let mut traces = GuiTraces::default();
        traces.bind(Journal::for_socket_in(
            &scope.path().join("control.sock"),
            &scope.path().join("diagnostics"),
        ));
        let journal = traces.journal().unwrap();
        traces.begin(11, Origin::Shortcut, true);
        let id = traces.get(11).unwrap().id();
        let mut observation = DeliveryObservation {
            receipt: DeliveryReceipt::default(),
            method: Some(DeliveryMethod::KeyboardFinal),
            route: None,
            progress: None,
            guard: None,
            check: None,
        };
        traces.observe_delivery(11, observation, false, None);
        observation.receipt.submitted(true);
        traces.observe_delivery(11, observation, false, None);
        traces.observe_delivery(11, observation, false, None);
        observation.receipt.confirmed();
        traces.observe_delivery(11, observation, false, None);
        observation.receipt.submitted(true);
        observation.receipt.stop();
        observation.guard = Some(DeliveryGuard::FocusElementChanged);
        observation.check = Some(DeliveryCheck::Readback);
        traces.observe_delivery(11, observation, true, Some(51));
        traces.observe_delivery(11, observation, true, Some(53));

        traces.continue_from(11, 12);
        assert_eq!(traces.get(12).unwrap().id(), id);
        traces.record(12, Event::TranscriptionStarted);
        let mut terminal = DeliveryObservation {
            receipt: DeliveryReceipt::default(),
            method: Some(DeliveryMethod::Terminal),
            route: None,
            progress: None,
            guard: None,
            check: None,
        };
        for n in 1..=500 {
            terminal.receipt.submitted(false);
            terminal.progress = Some(DeliveryProgress {
                expected_utf16: Some(10_000),
                submitted_utf16: n * 20,
                ..Default::default()
            });
            traces.observe_delivery(12, terminal, n == 500, None);
        }
        traces.begin(13, Origin::Menu, true);
        let adjacent = traces.get(13).unwrap().id();
        assert_ne!(adjacent, id);
        traces.observe_delivery(11, observation, true, Some(54));
        traces.record(
            11,
            Event::Copied {
                kind: CopyKind::Final,
                outcome: Outcome::Completed,
            },
        );

        let report = journal.query(id).unwrap();
        assert_eq!(
            report
                .events
                .iter()
                .map(|row| row.generation)
                .collect::<Vec<_>>(),
            [11, 11, 11, 11, 12, 12, 12, 11]
        );
        assert_eq!(
            report.events[6].evidence,
            Evidence::Operation(Event::Delivery {
                observation: terminal,
                settled: true,
                duration_ms: None,
            })
        );
        let final_receipt = DeliveryReceipt {
            submitted_operations: 2,
            confirmed_operations: 1,
            stopped: true,
            state: DeliveryState::Uncertain,
        };
        assert_eq!(observation.receipt, final_receipt);
        assert_eq!(
            report.events[3].evidence,
            Evidence::Operation(Event::Delivery {
                observation,
                settled: true,
                duration_ms: Some(51),
            })
        );
        assert_eq!(journal.query(adjacent).unwrap().events.len(), 1);
    }
}

#[cfg(test)]
mod operations_tests {
    #[test]
    fn manual_copy_records_its_fixed_route_without_text_or_clipboard() {
        use std::os::unix::fs::PermissionsExt;
        use voiceport_control::trace::operations::{
            CopyRoute, Event, Journal, Operation, Outcome as OperationOutcome,
        };
        let scope = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let socket = scope.path().join("control.sock");
        let journal = Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
        let mut controller = crate::controller::Controller::new();
        controller.bind_operation_journal(journal.clone());
        controller.record_manual_copy(CopyRoute::DictationPage);
        let records = journal.records().unwrap();
        assert_eq!(records.len(), 2);
        assert!(
            records
                .iter()
                .all(|row| row.operation == Operation::ManualCopy)
        );
        assert!(matches!(records[0].event, Event::Started { .. }));
        assert!(matches!(
            records[1].event,
            Event::Copy {
                route: CopyRoute::DictationPage,
                outcome: OperationOutcome::Completed,
                reason: None,
                source: None,
            }
        ));
        let saved = std::fs::read_to_string(journal.current_path()).unwrap();
        assert!(!saved.contains("PRIVATE"));
    }
}
