//! In-process debug fixture. No environment variable can enable this backend.
use super::*;
use crate::storage::Storage;
use objc2::AllocAnyThread;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Condvar, Weak, atomic::AtomicU32, mpsc},
};

thread_local! { static BACKEND: RefCell<Option<Backend>> = const { RefCell::new(None) }; }

pub(in crate::audio) fn current() -> Option<Backend> {
    BACKEND.with(|slot| slot.borrow().clone())
}

pub(in crate::audio) fn set_current(backend: Option<Backend>) {
    BACKEND.with(|slot| slot.replace(backend));
}

#[derive(Clone)]
pub(crate) struct Backend(Arc<State>);

type AbandonGate = Arc<(Mutex<bool>, Condvar)>;

enum OpenGate {
    Manual(mpsc::Receiver<bool>),
    Abandon(AbandonGate),
}

struct State {
    pub storage: Storage,
    default: AtomicU32,
    missing: AtomicU32,
    replaced_uid: AtomicU32,
    authorized: AtomicBool,
    sample: AtomicU32,
    frames: AtomicU32,
    opens: AtomicU32,
    starts: AtomicU32,
    attached: AtomicU32,
    released: AtomicU32,
    open_gates: Mutex<VecDeque<OpenGate>>,
    abandon_gate: Mutex<Option<(AbandonGate, usize)>>,
    next_start_changes: Mutex<VecDeque<(u32, bool)>>,
    next_binding_status: Mutex<VecDeque<i32>>,
    #[cfg(test)]
    next_engine_start_status: Mutex<Option<i32>>,
    first_input_rate: AtomicU32,
    release_gate: Mutex<Option<(mpsc::Receiver<bool>, mpsc::Sender<()>)>>,
    default_gate: QueryGate,
    default_details_gate: QueryGate,
    final_id_gate: QueryGate,
    explicit_attach_gate: QueryGate,
    matches_gate: QueryGate,
    sample_gate: QueryGate,
    first_write_gate: QueryGate,
    rejected_binding_gate: QueryGate,
    final_recovery_check_gate: QueryGate,
    tap_clock_ms: AtomicU32,
    valid_host_time: AtomicBool,
    default_admission: Mutex<Weak<DefaultAdmission>>,
    current_tap: Mutex<Weak<TapGate>>,
}

type QueryGate = Mutex<Option<(mpsc::Receiver<()>, mpsc::Sender<()>)>>;

fn block_query(gate: &QueryGate) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
    let (resume, next) = mpsc::sync_channel(1);
    let (entered, observed) = mpsc::channel();
    *gate.lock().unwrap() = Some((next, entered));
    (resume, observed)
}

fn pause_query(gate: &QueryGate) {
    let pending = gate.lock().unwrap().take();
    if let Some((resume, entered)) = pending {
        let _ = entered.send(());
        let _ = resume.recv();
    }
}

impl Backend {
    pub(crate) fn new(storage: Storage) -> Self {
        Self(Arc::new(State {
            storage,
            default: AtomicU32::new(1),
            missing: AtomicU32::new(0),
            replaced_uid: AtomicU32::new(0),
            authorized: AtomicBool::new(true),
            sample: AtomicU32::new(0.125_f32.to_bits()),
            frames: AtomicU32::new(1024),
            opens: AtomicU32::new(0),
            starts: AtomicU32::new(0),
            attached: AtomicU32::new(0),
            released: AtomicU32::new(0),
            open_gates: Mutex::default(),
            abandon_gate: Mutex::default(),
            next_start_changes: Mutex::default(),
            next_binding_status: Mutex::default(),
            #[cfg(test)]
            next_engine_start_status: Mutex::default(),
            first_input_rate: AtomicU32::new(48_000),
            release_gate: Mutex::default(),
            default_gate: Mutex::default(),
            default_details_gate: Mutex::default(),
            final_id_gate: Mutex::default(),
            explicit_attach_gate: Mutex::default(),
            matches_gate: Mutex::default(),
            sample_gate: Mutex::default(),
            first_write_gate: Mutex::default(),
            rejected_binding_gate: Mutex::default(),
            final_recovery_check_gate: Mutex::default(),
            tap_clock_ms: AtomicU32::new(0),
            valid_host_time: AtomicBool::new(true),
            default_admission: Mutex::default(),
            current_tap: Mutex::default(),
        }))
    }

