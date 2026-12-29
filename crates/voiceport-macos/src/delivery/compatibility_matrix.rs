//! Post-capture integration coverage using isolated deterministic receivers.
//! Only the OS focus, readback, clipboard and key-event boundaries are faked.
use super::*;
use model::{DeliveryState, KeyboardPacing, Snapshot, TextRange, byte_range};
use std::{cell::RefCell, rc::Rc, time::Instant};

const TEXT: &str = "中🙂";
const BASELINE: &str = "AB";

#[derive(Debug, Clone, Copy)]
pub(crate) enum Surface {
    NativeField,
    WebRichText,
    OrcaComposer,
    Terminal,
    ClipboardFallback,
}

const SURFACES: [Surface; 5] = [
    Surface::NativeField,
    Surface::WebRichText,
    Surface::OrcaComposer,
    Surface::Terminal,
    Surface::ClipboardFallback,
];

pub(crate) struct Field {
    pub(crate) snapshot: Snapshot,
    focused: bool,
    pub(crate) readback_failure: Option<Failure>,
    next_failure: Option<model::ReplacementFailure>,
    ambiguous: bool,
    pub(crate) clipboard: Option<String>,
    pub(crate) writes: Vec<String>,
    pub(crate) first_write: Option<Instant>,
}

impl Field {
    fn replace(&mut self, range: TextRange, text: &str) {
        let bytes = byte_range(&self.snapshot.text, range).unwrap();
        self.snapshot.text.replace_range(bytes, text);
        self.snapshot.selection = TextRange {
            location: range.location + text.encode_utf16().count(),
            length: 0,
        };
        self.writes.push(text.into());
        self.first_write.get_or_insert_with(Instant::now);
    }
}

struct Receiver(Rc<RefCell<Field>>);

impl Receiver {
    fn focused(&self) -> Result<(), Failure> {
        if self.0.borrow().focused {
            Ok(())
        } else {
            Err(Failure::FocusElementChanged)
        }
    }

    fn post(&self, text: &str) -> Result<(), Failure> {
        self.focused()?;
        let mut field = self.0.borrow_mut();
        let selection = field.snapshot.selection;
        field.replace(selection, text);
        // The synthetic receiver applied the event, then lost its transport
        // acknowledgement. The sender must preserve uncertainty and stop.
        if field.ambiguous {
            Err(Failure::Event)
        } else {
            Ok(())
        }
    }
}

impl Target for Receiver {
    fn read(&mut self) -> Result<Snapshot, Failure> {
        self.focused()?;
        Ok(self.0.borrow().snapshot.clone())
    }

    fn replace(
        &mut self,
        range: TextRange,
        text: &str,
        expected: &Snapshot,
    ) -> Result<(), model::ReplacementFailure> {
        if self
            .read()
            .map_err(model::ReplacementFailure::BeforeWrite)?
            != *expected
        {
            return Err(model::ReplacementFailure::BeforeWrite(Failure::Ownership));
        }
        let mut field = self.0.borrow_mut();
        let failure = field.next_failure.take();
        if let Some(error @ model::ReplacementFailure::BeforeWrite(_)) = failure {
            return Err(error);
        }
        field.replace(range, text);
        failure.map_or(Ok(()), Err)
    }

    fn confirm(&mut self, expected: &Snapshot) -> Result<bool, Failure> {
        if let Some(failure) = self.0.borrow().readback_failure {
            return Err(failure);
        }
        if self.0.borrow().ambiguous {
            return Err(Failure::ReadbackTimeout);
        }
        Ok(self.read()? == *expected)
    }
}

impl PasteTarget for Receiver {
    fn check(&mut self) -> Result<(), Failure> {
        self.focused()
    }
    fn prepare(&mut self, text: &str) -> Result<(), Failure> {
        self.0.borrow_mut().clipboard = Some(text.into());
        Ok(())
    }
    fn ready(&mut self) -> Result<bool, Failure> {
        Ok(true)
    }
    fn paste(&mut self) -> Result<(), model::ReplacementFailure> {
        let text = self.0.borrow().clipboard.clone().unwrap();
        Receiver::post(self, &text).map_err(model::ReplacementFailure::Uncertain)
    }
    fn abandon(&mut self) {}
}

