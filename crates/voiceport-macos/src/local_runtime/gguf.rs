//! Read-only Orca weights. Only the five embedded engine libraries are staged.
use super::{
    Native,
    app_engine::{same_weight, verify_unchanged},
};
use crate::{
    local_models::{Model, ModelKind, model_file},
    model_library::{Asset, Definition, GGUF_MODELS, hex},
};
use ring::digest::{Context, SHA256};
use std::{
    ffi::{CString, c_char, c_void},
    fs::Metadata,
    io::Read,
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::Mutex,
    time::Instant,
};

const MISSING: &str = "未找到可读的 Orca GGUF 原件。请在 Orca 中检查模型后刷新。";
const INVALID: &str = "Orca GGUF 文件损坏或版本不兼容。需要指定的 GGUF v3 Q8_0 原件。";
const CHANGED: &str = "Orca GGUF 文件在加载期间发生变化，请刷新后重试。";
const ENGINE: &str = "无法加载内置 transcribe.cpp 0.4.1 CPU 引擎，请检查临时目录和应用完整性。";
const LOAD: &str =
    "内置 CPU 引擎无法打开 Orca GGUF 模型或创建识别会话。请在 Orca 中检查原件，刷新模型后重试。";

unsafe extern "C" {
    #[cfg(target_arch = "aarch64")]
    fn vp_gguf_init(directory: *const c_char, error: *mut c_char, capacity: usize) -> bool;
    fn vp_gguf_open(
        path: *const c_char,
        whisper: bool,
        language: *const c_char,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
}

#[cfg(target_arch = "aarch64")]
fn engine() -> Result<(), &'static str> {
    static READY: Mutex<bool> = Mutex::new(false);
    let mut ready = READY.lock().map_err(|_| ENGINE)?;
    if *ready {
        return Ok(());
    }
    let stage = super::runtime_staging_directory().map_err(|_| ENGINE)?;
    macro_rules! stage_library {
        ($name:literal) => {
            std::fs::write(
                stage.path().join($name),
                include_bytes!(concat!(env!("OUT_DIR"), "/", $name)),
            )
            .map_err(|_| ENGINE)?;
        };
    }
    stage_library!("libggml-base.dylib");
    stage_library!("libggml-cpu.dylib");
    stage_library!("libggml-metal.dylib");
    stage_library!("libggml.dylib");
    stage_library!("libtranscribe.dylib");
    let directory =
        CString::new(stage.path().as_os_str().as_encoded_bytes()).map_err(|_| ENGINE)?;
    let mut error = [0; 256];
    // RTLD_NOW resolves the complete dependency set before the directory goes away.
    if !unsafe { vp_gguf_init(directory.as_ptr(), error.as_mut_ptr(), error.len()) } {
        return Err(ENGINE);
    }
    *ready = true;
    Ok(())
}

#[cfg(not(target_arch = "aarch64"))]
fn engine() -> Result<(), &'static str> {
    Err("Orca GGUF 识别仅支持 Apple Silicon。")
}

pub(crate) const PENDING: &str = "Orca GGUF 原件尚未校验，请刷新模型。";

fn candidate(root: Option<&Path>, d: &Definition) -> Result<Model, &'static str> {
    let directory = root.ok_or(MISSING)?.join(d.directory);
    Ok(Model {
        kind: d.kind,
        managed: false,
        encoder: directory.join(d.assets[0].name),
        directory,
        // Both networks and the tokenizer live in this one GGUF.
        decoder: PathBuf::new(),
        tokens: PathBuf::new(),
        joiner: None,
        runtime: PathBuf::new(),
    })
}

pub(crate) fn discover(root: Option<&Path>, d: &Definition) -> Result<Model, &'static str> {
    let model = candidate(root, d)?;
    let mut weight = Weight::open(&model)?;
    weight.verify(engine).map_err(|failure| failure.reason)?;
    weight.refresh(|| native_open(&model, "").map(drop))?;
    Ok(model)
}

// A previously unseen identity needs background discovery, even for an unselected row.
pub(crate) fn probe(root: Option<&Path>, d: &Definition) -> Result<Option<Model>, &'static str> {
    let model = candidate(root, d)?;
    let status = Weight::open(&model)?.cached()?;
    Ok(status.map(|()| model))
}

pub(crate) fn available(model: &Model) -> Result<(), &'static str> {
    Weight::open(model)?.cached()?.ok_or(PENDING)
}

