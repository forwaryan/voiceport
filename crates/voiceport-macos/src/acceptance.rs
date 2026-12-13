//! Private, read-only bootstrap for the same-bundle macOS acceptance run.
use core_foundation::{
    base::{CFType, TCFType},
    data::CFData,
    dictionary::CFDictionary,
    propertylist::create_with_data,
    string::CFString,
};
use serde::Deserialize;
use std::{
    ffi::{CStr, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub(crate) const DOMAIN: &str = "io.github.forwaryan.voiceport.acceptance.v1";
const KEY: &str = "configurationV1";
pub(crate) const ORCA: &str = "com.stablyai.orca";
const ROOT: &str = "Library/Application Support/VoicePort Acceptance";

// Orca localizes xterm's terminal.inputAriaLabel. Never accept a terminal
// label as a private composer, even when the other fixture IDs match.
pub(crate) fn orca_terminal_label(description: &str) -> bool {
    matches!(description, "Terminal input" | "终端输入" | "終端機輸入")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preferences {
    run_id: String,
    pub(crate) microphone_uid: String,
    pub(crate) orca_pid: i32,
    pub(crate) orca_window_title: String,
    pub(crate) orca_composer_description: String,
}

impl Preferences {
    pub(crate) fn run_id(&self) -> &str {
        &self.run_id
    }

    pub(crate) fn matches_orca(&self, target: &crate::delivery::model::ApplicationTarget) -> bool {
        target.pid == self.orca_pid && target.bundle == ORCA
    }
}

pub(crate) struct Configuration {
    pub(crate) preferences: Preferences,
    pub(crate) root: PathBuf,
}

static CONFIG: OnceLock<Configuration> = OnceLock::new();

pub(crate) fn current() -> Option<&'static Configuration> {
    CONFIG.get()
}

impl Configuration {
    pub(crate) fn load(run_id: &str) -> Result<Self, String> {
        let home = native_home()?;
        let preferences = load_preferences(&home, run_id)?;
        let root = home.join(ROOT);
        private_directory(&root).map_err(|err| format!("Acceptance data root: {err}"))?;
        Ok(Self { preferences, root })
    }

    pub(crate) fn select(self) -> Result<&'static Self, String> {
        CONFIG
            .set(self)
            .map_err(|_| "Acceptance configuration was already selected.")?;
        Ok(CONFIG.get().expect("selected acceptance configuration"))
    }

    pub(crate) fn run_id(&self) -> &str {
        &self.preferences.run_id
    }

    pub(crate) fn run_root(&self) -> PathBuf {
        self.root.join(self.run_id())
    }

    pub(crate) fn reserve_run(&self) -> io::Result<PathBuf> {
        let path = self.run_root();
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    }
}

fn native_home() -> Result<PathBuf, String> {
    // The real account path stays independent of HOME and CF environment overrides.
    let mut account = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut data = [0; 16_384];
    let mut result = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            account.as_mut_ptr(),
            data.as_mut_ptr(),
            data.len(),
            &mut result,
        )
    };
    if status == 0 && !result.is_null() {
        let home = unsafe { (*result).pw_dir };
        if !home.is_null() {
            let home = PathBuf::from(OsStr::from_bytes(
                unsafe { CStr::from_ptr(home) }.to_bytes(),
            ));
            if home.is_absolute() {
                return Ok(home);
            }
        }
    }
    Err("Unable to resolve the native acceptance home directory.".into())
}

fn load_preferences(home: &Path, run_id: &str) -> Result<Preferences, String> {
    let invalid = || "Missing or invalid acceptance preference in its dedicated domain.".to_owned();
    // Read exactly one persisted domain from an open, non-linked descriptor.
    // This never searches the App's regular, global or argument domains.
    let file = open_unlinked(
        &home.join(format!("Library/Preferences/{DOMAIN}.plist")),
        libc::O_NONBLOCK,
    )
    .map_err(|_| invalid())?;
    let metadata = file.metadata().map_err(|_| invalid())?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 8192 || !bytes.starts_with(b"bplist00") {
        return Err(invalid());
    }
    let (value, _) = create_with_data(CFData::from_buffer(&bytes), 0).map_err(|_| invalid())?;
    let value = unsafe { CFType::wrap_under_create_rule(value) };
    let dictionary = value.downcast::<CFDictionary>().ok_or_else(invalid)?;
    if dictionary.len() != 1 {
        return Err(invalid());
    }
    let key = CFString::new(KEY);
    let value = dictionary.find(key.as_CFTypeRef()).ok_or_else(invalid)?;
    let value = unsafe { CFType::wrap_under_get_rule(*value) };
    let raw = value.downcast::<CFString>().ok_or_else(invalid)?;
    parse_preference(&raw.to_string(), run_id)
}

