//! Offscreen AppKit checks for current-result actions and their private clipboard.
use super::*;
use crate::{
    controller::recent_dictations::fixture::{SyntheticDictations, open_private_history},
    delivery::model::Failure,
};

pub(in crate::app) fn verify_writeback(
    d: &Delegate,
    receipt: &voiceport_control::GuiDictationReceipt,
    progress: Option<voiceport_control::trace::DeliveryProgress>,
    expected: &str,
    text: &str,
) {
    let panel = d.build_quick_panel();
    let mut result =
        Presentation::from_receipt(Phase::Ready, receipt.generation, true, receipt).unwrap();
    result.progress = progress;
    panel.present_recovery(d, Some(result), true, None);
    let visible = panel.recovery.visible.borrow();
    let card = visible.as_ref().unwrap();
    let detail = card.detail.stringValue().to_string();
    assert!(detail.contains(expected) && !detail.contains(text));
    assert!(
        card.next
            .stringValue()
            .to_string()
            .contains("先检查原输入框")
    );
    assert_eq!(card.copy.title().to_string(), "复制全文");
    assert!(card.copy.isEnabled() && !panel.popover.isShown());
    assert!(card.detail.frame().size.height >= label_height(&card.detail));
    assert!(card.detail.frame().max().y < card.next.frame().min().y);
}

pub(in crate::app) fn verify_supplement(d: &Delegate, page: &crate::app::dictation_page::Page) {
    use crate::app::{dictation_page, workbench};
    use crate::controller::recent_dictations::fixture::{StopAfterFirst, SyntheticTarget};
    let panel = d.ivars().quick_panel.get_or_init(|| d.build_quick_panel());
    let board = NSPasteboard::pasteboardWithUniqueName();
    assert_ne!(&*board.name(), unsafe { NSPasteboardNameGeneral });
    panel
        .recovery
        .fixture_pasteboard
        .set(board.clone())
        .unwrap();
    let read = || {
        board
            .stringForType(unsafe { NSPasteboardTypeString })
            .unwrap()
            .to_string()
    };
    let mut rig = SyntheticDictations::new();
    let (generation, field) = rig.begin_without_history(true);
    rig.delivery()
        .begin_fixture_keyboard(Box::new(StopAfterFirst(SyntheticTarget(field.clone()))))
        .unwrap();
    let prefix = format!("{}🙂", "甲".repeat(18));
    let tail = "  e\u{301}补写内容  ";
    let text = format!("{prefix}{tail}");
    rig.finish(generation, &text);
    assert!(rig.controller.supplement().is_none());
    assert_eq!(
        rig.controller
            .gui_dictation_receipt()
            .unwrap()
            .delivery
            .confirmed_operations,
        1
    );
    field.borrow_mut().failure = Some(Failure::FocusElementChanged);
    rig.poll();
    let c = &rig.controller;
    let split = c.supplement().unwrap();
    assert_eq!((split.confirmed, split.remaining), (prefix.as_str(), tail));
    let receipt = c.gui_dictation_receipt().unwrap();
    let result = dictation_page::ResultDetails {
        receipt: &receipt,
        progress: c.gui_delivery_progress(&receipt),
        diagnostics: None,
        source: None,
        target: None,
    };
    page.refresh(dictation_page::Snapshot {
        original: &text,
        ..workbench::snapshot(result, None)
    });
    page.update_supplement(Some(split));
    assert!(page.copy_remaining.isEnabled() && page.copy.isEnabled());
    assert_eq!(page.copy.title().to_string(), "复制全文");
    assert!(page.copy_remaining.frame().max().y <= page.copy.frame().min().y);
    assert!(
        page.result.enclosingScrollView().unwrap().frame().max().y
            < page.copy_remaining.frame().min().y
    );
    let initial = board.changeCount();
    page.copy_remaining(&page.copy_remaining, generation, c.supplement(), |body| {
        Delivery::copy_to_fixture_pasteboard(body, &board)
    });
    assert_eq!(read(), tail);
    assert_eq!(board.changeCount(), initial + 1);
    assert!(c.has_unretrieved_dictation_text());
    d.ivars().controller.replace(Some(rig.controller));
    d.with_controller(|c| super::super::fixture::render(panel, d, c));
    let (remaining, full) = {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert!(
            card.next
                .stringValue()
                .to_string()
                .contains("🙂」\n未提交「␣␣e\u{301}")
        );
        assert!(card.copy.frame().max().x < card.copy_remaining.frame().min().x);
        assert!(card.copy_remaining.frame().max().x < card.show.frame().min().x);
        assert!(card.copy_remaining.isEnabled() && card.copy.isEnabled());
        (card.copy_remaining.clone(), card.copy.clone())
    };
    unsafe { remaining.performClick(None) };
    assert_eq!(read(), tail);
    assert!(!remaining.isEnabled() && full.isEnabled());
    d.with_controller(|c| assert!(c.has_unretrieved_dictation_text()));
    unsafe { full.performClick(None) };
    assert_eq!(read(), text);
    assert_eq!(field.borrow().writes, 1);
    assert_eq!(field.borrow().snapshot.text, format!("A{prefix}B"));
    rig.controller = d.ivars().controller.take().unwrap();
    let (next, _) = rig.begin_without_history(false);
    rig.finish(next, &text);
    assert!(rig.controller.supplement().is_none());
    page.copy_remaining(
        &page.copy_remaining,
        next,
        rig.controller.supplement(),
        |_| panic!("stale copy"),
    );
    page.update_supplement(None);
    assert!(page.copy_remaining.isHidden());
    d.ivars().controller.replace(Some(rig.controller));
    d.with_controller(|c| super::super::fixture::render(panel, d, c));
    let count = board.changeCount();
    d.copy_quick_recovery(&remaining);
    assert_eq!(board.changeCount(), count);
    assert!(
        panel
            .recovery
            .visible
            .borrow()
            .as_ref()
            .unwrap()
            .copy_remaining
            .isHidden()
    );
    println!(
        "supplement: confirmed prefix, private copies, no history and next-round isolation passed"
    );
}

