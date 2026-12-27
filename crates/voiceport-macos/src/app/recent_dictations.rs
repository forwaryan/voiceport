//! Native views and row formatting for recent dictations.
use super::*;
use crate::controller::recent_dictations::RecentDictationMetadata;
use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle};
use voiceport_control::DeliveryState;

pub(super) mod overview;
pub(super) mod workbench;

pub(super) fn row_presentation(
    summary: &RecentDictationMetadata,
) -> (Retained<NSString>, &'static str) {
    let date = NSDate::dateWithTimeIntervalSince1970(summary.created_at_unix_ms as f64 / 1_000.);
    let date = NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(
        &date,
        NSDateFormatterStyle::ShortStyle,
        NSDateFormatterStyle::ShortStyle,
    );
    let receipt = summary.delivery;
    let failed = summary.failure_stage.is_some();
    let status = match (receipt.state, receipt.stopped || failed) {
        (DeliveryState::NotSent, false) => "未投递",
        (DeliveryState::Waiting, false) => "等待投递",
        (DeliveryState::AwaitingConfirmation, false) => "等待确认",
        _ => crate::writeback::WritebackOutcome::settled(receipt, failed).title(),
    };
    (date, status)
}