type Verdict = Result<(), &'static str>;
type Cache = Mutex<Option<Cached>>;

struct Cached {
    metadata: Metadata,
    verdict: Verdict,
    // Start of a successful check, or publication of a failure. An older
    // in-flight success must not overwrite either kind of newer evidence.
    checked_at: Instant,
    // A later read or engine error can change the diagnosis, but cannot
    // establish that this model and its session now open successfully.
    session: SessionCheck,
}

#[derive(Clone, Copy, Default)]
enum SessionCheck {
    #[default]
    Untried,
    Failed(Instant),
    Opened(Instant),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Retry {
    Verification(Instant),
    Session(Instant),
}

impl Retry {
    pub(super) fn recovered(self, model: &Model, original: &Metadata) -> bool {
        let Ok(weight) = Weight::open(model) else {
            return false;
        };
        if !same_weight(&weight.metadata, original) {
            return false;
        }
        let cache = weight.cache.lock().unwrap();
        let Some(current) = weight.current(&cache).filter(|entry| entry.verdict.is_ok()) else {
            return false;
        };
        match self {
            Self::Verification(at) => current.checked_at > at,
            Self::Session(at) => {
                matches!(current.session, SessionCheck::Opened(started) if started > at)
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct CheckFailure {
    pub reason: &'static str,
    pub retry: Option<Retry>,
}

impl CheckFailure {
    fn verification(reason: &'static str) -> Self {
        Self {
            reason,
            retry: Some(Retry::Verification(Instant::now())),
        }
    }
}

struct Weight<'a> {
    started: Instant,
    path: &'a Path,
    file: std::fs::File,
    metadata: Metadata,
    asset: &'a Asset,
    cache: &'a Cache,
}

impl<'a> Weight<'a> {
    fn open(model: &'a Model) -> Result<Self, &'static str> {
        static RESULTS: [Cache; GGUF_MODELS.len()] =
            [const { Mutex::new(None) }; GGUF_MODELS.len()];
        let index = GGUF_MODELS
            .iter()
            .position(|d| d.kind == model.kind)
            .ok_or(INVALID)?;
        let asset = &GGUF_MODELS[index].assets[0];
        if !model.directory.symlink_metadata().is_ok_and(|m| m.is_dir())
            || model.encoder != model.directory.join(asset.name)
        {
            return Err(MISSING);
        }
        Self::inspect(&model.encoder, asset, &RESULTS[index])
    }

    fn inspect(path: &'a Path, asset: &'a Asset, cache: &'a Cache) -> Result<Self, &'static str> {
        let started = Instant::now();
        let file = model_file(path).map_err(|_| MISSING)?;
        let metadata = file.metadata().map_err(|_| MISSING)?;
        if metadata.len() != asset.bytes {
            return Err(INVALID);
        }
        Ok(Self {
            started,
            path,
            file,
            metadata,
            asset,
            cache,
        })
    }

    fn current<'b>(&self, cache: &'b Option<Cached>) -> Option<&'b Cached> {
        cache
            .as_ref()
            .filter(|old| same_weight(&self.metadata, &old.metadata))
    }

    // AppKit polling never reads model bytes, waits for a digest, or starts the engine.
    fn cached(&self) -> Result<Option<()>, &'static str> {
        let verdict = self
            .current(&self.cache.lock().unwrap())
            .map(|old| old.verdict);
        verify_unchanged(self.path, &self.metadata).map_err(|_| CHANGED)?;
        verdict.transpose()
    }

    // A good digest and engine do not clear a failed model/session open.
    fn verify(&mut self, ready: impl FnOnce() -> Verdict) -> Result<(), CheckFailure> {
        let result = self.digest().and_then(|()| ready());
        verify_unchanged(self.path, &self.metadata)
            .map_err(|_| CheckFailure::verification(CHANGED))?;
        if let Err(reason) = result {
            let mut cached = self.cache.lock().unwrap();
            let at = Instant::now();
            *cached = Some(Cached {
                session: self
                    .current(&cached)
                    .map(|old| old.session)
                    .unwrap_or_default(),
                metadata: self.metadata.clone(),
                verdict: result,
                checked_at: at,
            });
            return Err(CheckFailure {
                reason,
                retry: Some(Retry::Verification(at)),
            });
        }
        Ok(())
    }

    // Only background discovery retries a failed open. Never hold the cache
    // lock while creating a session, or publish a provisional success.
    fn refresh(&self, retry: impl FnOnce() -> Verdict) -> Verdict {
        let mut cached = self.cache.lock().unwrap();
        let current = self.current(&cached);
        if let Some(newer) = current.filter(|old| old.checked_at >= self.started) {
            return newer.verdict;
        }
        let session = current.map(|old| old.session).unwrap_or_default();
        if matches!(session, SessionCheck::Failed(_)) {
            drop(cached);
            return self.load(retry).map_err(|failure| failure.reason);
        }
        *cached = Some(Cached {
            metadata: self.metadata.clone(),
            verdict: Ok(()),
            checked_at: self.started,
            session,
        });
        Ok(())
    }

    fn load<T>(&self, open: impl FnOnce() -> Result<T, &'static str>) -> Result<T, CheckFailure> {
        let started = Instant::now();
        let result = open();
        verify_unchanged(self.path, &self.metadata)
            .map_err(|_| CheckFailure::verification(CHANGED))?;
        let mut cached = self.cache.lock().unwrap();
        let (checked_at, session) = if result.is_err() {
            let at = Instant::now();
            (at, SessionCheck::Failed(at))
        } else if let Some(old) = self.current(&cached) {
            if let Err(reason) = old.verdict
                && old.checked_at >= self.started
            {
                let retry = match old.session {
                    SessionCheck::Failed(at) => Retry::Session(at),
                    _ => Retry::Verification(old.checked_at),
                };
                return Err(CheckFailure {
                    reason,
                    retry: Some(retry),
                });
            }
            let opened = match old.session {
                SessionCheck::Opened(at) => started.max(at),
                _ => started,
            };
            (
                self.started.max(old.checked_at),
                SessionCheck::Opened(opened),
            )
        } else {
            (self.started, SessionCheck::Opened(started))
        };
        *cached = Some(Cached {
            metadata: self.metadata.clone(),
            verdict: result.as_ref().map(|_| ()).map_err(|e| *e),
            checked_at,
            session,
        });
        result.map_err(|reason| CheckFailure {
            reason,
            retry: Some(Retry::Session(checked_at)),
        })
    }

    fn digest(&mut self) -> Verdict {
        let mut hash = Context::new(&SHA256);
        let mut input = (&self.file).take(self.asset.bytes + 1);
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let count = input.read(&mut buffer).map_err(|_| MISSING)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        if hex(hash.finish().as_ref()) != self.asset.sha256 {
            return Err(INVALID);
        }
        Ok(())
    }
}

pub(super) fn open(model: &Model, language: &str) -> Result<Native, &'static str> {
    checked_open(model, language).map_err(|failure| failure.reason)
}

fn checked_open(model: &Model, language: &str) -> Result<Native, CheckFailure> {
    let mut weight = Weight::open(model).map_err(CheckFailure::verification)?;
    weight.verify(engine)?;
    weight.load(|| native_open(model, language))
}

fn native_open(model: &Model, language: &str) -> Result<Native, &'static str> {
    let path = CString::new(model.encoder.as_os_str().as_encoded_bytes()).map_err(|_| MISSING)?;
    let language = CString::new(language).map_err(|_| "无效的识别语言。")?;
    let mut error = [0; 256];
    // The library reopens the pathname while parsing. It owns the loaded data
    // after this call (no mmap). Discard the result on concurrent replacement.
    let pointer = unsafe {
        vp_gguf_open(
            path.as_ptr(),
            model.kind == ModelKind::GgufWhisper,
            language.as_ptr(),
            error.as_mut_ptr(),
            error.len(),
        )
    };
    NonNull::new(pointer).map(Native).ok_or(LOAD)
}

pub(super) fn check_session(model: &Model, language: &str) -> Result<(), CheckFailure> {
    if !model.kind.supports_language(language) {
        return Err(CheckFailure {
            reason: "本地转写语言不受支持。",
            retry: None,
        });
    }
    #[cfg(test)]
    if let Some((path, stage)) = fixture::STAGE.take() {
        assert_eq!(path, model.encoder);
        let mut weight = Weight::open(model).map_err(CheckFailure::verification)?;
        return match stage {
            fixture::Stage::ReadError => {
                // read(2) on a directory fails without touching the pinned file.
                weight.file = std::fs::File::open(&model.directory).unwrap();
                weight.verify(|| panic!("unexpected engine init"))
            }
            fixture::Stage::Session(success) => {
                weight.load(|| if success { Ok(()) } else { Err(LOAD) })
            }
        };
    }
    checked_open(model, language).map(drop)
}

// Isolated sparse stand-ins. They never initialize the native backend.
#[cfg(any(test, debug_assertions))]
pub(crate) mod fixture {
    use super::*;

