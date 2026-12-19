// Included in controller::stop_failure_regression, on the actual OS main thread.
#[derive(Default)]
struct TimerFixtureIvars {
    timer: crate::keyboard_delivery_timer::KeyboardDeliveryTimer,
    controller: std::cell::RefCell<Option<Controller>>,
}

use objc2::MainThreadOnly;
use objc2_foundation::NSObject;

objc2::define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TimerFixtureIvars]
    struct TimerFixture;

    impl TimerFixture {
        #[unsafe(method(pollKeyboardDelivery:))]
        fn fire(&self, timer: &objc2_foundation::NSTimer) {
            use objc2::DefinedClass;
            if let Some((generation, early)) = self.ivars().timer.fire(timer, &self.ivars().controller, false) {
                // SAFETY: This selector points to this class's main-thread method above.
                unsafe { self.ivars().timer.arm((self, objc2::sel!(pollKeyboardDelivery:)), generation, early) };
            }
        }
    }
);

fn keyboard_timer_input_activity(mtm: MainThreadMarker) {
    use crate::{
        delivery::AcceptanceFixture,
        local_models::{Model, ModelKind, WHISPER, local_entry},
    };
    use objc2::{DefinedClass, msg_send};
    use objc2_foundation::{NSDate, NSRunLoop, NSTimer};
    use voiceport_control::DeliveryState;

    let prefs = Box::leak(Box::new(crate::acceptance::tests::preferences()));
    let target = ApplicationTarget {
        pid: prefs.orca_pid,
        bundle: crate::acceptance::ORCA.into(),
    };
    for (case, expected, state, text) in [
        ("normal", (1, 1), DeliveryState::Confirmed, "A中"),
        ("pending-input", (0, 0), DeliveryState::NotSent, ""),
        ("before-readback", (1, 0), DeliveryState::Uncertain, "A中"),
    ] {
        let composer = AcceptanceFixture::new(prefs);
        let (_, _, clipboard) = composer.readback();
        let mut fixture = Fixture::with_start(Input::Valid, |c| {
            c.acceptance = Some(prefs);
            c.source_id = WHISPER.into();
            c.catalog = Catalog {
                entries: vec![local_entry(
                    WHISPER,
                    Model {
                        managed: false,
                        kind: ModelKind::Whisper,
                        directory: "/synthetic/model".into(),
                        runtime: "/synthetic/runtime".into(),
                        encoder: "/synthetic/model".into(),
                        decoder: "/synthetic/model".into(),
                        tokens: "/synthetic/model".into(),
                        joiner: None,
                    },
                )],
            };
            c.language = "en".into();
            c.set_stop_shortcut(Some(AcceptanceFixture::STOP));
            c.prepare_start_with(StartProfile::gui(Some(&target)), true, |delivery| {
                delivery.begin_in_application_reporting(Some(&target), None, Some(prefs))
            })
            .unwrap()
            .0
        });
        let c = &mut fixture.controller;
        c.use_keyboard_delivery_timer();
        let generation = c.state.generation();
        let worker = controlled_worker(c, 1);
        c.stop();
        assert_eq!(
            worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
            generation
        );
        worker.reply.send(Ok("A中".into())).unwrap();
        worker
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        c.poll();
        assert!(c.keyboard_delivery_pending(), "{case}");
        assert_eq!(
            composer.readback(),
            (String::new(), 0, clipboard.clone()),
            "{case}"
        );
        let queued = c.gui_dictation_receipt().unwrap().delivery;
        assert_eq!(queued.state, DeliveryState::Waiting, "{case}");
        assert_eq!(
            (queued.submitted_operations, queued.confirmed_operations),
            (0, 0),
            "{case}"
        );
        match case {
            "pending-input" => AcceptanceFixture::observe_unmatched_key(),
            "before-readback" => {
                composer.after_first_post(AcceptanceFixture::observe_unmatched_key)
            }
            _ => {}
        }
        let receiver = TimerFixture::alloc(mtm).set_ivars(TimerFixtureIvars::default());
        let receiver: objc2::rc::Retained<TimerFixture> =
            unsafe { msg_send![super(receiver), init] };
        receiver.ivars().controller.replace(Some(std::mem::take(c)));
        let start_timer = {
            let receiver = receiver.clone();
            let block = block2::RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| {
                // SAFETY: The receiver and its selector match the main-thread method above.
                unsafe {
                    receiver.ivars().timer.arm(
                        (&*receiver, objc2::sel!(pollKeyboardDelivery:)),
                        generation,
                        false,
                    )
                };
            });
            // Begin scheduling from the default main-loop mode, like the app tick.
            unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.001, false, &block) }
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while receiver
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .keyboard_delivery_pending()
        {
            assert!(
                Instant::now() < deadline,
                "keyboard timer did not settle: {case}"
            );
            let until = NSDate::dateWithTimeIntervalSinceNow(0.005);
            NSRunLoop::currentRunLoop().runUntilDate(&until);
        }
        start_timer.invalidate();
        let c = &mut fixture.controller;
        *c = receiver.ivars().controller.borrow_mut().take().unwrap();
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.delivery.state, state, "{case}");
        assert_eq!(receipt.delivery.stopped, case != "normal", "{case}");
        assert_eq!(
            receipt.failure_stage.as_deref(),
            (case != "normal").then_some("userInput"),
            "{case}"
        );
        assert_eq!(
            (
                receipt.delivery.submitted_operations,
                receipt.delivery.confirmed_operations
            ),
            expected,
            "{case}"
        );
        assert_eq!(composer.input_block_reported(), case != "normal", "{case}");
        c.delivery.deliver("duplicate final", true);
        c.delivery.preview("late preview");
        c.poll();
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt, "{case}");
        assert_eq!(
            composer.readback(),
            (text.into(), expected.0, clipboard),
            "{case}"
        );
        worker.thread.join().unwrap();
        assert!(fixture.released("keyboard-timer-input-activity", case));
        println!(
            "keyboard-timer-input-activity: {case} submitted={} confirmed={}",
            expected.0, expected.1
        );
    }
}
