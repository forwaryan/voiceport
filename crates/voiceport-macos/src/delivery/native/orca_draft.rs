//! One-shot local Orca draft transport. No AppKit objects cross the worker boundary.
use super::{Failure, ReplacementFailure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const CAPABILITY: &str = "terminal.draft.runtime-pin.v1";
const BINDING_LIFETIME: Duration = Duration::from_secs(5 * 60);
const CLI_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 64 * 1024;
pub(super) const MAX_TEXT_BYTES: usize = 128 * 1024;

pub(super) struct Operation<T> {
    result: mpsc::Receiver<T>,
    cancelled: Arc<AtomicBool>,
}

impl<T: Send + 'static> Operation<T> {
    fn start(run: impl FnOnce(&AtomicBool) -> T + Send + 'static) -> io::Result<Self> {
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancelled.clone();
        thread::Builder::new()
            .name("orca-draft".into())
            .spawn(move || {
                if !worker_cancel.load(Ordering::Acquire) {
                    let _ = sender.send(run(&worker_cancel));
                }
            })?;
        Ok(Self { result, cancelled })
    }

    pub(super) fn poll(&self, disconnected: T) -> Option<T> {
        match self.result.try_recv() {
            Ok(answer) => Some(answer),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(disconnected),
        }
    }
}

impl<T> Drop for Operation<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Cli {
    pub(super) program: PathBuf,
    pub(super) prefix: Vec<OsString>,
    pub(super) profile: PathBuf,
    pub(super) home: PathBuf,
    pub(super) desktop_pid: i32,
}

