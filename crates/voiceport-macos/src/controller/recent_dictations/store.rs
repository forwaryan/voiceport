//! A private, bounded snapshot in the same profile as the source configuration.
use super::{Entry, order_and_limit, sanitize};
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
        let directory = match self.open_directory() {
            Err(error) if self.new_profile(&error) => return Ok(Snapshot::default()),
            result => result?,
        };
        match Self::read(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
            result => result,
        }
    }

    fn new_profile(&self, error: &io::Error) -> bool {
        self.directory_id.get().is_none() && error.kind() == io::ErrorKind::NotFound
    }

    pub(super) fn begin_dictation(&self) -> io::Result<ClearId> {
        let directory = match self.open_directory() {
            Err(error) if self.new_profile(&error) => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.parent)?;
                self.open_directory()?
            }
            result => result?,
        };
        match Self::read(&directory) {
            Ok(snapshot) => return Ok(snapshot.clear_id),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return self.initialize_missing(&directory);
            }
            Err(error) if error.kind() != io::ErrorKind::InvalidData => return Err(error),
            Err(_) => {}
        }
        // Replacing a damaged file (unlike creating a missing one) must
        // synchronize with other writers. Recheck in case it was repaired.
        directory.try_lock()?;
        match Self::read(&directory) {
            Ok(snapshot) => Ok(snapshot.clear_id),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.initialize_missing(&directory)
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let snapshot = Snapshot::cleared();
                self.publish(&directory, &snapshot, 0)?;
                Ok(snapshot.clear_id)
            }
            Err(error) => Err(error),
        }
    }

    fn initialize_missing(&self, directory: &File) -> io::Result<ClearId> {
        // Only a fresh dictation may initialize a missing snapshot. Publish
        // empty data without waiting for the lock, but never replace a peer's
        // snapshot (including a clear marker) published in the meantime.
        let snapshot = Snapshot::cleared();
        match self.publish(directory, &snapshot, libc::RENAME_EXCL) {
            Ok(()) => Ok(snapshot.clear_id),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Self::read(directory).map(|snapshot| snapshot.clear_id)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn load_for_update(&self, id: &str) -> io::Result<Snapshot> {
        Self::read_snapshot(&self.open_directory()?, Some(id))
    }

    fn read(directory: &File) -> io::Result<Snapshot> {
        Self::read_snapshot(directory, None)
    }

    fn read_snapshot(directory: &File, update_id: Option<&str>) -> io::Result<Snapshot> {
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                FILE_NAME.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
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
        // Restore derives availability from the body. Before exiting for an
        // update, require the original declaration for this ID as well.
        if let Some(id) = update_id
            && snapshot
                .entries
                .iter()
                .any(|entry| entry.metadata.id == id && !entry.metadata.text_available)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sanitize(&mut snapshot.entries);
        Ok(snapshot)
    }

    pub(super) fn edit<R>(&self, update: impl FnOnce(&mut Snapshot) -> (bool, R)) -> io::Result<R> {
        let directory = self.open_directory()?;
        // Lock the directory inode because every successful edit replaces the file.
        directory.try_lock()?;
        let mut snapshot = Self::read(&directory)?;
        let (changed, result) = update(&mut snapshot);
        if changed {
            order_and_limit(&mut snapshot.entries);
            self.publish(&directory, &snapshot, 0)?;
        }
        Ok(result)
    }

    pub(super) fn clear(&self) -> io::Result<()> {
        let directory = self.open_directory()?;
        directory.try_lock()?;
        // An empty snapshot durably invalidates candidates started before this clear.
        self.publish(&directory, &Snapshot::cleared(), 0)
    }

    fn publish(
        &self,
        directory: &File,
        snapshot: &Snapshot,
        rename_flags: libc::c_uint,
    ) -> io::Result<()> {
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
            if unsafe {
                libc::renameatx_np(dir, name.as_ptr(), dir, FILE_NAME.as_ptr(), rename_flags)
            } != 0
            {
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

#[cfg(test)]
mod tests {
    #[test]
    fn exclusive_initialization_keeps_an_intervening_clear_marker() {
        use super::*;
        use std::fs;

        let profile = tempfile::tempdir().unwrap();
        let store = Store::for_sources(&profile.path().join("sources.json")).unwrap();
        let peer = Store::for_sources(&profile.path().join("sources.json")).unwrap();
        let directory = store.open_directory().unwrap();
        assert_eq!(
            Store::read(&directory).err().unwrap().kind(),
            io::ErrorKind::NotFound
        );
        peer.clear().unwrap();
        let path = profile.path().join(FILE_NAME.to_str().unwrap());
        let inode = fs::metadata(&path).unwrap().ino();
        let clear_id = peer.load().unwrap().clear_id;
        assert!(clear_id.is_some());
        assert_eq!(store.initialize_missing(&directory).unwrap(), clear_id);
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 1);
    }
}
