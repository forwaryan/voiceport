use super::{CaptureRecord, Event, Evidence, Origin, Record, Report, SCHEMA, TraceId};
use crate::Response;
#[cfg(unix)]
use crate::transport::private_parent;
#[cfg(unix)]
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const BATCH_LIMIT: u64 = 64 * 1024;
const DICTATION_BATCH_LIMIT: u64 = 1024 * 1024;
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
struct Legacy {
    current: PathBuf,
    previous: PathBuf,
    lock: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Journal {
    socket: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    lock: PathBuf,
    legacy: Option<Legacy>,
    persistent: bool,
    batch_limit: u64,
    app_build: Option<u32>,
    write_order: Arc<Mutex<()>>,
}

impl Journal {
    pub fn for_socket(socket: &Path) -> Self {
        Self::for_kind(socket, ".audio-capture")
    }

    /// Isolate tests and fixtures without reading or writing the user's App data.
    pub fn for_socket_in(socket: &Path, root: &Path) -> Self {
        Self::for_kind_in(socket, ".audio-capture", root)
    }

    pub(super) fn for_kind(socket: &Path, kind: &str) -> Self {
        match diagnostics_root(socket) {
            Some(root) => Self::persistent(socket, kind, &root),
            None => Self::sidecar(socket, kind),
        }
    }

    pub(super) fn for_kind_in(socket: &Path, kind: &str, root: &Path) -> Self {
        Self::persistent(socket, kind, root)
    }

    #[cfg(windows)]
    pub(super) fn for_default_kind(kind: &str) -> Self {
        let socket = Path::new("default");
        match desktop_diagnostics_root() {
            Some(root) => Self::persistent_named(socket, kind, &root, "default"),
            None => Self::sidecar(socket, kind),
        }
    }

    fn persistent(socket: &Path, kind: &str, root: &Path) -> Self {
        let instance = instance_key(socket);
        Self::persistent_named(socket, kind, root, &instance)
    }

    fn persistent_named(socket: &Path, kind: &str, root: &Path, instance: &str) -> Self {
        let label = kind.trim_start_matches('.');
        let directory = root.join(instance);
        Self {
            socket: socket.to_owned(),
            current: directory.join(format!("{label}.jsonl")),
            previous: directory.join(format!("{label}.jsonl.previous")),
            lock: directory.join(format!("{label}.lock")),
            legacy: {
                #[cfg(unix)]
                {
                    let (current, previous, lock) = sidecar_paths(socket, kind);
                    Some(Legacy {
                        current,
                        previous,
                        lock,
                    })
                }
                #[cfg(not(unix))]
                {
                    None
                }
            },
            persistent: true,
            batch_limit: if kind == ".audio-capture" {
                DICTATION_BATCH_LIMIT
            } else {
                BATCH_LIMIT
            },
            app_build: None,
            write_order: Arc::new(Mutex::new(())),
        }
    }

