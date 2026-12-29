//! Synthetic delivery receipts in the mounted AppKit result page.
use super::*;
use crate::app::dictation_page::{self, Activity, ResultDetails, Snapshot, TranscriptOrigin};
use objc2_foundation::{NSDictionary, NSRange};
use std::{io::Write, path::Path};
use voiceport_control::{
    DeliveryReceipt, DeliveryState, DictationBlockReason, GuiDictationReceipt, TranscriptionState,
};

const BODY: &str = "这是用于验证听写与投递反馈的合成正文。\n复制和编辑操作使用隔离的合成文字。";

pub(in crate::app) fn snapshot<'a>(
    current: ResultDetails<'a>,
    retained: Option<ResultDetails<'a>>,
) -> Snapshot<'a> {
    Snapshot {
        attempt: Some(current),
        retained,
        active_generation: current.receipt.generation,
        origin: Some(TranscriptOrigin {
            generation: retained.unwrap_or(current).receipt.generation,
            final_text: true,
            incomplete: false,
        }),
        original: BODY,
        raw_available: false,
        can_open_raw: false,
        shortcut: "⌃⌥空格 开始听写",
        activity: Activity {
            title: None,
            source_issue: None,
            recording: false,
            can_toggle: true,
            can_cancel: false,
            retry_kept: false,
            can_retry: retained.is_some(),
            can_discard: retained.is_some(),
            playing: false,
            playback_failed: false,
            can_transcribe_fragment: false,
        },
    }
}

