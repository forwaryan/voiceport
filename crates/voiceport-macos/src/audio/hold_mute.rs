//! One gate per capture, shared by the Carbon callback and every input tap.
//! Never hold the gate across native audio work or asynchronous delivery.
use crate::{hotkey::Stroke, shortcut::Shortcut};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MuteState {
    Open,
    Held,
    Interrupted,
}

#[derive(Default)]
enum Gate {
    #[default]
    Open,
    AwaitingPress,
    Held(Stroke),
    ResumedAfter(u64),
    Interrupted,
}

#[derive(Default)]
struct Admission {
    gate: Gate,
    key: Option<Shortcut>,
}

#[derive(Clone, Default)]
pub(crate) struct HoldMute(Arc<Mutex<Admission>>);

impl HoldMute {
    pub(crate) fn arm(&self, key: Shortcut) {
        if let Ok(mut admission) = self.0.lock() {
            admission.key = Some(key);
        }
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn is_armed(&self) -> bool {
        self.0.lock().unwrap().key.is_some()
    }

    pub(crate) fn state(&self) -> MuteState {
        let Ok(admission) = self.0.lock() else {
            return MuteState::Interrupted;
        };
        match admission.gate {
            Gate::Open | Gate::ResumedAfter(_) => MuteState::Open,
            Gate::AwaitingPress | Gate::Held(_) => MuteState::Held,
            Gate::Interrupted => MuteState::Interrupted,
        }
    }

    pub(crate) fn press(&self, stroke: Stroke) {
        if let Ok(mut admission) = self.0.lock() {
            match admission.gate {
                Gate::Open | Gate::AwaitingPress | Gate::ResumedAfter(_) => {
                    admission.gate = Gate::Held(stroke)
                }
                Gate::Held(active) if active != stroke => admission.gate = Gate::Interrupted,
                Gate::Held(_) | Gate::Interrupted => {}
            }
        }
    }

    pub(crate) fn release(&self, stroke: Stroke) {
        if let Ok(mut admission) = self.0.lock()
            && matches!(admission.gate, Gate::Held(active) if active == stroke)
        {
            admission.gate = Gate::ResumedAfter(super::devices::audio_host_time());
        }
    }

    pub(crate) fn interrupt(&self) {
        if let Ok(mut admission) = self.0.lock() {
            admission.gate = Gate::Interrupted;
        }
    }

    /// AVAudioTime describes the first sample. Drop the entire boundary buffer,
    /// including callbacks queued during a hold but delivered after release.
    pub(super) fn admits(&self, first_sample: Option<u64>) -> bool {
        self.admits_with(first_sample, crate::hotkey::mute_chord_down)
    }

    fn admits_with(
        &self,
        first_sample: Option<u64>,
        pressed: impl FnOnce(Shortcut) -> bool,
    ) -> bool {
        let Ok(mut admission) = self.0.lock() else {
            return false;
        };
        if matches!(admission.gate, Gate::Open | Gate::ResumedAfter(_))
            && admission.key.is_some_and(pressed)
        {
            // A missing down edge must never let a later key-up reopen the gate.
            admission.gate = Gate::AwaitingPress;
        }
        match admission.gate {
            Gate::Open => true,
            Gate::AwaitingPress | Gate::Held(_) | Gate::Interrupted => false,
            Gate::ResumedAfter(cutoff) => match first_sample {
                Some(time) if time <= super::devices::audio_host_time() => time > cutoff,
                _ => {
                    admission.gate = Gate::Interrupted;
                    false
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    fn next_sample(gate: &super::HoldMute) -> u64 {
        let super::Gate::ResumedAfter(cutoff) = gate.0.lock().unwrap().gate else {
            panic!("matching release should resume");
        };
        // Consecutive Mach clock reads can return the same tick.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let now = super::super::devices::audio_host_time();
            if now > cutoff {
                return now;
            }
            assert!(std::time::Instant::now() < deadline);
            std::hint::spin_loop();
        }
    }

    #[test]
    fn mute_physical_press_before_carbon_blocks_audio_and_missing_edges_never_reopen() {
        use super::*;
        let gate = HoldMute::default();
        assert!(gate.admits_with(None, |_| panic!("unconfigured key")));
        gate.arm(Shortcut::REPASTE);
        assert!(!gate.admits_with(None, |key| key == Shortcut::REPASTE));
        assert!(!gate.admits_with(None, |_| false));
        let stroke = Stroke::fixture_stroke(1);
        gate.release(stroke);
        assert!(!gate.admits_with(None, |_| false));
        gate.press(stroke);
        gate.release(stroke);
        assert!(gate.admits_with(Some(next_sample(&gate)), |_| false));
    }

    #[test]
    fn mute_drops_boundary_and_late_buffers_even_after_a_fresh_frame() {
        use super::*;
        let gate = HoldMute::default();
        let stroke = Stroke::fixture_stroke(1);
        assert!(gate.admits(None));
        gate.press(stroke);
        gate.press(stroke);
        gate.release(Stroke::fixture_stroke(2));
        assert_eq!(gate.state(), MuteState::Held);
        let during = super::super::devices::audio_host_time();
        assert!(!gate.admits(Some(during)));
        gate.release(stroke);
        let Gate::ResumedAfter(cutoff) = gate.0.lock().unwrap().gate else {
            panic!("matching release should resume");
        };
        assert!(!gate.admits(Some(cutoff)));
        assert!(gate.admits(Some(next_sample(&gate))));
        assert!(!gate.admits(Some(during)));
        assert_eq!(gate.state(), MuteState::Open);
        gate.release(stroke);
        assert!(!gate.admits(Some(during)));
    }

    #[test]
    fn mute_interrupt_and_invalid_time_cannot_reopen_the_same_capture() {
        use super::*;
        let stroke = Stroke::fixture_stroke(1);
        for time in [None, Some(u64::MAX)] {
            let gate = HoldMute::default();
            gate.press(stroke);
            gate.release(stroke);
            assert!(!gate.admits(time));
            assert_eq!(gate.state(), MuteState::Interrupted);
        }
        let gate = HoldMute::default();
        gate.press(stroke);
        gate.interrupt();
        gate.release(stroke);
        gate.press(Stroke::fixture_stroke(2));
        gate.release(Stroke::fixture_stroke(2));
        assert_eq!(gate.state(), MuteState::Interrupted);
        assert!(!gate.admits(Some(super::super::devices::audio_host_time())));
        assert!(HoldMute::default().admits(None));
    }
}