    pub(crate) fn block_next_open(&self) -> mpsc::SyncSender<bool> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0
            .open_gates
            .lock()
            .unwrap()
            .push_back(OpenGate::Manual(rx));
        tx
    }

    pub(crate) fn block_next_open_until_abandon(&self) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        *self.0.abandon_gate.lock().unwrap() = Some((gate.clone(), Arc::strong_count(&self.0)));
        self.0
            .open_gates
            .lock()
            .unwrap()
            .push_back(OpenGate::Abandon(gate));
    }

    pub(crate) fn after_timeout_abandon(&self) {
        let Some((gate, baseline)) = self.0.abandon_gate.lock().unwrap().take() else {
            return;
        };
        {
            let (released, ready) = &*gate;
            *released.lock().unwrap() = true;
            ready.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Arc::strong_count(&self.0) > baseline {
            assert!(
                Instant::now() < deadline,
                "synthetic audio worker did not return after timeout abandon"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn reject_next_binding(&self, code: i32) {
        self.0.next_binding_status.lock().unwrap().push_back(code);
    }

    #[cfg(test)]
    pub(crate) fn reject_next_engine_start(&self, code: i32) {
        *self.0.next_engine_start_status.lock().unwrap() = Some(code);
    }

    pub(crate) fn reconfigure_next_start(&self, sample_rate: u32) {
        self.0
            .next_start_changes
            .lock()
            .unwrap()
            .push_back((sample_rate, false));
    }

    pub(crate) fn reconfigure_next_start_with_error(&self, sample_rate: u32) {
        self.0
            .next_start_changes
            .lock()
            .unwrap()
            .push_back((sample_rate, true));
    }

    pub(crate) fn reconfigure_open_input(&self, rate: u32) {
        self.0.first_input_rate.store(rate, Ordering::Release);
        self.0
            .current_tap
            .lock()
            .unwrap()
            .upgrade()
            .unwrap()
            .invalidate();
    }

    #[cfg(test)]
    pub(crate) fn set_first_input_rate(&self, rate: u32) {
        self.0.first_input_rate.store(rate, Ordering::Release);
    }

    pub(crate) fn notify_engine_configuration(&self) {
        self.0
            .current_tap
            .lock()
            .unwrap()
            .upgrade()
            .unwrap()
            .configuration_changed();
    }

    pub(crate) fn block_next_release(&self) -> (mpsc::SyncSender<bool>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::sync_channel(1);
        let (entered, observed) = mpsc::channel();
        *self.0.release_gate.lock().unwrap() = Some((rx, entered));
        (tx, observed)
    }

    pub(crate) fn block_next_samples(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.sample_gate)
    }

    pub(crate) fn block_first_frame_write(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.first_write_gate)
    }

    pub(in crate::audio) fn after_first_frame_write(&self) {
        pause_query(&self.0.first_write_gate);
    }

    pub(crate) fn block_rejected_binding(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.rejected_binding_gate)
    }

    pub(crate) fn block_final_recovery_check(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.final_recovery_check_gate)
    }

    pub(in crate::audio) fn before_final_recovery_check(&self) {
        pause_query(&self.0.final_recovery_check_gate);
    }

    pub(crate) fn block_next_default_query(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.default_gate)
    }

    pub(crate) fn block_next_default_details(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.default_details_gate)
    }

    pub(crate) fn block_next_final_default_id(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.final_id_gate)
    }

    pub(crate) fn block_next_explicit_attach(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.explicit_attach_gate)
    }

    pub(super) fn before_explicit_attach(&self) {
        pause_query(&self.0.explicit_attach_gate);
    }

    pub(crate) fn block_next_matches(&self) -> (mpsc::SyncSender<()>, mpsc::Receiver<()>) {
        block_query(&self.0.matches_gate)
    }

    pub(crate) fn set_tap_clock_ms(&self, offset: u32) {
        self.0.tap_clock_ms.store(offset, Ordering::Release);
    }

    pub(super) fn tap_clock_offset(&self) -> Duration {
        Duration::from_millis(self.0.tap_clock_ms.load(Ordering::Acquire).into())
    }

    pub(crate) fn set_valid_host_time(&self, valid: bool) {
        self.0.valid_host_time.store(valid, Ordering::Release);
    }

    pub(super) fn watch_default(&self, admission: &Arc<DefaultAdmission>) {
        *self.0.default_admission.lock().unwrap() = Arc::downgrade(admission);
    }

    pub(super) fn final_default_input_id(&self) -> u32 {
        let id = self.0.default.load(Ordering::Acquire);
        pause_query(&self.0.final_id_gate);
        id
    }

    // The property's new value can be readable before its notification arrives.
    pub(crate) fn notify_default_changed(&self) -> bool {
        let admission = self.0.default_admission.lock().unwrap().upgrade();
        if let Some(admission) = admission {
            admission.invalidate();
            true
        } else {
            false
        }
    }

    pub(crate) fn counts(&self) -> (u32, u32, u32, u32) {
        let read = |n: &AtomicU32| n.load(Ordering::Acquire);
        (
            read(&self.0.opens),
            read(&self.0.starts),
            read(&self.0.attached),
            read(&self.0.released),
        )
    }

    pub(crate) fn references(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    pub(crate) fn set_default(&self, id: u32) {
        self.0.default.store(id, Ordering::Release);
    }

    // Simulate reuse of a numeric device ID without delivering a default notification.
    pub(crate) fn replace_device_uid(&self, id: u32) {
        self.0.replaced_uid.store(id, Ordering::Release);
    }

    pub(crate) fn disconnect(&self, id: u32) {
        self.0.missing.store(id, Ordering::Release);
    }

    pub(crate) fn set_samples(&self, frames: u32, sample: f32) {
        assert!(frames <= 1024);
        self.0.sample.store(sample.to_bits(), Ordering::Release);
        self.0.frames.store(frames, Ordering::Release);
    }

    pub(crate) fn deliver_pcm(&self, rate: f64, frames: u32, sample: f32) {
        // Model a fresh capture. A block delivered immediately after release
        // must start after release, not be backdated into the hold.
        let first = next_tick(audio_host_time());
        std::thread::sleep(Duration::from_secs_f64(f64::from(frames) / rate));
        self.deliver_pcm_at(rate, frames, sample, first);
    }

    pub(crate) fn deliver_pcm_at(&self, rate: f64, frames: u32, sample: f32, first: u64) {
        let tap = self.0.current_tap.lock().unwrap().upgrade().unwrap();
        let format = unsafe {
            AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                rate,
                1,
            )
            .unwrap()
        };
        let pcm = fixture_pcm(&format, frames, sample);
        tap.consume(&pcm, &format, || Some(first));
    }

    pub(crate) fn set_authorized(&self, allowed: bool) {
        self.0.authorized.store(allowed, Ordering::Release);
    }

    pub(crate) fn authorized(&self) -> bool {
        self.0.authorized.load(Ordering::Acquire)
    }

    pub(in crate::audio) fn storage(&self) -> &Storage {
        &self.0.storage
    }

    fn device(&self, id: u32) -> Option<Device> {
        if id == 0 || self.0.missing.load(Ordering::Acquire) == id {
            return None;
        }
        Some(Device {
            id,
            uid: if self.0.replaced_uid.load(Ordering::Acquire) == id {
                format!("fixture-{id}-replacement")
            } else {
                format!("fixture-{id}")
            },
            name: format!("Synthetic input {id}"),
        })
    }

    pub(super) fn open<T>(
        &self,
        device: &Device,
        check: &impl Fn() -> Result<(), String>,
        prepare: &impl Fn(&AVAudioFormat) -> Result<T, String>,
    ) -> Result<(OpenInput, T), OpenError> {
        check()?;
        // Synthetic equivalent of inputNode returning after a blocked hardware
        // initialization. The same open/commit guards run before device use.
        {
            let _input_node = capture_trace::enter(Stage::InputNode);
            let gate = self.0.open_gates.lock().unwrap().pop_front();
            self.0.opens.fetch_add(1, Ordering::Release);
            let released = match gate {
                Some(OpenGate::Manual(gate)) => gate.recv() == Ok(true),
                Some(OpenGate::Abandon(gate)) => {
                    let (released, ready) = &*gate;
                    let mut released = released.lock().unwrap();
                    while !*released {
                        released = ready.wait(released).unwrap();
                    }
                    true
                }
                None => true,
            };
            if !released {
                return Err(OpenError::Unavailable(
                    "Synthetic input initialization failed.".into(),
                ));
            }
            check()?;
            capture_trace::checkpoint(|startup, ms| startup.node_ready_ms = Some(ms));
        }
        check()?;
        let binding = self.0.next_binding_status.lock().unwrap().pop_front();
        if let Some(code) = binding {
            let result = binding_status(code);
            if result.is_err() {
                pause_query(&self.0.rejected_binding_gate);
            }
            result?;
        }
        let sample_rate = if device.id == 1 {
            self.0.first_input_rate.load(Ordering::Acquire) as f64
        } else {
            16_000.0
        };
        let format = unsafe {
            AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                sample_rate,
                1,
            )
            .unwrap()
        };
        let pcm = fixture_pcm(
            &format,
            self.0.frames.load(Ordering::Acquire),
            f32::from_bits(self.0.sample.load(Ordering::Acquire)),
        );
        let prepared = prepare(&format)?;
        check()?;
        self.0.starts.fetch_add(1, Ordering::Release);
        let input = OpenInput {
            native: InputEngine::Synthetic(Input {
                backend: self.clone(),
                device: device.clone(),
                pcm,
            }),
            format,
            gate: Arc::default(),
            default_watch: None,
            next_check: Instant::now(),
        };
        *self.0.current_tap.lock().unwrap() = Arc::downgrade(&input.gate);
        // Model a configuration notification after the engine has read its
        // initial format, without starting CoreAudio or querying permissions.
        let mut started = Ok(());
        if device.id == 1
            && let Some((sample_rate, start_failed)) =
                self.0.next_start_changes.lock().unwrap().pop_front()
        {
            self.0
                .first_input_rate
                .store(sample_rate, Ordering::Release);
            input.gate.invalidate();
            if start_failed {
                started = Err(OpenError::Unavailable(
                    "Synthetic engine start failed.".into(),
                ));
            }
        }
        #[cfg(test)]
        if let Some(code) = self.0.next_engine_start_status.lock().unwrap().take() {
            let error = unsafe {
                NSError::errorWithDomain_code_userInfo(NSOSStatusErrorDomain, code as isize, None)
            };
            started = Err(engine_start_error(error));
        }
        input.verify_opened(device, check, started)?;
        Ok((input, prepared))
    }
}

