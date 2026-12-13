//! Update diagnostics have their own retention budget and accept no free text.
use super::TraceId;
use crate::Response;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

const SCHEMA: u8 = 1;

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
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Record {
    schema: u8,
    pub trace_id: TraceId,
    pub elapsed_ms: u64,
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
            start_retained: events
                .iter()
                .any(|r| matches!(r.event, Event::Started { .. })),
            events,
        })
    }
}

/// Bind to the operation before dispatch. A missing journal must never disable updates.
pub struct Trace {
    id: TraceId,
    started: Instant,
    journal: Option<Journal>,
    write_failed: AtomicBool,
}

impl Trace {
    pub fn start(journal: Option<Journal>, origin: Origin, current_version: &str) -> Self {
        let trace = Self {
            id: TraceId::new_v4(),
            started: Instant::now(),
            journal,
            write_failed: AtomicBool::new(false),
        };
        trace.record(Event::Started {
            origin,
            current_version: Version::try_from(current_version.to_owned()).ok(),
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
        let record = Record {
            schema: SCHEMA,
            trace_id: self.id,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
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
