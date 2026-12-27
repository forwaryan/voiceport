//! Shared native update state for the workbench, menu and control endpoint.
use super::*;
use crate::app_update::{self, Check, DownloadProgress, DownloadSnapshot, Staged, Update};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use voiceport_control::{
    Response,
    trace::{
        TraceId,
        update::{self as diagnostics, Event as UpdateEvent, Failure as UpdateFailure, Origin},
    },
};

#[cfg(debug_assertions)]
mod fixture;
#[cfg(debug_assertions)]
pub(super) use fixture::release as fixture_release;
mod control;
mod page;
mod presentation;
mod schedule;

pub(super) use presentation::{UpdateViewPhase, UpdateViewSnapshot};
use schedule::Schedule;

const DOWNLOAD_REFRESH: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct UpdateUi {
    version: OnceCell<String>,
    initialized: bool,
    schedule: Schedule,
    state: State,
    last_check: CheckSummary,
    pub(super) journal: Option<diagnostics::Journal>,
    trace: Option<Arc<diagnostics::Trace>>,
    page: Option<page::Page>,
    page_was_visible: bool,
    #[cfg(debug_assertions)]
    fixture: Option<CheckFixture>,
    #[cfg(debug_assertions)]
    workbench_fixture: Option<fixture::WorkbenchActions>,
    #[cfg(debug_assertions)]
    fixture_handoffs: Option<usize>,
    #[cfg(debug_assertions)]
    fixture_defaults: Option<Retained<NSUserDefaults>>,
}

impl UpdateUi {
    fn finish_check(
        &mut self,
        manual: bool,
        result: app_update::CheckResult<Check>,
        previous: Option<Cached>,
    ) -> State {
        let event = self.last_check.record(&result);
        self.record(event);
        let fresh = matches!(result, Ok(Check::Available(_)));
        let mut state = State::checked(manual, result, previous);
        if fresh && let State::Offered(offer) = &mut state {
            offer.check_id = self.trace.as_deref().map(diagnostics::Trace::id);
        }
        state
    }

    fn check_location(&self) -> (PathBuf, PathBuf) {
        #[cfg(debug_assertions)]
        if let Some(fixture) = &self.fixture {
            return (fixture.installed.clone(), fixture.home.clone());
        }
        location()
    }

    fn checkable_location(&self) -> bool {
        let (installed, home) = self.check_location();
        app_update::checkable_installation(&installed, &home)
    }

    fn silent_automatic_offer(&self) -> bool {
        !self.schedule.enabled
            && matches!(&self.state, State::Offered(offer)
                if offer.automatic_discovery && offer.refresh_error.is_none() && offer.download_error.is_none())
    }

    fn installable_location(&self) -> bool {
        let (installed, _home) = self.check_location();
        #[cfg(debug_assertions)]
        if self.fixture.is_some() && self.workbench_fixture.is_some() {
            return app_update::checkable_installation(&installed, &_home);
        }
        app_update::installable_location(&installed)
    }

    fn record(&self, event: diagnostics::Event) {
        if let Some(trace) = &self.trace {
            trace.record(event);
        }
    }

    pub(super) fn running_version(&self) -> String {
        #[cfg(debug_assertions)]
        if self.fixture.is_some() {
            return env!("CARGO_PKG_VERSION").into();
        }
        self.version.get_or_init(current_version).clone()
    }
}

#[derive(Default)]
struct CheckSummary {
    latest: Option<String>,
    state: Option<&'static str>,
    reason: Option<&'static str>,
}

const UNSUPPORTED_LOCATION: &str = "请使用应用程序目录中的 VoicePort.app。";
const CHECK_UNAVAILABLE: &str = "无法启动后台检查，请稍后重试。";
const CHECK_INTERRUPTED: &str = "检查更新已中断。";

impl CheckSummary {
    fn record(&mut self, result: &app_update::CheckResult<Check>) -> diagnostics::Event {
        use diagnostics::CheckResult::*;
        let (state, outcome, latest, reason, lookup) = match result {
            Ok(Check::Available(update)) => (
                "update_available",
                UpdateAvailable,
                Some(&update.version),
                None,
                None,
            ),
            Ok(Check::Current {
                latest,
                local_newer,
            }) => {
                let (state, outcome) = if *local_newer {
                    ("local_newer", LocalNewer)
                } else {
                    ("up_to_date", UpToDate)
                };
                (state, outcome, Some(latest), None, None)
            }
            Ok(Check::Incompatible { latest, reason }) => (
                "incompatible",
                Incompatible,
                Some(latest),
                Some(*reason),
                None,
            ),
            Err(error) => {
                let (outcome, lookup) = match error.message {
                    UNSUPPORTED_LOCATION => (UnsupportedInstallation, None),
                    CHECK_UNAVAILABLE => (WorkerUnavailable, None),
                    CHECK_INTERRUPTED => (Interrupted, None),
                    _ => (LookupFailed, Some(error.code)),
                };
                ("failed", outcome, None, Some(error.message), lookup)
            }
        };
        self.state = Some(state);
        self.reason = reason;
        if let Some(latest) = latest {
            self.latest = Some(latest.clone());
        }
        // The cached version may predate a failed check. Only use this result.
        diagnostics::Event::Checked {
            outcome,
            latest_version: latest.and_then(|v| v.clone().try_into().ok()),
            reason: lookup,
        }
    }
}

#[cfg(debug_assertions)]
pub(super) type FixtureRelease = app_update::Result<Vec<u8>>;

