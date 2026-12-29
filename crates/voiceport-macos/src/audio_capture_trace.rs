//! Content-free recording diagnostics; synchronous framework calls never hold the observation lock.
use serde::Serialize;
use std::{
    cell::RefCell,
    io::{self, Write},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use voiceport_control::trace::{
    CaptureEvent, CaptureProgress, CaptureRecord, CaptureSelection, Event, Journal as TraceJournal,
    SystemError, SystemErrorDomain, Trace as OperationTrace, TraceId,
};
pub(crate) use voiceport_control::trace::{
    CaptureFailure as Outcome, CaptureStage as Stage, Origin,
};

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Fault {
    pub stage: Stage,
    pub outcome: Outcome,
    pub elapsed_ms: u64,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_error: Option<SystemError>,
}

pub(crate) fn failure_title(stage: Stage) -> &'static str {
    match stage {
        Stage::Permission => "麦克风权限未获允许",
        Stage::Opening | Stage::InputNode => "打开麦克风失败",
        Stage::Starting => "启动录音失败",
        Stage::FirstFrame => "未收到首个音频帧",
        Stage::Recording => "录音采集失败",
        Stage::CheckingInput => "检查录音输入失败",
        Stage::Recovering => "恢复麦克风失败",
        Stage::Stopping => "停止录音失败",
        Stage::Releasing => "释放麦克风失败",
        Stage::Released => "录音失败",
    }
}

fn message(stage: Stage, outcome: Outcome) -> &'static str {
    match (stage, outcome) {
        (Stage::Permission, _) => "请在系统设置中允许 VoicePort 使用麦克风。",
        (Stage::Opening, Outcome::Timeout) => "打开麦克风超时，本轮未开始录音。",
        (Stage::InputNode, Outcome::Timeout) => "等待输入节点超时，本轮未开始录音。",
        (Stage::Starting, Outcome::Timeout) => "启动录音超时，本轮未开始录音。",
        (Stage::FirstFrame, _) => "未收到首个有效音频帧，本轮音频未提交转写。",
        (Stage::CheckingInput, Outcome::Timeout) => "检查录音输入超时，本轮音频未提交转写。",
        (Stage::Recovering, Outcome::Timeout) => "等待麦克风恢复超时，本轮音频未提交转写。",
        (Stage::Stopping, Outcome::Timeout) => "等待麦克风停止超时，本轮音频未提交转写。",
        (Stage::Releasing, Outcome::Timeout) => "等待麦克风释放超时，本轮音频未提交转写。",
        (_, Outcome::Timeout) => "等待录音超时，本轮音频未提交转写。",
        (stage, _) => failure_title(stage),
    }
}

struct Progress {
    stage: Stage,
    held: bool,
    fault: Option<Fault>,
    fault_logged: bool,
    worker_failure: Option<Fault>,
    released_ms: Option<u64>,
    startup: Option<CaptureProgress>,
    returned: Option<(Stage, Option<SystemError>)>,
}

struct Attempt {
    operation: OperationTrace,
    origin: Origin,
    journal: Option<Arc<Journal>>,
    progress: Mutex<Progress>,
    first_frame: OnceLock<u64>,
}

#[derive(Clone)]
pub(crate) struct Trace(Arc<Attempt>);

#[derive(Serialize)]
pub(crate) struct Snapshot {
    pub attempt: TraceId,
    generation: u64,
    origin: Origin,
    pub stage: Stage,
    pub lane_held: bool,
    write_failed: bool,
    elapsed_ms: u64,
    pub fault: Option<Fault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<CaptureProgress>,
}

pub(crate) struct Journal {
    file: TraceJournal,
    // Publish release and its evidence before another capture's failure.
    // Never hold the progress lock across filesystem calls.
    order: Mutex<()>,
}

fn bundle_build() -> Option<u32> {
    use objc2_foundation::{NSBundle, NSString, ns_string};
    let bundle = NSBundle::mainBundle();
    let read = |key: &NSString| {
        bundle
            .objectForInfoDictionaryKey(key)?
            .downcast::<NSString>()
            .ok()
    };
    if read(ns_string!("CFBundleShortVersionString"))?.to_string() != env!("CARGO_PKG_VERSION") {
        return None;
    }
    read(ns_string!("CFBundleVersion"))?
        .to_string()
        .parse()
        .ok()
}

