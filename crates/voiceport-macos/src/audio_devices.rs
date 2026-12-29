//! CoreAudio input inventory and verified, per-engine input routing. Never sets
//! the Mac's default device. HAL object IDs are transient; only UIDs are saved.
use super::capture_trace::{self, Stage};
use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject,
};
use objc2_audio_toolbox::{
    AudioUnitGetProperty, AudioUnitSetProperty, kAudioOutputUnitProperty_CurrentDevice,
    kAudioUnitScope_Global,
};
use objc2_avf_audio::{
    AVAudioEngine, AVAudioEngineConfigurationChangeNotification, AVAudioFormat, AVAudioInputNode,
    AVAudioPCMBuffer, AVAudioTime,
};
use objc2_core_audio::*;
use voiceport_control::trace::CaptureSelection;
#[cfg(debug_assertions)]
#[path = "audio_device_fixture.rs"]
pub(crate) mod fixture;
use objc2_foundation::{
    NSError, NSNotification, NSNotificationCenter, NSOSStatusErrorDomain, NSObjectProtocol,
};
use std::{
    ptr::{self, NonNull},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Device {
    id: u32,
    pub uid: String,
    pub name: String,
}

impl Device {
    fn same_input(&self, other: &Self) -> bool {
        self.id == other.id && self.uid == other.uid
    }

    pub fn label(&self) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, self.uid.as_bytes());
        let id = digest.as_ref();
        format!(
            "{} · {:02X}{:02X}{:02X}{:02X}",
            self.name, id[0], id[1], id[2], id[3]
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fallback {
    Missing,
    InventoryFailed,
    OpenFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Route {
    device: Device,
    fallback: Option<Fallback>,
    recovered: bool,
    follows_default: bool,
}

impl Route {
    pub fn summary(&self) -> String {
        let note = match self.fallback {
            Some(Fallback::Missing) => " · 指定设备不可用，临时使用系统输入",
            Some(Fallback::InventoryFailed) => " · 设备列表读取失败，临时使用系统输入",
            Some(Fallback::OpenFailed) => " · 无法打开指定设备，临时使用系统输入",
            None => "",
        };
        format!(
            "{}{note}{}",
            self.device.label(),
            if self.recovered {
                " · 已恢复录音"
            } else {
                ""
            }
        )
    }
}

trait Inventory {
    fn inputs(&self) -> Result<Vec<Device>, String>;
    fn system_input(&self) -> Result<Device, String> {
        self.default_candidate()?
            .ok_or_else(|| "macOS 当前没有可用的系统输入。".into())
    }
    fn default_candidate(&self) -> Result<Option<Device>, String>;
    fn default_id(&self) -> Result<u32, String>;
    fn observe_default(
        &self,
        admission: &Arc<DefaultAdmission>,
    ) -> Result<Option<DefaultListener>, String>;
}

fn with_inventory<T>(f: impl FnOnce(&dyn Inventory) -> T) -> T {
    #[cfg(debug_assertions)]
    if let Some(fixture) = fixture::current() {
        return f(&fixture);
    }
    f(&Hal)
}

#[derive(Debug)]
pub(super) enum OpenError {
    Unavailable(String),
    Unverified(String),
    BindingRejected(String),
    EngineStartRejected(String),
    Reconfigured,
    AdmissionClosed,
}

impl From<OpenError> for String {
    fn from(error: OpenError) -> Self {
        error.message()
    }
}

impl From<&str> for OpenError {
    fn from(message: &str) -> Self {
        Self::Unverified(message.into())
    }
}

impl From<String> for OpenError {
    fn from(message: String) -> Self {
        Self::Unverified(message)
    }
}

impl OpenError {
    // Retry eligibility must not change the meaning of a terminal failure.
    fn without_startup_retry(self) -> Self {
        match self {
            Self::BindingRejected(message) => Self::Unverified(message),
            Self::EngineStartRejected(message) => Self::Unavailable(message),
            error => error,
        }
    }

    pub fn message(self) -> String {
        match self {
            Self::Unavailable(message)
            | Self::Unverified(message)
            | Self::BindingRejected(message)
            | Self::EngineStartRejected(message) => message,
            Self::Reconfigured => "打开麦克风时系统音频已重新配置，请重新开始。".into(),
            Self::AdmissionClosed => "音频操作已停止或取消。".into(),
        }
    }
}

fn verify_acceptance_input(device: &Device) -> Result<(), OpenError> {
    if let Some(config) = crate::acceptance::current() {
        require_built_in_input(device, &config.preferences.microphone_uid, |id| {
            read_property(id, kAudioDevicePropertyTransportType, 0_u32)
        })?;
    }
    Ok(())
}

fn require_built_in_input(
    device: &Device,
    pinned_uid: &str,
    transport: impl FnOnce(u32) -> Result<u32, String>,
) -> Result<(), OpenError> {
    if device.uid != pinned_uid || transport(device.id)? != kAudioDeviceTransportTypeBuiltIn {
        return Err(OpenError::Unavailable(
            "Acceptance requires the pinned built-in input.".into(),
        ));
    }
    Ok(())
}

// No speculative "actual" route: only a successful, verified open can publish it.
fn open_route<T>(
    inventory: &dyn Inventory,
    preferred_uid: Option<&str>,
    recovered: bool,
    check: &impl Fn() -> Result<(), String>,
    mut open: impl FnMut(&Device, Option<&DefaultWatch>) -> Result<T, OpenError>,
) -> Result<(Route, T, Option<DefaultWatch>), OpenError> {
    check()?;
    let mut rejected = None;
    let mut fallback = None;
    let mut uncertain = false;
    if let Some(uid) = preferred_uid {
        let devices = inventory.inputs();
        check()?;
        match devices {
            Ok(devices) => match devices.into_iter().find(|d| d.uid == uid) {
                Some(device) => match open(&device, None) {
                    Ok(input) => {
                        return Ok((
                            Route {
                                device,
                                fallback,
                                recovered,
                                follows_default: false,
                            },
                            input,
                            None,
                        ));
                    }
                    Err(OpenError::AdmissionClosed) => return Err(OpenError::AdmissionClosed),
                    Err(error) => {
                        uncertain =
                            matches!(error, OpenError::Unverified(_) | OpenError::Reconfigured);
                        rejected = Some((device, error));
                        fallback = Some(Fallback::OpenFailed);
                    }
                },
                None => fallback = Some(Fallback::Missing),
            },
            Err(_) => {
                uncertain = true;
                fallback = Some(Fallback::InventoryFailed);
            }
        }
    }
    // A verified reconfiguration can exhaust the retry budget without
    // leaving the preferred device's identity uncertain at Stop.
    let verified_reconfiguration = matches!(&rejected, Some((_, OpenError::Reconfigured)));
    let failed = |error: OpenError| {
        let verified_stop = verified_reconfiguration && matches!(error, OpenError::AdmissionClosed);
        if uncertain && !verified_stop {
            OpenError::Unverified(error.message())
        } else {
            error
        }
    };
    let default = || -> Result<_, OpenError> {
        check()?;
        // Start observing before the HAL captures the ID for the combined lookup.
        let admission = Arc::new(DefaultAdmission::default());
        let listener = inventory.observe_default(&admission)?;
        check()?;
        let device = inventory.default_candidate()?.ok_or_else(|| {
            failed(OpenError::Unavailable(
                "macOS 当前没有可用的系统输入。".into(),
            ))
        })?;
        check()?;
        Ok((device, admission, listener))
    };
    // If this fails we are not returning the earlier preferred-device error.
    let (device, admission, listener) =
        default().inspect_err(|_| capture_trace::clear_system_error())?;
    if let Some((preferred, error)) = rejected
        && device.same_input(&preferred)
    {
        return Err(error);
    }
    let watch = DefaultWatch {
        id: device.id,
        admission,
        _listener: listener,
    };
    let input = match open(&device, Some(&watch)).map_err(failed) {
        Err(error @ OpenError::Unavailable(_)) if recovered => {
            let still_default = inventory
                .default_candidate()
                .inspect_err(|_| capture_trace::clear_system_error())?
                .is_some_and(|current| device.same_input(&current));
            check().inspect_err(|_| capture_trace::clear_system_error())?;
            return Err(if still_default && watch.verify(inventory, check).is_ok() {
                error
            } else {
                capture_trace::clear_system_error();
                OpenError::Unverified(INPUT_CHANGED.into())
            });
        }
        result => result?,
    };
    if preferred_uid == Some(device.uid.as_str()) {
        fallback = None;
    }
    Ok((
        Route {
            device,
            fallback,
            recovered,
            follows_default: true,
        },
        input,
        Some(watch),
    ))
}

struct Hal;
const SYSTEM: u32 = kAudioObjectSystemObject as u32;
const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const MAX_LIST_BYTES: u32 = 64 * 1024;

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn status(code: i32) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("CoreAudio 错误（{code}）"))
    }
}

