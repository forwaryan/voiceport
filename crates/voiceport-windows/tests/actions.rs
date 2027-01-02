use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use voiceport_windows::{
    Job, Recording,
    actions::{Action, Actions, ManualClipboard},
    executor::{Executor, FailureKind, Service, ServiceFailure},
};
struct Sink {
    copies: Vec<String>,
    fail: bool,
}
impl ManualClipboard for Sink {
    fn copy(&mut self, s: &str) -> Result<(), String> {
        if self.fail {
            return Err("synthetic error".into());
        }
        self.copies.push(s.into());
        Ok(())
    }
}
#[test]
fn user_copy_only_after_current_result_and_failed_copy_retains_it() {
    let d = tempfile::tempdir().unwrap();
    let mut ui = Actions::default();
    let mut sink = Sink {
        copies: vec![],
        fail: false,
    };
    for action in [Action::Copy, Action::Start, Action::Stop, Action::Retry] {
        assert!(!ui.act(action, &mut sink));
    }
    assert!(sink.copies.is_empty());
    let path = d.path().join("owned.wav");
    let job = ui
        .admit_finalized(Recording::caller_owned(
            std::fs::File::create_new(&path).unwrap(),
            path,
            Some("zh".into()),
        ))
        .unwrap();
    ui.complete(job, Ok("raw\ntext".into()));
    assert!(ui.can_copy());
    sink.fail = true;
    ui.act(Action::Copy, &mut sink);
    assert!(ui.can_copy());
    sink.fail = false;
    ui.act(Action::Copy, &mut sink);
    assert_eq!(sink.copies, ["raw\ntext"]);
    ui.act(Action::Cancel, &mut sink);
    assert!(!ui.can_copy());
    ui.act(Action::Copy, &mut sink);
    assert_eq!(sink.copies.len(), 1);
}
#[test]
fn failure_hint_follows_failure_kind_and_clears_on_new_work_success_or_cancel() {
    let d = tempfile::tempdir().unwrap();
    let mut sink = Sink {
        copies: vec![],
        fail: false,
    };
    let mut ui = Actions::default();
    let recording = |name: &str| {
        let path = d.path().join(name);
        Recording::caller_owned(std::fs::File::create_new(&path).unwrap(), path, None)
    };
    assert_eq!(ui.failure_hint(), None);
    let job = ui.admit_finalized(recording("auth.wav")).unwrap();
    ui.complete_with(job, Err(FailureKind::InvalidCredentials));
    assert!(ui.failure_hint().unwrap().contains("codex login"));
    let job = ui.admit_finalized(recording("ok.wav")).unwrap();
    assert_eq!(ui.failure_hint(), None);
    ui.complete_with(job, Ok("ok".into()));
    assert_eq!(ui.failure_hint(), None);
    let job = ui.admit_finalized(recording("net.wav")).unwrap();
    ui.complete_with(job, Err(FailureKind::Network));
    assert!(ui.failure_hint().unwrap().contains("系统代理"));
    ui.act(Action::Cancel, &mut sink);
    assert_eq!(ui.failure_hint(), None);
    let job = ui.admit_finalized(recording("large.wav")).unwrap();
    ui.complete_with(job, Ok("x".repeat(1_000_001)));
    assert!(ui.failure_hint().unwrap().contains("过长"));
    assert_eq!(ui.can_copy(), false);
}
#[test]
fn exit_keeps_actions_responsive_until_ticket_drop_and_ignores_late_text() {
    let d = tempfile::tempdir().unwrap();
    let mut ui = Actions::default();
    let path = d.path().join("owned.wav");
    let job = ui
        .admit_finalized(Recording::caller_owned(
            std::fs::File::create_new(&path).unwrap(),
            path.clone(),
            None,
        ))
        .unwrap();
    let mut sink = Sink {
        copies: vec![],
        fail: false,
    };
    assert!(!ui.act(Action::Exit, &mut sink));
    assert!(job.cancelled());
    assert!(!ui.act(Action::Poll, &mut sink));
    assert!(!ui.can_copy());
    ui.complete(job, Ok("late text".into()));
    assert!(ui.act(Action::Poll, &mut sink));
    assert!(path.exists());
    assert!(!ui.can_copy());
    assert!(sink.copies.is_empty());
}
#[test]
fn coalesced_exit_and_cancel_override_queued_copy() {
    for control in [3, 6] {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("owned.wav");
        let mut ui = Actions::default();
        let job = ui
            .admit_finalized(Recording::caller_owned(
                std::fs::File::create_new(&path).unwrap(),
                path,
                None,
            ))
            .unwrap();
        ui.complete(job, Ok("private text".into()));
        let mut sink = Sink {
            copies: vec![],
            fail: false,
        };
        ui.dispatch((1 << control) | (1 << 4), &mut sink);
        assert!(sink.copies.is_empty());
        assert!(!ui.can_copy());
    }
}
#[test]
fn ordinary_cancel_poll_recovers_after_completion_or_drop_without_extra_cancel() {
    // Both public polling paths, and both ways of releasing a unique ticket.
    for dispatch in [false, true] {
        for complete in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let mut ui = Actions::default();
            let mut sink = Sink {
                copies: vec![],
                fail: false,
            };
            let recording = |name: &str| {
                let path = d.path().join(name);
                Recording::caller_owned(
                    std::fs::File::create_new(&path).unwrap(),
                    path,
                    Some("zh".into()),
                )
            };
            let poll = |ui: &mut Actions, sink: &mut Sink| {
                if dispatch {
                    ui.dispatch(1 << 7, sink)
                } else {
                    ui.act(Action::Poll, sink)
                }
            };
            for _ in 0..3 {
                assert!(!poll(&mut ui, &mut sink));
            }
            let job = ui.admit_finalized(recording("old.wav")).unwrap();
            assert!(!ui.act(Action::Cancel, &mut sink));
            assert!(!ui.act(Action::Cancel, &mut sink));
            assert!(job.cancelled());
            for n in 0..8 {
                assert!(!poll(&mut ui, &mut sink));
                assert!(matches!(
                    ui.admit_finalized(recording(&format!("blocked-{n}.wav"))),
                    Err(voiceport_windows::Refused::Busy)
                ));
                assert_eq!(ui.status, "Cancelled; waiting for service stop");
            }
            if complete {
                ui.complete(job, Ok("late text must not copy".into()));
            } else {
                drop(job);
            }
            for _ in 0..8 {
                assert!(!poll(&mut ui, &mut sink));
            }
            assert_eq!(ui.status, "Cancelled; service stopped");
            assert!(!ui.can_copy());
            assert!(!ui.act(Action::Copy, &mut sink));
            assert!(sink.copies.is_empty());
            let next = ui.admit_finalized(recording("new.wav")).unwrap();
            ui.complete(next, Ok("current\nraw".into()));
            let status = ui.status.clone();
            for _ in 0..8 {
                assert!(!poll(&mut ui, &mut sink));
            }
            assert!(ui.can_copy());
            assert_eq!(ui.status, status);
            ui.act(Action::Copy, &mut sink);
            assert_eq!(sink.copies, ["current\nraw"]);
            assert!(d.path().join("old.wav").exists());
            let active = ui.admit_finalized(recording("exit.wav")).unwrap();
            for _ in 0..3 {
                assert!(!ui.act(Action::Exit, &mut sink));
                assert!(!poll(&mut ui, &mut sink));
            }
            drop(active);
            for _ in 0..3 {
                assert!(poll(&mut ui, &mut sink));
                assert!(ui.act(Action::Exit, &mut sink));
            }
            assert!(matches!(
                ui.admit_finalized(recording("closed.wav")),
                Err(voiceport_windows::Refused::Closed)
            ));
            assert!(!ui.can_copy());
        }
    }
}
#[test]
fn operations_trace_records_fixed_events_without_text_or_clipboard() {
    use voiceport_control::trace::operations::{
        CopyRoute, Event, Journal, Operation, Outcome as TraceOutcome, Reason, Route, Stage,
    };
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let journal = Journal::for_socket_in(&root.join("ipc/control.sock"), &root.join("diagnostics"));
    let mut ui = Actions::default();
    ui.bind_operations(journal.clone());
    let mut sink = Sink {
        copies: vec![],
        fail: false,
    };
    let recording = |name: &str| {
        let path = d.path().join(name);
        Recording::caller_owned(
            std::fs::File::create_new(&path).unwrap(),
            path,
            Some("zh".into()),
        )
    };
    let job = ui.admit_finalized(recording("secret-name.wav")).unwrap();
    ui.complete(job, Ok("PRIVATE transcript text".into()));
    let id = ui.trace_id().unwrap();
    let report = journal.query(id).unwrap();
    assert!(report.start_retained);
    assert!(matches!(
        &report.events[0].event,
        Event::Started {
            route: Some(Route::WindowsDesktop),
            ..
        }
    ));
    assert!(matches!(
        &report.events[1].event,
        Event::Stage {
            stage: Stage::Queued,
            ..
        }
    ));
    assert!(matches!(
        &report.events[2].event,
        Event::Stage {
            stage: Stage::Ready,
            ..
        }
    ));
    assert!(matches!(
        &report.events[3].event,
        Event::Finished {
            outcome: TraceOutcome::Completed,
            ..
        }
    ));

    sink.fail = true;
    ui.act(Action::Copy, &mut sink);
    sink.fail = false;
    ui.act(Action::Copy, &mut sink);
    let copies: Vec<_> = journal
        .records()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.operation == Operation::ManualCopy && matches!(row.event, Event::Copy { .. })
        })
        .collect();
    assert_eq!(copies.len(), 2);
    assert!(matches!(
        &copies[0].event,
        Event::Copy {
            route: CopyRoute::WindowsTray,
            outcome: TraceOutcome::Failed,
            reason: Some(Reason::ClipboardUnavailable),
            source: Some(source),
        } if *source == id
    ));
    assert!(matches!(
        &copies[1].event,
        Event::Copy {
            route: CopyRoute::WindowsTray,
            outcome: TraceOutcome::Completed,
            reason: None,
            source: Some(source),
        } if *source == id
    ));

    let job = ui.admit_finalized(recording("failed.wav")).unwrap();
    ui.complete(job, Err(()));
    let failed = ui.trace_id().unwrap();
    assert_ne!(failed, id);
    let report = journal.query(failed).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::Finished {
            outcome: TraceOutcome::Failed,
            reason: Some(Reason::TranscriptionFailed),
            ..
        }
    ));

    let job = ui.admit_finalized(recording("cancelled.wav")).unwrap();
    ui.act(Action::Cancel, &mut sink);
    drop(job);
    assert!(!ui.act(Action::Poll, &mut sink));
    let cancelled = ui.trace_id().unwrap();
    let report = journal.query(cancelled).unwrap();
    assert!(report.events.iter().any(|row| matches!(
        row.event,
        Event::Stage {
            stage: Stage::Cancelling,
            ..
        }
    )));
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::Finished {
            outcome: TraceOutcome::Cancelled,
            reason: Some(Reason::UserCancelled),
            ..
        }
    ));

    let saved = std::fs::read_to_string(journal.current_path()).unwrap();
    for private in ["PRIVATE", "secret-name", "\"zh\"", "raw\\ntext"] {
        assert!(!saved.contains(private), "leaked {private}");
    }
    assert_eq!(
        Journal::for_socket_in(&root.join("other/control.sock"), &root.join("diagnostics"),)
            .query(id)
            .unwrap_err()
            .error
            .unwrap()
            .code,
        "not_found"
    );
}