impl TerminalTarget for Receiver {
    fn current(&mut self) -> Result<(), Failure> {
        self.focused()
    }
    fn post(&mut self, text: &str) -> Result<(), model::ReplacementFailure> {
        Receiver::post(self, text).map_err(model::ReplacementFailure::Uncertain)
    }
    fn end(&mut self) {}
}

impl Surface {
    fn start(self) -> (Delivery, Rc<RefCell<Field>>) {
        let mut delivery = Delivery::new();
        let (capture, field) = self.capture(BASELINE, 0);
        delivery.accept_capture(capture).unwrap();
        (delivery, field)
    }

    pub(crate) fn bind(
        self,
        delivery: &mut Delivery,
        text: &str,
        length: usize,
    ) -> Rc<RefCell<Field>> {
        let (capture, field) = self.capture(text, length);
        delivery.begin_with_capture(|| Ok(capture)).unwrap();
        field
    }

    fn capture(self, text: &str, length: usize) -> (native::Captured, Rc<RefCell<Field>>) {
        let field = Rc::new(RefCell::new(Field {
            snapshot: Snapshot {
                text: text.into(),
                selection: TextRange {
                    location: 1,
                    length,
                },
            },
            focused: true,
            readback_failure: None,
            next_failure: None,
            ambiguous: false,
            clipboard: None,
            writes: Vec::new(),
            first_write: None,
        }));
        let receiver = Receiver(field.clone());
        let capture = match self {
            Self::NativeField => {
                assert_eq!(
                    native::keyboard_pacing("fixture.native", "AXTextArea", false, false),
                    None
                );
                native::Captured::Ordinary(Box::new(receiver))
            }
            Self::WebRichText => {
                let pacing = native::keyboard_pacing("fixture.web", "AXTextArea", false, true);
                assert_eq!(pacing, Some(KeyboardPacing::Chunked));
                native::Captured::Keyboard(Box::new(receiver), pacing.unwrap())
            }
            Self::OrcaComposer => {
                let pacing =
                    native::keyboard_pacing("com.stablyai.orca", "AXTextArea", false, true);
                assert_eq!(pacing, Some(KeyboardPacing::Chunked));
                native::Captured::Keyboard(Box::new(receiver), pacing.unwrap())
            }
            Self::Terminal => native::Captured::Terminal(Box::new(receiver)),
            Self::ClipboardFallback => native::Captured::ClipboardPaste(Box::new(receiver)),
        };
        (capture, field)
    }
}

#[test]
fn supplement_requires_a_confirmed_prefix_and_an_untouched_suffix() {
    use model::ReplacementFailure::{BeforeWrite, Uncertain};
    for (prefix, tail, allowed) in [
        (format!("{}🙂", "中".repeat(18)), "  e\u{301}尾  ", true),
        ("中".repeat(20), "\u{301}尾", false),
        ("中".repeat(20), "\r\n尾", false),
        ("中".repeat(20), "\n尾", false),
        ("中".repeat(20), "\t尾", false),
    ] {
        let (mut delivery, field) = Surface::OrcaComposer.start();
        let text = format!("{prefix}{tail}");
        delivery.deliver_inner(&text, true);
        assert!(delivery.supplement(&text).is_none());
        field.borrow_mut().next_failure = Some(BeforeWrite(Failure::FocusElementChanged));
        settle(&mut delivery);
        assert_eq!(
            field.borrow().writes.as_slice(),
            std::slice::from_ref(&prefix)
        );
        let split = delivery.supplement(&text);
        assert_eq!(
            split.map(|s| (s.confirmed, s.remaining)),
            allowed.then_some((prefix.as_str(), tail))
        );
        assert!(delivery.supplement(&text.replace('中', "甲")).is_none());
        send_duplicates(&mut delivery);
        assert_eq!(delivery.supplement(&text), split);
        let (fresh, _) = Surface::WebRichText.start();
        assert!(fresh.supplement(&text).is_none());
    }
    let text = format!("{}尾", "中".repeat(20));
    for failure in [Some(Uncertain(Failure::Event)), None] {
        let (mut delivery, field) = Surface::OrcaComposer.start();
        delivery.deliver_inner(&text, true);
        field.borrow_mut().next_failure = failure;
        delivery.poll_captured();
        field.borrow_mut().focused = false;
        settle(&mut delivery);
        assert_eq!(field.borrow().writes.len(), 2);
        assert_eq!(delivery.receipt().confirmed_operations, 1);
        assert_eq!(delivery.receipt().state, DeliveryState::Uncertain);
        assert!(delivery.supplement(&text).is_none());
    }
}

