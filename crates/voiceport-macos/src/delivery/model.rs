//! Pure delivery policy. Boundaries in tests never inspect or modify real applications.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use voiceport_control::trace::{
    ClipboardCapture, DeliveryCheck, DeliveryProgress, DeliveryRoute, SnapshotComparison,
};
pub use voiceport_control::{DeliveryReceipt, DeliveryState};

pub const MAX_TEXT: usize = 100_000;
pub const MAX_FIELD: usize = 1_000_000;
pub const EVENT_TAG: i64 = 0x56504F5254545950;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    MainThread,
    Accessibility,
    SecureInput,
    Application,
    Focus,
    FocusRead(i32),
    /// Only a direct AXFocusedUIElement query returned kAXErrorCannotComplete.
    FocusedElementUnresponsive,
    FocusApplicationChanged,
    MenuRestoreExpired,
    FocusElementChanged,
    AcceptanceTarget,
    AcceptanceEmpty,
    Role,
    Sensitive,
    Disabled,
    Writable,
    Content,
    Selection,
    Ownership,
    ReadbackTimeout,
    Write,
    DraftUnavailable,
    DraftExpired,
    DraftRefused,
    DraftUnknown,
    Monitor,
    UserInput,
    Revision,
    Event,
    Menu,
    Clipboard,
    ClipboardChanged,
    ModifiersHeld,
    PasteRequest,
    Ended,
}

impl Failure {
    pub fn stage(self) -> &'static str {
        match self {
            Self::MainThread => "mainThread",
            Self::Accessibility => "accessibility",
            Self::SecureInput => "secureInput",
            Self::Application => "application",
            Self::Focus
            | Self::FocusRead(_)
            | Self::FocusedElementUnresponsive
            | Self::FocusApplicationChanged
            | Self::MenuRestoreExpired
            | Self::FocusElementChanged => "focus",
            Self::AcceptanceTarget => "acceptanceTarget",
            Self::AcceptanceEmpty => "acceptanceEmpty",
            Self::Role => "role",
            Self::Sensitive => "sensitive",
            Self::Disabled => "disabled",
            Self::Writable => "writable",
            Self::Content => "content",
            Self::Selection => "selection",
            Self::Ownership => "ownership",
            Self::ReadbackTimeout => "readback",
            Self::Write => "write",
            Self::DraftUnavailable
            | Self::DraftExpired
            | Self::DraftRefused
            | Self::DraftUnknown => "orcaDraft",
            Self::Monitor => "monitor",
            Self::UserInput => "userInput",
            Self::Revision => "revision",
            Self::Event => "event",
            Self::Menu => "menu",
            Self::Clipboard => "clipboard",
            Self::ClipboardChanged => "clipboardChanged",
            Self::ModifiersHeld => "modifiers",
            Self::PasteRequest => "pasteRequest",
            Self::Ended => "ended",
        }
    }

    pub fn blocks_recording(self) -> bool {
        matches!(self, Self::Accessibility | Self::Application)
    }

    pub(super) fn focus_status(self) -> Option<i32> {
        match self {
            Self::FocusRead(status) => Some(status),
            Self::FocusedElementUnresponsive => Some(-25204),
            _ => None,
        }
    }

    pub fn message(self) -> String {
        if let Some(status) = self.focus_status() {
            let reason = match status {
                -25212 => {
                    "系统未返回目标输入框；光标已在输入框内时，可能是目标应用的输入接口未就绪"
                }
                -25208 => "目标应用未实现系统输入接口，当前控件无法确认自动写入能力",
                -25204 => "目标应用的辅助功能接口暂未响应，请稍后重新开始",
                -25211 => "目标应用的辅助功能接口不可用，请检查授权",
                _ => "读取目标输入框失败，请重新定位输入光标后开始",
            };
            return format!("[focus] {reason}（AX {status}）；结果保留在面板。");
        }
        let detail = match self {
            Self::Accessibility => {
                "当前版本的辅助功能授权未生效。请在系统设置 → 隐私与安全性 → 辅助功能中重新授权当前 VoicePort。"
            }
            Self::Application => "请先回到要输入文字的应用，点好光标，再按全局快捷键开始。",
            Self::SecureInput | Self::Sensitive => "当前处于安全输入或密码字段，已停止自动输入。",
            Self::MainThread => "自动输入必须在主线程执行；结果保留在面板。",
            Self::Focus => "无法确认原应用的输入焦点；结果保留在面板。",
            Self::FocusApplicationChanged => {
                "前台应用已改变，已停止自动输入；请回到目标输入框后重新开始。"
            }
            Self::MenuRestoreExpired => {
                "菜单返回原输入位置已超时，已停止自动输入；结果保留在面板。"
            }
            Self::FocusElementChanged => "焦点输入框已改变，已停止自动输入；请重新开始听写。",
            Self::AcceptanceTarget => "无法验证专用验收窗口和输入框的 AX 实例标识。",
            Self::AcceptanceEmpty => "验收要求输入框返回零字符、空正文和零选区。",
            Self::Role | Self::Disabled | Self::Writable => {
                "原控件未确认支持文字输入；结果保留在面板。"
            }
            Self::Content | Self::Selection => {
                "无法安全读取原输入框的文字或光标位置；结果保留在面板。"
            }
            Self::Monitor => "无法监测用户输入，已停止自动输入；结果保留在面板。",
            Self::DraftUnavailable => "无法确认当前 Orca 的受保护输入连接，完整结果保留在面板。",
            Self::DraftExpired => "原 Orca 终端的五分钟绑定已到期，完整结果保留在面板。",
            Self::DraftRefused => "Orca 拒绝了对原终端的输入，完整结果保留在面板。",
            Self::DraftUnknown => "Orca 输入结果未知，请检查原终端。完整结果保留在面板。",
            Self::ReadbackTimeout => {
                "目标输入框未及时确认本次文字更新，已停止后续输入；请检查输入框和结果面板。"
            }
            Self::Menu => {
                "微信当前没有可用的“编辑 → 粘贴”入口；请确认已点进聊天输入框，文字保留在面板。"
            }
            Self::Clipboard => "无法准备粘贴文字，已停止自动粘贴；文字保留在面板。",
            Self::ClipboardChanged => {
                "剪贴板已被其他操作更新，已停止后续粘贴以保留当前剪贴板；文字保留在面板。"
            }
            Self::ModifiersHeld => {
                "快捷键修饰键尚未松开，已停止自动输入；请松开按键后检查已有文字，完整结果保留在面板。"
            }
            Self::PasteRequest => {
                "未确认原输入位置的粘贴请求，未自动重试；请检查输入框，文字保留在面板。"
            }
            _ => "原输入框、光标、文字或终端输入已改变，已停止自动写入；结果保留在面板。",
        };
        format!("[{}] {}", self.stage(), detail)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRange {
    pub location: usize,
    pub length: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub text: String,
    pub selection: TextRange,
}

impl Snapshot {
    pub(super) fn compared_with(&self, before: &Self) -> SnapshotComparison {
        match (self.text == before.text, self.selection == before.selection) {
            (true, true) => SnapshotComparison::Unchanged,
            (true, false) => SnapshotComparison::SelectionChanged,
            (false, true) => SnapshotComparison::TextChanged,
            (false, false) => SnapshotComparison::TextAndSelectionChanged,
        }
    }
}

/// Application metadata bound at an explicit start action, never field contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationTarget {
    pub pid: i32,
    pub bundle: String,
}

