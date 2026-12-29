use super::*;
use voiceport_control::DeliveryReceipt;

fn receipt(generation: u64, delivery: DeliveryReceipt) -> GuiDictationReceipt {
    GuiDictationReceipt {
        session: generation,
        generation,
        automatic: true,
        transcription: TranscriptionState::Completed,
        delivery,
        method: None,
        failure_stage: None,
        block_reason: None,
    }
}

fn for_receipt(phase: Phase, receipt: &GuiDictationReceipt) -> Presentation {
    Presentation::from_receipt(phase, receipt.generation, true, receipt).unwrap()
}

#[test]
fn visible_receipt_requires_current_completed_nonempty_gui_result() {
    let mut receipt = receipt(7, DeliveryReceipt::default());
    assert!(Presentation::from_receipt(Phase::Ready, 8, true, &receipt).is_none());
    for phase in [
        Phase::Idle,
        Phase::Permissions,
        Phase::Recording,
        Phase::Transcribing,
        Phase::Stopping,
        Phase::Failed,
    ] {
        assert!(Presentation::from_receipt(phase, 7, true, &receipt).is_none());
    }
    assert!(Presentation::from_receipt(Phase::Ready, 7, false, &receipt).is_none());
    receipt.transcription = TranscriptionState::Cancelled;
    assert!(Presentation::from_receipt(Phase::Ready, 7, true, &receipt).is_none());
}

#[test]
fn live_and_settled_delivery_have_distinct_status_and_next_step() {
    // Use production receipt transitions, not just labels constructed by the UI.
    let mut receipt = receipt(7, DeliveryReceipt::default());
    let not_sent = for_receipt(Phase::Ready, &receipt);
    receipt.delivery.waiting();
    let waiting = for_receipt(Phase::Delivering, &receipt);
    receipt.delivery.attempting();
    receipt.delivery.submitted(true);
    let readback = for_receipt(Phase::Delivering, &receipt);
    receipt.delivery.confirmed();
    let partial = for_receipt(Phase::Delivering, &receipt);
    receipt.delivery.finish();
    let confirmed = for_receipt(Phase::Ready, &receipt);
    receipt.delivery = DeliveryReceipt::default();
    receipt.delivery.submitted(false);
    receipt.method = Some("terminal".into());
    let submitted = for_receipt(Phase::Ready, &receipt);
    assert!(submitted.next.contains("再按需补写"));
    assert!(!submitted.next.contains("重复"));
    receipt.delivery.attempting();
    receipt.delivery.stop();
    let uncertain = for_receipt(Phase::Ready, &receipt);

    for (model, outcome, status, next, recoverable) in [
        (not_sent, Outcome::NotSent, "未写入", "先检查原输入框", true),
        (
            waiting,
            Outcome::WaitingForInput,
            "等待输入",
            "暂勿手动粘贴",
            false,
        ),
        (
            readback,
            Outcome::WaitingForReadback,
            "等待确认",
            "正在核对",
            false,
        ),
        (
            partial,
            Outcome::Partial,
            "已部分写入",
            "本次输入尚未结束",
            false,
        ),
        (
            submitted,
            Outcome::Uncertain,
            "已发送，写入未确认",
            "先检查",
            true,
        ),
        (
            uncertain,
            Outcome::Uncertain,
            "无法确认是否完整写入",
            "先检查",
            true,
        ),
        (
            confirmed,
            Outcome::Confirmed,
            "已写入",
            "无需再次粘贴",
            true,
        ),
    ] {
        assert_eq!(model.outcome, outcome);
        assert_eq!(model.status, status);
        assert!(model.next.contains(next), "{outcome:?}: {}", model.next);
        assert_eq!(model.allows_actions(7), recoverable);
    }
}

#[test]
fn permission_readonly_focus_become_specific_terminal_guidance() {
    for (stage, hint) in [
        ("accessibility", "辅助功能授权"),
        ("writable", "只读"),
        ("disabled", "只读"),
        ("application", "原输入框不可用"),
        ("focus", "原输入框不可用"),
        ("userInput", "检测到其他输入"),
    ] {
        let mut delivery = DeliveryReceipt::default();
        delivery.waiting();
        delivery.stop();
        let mut receipt = receipt(7, delivery);
        receipt.failure_stage = Some(stage.into());
        let model = for_receipt(Phase::Ready, &receipt);
        assert_eq!(model.outcome, Outcome::NotSent);
        assert!(model.reason.unwrap().contains(hint));
        assert!(model.next.contains("先检查原输入框"));
    }
}

#[test]
fn focus_loss_after_a_write_differs_from_a_prewrite_stop() {
    let mut delivery = DeliveryReceipt::default();
    delivery.attempting();
    delivery.submitted(true);
    delivery.confirmed();
    delivery.waiting();
    delivery.stop();
    let mut receipt = receipt(7, delivery);
    receipt.failure_stage = Some("focus".into());
    let model = for_receipt(Phase::Ready, &receipt);
    assert_eq!(model.outcome, Outcome::Partial);
    assert!(model.next.contains("先检查"));
    assert_eq!(model.reason, Some("原输入框不可用或已改变。"));
}

