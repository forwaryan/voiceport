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
    AwaitingListener,
    AwaitingPress,
    Held(Stroke),
    ResumedAfter(u64),
    Interrupted,
}

#[derive(Default)]
struct Admission {
    gate: Gate,
    key: Option<Shortcut>,
    last_unregistered_check: Option<u64>,
    #[cfg(test)]
    keyboard_idle: Option<f64>,
}

#[derive(Clone, Default)]
pub(crate) struct HoldMute(Arc<Mutex<Admission>>);

impl HoldMute {
    pub(crate) fn arm(&self, key: Shortcut) {
        if let Ok(mut admission) = self.0.lock() {
            admission.key = Some(key);
        }
    }

    /// Reject queued input from before the verified listener took ownership.
    pub(crate) fn listener_ready(&self) {
        if let Ok(mut admission) = self.0.lock()
            && matches!(admission.gate, Gate::Open | Gate::AwaitingListener)
        {
            admission.gate = Gate::ResumedAfter(super::devices::audio_host_time());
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
            Gate::Open | Gate::AwaitingListener | Gate::ResumedAfter(_) => MuteState::Open,
            Gate::AwaitingPress | Gate::Held(_) => MuteState::Held,
            Gate::Interrupted => MuteState::Interrupted,
        }
    }