pub(super) fn run(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let policy = app.activationPolicy();
    if policy != NSApplicationActivationPolicy::Prohibited {
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    }
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );
    assert!(!app.isActive() && app.keyWindow().is_none() && app.mainWindow().is_none());
    let owner = crate::app::Delegate::new(mtm);
    let window = owner.prepare_workbench(Some(Page::Result));
    let page = owner.ivars().dictation_result.get().unwrap();
    window.setContentSize(window.contentMinSize());
    let output = std::env::var_os("VOICEPORT_RESULT_SCREENSHOTS");
    if output.is_some() {
        let root = window.contentView().unwrap();
        let background = NSBox::initWithFrame(NSBox::alloc(mtm), root.bounds());
        background.setBoxType(NSBoxType::Custom);
        background.setTitlePosition(NSTitlePosition::NoTitle);
        background.setBorderWidth(0.);
        background.setFillColor(&NSColor::windowBackgroundColor());
        background.setAccessibilityElement(false);
        root.addSubview_positioned_relativeTo(&background, NSWindowOrderingMode::Below, None);
    }
    let aqua = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).unwrap();
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).unwrap();
    let receipt = |state, submitted, confirmed, stopped| GuiDictationReceipt {
        session: 10,
        generation: 10,
        automatic: state != DeliveryState::NotSent,
        transcription: TranscriptionState::Completed,
        delivery: DeliveryReceipt {
            state,
            submitted_operations: submitted,
            confirmed_operations: confirmed,
            stopped,
        },
        block_reason: (state == DeliveryState::NotSent).then_some(DictationBlockReason::PanelOnly),
        method: (state != DeliveryState::NotSent).then(|| "ax_selected_text".into()),
        failure_stage: stopped.then(|| "readback".into()),
    };
    let panel = receipt(DeliveryState::NotSent, 0, 0, false);
    let awaiting = receipt(DeliveryState::AwaitingConfirmation, 1, 0, false);
    let confirmed = receipt(DeliveryState::Confirmed, 1, 1, false);
    let partial = receipt(DeliveryState::PartiallySent, 2, 1, true);
    let uncertain = receipt(DeliveryState::Uncertain, 1, 0, true);
    let submitted = GuiDictationReceipt {
        method: Some("clipboard_final".into()),
        ..receipt(DeliveryState::Submitted, 1, 0, false)
    };
    let failed = GuiDictationReceipt {
        session: 11,
        generation: 11,
        transcription: TranscriptionState::Failed,
        block_reason: Some(DictationBlockReason::TranscriptionFailed),
        ..panel.clone()
    };
    let retry = GuiDictationReceipt {
        generation: 12,
        block_reason: Some(DictationBlockReason::RetryPanelOnly),
        ..confirmed.clone()
    };
    let attempt = |receipt| {
        let receipt: &GuiDictationReceipt = receipt;
        ResultDetails {
            receipt,
            progress: None,
            diagnostics: None,
            source: Some("合成本机来源 · 简体中文 · 在本机处理"),
            target: receipt.automatic.then_some("合成编辑器"),
        }
    };
    let latest = ResultDetails {
        receipt: &failed,
        source: Some("新合成本机来源 · 粤语 · 在本机处理"),
        target: None,
        ..attempt(&failed)
    };
    for (name, current, retained, appearance) in [
        ("panel", attempt(&panel), None, &aqua),
        ("awaiting", attempt(&awaiting), None, &aqua),
        ("confirmed", attempt(&confirmed), None, &aqua),
        ("partial", attempt(&partial), None, &dark),
        ("uncertain", attempt(&uncertain), None, &dark),
        ("submitted", attempt(&submitted), None, &aqua),
        ("retained", latest, Some(attempt(&confirmed)), &aqua),
    ] {
        window.setAppearance(Some(appearance));
        page.refresh(snapshot(current, retained));
        let (delivery, guidance) = match name {
            "panel" => ("仅在工作台显示", "可复制正文"),
            "awaiting" => ("等待原输入框读回", "等待本轮投递结算"),
            "confirmed" => ("已写入", "编辑临时副本"),
            "partial" => ("无法确认是否完整写入", "先检查原输入框"),
            "uncertain" => ("无法确认是否完整写入", "先检查原输入框"),
            "submitted" => ("无法确认是否完整写入", "先检查原输入框"),
            "retained" => ("未提交写入", "录音暂存 1 分钟"),
            _ => unreachable!(),
        };
        assert_eq!(
            page.delivery.stringValue().to_string(),
            format!("投递 · {delivery}")
        );
        assert!(page.guidance.stringValue().to_string().contains(guidance));
        assert!(
            page.source
                .stringValue()
                .to_string()
                .ends_with(current.source.unwrap())
        );
        assert_eq!(
            page.headline.stringValue().to_string(),
            if retained.is_some() {
                "本轮转写失败"
            } else {
                "本轮转写完成"
            }
        );
        assert_eq!(
            page.edit.isEnabled(),
            matches!(name, "panel" | "confirmed" | "retained")
        );
        assert_eq!(
            !page.retry.isHidden() && page.retry.isEnabled(),
            retained.is_some()
        );
        assert_eq!(
            page.discard_generation(&page.discard),
            retained.map(|_| current.receipt.generation)
        );
        assert!(page.discard_generation(&page.retry).is_none());
        if retained.is_some() {
            assert!(page.guidance.frame().max().x <= page.playback.frame().origin.x);
            assert!(page.playback.frame().max().x <= page.discard.frame().origin.x);
            assert!(page.discard.frame().max().x <= page.retry.frame().origin.x);
        }
        assert!(page.disclosure.isEnabled());
        assert!(page.copy.isEnabled());
        assert!(
            page.guidance
                .cell()
                .unwrap()
                .cellSizeForBounds(page.guidance.bounds())
                .height
                <= page.guidance.bounds().size.height
        );
        assert_eq!(page.result.string().to_string(), BODY);
        for button in [&page.copy, &page.disclosure] {
            assert_eq!(
                NSAccessibility::accessibilityLabel(&**button).as_deref(),
                Some(&*button.title())
            );
        }
        if name == "panel" {
            assert_eq!(page.copy.title().to_string(), "复制当前正文");
        }
        if retained.is_some() {
            assert_eq!(page.copy.title().to_string(), "复制上一轮正文");
            assert_eq!(page.retry.title().to_string(), "保留并重试…");
            assert_eq!(
                page.result_label.stringValue().to_string(),
                "上一轮正文 · 已写入"
            );
            assert!(
                page.previous_source
                    .stringValue()
                    .to_string()
                    .contains("简体中文")
            );
        }
        if let Some(output) = output.as_deref() {
            capture(window, &Path::new(output).join(format!("{name}.png")));
        }
        unsafe { page.disclosure.performClick(None) };
        page.refresh(snapshot(current, retained));
        assert!(page.disclosure.isAccessibilityExpanded());
        assert!(!page.diagnostic.isHiddenOrHasHiddenAncestor());
        let detail = page.diagnostic.string().to_string();
        assert!(detail.contains(&format!("投递回执：{delivery}")));
        assert!(detail.contains(&format!(
            "会话 {} · 尝试 {}",
            current.receipt.session, current.receipt.generation
        )));
        if retained.is_some() {
            let (older, newer) = detail.split_once("最近一次尝试").unwrap();
            assert!(older.contains("投递回执：已写入") && older.contains("会话 10 · 尝试 10"));
            assert!(newer.contains("本轮转写失败") && newer.contains("会话 11 · 尝试 11"));
        }
        if let Some(output) = output.as_deref() {
            capture(
                window,
                &Path::new(output).join(format!("{name}-details.png")),
            );
        }
        let views: [&NSView; 8] = [
            &page.source,
            &**page.headline,
            &**page.delivery,
            &**page.guidance,
            &***page.disclosure,
            &***page.copy,
            &*page.result.enclosingScrollView().unwrap(),
            &*page.diagnostic.enclosingScrollView().unwrap(),
        ];
        for view in views {
            let area = page.view();
            let frame = area.convertRect_fromView(view.bounds(), Some(view));
            let bounds = area.bounds();
            assert!(
                frame.origin.x >= bounds.origin.x
                    && frame.origin.y >= bounds.origin.y
                    && frame.max().x <= bounds.max().x
                    && frame.max().y <= bounds.max().y,
                "{name}: {frame:?} outside {bounds:?}"
            );
        }
        let diagnostic = &*page.diagnostic;
        let scroll = diagnostic.enclosingScrollView().unwrap();
        diagnostic.scrollRangeToVisible(NSRange::new(diagnostic.string().length() - 1, 1));
        assert!(
            scroll.documentVisibleRect().origin.y > 0.,
            "{name}: details did not scroll"
        );
        assert!(window.makeFirstResponder(Some(diagnostic)));
        unsafe { page.disclosure.performClick(None) };
        assert!(!page.disclosure.isAccessibilityExpanded());
        assert!(page.diagnostic.isHiddenOrHasHiddenAncestor());
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&****page.disclosure)
        );
    }

    let risky = GuiDictationReceipt {
        transcription: TranscriptionState::Failed,
        ..uncertain.clone()
    };
    let mut snapshot_with_risk = snapshot(attempt(&risky), Some(attempt(&confirmed)));
    page.refresh(snapshot_with_risk);
    assert!(page.retry.isHidden() && page.discard.isEnabled());
    assert!(page.playback.isHidden());
    assert!(
        page.guidance
            .stringValue()
            .to_string()
            .contains("先检查原输入框")
    );
    snapshot_with_risk.active_generation += 1;
    page.refresh(snapshot_with_risk);
    assert!(page.discard.isHidden() && page.discard_generation(&page.discard).is_none());

    check_copy_and_focus(
        window,
        page,
        snapshot(attempt(&confirmed), None),
        snapshot(latest, Some(attempt(&confirmed))),
    );
    check_activity_with_result(window, page, snapshot(attempt(&confirmed), None));
    page.refresh(snapshot(latest, Some(attempt(&uncertain))));
    assert!(!page.edit.isEnabled() && page.retry.isEnabled());
    assert!(
        page.previous_source
            .stringValue()
            .to_string()
            .starts_with("请先检查上一轮输入框")
    );
    page.refresh(Snapshot {
        raw_available: true,
        can_open_raw: true,
        ..snapshot(attempt(&confirmed), None)
    });
    assert!(page.raw_original.isEnabled() && !page.raw_original.isHidden());

    let rejected = GuiDictationReceipt {
        transcription: TranscriptionState::NotStarted,
        block_reason: Some(DictationBlockReason::StartRejected),
        ..failed.clone()
    };
    let previous = snapshot(attempt(&rejected), Some(attempt(&confirmed)));
    page.refresh(Snapshot {
        raw_available: true,
        ..previous
    });
    assert!(!page.raw_original.isHidden() && !page.raw_original.isEnabled());
    page.refresh(Snapshot {
        raw_available: true,
        can_open_raw: true,
        ..previous
    });
    assert!(page.raw_original.isEnabled() && !page.raw_original.isHidden());
    assert_eq!(
        page.copy(|_| true),
        Some((confirmed.generation, BODY.into()))
    );
    page.refresh(snapshot(attempt(&retry), None));
    assert!(page.raw_original.isHidden() && !page.raw_original.isEnabled());
    unsafe { page.disclosure.performClick(None) };
    page.refresh(snapshot(attempt(&retry), None));
    assert!(page.delivery.stringValue().to_string().contains("仅工作台"));
    assert!(
        page.diagnostic
            .string()
            .to_string()
            .contains("原尝试的投递回执：原输入框已确认")
    );
    window.close();
    if app.activationPolicy() != policy {
        app.setActivationPolicy(policy);
    }
    println!(
        "result_delivery_native: matched synthetic receipts at minimum size, app active={}, VoiceOver enabled={}",
        app.isActive(),
        NSWorkspace::sharedWorkspace().isVoiceOverEnabled()
    );
}