    pub(super) fn sidecar(socket: &Path, kind: &str) -> Self {
        let (current, previous, lock) = sidecar_paths(socket, kind);
        Self {
            socket: socket.to_owned(),
            current,
            previous,
            lock,
            legacy: None,
            persistent: false,
            batch_limit: BATCH_LIMIT,
            app_build: None,
            write_order: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_app_build(mut self, build: Option<u32>) -> Self {
        self.app_build = build;
        self
    }

    pub fn current_path(&self) -> &Path {
        &self.current
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock
    }

    pub fn directory(&self) -> &Path {
        self.current.parent().unwrap_or_else(|| Path::new("/"))
    }

    pub(super) fn append(&self, record: impl serde::Serialize) -> io::Result<()> {
        let _order = self.write_order.lock().map_err(|_| io::ErrorKind::Other)?;
        if self.persistent {
            validate_diagnostics_parent(&self.current, true)
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
        } else {
            private_parent(&self.socket, false).map_err(|_| io::ErrorKind::PermissionDenied)?;
        }
        let _lock = JournalLock::writer(&self.lock)?;

        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        if line.len() > ROW_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut file = open_private(&self.current, true)?;
        let length = file.metadata()?.len();
        if length + line.len() as u64 + 1 > self.batch_limit {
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
        let mut events = match self.rows_at(
            &self.current,
            &self.previous,
            &self.lock,
            self.persistent,
            &matches,
        ) {
            Ok(events) => events,
            Err(error) if is_not_found(&error) => Vec::new(),
            Err(error) => return Err(error),
        };
        if let Some(legacy) = &self.legacy {
            match self.rows_at(
                &legacy.current,
                &legacy.previous,
                &legacy.lock,
                false,
                &matches,
            ) {
                Ok(mut older) => {
                    older.append(&mut events);
                    events = older;
                }
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(error),
            }
        }
        if events.is_empty() {
            return Err(missing());
        }
        Ok(events)
    }

    fn rows_at<T: serde::de::DeserializeOwned>(
        &self,
        current: &Path,
        previous: &Path,
        lock: &Path,
        persistent: bool,
        matches: &impl Fn(&T) -> bool,
    ) -> Result<Vec<T>, Response> {
        let parent = if persistent {
            validate_diagnostics_parent(current, false)
        } else {
            private_parent(&self.socket, false)
        };
        parent.map_err(|error| {
            if error.error.is_some_and(|e| e.code == "app_not_running") {
                missing()
            } else {
                unavailable()
            }
        })?;
        let _lock = JournalLock::reader(lock)?;
        let mut events = Vec::new();
        let limit = if persistent {
            self.batch_limit
        } else {
            BATCH_LIMIT
        };
        for path in [previous, current] {
            if let Some(file) = open_existing(path).map_err(|_| unavailable())? {
                for line in BufReader::new(file.take(limit)).split(b'\n') {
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

    pub fn records(&self) -> Result<Vec<Record>, Response> {
        match self.rows(|row: &Record| row.schema == SCHEMA) {
            Ok(rows) => Ok(rows),
            Err(error) if is_not_found(&error) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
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

fn sidecar_paths(socket: &Path, kind: &str) -> (PathBuf, PathBuf, PathBuf) {
    let sidecar = |suffix: &str| {
        let mut name = socket.as_os_str().to_owned();
        name.push(kind);
        name.push(suffix);
        PathBuf::from(name)
    };
    (
        sidecar(".jsonl"),
        sidecar(".jsonl.previous"),
        sidecar(".lock"),
    )
}

fn safe_diagnostics_path(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && path.components().all(|component| {
            matches!(component, Component::RootDir | Component::Normal(_))
                || (cfg!(windows) && matches!(component, Component::Prefix(_)))
        })
}

fn diagnostics_override() -> Option<PathBuf> {
    let value = std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH")?;
    let path = PathBuf::from(value);
    if safe_diagnostics_path(&path) {
        Some(path)
    } else {
        None
    }
}

fn diagnostics_root(socket: &Path) -> Option<PathBuf> {
    if std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH").is_some() {
        return diagnostics_override();
    }
    let app = if socket_namespace(socket, "voiceport-test-control-") || test_executable() {
        "VoicePort Test"
    } else if socket_namespace(socket, "voiceport-accept-control-") {
        "VoicePort Acceptance"
    } else {
        "VoicePort"
    };
    #[cfg(windows)]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
                    .map(|home| home.join("AppData").join("Local"))
            })?;
        if !local.is_absolute() {
            return None;
        }
        Some(local.join(app).join("diagnostics"))
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
        let home = PathBuf::from(home);
        if !home.is_absolute() {
            return None;
        }
        let base = if cfg!(target_os = "macos") {
            home.join("Library/Application Support").join(app)
        } else {
            home.join(".local/share").join(app)
        };
        Some(base.join("diagnostics"))
    }
}

#[cfg(windows)]
fn desktop_diagnostics_root() -> Option<PathBuf> {
    if std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH").is_some() {
        return diagnostics_override();
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join("AppData").join("Local"))
        })?;
    if !local.is_absolute() {
        return None;
    }
    Some(local.join("VoicePort").join("diagnostics"))
}

fn socket_namespace(socket: &Path, prefix: &str) -> bool {
    socket
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(prefix))
}

fn test_executable() -> bool {
    std::env::current_exe().is_ok_and(|path| {
        let path = path.canonicalize().unwrap_or(path);
        path.file_name().is_some_and(|name| {
            name == "voiceport-test-app"
                || name == "voiceport-test"
                || name == "voiceport-test-app.exe"
                || name == "voiceport-test.exe"
        })
    })
}

fn instance_key(socket: &Path) -> String {
    let normalized = normalize_socket(socket);
    #[cfg(unix)]
    {
        let root = if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        };
        let uid = unsafe { libc::geteuid() };
        let known = |namespace: &str| {
            Path::new(root)
                .join(format!("{namespace}-{uid}"))
                .join("control.sock")
        };
        if normalized == known("voiceport-control") {
            return "default".into();
        }
        if normalized == known("voiceport-test-control") {
            return "test".into();
        }
        if normalized == known("voiceport-accept-control") {
            return "acceptance".into();
        }
        let label = normalized
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(sanitize_label)
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| "instance".into());
        let hash = fnv1a(normalized.as_os_str().as_bytes());
        format!("{label}-{hash:016x}")
    }
    #[cfg(not(unix))]
    {
        let label = normalized
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(sanitize_label)
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| "instance".into());
        let hash = fnv1a(normalized.as_os_str().as_encoded_bytes());
        format!("{label}-{hash:016x}")
    }
}

