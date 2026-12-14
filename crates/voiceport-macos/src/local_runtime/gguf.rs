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
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::Mutex,
    time::Instant,
};

const MISSING: &str = "未找到可读的 Orca GGUF 原件。请在 Orca 中检查模型后刷新。";
const INVALID: &str = "Orca GGUF 文件损坏或版本不兼容。需要指定的 GGUF v3 Q8_0 原件。";
const CHANGED: &str = "Orca GGUF 文件在加载期间发生变化，请刷新后重试。";
const REFERENCE: &str =
    "无法按文件编号访问 Orca GGUF 原件。请确认磁盘支持按文件编号打开且原件可读，然后刷新模型。";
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
    weight.refresh(|| weight.native_open(model.kind, "").map(drop))?;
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
type Cache = Mutex<History>;

// A parent directory can move away and return with the original inode intact.
// Only the last published identity is visible to passive polling. Discovery and
// loads also consult earlier checks, including a successful reopen of that inode.
struct History {
    entries: Vec<(Metadata, Cached)>,
    evicted_at: Option<Instant>,
}

impl History {
    const LIMIT: usize = 16;

    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            evicted_at: None,
        }
    }

    fn prior(&self, metadata: &Metadata) -> Option<Cached> {
        self.entries
            .iter()
            .rev()
            .find(|(old, _)| same_weight(old, metadata))
            .map(|(_, result)| *result)
            // After eviction an unknown identity might owe a reopen. Require one
            // fresh session instead of guessing that verification alone suffices.
            .or_else(|| {
                self.evicted_at.map(|at| Cached {
                    verdict: Err(LOAD),
                    checked_at: at,
                    session: SessionCheck::Failed(at),
                })
            })
    }

    fn publish(&mut self, metadata: &Metadata, result: Cached) {
        self.entries.retain(|(old, _)| !same_weight(old, metadata));
        if self.entries.len() == Self::LIMIT {
            self.entries.remove(0);
            self.evicted_at = Some(Instant::now());
        }
        self.entries.push((metadata.clone(), result));
    }
}

#[derive(Clone, Copy)]
struct Cached {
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
        let Some(current) = cache.prior(original).filter(|entry| entry.verdict.is_ok()) else {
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
    reference: PathBuf,
    file: std::fs::File,
    metadata: Metadata,
    asset: &'a Asset,
    cache: &'a Cache,
}

impl<'a> Weight<'a> {
    fn open(model: &'a Model) -> Result<Self, &'static str> {
        static RESULTS: [Cache; GGUF_MODELS.len()] =
            [const { Mutex::new(History::new()) }; GGUF_MODELS.len()];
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
        // transcribe.cpp opens the file several times. Darwin's /dev/fd
        // shares an offset, whereas each volume-ID open starts at byte zero.
        // Keep the original descriptor alive through the last native read.
        let reference = PathBuf::from(format!("/.vol/{}/{}", metadata.dev(), metadata.ino()));
        Ok(Self {
            started,
            path,
            reference,
            file,
            metadata,
            asset,
            cache,
        })
    }

    fn check_reference(&self) -> Verdict {
        verify_unchanged(&self.reference, &self.metadata).map_err(|_| REFERENCE)
    }

    // AppKit polling never reads model bytes, waits for a digest, or starts the engine.
    fn cached(&self) -> Result<Option<()>, &'static str> {
        self.check_reference()?;
        let verdict = self
            .cache
            .lock()
            .unwrap()
            .entries
            .last()
            .filter(|(old, _)| same_weight(old, &self.metadata))
            .map(|(_, entry)| entry.verdict);
        verify_unchanged(self.path, &self.metadata).map_err(|_| CHANGED)?;
        verdict.transpose()
    }

