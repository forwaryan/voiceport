//! NSTextView used for transcribe results. A manual Copy with a non-empty
//! selection records only its fixed origin; it never reads the selected text
//! or the pasteboard.
use super::Delegate;
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::{Retained, Weak},
    runtime::AnyObject,
};
use objc2_app_kit::{NSText, NSTextView};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSRect};
use voiceport_control::trace::operations::CopyRoute;

pub(super) struct Ivars {
    owner: Weak<Delegate>,
    route: CopyRoute,
}

define_class!(
    #[unsafe(super = NSTextView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct ManualCopyText;
    unsafe impl NSObjectProtocol for ManualCopyText {}
    impl ManualCopyText {
        #[unsafe(method(copy:))]
        fn copy(&self, sender: Option<&AnyObject>) {
            if NSText::selectedRange(self).length > 0
                && let Some(owner) = self.ivars().owner.load()
            {
                owner.record_manual_copy(self.ivars().route);
            }
            unsafe {
                let _: () = msg_send![super(self), copy: sender];
            }
        }
    }
);

impl ManualCopyText {
    pub(super) fn view(
        mtm: MainThreadMarker,
        owner: &Delegate,
        route: CopyRoute,
        frame: NSRect,
    ) -> Retained<NSTextView> {
        let text = Self::alloc(mtm).set_ivars(Ivars {
            owner: Weak::new(owner),
            route,
        });
        let text: Retained<Self> = unsafe { msg_send![super(text), initWithFrame: frame] };
        text.into_super()
    }
}
