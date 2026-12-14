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
    weight.verify(engine)?;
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
type Cache = Mutex<Option<(Metadata, Verdict)>>;

struct Weight<'a> {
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
        let file = model_file(path).map_err(|_| MISSING)?;
        let metadata = file.metadata().map_err(|_| MISSING)?;
        if metadata.len() != asset.bytes {
            return Err(INVALID);
        }
        Ok(Self {
            path,
            file,
            metadata,
            asset,
            cache,
        })
    }

    // AppKit polling never reads model bytes, waits for a digest, or starts the engine.
    fn cached(&self) -> Result<Option<()>, &'static str> {
        let verdict = self
            .cache
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(old, _)| same_weight(&self.metadata, old))
            .map(|(_, result)| *result);
        verify_unchanged(self.path, &self.metadata).map_err(|_| CHANGED)?;
        verdict.transpose()
    }

    // A good digest and engine do not clear a failed model/session open.
    fn verify(&mut self, ready: impl FnOnce() -> Verdict) -> Verdict {
        let result = self.digest().and_then(|()| ready());
        verify_unchanged(self.path, &self.metadata).map_err(|_| CHANGED)?;
        if result.is_err() {
            *self.cache.lock().unwrap() = Some((self.metadata.clone(), result));
        }
        result
    }

    // Only background discovery retries a failed open. Never hold the cache
    // lock while creating a session, or publish a provisional success.
    fn refresh(&self, retry: impl FnOnce() -> Verdict) -> Verdict {
        let mut cached = self.cache.lock().unwrap();
        if cached
            .as_ref()
            .is_some_and(|(old, result)| same_weight(&self.metadata, old) && *result == Err(LOAD))
        {
            drop(cached);
            return self.load(retry);
        }
        *cached = Some((self.metadata.clone(), Ok(())));
        Ok(())
    }

    fn load<T>(&self, open: impl FnOnce() -> Result<T, &'static str>) -> Result<T, &'static str> {
        let result = open();
        verify_unchanged(self.path, &self.metadata).map_err(|_| CHANGED)?;
        *self.cache.lock().unwrap() = Some((
            self.metadata.clone(),
            result.as_ref().map(|_| ()).map_err(|e| *e),
        ));
        result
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

// Isolated sparse stand-ins for consumers of the last discovery/open verdict.
// They never enter the production digest or native backend.
#[cfg(test)]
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

    pub(crate) fn fail_open(model: &Model) -> &'static str {
        Weight::open(model)
            .unwrap()
            .load(|| Err::<(), _>(LOAD))
            .unwrap_err()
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
        assert_eq!(old.verify(|| Ok(())).unwrap_err(), CHANGED);
        poll(Ok(None));
        assert_eq!(
            inspect().verify(|| panic!("bad digest")).unwrap_err(),
            INVALID
        );
        poll(Err(INVALID));
        // Even a stale positive result for this identity cannot bypass a physical load.
        cache.lock().unwrap().as_mut().unwrap().1 = Ok(());
        assert_eq!(
            inspect().verify(|| panic!("bad digest")).unwrap_err(),
            INVALID
        );
        replace(b"abc");
        poll(Ok(None));
        assert_eq!(inspect().verify(|| Err(ENGINE)).unwrap_err(), ENGINE);
        poll(Err(ENGINE));
        refresh();
        poll(Ok(Some(())));
        assert_eq!(inspect().load(|| Err::<(), _>(LOAD)), Err(LOAD));
        for retry in [Err(LOAD), Ok(())] {
            let mut weight = inspect();
            weight.verify(|| Ok(())).unwrap();
            poll(Err(LOAD));
            assert_eq!(
                weight.refresh(|| {
                    poll(Err(LOAD));
                    retry
                }),
                retry
            );
        }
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