    // A good digest and engine do not clear a failed model/session open.
    fn verify(&mut self, ready: impl FnOnce() -> Verdict) -> Result<(), CheckFailure> {
        let result = self
            .check_reference()
            .and_then(|()| self.digest())
            .and_then(|()| ready());
        verify_unchanged(self.path, &self.metadata)
            .map_err(|_| CheckFailure::verification(CHANGED))?;
        if let Err(reason) = result {
            let mut cached = self.cache.lock().unwrap();
            let at = Instant::now();
            let session = cached
                .prior(&self.metadata)
                .map(|old| old.session)
                .unwrap_or_default();
            cached.publish(
                &self.metadata,
                Cached {
                    session,
                    verdict: result,
                    checked_at: at,
                },
            );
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
        self.check_reference()?;
        let mut cached = self.cache.lock().unwrap();
        let current = cached.prior(&self.metadata);
        if let Some(newer) = current.filter(|old| old.checked_at >= self.started) {
            return newer.verdict;
        }
        let session = current.map(|old| old.session).unwrap_or_default();
        if matches!(session, SessionCheck::Failed(_)) {
            drop(cached);
            return self.load(retry).map_err(|failure| failure.reason);
        }
        cached.publish(
            &self.metadata,
            Cached {
                verdict: Ok(()),
                checked_at: self.started,
                session,
            },
        );
        Ok(())
    }

    fn load<T>(&self, open: impl FnOnce() -> Result<T, &'static str>) -> Result<T, CheckFailure> {
        self.load_checked(open, verify_unchanged)
    }

    fn load_checked<T>(
        &self,
        open: impl FnOnce() -> Result<T, &'static str>,
        check: impl FnOnce(&Path, &Metadata) -> std::io::Result<()>,
    ) -> Result<T, CheckFailure> {
        self.check_reference().map_err(CheckFailure::verification)?;
        let started = Instant::now();
        let result = open();
        let unchanged = check(self.path, &self.metadata);
        // Never accept a handle without a post-load identity check. A failed
        // native open still belongs to the pinned input even if lstat also fails.
        if result.is_ok() {
            unchanged.map_err(|_| CheckFailure::verification(CHANGED))?;
            self.check_reference().map_err(CheckFailure::verification)?;
        }
        let mut cached = self.cache.lock().unwrap();
        let (checked_at, session) = if result.is_err() {
            let at = Instant::now();
            (at, SessionCheck::Failed(at))
        } else if let Some(old) = cached.prior(&self.metadata) {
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
        cached.publish(
            &self.metadata,
            Cached {
                verdict: result.as_ref().map(|_| ()).map_err(|e| *e),
                checked_at,
                session,
            },
        );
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
    let mut weight = Weight::open(model)?;
    checked_open(&mut weight, model, language).map_err(|failure| failure.reason)
}

fn checked_open(
    weight: &mut Weight<'_>,
    model: &Model,
    language: &str,
) -> Result<Native, CheckFailure> {
    weight.verify(engine)?;
    weight.load(|| weight.native_open(model.kind, language))
}

impl Weight<'_> {
    fn native_open(&self, kind: ModelKind, language: &str) -> Result<Native, &'static str> {
        let path =
            CString::new(self.reference.as_os_str().as_encoded_bytes()).map_err(|_| REFERENCE)?;
        let language = CString::new(language).map_err(|_| "无效的识别语言。")?;
        let mut error = [0; 256];
        // Every library reopen uses the same file ID, never the mutable catalog path.
        let pointer = unsafe {
            vp_gguf_open(
                path.as_ptr(),
                kind == ModelKind::GgufWhisper,
                language.as_ptr(),
                error.as_mut_ptr(),
                error.len(),
            )
        };
        NonNull::new(pointer).map(Native).ok_or(LOAD)
    }
}

pub(super) struct CheckedInput {
    pub metadata: Metadata,
    pub result: Result<(), CheckFailure>,
}

pub(super) fn check_session(model: &Model, language: &str) -> Result<CheckedInput, &'static str> {
    #[cfg(test)]
    fixture::before_open(model);
    let mut weight = Weight::open(model)?;
    let result = check_input(&mut weight, model, language);
    Ok(CheckedInput {
        metadata: weight.metadata,
        result,
    })
}

fn check_input(weight: &mut Weight<'_>, model: &Model, language: &str) -> Result<(), CheckFailure> {
    if !model.kind.supports_language(language) {
        return Err(CheckFailure {
            reason: "本地转写语言不受支持。",
            retry: None,
        });
    }
    #[cfg(test)]
    if let Some((path, stage)) = fixture::STAGE.take() {
        assert_eq!(path, model.encoder);
        return match stage {
            fixture::Stage::ReadError => {
                // read(2) on a directory fails without touching the pinned file.
                weight.file = std::fs::File::open(&model.directory).unwrap();
                weight.verify(|| panic!("unexpected engine init"))
            }
            fixture::Stage::LoadThenStatError => {
                assert!(matches!(
                    weight.cache.lock().unwrap().prior(&weight.metadata),
                    Some(Cached {
                        verdict: Ok(()),
                        session: SessionCheck::Untried,
                        ..
                    })
                ));
                let mut checks = 0;
                let result = weight.load_checked(
                    || Err(LOAD),
                    |_, _| {
                        checks += 1;
                        Err(std::io::Error::from_raw_os_error(libc::EIO))
                    },
                );
                assert_eq!(checks, 1);
                verify_unchanged(weight.path, &weight.metadata).unwrap();
                result
            }
            fixture::Stage::Session(success) => {
                weight.load(|| if success { Ok(()) } else { Err(LOAD) })
            }
            fixture::Stage::Replacement { loaded, stat_error } => {
                weight.asset = &fixture::PIN;
                weight.verify(|| Ok(())).unwrap();
                let result = weight.load_checked(
                    || {
                        if loaded {
                            Ok(())
                        } else {
                            // Restore A before the post-load check of failed B.
                            fixture::swap(model);
                            Err(LOAD)
                        }
                    },
                    |path, original| {
                        if stat_error {
                            Err(std::io::Error::from_raw_os_error(libc::EIO))
                        } else {
                            verify_unchanged(path, original)
                        }
                    },
                );
                if loaded {
                    // Restore A after B's check but before the caller accepts B.
                    assert_eq!(result.is_ok(), !stat_error);
                    fixture::swap(model);
                } else {
                    // Check actual publication, not the fallback for an evicted file.
                    let history = weight.cache.lock().unwrap();
                    let (file, entry) = history.entries.last().unwrap();
                    assert!(same_weight(file, &weight.metadata));
                    assert_eq!(entry.verdict, Err(LOAD));
                    assert!(matches!(entry.session, SessionCheck::Failed(_)));
                }
                result
            }
        };
    }
    checked_open(weight, model, language).map(drop)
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
            // Serialize tests sharing the SenseVoice discovery cache.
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
            // Each synthetic rule starts from a verified file with no session,
            // independent of how many other fixtures have run in this process.
            let weight = Weight::open(&fixture.model).unwrap();
            weight.cache.lock().unwrap().publish(
                &weight.metadata,
                Cached {
                    verdict: Ok(()),
                    checked_at: weight.started,
                    session: SessionCheck::Untried,
                },
            );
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
        LoadThenStatError,
        Session(bool),
        Replacement { loaded: bool, stat_error: bool },
    }