impl Journal {
    pub(crate) fn for_socket(socket: &Path) -> Arc<Self> {
        Arc::new(Self {
            file: TraceJournal::for_socket(socket).with_app_build(bundle_build()),
            order: Mutex::new(()),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_socket_in(socket: &Path, root: &Path) -> Arc<Self> {
        Arc::new(Self {
            file: TraceJournal::for_socket_in(socket, root),
            order: Mutex::new(()),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        self.file.current_path()
    }

    pub(crate) fn file(&self) -> TraceJournal {
        self.file.clone()
    }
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

/// Each new candidate or reopen invalidates the previous node and engine evidence.
pub(super) fn selected(selection: CaptureSelection) {
    CURRENT.with_borrow(|current| {
        if let Some(trace) = current {
            let mut p = trace.0.progress.lock().unwrap();
            if p.held && p.fault.is_none() && matches!(p.stage, Stage::Opening | Stage::Starting) {
                p.startup = Some(CaptureProgress {
                    selection,
                    selected_ms: trace.elapsed_ms(),
                    node_ready_ms: None,
                    engine_ready_ms: None,
                    attached_ms: None,
                    first_frame_ms: None,
                });
            }
        }
    });
}

pub(super) fn checkpoint(set: impl FnOnce(&mut CaptureProgress, u64)) {
    CURRENT.with_borrow(|current| {
        if let Some(trace) = current {
            let mut p = trace.0.progress.lock().unwrap();
            if p.held
                && p.fault.is_none()
                && matches!(p.stage, Stage::Opening | Stage::Starting | Stage::InputNode)
                && let Some(startup) = &mut p.startup
            {
                set(startup, trace.elapsed_ms());
            }
        }
    });
}

pub(super) fn current() -> Option<Trace> {
    CURRENT.with_borrow(Clone::clone)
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
                    domain: SystemErrorDomain::OsStatus,
                    code,
                }),
            ));
        }
    });
}

impl Trace {
    pub(crate) fn new(generation: u64, origin: Origin, journal: Option<Arc<Journal>>) -> Self {
        let operation =
            OperationTrace::new(generation, journal.as_ref().map(|journal| journal.file()));
        Self::for_operation(operation, origin, journal)
    }

    pub(crate) fn for_operation(
        operation: OperationTrace,
        origin: Origin,
        journal: Option<Arc<Journal>>,
    ) -> Self {
        Self(Arc::new(Attempt {
            operation,
            origin,
            journal,
            first_frame: OnceLock::new(),
            progress: Mutex::new(Progress {
                stage: Stage::Permission,
                held: false,
                fault: None,
                fault_logged: false,
                worker_failure: None,
                released_ms: None,
                startup: None,
                returned: None,
            }),
        }))
    }

    pub(crate) fn operation(&self) -> &OperationTrace {
        &self.0.operation
    }

    pub(crate) fn generation(&self) -> u64 {
        self.0.operation.generation()
    }

    fn elapsed_ms(&self) -> u64 {
        self.0.operation.elapsed_ms()
    }

    pub(crate) fn set_stage(&self, stage: Stage) {
        self.0.progress.lock().unwrap().stage = stage;
    }

    pub(super) fn set_current(&self) {
        CURRENT.with_borrow_mut(|slot| *slot = Some(self.clone()));
    }

    /// Called by the tap only after the sink accepted a nonempty frame.
    /// Never acquire the progress lock or write the journal on the audio thread.
    pub(super) fn first_frame(&self) {
        self.0.first_frame.get_or_init(|| self.elapsed_ms());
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
        let (snapshot, fault_logged, completed) = {
            let mut p = self.0.progress.lock().unwrap();
            self.freeze_startup(&mut p);
            p.held = false;
            occupied.store(false, Ordering::Release);
            let snapshot = self.snapshot_at(&p, Some(Stage::Released));
            p.released_ms = Some(snapshot.elapsed_ms);
            (
                snapshot,
                p.fault_logged,
                p.worker_failure.is_none() && p.fault.is_none(),
            )
        };
        published();
        if fault_logged {
            self.log(CaptureEvent::Released, &snapshot);
        } else if completed && snapshot.startup.is_some_and(|s| s.attached_ms.is_some()) {
            self.log_startup(snapshot.startup);
        }
    }

    pub(super) fn worker_failed(&self, stage: Option<Stage>, outcome: Outcome) {
        // The controller may still cancel before accepting the reply. Keep the
        // observation private until it decides the outcome for this generation.
        let mut p = self.0.progress.lock().unwrap();
        if p.held && p.fault.is_none() {
            p.worker_failure = Some(self.observe_fault(&p, stage, outcome));
        }
    }

    fn observe_fault(&self, p: &Progress, stage: Option<Stage>, outcome: Outcome) -> Fault {
        // A timeout cannot inherit a code from an earlier rejected call.
        let returned = p.returned.filter(|_| outcome == Outcome::Failed);
        let stage = stage
            .or_else(|| returned.map(|(stage, _)| stage))
            .unwrap_or(p.stage);
        Fault {
            stage,
            outcome,
            elapsed_ms: self.elapsed_ms(),
            message: message(stage, outcome),
            system_error: returned
                .filter(|(at, _)| *at == stage)
                .and_then(|(_, error)| error),
        }
    }