    pub(crate) struct Fixture {
        pub root: tempfile::TempDir,
        pub model: Model,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Fixture {
        pub fn new() -> Self {
            // Serialize tests sharing the one SenseVoice verdict slot.
            static SERIAL: Mutex<()> = Mutex::new(());
            let guard = SERIAL.lock().unwrap();
            let root = tempfile::tempdir().unwrap();
            let model = candidate(Some(root.path()), &GGUF_MODELS[0]).unwrap();
            std::fs::create_dir(&model.directory).unwrap();
            let fixture = Self {
                root,
                model,
                _guard: guard,
            };
            fixture.replace();
            fixture.refresh(true).unwrap();
            fixture
        }

        pub fn entry(&self) -> crate::local_models::Entry {
            crate::local_models::local_entry(GGUF_MODELS[0].id, self.model.clone())
        }

        pub fn replace(&self) {
            let next = self.root.path().join("next");
            std::fs::File::create(&next)
                .unwrap()
                .set_len(GGUF_MODELS[0].bytes())
                .unwrap();
            std::fs::rename(next, &self.model.encoder).unwrap();
        }

        pub fn refresh(&self, recovered: bool) -> Verdict {
            Weight::open(&self.model)?.refresh(|| if recovered { Ok(()) } else { Err(LOAD) })
        }
    }