fn check_copy_and_focus(
    window: &NSWindow,
    page: &dictation_page::Page,
    current: Snapshot<'_>,
    latest_failed: Snapshot<'_>,
) {
    let root = window.contentView().unwrap();
    window.setContentSize(NSSize::new(WIDTH + 50., HEIGHT + 50.));
    page.refresh(current);
    unsafe { page.edit.performClick(None) };
    let draft = NSString::from_str("编辑后的合成副本🙂");
    let selection = NSRange::new(2, 3);
    page.result.setString(&draft);
    page.result.setSelectedRange(selection);
    window.setContentSize(window.contentMinSize());
    assert_eq!(root.bounds().size, window.contentMinSize());
    unsafe { page.disclosure.performClick(None) };
    page.refresh(latest_failed);
    assert!(page.result.isEditable());
    assert_eq!(NSTextInputClient::selectedRange(&*page.result), selection);
    assert_eq!(window.firstResponder().as_deref(), Some(&****page.result));
    assert_eq!(*page.result.string(), *draft);
    assert_eq!(page.copy.title().to_string(), "复制上一轮副本");
    let mut copies = Vec::new();
    page.copy(|text| {
        copies.push(text.to_owned());
        true
    });
    assert_eq!(copies, [draft.to_string()]);

    let navigation = NSApplication::sharedApplication(window.mtm()).isFullKeyboardAccessEnabled();
    let keys = page.key_views();
    for pair in keys.windows(2) {
        assert_eq!(unsafe { pair[0].nextKeyView() }.as_deref(), Some(pair[1]));
    }
    unsafe {
        let _: () = msg_send![&*page.result, insertTab: None::<&objc2::runtime::AnyObject>];
    }
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&****page.diagnostic)
    );
    window.selectPreviousKeyView(None);
    assert_eq!(window.firstResponder().as_deref(), Some(&****page.result));
    if navigation {
        assert!(window.makeFirstResponder(Some(&page.disclosure)));
        window.selectNextKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(&****page.retry));
        window.selectPreviousKeyView(None);
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&****page.disclosure)
        );
        assert!(window.makeFirstResponder(Some(&page.result)));
    }
    unsafe { page.disclosure.performClick(None) };
    assert_eq!(window.firstResponder().as_deref(), Some(&****page.result));
    assert_eq!(NSTextInputClient::selectedRange(&*page.result), selection);
    unsafe { page.edit.performClick(None) };
    assert!(!page.result.isEditable());
    assert_eq!(page.result.string().to_string(), BODY);
    println!(
        "result_delivery_native: copy callback, retained draft/selection/focus, forward/reverse local keys and window shrink (system keyboard navigation={navigation})"
    );
}