struct SequenceService {
    calls: AtomicUsize,
}
impl Service for SequenceService {
    fn run(&self, _: &Job) -> Result<String, ServiceFailure> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(ServiceFailure::default())
        } else {
            Ok("retry text".into())
        }
    }
}
fn wait_for(ui: &mut Actions, sink: &mut Sink, ready: impl Fn(&Actions) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(ui) {
        ui.act(Action::Poll, sink);
        assert!(Instant::now() < deadline, "actions did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn operations_trace_orders_queued_transcribing_and_retry() {
    use voiceport_control::trace::operations::{
        Event, Journal, Outcome as TraceOutcome, Reason, Stage,
    };
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let journal = Journal::for_socket_in(&root.join("ipc/control.sock"), &root.join("diagnostics"));
    let service = Arc::new(SequenceService {
        calls: AtomicUsize::new(0),
    });
    let mut ui = Actions::with_executor(Executor::new(service.clone()));
    ui.bind_operations(journal.clone());
    let mut sink = Sink {
        copies: vec![],
        fail: false,
    };
    let path = root.join("order.wav");
    ui.submit_finalized(Recording::caller_owned(
        std::fs::File::create_new(&path).unwrap(),
        path,
        Some("zh".into()),
    ))
    .unwrap();
    wait_for(&mut ui, &mut sink, Actions::can_retry);
    let id = ui.trace_id().unwrap();
    let report = journal.query(id).unwrap();
    let stages: Vec<_> = report
        .events
        .iter()
        .filter_map(|row| match row.event {
            Event::Stage { stage, .. } => Some(stage),
            _ => None,
        })
        .collect();
    assert_eq!(stages, [Stage::Queued, Stage::Transcribing]);
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::Finished {
            outcome: TraceOutcome::Failed,
            reason: Some(Reason::TranscriptionFailed),
            ..
        }
    ));

    ui.act(Action::Retry, &mut sink);
    wait_for(&mut ui, &mut sink, Actions::can_copy);
    assert_eq!(ui.trace_id().unwrap(), id);
    let report = journal.query(id).unwrap();
    assert!(matches!(
        report.events[4].event,
        Event::Stage {
            stage: Stage::Retrying,
            ..
        }
    ));
    assert!(matches!(
        report.events[5].event,
        Event::Stage {
            stage: Stage::Queued,
            ..
        }
    ));
    assert!(matches!(
        report.events[6].event,
        Event::Stage {
            stage: Stage::Transcribing,
            ..
        }
    ));
    assert!(matches!(
        report.events[7].event,
        Event::Stage {
            stage: Stage::Ready,
            ..
        }
    ));
    assert!(matches!(
        report.events[8].event,
        Event::Finished {
            outcome: TraceOutcome::Completed,
            ..
        }
    ));
    let saved = std::fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("retry text"));
}
