//! Update diagnostics have their own retention budget and accept no free text.
use super::TraceId;
use crate::Response;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

const SCHEMA: u8 = 1;

#[cfg(test)]
mod tests;

/// Keep version fields safe even when reading damaged or foreign journal rows.
#[derive(Debug, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Version(String);

impl TryFrom<String> for Version {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let mut parts = value.split('.');
        for _ in 0..3 {
            let part = parts.next().ok_or("missing component")?;
            if part.parse::<u32>().is_err()
                || !part.bytes().all(|b| b.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return Err("invalid component");
            }
        }
        if parts.next().is_some() {
            return Err("extra component");
        }
        Ok(Self(value))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    AutomaticCheck,
    ManualCheck,
    CliCheck,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    UpdateAvailable,
    UpToDate,
    LocalNewer,
    Incompatible,
    UnsupportedInstallation,
    WorkerUnavailable,
    Interrupted,
    LookupFailed,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStage {
    FirstBody,
    Progress,
    Stalled,
    Resumed,
    BodyComplete,
    CliExited,
    Received,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    WorkerUnavailable,
    Interrupted,
    Preparation,
    Verification,
    Handoff,
    Installation,
    ManualRecovery,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started {
        origin: Origin,
        current_version: Option<Version>,
    },
    Checked {
        outcome: CheckResult,
        latest_version: Option<Version>,
    },
    DownloadStarted {
        current_version: Option<Version>,
        target_version: Option<Version>,
        check_id: Option<TraceId>,
        retry_of: Option<TraceId>,
    },
    InstallStarted {
        target_version: Option<Version>,
        download_id: Option<TraceId>,
    },
    Transfer {
        attempt: u8,
        stage: TransferStage,
        received: u64,
        total: Option<u64>,
        last_progress_ms: Option<u64>,
        idle_ms: Option<u64>,
    },
    VerificationStarted,
    Ready,
    WaitingForInstall,
    AutoInstallCancelled {
        refresh: bool,
    },
    InstallDeferred,
    InstallBlocked,
    Handoff,
    HelperStarted,
    Shutdown {
        acknowledged: bool,
    },
    OldProcessExited,
    Replaced,
    LaunchRequested,
    LaunchUncertain,
    RestartConfirmed,
    RestartUnconfirmed,
    RollbackRestored,
    Failed {
        reason: Failure,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Record {
    schema: u8,
    pub trace_id: TraceId,
    pub elapsed_ms: u64,
    /// The helper continues the last elapsed value. The handoff gap is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_elapsed_ms: Option<u64>,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub trace_id: TraceId,
    pub start_retained: bool,
    pub events: Vec<Record>,
}

#[derive(Clone)]
pub struct Journal(super::Journal);

impl Journal {
    pub fn for_socket(socket: &Path) -> Self {
        Self(super::Journal::sidecar(socket, ".update"))
    }

    pub fn query(&self, id: TraceId) -> Result<Report, Response> {
        let events = self
            .0
            .rows(|r: &Record| r.schema == SCHEMA && r.trace_id == id)?;
        Ok(Report {
            trace_id: id,
            start_retained: events.iter().any(|r| {
                matches!(
                    r.event,
                    Event::Started { .. }
                        | Event::DownloadStarted { .. }
                        | Event::InstallStarted { .. }
                )
            }),
            events,
        })
    }

    /// Continue a retained handoff in this instance only. Never infer the ID from
    /// the most recent check or use diagnostic data to authorize installation.
    pub fn resume_install(&self, id: TraceId, version: &str) -> Option<Trace> {
        let rows = self.query(id).ok()?.events;
        let target = match &rows.first()?.event {
            Event::DownloadStarted { target_version, .. }
            | Event::InstallStarted { target_version, .. } => target_version.as_ref()?,
            _ => return None,
        };
        let last = rows.last()?;
        if target.0 != version
            || !matches!(last.event, Event::HelperStarted)
            || !matches!(
                rows.as_slice(),
                [
                    ..,
                    Record {
                        event: Event::Handoff,
                        ..
                    },
                    _
                ]
            )
            || rows.iter().skip(1).take(rows.len() - 2).any(|row| {
                row.helper_elapsed_ms.is_some()
                    || matches!(
                        row.event,
                        Event::Started { .. }
                            | Event::DownloadStarted { .. }
                            | Event::InstallStarted { .. }
                            | Event::HelperStarted
                            | Event::Failed { .. }
                            | Event::RestartConfirmed
                            | Event::RestartUnconfirmed
                    )
            })
        {
            return None;
        }
        Some(Trace::new(Some(self.clone()), id, Some(last.elapsed_ms)))
    }
}

// Reserve room for transitions even when the same transfer or install gate is polled for hours.
#[derive(Default)]
struct Samples {
    next_ms: u64,
    periodic: u8,
    transitions: u8,
    // At most two attempts. Repeated notifications must not consume terminal capacity.
    milestones: [u8; 2],
}

impl Samples {
    fn admit(&mut self, event: &Event, elapsed: u64) -> bool {
        match event {
            Event::Transfer {
                stage: TransferStage::Progress,
                ..
            } => {
                if elapsed < self.next_ms || self.periodic >= 100 {
                    return false;
                }
                self.periodic += 1;
                self.next_ms = elapsed.saturating_add(6000);
            }
            Event::WaitingForInstall
            | Event::Transfer {
                stage: TransferStage::Stalled | TransferStage::Resumed,
                ..
            } => {
                if self.transitions >= 16 {
                    return false;
                }
                self.transitions += 1;
            }
            Event::Transfer { attempt, stage, .. } => {
                let Some(bits) = attempt
                    .checked_sub(1)
                    .and_then(|n| self.milestones.get_mut(usize::from(n)))
                else {
                    return false;
                };
                let bit = match stage {
                    TransferStage::FirstBody => 1,
                    TransferStage::BodyComplete => 2,
                    TransferStage::CliExited => 4,
                    TransferStage::Received => 8,
                    _ => return false,
                };
                if *bits & bit != 0 {
                    return false;
                }
                *bits |= bit;
            }
            _ => {}
        }
        true
    }
}

/// Bind to the operation before dispatch. A missing journal must never disable updates.
pub struct Trace {
    id: TraceId,
    started: Instant,
    journal: Option<Journal>,
    write_failed: AtomicBool,
    helper_base: Option<u64>,
    samples: Mutex<Samples>,
}

impl Trace {
    fn new(journal: Option<Journal>, id: TraceId, helper_base: Option<u64>) -> Self {
        Self {
            id,
            started: Instant::now(),
            journal,
            write_failed: AtomicBool::new(false),
            helper_base,
            samples: Mutex::default(),
        }
    }

    pub fn start(journal: Option<Journal>, origin: Origin, current_version: &str) -> Self {
        let trace = Self::new(journal, TraceId::new_v4(), None);
        trace.record(Event::Started {
            origin,
            current_version: Version::try_from(current_version.to_owned()).ok(),
        });
        trace
    }

    pub fn download(
        journal: Option<Journal>,
        current: &str,
        target: &str,
        check_id: Option<TraceId>,
        retry_of: Option<TraceId>,
    ) -> Self {
        let trace = Self::new(journal, TraceId::new_v4(), None);
        trace.record(Event::DownloadStarted {
            current_version: current.to_owned().try_into().ok(),
            target_version: target.to_owned().try_into().ok(),
            check_id,
            retry_of,
        });
        trace
    }

    pub fn install(journal: Option<Journal>, target: &str, download_id: Option<TraceId>) -> Self {
        let trace = Self::new(journal, TraceId::new_v4(), None);
        trace.record(Event::InstallStarted {
            target_version: target.to_owned().try_into().ok(),
            download_id,
        });
        trace
    }

    pub fn id(&self) -> TraceId {
        self.id
    }

    pub fn write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Relaxed)
    }

    pub fn record(&self, event: Event) {
        let Ok(mut samples) = self.samples.lock() else {
            self.write_failed.store(true, Ordering::Relaxed);
            return;
        };
        let elapsed = self.started.elapsed().as_millis() as u64;
        if !samples.admit(&event, elapsed) {
            return;
        }
        let record = Record {
            schema: SCHEMA,
            trace_id: self.id,
            elapsed_ms: self.helper_base.unwrap_or_default().saturating_add(elapsed),
            helper_elapsed_ms: self.helper_base.map(|_| elapsed),
            event,
        };
        if self
            .journal
            .as_ref()
            .is_none_or(|j| j.0.append(record).is_err())
        {
            self.write_failed.store(true, Ordering::Relaxed);
        }
    }
}
