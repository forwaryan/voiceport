//! GitHub release selection and verified update staging.
mod download_progress;
mod github;
mod install;

use ring::digest;
use serde::Deserialize;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use voiceport_control::trace::update::{
    Event as UpdateEvent, Failure as UpdateFailure, LookupFailure, TransferStage,
};

pub(super) use download_progress::{DownloadProgress, DownloadSnapshot};
pub(super) use install::{QUIT_ACK, Staged, apply, checkable_installation};

pub(super) const RELEASES_PAGE: &str = "https://github.com/forwaryan/voiceport/releases";
const MAX_ZIP: u64 = 64 * 1024 * 1024;
const INVALID_DOWNLOAD: &str = "更新包不完整、格式异常或大小与发布信息不符。";
const HASH_MISMATCH: &str = "更新包未通过 SHA-256 校验，已停止安装。";
pub(super) const TEST_BUILD_UPDATES_DISABLED: &str = "VoicePort Test 已停用软件更新。";
pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) type CheckResult<T> = std::result::Result<T, CheckError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CheckError {
    pub(super) message: &'static str,
    pub(super) code: LookupFailure,
}

impl CheckError {
    pub(super) fn local(message: &'static str) -> Self {
        Self {
            message,
            code: LookupFailure::Unknown,
        }
    }

    pub(super) fn lookup(message: &'static str, code: LookupFailure) -> Self {
        Self { message, code }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Version([u32; 3]);

impl Version {
    fn parse(input: &str) -> Option<Self> {
        let mut parts = input.split('.');
        let mut values = [0; 3];
        for value in &mut values {
            let part = parts.next()?;
            if part.is_empty()
                || (part.len() > 1 && part.starts_with('0'))
                || !part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            *value = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(values))
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    digest: Option<String>,
    size: u64,
    state: String,
}

#[derive(Debug)]
pub(super) struct Update {
    pub(super) version: String,
    tag: String,
    asset_name: String,
    id: u64,
    digest: [u8; 32],
    pub(super) bytes: u64,
    source: github::Source,
}

#[derive(Debug)]
pub(super) enum Check {
    Current {
        latest: String,
        local_newer: bool,
    },
    Available(Update),
    Incompatible {
        latest: String,
        reason: &'static str,
    },
}

impl Release {
    fn mac_asset(&self) -> Result<(&Asset, [u8; 32])> {
        if !cfg!(target_arch = "aarch64") {
            return Err("此发行包仅支持搭载 Apple 芯片的 Mac。");
        }
        let versioned = format!("VoicePort-{}-macos-arm64.zip", self.tag_name);
        let mut candidates = self
            .assets
            .iter()
            .filter(|asset| asset.name == versioned || asset.name == "VoicePort-macos-arm64.zip");
        let asset = candidates.next().ok_or("此版本缺少 macOS arm64 更新包。")?;
        if candidates.next().is_some()
            || asset.id == 0
            || !(1..=MAX_ZIP).contains(&asset.size)
            || asset.state != "uploaded"
        {
            return Err("macOS 更新包的发布信息无效或存在重名候选。");
        }
        let hash = asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("发布缺少有效的 SHA-256，无法校验更新包。")?;
        let mut digest = [0; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte =
                u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).map_err(|_| "更新包摘要无效。")?;
        }
        Ok((asset, digest))
    }
}

fn release_update(bytes: &[u8], current: Version, source: github::Source) -> CheckResult<Check> {
    let release: Release = serde_json::from_slice(bytes)
        .map_err(|_| CheckError::lookup("无法读取 GitHub 发布信息。", LookupFailure::Parse))?;
    if release.draft || release.prerelease {
        return Err(CheckError::lookup(
            "GitHub 未返回正式可用的发行版本。",
            LookupFailure::Parse,
        ));
    }
    let latest = release
        .tag_name
        .strip_prefix('v')
        .ok_or_else(|| CheckError::lookup("GitHub 发布版本号无效。", LookupFailure::Parse))?;
    let next = Version::parse(latest)
        .ok_or_else(|| CheckError::lookup("GitHub 发布版本号无效。", LookupFailure::Parse))?;
    let (asset, digest) = match release.mac_asset() {
        Ok(asset) => asset,
        Err(reason) => {
            return Ok(Check::Incompatible {
                latest: latest.into(),
                reason,
            });
        }
    };
    if next <= current {
        return Ok(Check::Current {
            latest: latest.into(),
            local_newer: next < current,
        });
    }
    Ok(Check::Available(Update {
        version: latest.into(),
        tag: release.tag_name.clone(),
        asset_name: asset.name.clone(),
        id: asset.id,
        digest,
        bytes: asset.size,
        source,
    }))
}

pub(super) fn check(home: &Path, running: &str) -> CheckResult<Check> {
    check_with(running, || github::latest(home))
}

fn check_with(
    running: &str,
    fetch_latest: impl FnOnce() -> CheckResult<(Vec<u8>, github::Source)>,
) -> CheckResult<Check> {
    let current =
        Version::parse(running).ok_or_else(|| CheckError::local("无法识别当前应用版本号。"))?;
    let (bytes, source) = fetch_latest()?;
    release_update(&bytes, current, source)
}

#[cfg(debug_assertions)]
pub(crate) fn check_fixture_release(running: &str, release: Result<Vec<u8>>) -> CheckResult<Check> {
    check_with(running, || {
        let bytes =
            release.map_err(|message| CheckError::lookup(message, LookupFailure::Unknown))?;
        Ok((bytes, github::Source::Public))
    })
}

#[derive(Debug)]
struct CommandFailed(ExitStatus);

impl std::fmt::Display for CommandFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "command failed ({})", self.0)
    }
}