#[test]
fn trace_counts_sanitized_utf16_without_guessing_from_chunks_or_selection() {
    use voiceport_control::trace::SnapshotComparison;
    let raw = format!("{}🙂e\u{301}\r\n尾", "甲".repeat(19));
    for surface in [Surface::WebRichText, Surface::Terminal] {
        let terminal = matches!(surface, Surface::Terminal);
        let (capture, field) = surface.capture("A🙂B", 2);
        let mut delivery = Delivery::new();
        delivery.accept_capture(capture).unwrap();
        let progress = |d: &Delivery| d.trace_observation().progress.unwrap();
        assert_eq!(progress(&delivery).expected_utf16, None);
        delivery.deliver_inner(&raw, true);
        if terminal {
            delivery.poll_captured();
        }
        assert_eq!(progress(&delivery).expected_utf16, Some(25));
        assert_eq!(progress(&delivery).submitted_utf16, 19);
        assert_eq!(
            progress(&delivery).confirmed_utf16,
            (!terminal).then_some(0)
        );
        assert_eq!(progress(&delivery).comparison, None);
        settle(&mut delivery);
        assert_eq!(field.borrow().writes.len(), 2);
        assert_eq!(
            field.borrow().snapshot.text,
            format!("A{}🙂e\u{301} 尾B", "甲".repeat(19))
        );
        assert_eq!(progress(&delivery).submitted_utf16, 25);
        assert_eq!(
            progress(&delivery).confirmed_utf16,
            (!terminal).then_some(25)
        );
        assert_eq!(
            progress(&delivery).comparison,
            (!terminal).then_some(SnapshotComparison::Matched)
        );
        let settled = delivery.trace_observation();
        send_duplicates(&mut delivery);
        assert_eq!(delivery.trace_observation(), settled);
        assert_eq!(field.borrow().writes.len(), 2);
    }
}

#[test]
fn terminal_progress_counts_stable_preview_once_and_preserves_unknown_final() {
    let (mut delivery, field) = Surface::Terminal.start();
    delivery.preview_inner("🙂旧");
    delivery.preview_inner("🙂新");
    delivery.poll_captured();
    let progress = delivery.trace_observation().progress.unwrap();
    assert_eq!(progress.expected_utf16, None);
    assert_eq!(progress.submitted_utf16, 2);
    assert_eq!(progress.confirmed_utf16, None);
    delivery.deliver_inner("🙂新", true);
    settle(&mut delivery);
    let progress = delivery.trace_observation().progress.unwrap();
    assert_eq!(progress.expected_utf16, Some(3));
    assert_eq!(progress.submitted_utf16, 3);
    assert_eq!(field.borrow().writes, ["🙂", "新"]);
}