#[cfg(debug_assertions)]
#[derive(Clone)]
struct CheckFixture {
    home: PathBuf,
    installed: PathBuf,
    requests: mpsc::Sender<mpsc::Sender<FixtureRelease>>,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking {
        manual: bool,
        receiver: Receiver<app_update::CheckResult<Check>>,
        previous: Option<Cached>,
    },
    Offered(Offer),
    Downloading {
        receiver: Receiver<app_update::StageResult>,
        offer: Offer,
        progress: DownloadProgress,
        next_refresh: Instant,
        auto_install: bool,
    },
    Ready(PreparedUpdate),
    Installing,
    Notice(Notice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetainedResult {
    None,
    Text,
    Raw,
    TextAndRaw,
    Audio,
    TextAndAudio,
}

impl RetainedResult {
    fn when_idle(c: &Controller) -> Result<Self, &'static str> {
        match c.state.phase {
            Phase::Permissions => return Err("听写正在准备。请等准备结束或取消听写。"),
            Phase::Recording => return Err("正在录音。请先停止并转写，或取消听写。"),
            Phase::Transcribing => return Err("正在转写。请等转写完成或取消听写。"),
            Phase::Delivering => return Err("正在投递文字。请等待投递完成。"),
            Phase::Stopping => {
                return Err("听写正在结束或清理。请等待。如面板提示清理待确认，可按提示处理。");
            }
            Phase::Idle | Phase::Ready | Phase::Failed => {}
        }
        if c.source_tests.busy() {
            return Err("来源测试正在运行或清理。请等待或在来源测试中停止测试。");
        }
        if c.microphone_test_running() {
            return Err("麦克风正在测试。请在设置中停止测试或等待结束。");
        }
        if c.file_jobs.busy() {
            return Err("音频文件转写正在运行或清理。请等待当前任务结束。");
        }
        if c.busy() {
            return Err("文字投递尚未完成。请等待当前任务结束。");
        }
        if c.discovering() {
            return Err("正在检查本地模型。请等检查完成。");
        }
        let text = c.has_unretrieved_dictation_text();
        let raw = c.has_unretrieved_raw_transcript();
        Ok(match (text, raw, c.has_retained_recording()) {
            (false, false, false) => Self::None,
            (true, false, false) => Self::Text,
            (false, true, false) => Self::Raw,
            (true, true, false) => Self::TextAndRaw,
            (false, false, true) => Self::Audio,
            (_, _, true) => Self::TextAndAudio,
        })
    }

    fn guidance(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Text => Some("请在「听写结果」复制本次原文或正文，避免退出时丢失文字。"),
            Self::Raw => Some("退出会丢失原始转写。请在「听写结果」打开「查看识别原文」并复制。"),
            Self::TextAndRaw => {
                Some("请在「听写结果」复制并保存正文，再打开「查看识别原文」复制原始转写。")
            }
            Self::Audio => {
                Some("本次退出会释放失败的录音，重启后无法再重试。可以先回到听写页面重试转写。")
            }
            Self::TextAndAudio => Some(
                "本次退出会清除仍保留的文字并释放失败的录音。请先保存需要保留的文字，或重试转写。",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InstallSnapshot {
    generation: u64,
    retained: RetainedResult,
    file_result: Option<u64>,
    cli_result: bool,
}

const UNSAVED_FILE_RESULT: &str = "退出会清除尚未导出的文件转写结果。请在文件转写页面导出，或用原操作编号运行 voiceport file export。";

struct Offer {
    candidate: Arc<Update>,
    check_id: Option<TraceId>,
    download_id: Option<TraceId>,
    automatic_discovery: bool,
    refresh_error: Option<&'static str>,
    download_error: Option<FailedDownload>,
}

impl Offer {
    fn new(candidate: Update, automatic_discovery: bool) -> Self {
        Self {
            candidate: Arc::new(candidate),
            check_id: None,
            download_id: None,
            automatic_discovery,
            refresh_error: None,
            download_error: None,
        }
    }
}

struct FailedDownload {
    reason: &'static str,
    progress: DownloadSnapshot,
}

struct PreparedUpdate {
    staged: Staged,
    download_id: Option<TraceId>,
    refresh_error: Option<&'static str>,
    install_error: Option<&'static str>,
    progress: DownloadSnapshot,
    auto_install: bool,
}

impl PreparedUpdate {
    fn cancel_auto_install(&mut self) {
        if std::mem::take(&mut self.auto_install) {
            self.install_error = None;
        }
    }
}

enum Cached {
    Offer(Offer),
    Download(PreparedUpdate),
}

struct Notice {
    title: &'static str,
    reason: &'static str,
    latest: Option<String>,
    show_release: bool,
}

impl Notice {
    fn failure(title: &'static str, reason: &'static str) -> Self {
        Self {
            title,
            reason,
            latest: None,
            show_release: true,
        }
    }

    fn detail(&self, current: &str) -> String {
        format!(
            "{}\n\n{}",
            versions(current, self.latest.as_deref()),
            self.reason
        )
    }
}

impl State {
    fn busy(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Checking { .. } => Some(("checking", "An update check is already running.")),
            Self::Downloading { .. } => Some((
                "downloading",
                "The App is downloading and verifying an update.",
            )),
            Self::Installing => Some(("installing", "The App is handling update installation.")),
            _ => None,
        }
    }

    fn checked(
        manual: bool,
        result: app_update::CheckResult<Check>,
        previous: Option<Cached>,
    ) -> Self {
        match result {
            Ok(Check::Available(candidate)) => Self::Offered(Offer::new(candidate, !manual)),
            Ok(Check::Current {
                latest,
                local_newer,
            }) if manual => Self::Notice(Notice {
                title: if local_newer {
                    "当前版本较新"
                } else {
                    "已是最新版本"
                },
                reason: if local_newer {
                    "当前版本比 GitHub 的最新发行版本更新。"
                } else {
                    "当前版本与 GitHub 的最新发行版本一致。"
                },
                latest: Some(latest),
                show_release: false,
            }),
            Ok(Check::Incompatible { latest, reason }) if manual => Self::Notice(Notice {
                title: "更新包不可用",
                reason,
                latest: Some(latest),
                show_release: true,
            }),
            Err(error) => match previous {
                Some(Cached::Offer(mut offer)) => {
                    offer.refresh_error = Some(error.message);
                    Self::Offered(offer)
                }
                Some(Cached::Download(mut prepared)) => {
                    prepared.refresh_error = Some(error.message);
                    Self::Ready(prepared)
                }
                None if manual => Self::Notice(Notice::failure("无法检查更新", error.message)),
                None => Self::Idle,
            },
            Ok(_) => Self::Idle,
        }
    }

    fn download_failure(&self) -> Option<&FailedDownload> {
        match self {
            Self::Offered(offer) => offer.download_error.as_ref(),
            _ => None,
        }
    }

    #[cfg(test)]
    fn can_refresh(&self) -> bool {
        matches!(self, Self::Offered(..) | Self::Ready(..))
    }

    fn menu_title(&self, current: &str) -> String {
        match self {
            Self::Idle => "软件更新…".into(),
            Self::Checking { .. } => format!("正在检查更新… · {}", versions(current, None)),
            Self::Offered(offer) => match (offer.download_error.as_ref(), offer.refresh_error) {
                (Some(_), _) => format!("无法准备更新… · {}", versions(current, None)),
                (None, None) => format!(
                    "发现新版本… · {}",
                    versions(current, Some(&offer.candidate.version))
                ),
                (None, Some(_)) => format!(
                    "刷新失败… · {}",
                    cached_versions(current, &offer.candidate.version)
                ),
            },
            Self::Downloading { progress, .. } => {
                let snapshot = progress.snapshot();
                let transfer = presentation::UpdateTransfer::read(
                    snapshot,
                    !snapshot.verifying,
                    Instant::now(),
                );
                download_title(transfer, snapshot.verifying)
            }
            Self::Installing => "正在处理更新安装…".into(),
            Self::Ready(prepared) if prepared.auto_install => {
                format!("v{} 已校验，等待重启…", prepared.staged.version)
            }
            Self::Ready(prepared) => match (prepared.refresh_error, prepared.install_error) {
                (Some(_), _) => format!(
                    "已校验 · 刷新失败… · {}",
                    cached_versions(current, &prepared.staged.version)
                ),
                (None, Some(_)) => format!("v{} 已校验，未安装…", prepared.staged.version),
                (None, None) => format!("v{} 已校验，可安装…", prepared.staged.version),
            },
            Self::Notice(notice) => format!(
                "{}… · {}",
                notice.title,
                versions(current, notice.latest.as_deref())
            ),
        }
    }
}

fn download_title(transfer: presentation::UpdateTransfer, verifying: bool) -> String {
    if verifying {
        return match transfer.percent {
            Some(percent) => format!("下载完成 {percent}% · 正在校验并暂存…"),
            None => "下载完成 · 正在校验并暂存…".into(),
        };
    }
    if transfer.awaiting_confirmation() {
        return "已收齐，等待传输确认…".into();
    }
    if transfer.received_bytes == 0 {
        return match transfer.total_bytes {
            Some(total) => format!("正在连接下载… · {}", download_bytes(total)),
            None => "正在连接下载…".into(),
        };
    }
    let mut title = match transfer.percent {
        Some(percent) => format!("下载中 {percent}%"),
        None => format!(
            "下载中 · {} · 百分比不可用",
            download_bytes(transfer.received_bytes)
        ),
    };
    if let Some(rate) = transfer.bytes_per_second {
        title.push_str(&format!(" · {}", download_speed(rate)));
    }
    title
}

fn download_speed(rate: f64) -> String {
    if rate < 1.0 {
        "<1 B/s".into()
    } else {
        format!("{}/s", download_bytes(rate as u64))
    }
}

fn download_bytes(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1_000.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

fn versions(current: &str, latest: Option<&str>) -> String {
    match latest {
        Some(latest) => format!("当前 {current} · 最新 {latest}"),
        None => format!("当前 {current}"),
    }
}

fn cached_versions(current: &str, known: &str) -> String {
    format!("当前 {current} · 上次已知 {known}")
}

fn current_version() -> String {
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|value| value.to_string())
        .unwrap_or_else(|| "未知".into())
}

fn location() -> (PathBuf, PathBuf) {
    (
        PathBuf::from(NSBundle::mainBundle().bundlePath().to_string()),
        PathBuf::from(objc2_foundation::NSHomeDirectory().to_string()),
    )
}

fn alert(mtm: MainThreadMarker, title: &str, detail: &str, buttons: &[&str]) -> NSModalResponse {
    NSApplication::sharedApplication(mtm).activate();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    for button in buttons {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    alert.runModal()
}

fn release_page() {
    if let Some(url) =
        objc2_foundation::NSURL::URLWithString(&NSString::from_str(app_update::RELEASES_PAGE))
    {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

impl Delegate {
    fn update_message(&self, title: &str, detail: &str, show_release: bool) {
        let buttons: &[&str] = if show_release {
            &["好", "查看发布页"]
        } else {
            &["好"]
        };
        if alert(self.mtm(), title, detail, buttons) == NSAlertSecondButtonReturn && show_release {
            release_page();
        }
    }

    fn refresh_update_views(&self) {
        self.update_menu();
        let update = self.ivars().update.borrow();
        if let Some(page) = &update.page {
            let visible = page.is_visible();
            // The fixture keeps its own window unshown and exercises synchronous action repaint.
            #[cfg(debug_assertions)]
            let visible = visible
                || (update.workbench_fixture.is_some()
                    && self.ivars().workbench.get().is_some_and(|shell| {
                        shell.selected_page() == Some(workbench::Page::Updates)
                    }));
            if visible {
                self.render_update_page(&update, page);
            }
        }
    }

    pub(super) fn refresh_opened_update_page(&self) {
        let mut update = self.ivars().update.borrow_mut();
        let visible = update.page.as_ref().is_some_and(page::Page::is_visible);
        let was_visible = std::mem::replace(&mut update.page_was_visible, visible);
        if visible
            && !was_visible
            && let Some(page) = &update.page
        {
            self.render_update_page(&update, page);
        }
    }

    fn render_update_page(&self, update: &UpdateUi, page: &page::Page) {
        let quitting = self.ivars().quitting.get();
        let disabled = self.updates_disabled();
        let (automatic, hours) = self.update_settings(update);
        page.render_preferences(
            automatic && !disabled,
            hours,
            !quitting && !disabled && update.checkable_location(),
        );
        page.render(&update.view_snapshot(quitting, Instant::now()));
    }

    fn update_menu(&self) {
        if self.ivars().context_menu_visible.get() {
            self.render_update_menu(false);
        }
    }

    pub(super) fn prepare_update_menu(&self) {
        self.render_update_menu(true);
    }

    fn current_menu_offer<'a>(&self, update: &'a UpdateUi) -> Option<(&'a Offer, TraceId)> {
        if self.updates_disabled()
            || self.ivars().quitting.get()
            || !update.schedule.enabled
            || update.schedule.due(schedule::now())
        {
            return None;
        }
        let State::Offered(offer) = &update.state else {
            return None;
        };
        let id = offer.check_id?;
        (offer.refresh_error.is_none()
            && offer.download_error.is_none()
            && update.installable_location())
        .then_some((offer, id))
    }

    fn menu_offer_id(item: &NSMenuItem) -> Option<TraceId> {
        item.representedObject()?
            .downcast::<NSString>()
            .ok()?
            .to_string()
            .parse()
            .ok()
    }

    pub(super) fn install_offered_update(&self, item: &NSMenuItem) {
        let selected = Self::menu_offer_id(item);
        let current = self
            .current_menu_offer(&self.ivars().update.borrow())
            .map(|(_, id)| id);
        if selected.is_some() && selected == current && self.start_update_download(true) {
            self.show_workbench_page(workbench::Page::Updates);
        }
    }

    pub(super) fn quick_update_badge_title(&self) -> Option<&'static NSString> {
        use UpdateViewPhase::*;
        if self.ivars().update.borrow().silent_automatic_offer() {
            return None;
        }
        let snapshot = self.update_view_snapshot();
        Some(match snapshot.phase {
            Checking => ns_string!("检查中"),
            Available if snapshot.refresh_error.is_some() => ns_string!("检查失败"),
            Available => ns_string!("有新版"),
            Connecting | Downloading => ns_string!("下载中"),
            Verifying => ns_string!("校验中"),
            Ready if snapshot.auto_install => ns_string!("待重启"),
            Ready => ns_string!("可安装"),
            Installing => ns_string!("安装中"),
            CheckFailed => ns_string!("检查失败"),
            DownloadFailed => ns_string!("更新失败"),
            Idle | Disabled | Current | LocalNewer | Incompatible | Quitting => return None,
        })
    }

    fn render_update_menu(&self, preparing: bool) {
        let update = self.ivars().update.borrow();
        if let Some(item) = self.ivars().update_install_item.get()
            && (preparing || !item.isHidden())
        {
            let offer = self.current_menu_offer(&update);
            // Invalidate a displayed selection while AppKit tracks the menu.
            // Bind a new check ID only when the user opens it again.
            if preparing && let Some((offer, id)) = offer {
                item.setTitle(&NSString::from_str(&format!(
                    "发现新版 v{} · 下载并重启",
                    offer.candidate.version
                )));
                unsafe { item.setRepresentedObject(Some(&***NSString::from_str(&id.to_string()))) };
                item.setHidden(false);
                item.setEnabled(true);
            } else if offer.map(|(_, id)| id) != Self::menu_offer_id(item) || preparing {
                item.setEnabled(false);
                item.setHidden(true);
                unsafe { item.setRepresentedObject(None) };
            }
        }
        if let Some(item) = self.ivars().update_item.get() {
            let current = update.running_version();
            let title = NSString::from_str(&if self.updates_disabled() {
                "软件更新已停用".into()
            } else if update.silent_automatic_offer()
                || self
                    .ivars()
                    .update_install_item
                    .get()
                    .is_some_and(|action| !action.isHidden())
            {
                "软件更新…".into()
            } else {
                update.state.menu_title(&current)
            });
            if !item.title().isEqualToString(&title) {
                item.setTitle(&title);
            }
            let detail = match &update.state {
                State::Notice(notice) => Some(NSString::from_str(&notice.detail(&current))),
                _ => None,
            };
            if item.toolTip() != detail {
                item.setToolTip(detail.as_deref());
            }
            let enabled = !self.ivars().quitting.get();
            if item.isEnabled() != enabled {
                item.setEnabled(enabled);
            }
        }
    }

    pub(super) fn updates_disabled(&self) -> bool {
        test_build::active() || crate::acceptance::current().is_some()
    }

    fn update_defaults(&self, _update: &UpdateUi) -> Retained<NSUserDefaults> {
        #[cfg(debug_assertions)]
        if let Some(defaults) = &_update.fixture_defaults {
            return defaults.clone();
        }
        NSUserDefaults::standardUserDefaults()
    }

    fn update_settings(&self, update: &UpdateUi) -> (bool, u8) {
        if update.initialized {
            (update.schedule.enabled, update.schedule.hours)
        } else {
            let schedule = Schedule::load(&self.update_defaults(update), Duration::ZERO);
            (schedule.enabled, schedule.hours)
        }
    }

    fn initialize_update_schedule(&self, update: &mut UpdateUi, now: Duration) {
        if !update.initialized {
            update.schedule = Schedule::load(&self.update_defaults(update), now);
            update.initialized = true;
        }
    }

    fn save_automatic_update(&self, enabled: bool) {
        let now = schedule::now();
        let mut update = self.ivars().update.borrow_mut();
        self.initialize_update_schedule(&mut update, now);
        let defaults = self.update_defaults(&update);
        let checking = matches!(update.state, State::Checking { .. });
        update
            .schedule
            .set_enabled(&defaults, enabled, now, checking);
        drop(update);
        self.refresh_update_views();
    }

    fn save_update_interval(&self, hours: u8) {
        let mut update = self.ivars().update.borrow_mut();
        self.initialize_update_schedule(&mut update, schedule::now());
        let defaults = self.update_defaults(&update);
        update.schedule.set_hours(&defaults, hours);
        drop(update);
        self.refresh_update_views();
    }

    pub(super) fn start_update_check(&self, manual: bool) {
        let origin = if manual {
            Origin::ManualCheck
        } else {
            Origin::AutomaticCheck
        };
        if let Err(("unsupported", reason)) = self.request_update_check(origin)
            && manual
        {
            let notice = Notice::failure("无法检查更新", reason);
            self.update_message(
                notice.title,
                &notice.detail(&current_version()),
                notice.show_release,
            );
        }
    }

    pub(super) fn control_update_check(&self) -> Response {
        match self.request_update_check(Origin::CliCheck) {
            Ok(()) => Response::ok(self.update_snapshot()),
            Err((code, reason)) => {
                let mut response = Response::error(code, reason);
                response.data = self.update_snapshot();
                response
            }
        }
    }

    pub(super) fn update_snapshot(&self) -> serde_json::Value {
        self.ivars()
            .update
            .borrow()
            .status_snapshot(self.ivars().quitting.get())
    }
}

impl UpdateUi {
    fn status_snapshot(&self, quitting: bool) -> serde_json::Value {
        let active = self.state.busy().map(|(state, _)| state);
        let last = &self.last_check;
        let (state, reason) = if quitting {
            ("quitting", last.reason)
        } else if test_build::active() {
            ("disabled", Some(app_update::TEST_BUILD_UPDATES_DISABLED))
        } else if let Some(active) = active {
            (active, last.reason)
        } else if let Some(failure) = self.state.download_failure() {
            ("download_failed", Some(failure.reason))
        } else if matches!(self.state, State::Ready(..)) {
            ("ready_to_install", last.reason)
        } else {
            (last.state.unwrap_or("idle"), last.reason)
        };
        serde_json::json!({
            "state": state,
            "busy": quitting || active.is_some(),
            "current_version": self.running_version(),
            "latest_version": last.latest,
            "latest_version_stale": self.latest_version_stale(),
            "last_check_state": last.state,
            "reason": reason,
            "trace": self.trace.as_ref().map(|trace| serde_json::json!({
                "trace_id": trace.id(),
                "operation": trace.operation(),
                "write_failed": trace.write_failed(),
            })),
        })
    }

    fn automatic_check_due(&self, now: Duration) -> bool {
        self.schedule.due(now) && self.state.download_failure().is_none()
    }
}

impl Delegate {
    fn request_update_check(&self, origin: Origin) -> Result<(), (&'static str, &'static str)> {
        self.request_update_check_at(origin, schedule::now())
    }

    fn request_update_check_at(
        &self,
        origin: Origin,
        now: Duration,
    ) -> Result<(), (&'static str, &'static str)> {
        if self.updates_disabled() {
            return Err(("unsupported", app_update::TEST_BUILD_UPDATES_DISABLED));
        }
        let mut update = self.ivars().update.borrow_mut();
        if self.ivars().quitting.get() {
            return Err(("busy", "The App is quitting."));
        }
        if let Some((_, reason)) = update.state.busy() {
            return Err(("busy", reason));
        }
        // Only one check can be active. Busy requests retain the active ID.
        let running = update.running_version();
        let manual = !matches!(origin, Origin::AutomaticCheck);
        if matches!(&update.state, State::Ready(prepared) if prepared.auto_install) {
            update.record(UpdateEvent::AutoInstallCancelled { refresh: true });
        }
        update.trace = Some(Arc::new(diagnostics::Trace::start(
            update.journal.clone(),
            origin,
            &running,
        )));
        self.initialize_update_schedule(&mut update, now);
        update.schedule.started(now);
        #[cfg(debug_assertions)]
        let fixture = update.fixture.clone();
        let (installed, home) = update.check_location();
        // Even a synchronous refusal is a new check against the cached result.
        let previous = match std::mem::take(&mut update.state) {
            State::Offered(offer) => Some(Cached::Offer(offer)),
            State::Ready(mut prepared) => {
                prepared.cancel_auto_install();
                Some(Cached::Download(prepared))
            }
            _ => None,
        };
        if !app_update::checkable_installation(&installed, &home) {
            update.state = update.finish_check(
                manual,
                Err(app_update::CheckError::local(UNSUPPORTED_LOCATION)),
                previous,
            );
            drop(update);
            self.refresh_update_views();
            return Err(("unsupported", UNSUPPORTED_LOCATION));
        }
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("voiceport-update-check".into())
            .spawn(move || {
                #[cfg(debug_assertions)]
                if let Some(fixture) = fixture {
                    let (reply, release) = mpsc::channel();
                    let result = fixture
                        .requests
                        .send(reply)
                        .ok()
                        .and_then(|()| release.recv_timeout(Duration::from_secs(8)).ok());
                    let _ = sender.send(app_update::check_fixture_release(
                        &running,
                        result.unwrap_or(Err(CHECK_INTERRUPTED)),
                    ));
                    return;
                }
                let _ = sender.send(app_update::check(&home, &running));
            });
        let result = if worker.is_ok() {
            update.state = State::Checking {
                manual,
                receiver,
                previous,
            };
            Ok(())
        } else {
            update.state = update.finish_check(
                manual,
                Err(app_update::CheckError::local(CHECK_UNAVAILABLE)),
                previous,
            );
            Err(("update_check_failed", CHECK_UNAVAILABLE))
        };
        drop(update);
        self.refresh_update_views();
        result
    }

    #[cfg(debug_assertions)]
    pub(super) fn configure_update_fixture(
        &self,
        home: PathBuf,
        installed: PathBuf,
        requests: mpsc::Sender<mpsc::Sender<FixtureRelease>>,
    ) {
        let mut update = self.ivars().update.borrow_mut();
        update.initialized = true;
        update.fixture = Some(CheckFixture {
            home,
            installed,
            requests,
        });
    }

    fn download_update(&self) {
        self.start_update_download(true);
    }

    fn start_update_download(&self, auto_install: bool) -> bool {
        #[cfg(debug_assertions)]
        {
            let fixture = self
                .ivars()
                .update
                .borrow()
                .workbench_fixture
                .as_ref()
                .map(|fixture| fixture.downloads.clone());
            if let Some(requests) = fixture {
                return self.begin_update_download(auto_install, move |_, _| {
                    let (done, finish) = mpsc::channel();
                    requests
                        .send(done)
                        .map_err(|_| ("合成下载已经关闭。", UpdateFailure::Interrupted))?;
                    finish
                        .recv_timeout(Duration::from_secs(8))
                        .map_err(|_| ("合成下载未完成。", UpdateFailure::Interrupted))?
                        .map_err(|error| (error, UpdateFailure::Preparation))
                });
            }
        }
        let (installed, home) = location();
        self.begin_update_download(auto_install, move |candidate, progress| {
            app_update::stage(&home, &installed, candidate, progress)
        })
    }

    fn begin_update_download(
        &self,
        auto_install: bool,
        stage: impl FnOnce(&Update, &DownloadProgress) -> app_update::StageResult + Send + 'static,
    ) -> bool {
        if self.ivars().quitting.get() {
            return false;
        }
        let mut update = self.ivars().update.borrow_mut();
        let mut offer = match std::mem::take(&mut update.state) {
            State::Offered(offer) if offer.refresh_error != Some(UNSUPPORTED_LOCATION) => offer,
            state => {
                update.state = state;
                return false;
            }
        };
        let trace = Arc::new(diagnostics::Trace::download(
            update.journal.clone(),
            &update.running_version(),
            &offer.candidate.version,
            offer.check_id,
            offer.download_id,
        ));
        offer.download_id = Some(trace.id());
        let progress = DownloadProgress::traced(Arc::clone(&trace));
        update.trace = Some(trace);
        let (sender, receiver) = mpsc::channel();
        progress.set_total(Some(offer.candidate.bytes));
        let worker_progress = progress.clone();
        let candidate = Arc::clone(&offer.candidate);
        let started = std::thread::Builder::new()
            .name("voiceport-update-download".into())
            .spawn(move || {
                let _ = sender.send(stage(&candidate, &worker_progress));
            })
            .is_ok();
        offer.download_error = None;
        update.state = if started {
            State::Downloading {
                receiver,
                offer,
                progress,
                next_refresh: Instant::now(),
                auto_install,
            }
        } else {
            update.record(UpdateEvent::Failed {
                reason: UpdateFailure::WorkerUnavailable,
            });
            offer.download_error = Some(FailedDownload {
                reason: "无法启动后台下载，请稍后重试。",
                progress: progress.snapshot(),
            });
            State::Offered(offer)
        };
        drop(update);
        self.refresh_update_views();
        true
    }

    fn cancel_auto_install(&self) {
        let mut update = self.ivars().update.borrow_mut();
        match &mut update.state {
            State::Downloading { auto_install, .. } if *auto_install => *auto_install = false,
            State::Ready(prepared) if prepared.auto_install => prepared.cancel_auto_install(),
            _ => return,
        }
        update.record(UpdateEvent::AutoInstallCancelled { refresh: false });
        drop(update);
        self.refresh_update_views();
    }

    fn update_install_snapshot(&self) -> Result<InstallSnapshot, &'static str> {
        let ivars = self.ivars();
        if ivars.quitting.get() {
            return Err("VoicePort 正在退出。请重新打开应用后再安装。");
        }
        if self.settings_locked() {
            return Err("请先完成或关闭来源、模型、快捷键或听写设置中的操作。");
        }
        if self.file_sheet_open() {
            return Err("请先完成或关闭文件转写的选择窗口。");
        }
        if !ivars
            .permission_rx
            .try_borrow()
            .is_ok_and(|rx| rx.is_none())
        {
            return Err("请先完成权限检查。");
        }
        if !ivars
            .pending_hotkey
            .try_borrow()
            .is_ok_and(|key| key.is_none())
        {
            return Err("快捷键听写正在准备。请松开快捷键，等待准备结束或取消听写。");
        }
        let slot = ivars
            .controller
            .try_borrow()
            .map_err(|_| "听写状态正在变化，请稍候。")?;
        let c = slot.as_ref().ok_or("VoicePort 尚未就绪，请稍候。")?;
        Ok(InstallSnapshot {
            generation: c.state.generation(),
            retained: RetainedResult::when_idle(c)?,
            file_result: c.file_jobs.newest_unexported(),
            cli_result: self.retained_cli_result_for_update()?,
        })
    }

    fn update_install_blocked(&self, reason: &str) {
        self.ivars()
            .update
            .borrow()
            .record(UpdateEvent::InstallBlocked);
        self.update_message(
            "目前不能重启",
            &format!("{reason}\n\n更新包仍已准备好。请处理后再次选择安装。"),
            false,
        );
    }

    fn confirm_update_install(
        &self,
        before: InstallSnapshot,
        version: &str,
        failure: Option<&str>,
        ask: impl FnOnce(MainThreadMarker, &str, &str, &[&str]) -> NSModalResponse,
    ) -> bool {
        // The install button already authorizes a restart. Ask only when
        // there is content the user would have to explicitly discard.
        if before.retained == RetainedResult::None
            && before.file_result.is_none()
            && !before.cli_result
        {
            return true;
        }
        let mut detail = "VoicePort 将退出并重新打开。会保留模型、设置和旧应用包。".to_owned();
        if let Some(reason) = failure {
            detail = format!(
                "{}\n刷新失败：{reason}\n\n{detail}",
                cached_versions(&current_version(), version)
            );
        }
        let guidance = before.retained.guidance();
        if let Some(guidance) = guidance {
            detail.push_str("\n\n");
            detail.push_str(guidance);
        }
        if before.file_result.is_some() {
            detail.push_str("\n\n");
            detail.push_str(UNSAVED_FILE_RESULT);
        }
        if before.cli_result {
            detail.push_str("\n\n退出会清除命令行转写结果。请先用原操作编号运行 voiceport dictation result 保存文字。");
        }
        let review_page = if guidance.is_some() {
            Some(("查看听写", workbench::Page::Result))
        } else if before.file_result.is_some() {
            Some(("查看文件转写", workbench::Page::Files))
        } else {
            None
        };
        let (buttons, confirm): (&[&str], _) = if let Some((title, _)) = review_page {
            (&[title, "稍后", "放弃并安装"], NSAlertThirdButtonReturn)
        } else {
            (&["稍后", "放弃并安装"], NSAlertSecondButtonReturn)
        };
        let choice = ask(
            self.mtm(),
            &format!("安装 VoicePort v{version}？"),
            &detail,
            buttons,
        );
        if choice == NSAlertFirstButtonReturn
            && let Some((_, page)) = review_page
        {
            self.show_workbench_page(page);
        }
        if choice != confirm {
            self.ivars()
                .update
                .borrow()
                .record(UpdateEvent::InstallDeferred);
            return false;
        }
        // A native modal loop can run a hotkey, CLI or settings action.
        // Never apply an earlier confirmation to a different dictation result.
        match self.update_install_snapshot() {
            Ok(after) if after == before => true,
            Ok(_) => {
                self.update_install_blocked("听写或保留内容已变化。请重新查看并确认。");
                false
            }
            Err(reason) => {
                self.update_install_blocked(reason);
                false
            }
        }
    }

    fn take_staged_for_install(&self, automatic: bool) -> Option<PreparedUpdate> {
        let mut update = self.ivars().update.borrow_mut();
        if self.ivars().quitting.get()
            || !matches!(&update.state, State::Ready(prepared) if prepared.auto_install == automatic)
        {
            return None;
        }
        let State::Ready(mut prepared) = std::mem::replace(&mut update.state, State::Installing)
        else {
            unreachable!()
        };
        prepared.cancel_auto_install();
        Some(prepared)
    }

    fn automatic_install_allowed(&self) -> Result<(), &'static str> {
        let snapshot = self.update_install_snapshot()?;
        if let Some(reason) = snapshot.retained.guidance() {
            return Err(reason);
        }
        if snapshot.file_result.is_some() {
            return Err(UNSAVED_FILE_RESULT);
        }
        if snapshot.cli_result {
            return Err(
                "退出会清除命令行转写结果。请先用原操作编号运行 voiceport dictation result 保存文字。",
            );
        }
        Ok(())
    }

    fn install_handoff_path(&self) -> PathBuf {
        #[cfg(debug_assertions)]
        if let Some(count) = &mut self.ivars().update.borrow_mut().fixture_handoffs {
            *count += 1;
            return PathBuf::new(); // Reject before staging or spawning a helper.
        }
        location().0
    }

    fn install_staged_update(&self, automatic: bool) {
        if automatic && let Err(reason) = self.automatic_install_allowed() {
            let mut update = self.ivars().update.borrow_mut();
            if let State::Ready(prepared) = &mut update.state
                && prepared.auto_install
                && prepared.install_error != Some(reason)
            {
                // A blocked restart has not attempted handoff. Keep this
                // package's authorization until the restart gate allows it.
                prepared.install_error = Some(reason);
                update.record(UpdateEvent::WaitingForInstall);
                drop(update);
                self.refresh_update_views();
            }
            return;
        }
        self.install_staged_with(automatic, alert, || self.install_handoff_path());
    }

    fn install_staged_with(
        &self,
        automatic: bool,
        ask: impl FnOnce(MainThreadMarker, &str, &str, &[&str]) -> NSModalResponse,
        installed: impl FnOnce() -> PathBuf,
    ) {
        let Some(mut prepared) = self.take_staged_for_install(automatic) else {
            return;
        };
        if !automatic {
            let mut update = self.ivars().update.borrow_mut();
            update.trace = Some(Arc::new(diagnostics::Trace::install(
                update.journal.clone(),
                &prepared.staged.version,
                prepared.download_id,
            )));
        }
        self.refresh_update_views();
        let install = automatic
            || match self.update_install_snapshot() {
                Ok(before) => self.confirm_update_install(
                    before,
                    &prepared.staged.version,
                    prepared.refresh_error,
                    ask,
                ),
                Err(reason) => {
                    // A busy app hasn't attempted handoff. Resume this explicit
                    // install through the same cancellable gate as a fresh download.
                    prepared.auto_install = true;
                    prepared.install_error = Some(reason);
                    self.ivars()
                        .update
                        .borrow()
                        .record(UpdateEvent::WaitingForInstall);
                    false
                }
            };
        if install {
            let result = prepared
                .staged
                .handoff(&installed(), self.ivars().update.borrow().trace.as_deref());
            match result {
                Ok(commit) => {
                    *self.ivars().update_commit.borrow_mut() = Some(commit);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                Err(error) => prepared.install_error = Some(error),
            }
        }
        self.ivars().update.borrow_mut().state = State::Ready(prepared);
        self.refresh_update_views();
    }

    pub(super) fn update_tick(&self) {
        self.update_tick_at(schedule::now());
    }

    fn update_tick_at(&self, now: Duration) {
        if self.updates_disabled() || self.ivars().quitting.get() {
            return;
        }
        enum Completion {
            Check(bool, app_update::CheckResult<Check>),
            Stage(app_update::StageResult),
        }
        let mut update = self.ivars().update.borrow_mut();
        if !update.initialized {
            self.initialize_update_schedule(&mut update, now);
            drop(update);
            self.refresh_update_views();
            return;
        }
        let automatic_due = update.automatic_check_due(now);
        let mut refresh_download = false;
        let finished = match &mut update.state {
            State::Checking {
                manual, receiver, ..
            } => match receiver.try_recv() {
                Ok(result) => Some(Completion::Check(*manual, result)),
                Err(TryRecvError::Disconnected) => Some(Completion::Check(
                    *manual,
                    Err(app_update::CheckError::local(CHECK_INTERRUPTED)),
                )),
                Err(TryRecvError::Empty) => None,
            },
            State::Downloading {
                receiver,
                next_refresh,
                progress,
                ..
            } => match receiver.try_recv() {
                Ok(result) => Some(Completion::Stage(result)),
                Err(TryRecvError::Disconnected) => Some(Completion::Stage(Err((
                    "下载更新已中断。",
                    UpdateFailure::Interrupted,
                )))),
                Err(TryRecvError::Empty) => {
                    let now = Instant::now();
                    if now >= *next_refresh {
                        progress.sample(now);
                        *next_refresh = now + DOWNLOAD_REFRESH;
                        refresh_download = true;
                    }
                    None
                }
            },
            State::Ready(prepared) if prepared.auto_install => {
                drop(update);
                self.install_staged_update(true);
                return;
            }
            State::Idle | State::Offered(..) | State::Notice(..) if automatic_due => {
                drop(update);
                let _ = self.request_update_check_at(Origin::AutomaticCheck, now);
                return;
            }
            _ => None,
        };
        let Some(finished) = finished else {
            drop(update);
            if refresh_download {
                self.refresh_update_views();
            }
            return;
        };
        // The timer also drives dictation and IPC. Preserve the click's
        // authorization with its verified package while the restart gate is busy.
        let mut install_now = false;
        let previous = std::mem::take(&mut update.state);
        update.state = match (finished, previous) {
            (Completion::Check(manual, result), State::Checking { previous, .. }) => {
                update.finish_check(manual, result, previous)
            }
            (
                Completion::Stage(result),
                State::Downloading {
                    mut offer,
                    progress,
                    auto_install,
                    ..
                },
            ) => {
                let progress = if result.is_err() {
                    progress.failure_progress()
                } else {
                    progress.snapshot()
                };
                match result {
                    Ok(staged) => {
                        install_now = auto_install;
                        update.record(UpdateEvent::Ready);
                        State::Ready(PreparedUpdate {
                            staged,
                            download_id: offer.download_id,
                            refresh_error: offer.refresh_error,
                            install_error: None,
                            progress,
                            auto_install,
                        })
                    }
                    Err((reason, failure)) => {
                        update.record(UpdateEvent::Failed { reason: failure });
                        offer.download_error = Some(FailedDownload { reason, progress });
                        State::Offered(offer)
                    }
                }
            }
            _ => unreachable!("update completion must match its active worker"),
        };
        drop(update);
        if install_now {
            self.install_staged_update(true);
        } else {
            self.refresh_update_views();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_checks_live_tasks_and_actual_retained_text_instead_of_terminal_phase() {
        let mut c = Controller::new();
        for phase in [Phase::Idle, Phase::Ready, Phase::Failed] {
            c.state.phase = phase;
            c.transcript.clear();
            c.raw_transcript = None;
            assert_eq!(RetainedResult::when_idle(&c), Ok(RetainedResult::None));
            c.transcript = "synthetic result".into();
            assert_eq!(RetainedResult::when_idle(&c), Ok(RetainedResult::Text));
            c.transcript.clear();
            c.raw_transcript = Some("synthetic original".into());
            assert_eq!(RetainedResult::when_idle(&c), Ok(RetainedResult::Raw));
            c.transcript = "synthetic result".into();
            assert_eq!(
                RetainedResult::when_idle(&c),
                Ok(RetainedResult::TextAndRaw)
            );
        }
        for phase in [
            Phase::Permissions,
            Phase::Recording,
            Phase::Transcribing,
            Phase::Delivering,
            Phase::Stopping,
        ] {
            c.state.phase = phase;
            assert!(RetainedResult::when_idle(&c).is_err(), "{phase:?}");
        }
    }

    #[test]
    fn menu_reports_the_current_version_while_checking_and_on_failure() {
        let (_, receiver) = mpsc::channel();
        let checking = State::Checking {
            manual: true,
            previous: None,
            receiver,
        };
        assert_eq!(checking.menu_title("0.3.13"), "正在检查更新… · 当前 0.3.13");
        let failed = State::checked(
            true,
            Err(app_update::CheckError::local("无法连接 GitHub。")),
            None,
        );
        assert_eq!(failed.menu_title("0.3.13"), "无法检查更新… · 当前 0.3.13");
        let State::Notice(notice) = failed else {
            panic!("expected a query failure notice")
        };
        assert_eq!(notice.detail("0.3.13"), "当前 0.3.13\n\n无法连接 GitHub。");
        assert!(matches!(
            State::checked(
                false,
                Err(app_update::CheckError::local("无法连接 GitHub。")),
                None
            ),
            State::Idle
        ));
    }

    #[test]
    fn ready_download_remains_refreshable_but_is_not_latest_after_failure() {
        let ready = State::Ready(PreparedUpdate {
            staged: Staged::fixture("0.3.14"),
            download_id: None,
            refresh_error: None,
            install_error: Some("启动更新助手失败"),
            progress: DownloadSnapshot::default(),
            auto_install: false,
        });
        assert!(ready.can_refresh());
        assert_eq!(ready.busy(), None);
        assert_eq!(ready.menu_title("0.3.13"), "v0.3.14 已校验，未安装…");
        let State::Ready(ready) = ready else {
            unreachable!()
        };
        let state = State::checked(
            true,
            Err(app_update::CheckError::local("无法连接 GitHub。")),
            Some(Cached::Download(ready)),
        );
        assert!(
            matches!(&state, State::Ready(ready) if ready.install_error == Some("启动更新助手失败"))
        );
        assert!(state.can_refresh());
        assert_eq!(
            state.menu_title("0.3.13"),
            "已校验 · 刷新失败… · 当前 0.3.13 · 上次已知 0.3.14"
        );
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn failed_refresh_keeps_the_candidates_check_and_retry_ids() {
        let mut ui = UpdateUi::default();
        let start = || {
            Arc::new(diagnostics::Trace::start(
                None,
                Origin::ManualCheck,
                "0.3.13",
            ))
        };
        let first = start();
        let check = first.id();
        ui.trace = Some(first);
        let State::Offered(mut offer) =
            ui.finish_check(true, app_update::fixture_release_check("0.3.13"), None)
        else {
            panic!()
        };
        assert_eq!(offer.check_id, Some(check));
        let attempt = TraceId::new_v4();
        offer.download_id = Some(attempt);
        ui.trace = Some(start());
        let State::Offered(cached) = ui.finish_check(
            true,
            Err(app_update::CheckError::local("PRIVATE")),
            Some(Cached::Offer(offer)),
        ) else {
            panic!()
        };
        assert_eq!(
            (cached.check_id, cached.download_id),
            (Some(check), Some(attempt))
        );
        let next = start();
        let next_id = next.id();
        ui.trace = Some(next);
        let State::Offered(replacement) = ui.finish_check(
            true,
            app_update::fixture_release_check("0.3.13"),
            Some(Cached::Offer(cached)),
        ) else {
            panic!()
        };
        assert_eq!(
            (replacement.check_id, replacement.download_id),
            (Some(next_id), None)
        );
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn failed_download_survives_due_automatic_check_and_keeps_lookup_separate() {
        let now = Instant::now();
        let schedule_time = Duration::from_secs(12 * 3600);
        let mut ui = UpdateUi::default();
        ui.schedule.enabled = true;
        ui.schedule.started(Duration::ZERO);
        ui.version.set("0.3.13".into()).unwrap();
        let release = app_update::fixture_release_check("0.3.13");
        ui.last_check.record(&release);
        let State::Offered(mut offer) = State::checked(true, release, None) else {
            panic!()
        };
        let progress = DownloadProgress::default();
        progress.set_total(Some(8));
        progress.received(2);
        offer.download_error = Some(FailedDownload {
            reason: "合成下载中断，请重试。",
            progress: progress.snapshot(),
        });
        ui.state = State::Offered(offer);
        let status = ui.status_snapshot(false);
        assert_eq!(status["state"], "download_failed");
        assert_eq!(status["last_check_state"], "update_available");
        assert_eq!(status["reason"], "合成下载中断，请重试。");
        assert_eq!(status["busy"], false);
        let view = ui.view_snapshot(false, now);
        assert_eq!(view.phase, UpdateViewPhase::DownloadFailed);
        assert_eq!(view.transfer.unwrap().percent, Some(25));
        assert!(!ui.automatic_check_due(schedule_time));
        assert!(ui.state.can_refresh());
        let State::Offered(offer) = std::mem::take(&mut ui.state) else {
            panic!()
        };
        ui.state = ui.finish_check(
            true,
            Err(app_update::CheckError::local(UNSUPPORTED_LOCATION)),
            Some(Cached::Offer(offer)),
        );
        let status = ui.status_snapshot(false);
        assert_eq!(status["state"], "download_failed");
        assert_eq!(status["last_check_state"], "failed");
        assert_eq!(status["reason"], "合成下载中断，请重试。");
        let view = ui.view_snapshot(false, now);
        assert_eq!(view.refresh_error, Some(UNSUPPORTED_LOCATION));
        assert_eq!(view.transfer.unwrap().percent, Some(25));
        ui.state = ui.finish_check(true, app_update::fixture_release_check("0.3.13"), None);
        assert_eq!(ui.status_snapshot(false)["state"], "update_available");
        assert!(ui.status_snapshot(false)["reason"].is_null());
        assert!(ui.automatic_check_due(schedule_time));
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn offered_update_remains_refreshable_but_is_not_latest_after_failure() {
        for manual in [true, false] {
            let candidate = app_update::fixture_release_check("0.3.13");
            let State::Offered(offer) = State::checked(manual, candidate, None) else {
                panic!("expected offer")
            };
            let state = State::checked(
                manual,
                Err(app_update::CheckError::local("无法连接 GitHub。")),
                Some(Cached::Offer(offer)),
            );
            assert!(state.can_refresh());
            assert_eq!(
                state.menu_title("0.3.13"),
                "刷新失败… · 当前 0.3.13 · 上次已知 0.3.14"
            );
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn menu_uses_the_queried_release_in_manual_and_automatic_results() {
        for manual in [true, false] {
            let offer = State::checked(manual, app_update::fixture_release_check("0.3.13"), None);
            assert_eq!(
                offer.menu_title("0.3.13"),
                "发现新版本… · 当前 0.3.13 · 最新 0.3.14"
            );
        }
        let same = State::checked(true, app_update::fixture_release_check("0.3.14"), None);
        assert_eq!(
            same.menu_title("0.3.14"),
            "已是最新版本… · 当前 0.3.14 · 最新 0.3.14"
        );
        let newer = State::checked(true, app_update::fixture_release_check("0.3.15"), None);
        assert_eq!(
            newer.menu_title("0.3.15"),
            "当前版本较新… · 当前 0.3.15 · 最新 0.3.14"
        );
        let unavailable = State::checked(
            true,
            Ok(Check::Incompatible {
                latest: "0.3.14".into(),
                reason: "此版本缺少 macOS arm64 更新包。",
            }),
            None,
        );
        assert_eq!(
            unavailable.menu_title("0.3.13"),
            "更新包不可用… · 当前 0.3.13 · 最新 0.3.14"
        );
    }
}
