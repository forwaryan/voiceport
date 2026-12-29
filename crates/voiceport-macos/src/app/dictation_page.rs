//! Full dictation page. The editable AppKit buffer is a view-local copy, never a delivery input.
use super::Delegate;
use objc2::{
    DefinedClass, MainThreadOnly, Message, define_class, msg_send,
    rc::{Retained, Weak},
    runtime::{AnyObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use voiceport_control::{
    CaptureSignal, DeliveryState, DictationBlockReason as Reason, GuiDictationDiagnostics,
    GuiDictationReceipt, TranscriptionState,
    trace::{DeliveryProgress, TraceId, operations::CopyRoute},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptOrigin {
    pub(crate) generation: u64,
    pub(crate) final_text: bool,
    pub(crate) incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ComparisonAction {
    ChooseSecond,
    Show,
}

#[derive(Clone, Copy)]
pub(super) struct Activity<'a> {
    pub(super) title: Option<&'a str>,
    pub(super) source_issue: Option<(&'static str, &'a str)>,
    pub(super) recording: bool,
    pub(super) can_toggle: bool,
    pub(super) can_cancel: bool,
    pub(super) can_retry: bool,
    pub(super) retry_kept: bool,
    pub(super) can_discard: bool,
    pub(super) playing: bool,
    pub(super) playback_failed: bool,
    pub(super) can_transcribe_fragment: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ResultDetails<'a> {
    pub(super) receipt: &'a GuiDictationReceipt,
    pub(super) progress: Option<DeliveryProgress>,
    pub(super) diagnostics: Option<&'a GuiDictationDiagnostics>,
    pub(super) source: Option<&'a str>,
    pub(super) target: Option<&'a str>,
}

impl<'a> ResultDetails<'a> {
    fn source_description(self) -> &'a str {
        self.source.unwrap_or("无本轮来源记录")
    }

    fn matching_diagnostics(&self) -> Option<&GuiDictationDiagnostics> {
        self.diagnostics.filter(|d| {
            (d.session, d.generation) == (self.receipt.session, self.receipt.generation)
        })
    }
}

#[derive(Clone, Copy)]
struct Recovery {
    observation: &'static str,
    destination: RecoveryDestination,
}

#[derive(Clone, Copy)]
enum RecoveryDestination {
    Microphone,
    Recognition,
}

impl Recovery {
    fn from_result(result: ResultDetails<'_>) -> Option<Self> {
        let failure = match result.receipt.transcription {
            TranscriptionState::Failed => "本轮采集到音频信号，但转写失败。",
            TranscriptionState::Empty => "本轮采集到音频信号，但没有识别到文字。",
            _ => return None,
        };
        let signal = result.matching_diagnostics()?.capture?.signal;
        let observation = match signal {
            CaptureSignal::NoCallbacks => "本轮没有收到麦克风采样回调。",
            CaptureSignal::NoFrames => "本轮没有收到有效音频帧。",
            CaptureSignal::DigitalSilence => "本轮采集到的音频为数字静音。",
            CaptureSignal::LowEnergy => "本轮采集到的音频信号很弱。",
            CaptureSignal::Signal if result.receipt.block_reason == Some(Reason::CaptureFailed) => {
                return None;
            }
            CaptureSignal::Signal => failure,
            CaptureSignal::Unknown => return None,
        };
        let destination = if signal == CaptureSignal::Signal {
            RecoveryDestination::Recognition
        } else {
            RecoveryDestination::Microphone
        };
        Some(Self {
            observation,
            destination,
        })
    }

    fn button(self) -> (&'static str, Sel) {
        match self.destination {
            RecoveryDestination::Microphone => ("查看麦克风测试…", sel!(microphoneSettings:)),
            RecoveryDestination::Recognition => ("检查来源和语言…", sel!(showPreferences:)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot<'a> {
    pub(super) attempt: Option<ResultDetails<'a>>,
    pub(super) retained: Option<ResultDetails<'a>>,
    pub(super) active_generation: u64,
    pub(super) origin: Option<TranscriptOrigin>,
    pub(super) original: &'a str,
    pub(super) raw_available: bool,
    pub(super) can_open_raw: bool,
    pub(super) shortcut: &'a str,
    pub(super) activity: Activity<'a>,
}

fn transcription_text(receipt: &GuiDictationReceipt) -> &'static str {
    use TranscriptionState::*;
    match receipt.transcription {
        NotStarted => "本轮未开始",
        Pending => "本轮进行中",
        Empty => "本轮没有识别到文字",
        Failed => "本轮转写失败",
        Cancelled => "本轮已取消",
        Completed if receipt.block_reason == Some(Reason::RetryPanelOnly) => "重试转写完成",
        Completed if receipt.block_reason == Some(Reason::InterruptedPanelOnly) => {
            "不完整 · 录音片段转写完成"
        }
        Completed => "本轮转写完成",
    }
}

fn delivery_text(receipt: &GuiDictationReceipt) -> &'static str {
    use crate::writeback::WritebackOutcome;
    if !waiting_for_delivery(receipt)
        && let Some(outcome) = WritebackOutcome::for_gui(receipt)
    {
        return outcome.title();
    }
    match receipt.delivery.state {
        DeliveryState::NotSent if receipt.block_reason == Some(Reason::PanelOnly) => {
            "仅在工作台显示"
        }
        DeliveryState::NotSent => "未提交写入",
        DeliveryState::Waiting => "等待写入",
        DeliveryState::AwaitingConfirmation => "等待原输入框读回",
        DeliveryState::PartiallySent if waiting_for_delivery(receipt) => "等待其余写入",
        DeliveryState::PartiallySent => "已执行部分写入",
        DeliveryState::Confirmed if confirmed_in_place(receipt) => "原输入框已确认",
        DeliveryState::Confirmed => "保留原输入框的读回记录",
        DeliveryState::Submitted => "已提交，接收未验证",
        DeliveryState::Uncertain => "投递结果不明",
    }
}

fn delivery_summary(receipt: &GuiDictationReceipt) -> &'static str {
    match receipt.block_reason {
        Some(Reason::RetryPanelOnly | Reason::InterruptedPanelOnly) => "仅工作台（保留原投递回执）",
        _ => delivery_text(receipt),
    }
}

fn confirmed_in_place(receipt: &GuiDictationReceipt) -> bool {
    let delivery = receipt.delivery;
    delivery.state == DeliveryState::Confirmed
        && delivery.submitted_operations > 0
        && delivery.confirmed_operations == delivery.submitted_operations
        && !delivery.stopped
        && receipt.failure_stage.is_none()
}

fn waiting_for_delivery(receipt: &GuiDictationReceipt) -> bool {
    !receipt.delivery.stopped
        && receipt.failure_stage.is_none()
        && matches!(
            receipt.delivery.state,
            DeliveryState::Waiting
                | DeliveryState::AwaitingConfirmation
                | DeliveryState::PartiallySent
        )
}

pub(super) fn retry_allowed(receipt: &GuiDictationReceipt) -> bool {
    !needs_inspection(receipt) && !waiting_for_delivery(receipt)
}

fn needs_inspection(receipt: &GuiDictationReceipt) -> bool {
    let delivery = receipt.delivery;
    matches!(
        delivery.state,
        DeliveryState::Uncertain | DeliveryState::Submitted | DeliveryState::PartiallySent
    ) || (delivery.state == DeliveryState::Confirmed && !confirmed_in_place(receipt))
        || (delivery.stopped && delivery.submitted_operations > 0)
}

impl<'a> Snapshot<'a> {
    fn text_details(&self) -> Option<ResultDetails<'a>> {
        let origin = self.origin?;
        self.attempt
            .into_iter()
            .chain(self.retained)
            .find(|details| details.receipt.generation == origin.generation)
    }
}

fn reason_text(reason: Reason) -> &'static str {
    match reason {
        Reason::PanelOnly => "此轮只在面板显示。",
        Reason::RetryPanelOnly => "重试只转写，不自动向原输入框重投。",
        Reason::InterruptedPanelOnly => "录音片段仅供查看或复制。",
        Reason::StartRejected => "未能开始；请检查当前任务和所选来源。",
        Reason::SourceUnavailable => "请在设置中检查转写来源。",
        Reason::UnsupportedLanguage => "所选来源不支持当前语言；请检查语言设置。",
        Reason::MicrophoneDenied => "未获得麦克风权限；请在系统设置中检查。",
        Reason::CaptureFailed => "录音未能完成；请检查所选输入设备。",
        Reason::TranscriptionFailed => "转写未完成；仅在录音可复用时提供重试。",
        Reason::EmptyTranscript => "展开投递详情可查看本轮采集状况。",
        Reason::Cancelled => "已停止本轮操作；不会撤回已提交的文字。",
    }
}

