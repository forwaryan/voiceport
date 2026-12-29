use super::{
    recovery_model::{CopyOnce, Presentation},
    *,
};
use crate::controller::VisibleTranscript;
use objc2::{Message, rc::Weak};

#[cfg(debug_assertions)]
#[path = "recovery_fixture.rs"]
pub(super) mod fixture;

const TEXT_X: f64 = 24.;
const TEXT_WIDTH: f64 = WIDTH - 2. * TEXT_X;
const BODY_HEIGHT: f64 = 96.;

fn label_height(label: &NSTextField) -> f64 {
    let width = label.frame().size.width;
    label
        .cell()
        .expect("native result label has a text cell")
        .cellSizeForBounds(rect(0., 0., width, f64::MAX))
        .height
        .ceil()
}

fn current_presentation(c: &Controller) -> Option<Presentation> {
    let generation = c.state.generation();
    let has_text = matches!(
        c.visible_transcript,
        Some(VisibleTranscript::Final(origin) | VisibleTranscript::Incomplete(origin))
            if origin == generation
    ) && !c.transcript.trim().is_empty();
    let receipt = c.gui_dictation_receipt()?;
    let mut result = Presentation::from_receipt(c.state.phase, generation, has_text, &receipt)?;
    if result.writeback_recovery {
        result.progress = c.gui_delivery_progress(&receipt);
        result.history_status = Some(if c.dictation_saved(generation) {
            "已保存到最近听写"
        } else {
            "尚未保存到最近听写"
        });
    }
    Some(result)
}

/// Closing the popover clears its AppKit view and text and preserves copy history.
#[derive(Default)]
pub(super) struct ResultCard {
    visible: RefCell<Option<Card>>,
    copy_once: CopyOnce,
    remaining_once: CopyOnce,
    #[cfg(debug_assertions)]
    fixture_pasteboard: OnceCell<Retained<NSPasteboard>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Delegate>]
    pub(super) struct RecoveryActions;
    unsafe impl NSObjectProtocol for RecoveryActions {}
    impl RecoveryActions {
        #[unsafe(method(revealQuickText:))]
        fn reveal_action(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.reveal_quick_result(sender);
            }
        }
        #[unsafe(method(copyQuickText:))]
        fn copy_action(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.copy_quick_recovery(sender);
            }
        }
    }
);

impl RecoveryActions {
    pub(super) fn new(owner: &Delegate) -> Retained<Self> {
        let actions = Self::alloc(owner.mtm()).set_ivars(Weak::from_retained(&owner.retain()));
        unsafe { msg_send![super(actions), init] }
    }
}

struct Card {
    generation: u64,
    expanded: Cell<bool>,
    view: Retained<NSView>,
    surface: Retained<NSBox>,
    title: Retained<NSTextField>,
    delivery: Retained<NSTextField>,
    next: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    show: Retained<NSButton>,
    copy: Retained<NSButton>,
    copy_remaining: Retained<NSButton>,
    feedback: Retained<NSTextField>,
    scroll: Retained<NSScrollView>,
    text: Retained<NSTextView>,
}