impl Inventory for Backend {
    fn inputs(&self) -> Result<Vec<Device>, String> {
        Ok([1, 2]
            .into_iter()
            .filter_map(|id| self.device(id))
            .collect())
    }

    fn default_candidate(&self) -> Result<Option<Device>, String> {
        // Match HAL: capture the ID before looking up the device details.
        let id = self.0.default.load(Ordering::Acquire);
        pause_query(&self.0.default_gate);
        let details = self.device(id);
        pause_query(&self.0.default_details_gate);
        Ok(details)
    }

    fn default_id(&self) -> Result<u32, String> {
        match self.final_default_input_id() {
            0 => Err("Synthetic default input readback failed.".into()),
            id => Ok(id),
        }
    }

    fn observe_default(
        &self,
        admission: &Arc<DefaultAdmission>,
    ) -> Result<Option<DefaultListener>, String> {
        self.watch_default(admission);
        Ok(None)
    }
}

fn fixture_pcm(format: &AVAudioFormat, frames: u32, sample: f32) -> Retained<AVAudioPCMBuffer> {
    unsafe {
        let pcm = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
            AVAudioPCMBuffer::alloc(),
            format,
            1024,
        )
        .unwrap();
        pcm.setFrameLength(frames);
        std::slice::from_raw_parts_mut((*pcm.floatChannelData()).as_ptr(), frames as usize)
            .fill(sample);
        pcm
    }
}