pub(crate) fn verify_application(
    expected: Option<&ApplicationTarget>,
    pid: i32,
    bundle: &str,
) -> Result<(), Failure> {
    if expected.is_some_and(|target| target.pid != pid || target.bundle != bundle) {
        return Err(Failure::FocusApplicationChanged);
    }
    Ok(())
}

/// Offsets are UTF-16, but returned offsets are UTF-8 scalar boundaries. Reject
/// overflow and surrogate splits rather than repairing malformed AX snapshots.
pub fn byte_range(text: &str, range: TextRange) -> Option<Range<usize>> {
    let end = range.location.checked_add(range.length)?;
    let mut units = 0;
    let mut start_byte = None;
    for (byte, ch) in text.char_indices() {
        if units == range.location {
            start_byte = Some(byte);
        }
        if units == end {
            return Some(start_byte?..byte);
        }
        units += ch.len_utf16();
        if units > end {
            return None;
        }
    }
    if units == range.location {
        start_byte = Some(text.len());
    }
    (units == end).then_some(start_byte?..text.len())
}

/// Foundation's control set includes Unicode categories Cc AND Cf. Rust's
/// is_control covers only Cc. Keep Cf classification deterministic here so the
/// state machine does not call any native boundary (including in tests).
fn control(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
        0x00ad | 0x0600..=0x0605 | 0x061c | 0x06dd | 0x070f |
        0x0890..=0x0891 | 0x08e2 | 0x180e | 0x200b..=0x200f |
        0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f |
        0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd |
        0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a |
        0xe0001 | 0xe0020..=0xe007f)
}

/// Match Swift Character-based sanitization, including CRLF as one space and
/// an entire grapheme containing a control scalar as one space.
pub fn automatic(text: &str) -> String {
    text.graphemes(true)
        .map(|g| {
            if g.chars()
                .any(|c| control(c) || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                " "
            } else {
                g
            }
        })
        .collect()
}

/// Maximum tested end-to-end size of a single Quartz write into Orca xterm.
pub(super) const XTERM_MAX_UTF16: usize = 1_451;

