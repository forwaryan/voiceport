//! Private, per-recording snapshot of the app-rule model and its native engine.
use super::{Native, runtime_staging_directory};
use crate::local_models::{Model, model_file, runtime_libraries, runtime_version};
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
    _directory: TempDir,
    files: Vec<(PathBuf, Metadata)>,
}

impl AppModelAssets {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        self._directory.path()
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        for (path, original) in &self.files {
            verify_unchanged(path, original).map_err(|error| asset_error(path, error))?;
        }
        Ok(())
    }
}

// Original inputs to a failed preparation; only file metadata is consulted again.
pub(crate) struct AppModelInputs(Vec<(PathBuf, Metadata)>);

impl AppModelInputs {
    pub(crate) fn capture(model: &Model) -> Option<Self> {
        let package = model.runtime.join("package.json");
        let original = model_file(&package).ok()?.metadata().ok()?;
        let version = runtime_version(&model.runtime).ok()?;
        let libraries = runtime_libraries(&version).ok()?;
        let mut files = vec![(package, original)];
        for path in weight_paths(model)
            .cloned()
            .chain(libraries.map(|name| model.runtime.join(name)))
        {
            let metadata = model_file(&path).ok()?.metadata().ok()?;
            files.push((path, metadata));
        }
        Some(Self(files))
    }

    pub(crate) fn unchanged(&self) -> bool {
        self.0
            .iter()
            .all(|(path, original)| verify_unchanged(path, original).is_ok())
    }
}

fn weight_paths(model: &Model) -> impl Iterator<Item = &PathBuf> {
    [&model.encoder, &model.tokens]
        .into_iter()
        .chain((model.decoder != model.encoder).then_some(&model.decoder))
        .chain(model.joiner.iter())
}

pub(crate) fn stage_app_model(
    model: &Model,
    language: &str,
) -> Result<(Model, AppModelAssets), String> {
    let definition = model.managed.then(|| {
        MODELS
            .iter()
            .find(|definition| definition.kind == model.kind)
            .expect("managed models come from the install catalog")
    });
    if let Some(definition) = definition {
        definition.validate_assets(&model.directory)?;
    }
    let version = runtime_version(&model.runtime)?;
    let libraries = runtime_libraries(&version)?;
    let stage = runtime_staging_directory()?;
    let weights = stage.path().join("model");
    fs::create_dir(&weights).map_err(|error| error.to_string())?;
    let snapshots = weight_paths(model)
        .map(|path| {
            let file = model_file(path).map_err(|error| asset_error(path, error))?;
            let original = file.metadata().map_err(|error| asset_error(path, error))?;
            Ok((path, file, original))
        })
        .collect::<Result<Vec<_>, String>>()?;
    for (path, file, original) in &snapshots {
        let name = path.file_name().ok_or("本机模型文件路径无效。")?;
        snapshot_weight(file, original.len(), &weights.join(name))
            .map_err(|error| asset_error(path, error))?;
    }
    if let Some(definition) = definition {
        definition.validate_assets(&weights)?;
    }
    for name in libraries {
        copy_library(&model.runtime.join(name), &stage.path().join(name))
            .map_err(|error| format!("无法暂存识别引擎 {name}：{error}"))?;
    }
    if runtime_version(&model.runtime)? != version {
        return Err("识别引擎版本在准备期间发生变化，请重试。".into());
    }
    fs::write(
        stage.path().join("package.json"),
        serde_json::json!({"version": version}).to_string(),
    )
    .map_err(|error| error.to_string())?;
    let staged = Model::discover(weights, stage.path(), model.kind)?;
    for (path, _, original) in &snapshots {
        verify_unchanged(path, original).map_err(|error| asset_error(path, error))?;
    }
    // Use the same recognizer creation and compatibility checks as the worker.
    drop(Native::open(&staged, language)?);
    for (path, _, original) in snapshots {
        verify_unchanged(path, &original).map_err(|error| asset_error(path, error))?;
    }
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
            _directory: stage,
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

fn verify_unchanged(path: &Path, original: &Metadata) -> io::Result<()> {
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
    let current = fs::symlink_metadata(path)?;
    if !current.is_file() || identity(&current) != identity(original) {
        return Err(io::Error::other("文件在准备期间发生变化，请重试"));
    }
    Ok(())
}

fn copy_library(source: &Path, target: &Path) -> io::Result<()> {
    let input = model_file(source)?;
    let original = input.metadata()?;
    copy_bytes(&input, original.len(), target)?;
    verify_unchanged(source, &original)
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
    use crate::{
        local_models::{CHATGPT, Catalog, LEGACY_RUNTIME_VERSION, PARAFORMER, local_entry},
        model_library::Paths,
    };

    let runtime = root.join(format!("runtime-{LEGACY_RUNTIME_VERSION}"));
    fs::create_dir(&runtime).unwrap();
    fs::write(runtime.join("package.json"), br#"{"version":"1.12.37"}"#).unwrap();
    let [ort, sherpa] = runtime_libraries(LEGACY_RUNTIME_VERSION)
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
    install_fixture_sherpa(root, &ort, &sherpa, LEGACY_RUNTIME_VERSION, false);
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
