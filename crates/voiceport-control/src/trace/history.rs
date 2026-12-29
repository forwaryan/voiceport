//! Compact, content-free summaries of retained trace journals for local viewers.
use super::{
    CaptureEvent, CaptureFailure, CaptureStage, CopyKind, DeliveryCheck, DeliveryGuard,
    DeliveryTarget, DictationBlockReason, Event, Evidence, Outcome, Record, ResultKind,
    TextProcessingFailure, TraceId, TranscriptionFailure, TranscriptionState,
    operations::{
        Event as OperationEvent, Outcome as OperationOutcome, Record as OperationRecord,
        Stage as OperationStage,
    },
    update::{
        CheckResult, DownloadRoute, Event as UpdateEvent, Failure as UpdateFailure, LookupFailure,
        Record as UpdateRecord, TransferOutcome, TransferStage,
    },
};
use crate::DeliveryState;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub trace_id: TraceId,
    pub kind: &'static str,
    pub operation: &'static str,
    pub started_unix_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub stage: &'static str,
    pub outcome: &'static str,
    pub failed: bool,
    pub reason: Option<&'static str>,
    pub target: Option<&'static str>,
    pub transcription_failure: Option<TranscriptionFailure>,
    pub copy: Option<(CopyKind, Outcome)>,
    pub text_processing_http_status: Option<u16>,
}

impl Entry {
    fn new(trace_id: TraceId, kind: &'static str, operation: &'static str) -> Self {
        Self {
            trace_id,
            kind,
            operation,
            started_unix_ms: None,
            elapsed_ms: 0,
            stage: "unknown",
            outcome: "unknown",
            failed: false,
            reason: None,
            target: None,
            transcription_failure: None,
            copy: None,
            text_processing_http_status: None,
        }
    }
}

pub fn dictation(records: &[Record]) -> Vec<Entry> {
    let mut entries: Vec<(usize, u64, Entry)> = Vec::new();
    let mut index: HashMap<TraceId, usize> = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        if matches!(
            record.evidence,
            Evidence::Operation(
                Event::OverlayHidden { .. }
                    | Event::ClipboardTargetCaptured { .. }
                    | Event::CaptureProgress { .. }
            )
        ) {
            continue; // Supplementary evidence does not change the operation stage or outcome.
        }
        let slot = *index.entry(record.attempt).or_insert_with(|| {
            entries.push((
                position,
                record.generation,
                Entry::new(record.attempt, "dictation", "dictation"),
            ));
            entries.len() - 1
        });
        let (latest, generation, entry) = &mut entries[slot];
        // A result can still be copied after a newer retry has started.
        if record.generation < *generation {
            continue;
        }
        if record.generation > *generation {
            *generation = record.generation;
            let started = entry.started_unix_ms;
            *entry = Entry::new(record.attempt, "dictation", "dictation");
            entry.started_unix_ms = started;
        }
        *latest = position;
        entry.elapsed_ms = entry.elapsed_ms.max(record.elapsed_ms);
        match record.evidence {
            Evidence::Operation(event) => apply_dictation_event(entry, event),
            Evidence::Capture(capture) => {
                let stage = capture_stage(capture.stage);
                match capture.event {
                    CaptureEvent::Failure => {
                        entry.stage = "capture_failure";
                        entry.outcome = capture_failure(capture.outcome);
                        entry.failed = true;
                        entry.reason = Some(stage);
                    }
                    CaptureEvent::Released => {
                        // A capture fault is recorded before the lane release.
                        // Release only proves cleanup; it must not hide the fault.
                        if !(entry.failed
                            && matches!(entry.stage, "capture_failure" | "capture_sealed"))
                        {
                            entry.stage = "capture_released";
                            entry.outcome = "released";
                            entry.failed = false;
                            entry.reason = None;
                        }
                    }
                }
            }
        }
        entry.failed |= entry.transcription_failure.is_some();
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    entries.into_iter().map(|(_, _, entry)| entry).collect()
}