    pub(crate) fn press(&self, stroke: Stroke) {
        if let Ok(mut admission) = self.0.lock() {
            match admission.gate {
                Gate::Open
                | Gate::AwaitingListener
                | Gate::AwaitingPress
                | Gate::ResumedAfter(_) => admission.gate = Gate::Held(stroke),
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

    #[cfg(test)]
    pub(super) fn next_sample(&self) -> u64 {
        let Gate::ResumedAfter(cutoff) = self.0.lock().unwrap().gate else {
            panic!("matching release should resume");
        };
        super::devices::next_tick(cutoff)
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn simulate_keyboard_idle(&self, seconds: f64) {
        self.0.lock().unwrap().keyboard_idle = Some(seconds);
    }

    /// AVAudioTime describes the first sample. Check the whole interval before
    /// any conversion, writer, speech request or local queue can see the PCM.
    pub(super) fn admits(
        &self,
        first_sample: Option<u64>,
        buffer: &super::AVAudioPCMBuffer,
    ) -> bool {
        let duration = unsafe { f64::from(buffer.frameLength()) / buffer.format().sampleRate() };
        self.admits_with(
            first_sample,
            duration,
            crate::hotkey::mute_chord_down,
            crate::hotkey::keyboard_idle_seconds,
        )
    }

    fn admits_with(
        &self,
        first_sample: Option<u64>,
        duration: f64,
        pressed: impl FnOnce(Shortcut) -> bool,
        idle_seconds: impl FnOnce() -> f64,
    ) -> bool {
        let Ok(mut admission) = self.0.lock() else {
            return false;
        };
        #[cfg(test)]
        let check_physical = admission.keyboard_idle.is_none();
        #[cfg(not(test))]
        let check_physical = true;
        if check_physical
            && matches!(
                admission.gate,
                Gate::Open | Gate::AwaitingListener | Gate::ResumedAfter(_)
            )
            && admission.key.is_some_and(pressed)
        {
            // A missing down edge must never let a later key-up reopen the gate.
            admission.gate = Gate::AwaitingPress;
        }
        let cutoff = match admission.gate {
            Gate::Open if admission.key.is_none() => return true,
            Gate::Open => 0,
            Gate::AwaitingListener | Gate::AwaitingPress | Gate::Held(_) | Gate::Interrupted => {
                return false;
            }
            Gate::ResumedAfter(cutoff) => cutoff,
        };
        let now = super::devices::audio_host_time();
        let Some(first) = first_sample.filter(|&time| time <= now) else {
            admission.gate = Gate::Interrupted;
            return false;
        };
        if first <= cutoff {
            return false;
        }
        if admission.key.is_none() {
            return true;
        }
        // Bracket the event queries with the host clock. A delayed query can
        // only enlarge the interval that must have been free of key activity.
        let elapsed = unsafe { objc2_avf_audio::AVAudioTime::secondsForHostTime(now - first) };
        if !duration.is_finite() || duration < 0. || elapsed < duration {
            return false;
        }
        // Until registration, a gap between successive observations leaves
        // the intervening input unverified. Only a verified listener or a
        // matching press/release can reopen admission after that gap.
        if matches!(admission.gate, Gate::Open)
            && admission
                .last_unregistered_check
                .replace(now)
                .is_some_and(|last| first > last)
        {
            admission.gate = Gate::AwaitingListener;
            return false;
        }
        #[cfg(test)]
        let idle = admission.keyboard_idle.unwrap_or_else(idle_seconds);
        #[cfg(not(test))]
        let idle = idle_seconds();
        let end = super::devices::audio_host_time();
        let Some(ticks) = end.checked_sub(first) else {
            admission.gate = Gate::Interrupted;
            return false;
        };
        let lookback = unsafe { objc2_avf_audio::AVAudioTime::secondsForHostTime(ticks) };
        idle > lookback
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mute_physical_press_before_carbon_blocks_audio_and_missing_edges_never_reopen() {
        use super::*;
        let gate = HoldMute::default();
        assert!(gate.admits_with(None, 0., |_| panic!("unconfigured key"), || f64::MAX));
        gate.arm(Shortcut::REPASTE);
        assert!(!gate.admits_with(None, 0., |key| key == Shortcut::REPASTE, || f64::MAX));
        assert!(!gate.admits_with(None, 0., |_| false, || f64::MAX));
        let stroke = Stroke::fixture_stroke(1);
        gate.release(stroke);
        assert!(!gate.admits_with(None, 0., |_| false, || f64::MAX));
        gate.press(stroke);
        gate.release(stroke);
        assert!(gate.admits_with(Some(gate.next_sample()), 0., |_| false, || f64::MAX));
    }

    #[test]
    fn mute_boundary_requires_a_complete_quiet_interval() {
        use super::*;
        let gate = HoldMute::default();
        gate.arm(Shortcut::REPASTE);
        let before = super::super::devices::audio_host_time();
        gate.listener_ready();
        assert!(!gate.admits_with(Some(before), 0., |_| false, || f64::MAX));
        let first = gate.next_sample();
        assert!(!gate.admits_with(Some(first), 0.02, |_| false, || f64::MAX));
        assert!(!gate.admits_with(Some(first), 0., |_| false, || 0.));
        assert!(gate.admits_with(Some(first), 0., |_| false, || f64::MAX));
    }

    #[test]
    fn mute_drops_boundary_and_late_buffers_even_after_a_fresh_frame() {
        use super::*;
        let gate = HoldMute::default();
        let stroke = Stroke::fixture_stroke(1);
        assert!(gate.admits_with(None, 0., |_| false, || f64::MAX));
        gate.press(stroke);
        gate.press(stroke);
        gate.release(Stroke::fixture_stroke(2));
        assert_eq!(gate.state(), MuteState::Held);
        let during = super::super::devices::audio_host_time();
        assert!(!gate.admits_with(Some(during), 0., |_| false, || f64::MAX));
        gate.release(stroke);
        let Gate::ResumedAfter(cutoff) = gate.0.lock().unwrap().gate else {
            panic!("matching release should resume");
        };
        assert!(!gate.admits_with(Some(cutoff), 0., |_| false, || f64::MAX));
        assert!(gate.admits_with(Some(gate.next_sample()), 0., |_| false, || f64::MAX));
        assert!(!gate.admits_with(Some(during), 0., |_| false, || f64::MAX));
        assert_eq!(gate.state(), MuteState::Open);
        gate.release(stroke);
        assert!(!gate.admits_with(Some(during), 0., |_| false, || f64::MAX));
    }

    #[test]
    fn mute_interrupt_and_invalid_time_cannot_reopen_the_same_capture() {
        use super::*;
        let stroke = Stroke::fixture_stroke(1);
        for time in [None, Some(u64::MAX)] {
            let gate = HoldMute::default();
            gate.press(stroke);
            gate.release(stroke);
            assert!(!gate.admits_with(time, 0., |_| false, || f64::MAX));
            assert_eq!(gate.state(), MuteState::Interrupted);
        }
        let gate = HoldMute::default();
        gate.press(stroke);
        gate.interrupt();
        gate.release(stroke);
        gate.press(Stroke::fixture_stroke(2));
        gate.release(Stroke::fixture_stroke(2));
        assert_eq!(gate.state(), MuteState::Interrupted);
        assert!(!gate.admits_with(
            Some(super::super::devices::audio_host_time()),
            0.,
            |_| false,
            || f64::MAX
        ));
        assert!(HoldMute::default().admits_with(None, 0., |_| false, || f64::MAX));
    }
}