fn normalize_socket(socket: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (socket.parent(), socket.file_name())
        && let Ok(parent) = parent.canonicalize()
    {
        return parent.join(name);
    }
    #[cfg(target_os = "macos")]
    if let Ok(rest) = socket.strip_prefix("/tmp") {
        return Path::new("/private/tmp").join(rest);
    }
    socket.to_path_buf()
}

fn sanitize_label(name: &str) -> String {
    let mut label = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            label.push(character);
        } else {
            label.push('_');
        }
        if label.len() >= 32 {
            break;
        }
    }
    label.trim_matches('_').to_owned()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn validate_diagnostics_parent(path: &Path, create: bool) -> Result<(), Response> {
    if !safe_diagnostics_path(path) {
        return Err(diagnostics_error("unsafe_socket"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| diagnostics_error("unsafe_socket"))?;
    if create {
        let mut missing = Vec::new();
        let mut cursor = Some(parent);
        while let Some(directory) = cursor {
            match fs::symlink_metadata(directory) {
                Ok(metadata) => {
                    if !metadata.is_dir() || is_link_like(&metadata) {
                        return Err(diagnostics_error("unsafe_socket"));
                    }
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    missing.push(directory.to_path_buf());
                    cursor = directory.parent();
                }
                Err(_) => return Err(diagnostics_error("unsafe_socket")),
            }
        }
        for directory in missing.into_iter().rev() {
            match create_private_dir(&directory) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(_) => return Err(diagnostics_error("unsafe_socket")),
            }
        }
    }
    for ancestor in parent.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).map_err(|error| {
            diagnostics_error(if error.kind() == io::ErrorKind::NotFound {
                "app_not_running"
            } else {
                "unsafe_socket"
            })
        })?;
        if !metadata.is_dir() || is_link_like(&metadata) {
            return Err(diagnostics_error("unsafe_socket"));
        }
    }
    let metadata = fs::symlink_metadata(parent).map_err(|error| {
        diagnostics_error(if error.kind() == io::ErrorKind::NotFound {
            "app_not_running"
        } else {
            "unsafe_socket"
        })
    })?;
    if !private_directory(&metadata) {
        return Err(diagnostics_error("unsafe_socket"));
    }
    Ok(())
}

fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn create_private_dir(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::DirBuilder::new().mode(0o700).create(directory)
    }
    #[cfg(not(unix))]
    {
        fs::DirBuilder::new().create(directory)
    }
}

fn private_directory(metadata: &fs::Metadata) -> bool {
    if !metadata.is_dir() || is_link_like(metadata) {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o700
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn diagnostics_error(code: &str) -> Response {
    Response::error(
        code,
        "Private diagnostics directory failed ownership/type/mode checks.",
    )
}

fn is_not_found(response: &Response) -> bool {
    response
        .error
        .as_ref()
        .is_some_and(|error| error.code == "not_found")
}

fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match open_private(path, false) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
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

#[cfg(not(unix))]
fn open_private(path: &Path, append: bool) -> io::Result<File> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && is_link_like(&metadata)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = OpenOptions::new()
        .read(true)
        .append(append)
        .create(append)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_link_like(&metadata) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[cfg(not(unix))]
fn private_parent(socket: &Path, create: bool) -> Result<(), Response> {
    if !safe_diagnostics_path(socket) {
        return Err(diagnostics_error("unsafe_socket"));
    }
    validate_diagnostics_parent(socket, create)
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

    pub fn app_build(&self) -> Option<u32> {
        self.operation.journal.as_ref()?.app_build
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
            app_version: env!("CARGO_PKG_VERSION").to_owned().try_into().ok(),
            app_build: self.app_build(),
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