fn apply_dictation_event(entry: &mut Entry, event: Event) {
    match event {
        Event::Triggered { unix_ms, .. } => {
            entry.stage = "triggered";
            entry.outcome = "started";
            entry.failed = false;
            entry.reason = None;
            if unix_ms.is_some() {
                entry.started_unix_ms = unix_ms;
            }
        }
        Event::OverlayHidden { .. }
        | Event::ClipboardTargetCaptured { .. }
        | Event::CaptureProgress { .. } => {}
        Event::StopRequested { .. } => {
            entry.stage = "stop_requested";
            entry.outcome = "stopping";
            entry.failed = false;
            entry.reason = None;
        }
        Event::CancelRequested => {
            entry.stage = "cancel_requested";
            entry.outcome = "cancelled";
            entry.failed = false;
            entry.reason = None;
        }
        Event::CaptureStarted => {
            entry.stage = "capture_started";
            entry.outcome = "recording";
            entry.failed = false;
            entry.reason = None;
        }
        // A failed seal and a skipped transcription describe the same opening fault.
        Event::CaptureSealed {
            outcome: Outcome::Failed,
            ..
        }
        | Event::Transcription {
            state: TranscriptionState::NotStarted,
            reason: Some(DictationBlockReason::CaptureFailed),
            ..
        } if entry.stage == "capture_failure" => {}
        Event::CaptureSealed {
            outcome: Outcome::Completed,
            ..
        } if entry.stage == "text_processing" => {}
        Event::CaptureSealed { outcome, .. } => {
            entry.stage = "capture_sealed";
            entry.outcome = outcome_name(outcome);
            entry.failed = outcome == Outcome::Failed;
            entry.reason = None;
        }
        Event::TranscriptionStarted => {
            entry.stage = "transcription_started";
            entry.outcome = "transcribing";
            entry.failed = false;
            entry.reason = None;
        }
        // The controller can cancel transcription and settle delivery before
        // the worker journals its retry. Keep the evidence without reopening it.
        Event::ConnectionRetry { .. }
            if entry.outcome == "cancelled" || entry.stage == "delivery" => {}
        Event::ConnectionRetry { .. } => {
            entry.stage = "connection_retry";
            entry.outcome = "retrying";
            entry.failed = false;
            entry.reason = Some("timeout");
        }
        Event::RetryRequested { incomplete } => {
            entry.transcription_failure = None;
            entry.stage = "retry_requested";
            entry.outcome = "retrying";
            entry.failed = false;
            entry.reason = incomplete.then_some("incomplete");
        }
        Event::RecoveryAvailable { incomplete } => {
            entry.stage = "recovery_available";
            entry.outcome = "retained";
            entry.failed = false;
            entry.reason = incomplete.then_some("incomplete");
        }
        Event::Transcription {
            state,
            reason,
            failure,
            ..
        } => {
            entry.transcription_failure = failure.filter(|_| state == TranscriptionState::Failed);
            entry.stage = "transcription";
            entry.outcome = transcription_state(state);
            entry.failed = state == TranscriptionState::Failed;
            entry.reason = reason.map(block_reason);
        }
        Event::ResultReady { kind } => {
            entry.stage = "result_ready";
            entry.outcome = result_kind(kind);
            entry.failed = false;
            entry.reason = None;
        }
        Event::TextProcessingFailed { failure } => {
            entry.stage = "text_processing";
            entry.outcome = "failed";
            entry.failed = true;
            entry.text_processing_http_status = None;
            entry.reason = Some(match failure {
                TextProcessingFailure::Http { http_status } => {
                    entry.text_processing_http_status = Some(http_status);
                    "http"
                }
                TextProcessingFailure::Timeout => "timeout",
                TextProcessingFailure::Transport => "transport",
                TextProcessingFailure::Refused => "refused",
                TextProcessingFailure::InvalidResponse => "invalid_response",
                TextProcessingFailure::Credentials => "credentials",
                TextProcessingFailure::InputLimit => "input_limit",
                TextProcessingFailure::CaptureUnconfirmed => "capture_unconfirmed",
                TextProcessingFailure::Cancelled => "cancelled",
                TextProcessingFailure::Local => "local",
            });
        }
        // A zero-write receipt describes the fallback to the panel.
        Event::Delivery { observation, .. }
            if entry.stage == "text_processing"
                && observation.receipt.submitted_operations == 0 => {}
        Event::DeliveryStarted => {
            entry.stage = "delivery_started";
            entry.outcome = "delivering";
            entry.failed = false;
            entry.reason = None;
        }
        Event::Delivery { observation, .. } => {
            entry.stage = "delivery";
            entry.outcome = delivery_state(observation.receipt.state, observation.receipt.stopped);
            entry.failed = matches!(
                observation.receipt.state,
                DeliveryState::PartiallySent | DeliveryState::Uncertain
            ) || (observation.receipt.stopped
                && observation.receipt.state == DeliveryState::NotSent);
            entry.reason = observation
                .guard
                .map(delivery_guard)
                .or_else(|| observation.check.map(delivery_check));
            if let Some(route) = observation.route {
                entry.target = Some(delivery_target(route.target));
            }
        }
        Event::Copied { kind, outcome } => {
            entry.copy = Some((kind, outcome));
            // A clipboard failure and a later successful retry both belong to
            // the copy action. Neither resolves an earlier delivery or processing fault.
            if entry.failed && matches!(entry.stage, "delivery" | "text_processing") {
                return;
            }
            entry.stage = "copied";
            entry.outcome = outcome_name(outcome);
            entry.failed = outcome == Outcome::Failed;
            entry.reason = Some(copy_kind(kind));
        }
    }
}

