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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Version(String);

impl Version {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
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

/// Fixed, content-free classification for a failed release lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LookupFailure {
    Network,
    Timeout,
    HttpStatus,
    Parse,
    Cli,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadRoute {
    Release,
    AssetApi,
    GithubCli,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOutcome {
    Received,
    TimedOut,
    Connection,
    Deadline,
    Restricted,
    RateLimited,
    Response,
    InvalidAsset,
    CliFailure,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStage {
    AttemptStarted,
    ResponseReceived,
    CliStarted,
    FirstBody,
    Progress,
    Stalled,
    Resumed,
    BodyComplete,
    CliExited,
    CliExitFailed,
    AttemptFinished,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    WorkerUnavailable,
    Interrupted,
    Preparation,
    Transfer,
    Length,
    Verification,
    Staging,
    Extraction,
    PackagePreflight,
    InstallationIdentity,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unix_ms: Option<u64>,
    },
    Checked {
        outcome: CheckResult,
        latest_version: Option<Version>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<LookupFailure>,
    },
    DownloadStarted {
        current_version: Option<Version>,
        target_version: Option<Version>,
        check_id: Option<TraceId>,
        retry_of: Option<TraceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unix_ms: Option<u64>,
    },
    InstallStarted {
        target_version: Option<Version>,
        download_id: Option<TraceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unix_ms: Option<u64>,
    },
    Transfer {
        attempt: u8,
        route: DownloadRoute,
        stage: TransferStage,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<TransferOutcome>,
        received: u64,
        total: Option<u64>,
        last_progress_ms: Option<u64>,
        idle_ms: Option<u64>,
    },
    VerificationStarted,
    DigestVerified,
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
    /// Downloads explicitly linked by check_id or retry_of, in journal order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub download_ids: Vec<TraceId>,
    /// Retained manual installations in journal order. Query each ID separately.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub install_ids: Vec<TraceId>,
}

#[derive(Clone)]
pub struct Journal(super::Journal);

impl Journal {
    pub fn for_socket(socket: &Path) -> Self {
        Self(super::Journal::for_kind(socket, ".update"))
    }

    /// Isolate tests and fixtures without reading or writing the user's App data.
    pub fn for_socket_in(socket: &Path, root: &Path) -> Self {
        Self(super::Journal::for_kind_in(socket, ".update", root))
    }

    pub fn lock_path(&self) -> &Path {
        self.0.lock_path()
    }

    pub fn current_path(&self) -> &Path {
        self.0.current_path()
    }

    pub fn directory(&self) -> &Path {
        self.0.directory()
    }

    pub fn records(&self) -> Result<Vec<Record>, Response> {
        match self.0.rows(|r: &Record| r.schema == SCHEMA) {
            Ok(rows) => Ok(rows),
            Err(error) if error.error.as_ref().is_some_and(|e| e.code == "not_found") => {
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    pub fn query(&self, id: TraceId) -> Result<Report, Response> {
        // A linked start can survive rotation of the source trace.
        let mut events = self.0.rows(|r: &Record| {
            r.schema == SCHEMA
                && (r.trace_id == id
                    || match r.event {
                        Event::DownloadStarted {
                            check_id, retry_of, ..
                        } => check_id == Some(id) || retry_of == Some(id),
                        Event::InstallStarted { download_id, .. } => download_id == Some(id),
                        _ => false,
                    })
        })?;
        let mut download_ids = Vec::new();
        let mut install_ids = Vec::new();
        events.retain(|row| {
            if row.trace_id == id {
                return true;
            }
            let linked = match row.event {
                Event::DownloadStarted { .. } => &mut download_ids,
                Event::InstallStarted { .. } => &mut install_ids,
                _ => return false,
            };
            if !linked.contains(&row.trace_id) {
                linked.push(row.trace_id);
            }
            false
        });
        Ok(Report {
            trace_id: id,
            download_ids,
            install_ids,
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
        let (operation, target) = match &rows.first()?.event {
            Event::DownloadStarted { target_version, .. } => {
                (Operation::Download, target_version.as_ref()?)
            }
            Event::InstallStarted { target_version, .. } => {
                (Operation::Install, target_version.as_ref()?)
            }
            _ => return None,
        };
        let [before @ .., handoff, last] = rows.as_slice() else {
            return None;
        };
        if target.0 != version
            || !matches!(last.event, Event::HelperStarted)
            || !matches!(handoff.event, Event::Handoff)
            || before.iter().skip(1).any(|row| {
                !matches!(
                    row.event,
                    Event::Transfer { .. }
                        | Event::VerificationStarted
                        | Event::DigestVerified
                        | Event::Ready
                        | Event::WaitingForInstall
                )
            })
            || rows.iter().any(|row| row.helper_elapsed_ms.is_some())
        {
            return None;
        }
        Some(Trace::new(
            Some(self.clone()),
            operation,
            id,
            Some(last.elapsed_ms),
        ))
    }
}

// Reserve room for transitions even when the same transfer or install gate is polled for hours.
#[derive(Default)]
struct Samples {
    next_ms: u64,
    periodic: u8,
    transitions: u8,
    waited_for_install: bool,
    // At most two attempts. Repeated notifications must not consume terminal capacity.
    milestones: [u16; 2],
    pending: Vec<Record>,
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
            // Waiting for installation is a new phase even if every transfer
            // transition was used up by a slow, intermittent download.
            Event::WaitingForInstall if !self.waited_for_install => self.waited_for_install = true,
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
                let bit = 1u16 << (*stage as u8);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Check,
    Download,
    Install,
}

fn now_unix_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

/// Bind to the operation before dispatch. A missing journal must never disable updates.
pub struct Trace {
    id: TraceId,
    operation: Operation,
    started: Instant,
    journal: Option<Journal>,
    write_failed: AtomicBool,
    helper_base: Option<u64>,
    samples: Mutex<Samples>,
    writer: Mutex<()>,
}

impl Trace {
    fn new(
        journal: Option<Journal>,
        operation: Operation,
        id: TraceId,
        helper_base: Option<u64>,
    ) -> Self {
        Self {
            id,
            operation,
            started: Instant::now(),
            journal,
            write_failed: AtomicBool::new(false),
            helper_base,
            samples: Mutex::default(),
            writer: Mutex::default(),
        }
    }

    pub fn start(journal: Option<Journal>, origin: Origin, current_version: &str) -> Self {
        let trace = Self::new(journal, Operation::Check, TraceId::new_v4(), None);
        trace.record(Event::Started {
            origin,
            current_version: Version::try_from(current_version.to_owned()).ok(),
            unix_ms: now_unix_ms(),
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
        let trace = Self::new(journal, Operation::Download, TraceId::new_v4(), None);
        trace.record(Event::DownloadStarted {
            current_version: current.to_owned().try_into().ok(),
            target_version: target.to_owned().try_into().ok(),
            check_id,
            retry_of,
            unix_ms: now_unix_ms(),
        });
        trace
    }

    pub fn install(journal: Option<Journal>, target: &str, download_id: Option<TraceId>) -> Self {
        let trace = Self::new(journal, Operation::Install, TraceId::new_v4(), None);
        trace.record(Event::InstallStarted {
            target_version: target.to_owned().try_into().ok(),
            download_id,
            unix_ms: now_unix_ms(),
        });
        trace
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    pub fn id(&self) -> TraceId {
        self.id
    }

    pub fn write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Relaxed)
    }

    pub fn record(&self, event: Event) {
        self.enqueue(event);
        self.flush();
    }

    /// Capture on the worker, without journal I/O or waiting on its writer.
    pub fn enqueue(&self, event: Event) {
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
        // Count the one-off records as well, even if a caller repeats a transition.
        if samples.pending.len() < 150 {
            samples.pending.push(record);
        } else {
            self.write_failed.store(true, Ordering::Relaxed);
        }
    }

    /// Drain from the App timer or an operation transition. Release the sampling
    /// lock before writing, so network and pipe clocks do not wait on disk.
    pub fn flush(&self) {
        let Ok(_writer) = self.writer.lock() else {
            self.write_failed.store(true, Ordering::Relaxed);
            return;
        };
        let Ok(mut samples) = self.samples.lock() else {
            self.write_failed.store(true, Ordering::Relaxed);
            return;
        };
        let records = std::mem::take(&mut samples.pending);
        drop(samples);
        for record in records {
            if self
                .journal
                .as_ref()
                .is_none_or(|j| j.0.append(record).is_err())
            {
                self.write_failed.store(true, Ordering::Relaxed);
            }
        }
    }
}