fn check_activity_with_result(window: &NSWindow, page: &dictation_page::Page, ready: Snapshot<'_>) {
    page.refresh(Snapshot { ..ready });
    unsafe { page.disclosure.performClick(None) };
    page.refresh(Snapshot { ..ready });
    unsafe { page.edit.performClick(None) };
    let draft = NSString::from_str("活动期间保留的合成副本");
    let selection = NSRange::new(1, 3);
    page.result.setString(&draft);
    page.result.setSelectedRange(selection);
    let receipt = page.diagnostic.string().to_string();
    assert!(receipt.contains("会话 10 · 尝试 10") && receipt.contains("合成编辑器"));
    let source = page.source.stringValue().to_string();
    let visible_notice = |title| {
        page.view()
            .subviews()
            .iter()
            .filter_map(|view| view.downcast::<NSTextField>().ok())
            .find(|label| {
                !label.isHiddenOrHasHiddenAncestor() && label.stringValue().to_string() == title
            })
    };

    for (generation, title) in [
        (ready.active_generation, "正在测试来源"),
        (
            ready.active_generation + 1,
            crate::status_overlay::WAITING_FOR_AUDIO_RELEASE,
        ),
    ] {
        page.refresh(Snapshot {
            active_generation: generation,
            activity: Activity {
                title: Some(title),
                can_toggle: false,
                ..ready.activity
            },
            ..ready
        });
        let notice = visible_notice(title).expect(title);
        assert!(notice.frame().max().x <= page.open_file.frame().origin.x);
        assert_eq!(page.headline.stringValue().to_string(), "本轮转写完成");
        assert_eq!(
            page.source.stringValue().to_string(),
            format!("最近一次听写 · {source}")
        );
        assert_eq!(page.delivery.stringValue().to_string(), "投递 · 已写入");
        assert_eq!(page.diagnostic.string().to_string(), receipt);
        assert!(page.edit.isEnabled() && page.copy.isEnabled() && page.retry.isHidden());
        assert_eq!(*page.result.string(), *draft);
        assert_eq!(NSTextInputClient::selectedRange(&*page.result), selection);
        assert_eq!(window.firstResponder().as_deref(), Some(&****page.result));

        page.refresh(Snapshot {
            active_generation: generation,
            ..ready
        });
        assert!(visible_notice(title).is_none());
        assert_eq!(page.source.stringValue().to_string(), source);
        assert_eq!(page.diagnostic.string().to_string(), receipt);
        assert_eq!(*page.result.string(), *draft);
        assert_eq!(NSTextInputClient::selectedRange(&*page.result), selection);
        assert_eq!(window.firstResponder().as_deref(), Some(&****page.result));
        println!(
            "result_delivery_native: {title} with receipt 10/10, active={generation}, cleared after activity"
        );
    }
    unsafe {
        page.disclosure.performClick(None);
        page.edit.performClick(None);
    }
}

fn capture(window: &NSWindow, output: &Path) {
    let app = NSApplication::sharedApplication(window.mtm());
    let assert_offscreen = || {
        assert_eq!(
            app.activationPolicy(),
            NSApplicationActivationPolicy::Prohibited
        );
        assert!(!app.isActive() && app.keyWindow().is_none());
        assert!(!window.isVisible() && !window.isKeyWindow());
    };
    assert_offscreen();
    let view = window.contentView().unwrap();
    let responder = window.firstResponder();
    let bounds = view.bounds();
    view.layoutSubtreeIfNeeded();
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    assert_offscreen();
    assert_eq!(window.firstResponder(), responder);
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .unwrap()
        .write_all(&png.to_vec())
        .unwrap();
}