pub fn operations(records: &[OperationRecord]) -> Vec<Entry> {
    let mut entries: Vec<(usize, Entry)> = Vec::new();
    let mut index: HashMap<TraceId, usize> = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        let operation = record.operation.as_str();
        let slot = *index.entry(record.trace_id).or_insert_with(|| {
            entries.push((
                position,
                Entry::new(record.trace_id, "operations", operation),
            ));
            entries.len() - 1
        });
        entries[slot].0 = position;
        let entry = &mut entries[slot].1;
        entry.operation = operation;
        entry.elapsed_ms = entry.elapsed_ms.max(record.elapsed_ms);
        apply_operation_event(entry, &record.event);
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    entries.into_iter().map(|(_, entry)| entry).collect()
}

fn apply_operation_event(entry: &mut Entry, event: &OperationEvent) {
    match event {
        OperationEvent::Started { route, unix_ms, .. } => {
            entry.stage = "started";
            entry.outcome = "started";
            entry.failed = false;
            entry.reason = None;
            if unix_ms.is_some() {
                entry.started_unix_ms = *unix_ms;
            }
            if let Some(route) = route {
                entry.target = Some(route.as_str());
            }
        }
        OperationEvent::Stage {
            stage,
            route,
            reason,
            ..
        } => {
            entry.stage = stage.as_str();
            entry.outcome = operation_stage_outcome(*stage);
            entry.failed = *stage == OperationStage::CleanupPending
                || matches!(reason, Some(super::operations::Reason::CleanupPending));
            entry.reason = reason.map(|reason| reason.as_str());
            if let Some(route) = route {
                entry.target = Some(route.as_str());
            }
        }
        OperationEvent::Finished {
            outcome,
            stage,
            reason,
            counts,
            ..
        } => {
            // The last probe may have passed even when the batch failed.
            if entry.operation == "source_test" && counts.is_some_and(|c| c.total > 1) {
                entry.target = None;
            }
            entry.stage = stage.map(OperationStage::as_str).unwrap_or("finished");
            entry.outcome = operation_outcome(*outcome);
            entry.failed = matches!(
                outcome,
                OperationOutcome::Failed
                    | OperationOutcome::TimedOut
                    | OperationOutcome::CleanupPending
            );
            entry.reason = reason.map(|reason| reason.as_str());
        }
        // An export without a transcript is a consequence of the failed job.
        OperationEvent::Export {
            batch: false,
            outcome: OperationOutcome::Failed,
            reason: Some(super::operations::Reason::InvalidState),
        } if entry.failed => {}
        OperationEvent::Export {
            outcome, reason, ..
        } => {
            entry.stage = "exported";
            entry.outcome = operation_outcome(*outcome);
            entry.failed = *outcome == OperationOutcome::Failed;
            entry.reason = reason.map(|reason| reason.as_str());
        }
        OperationEvent::Probe {
            route,
            outcome,
            reason,
            ..
        } => {
            entry.stage = "probed";
            entry.outcome = operation_outcome(*outcome);
            entry.failed = matches!(
                outcome,
                OperationOutcome::Failed | OperationOutcome::TimedOut
            );
            entry.reason = reason.map(|reason| reason.as_str());
            entry.target = Some(route.as_str());
        }
        OperationEvent::Copy {
            route,
            outcome,
            reason,
            ..
        } => {
            entry.stage = "copied";
            entry.outcome = operation_outcome(*outcome);
            entry.failed = *outcome == OperationOutcome::Failed;
            entry.reason = reason.map(|reason| reason.as_str());
            entry.target = Some(route.as_str());
        }
    }
}