#[cfg(test)]
thread_local! {
    pub(super) static FIXTURE_CLI: std::cell::Cell<Option<Cli>> = const { std::cell::Cell::new(None) };
    pub(super) static FIXTURE_CAPTURE_AGE: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

pub(super) enum Discovery {
    Unsupported,
    Bound(Box<Bound>),
}

pub(super) struct Bound {
    cli: Cli,
    runtime: RuntimeIdentity,
    binding: String,
    request_id: Uuid,
    expires: Instant,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RuntimeIdentity {
    pid: i32,
    runtime_id: String,
    transports: Vec<Transport>,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Transport {
    kind: String,
    endpoint: PathBuf,
}

impl Cli {
    pub(super) fn packaged(bundle: &Path, home: PathBuf, desktop_pid: i32) -> Self {
        Self {
            program: bundle.join("Contents/Resources/bin/orca"),
            prefix: Vec::new(),
            profile: home.join("Library/Application Support/orca"),
            home,
            desktop_pid,
        }
    }

    pub(super) fn begin(
        self,
        started: Instant,
    ) -> Result<Operation<Result<Discovery, Failure>>, Failure> {
        #[cfg(test)]
        let started = started - FIXTURE_CAPTURE_AGE.replace(Duration::ZERO);
        Operation::start(move |cancelled| self.bind(started, cancelled))
            .map_err(|_| Failure::DraftUnavailable)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.prefix)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", &self.home)
            .env("ORCA_USER_DATA_PATH", &self.profile)
            .env("ORCA_DISABLE_BUN_AOT_RUNTIME", "1")
            .current_dir("/");
        command
    }

    fn runtime_identity(&self) -> Option<RuntimeIdentity> {
        // The CLI owns runtime authentication. Read only identity fields and
        // verify that the kernel's socket peer is the captured desktop PID.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.profile.join("orca-runtime.json"))
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let mut bytes = Vec::new();
        file.take((MAX_OUTPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_OUTPUT {
            return None;
        }
        let identity: RuntimeIdentity = serde_json::from_slice(&bytes).ok()?;
        let socket = identity
            .transports
            .iter()
            .find(|transport| transport.kind == "unix")?;
        if identity.pid != self.desktop_pid
            || identity.pid <= 0
            || Uuid::parse_str(&identity.runtime_id).ok()?.is_nil()
            || socket_peer_pid(&socket.endpoint).ok()? != identity.pid
        {
            return None;
        }
        Some(identity)
    }

    fn bind(self, started: Instant, cancelled: &AtomicBool) -> Result<Discovery, Failure> {
        let unavailable = Failure::DraftUnavailable;
        let help = run_cli(
            self.command().args(["terminal", "draft-bind", "--help"]),
            None,
            cancelled,
        )
        .map_err(|_| unavailable)?;
        if help.unsupported() {
            return Ok(Discovery::Unsupported);
        }
        if !help.success {
            return Err(unavailable);
        }
        let runtime = self.runtime_identity().ok_or(unavailable)?;
        let status = run_cli(
            self.command()
                .args(["status", "--environment", "local", "--json"]),
            None,
            cancelled,
        )
        .map_err(|_| unavailable)?
        .json()
        .ok_or(unavailable)?;
        let result = &status["result"];
        let reported = &result["runtime"];
        if status["ok"].as_bool() != Some(true)
            || result["target"]["kind"].as_str() != Some("local")
            || result["app"]["running"].as_bool() != Some(true)
            || result["app"]["pid"].as_i64() != Some(i64::from(self.desktop_pid))
            || reported["reachable"].as_bool() != Some(true)
            || reported["runtimeId"].as_str() != Some(&runtime.runtime_id)
            || !reported["capabilities"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(CAPABILITY)))
            || self.runtime_identity().as_ref() != Some(&runtime)
        {
            return Err(unavailable);
        }
        let response = run_cli(
            self.command().args([
                "terminal",
                "draft-bind",
                "--environment",
                "local",
                "--expected-runtime-id",
                &runtime.runtime_id,
                "--json",
            ]),
            None,
            cancelled,
        )
        .map_err(|_| unavailable)?
        .json()
        .ok_or(unavailable)?;
        let result = same_runtime_result(&response, &runtime.runtime_id).ok_or(unavailable)?;
        match result["state"].as_str() {
            Some("bound") => {
                let binding = result["binding"]
                    .as_str()
                    .filter(|id| {
                        !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
                    })
                    .ok_or(unavailable)?;
                let bound = Bound {
                    cli: self,
                    runtime,
                    binding: binding.to_owned(),
                    request_id: Uuid::new_v4(),
                    expires: started + BINDING_LIFETIME,
                };
                bound.check_expiry()?;
                Ok(Discovery::Bound(Box::new(bound)))
            }
            Some("refused") => Err(Failure::DraftRefused),
            _ => Err(unavailable),
        }
    }
}

impl Bound {
    pub(super) fn check_expiry(&self) -> Result<(), Failure> {
        if Instant::now() >= self.expires {
            Err(Failure::DraftExpired)
        } else {
            Ok(())
        }
    }

    pub(super) fn submit(
        self,
        text: String,
    ) -> Result<Operation<Result<(), ReplacementFailure>>, ReplacementFailure> {
        use ReplacementFailure::BeforeWrite;
        self.check_expiry().map_err(BeforeWrite)?;
        Operation::start(move |cancelled| self.write(&text, cancelled))
            .map_err(|_| BeforeWrite(Failure::DraftUnavailable))
    }

    fn write(self, text: &str, cancelled: &AtomicBool) -> Result<(), ReplacementFailure> {
        use ReplacementFailure::{BeforeWrite, Uncertain};
        if self.cli.runtime_identity().as_ref() != Some(&self.runtime) {
            return Err(BeforeWrite(Failure::DraftUnavailable));
        }
        self.check_expiry().map_err(BeforeWrite)?;
        let request_id = self.request_id.to_string();
        let response = run_cli(
            self.cli.command().args([
                "terminal",
                "draft-write",
                "--environment",
                "local",
                "--expected-runtime-id",
                &self.runtime.runtime_id,
                "--binding",
                &self.binding,
                "--request-id",
                &request_id,
                "--text-stdin",
                "--json",
            ]),
            Some(text.as_bytes()),
            cancelled,
        )
        .ok()
        .and_then(Output::json);
        match response
            .as_ref()
            .and_then(|response| same_runtime_result(response, &self.runtime.runtime_id))
            .and_then(|result| result["state"].as_str())
        {
            Some("accepted") => Ok(()),
            Some("refused") => Err(BeforeWrite(Failure::DraftRefused)),
            _ => Err(Uncertain(Failure::DraftUnknown)),
        }
    }
}

fn same_runtime_result<'a>(response: &'a Value, runtime_id: &str) -> Option<&'a Value> {
    if response["ok"].as_bool() == Some(true)
        && response["_meta"]["runtimeId"].as_str() == Some(runtime_id)
    {
        response.get("result")
    } else {
        None
    }
}

fn socket_peer_pid(path: &Path) -> io::Result<i32> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path.len() >= address.sun_path.len() || path.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    address.sun_len = std::mem::size_of_val(&address) as u8;
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(path) {
        *slot = *byte as libc::c_char;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    nonblocking(&socket)?;
    if unsafe {
        libc::connect(
            fd,
            (&address as *const libc::sockaddr_un).cast(),
            address.sun_len.into(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut pid: libc::pid_t = 0;
    let mut length = std::mem::size_of_val(&pid) as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

struct Output {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    fn unsupported(&self) -> bool {
        !self.success
            && [&self.stdout, &self.stderr].iter().any(|output| {
                output.split(|byte| *byte == b'\n').next()
                    == Some(b"Unknown command: terminal draft-bind")
            })
    }

    fn json(self) -> Option<Value> {
        self.success
            .then(|| serde_json::from_slice(&self.stdout).ok())
            .flatten()
    }
}

fn nonblocking(file: &impl AsRawFd) -> io::Result<()> {
    let fd = file.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain(pipe: &mut impl Read, bytes: &mut Vec<u8>) -> io::Result<()> {
    match pipe
        .take((MAX_OUTPUT + 1 - bytes.len()) as u64)
        .read_to_end(bytes)
    {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(error),
    }
    if bytes.len() > MAX_OUTPUT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn run_cli(
    command: &mut Command,
    input: Option<&[u8]>,
    cancelled: &AtomicBool,
) -> io::Result<Output> {
    check_running(cancelled, Instant::now() + CLI_TIMEOUT)?;
    let mut child = command
        .process_group(0)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = pump(&mut child, input.unwrap_or_default(), cancelled);
    if result.is_err() {
        // Stop only our child group. An RPC that already crossed the socket
        // cannot be undone by local cancellation or termination.
        if matches!(child.try_wait(), Ok(None)) {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        }
        let _ = child.wait();
    }
    result
}

fn pump(child: &mut Child, mut input: &[u8], cancelled: &AtomicBool) -> io::Result<Output> {
    let deadline = Instant::now() + CLI_TIMEOUT;
    // Keep stdin on Child until EOF or until run_cli kills a failed child.
    let mut stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut stderr = child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?;
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    if let Some(stdin) = &child.stdin {
        nonblocking(stdin)?;
    }
    let mut output = Output {
        success: false,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    loop {
        check_running(cancelled, deadline)?;
        if input.is_empty() {
            child.stdin.take();
        } else if let Some(stdin) = &mut child.stdin {
            match stdin.write(input) {
                Ok(count) => input = &input[count..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        drain(&mut stdout, &mut output.stdout)?;
        drain(&mut stderr, &mut output.stderr)?;
        if let Some(status) = child.try_wait()? {
            drain(&mut stdout, &mut output.stdout)?;
            drain(&mut stderr, &mut output.stderr)?;
            output.success = status.success() && input.is_empty();
            return Ok(output);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn check_running(cancelled: &AtomicBool, deadline: Instant) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::ErrorKind::Interrupted.into())
    } else if Instant::now() >= deadline {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(())
    }
}