/// Terminal input must never turn a line break or control into a key action.
/// Keep the joiners used by emoji and shaping within otherwise printable text.
pub(super) fn xterm_text(text: &str) -> String {
    text.graphemes(true)
        .map(|grapheme| {
            if grapheme.chars().any(|ch| {
                (control(ch) && !matches!(ch, '\u{200c}' | '\u{200d}'))
                    || matches!(ch, '\u{2028}' | '\u{2029}')
            }) {
                " "
            } else {
                grapheme
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplacementFailure {
    /// The target rejected the replacement before any native setter or event.
    BeforeWrite(Failure),
    /// A native setter or event was attempted and may have changed the target.
    Uncertain(Failure),
}

pub trait Target {
    /// Cached classification and snapshot comparison only. Never query the UI.
    fn route(&self) -> Option<DeliveryRoute> {
        None
    }
    fn comparison(&self) -> Option<SnapshotComparison> {
        None
    }
    fn read(&mut self) -> Result<Snapshot, Failure>;
    /// Before starting a keyboard chunk, observe bounded prerequisites without
    /// writing. False leaves that chunk queued for a later main-loop turn.
    fn ready(&mut self) -> Result<bool, Failure> {
        Ok(true)
    }
    /// Recheck the exact snapshot immediately before writing. Report a known
    /// rejection only before crossing any mutating boundary.
    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure>;
    /// Observe the one submitted replacement. False means it is still settling;
    /// implementations must bound that wait and never resubmit an uncertain write.
    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        if self.read()? == *expected {
            Ok(true)
        } else {
            Err(Failure::Ownership)
        }
    }
    /// Discard unfinished follow-up steps without writing or retrying.
    fn abandon(&mut self) {}
}

impl<T: Target + ?Sized> Target for Box<T> {
    fn route(&self) -> Option<DeliveryRoute> {
        (**self).route()
    }
    fn comparison(&self) -> Option<SnapshotComparison> {
        (**self).comparison()
    }
    fn read(&mut self) -> Result<Snapshot, Failure> {
        (**self).read()
    }
    fn ready(&mut self) -> Result<bool, Failure> {
        (**self).ready()
    }
    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), ReplacementFailure> {
        (**self).replace(range, text, expected)
    }
    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        (**self).confirm(expected)
    }
    fn abandon(&mut self) {
        (**self).abandon();
    }
}

fn submit_replacement<T: Target>(
    receipt: &mut DeliveryReceipt,
    target: &mut T,
    range: TextRange,
    text: &str,
    expected: &Snapshot,
) -> Result<(), Failure> {
    let previous = *receipt;
    receipt.attempting();
    match target.replace(range, text, expected) {
        Ok(()) => {
            receipt.submitted(true);
            Ok(())
        }
        Err(ReplacementFailure::BeforeWrite(failure)) => {
            *receipt = previous;
            Err(failure)
        }
        Err(ReplacementFailure::Uncertain(failure)) => Err(failure),
    }
}

struct PendingSpan {
    next: Snapshot,
    owned: TextRange,
    final_text: bool,
}

pub struct OwnedSpan<T: Target> {
    target: T,
    expected: Snapshot,
    original: String,
    owned: TextRange,
    changed: bool,
    ended: bool,
    failure: Option<Failure>,
    receipt: DeliveryReceipt,
    pending: Option<PendingSpan>,
    queued: Option<(String, bool)>,
    cancel_requested: bool,
}

impl<T: Target> OwnedSpan<T> {
    pub(super) fn original(&self) -> &str {
        &self.original
    }

    pub fn capture(mut target: T) -> Result<Self, Failure> {
        let expected = target.read()?;
        if expected.text.encode_utf16().count() > MAX_FIELD {
            return Err(Failure::Content);
        }
        let bytes = byte_range(&expected.text, expected.selection).ok_or(Failure::Selection)?;
        let original = expected.text[bytes].to_owned();
        Ok(Self {
            owned: expected.selection,
            target,
            expected,
            original,
            changed: false,
            ended: false,
            failure: None,
            receipt: DeliveryReceipt::default(),
            pending: None,
            queued: None,
            cancel_requested: false,
        })
    }

    fn check(&mut self) -> Result<(), Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Err(Failure::Ended);
        }
        if self.target.read()? != self.expected {
            return Err(Failure::Ownership);
        }
        Ok(())
    }

    pub fn update(&mut self, raw: &str, final_text: bool) -> Result<(), Failure> {
        let result = (|| {
            if let Some(failure) = self.failure {
                return Err(failure);
            }
            if self.ended || self.cancel_requested {
                return Err(Failure::Ended);
            }
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.final_text)
                || (!final_text && self.queued.as_ref().is_some_and(|(_, final_)| *final_))
            {
                return Ok(());
            }
            if raw.encode_utf16().count() > MAX_TEXT {
                return Err(Failure::Content);
            }
            if self.pending.is_some() {
                self.poll_inner()?;
                if self.pending.is_some() {
                    if !self.queued.as_ref().is_some_and(|(_, final_)| *final_) || final_text {
                        self.queued = Some((raw.to_owned(), final_text));
                    }
                    return Ok(());
                }
            }
            self.update_inner(raw, final_text)
        })();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    fn update_inner(&mut self, raw: &str, final_text: bool) -> Result<(), Failure> {
        self.check()?;
        // Bound the raw input as well, before allocating segmentation output.
        if raw.encode_utf16().count() > MAX_TEXT {
            return Err(Failure::Content);
        }
        if !self.changed && raw.trim().is_empty() {
            self.ended = final_text;
            return Ok(());
        }
        let text = automatic(raw);
        let bytes = byte_range(&self.expected.text, self.owned).ok_or(Failure::Selection)?;
        if self.changed && self.expected.text[bytes.clone()] == text {
            self.ended = final_text;
            if final_text {
                self.receipt.finish();
            }
            return Ok(());
        }
        let mut next_text = self.expected.text.clone();
        next_text.replace_range(bytes, &text);
        if next_text.encode_utf16().count() > MAX_FIELD {
            return Err(Failure::Content);
        }
        let owned = TextRange {
            location: self.owned.location,
            length: text.encode_utf16().count(),
        };
        let next = Snapshot {
            text: next_text,
            selection: TextRange {
                location: owned.location + owned.length,
                length: 0,
            },
        };
        // An empty initial preview must not send a synthetic edit to an editor.
        if next == self.expected {
            self.owned = owned;
            self.ended = final_text;
            if final_text {
                self.receipt.finish();
            }
            return Ok(());
        }
        submit_replacement(
            &mut self.receipt,
            &mut self.target,
            self.owned,
            &text,
            &self.expected,
        )?;
        self.pending = Some(PendingSpan {
            next,
            owned,
            final_text,
        });
        self.poll_inner()?;
        Ok(())
    }

    fn fail(&mut self, failure: Failure) {
        self.receipt.stop();
        self.failure = Some(failure);
        self.pending = None;
        self.queued = None;
        self.target.abandon();
    }

    fn poll_inner(&mut self) -> Result<bool, Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if let Some(pending) = &self.pending {
            if !self.target.confirm(&pending.next)? {
                return Ok(false);
            }
            self.receipt.confirmed();
            let pending = self.pending.take().expect("confirmed pending span");
            self.expected = pending.next;
            self.owned = pending.owned;
            self.changed = true;
            self.ended = pending.final_text;
            if self.ended {
                self.queued = None;
            }
        }
        if !self.ended
            && let Some((text, final_text)) = self.queued.take()
        {
            self.update_inner(&text, final_text)?;
        }
        if self.ended {
            self.receipt.finish();
        }
        Ok(self.ended && !self.has_pending())
    }

    pub fn poll(&mut self) -> Result<bool, Failure> {
        let result = self.poll_inner();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn receipt(&self) -> DeliveryReceipt {
        self.receipt
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some() || self.queued.is_some()
    }

    pub fn is_restoring(&self) -> bool {
        self.cancel_requested
    }

    /// Finish accepted preview work after transcription failure, without taking
    /// another source of text or restoring any unconfirmed editor contents.
    pub fn seal(&mut self) {
        if let Some((_, final_text)) = &mut self.queued {
            *final_text = true;
        } else if let Some(pending) = &mut self.pending {
            pending.final_text = true;
        } else {
            self.ended = true;
            self.receipt.finish();
        }
    }

    pub fn cancel(&mut self) -> Result<(), Failure> {
        if self.cancel_requested {
            return Ok(());
        }
        self.cancel_requested = true;
        self.receipt.stop();
        if self.has_pending() {
            // The submitted edit may already have taken effect. Stop follow-up
            // writes and preserve it rather than guessing what to undo.
            self.target.abandon();
            self.pending = None;
            self.queued = None;
            self.ended = true;
            return Ok(());
        }
        if !self.changed || self.ended {
            self.ended = true;
            return Ok(());
        }
        let result = self.check().and_then(|()| {
            let bytes = byte_range(&self.expected.text, self.owned).ok_or(Failure::Selection)?;
            let mut next = self.expected.clone();
            next.text.replace_range(bytes, &self.original);
            let owned = TextRange {
                location: self.owned.location,
                length: self.original.encode_utf16().count(),
            };
            next.selection = TextRange {
                location: owned.location + owned.length,
                length: 0,
            };
            submit_replacement(
                &mut self.receipt,
                &mut self.target,
                self.owned,
                &self.original,
                &self.expected,
            )?;
            self.pending = Some(PendingSpan {
                next,
                owned,
                final_text: true,
            });
            self.poll_inner().map(|_| ())
        });
        if let Err(failure) = result {
            self.ended = true;
            self.fail(failure);
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardPacing {
    Chunked,
    /// Retained for scalar-state regression tests and compatibility
    /// comparisons; production keyboard routes now select `Chunked`.
    Scalar,
}

impl KeyboardPacing {
    fn chunks(self, text: &str) -> Vec<&str> {
        match self {
            Self::Chunked => unicode_chunks(text),
            Self::Scalar => text
                .char_indices()
                .map(|(byte, ch)| &text[byte..byte + ch.len_utf8()])
                .collect(),
        }
    }
}

/// Final-only, bounded character input. Every chunk must be acknowledged before
/// the next one is submitted; uncertain input is never repeated or undone.
pub struct ChunkedInput<T: Target> {
    target: T,
    expected: Snapshot,
    pending: Option<Snapshot>,
    queue: std::collections::VecDeque<String>,
    submitted: bool,
    ended: bool,
    failure: Option<Failure>,
    last_check: DeliveryCheck,
    receipt: DeliveryReceipt,
    pub(super) progress: DeliveryProgress,
    pub(super) payload_digest: Option<ring::digest::Digest>,
    pacing: KeyboardPacing,
}

impl<T: Target> ChunkedInput<T> {
    pub fn capture(target: T) -> Result<Self, Failure> {
        Self::capture_with_pacing(target, KeyboardPacing::Chunked)
    }

    pub fn capture_with_pacing(mut target: T, pacing: KeyboardPacing) -> Result<Self, Failure> {
        let expected = target.read()?;
        if expected.text.encode_utf16().count() > MAX_FIELD {
            return Err(Failure::Content);
        }
        byte_range(&expected.text, expected.selection).ok_or(Failure::Selection)?;
        Ok(Self {
            target,
            expected,
            pending: None,
            queue: Default::default(),
            submitted: false,
            ended: false,
            failure: None,
            last_check: DeliveryCheck::Unknown,
            receipt: DeliveryReceipt::default(),
            progress: DeliveryProgress {
                confirmed_utf16: Some(0),
                ..Default::default()
            },
            payload_digest: None,
            pacing,
        })
    }

    pub(super) fn last_check(&self) -> DeliveryCheck {
        self.last_check
    }

    fn check(&mut self) -> Result<(), Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Err(Failure::Ended);
        }
        self.last_check = DeliveryCheck::PreWrite;
        self.progress.comparison = None;
        let current = self.target.read()?;
        if current != self.expected {
            self.progress.comparison = Some(current.compared_with(&self.expected));
            return Err(Failure::Ownership);
        }
        Ok(())
    }

    pub fn verify(&mut self) -> Result<(), Failure> {
        if self.submitted {
            return Err(self.failure.unwrap_or(Failure::Ended));
        }
        let result = self.check();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn submit(&mut self, raw: &str) -> Result<(), Failure> {
        self.enqueue(raw)?;
        self.poll().map(|_| ())
    }

    pub(super) fn enqueue(&mut self, raw: &str) -> Result<(), Failure> {
        if self.submitted || self.ended {
            return Err(self.failure.unwrap_or(Failure::Ended));
        }
        self.last_check = DeliveryCheck::Unknown;
        let result = (|| {
            if raw.encode_utf16().count() > MAX_TEXT {
                return Err(Failure::Content);
            }
            self.verify()?;
            self.last_check = DeliveryCheck::Unknown;
            let text = automatic(raw);
            let units = text.encode_utf16().count();
            self.progress.expected_utf16 = Some(units);
            let total = self
                .expected
                .text
                .encode_utf16()
                .count()
                .checked_sub(self.expected.selection.length)
                .and_then(|n| n.checked_add(units))
                .ok_or(Failure::Content)?;
            if total > MAX_FIELD {
                return Err(Failure::Content);
            }
            // Bind the actual keyboard payload before the first submission.
            self.payload_digest =
                Some(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()));
            self.queue
                .extend(self.pacing.chunks(&text).into_iter().map(str::to_owned));
            self.submitted = true;
            self.receipt.waiting();
            Ok(())
        })();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    fn fail(&mut self, failure: Failure) {
        self.receipt.stop();
        self.failure = Some(failure);
        self.end();
    }

    fn poll_inner(&mut self) -> Result<bool, Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Ok(true);
        }
        if !self.submitted {
            return Ok(false);
        }
        if let Some(next) = &self.pending {
            self.last_check = DeliveryCheck::Readback;
            let result = self.target.confirm(next);
            self.progress.comparison = self.target.comparison();
            if !result? {
                return Ok(false);
            }
            self.expected = self.pending.take().expect("confirmed chunk");
            self.receipt.confirmed();
            // The next chunk cannot start until every prior one matched.
            self.progress.confirmed_utf16 = Some(self.progress.submitted_utf16);
            self.progress.comparison = Some(SnapshotComparison::Matched);
        }
        if self.queue.is_empty() {
            self.receipt.finish();
            self.ended = true;
            return Ok(true);
        }
        // Preserve the exact next chunk while a native precondition settles.
        // Check ownership on every waiting turn, including after partial input.
        self.check()?;
        self.last_check = DeliveryCheck::Readiness;
        if !self.target.ready()? {
            self.receipt.waiting();
            return Ok(false);
        }
        let chunk = self.queue.pop_front().expect("checked next chunk");
        let selection = self.expected.selection;
        let bytes = byte_range(&self.expected.text, selection).ok_or(Failure::Selection)?;
        let mut next = self.expected.clone();
        next.text.replace_range(bytes, &chunk);
        let units = chunk.encode_utf16().count();
        next.selection = TextRange {
            location: selection.location + units,
            length: 0,
        };
        self.last_check = DeliveryCheck::Submission;
        submit_replacement(
            &mut self.receipt,
            &mut self.target,
            selection,
            &chunk,
            &self.expected,
        )
        .inspect_err(|_| self.progress.comparison = self.target.comparison())?;
        self.progress.submitted_utf16 += units;
        self.pending = Some(next);
        Ok(false)
    }

    pub fn poll(&mut self) -> Result<bool, Failure> {
        let result = self.poll_inner();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn receipt(&self) -> DeliveryReceipt {
        self.receipt
    }

    pub fn has_pending(&self) -> bool {
        self.submitted && !self.ended && self.failure.is_none()
    }

    pub(super) fn single_chunk_readback_pending(&self) -> bool {
        self.pending.is_some() && self.queue.is_empty() && self.receipt.submitted_operations == 1
    }

    pub fn end(&mut self) {
        self.receipt.stop();
        self.target.abandon();
        self.pending = None;
        self.queue.clear();
        self.ended = true;
    }
}

/// Window-bound final paste. It never claims field-text acknowledgement.
pub trait PasteTarget {
    fn capture_evidence(&self) -> Option<ClipboardCapture> {
        None
    }
    fn check(&mut self) -> Result<(), Failure>;
    fn prepare(&mut self, text: &str) -> Result<(), Failure>;
    fn ready(&mut self) -> Result<bool, Failure>;
    /// Distinguish final guard refusal from a possibly dispatched paste.
    fn paste(&mut self) -> Result<(), ReplacementFailure>;
    fn abandon(&mut self);
}

impl<T: PasteTarget + ?Sized> PasteTarget for Box<T> {
    fn capture_evidence(&self) -> Option<ClipboardCapture> {
        (**self).capture_evidence()
    }

    fn check(&mut self) -> Result<(), Failure> {
        (**self).check()
    }
    fn prepare(&mut self, text: &str) -> Result<(), Failure> {
        (**self).prepare(text)
    }
    fn ready(&mut self) -> Result<bool, Failure> {
        (**self).ready()
    }
    fn paste(&mut self) -> Result<(), ReplacementFailure> {
        (**self).paste()
    }
    fn abandon(&mut self) {
        (**self).abandon();
    }
}

pub struct MenuPaste<T: PasteTarget> {
    target: T,
    submitted: bool,
    pending: bool,
    ended: bool,
    requested: bool,
    failure: Option<Failure>,
    receipt: DeliveryReceipt,
}

impl<T: PasteTarget> MenuPaste<T> {
    pub fn capture(mut target: T) -> Result<Self, Failure> {
        target.check()?;
        Ok(Self {
            target,
            submitted: false,
            pending: false,
            ended: false,
            requested: false,
            failure: None,
            receipt: DeliveryReceipt::default(),
        })
    }

    pub(crate) fn capture_evidence(&self) -> Option<ClipboardCapture> {
        self.target.capture_evidence()
    }

    fn check(&mut self) -> Result<(), Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Err(Failure::Ended);
        }
        self.target.check()
    }

    fn fail(&mut self, failure: Failure) {
        self.receipt.stop();
        self.failure = Some(failure);
        self.end();
    }

    pub fn verify(&mut self) -> Result<(), Failure> {
        let result = self.check();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn submit(&mut self, raw: &str) -> Result<(), Failure> {
        if self.submitted || self.ended {
            return Err(self.failure.unwrap_or(Failure::Ended));
        }
        self.submitted = true;
        let result = (|| {
            self.check()?;
            if raw.encode_utf16().count() > MAX_TEXT {
                return Err(Failure::Content);
            }
            let text = automatic(raw);
            if text.is_empty() {
                self.ended = true;
                return Ok(());
            }
            // prepare may partly succeed (clipboard ownership or menu opening).
            // Mark submission first and never call it again after any error.
            self.target.prepare(&text)?;
            self.receipt.waiting();
            self.pending = true;
            Ok(())
        })();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn poll(&mut self) -> Result<bool, Failure> {
        let result = (|| {
            if let Some(failure) = self.failure {
                return Err(failure);
            }
            if self.ended {
                return Ok(true);
            }
            if !self.pending {
                return Ok(false);
            }
            self.check()?;
            if !self.target.ready()? {
                return Ok(false);
            }
            match self.target.paste() {
                Ok(()) => self.receipt.submitted(false),
                Err(ReplacementFailure::BeforeWrite(failure)) => return Err(failure),
                Err(ReplacementFailure::Uncertain(failure)) => {
                    self.receipt.attempting();
                    return Err(failure);
                }
            }
            self.requested = true;
            self.ended = true;
            self.pending = false;
            Ok(true)
        })();
        if let Err(failure) = result {
            self.fail(failure);
        }
        result
    }

    pub fn receipt(&self) -> DeliveryReceipt {
        self.receipt
    }

    pub fn has_pending(&self) -> bool {
        self.pending && !self.ended && self.failure.is_none()
    }
    pub fn requested(&self) -> bool {
        self.requested
    }
    pub fn end(&mut self) {
        self.receipt.stop();
        self.target.abandon();
        self.pending = false;
        self.ended = true;
    }
}

pub trait TerminalTarget {
    /// A terminal on this route receives only the final text in one input event.
    fn single_event(&self) -> bool {
        false
    }
    /// Ambiguous inputs may receive the final result only, never a preview.
    fn allows_preview(&self) -> bool {
        true
    }
    /// Cached evidence only. Never query the UI for a trace.
    fn route(&self) -> Option<DeliveryRoute> {
        None
    }
    fn failed_comparison(&self) -> Option<(SnapshotComparison, Option<usize>)> {
        None
    }
    /// Includes exact app/element, permissions, monitor and user input checks.
    fn current(&mut self) -> Result<(), Failure>;
    /// A toggle press accepted for this recording, before final delivery.
    fn confirm_stop(&mut self, _at: std::time::Instant) {}
    /// Validate a final result before it enters the dispatch queue.
    fn prepare_final(&mut self) -> Result<(), Failure> {
        self.current()
    }
    /// Check an idle recording with no text queued for the terminal.
    fn idle(&mut self) -> Result<(), Failure> {
        self.current()
    }
    /// Revalidate and wait if the original insertion point is still settling.
    fn ready(&mut self) -> Result<bool, Failure> {
        self.current()?;
        Ok(true)
    }
    /// Called after readiness resolves the transport for a single final event.
    fn final_event_text(&self, raw: &str) -> Result<String, Failure> {
        quartz_final_text(raw)
    }
    /// Revalidates before dispatch. No Delete or Return events.
    fn post(&mut self, text: &str) -> Result<(), ReplacementFailure>;
    /// Returns false if the one submission is in flight and has no receipt yet.
    fn start_submission(&mut self, text: &str) -> Result<bool, ReplacementFailure> {
        self.post(text).map(|()| true)
    }
    fn poll_submission(&mut self) -> Result<bool, ReplacementFailure> {
        Err(ReplacementFailure::Uncertain(Failure::Write))
    }
    fn end(&mut self);
}

pub(super) fn quartz_final_text(raw: &str) -> Result<String, Failure> {
    let text = xterm_text(raw);
    if text.encode_utf16().count() > XTERM_MAX_UTF16 {
        return Err(Failure::Content);
    }
    Ok(text)
}

impl<T: TerminalTarget + ?Sized> TerminalTarget for Box<T> {
    fn single_event(&self) -> bool {
        (**self).single_event()
    }
    fn allows_preview(&self) -> bool {
        (**self).allows_preview()
    }
    fn route(&self) -> Option<DeliveryRoute> {
        (**self).route()
    }
    fn failed_comparison(&self) -> Option<(SnapshotComparison, Option<usize>)> {
        (**self).failed_comparison()
    }
    fn current(&mut self) -> Result<(), Failure> {
        (**self).current()
    }
    fn confirm_stop(&mut self, at: std::time::Instant) {
        (**self).confirm_stop(at);
    }
    fn prepare_final(&mut self) -> Result<(), Failure> {
        (**self).prepare_final()
    }
    fn idle(&mut self) -> Result<(), Failure> {
        (**self).idle()
    }
    fn ready(&mut self) -> Result<bool, Failure> {
        (**self).ready()
    }
    fn final_event_text(&self, raw: &str) -> Result<String, Failure> {
        (**self).final_event_text(raw)
    }
    fn post(&mut self, text: &str) -> Result<(), ReplacementFailure> {
        (**self).post(text)
    }
    fn start_submission(&mut self, text: &str) -> Result<bool, ReplacementFailure> {
        (**self).start_submission(text)
    }
    fn poll_submission(&mut self) -> Result<bool, ReplacementFailure> {
        (**self).poll_submission()
    }
    fn end(&mut self) {
        (**self).end();
    }
}

pub struct Terminal<T: TerminalTarget> {
    target: T,
    previous: String,
    committed: String,
    pending: std::collections::VecDeque<String>,
    in_flight_utf16: Option<usize>,
    finalizing: bool,
    ended: bool,
    failure: Option<Failure>,
    receipt: DeliveryReceipt,
    pub(super) progress: DeliveryProgress,
    pub(super) last_check: DeliveryCheck,
}

impl<T: TerminalTarget> Terminal<T> {
    pub fn capture(mut target: T) -> Result<Self, Failure> {
        target.current()?;
        Ok(Self {
            target,
            previous: String::new(),
            committed: String::new(),
            pending: std::collections::VecDeque::new(),
            in_flight_utf16: None,
            finalizing: false,
            ended: false,
            failure: None,
            receipt: DeliveryReceipt::default(),
            progress: DeliveryProgress::default(),
            last_check: DeliveryCheck::PreWrite,
        })
    }

    fn check(&mut self) -> Result<(), Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Err(Failure::Ended);
        }
        self.target.current()
    }

    pub(super) fn allows_preview(&self) -> bool {
        !self.target.single_event() && self.target.allows_preview()
    }

    fn append(&mut self, candidate: &str) -> Result<(), Failure> {
        let suffix = candidate
            .strip_prefix(&self.committed)
            .ok_or(Failure::Revision)?;
        // Queue only. Native monitors must get an event-loop turn between
        // bounded posts, rather than starving while a large result is typed.
        self.pending
            .extend(unicode_chunks(suffix).into_iter().map(str::to_owned));
        self.committed = candidate.to_owned();
        Ok(())
    }

    pub fn update(&mut self, raw: &str, final_text: bool) -> Result<(), Failure> {
        // Late recognition callbacks must not cancel a valid final queue.
        if self.finalizing || self.ended {
            return Err(self.failure.unwrap_or(Failure::Ended));
        }
        let result = (|| {
            if !final_text && self.target.single_event() {
                // The menu panel may temporarily own focus during recording.
                return self.target.idle();
            }
            if final_text {
                self.target.prepare_final()?;
            } else {
                self.check()?;
            }
            if raw.encode_utf16().count() > MAX_TEXT {
                return Err(Failure::Content);
            }
            if !final_text && !self.allows_preview() {
                // Do not retain a local candidate for flush() at Stop either.
                return Ok(());
            }
            if self.target.single_event() {
                self.committed = raw.to_owned();
                if !raw.is_empty() {
                    self.pending.push_back(raw.to_owned());
                }
                return Ok(());
            }
            let text = automatic(raw);
            let stable = if final_text {
                text.clone()
            } else {
                self.previous
                    .graphemes(true)
                    .zip(text.graphemes(true))
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a)
                    .collect()
            };
            self.previous = text;
            self.append(&stable)
        })();
        if let Err(failure) = result {
            self.failure = Some(failure);
            self.end();
        }
        if final_text && result.is_ok() {
            // Include stable preview prefixes, even those already posted.
            self.progress.expected_utf16 = Some(self.committed.encode_utf16().count());
            self.seal();
        }
        result
    }

    pub fn flush(&mut self) -> Result<(), Failure> {
        let result = self
            .check()
            .and_then(|()| self.append(&self.previous.clone()));
        if let Err(failure) = result {
            self.failure = Some(failure);
            self.end();
        }
        result
    }

    pub fn receipt(&self) -> DeliveryReceipt {
        self.receipt
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.in_flight_utf16.is_some()
    }

    pub(super) fn confirm_stop(&mut self, at: std::time::Instant) {
        if !self.finalizing && !self.ended && self.pending.is_empty() {
            self.target.confirm_stop(at);
        }
    }

    /// Stop accepting new candidates but finish already accepted local text.
    pub fn seal(&mut self) {
        self.finalizing = true;
        if !self.has_pending() {
            self.end();
            self.receipt.stopped = false;
        }
    }

    /// Exactly one event chunk per main run-loop turn. Returning true means a
    /// sealed queue has finished and its native monitor has been removed.
    pub fn poll(&mut self) -> Result<bool, Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.ended {
            return Ok(true);
        }
        let result = (|| {
            self.last_check = DeliveryCheck::PreWrite;
            if !self.finalizing && self.pending.is_empty() {
                self.target.idle()?;
                return Ok(false);
            }
            if let Some(units) = self.in_flight_utf16 {
                self.last_check = DeliveryCheck::Submission;
                let result = self.target.poll_submission();
                self.observe_submission(result, units)?;
            } else {
                if !self.target.ready()? {
                    return Ok(false);
                }
                if let Some(chunk) = self.pending.pop_front() {
                    let chunk = if self.target.single_event() {
                        let text = self.target.final_event_text(&chunk)?;
                        self.progress.expected_utf16 = Some(text.encode_utf16().count());
                        text
                    } else {
                        chunk
                    };
                    if !chunk.is_empty() {
                        let result = self.target.start_submission(&chunk);
                        self.observe_submission(result, chunk.encode_utf16().count())?;
                    }
                }
            }
            if self.finalizing && !self.has_pending() {
                self.end();
                self.receipt.stopped = false;
                return Ok(true);
            }
            Ok(false)
        })();
        if let Err(failure) = result {
            self.failure = Some(failure);
            self.end();
        }
        result
    }

    fn observe_submission(
        &mut self,
        result: Result<bool, ReplacementFailure>,
        units: usize,
    ) -> Result<(), Failure> {
        match result {
            Ok(true) => {
                self.last_check = DeliveryCheck::Submission;
                self.in_flight_utf16 = None;
                self.receipt.submitted(false);
                self.progress.submitted_utf16 += units;
                if !self.pending.is_empty() {
                    self.receipt.state = DeliveryState::PartiallySent;
                }
            }
            Ok(false) => {
                self.last_check = DeliveryCheck::Submission;
                self.in_flight_utf16 = Some(units);
                self.receipt.attempting();
            }
            Err(ReplacementFailure::BeforeWrite(failure)) => {
                if self.in_flight_utf16.take().is_some() {
                    self.receipt.waiting();
                }
                return Err(failure);
            }
            Err(ReplacementFailure::Uncertain(failure)) => {
                self.last_check = DeliveryCheck::Submission;
                self.receipt.attempting();
                return Err(failure);
            }
        }
        Ok(())
    }

    /// Cancellation discards unsent text; already posted terminal input stays.
    pub fn end(&mut self) {
        self.receipt.stop();
        if self.failure.is_some()
            && let Some((comparison, prefix)) = self.target.failed_comparison()
        {
            self.progress.comparison = Some(comparison);
            self.progress.observed_prefix_utf16 = prefix;
        }
        self.pending.clear();
        self.in_flight_utf16 = None;
        self.ended = true;
        self.target.end();
    }
}