fn operation_stage_outcome(stage: OperationStage) -> &'static str {
    match stage {
        OperationStage::Preparing => "preparing",
        OperationStage::Working => "working",
        OperationStage::Exporting => "exporting",
        OperationStage::Ready => "ready",
        OperationStage::Waiting => "waiting",
        OperationStage::Recording => "recording",
        OperationStage::Transcribing => "transcribing",
        OperationStage::Stopping => "stopping",
        OperationStage::Opening => "opening",
        OperationStage::Admitting => "admitting",
        OperationStage::CheckingInput => "checking_input",
        OperationStage::Revalidated => "revalidated",
        OperationStage::Queued => "queued",
        OperationStage::Probing => "probing",
        OperationStage::CleanupPending => "cleanup_pending",
        OperationStage::Cancelling => "cancelling",
        OperationStage::Recovering => "recovering",
        OperationStage::Recovered => "recovered",
        OperationStage::Retrying => "retrying",
        OperationStage::Closed => "closed",
    }
}

fn operation_outcome(outcome: OperationOutcome) -> &'static str {
    outcome.as_str()
}

pub fn update(records: &[UpdateRecord]) -> Vec<Entry> {
    let mut entries: Vec<(usize, Entry)> = Vec::new();
    let mut index: HashMap<TraceId, usize> = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        let slot = *index.entry(record.trace_id).or_insert_with(|| {
            entries.push((position, Entry::new(record.trace_id, "update", "update")));
            entries.len() - 1
        });
        entries[slot].0 = position;
        let entry = &mut entries[slot].1;
        entry.elapsed_ms = entry.elapsed_ms.max(record.elapsed_ms);
        apply_update_event(entry, &record.event);
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    entries.into_iter().map(|(_, entry)| entry).collect()
}

