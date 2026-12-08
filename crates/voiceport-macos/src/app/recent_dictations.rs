//! Native views and row formatting for process-local dictation history.
use super::*;
use crate::controller::recent_dictations::RecentDictationMetadata;
use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle};
use voiceport_control::DeliveryState;

pub(super) mod workbench;

pub(super) fn row_presentation(
    summary: &RecentDictationMetadata,
) -> (Retained<NSString>, &'static str) {
    let date = NSDate::dateWithTimeIntervalSince1970(summary.created_at_unix_ms as f64 / 1_000.);
    let date = NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(
        &date,
        NSDateFormatterStyle::ShortStyle,
        NSDateFormatterStyle::MediumStyle,
    );
    let receipt = summary.delivery;
    let status = match (receipt.state, receipt.stopped) {
        (DeliveryState::NotSent, true) => "投递已停止",
        (DeliveryState::NotSent, false) => "未投递",
        (DeliveryState::Waiting, _) => "等待投递",
        (DeliveryState::AwaitingConfirmation, _) => "等待确认",
        (DeliveryState::PartiallySent, _) => "部分投递",
        (DeliveryState::Confirmed, _) => "已确认",
        (DeliveryState::Submitted, _) => "已提交，未验证",
        (DeliveryState::Uncertain, _) => "结果不明",
    };
    (date, status)
}
