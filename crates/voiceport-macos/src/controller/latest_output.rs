//! Explicit actions on the existing final result. No transcript is retained here.
use super::{
    BlockReason, Controller, Delivery, Phase, TranscriptionState, VisibleTranscript,
    recent_dictations::{original_write_risk, sensitive},
};
use crate::delivery::model::{ApplicationTarget, DeliveryReceipt, DeliveryState, Failure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use voiceport_control::{
    Response,
    trace::{CopyKind, Event, Outcome},
};

const COPY_MANUALLY: &str = "可复制最近听写，确认位置后手动粘贴。";
const DUPLICATE: &str = "之前的投递可能已写入，重贴可能重复。请先检查输入框，再按需手动复制粘贴。";

#[derive(Default)]
pub(super) struct LatestOutput {
    delivery: Delivery,
    generation: Option<u64>,
    history_id: Option<String>,
    repaste_reserved: bool,
    // A storage failure can precede both a generation and a history ID.
    has_repaste_receipt: bool,
    notice: Option<&'static str>,
}

impl LatestOutput {
    pub(super) fn has_pending(&self) -> bool {
        self.delivery.has_pending()
    }

    pub(super) fn clear_notice(&mut self) {
        self.notice = None;
    }

    fn receipt(&self) -> Value {
        json!({
            "generation": self.generation,
            "delivery": self.delivery.receipt(),
            "method": self.delivery.method(),
            "failure_stage": self.delivery.failure_stage(),
        })
    }
}

fn may_have_written(receipt: DeliveryReceipt) -> bool {
    receipt.submitted_operations > 0
        || matches!(
            receipt.state,
            DeliveryState::AwaitingConfirmation | DeliveryState::Uncertain
        )
}

impl Controller {
    fn visible_result_without_history(&self) -> bool {
        self.visible_transcript.is_some()
            && self
                .retained_gui_result()
                .map_or(self.gui_result_context.without_history, |result| {
                    result.context.without_history
                })
    }

    pub(crate) fn has_latest_result(&self) -> bool {
        !self.visible_result_without_history()
            && (self.incomplete_result().is_some()
                || self.has_readable_history()
                || self.latest_result().is_some())
    }

    fn incomplete_result(&self) -> Option<u64> {
        match self.visible_transcript {
            Some(VisibleTranscript::Incomplete(generation)) => Some(generation),
            _ => None,
        }
    }

    pub(crate) fn latest_output_notice(&self) -> Option<&'static str> {
        self.latest_output.notice
    }

    pub(crate) fn repaste_receipt(&self) -> Option<Value> {
        let output = &self.latest_output;
        output.has_repaste_receipt.then(|| output.receipt())
    }

    fn latest_feedback(&mut self, notice: &'static str, message: impl Into<String>) {
        self.latest_output.notice = Some(notice);
        self.message = message.into();
    }

    fn no_latest_result(&mut self) -> Response {
        self.latest_feedback("没有合格的最近听写", "没有可复制或重贴的最近听写。");
        Response::error("not_found", "No eligible final GUI dictation is available.")
    }

    pub(crate) fn has_unretrieved_dictation_text(&self) -> bool {
        let final_generation = self
            .visible_transcript
            .and_then(VisibleTranscript::final_generation);
        !self.transcript.trim().is_empty()
            && (final_generation.is_none() || self.copied_final_generation != final_generation)
            && !matches!(self.visible_transcript, Some(VisibleTranscript::Final(generation))
                if self.confirmed_dictation_saved(generation))
    }

    pub(crate) fn has_unretrieved_raw_transcript(&self) -> bool {
        self.raw_transcript
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            && self.copied_raw_generation != Some(self.raw_transcript_generation())
    }

    /// Only the failed attempt that produced the visible preview may copy it.
    pub(crate) fn failed_preview(&self) -> Option<(u64, &str)> {
        let Some(VisibleTranscript::Preview(generation)) = self.visible_transcript else {
            return None;
        };
        let receipt = self.gui_receipt.as_ref()?;
        (self.state.phase == super::Phase::Failed
            && self.state.accepts(generation)
            && receipt.generation == generation
            && receipt.transcription == super::TranscriptionState::Failed
            && receipt.block_reason == Some(super::BlockReason::TranscriptionFailed)
            && !self.transcript.trim().is_empty())
        .then_some((generation, self.transcript.as_str()))
    }

    pub(crate) fn copy_failed_preview(
        &mut self,
        generation: u64,
        displayed: &str,
        write: impl FnOnce(&str) -> bool,
    ) -> bool {
        if self.failed_preview() != Some((generation, displayed)) || !write(displayed) {
            return false;
        }
        super::operations::Trace::copy(
            self.operation_journal.clone(),
            super::CopyRoute::DictationPage,
            self.trace_id(generation),
        );
        true
    }

    pub(crate) fn supplement(&self) -> Option<crate::writeback::Supplement<'_>> {
        let generation = self.state.generation();
        if self.busy()
            || !self.gui_owns_delivery
            || !matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
        {
            return None;
        }
        let receipt = self.gui_dictation_receipt()?;
        if receipt.generation != generation
            || crate::writeback::WritebackOutcome::for_gui(&receipt)
                != Some(crate::writeback::WritebackOutcome::Partial)
        {
            return None;
        }
        self.delivery.supplement(&self.transcript)
    }

    pub(crate) fn record_final_copy(&mut self, generation: u64, copied: &str) {
        if self.is_current_final_text(generation, copied) {
            self.copied_final_generation = Some(generation);
            let kind = if self.incomplete_result() == Some(generation) {
                CopyKind::Incomplete
            } else {
                CopyKind::Final
            };
            self.trace_copy(generation, kind, Outcome::Completed);
        }
    }

    pub(super) fn trace_copy(&self, generation: u64, kind: CopyKind, outcome: Outcome) {
        self.gui_traces
            .record(generation, Event::Copied { kind, outcome });
    }

    fn is_current_final_text(&self, generation: u64, text: &str) -> bool {
        self.visible_transcript
            .and_then(VisibleTranscript::final_generation)
            == Some(generation)
            && text == self.transcript
    }

    pub(crate) fn raw_transcript_generation(&self) -> u64 {
        self.visible_transcript
            .and_then(VisibleTranscript::final_generation)
            .unwrap_or_else(|| self.state.generation())
    }

    pub(crate) fn record_raw_copy(&mut self, generation: u64, copied: &str) {
        if self.raw_transcript_generation() == generation
            && self.raw_transcript.as_deref() == Some(copied)
        {
            self.copied_raw_generation = Some(generation);
            self.trace_copy(generation, CopyKind::Raw, Outcome::Completed);
        }
    }

    pub(crate) fn current_copy_notice(&mut self, notice: &'static str) {
        self.latest_feedback(notice, notice);
    }

    /// The press must belong to the already settled GUI result. A delayed
    /// Carbon event cannot copy a result that finished after the key went down.
    pub(crate) fn copy_current_with(&mut self, pressed: Instant, write: impl FnOnce(&str) -> bool) {
        if pressed.elapsed() >= Duration::from_millis(250) {
            return self.current_copy_notice("复制按键已过期，请重新按键。");
        }
        if self.state.phase == Phase::Recording {
            return self.current_copy_notice("正在录音，结束后再复制本轮文字。");
        }
        let Some(receipt) = self.gui_dictation_receipt() else {
            return self.current_copy_notice("没有可复制的本轮听写结果。");
        };
        if receipt.transcription == TranscriptionState::Cancelled
            || receipt.block_reason == Some(BlockReason::Cancelled)
        {
            return self.current_copy_notice("本轮已取消，未复制文字。");
        }
        if self.busy() {
            return self.current_copy_notice("本轮尚未结束，暂不能复制。");
        }
        if receipt.transcription != TranscriptionState::Completed {
            return self.current_copy_notice("本轮没有完整终稿，未复制文字。");
        }
        let generation = receipt.generation;
        if !self.state.accepts(generation)
            || self.state.phase != Phase::Ready
            || !matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
            || self.transcript.trim().is_empty()
            || self.gui_result_context.text_issue.is_some()
            || sensitive(receipt.failure_stage.as_deref())
        {
            return self.current_copy_notice("本轮没有可复制的完整终稿。");
        }
        let Some(settled) = self.gui_diagnostics.overlay_settled else {
            return self.current_copy_notice("本轮尚未结算，暂不能复制。");
        };
        if pressed < settled {
            return self.current_copy_notice("按键时本轮尚未结束，请重新按键。");
        }
        if settled.elapsed() >= Duration::from_secs(60) {
            return self.current_copy_notice("本轮复制时限已过，请从结果页复制。");
        }
        if !write(&self.transcript) {
            self.trace_copy(generation, CopyKind::Final, Outcome::Failed);
            return self.current_copy_notice("复制本轮文字失败，请重试。");
        }
        self.copied_final_generation = Some(generation);
        self.trace_copy(generation, CopyKind::Final, Outcome::Completed);
        if let Some(risk) = original_write_risk(&receipt) {
            self.latest_feedback(
                risk.caption(true),
                format!("已复制本轮文字。{}。", risk.warning()),
            );
        } else {
            self.current_copy_notice("已复制本轮文字。");
        }
    }

    pub(crate) fn copy_latest_with(&mut self, copy: impl FnOnce(&str) -> bool) -> Response {
        if self.visible_result_without_history() {
            return self.no_latest_result();
        }
        if let Some(generation) = self.incomplete_result() {
            if !copy(&self.transcript) {
                self.trace_copy(generation, CopyKind::Incomplete, Outcome::Failed);
                self.latest_feedback("复制失败", "复制失败，请在结果区手动复制文字。");
                return Response::error(
                    "clipboard_error",
                    "Could not copy the incomplete dictation.",
                );
            }
            self.copied_final_generation = Some(generation);
            self.trace_copy(generation, CopyKind::Incomplete, Outcome::Completed);
            let delivery = self
                .retained_gui_result()
                .map(|result| result.receipt.delivery)
                .or_else(|| {
                    self.gui_dictation_receipt()
                        .filter(|receipt| receipt.generation == generation)
                        .map(|receipt| receipt.delivery)
                });
            let possible_duplicate = delivery.is_some_and(may_have_written);
            self.latest_feedback(
                "已复制不完整片段",
                "不完整片段已复制。原输入框可能已有实时文字，请先检查。",
            );
            return Response::ok(json!({"generation":generation,"copied":true,
                "incomplete":true,"possible_duplicate":possible_duplicate}));
        }
        let Some(result) = self.latest_result() else {
            return self.no_latest_result();
        };
        let generation = result.generation;
        let write_risk = result.copy_risk(self);
        let current = generation.is_some_and(|g| self.is_current_final_text(g, &result.text));
        if !copy(&result.text) {
            if let Some(generation) = generation {
                self.trace_copy(generation, CopyKind::Final, Outcome::Failed);
            }
            self.latest_feedback("复制失败", "复制失败，请在结果区手动复制文字。");
            return Response::error("clipboard_error", "Could not copy the latest dictation.");
        }
        if current {
            self.copied_final_generation = generation;
        }
        if let Some(generation) = generation {
            self.trace_copy(generation, CopyKind::Final, Outcome::Completed);
        }
        let mut data = json!({"generation":generation,"copied":true,"possible_duplicate":write_risk.is_some()});
        if let Some(risk) = write_risk {
            data["write_risk"] = json!(risk);
            self.latest_feedback(
                risk.caption(true),
                format!("文字已复制。{}。", risk.warning()),
            );
        } else {
            self.latest_feedback("文字已复制", "最近听写已复制。");
        }
        Response::ok(data)
    }

    pub(crate) fn repaste_latest(&mut self, target: ApplicationTarget) -> Response {
        self.repaste_latest_with(|delivery| delivery.begin_repaste(&target))
    }

    pub(crate) fn repaste_latest_with(
        &mut self,
        capture: impl FnOnce(&mut Delivery) -> Result<(), String>,
    ) -> Response {
        if self.busy() {
            return Response::error(
                "busy",
                "App is busy; wait for the current operation to settle.",
            );
        }
        if self.visible_result_without_history() {
            return self.no_latest_result();
        }
        if self.incomplete_result().is_some() {
            self.latest_feedback("不完整 · 仅供查看或复制", "录音片段仅供查看或复制。");
            return Response::error(
                "invalid_state",
                "Incomplete dictation can only be viewed or copied.",
            );
        }
        let result = match self.try_latest_result() {
            Ok(Some(result)) => result,
            Ok(None) => return self.no_latest_result(),
            Err(_) => return self.reject_repaste_storage(None),
        };
        let generation = result.generation;
        match result.checked_risk(self) {
            Ok(Some(_)) => return self.reject_duplicate_repaste(generation),
            Ok(None) => (),
            Err(_) => return self.reject_repaste_storage(generation),
        }
        let text = result.text.into_owned();
        let history_id = result.history_id.map(str::to_owned);
        self.latest_output.has_repaste_receipt = true;
        self.latest_output.history_id = history_id.clone();
        self.latest_output.generation = generation;
        if let Err(message) = capture(&mut self.latest_output.delivery) {
            return self.repaste_feedback(message);
        }
        if let Some(id) = &history_id {
            match self.reserve_repaste(id) {
                Ok(true) => self.latest_output.repaste_reserved = true,
                Ok(false) => {
                    self.latest_output.delivery.clear();
                    self.mark_repasted(generation, Some(id));
                    return self.reject_duplicate_repaste(generation);
                }
                Err(_) => {
                    self.latest_output.delivery.clear();
                    return self.reject_repaste_storage(generation);
                }
            }
        }
        let message = self.latest_output.delivery.deliver(&text, true);
        self.repaste_feedback(message)
    }

    fn reject_repaste_storage(&mut self, generation: Option<u64>) -> Response {
        self.latest_output.has_repaste_receipt = true;
        self.latest_output.delivery = Delivery::default();
        self.latest_output.generation = generation;
        self.latest_output.history_id = None;
        self.latest_feedback(
            "未重贴 · 无法保存防重复状态",
            format!("无法核对或保存最近听写的防重复状态。{COPY_MANUALLY}"),
        );
        let mut response = Response::error(
            "storage_error",
            "Could not verify or save duplicate protection for this dictation. Copy the result for manual paste.",
        );
        response.data = self.latest_output.receipt();
        response
    }

    fn reject_duplicate_repaste(&mut self, generation: Option<u64>) -> Response {
        self.latest_feedback("重贴可能重复 · 请检查输入框", DUPLICATE);
        let mut response = Response::error(
            "possible_duplicate",
            "An earlier delivery may have written this result. Inspect the target before copying and pasting manually.",
        );
        response.data = json!({"generation":generation,"possible_duplicate":true});
        response
    }

    pub(crate) fn reject_repaste_without_target(&mut self) {
        self.latest_feedback(
            "未重贴 · 无法确认输入框",
            format!("{}{COPY_MANUALLY}", Failure::Focus.message()),
        );
    }

    fn repaste_feedback(&mut self, message: String) -> Response {
        let output = &self.latest_output;
        let generation = output.generation;
        let receipt = output.delivery.receipt();
        let data = output.receipt();
        let pending = output.has_pending();
        let failed = output.delivery.failure_stage().is_some()
            || (!pending && receipt.state != DeliveryState::Confirmed);
        let writes = may_have_written(receipt);
        if writes {
            let history_id = output.history_id.clone();
            self.latest_output.repaste_reserved = false;
            self.mark_repasted(generation, history_id.as_deref());
        } else if !pending && self.latest_output.repaste_reserved {
            self.latest_output.repaste_reserved = false;
            if let Some(id) = &self.latest_output.history_id {
                self.release_repaste(id);
            }
        }
        if pending {
            self.latest_feedback("正在确认重贴", message);
        } else if failed && writes {
            self.latest_feedback(
                "重贴可能已写入 · 请检查输入框",
                format!("{message} {DUPLICATE}"),
            );
        } else if failed {
            self.latest_feedback("未重贴 · 可手动复制", format!("{message} {COPY_MANUALLY}"));
        } else {
            self.latest_feedback(
                "已重贴 · 请检查输入框",
                "已在当前输入框重贴最近听写，请检查文字。",
            );
        }
        if failed {
            let mut response = Response::error(
                "paste_blocked",
                if writes {
                    "Delivery may have written text. Inspect the target before copying and pasting manually."
                } else {
                    "Could not paste safely in the selected target. Copy the result for manual paste."
                },
            );
            response.data = data;
            response
        } else {
            Response::ok(data)
        }
    }

    pub(super) fn poll_repaste(&mut self) {
        if let Some(message) = self.latest_output.delivery.poll() {
            self.repaste_feedback(message);
        }
    }

    pub(super) fn cancel_repaste(&mut self) -> bool {
        if !self.latest_output.has_pending() {
            return false;
        }
        self.latest_output.delivery.clear();
        self.repaste_feedback("已停止重贴。".into());
        true
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    fn blocked(c: &mut Controller, pressed: Instant, reason: &str) {
        let before = c.gui_dictation_receipt();
        c.copy_current_with(pressed, |_| panic!("unexpected clipboard write"));
        assert!(
            c.latest_output_notice().unwrap().contains(reason),
            "{}",
            c.message
        );
        assert_eq!(c.gui_dictation_receipt(), before);
    }

    #[test]
    fn copy_current_uses_complete_processed_text_without_history_or_receipt_changes() {
        let mut rig = crate::controller::recent_dictations::fixture::SyntheticDictations::new();
        rig.controller.workflows.output_rules.trim_edges = true;
        let (generation, target) = rig.begin_without_history(true);
        rig.finish(generation, "  合成🙂\n第二行  ");
        let c = &mut rig.controller;
        let receipt = c.gui_dictation_receipt().unwrap();
        let writes = target.borrow().writes;
        assert!(!c.has_latest_result());
        assert!(c.gui_result_context.without_history);
        assert_eq!(c.transcript, "合成🙂\n第二行");
        c.copy_current_with(Instant::now(), |text| {
            assert_eq!(text, "合成🙂\n第二行");
            false
        });
        assert_eq!(c.copied_final_generation, None);
        assert!(c.message.contains("失败"));
        let mut copies = Vec::new();
        c.copy_current_with(Instant::now(), |text| {
            copies.push(text.to_owned());
            true
        });
        assert_eq!(copies, ["合成🙂\n第二行"]);
        assert_eq!(c.copied_final_generation, Some(generation));
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt);
        assert_eq!(target.borrow().writes, writes);
        assert!(!c.dictation_saved(generation));
        assert!(c.repaste_receipt().is_none());
        assert!(c.has_unretrieved_raw_transcript());
    }

    #[test]
    fn copy_current_rejects_stale_press_and_expired_or_replaced_results() {
        let mut rig = crate::controller::recent_dictations::fixture::SyntheticDictations::new();
        let (first, _) = rig.begin(true, false);
        rig.finish(first, "第一轮");
        let pressed = Instant::now();
        let (second, _) = rig.begin(true, false);
        rig.finish(second, "第二轮");
        let c = &mut rig.controller;
        blocked(c, pressed, "按键时");
        blocked(c, Instant::now() - Duration::from_millis(250), "按键已过期");
        c.gui_diagnostics.overlay_settled = Some(Instant::now() - Duration::from_secs(60));
        blocked(c, Instant::now(), "时限已过");
        c.gui_diagnostics.overlay_settled = Some(Instant::now());
        c.visible_transcript = Some(VisibleTranscript::Incomplete(second));
        blocked(c, Instant::now(), "完整终稿");
        c.visible_transcript = Some(VisibleTranscript::Final(second));
        c.gui_receipt.as_mut().unwrap().failure_stage = Some("secureInput".into());
        blocked(c, Instant::now(), "完整终稿");
        c.gui_receipt.as_mut().unwrap().failure_stage = None;
        c.reject_start("合成启动失败");
        assert_eq!(c.transcript, "第二轮");
        blocked(c, Instant::now(), "完整终稿");
    }

    #[test]
    fn copy_current_does_not_fall_back_to_saved_history() {
        let profile = tempfile::tempdir().unwrap();
        let mut rig = crate::controller::recent_dictations::fixture::SyntheticDictations::new();
        super::super::recent_dictations::fixture::open_private_history(
            &mut rig.controller,
            &profile.path().join("sources.json"),
        );
        rig.set_focus_safe(true);
        let (first, _) = rig.begin(true, false);
        rig.finish(first, "旧稿");
        assert!(rig.controller.finish_recent_dictation_saves());
        assert!(rig.controller.dictation_saved(first));
        let (failed, _) = rig.begin(true, false);
        crate::controller::recent_dictations::fixture::fail_preview(&mut rig, failed);
        let c = &mut rig.controller;
        assert!(c.has_latest_result());
        blocked(c, Instant::now(), "完整终稿");
        assert!(c.copy_latest_with(|text| text == "旧稿").error.is_none());
        let (next, _) = rig.begin(true, false);
        rig.controller.recorded_text_processing =
            Some(crate::text_processing::synthetic_policy().1);
        rig.fail_text_processing(next, "原文");
        assert!(rig.controller.gui_result_context.text_issue.is_some());
        blocked(&mut rig.controller, Instant::now(), "完整终稿");
    }

    #[test]
    fn copy_current_blocks_recording_cancellation_and_failed_attempts() {
        let mut rig = crate::controller::recent_dictations::fixture::SyntheticDictations::new();
        blocked(&mut rig.controller, Instant::now(), "没有可复制");
        let c = &mut rig.controller;
        let (recording, _) = c
            .prepare_start_with(
                super::super::StartProfile::gui(None),
                false,
                |_| unreachable!(),
            )
            .unwrap();
        c.capture_started(recording, false, None, None);
        blocked(c, Instant::now(), "正在录音");
        c.cancel();
        let (generation, _) = rig.begin(true, false);
        blocked(&mut rig.controller, Instant::now(), "尚未结束");
        rig.controller.cancel();
        blocked(&mut rig.controller, Instant::now(), "取消");
        rig.finish(generation, "迟到的结果");
        blocked(&mut rig.controller, Instant::now(), "取消");
        let (failed, _) = rig.begin(true, false);
        rig.controller
            .update_dictation_partial(failed, "合成预览".into());
        crate::controller::recent_dictations::fixture::fail_preview(&mut rig, failed);
        blocked(&mut rig.controller, Instant::now(), "完整终稿");
        let (empty, _) = rig.begin(true, false);
        rig.finish(empty, "  ");
        blocked(&mut rig.controller, Instant::now(), "完整终稿");
        let (other, _) = rig.begin(false, false);
        rig.finish(other, "CLI");
        blocked(&mut rig.controller, Instant::now(), "完整终稿");
    }
}
