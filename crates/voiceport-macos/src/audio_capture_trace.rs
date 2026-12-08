//! Content-free recording diagnostics; synchronous framework calls never hold the observation lock.
use serde::Serialize;
use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Permission,
    Opening,
    InputNode,
    Starting,
    FirstFrame,
    Recording,
    CheckingInput,
    Recovering,
    Stopping,
    Releasing,
    Released,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Shortcut,
    Menu,
    Window,
    Pinned,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Timeout,
    Failed,
    Denied,
}

#[derive(Clone, Copy, Serialize)]
struct SystemError {
    domain: &'static str,
    code: isize,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Fault {
    pub stage: Stage,
    pub outcome: Outcome,
    pub elapsed_ms: u64,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_error: Option<SystemError>,
}

impl Stage {
    pub(crate) fn failure_title(self) -> &'static str {
        match self {
            Self::Permission => "麦克风权限未获允许",
            Self::Opening | Self::InputNode => "打开麦克风失败",
            Self::Starting => "启动录音失败",
            Self::FirstFrame => "未收到首个音频帧",
            Self::Recording => "录音采集失败",
            Self::CheckingInput => "检查录音输入失败",
            Self::Recovering => "恢复麦克风失败",
            Self::Stopping => "停止录音失败",
            Self::Releasing => "释放麦克风失败",
            Self::Released => "录音失败",
        }
    }

    fn message(self, outcome: Outcome) -> &'static str {
        match (self, outcome) {
            (Self::Permission, _) => "请在系统设置中允许 VoicePort 使用麦克风。",
            (Self::Opening, Outcome::Timeout) => "打开麦克风超时，本轮未开始录音。",
            (Self::InputNode, Outcome::Timeout) => {
                "打开麦克风超时：系统尚未返回输入节点，本轮未开始录音。"
            }
            (Self::Starting, Outcome::Timeout) => "启动录音超时，本轮未开始录音。",
            (Self::FirstFrame, _) => "未收到首个有效音频帧，本轮音频未提交转写。",
            (Self::CheckingInput, Outcome::Timeout) => "检查录音输入超时，本轮音频未提交转写。",
            (Self::Recovering, Outcome::Timeout) => "等待麦克风恢复超时，本轮音频未提交转写。",
            (Self::Stopping, Outcome::Timeout) => "等待麦克风停止超时，本轮音频未提交转写。",
            (Self::Releasing, Outcome::Timeout) => "等待麦克风释放超时，本轮音频未提交转写。",
            (_, Outcome::Timeout) => "等待录音超时，本轮音频未提交转写。",
            (stage, _) => stage.failure_title(),
        }
    }
}

struct Progress {
    stage: Stage,
    held: bool,
    fault: Option<Fault>,
    fault_logged: bool,
    returned: Option<(Stage, Option<SystemError>)>,
    worker_failure: Option<Stage>,
}

struct Attempt {
    id: String,
    generation: u64,
    origin: Origin,
    journal: Option<Arc<Journal>>,
    started: Instant,
    progress: Mutex<Progress>,
}

#[derive(Clone)]
pub(crate) struct Trace(Arc<Attempt>);

#[derive(Serialize)]
pub(crate) struct Snapshot<'a> {
    pub attempt: &'a str,
    generation: u64,
    origin: Origin,
    pub stage: Stage,
    pub lane_held: bool,
    elapsed_ms: u64,
    pub fault: Option<Fault>,
}

#[derive(Serialize)]
struct LogEvent<'a> {
    schema: u8,
    event: &'static str,
    attempt: &'a str,
    generation: u64,
    origin: Origin,
    stage: Stage,
    elapsed_ms: u64,
    lane_held: bool,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_error: Option<SystemError>,
}

const JOURNAL_LIMIT: u64 = 64 * 1024;
const RECORD_LIMIT: u64 = 512;

/// Use the already-bound private socket's namespace, including custom and test sockets.
pub(crate) fn journal_path(socket: &Path) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(".audio-capture.jsonl");
    path.into()
}

pub(crate) struct Journal {
    path: PathBuf,
    // Different attempts share this lock. The external file lock stays
    // nonblocking; only these bounded in-process writes serialize here.
    order: Mutex<()>,
}

