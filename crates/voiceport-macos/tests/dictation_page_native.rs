//! Real AppKit views on the OS main thread; no window is ordered front, and copy
//! goes to a test-owned closure rather than any system pasteboard.
#[cfg(target_os = "macos")]
#[path = "../src/app/dictation_page.rs"]
mod dictation_page;
#[cfg(target_os = "macos")]
#[path = "../src/writeback.rs"]
mod writeback;

#[cfg(target_os = "macos")]
use objc2::{DefinedClass, MainThreadOnly};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSObject, NSObjectProtocol};

#[cfg(target_os = "macos")]
#[derive(Default)]
struct TestIvars {
    copies: std::rc::Rc<std::cell::RefCell<Vec<voiceport_control::trace::operations::CopyRoute>>>,
}

#[cfg(target_os = "macos")]
objc2::define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TestIvars]
    struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
);

#[cfg(target_os = "macos")]
impl Delegate {
    fn record_manual_copy(&self, route: voiceport_control::trace::operations::CopyRoute) {
        self.ivars().copies.borrow_mut().push(route);
    }
}

#[cfg(target_os = "macos")]
fn main() {
    use block2::RcBlock;
    use dictation_page::{Activity, Page, ResultDetails, Snapshot, TranscriptOrigin};
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send, rc::Retained, sel};
    use objc2_app_kit::*;
    use objc2_foundation::{NSPoint, NSRange, NSRect, NSSize, NSString};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use voiceport_control::{
        CaptureSignal, CaptureSummary, DeliveryReceipt, DeliveryState, DictationBlockReason,
        DictationTimings, GuiDictationDiagnostics, GuiDictationReceipt, TranscriptionState,
        trace::{DeliveryProgress, TraceId, operations::CopyRoute},
    };

    let mtm = MainThreadMarker::new().expect("fixture must run on the OS main thread");
    objc2::rc::autoreleasepool(|_| {
        let _application = NSApplication::sharedApplication(mtm);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0., 0.), NSSize::new(572., 408.)),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setAutorecalculatesKeyViewLoop(false);
        let view = window.contentView().unwrap();
        let copies = Rc::new(RefCell::new(Vec::<CopyRoute>::new()));
        let target: Retained<Delegate> = unsafe {
            msg_send![
                super(Delegate::alloc(mtm).set_ivars(TestIvars {
                    copies: copies.clone()
                })),
                init
            ]
        };
        let page = Page::build(mtm, &target, &view);
        assert!(std::ptr::eq(page.view(), &*view));
        let start = NSButton::initWithFrame(NSButton::alloc(mtm), NSRect::ZERO);
        view.addSubview(&start);
        let start: &NSView = &start;
        let keys = page.key_views();
        for (from, to) in std::iter::once(start)
            .chain(keys)
            .zip(keys.into_iter().chain(std::iter::once(start)))
        {
            unsafe { from.setNextKeyView(Some(to)) };
        }
        assert_eq!(
            keys[..13],
            [
                &***page.open_file,
                &***page.recovery,
                &***page.disclosure,
                &***page.retry,
                &***page.discard,
                &***page.playback,
                &***page.raw_original,
                &***page.edit,
                &***page.copy,
                &***page.copy_remaining,
                &***page.result,
                &***page.diagnostic,
                &***page.correction,
            ]
        );
        assert_eq!(
            page.disclosure.action(),
            Some(sel!(toggleDictationDiagnostics:))
        );
        assert_eq!(
            page.playback.action(),
            Some(sel!(toggleFailedRecordingPlayback:))
        );
        assert_eq!(page.discard.action(), Some(sel!(discardGuiRecording:)));
        assert_eq!(page.correction.action(), Some(sel!(correctDictationWord:)));
        assert_eq!(page.edit.action(), Some(sel!(editDictationCopy:)));
        assert_eq!(page.copy.action(), Some(sel!(copyDictationResult:)));

        let receipt = GuiDictationReceipt {
            session: 18,
            generation: 18,
            automatic: true,
            transcription: TranscriptionState::Completed,
            delivery: DeliveryReceipt {
                state: DeliveryState::Confirmed,
                submitted_operations: 1,
                confirmed_operations: 1,
                ..Default::default()
            },
            method: Some("accessibility".into()),
            failure_stage: None,
            block_reason: None,
        };
        let diagnostics = GuiDictationDiagnostics {
            session: 18,
            generation: 18,
            capture: Some(CaptureSummary {
                generation: 17,
                signal: CaptureSignal::Signal,
                callbacks: Some(2),
                observed_frames: Some(320),
            }),
            timings: DictationTimings {
                capture_first_frame_ms: Some(11),
                preparation_ms: None,
                transcription_ms: Some(50),
                delivery_ms: Some(90),
            },
        };
        let original = "隔离合成正文\nSynthetic original".repeat(90);
        let activity = Activity {
            title: None,
            source_issue: None,
            recording: false,
            can_toggle: true,
            can_cancel: false,
            retry_kept: false,
            can_retry: false,
            can_discard: false,
            playing: false,
            playback_failed: false,
            can_transcribe_fragment: false,
        };
        let attempt = ResultDetails {
            receipt: &receipt,
            progress: None,
            diagnostics: Some(&diagnostics),
            source: Some("合成来源 · 简体中文 · 在本机处理"),
            target: Some("原目标夹具"),
        };
        let result_id = TraceId::new_v4();
        let rejected_id = TraceId::new_v4();
        let trace_id = |generation| match generation {
            18 | 20 => Some(result_id),
            19 => Some(rejected_id),
            _ => None,
        };
        let refresh = |generation, final_text| {
            page.refresh_with_traces(
                Snapshot {
                    attempt: Some(attempt),
                    retained: None,
                    active_generation: 18,
                    origin: Some(TranscriptOrigin {
                        generation,
                        final_text,
                        incomplete: false,
                    }),
                    original: &original,
                    raw_available: true,
                    can_open_raw: true,
                    shortcut: "Fixture shortcut · 按住说话，松开转写",
                    activity,
                },
                false,
                trace_id,
            )
        };
        let partial = "甲🙂 乙";
        let split = writeback::Supplement::from_keyboard(
            partial,
            ring::digest::digest(&ring::digest::SHA256, partial.as_bytes()),
            DeliveryReceipt {
                state: DeliveryState::PartiallySent,
                submitted_operations: 1,
                confirmed_operations: 1,
                stopped: true,
            },
            voiceport_control::trace::DeliveryProgress {
                expected_utf16: Some(5),
                submitted_utf16: 3,
                confirmed_utf16: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        page.refresh(Snapshot {
            attempt: None,
            retained: None,
            active_generation: 18,
            origin: Some(TranscriptOrigin {
                generation: 18,
                final_text: true,
                incomplete: false,
            }),
            original: partial,
            raw_available: false,
            can_open_raw: true,
            shortcut: "",
            activity,
        });
        page.update_supplement(Some(split));
        assert_eq!(
            page.copy_remaining.action(),
            Some(sel!(copyDictationRemaining:))
        );
        page.copy_remaining(&page.copy_remaining, 18, Some(split), |text| {
            assert_eq!(text, " 乙");
            true
        });
        page.update_supplement(None);
        assert!(page.copy_remaining.isHidden());
        refresh(18, true);
        assert_eq!(page.result.string().to_string(), original);
        assert!(page.result.isSelectable() && !page.result.isEditable());
        assert!(!page.raw_original.isHidden() && page.raw_original.isEnabled());
        assert_eq!(page.copy.title().to_string(), "复制当前正文");
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "本轮转写正文（只读）"
        );
        page.refresh(Snapshot {
            attempt: Some(attempt),
            retained: None,
            active_generation: 18,
            origin: Some(TranscriptOrigin {
                generation: 18,
                final_text: true,
                incomplete: true,
            }),
            original: &original,
            raw_available: true,
            can_open_raw: true,
            shortcut: "Fixture shortcut",
            activity,
        });
        assert!(page.result.isSelectable() && !page.result.isEditable());
        assert!(page.raw_original.isHidden() && !page.edit.isEnabled() && page.copy.isEnabled());
        assert!(!page.correction.isEnabled());
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "不完整 · 片段正文（只读）"
        );
        refresh(18, true);
        let result_text =
            unsafe { &*(&*page.result as *const NSTextView as *const dictation_page::ResultText) };
        page.result.setSelectedRange(NSRange::new(0, 0));
        result_text.record_copy_if_selected();
        assert!(
            copies.borrow().is_empty(),
            "empty selection must not record"
        );
        page.result.setSelectedRange(NSRange::new(0, 3));
        assert_eq!(
            page.correction_range(18, &original),
            Some(NSRange::new(0, 3))
        );
        assert_eq!(page.correction_range(19, &original), None);
        // A settings dialog can disable its button during a refresh.
        page.correction.setEnabled(false);
        assert_eq!(
            page.correction_range(18, &original),
            Some(NSRange::new(0, 3))
        );
        refresh(18, true);
        assert_eq!(page.correction_range(18, "旧正文"), None);
        result_text.record_copy_if_selected();
        assert_eq!(*copies.borrow(), [CopyRoute::DictationPage]);
        refresh(18, true);
        assert_eq!(
            NSTextInputClient::selectedRange(&*page.result),
            NSRange::new(0, 3)
        );
        assert!(!page.disclosure.isAccessibilityExpanded());
        page.open_details();
        page.open_details();
        refresh(18, true);
        assert!(page.disclosure.isAccessibilityExpanded());
        assert_eq!(
            page.diagnostic.accessibilityLabel().unwrap().to_string(),
            "投递详情（只读）"
        );
        let detail = page.diagnostic.string().to_string();
        assert!(detail.contains("原位确认：已读回原输入框并确认全部写入"));
        assert!(detail.contains("原目标应用：原目标夹具"));
        assert!(detail.contains("来源设置：合成来源 · 简体中文 · 在本机处理"));
        assert!(detail.contains("采集尝试 17") && detail.contains("转写：50 ms"));
        let id = result_id.to_string();
        let offset = detail.find(&id).unwrap();
        assert!(page.diagnostic.isSelectable());
        let id_range = NSRange::new(detail[..offset].encode_utf16().count(), id.len());
        page.diagnostic.setSelectedRange(id_range);
        let diagnostic_text = unsafe {
            &*(&*page.diagnostic as *const NSTextView as *const dictation_page::ResultText)
        };
        diagnostic_text.record_copy_if_selected();
        assert_eq!(
            *copies.borrow(),
            [CopyRoute::DictationPage],
            "diagnostics has no copy route"
        );
        refresh(18, true);
        assert_eq!(
            NSTextInputClient::selectedRange(&*page.diagnostic),
            id_range
        );
        assert_eq!(
            page.diagnostic
                .string()
                .substringWithRange(id_range)
                .to_string(),
            id
        );
        page.toggle_edit();
        if page.result.isEditable() {
            assert_eq!(page.correction_range(18, &original), None);
        }
        refresh(18, true);
        assert!(page.result.isEditable());
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "编辑临时副本（可编辑）"
        );
        assert_eq!(
            NSAccessibility::accessibilityLabel(&*page.copy)
                .unwrap()
                .to_string(),
            "复制编辑副本"
        );
        page.result
            .setString(&NSString::from_str("Synthetic edited copy"));
        refresh(18, true);
        let focus_is = |target: &NSResponder| {
            window
                .firstResponder()
                .as_deref()
                .is_some_and(|r| std::ptr::eq(r, target))
        };
        assert!(window.makeFirstResponder(Some(&page.result)) && focus_is(&page.result));
        unsafe {
            let _: () = msg_send![&*page.result, insertTab: None::<&objc2::runtime::AnyObject>];
        }
        assert!(focus_is(&page.diagnostic));
        unsafe {
            let _: () =
                msg_send![&*page.diagnostic, insertBacktab: None::<&objc2::runtime::AnyObject>];
        }
        assert!(focus_is(&page.result));
        assert_eq!(page.result.string().to_string(), "Synthetic edited copy");
        page.copy(|copied| {
            assert_eq!(copied, "Synthetic edited copy");
            true
        });
        page.toggle_edit();
        refresh(18, true);
        page.copy(|copied| {
            assert_eq!(copied, original);
            true
        });
        page.toggle_edit();
        page.result
            .setString(&NSString::from_str("not the next experiment"));
        refresh(19, true); // same bytes, different attempt
        assert_eq!(page.result.string().to_string(), original);
        assert!(page.raw_original.isHidden() && !page.raw_original.isEnabled());
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "保留正文（只读）"
        );
        page.toggle_details();
        assert!(!page.disclosure.isAccessibilityExpanded());
        refresh(19, false);
        assert!(!page.edit.isEnabled() && !page.copy.isEnabled());
        page.copy(|_| panic!("preview must not enter final-copy action"));

        let failure = GuiDictationReceipt {
            transcription: TranscriptionState::Failed,
            block_reason: Some(DictationBlockReason::TranscriptionFailed),
            ..receipt.clone()
        };
        let preview = Snapshot {
            attempt: Some(ResultDetails {
                receipt: &failure,
                ..attempt
            }),
            retained: None,
            active_generation: failure.generation,
            origin: Some(TranscriptOrigin {
                generation: failure.generation,
                final_text: false,
                incomplete: false,
            }),
            original: &original,
            raw_available: false,
            can_open_raw: false,
            shortcut: "",
            activity,
        };
        page.refresh_with_traces(preview, true, trace_id);
        assert_eq!(page.preview_generation(), Some(failure.generation));
        assert!(page.copy.isEnabled() && !page.edit.isEnabled());
        assert_eq!(page.copy.title().to_string(), "复制失败预览");
        assert_eq!(
            NSAccessibility::accessibilityLabel(&*page.copy)
                .unwrap()
                .to_string(),
            "复制失败预览"
        );
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "失败预览（非最终文字）（只读）"
        );
        let copied = Cell::new(false);
        assert!(
            page.copy(|text| {
                assert_eq!(text, original);
                copied.set(true);
                true
            })
            .is_none()
        );
        assert!(copied.get());
        page.refresh_with_traces(preview, false, trace_id);
        assert!(!page.copy.isEnabled());
        page.copy(|_| panic!("stale preview"));

        let show = |attempt: Option<ResultDetails<'_>>,
                    retained: Option<ResultDetails<'_>>,
                    generation: Option<u64>,
                    text: &str| {
            page.refresh_with_traces(
                Snapshot {
                    attempt,
                    retained,
                    active_generation: attempt.map_or(0, |result| result.receipt.generation),
                    origin: generation.map(|generation| TranscriptOrigin {
                        generation,
                        final_text: true,
                        incomplete: false,
                    }),
                    original: text,
                    raw_available: false,
                    can_open_raw: false,
                    shortcut: "",
                    activity,
                },
                false,
                trace_id,
            );
        };
        show(Some(attempt), None, Some(18_u64), &original);
        page.toggle_details();
        show(Some(attempt), None, Some(18), &original);
        assert!(window.makeFirstResponder(Some(&page.result)));
        let selection = NSRange::new(1, 2);
        page.result.setSelectedRange(selection);
        page.toggle_details();
        assert!(
            focus_is(&page.result),
            "collapse preserves a focused transcript"
        );
        assert_eq!(NSTextInputClient::selectedRange(&*page.result), selection);
        page.toggle_details();
        assert!(window.makeFirstResponder(Some(&page.diagnostic)));
        page.toggle_details();
        assert!(focus_is(&page.disclosure), "hidden details release focus");
        page.toggle_details();

        for (state, submitted, confirmed, detail) in [
            (DeliveryState::Submitted, 2, 0, "无法确认是否完整写入"),
            (DeliveryState::Uncertain, 2, 0, "无法确认是否完整写入"),
            (DeliveryState::PartiallySent, 2, 1, "无法确认是否完整写入"),
            (DeliveryState::PartiallySent, 1, 1, "已部分写入"),
        ] {
            let indeterminate = GuiDictationReceipt {
                delivery: DeliveryReceipt {
                    state,
                    submitted_operations: submitted,
                    confirmed_operations: confirmed,
                    stopped: state != DeliveryState::Submitted,
                },
                failure_stage: (state != DeliveryState::Submitted).then(|| "focus".to_owned()),
                ..receipt.clone()
            };
            let shown = ResultDetails {
                receipt: &indeterminate,
                ..attempt
            };
            show(Some(shown), None, Some(18), &original);
            assert!(!page.edit.isEnabled() && page.copy.isEnabled());
            let details = page.diagnostic.string().to_string();
            assert!(
                details.contains(detail),
                "{state:?} {confirmed}/{submitted}: {details}"
            );
            assert_eq!(page.copy.title().to_string(), "复制全文");
            assert!(details.contains("原目标应用：原目标夹具"));
            assert!(!details.contains("确认全部写入"));
            if confirmed > 0 {
                assert!(details.contains("整轮未确认"));
            }
            assert!(
                page.guidance
                    .stringValue()
                    .to_string()
                    .contains("已确认 未知 · 已提交但无法确认 未知 · 尚未提交 未知")
            );
            page.copy(|copied| {
                assert_eq!(copied, original);
                true
            });
        }

        let mixed = format!("{}🙂{}", "中".repeat(18), "文".repeat(88));
        assert_eq!(mixed.encode_utf16().count(), 108);
        for (state, method, submitted, confirmed, expected, counts) in [
            (
                DeliveryState::PartiallySent,
                "keyboard_final",
                20,
                Some(20),
                Some(108),
                "20 · 已提交但无法确认 0 · 尚未提交 88",
            ),
            (
                DeliveryState::Uncertain,
                "keyboard_final",
                40,
                Some(20),
                Some(108),
                "20 · 已提交但无法确认 20 · 尚未提交 68",
            ),
            (
                DeliveryState::PartiallySent,
                "terminal",
                20,
                None,
                Some(108),
                "未知 · 已提交但无法确认 20 · 尚未提交 88",
            ),
            (
                DeliveryState::NotSent,
                "keyboard_final",
                0,
                Some(0),
                Some(108),
                "0 · 已提交但无法确认 0 · 尚未提交 108",
            ),
            (
                DeliveryState::PartiallySent,
                "terminal",
                20,
                None,
                None,
                "未知 · 已提交但无法确认 20 · 尚未提交 未知",
            ),
            (
                DeliveryState::Uncertain,
                "keyboard_final",
                20,
                Some(20),
                Some(108),
                "20 · 已提交但无法确认 未知 · 尚未提交 未知",
            ),
            (
                DeliveryState::Uncertain,
                "terminal",
                20,
                None,
                Some(108),
                "未知 · 已提交但无法确认 未知（至少 20） · 尚未提交 未知",
            ),
            (
                DeliveryState::Uncertain,
                "keyboard_final",
                20,
                Some(0),
                Some(108),
                "0 · 已提交但无法确认 20 · 尚未提交 88",
            ),
            (
                DeliveryState::Uncertain,
                "keyboard_final",
                0,
                Some(0),
                Some(108),
                "0 · 已提交但无法确认 未知 · 尚未提交 未知",
            ),
        ] {
            let stopped = GuiDictationReceipt {
                delivery: DeliveryReceipt {
                    state,
                    submitted_operations: submitted / 20,
                    confirmed_operations: confirmed.unwrap_or(0) / 20,
                    stopped: true,
                },
                method: Some(method.into()),
                failure_stage: Some("focus".into()),
                ..receipt.clone()
            };
            let shown = ResultDetails {
                receipt: &stopped,
                progress: Some(DeliveryProgress {
                    expected_utf16: expected,
                    submitted_utf16: submitted,
                    confirmed_utf16: confirmed,
                    ..Default::default()
                }),
                ..attempt
            };
            show(Some(shown), None, Some(18), &mixed);
            let guidance = page.guidance.stringValue().to_string();
            assert!(
                guidance.contains(&format!("已确认 {counts}（UTF-16 单元）")),
                "{guidance}"
            );
            assert!(guidance.contains("先检查原输入框") && !guidance.contains(&mixed));
            assert!(
                page.guidance
                    .cell()
                    .unwrap()
                    .cellSizeForBounds(page.guidance.bounds())
                    .height
                    <= page.guidance.bounds().size.height
            );
            assert!(page.guidance.frame().origin.y >= page.copy.frame().max().y);
            assert!(page.guidance.frame().max().y <= page.disclosure.frame().origin.y);
            assert_eq!(page.copy.title().to_string(), "复制全文");
            assert_eq!(page.copy(|text| text == mixed), Some((18, mixed.clone())));
            show(Some(shown), None, Some(18), &mixed);
            assert_eq!(page.guidance.stringValue().to_string(), guidance);
        }
        show(Some(attempt), None, Some(18), &original);
        assert!(!page.guidance.stringValue().to_string().contains("UTF-16"));
        assert_eq!(page.copy.title().to_string(), "复制当前正文");

        let rejected = GuiDictationReceipt {
            generation: 19,
            session: 19,
            transcription: TranscriptionState::NotStarted,
            delivery: DeliveryReceipt::default(),
            block_reason: Some(DictationBlockReason::StartRejected),
            method: None,
            ..receipt.clone()
        };
        let latest = ResultDetails {
            receipt: &rejected,
            progress: None,
            diagnostics: None,
            source: Some("新来源夹具"),
            target: Some("切换后的应用夹具"),
        };
        show(Some(latest), Some(attempt), Some(18), &original);
        assert_eq!(
            page.result.accessibilityLabel().unwrap().to_string(),
            "上一轮正文（只读）"
        );
        let detail = page.diagnostic.string().to_string();
        let (previous, latest) = detail
            .split_once("\n\n最近一次尝试 · 本轮未开始\n")
            .unwrap();
        assert!(previous.contains("原目标应用：原目标夹具"));
        assert!(previous.contains("来源设置：合成来源"));
        assert!(!previous.contains("切换后的应用夹具") && !previous.contains("新来源夹具"));
        assert!(latest.contains("原目标应用：切换后的应用夹具"));
        assert!(latest.contains("来源设置：新来源夹具"));
        assert!(!latest.contains("原目标夹具") && !latest.contains("来源设置：合成来源"));
        assert!(previous.contains(&result_id.to_string()));
        assert!(!previous.contains(&rejected_id.to_string()));
        assert!(latest.contains(&rejected_id.to_string()));
        assert!(!latest.contains(&result_id.to_string()));
        page.copy(|copied| {
            assert_eq!(copied, original);
            true
        });
        let retry = GuiDictationReceipt {
            generation: 20,
            block_reason: Some(DictationBlockReason::RetryPanelOnly),
            ..receipt.clone()
        };
        show(
            Some(ResultDetails {
                receipt: &retry,
                ..attempt
            }),
            None,
            Some(20),
            "重试正文",
        );
        let retry_detail = page.diagnostic.string().to_string();
        assert!(retry_detail.contains("原尝试的投递回执"));
        assert!(retry_detail.contains("读回记录属于原尝试"));
        assert!(
            !retry_detail.contains("转写：50 ms"),
            "wrong-generation diagnostics were injected"
        );
        let comparison = Snapshot {
            attempt: Some(ResultDetails {
                receipt: &retry,
                ..attempt
            }),
            retained: None,
            active_generation: 20,
            origin: Some(TranscriptOrigin {
                generation: 20,
                final_text: true,
                incomplete: false,
            }),
            original: "甲👩🏽‍💻乙",
            raw_available: false,
            can_open_raw: true,
            shortcut: "",
            activity: Activity {
                can_discard: true,
                ..activity
            },
        };
        page.refresh_with_comparison(
            comparison,
            false,
            trace_id,
            Some(dictation_page::ComparisonAction::ChooseSecond),
        );
        assert_eq!(page.retry.title().to_string(), "选第二个模型…");
        assert_eq!(page.retry_generation(&page.retry), Some(20));
        assert_eq!(page.discard_generation(&page.discard), Some(20));
        assert!(page.playback.isHidden());
        page.refresh_with_comparison(
            comparison,
            false,
            trace_id,
            Some(dictation_page::ComparisonAction::Show),
        );
        assert_eq!(page.retry.title().to_string(), "对照两稿…");
        assert!(page.discard.isHidden());
        let text = NSTextView::initWithFrame(NSTextView::alloc(mtm), NSRect::ZERO);
        text.setString(&NSString::from_str(comparison.original));
        dictation_page::highlight_changes(&text, std::slice::from_ref(&(1..8)));
        let storage = unsafe { text.textStorage() }.unwrap();
        for index in 0..9 {
            let highlighted = unsafe {
                storage.attribute_atIndex_effectiveRange(
                    NSBackgroundColorAttributeName,
                    index,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(highlighted.is_some(), (1..8).contains(&index));
        }
        assert_eq!(text.string().to_string(), comparison.original);
        page.refresh(comparison);
        assert!(page.retry.isHidden());
        let failed = GuiDictationReceipt {
            transcription: TranscriptionState::Failed,
            block_reason: Some(DictationBlockReason::TranscriptionFailed),
            ..receipt.clone()
        };
        let failed_page = Snapshot {
            attempt: Some(ResultDetails {
                receipt: &failed,
                ..attempt
            }),
            retained: None,
            active_generation: 18,
            origin: None,
            original: "",
            raw_available: false,
            can_open_raw: false,
            shortcut: "",
            activity: Activity {
                can_discard: true,
                retry_kept: false,
                can_retry: true,
                ..activity
            },
        };
        page.refresh(failed_page);
        assert!(page.retry_generation(&page.retry).is_none());
        let no_writes = GuiDictationReceipt {
            delivery: DeliveryReceipt::default(),
            ..failed.clone()
        };
        let retryable = Snapshot {
            attempt: Some(ResultDetails {
                receipt: &no_writes,
                ..attempt
            }),
            ..failed_page
        };
        page.refresh(retryable);
        assert_eq!(page.retry_generation(&page.retry), Some(18));
        assert_eq!(page.retry.title().to_string(), "保留并重试…");
        assert!(page.retry_generation(&page.playback).is_none());
        page.refresh(Snapshot {
            activity: Activity {
                retry_kept: true,
                ..retryable.activity
            },
            ..retryable
        });
        assert_eq!(page.retry.title().to_string(), "选模型重试…");
        page.refresh(Snapshot {
            origin: Some(TranscriptOrigin {
                generation: 18,
                final_text: false,
                incomplete: false,
            }),
            original: "preview",
            ..retryable
        });
        assert!(page.retry_generation(&page.retry).is_none());
        page.refresh(failed_page);
        assert_eq!(page.discard_generation(&page.discard), Some(18));
        assert!(page.discard_generation(&page.retry).is_none());
        assert_eq!(page.playback_generation(&page.playback), Some(18));
        assert!(page.playback_generation(&page.retry).is_none());
        assert!(page.guidance.frame().max().x <= page.playback.frame().origin.x);
        assert!(page.playback.frame().max().x <= page.discard.frame().origin.x);
        page.refresh(Snapshot {
            activity: Activity {
                playing: true,
                ..failed_page.activity
            },
            ..failed_page
        });
        assert_eq!(page.playback.title().to_string(), "停止回听");
        page.refresh(Snapshot {
            activity: Activity {
                playback_failed: true,
                ..failed_page.activity
            },
            ..failed_page
        });
        assert_eq!(page.playback.title().to_string(), "回听录音");
        assert!(page.guidance.stringValue().to_string().contains("无法回听"));
        page.refresh(Snapshot {
            active_generation: 19,
            ..failed_page
        });
        assert!(page.discard_generation(&page.discard).is_none());
        assert!(page.playback_generation(&page.playback).is_none());
        page.show_feedback("已取消重试，但无法确认录音已清除。");
        assert!(view.subviews().iter().any(|child| {
            child.downcast_ref::<NSTextField>().is_some_and(|label| {
                label
                    .stringValue()
                    .to_string()
                    .contains("无法确认录音已清除")
            })
        }));
        show(None, None, None, "");
        assert!(!page.copy.isEnabled() && !page.edit.isEnabled());
        assert!(!page.disclosure.isAccessibilityExpanded() && !page.disclosure.isEnabled());
        page.copy(|_| panic!("empty result must not enter final-copy action"));

        let srgb = NSColorSpace::sRGBColorSpace();
        let linear = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        for name in unsafe {
            [
                NSAppearanceNameAqua,
                NSAppearanceNameDarkAqua,
                NSAppearanceNameAccessibilityHighContrastAqua,
                NSAppearanceNameAccessibilityHighContrastDarkAqua,
            ]
        } {
            let appearance = NSAppearance::appearanceNamed(name).unwrap();
            view.setAppearance(Some(&appearance));
            let ratio = Cell::new(0.);
            let calc = RcBlock::new(|| {
                let luminance = |color: &NSColor| {
                    let color = color.colorUsingColorSpace(&srgb).unwrap();
                    0.2126 * linear(color.redComponent())
                        + 0.7152 * linear(color.greenComponent())
                        + 0.0722 * linear(color.blueComponent())
                };
                let foreground = luminance(&page.result.textColor().unwrap());
                let background = luminance(&page.result.backgroundColor());
                ratio
                    .set((foreground.max(background) + 0.05) / (foreground.min(background) + 0.05));
            });
            appearance.performAsCurrentDrawingAppearance(&calc);
            assert!(ratio.get() >= 4.5, "{name}: {}", ratio.get());
            println!("{name}: text contrast {:.2}:1", ratio.get());
        }
        assert!(!window.isVisible());
        println!(
            "dictation_page_native: key loop, native Tab/Backtab dispatch, AX state/names, selection, draft, simulated copy and receipt display passed; hidden window"
        );
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("dictation_page_native: macOS-only native regression; not exercised on this platform");
}
