//! Drives the result recovery action through the real Delegate in an unshown workbench.
use super::*;
use crate::app::{
    Delegate,
    dictation_page::{Activity, ResultDetails, Snapshot, TranscriptOrigin},
};
use crate::controller::Controller;
use voiceport_control::{
    CaptureSignal, CaptureSummary, DeliveryReceipt, DeliveryState, DictationBlockReason,
    DictationTimings, GuiDictationDiagnostics, GuiDictationReceipt, TranscriptionState,
};

pub(super) fn run(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let previous_policy = app.activationPolicy();
    let offscreen_policy = NSApplicationActivationPolicy::Prohibited;
    if previous_policy != offscreen_policy {
        app.setActivationPolicy(offscreen_policy);
    }
    assert_eq!(app.activationPolicy(), offscreen_policy);
    assert!(!app.isActive() && app.keyWindow().is_none() && app.mainWindow().is_none());

    let owner = Delegate::new(mtm);
    let controller = Controller::new();
    let settings = (
        controller.source_id.clone(),
        controller.language.clone(),
        controller.microphone_uid.clone(),
    );
    *owner.ivars().controller.borrow_mut() = Some(controller);
    let window = owner.prepare_workbench(Some(Page::Result));
    window.setContentSize(window.contentMinSize());
    let shell = owner.ivars().workbench.get().unwrap();
    let page = owner.ivars().dictation_result.get().unwrap();
    let recovery = &*page.recovery;
    let recovery_view: &NSView = recovery;
    assert_eq!(page.view().window().as_deref(), Some(window));
    assert_eq!(shell.ivars().selected.get(), Some(Page::Result));
    assert_eq!(
        unsafe { recovery_view.previousKeyView() }.as_deref(),
        Some(&***page.open_file)
    );
    assert_eq!(
        unsafe { recovery_view.nextKeyView() }.as_deref(),
        Some(&***page.disclosure)
    );

    let failed = GuiDictationReceipt {
        session: 13,
        generation: 14,
        automatic: false,
        transcription: TranscriptionState::Failed,
        delivery: DeliveryReceipt::default(),
        block_reason: Some(DictationBlockReason::TranscriptionFailed),
        method: None,
        failure_stage: None,
    };
    let empty = GuiDictationReceipt {
        transcription: TranscriptionState::Empty,
        block_reason: Some(DictationBlockReason::EmptyTranscript),
        ..failed.clone()
    };
    let success = GuiDictationReceipt {
        transcription: TranscriptionState::Completed,
        block_reason: None,
        ..failed.clone()
    };
    let diagnostic = |signal| GuiDictationDiagnostics {
        session: 13,
        generation: 14,
        capture: Some(CaptureSummary {
            generation: 13, // Retry uses the sealed audio of the original attempt.
            signal,
            callbacks: Some(u64::from(signal != CaptureSignal::NoCallbacks)),
            observed_frames: Some(match signal {
                CaptureSignal::NoCallbacks | CaptureSignal::NoFrames => 0,
                _ => 128,
            }),
        }),
        timings: DictationTimings {
            capture_first_frame_ms: None,
            preparation_ms: None,
            transcription_ms: None,
            delivery_ms: None,
        },
    };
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
    let show = |receipt: &GuiDictationReceipt,
                diagnostics: Option<&GuiDictationDiagnostics>,
                generation,
                original: &str| {
        page.refresh(Snapshot {
            attempt: Some(ResultDetails {
                receipt,
                progress: None,
                diagnostics,
                source: Some("合成来源 · 简体中文 · 在本机处理"),
                target: None,
            }),
            retained: None,
            active_generation: generation,
            origin: (!original.is_empty()).then_some(TranscriptOrigin {
                generation: receipt.generation,
                final_text: receipt.transcription == TranscriptionState::Completed,
                incomplete: false,
            }),
            original,
            shortcut: "⌃⌥空格",
            raw_available: false,
            can_open_raw: false,
            activity,
        });
    };
    let no_callbacks = diagnostic(CaptureSignal::NoCallbacks);
    show(&failed, Some(&no_callbacks), 14, "");
    page.open_details();
    for (receipt, signal, observation, action) in [
        (
            &failed,
            CaptureSignal::NoCallbacks,
            "没有收到麦克风采样回调",
            "查看麦克风测试…",
        ),
        (
            &failed,
            CaptureSignal::NoFrames,
            "没有收到有效音频帧",
            "查看麦克风测试…",
        ),
        (
            &empty,
            CaptureSignal::DigitalSilence,
            "音频为数字静音",
            "查看麦克风测试…",
        ),
        (
            &empty,
            CaptureSignal::LowEnergy,
            "音频信号很弱",
            "查看麦克风测试…",
        ),
        (
            &empty,
            CaptureSignal::Signal,
            "但没有识别到文字",
            "检查来源和语言…",
        ),
        (
            &failed,
            CaptureSignal::Signal,
            "但转写失败",
            "检查来源和语言…",
        ),
    ] {
        let diagnostics = diagnostic(signal);
        show(receipt, Some(&diagnostics), 14, "");
        let guidance = page.guidance.stringValue().to_string();
        let detail = page.diagnostic.string().to_string();
        assert!(guidance.contains(observation), "{guidance}");
        assert!(
            detail.contains(&guidance) && detail.contains(action),
            "{detail}"
        );
        assert!(detail.contains("采集尝试 13"));
        assert!(!recovery.isHidden() && recovery.isEnabled());
        assert_eq!(recovery.title().to_string(), action);
        assert_eq!(
            NSAccessibility::accessibilityLabel(recovery)
                .unwrap()
                .to_string(),
            action
        );
    }

    let signal = diagnostic(CaptureSignal::Signal);
    let unknown = diagnostic(CaptureSignal::Unknown);
    let no_capture = GuiDictationDiagnostics {
        capture: None,
        ..signal
    };
    let other_session = GuiDictationDiagnostics {
        session: 99,
        ..signal
    };
    let other_attempt = GuiDictationDiagnostics {
        generation: 15,
        ..signal
    };
    for (data, generation) in [
        (None, 14),
        (Some(&unknown), 14),
        (Some(&no_capture), 14),
        (Some(&other_session), 14),
        (Some(&other_attempt), 14),
        (Some(&signal), 15),
    ] {
        show(&empty, data, generation, "");
        assert!(recovery.isHidden() && !recovery.isEnabled());
        assert_eq!(
            page.guidance.stringValue().to_string(),
            "展开投递详情可查看本轮采集状况。"
        );
        assert!(!page.diagnostic.string().to_string().contains("恢复提示"));
    }
    let partial = GuiDictationReceipt {
        delivery: DeliveryReceipt {
            state: DeliveryState::PartiallySent,
            submitted_operations: 2,
            confirmed_operations: 1,
            stopped: true,
        },
        ..failed.clone()
    };
    show(&partial, Some(&signal), 14, "合成预览");
    let guidance = page.guidance.stringValue().to_string();
    assert!(guidance.contains("转写失败") && guidance.contains("先检查原输入框"));

    // Direct first-responder assignment can succeed even when AppKit skips
    // buttons in the keyboard loop under the current macOS navigation setting.
    let keyboard_navigation = app.isFullKeyboardAccessEnabled();
    let recovery_responder: &NSResponder = recovery;
    let can_focus = window.makeFirstResponder(Some(recovery))
        && window.firstResponder().as_deref() == Some(recovery_responder);
    println!(
        "result_recovery_native: keyboard_navigation={keyboard_navigation} direct_focus={can_focus}"
    );
    if keyboard_navigation {
        assert!(can_focus);
        window.selectPreviousKeyView(None);
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&****page.open_file)
        );
        window.selectNextKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(recovery_responder));
    }
    show(
        &success,
        Some(&diagnostic(CaptureSignal::LowEnergy)),
        14,
        "成功的合成正文",
    );
    assert!(recovery.isHidden() && !recovery.isEnabled());
    assert_ne!(
        unsafe { page.open_file.nextValidKeyView() }.as_deref(),
        Some(recovery_view)
    );
    assert!(!page.diagnostic.string().to_string().contains("恢复提示"));
    assert!(page.copy.isEnabled() && page.edit.isEnabled());
    if can_focus {
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&****page.open_file)
        );
    }

    for (theme, receipt, data, destination) in unsafe {
        [
            (NSAppearanceNameAqua, &failed, &no_callbacks, Page::Device),
            (NSAppearanceNameDarkAqua, &empty, &signal, Page::Settings),
        ]
    } {
        let appearance = NSAppearance::appearanceNamed(theme).unwrap();
        window.setAppearance(Some(&appearance));
        show(receipt, Some(data), 14, "");
        assert_eq!(recovery.effectiveAppearance().name(), appearance.name());
        let bounds = page.view().bounds();
        let measured = page
            .guidance
            .cell()
            .unwrap()
            .cellSizeForBounds(page.guidance.bounds());
        assert!(measured.height <= page.guidance.bounds().size.height);
        assert!(recovery.intrinsicContentSize().width <= recovery.bounds().size.width);
        let content = window.contentView().unwrap();
        let visible = content.convertRect_fromView(bounds, Some(page.view()));
        let content_size = content.bounds().size;
        assert!(visible.origin.x >= 0. && visible.origin.y >= 0.);
        assert!(visible.max().x <= content_size.width && visible.max().y <= content_size.height);
        let responder = window.firstResponder();
        let bitmap = page
            .view()
            .bitmapImageRepForCachingDisplayInRect(bounds)
            .unwrap();
        page.view()
            .cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        let corner = bitmap.colorAtX_y(0, 0);
        assert!((0..bitmap.pixelsHigh()).step_by(8).any(|y| {
            (0..bitmap.pixelsWide())
                .step_by(8)
                .any(|x| bitmap.colorAtX_y(x, y) != corner)
        }));
        assert_eq!(window.firstResponder(), responder);
        unsafe { recovery.performClick(None) };
        assert_eq!(shell.ivars().selected.get(), Some(destination));
        assert!(page.view().isHidden());
        let sidebar: &NSResponder = shell.sidebar();
        assert_eq!(window.firstResponder().as_deref(), Some(sidebar));
        {
            let controller = owner.ivars().controller.borrow();
            let controller = controller.as_ref().unwrap();
            assert!(!controller.busy() && !controller.microphone_test_running());
            assert!(!controller.source_tests.busy());
            assert_eq!(controller.state.generation(), 0);
            assert_eq!(
                (
                    &controller.source_id,
                    &controller.language,
                    &controller.microphone_uid
                ),
                (&settings.0, &settings.1, &settings.2)
            );
        }
        assert_eq!(owner.prepare_workbench(Some(Page::Result)), window);
        assert!(!page.view().isHidden() && !recovery.isHidden());
        assert!(!window.isVisible() && !window.isKeyWindow() && !window.isMainWindow());
        assert_eq!(app.activationPolicy(), offscreen_policy);
        assert!(!app.isActive() && app.keyWindow().is_none() && app.mainWindow().is_none());
    }
    window.close();
    if previous_policy != offscreen_policy {
        app.setActivationPolicy(previous_policy);
    }
    println!(
        "result_recovery_native: mounted workbench, minimum-size Aqua and Dark Aqua bitmaps, matched/stale capture, AX labels, key links, focusable={can_focus}, and navigation without recording or settings changes passed offscreen"
    );
}
