use super::*;
use voiceport_control::UPDATE_CHECK_INTERVAL_HOURS;

const FIRST_CHECK: Duration = Duration::from_secs(15);
const DEFAULT_INTERVAL_HOURS: u8 = 12;
const AUTO_UPDATE_PREF: &str = "automaticallyCheckForUpdates";
const INTERVAL_PREF: &str = "automaticUpdateCheckIntervalHours";

pub(super) struct Schedule {
    pub(super) enabled: bool,
    pub(super) hours: u8,
    next: Option<Duration>,
    last_started: Option<Duration>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            hours: DEFAULT_INTERVAL_HOURS,
            next: None,
            last_started: None,
        }
    }
}

impl Schedule {
    pub(super) fn load(defaults: &NSUserDefaults, now: Duration) -> Self {
        let enabled = defaults.boolForKey(&NSString::from_str(AUTO_UPDATE_PREF));
        let hours = u8::try_from(defaults.integerForKey(&NSString::from_str(INTERVAL_PREF)))
            .ok()
            .filter(|hours| UPDATE_CHECK_INTERVAL_HOURS.contains(hours))
            .unwrap_or(DEFAULT_INTERVAL_HOURS);
        Self {
            enabled,
            hours,
            next: enabled.then_some(now + FIRST_CHECK),
            last_started: None,
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(u64::from(self.hours) * 3600)
    }

    pub(super) fn set_enabled(
        &mut self,
        defaults: &NSUserDefaults,
        enabled: bool,
        now: Duration,
        checking: bool,
    ) {
        if self.enabled == enabled {
            return;
        }
        defaults.setBool_forKey(enabled, &NSString::from_str(AUTO_UPDATE_PREF));
        self.enabled = enabled;
        if enabled && !checking {
            self.last_started = None;
        }
        self.next = enabled.then(|| self.last_started.map_or(now, |last| last + self.interval()));
    }

    pub(super) fn set_hours(&mut self, defaults: &NSUserDefaults, hours: u8) {
        if self.hours == hours {
            return;
        }
        defaults.setInteger_forKey(isize::from(hours), &NSString::from_str(INTERVAL_PREF));
        self.hours = hours;
        if self.enabled
            && let Some(last) = self.last_started
        {
            self.next = Some(last + self.interval());
        }
    }

    pub(super) fn started(&mut self, now: Duration) {
        self.last_started = Some(now);
        self.next = self.enabled.then_some(now + self.interval());
    }

    pub(super) fn due(&self, now: Duration) -> bool {
        self.next.is_some_and(|next| next <= now)
    }
}

/// On Darwin CLOCK_MONOTONIC advances during sleep and ignores wall-clock edits.
pub(super) fn now() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // The clock ID is supported on every macOS version VoicePort runs on.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    debug_assert_eq!(status, 0);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}
