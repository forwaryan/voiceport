use super::{Delivery, Failure};
use voiceport_control::trace::{DeliveryCheck, DeliveryGuard, DeliveryMethod, DeliveryObservation};

impl Delivery {
    pub(crate) fn trace_observation(&self) -> DeliveryObservation {
        DeliveryObservation {
            receipt: self.receipt(),
            route: self.route,
            progress: self.progress,
            method: self.method().map(|method| match method {
                "accessibility" => DeliveryMethod::Accessibility,
                "keyboard_final" => DeliveryMethod::KeyboardFinal,
                "clipboard_final" => DeliveryMethod::ClipboardFinal,
                "terminal" => DeliveryMethod::Terminal,
                _ => DeliveryMethod::Unknown,
            }),
            guard: self.failure.map(guard),
            check: self
                .failure
                .map(|_| self.failure_check.unwrap_or(DeliveryCheck::Unknown)),
        }
    }
}

fn guard(failure: Failure) -> DeliveryGuard {
    match failure {
        Failure::MainThread => DeliveryGuard::MainThread,
        Failure::Accessibility => DeliveryGuard::Accessibility,
        Failure::SecureInput => DeliveryGuard::SecureInput,
        Failure::Application => DeliveryGuard::Application,
        Failure::Focus => DeliveryGuard::FocusUnknown,
        // kAXErrorCannotComplete identifies what the query returned. The
        // triggering cause of the AX failure is still unknown.
        Failure::FocusedElementUnresponsive | Failure::FocusRead(-25204) => {
            DeliveryGuard::FocusReadCannotComplete
        }
        Failure::FocusRead(_) => DeliveryGuard::FocusRead,
        Failure::FocusApplicationChanged => DeliveryGuard::FocusApplicationChanged,
        Failure::MenuRestoreExpired => DeliveryGuard::MenuRestoreExpired,
        Failure::FocusElementChanged => DeliveryGuard::FocusElementChanged,
        Failure::AcceptanceTarget => DeliveryGuard::AcceptanceTarget,
        Failure::AcceptanceEmpty => DeliveryGuard::AcceptanceEmpty,
        Failure::Role => DeliveryGuard::Role,
        Failure::Sensitive => DeliveryGuard::Sensitive,
        Failure::Disabled => DeliveryGuard::Disabled,
        Failure::Writable => DeliveryGuard::Writable,
        Failure::Content => DeliveryGuard::Content,
        Failure::Selection => DeliveryGuard::Selection,
        Failure::Ownership => DeliveryGuard::Ownership,
        Failure::ReadbackTimeout => DeliveryGuard::Readback,
        Failure::Write
        | Failure::DraftUnavailable
        | Failure::DraftExpired
        | Failure::DraftRefused
        | Failure::DraftUnknown => DeliveryGuard::Write,
        Failure::Monitor => DeliveryGuard::Monitor,
        Failure::UserInput => DeliveryGuard::UserInput,
        Failure::Revision => DeliveryGuard::Revision,
        Failure::Event => DeliveryGuard::Event,
        Failure::Menu => DeliveryGuard::Menu,
        Failure::Clipboard => DeliveryGuard::Clipboard,
        Failure::ClipboardChanged => DeliveryGuard::ClipboardChanged,
        Failure::ModifiersHeld => DeliveryGuard::Modifiers,
        Failure::PasteRequest => DeliveryGuard::PasteRequest,
        Failure::Ended => DeliveryGuard::Ended,
    }
}