pub(super) struct Input {
    pub backend: Backend,
    device: Device,
    pcm: Retained<AVAudioPCMBuffer>,
}

impl Input {
    pub(super) fn healthy(&self) -> bool {
        self.backend
            .device(self.device.id)
            .is_some_and(|current| current.same_input(&self.device))
    }

    pub(super) fn input_health(&self) -> Result<(), InputHealth> {
        pause_query(&self.backend.0.matches_gate);
        let current = self
            .backend
            .device(self.device.id)
            .ok_or(InputHealth::DeviceDisconnected)?;
        if !current.same_input(&self.device) {
            return Err(InputHealth::DeviceUnverified);
        }
        Ok(())
    }

    pub(super) fn format_unchanged(&self) -> bool {
        self.device.id != 1
            || unsafe { self.pcm.format().sampleRate() }
                == self.backend.0.first_input_rate.load(Ordering::Acquire) as f64
    }

    pub(super) fn attached(&self) {
        self.backend.0.attached.fetch_add(1, Ordering::Release);
    }

    pub(super) fn pulse(&self, gate: &TapGate, format: &AVAudioFormat) {
        pause_query(&self.backend.0.sample_gate);
        if self.healthy() {
            gate.consume(&self.pcm, format, || {
                self.backend
                    .0
                    .valid_host_time
                    .load(Ordering::Acquire)
                    .then(audio_host_time)
            });
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let gate = self.backend.0.release_gate.lock().unwrap().take();
        if let Some((resume, entered)) = gate {
            let _ = entered.send(());
            let _ = resume.recv();
        }
        self.backend.0.released.fetch_add(1, Ordering::Release);
    }
}