fn target_recovery(receipt: &GuiDictationReceipt) -> Option<&'static str> {
    match receipt.failure_stage.as_deref()? {
        "focus" | "application" => Some("未能确认原输入位置，请先检查原输入框再决定是否粘贴。"),
        "userInput" => Some("检测到其他输入，已停止自动输入。请先检查原输入框再决定是否粘贴。"),
        "writable" | "disabled" | "role" => Some("原控件无法写入，请选择可编辑的输入框。"),
        "sensitive" | "secureInput" => Some("安全输入受保护，请在听写结果中查看文字。"),
        "accessibility" => Some("请在系统设置中检查辅助功能权限。"),
        _ => None,
    }
}

fn writeback_guidance(receipt: &GuiDictationReceipt, progress: Option<DeliveryProgress>) -> String {
    let counts = crate::writeback::writeback_counts(receipt.delivery, progress);
    let advice = (!needs_inspection(receipt))
        .then(|| target_recovery(receipt))
        .flatten()
        .unwrap_or("请先检查原输入框，再按需补写。");
    format!("{counts}\n{advice}")
}

fn next_step(receipt: Option<&GuiDictationReceipt>) -> &'static str {
    let Some(receipt) = receipt else {
        return "用快捷键或本页按钮开始听写。";
    };
    if waiting_for_delivery(receipt) {
        return "请等待本轮投递结算后再检查原输入框。";
    }
    if needs_inspection(receipt) {
        return "先检查原输入框已有的内容，再决定是否复制正文并手动补写。";
    }
    if receipt.transcription == TranscriptionState::Completed
        && confirmed_in_place(receipt)
        && receipt.block_reason.is_none()
    {
        return "可查看正文或编辑临时副本。";
    }
    if receipt.block_reason == Some(Reason::PanelOnly)
        && receipt.transcription == TranscriptionState::Completed
    {
        return "可复制正文，再手动粘贴到所需位置。";
    }
    if let Some(reason) = receipt.block_reason {
        return reason_text(reason);
    }
    if receipt.transcription == TranscriptionState::Completed
        && receipt.delivery.state == DeliveryState::NotSent
    {
        return target_recovery(receipt).unwrap_or("完整文字可手动复制。");
    }
    ""
}

fn append_reason(text: &mut String, receipt: &GuiDictationReceipt, recovery: Option<Recovery>) {
    use std::fmt::Write;
    if let Some(hint) = recovery {
        let (action, _) = hint.button();
        let _ = write!(text, "\n恢复提示：{} 选择「{action}」。", hint.observation);
    } else if let Some(reason) = receipt.block_reason {
        let reason = match reason {
            Reason::EmptyTranscript => "本轮没有识别到文字。",
            _ => reason_text(reason),
        };
        let _ = write!(text, "\n原因：{reason}");
    }
}

fn details(
    shown: ResultDetails<'_>,
    recovery: Option<Recovery>,
    trace_id: Option<TraceId>,
) -> String {
    let r = shown.receipt;
    let automatic = if r.automatic { "是" } else { "否" };
    let stopped = if r.delivery.stopped { "是" } else { "否" };
    let target = shown.target.unwrap_or(if r.automatic {
        "未取得原应用信息"
    } else {
        "仅工作台"
    });
    let confirmation = if confirmed_in_place(r) {
        "已读回原输入框并确认全部写入"
    } else if r.delivery.confirmed_operations > 0 {
        "已有操作通过读回；整轮未确认"
    } else {
        "未取得原输入框的读回确认"
    };
    let has_original_delivery = r.session != r.generation;
    let delivery_label = if has_original_delivery {
        "原尝试的投递回执"
    } else {
        "投递回执"
    };
    let count = |n: Option<u64>| n.map_or_else(|| "—".into(), |n| n.to_string());
    let ms = |n: Option<u64>| n.map_or_else(|| "—".into(), |n| format!("{n} ms"));
    let mut text = format!(
        "原目标应用：{target}\n{delivery_label}：{}\n原位确认：{confirmation}\n来源设置：{}\n\n会话 {} · 尝试 {}\n自动输入请求：{automatic}\n路径：{}\n失败阶段：{}\n写入操作：提交 {} / 读回确认 {}\n已停止：{stopped}",
        delivery_text(r),
        shown.source_description(),
        r.session,
        r.generation,
        r.method.as_deref().unwrap_or("—"),
        r.failure_stage.as_deref().unwrap_or("—"),
        r.delivery.submitted_operations,
        r.delivery.confirmed_operations,
    );
    if has_original_delivery {
        text.push_str("\n上方写入与读回记录属于原尝试。");
    }
    if let Some(id) = trace_id {
        text.push_str(&format!("\nTrace ID  {id}"));
    }
    append_reason(&mut text, r, recovery);
    if let Some(d) = shown.matching_diagnostics() {
        if let Some(c) = d.capture {
            let signal = match c.signal {
                CaptureSignal::NoCallbacks => "无回调",
                CaptureSignal::NoFrames => "无帧",
                CaptureSignal::DigitalSilence => "数字静音",
                CaptureSignal::LowEnergy => "信号过低",
                CaptureSignal::Signal => "检测到信号",
                CaptureSignal::Unknown => "未知",
            };
            text.push_str(&format!(
                "\n采集尝试 {}：{signal}\n回调 {} · 帧 {}",
                c.generation,
                count(c.callbacks),
                count(c.observed_frames)
            ));
        } else {
            text.push_str("\n采集：无已封存记录");
        }
        let t = d.timings;
        text.push_str(&format!(
            "\n首帧：{} · 准备：{}\n转写：{} · 投递：{}",
            ms(t.capture_first_frame_ms),
            ms(t.preparation_ms),
            ms(t.transcription_ms),
            ms(t.delivery_ms)
        ));
    } else {
        text.push_str("\n无匹配的本轮采集或耗时记录。");
    }
    text
}

