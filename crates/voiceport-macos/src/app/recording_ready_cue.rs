use super::*;

const USER_PREFERRED_ALERT: u32 = 0x1000;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioServicesPlaySystemSoundWithCompletion(
        sound: u32,
        completion: Option<&block2::DynBlock<dyn Fn()>>,
    );
}

#[cfg(debug_assertions)]
pub(super) struct Fixture {
    pub defaults: Retained<NSUserDefaults>,
    pub plays: Cell<u32>,
}

impl Delegate {
    fn recording_ready_cue_defaults(&self) -> Retained<NSUserDefaults> {
        #[cfg(debug_assertions)]
        if let Some(fixture) = self.ivars().recording_ready_cue_fixture.get() {
            return fixture.defaults.clone();
        }
        NSUserDefaults::standardUserDefaults()
    }

    pub(super) fn recording_ready_cue_enabled(&self) -> bool {
        self.recording_ready_cue_defaults()
            .boolForKey(ns_string!("recordingReadyCue"))
    }

    pub(super) fn set_recording_ready_cue(&self, enabled: bool) {
        self.recording_ready_cue_defaults()
            .setBool_forKey(enabled, ns_string!("recordingReadyCue"));
        if let Some(control) = self.ivars().recording_ready_cue_switch.get() {
            control.setState(status_overlay::checked(enabled));
        }
    }

    pub(super) fn play_recording_ready_cue(&self) {
        #[cfg(debug_assertions)]
        {
            if let Some(fixture) = self.ivars().recording_ready_cue_fixture.get() {
                fixture.plays.set(fixture.plays.get() + 1);
                return;
            }
            if self.ivars().audio_fixture_stroke.get().is_some() {
                return;
            }
        }
        // The system sound server plays the alert asynchronously, outside the
        // input graph. There is no completion wait and no capture-side action.
        unsafe { AudioServicesPlaySystemSoundWithCompletion(USER_PREFERRED_ALERT, None) };
    }
}