impl std::error::Error for CommandFailed {}

fn bounded_output(command: &mut Command, limit: u64, timeout: Duration) -> io::Result<Vec<u8>> {
    bounded_output_with_progress(command, limit, Instant::now() + timeout, None)
}

// The single channel slot is only a wakeup. All reads, including those made
// while the slot is full, advance this attempt's clock and rate sample in order.
struct CommandOutput {
    snapshot: DownloadSnapshot,
    until: Instant,
    result: Option<io::Result<Vec<u8>>>,
}

impl CommandOutput {
    fn received(
        &mut self,
        count: u64,
        at: Instant,
        idle: Duration,
        deadline: Instant,
        wake: &mpsc::SyncSender<()>,
    ) -> io::Result<()> {
        if at >= self.until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.snapshot.received_at(count, at);
        self.until = if self.snapshot.total == Some(count) {
            deadline
        } else {
            deadline.min(at + idle)
        };
        match wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

fn receive_output(
    output: &Mutex<CommandOutput>,
    mut wait: impl FnMut(Duration) -> std::result::Result<(), mpsc::RecvTimeoutError>,
    deadline: Instant,
    progress: Option<&DownloadProgress>,
    now: impl Fn() -> Instant,
) -> io::Result<(Vec<u8>, Instant)> {
    let mut until = output.lock().unwrap().until;
    loop {
        // Even a timeout can race a timely read. Inspect the state before deciding.
        let wake = wait(until.saturating_duration_since(now()));
        let mut state = output.lock().unwrap();
        let observed = now();
        if observed >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        until = state.until;
        let snapshot = state.snapshot;
        let result = state.result.take();
        drop(state);
        // Never hold the reader's lock while publishing to the UI.
        if let Some(progress) = progress {
            progress.publish(snapshot);
        }
        if let Some(result) = result {
            return Ok((result?, until));
        }
        if observed >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if wake == Err(mpsc::RecvTimeoutError::Disconnected) {
            return Err(io::Error::other("command output interrupted"));
        }
    }
}

fn observe_exit(progress: Option<&DownloadProgress>, status: ExitStatus) {
    if let Some(progress) = progress {
        progress.observe(if status.success() {
            TransferStage::CliExited
        } else {
            TransferStage::CliExitFailed
        });
    }
}

fn bounded_output_with_progress(
    command: &mut Command,
    limit: u64,
    deadline: Instant,
    progress: Option<(&DownloadProgress, Duration)>,
) -> io::Result<Vec<u8>> {
    let snapshot = progress.map(|(p, _)| p.snapshot()).unwrap_or_default();
    let idle = progress.map(|(_, idle)| idle);
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some((progress, _)) = progress {
        progress.observe(TransferStage::CliStarted);
    }
    let mut output = child.stdout.take().expect("piped stdout").take(limit + 1);
    let (tx, rx) = mpsc::sync_channel(1);
    let state = Arc::new(Mutex::new(CommandOutput {
        snapshot,
        until: idle.map_or(deadline, |d| deadline.min(Instant::now() + d)),
        result: None,
    }));
    let reader = Arc::clone(&state);
    let read_thread = thread::Builder::new().spawn(move || {
        let result = if let Some(idle) = idle {
            let mut bytes = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                match output.read(&mut chunk) {
                    Ok(0) => break Ok(bytes),
                    Ok(n) => {
                        let at = Instant::now();
                        let count = (bytes.len() + n) as u64;
                        if count <= limit
                            && let Err(error) = reader
                                .lock()
                                .unwrap()
                                .received(count, at, idle, deadline, &tx)
                        {
                            break Err(error);
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => break Err(error),
                }
            }
        } else {
            let mut bytes = Vec::new();
            output.read_to_end(&mut bytes).map(|_| bytes)
        };
        // Closing the sender wakes the receiver even for commands without progress.
        reader.lock().unwrap().result = Some(result);
        drop(tx);
    });
    let result = (|| {
        read_thread?;
        let progress = progress.map(|(p, _)| p);
        let wait = |timeout| rx.recv_timeout(timeout);
        let (bytes, until) = match receive_output(&state, wait, deadline, progress, Instant::now) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut && Instant::now() < deadline => {
                if let Some(status) = child.try_wait()? {
                    observe_exit(progress, status);
                    return Err(io::Error::other(CommandFailed(status)));
                }
                return Err(error);
            }
            result => result?,
        };
        if bytes.len() as u64 > limit {
            if let Some(progress) = progress {
                progress.reject_length();
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "command output limit",
            ));
        }
        loop {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(status) = child.try_wait()? {
                observe_exit(progress, status);
                return if status.success() {
                    Ok(bytes)
                } else {
                    Err(io::Error::other(CommandFailed(status)))
                };
            }
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "command exit deadline",
                ));
            }
            thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        child.wait().map_err(io::Error::other)?;
    }
    result
}