fn parse_preference(raw: &str, run_id: &str) -> Result<Preferences, String> {
    let invalid = || "Invalid or stale acceptance preference.".to_owned();
    if raw.len() > 4096 {
        return Err(invalid());
    }
    let prefs: Preferences = serde_json::from_str(raw).map_err(|_| invalid())?;
    let valid_text = |value: &str| {
        !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
    };
    if prefs.run_id != run_id
        || !voiceport_control::acceptance::valid_run_id(run_id)
        || prefs.orca_pid <= 0
        || !valid_text(&prefs.microphone_uid)
        || !valid_text(&prefs.orca_window_title)
        || !valid_text(&prefs.orca_composer_description)
        || orca_terminal_label(&prefs.orca_composer_description)
    {
        return Err(invalid());
    }
    Ok(prefs)
}

fn open_unlinked(path: &Path, flags: i32) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::other("acceptance path must be absolute"));
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC)
        .open(path)
}

fn private_directory(path: &Path) -> io::Result<()> {
    let metadata = open_unlinked(path, libc::O_DIRECTORY)?.metadata()?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o777 != 0o700 {
        return Err(io::Error::other(
            "expected an owner-only acceptance directory",
        ));
    }
    Ok(())
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn asset(path: &Path) -> io::Result<File> {
    let file = open_unlinked(path, libc::O_NONBLOCK)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o400
    {
        return Err(io::Error::other(
            "expected an owned, read-only, unlinked asset",
        ));
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const RUN: &str = "0123456789abcdef0123456789abcdef";
    const PREFERENCES: &str = r#"{"run_id":"0123456789abcdef0123456789abcdef","microphone_uid":"synthetic-built-in","orca_pid":123,"orca_window_title":"Acceptance fixture","orca_composer_description":"Synthetic composer"}"#;

    pub(crate) fn preferences() -> Preferences {
        parse_preference(PREFERENCES, RUN).unwrap()
    }

    #[test]
    fn reads_one_owned_persistent_domain_without_fallback() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let home = tempfile::tempdir_in("/private/tmp").unwrap();
        let directory = home.path().join("Library/Preferences");
        fs::create_dir_all(&directory).unwrap();
        let plain = directory.join("io.github.forwaryan.voiceport.plist");
        let isolated = directory.join(format!("{DOMAIN}.plist"));
        let write_plist = |path: &Path, value: &str| {
            use core_foundation::propertylist::{create_data, kCFPropertyListBinaryFormat_v1_0};
            let plist =
                CFDictionary::from_CFType_pairs(&[(CFString::new(KEY), CFString::new(value))]);
            let binary =
                create_data(plist.as_CFTypeRef(), kCFPropertyListBinaryFormat_v1_0).unwrap();
            fs::write(path, binary.bytes()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write_plist(
            &plain,
            &PREFERENCES.replace("synthetic-built-in", "ordinary-device"),
        );
        let original = fs::read(&plain).unwrap();
        assert!(load_preferences(home.path(), RUN).is_err());
        write_plist(&isolated, PREFERENCES);
        let loaded = load_preferences(home.path(), RUN).unwrap();
        assert_eq!(loaded.microphone_uid, "synthetic-built-in");
        assert!(load_preferences(home.path(), "1123456789abcdef0123456789abcdef").is_err());
        for label in ["Terminal input", "终端输入", "終端機輸入"] {
            assert!(
                parse_preference(&PREFERENCES.replace("Synthetic composer", label), RUN).is_err()
            );
        }
        assert!(parse_preference(&PREFERENCES.replace("orca_pid", "proxy"), RUN).is_err());
        write_plist(&isolated, "invalid");
        assert!(load_preferences(home.path(), RUN).is_err());
        fs::remove_file(&isolated).unwrap();
        symlink(&plain, &isolated).unwrap();
        assert!(load_preferences(home.path(), RUN).is_err());
        assert_eq!(fs::read(plain).unwrap(), original);
    }

    #[test]
    #[cfg(target_arch = "aarch64")]
    fn assets_require_owned_readonly_files_and_no_links_on_the_path() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = tempfile::tempdir_in("/private/tmp").unwrap();
        let file = directory.path().join("model");
        fs::write(&file, b"synthetic").unwrap();
        assert!(asset(&file).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(asset(&file).is_ok());
        let linked = directory.path().join("linked");
        fs::hard_link(&file, &linked).unwrap();
        assert!(asset(&file).is_err());
        fs::remove_file(&linked).unwrap();
        symlink(directory.path(), &linked).unwrap();
        assert!(asset(&linked.join("model")).is_err());
        assert!(asset(&directory.path().join("missing")).is_err());

        let stage = directory.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let error =
            crate::local_runtime::acceptance_whisper(&directory.path().join("missing"), &stage)
                .unwrap_err();
        assert!(error.starts_with("Acceptance assets:"), "{error}");
    }

    #[test]
    fn run_reservation_rejects_stale_roots_and_creates_an_independent_cache() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        private_directory(root.path()).unwrap();
        let config = Configuration {
            preferences: preferences(),
            root: root.path().into(),
        };
        let path = config.reserve_run().unwrap();
        assert_eq!(path, config.run_root());
        assert!(private_directory(&path).is_ok());
        assert!(config.reserve_run().is_err());
        let storage = crate::storage::Storage::at(path.join("recordings"));
        let recording = storage.create_recording().unwrap();
        assert!(recording.path().starts_with(path.join("recordings")));
    }
}