pub(super) fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub(super) struct ResultTextIvars {
    owner: Weak<Delegate>,
    route: Option<CopyRoute>,
}

// NSTextView otherwise uses Tab to insert a literal tab while editing. Only this
// local text control changes its Tab behavior; no global event monitor is used.
define_class!(
    #[unsafe(super = NSTextView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ResultTextIvars]
    pub(super) struct ResultText;
    unsafe impl NSObjectProtocol for ResultText {}
    impl ResultText {
        #[unsafe(method(insertTab:))]
        fn tab(&self, _sender: Option<&AnyObject>) {
            if let Some(w) = self.window() { w.selectKeyViewFollowingView(self); }
        }
        #[unsafe(method(insertBacktab:))]
        fn backtab(&self, _sender: Option<&AnyObject>) {
            if let Some(w) = self.window() { w.selectKeyViewPrecedingView(self); }
        }
        #[unsafe(method(copy:))]
        fn copy(&self, sender: Option<&AnyObject>) {
            self.record_copy_if_selected();
            unsafe {
                let _: () = msg_send![super(self), copy: sender];
            }
        }
    }
);

impl ResultText {
    pub(super) fn record_copy_if_selected(&self) {
        if NSText::selectedRange(self).length > 0
            && let Some(route) = self.ivars().route
            && let Some(owner) = self.ivars().owner.load()
        {
            owner.record_manual_copy(route);
        }
    }
}

pub(super) struct Page {
    area: Retained<NSView>,
    activity_notice: Retained<NSTextField>,
    pub(super) headline: Retained<NSTextField>,
    pub(super) source: Retained<NSTextField>,
    pub(super) delivery: Retained<NSTextField>,
    pub(super) guidance: Retained<NSTextField>,
    pub(super) previous_source: Retained<NSTextField>,
    pub(super) result_label: Retained<NSTextField>,
    empty: Retained<NSTextField>,
    shortcut: Retained<NSTextField>,
    feedback: Retained<NSTextField>,
    pub(super) result: Retained<NSTextView>,
    result_scroll: Retained<NSScrollView>,
    pub(super) diagnostic: Retained<NSTextView>,
    diagnostic_scroll: Retained<NSScrollView>,
    pub(super) disclosure: Retained<NSButton>,
    pub(super) correction: Retained<NSButton>,
    pub(super) edit: Retained<NSButton>,
    pub(super) copy: Retained<NSButton>,
    pub(super) copy_remaining: Retained<NSButton>,
    supplement_preview: Retained<NSTextField>,
    pub(super) raw_original: Retained<NSButton>,
    pub(super) recovery: Retained<NSButton>,
    toggle: Retained<NSButton>,
    pub(super) open_file: Retained<NSButton>,
    cancel: Retained<NSButton>,
    pub(super) retry: Retained<NSButton>,
    pub(super) discard: Retained<NSButton>,
    pub(super) playback: Retained<NSButton>,
    retry_generation: Cell<Option<u64>>,
    discard_generation: Cell<Option<u64>>,
    origin: Cell<Option<TranscriptOrigin>>,
    original: RefCell<String>,
    editing: Cell<bool>,
}

pub(super) fn label(
    mtm: MainThreadMarker,
    area: &NSView,
    text: &str,
    frame: NSRect,
    size: f64,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFrame(frame);
    label.setTextColor(Some(&NSColor::labelColor()));
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    area.addSubview(&label);
    label
}

fn button(
    mtm: MainThreadMarker,
    target: &AnyObject,
    area: &NSView,
    title: &str,
    action: Sel,
    id: &str,
    frame: NSRect,
) -> Retained<NSButton> {
    let b = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(action),
            mtm,
        )
    };
    b.setFrame(frame);
    b.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    b.setAccessibilityLabel(Some(&NSString::from_str(title)));
    area.addSubview(&b);
    b
}

fn text_area(
    mtm: MainThreadMarker,
    owner: &Delegate,
    route: Option<CopyRoute>,
    area: &NSView,
    frame: NSRect,
    id: &str,
    name: &str,
) -> (Retained<NSScrollView>, Retained<NSTextView>) {
    let scroller = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
    scroller.setHasVerticalScroller(true);
    scroller.setAutohidesScrollers(true);
    scroller.setBorderType(NSBorderType::BezelBorder);
    // initWithFrame: is inherited by this AppKit subclass.
    let text = ResultText::alloc(mtm).set_ivars(ResultTextIvars {
        owner: Weak::new(owner),
        route,
    });
    let text: Retained<ResultText> = unsafe {
        msg_send![super(text), initWithFrame: rect(0., 0., frame.size.width, frame.size.height)]
    };
    let text: Retained<NSTextView> = text.into_super();
    text.setEditable(false);
    text.setSelectable(true);
    text.setRichText(false);
    text.setImportsGraphics(false);
    text.setAutomaticLinkDetectionEnabled(false);
    text.setAutomaticTextReplacementEnabled(false);
    text.setAutomaticQuoteSubstitutionEnabled(false);
    text.setAutomaticDashSubstitutionEnabled(false);
    text.setContinuousSpellCheckingEnabled(false);
    text.setGrammarCheckingEnabled(false);
    text.setUsesFindBar(false);
    text.setFont(Some(&NSFont::systemFontOfSize(13.)));
    text.setTextColor(Some(&NSColor::textColor()));
    text.setBackgroundColor(&NSColor::textBackgroundColor());
    text.setTextContainerInset(NSSize::new(8., 7.));
    text.setVerticallyResizable(true);
    text.setHorizontallyResizable(false);
    text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    if let Some(container) = unsafe { text.textContainer() } {
        container.setWidthTracksTextView(true);
    }
    text.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    text.setAccessibilityLabel(Some(&NSString::from_str(name)));
    scroller.setDocumentView(Some(&text));
    area.addSubview(&scroller);
    (scroller, text)
}

