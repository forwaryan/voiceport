//! A separate Carbon binding for the active Toggle recording. Never use the
//! start/toggle queue for Space: a late stop must not start a new recording.
use super::*;
#[path = "hold_mute.rs"]
pub(super) mod hold_mute;
use crate::{
    hotkey,
    shortcut::{SPACE_KEY, ShortcutMode},
};
use std::rc::Rc;
use voiceport_control::trace::StopSource;

#[derive(Default)]
struct Edges {
    pending: Cell<bool>,
    held: Cell<bool>,
    disarmed: Cell<bool>,
}

pub(super) struct Registration {
    generation: u64,
    edges: Rc<Edges>,
    // An error is remembered for this generation: keep the normal chord and
    // menu stop available instead of retrying registration on every poll.
    native: Option<hotkey::GlobalHotKey>,
}

impl Registration {
    fn new(generation: u64) -> Self {
        let edges = Rc::new(Edges::default());
        let observed = edges.clone();
        let mut native = hotkey::GlobalHotKey::on_event(move |event| match event {
            hotkey::HotKeyEvent::Press(_) => {
                observed.held.set(true);
                if !observed.disarmed.get() {
                    observed.pending.set(true);
                }
            }
            hotkey::HotKeyEvent::Release(_) => observed.held.set(false),
        });
        let native = native.register_stop_space().is_ok().then_some(native);
        Self {
            generation,
            edges,
            native,
        }
    }

    fn take_press(&self, generation: Option<u64>) -> bool {
        generation == Some(self.generation)
            && !self.edges.disarmed.get()
            && self.edges.pending.replace(false)
    }

    fn disarm(&self) {
        self.edges.pending.set(false);
        self.edges.disarmed.set(true);
    }

    fn keep_until_release(&self, down: bool) -> bool {
        // Unregistering on key-down would leak auto-repeat into the old draft.
        self.edges.held.get() && down
    }
}

impl Delegate {
    fn space_stop_generation(&self, c: &Controller) -> Option<u64> {
        let generation = c.space_stop_generation()?;
        let iv = self.ivars();
        if iv.quitting.get()
            || iv.shortcut_mode.get() != ShortcutMode::Toggle
            || self.settings_locked()
            || iv.context_menu_visible.get()
            || iv
                .quick_panel
                .get()
                .is_some_and(|panel| panel.is_shown() || panel.dictation_handoff_pending())
            || crate::delivery::Delivery::secure_input()
        {
            return None;
        }
        let app = NSApplication::sharedApplication(self.mtm());
        if app.modalWindow().is_some()
            || app.keyWindow().is_some_and(|window| {
                window.sheetParent().is_some() || window.attachedSheet().is_some()
            })
        {
            return None;
        }
        #[cfg(debug_assertions)]
        if iv.audio_fixture_stroke.get().is_some() {
            return None;
        }
        Some(generation)
    }

    pub(super) fn configured_mute_key(&self) -> Option<crate::shortcut::Shortcut> {
        let iv = self.ivars();
        if iv.shortcut_mode.get() != ShortcutMode::Toggle {
            return None;
        }
        iv.mute_shortcut.borrow().binding
    }

    /// Install after capture joins Recording. Drop on every exit, except for
    /// the physical stroke already consumed by the stop binding.
    pub(super) fn sync_space_stop(&self, c: &Controller) {
        let generation = self.space_stop_generation(c);
        self.sync_current_space_stop(generation);
        let key = self.configured_mute_key();
        let mut slot = self.ivars().mute_listener.borrow_mut();
        if let Some(active) = slot.as_ref() {
            active.check(c, generation);
            if generation == Some(active.generation()) && key.is_some() {
                return;
            }
            slot.take();
        }
        if let (Some(generation), Some(key)) = (c.space_stop_generation(), key)
            && let Some(gate) = c.hold_mute(generation)
        {
            // A press before registration has no matching native stroke.
            if gate.state() != crate::audio::MuteState::Open
                || self.space_stop_generation(c).is_none()
            {
                gate.interrupt();
                return;
            }
            *slot = hold_mute::Registration::install(self, c, generation, key);
        }
    }

    fn sync_current_space_stop(&self, generation: Option<u64>) {
        if generation.is_none() && self.ivars().space_stop.borrow().is_none() {
            return;
        }
        self.sync_space_stop_with(
            generation,
            hotkey::key_is_down(SPACE_KEY),
            Registration::new,
        );
    }

    fn sync_space_stop_with(
        &self,
        generation: Option<u64>,
        down: bool,
        register: impl FnOnce(u64) -> Registration,
    ) {
        let mut slot = self.ivars().space_stop.borrow_mut();
        if slot.as_ref().is_some_and(|current| {
            if let Some(native) = &current.native {
                native.reconcile_stop_space(down);
            }
            if generation == Some(current.generation) && !current.edges.disarmed.get() {
                return true;
            }
            current.disarm();
            current.keep_until_release(down)
        }) {
            return;
        }
        slot.take();
        // The start chord may itself contain Space. Do not arm until it comes up.
        if let Some(generation) = generation.filter(|_| !down) {
            *slot = Some(register(generation));
        }
    }

    pub(super) fn poll_space_stop(&self) {
        if self.ivars().space_stop.borrow().is_none() {
            return;
        }
        self.with_controller(|c| {
            if self.handle_space_stop(c) {
                self.suspend_space_stop();
            }
        });
    }