    pub(crate) fn failure(&self, stage: Option<Stage>, outcome: Outcome) -> Fault {
        let _order = self
            .0
            .journal
            .as_ref()
            .map(|journal| journal.order.lock().unwrap());
        let (fault, mut snapshot, released_ms) = {
            let mut p = self.0.progress.lock().unwrap();
            if let Some(fault) = p.fault {
                return fault;
            }
            let observed = p.worker_failure.take();
            let fault = observed.unwrap_or_else(|| self.observe_fault(&p, stage, outcome));
            self.freeze_startup(&mut p);
            p.fault = Some(fault);
            let mut snapshot = self.snapshot_at(&p, Some(fault.stage));
            let released_ms = observed.and(p.released_ms);
            if released_ms.is_some() {
                // The original worker observed the fault while it held this lane.
                snapshot.lane_held = true;
            }
            (fault, snapshot, released_ms)
        };
        if self.log(CaptureEvent::Failure, &snapshot) {
            self.0.progress.lock().unwrap().fault_logged = true;
            if let Some(elapsed_ms) = released_ms {
                snapshot.stage = Stage::Released;
                snapshot.lane_held = false;
                snapshot.elapsed_ms = elapsed_ms;
                self.log(CaptureEvent::Released, &snapshot);
            }
        }
        fault
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.snapshot_at(&self.0.progress.lock().unwrap(), None)
    }

    fn freeze_startup(&self, p: &mut Progress) {
        if p.fault.is_none()
            && let Some(startup) = &mut p.startup
        {
            startup.first_frame_ms = self.0.first_frame.get().copied();
        }
    }

    fn snapshot_at(&self, p: &Progress, stage: Option<Stage>) -> Snapshot {
        Snapshot {
            attempt: self.0.operation.id(),
            generation: self.0.operation.generation(),
            origin: self.0.origin,
            stage: stage.unwrap_or(if !p.held && p.stage != Stage::Permission {
                Stage::Released
            } else {
                p.stage
            }),
            lane_held: p.held,
            write_failed: self.0.operation.write_failed(),
            elapsed_ms: self.elapsed_ms(),
            fault: p.fault,
            startup: p.startup.map(|mut startup| {
                if p.held && p.fault.is_none() {
                    startup.first_frame_ms = self.0.first_frame.get().copied();
                }
                startup
            }),
        }
    }

    fn log_startup(&self, startup: Option<CaptureProgress>) {
        if let Some(progress) = startup {
            self.0.operation.record(Event::CaptureProgress { progress });
        }
    }

    fn log(&self, event: CaptureEvent, capture: &Snapshot) -> bool {
        if self.0.journal.is_none() {
            return false;
        }
        let fault = capture
            .fault
            .expect("only faults and their releases are logged");
        let failure = event == CaptureEvent::Failure;
        let elapsed_ms = if failure {
            fault.elapsed_ms
        } else {
            capture.elapsed_ms
        };
        let written = self.0.operation.capture(
            elapsed_ms,
            CaptureRecord {
                event,
                origin: capture.origin,
                stage: capture.stage,
                lane_held: capture.lane_held,
                outcome: fault.outcome,
                system_error: if failure { fault.system_error } else { None },
                startup: if failure { capture.startup } else { None },
            },
        );
        if !written {
            let _ = writeln!(
                io::stderr(),
                "VoicePort: cannot write the local audio diagnostic journal."
            );
        }
        written
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn capture_snapshot_distinguishes_release_from_a_missing_release_record() {
        use super::*;
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let root = dir.path();
        let journal = Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
        let trace = Trace::new(1, Origin::Pinned, Some(journal.clone()));
        let occupied = AtomicBool::new(true);
        trace.reserve();
        trace.failure(Some(Stage::InputNode), Outcome::Timeout);
        let before = serde_json::to_value(trace.snapshot()).unwrap();
        assert_eq!(before["write_failed"], false);
        assert_eq!(before["lane_held"], true);

        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(journal.file().lock_path())
            .unwrap();
        lock.try_lock().unwrap();
        trace.release(&occupied);
        drop(lock);
        let after = serde_json::to_value(trace.snapshot()).unwrap();
        assert_eq!(after["attempt"], before["attempt"]);
        assert_eq!(after["fault"], before["fault"]);
        assert_eq!(after["lane_held"], false);
        assert_eq!(after["write_failed"], true);
        assert!(!occupied.load(Ordering::Acquire));
        let report = journal.file().query(trace.operation().id()).unwrap();
        assert_eq!(report.events.len(), 1);
        let next = Trace::new(2, Origin::Pinned, Some(journal));
        assert!(!next.snapshot().write_failed);
        assert!(Trace::new(3, Origin::Pinned, None).snapshot().write_failed);
    }

    #[test]
    fn journal_orders_late_release_before_next_attempt_failure() {
        use super::*;
        use std::{fs, os::unix::fs::PermissionsExt, sync::mpsc, time::Duration};

        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let journal = Journal::for_socket_in(
            &dir.path().join("control.sock"),
            &dir.path().join("diagnostics"),
        );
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
            assert_eq!(row["attempt"], trace.snapshot().attempt.to_string());
            assert_eq!(row["lane_held"], held);
        }
    }
}
