//! One gate per capture, shared by the Carbon callback and every input tap.
//! Never hold the gate across native audio work or asynchronous delivery.
use crate::hotkey::Stroke;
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
    Held(Stroke),
    ResumedAfter(u64),
    Interrupted,
}

#[derive(Clone, Default)]
pub(crate) struct HoldMute(Arc<Mutex<Gate>>);

impl HoldMute {
    pub(crate) fn state(&self) -> MuteState {
        match self.0.lock().as_deref() {
            Ok(Gate::Open | Gate::ResumedAfter(_)) => MuteState::Open,
            Ok(Gate::Held(_)) => MuteState::Held,
            Ok(Gate::Interrupted) | Err(_) => MuteState::Interrupted,
        }
    }

    pub(crate) fn press(&self, stroke: Stroke) {
        if let Ok(mut gate) = self.0.lock() {
            match *gate {
                Gate::Open | Gate::ResumedAfter(_) => *gate = Gate::Held(stroke),
                Gate::Held(active) if active != stroke => *gate = Gate::Interrupted,
                Gate::Held(_) | Gate::Interrupted => {}
            }
        }
    }

    pub(crate) fn release(&self, stroke: Stroke) {
        if let Ok(mut gate) = self.0.lock()
            && matches!(*gate, Gate::Held(active) if active == stroke)
        {
            *gate = Gate::ResumedAfter(super::devices::audio_host_time());
        }
    }

    pub(crate) fn interrupt(&self) {
        if let Ok(mut gate) = self.0.lock() {
            *gate = Gate::Interrupted;
        }
    }

    /// AVAudioTime describes the first sample. Drop the entire boundary buffer,
    /// including callbacks queued during a hold but delivered after release.
    pub(super) fn admits(&self, first_sample: Option<u64>) -> bool {
        let Ok(mut gate) = self.0.lock() else {
            return false;
        };
        match *gate {
            Gate::Open => true,
            Gate::Held(_) | Gate::Interrupted => false,
            Gate::ResumedAfter(cutoff) => match first_sample {
                Some(time) if time <= super::devices::audio_host_time() => time > cutoff,
                _ => {
                    *gate = Gate::Interrupted;
                    false
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_drops_boundary_and_late_buffers_even_after_a_fresh_frame() {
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
        let Gate::ResumedAfter(cutoff) = *gate.0.lock().unwrap() else {
            panic!("matching release should resume");
        };
        assert!(!gate.admits(Some(cutoff)));
        assert!(gate.admits(Some(super::super::devices::audio_host_time())));
        assert!(!gate.admits(Some(during)));
        assert_eq!(gate.state(), MuteState::Open);
        gate.release(stroke);
        assert!(!gate.admits(Some(during)));
    }

    #[test]
    fn mute_interrupt_and_invalid_time_cannot_reopen_the_same_capture() {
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
