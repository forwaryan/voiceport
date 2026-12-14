//! Private, per-recording snapshot of the app-rule model and its native engine.
use super::{Native, runtime_staging_directory};
use crate::local_models::{Model, model_file, read_runtime_version, runtime_libraries};
use crate::model_library::MODELS;
use std::{
    ffi::CString,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

pub(crate) struct AppModelAssets {
    _directory: Option<TempDir>,
    files: Vec<(PathBuf, Metadata)>,
}

impl AppModelAssets {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        self._directory.as_ref().expect("staged ONNX model").path()
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        for (path, original) in &self.files {
            verify_unchanged(path, original).map_err(|error| asset_error(path, error))?;
        }
        Ok(())
    }
}

// Identities of the opened files used for this private preparation.
#[derive(Clone)]
pub(crate) struct AppModelInputs {
    files: Vec<(PathBuf, Metadata)>,
    gguf_retry: Option<super::gguf::Retry>,
}

impl AppModelInputs {
    fn unchanged(&self) -> bool {
        self.verify().is_ok()
    }

    pub(crate) fn failure_applies(&self, model: &Model) -> bool {
        self.unchanged()
            && !self.gguf_retry.is_some_and(|retry| {
                matches!(self.files.as_slice(), [(path, original)]
                    if path == &model.encoder && retry.recovered(model, original))
            })
    }

    fn verify(&self) -> Result<(), String> {
        for (path, original) in &self.files {
            verify_unchanged(path, original).map_err(|error| asset_error(path, error))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn gguf_recovery_does_not_clear_an_unrelated_stage_failure() {
    use super::gguf::fixture::{Fixture, Stage};
    let fixture = Fixture::new();
    let fail = |language| {
        stage_app_model(&fixture.model, language)
            .err()
            .unwrap()
            .inputs
            .unwrap()
    };
    let unrelated = fail("unsupported");
    let inputs = fixture.with_session(false, || fail("en"));
    assert!(inputs.failure_applies(&fixture.model));
    let read = fixture.with_stage(Stage::ReadError, || fail("en"));
    assert!(fixture.refresh(false).is_err());
    for failure in [&inputs, &read] {
        assert!(failure.failure_applies(&fixture.model));
    }
    fixture.refresh(true).unwrap();
    assert!(unrelated.failure_applies(&fixture.model));
    for failure in [&inputs, &read] {
        assert!(!failure.failure_applies(&fixture.model));
        let mut other = fixture.model.clone();
        other.kind = crate::local_models::ModelKind::GgufWhisper;
        assert!(failure.failure_applies(&other));
    }
}

pub(crate) struct AppModelFailure {
    pub(crate) message: String,
    pub(crate) inputs: Option<AppModelInputs>,
}

impl From<String> for AppModelFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            inputs: None,
        }
    }
}

fn open_input(path: PathBuf) -> Result<(PathBuf, File, Metadata), String> {
    let file = model_file(&path).map_err(|error| asset_error(&path, error))?;
    let metadata = file.metadata().map_err(|error| asset_error(&path, error))?;
    Ok((path, file, metadata))
}

