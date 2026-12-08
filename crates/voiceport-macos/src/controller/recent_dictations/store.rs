//! A private, bounded snapshot in the same profile as the source configuration.
use super::{Entry, enforce_limits, sanitize};
use crate::file_acl::has_no_extended_acl;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::VecDeque,
    ffi::CString,
    fs::{DirBuilder, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const FILE_NAME: &std::ffi::CStr = c"recent-dictations-v1.json";
// Account for JSON escaping and metadata in addition to the retained text budget.
const MAX_FILE_BYTES: usize = 1024 * 1024;

pub(super) type ClearId = Option<String>;

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub(super) clear_id: ClearId,
    pub(super) entries: VecDeque<Entry>,
}

impl Snapshot {
    fn cleared() -> Self {
        Self {
            clear_id: Some(Uuid::new_v4().to_string()),
            entries: VecDeque::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredSnapshot {
    Current(Snapshot),
    Legacy(VecDeque<Entry>),
}

pub(super) struct Store {
    parent: PathBuf,
    directory_id: Cell<Option<(u64, u64)>>,
}

impl Store {
    pub(super) fn for_sources(sources: &Path) -> io::Result<Self> {
        let path = sources.with_file_name(FILE_NAME.to_str().unwrap());
        if !path.is_absolute() || path == sources {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            parent: path.parent().expect("absolute history file path").into(),
            directory_id: Cell::new(None),
        })
    }

    fn open_directory(&self) -> io::Result<File> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.parent)?;
        let metadata = directory.metadata()?;
        let id = (metadata.dev(), metadata.ino());
        if metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o022 != 0
            || self.directory_id.get().is_some_and(|known| known != id)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.directory_id.set(Some(id));
        Ok(directory)
    }

    pub(super) fn load(&self) -> io::Result<Snapshot> {
        match self.open_directory() {
            Ok(directory) => Self::read(&directory),
            Err(error) if self.new_profile(&error) => Ok(Snapshot::default()),
            Err(error) => Err(error),
        }
    }

    fn new_profile(&self, error: &io::Error) -> bool {
        self.directory_id.get().is_none() && error.kind() == io::ErrorKind::NotFound
    }

    pub(super) fn clear_id(&self) -> io::Result<ClearId> {
        match self.load() {
            Ok(snapshot) => Ok(snapshot.clear_id),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                // Recover only at the start of a fresh dictation. Never treat
                // unreadable data as the epoch from before the first clear.
                let directory = self.open_directory()?;
                directory.try_lock()?;
                match Self::read(&directory) {
                    Ok(snapshot) => Ok(snapshot.clear_id),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        let snapshot = Snapshot::cleared();
                        self.replace(&directory, &snapshot)?;
                        Ok(snapshot.clear_id)
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    fn read(directory: &File) -> io::Result<Snapshot> {
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                FILE_NAME.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(Snapshot::default())
            } else {
                Err(error)
            };
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
            || !has_no_extended_acl(file.as_raw_fd())?
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if metadata.len() > MAX_FILE_BYTES as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut snapshot = match serde_json::from_slice(&bytes) {
            Ok(StoredSnapshot::Current(snapshot)) => snapshot,
            Ok(StoredSnapshot::Legacy(entries)) => Snapshot {
                entries,
                ..Snapshot::default()
            },
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        if snapshot
            .clear_id
            .as_deref()
            .is_some_and(|id| Uuid::parse_str(id).is_err())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sanitize(&mut snapshot.entries);
        Ok(snapshot)
    }

    pub(super) fn edit<R>(
        &self,
        create: bool,
        update: impl FnOnce(&mut Snapshot) -> (bool, R),
    ) -> io::Result<R> {
        let directory = match self.open_directory() {
            Err(error) if create && self.new_profile(&error) => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.parent)?;
                self.open_directory()?
            }
            result => result?,
        };
        // Lock the directory inode because every successful edit replaces the file.
        directory.try_lock()?;
        let mut snapshot = Self::read(&directory)?;
        let (changed, result) = update(&mut snapshot);
        if changed {
            enforce_limits(&mut snapshot.entries);
            self.replace(&directory, &snapshot)?;
        }
        Ok(result)
    }

    pub(super) fn clear(&self) -> io::Result<()> {
        let directory = self.open_directory()?;
        directory.try_lock()?;
        // An empty snapshot durably invalidates candidates started before this clear.
        self.replace(&directory, &Snapshot::cleared())
    }

    fn replace(&self, directory: &File, snapshot: &Snapshot) -> io::Result<()> {
        let bytes = serde_json::to_vec(snapshot)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let name = CString::new(format!(".recent-dictations-{}.tmp", Uuid::new_v4())).unwrap();
        let dir = directory.as_raw_fd();
        let fd = unsafe {
            libc::openat(
                dir,
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut temporary = unsafe { File::from_raw_fd(fd) };
        let result = (|| {
            temporary.set_permissions(Permissions::from_mode(0o600))?;
            if !has_no_extended_acl(temporary.as_raw_fd())? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            temporary.write_all(&bytes)?;
            temporary.sync_all()?;
            self.open_directory()?;
            if unsafe { libc::renameat(dir, name.as_ptr(), dir, FILE_NAME.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() {
            unsafe { libc::unlinkat(dir, name.as_ptr(), 0) };
        }
        result?;
        directory.sync_all()
    }
}
