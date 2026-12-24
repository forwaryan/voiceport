//! Content-free projection of the current GUI dictation attempt.
use crate::{
    audio::capture_trace,
    lifecycle::{Lifecycle, Phase},
};
use voiceport_control::TranscriptionState;

pub(crate) const WAITING_FOR_AUDIO_RELEASE: &str = "正在等待音频设备释放";

/// Order follows a single capture. Item #47 allows one recovery per capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CaptureStage {
    Opening,
    Starting,
    FirstFrame,
    Recording,
    Recovering,
    Resumed,
    Disconnected,
    Finalizing,
}

impl CaptureStage {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Opening => "正在打开麦克风",
            Self::Starting => "正在启动录音",
            Self::FirstFrame => "正在等待首个音频帧",
            Self::Recording | Self::Resumed => "正在录音",
            Self::Recovering => "正在恢复麦克风",
            Self::Disconnected => "麦克风已断开",
            Self::Finalizing => "正在停止麦克风",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stage {
    Preparing,
    Capture(CaptureStage),
    Transcribing,
    Delivering,
    CaptureFailed(capture_trace::Stage),
    StartRejected,
}

impl Stage {
    pub(crate) fn shows_level(self) -> bool {
        matches!(
            self,
            Self::Capture(CaptureStage::Recording | CaptureStage::Resumed)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetHint {
    Field,
    Located,
    WeChatWindow,
    Unconfirmed,
    Unavailable,
    Protected,
    PanelOnly,
    Permission,
    NoTarget,
}

impl TargetHint {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Field => "已定位当前输入框，请保持光标位置",
            Self::Located => "已定位输入位置，请保持当前焦点",
            Self::WeChatWindow => "已识别微信窗口，尚未确认具体输入框",
            Self::Unconfirmed => "未能确认输入位置，文字可能无法自动写入",
            Self::Unavailable => "无法自动写入，请从面板复制或点好输入框后重试",
            Self::Protected => "安全输入受保护，文字仅保留在面板",
            Self::PanelOnly => "仅转写，文字保留在面板",
            Self::Permission => "请在系统设置中允许 VoicePort 使用辅助功能",
            Self::NoTarget => "未能确认目标应用，请点好输入框后重试",
        }
    }

    pub(crate) fn compact(self) -> &'static str {
        match self {
            Self::Field => "已定位当前输入框",
            Self::Located => "已定位输入位置",
            Self::WeChatWindow => "微信已识别，输入框未确认",
            Self::Unconfirmed => "位置未确认，可能写不进",
            Self::Unavailable => "无法自动写入，可复制结果",
            Self::Protected => "安全输入，仅保留结果",
            Self::PanelOnly => "仅转写，结果保留在面板",
            Self::Permission => "请授权辅助功能",
            Self::NoTarget => "目标未确认，请重新定位",
        }
    }