impl Journal {
    pub(crate) fn for_socket(socket: &Path) -> Arc<Self> {
        Arc::new(Self {
            path: journal_path(socket),
            order: Mutex::new(()),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

fn append_log(path: &Path, line: &str, failure: bool) -> io::Result<()> {
    let parent = fs::symlink_metadata(path.parent().expect("socket sidecar has a parent"))?;
    let uid = unsafe { libc::geteuid() };
    if !parent.is_dir() || parent.uid() != uid || parent.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 || meta.nlink() != 1 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    file.try_lock()?;
    let length = file.metadata()?.len();
    let record = format!("{line}\n");
    if record.len() as u64 > RECORD_LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if failure && length > JOURNAL_LIMIT - 2 * RECORD_LIMIT {
        // Start a fresh batch before a failure, leaving room for its release.
        file.set_len(0)?;
    } else if length + record.len() as u64 > JOURNAL_LIMIT {
        return Err(io::ErrorKind::StorageFull.into());
    }
    file.write_all(record.as_bytes())
}

thread_local! {
    static CURRENT: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

/// Native subphases restore the enclosing operation after a call returns.
pub(super) struct Scope(Option<(Trace, Stage)>);

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((trace, previous)) = &self.0 {
            trace.set_stage(*previous);
        }
    }
}

pub(super) fn enter(stage: Stage) -> Scope {
    CURRENT.with_borrow(|trace| {
        Scope(trace.as_ref().and_then(|trace| {
            let mut p = trace.0.progress.lock().unwrap();
            // Native retries also occur during recovery. Do not describe a
            // recovery failure as if the recording had never started.
            if stage != Stage::Releasing && !matches!(p.stage, Stage::Opening | Stage::Starting) {
                return None;
            }
            let previous = std::mem::replace(&mut p.stage, stage);
            Some((trace.clone(), previous))
        }))
    })
}

pub(super) fn clear_system_error() {
    CURRENT.with_borrow(|trace| {
        if let Some(trace) = trace {
            trace.0.progress.lock().unwrap().returned = None;
        }
    });
}

/// Only call after a native failure has returned; omit non-allowlisted domains.
pub(super) fn native_failed(os_status: Option<isize>) {
    CURRENT.with_borrow(|trace| {
        if let Some(trace) = trace {
            let mut p = trace.0.progress.lock().unwrap();
            p.returned = Some((
                p.stage,
                os_status.map(|code| SystemError {
                    domain: "NSOSStatusErrorDomain",
                    code,
                }),
            ));
        }
    });
}

impl Trace {
    pub(crate) fn new(generation: u64, origin: Origin, journal: Option<Arc<Journal>>) -> Self {
        Self(Arc::new(Attempt {
            id: uuid::Uuid::new_v4().to_string(),
            generation,
            origin,
            journal,
            started: Instant::now(),
            progress: Mutex::new(Progress {
                stage: Stage::Permission,
                held: false,
                fault: None,
                fault_logged: false,
                returned: None,
                worker_failure: None,
            }),
        }))
    }

    pub(crate) fn generation(&self) -> u64 {
        self.0.generation
    }

    fn elapsed_ms(&self) -> u64 {
        self.0.started.elapsed().as_millis() as u64
    }

    pub(crate) fn set_stage(&self, stage: Stage) {
        self.0.progress.lock().unwrap().stage = stage;
    }

    pub(super) fn set_current(&self) {
        CURRENT.with_borrow_mut(|slot| *slot = Some(self.clone()));
    }

    pub(super) fn reserve(&self) {
        self.0.progress.lock().unwrap().held = true;
    }

    pub(super) fn release(&self, occupied: &AtomicBool) {
        self.release_with(occupied, || {});
    }

    fn release_with(&self, occupied: &AtomicBool, published: impl FnOnce()) {
        // Acquire the write order before making the lane available to another
        // attempt. Never keep the observation lock across filesystem calls.
        let _order = self
            .0
            .journal
            .as_ref()
            .map(|journal| journal.order.lock().unwrap());
        let snapshot = {
            let mut p = self.0.progress.lock().unwrap();
            p.held = false;
            occupied.store(false, Ordering::Release);
            p.fault_logged
                .then(|| self.snapshot_at(&p, Some(Stage::Released)))
        };
        published();
        if let Some(snapshot) = snapshot {
            self.log("released", snapshot);
        }
    }

    pub(super) fn worker_failed(&self) {
        let mut p = self.0.progress.lock().unwrap();
        p.worker_failure = Some(p.stage);
    }

    pub(crate) fn failure(&self, stage: Option<Stage>, outcome: Outcome) -> Fault {
        let _order = self
            .0
            .journal
            .as_ref()
            .map(|journal| journal.order.lock().unwrap());
        let snapshot = {
            let mut p = self.0.progress.lock().unwrap();
            if let Some(fault) = p.fault {
                return fault;
            }
            // A timeout only describes the call still in flight. A code from
            // an earlier returned/retried call is not an explanation for it.
            let returned = p.returned.filter(|_| outcome == Outcome::Failed);
            let stage = stage
                .or_else(|| returned.map(|(stage, _)| stage))
                .or_else(|| p.worker_failure)
                .unwrap_or(p.stage);
            p.fault = Some(Fault {
                stage,
                outcome,
                elapsed_ms: self.elapsed_ms(),
                message: stage.message(outcome),
                system_error: returned
                    .filter(|(at, _)| *at == stage)
                    .and_then(|(_, error)| error),
            });
            self.snapshot_at(&p, Some(stage))
        };
        let fault = snapshot.fault.unwrap();
        if self.log("failure", snapshot) {
            self.0.progress.lock().unwrap().fault_logged = true;
        }
        fault
    }

    pub(crate) fn snapshot(&self) -> Snapshot<'_> {
        self.snapshot_at(&self.0.progress.lock().unwrap(), None)
    }

    fn snapshot_at(&self, p: &Progress, stage: Option<Stage>) -> Snapshot<'_> {
        Snapshot {
            attempt: &self.0.id,
            generation: self.0.generation,
            origin: self.0.origin,
            stage: stage.unwrap_or(if !p.held && p.stage != Stage::Permission {
                Stage::Released
            } else {
                p.stage
            }),
            lane_held: p.held,
            elapsed_ms: self.elapsed_ms(),
            fault: p.fault,
        }
    }

    fn log(&self, event: &'static str, capture: Snapshot<'_>) -> bool {
        let Some(journal) = &self.0.journal else {
            return false;
        };
        let fault = capture
            .fault
            .expect("only faults and their releases are logged");
        let payload = serde_json::to_string(&LogEvent {
            schema: 1,
            event,
            attempt: capture.attempt,
            generation: capture.generation,
            origin: capture.origin,
            stage: capture.stage,
            elapsed_ms: if event == "failure" {
                fault.elapsed_ms
            } else {
                capture.elapsed_ms
            },
            lane_held: capture.lane_held,
            outcome: fault.outcome,
            system_error: (event == "failure").then_some(fault.system_error).flatten(),
        })
        .expect("fixed audio diagnostic fields");
        match append_log(journal.path(), &payload, event == "failure") {
            Ok(()) => true,
            Err(_) => {
                let _ = writeln!(
                    io::stderr(),
                    "VoicePort: cannot write the local audio diagnostic journal."
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn journal_caps_batches_and_leaves_room_for_release() {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        let folder = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = journal_path(&folder.path().join("control.sock"));
        let record = "a".repeat((RECORD_LIMIT - 1) as usize);
        for _ in 0..JOURNAL_LIMIT / RECORD_LIMIT {
            append_log(&path, &record, false).unwrap();
        }
        assert_eq!(fs::metadata(&path).unwrap().len(), JOURNAL_LIMIT);
        assert_eq!(
            append_log(&path, "full", false).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert!(append_log(&path, &"b".repeat(RECORD_LIMIT as usize), true).is_err());
        append_log(&path, "new failure", true).unwrap();
        append_log(&path, "new release", false).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "new failure\nnew release\n"
        );
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn journal_orders_late_release_before_next_attempt_failure() {
        use super::*;
        use std::{os::unix::fs::PermissionsExt, sync::mpsc, time::Duration};

        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let journal = Journal::for_socket(&dir.path().join("control.sock"));
        let old = Trace::new(1, Origin::Shortcut, Some(journal.clone()));
        let next = Trace::new(2, Origin::Shortcut, Some(journal.clone()));
        let occupied = AtomicBool::new(true);
        old.reserve();
        old.failure(Some(Stage::InputNode), Outcome::Timeout);
        std::thread::scope(|scope| {
            let (published, await_release) = mpsc::channel();
            let (finish, await_finish) = mpsc::channel();
            let (starting, await_next) = mpsc::channel();
            let old = &old;
            let occupied = &occupied;
            scope.spawn(move || {
                old.release_with(occupied, || {
                    published.send(()).unwrap();
                    await_finish.recv_timeout(Duration::from_secs(2)).unwrap();
                })
            });
            await_release.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(!occupied.load(Ordering::Acquire));
            assert!(!old.snapshot().lane_held);
            assert!(journal.order.try_lock().is_err());
            let next = &next;
            scope.spawn(move || {
                starting.send(()).unwrap();
                next.failure(Some(Stage::Permission), Outcome::Denied);
            });
            await_next.recv_timeout(Duration::from_secs(2)).unwrap();
            finish.send(()).unwrap();
        });
        let rows: Vec<serde_json::Value> = fs::read_to_string(journal.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        for (row, event, trace, held) in [
            (&rows[0], "failure", &old, true),
            (&rows[1], "released", &old, false),
            (&rows[2], "failure", &next, false),
        ] {
            assert_eq!(row["event"], event);
            assert_eq!(row["attempt"], trace.snapshot().attempt);
            assert_eq!(row["lane_held"], held);
        }
    }

    #[test]
    fn journal_rejects_unsafe_paths_and_does_not_wait_for_lock() {
        use super::*;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let folder = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let target = folder.path().join("target");
        append_log(&target, "original", true).unwrap();
        let path = journal_path(&folder.path().join("control.sock"));
        symlink(&target, &path).unwrap();
        assert!(append_log(&path, "replace", true).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&target, &path).unwrap();
        assert!(append_log(&path, "replace", true).is_err());
        fs::remove_file(&path).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(append_log(&target, "replace", true).is_err());
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(append_log(&target, "replace", true).is_err());
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let locked = OpenOptions::new().append(true).open(&target).unwrap();
        locked.try_lock().unwrap();
        assert!(append_log(&target, "contended", true).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "original\n");
    }
}
