use super::{CaptureRecord, Event, Evidence, Origin, Record, Report, SCHEMA, TraceId};
use crate::{Response, transport::private_parent};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const BATCH_LIMIT: u64 = 64 * 1024;
const ROW_LIMIT: usize = 1024;

struct JournalLock(File);

impl JournalLock {
    fn writer(path: &Path) -> io::Result<Self> {
        let file = open_private(path, true)?;
        file.try_lock()?;
        Ok(Self(file))
    }

    fn reader(path: &Path) -> Result<Option<Self>, Response> {
        // Older capture journals may have no lock file after the App exits.
        let Some(file) = open_existing(path).map_err(|_| unavailable())? else {
            return Ok(None);
        };
        file.try_lock_shared().map_err(|error| match error {
            TryLockError::WouldBlock => Response::error("busy", "Local trace journal is busy."),
            _ => unavailable(),
        })?;
        Ok(Some(Self(file)))
    }
}

impl Drop for JournalLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        // Closing our descriptor alone would leave the next operation locked out.
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Debug)]
pub struct Journal {
    socket: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    lock: PathBuf,
    write_order: Arc<Mutex<()>>,
}

impl Journal {
    pub fn for_socket(socket: &Path) -> Self {
        Self::sidecar(socket, ".audio-capture")
    }

    pub(super) fn sidecar(socket: &Path, kind: &str) -> Self {
        let sidecar = |suffix: &str| {
            let mut name = socket.as_os_str().to_owned();
            name.push(kind);
            name.push(suffix);
            PathBuf::from(name)
        };
        Self {
            socket: socket.to_owned(),
            current: sidecar(".jsonl"),
            previous: sidecar(".jsonl.previous"),
            lock: sidecar(".lock"),
            write_order: Arc::new(Mutex::new(())),
        }
    }

    pub fn current_path(&self) -> &Path {
        &self.current
    }

    pub(super) fn append(&self, record: impl serde::Serialize) -> io::Result<()> {
        let _order = self.write_order.lock().map_err(|_| io::ErrorKind::Other)?;
        private_parent(&self.socket, false).map_err(|_| io::ErrorKind::PermissionDenied)?;
        let _lock = JournalLock::writer(&self.lock)?;

        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        if line.len() > ROW_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut file = open_private(&self.current, true)?;
        let length = file.metadata()?.len();
        if length + line.len() as u64 + 1 > BATCH_LIMIT {
            // Validate the old destination before replacing it. All cooperating
            // readers and writers hold the stable sidecar lock across rotation.
            drop(open_existing(&self.previous)?);
            drop(file);
            fs::rename(&self.current, &self.previous)?;
            file = open_private(&self.current, true)?;
        } else if length != 0 {
            // An interrupted append may leave a torn tail. Keep it separate
            // from the next complete event so offline readers can skip it.
            file.seek(SeekFrom::End(-1))?;
            let mut end = [0];
            file.read_exact(&mut end)?;
            if end[0] != b'\n' {
                line.insert(0, b'\n');
            }
        }
        file.write_all(&line)
    }

    pub(super) fn rows<T: serde::de::DeserializeOwned>(
        &self,
        matches: impl Fn(&T) -> bool,
    ) -> Result<Vec<T>, Response> {
        private_parent(&self.socket, false).map_err(|error| {
            if error.error.is_some_and(|e| e.code == "app_not_running") {
                missing()
            } else {
                unavailable()
            }
        })?;
        let _lock = JournalLock::reader(&self.lock)?;
        let mut events = Vec::new();
        for path in [&self.previous, &self.current] {
            if let Some(file) = open_existing(path).map_err(|_| unavailable())? {
                for line in BufReader::new(file.take(BATCH_LIMIT)).split(b'\n') {
                    let line = line.map_err(|_| unavailable())?;
                    if line.len() < ROW_LIMIT
                        && let Ok(row) = serde_json::from_slice::<T>(&line)
                        && matches(&row)
                    {
                        events.push(row);
                    }
                }
            }
        }
        if events.is_empty() {
            return Err(missing());
        }
        Ok(events)
    }

    pub fn query(&self, id: TraceId) -> Result<Report, Response> {
        let events = self.rows(|row: &Record| row.schema == SCHEMA && row.attempt == id)?;
        let trigger_retained = events
            .iter()
            .any(|event| matches!(event.evidence, Evidence::Operation(Event::Triggered { .. })));
        Ok(Report {
            trace_id: id,
            trigger_retained,
            events,
        })
    }
}

fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match open_private(path, false) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_private(path: &Path, append: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(append)
        .create(append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

fn missing() -> Response {
    Response::error(
        "not_found",
        "Trace ID was not found in this instance's retained journal.",
    )
}

fn unavailable() -> Response {
    Response::error(
        "trace_unavailable",
        "Could not read the private local trace journal.",
    )
}

#[derive(Debug)]
struct Operation {
    id: TraceId,
    started: Instant,
    journal: Option<Journal>,
    write_failed: AtomicBool,
}

/// Bind this handle to work before dispatch. Late results can still report
/// observed evidence using their original ID and generation.
#[derive(Clone, Debug)]
pub struct Trace {
    operation: Arc<Operation>,
    generation: u64,
}

impl Trace {
    pub fn new(generation: u64, journal: Option<Journal>) -> Self {
        Self {
            operation: Arc::new(Operation {
                id: TraceId::new_v4(),
                started: Instant::now(),
                write_failed: AtomicBool::new(journal.is_none()),
                journal,
            }),
            generation,
        }
    }

    /// Use only when explicitly continuing the same operation, e.g. a retry.
    pub fn continuing(&self, generation: u64) -> Self {
        Self {
            operation: self.operation.clone(),
            generation,
        }
    }

    pub fn id(&self) -> TraceId {
        self.operation.id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.operation.started.elapsed().as_millis() as u64
    }

    pub fn write_failed(&self) -> bool {
        self.operation.write_failed.load(Ordering::Relaxed)
    }

    pub fn trigger(&self, origin: Origin, automatic: bool) {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| u64::try_from(duration.as_millis()).ok());
        self.record(Event::Triggered {
            origin,
            automatic,
            unix_ms,
        });
    }

    pub fn record(&self, event: Event) {
        self.write(self.elapsed_ms(), Evidence::Operation(event));
    }

    pub fn capture(&self, elapsed_ms: u64, event: CaptureRecord) -> bool {
        self.write(elapsed_ms, Evidence::Capture(event))
    }

    fn write(&self, elapsed_ms: u64, evidence: Evidence) -> bool {
        let Some(journal) = &self.operation.journal else {
            return false;
        };
        let record = Record {
            schema: SCHEMA,
            attempt: self.id(),
            generation: self.generation,
            elapsed_ms,
            evidence,
        };
        if journal.append(record).is_err() {
            self.operation.write_failed.store(true, Ordering::Relaxed);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests;