fn set_label(label: &NSTextField, text: &str) {
    let text = NSString::from_str(text);
    if *label.stringValue() != *text {
        label.setStringValue(&text);
    }
}

pub(super) fn highlight_changes(text: &NSTextView, ranges: &[std::ops::Range<usize>]) {
    let Some(storage) = (unsafe { text.textStorage() }) else {
        return;
    };
    let color = NSColor::systemYellowColor().colorWithAlphaComponent(0.36);
    storage.beginEditing();
    for range in ranges {
        // The ranges are measured in UTF-16 against the exact string installed above.
        unsafe {
            storage.addAttribute_value_range(
                NSBackgroundColorAttributeName,
                &color,
                objc2_foundation::NSRange::new(range.start, range.len()),
            );
        }
    }
    storage.endEditing();
}

fn set_title(button: &NSButton, text: &str) {
    let text = NSString::from_str(text);
    if *button.title() != *text {
        button.setTitle(&text);
        button.setAccessibilityLabel(Some(&text));
    }
}

fn emphasize(button: &NSButton, active: bool) {
    if button.bezelColor().is_some() != active {
        let color = active.then(NSColor::controlAccentColor);
        button.setBezelColor(color.as_deref());
    }
}

fn show_action(button: &NSButton, visible: bool, fallback: &NSButton) -> bool {
    if button.isHidden() != visible {
        return false;
    }
    if !visible
        && let Some(window) = button.window()
        && window.firstResponder().as_deref() == Some(&****button)
    {
        window.makeFirstResponder(Some(fallback));
    }
    button.setEnabled(visible);
    button.setHidden(!visible);
    true
}

impl Page {
    pub(super) fn build(mtm: MainThreadMarker, owner: &Delegate, area: &NSView) -> Self {
        let target: &AnyObject = unsafe { &*(owner as *const Delegate as *const AnyObject) };
        let NSSize { width, height } = area.bounds().size;
        let top = |y| height - 408. + y;
        let trailing = |x| width - 572. + x;
        let make = |title, action, id, x, y, w| {
            button(mtm, target, area, title, action, id, rect(x, y, w, 32.))
        };
        let heading = label(mtm, area, "听写结果", rect(0., top(376.), 180., 30.), 21.);
        heading.setFont(Some(&NSFont::boldSystemFontOfSize(21.)));
        let open_file = make(
            "转写音频文件…",
            sel!(chooseFileTranscription:),
            "voiceport.dictation.open-file",
            width - 145.,
            top(375.),
            145.,
        );
        let activity_notice = label(mtm, area, "", rect(182., top(382.), width - 337., 20.), 13.);
        activity_notice.setMaximumNumberOfLines(1);
        activity_notice.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        activity_notice.setHidden(true);
        let source = label(mtm, area, "", rect(2., top(352.), width - 4., 20.), 12.);
        let headline = label(mtm, area, "就绪", rect(2., top(325.), width - 4., 24.), 16.);
        let recovery = make(
            "查看麦克风测试…",
            sel!(microphoneSettings:),
            "voiceport.dictation.recovery-settings",
            width - 150.,
            top(321.),
            150.,
        );
        recovery.setHidden(true);
        recovery.setEnabled(false);
        let delivery = label(mtm, area, "", rect(2., top(301.), width - 158., 21.), 13.);
        let disclosure = make(
            "展开投递详情",
            sel!(toggleDictationDiagnostics:),
            "voiceport.dictation.diagnostics-toggle",
            width - 150.,
            top(292.),
            150.,
        );
        disclosure.setAccessibilityExpanded(false);
        let retry = make(
            "重试转写",
            sel!(retry:),
            "voiceport.dictation.retry-recording",
            width - 136.,
            top(259.),
            136.,
        );
        retry.setHidden(true);
        retry.setEnabled(false);
        let discard = make(
            "放弃本轮录音…",
            sel!(discardGuiRecording:),
            "voiceport.dictation.discard-recording",
            width - 270.,
            top(259.),
            124.,
        );
        discard.setHidden(true);
        discard.setEnabled(false);
        let playback = make(
            "回听录音",
            sel!(toggleFailedRecordingPlayback:),
            "voiceport.dictation.playback-recording",
            width - 376.,
            top(259.),
            96.,
        );
        playback.setHidden(true);
        playback.setEnabled(false);
        let guidance = label(mtm, area, "", rect(2., top(254.), width - 4., 36.), 12.);
        let previous_source = label(mtm, area, "", rect(2., top(235.), width - 4., 18.), 12.);
        for line in [&source, &previous_source] {
            line.setTextColor(Some(&NSColor::secondaryLabelColor()));
            line.setMaximumNumberOfLines(1);
            line.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        }
        let result_label = label(mtm, area, "转写正文", rect(2., top(214.), 302., 20.), 13.);
        let empty = label(
            mtm,
            area,
            "完成听写后，正文会显示在这里。",
            rect(2., top(173.), width - 4., 28.),
            13.,
        );
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        empty.setHidden(true);
        let raw_original = make(
            "查看识别原文",
            sel!(showOriginalTranscript:),
            "voiceport.dictation.raw-original",
            trailing(170.),
            top(208.),
            137.,
        );
        raw_original.setHidden(true);
        let edit = make(
            "编辑临时副本",
            sel!(editDictationCopy:),
            "voiceport.dictation.edit-copy",
            trailing(308.),
            top(208.),
            125.,
        );
        let copy = make(
            "复制当前正文",
            sel!(copyDictationResult:),
            "voiceport.dictation.copy",
            trailing(435.),
            top(208.),
            137.,
        );
        let copy_remaining = make(
            "复制剩余",
            sel!(copyDictationRemaining:),
            "voiceport.dictation.copy-remaining",
            trailing(435.),
            top(174.),
            137.,
        );
        copy_remaining.setHidden(true);
        copy_remaining.setEnabled(false);
        let supplement_preview = label(mtm, area, "", rect(2., top(174.), width - 149., 34.), 12.);
        supplement_preview.setHidden(true);
        let (result_scroll, result) = text_area(
            mtm,
            owner,
            Some(CopyRoute::DictationPage),
            area,
            rect(0., 66., width, top(138.)),
            "voiceport.transcript",
            "转写正文（只读）",
        );
        let (diagnostic_scroll, diagnostic) = text_area(
            mtm,
            owner,
            None,
            area,
            rect(width / 2. + 7., 66., width / 2. - 7., top(138.)),
            "voiceport.dictation.diagnostics",
            "投递详情（只读）",
        );
        diagnostic_scroll.setHidden(true);
        let feedback = label(mtm, area, "", rect(2., 39., width - 116., 23.), 12.);
        let correction = make(
            "选词纠错…",
            sel!(correctDictationWord:),
            "voiceport.dictation.correct-word",
            width - 108.,
            35.,
            108.,
        );
        correction.setEnabled(false);
        let toggle = make(
            "开始听写",
            sel!(toggle:),
            "voiceport.dictation.start-stop",
            0.,
            4.,
            136.,
        );
        let cancel = make(
            "取消听写",
            sel!(cancel:),
            "voiceport.dictation.cancel",
            width - 104.,
            4.,
            104.,
        );
        let shortcut = label(mtm, area, "", rect(152., 8., width - 268., 25.), 12.);
        Self {
            area: area.retain(),
            activity_notice,
            headline,
            source,
            delivery,
            guidance,
            previous_source,
            result_label,
            empty,
            shortcut,
            feedback,
            result,
            result_scroll,
            diagnostic,
            diagnostic_scroll,
            disclosure,
            correction,
            edit,
            copy,
            copy_remaining,
            supplement_preview,
            raw_original,
            recovery,
            toggle,
            open_file,
            cancel,
            retry,
            discard,
            playback,
            retry_generation: Cell::new(None),
            discard_generation: Cell::new(None),
            origin: Cell::new(None),
            original: RefCell::new(String::new()),
            editing: Cell::new(false),
        }
    }