#[test]
fn stopped_segments_only_claim_partial_write_when_read_back() {
    for (confirmed, status) in [(0, "无法确认是否完整写入"), (1, "已部分写入")] {
        let mut delivery = DeliveryReceipt::default();
        delivery.submitted(confirmed != 0);
        if confirmed != 0 {
            delivery.confirmed();
        }
        delivery.waiting();
        delivery.stop();
        let mut receipt = receipt(7, delivery);
        receipt.failure_stage = Some("focus".into());
        let model = for_receipt(Phase::Ready, &receipt);
        assert_eq!(model.status, status);
        assert!(model.allows_actions(7));
    }
}

#[test]
fn ambiguous_write_with_zero_submissions_is_not_not_sent() {
    let mut delivery = DeliveryReceipt::default();
    delivery.attempting();
    delivery.stop();
    assert_eq!(delivery.submitted_operations, 0);
    let mut receipt = receipt(7, delivery);
    receipt.failure_stage = Some("write".into());
    let model = for_receipt(Phase::Ready, &receipt);
    assert_eq!(model.outcome, Outcome::Uncertain);
    assert!(model.next.contains("再按需补写"));
    assert_eq!(model.reason, Some("无法核对本次写入。"));
    receipt.failure_stage = Some("private unexpected diagnostic".into());
    assert_eq!(
        for_receipt(Phase::Ready, &receipt).reason,
        Some("本次自动输入已停止。")
    );
}

#[test]
fn confirmation_requires_readback_evidence_and_submission_survives_stop() {
    let mut receipt = receipt(
        7,
        DeliveryReceipt {
            state: DeliveryState::Confirmed,
            submitted_operations: 2,
            confirmed_operations: 1,
            stopped: false,
        },
    );
    let model = for_receipt(Phase::Ready, &receipt);
    assert_eq!(model.outcome, Outcome::Uncertain);
    assert!(model.next.contains("先检查"));

    receipt.delivery = DeliveryReceipt::default();
    receipt.delivery.submitted(false);
    receipt.delivery.stop();
    let model = for_receipt(Phase::Ready, &receipt);
    assert_eq!(model.outcome, Outcome::Uncertain);
    assert!(model.next.contains("先检查"));
}

#[test]
fn stale_earlier_writes_remain_context_not_current_success() {
    let mut delivery = DeliveryReceipt::default();
    delivery.submitted(true);
    delivery.confirmed();
    delivery.finish();
    let mut receipt = receipt(8, delivery);
    receipt.failure_stage = Some("focus".into());
    receipt.delivery.stop();
    assert_eq!(
        for_receipt(Phase::Ready, &receipt).outcome,
        Outcome::Uncertain
    );
    receipt.session = 7;
    let retry = for_receipt(Phase::Ready, &receipt);
    assert_eq!(retry.outcome, Outcome::NotSent);
    assert_eq!(retry.status, "本次重试未输入");
    assert!(retry.next.contains("先检查原输入框是否有上次的文字"));
    assert_eq!(retry.reason, None);

    let mut panel_only = self::receipt(9, DeliveryReceipt::default());
    panel_only.automatic = false;
    panel_only.block_reason = Some(DictationBlockReason::PanelOnly);
    let model = for_receipt(Phase::Ready, &panel_only);
    assert_eq!(model.outcome, Outcome::NotSent);
    assert!(model.reason.unwrap().contains("仅转写"));
}

#[test]
fn unsettled_and_stale_actions_never_claim_copy_and_each_result_allows_one_attempt() {
    let mut receipt = receipt(7, DeliveryReceipt::default());
    receipt.delivery.waiting();
    let waiting = for_receipt(Phase::Delivering, &receipt);
    receipt.delivery.attempting();
    receipt.delivery.stop();
    let result = for_receipt(Phase::Ready, &receipt);
    let copy = CopyOnce::default();
    assert!(!waiting.allows_actions(7));
    assert!(!result.allows_actions(6));
    assert!(!copy.claim(7, waiting));
    assert!(!copy.claim(6, result));
    assert!(!copy.attempted(7));

    assert!(result.allows_actions(7));
    // A successful claim consumes the attempt even if the clipboard write fails.
    assert!(copy.claim(7, result));
    assert!(!copy.claim(7, result));
    assert!(!copy.attempted(8));

    receipt.session = 8;
    receipt.generation = 8;
    let next = for_receipt(Phase::Ready, &receipt);
    assert!(!copy.claim(7, next));
    assert!(copy.claim(8, next));
    assert!(!copy.claim(7, result));
}
