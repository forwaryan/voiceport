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
    use crate::delivery::AcceptanceFixture;
    use objc2::{DefinedClass, msg_send};
    use objc2_foundation::{NSDate, NSRunLoop, NSTimer};
    use voiceport_control::DeliveryState;

    let prefs = Box::leak(Box::new(crate::acceptance::tests::preferences()));
    let target = ApplicationTarget {
        pid: prefs.orca_pid,
        bundle: crate::acceptance::ORCA.into(),
    };
    const SENTENCE: &str = "启程时看见河岸，最后停在紫色灯塔。";
    for (case, state, text) in [
        ("normal", DeliveryState::Confirmed, "A中"),
        ("split-readback", DeliveryState::Confirmed, SENTENCE),
        ("pending-input", DeliveryState::NotSent, ""),
        ("before-readback", DeliveryState::Uncertain, "A"),
    ] {
        let composer = AcceptanceFixture::new(prefs);
        let (_, _, clipboard) = composer.readback();
        let mut fixture = Fixture::with_start(Input::Valid, |c| {
            c.language = "zh".into();
            c.set_stop_shortcut(Some(AcceptanceFixture::STOP));
            c.prepare_start_with(StartProfile::gui(Some(&target)), true, |delivery| {
                delivery.begin_in_application_reporting(Some(&target), None, Some(prefs))
            })
            .unwrap()
            .0
        });
        let c = &mut fixture.controller;
        c.use_keyboard_delivery_timer();
        assert_eq!(c.recorded_source, SessionSource::ChatGpt);
        let generation = c.state.generation();
        let split = case == "split-readback";
        let final_text = if split { SENTENCE } else { "A中" };
        if split {
            c.events_tx
                .send((generation, AudioEvent::Partial("启程".into())))
                .unwrap();
            c.poll();
            assert_eq!(c.transcript, "启程");
            stop_failure_fixture::append_tail_marker(&c.recorder);
        }
        let worker = controlled_worker(c, 1);
        c.stop();
        assert_eq!(
            worker.started.recv_timeout(Duration::from_secs(5)).unwrap(),
            generation
        );
        if split {
            let path = c.recording.as_ref().unwrap().path();
            let mut pcm = Vec::new();
            crate::audio::read_pcm(path, |packet| {
                assert_eq!((packet.rate, packet.channels), (24_000.0, 1));
                pcm.extend(packet.samples);
                Ok(())
            })
            .unwrap();
            assert!((8608..=8864).contains(&pcm.len()), "frames={}", pcm.len());
            let peak = |samples: &[f32]| {
                samples.iter().copied().map(f32::abs).fold(0., f32::max)
            };
            assert!((0.04..0.18).contains(&peak(&pcm[1200..4800])));
            assert!(peak(&pcm[pcm.len() - 940..pcm.len() - 100]) > 0.25);
            println!(
                "keyboard-timer-input-activity: finalized ChatGPT input decoded {} frames with both markers",
                pcm.len()
            );
            c.events_tx
                .send((generation, AudioEvent::Partial("启程".into())))
                .unwrap();
        }
        worker.reply.send(Ok(final_text.into())).unwrap();
        worker
            .published
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        c.poll();
        assert_eq!(c.transcript, final_text, "{case}");
        assert_eq!(
            c.gui_dictation_receipt().unwrap().transcription,
            TranscriptionState::Completed,
            "{case}"
        );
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
            "split-readback" => {
                // AXValue can still be empty when AXSelectedTextRange has advanced.
                composer.after_first_post(AcceptanceFixture::report_stale_empty_text_once);
            }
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
        let blocked = state != DeliveryState::Confirmed;
        println!(
            "keyboard-timer-input-activity: {case} stage={:?} state={:?} submitted={} confirmed={}",
            receipt.failure_stage,
            receipt.delivery.state,
            receipt.delivery.submitted_operations,
            receipt.delivery.confirmed_operations,
        );
        if split {
            let received = composer.readback().0;
            println!(
                "keyboard-timer-input-activity: app final={} characters, target={} characters, target_is_prefix={}, target_has_tail={}",
                c.transcript.chars().count(),
                received.chars().count(),
                !received.is_empty() && final_text.starts_with(&received),
                received.ends_with("紫色灯塔。"),
            );
        }
        assert_eq!(receipt.delivery.state, state, "{case}");
        assert_eq!(receipt.delivery.stopped, blocked, "{case}");
        assert_eq!(
            receipt.failure_stage.as_deref(),
            blocked.then_some("userInput"),
            "{case}"
        );
        let posts = text.chars().count();
        let confirmations = if blocked { 0 } else { posts };
        assert_eq!(receipt.delivery.submitted_operations, posts, "{case}");
        assert_eq!(
            receipt.delivery.confirmed_operations,
            confirmations,
            "{case}"
        );
        assert_eq!(composer.input_block_reported(), blocked, "{case}");
        c.delivery.deliver("duplicate final", true);
        c.delivery.preview("late preview");
        c.poll();
        assert_eq!(c.gui_dictation_receipt().unwrap(), receipt, "{case}");
        assert_eq!(
            composer.readback(),
            (text.into(), posts, clipboard),
            "{case}"
        );
        worker.thread.join().unwrap();
        assert!(fixture.released("keyboard-timer-input-activity", case));
    }
}