    pub(super) fn view(&self) -> &NSView {
        &self.area
    }

    // Link document views themselves, not the NSScrollView wrappers. Native
    // AppKit still decides which disabled/hidden views are valid key targets.
    pub(super) fn key_views(&self) -> [&NSView; 15] {
        [
            &self.open_file,
            &self.recovery,
            &self.disclosure,
            &self.retry,
            &self.discard,
            &self.playback,
            &self.raw_original,
            &self.edit,
            &self.copy,
            &self.copy_remaining,
            &self.result,
            &self.diagnostic,
            &self.correction,
            &self.toggle,
            &self.cancel,
        ]
    }

    fn update_summary(
        &self,
        s: &Snapshot<'_>,
        previous: Option<ResultDetails<'_>>,
        recovery: Option<Recovery>,
        incomplete: bool,
        recovering_writeback: bool,
    ) {
        let attempt = s.attempt.map(|result| result.receipt);
        let transcription = attempt.map(transcription_text);
        let activity = s
            .activity
            .title
            .or_else(|| {
                s.activity
                    .can_transcribe_fragment
                    .then_some("麦克风断开 · 已保留录音片段")
            })
            .or_else(|| s.activity.source_issue.map(|(title, _)| title));
        let completed = attempt.is_some_and(|r| r.transcription == TranscriptionState::Completed);
        // The latest GUI receipt can outlive the operation described by Activity.
        let activity_notice = s.activity.title.filter(|_| completed);
        set_label(&self.activity_notice, activity_notice.unwrap_or(""));
        self.activity_notice.setHidden(activity_notice.is_none());
        let title = if completed {
            transcription
        } else {
            activity.or(transcription)
        };
        set_label(&self.headline, title.unwrap_or("就绪"));
        let source_prefix = if activity_notice.is_some() {
            "最近一次听写 · 来源与语言"
        } else {
            "来源与语言"
        };
        let current_source = s
            .attempt
            .map(|result| format!("{source_prefix} · {}", result.source_description()));
        set_label(&self.source, current_source.as_deref().unwrap_or(""));
        let delivery = attempt.map(|receipt| format!("投递 · {}", delivery_summary(receipt)));
        set_label(&self.delivery, delivery.as_deref().unwrap_or(""));
        let previous_source = previous.map(|result| {
            let prefix = if attempt.is_some_and(|r| r.session == result.receipt.session) {
                "第一稿来源"
            } else if needs_inspection(result.receipt) || waiting_for_delivery(result.receipt) {
                "请先检查上一轮输入框 · 来源"
            } else {
                "上一轮来源"
            };
            format!("{prefix} · {}", result.source_description())
        });
        set_label(
            &self.previous_source,
            previous_source.as_deref().unwrap_or(""),
        );
        self.previous_source.setHidden(previous.is_none());

        let source_issue = s.activity.source_issue.map(|(_, detail)| detail);
        let next = if s.activity.playback_failed && self.playback.isEnabled() {
            "无法回听，请检查本轮录音。"
        } else if s.activity.can_transcribe_fragment {
            "可确认原来源、语言及音频去向后转写片段。原输入框可能已有实时文字。"
        } else if incomplete {
            "不完整 · 仅供查看或复制。原输入框可能已有实时文字。"
        } else if attempt.is_some_and(|r| waiting_for_delivery(r) || needs_inspection(r)) {
            next_step(attempt)
        } else if let Some(detail) = source_issue {
            detail
        } else if self.retry.isEnabled() && s.activity.retry_kept {
            "本轮已保留，重试失败不会续期。"
        } else if self.retry.isEnabled() {
            "录音暂存 1 分钟，保留后可选模型重试。"
        } else {
            next_step(attempt)
        };
        match recovery {
            _ if let Some(shown) = s.attempt.filter(|_| recovering_writeback) => {
                set_label(
                    &self.guidance,
                    &writeback_guidance(shown.receipt, shown.progress),
                );
            }
            _ if s.activity.playback_failed && self.playback.isEnabled() => {
                set_label(&self.guidance, next)
            }
            Some(hint) if source_issue.is_some() || attempt.is_some_and(needs_inspection) => {
                set_label(&self.guidance, &format!("{}\n{next}", hint.observation));
            }
            Some(hint) => set_label(&self.guidance, hint.observation),
            None => set_label(&self.guidance, next),
        }
        let tooltip = source_issue.map(NSString::from_str);
        if self.guidance.toolTip() != tooltip {
            self.guidance.setToolTip(tooltip.as_deref());
        }
    }