    #[cfg(test)]
    thread_local! {
        pub(super) static STAGE: std::cell::RefCell<Option<(PathBuf, Stage)>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub(super) static PIN: Asset = Asset {
        sha256: "8fefe22a723b010a2b574ac881c49229a5c7cc898fa0ae8fa6cf1dc089d3d358",
        ..GGUF_MODELS[0].assets[0]
    };

    #[cfg(test)]
    pub(super) fn before_open(model: &Model) {
        STAGE.with_borrow(|stage| {
            if let Some((path, Stage::Replacement { .. })) = stage {
                assert_eq!(path, &model.encoder);
                swap(model);
            }
        });
    }

    #[cfg(test)]
    pub(super) fn swap(model: &Model) {
        use std::fs::rename;
        let other = model.directory.with_file_name("other");
        let parked = model.directory.with_file_name("parked");
        rename(&model.directory, &parked).unwrap();
        rename(&other, &model.directory).unwrap();
        rename(parked, other).unwrap();
    }

    #[cfg(test)]
    impl Fixture {
        pub fn swap_bad_digest(&self) {
            use std::fs;
            let original = self.model.encoder.metadata().unwrap();
            let saved = self.root.path().join("saved");
            assert_eq!(self.model.directory.parent(), Some(self.root.path()));
            fs::rename(&self.model.directory, &saved).unwrap();
            fs::create_dir(&self.model.directory).unwrap();
            fs::write(&self.model.encoder, b"x").unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&self.model.encoder)
                .unwrap()
                .set_len(original.len())
                .unwrap();
            assert_eq!(
                self.recheck(|| panic!("opened bad replacement")),
                Err(INVALID)
            );
            assert_eq!(available(&self.model), Err(INVALID));
            fs::remove_file(&self.model.encoder).unwrap();
            fs::remove_dir(&self.model.directory).unwrap();
            fs::rename(saved, &self.model.directory).unwrap();
            verify_unchanged(&self.model.encoder, &original).unwrap();
            assert_eq!(available(&self.model), Err(PENDING));
        }

        fn create_replacement(&self) -> Metadata {
            let original = self.model.encoder.metadata().unwrap();
            let other = self.root.path().join("other");
            std::fs::create_dir(&other).unwrap();
            let file = std::fs::File::create_new(other.join(PIN.name)).unwrap();
            file.set_len(PIN.bytes).unwrap();
            assert_ne!(original.ino(), file.metadata().unwrap().ino());
            original
        }

        pub fn swap_replacement(&self) {
            swap(&self.model);
        }

        pub fn recheck(&self, retry: impl FnOnce() -> bool) -> Verdict {
            // Check every byte of the sparse zero file against its own pin.
            let mut weight = Weight::open(&self.model)?;
            weight.asset = &PIN;
            weight.verify(|| Ok(())).map_err(|failure| failure.reason)?;
            weight.refresh(|| if retry() { Ok(()) } else { Err(LOAD) })
        }

        pub fn with_session<T>(&self, success: bool, route: impl FnOnce() -> T) -> T {
            self.with_stage(Stage::Session(success), route)
        }

        pub fn with_stage<T>(&self, stage: Stage, route: impl FnOnce() -> T) -> T {
            let original =
                matches!(stage, Stage::Replacement { .. }).then(|| self.create_replacement());
            assert!(
                STAGE
                    .replace(Some((self.model.encoder.clone(), stage)))
                    .is_none()
            );
            let result = route();
            assert!(STAGE.take().is_none(), "local model was not prepared");
            if let Some(original) = original {
                verify_unchanged(&self.model.encoder, &original).unwrap();
            }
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

#[cfg(all(test, target_arch = "aarch64"))]
#[path = "gguf_native_tests.rs"]
mod native_tests;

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
        let cache = Mutex::new(History::new());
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
        cache.lock().unwrap().entries.last_mut().unwrap().1.verdict = Ok(());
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
        let verified = cache.lock().unwrap().entries.last().unwrap().1.checked_at;
        stale.refresh(|| panic!("stale retry")).unwrap();
        assert_eq!(
            cache.lock().unwrap().entries.last().unwrap().1.checked_at,
            verified
        );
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
    fn gguf_reopen_history_is_bounded_and_rejects_stale_or_other_success() {
        let tmp = tempfile::tempdir().unwrap();
        let asset = Asset {
            name: "test.gguf",
            url: "",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let cache = Mutex::new(History::new());
        let paths: Vec<_> = (0..=History::LIMIT)
            .map(|i| {
                let path = tmp.path().join(i.to_string());
                std::fs::write(&path, b"abc").unwrap();
                path
            })
            .collect();
        let verified = |i: usize| {
            let mut weight = Weight::inspect(&paths[i], &asset, &cache).unwrap();
            weight.verify(|| Ok(())).unwrap();
            weight
        };
        let stale = verified(0);
        assert_eq!(
            verified(0).load(|| Err::<(), _>(LOAD)).unwrap_err().reason,
            LOAD
        );
        verified(1).load(|| Ok(())).unwrap();
        assert_eq!(stale.load(|| Ok(())).unwrap_err().reason, LOAD);
        // Even a successful native call is unusable if its final stat failed.
        assert_eq!(
            verified(0)
                .load_checked(|| Ok(()), |_, _| Err(std::io::Error::other("stat")))
                .unwrap_err()
                .reason,
            CHANGED
        );
        assert_eq!(verified(0).refresh(|| Err(LOAD)), Err(LOAD));
        for i in 1..=History::LIMIT {
            verified(i).refresh(|| panic!("unrelated retry")).unwrap();
        }
        assert_eq!(cache.lock().unwrap().entries.len(), History::LIMIT);
        assert_eq!(stale.load(|| Ok(())).unwrap_err().reason, LOAD);
        assert_eq!(verified(0).refresh(|| Err(LOAD)), Err(LOAD));
        verified(0).refresh(|| Ok(())).unwrap();
        verified(0).refresh(|| panic!("repeated retry")).unwrap();
        assert_eq!(cache.lock().unwrap().entries.len(), History::LIMIT);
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