fn apply_update_event(entry: &mut Entry, event: &UpdateEvent) {
    match event {
        UpdateEvent::Started { unix_ms, .. } => {
            entry.operation = "check";
            entry.stage = "started";
            entry.outcome = "started";
            entry.failed = false;
            entry.reason = None;
            entry.started_unix_ms = *unix_ms;
        }
        UpdateEvent::Checked {
            outcome, reason, ..
        } => {
            entry.stage = "checked";
            entry.outcome = check_result(*outcome);
            entry.failed = matches!(
                outcome,
                CheckResult::LookupFailed
                    | CheckResult::UnsupportedInstallation
                    | CheckResult::WorkerUnavailable
                    | CheckResult::Interrupted
            );
            entry.reason = if matches!(outcome, CheckResult::LookupFailed) {
                Some(reason.map(lookup_failure).unwrap_or("unknown"))
            } else {
                None
            };
        }
        UpdateEvent::DownloadStarted { unix_ms, .. } => {
            entry.operation = "download";
            entry.stage = "download_started";
            entry.outcome = "started";
            entry.failed = false;
            entry.reason = None;
            entry.started_unix_ms = *unix_ms;
        }
        UpdateEvent::InstallStarted { unix_ms, .. } => {
            entry.operation = "install";
            entry.stage = "install_started";
            entry.outcome = "started";
            entry.failed = false;
            entry.reason = None;
            entry.started_unix_ms = *unix_ms;
        }
        UpdateEvent::Transfer {
            route,
            stage,
            outcome,
            ..
        } => {
            entry.stage = "transfer";
            entry.outcome = outcome
                .map(transfer_outcome)
                .unwrap_or_else(|| transfer_stage(*stage));
            entry.failed =
                outcome.is_some_and(|outcome| !matches!(outcome, TransferOutcome::Received));
            // The attempt outcome already names the failure; a completed transfer
            // or later phase must not keep a stale stage in the reason column.
            entry.reason = None;
            entry.target = Some(download_route(*route));
        }
        UpdateEvent::VerificationStarted => {
            entry.stage = "verification_started";
            entry.outcome = "verifying";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::DigestVerified => {
            entry.stage = "digest_verified";
            entry.outcome = "verified";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::Ready => {
            entry.stage = "ready";
            entry.outcome = "ready";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::WaitingForInstall => {
            entry.stage = "waiting_for_install";
            entry.outcome = "waiting";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::AutoInstallCancelled { .. } => {
            entry.stage = "auto_install_cancelled";
            entry.outcome = "cancelled";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::InstallDeferred => {
            entry.stage = "install_deferred";
            entry.outcome = "deferred";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::InstallBlocked => {
            entry.stage = "install_blocked";
            entry.outcome = "blocked";
            entry.failed = true;
            entry.reason = None;
        }
        UpdateEvent::Handoff => {
            entry.stage = "handoff";
            entry.outcome = "handoff";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::HelperStarted => {
            entry.stage = "helper_started";
            entry.outcome = "helper_started";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::Shutdown { acknowledged } => {
            entry.stage = "shutdown";
            entry.outcome = if *acknowledged {
                "acknowledged"
            } else {
                "unacknowledged"
            };
            entry.failed = !*acknowledged;
            entry.reason = None;
        }
        UpdateEvent::OldProcessExited => {
            entry.stage = "old_process_exited";
            entry.outcome = "exited";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::Replaced => {
            entry.stage = "replaced";
            entry.outcome = "replaced";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::LaunchRequested => {
            entry.stage = "launch_requested";
            entry.outcome = "requested";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::LaunchUncertain => {
            entry.stage = "launch_uncertain";
            entry.outcome = "uncertain";
            entry.failed = true;
            entry.reason = None;
        }
        UpdateEvent::RestartConfirmed => {
            entry.stage = "restart_confirmed";
            entry.outcome = "confirmed";
            entry.failed = false;
            entry.reason = None;
        }
        UpdateEvent::RestartUnconfirmed => {
            entry.stage = "restart_unconfirmed";
            entry.outcome = "unconfirmed";
            entry.failed = true;
            entry.reason = None;
        }
        UpdateEvent::RollbackRestored => {
            entry.stage = "rollback_restored";
            entry.outcome = "rolled_back";
            entry.failed = true;
            entry.reason = None;
        }
        UpdateEvent::Failed { reason } => {
            entry.stage = "failed";
            entry.outcome = "failed";
            entry.failed = true;
            entry.reason = Some(update_failure(*reason));
        }
    }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Completed => "completed",
        Outcome::Failed => "failed",
        Outcome::Cancelled => "cancelled",
        Outcome::Retained => "retained",
    }
}

fn transcription_state(state: TranscriptionState) -> &'static str {
    match state {
        TranscriptionState::NotStarted => "not_started",
        TranscriptionState::Pending => "pending",
        TranscriptionState::Completed => "completed",
        TranscriptionState::Empty => "empty",
        TranscriptionState::Failed => "failed",
        TranscriptionState::Cancelled => "cancelled",
    }
}

fn block_reason(reason: DictationBlockReason) -> &'static str {
    match reason {
        DictationBlockReason::PanelOnly => "panel_only",
        DictationBlockReason::RetryPanelOnly => "retry_panel_only",
        DictationBlockReason::InterruptedPanelOnly => "interrupted_panel_only",
        DictationBlockReason::StartRejected => "start_rejected",
        DictationBlockReason::SourceUnavailable => "source_unavailable",
        DictationBlockReason::UnsupportedLanguage => "unsupported_language",
        DictationBlockReason::MicrophoneDenied => "microphone_denied",
        DictationBlockReason::CaptureFailed => "capture_failed",
        DictationBlockReason::TranscriptionFailed => "transcription_failed",
        DictationBlockReason::EmptyTranscript => "empty_transcript",
        DictationBlockReason::Cancelled => "cancelled",
    }
}

fn result_kind(kind: ResultKind) -> &'static str {
    match kind {
        ResultKind::Final => "final",
        ResultKind::Incomplete => "incomplete",
        ResultKind::Retry => "retry",
    }
}

fn copy_kind(kind: CopyKind) -> &'static str {
    match kind {
        CopyKind::Final => "final",
        CopyKind::Incomplete => "incomplete",
        CopyKind::Raw => "raw",
    }
}

fn delivery_state(state: DeliveryState, stopped: bool) -> &'static str {
    match (state, stopped) {
        (DeliveryState::NotSent, true) => "stopped",
        (DeliveryState::NotSent, false) => "not_sent",
        (DeliveryState::Waiting, _) => "waiting",
        (DeliveryState::AwaitingConfirmation, _) => "awaiting_confirmation",
        (DeliveryState::PartiallySent, _) => "partially_sent",
        (DeliveryState::Confirmed, _) => "confirmed",
        (DeliveryState::Submitted, _) => "submitted",
        (DeliveryState::Uncertain, _) => "uncertain",
    }
}

fn delivery_guard(guard: DeliveryGuard) -> &'static str {
    match guard {
        DeliveryGuard::MainThread => "main_thread",
        DeliveryGuard::Accessibility => "accessibility",
        DeliveryGuard::SecureInput => "secure_input",
        DeliveryGuard::Application => "application",
        DeliveryGuard::FocusUnknown => "focus_unknown",
        DeliveryGuard::FocusRead => "focus_read",
        DeliveryGuard::FocusReadCannotComplete => "focus_read_cannot_complete",
        DeliveryGuard::FocusApplicationChanged => "focus_application_changed",
        DeliveryGuard::MenuRestoreExpired => "menu_restore_expired",
        DeliveryGuard::FocusElementChanged => "focus_element_changed",
        DeliveryGuard::AcceptanceTarget => "acceptance_target",
        DeliveryGuard::AcceptanceEmpty => "acceptance_empty",
        DeliveryGuard::Role => "role",
        DeliveryGuard::Sensitive => "sensitive",
        DeliveryGuard::Disabled => "disabled",
        DeliveryGuard::Writable => "writable",
        DeliveryGuard::Content => "content",
        DeliveryGuard::Selection => "selection",
        DeliveryGuard::Ownership => "ownership",
        DeliveryGuard::Readback => "readback",
        DeliveryGuard::Write => "write",
        DeliveryGuard::Monitor => "monitor",
        DeliveryGuard::UserInput => "user_input",
        DeliveryGuard::Revision => "revision",
        DeliveryGuard::Event => "event",
        DeliveryGuard::Menu => "menu",
        DeliveryGuard::Clipboard => "clipboard",
        DeliveryGuard::ClipboardChanged => "clipboard_changed",
        DeliveryGuard::Modifiers => "modifiers",
        DeliveryGuard::PasteRequest => "paste_request",
        DeliveryGuard::Ended => "ended",
        DeliveryGuard::Unknown => "unknown",
    }
}

fn delivery_check(check: DeliveryCheck) -> &'static str {
    match check {
        DeliveryCheck::TargetCapture => "target_capture",
        DeliveryCheck::MenuFocusRestore => "menu_focus_restore",
        DeliveryCheck::PreWrite => "pre_write",
        DeliveryCheck::Readiness => "readiness",
        DeliveryCheck::Submission => "submission",
        DeliveryCheck::Readback => "readback",
        DeliveryCheck::Unknown => "unknown",
    }
}

fn delivery_target(target: DeliveryTarget) -> &'static str {
    match target {
        DeliveryTarget::Terminal => "terminal",
        DeliveryTarget::AmbiguousWebField => "ambiguous_web_field",
        DeliveryTarget::WebEditor => "web_editor",
        DeliveryTarget::AppEditor => "app_editor",
    }
}

fn capture_stage(stage: CaptureStage) -> &'static str {
    match stage {
        CaptureStage::Permission => "permission",
        CaptureStage::Opening => "opening",
        CaptureStage::InputNode => "input_node",
        CaptureStage::Starting => "starting",
        CaptureStage::FirstFrame => "first_frame",
        CaptureStage::Recording => "recording",
        CaptureStage::CheckingInput => "checking_input",
        CaptureStage::Recovering => "recovering",
        CaptureStage::Stopping => "stopping",
        CaptureStage::Releasing => "releasing",
        CaptureStage::Released => "released",
    }
}

fn capture_failure(failure: CaptureFailure) -> &'static str {
    match failure {
        CaptureFailure::Timeout => "timeout",
        CaptureFailure::Failed => "failed",
        CaptureFailure::Denied => "denied",
    }
}

