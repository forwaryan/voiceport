//! Local playback of a single, explicitly selected failed GUI recording.
use crate::storage::Recording;
use objc2::{AnyThread, rc::Retained};
use objc2_avf_audio::AVAudioPlayer;
use objc2_foundation::NSData;
use std::sync::{Arc, Weak};

trait Player {
    fn play(&self) -> bool;
    fn playing(&self) -> bool;
    fn stop(&self);
}

impl Player for Retained<AVAudioPlayer> {
    fn play(&self) -> bool {
        unsafe { AVAudioPlayer::play(self) }
    }

    fn playing(&self) -> bool {
        unsafe { self.isPlaying() }
    }

    fn stop(&self) {
        unsafe { AVAudioPlayer::stop(self) }
    }
}

fn prepare(bytes: Vec<u8>) -> Option<Box<dyn Player>> {
    // AVAudioPlayer owns the data for playback. It never reopens a pathname.
    let data = NSData::from_vec(bytes);
    let player =
        unsafe { AVAudioPlayer::initWithData_error(AVAudioPlayer::alloc(), &data) }.ok()?;
    Some(Box::new(player))
}

struct Active {
    generation: u64,
    recording: Weak<Recording>,
    player: Box<dyn Player>,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.player.stop();
    }
}

#[derive(Default)]
pub(super) struct Playback {
    active: Option<Active>,
    failed: Option<u64>,
}

impl Playback {
    pub(super) fn start(&mut self, generation: u64, recording: &Arc<Recording>) {
        self.start_with(generation, recording, prepare);
    }

    fn start_with(
        &mut self,
        generation: u64,
        recording: &Arc<Recording>,
        prepare: impl FnOnce(Vec<u8>) -> Option<Box<dyn Player>>,
    ) {
        self.stop();
        self.failed = Some(generation);
        let Some(player) = recording.playback_bytes().ok().and_then(prepare) else {
            return;
        };
        // Decoding may take time. Recheck the lease and file before emitting sound.
        if recording.verify_playback_file().is_err() || !player.play() {
            player.stop();
            return;
        }
        self.failed = None;
        self.active = Some(Active {
            generation,
            recording: Arc::downgrade(recording),
            player,
        });
    }

    pub(super) fn stop(&mut self) {
        self.active = None;
        self.failed = None;
    }

