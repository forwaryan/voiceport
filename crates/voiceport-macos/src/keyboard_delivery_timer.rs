//! The one-shot owner of final keyboard delivery on the AppKit main thread.
use crate::controller::{Controller, KeyboardDeliveryPoll};
use objc2::{
    rc::Retained,
    runtime::{AnyObject, Sel},
};
use objc2_app_kit::{NSEventTrackingRunLoopMode, NSModalPanelRunLoopMode};
use objc2_foundation::{NSDefaultRunLoopMode, NSRunLoop, NSRunLoopCommonModes, NSTimer};
use std::cell::RefCell;

struct Scheduled {
    timer: Retained<NSTimer>,
    generation: u64,
    expedited: bool,
}

#[derive(Default)]
pub(crate) struct KeyboardDeliveryTimer(RefCell<Option<Scheduled>>);

fn in_default_run_loop_mode() -> bool {
    NSRunLoop::currentRunLoop().currentMode().as_deref() == Some(unsafe { NSDefaultRunLoopMode })
}

impl KeyboardDeliveryTimer {
    /// # Safety
    /// `callback` must be a main-thread Objective-C receiver and a selector
    /// taking one `NSTimer` and returning void. The timer retains the receiver.
    pub(crate) unsafe fn arm(
        &self,
        callback: (&AnyObject, Sel),
        generation: u64,
        confirm_single_chunk_early: bool,
    ) {
        let mut slot = self.0.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|timer| timer.generation == generation)
        {
            return;
        }
        if let Some(previous) = slot.take() {
            previous.timer.invalidate();
        }
        // Preserve the first-write delay: input monitors can report an event
        // asynchronously even when the target snapshot is unchanged. Only
        // the readback-only turn after a single submission may run earlier.
        let default_mode = in_default_run_loop_mode();
        let expedited = default_mode && confirm_single_chunk_early;
        let interval = if expedited {
            0.002
        } else if default_mode {
            crate::delivery::KEYBOARD_POLL_INTERVAL.as_secs_f64()
        } else {
            0.1
        };
        let timer = unsafe {
            let run_loop = NSRunLoop::currentRunLoop();
            let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                interval, callback.0, callback.1, None, false,
            );
            run_loop.addTimer_forMode(&timer, NSDefaultRunLoopMode);
            run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
            run_loop.addTimer_forMode(&timer, NSModalPanelRunLoopMode);
            run_loop.addTimer_forMode(&timer, NSEventTrackingRunLoopMode);
            timer
        };
        *slot = Some(Scheduled {
            timer,
            generation,
            expedited,
        });
    }

    pub(crate) fn fire(
        &self,
        timer: &NSTimer,
        controller: &RefCell<Option<Controller>>,
        quitting: bool,
    ) -> Option<(u64, bool)> {
        let Scheduled {
            generation,
            expedited,
            ..
        } = self
            .0
            .borrow_mut()
            .take_if(|s| std::ptr::eq(&*s.timer, timer))?;
        if quitting {
            return None;
        }
        // If the mode changes or a nested run loop fires while the
        // controller is borrowed, leave the queue for a paced turn.
        let poll = if expedited && !in_default_run_loop_mode() {
            KeyboardDeliveryPoll::Pending
        } else {
            controller
                .try_borrow_mut()
                .map_or(KeyboardDeliveryPoll::Pending, |mut slot| {
                    slot.as_mut()
                        .filter(|c| c.state.generation() == generation)
                        .map_or(
                            KeyboardDeliveryPoll::Settled,
                            Controller::poll_keyboard_delivery,
                        )
                })
        };
        match poll {
            KeyboardDeliveryPoll::Settled => None,
            KeyboardDeliveryPoll::Pending => Some((generation, false)),
            KeyboardDeliveryPoll::ConfirmSingleChunk => Some((generation, true)),
        }
    }
}