fn check_result(result: CheckResult) -> &'static str {
    match result {
        CheckResult::UpdateAvailable => "update_available",
        CheckResult::UpToDate => "up_to_date",
        CheckResult::LocalNewer => "local_newer",
        CheckResult::Incompatible => "incompatible",
        CheckResult::UnsupportedInstallation => "unsupported_installation",
        CheckResult::WorkerUnavailable => "worker_unavailable",
        CheckResult::Interrupted => "interrupted",
        CheckResult::LookupFailed => "lookup_failed",
    }
}

fn lookup_failure(reason: LookupFailure) -> &'static str {
    match reason {
        LookupFailure::Network => "network",
        LookupFailure::Timeout => "timeout",
        LookupFailure::HttpStatus => "http_status",
        LookupFailure::Parse => "parse",
        LookupFailure::Cli => "cli",
        LookupFailure::Unknown => "unknown",
    }
}

fn download_route(route: DownloadRoute) -> &'static str {
    match route {
        DownloadRoute::Release => "release",
        DownloadRoute::AssetApi => "asset_api",
        DownloadRoute::GithubCli => "github_cli",
    }
}

fn transfer_stage(stage: TransferStage) -> &'static str {
    match stage {
        TransferStage::AttemptStarted => "attempt_started",
        TransferStage::ResponseReceived => "response_received",
        TransferStage::CliStarted => "cli_started",
        TransferStage::FirstBody => "first_body",
        TransferStage::Progress => "progress",
        TransferStage::Stalled => "stalled",
        TransferStage::Resumed => "resumed",
        TransferStage::BodyComplete => "body_complete",
        TransferStage::CliExited => "cli_exited",
        TransferStage::CliExitFailed => "cli_exit_failed",
        TransferStage::AttemptFinished => "attempt_finished",
    }
}

