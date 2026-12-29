use voiceport_control::{
    DeliveryReceipt, DeliveryState, DictationBlockReason as Reason, GuiDictationReceipt,
    TranscriptionState, trace::DeliveryProgress,
};

/// Counts describe the delivery payload. A terminal can submit units without
/// supporting readback, so its confirmed length stays unknown.
pub(crate) fn writeback_counts(progress: Option<DeliveryProgress>) -> String {
    let display = |count: Option<usize>| count.map_or_else(|| "未知".into(), |n| n.to_string());
    let confirmed = progress.and_then(|p| p.confirmed_utf16);
    let unconfirmed = progress.and_then(|p| {
        p.submitted_utf16
            .checked_sub(p.confirmed_utf16.unwrap_or(0))
    });
    let remaining = progress.and_then(|p| p.expected_utf16?.checked_sub(p.submitted_utf16));
    format!(
        "已确认 {} · 已提交但无法确认 {} · 尚未提交 {}（UTF-16 单元）",
        display(confirmed),
        display(unconfirmed),
        display(remaining)
    )
}

/// User-visible outcome of a settled delivery. Operation counts alone are
/// not proof of text in the original field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WritebackOutcome {
    NotWritten,
    Partial,
    Uncertain,
    Written,
}

impl WritebackOutcome {
    pub(crate) fn for_gui(receipt: &GuiDictationReceipt) -> Option<Self> {
        (receipt.automatic
            && receipt.session == receipt.generation
            && receipt.transcription == TranscriptionState::Completed
            && !matches!(
                receipt.block_reason,
                Some(Reason::PanelOnly | Reason::RetryPanelOnly | Reason::InterruptedPanelOnly)
            ))
        .then(|| Self::settled(receipt.delivery, receipt.failure_stage.is_some()))
    }

    pub(crate) fn settled(receipt: DeliveryReceipt, failed: bool) -> Self {
        let all_confirmed = receipt.submitted_operations > 0
            && receipt.confirmed_operations == receipt.submitted_operations;
        match receipt.state {
            DeliveryState::NotSent | DeliveryState::Waiting
                if receipt.submitted_operations == 0 =>
            {
                Self::NotWritten
            }
            DeliveryState::PartiallySent if all_confirmed => Self::Partial,
            DeliveryState::Confirmed if all_confirmed && !receipt.stopped && !failed => {
                Self::Written
            }
            _ => Self::Uncertain,
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::NotWritten => "未写入",
            Self::Partial => "已部分写入",
            Self::Uncertain => "无法确认是否完整写入",
            Self::Written => "已写入",
        }
    }
}