#[test]
fn idle_terminal_observation_keeps_the_menu_restore_guard() {
    let (mut delivery, field) = Surface::Terminal.start();
    delivery.block_menu_delivery(Failure::MenuRestoreExpired);
    delivery.poll_captured();
    assert!(delivery.original_focus_unavailable());
    assert_eq!(
        delivery.trace_observation().check,
        Some(DeliveryCheck::MenuFocusRestore)
    );
    assert!(field.borrow().writes.is_empty());
}

#[test]
fn trace_distinguishes_keyboard_readback_stops_with_the_same_counts() {
    use voiceport_control::trace::{DeliveryGuard, DeliveryMethod};
    for (failure, guard) in [
        (
            Some(Failure::FocusElementChanged),
            Some(DeliveryGuard::FocusElementChanged),
        ),
        (
            Some(Failure::FocusRead(-25204)),
            Some(DeliveryGuard::FocusReadCannotComplete),
        ),
        (Some(Failure::Focus), Some(DeliveryGuard::FocusUnknown)),
        (
            Some(Failure::ReadbackTimeout),
            Some(DeliveryGuard::Readback),
        ),
        (None, None),
    ] {
        let (mut delivery, field) = Surface::OrcaComposer.start();
        let text = "中".repeat(45);
        delivery.deliver_inner(&text, true);
        delivery.poll_captured();
        assert_eq!(delivery.receipt().submitted_operations, 2);
        assert_eq!(delivery.receipt().confirmed_operations, 1);
        field.borrow_mut().readback_failure = failure;
        settle(&mut delivery);

        let observed = delivery.trace_observation();
        assert_eq!(observed.method, Some(DeliveryMethod::KeyboardFinal));
        assert_eq!(observed.guard, guard);
        assert_eq!(observed.check, guard.map(|_| DeliveryCheck::Readback));
        assert_eq!(observed.receipt.stopped, failure.is_some());
        assert_eq!(
            observed.receipt.state,
            if failure.is_some() {
                DeliveryState::Uncertain
            } else {
                DeliveryState::Confirmed
            }
        );
        assert_eq!(
            observed.receipt.submitted_operations,
            if failure.is_some() { 2 } else { 3 }
        );
        assert_eq!(
            observed.receipt.confirmed_operations,
            if failure.is_some() { 1 } else { 3 }
        );
        assert_eq!(delivery.failure_stage(), failure.map(Failure::stage));
        field.borrow_mut().readback_failure = None;
        let before = field.borrow().writes.clone();
        send_duplicates(&mut delivery);
        assert_eq!(field.borrow().writes, before);
        assert_eq!(delivery.trace_observation(), observed);
    }
}

fn settle(delivery: &mut Delivery) {
    for _ in 0..10 {
        if !delivery.has_pending() {
            return;
        }
        delivery.poll_captured();
    }
    assert!(!delivery.has_pending(), "unexpected pending test receipt");
}

fn send_duplicates(delivery: &mut Delivery) {
    delivery.deliver_inner("重复最终", true);
    delivery.preview_inner("迟到预览");
    settle(delivery);
}

#[test]
fn compatibility_matrix_caret_emoji_and_exactly_one_logical_final() {
    for surface in SURFACES {
        let (mut delivery, field) = surface.start();
        delivery.deliver_inner(TEXT, true);
        send_duplicates(&mut delivery);
        let receipt = delivery.receipt();
        let writes = field.borrow().writes.clone();
        send_duplicates(&mut delivery);
        assert_eq!(receipt, delivery.receipt(), "{surface:?}");
        assert_eq!(
            field.borrow().writes.as_slice(),
            writes.as_slice(),
            "{surface:?}"
        );
        assert_eq!(field.borrow().snapshot.text, "A中🙂B", "{surface:?}");
        assert_eq!(field.borrow().snapshot.selection.location, 4, "{surface:?}");
        let (state, operations) = match surface {
            Surface::Terminal | Surface::ClipboardFallback => (DeliveryState::Submitted, 1),
            _ => (DeliveryState::Confirmed, 1),
        };
        assert_eq!(
            (receipt.state, receipt.submitted_operations, writes.len()),
            (state, operations, operations),
            "{surface:?}"
        );
        if matches!(surface, Surface::OrcaComposer) {
            assert!(field.borrow().clipboard.is_none());
            assert_eq!(receipt.submitted_operations, receipt.confirmed_operations);
        }
        if state == DeliveryState::Submitted {
            assert_eq!(receipt.confirmed_operations, 0, "{surface:?}");
        }
    }
}