    #[cfg(any(test, debug_assertions))]
    pub(super) fn refresh(&self, s: Snapshot<'_>) {
        self.refresh_with_traces(s, false, |_| None);
    }

    #[cfg(any(test, debug_assertions))]
    pub(super) fn refresh_with_traces(
        &self,
        s: Snapshot<'_>,
        failed_preview: bool,
        trace_id: impl Fn(u64) -> Option<TraceId>,
    ) {
        self.refresh_with_comparison(s, failed_preview, trace_id, None);
    }

    pub(super) fn refresh_with_comparison(
        &self,
        s: Snapshot<'_>,
        failed_preview: bool,
        trace_id: impl Fn(u64) -> Option<TraceId>,
        comparison: Option<ComparisonAction>,
    ) {
        let attempt = s.attempt.map(|details| details.receipt);
        let text_details = s.text_details();
        let text_receipt = text_details.map(|details| details.receipt);
        let current_round = text_receipt.zip(attempt).is_some_and(|(text, latest)| {
            (text.session, text.generation) == (latest.session, latest.generation)
        });
        let has_text = !s.original.trim().is_empty();
        let is_final = s.origin.is_some_and(|origin| origin.final_text) && has_text;
        let incomplete = s.origin.is_some_and(|origin| origin.incomplete);
        let previous = text_details.filter(|_| has_text && !current_round);
        let recovery = s
            .attempt
            .filter(|attempt| attempt.receipt.generation == s.active_generation)
            .filter(|_| {
                s.activity.title.is_none()
                    && !s.activity.can_transcribe_fragment
                    && !(current_round && incomplete)
            })
            .and_then(Recovery::from_result);
        self.update_recovery_button(recovery);
        self.update_retry_button(&s, attempt, comparison);
        let recovering_writeback = current_round
            && !failed_preview
            && is_final
            && text_receipt.is_some_and(|r| {
                !waiting_for_delivery(r)
                    && crate::writeback::WritebackOutcome::for_gui(r).is_some_and(|outcome| {
                        outcome != crate::writeback::WritebackOutcome::Written
                    })
            });
        self.update_summary(
            &s,
            previous,
            recovery,
            current_round && incomplete,
            recovering_writeback,
        );

        if let Some(action) = comparison {
            set_label(
                &self.guidance,
                match action {
                    ComparisonAction::ChooseSecond => {
                        "第一稿已完成。请选择第二个模型并确认去向，原期限不续期。"
                    }
                    ComparisonAction::Show => "两次识别原文可对照，选择一稿手动复制。",
                },
            );
        }
        let can_edit = is_final
            && !incomplete
            && text_receipt
                .is_none_or(|receipt| !needs_inspection(receipt) && !waiting_for_delivery(receipt));
        let origin_changed = self.origin.replace(s.origin) != s.origin;
        if origin_changed
            || self.original.borrow().as_str() != s.original
            || (self.editing.get() && !can_edit)
        {
            *self.original.borrow_mut() = s.original.into();
            self.editing.set(false);
            self.result.setEditable(false);
            self.result.setString(&NSString::from_str(s.original));
            set_label(&self.feedback, "");
        }
        let first_draft = previous
            .zip(attempt)
            .is_some_and(|(text, current)| text.receipt.session == current.session);
        let name = if first_draft && self.editing.get() {
            "第一稿副本"
        } else if first_draft {
            "第一稿 · 识别原文"
        } else if previous.is_some() && self.editing.get() {
            "上一轮副本"
        } else if previous.is_some() && incomplete {
            "上一轮正文（不完整）"
        } else if previous.is_some() && is_final {
            "上一轮正文"
        } else if self.editing.get() {
            "编辑临时副本"
        } else if !has_text {
            "暂无正文"
        } else if incomplete {
            "不完整 · 片段正文"
        } else if failed_preview {
            "失败预览（非最终文字）"
        } else if !is_final && s.activity.recording {
            "实时预览（非最终文字）"
        } else if !is_final {
            "保留预览（非最终文字）"
        } else if comparison == Some(ComparisonAction::ChooseSecond) {
            "第一稿 · 识别原文"
        } else if comparison == Some(ComparisonAction::Show) {
            "重试稿 · 识别原文"
        } else if current_round {
            "本轮转写正文"
        } else {
            "保留正文"
        };
        if let Some(previous) = previous {
            set_label(
                &self.result_label,
                &format!("{name} · {}", delivery_summary(previous.receipt)),
            );
        } else {
            set_label(&self.result_label, name);
        }
        let ax_name = NSString::from_str(&format!(
            "{name}（{}）",
            if self.editing.get() {
                "可编辑"
            } else {
                "只读"
            }
        ));
        if self.result.accessibilityLabel().as_deref() != Some(&*ax_name) {
            self.result.setAccessibilityLabel(Some(&ax_name));
        }
        self.edit.setEnabled(can_edit);
        self.update_correction(s.can_open_raw);
        self.copy.setEnabled(is_final || failed_preview);
        let raw_visible =
            s.raw_available && (!has_text || (is_final && !incomplete && text_receipt.is_some()));
        self.raw_original.setHidden(!raw_visible);
        self.raw_original.setEnabled(raw_visible && s.can_open_raw);
        self.disclosure
            .setEnabled(s.attempt.is_some() || text_details.is_some());
        let show_receipt = |receipt| needs_inspection(receipt) || waiting_for_delivery(receipt);
        emphasize(
            &self.disclosure,
            attempt.is_some_and(show_receipt) || text_receipt.is_some_and(show_receipt),
        );
        if !has_text
            && !self.result_scroll.isHidden()
            && let Some(w) = self.area.window()
            && w.firstResponder()
                .as_deref()
                .is_some_and(|r| std::ptr::eq(r, &****self.result))
        {
            let fallback = if self.disclosure.isEnabled() {
                &self.disclosure
            } else {
                &self.open_file
            };
            w.makeFirstResponder(Some(fallback));
        }
        if self.result_scroll.isHidden() == has_text {
            self.result_scroll.setHidden(!has_text);
            self.empty
                .setHidden(has_text || !self.diagnostic_scroll.isHidden());
            self.layout_text_panes();
        }
        set_title(
            &self.edit,
            if self.editing.get() {
                "放弃副本"
            } else {
                "编辑临时副本"
            },
        );
        let panel_only = is_final
            && text_receipt.is_some_and(|r| {
                r.block_reason == Some(Reason::PanelOnly)
                    && r.delivery.state == DeliveryState::NotSent
            });
        set_title(
            &self.copy,
            match (self.editing.get(), previous.is_some()) {
                (true, true) if first_draft => "复制第一稿副本",
                (true, true) => "复制上一轮副本",
                (true, false) => "复制编辑副本",
                (false, true) if first_draft => "复制第一稿",
                (false, true) => "复制上一轮正文",
                (false, false) if failed_preview => "复制失败预览",
                (false, false) if recovering_writeback => "复制全文",
                (false, false) => "复制当前正文",
            },
        );
        emphasize(&self.copy, panel_only && current_round);
        set_title(
            &self.toggle,
            if s.activity.recording {
                "停止并转写"
            } else {
                "开始听写"
            },
        );
        self.toggle.setEnabled(s.activity.can_toggle);
        self.cancel.setEnabled(s.activity.can_cancel);
        set_label(&self.shortcut, s.shortcut);
        if !self.diagnostic_scroll.isHidden() {
            if !self.disclosure.isEnabled() {
                self.toggle_details();
                return;
            }
            let details = |shown: ResultDetails<'_>, recovery| {
                details(shown, recovery, trace_id(shown.receipt.generation))
            };
            let detail = if let (Some(previous), Some(latest)) = (previous, s.attempt) {
                format!(
                    "{}的投递详情\n{}\n\n最近一次尝试 · {}\n{}",
                    if first_draft {
                        "第一稿"
                    } else {
                        "上一轮正文"
                    },
                    details(previous, None),
                    transcription_text(latest.receipt),
                    details(latest, recovery)
                )
            } else if let Some(shown) = text_details {
                details(shown, recovery)
            } else if let Some(attempt) = s.attempt {
                let description = details(attempt, recovery);
                if has_text {
                    format!("当前正文没有对应的 GUI 回执。\n\n最近一次 GUI 尝试\n{description}")
                } else {
                    description
                }
            } else {
                String::new()
            };
            let detail = NSString::from_str(&detail);
            if *self.diagnostic.string() != *detail {
                self.diagnostic.setString(&detail);
            }
        }
    }

    fn update_recovery_button(&self, recovery: Option<Recovery>) {
        let visible = recovery.is_some();
        if let Some(recovery) = recovery {
            let (title, action) = recovery.button();
            set_title(&self.recovery, title);
            if self.recovery.action() != Some(action) {
                unsafe { self.recovery.setAction(Some(action)) };
            }
        }
        if show_action(&self.recovery, visible, &self.open_file) {
            self.headline.setFrameSize(NSSize::new(
                if visible {
                    self.recovery.frame().origin.x - 10.
                } else {
                    self.area.bounds().size.width - 4.
                },
                self.headline.frame().size.height,
            ));
        }
    }

    fn update_retry_button(
        &self,
        s: &Snapshot<'_>,
        attempt: Option<&GuiDictationReceipt>,
        comparison: Option<ComparisonAction>,
    ) {
        let fragment = s.activity.can_transcribe_fragment;
        let can_retry = s.activity.can_retry
            && attempt.is_some_and(|r| r.generation == s.active_generation && retry_allowed(r));
        let complete = can_retry
            && attempt.is_some_and(|r| {
                r.allows_failed_retry()
                    && !s.origin.is_some_and(|origin| {
                        origin.generation == r.generation && !origin.final_text
                    })
            });
        let available = fragment || complete || comparison.is_some();
        self.retry_generation
            .set(available.then_some(s.active_generation));
        set_title(
            &self.retry,
            if comparison == Some(ComparisonAction::ChooseSecond) {
                "选第二个模型…"
            } else if comparison == Some(ComparisonAction::Show) {
                "对照两稿…"
            } else if fragment {
                "转写片段"
            } else if s.activity.retry_kept {
                "选模型重试…"
            } else {
                "保留并重试…"
            },
        );
        let discard = attempt.filter(|r| {
            s.activity.can_discard
                && r.generation == s.active_generation
                && (r.transcription == TranscriptionState::Failed
                    || comparison == Some(ComparisonAction::ChooseSecond))
                && !waiting_for_delivery(r)
        });
        self.discard_generation.set(discard.map(|r| r.generation));
        let retry_changed = show_action(&self.retry, available, &self.open_file);
        let discard_changed = show_action(&self.discard, discard.is_some(), &self.open_file);
        set_title(
            &self.discard,
            if comparison == Some(ComparisonAction::ChooseSecond) {
                "结束对照…"
            } else {
                "放弃本轮录音…"
            },
        );
        let can_play = can_retry && discard.is_some();
        set_title(
            &self.playback,
            if s.activity.playing {
                "停止回听"
            } else {
                "回听录音"
            },
        );
        let playback_changed = show_action(&self.playback, can_play, &self.open_file);
        if retry_changed || discard_changed || playback_changed {
            let mut size = self.guidance.frame().size;
            size.width = if can_play {
                self.playback.frame().origin.x - 10.
            } else if discard.is_some() {
                self.discard.frame().origin.x - 10.
            } else if available {
                self.retry.frame().origin.x - 10.
            } else {
                self.area.bounds().size.width - 4.
            };
            self.guidance.setFrameSize(size);
        }
    }

    pub(super) fn retry_generation(&self, sender: &NSButton) -> Option<u64> {
        if !std::ptr::eq(sender, &*self.retry) || self.retry.isHidden() || !self.retry.isEnabled() {
            return None;
        }
        self.retry_generation.get()
    }

    pub(super) fn playback_generation(&self, sender: &NSButton) -> Option<u64> {
        if !std::ptr::eq(sender, &*self.playback)
            || self.playback.isHidden()
            || !self.playback.isEnabled()
        {
            return None;
        }
        self.discard_generation.get()
    }

    pub(super) fn discard_generation(&self, sender: &NSButton) -> Option<u64> {
        if !std::ptr::eq(sender, &*self.discard)
            || self.discard.isHidden()
            || !self.discard.isEnabled()
        {
            return None;
        }
        self.discard_generation.get()
    }

    pub(super) fn update_supplement(&self, split: Option<crate::writeback::Supplement<'_>>) {
        let visible = split.is_some();
        let preview = split.map(|s| s.preview()).unwrap_or_default();
        set_label(&self.supplement_preview, &preview);
        self.supplement_preview.setHidden(!visible);
        if show_action(&self.copy_remaining, visible, &self.copy) {
            let mut frame = self.result_scroll.frame();
            let row = if visible {
                &self.copy_remaining
            } else {
                &self.copy
            };
            frame.size.height = row.frame().min().y - frame.min().y - 4.;
            self.result_scroll.setFrame(frame);
            self.layout_text_panes();
        }
    }

    pub(super) fn copy_remaining(
        &self,
        sender: &NSButton,
        generation: u64,
        split: Option<crate::writeback::Supplement<'_>>,
        write: impl FnOnce(&str) -> bool,
    ) {
        if !std::ptr::eq(sender, &*self.copy_remaining)
            || !sender.isEnabled()
            || sender.isHidden()
            || self.editing.get()
            || !self
                .origin
                .get()
                .is_some_and(|o| o.generation == generation && o.final_text && !o.incomplete)
        {
            return;
        }
        if let Some(split) = split
            && self.supplement_preview.stringValue().to_string() == split.preview()
        {
            self.show_feedback(if write(split.remaining) {
                "已复制剩余文字。"
            } else {
                "复制失败。"
            });
        }
    }

    pub(super) fn show_feedback(&self, message: &str) {
        set_label(&self.feedback, message);
    }

    fn layout_text_panes(&self) {
        let mut result = self.result_scroll.frame();
        let width = self.area.bounds().size.width;
        let columns = !self.result_scroll.isHidden() && !self.diagnostic_scroll.isHidden();
        result.size.width = if columns { width / 2. - 7. } else { width };
        self.result_scroll.setFrame(result);
        if !self.diagnostic_scroll.isHidden() {
            result.origin.x = width - result.size.width;
            self.diagnostic_scroll.setFrame(result);
        }
    }

    pub(super) fn open_details(&self) {
        if self.diagnostic_scroll.isHidden() {
            self.toggle_details();
        }
    }

    pub(super) fn toggle_details(&self) {
        let open = self.diagnostic_scroll.isHidden();
        if open && !self.disclosure.isEnabled() {
            return;
        }
        if !open
            && let Some(w) = self.area.window()
            && w.firstResponder()
                .as_deref()
                .is_some_and(|r| std::ptr::eq(r, &****self.diagnostic))
        {
            let fallback = if self.disclosure.isEnabled() {
                &self.disclosure
            } else {
                &self.open_file
            };
            w.makeFirstResponder(Some(fallback));
        }
        self.diagnostic_scroll.setHidden(!open);
        if !open {
            self.diagnostic.setString(&NSString::from_str(""));
        }
        self.empty.setHidden(open || !self.result_scroll.isHidden());
        self.layout_text_panes();
        set_title(
            &self.disclosure,
            if open {
                "收起投递详情"
            } else {
                "展开投递详情"
            },
        );
        self.disclosure.setAccessibilityExpanded(open);
    }

    pub(super) fn correction_range(
        &self,
        generation: u64,
        text: &str,
    ) -> Option<objc2_foundation::NSRange> {
        let origin = self.origin.get()?;
        (self.edit.isEnabled()
            && !self.editing.get()
            && origin.generation == generation
            && origin.final_text
            && !origin.incomplete
            && self.original.borrow().as_str() == text
            && self.result.string().to_string() == text)
            .then(|| NSText::selectedRange(&self.result))
    }

    fn update_correction(&self, idle: bool) {
        let enabled = idle && self.edit.isEnabled() && !self.editing.get();
        if self.correction.isEnabled() != enabled {
            self.correction.setEnabled(enabled);
        }
    }

    pub(super) fn toggle_edit(&self) {
        if !self.edit.isEnabled() {
            return;
        }
        let was_editing = self.editing.replace(!self.editing.get());
        self.result.setEditable(!was_editing);
        if was_editing {
            self.result
                .setString(&NSString::from_str(self.original.borrow().as_str()));
            set_label(&self.feedback, "已放弃副本，原转写未改变。");
        } else {
            if let Some(w) = self.area.window() {
                w.makeFirstResponder(Some(&self.result));
            }
            set_label(&self.feedback, "正在编辑临时副本。原转写与投递不变。");
        }
    }

    pub(super) fn preview_generation(&self) -> Option<u64> {
        self.origin
            .get()
            .filter(|origin| !origin.final_text)
            .map(|origin| origin.generation)
    }

    pub(super) fn copy(&self, write: impl FnOnce(&str) -> bool) -> Option<(u64, String)> {
        let origin = self.origin.get().filter(|_| self.copy.isEnabled())?;
        let text = self.result.string().to_string();
        if text.trim().is_empty() {
            set_label(&self.feedback, "当前副本没有可复制的文字。");
            return None;
        }
        if !write(&text) {
            set_label(&self.feedback, "复制失败，请选择文字后手动复制。");
            return None;
        }
        let feedback = if !origin.final_text {
            "已复制失败预览，原输入框可能已有部分文字。"
        } else if self.editing.get() {
            "副本已复制，原转写未改变。"
        } else {
            "原文已复制。"
        };
        set_label(&self.feedback, feedback);
        origin.final_text.then_some((origin.generation, text))
    }
}

