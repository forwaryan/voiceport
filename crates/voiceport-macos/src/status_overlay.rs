//! Content-free projection of the current GUI dictation attempt.
use crate::writeback::WritebackOutcome;
use crate::{
    audio::capture_trace,
    lifecycle::{Lifecycle, Phase},
};
use std::time::Duration;
use voiceport_control::{
    DeliveryState, DictationBlockReason, GuiDictationReceipt, TranscriptionState,
};

pub(crate) const RESULT_TIME: Duration = Duration::from_secs(2);
pub(crate) const WAITING_FOR_AUDIO_RELEASE: &str = "正在等待音频设备释放";

/// Order follows a single capture. Item #47 allows one recovery per capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CaptureStage {
    Opening,
    Starting,
    FirstFrame,
    Recording,
    Muted,
    MuteInterrupted,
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
            Self::Muted => "已静音 · 松开恢复",
            Self::MuteInterrupted => "已静音 · 空格结束",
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
    Result(Outcome),
    CaptureFailed(capture_trace::Stage),
    StartRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Outcome {
    Written,
    Copy,
    Partial,
    Submitted,
    Unconfirmed,
    Empty,
    Failed,
}

impl Outcome {
    fn from_receipt(receipt: &GuiDictationReceipt) -> Option<Self> {
        if receipt.block_reason == Some(DictationBlockReason::Cancelled) {
            return None;
        }
        match receipt.transcription {
            TranscriptionState::Empty => Some(Self::Empty),
            TranscriptionState::Failed => Some(Self::Failed),
            TranscriptionState::Completed => match WritebackOutcome::for_gui(receipt) {
                Some(WritebackOutcome::Written) => Some(Self::Written),
                Some(WritebackOutcome::Partial) => Some(Self::Partial),
                Some(WritebackOutcome::Submitted) => Some(Self::Submitted),
                Some(WritebackOutcome::Uncertain) => Some(Self::Unconfirmed),
                Some(WritebackOutcome::NotWritten) | None => Some(Self::Copy),
            },
            _ => None,
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Written => WritebackOutcome::Written.title(),
            Self::Copy => "待复制",
            Self::Partial => WritebackOutcome::Partial.title(),
            Self::Submitted => WritebackOutcome::Submitted.title(),
            Self::Unconfirmed => "写入未确认",
            Self::Empty => "没有识别到语音",
            Self::Failed => "识别失败",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    seconds: u64,
    pub(crate) reason: &'static str,
}

impl Wait {
    pub(crate) fn text(self) -> String {
        format!("{} · {} 秒", self.reason, self.seconds)
    }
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
    pub(crate) fn guidance(self) -> Option<&'static str> {
        match self {
            Self::Field | Self::Located | Self::Unconfirmed => None,
            Self::WeChatWindow => Some("微信输入框未确认"),
            Self::Unavailable => Some("无法自动写入，查看听写结果"),
            Self::Protected => Some("安全输入，仅保留结果"),
            Self::PanelOnly => Some("仅转写，查看听写结果"),
            Self::Permission => Some("请在系统设置中授权辅助功能"),
            Self::NoTarget => Some("请点好输入框后重试"),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Snapshot {
    pub mute: crate::audio::MuteState,
    pub hint: Option<TargetHint>,
    pub focus: Option<crate::delivery::Geometry>,
    pub focus_guard: bool,
    pub generation: u64,
    pub stage: Option<Stage>,
    pub wait: Option<Wait>,
    pub origin_pid: Option<i32>,
}

impl Snapshot {
    // Mute is reversible within a recording. Keep it out of the ordered
    // lifecycle used to reject stale stage updates.
    pub(crate) fn display_stage(self) -> Option<Stage> {
        use crate::audio::MuteState;
        match (self.stage, self.mute) {
            (
                Some(Stage::Capture(
                    CaptureStage::Recording
                    | CaptureStage::Resumed
                    | CaptureStage::FirstFrame
                    | CaptureStage::Recovering,
                )),
                MuteState::Held,
            ) => Some(Stage::Capture(CaptureStage::Muted)),
            (
                Some(Stage::Capture(
                    CaptureStage::Recording
                    | CaptureStage::Resumed
                    | CaptureStage::FirstFrame
                    | CaptureStage::Recovering,
                )),
                MuteState::Interrupted,
            ) => Some(Stage::Capture(CaptureStage::MuteInterrupted)),
            _ => self.stage,
        }
    }

    pub(crate) fn show_result(&mut self, receipt: &GuiDictationReceipt) {
        if receipt.generation == self.generation {
            self.stage = Outcome::from_receipt(receipt).map(Stage::Result);
        }
    }

    pub(crate) fn show_wait(
        &mut self,
        elapsed: Duration,
        preparing: bool,
        delivery: DeliveryState,
    ) {
        self.wait = None;
        if elapsed < crate::audio::worker::WAIT {
            return;
        }
        let reason = match self.stage {
            Some(Stage::Transcribing) => "正在识别",
            Some(Stage::Delivering) if preparing => "正在准备目标",
            Some(Stage::Delivering) if delivery == DeliveryState::AwaitingConfirmation => {
                "等待原框确认"
            }
            Some(Stage::Delivering) => "正在写入目标应用",
            _ => return,
        };
        self.wait = Some(Wait {
            seconds: elapsed.as_secs(),
            reason,
        });
    }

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
            wait: None,
            origin_pid,
            hint: None,
            focus: None,
            focus_guard: false,
            mute: crate::audio::MuteState::Open,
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
    fn wait_uses_current_phase_and_only_observed_delivery_reasons() {
        use super::*;
        let mut state = Lifecycle::default();
        let generation = state.begin().unwrap();
        assert!(state.permissions(generation, true));
        assert!(state.transcribe());
        let mut snapshot = Snapshot::project(
            &state,
            Some((generation, TranscriptionState::Pending)),
            false,
            None,
            None,
        );
        let threshold = crate::audio::worker::WAIT;
        snapshot.show_wait(
            threshold - Duration::from_millis(1),
            false,
            DeliveryState::NotSent,
        );
        assert_eq!(snapshot.wait, None);
        snapshot.show_wait(threshold, true, DeliveryState::AwaitingConfirmation);
        assert_eq!(snapshot.wait.unwrap().text(), "正在识别 · 5 秒");
        snapshot.stage = Some(Stage::Delivering);
        snapshot.show_wait(Duration::ZERO, true, DeliveryState::Waiting);
        assert_eq!(snapshot.wait, None);
        snapshot.show_wait(threshold, true, DeliveryState::Waiting);
        assert_eq!(snapshot.wait.unwrap().text(), "正在准备目标 · 5 秒");
        snapshot.show_wait(
            threshold + Duration::from_millis(1900),
            false,
            DeliveryState::AwaitingConfirmation,
        );
        assert_eq!(snapshot.wait.unwrap().text(), "等待原框确认 · 6 秒");
        snapshot.show_wait(threshold, false, DeliveryState::PartiallySent);
        assert_eq!(snapshot.wait.unwrap().text(), "正在写入目标应用 · 5 秒");
        snapshot.stage = Some(Stage::Result(Outcome::Written));
        snapshot.show_wait(threshold, false, DeliveryState::Confirmed);
        assert_eq!(snapshot.wait, None);
    }

    #[test]
    fn result_requires_whole_attempt_confirmation_and_cannot_revive_an_old_round() {
        use super::*;
        use voiceport_control::DeliveryReceipt;
        let mut state = Lifecycle::default();
        let generation = state.begin().unwrap();
        let mut receipt = GuiDictationReceipt {
            session: generation,
            generation,
            automatic: true,
            transcription: TranscriptionState::Completed,
            delivery: DeliveryReceipt::default(),
            method: None,
            failure_stage: None,
            block_reason: None,
        };
        let mut snapshot = Snapshot::project(
            &state,
            Some((generation, TranscriptionState::Completed)),
            false,
            None,
            None,
        );
        snapshot.show_result(&receipt);
        assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Copy)));
        receipt.delivery.submitted_operations = 1;
        receipt.delivery.state = DeliveryState::Submitted;
        snapshot.show_result(&receipt);
        assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Submitted)));
        assert_eq!(Outcome::Submitted.title(), "已发送，写入未确认");
        for mute in [
            crate::audio::MuteState::Held,
            crate::audio::MuteState::Interrupted,
        ] {
            let mut view = Visibility::default();
            let mut capture = Snapshot {
                stage: Some(Stage::Capture(CaptureStage::Recording)),
                mute,
                ..snapshot
            };
            assert_eq!(view.observe(capture, true), capture.stage);
            assert!(!capture.display_stage().unwrap().shows_level());
            let muted = capture;
            capture.stage = Some(Stage::Delivering);
            assert_eq!(view.observe(capture, true), capture.display_stage());
            capture.show_result(&receipt);
            assert_eq!(
                capture.display_stage(),
                Some(Stage::Result(Outcome::Submitted))
            );
            assert_eq!(view.observe(capture, true), capture.display_stage());
            assert_eq!(view.observe(muted, true), capture.display_stage());
        }
        for status in [
            DeliveryState::Uncertain,
            DeliveryState::AwaitingConfirmation,
            DeliveryState::Confirmed,
        ] {
            receipt.delivery.state = status;
            snapshot.show_result(&receipt);
            assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Unconfirmed)));
        }
        receipt.delivery.confirmed_operations = 1;
        receipt.delivery.state = DeliveryState::PartiallySent;
        snapshot.show_result(&receipt);
        assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Partial)));
        receipt.delivery.state = DeliveryState::Confirmed;
        receipt.failure_stage = Some("write".into());
        snapshot.show_result(&receipt);
        assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Unconfirmed)));
        receipt.failure_stage = None;
        receipt.delivery.stopped = true;
        snapshot.show_result(&receipt);
        assert_eq!(snapshot.stage, Some(Stage::Result(Outcome::Unconfirmed)));
        receipt.delivery.stopped = false;
        snapshot.show_result(&receipt);
        let written = snapshot;
        assert_eq!(written.stage, Some(Stage::Result(Outcome::Written)));
        let mut view = Visibility::default();
        assert_eq!(view.observe(written, true), written.stage);
        let stale = Snapshot {
            stage: Some(Stage::Delivering),
            ..written
        };
        assert_eq!(view.observe(stale, true), written.stage);
        receipt.block_reason = Some(DictationBlockReason::Cancelled);
        snapshot.show_result(&receipt);
        assert_eq!(view.observe(snapshot, true), None);
        assert_eq!(view.observe(written, true), None);
        state.cancel(false);
        let next = state.begin().unwrap();
        let mut new = Snapshot::project(
            &state,
            Some((next, TranscriptionState::Pending)),
            false,
            None,
            None,
        );
        new.show_result(&receipt);
        assert_eq!(view.observe(new, true), Some(Stage::Preparing));
        assert_eq!(view.observe(written, true), Some(Stage::Preparing));
    }

    #[test]
    fn mute_display_is_reversible_without_rewinding_capture_stages() {
        use super::*;
        use crate::audio::MuteState;
        let mut lifecycle = Lifecycle::default();
        let generation = lifecycle.begin().unwrap();
        assert!(lifecycle.permissions(generation, true));
        let mut view = Visibility::default();
        for stage in [CaptureStage::Recording, CaptureStage::Resumed] {
            let mut snapshot = Snapshot::project(
                &lifecycle,
                Some((generation, TranscriptionState::Pending)),
                false,
                Some(7),
                Some(stage),
            );
            for (mute, shown) in [
                (MuteState::Held, CaptureStage::Muted),
                (MuteState::Open, stage),
                (MuteState::Interrupted, CaptureStage::MuteInterrupted),
            ] {
                snapshot.mute = mute;
                assert_eq!(view.observe(snapshot, true), snapshot.stage);
                assert_eq!(snapshot.display_stage(), Some(Stage::Capture(shown)));
                assert_eq!(
                    snapshot.display_stage().unwrap().shows_level(),
                    mute == MuteState::Open
                );
            }
            assert_eq!(CaptureStage::Muted.title(), "已静音 · 松开恢复");
            assert_eq!(CaptureStage::MuteInterrupted.title(), "已静音 · 空格结束");
            snapshot.stage = Some(Stage::Capture(CaptureStage::Finalizing));
            assert_eq!(snapshot.display_stage(), snapshot.stage);
        }
    }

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