impl Card {
    fn new(
        d: &Delegate,
        parent: &NSView,
        target: &RecoveryActions,
        generation: u64,
        attempted: bool,
    ) -> Self {
        let mtm = d.mtm();
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, 0.));
        parent.addSubview(&view);
        let surface = d.surface(&view, rect(12., 4., WIDTH - 24., 0.));
        let title = d.label(&view, "本次转写", rect(TEXT_X, 0., 56., 0.), 12.);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(12.)));
        let status_x = title.frame().max().x + 6.;
        let delivery = d.label(
            &view,
            "",
            rect(status_x, 0., WIDTH - TEXT_X - status_x, 0.),
            12.,
        );
        delivery.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.delivery")));
        let next = d.caption(&view, "", rect(TEXT_X, 0., TEXT_WIDTH, 0.));
        next.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.delivery.next")));
        let detail = d.caption(&view, "", rect(TEXT_X, 0., TEXT_WIDTH, 0.));
        detail.setHidden(true);
        detail.setAccessibilityElement(false);
        let action = |title, selector, id, x, width| {
            let button = panel_button(d, &view, title, selector, rect(x, 8., width, 27.));
            unsafe { button.setTarget(Some(target)) };
            button.setAccessibilityIdentifier(Some(id));
            button
        };
        let copy = action(
            "复制本次文字",
            sel!(copyQuickText:),
            ns_string!("voiceport.quick.copy-recovery"),
            20.,
            106.,
        );
        let copy_remaining = action(
            "复制剩余",
            sel!(copyQuickText:),
            ns_string!("voiceport.quick.copy-remaining"),
            104.,
            86.,
        );
        copy_remaining.setHidden(true);
        let show = action(
            "查看本次文字",
            sel!(revealQuickText:),
            ns_string!("voiceport.quick.show-recovery"),
            130.,
            106.,
        );
        let feedback = d.caption(
            &view,
            if attempted { "已尝试复制" } else { "" },
            rect(238., 10., WIDTH - 258., 16.),
        );
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(TEXT_X, 0., TEXT_WIDTH, BODY_HEIGHT),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setHidden(true);
        let text = crate::app::manual_copy::ManualCopyText::view(
            mtm,
            d,
            voiceport_control::trace::operations::CopyRoute::QuickRecovery,
            rect(0., 0., scroll.contentSize().width, BODY_HEIGHT),
        );
        text.setEditable(false);
        text.setSelectable(true);
        text.setRichText(false);
        text.setDrawsBackground(false);
        text.setVerticallyResizable(true);
        text.setHorizontallyResizable(false);
        // The freshly initialized text view owns its default text container.
        if let Some(container) = unsafe { text.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        text.setFont(Some(&NSFont::systemFontOfSize(13.)));
        text.setTextColor(Some(&NSColor::textColor()));
        text.setTextContainerInset(NSSize::new(4., 4.));
        text.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.recovery-text")));
        text.setAccessibilityLabel(Some(ns_string!("本次转写文字")));
        scroll.setDocumentView(Some(&text));
        view.addSubview(&scroll);
        Self {
            generation,
            expanded: Cell::new(false),
            view,
            surface,
            title,
            delivery,
            next,
            detail,
            show,
            copy,
            copy_remaining,
            feedback,
            scroll,
            text,
        }
    }

    fn update(
        &self,
        result: Presentation,
        unlocked: bool,
        attempted: bool,
        split: Option<crate::writeback::Supplement<'_>>,
    ) {
        let status_changed = set_label_text(&self.delivery, result.status);
        let next_changed = if let Some(split) = split {
            set_label_text(&self.next, &format!("{}\n{}", result.next, split.preview()))
        } else {
            set_label_text(&self.next, result.next)
        };
        let actions_changed = self.copy_remaining.isHidden() == split.is_some();
        if actions_changed {
            self.copy_remaining.setHidden(split.is_none());
            let (copy_width, show_x, feedback) = if split.is_some() {
                (82., 194., rect(TEXT_X, 35., TEXT_WIDTH, 16.))
            } else {
                (106., 130., rect(238., 10., WIDTH - 258., 16.))
            };
            self.copy.setFrameSize(NSSize::new(copy_width, 27.));
            self.show.setFrameOrigin(NSPoint::new(show_x, 8.));
            self.feedback.setFrame(feedback);
        }
        let counts = result
            .writeback_recovery
            .then(|| crate::writeback::writeback_counts(result.delivery, result.progress));
        let detail = [result.reason, counts.as_deref(), result.history_status]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        let detail_changed = set_label_text(&self.detail, &detail);
        if detail_changed {
            self.detail.setHidden(detail.is_empty());
            self.detail.setAccessibilityElement(!detail.is_empty());
            self.detail.setToolTip(
                (!detail.is_empty())
                    .then(|| NSString::from_str(&detail))
                    .as_deref(),
            );
        }
        let title = if result.writeback_recovery {
            "复制全文"
        } else {
            "复制本次文字"
        };
        if self.copy.title().to_string() != title {
            self.copy.setTitle(&NSString::from_str(title));
        }
        if status_changed || next_changed || detail_changed || actions_changed {
            self.layout();
        }
        let actionable = unlocked && result.allows_actions(self.generation);
        set_button_enabled(&self.show, actionable);
        set_button_enabled(&self.copy, actionable && !attempted);
    }

    fn layout(&self) {
        let place = |label: &NSTextField, y, height| {
            let frame = label.frame();
            label.setFrame(rect(frame.origin.x, y, frame.size.width, height));
        };
        // AppKit coordinates grow from the fixed action row toward the heading.
        let mut y = self.copy.frame().max().y.max(self.feedback.frame().max().y) + 1.;
        if !self.detail.isHidden() {
            let height = label_height(&self.detail);
            place(&self.detail, y, height);
            y += height + 1.;
        }
        let next_height = label_height(&self.next);
        place(&self.next, y, next_height);
        y += next_height + 1.;
        let title_height = label_height(&self.title);
        let status_height = label_height(&self.delivery);
        let row_top = y + title_height.max(status_height);
        place(&self.title, row_top - title_height, title_height);
        place(&self.delivery, row_top - status_height, status_height);

        let height = row_top + 6.;
        self.surface
            .setFrameSize(NSSize::new(WIDTH - 24., height - 6.));
        self.scroll
            .setFrameOrigin(NSPoint::new(TEXT_X, height - 4.));
        self.resize();
    }

    fn resize(&self) {
        let height = self.surface.frame().max().y + 2.;
        let height = if self.expanded.get() {
            self.scroll.frame().max().y + 12.
        } else {
            height
        };
        self.view.setFrameSize(NSSize::new(WIDTH, height));
    }

    fn reveal(&self, sender: &NSButton, result: Presentation, text: &str) -> bool {
        if !std::ptr::eq(&*self.show, sender)
            || self.expanded.get()
            || !result.allows_actions(self.generation)
        {
            return false;
        }
        self.expanded.set(true);
        self.text.setString(&NSString::from_str(text));
        self.text.scrollPoint(NSPoint::ZERO);
        self.scroll.setHidden(false);
        self.show.setHidden(true);
        self.resize();
        true
    }

    fn claim_copy(&self, sender: &NSButton, result: Presentation, copy_once: &CopyOnce) -> bool {
        if !std::ptr::eq(&*self.copy, sender) || !copy_once.claim(self.generation, result) {
            return false;
        }
        self.copy.setEnabled(false);
        true
    }

    fn feedback(&self, copied: bool) {
        set_label_text(
            &self.feedback,
            if copied {
                "文字已复制"
            } else {
                "复制失败"
            },
        );
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        self.text.setString(ns_string!(""));
        self.next.setStringValue(ns_string!(""));
        self.view.removeFromSuperview();
    }
}