    pub(super) fn playing(&self, generation: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.generation == generation)
    }

    pub(super) fn failed(&self, generation: u64) -> bool {
        self.failed == Some(generation)
    }

    pub(super) fn poll(&mut self, current: Option<(u64, &Arc<Recording>)>) {
        let Some((generation, recording)) = current else {
            self.stop();
            return;
        };
        if self.failed != Some(generation) {
            self.failed = None;
        }
        if let Some(active) = &self.active {
            if active.generation != generation
                || !active.recording.ptr_eq(&Arc::downgrade(recording))
            {
                self.stop();
            } else if recording.verify_playback_file().is_err() {
                self.active = None;
                self.failed = Some(generation);
            } else if !active.player.playing() {
                self.stop();
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::{cell::Cell, fs, rc::Rc};

    #[derive(Default)]
    pub(crate) struct Fake {
        starts: Cell<usize>,
        pub(crate) stops: Cell<usize>,
        playing: Cell<bool>,
        reject: Cell<bool>,
    }

    impl Player for Rc<Fake> {
        fn play(&self) -> bool {
            self.starts.set(self.starts.get() + 1);
            self.playing.set(!self.reject.get());
            self.playing.get()
        }
        fn playing(&self) -> bool {
            self.playing.get()
        }
        fn stop(&self) {
            self.stops.set(self.stops.get() + 1);
            self.playing.set(false);
        }
    }

    fn fixture() -> (tempfile::TempDir, Arc<Recording>) {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let recording = Storage::at(temp.path().canonicalize().unwrap().join("store"))
            .create_recording()
            .unwrap();
        fs::write(recording.path(), b"synthetic").unwrap();
        recording.secure_audio_file().unwrap();
        recording.validate_finalized().unwrap();
        (temp, Arc::new(recording))
    }

    pub(crate) fn start(
        playback: &mut Playback,
        generation: u64,
        recording: &Arc<Recording>,
        fake: &Rc<Fake>,
    ) {
        playback.start_with(generation, recording, |bytes| {
            assert_eq!(bytes, b"synthetic");
            Some(Box::new(fake.clone()))
        });
    }

    #[test]
    fn only_explicit_start_plays_and_stop_or_completion_releases_without_retaining_lease() {
        let (_temp, recording) = fixture();
        let fake = Rc::new(Fake::default());
        let mut playback = Playback::default();
        playback.poll(Some((7, &recording)));
        assert_eq!(fake.starts.get(), 0);
        start(&mut playback, 7, &recording, &fake);
        assert!(playback.playing(7));
        assert_eq!(Arc::strong_count(&recording), 1);
        playback.stop();
        playback.stop();
        assert_eq!(fake.stops.get(), 1);
        start(&mut playback, 7, &recording, &fake);
        fake.playing.set(false);
        playback.poll(Some((7, &recording)));
        assert!(!playback.playing(7) && !playback.failed(7));
        assert_eq!((fake.starts.get(), fake.stops.get()), (2, 2));
    }

    #[test]
    fn stale_identity_or_lost_eligibility_stops_and_drop_stops_once() {
        let (_temp, recording) = fixture();
        let (_other_temp, other) = fixture();
        let fake = Rc::new(Fake::default());
        let mut playback = Playback::default();
        for current in [Some((8, &recording)), Some((7, &other)), None] {
            start(&mut playback, 7, &recording, &fake);
            playback.poll(current);
            assert!(!playback.playing(7));
        }
        start(&mut playback, 7, &recording, &fake);
        drop(playback);
        assert_eq!((fake.starts.get(), fake.stops.get()), (4, 4));
    }

    #[test]
    fn invalid_files_never_reach_preparation_even_after_retry_validation() {
        for change in [
            "missing",
            "replacement",
            "linked",
            "same-size",
            "lease",
            "marker",
        ] {
            let (_temp, recording) = fixture();
            let path = recording.path();
            let directory = path.parent().unwrap();
            match change {
                "missing" => fs::remove_file(path).unwrap(),
                "replacement" => {
                    fs::remove_file(path).unwrap();
                    fs::write(path, b"synthetic").unwrap();
                }
                "linked" => fs::hard_link(path, directory.join("link")).unwrap(),
                "same-size" => {
                    fs::write(path, b"different").unwrap();
                    recording.validate_finalized().unwrap();
                }
                "lease" => fs::remove_file(directory.join("lease")).unwrap(),
                "marker" => fs::remove_file(directory.join("session.json")).unwrap(),
                _ => unreachable!(),
            }
            let mut playback = Playback::default();
            playback.start_with(7, &recording, |_| panic!("invalid {change}"));
            assert!(playback.failed(7) && !playback.playing(7));
        }
    }

    #[test]
    fn replacement_during_preparation_or_playback_is_rejected() {
        let (_temp, recording) = fixture();
        let fake = Rc::new(Fake::default());
        let mut playback = Playback::default();
        playback.start_with(7, &recording, |_| {
            fs::remove_file(recording.path()).unwrap();
            Some(Box::new(fake.clone()))
        });
        assert_eq!(fake.starts.get(), 0);
        assert!(playback.failed(7));
        let (_temp, recording) = fixture();
        start(&mut playback, 7, &recording, &fake);
        fs::remove_file(recording.path()).unwrap();
        playback.poll(Some((7, &recording)));
        assert!(!playback.playing(7) && playback.failed(7));
        assert_eq!((fake.starts.get(), fake.stops.get()), (1, 2));
    }

    #[test]
    fn unsealed_empty_and_oversized_files_are_rejected_before_decoding() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let recording = Storage::at(temp.path().canonicalize().unwrap().join("store"))
            .create_recording()
            .unwrap();
        recording.secure_audio_file().unwrap();
        assert!(recording.validate_finalized().is_err());
        fs::write(recording.path(), b"synthetic").unwrap();
        assert!(recording.playback_bytes().is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(recording.path())
            .unwrap()
            .set_len(5 * 1024 * 1024)
            .unwrap();
        recording.validate_finalized().unwrap();
        assert!(recording.playback_bytes().is_err());
    }

    #[test]
    fn native_decoder_rejects_invalid_bytes_without_playing() {
        assert!(prepare(b"not an audio container".to_vec()).is_none());
    }

    #[test]
    fn decoder_or_start_failure_is_local_and_scoped_to_the_attempt() {
        let (_temp, recording) = fixture();
        let mut playback = Playback::default();
        playback.start_with(7, &recording, |_| None);
        assert!(playback.failed(7));
        let fake = Rc::new(Fake::default());
        fake.reject.set(true);
        start(&mut playback, 7, &recording, &fake);
        assert!(playback.failed(7) && !playback.playing(7));
        assert_eq!(fake.stops.get(), 1);
        playback.poll(Some((8, &recording)));
        assert!(!playback.failed(7));
        assert_eq!(recording.playback_bytes().unwrap(), b"synthetic");
    }
}