fn read_property<T>(id: u32, selector: u32, mut value: T) -> Result<T, String> {
    let mut property = address(selector, GLOBAL);
    let expected = size_of::<T>() as u32;
    let mut size = expected;
    // All callers supply the exact ABI type for this selector and an initialized
    // output; the successful native result must occupy precisely that size.
    status(unsafe {
        AudioObjectGetPropertyData(
            id,
            NonNull::from(&mut property),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    })?;
    if size != expected {
        return Err("系统音频设备属性格式不正确。".into());
    }
    Ok(value)
}

fn string_property(id: u32, selector: u32) -> Result<String, String> {
    let reference = read_property::<CFStringRef>(id, selector, ptr::null())?;
    if reference.is_null() {
        return Err("系统音频设备标识不可用。".into());
    }
    // CoreAudio returns retained CFStrings for the device UID and object name.
    Ok(unsafe { CFString::wrap_under_create_rule(reference) }.to_string())
}

fn list_size(id: u32, property: &mut AudioObjectPropertyAddress) -> Result<u32, String> {
    let mut size = 0_u32;
    status(unsafe {
        AudioObjectGetPropertyDataSize(
            id,
            NonNull::from(property),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    })?;
    Ok(size)
}

fn identity(id: u32) -> Result<String, String> {
    let uid = string_property(id, kAudioDevicePropertyDeviceUID)?;
    if uid.is_empty() {
        return Err("系统音频设备没有有效标识。".into());
    }
    Ok(uid)
}

fn alive(id: u32) -> Result<bool, String> {
    Ok(read_property(id, kAudioDevicePropertyDeviceIsAlive, 0_u32)? != 0)
}

fn input_device(id: u32) -> Result<Option<Device>, String> {
    if id == 0 {
        return Ok(None);
    }
    let mut streams = address(kAudioDevicePropertyStreams, INPUT);
    // Some output-only devices omit the input-scope property entirely.
    if !unsafe { AudioObjectHasProperty(id, NonNull::from(&mut streams)) }
        || list_size(id, &mut streams)? == 0
        || !alive(id)?
    {
        return Ok(None);
    }
    let uid = identity(id)?;
    let name = string_property(id, kAudioObjectPropertyName)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未命名输入设备".into());
    Ok(Some(Device { id, uid, name }))
}

impl Inventory for Hal {
    fn inputs(&self) -> Result<Vec<Device>, String> {
        let mut property = address(kAudioHardwarePropertyDevices, GLOBAL);
        let mut size = list_size(SYSTEM, &mut property)?;
        let word = size_of::<u32>() as u32;
        if size > MAX_LIST_BYTES || !size.is_multiple_of(word) {
            return Err("系统音频设备列表格式不正确。".into());
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut ids = vec![0_u32; (size / word) as usize];
        status(unsafe {
            AudioObjectGetPropertyData(
                SYSTEM,
                NonNull::from(&mut property),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(ids.as_mut_ptr()).unwrap().cast(),
            )
        })?;
        if size as usize > ids.len() * size_of::<u32>() || !size.is_multiple_of(word) {
            return Err("系统音频设备列表已更改，请刷新。".into());
        }
        ids.truncate((size / word) as usize);
        let mut devices = Vec::new();
        for id in ids {
            if let Some(device) = input_device(id)? {
                devices.push(device);
            }
        }
        devices.sort_by(|a, b| (&a.name, &a.uid).cmp(&(&b.name, &b.uid)));
        devices.dedup_by(|a, b| a.uid == b.uid);
        Ok(devices)
    }

    fn default_candidate(&self) -> Result<Option<Device>, String> {
        input_device(Hal::default_input_id()?)
    }

    fn default_id(&self) -> Result<u32, String> {
        Self::default_input_id()
    }

    fn observe_default(
        &self,
        admission: &Arc<DefaultAdmission>,
    ) -> Result<Option<DefaultListener>, String> {
        DefaultListener::new(admission).map(Some)
    }
}

impl Hal {
    fn default_input_id() -> Result<u32, String> {
        read_property(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, 0_u32)
    }
}

pub(crate) fn inputs() -> Result<Vec<Device>, String> {
    #[cfg(debug_assertions)]
    if let Some(fixture) = fixture::current() {
        return fixture.inputs();
    }
    Hal.inputs()
}

/// Menu metadata only. Capture still resolves and verifies its own input route.
pub(crate) fn menu_input_name(preferred: Option<&str>) -> Result<Option<String>, String> {
    if let Some(uid) = preferred {
        return inputs().map(|devices| {
            devices
                .into_iter()
                .find(|device| device.uid == uid)
                .map(|device| device.label())
        });
    }
    #[cfg(debug_assertions)]
    if let Some(fixture) = fixture::current() {
        return fixture.system_input().map(|device| Some(device.label()));
    }
    Hal.system_input().map(|device| Some(device.label()))
}

/// A read-only preview. Route admission still checks the actual opened input.
pub(super) fn system_input_preview() -> Result<Device, String> {
    fn confirm(device: Device, current: u32) -> Result<Device, String> {
        if device.id != current {
            return Err("读取时系统默认输入已变化，请刷新。".into());
        }
        Ok(device)
    }

    #[cfg(debug_assertions)]
    if let Some(fixture) = fixture::current() {
        return confirm(fixture.system_input()?, fixture.final_default_input_id());
    }
    confirm(Hal.system_input()?, Hal::default_input_id()?)
}

fn binding_status(code: i32) -> Result<(), OpenError> {
    status(code).map_err(|message| {
        capture_trace::native_failed(Some(code as isize));
        if code == kAudioHardwareIllegalOperationError {
            OpenError::BindingRejected(message)
        } else {
            OpenError::Unverified(message)
        }
    })
}

fn engine_start_error(error: Retained<NSError>) -> OpenError {
    let os_status = (&*error.domain() == unsafe { NSOSStatusErrorDomain }).then(|| error.code());
    capture_trace::native_failed(os_status);
    if os_status == Some(kAudioHardwareIllegalOperationError as isize) {
        OpenError::EngineStartRejected(format!(
            "启动麦克风时系统音频拒绝操作（CoreAudio {}）。",
            error.code()
        ))
    } else {
        OpenError::Unavailable("系统未能启动麦克风。".into())
    }
}

fn unit_device(node: &AVAudioInputNode) -> Result<u32, String> {
    let unit = unsafe { node.audioUnit() };
    if unit.is_null() {
        return Err("麦克风音频单元不可用。".into());
    }
    let mut id = 0_u32;
    let mut size = size_of::<u32>() as u32;
    status(unsafe {
        AudioUnitGetProperty(
            unit,
            kAudioOutputUnitProperty_CurrentDevice,
            kAudioUnitScope_Global,
            0,
            NonNull::from(&mut id).cast(),
            NonNull::from(&mut size),
        )
    })?;
    if id == 0 || size != size_of::<u32>() as u32 {
        return Err("无法确认实际打开的输入设备。".into());
    }
    Ok(id)
}

#[derive(Clone, Copy)]
pub(super) enum FirstFrameStep {
    Check,
    Publish,
}

pub(super) type PublishFirstFrame<'a> = Option<&'a dyn Fn(FirstFrameStep) -> bool>;
type Consumer = dyn Fn(&AVAudioPCMBuffer, PublishFirstFrame<'_>, Option<u64>) + Send + Sync;

// The first configuration notification can suspend a tap that has yet to
// deliver a frame. Revalidation is one-shot; other invalidations are permanent.
#[derive(Default)]
pub(super) struct TapGate {
    consumer: Mutex<Option<Box<Consumer>>>,
    state: AtomicU8,
    initial_deadline: OnceLock<Instant>,
    verified: OnceLock<VerifiedTap>,
}

struct VerifiedTap {
    host_time: u64,
    first_frame_deadline: Instant,
}

impl TapGate {
    const STARTING: u8 = 0;
    const SUSPENDED: u8 = 1;
    const VERIFIED: u8 = 2;
    const ADMITTING: u8 = 3;
    const STREAMING: u8 = 4;
    const CLOSED: u8 = 5;
    const INITIAL_ADMITTING: u8 = 6;
    const INITIAL_EXPIRED: u8 = 7;

    pub(super) fn is_valid(&self) -> bool {
        matches!(
            self.state_at(tap_now),
            Self::STARTING
                | Self::INITIAL_ADMITTING
                | Self::VERIFIED
                | Self::ADMITTING
                | Self::STREAMING
        )
    }

    fn initial_expired(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::INITIAL_EXPIRED
    }

    /// The original tap shares this deadline with the Controller. Keep expiry
    /// latched even when the callback detects it before the Controller polls.
    /// Reconfigured taps retain the existing verified-frame deadline.
    pub(super) fn expire_initial_at(&self, now: Instant) -> bool {
        if self
            .initial_deadline
            .get()
            .is_some_and(|deadline| now >= *deadline)
        {
            return match self
                .state
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                    matches!(state, Self::STARTING | Self::INITIAL_ADMITTING)
                        .then_some(Self::INITIAL_EXPIRED)
                }) {
                Ok(_) | Err(Self::INITIAL_EXPIRED) => true,
                Err(_) => false,
            };
        }
        self.initial_expired()
    }

    fn awaiting_first_frame(state: u8) -> bool {
        matches!(state, Self::VERIFIED | Self::ADMITTING)
    }

    fn state_at(&self, now: impl FnOnce() -> Instant) -> u8 {
        let state = self.state.load(Ordering::Acquire);
        if !Self::awaiting_first_frame(state)
            || now() < self.verified.get().unwrap().first_frame_deadline
        {
            return state;
        }
        // Expiry can revoke a pending claim even if the callback acquired it
        // while the clock was being read. A published first frame survives.
        match self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Self::awaiting_first_frame(current).then_some(Self::CLOSED)
            }) {
            Ok(_) => Self::CLOSED,
            Err(current) => current,
        }
    }

    fn suspended(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::SUSPENDED
    }

    fn configuration_changed(&self) {
        let _ = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| match state {
                Self::STARTING => Some(Self::SUSPENDED),
                Self::INITIAL_EXPIRED => None,
                _ => Some(Self::CLOSED),
            });
    }

    fn resume(&self, host_time: u64, now: Instant) -> bool {
        if self
            .verified
            .set(VerifiedTap {
                host_time,
                first_frame_deadline: now + super::worker::WAIT,
            })
            .is_err()
        {
            return false;
        }
        self.state
            .compare_exchange(
                Self::SUSPENDED,
                Self::VERIFIED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(super) fn consume(
        &self,
        buffer: &AVAudioPCMBuffer,
        expected_format: &AVAudioFormat,
        host_time: impl FnOnce() -> Option<u64>,
    ) {
        self.consume_at(buffer, expected_format, host_time, tap_now);
    }

    fn consume_at(
        &self,
        buffer: &AVAudioPCMBuffer,
        expected_format: &AVAudioFormat,
        host_time: impl FnOnce() -> Option<u64>,
        now: impl Fn() -> Instant,
    ) {
        let mut state = self.state.load(Ordering::Acquire);
        if matches!(
            state,
            Self::SUSPENDED
                | Self::ADMITTING
                | Self::INITIAL_ADMITTING
                | Self::CLOSED
                | Self::INITIAL_EXPIRED
        ) {
            return;
        }
        let host_time = host_time();
        // A native callback can deliver buffered PCM captured while admission
        // was suspended. Require a fresh timestamp and the verified format.
        if state != Self::STARTING
            && let Some(verified) = self.verified.get()
            && (host_time.is_none_or(|time| time <= verified.host_time)
                || *unsafe { buffer.format() } != *expected_format)
        {
            return;
        }
        if let Ok(slot) = self.consumer.lock()
            && let Some(consume) = slot.as_ref()
        {
            let nonempty = unsafe { buffer.frameLength() } != 0;
            if state == Self::STARTING && self.initial_deadline.get().is_some() {
                if !nonempty {
                    if !self.expire_initial_at(now()) && self.state.load(Ordering::Acquire) == state
                    {
                        consume(buffer, None, host_time);
                    }
                    return;
                }
                if self
                    .state
                    .compare_exchange(
                        state,
                        Self::INITIAL_ADMITTING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_err()
                {
                    return;
                }
                if !self.expire_initial_at(now())
                    && self.state.load(Ordering::Acquire) == Self::INITIAL_ADMITTING
                {
                    // Commit from inside the consumer, only after its potentially
                    // blocking work. Expiry can still revoke the pending claim.
                    consume(
                        buffer,
                        Some(&|step| {
                            if self.expire_initial_at(now()) {
                                return false;
                            }
                            match step {
                                FirstFrameStep::Check => matches!(
                                    self.state.load(Ordering::Acquire),
                                    Self::INITIAL_ADMITTING | Self::STREAMING
                                ),
                                FirstFrameStep::Publish => matches!(
                                    self.state.compare_exchange(
                                        Self::INITIAL_ADMITTING,
                                        Self::STREAMING,
                                        Ordering::AcqRel,
                                        Ordering::Acquire,
                                    ),
                                    Ok(_) | Err(Self::STREAMING)
                                ),
                            }
                        }),
                        host_time,
                    );
                }
                let _ = self.state.compare_exchange(
                    Self::INITIAL_ADMITTING,
                    Self::STARTING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                return;
            }
            if state == Self::VERIFIED && nonempty {
                // Claim admission after qualifying the buffer. A subsequent
                // pre-deadline sample proves the claim was timely. Until it
                // is published, expiry and invalidation can still revoke it.
                if self
                    .state
                    .compare_exchange(state, Self::ADMITTING, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                state = Self::ADMITTING;
            }
            if Self::awaiting_first_frame(state) && self.state_at(now) != state {
                return;
            }
            let next = if nonempty { Self::STREAMING } else { state };
            // A notification or a later verification cannot re-admit a
            // callback that entered with an earlier state.
            if self
                .state
                .compare_exchange(state, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                consume(buffer, None, host_time);
            }
        }
    }

    fn invalidate(&self) {
        self.state.store(Self::CLOSED, Ordering::Release);
    }

    fn close(&self) {
        self.invalidate();
        self.consumer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

// Sticky across both engines in one opening. A notification after attachment
// is ignored by the pinned tap and its health checks.
#[derive(Default)]
struct DefaultAdmission(AtomicBool);

impl DefaultAdmission {
    fn pending(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }

    fn invalidate(&self) {
        self.0.store(true, Ordering::Release);
    }
}

struct DefaultListener(block2::RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>);

impl DefaultListener {
    fn new(admission: &Arc<DefaultAdmission>) -> Result<Self, String> {
        let observed = Arc::downgrade(admission);
        // CoreAudio copies the block and calls it on delivery with a null queue.
        // Only touch the admission state here, even if delivery is reentrant.
        let listener =
            block2::RcBlock::new(move |_: u32, _: NonNull<AudioObjectPropertyAddress>| {
                if let Some(admission) = observed.upgrade() {
                    admission.invalidate();
                }
            });
        let mut property = address(kAudioHardwarePropertyDefaultInputDevice, GLOBAL);
        status(unsafe {
            AudioObjectAddPropertyListenerBlock(
                SYSTEM,
                NonNull::from(&mut property),
                None,
                block2::RcBlock::as_ptr(&listener),
            )
        })?;
        Ok(Self(listener))
    }
}

impl Drop for DefaultListener {
    fn drop(&mut self) {
        let mut property = address(kAudioHardwarePropertyDefaultInputDevice, GLOBAL);
        if let Err(error) = status(unsafe {
            AudioObjectRemovePropertyListenerBlock(
                SYSTEM,
                NonNull::from(&mut property),
                None,
                block2::RcBlock::as_ptr(&self.0),
            )
        }) {
            eprintln!("无法移除系统输入监听：{error}");
        }
    }
}

const INPUT_CHANGED: &str = "准备期间麦克风已变化，请重新开始。";

struct DefaultWatch {
    id: u32,
    admission: Arc<DefaultAdmission>,
    _listener: Option<DefaultListener>,
}

impl DefaultWatch {
    fn verify(
        &self,
        inventory: &dyn Inventory,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<(), OpenError> {
        check()?;
        let current = inventory.default_id();
        check()?;
        if current != Ok(self.id) || !self.admission.pending() {
            return Err(INPUT_CHANGED.into());
        }
        Ok(())
    }
}

fn verify_route_identity(
    inventory: &dyn Inventory,
    device: &Device,
    watch: Option<&DefaultWatch>,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), OpenError> {
    check()?;
    let unchanged = if let Some(watch) = watch {
        if !watch.admission.pending() {
            return Err(INPUT_CHANGED.into());
        }
        inventory
            .default_candidate()?
            .is_some_and(|current| device.same_input(&current))
    } else {
        inventory
            .inputs()?
            .iter()
            .any(|current| device.same_input(current))
    };
    check()?;
    if !unchanged {
        return Err(INPUT_CHANGED.into());
    }
    if let Some(watch) = watch {
        // The default can change while the captured device's details are read.
        watch.verify(inventory, check)?;
    }
    Ok(())
}

fn verify_reopen(
    inventory: &dyn Inventory,
    device: &Device,
    watch: Option<&DefaultWatch>,
    check: &impl Fn() -> Result<(), String>,
    can_reopen: &impl Fn() -> bool,
) -> Result<(), OpenError> {
    verify_route_identity(inventory, device, watch, check)?;
    if !can_reopen() {
        // The numeric ID can survive a UID change during the final ID read.
        verify_route_identity(inventory, device, watch, check)?;
        return Err(OpenError::AdmissionClosed);
    }
    Ok(())
}

// The same budget covers engine startup and tap admission.
struct ReopenBudget {
    remaining: u8,
    retry_startup_rejection: bool,
}

impl ReopenBudget {
    fn reopen<T>(
        &mut self,
        mut result: Result<T, OpenError>,
        verify: impl Fn() -> Result<(), OpenError>,
        open: impl Fn() -> Result<T, OpenError>,
    ) -> Result<T, OpenError> {
        loop {
            let error = match result {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let rejection = matches!(
                error,
                OpenError::BindingRejected(_) | OpenError::EngineStartRejected(_)
            );
            if !(matches!(error, OpenError::Reconfigured)
                || rejection && self.retry_startup_rejection)
            {
                return Err(error.without_startup_retry());
            }
            if let Err(verification) = verify() {
                // The original native rejection did not cause this returned
                // error: no second native operation was attempted.
                capture_trace::clear_system_error();
                return Err(verification);
            }
            if self.remaining == 0 {
                return Err(error.without_startup_retry());
            }
            self.retry_startup_rejection &= !rejection;
            self.remaining -= 1;
            capture_trace::clear_system_error();
            result = open();
        }
    }
}

pub(super) type InitialInput = PreparedInput<()>;

pub(super) struct PreparedInput<T> {
    route: Route,
    input: OpenInput,
    prepared: T,
    budget: ReopenBudget,
}

impl PreparedInput<()> {
    pub fn format(&self) -> Retained<AVAudioFormat> {
        self.input.format.clone()
    }

    pub fn admit<T>(
        self,
        check: &impl Fn() -> Result<(), String>,
        mut attach: impl FnMut(&Route, &OpenInput) -> Result<T, OpenError>,
    ) -> Result<(Route, OpenInput, T), OpenError> {
        self.admit_prepared(
            check,
            validate_initial,
            || true,
            |route, input, ()| attach(route, input),
        )
    }
}

impl<T> PreparedInput<T> {
    pub fn admit_prepared<U>(
        self,
        check: &impl Fn() -> Result<(), String>,
        prepare: impl Fn(&AVAudioFormat) -> Result<T, String>,
        can_reopen: impl Fn() -> bool,
        mut attach: impl FnMut(&Route, &OpenInput, T) -> Result<U, OpenError>,
    ) -> Result<(Route, OpenInput, U), OpenError> {
        let Self {
            route,
            mut input,
            mut prepared,
            mut budget,
        } = self;
        loop {
            let admitted = input
                .verify_start(&route, check)
                .and_then(|()| attach(&route, &input, prepared));
            match admitted {
                Ok(output) => return Ok((route, input, output)),
                Err(error @ OpenError::Reconfigured) => {
                    let watch = input.default_watch.take();
                    drop(input);
                    (input, prepared) = with_inventory(|inventory| {
                        budget.reopen(
                            Err(error),
                            || {
                                verify_reopen(
                                    inventory,
                                    &route.device,
                                    watch.as_ref(),
                                    check,
                                    &can_reopen,
                                )
                            },
                            || {
                                let selection = if route.fallback.is_some() {
                                    CaptureSelection::Fallback
                                } else if route.follows_default {
                                    CaptureSelection::Default
                                } else {
                                    CaptureSelection::Preferred
                                };
                                capture_trace::selected(selection);
                                OpenInput::open_checked(
                                    inventory,
                                    &route.device,
                                    watch.as_ref(),
                                    check,
                                    &can_reopen,
                                    &prepare,
                                )
                            },
                        )
                    })?;
                    input.default_watch = watch;
                }
                Err(OpenError::AdmissionClosed) if !can_reopen() => {
                    // Admission checked the default ID, but an unchanged ID
                    // does not prove the same device is still there.
                    with_inventory(|inventory| {
                        verify_route_identity(
                            inventory,
                            &route.device,
                            input.default_watch.as_ref(),
                            check,
                        )
                    })?;
                    return Err(OpenError::AdmissionClosed);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn tap_now() -> Instant {
    let now = Instant::now();
    #[cfg(debug_assertions)]
    if let Some(backend) = fixture::current() {
        return now + backend.tap_clock_offset();
    }
    now
}

// AVAudioTime host ticks use the system's Mach clock.
#[allow(deprecated)]
pub(super) fn audio_host_time() -> u64 {
    unsafe { libc::mach_absolute_time() }
}

#[cfg(any(test, debug_assertions))]
// Consecutive Mach clock reads can return the same tick.
pub(in crate::audio) fn next_tick(cutoff: u64) -> u64 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let now = audio_host_time();
        if now > cutoff {
            return now;
        }
        assert!(std::time::Instant::now() < deadline);
        std::hint::spin_loop();
    }
}

struct NativeInput {
    engine: Retained<AVAudioEngine>,
    node: Retained<AVAudioInputNode>,
    input_format: Retained<AVAudioFormat>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

pub(super) struct OpenInput {
    native: InputEngine,
    pub format: Retained<AVAudioFormat>,
    gate: Arc<TapGate>,
    default_watch: Option<DefaultWatch>,
    next_check: Instant,
}

enum InputEngine {
    Native(NativeInput),
    #[cfg(debug_assertions)]
    Synthetic(fixture::Input),
}

pub(super) enum InputHealth {
    TapInvalid,
    InitialFrameExpired,
    EngineStopped,
    DeviceDisconnected,
    DeviceUnverified,
    FormatChanged,
}

pub(super) enum StartupRevalidation {
    Resumed,
    Rejected(InputHealth),
}

fn validate_initial(format: &AVAudioFormat) -> Result<(), String> {
    super::validate_format(format).map_err(str::to_owned)
}

impl OpenInput {
    pub fn select(
        preferred: Option<&str>,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<InitialInput, OpenError> {
        Self::select_prepared(preferred, false, check, validate_initial, || true)
    }

    pub fn select_prepared<T>(
        preferred: Option<&str>,
        recovered: bool,
        check: &impl Fn() -> Result<(), String>,
        prepare: impl Fn(&AVAudioFormat) -> Result<T, String>,
        can_reopen: impl Fn() -> bool,
    ) -> Result<PreparedInput<T>, OpenError> {
        let mut budget = ReopenBudget {
            remaining: if recovered { 1 } else { 2 },
            retry_startup_rejection: !recovered,
        };
        with_inventory(|inventory| {
            let (route, (mut input, prepared), watch) =
                open_route(inventory, preferred, recovered, check, |device, watch| {
                    let attempt = || {
                        let selection = match (watch, preferred) {
                            (None, _) => CaptureSelection::Preferred,
                            (Some(_), Some(uid)) if uid != device.uid => CaptureSelection::Fallback,
                            _ => CaptureSelection::Default,
                        };
                        capture_trace::selected(selection);
                        Self::open_checked(inventory, device, watch, check, &can_reopen, &prepare)
                    };
                    budget.reopen(
                        attempt(),
                        || verify_reopen(inventory, device, watch, check, &can_reopen),
                        attempt,
                    )
                })?;
            input.default_watch = watch;
            Ok(PreparedInput {
                route,
                input,
                prepared,
                budget,
            })
        })
    }

    fn open_checked<T>(
        inventory: &dyn Inventory,
        device: &Device,
        watch: Option<&DefaultWatch>,
        check: &impl Fn() -> Result<(), String>,
        can_open: &impl Fn() -> bool,
        prepare: &impl Fn(&AVAudioFormat) -> Result<T, String>,
    ) -> Result<(Self, T), OpenError> {
        let verify = || {
            check()?;
            super::Recorder::check_microphone()?;
            check()
        };
        let check_admission = || -> Result<(), OpenError> {
            if let Some(watch) = watch {
                watch.verify(inventory, &verify)?;
            } else {
                verify()?;
            }
            if !can_open() {
                // With no native open to verify UID, re-read identity before
                // treating this as a verified interruption.
                verify_route_identity(inventory, device, watch, &verify)?;
                return Err(OpenError::AdmissionClosed);
            }
            Ok(())
        };
        capture_trace::clear_system_error();
        let _opening = capture_trace::enter(Stage::Opening);
        check_admission()?;
        if crate::acceptance::current().is_some() {
            let pinned = verify_acceptance_input(device);
            // The HAL transport read can block. Recheck authorization,
            // deadlines, the default route and Stop before native open.
            check_admission()?;
            pinned?;
        }
        #[cfg(debug_assertions)]
        if let Some(fixture) = fixture::current() {
            return fixture.open(device, check, prepare);
        }
        // Drain this attempt's native temporaries before reopening the device.
        autoreleasepool(|_| Self::open(device, check, prepare))
    }

    fn open<T>(
        device: &Device,
        check: &impl Fn() -> Result<(), String>,
        prepare: &impl Fn(&AVAudioFormat) -> Result<T, String>,
    ) -> Result<(Self, T), OpenError> {
        check()?;
        let engine = unsafe { AVAudioEngine::new() };
        check()?;
        let node = {
            let _input_node = capture_trace::enter(Stage::InputNode);
            let node = unsafe { engine.inputNode() };
            check()?;
            capture_trace::checkpoint(|startup, ms| startup.node_ready_ms = Some(ms));
            node
        };
        check()?;
        let unit = unsafe { node.audioUnit() };
        if unit.is_null() {
            return Err(OpenError::Unavailable("麦克风音频单元不可用。".into()));
        }
        if unit_device(&node).ok() != Some(device.id) {
            check()?;
            binding_status(unsafe {
                AudioUnitSetProperty(
                    unit,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    0,
                    ptr::from_ref(&device.id).cast(),
                    size_of::<u32>() as u32,
                )
            })?;
        }
        check()?;
        if unit_device(&node)? != device.id {
            return Err(OpenError::Unverified("系统没有采用所选麦克风。".into()));
        }
        check()?;
        let format = unsafe { node.outputFormatForBus(0) };
        let input_format = unsafe { node.inputFormatForBus(0) };
        let prepared = prepare(&format)?;
        check()?;
        let gate = Arc::new(TapGate::default());
        let sink = gate.clone();
        let tap_format = format.clone();
        let tap = block2::RcBlock::new(
            move |buffer: NonNull<AVAudioPCMBuffer>, time: NonNull<AVAudioTime>| {
                autoreleasepool(|_| unsafe {
                    let buffer = buffer.as_ref();
                    let time = time.as_ref();
                    sink.consume(buffer, &tap_format, || {
                        time.isHostTimeValid().then(|| time.hostTime())
                    });
                });
            },
        );
        let observed = gate.clone();
        let notification = block2::RcBlock::new(move |_: NonNull<NSNotification>| {
            observed.configuration_changed();
        });
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(AVAudioEngineConfigurationChangeNotification),
                Some(&engine),
                None,
                &notification,
            )
        };
        unsafe {
            node.installTapOnBus_bufferSize_format_block(
                0,
                1024,
                None,
                block2::RcBlock::as_ptr(&tap),
            );
        }
        let native = NativeInput {
            engine,
            node,
            input_format,
            observer,
        };
        // Construct the owner before prepare/start so failures also close the tap.
        let input = Self {
            native: InputEngine::Native(native),
            format,
            gate,
            default_watch: None,
            next_check: Instant::now(),
        };
        let native = match &input.native {
            InputEngine::Native(native) => native,
            #[cfg(debug_assertions)]
            InputEngine::Synthetic(_) => unreachable!(),
        };
        check()?;
        let started = {
            let _starting = capture_trace::enter(Stage::Starting);
            unsafe { native.engine.prepare() };
            check()?;
            let started =
                unsafe { native.engine.startAndReturnError() }.map_err(engine_start_error);
            check()?;
            started
        };
        input.verify_opened(device, check, started)?;
        Ok((input, prepared))
    }

    fn verify_opened(
        &self,
        device: &Device,
        check: &impl Fn() -> Result<(), String>,
        started: Result<(), OpenError>,
    ) -> Result<(), OpenError> {
        let verify = || check().inspect_err(|_| capture_trace::clear_system_error());
        verify()?;
        let matches = started.map(|()| self.matches(device));
        verify()?;
        // A started engine can be provisionally prepared with its tap closed.
        // The route (including the default listener) is checked before admission.
        if !(self.gate.is_valid() || self.gate.suspended() && matches!(matches.as_ref(), Ok(true)))
        {
            capture_trace::clear_system_error();
            return Err(OpenError::Reconfigured);
        }
        if !matches? {
            return Err(OpenError::Unverified(
                "无法确认所选麦克风已使用预期格式打开。".into(),
            ));
        }
        capture_trace::checkpoint(|startup, ms| startup.engine_ready_ms = Some(ms));
        Ok(())
    }

    pub fn verify_start(
        &self,
        route: &Route,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<(), OpenError> {
        check()?;
        let same_input = self.matches(&route.device);
        check()?;
        if route.follows_default {
            let watch = self
                .default_watch
                .as_ref()
                .expect("default route owns its listener");
            let same_default = with_inventory(|inventory| inventory.system_input())
                .is_ok_and(|current| route.device.same_input(&current));
            check()?;
            if !same_default || !watch.admission.pending() {
                return Err(INPUT_CHANGED.into());
            }
        }
        // SUSPENDED is provisional until attach has completed its last
        // device readback. A permanently closed tap still needs a reopen.
        match self.gate.state.load(Ordering::Acquire) {
            TapGate::CLOSED => Err(OpenError::Reconfigured),
            TapGate::SUSPENDED => Ok(()),
            _ if same_input => Ok(()),
            _ => Err(INPUT_CHANGED.into()),
        }
    }

    #[cfg(test)]
    fn attach(
        &self,
        route: &Route,
        check: &impl Fn() -> Result<(), String>,
        accepting: impl Fn() -> bool + Send + Sync + 'static,
        consume: impl Fn(&AVAudioPCMBuffer) + Send + Sync + 'static,
    ) -> Result<(), OpenError> {
        self.attach_consumer(
            route,
            check,
            accepting,
            false,
            || {},
            move |buffer, _, _| consume(buffer),
        )
    }

    /// Runs `on_attached` after installing the verified consumer, before the
    /// tap unlocks. The callback may publish in-memory state and must not call
    /// back into the tap or native input.
    pub(super) fn attach_consumer(
        &self,
        route: &Route,
        check: &impl Fn() -> Result<(), String>,
        accepting: impl Fn() -> bool + Send + Sync + 'static,
        initial_recording: bool,
        on_attached: impl FnOnce(),
        consume: impl Fn(&AVAudioPCMBuffer, PublishFirstFrame<'_>, Option<u64>) + Send + Sync + 'static,
    ) -> Result<(), OpenError> {
        check()?;
        if let Some(watch) = &self.default_watch {
            // Details/UID and Speech setup can block. Read only the default ID
            // here, outside the tap lock, with no further route lookup.
            with_inventory(|inventory| watch.verify(inventory, check))?;
        } else {
            #[cfg(debug_assertions)]
            if let Some(backend) = fixture::current() {
                backend.before_explicit_attach();
            }
        }
        let mut slot = loop {
            let slot = self.gate.consumer.lock().expect("newly opened tap gate");
            if self
                .default_watch
                .as_ref()
                .is_some_and(|watch| !watch.admission.pending())
            {
                return Err(INPUT_CHANGED.into());
            }
            if self.gate.is_valid() {
                break slot;
            }
            // A notice can arrive during the final default read, or after the
            // explicit route was checked. Keep the prepared consumer, but do
            // native readbacks without the tap lock. Resume is one-shot.
            drop(slot);
            if !self.resume_startup(route, check, &accepting)? {
                return Err(OpenError::Reconfigured);
            }
        };
        if !accepting() {
            return Err(OpenError::AdmissionClosed);
        }
        if initial_recording {
            // Publish the one shared cutoff before the tap can run the sink.
            self.gate
                .initial_deadline
                .set(Instant::now() + super::worker::WAIT)
                .unwrap();
        }
        *slot = Some(Box::new(move |buffer, publish, host_time| {
            if accepting() {
                match publish {
                    Some(publish) => consume(
                        buffer,
                        Some(&|step| accepting() && publish(step)),
                        host_time,
                    ),
                    None => consume(buffer, None, host_time),
                }
            }
        }));
        if initial_recording {
            capture_trace::checkpoint(|startup, ms| startup.attached_ms = Some(ms));
        }
        on_attached();
        #[cfg(debug_assertions)]
        if let InputEngine::Synthetic(input) = &self.native {
            input.attached();
        }
        Ok(())
    }

    pub(super) fn tap(&self) -> std::sync::Weak<TapGate> {
        Arc::downgrade(&self.gate)
    }

    fn matches(&self, device: &Device) -> bool {
        self.input_health(device).is_ok()
    }

    fn input_health(&self, device: &Device) -> Result<(), InputHealth> {
        match &self.native {
            InputEngine::Native(input) => {
                if !unsafe { input.engine.isRunning() } {
                    return Err(InputHealth::EngineStopped);
                }
                if unit_device(&input.node).ok() != Some(device.id) {
                    return Err(InputHealth::DeviceUnverified);
                }
                match alive(device.id) {
                    Ok(true) => {}
                    Ok(false) => return Err(InputHealth::DeviceDisconnected),
                    Err(_) => return Err(InputHealth::DeviceUnverified),
                }
                if identity(device.id).as_ref() != Ok(&device.uid) {
                    return Err(InputHealth::DeviceUnverified);
                }
                if unsafe { input.node.outputFormatForBus(0) } != self.format {
                    return Err(InputHealth::FormatChanged);
                }
                Ok(())
            }
            #[cfg(debug_assertions)]
            InputEngine::Synthetic(input) => input.input_health(),
        }
    }

    pub(super) fn resume_startup(
        &self,
        route: &Route,
        check: &impl Fn() -> Result<(), String>,
        accepting: impl FnOnce() -> bool,
    ) -> Result<bool, OpenError> {
        self.revalidate_startup(route, check, accepting)
            .map(|result| matches!(result, StartupRevalidation::Resumed))
    }

    pub(super) fn revalidate_startup(
        &self,
        route: &Route,
        check: &impl Fn() -> Result<(), String>,
        accepting: impl FnOnce() -> bool,
    ) -> Result<StartupRevalidation, OpenError> {
        use StartupRevalidation::{Rejected, Resumed};

        if !self.gate.suspended() {
            return Ok(Rejected(InputHealth::TapInvalid));
        }
        check()?;
        super::Recorder::check_microphone()?;
        // The transport read can block. Read it before the engine's identity
        // and formats. These ordered reads are not an atomic HAL snapshot.
        let input_health = verify_acceptance_input(&route.device)
            .map_err(|_| InputHealth::DeviceUnverified)
            .and_then(|()| self.input_health(&route.device))
            .and_then(|()| {
                self.input_format_unchanged()
                    .then_some(())
                    .ok_or(InputHealth::FormatChanged)
            });
        check()?;
        if let Err(failure) = input_health {
            return Ok(Rejected(failure));
        }
        // HAL notification delivery can lag a default change during the
        // device/format queries. Read the numeric default last.
        let same_default = self
            .default_watch
            .as_ref()
            .is_none_or(|watch| with_inventory(|inventory| inventory.default_id()) == Ok(watch.id));
        super::Recorder::check_microphone()?;
        check()?;
        if same_default
            && accepting()
            && self
                .default_watch
                .as_ref()
                .is_none_or(|watch| watch.admission.pending())
            && self.gate.resume(audio_host_time(), tap_now())
        {
            Ok(Resumed)
        } else {
            Ok(Rejected(InputHealth::TapInvalid))
        }
    }

    fn input_format_unchanged(&self) -> bool {
        match &self.native {
            InputEngine::Native(input) => {
                (unsafe { input.node.inputFormatForBus(0) }) == input.input_format
            }
            #[cfg(debug_assertions)]
            InputEngine::Synthetic(input) => input.format_unchanged(),
        }
    }

    /// A previously admitted tap can be salvaged only after positive loss
    /// evidence, not after an unexplained device/UID/format readback failure.
    pub fn revoke_and_confirm_loss(&self, route: &Route) -> bool {
        let invalidated = !self.gate.is_valid();
        self.gate.close();
        invalidated || self.device_loss_observed(route)
    }

    pub(super) fn device_loss_observed(&self, route: &Route) -> bool {
        match &self.native {
            InputEngine::Native(_) => {
                alive(route.device.id) == Ok(false)
                    || Hal.inputs().is_ok_and(|devices| {
                        devices.iter().all(|device| device.uid != route.device.uid)
                    })
            }
            #[cfg(debug_assertions)]
            InputEngine::Synthetic(input) => !input.healthy(),
        }
    }

    pub fn healthy(&mut self, route: &Route, force: bool) -> bool {
        match self.check_health(route, force) {
            Ok(()) => true,
            // First-frame expiry is a failed attempt, not an input disconnect.
            Err(InputHealth::InitialFrameExpired) => !force,
            Err(_) => false,
        }
    }

    pub(super) fn check_health(&mut self, route: &Route, force: bool) -> Result<(), InputHealth> {
        self.check_tap()?;
        #[cfg(debug_assertions)]
        if let InputEngine::Synthetic(input) = &self.native {
            input.pulse(&self.gate, &self.format);
        }
        let now = Instant::now();
        if !force && now < self.next_check {
            return Ok(());
        }
        self.next_check = now + Duration::from_millis(350);
        self.input_health(&route.device)
    }

    pub(super) fn check_tap(&self) -> Result<(), InputHealth> {
        if self.gate.is_valid() {
            Ok(())
        } else if self.gate.initial_expired() {
            Err(InputHealth::InitialFrameExpired)
        } else {
            Err(InputHealth::TapInvalid)
        }
    }
}

impl Drop for OpenInput {
    fn drop(&mut self) {
        let _release = capture_trace::enter(Stage::Releasing);
        self.gate.close();
        match &self.native {
            InputEngine::Native(input) => unsafe {
                NSNotificationCenter::defaultCenter().removeObserver(input.observer.as_ref());
                input.engine.stop();
                input.node.removeTapOnBus(0);
            },
            #[cfg(debug_assertions)]
            InputEngine::Synthetic(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acceptance_pin_requires_both_uid_and_readable_built_in_transport() {
        let input = device(7, "pinned");
        assert!(
            require_built_in_input(&input, "pinned", |id| {
                assert_eq!(id, 7);
                Ok(kAudioDeviceTransportTypeBuiltIn)
            })
            .is_ok()
        );
        assert!(matches!(
            require_built_in_input(&input, "other", |_| panic!("wrong UID")),
            Err(OpenError::Unavailable(_))
        ));
        assert!(matches!(
            require_built_in_input(&input, "pinned", |_| Ok(kAudioDeviceTransportTypeUSB)),
            Err(OpenError::Unavailable(_))
        ));
        assert!(matches!(
            require_built_in_input(&input, "pinned", |_| Err("unreadable transport".into())),
            Err(OpenError::Unverified(_))
        ));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn startup_retries_exact_binding_and_engine_start_rejection_on_the_same_route() {
        autoreleasepool(|_| {
            for preferred in [None, Some("fixture-2")] {
                for binding in [true, false] {
                    let folder = tempfile::tempdir().unwrap();
                    let backend = fixture::Backend::new(crate::storage::Storage::at(
                        folder.path().join("capture"),
                    ));
                    fixture::set_current(Some(backend.clone()));
                    let code = kAudioHardwareIllegalOperationError;
                    if binding {
                        backend.reject_next_binding(code);
                    } else {
                        backend.reject_next_engine_start(code);
                    }
                    let initial = OpenInput::select(preferred, &|| Ok(()));
                    fixture::set_current(None);
                    let initial = initial
                        .unwrap_or_else(|error| panic!("{preferred:?}: {}", error.message()));
                    assert_eq!(initial.route.device.uid, preferred.unwrap_or("fixture-1"));
                    assert_eq!(initial.route.follows_default, preferred.is_none());
                    let failed_engine = u32::from(!binding);
                    assert_eq!(backend.counts(), (2, 1 + failed_engine, 0, failed_engine));
                }
            }
        });
    }

    #[cfg(debug_assertions)]
    #[test]
    fn recovery_binding_rejection_does_not_verify_replacement_unavailability() {
        autoreleasepool(|_| {
            let folder = tempfile::tempdir().unwrap();
            let backend =
                fixture::Backend::new(crate::storage::Storage::at(folder.path().join("capture")));
            fixture::set_current(Some(backend.clone()));
            backend.reject_next_binding(kAudioHardwareIllegalOperationError);
            let result =
                OpenInput::select_prepared(None, true, &|| Ok(()), validate_initial, || true);
            fixture::set_current(None);
            assert!(matches!(result, Err(OpenError::Unverified(_))));
            assert_eq!(backend.counts(), (1, 0, 0, 0));
        });
    }

    #[cfg(debug_assertions)]
    #[test]
    fn first_configuration_notice_keeps_the_verified_unfed_engine() {
        autoreleasepool(|_| {
            let folder = tempfile::tempdir().unwrap();
            let backend =
                fixture::Backend::new(crate::storage::Storage::at(folder.path().join("capture")));
            fixture::set_current(Some(backend.clone()));
            let initial = OpenInput::select(Some("fixture-1"), &|| Ok(())).unwrap();
            backend.notify_engine_configuration();
            let (_, input, ()) = initial
                .admit(&|| Ok(()), |route, input| {
                    input.attach(route, &|| Ok(()), || true, |_| {})
                })
                .unwrap();
            assert_eq!(backend.counts(), (1, 1, 1, 0));
            drop(input);
            fixture::set_current(None);
        });
    }

    #[test]
    fn resumed_tap_rejects_suspended_stale_and_wrong_format_frames() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
        let (_, wrong_format) = super::super::tests::synthetic_buffer(44_100., 1, 32);
        let gate = TapGate::default();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let observed = callbacks.clone();
        *gate.consumer.lock().unwrap() = Some(Box::new(move |_, _, _| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));

        gate.configuration_changed();
        gate.consume(&buffer, &format, || Some(11));
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);
        assert!(gate.resume(10, tap_now()));
        gate.consume(&buffer, &format, || None);
        gate.consume(&buffer, &format, || Some(9));
        gate.consume(&buffer, &format, || Some(10));
        gate.consume(&wrong_format, &format, || Some(11));
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);
        gate.consume(&buffer, &format, || Some(11));
        assert_eq!(callbacks.load(Ordering::Relaxed), 1);

        gate.configuration_changed();
        assert!(!gate.resume(12, tap_now()));
        gate.consume(&buffer, &format, || Some(13));
        assert_eq!(callbacks.load(Ordering::Relaxed), 1);
    }

    // A distinct opening and ending, with a quiet gap and a changing pitch
    // between them, make whole-block drops and repeated blocks observable.
    fn comparison_sample(seconds: f64) -> f32 {
        if (0.4..0.5).contains(&seconds) {
            return 0.0;
        }
        let cycles = 320.0 * seconds + 480.0 * seconds * seconds;
        (0.3 * (std::f64::consts::TAU * cycles).cos()) as f32
    }

    fn capture_comparison(rate: u32, channels: u32, block: u32) -> Vec<f32> {
        use super::super::{InitialFrames, read_pcm, storage, tests};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join(storage::NAMESPACE);
        let recording = storage::Storage::at(root).create_recording().unwrap();
        let (format, pcm) = tests::synthetic_buffer(rate.into(), channels, block);
        let (sink, _events) = tests::diagnostic_sink(&recording, &format, 1);
        // The diagnostic fixture normally stops at 48,000 frames. Exercise
        // ordinary stop, including when the first block spans a full second.
        sink.state.lock().unwrap().maximum_frames = u64::from(rate) * 2;
        let gate = Arc::new(TapGate::default());
        let first = InitialFrames {
            first_frame: sink.first_frame.clone(),
            tap: Arc::downgrade(&gate),
        };
        let consumer = sink.clone();
        *gate.consumer.lock().unwrap() = Some(Box::new(move |buffer, publish, _| {
            consumer.consume_pcm(buffer, true, publish);
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        gate.initial_deadline.set(deadline).unwrap();
        let before = || deadline - Duration::from_millis(1);
        unsafe { pcm.setFrameLength(0) };
        gate.consume_at(&pcm, &format, || None, before);
        assert!(!first.received());

        for offset in (0..rate).step_by(block as usize) {
            let len = block.min(rate - offset);
            unsafe {
                pcm.setFrameLength(len);
                for channel in 0..channels as usize {
                    let data = (*pcm.floatChannelData().add(channel)).as_ptr();
                    for frame in 0..len {
                        *data.add(frame as usize) =
                            comparison_sample(f64::from(offset + frame) / f64::from(rate));
                    }
                }
            }
            gate.consume_at(&pcm, &format, || None, before);
            assert_eq!(first.take(), offset == 0);
            assert_eq!(sink.state.lock().unwrap().frames, u64::from(offset + len));
        }
        let (result, diagnostics) = sink.finish();
        result.unwrap();
        assert_eq!(diagnostics.observed_frames, Some(rate.into()));
        assert_eq!(
            diagnostics.callbacks,
            Some(1 + u64::from(rate.div_ceil(block)))
        );
        assert!(diagnostics.timings.capture_first_frame.is_some());
        recording.validate_finalized().unwrap();
        super::super::validate_aac(recording.path()).unwrap();
        let mut decoded = Vec::new();
        read_pcm(recording.path(), |packet| {
            assert_eq!(packet.channels, 1);
            decoded.extend(packet.samples);
            Ok(())
        })
        .unwrap();
        decoded
    }

    #[test]
    fn same_pcm_preserves_first_frame_and_continuity_across_tap_blocks() {
        for (rate, channels) in [
            (48_000, 1),
            (44_100, 1),
            (24_000, 1),
            (16_000, 1),
            (48_000, 2),
        ] {
            let whole = capture_comparison(rate, channels, rate);
            let split = capture_comparison(rate, channels, 1024);
            let expected = super::super::OUTPUT_RATE as usize;
            assert_eq!(whole.len(), expected);
            assert_eq!(split.len(), expected);
            // Use 10 ms windows so a missing onset or tail cannot be hidden by
            // a whole-recording average. AAC is lossy, so compare RMS errors.
            let mut errors = Vec::new();
            let mut max_delta = 0.0_f32;
            for (index, (a, b)) in whole
                .chunks_exact(240)
                .zip(split.chunks_exact(240))
                .enumerate()
            {
                let mut error = 0.0;
                let mut delta = 0.0;
                for (i, (&a, &b)) in a.iter().zip(b).enumerate() {
                    let reference = comparison_sample((index * 240 + i) as f64 / expected as f64);
                    error += (b - reference).powi(2);
                    delta += (b - a).powi(2);
                }
                let rms = (error / 240.0).sqrt();
                let difference = (delta / 240.0).sqrt();
                assert!(
                    rms < 0.08 && difference < 0.08,
                    "{rate} Hz x {channels}, window {index}: RMS error {rms}, difference {difference}"
                );
                errors.push(rms);
                max_delta = max_delta.max(difference);
            }
            eprintln!(
                "{rate} Hz x {channels}: {} frames, RMS first={} last={} max={} max_delta={max_delta}",
                split.len(),
                errors[0],
                errors.last().unwrap(),
                errors.iter().copied().fold(0.0, f32::max)
            );
        }
    }

    #[test]
    fn original_tap_does_not_deliver_pcm_at_or_after_its_deadline() {
        use std::sync::atomic::AtomicU32;

        let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
        let (_, empty) = super::super::tests::synthetic_buffer(48_000., 1, 1);
        unsafe { empty.setFrameLength(0) };
        let deadline = Instant::now() + super::super::worker::WAIT;
        let before = deadline - Duration::from_nanos(1);
        for at in [before, deadline, deadline + Duration::from_millis(60)] {
            let gate = TapGate::default();
            gate.initial_deadline.set(deadline).unwrap();
            let frames = Arc::new(AtomicU32::new(0));
            let observed = frames.clone();
            *gate.consumer.lock().unwrap() = Some(Box::new(move |pcm, admit, _| {
                let length = unsafe { pcm.frameLength() };
                if length != 0 && admit.unwrap()(FirstFrameStep::Publish) {
                    observed.fetch_add(length, Ordering::Release);
                }
            }));
            gate.consume_at(&empty, &format, || None, || before);
            assert_eq!(frames.load(Ordering::Acquire), 0);
            gate.consume_at(&buffer, &format, || None, || at);
            assert_eq!(
                frames.load(Ordering::Acquire),
                if at == before { 32 } else { 0 }
            );
            assert_eq!(gate.expire_initial_at(deadline), at != before);
        }
    }

    #[test]
    fn original_first_frame_publication_can_be_revoked_during_consume() {
        use std::sync::mpsc;

        let gate = TapGate::default();
        let deadline = Instant::now() + super::super::worker::WAIT;
        gate.initial_deadline.set(deadline).unwrap();
        let (entered, wait_entered) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        let (accepted, wait_result) = mpsc::channel();
        let wait_resume = Mutex::new(wait_resume);
        *gate.consumer.lock().unwrap() = Some(Box::new(move |_, admit, _| {
            let admit = admit.unwrap();
            entered.send(()).unwrap();
            wait_resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            accepted.send(admit(FirstFrameStep::Publish)).unwrap();
        }));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                autoreleasepool(|_| {
                    let (format, pcm) = super::super::tests::synthetic_buffer(48_000., 1, 32);
                    gate.consume_at(
                        &pcm,
                        &format,
                        || None,
                        || deadline - Duration::from_nanos(1),
                    );
                })
            });
            wait_entered.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(gate.expire_initial_at(deadline));
            assert!(!gate.is_valid());
            resume.send(()).unwrap();
            assert!(!wait_result.recv_timeout(Duration::from_secs(2)).unwrap());
        });
    }

    #[test]
    fn only_a_qualifying_first_block_can_win_before_the_resume_deadline() {
        use std::sync::atomic::AtomicUsize;
        let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
        let (_, empty) = super::super::tests::synthetic_buffer(48_000., 1, 1);
        unsafe { empty.setFrameLength(0) };
        let (_, wrong_format) = super::super::tests::synthetic_buffer(44_100., 1, 32);
        let start = Instant::now();
        let deadline = start + super::super::worker::WAIT;
        let before = || deadline - Duration::from_nanos(1);
        for (first_at, expires_in_flight, admitted) in [
            (before(), false, 1),
            (deadline, false, 0),
            (deadline + Duration::from_millis(1), false, 0),
            (before(), true, 0),
        ] {
            let gate = TapGate::default();
            let frames = Arc::new(AtomicUsize::new(0));
            let observed = frames.clone();
            *gate.consumer.lock().unwrap() = Some(Box::new(move |buffer, _, _| {
                observed.fetch_add(unsafe { buffer.frameLength() } as usize, Ordering::Relaxed);
            }));
            gate.configuration_changed();
            assert!(gate.resume(10, start));
            gate.consume_at(&buffer, &format, || None, before);
            gate.consume_at(&buffer, &format, || Some(9), before);
            gate.consume_at(&buffer, &format, || Some(10), before);
            gate.consume_at(&wrong_format, &format, || Some(11), before);
            gate.consume_at(&empty, &format, || Some(11), before);
            assert_eq!(gate.state_at(before), TapGate::VERIFIED);
            assert_eq!(frames.load(Ordering::Relaxed), 0);
            gate.consume_at(
                &buffer,
                &format,
                || {
                    if expires_in_flight {
                        assert_eq!(gate.state_at(|| deadline), TapGate::CLOSED);
                    }
                    Some(11)
                },
                || first_at,
            );
            assert_eq!(frames.load(Ordering::Relaxed), admitted * 32);
            assert_eq!(
                gate.state_at(|| deadline + Duration::from_secs(1)),
                if admitted != 0 {
                    TapGate::STREAMING
                } else {
                    TapGate::CLOSED
                },
            );
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn pending_first_frame_is_revocable_and_cannot_admit_a_second_callback() {
        use std::sync::{atomic::AtomicUsize, mpsc};

        #[derive(Clone, Copy, Debug)]
        enum Outcome {
            Publish,
            Expire,
            Reconfigure,
            Cancel,
        }

        autoreleasepool(|_| {
            for outcome in [
                Outcome::Publish,
                Outcome::Expire,
                Outcome::Reconfigure,
                Outcome::Cancel,
            ] {
                let folder = tempfile::tempdir().unwrap();
                let backend = fixture::Backend::new(crate::storage::Storage::at(folder.path()));
                fixture::set_current(Some(backend));
                let initial = OpenInput::select(Some("fixture-1"), &|| Ok(())).unwrap();
                fixture::set_current(None);
                let accepting = Arc::new(AtomicBool::new(true));
                let frames = Arc::new(AtomicUsize::new(0));
                let (_, input, ()) = initial
                    .admit(&|| Ok(()), |route, input| {
                        let accepting = accepting.clone();
                        let frames = frames.clone();
                        input.attach(
                            route,
                            &|| Ok(()),
                            move || accepting.load(Ordering::Acquire),
                            move |buffer| {
                                frames.fetch_add(
                                    unsafe { buffer.frameLength() } as usize,
                                    Ordering::Relaxed,
                                );
                            },
                        )
                    })
                    .unwrap();
                let gate = input.gate.as_ref();
                let start = Instant::now();
                let deadline = start + super::super::worker::WAIT;
                let before = deadline - Duration::from_nanos(1);
                gate.configuration_changed();
                assert!(gate.resume(10, start));

                let deadline_reached = AtomicBool::new(false);
                let deadline_reached = &deadline_reached;
                std::thread::scope(|scope| {
                    let (start_first, wait_to_start) = mpsc::channel();
                    let (sampled, wait_for_sample) = mpsc::channel();
                    let (release_first, wait_for_release) = mpsc::channel();
                    scope.spawn(move || {
                        if wait_to_start.recv().is_ok() {
                            autoreleasepool(|_| {
                                let (format, buffer) =
                                    super::super::tests::synthetic_buffer(48_000., 1, 32);
                                gate.consume_at(
                                    &buffer,
                                    &format,
                                    || Some(11),
                                    || {
                                        let observed = if deadline_reached.load(Ordering::Acquire) {
                                            deadline
                                        } else {
                                            before
                                        };
                                        sampled.send(()).unwrap();
                                        let _ = wait_for_release.recv();
                                        observed
                                    },
                                );
                            });
                        }
                    });
                    let at_deadline = || {
                        start_first.send(()).unwrap();
                        wait_for_sample
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                        assert_eq!(gate.state.load(Ordering::Acquire), TapGate::ADMITTING);
                        deadline_reached.store(true, Ordering::Release);
                        let (second_finished, wait_for_second) = mpsc::channel();
                        scope.spawn(move || {
                            autoreleasepool(|_| {
                                let (format, buffer) =
                                    super::super::tests::synthetic_buffer(48_000., 1, 64);
                                gate.consume_at(&buffer, &format, || Some(12), || deadline);
                            });
                            let _ = second_finished.send(());
                        });
                        wait_for_second
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                        assert_eq!(frames.load(Ordering::Relaxed), 0);
                        deadline
                    };
                    if matches!(outcome, Outcome::Expire) {
                        // Health loaded VERIFIED before the claimant entered, and
                        // observes the deadline while the claim is still pending.
                        assert_eq!(gate.state_at(at_deadline), TapGate::CLOSED);
                    } else {
                        // The witness was sampled before the deadline. Keep the
                        // claimant paused across it without a health poll.
                        at_deadline();
                        match outcome {
                            Outcome::Reconfigure => gate.configuration_changed(),
                            Outcome::Cancel => accepting.store(false, Ordering::Release),
                            _ => {}
                        }
                    }
                    release_first.send(()).unwrap();
                });

                assert_eq!(
                    frames.load(Ordering::Relaxed),
                    if matches!(outcome, Outcome::Publish) {
                        32
                    } else {
                        0
                    },
                    "{outcome:?}"
                );
                match outcome {
                    Outcome::Publish => assert_eq!(gate.state_at(|| deadline), TapGate::STREAMING),
                    Outcome::Expire | Outcome::Reconfigure => {
                        assert_eq!(gate.state_at(|| deadline), TapGate::CLOSED);
                    }
                    Outcome::Cancel => {}
                }
            }
        });
    }

    #[cfg(debug_assertions)]
    #[test]
    fn resume_refuses_default_changed_during_matches_without_notification() {
        autoreleasepool(|_| {
            let folder = tempfile::tempdir().unwrap();
            let backend = fixture::Backend::new(crate::storage::Storage::at(folder.path()));
            fixture::set_current(Some(backend.clone()));
            let initial = OpenInput::select(None, &|| Ok(())).unwrap();
            let (route, input, ()) = initial
                .admit(&|| Ok(()), |route, input| {
                    input.attach(
                        route,
                        &|| Ok(()),
                        || true,
                        |_| panic!("stale route admitted"),
                    )
                })
                .unwrap();
            backend.notify_engine_configuration();
            let (continue_matches, entered) = backend.block_next_matches();
            std::thread::scope(|scope| {
                let backend = &backend;
                scope.spawn(move || {
                    entered.recv_timeout(Duration::from_secs(2)).unwrap();
                    backend.set_default(2); // Both devices live, no listener callback.
                    continue_matches.send(()).unwrap();
                });
                assert!(!input.resume_startup(&route, &|| Ok(()), || true).unwrap());
            });
            let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
            input
                .gate
                .consume(&buffer, &format, || Some(audio_host_time()));
            assert_eq!(backend.counts(), (1, 1, 1, 0));
            assert!(!input.gate.is_valid());
            drop(input);
            fixture::set_current(None);
        });
    }

    #[cfg(debug_assertions)]
    #[test]
    fn suspended_tap_stays_closed_when_revalidation_fails() {
        #[derive(Debug, Clone, Copy)]
        enum Change {
            DeviceUid,
            Disconnected,
            InputFormat,
            DefaultId,
            DefaultReadbackError,
            DefaultNotice,
            Permission,
            Deadline,
            Stop,
            EngineNotice,
        }
        autoreleasepool(|_| {
            for change in [
                Change::DeviceUid,
                Change::Disconnected,
                Change::InputFormat,
                Change::DefaultId,
                Change::DefaultReadbackError,
                Change::DefaultNotice,
                Change::Permission,
                Change::Deadline,
                Change::Stop,
                Change::EngineNotice,
            ] {
                let folder = tempfile::tempdir().unwrap();
                let backend = fixture::Backend::new(crate::storage::Storage::at(folder.path()));
                fixture::set_current(Some(backend.clone()));
                let initial = OpenInput::select(None, &|| Ok(())).unwrap();
                let (route, input, ()) = initial
                    .admit(&|| Ok(()), |route, input| {
                        input.attach(route, &|| Ok(()), || true, |_| panic!("unverified frame"))
                    })
                    .unwrap();
                backend.notify_engine_configuration();
                match change {
                    Change::DeviceUid => backend.replace_device_uid(1),
                    Change::Disconnected => backend.disconnect(1),
                    Change::InputFormat => backend.set_first_input_rate(44_100),
                    Change::DefaultId => backend.set_default(2),
                    Change::DefaultReadbackError => backend.set_default(0),
                    _ => {}
                }
                let checks = std::cell::Cell::new(0);
                let result = input.resume_startup(
                    &route,
                    &|| {
                        checks.set(checks.get() + 1);
                        if matches!(change, Change::Permission) && checks.get() == 2 {
                            backend.set_authorized(false);
                        }
                        if matches!(change, Change::Deadline) && checks.get() == 3 {
                            return Err("original deadline expired".into());
                        }
                        Ok(())
                    },
                    || {
                        match change {
                            Change::DefaultNotice => assert!(backend.notify_default_changed()),
                            Change::EngineNotice => backend.notify_engine_configuration(),
                            _ => {}
                        }
                        !matches!(change, Change::Stop)
                    },
                );
                match change {
                    Change::Permission => assert!(result.unwrap_err().message().contains("权限")),
                    Change::Deadline => {
                        assert_eq!(result.unwrap_err().message(), "original deadline expired")
                    }
                    _ => assert!(!result.unwrap(), "{change:?}"),
                }
                let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
                input
                    .gate
                    .consume(&buffer, &format, || Some(audio_host_time()));
                assert!(!input.gate.is_valid(), "{change:?}");
                assert_eq!(backend.counts(), (1, 1, 1, 0), "{change:?}");
                drop(input);
                fixture::set_current(None);
            }
        });
    }

    #[test]
    fn detached_taps_cannot_feed_new_source_or_next_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (format, buffer) = super::super::tests::synthetic_buffer(48_000., 1, 32);
        let frames = Arc::new(AtomicUsize::new(0));
        let monitor = |gate: &TapGate| {
            let frames = frames.clone();
            *gate.consumer.lock().unwrap() = Some(Box::new(move |_, _, _| {
                frames.fetch_add(1, Ordering::Relaxed);
            }));
        };
        let old = TapGate::default();
        monitor(&old);
        old.consume(&buffer, &format, || None);
        old.close();
        let replacement = TapGate::default();
        old.consume(&buffer, &format, || None);
        replacement.consume(&buffer, &format, || None); // Unverified source is not attached yet.
        monitor(&replacement);
        old.consume(&buffer, &format, || None);
        replacement.consume(&buffer, &format, || None);
        assert_eq!(frames.load(Ordering::Relaxed), 2);
        replacement.invalidate(); // Engine configuration notification closes access immediately.
        replacement.consume(&buffer, &format, || None);
        replacement.close();
        replacement.consume(&buffer, &format, || None);
        assert_eq!(frames.load(Ordering::Relaxed), 2);
    }

    struct Fake {
        devices: Result<Vec<Device>, String>,
        default: Result<Device, String>,
    }
    impl Inventory for Fake {
        fn inputs(&self) -> Result<Vec<Device>, String> {
            self.devices.clone()
        }
        fn default_candidate(&self) -> Result<Option<Device>, String> {
            self.default.clone().map(Some)
        }
        fn default_id(&self) -> Result<u32, String> {
            self.default
                .as_ref()
                .map(|device| device.id)
                .map_err(Clone::clone)
        }
        fn observe_default(
            &self,
            _: &Arc<DefaultAdmission>,
        ) -> Result<Option<DefaultListener>, String> {
            Ok(None)
        }
    }
    fn device(id: u32, uid: &str) -> Device {
        Device {
            id,
            uid: uid.into(),
            name: "同名输入".into(),
        }
    }

    #[test]
    fn same_name_and_replug_use_uid_not_name_or_cached_object_id() {
        let mut mock = Fake {
            devices: Ok(vec![device(1, "other"), device(2, "saved")]),
            default: Ok(device(1, "other")),
        };
        let (route, id, _) =
            open_route(&mock, Some("saved"), false, &|| Ok(()), |d, _| Ok(d.id)).unwrap();
        assert_eq!(id, 2);
        assert_eq!(route.fallback, None);
        mock.devices = Ok(vec![device(2, "other"), device(7, "saved")]);
        mock.default = Ok(device(2, "other"));
        let (route, id, _) =
            open_route(&mock, Some("saved"), true, &|| Ok(()), |d, _| Ok(d.id)).unwrap();
        assert_eq!(id, 7);
        assert!(route.recovered);
    }

    #[test]
    fn disconnected_or_closed_lid_falls_back_only_after_default_opens() {
        let mock = Fake {
            devices: Ok(vec![device(3, "external")]),
            default: Ok(device(3, "external")),
        };
        assert!(
            open_route(
                &mock,
                Some("built-in"),
                true,
                &|| Ok(()),
                |_, _| Err::<(), _>("default would not open".into())
            )
            .is_err()
        );
        let (route, (), _) =
            open_route(&mock, Some("built-in"), true, &|| Ok(()), |_, _| Ok(())).unwrap();
        assert_eq!(route.device.uid, "external");
        assert_eq!(route.fallback, Some(Fallback::Missing));
        assert!(route.summary().contains("已恢复录音"));
    }

    #[test]
    fn enumeration_failure_is_not_absence_and_default_is_checked_independently() {
        let mut mock = Fake {
            devices: Err("enumeration failed".into()),
            default: Ok(device(6, "external")),
        };
        let (route, opened, _) =
            open_route(&mock, Some("built-in"), false, &|| Ok(()), |d, _| Ok(d.id)).unwrap();
        assert_eq!(opened, 6);
        assert_eq!(route.fallback, Some(Fallback::InventoryFailed));
        let (route, _, _) = open_route(&mock, None, false, &|| Ok(()), |d, _| Ok(d.id)).unwrap();
        assert_eq!(route.fallback, None);
        mock.default = Err("none".into());
        assert!(open_route(&mock, Some("built-in"), false, &|| Ok(()), |_, _| Ok(())).is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn startup_reconfiguration_reopens_the_explicit_input_before_default_fallback() {
        autoreleasepool(|_| {
            let folder = tempfile::tempdir().unwrap();
            let backend =
                fixture::Backend::new(crate::storage::Storage::at(folder.path().join("capture")));
            backend.set_default(2);
            backend.reconfigure_next_start(24_000);
            fixture::set_current(Some(backend.clone()));
            let initial = OpenInput::select(Some("fixture-1"), &|| Ok(())).unwrap();
            assert_eq!(initial.route.device.id, 1);
            assert!(!initial.route.follows_default);
            assert_eq!(initial.route.fallback, None);
            assert_eq!(backend.counts(), (2, 2, 0, 1));
            backend.reconfigure_open_input(16_000);
            let (route, input, ()) = initial
                .admit(&|| Ok(()), |route, input| {
                    assert_eq!(unsafe { input.format.sampleRate() }, 16_000.);
                    input.attach(route, &|| Ok(()), || true, |_| {})
                })
                .expect("second startup reconfiguration should reopen the same input");
            assert_eq!(route.device.uid, "fixture-1");
            assert_eq!(backend.counts(), (3, 3, 1, 2));
            drop(input);
            fixture::set_current(None);
        });
    }

    #[test]
    fn fallback_lookup_reports_its_own_failure_without_the_preferred_native_code() {
        use capture_trace::{Origin, Outcome, Trace};

        for default_available in [true, false] {
            let mock = Fake {
                devices: Ok(vec![device(1, "saved")]),
                default: if default_available {
                    Ok(device(1, "saved"))
                } else {
                    Err("default lookup failed".into())
                },
            };
            let trace = Trace::new(1, Origin::Shortcut, None);
            trace.set_current();
            trace.set_stage(Stage::Opening);
            let mut opens = 0;
            let code = kAudioHardwareIllegalOperationError;
            let result = open_route(&mock, Some("saved"), false, &|| Ok(()), |_, _| {
                opens += 1;
                binding_status(code)
            });
            assert!(result.is_err());
            let fault = serde_json::to_value(trace.failure(None, Outcome::Failed)).unwrap();
            if default_available {
                assert_eq!(fault["system_error"]["code"], code);
            } else {
                assert!(fault.get("system_error").is_none());
            }
            assert_eq!(opens, 1);
        }
    }

    #[test]
    fn only_retries_a_distinct_verified_candidate_after_open_failure() {
        let mut mock = Fake {
            devices: Ok(vec![device(1, "saved")]),
            default: Ok(device(2, "default")),
        };
        let mut attempted = Vec::new();
        let (route, (), _) = open_route(&mock, Some("saved"), true, &|| Ok(()), |d, _| {
            attempted.push(d.id);
            if d.id == 1 {
                Err("gone".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempted, [1, 2]);
        assert_eq!(route.fallback, Some(Fallback::OpenFailed));
        mock.default = Ok(device(1, "saved"));
        let mut calls = 0;
        assert!(
            open_route(&mock, Some("saved"), false, &|| Ok(()), |_, _| {
                calls += 1;
                Err::<(), _>("gone".into())
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }
}