fn verify_download(bytes: &[u8], update: &Update) -> StageResult<()> {
    if bytes.len() as u64 != update.bytes {
        return Err((INVALID_DOWNLOAD, UpdateFailure::Length));
    }
    if digest::digest(&digest::SHA256, bytes).as_ref() != update.digest {
        return Err((HASH_MISMATCH, UpdateFailure::Verification));
    }
    Ok(())
}

pub(super) type StageResult<T = Staged> = std::result::Result<T, (&'static str, UpdateFailure)>;

pub(super) fn installable_location(destination: &Path) -> bool {
    install::PersonalInstall::current(destination).is_ok()
}

pub(super) fn stage(
    home: &Path,
    destination: &Path,
    update: &Update,
    progress: &DownloadProgress,
) -> StageResult {
    let target = install::PersonalInstall::current(destination)
        .map_err(|error| (error, UpdateFailure::Preparation))?;
    let download = github::download(home, update, progress);
    verify_and_stage(update, progress, download, |bytes| {
        install::stage(&target, &update.version, bytes)
    })
}

fn verify_and_stage(
    update: &Update,
    progress: &DownloadProgress,
    download: Result<Vec<u8>>,
    stage: impl FnOnce(&[u8]) -> StageResult,
) -> StageResult {
    let bytes = download.map_err(|error| {
        let attempt = progress.snapshot();
        let failure = if attempt.outcome == Some(download_progress::TransferOutcome::InvalidAsset)
            && attempt.length_mismatch
        {
            UpdateFailure::Length
        } else if attempt.route.is_some() {
            UpdateFailure::Transfer
        } else {
            UpdateFailure::Preparation
        };
        (error, failure)
    })?;
    progress.verifying();
    verify_download(&bytes, update)?;
    progress.enqueue(UpdateEvent::DigestVerified);
    stage(&bytes)
}

#[cfg(test)]
mod tests;
#[cfg(all(test, target_arch = "aarch64"))]
pub(crate) use tests::fixture_release_check;