pub(super) fn check_layout(card: &Card, result: Presentation) {
    let short = card.view.frame().size.height;
    let guidance = card.next.frame();
    let copy = card.copy.frame();
    let show = card.show.frame();
    assert!(short <= 136., "short submitted card is {short} pt");
    assert!(!card.detail.isHidden() && card.detail.isAccessibilityElement());
    assert!(
        card.detail
            .stringValue()
            .to_string()
            .contains("已提交但无法确认 未知")
    );
    assert!(card.detail.frame().size.height >= label_height(&card.detail));
    assert!(card.detail.frame().max().y < guidance.min().y);
    assert!((0.0..=2.0).contains(&(card.detail.frame().min().y - copy.max().y)));
    assert!(copy.max().x < show.min().x && copy.size.height == 27. && show.size.height == 27.);
    assert!(card.copy.cell().unwrap().cellSize().width <= copy.size.width);
    assert!(card.show.cell().unwrap().cellSize().width <= show.size.width);
    assert_eq!(card.title.frame().max().y, card.delivery.frame().max().y);
    assert!(card.title.frame().max().x < card.delivery.frame().min().x);

    let mut terminal = result;
    terminal.progress = Some(voiceport_control::trace::DeliveryProgress {
        expected_utf16: Some(108),
        submitted_utf16: 20,
        observed_prefix_utf16: Some(10),
        ..Default::default()
    });
    terminal.history_status = Some("已保存到最近听写");
    terminal.reason = Some("原输入框不可用或已改变。");
    card.update(terminal, true, false, None);
    let detail = card.detail.stringValue().to_string();
    assert!(detail.contains("已确认 未知 · 已提交但无法确认 20 · 尚未提交 88（UTF-16 单元）"));
    assert!(detail.contains("已保存到最近听写") && detail.contains("原输入框不可用"));
    assert!(card.detail.frame().size.height >= label_height(&card.detail));
    assert!(card.detail.frame().max().y < card.next.frame().min().y);
    assert_eq!((card.copy.frame(), card.show.frame()), (copy, show));

    let mut long = result;
    long.writeback_recovery = false;
    long.status = "已经提交写入请求，正在等待可编辑应用提供本次输入操作的确认结果";
    long.next = "尚未确认收到。请先检查原输入框已有的内容。如果看到本轮听写文字，请勿再次粘贴。如果没有看到文字，可以先展开本次完整转写，再决定是否复制并粘贴。";
    long.reason = Some(
        "系统暂时无法读取原输入框里的文字。请切回原应用检查光标处的内容，同时保留编辑器内已有的修改。",
    );
    card.update(long, true, false, None);
    let taller = card.view.frame().size.height;
    assert!(taller > short);
    assert!(card.next.frame().size.height > guidance.size.height);
    assert!(card.delivery.frame().size.height > guidance.size.height);
    assert!(card.detail.frame().size.height > guidance.size.height);
    assert!(card.detail.isAccessibilityElement() && !card.detail.isHidden());
    assert_eq!(card.next.stringValue().to_string(), long.next);
    assert_eq!(card.detail.stringValue().to_string(), long.reason.unwrap());
    assert!(card.detail.frame().max().y < card.next.frame().min().y);
    assert!(card.next.frame().max().y < card.delivery.frame().min().y);
    assert_eq!((card.copy.frame(), card.show.frame()), (copy, show));
    card.update(result, true, false, None);
    assert_eq!(card.next.stringValue().to_string(), result.next);
    assert_eq!(card.view.frame().size.height, short);
    assert!(!card.detail.isHidden() && card.detail.isAccessibilityElement());
    assert!(
        card.detail
            .stringValue()
            .to_string()
            .contains("已提交但无法确认 未知")
    );
    assert!(card.detail.frame().size.height >= label_height(&card.detail));
    assert!(card.detail.frame().max().y < guidance.min().y);
    println!(
        "quick-panel result layout: full long labels grew from {short} to {taller} pt and returned to {short} pt; native action frames stayed separate"
    );
}