fn transfer_outcome(outcome: TransferOutcome) -> &'static str {
    match outcome {
        TransferOutcome::Received => "received",
        TransferOutcome::TimedOut => "timed_out",
        TransferOutcome::Connection => "connection",
        TransferOutcome::Deadline => "deadline",
        TransferOutcome::Restricted => "restricted",
        TransferOutcome::RateLimited => "rate_limited",
        TransferOutcome::Response => "response",
        TransferOutcome::InvalidAsset => "invalid_asset",
        TransferOutcome::CliFailure => "cli_failure",
    }
}

fn update_failure(failure: UpdateFailure) -> &'static str {
    match failure {
        UpdateFailure::WorkerUnavailable => "worker_unavailable",
        UpdateFailure::Interrupted => "interrupted",
        UpdateFailure::Preparation => "preparation",
        UpdateFailure::Transfer => "transfer",
        UpdateFailure::Length => "length",
        UpdateFailure::Verification => "verification",
        UpdateFailure::Staging => "staging",
        UpdateFailure::Extraction => "extraction",
        UpdateFailure::PackagePreflight => "package_preflight",
        UpdateFailure::InstallationIdentity => "installation_identity",
        UpdateFailure::Handoff => "handoff",
        UpdateFailure::Installation => "installation",
        UpdateFailure::ManualRecovery => "manual_recovery",
    }
}

#[cfg(test)]
mod tests;