fn weight_paths(model: &Model) -> impl Iterator<Item = &PathBuf> {
    [&model.encoder, &model.tokens]
        .into_iter()
        .chain((model.decoder != model.encoder).then_some(&model.decoder))
        .chain(model.joiner.iter())
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
thread_local! {
    static BEFORE_FIXTURE_STAGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) fn with_fixture_stage_input(replace: impl FnOnce() + 'static, start: impl FnOnce()) {
    assert!(
        BEFORE_FIXTURE_STAGE
            .replace(Some(Box::new(replace)))
            .is_none()
    );
    start();
    assert!(
        BEFORE_FIXTURE_STAGE.take().is_none(),
        "staging seam not reached"
    );
}

pub(crate) fn stage_app_model(
    model: &Model,
    language: &str,
) -> Result<(Model, AppModelAssets), AppModelFailure> {
    #[cfg(all(debug_assertions, target_arch = "aarch64"))]
    if let Some(replace) = BEFORE_FIXTURE_STAGE.take() {
        replace();
    }
    if model.kind.gguf() {
        // Never clone or stage borrowed weights. A change invalidates the
        // preparation and the actual recognizer independently rechecks the pin.
        let (_, _file, metadata) = open_input(model.encoder.clone())?;
        let mut inputs = AppModelInputs {
            files: vec![(model.encoder.clone(), metadata)],
            gguf_retry: None,
        };
        if let Err(failure) = super::gguf::check_session(model, language) {
            inputs.gguf_retry = failure.retry;
            return Err(AppModelFailure {
                message: failure.reason.into(),
                inputs: inputs.unchanged().then_some(inputs),
            });
        }
        inputs.verify()?;
        return Ok((
            model.clone(),
            AppModelAssets {
                _directory: None,
                files: inputs.files,
            },
        ));
    }
    let definition = model.managed.then(|| {
        MODELS
            .iter()
            .find(|definition| definition.kind == model.kind)
            .expect("managed models come from the install catalog")
    });
    let (manifest, file, metadata) = open_input(model.runtime.join("package.json"))?;
    let version = read_runtime_version(&file)?;
    let snapshots = weight_paths(model)
        .cloned()
        .map(open_input)
        .collect::<Result<Vec<_>, _>>()?;
    let libraries = runtime_libraries(&version)?
        .into_iter()
        .map(|name| open_input(model.runtime.join(name)))
        .collect::<Result<Vec<_>, _>>()?;
    let inputs = AppModelInputs {
        files: std::iter::once((manifest, metadata))
            .chain(
                snapshots
                    .iter()
                    .chain(&libraries)
                    .map(|(path, _, metadata)| (path.clone(), metadata.clone())),
            )
            .collect(),
        gguf_retry: None,
    };
    inputs.verify()?;
    let attribute = |message| AppModelFailure {
        message,
        inputs: inputs.unchanged().then(|| inputs.clone()),
    };
    if let Some(definition) = definition {
        definition
            .validate_assets_with(|name| {
                snapshots
                    .iter()
                    .find(|(path, _, _)| *path == model.directory.join(name))
                    .map(|(_, _, metadata)| metadata.clone())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            })
            .map_err(attribute)?;
    }
    let stage = runtime_staging_directory()?;
    let weights = stage.path().join("model");
    fs::create_dir(&weights).map_err(|error| error.to_string())?;
    for (path, file, original) in &snapshots {
        let name = path
            .file_name()
            .ok_or_else(|| "本机模型文件路径无效。".to_owned())?;
        snapshot_weight(file, original.len(), &weights.join(name))
            .map_err(|error| asset_error(path, error))?;
    }
    if let Some(definition) = definition {
        definition.validate_assets(&weights)?;
    }
    for (path, file, original) in &libraries {
        let name = path
            .file_name()
            .ok_or_else(|| "本机引擎文件路径无效。".to_owned())?;
        copy_bytes(file, original.len(), &stage.path().join(name))
            .map_err(|error| format!("无法暂存识别引擎 {}：{error}", name.to_string_lossy()))?;
    }
    fs::write(
        stage.path().join("package.json"),
        serde_json::json!({"version": version}).to_string(),
    )
    .map_err(|error| error.to_string())?;
    inputs.verify()?;
    let staged = Model::discover(weights, stage.path(), model.kind).map_err(attribute)?;
    // Use the same recognizer creation and compatibility checks as the worker.
    drop(Native::open(&staged, language, false).map_err(attribute)?);
    inputs.verify()?;
    let mut files = Vec::new();
    for directory in [stage.path(), staged.directory.as_path()] {
        for entry in fs::read_dir(directory).map_err(|error| asset_error(directory, error))? {
            let entry = entry.map_err(|error| asset_error(directory, error))?;
            let path = entry.path();
            let metadata = entry
                .metadata()
                .map_err(|error| asset_error(&path, error))?;
            if metadata.is_file() {
                files.push((path, metadata));
            }
        }
    }
    Ok((
        staged,
        AppModelAssets {
            _directory: Some(stage),
            files,
        },
    ))
}

fn asset_error(path: &Path, error: io::Error) -> String {
    format!("无法固定本机模型文件 {}：{error}", path.display())
}

fn snapshot_weight(input: &File, bytes: u64, target: &Path) -> io::Result<()> {
    let target_name = CString::new(target.as_os_str().as_encoded_bytes())?;
    // fclonefileat pins the bytes by copy-on-write on APFS. The descriptor was
    // opened without following a final symlink; the destination is private.
    let cloned =
        unsafe { libc::fclonefileat(input.as_raw_fd(), libc::AT_FDCWD, target_name.as_ptr(), 0) };
    if cloned == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EXDEV | libc::ENOTSUP | libc::ENOSYS) => copy_bytes(input, bytes, target),
        _ => Err(error),
    }
}

