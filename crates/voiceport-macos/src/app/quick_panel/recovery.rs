use super::{
    recovery_model::{CopyOnce, Presentation},
    *,
};
use crate::controller::VisibleTranscript;
use objc2::{Message, rc::Weak};

#[cfg(debug_assertions)]
#[path = "recovery_fixture.rs"]
pub(super) mod fixture;

const COLLAPSED_HEIGHT: f64 = 112.;
const EXPANDED_HEIGHT: f64 = COLLAPSED_HEIGHT + 104.;

fn current_presentation(c: &Controller) -> Option<Presentation> {
    let generation = c.state.generation();
    let has_text = matches!(
        c.visible_transcript,
        Some(VisibleTranscript::Final(origin) | VisibleTranscript::Incomplete(origin))
            if origin == generation
    ) && !c.transcript.trim().is_empty();
    Presentation::from_receipt(
        c.state.phase,
        generation,
        has_text,
        &c.gui_dictation_receipt()?,
    )
}

/// Closing the popover clears its AppKit view and text and preserves copy history.
#[derive(Default)]
pub(super) struct ResultCard {
    visible: RefCell<Option<Card>>,
    copy_once: CopyOnce,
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
    delivery: Retained<NSTextField>,
    next: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    show: Retained<NSButton>,
    copy: Retained<NSButton>,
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
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, COLLAPSED_HEIGHT));
        parent.addSubview(&view);
        d.surface(&view, rect(12., 4., WIDTH - 24., COLLAPSED_HEIGHT - 6.));
        let title = d.label(&view, "本次转写", rect(24., 95., WIDTH - 48., 15.), 12.);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(12.)));
        let delivery = d.label(&view, "", rect(24., 79., WIDTH - 48., 16.), 12.);
        delivery.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.delivery")));
        let next = d.caption(&view, "", rect(24., 50., WIDTH - 48., 29.));
        next.setAccessibilityIdentifier(Some(ns_string!("voiceport.quick.delivery.next")));
        let detail = d.caption(&view, "", rect(24., 35., WIDTH - 48., 15.));
        detail.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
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
            110.,
        );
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
            rect(24., COLLAPSED_HEIGHT - 4., WIDTH - 48., 96.),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setHidden(true);
        let text = NSTextView::initWithFrame(
            NSTextView::alloc(mtm),
            rect(0., 0., scroll.contentSize().width, 96.),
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
            delivery,
            next,
            detail,
            show,
            copy,
            feedback,
            scroll,
            text,
        }
    }

    fn update(&self, result: Presentation, unlocked: bool, attempted: bool) {
        set_label_text(&self.delivery, result.status);
        set_label_text(&self.next, result.next);
        set_label_text(&self.detail, result.reason.unwrap_or_default());
        self.detail
            .setToolTip(result.reason.map(NSString::from_str).as_deref());
        let actionable = unlocked && result.allows_actions(self.generation);
        self.show.setEnabled(actionable);
        self.copy.setEnabled(actionable && !attempted);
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
        self.view.setFrameSize(NSSize::new(WIDTH, EXPANDED_HEIGHT));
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
        self.view.removeFromSuperview();
    }
}

impl QuickPanel {
    pub(super) fn append_recovery_key_views(&self, controls: &mut Vec<Retained<NSView>>) {
        if let Some(card) = self.recovery.visible.borrow().as_ref() {
            // Keep buttons linked while AppKit skips disabled controls.
            controls.push(card.copy.clone().into_super().into_super());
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
        )
    }

    fn present_recovery(&self, d: &Delegate, result: Option<Presentation>, unlocked: bool) -> f64 {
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
        card.update(result, unlocked, attempted);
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
                    state: DeliveryState::Uncertain,
                    ..Default::default()
                },
                method: None,
                failure_stage: Some("readback".into()),
                block_reason: None,
            },
        )
        .expect("synthetic receipt must be displayable");
        self.present_recovery(d, Some(result), true);
        let visible = self.recovery.visible.borrow();
        let card = visible.as_ref().unwrap();
        assert_eq!(card.delivery.stringValue().to_string(), result.status);
        if reveal {
            assert!(card.reveal(&card.show, result, "仅供测试的合成文字 · Synthetic result"));
        } else {
            assert!(card.text.string().is_empty());
            assert!(!card.show.isHidden() && !card.copy.isHidden());
            assert!(card.show.isEnabled() && card.copy.isEnabled());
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
                card.claim_copy(sender, current_presentation(c)?, &panel.recovery.copy_once)
                    .then(|| c.transcript.clone())
            })
        };
        if let Some(transcript) = transcript {
            #[cfg(debug_assertions)]
            let copied = if let Some(board) = panel.recovery.fixture_pasteboard.get() {
                Delivery::copy_to_fixture_pasteboard(&transcript, board)
            } else {
                Delivery::copy(&transcript)
            };
            #[cfg(not(debug_assertions))]
            let copied = Delivery::copy(&transcript);
            if let Some(card) = panel.recovery.visible.borrow().as_ref()
                && std::ptr::eq(&*card.copy, sender)
            {
                card.feedback(copied);
            }
        }
    }
}
