use voiceport_control::{
    DeliveryReceipt, DeliveryState, DictationBlockReason as Reason, GuiDictationReceipt,
    TranscriptionState, trace::DeliveryProgress,
};

use unicode_segmentation::UnicodeSegmentation;

/// A split of the current final text, available only for a stopped keyboard
/// delivery. ChunkedInput confirms the entire preceding prefix before each post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Supplement<'a> {
    pub(crate) confirmed: &'a str,
    pub(crate) remaining: &'a str,
}

impl<'a> Supplement<'a> {
    pub(crate) fn preview(self) -> String {
        let context = |text: &str, before: bool| {
            let mut parts = text.graphemes(true);
            let mut excerpt = Vec::new();
            for _ in 0..8 {
                let Some(part) = (if before {
                    parts.next_back()
                } else {
                    parts.next()
                }) else {
                    break;
                };
                excerpt.push(if part.len() > 32 { "…" } else { part });
            }
            if parts.next().is_some() {
                excerpt.push("…");
            }
            if before {
                excerpt.reverse();
            }
            excerpt.concat().replace(' ', "␣")
        };
        format!(
            "已确认「{}」\n未提交「{}」",
            context(self.confirmed, true),
            context(self.remaining, false)
        )
    }

    pub(crate) fn from_keyboard(
        text: &'a str,
        payload: ring::digest::Digest,
        receipt: DeliveryReceipt,
        progress: DeliveryProgress,
    ) -> Option<Self> {
        let confirmed = progress.confirmed_utf16?;
        let total = progress.expected_utf16?;
        if !receipt.stopped
            || receipt.state != DeliveryState::PartiallySent
            || receipt.confirmed_operations == 0
            || receipt.confirmed_operations != receipt.submitted_operations
            || confirmed == 0
            || confirmed != progress.submitted_utf16
            || confirmed >= total
            || total != text.encode_utf16().count()
            || payload.as_ref()
                != ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref()
        {
            return None;
        }
        let mut units = 0;
        for (offset, grapheme) in text.grapheme_indices(true) {
            if units == confirmed {
                let (confirmed, remaining) = text.split_at(offset);
                return Some(Self {
                    confirmed,
                    remaining,
                });
            }
            units += grapheme.encode_utf16().count();
        }
        None
    }
}

/// Counts describe the delivery payload. A terminal can submit units without
/// supporting readback, so its confirmed length stays unknown.
pub(crate) fn writeback_counts(
    receipt: DeliveryReceipt,
    progress: Option<DeliveryProgress>,
) -> String {
    let display = |count: Option<usize>| count.map_or_else(|| "未知".into(), |n| n.to_string());
    let confirmed = progress.and_then(|p| p.confirmed_utf16);
    // Keyboard delivery waits for each readback before starting another chunk.
    // A submitted operation awaiting readback therefore has a known boundary.
    // Terminal operations have no readback, even for a proven submitted prefix.
    let boundary_unknown = receipt.state == DeliveryState::Uncertain
        && (confirmed.is_none() || receipt.submitted_operations == receipt.confirmed_operations);
    let unconfirmed = progress.and_then(|p| {
        p.submitted_utf16
            .checked_sub(p.confirmed_utf16.unwrap_or(0))
    });
    let remaining = progress.and_then(|p| p.expected_utf16?.checked_sub(p.submitted_utf16));
    let (unconfirmed, remaining) = if boundary_unknown {
        let prefix = unconfirmed
            .filter(|&n| n > 0)
            .map_or_else(|| "未知".into(), |n| format!("未知（至少 {n}）"));
        (prefix, "未知".into())
    } else {
        (display(unconfirmed), display(remaining))
    };
    format!(
        "已确认 {} · 已提交但无法确认 {} · 尚未提交 {}（UTF-16 单元）",
        display(confirmed),
        unconfirmed,
        remaining
    )
}

/// User-visible outcome of a settled delivery. Operation counts alone are
/// not proof of text in the original field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WritebackOutcome {
    NotWritten,
    Partial,
    Submitted,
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
            DeliveryState::Submitted
                if receipt.submitted_operations > 0
                    && receipt.confirmed_operations < receipt.submitted_operations
                    && !receipt.stopped
                    && !failed =>
            {
                Self::Submitted
            }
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
            Self::Submitted => "已发送，写入未确认",
            Self::Uncertain => "无法确认是否完整写入",
            Self::Written => "已写入",
        }
    }
}

#[test]
fn only_complete_submission_evidence_gets_the_sent_label() {
    let mut receipt = DeliveryReceipt {
        state: DeliveryState::Submitted,
        ..Default::default()
    };
    assert_eq!(
        WritebackOutcome::settled(receipt, false),
        WritebackOutcome::Uncertain
    );
    receipt.submitted_operations = 1;
    assert_eq!(
        WritebackOutcome::settled(receipt, false),
        WritebackOutcome::Submitted
    );
    assert_eq!(
        WritebackOutcome::settled(receipt, true),
        WritebackOutcome::Uncertain
    );
    receipt.confirmed_operations = 1;
    assert_eq!(
        WritebackOutcome::settled(receipt, false),
        WritebackOutcome::Uncertain
    );
}