pub(in crate::app::quick_panel) fn copy_current_result(mtm: MainThreadMarker) {
    const FIRST: &str = "合成听写🙂\n第一轮\t正文";
    const SECOND: &str = "第二轮 · Synthetic dictation";

    let app = NSApplication::sharedApplication(mtm);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    assert!(!app.isActive());
    let d = Delegate::new(mtm);
    let panel = d.ivars().quick_panel.get_or_init(|| d.build_quick_panel());
    let board = NSPasteboard::pasteboardWithUniqueName();
    assert_ne!(&*board.name(), unsafe { NSPasteboardNameGeneral });
    panel
        .recovery
        .fixture_pasteboard
        .set(board.clone())
        .unwrap();
    let read = || board.stringForType(unsafe { NSPasteboardTypeString });
    let render = || d.with_controller(|c| super::super::fixture::render(panel, &d, c));
    let buttons = || {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        (card.show.clone(), card.copy.clone())
    };
    // Send even a disabled or detached button's callback to exercise the action guards.
    let send = |button: &NSButton| {
        assert!(unsafe {
            app.sendAction_to_from(
                button.action().unwrap(),
                Some(&*panel.recovery_actions),
                Some(button),
            )
        });
    };

    let mut rig = SyntheticDictations::new();
    let (first, target) = rig.begin(true, true);
    target.borrow_mut().confirm = false;
    rig.finish(first, FIRST);
    d.ivars().controller.replace(Some(rig.controller));
    render();
    let (show, copy) = buttons();
    assert!(!show.isEnabled() && !copy.isEnabled());
    let initial = board.changeCount();
    send(&copy);
    assert_eq!(board.changeCount(), initial);
    assert!(read().is_none());

    rig.controller = d.ivars().controller.take().unwrap();
    target.borrow_mut().failure = Some(Failure::FocusElementChanged);
    target.borrow_mut().confirm = true;
    rig.poll();
    d.ivars().controller.replace(Some(rig.controller));
    render();
    assert!(!copy.isHidden() && copy.isEnabled());
    assert!(!show.isHidden() && show.isEnabled());
    assert_eq!(copy.title().to_string(), "复制全文");
    let before_copy = panel
        .recovery
        .visible
        .borrow()
        .as_ref()
        .unwrap()
        .detail
        .stringValue()
        .to_string();
    assert!(before_copy.contains("UTF-16 单元") && !before_copy.contains(FIRST));
    assert_eq!(board.changeCount(), initial);
    // An ordinary AppKit button click runs copyQuickText: with the body collapsed.
    unsafe { copy.performClick(None) };
    assert_eq!(read().unwrap().to_string(), FIRST);
    {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert!(card.scroll.isHidden() && card.text.string().is_empty());
        assert!(
            card.detail
                .stringValue()
                .to_string()
                .contains("尚未保存到最近听写")
        );
        assert_eq!(card.detail.stringValue().to_string(), before_copy);
        assert_eq!(card.feedback.stringValue().to_string(), "文字已复制");
    }
    assert!(!copy.isEnabled());
    let copied = board.changeCount();
    send(&copy);
    unsafe { show.performClick(None) };
    {
        let visible = panel.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert!(!card.scroll.isHidden() && card.text.isSelectable());
        assert_eq!(card.text.string().to_string(), FIRST);
    }
    assert_eq!(board.changeCount(), copied);
    assert_eq!(target.borrow().writes, 1);

    panel.clear_recovery();
    render();
    let (reopened_show, reopened_copy) = buttons();
    assert!(reopened_show.isEnabled() && !reopened_copy.isEnabled());
    send(&reopened_copy);
    assert_eq!(board.changeCount(), copied);

    rig.controller = d.ivars().controller.take().unwrap();
    let (empty, _) = rig.begin(true, false);
    rig.finish(empty, " \t\n");
    d.ivars().controller.replace(Some(rig.controller));
    send(&reopened_copy);
    render();
    assert!(panel.fixture_recovery_is_empty());
    assert_eq!(panel.recovery_slot.frame().size.height, 0.);
    assert_eq!(board.changeCount(), copied);

    let profile = tempfile::tempdir().unwrap();
    let sources = profile.path().canonicalize().unwrap().join("sources.json");
    rig.controller = d.ivars().controller.take().unwrap();
    open_private_history(&mut rig.controller, &sources);
    rig.set_focus_safe(true);
    let (saved, receiver) = rig.begin(true, true);
    receiver.borrow_mut().failure = Some(Failure::FocusElementChanged);
    let full = "已留存的完整终稿🙂\n第二行";
    rig.finish(saved, full);
    d.ivars().controller.replace(Some(rig.controller));
    let detail = || {
        let visible = panel.recovery.visible.borrow();
        visible.as_ref().unwrap().detail.stringValue().to_string()
    };
    render();
    assert!(detail().contains("已保存到最近听写"));
    let mut peer = Controller::new();
    open_private_history(&mut peer, &sources);
    let row = peer.list_recent_dictations(1).pop().unwrap();
    assert_eq!(peer.read_recent_dictation(&row.id).as_deref(), Some(full));
    assert_eq!(peer.clear_recent_dictations().unwrap(), 1);
    render();
    let cleared_detail = detail();
    assert!(
        cleared_detail.contains("尚未保存到最近听写"),
        "after peer clear: {cleared_detail}"
    );
    let (_, cleared_copy) = buttons();
    assert_eq!(board.changeCount(), copied);
    unsafe { cleared_copy.performClick(None) };
    assert_eq!(read().unwrap().to_string(), full);
    let copied = board.changeCount();
    open_private_history(&mut peer, &sources);
    assert!(peer.list_recent_dictations(1).is_empty());

    rig.controller = d.ivars().controller.take().unwrap();
    let (second, _) = rig.begin(true, false);
    rig.finish(second, SECOND);
    d.ivars().controller.replace(Some(rig.controller));
    render();
    let (_, second_copy) = buttons();
    assert!(!detail().contains("UTF-16"));
    assert!(!second_copy.isHidden() && second_copy.isEnabled());
    send(&cleared_copy);
    assert_eq!(board.changeCount(), copied);
    unsafe { second_copy.performClick(None) };
    open_private_history(&mut peer, &sources);
    let entries = peer.list_recent_dictations(2);
    assert_eq!(entries.len(), 1);
    assert_ne!(entries[0].id, row.id);
    assert_eq!(
        peer.read_recent_dictation(&entries[0].id).as_deref(),
        Some(SECOND)
    );
    assert_eq!(read().unwrap().to_string(), SECOND);
    assert!(!second_copy.isEnabled());
    assert!(!panel.popover.isShown() && !app.isActive());
    board.clearContents();
    assert!(read().is_none());
    println!(
        "quick-panel fixture: waiting recovery and once-per-generation copy verified via AppKit buttons and a private pasteboard; both exact transcripts, independent reveal, empty result and stale senders"
    );
}
