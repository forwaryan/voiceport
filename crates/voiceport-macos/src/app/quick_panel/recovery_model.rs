//! Content-free presentation and action policy for the current GUI result.
use crate::{lifecycle::Phase, writeback::WritebackOutcome};
use std::cell::Cell;
use voiceport_control::{
    DeliveryReceipt, DeliveryState, DictationBlockReason, GuiDictationReceipt, TranscriptionState,
    trace::DeliveryProgress,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    NotSent,
    WaitingForInput,
    WaitingForReadback,
    Partial,
    Uncertain,
    Confirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Presentation {
    pub(super) generation: u64,
    pub(super) outcome: Outcome,
    pub(super) status: &'static str,
    pub(super) next: &'static str,
    pub(super) reason: Option<&'static str>,
    pub(super) writeback_recovery: bool,
    pub(super) delivery: DeliveryReceipt,
    pub(super) progress: Option<DeliveryProgress>,
    pub(super) history_status: Option<&'static str>,
    settled: bool,
}

impl Presentation {
    pub(super) fn from_receipt(
        phase: Phase,
        generation: u64,
        has_text: bool,
        receipt: &GuiDictationReceipt,
    ) -> Option<Self> {
        if !matches!(phase, Phase::Ready | Phase::Delivering)
            || receipt.generation != generation
            || receipt.transcription != TranscriptionState::Completed
            || !has_text
        {
            return None;
        }

        if receipt.block_reason == Some(DictationBlockReason::InterruptedPanelOnly) {
            return Some(Self {
                generation,
                outcome: Outcome::NotSent,
                status: "不完整 · 仅供查看或复制",
                next: "原输入框可能已有实时文字，请先检查。",
                reason: None,
                writeback_recovery: false,
                delivery: receipt.delivery,
                progress: None,
                history_status: None,
                settled: phase == Phase::Ready,
            });
        }

        // A retry transcribes only. Its receipt retains the prior attempt's writes.
        let retried = receipt.session != generation
            || receipt.block_reason == Some(DictationBlockReason::RetryPanelOnly);
        let delivery = receipt.delivery;
        let writeback = WritebackOutcome::settled(delivery, receipt.failure_stage.is_some());
        let outcome = if retried {
            Outcome::NotSent
        } else if phase == Phase::Delivering && !delivery.stopped {
            match delivery.state {
                DeliveryState::AwaitingConfirmation => Outcome::WaitingForReadback,
                DeliveryState::PartiallySent if writeback == WritebackOutcome::Partial => {
                    Outcome::Partial
                }
                _ => Outcome::WaitingForInput,
            }
        } else {
            match writeback {
                WritebackOutcome::NotWritten => Outcome::NotSent,
                WritebackOutcome::Partial => Outcome::Partial,
                WritebackOutcome::Submitted | WritebackOutcome::Uncertain => Outcome::Uncertain,
                WritebackOutcome::Written => Outcome::Confirmed,
            }
        };
        let writeback_recovery = phase == Phase::Ready
            && WritebackOutcome::for_gui(receipt)
                .is_some_and(|outcome| outcome != WritebackOutcome::Written);
        let (status, next) = match outcome {
            Outcome::NotSent if retried => (
                "本次重试未输入",
                "先检查原输入框是否有上次的文字，再决定是否复制和粘贴。",
            ),
            Outcome::NotSent if writeback_recovery => {
                (writeback.title(), "请先检查原输入框，再按需补写。")
            }
            Outcome::NotSent => (
                if receipt.automatic {
                    writeback.title()
                } else {
                    "未输入"
                },
                "可查看并复制文字，再到可编辑处手动粘贴。",
            ),
            Outcome::WaitingForInput => ("等待输入", "请等待本次输入完成，暂勿手动粘贴。"),
            Outcome::WaitingForReadback => ("等待确认", "正在核对原输入框，暂勿手动粘贴。"),
            Outcome::Partial if phase == Phase::Delivering => (
                writeback.title(),
                "本次输入尚未结束，请先等待，暂勿手动粘贴。",
            ),
            Outcome::Partial | Outcome::Uncertain => {
                (writeback.title(), "请先检查原输入框，再按需补写。")
            }
            Outcome::Confirmed => (writeback.title(), "已在原输入框核对文字，无需再次粘贴。"),
        };
        let reason = if retried {
            None
        } else if receipt.block_reason == Some(DictationBlockReason::PanelOnly) {
            Some("本次仅转写，未启用自动输入。")
        } else if receipt.block_reason == Some(DictationBlockReason::Cancelled)
            && receipt.failure_stage.is_none()
        {
            Some("本次自动输入已取消。")
        } else {
            receipt.failure_stage.as_deref().map(stage_hint)
        };
        Some(Self {
            generation,
            outcome,
            status,
            next,
            reason,
            writeback_recovery,
            delivery,
            progress: None,
            history_status: None,
            settled: phase == Phase::Ready,
        })
    }

    pub(super) fn allows_actions(self, displayed_generation: u64) -> bool {
        self.settled
            && self.generation == displayed_generation
            && !matches!(
                self.outcome,
                Outcome::WaitingForInput | Outcome::WaitingForReadback
            )
    }
}

// Render only stable, user-safe reason text. Never surface raw AX diagnostics.
fn stage_hint(stage: &str) -> &'static str {
    match stage {
        "accessibility" => "请在系统设置中检查辅助功能授权。",
        "secureInput" | "sensitive" => "安全输入或密码框不支持自动输入。",
        "application" | "focus" => "原输入框不可用或已改变。",
        "role" | "disabled" | "writable" => "原控件只读或不可安全编辑。",
        "userInput" => "检测到其他输入，已停止自动输入。",
        "content" | "selection" | "ownership" | "revision" => "原文字或光标位置已变，已停止。",
        "modifiers" => "修饰键未松开，已停止自动输入。",
        "clipboardChanged" => "剪贴板有新内容，已停止粘贴。",
        "clipboard" => "未能准备剪贴板文字。",
        "write" | "event" | "pasteRequest" | "readback" => "无法核对本次写入。",
        _ => "本次自动输入已停止。",
    }
}

/// One attempt per Controller generation, not per temporary popover/card.
#[derive(Default)]
pub(super) struct CopyOnce(Cell<Option<u64>>);

impl CopyOnce {
    pub(super) fn attempted(&self, generation: u64) -> bool {
        self.0.get().is_some_and(|last| last >= generation)
    }

    pub(super) fn claim(&self, displayed_generation: u64, result: Presentation) -> bool {
        if !result.allows_actions(displayed_generation) || self.attempted(displayed_generation) {
            return false;
        }
        // Consume before touching the clipboard, even if native copy then fails.
        self.0.set(Some(displayed_generation));
        true
    }
}

#[cfg(test)]
mod tests;