    /// Input-location hints stay at the top center of the selected screen.
    /// The focused element's AX frame can extend above its window (for example
    /// a terminal's scrollback), so field avoidance must not move them to a corner.
    pub(crate) fn pins_top_center(self) -> bool {
        matches!(self, Self::Located | Self::WeChatWindow | Self::Unconfirmed)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Snapshot {
    pub hint: Option<TargetHint>,
    pub focus: Option<crate::delivery::Geometry>,
    pub focus_guard: bool,
    pub generation: u64,
    pub stage: Option<Stage>,
    pub origin_pid: Option<i32>,
}

impl Snapshot {
    pub(crate) fn project(
        state: &Lifecycle,
        gui_attempt: Option<(u64, TranscriptionState)>,
        pending_final_delivery: bool,
        origin_pid: Option<i32>,
        capture: Option<CaptureStage>,
    ) -> Self {
        let generation = state.generation();
        use TranscriptionState::{Completed, Pending};
        let stage = match (state.phase, gui_attempt) {
            (_, Some((attempt, _))) if attempt != generation => None,
            (Phase::Permissions, Some((_, Pending))) => {
                Some(capture.map_or(Stage::Preparing, Stage::Capture))
            }
            (Phase::Recording, Some((_, Pending))) => {
                Some(Stage::Capture(capture.unwrap_or(CaptureStage::Recording)))
            }
            (Phase::Transcribing, Some((_, Pending))) => {
                Some(capture.map_or(Stage::Transcribing, Stage::Capture))
            }
            (Phase::Delivering, Some((_, Completed))) if pending_final_delivery => {
                Some(Stage::Delivering)
            }
            _ => None,
        };
        Self {
            generation,
            stage,
            origin_pid,
            hint: None,
            focus: None,
            focus_guard: false,
        }
    }
}

#[derive(Default)]
pub(crate) struct Visibility {
    generation: Option<u64>,
    stage: Option<Stage>,
    dismissed: bool,
    closed: bool,
}

impl Visibility {
    /// Ignore observations older than the last generation or phase, and never
    /// resurrect a completed/cancelled/dismissed attempt. Only quit is permanent.
    pub(crate) fn observe(&mut self, snapshot: Snapshot, enabled: bool) -> Option<Stage> {
        if self
            .generation
            .is_some_and(|current| current > snapshot.generation)
        {
            return self.stage;
        }
        if self.generation != Some(snapshot.generation) {
            self.generation = Some(snapshot.generation);
            self.stage = None;
            self.dismissed = false;
        }
        if self.closed || !enabled || snapshot.stage.is_none() {
            self.dismiss();
        } else if !self.dismissed && self.stage <= snapshot.stage {
            self.stage = snapshot.stage;
        }
        self.stage
    }

    pub(crate) fn dismiss(&mut self) {
        self.dismissed = true;
        self.stage = None;
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.dismiss();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn real_lifecycle_projects_only_the_live_gui_attempt_and_final_queue() {
        use super::{CaptureStage, Lifecycle, Phase, Snapshot, Stage, Visibility};
        use voiceport_control::TranscriptionState::{Completed, Empty, Pending};
        let mut lifecycle = Lifecycle::default();
        let old = lifecycle.begin().unwrap();
        let project = |state: &Lifecycle, receipt, pending| {
            Snapshot::project(state, receipt, pending, Some(7), None)
        };
        let gui = Some((old, Pending));
        let capture =
            |state: &Lifecycle, stage| Snapshot::project(state, gui, false, Some(7), Some(stage));
        let mut view = Visibility::default();
        assert_eq!(project(&lifecycle, None, false).stage, None); // CLI/source test
        let preparing = project(&lifecycle, gui, false);
        assert_eq!(view.observe(preparing, true), Some(Stage::Preparing));
        let opening = capture(&lifecycle, CaptureStage::Opening);
        assert_eq!(view.observe(opening, true), opening.stage);
        assert!(lifecycle.permissions(old, true));
        let recording = capture(&lifecycle, CaptureStage::Recording);
        assert_eq!(view.observe(recording, true), recording.stage);
        assert_eq!(view.observe(preparing, true), recording.stage);
        let recovering = capture(&lifecycle, CaptureStage::Recovering);
        assert_eq!(view.observe(recovering, true), recovering.stage);
        assert_eq!(view.observe(recording, true), recovering.stage);
        let resumed = capture(&lifecycle, CaptureStage::Resumed);
        assert_eq!(view.observe(resumed, true), resumed.stage);
        assert_eq!(view.observe(recovering, true), resumed.stage);
        assert!(lifecycle.transcribe());
        let finalizing = capture(&lifecycle, CaptureStage::Finalizing);
        assert_eq!(view.observe(finalizing, true), finalizing.stage);
        assert_eq!(view.observe(resumed, true), finalizing.stage);
        assert_eq!(
            view.observe(project(&lifecycle, gui, true), true),
            Some(Stage::Transcribing)
        );
        assert!(lifecycle.complete(old, true, true));
        lifecycle.phase = Phase::Delivering; // Controller's final queue, not a receipt of success.
        assert_eq!(project(&lifecycle, Some((old, Empty)), true).stage, None);
        assert_eq!(
            project(&lifecycle, Some((old, Completed)), false).stage,
            None
        );
        let delivering = project(&lifecycle, Some((old, Completed)), true);
        assert_eq!(view.observe(delivering, true), Some(Stage::Delivering));
        lifecycle.phase = Phase::Ready;
        assert_eq!(
            view.observe(project(&lifecycle, Some((old, Completed)), false), true),
            None
        );
        assert_eq!(view.observe(delivering, true), None);
        assert!(lifecycle.begin().is_some());
        assert_eq!(project(&lifecycle, gui, true).stage, None);
    }

    #[test]
    fn cancel_focus_loss_disable_and_quit_cannot_be_reopened_by_old_callbacks() {
        use super::{Lifecycle, Snapshot, Stage, Visibility};
        use voiceport_control::TranscriptionState;

        let mut lifecycle = Lifecycle::default();
        let mut view = Visibility::default();
        let first_gen = lifecycle.begin().unwrap();
        let snapshot = |state: &Lifecycle, attempt| {
            Snapshot::project(
                state,
                Some((attempt, TranscriptionState::Pending)),
                false,
                Some(9),
                None,
            )
        };
        let first = snapshot(&lifecycle, first_gen);
        assert_eq!(view.observe(first, true), Some(Stage::Preparing));
        view.dismiss(); // lost original focus; returning can't reopen this attempt
        assert_eq!(view.observe(first, true), None);
        lifecycle.cancel(false);
        assert!(!lifecycle.permissions(first_gen, true));
        assert_eq!(view.observe(snapshot(&lifecycle, first_gen), true), None);
        assert_eq!(view.observe(first, true), None);
        let second = lifecycle.begin().unwrap();
        let second = snapshot(&lifecycle, second);
        assert_eq!(view.observe(second, false), None);
        assert_eq!(view.observe(second, true), None);
        lifecycle.cancel(false);
        let third = lifecycle.begin().unwrap();
        let third = snapshot(&lifecycle, third);
        assert_eq!(view.observe(third, true), Some(Stage::Preparing));
        assert_eq!(view.observe(first, true), Some(Stage::Preparing));
        view.close();
        lifecycle.cancel(false);
        let fourth = lifecycle.begin().unwrap();
        assert_eq!(view.observe(snapshot(&lifecycle, fourth), true), None);
    }
}