    #[cfg(test)]
    #[derive(Clone, Copy)]
    pub(crate) enum Stage {
        ReadError,
        Session(bool),
    }

    #[cfg(test)]
    thread_local! {
        pub(super) static STAGE: std::cell::Cell<Option<(PathBuf, Stage)>> = const { std::cell::Cell::new(None) };
    }

    #[cfg(test)]
    impl Fixture {
        pub fn recheck(&self) -> Verdict {
            // Check every byte of the sparse zero file against its own pin.
            let pin = Asset {
                sha256: "8fefe22a723b010a2b574ac881c49229a5c7cc898fa0ae8fa6cf1dc089d3d358",
                ..GGUF_MODELS[0].assets[0]
            };
            let mut weight = Weight::open(&self.model)?;
            weight.asset = &pin;
            weight.verify(|| Ok(())).map_err(|failure| failure.reason)?;
            weight.refresh(|| panic!("unexpected session retry"))
        }

        pub fn with_session<T>(&self, success: bool, route: impl FnOnce() -> T) -> T {
            self.with_stage(Stage::Session(success), route)
        }

        pub fn with_stage<T>(&self, stage: Stage, route: impl FnOnce() -> T) -> T {
            assert!(
                STAGE
                    .replace(Some((self.model.encoder.clone(), stage)))
                    .is_none()
            );
            let result = route();
            assert!(STAGE.take().is_none(), "local model was not prepared");
            result
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_open(model: &Model) -> &'static str {
        Weight::open(model)
            .unwrap()
            .load(|| Err::<(), _>(LOAD))
            .unwrap_err()
            .reason
    }
}

#[cfg(test)]
pub(crate) fn removed_entry() -> crate::local_models::Entry {
    let root = tempfile::tempdir().unwrap();
    let d = &GGUF_MODELS[1];
    let model = candidate(Some(root.path()), d).unwrap();
    std::fs::create_dir(&model.directory).unwrap();
    std::fs::write(&model.encoder, b"synthetic").unwrap();
    let entry = crate::local_models::local_entry(d.id, model);
    root.close().unwrap();
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gguf_polling_never_reads_bytes_and_refresh_rechecks_the_current_identity() {
        use std::{fs, io::Seek};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test.gguf");
        let asset = Asset {
            name: "test.gguf",
            url: "",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let cache = Mutex::new(None);
        let inspect = || Weight::inspect(&path, &asset, &cache).unwrap();
        let replace = |data: &[u8]| {
            let next = tmp.path().join("next");
            fs::write(&next, data).unwrap();
            fs::rename(next, &path).unwrap();
        };
        let poll = |expected| {
            for _ in 0..25 {
                let mut weight = inspect();
                assert_eq!(weight.cached(), expected);
                assert_eq!(weight.file.stream_position().unwrap(), 0);
            }
        };
        replace(b"abc");
        poll(Ok(None));
        let refresh = || {
            let mut weight = inspect();
            weight.verify(|| Ok(())).unwrap();
            weight
                .refresh(|| panic!("unexpected native retry"))
                .unwrap();
        };
        refresh();
        poll(Ok(Some(())));
        let mut old = inspect();
        replace(b"bad");
        assert_eq!(old.verify(|| Ok(())).unwrap_err().reason, CHANGED);
        poll(Ok(None));
        let reject_digest = || {
            inspect()
                .verify(|| panic!("bad digest"))
                .unwrap_err()
                .reason
        };
        assert_eq!(reject_digest(), INVALID);
        poll(Err(INVALID));
        // Even a stale positive result for this identity cannot bypass a physical load.
        cache.lock().unwrap().as_mut().unwrap().verdict = Ok(());
        assert_eq!(reject_digest(), INVALID);
        replace(b"abc");
        poll(Ok(None));
        let mut stale = inspect();
        stale.verify(|| Ok(())).unwrap();
        assert_eq!(inspect().verify(|| Err(ENGINE)).unwrap_err().reason, ENGINE);
        assert_eq!(stale.refresh(|| panic!("stale retry")), Err(ENGINE));
        assert_eq!(stale.load(|| Ok(())).unwrap_err().reason, ENGINE);
        poll(Err(ENGINE));
        refresh();
        poll(Ok(Some(())));
        let verified = cache.lock().unwrap().as_ref().unwrap().checked_at;
        stale.refresh(|| panic!("stale retry")).unwrap();
        assert_eq!(cache.lock().unwrap().as_ref().unwrap().checked_at, verified);
        let fail_load = || inspect().load(|| Err::<(), _>(LOAD)).unwrap_err().reason;
        assert_eq!(fail_load(), LOAD);
        for retry in [Err(LOAD), Ok(())] {
            poll(Err(LOAD));
            // Make read(2) fail on this synthetic descriptor without changing the file.
            let mut unreadable = inspect();
            unreadable.file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            assert_eq!(
                unreadable
                    .verify(|| panic!("unexpected engine init"))
                    .unwrap_err()
                    .reason,
                MISSING
            );
            poll(Err(MISSING));
            let mut weight = inspect();
            weight.verify(|| Ok(())).unwrap();
            poll(Err(MISSING));
            let mut called = false;
            assert_eq!(
                weight.refresh(|| {
                    called = true;
                    poll(Err(MISSING));
                    retry
                }),
                retry
            );
            assert!(called);
        }
        poll(Ok(Some(())));
        // A late success from an earlier attempt cannot mask another failure.
        assert_eq!(
            inspect()
                .load(|| {
                    assert_eq!(fail_load(), LOAD);
                    Ok(())
                })
                .unwrap_err()
                .reason,
            LOAD
        );
        poll(Err(LOAD));
        replace(b"abc");
        poll(Ok(None));
        refresh();
        poll(Ok(Some(())));
    }

    #[test]
    fn gguf_rejects_missing_links_and_wrong_size() {
        let tmp = tempfile::tempdir().unwrap();
        let d = GGUF_MODELS
            .iter()
            .find(|d| d.kind == ModelKind::GgufWhisper)
            .unwrap();
        assert!(!d.kind.supports_language("yue"));
        assert!(!d.kind.supports_subtitles());
        assert!(ModelKind::GgufSenseVoice.supports_language("yue"));
        let load = || discover(Some(tmp.path()), d);
        assert_eq!(load().unwrap_err(), MISSING);
        let directory = tmp.path().join(d.directory);
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join(d.assets[0].name);
        let other = directory.join("other");
        std::fs::write(&other, b"short").unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        assert_eq!(load().unwrap_err(), MISSING);
        std::fs::rename(&other, &file).unwrap();
        assert_eq!(load().unwrap_err(), INVALID);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn gguf_engine_rejects_absent_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = CString::new(tmp.path().as_os_str().as_encoded_bytes()).unwrap();
        let mut error = [0; 256];
        assert!(!unsafe { vp_gguf_init(root.as_ptr(), error.as_mut_ptr(), error.len()) });
        assert_ne!(error[0], 0);
    }
}