impl<T: TerminalTarget> Drop for Terminal<T> {
    fn drop(&mut self) {
        self.target.end();
    }
}

/// At most 20 UTF-16 units, never split a surrogate pair. A single grapheme can
/// be longer than the transport limit; scalar boundaries are required here.
pub fn unicode_chunks(text: &str) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units + ch.len_utf16() > 20 {
            chunks.push(&text[start..byte]);
            start = byte;
            units = 0;
        }
        units += ch.len_utf16();
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

/// The registered stop chord captured at the start of a delivery session.
/// Modifiers use AppKit event flags, not Carbon registration bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopShortcut {
    pub key_code: u16,
    pub modifiers: u64,
}

/// Only this session's active stop chord and our tagged events are exempt.
pub fn invalidates_input(
    tag: i64,
    key_down: bool,
    key_code: u16,
    modifiers: u64,
    shortcut: Option<StopShortcut>,
) -> bool {
    const SHIFT: u64 = 1 << 17;
    const CONTROL: u64 = 1 << 18;
    const OPTION: u64 = 1 << 19;
    const COMMAND: u64 = 1 << 20;
    let modifiers = modifiers & (SHIFT | CONTROL | OPTION | COMMAND);
    let stop = key_down
        && shortcut.is_some_and(|shortcut| {
            key_code == shortcut.key_code && modifiers == shortcut.modifiers
        });
    tag != EVENT_TAG && !stop
}