    fn handle_space_stop(&self, c: &mut Controller) -> bool {
        let generation = self.space_stop_generation(c);
        let stop = self
            .ivars()
            .space_stop
            .borrow()
            .as_ref()
            .is_some_and(|binding| binding.take_press(generation));
        if stop {
            c.stop_with_source(StopSource::Space);
        }
        stop
    }

    pub(super) fn suspend_space_stop(&self) {
        self.ivars().mute_listener.borrow_mut().take();
        self.sync_current_space_stop(None);
    }
}

#[cfg(debug_assertions)]
pub(super) fn isolated_regression(mtm: MainThreadMarker) {
    use crate::{audio::devices::fixture::Backend, local_models::SessionSource};
    let storage = tempfile::tempdir_in("/private/tmp").unwrap();
    let backend = Backend::new(crate::storage::Storage::at(storage.path().join("audio")));
    let d = Delegate::new(mtm);
    let mut c = Controller::new();
    c.automatic = false;
    let asr = c.install_audio_fixture(backend.clone());
    let fake = |generation| Registration {
        generation,
        edges: Rc::new(Edges::default()),
        native: None,
    };
    let start = |c: &mut Controller| {
        c.start_from_shortcut(None);
        assert_eq!(d.space_stop_generation(c), None, "not while preparing");
        c.poll_with_capture(|_| true, |_, _, _, _| Ok(false));
        assert_eq!(c.state.phase, Phase::Recording);
        c.state.generation()
    };

    assert_eq!(d.configured_mute_key(), None);
    let key = crate::shortcut::Shortcut::parse_binding("Control+Option+M").unwrap();
    d.ivars().mute_shortcut.borrow_mut().binding = Some(key);
    assert_eq!(d.configured_mute_key(), Some(key));
    let first = start(&mut c);
    assert_eq!(d.space_stop_generation(&c), Some(first));
    d.sync_space_stop_with(Some(first), true, |_| {
        panic!("start chord still owns Space")
    });
    assert!(d.ivars().space_stop.borrow().is_none());
    d.sync_space_stop_with(Some(first), false, fake);
    let edges = d
        .ivars()
        .space_stop
        .borrow()
        .as_ref()
        .unwrap()
        .edges
        .clone();
    edges.pending.set(true);
    edges.held.set(true);
    assert!(d.handle_space_stop(&mut c));
    assert_ne!(c.state.phase, Phase::Recording);
    assert!(c.state.accepts(first), "Space must stop, not cancel");
    assert!(!d.handle_space_stop(&mut c));
    d.sync_space_stop_with(None, true, |_| panic!("re-register after stopping"));
    assert!(
        d.ivars().space_stop.borrow().is_some(),
        "consume repeat until key-up"
    );
    d.sync_space_stop_with(None, false, |_| unreachable!());
    assert!(
        d.ivars().space_stop.borrow().is_none(),
        "ordinary Space restored"
    );

    let second = start(&mut c);
    d.sync_space_stop_with(Some(first), false, fake);
    d.ivars()
        .space_stop
        .borrow()
        .as_ref()
        .unwrap()
        .edges
        .pending
        .set(true);
    assert!(!d.handle_space_stop(&mut c));
    assert!(c.state.accepts(second) && c.state.phase == Phase::Recording);
    d.sync_space_stop_with(Some(second), false, fake);
    d.sync_space_stop_with(Some(second), false, |_| {
        panic!("retry unavailable shortcut")
    });
    let old = d
        .ivars()
        .space_stop
        .borrow()
        .as_ref()
        .unwrap()
        .edges
        .clone();
    old.pending.set(true);
    old.held.set(true);
    d.ivars().context_menu_visible.set(true);
    assert_eq!(d.space_stop_generation(&c), None);
    d.sync_space_stop_with(None, true, |_| unreachable!());
    d.ivars().context_menu_visible.set(false);
    assert!(
        !d.handle_space_stop(&mut c),
        "do not replay an edge across the menu"
    );
    d.sync_space_stop_with(Some(second), false, fake);
    assert!(!d.handle_space_stop(&mut c));
    d.ivars().shortcut_mode.set(ShortcutMode::Hold);
    assert_eq!(d.configured_mute_key(), None);
    assert_eq!(d.space_stop_generation(&c), None);
    assert!(!d.handle_space_stop(&mut c));
    assert_eq!(c.state.phase, Phase::Recording);
    c.cancel();
    assert_eq!(d.space_stop_generation(&c), None);
    d.ivars().shortcut_mode.set(ShortcutMode::Toggle);
    c.start_pinned_with_permissions(SessionSource::ChatGpt, "en".into(), false, || {
        ("authorized", "denied")
    })
    .unwrap();
    c.poll_with_capture(|_| true, |_, _, _, _| Ok(false));
    assert_eq!(c.state.phase, Phase::Recording);
    assert_eq!(
        d.space_stop_generation(&c),
        None,
        "CLI/trial owns a different operation"
    );
    assert!(!d.handle_space_stop(&mut c));
    assert_eq!(c.state.phase, Phase::Recording);
    c.cancel();
    asr.assert_no_job();
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    println!(
        "space_stop: guarded toggle stop, held start/repeat, stale generations, menu, Hold and pinned operation passed"
    );
}