fn copy_bytes(input: &File, bytes: u64, target: &Path) -> io::Result<()> {
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    if io::copy(&mut input.take(bytes), &mut output)? != bytes {
        return Err(io::Error::other("文件在准备期间被截断"));
    }
    Ok(())
}

pub(super) fn same_weight(current: &Metadata, original: &Metadata) -> bool {
    let identity = |metadata: &Metadata| {
        (
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
    };
    current.is_file() && identity(current) == identity(original)
}

pub(super) fn verify_unchanged(path: &Path, original: &Metadata) -> io::Result<()> {
    let current = fs::symlink_metadata(path)?;
    if !same_weight(&current, original) {
        return Err(io::Error::other("文件在准备期间发生变化，请重试"));
    }
    Ok(())
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
fn compile_fixture(library: &Path, mut clang: std::process::Command) {
    let pending = library.with_extension("building");
    let output = clang
        .args([
            "-std=c++17",
            "-dynamiclib",
            "-arch",
            "arm64",
            "-install_name",
        ])
        .arg(format!(
            "@loader_path/{}",
            library.file_name().unwrap().to_str().unwrap()
        ))
        .arg("-o")
        .arg(&pending)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::rename(pending, library).unwrap();
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) fn install_fixture_sherpa(
    root: &Path,
    ort: &Path,
    sherpa: &Path,
    abi: &str,
    omit_symbol: bool,
) {
    let mut clang = std::process::Command::new("/usr/bin/clang++");
    clang
        .arg(root.join("engine_fixture.cc"))
        .arg(ort)
        .arg(format!(r#"-DFIXTURE_ABI="{abi}""#));
    if omit_symbol {
        clang.arg("-DFIXTURE_OMIT_OFFLINE_DECODE");
    }
    compile_fixture(sherpa, clang);
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) fn fixture_catalog(
    root: &Path,
) -> (crate::local_models::Catalog, [std::path::PathBuf; 2]) {
    fixture_catalog_with_runtime(root, crate::local_models::LEGACY_RUNTIME_VERSION)
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) fn fixture_catalog_with_runtime(
    root: &Path,
    version: &str,
) -> (crate::local_models::Catalog, [std::path::PathBuf; 2]) {
    use crate::{
        local_models::{CHATGPT, Catalog, PARAFORMER, local_entry},
        model_library::Paths,
    };

    let runtime = root.join(format!("runtime-{version}"));
    fs::create_dir(&runtime).unwrap();
    fs::write(
        runtime.join("package.json"),
        serde_json::json!({"version":version}).to_string(),
    )
    .unwrap();
    let [ort, sherpa] = runtime_libraries(version)
        .unwrap()
        .map(|library| runtime.join(library));
    let ort_source = root.join("ort_fixture.cc");
    fs::write(
        &ort_source,
        r#"extern "C" int vp_fixture_ort() { return 1; }"#,
    )
    .unwrap();
    let mut clang = std::process::Command::new("/usr/bin/clang++");
    clang.arg(ort_source);
    compile_fixture(&ort, clang);
    fs::write(root.join("c-api.h"), include_bytes!("c-api.h")).unwrap();
    fs::write(
        root.join("engine_fixture.cc"),
        include_bytes!("engine_fixture.cc"),
    )
    .unwrap();
    install_fixture_sherpa(root, &ort, &sherpa, version, false);
    let paths = Paths { root: root.into() };
    let definition = MODELS.iter().find(|entry| entry.id == PARAFORMER).unwrap();
    write_fixture_weights(&paths.model(definition), 1);
    let mut catalog = Catalog::pending(CHATGPT);
    catalog
        .entries
        .push(local_entry(PARAFORMER, paths.discover(definition).unwrap()));
    (catalog, [ort, sherpa])
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(crate) fn write_fixture_weights(directory: &Path, marker: u8) {
    use std::io::Write;
    let definition = MODELS
        .iter()
        .find(|entry| entry.id == crate::local_models::PARAFORMER)
        .unwrap();
    fs::create_dir_all(directory).unwrap();
    for asset in definition.assets {
        let mut file = File::create(directory.join(asset.name)).unwrap();
        file.write_all(&[marker]).unwrap();
        file.set_len(asset.bytes).unwrap();
    }
}