#[test]
fn status_overlay_unlocated_result_keeps_receipt_and_inspection_guidance() {
    let mut receipt = GuiDictationReceipt {
        session: 1,
        generation: 1,
        automatic: true,
        transcription: TranscriptionState::Completed,
        delivery: Default::default(),
        method: None,
        failure_stage: Some("focus".into()),
        block_reason: None,
    };
    assert!(next_step(Some(&receipt)).contains("未能确认原输入位置"));
    assert_eq!(delivery_text(&receipt), "未写入");
    receipt.delivery.stopped = true;
    assert!(!needs_inspection(&receipt));
    let progress = DeliveryProgress {
        expected_utf16: Some(108),
        submitted_utf16: 0,
        confirmed_utf16: Some(0),
        ..Default::default()
    };
    let guidance = writeback_guidance(&receipt, Some(progress));
    assert!(guidance.contains("已确认 0 · 已提交但无法确认 0 · 尚未提交 108（UTF-16 单元）"));
    assert!(guidance.contains("未能确认原输入位置"));
    assert!(guidance.contains("先检查原输入框"));
    receipt.delivery.state = DeliveryState::Submitted;
    receipt.delivery.submitted_operations = 1;
    receipt.delivery.stopped = false;
    receipt.failure_stage = None;
    assert!(next_step(Some(&receipt)).contains("先检查原输入框"));
    assert_eq!(delivery_text(&receipt), "已发送，写入未确认");
    receipt.delivery.stopped = true;
    assert_eq!(delivery_text(&receipt), "无法确认是否完整写入");
    receipt.delivery.state = DeliveryState::Uncertain;
    assert_eq!(delivery_text(&receipt), "无法确认是否完整写入");
    for stage in ["focus", "writable", "accessibility"] {
        receipt.failure_stage = Some(stage.into());
        let guidance = writeback_guidance(&receipt, None);
        assert!(guidance.starts_with("已确认 "));
        assert!(guidance.contains("（UTF-16 单元）\n请先检查原输入框"));
    }
    assert!(needs_inspection(&receipt));
}