impl QuickPanel {
    pub(super) fn append_recovery_key_views(&self, controls: &mut Vec<Retained<NSView>>) {
        if let Some(card) = self.recovery.visible.borrow().as_ref() {
            // Keep buttons linked while AppKit skips disabled controls.
            controls.push(card.copy.clone().into_super().into_super());
            if !card.copy_remaining.isHidden() {
                controls.push(card.copy_remaining.clone().into_super().into_super());
            }
            if card.expanded.get() {
                controls.push(card.text.clone().into_super().into_super());
            } else {
                controls.push(card.show.clone().into_super().into_super());
            }
        }
    }

    pub(super) fn clear_recovery(&self) {
        self.recovery.visible.borrow_mut().take();
    }

    pub(super) fn update_recovery(&self, d: &Delegate, c: &Controller, idle: bool) -> f64 {
        self.present_recovery(
            d,
            current_presentation(c).filter(|_| !d.ivars().quitting.get()),
            idle && d.quick_actions_unlocked(),
            c.supplement(),
        )
    }

    fn present_recovery(
        &self,
        d: &Delegate,
        result: Option<Presentation>,
        unlocked: bool,
        split: Option<crate::writeback::Supplement<'_>>,
    ) -> f64 {
        let Some(result) = result else {
            self.clear_recovery();
            return 0.;
        };
        let attempted = self.recovery.copy_once.attempted(result.generation);
        let mut card = self.recovery.visible.borrow_mut();
        if card
            .as_ref()
            .is_none_or(|card| card.generation != result.generation)
        {
            *card = Some(Card::new(
                d,
                &self.recovery_slot,
                &self.recovery_actions,
                result.generation,
                attempted,
            ));
        }
        let card = card.as_ref().unwrap();
        card.update(result, unlocked, attempted, split);
        set_button_enabled(
            &card.copy_remaining,
            split.is_some()
                && unlocked
                && result.allows_actions(card.generation)
                && !self.recovery.remaining_once.attempted(card.generation),
        );
        card.view.frame().size.height
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_recovery(
        &self,
        d: &Delegate,
        reveal: bool,
    ) -> (f64, Retained<NSButton>, Retained<NSButton>) {
        use voiceport_control::{
            DeliveryReceipt, DeliveryState, GuiDictationReceipt, TranscriptionState,
        };

        let result = Presentation::from_receipt(
            Phase::Ready,
            7,
            true,
            &GuiDictationReceipt {
                session: 7,
                generation: 7,
                automatic: true,
                transcription: TranscriptionState::Completed,
                delivery: DeliveryReceipt {
                    state: DeliveryState::Submitted,
                    ..Default::default()
                },
                method: None,
                failure_stage: None,
                block_reason: None,
            },
        )
        .expect("synthetic receipt must be displayable");
        self.present_recovery(d, Some(result), true, None);
        let visible = self.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert_eq!(card.delivery.stringValue().to_string(), result.status);
        if reveal {
            assert!(card.reveal(&card.show, result, "仅供测试的合成文字 · Synthetic result"));
        } else {
            assert!(card.text.string().is_empty());
            assert!(!card.show.isHidden() && !card.copy.isHidden());
            assert!(card.show.isEnabled() && card.copy.isEnabled());
            fixture::check_layout(card, result);
            let guidance = card.next.frame();
            let button = card.copy.frame();
            println!(
                "quick-panel submitted: width_pt={} slot_height_pt={} guidance_to_action_pt={}",
                card.view.frame().size.width,
                card.view.frame().size.height,
                guidance.origin.y - button.origin.y - button.size.height,
            );
        }
        (
            card.view.frame().size.height,
            card.show.clone(),
            card.copy.clone(),
        )
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_recovery_is_empty(&self) -> bool {
        self.recovery.visible.borrow().is_none()
    }
}

impl Delegate {
    fn recovery_panel(&self) -> Option<&QuickPanel> {
        let panel = self.ivars().quick_panel.get()?;
        let shown = panel.popover.isShown();
        #[cfg(debug_assertions)]
        let shown = shown || panel.recovery.fixture_pasteboard.get().is_some();
        (shown && self.quick_actions_unlocked()).then_some(panel)
    }

    fn reveal_quick_result(&self, sender: &NSButton) {
        let Some(panel) = self.recovery_panel() else {
            return;
        };
        let focused = sender
            .window()
            .filter(|window| window.firstResponder().as_deref() == Some(&****sender));
        let mut next = None;
        self.with_controller(|c| {
            if !c.busy()
                && let Some(card) = panel.recovery.visible.borrow().as_ref()
                && let Some(result) = current_presentation(c)
                && card.reveal(sender, result, &c.transcript)
            {
                next = Some(card.text.clone());
            }
        });
        self.refresh();
        if let (Some(window), Some(next)) = (focused, next) {
            window.makeFirstResponder(Some(&next));
        }
    }

    fn copy_quick_recovery(&self, sender: &NSButton) {
        let Some(panel) = self.recovery_panel() else {
            return;
        };
        let transcript = {
            let controller = self.ivars().controller.borrow();
            let card = panel.recovery.visible.borrow();
            controller.as_ref().filter(|c| !c.busy()).and_then(|c| {
                let card = card.as_ref()?;
                let result = current_presentation(c)?;
                if std::ptr::eq(&*card.copy_remaining, sender) {
                    let split = c.supplement()?;
                    if sender.isHidden()
                        || !sender.isEnabled()
                        || !panel.recovery.remaining_once.claim(card.generation, result)
                    {
                        return None;
                    }
                    sender.setEnabled(false);
                    Some((None, split.remaining.to_owned()))
                } else {
                    card.claim_copy(sender, result, &panel.recovery.copy_once)
                        .then(|| (Some(result.generation), c.transcript.clone()))
                }
            })
        };
        if let Some((generation, transcript)) = transcript {
            #[cfg(debug_assertions)]
            let copied = if let Some(board) = panel.recovery.fixture_pasteboard.get() {
                Delivery::copy_to_fixture_pasteboard(&transcript, board)
            } else {
                Delivery::copy(&transcript)
            };
            #[cfg(not(debug_assertions))]
            let copied = Delivery::copy(&transcript);
            if copied && let Some(generation) = generation {
                self.with_controller(|c| c.record_final_copy(generation, &transcript));
            }
            if let Some(card) = panel.recovery.visible.borrow().as_ref() {
                if std::ptr::eq(&*card.copy, sender) {
                    card.feedback(copied);
                } else if std::ptr::eq(&*card.copy_remaining, sender) {
                    set_label_text(
                        &card.feedback,
                        if copied {
                            "已复制剩余文字"
                        } else {
                            "复制失败"
                        },
                    );
                }
            }
        }
    }
}
