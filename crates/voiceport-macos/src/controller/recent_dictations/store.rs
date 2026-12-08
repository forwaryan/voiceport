//! A private, bounded snapshot in the same profile as the source configuration.
use super::Entry;
use crate::file_acl::has_no_extended_acl;
use std::{
    collections::VecDeque,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const FILE_NAME: &str = "recent-dictations-v1.json";
// Account for JSON escaping and metadata in addition to the retained text budget.
const MAX_FILE_BYTES: usize = 1024 * 1024;

pub(super) struct Store(PathBuf);

impl Store {
    pub(super) fn for_sources(sources: &Path) -> io::Result<Self> {
        let path = sources.with_file_name(FILE_NAME);
        if !path.is_absolute() || path == sources {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(path))
    }

    fn parent(&self) -> &Path {
        self.0.parent().expect("absolute history file path")
    }

    fn open_directory(&self) -> io::Result<File> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(self.parent())?;
        let metadata = directory.metadata()?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(directory)
    }

    pub(super) fn load(&self) -> io::Result<VecDeque<Entry>> {
        let file = match self.open_file() {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(VecDeque::new()),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
            || metadata.len() > MAX_FILE_BYTES as u64
            || !has_no_extended_acl(file.as_raw_fd())?
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn open_file(&self) -> io::Result<File> {
        self.open_directory()?;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&self.0)
    }

    pub(super) fn save(&self, entries: &VecDeque<Entry>) -> io::Result<()> {
        let settled: Vec<_> = entries
            .iter()
            .filter(|entry| !entry.awaiting_delivery)
            .collect();
        if settled.is_empty() {
            return self.clear();
        }
        let bytes = serde_json::to_vec(&settled)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.parent())?;
        let directory = self.open_directory()?;
        let mut temporary = tempfile::NamedTempFile::new_in(self.parent())?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        if !has_no_extended_acl(temporary.as_file().as_raw_fd())? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.0)?;
        directory.sync_all()
    }

    pub(super) fn clear(&self) -> io::Result<()> {
        let directory = match self.open_directory() {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        match fs::remove_file(&self.0) {
            Ok(()) => directory.sync_all(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}
