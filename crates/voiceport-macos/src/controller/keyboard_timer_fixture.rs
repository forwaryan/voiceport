// Included in controller::stop_failure_regression, on the actual OS main thread.
#[derive(Default)]
struct TimerFixtureIvars {
    timer: crate::keyboard_delivery_timer::KeyboardDeliveryTimer,
    saw_split_readback: std::cell::Cell<bool>,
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
                let slot = self.ivars().controller.borrow();
                let observation = slot.as_ref().unwrap().delivery.trace_observation();
                if observation.progress.and_then(|p| p.comparison)
                    == Some(voiceport_control::trace::SnapshotComparison::SelectionChanged)
                {
                    let receipt = observation.receipt;
                    assert_eq!(receipt.state, voiceport_control::DeliveryState::AwaitingConfirmation);
                    assert_eq!((receipt.submitted_operations, receipt.confirmed_operations), (1, 0));
                    self.ivars().saw_split_readback.set(true);
                }
                // SAFETY: This selector points to this class's main-thread method above.
                unsafe { self.ivars().timer.arm((self, objc2::sel!(pollKeyboardDelivery:)), generation, early) };
            }
        }
    }
);

fn assert_finalized_tail(path: &std::path::Path) {
    let mut pcm = Vec::new();
    crate::audio::read_pcm(path, |packet| {
        assert_eq!((packet.rate, packet.channels), (24_000.0, 1));
        pcm.extend(packet.samples);
        Ok(())
    })
    .unwrap();
    // Three 4,800-frame callbacks and a 3,072-frame tail at 48 kHz yield
    // 8,736 frames at 24 kHz, allowing for AAC boundary rounding.
    assert!((8608..=8864).contains(&pcm.len()), "frames={}", pcm.len());
    let peak = |samples: &[f32]| samples.iter().copied().map(f32::abs).fold(0., f32::max);
    assert!((0.04..0.18).contains(&peak(&pcm[1200..4800])));
    assert!(peak(&pcm[pcm.len() - 940..pcm.len() - 100]) > 0.25);
}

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
    // The first 20 UTF-16 units fill one keyboard post. The ending needs a second.
    const FIRST: &str = "启程时看见河岸，沿着小路走过一座石桥后，";
    const SENTENCE: &str = "启程时看见河岸，沿着小路走过一座石桥后，最后停在紫色灯塔。";
    for (case, expected, state, text) in [
        ("normal", (1, 1), DeliveryState::Confirmed, "A中"),
        ("pending-input", (0, 0), DeliveryState::NotSent, ""),
        ("before-readback", (1, 0), DeliveryState::Uncertain, "A中"),
        ("split-readback", (2, 2), DeliveryState::Confirmed, SENTENCE),
        ("interrupted-tail", (1, 0), DeliveryState::Uncertain, FIRST),
    ] {
        let long = matches!(case, "split-readback" | "interrupted-tail");
        let final_text = if long { SENTENCE } else { "A中" };
        let composer = AcceptanceFixture::new(prefs);
        let (_, _, clipboard) = composer.readback();
        let mut fixture = Fixture::with_start(Input::Valid, |c| {
            if long {
                c.language = "zh".into();
            } else {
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
            }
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
        if long {
            assert_eq!(c.recorded_source, SessionSource::ChatGpt);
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
        if long {
            assert_finalized_tail(c.recording.as_ref().unwrap().path());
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
            "split-readback" => {
                composer.after_first_post(AcceptanceFixture::report_stale_empty_text_once)
            }
            "before-readback" | "interrupted-tail" => {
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
        assert_eq!(
            receiver.ivars().saw_split_readback.get(),
            case == "split-readback",
            "{case}"
        );
        let c = &mut fixture.controller;
        *c = receiver.ivars().controller.borrow_mut().take().unwrap();
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(
            receipt.transcription,
            TranscriptionState::Completed,
            "{case}"
        );
        assert_eq!(receipt.delivery.state, state, "{case}");
        assert_eq!(
            receipt.delivery.stopped,
            state != DeliveryState::Confirmed,
            "{case}"
        );
        assert_eq!(
            receipt.failure_stage.as_deref(),
            (state != DeliveryState::Confirmed).then_some("userInput"),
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
        assert_eq!(
            composer.input_block_reported(),
            state != DeliveryState::Confirmed,
            "{case}"
        );
        c.delivery.deliver("duplicate final", true);
        c.delivery.preview("late preview");
        c.poll();
        assert_eq!(c.transcript, final_text, "{case}");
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