#[test]
fn compatibility_matrix_focus_change_refuses_the_final_and_reentry() {
    for surface in SURFACES {
        let (mut delivery, field) = surface.start();
        field.borrow_mut().focused = false;
        delivery.deliver_inner(TEXT, true);
        settle(&mut delivery);
        assert_eq!(delivery.failure_stage(), Some("focus"), "{surface:?}");
        assert_eq!(
            delivery.receipt().state,
            DeliveryState::NotSent,
            "{surface:?}"
        );
        field.borrow_mut().focused = true;
        send_duplicates(&mut delivery);
        assert_eq!(field.borrow().snapshot.text, BASELINE, "{surface:?}");
        assert!(field.borrow().writes.is_empty(), "{surface:?}");
        assert!(field.borrow().clipboard.is_none(), "{surface:?}");
    }
}

#[test]
fn compatibility_matrix_unknown_write_stops_every_transport_without_retry() {
    for surface in SURFACES {
        let (mut delivery, field) = surface.start();
        field.borrow_mut().ambiguous = true;
        delivery.deliver_inner(TEXT, true);
        settle(&mut delivery);
        let receipt = delivery.receipt();
        assert_eq!(receipt.state, DeliveryState::Uncertain, "{surface:?}");
        assert!(receipt.stopped, "{surface:?}");
        let observed = delivery.trace_observation();
        if matches!(surface, Surface::Terminal) {
            assert_eq!(observed.check, Some(DeliveryCheck::Submission));
            assert_eq!(observed.progress.unwrap().submitted_utf16, 0);
            assert_eq!(observed.progress.unwrap().confirmed_utf16, None);
        } else if matches!(surface, Surface::OrcaComposer | Surface::WebRichText) {
            assert_eq!(observed.check, Some(DeliveryCheck::Readback));
            assert_eq!(observed.progress.unwrap().comparison, None);
            assert_eq!(observed.progress.unwrap().confirmed_utf16, Some(0));
        } else {
            assert!(observed.progress.is_none());
        }
        let expected = "A中🙂B";
        assert_eq!(field.borrow().snapshot.text, expected, "{surface:?}");
        assert_eq!(field.borrow().writes.len(), 1, "{surface:?}");
        field.borrow_mut().ambiguous = false;
        send_duplicates(&mut delivery);
        assert_eq!(delivery.receipt(), receipt, "{surface:?}");
        assert_eq!(field.borrow().snapshot.text, expected, "{surface:?}");
        assert_eq!(field.borrow().writes.len(), 1, "{surface:?}");
    }
}

#[test]
fn compatibility_matrix_focus_leaving_during_queued_delivery_stops_remaining_chunks() {
    let (mut delivery, field) = Surface::OrcaComposer.start();
    let first = "中".repeat(20);
    let text = format!("{first}🙂");
    delivery.deliver_inner(&text, true);
    assert!(delivery.has_pending());
    // submit sends the first chunk immediately, then waits for readback.
    assert_eq!(field.borrow().snapshot.text, format!("A{first}B"));
    field.borrow_mut().focused = false;
    settle(&mut delivery);
    assert_eq!(delivery.failure_stage(), Some("focus"));
    assert!(delivery.receipt().stopped);
    field.borrow_mut().focused = true;
    send_duplicates(&mut delivery);
    assert_eq!(field.borrow().writes.as_slice(), [first.as_str()]);
    assert_eq!(field.borrow().snapshot.text, format!("A{first}B"));
}
