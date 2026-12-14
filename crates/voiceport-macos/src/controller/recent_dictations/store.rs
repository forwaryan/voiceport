//! Private profile history. The in-memory index and the `entries` table contain
//! metadata only. Bodies are immutable and looked up by stable ID on demand.
use super::{Entry, SaveEntry, order, sanitize, sqlite::Database};
use crate::file_acl::has_no_extended_acl;
use serde::Deserialize;
use std::{
    cell::Cell,
    collections::VecDeque,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

const LEGACY: &str = "recent-dictations-v1.json";
const DATABASE: &str = "recent-dictations-v2.sqlite3";
// This is the old writer's maximum *snapshot* size. Never applied to new text.
const LEGACY_BYTES: u64 = 1024 * 1024;
pub(super) type ClearId = String;

#[derive(Deserialize)]
#[serde(untagged)]
enum Legacy {
    Snapshot {
        #[serde(rename = "clearId", deserialize_with = "Deserialize::deserialize")]
        clear_id: Option<String>,
        entries: VecDeque<Entry>,
    },
    Array(VecDeque<Entry>),
}

#[derive(Clone)]
pub(super) struct Store {
    parent: PathBuf,
    directory_id: Cell<Option<(u64, u64)>>,
}

impl Store {
    pub(super) fn for_sources(sources: &Path) -> io::Result<Self> {
        if !sources.is_absolute()
            || sources
                .file_name()
                .is_none_or(|name| name == LEGACY || name == DATABASE)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            parent: sources.parent().unwrap().into(),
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

    fn private_file(&self, name: &str) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.parent.join(name))?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
            || !has_no_extended_acl(file.as_raw_fd())?
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    fn database(&self, write: bool) -> io::Result<Database> {
        self.open_directory()?;
        let parent = self.parent.canonicalize()?;
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let path = parent.join(format!("{DATABASE}{suffix}"));
            let metadata = match fs::symlink_metadata(&path) {
                Err(e) if !suffix.is_empty() && e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            if !metadata.is_file()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o077 != 0
                || metadata.nlink() != 1
                || !crate::file_acl::has_no_extended_acl_at(&path)?
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Database::open(&parent.join(DATABASE), write)
    }

    fn import(&self, dir: &File) -> io::Result<()> {
        if !self.parent.join(LEGACY).try_exists()? {
            return Ok(());
        }
        dir.try_lock()?;
        let file = match self.private_file(LEGACY) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        match self.database(false) {
            Ok(db) => {
                epoch(&db)?;
            } // Published before a crash. Never import twice.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut bytes = Vec::new();
                file.take(LEGACY_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > LEGACY_BYTES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let (id, mut entries) =
                    match serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)? {
                        Legacy::Snapshot { clear_id, entries } => (clear_id, entries),
                        Legacy::Array(entries) => (None, entries),
                    };
                if id.as_ref().is_some_and(|id| Uuid::parse_str(id).is_err()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                sanitize(&mut entries);
                self.initialize(dir, id, &entries)?;
            }
            Err(e) => return Err(e),
        }
        // The fully committed database is authoritative before removing v1.
        fs::remove_file(self.parent.join(LEGACY))?;
        dir.sync_all()
    }

    fn initialize(
        &self,
        dir: &File,
        id: Option<String>,
        entries: &VecDeque<Entry>,
    ) -> io::Result<()> {
        self.publish(dir, id, entries, false)
    }

    fn publish(
        &self,
        dir: &File,
        id: Option<String>,
        entries: &VecDeque<Entry>,
        replace_damaged: bool,
    ) -> io::Result<()> {
        let temp = tempfile::Builder::new()
            .prefix(".history-")
            .tempfile_in(self.parent.canonicalize()?)?;
        if !has_no_extended_acl(temp.as_raw_fd())? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let db = Database::open(temp.path(), true)?;
        db.run(c"BEGIN IMMEDIATE", &[])?;
        db.run(c"CREATE TABLE state (clear_id TEXT NOT NULL)", &[])?;
        db.run(
            c"INSERT INTO state VALUES (?)",
            &[&id.unwrap_or_else(new_id)],
        )?;
        db.run(c"CREATE TABLE entries (id TEXT UNIQUE NOT NULL, info TEXT NOT NULL, repasted INTEGER NOT NULL)", &[])?;
        db.run(
            c"CREATE TABLE bodies (id TEXT PRIMARY KEY, body TEXT NOT NULL) WITHOUT ROWID",
            &[],
        )?;
        for entry in entries.iter().rev() {
            save(&db, entry, SaveEntry::Insert)?;
        }
        db.run(c"COMMIT", &[])?;
        drop(db);
        temp.as_file().sync_all()?;
        self.open_directory()?;
        // A peer can initialize or clear while the very first dictation starts.
        // Publish without replacement, even if the directory lock is busy.
        if replace_damaged {
            temp.persist(self.parent.join(DATABASE))
                .map_err(|e| e.error)?;
            return dir.sync_all();
        }
        match temp.persist_noclobber(self.parent.join(DATABASE)) {
            Ok(_) => dir.sync_all(),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.error),
        }
    }

    pub(super) fn load(&self) -> io::Result<VecDeque<Entry>> {
        let directory = match self.open_directory() {
            Err(e) if self.directory_id.get().is_none() && e.kind() == io::ErrorKind::NotFound => {
                return Ok(VecDeque::new());
            }
            result => result?,
        };
        self.import(&directory)?;
        let db = match self.database(false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VecDeque::new()),
            other => other?,
        };
        let mut entries = VecDeque::new();
        db.run(c"BEGIN", &[])?;
        let id = epoch(&db)?;
        db.query(
            c"SELECT info, repasted FROM entries ORDER BY rowid DESC",
            &[],
            |info, repasted| {
                let mut entry: Entry =
                    serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
                entry.repasted = repasted == "1";
                entry.clear_id = Some(id.clone());
                entries.push_back(entry);
                Ok(())
            },
        )?;
        order(&mut entries);
        Ok(entries)
    }

    pub(super) fn begin_dictation(&self) -> io::Result<ClearId> {
        let directory = match self.open_directory() {
            Err(e) if self.directory_id.get().is_none() && e.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.parent)?;
                self.open_directory()?
            }
            result => result?,
        };
        self.import(&directory)?;
        let db = match self.database(false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.initialize(&directory, None, &VecDeque::new())?;
                self.database(false)?
            }
            result => result?,
        };
        epoch(&db)
    }

    pub(super) fn text(&self, id: &str) -> io::Result<String> {
        let mut text = None;
        self.database(false)?.query(
            c"SELECT body, id FROM bodies WHERE id=?",
            &[id],
            |body, _| {
                text = Some(body.to_owned());
                Ok(())
            },
        )?;
        text.ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    pub(super) fn text_chunk(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> io::Result<(String, usize)> {
        self.database(false)?.text_chunk(id, offset, limit)
    }

    pub(super) fn scan(&self, row: impl FnMut(&str, &str) -> io::Result<()>) -> io::Result<()> {
        self.database(false)?
            .query(c"SELECT id, body FROM bodies", &[], row)
    }

    fn write<T>(&self, action: impl FnOnce(&Database) -> io::Result<T>) -> io::Result<T> {
        let dir = self.open_directory()?;
        dir.try_lock()?;
        self.write_locked(&dir, action)
    }

    fn write_locked<T>(
        &self,
        _directory: &File,
        action: impl FnOnce(&Database) -> io::Result<T>,
    ) -> io::Result<T> {
        let db = self.database(true)?;
        db.run(c"BEGIN IMMEDIATE", &[])?;
        let value = action(&db)?;
        self.open_directory()?;
        db.run(c"COMMIT", &[])?;
        Ok(value)
    }

    pub(super) fn flush<'a>(
        &self,
        pending: impl Iterator<Item = &'a Entry>,
        removed: &[String],
    ) -> io::Result<ClearId> {
        self.write(|db| {
            let current = epoch(db)?;
            for id in removed {
                db.run(c"DELETE FROM entries WHERE id=?", &[id])?;
                db.run(c"DELETE FROM bodies WHERE id=?", &[id])?;
            }
            for entry in pending {
                if let Some(update) = entry.pending_save
                    && entry.clear_id.as_ref() == Some(&current)
                {
                    save(db, entry, update)?;
                }
            }
            Ok(current)
        })
    }

    pub(super) fn clear(&self) -> io::Result<usize> {
        let dir = self.open_directory()?;
        dir.try_lock()?;
        match self.database(false).and_then(|db| epoch(&db)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.initialize(&dir, None, &VecDeque::new())?
            }
            // Only explicit clear may replace an unreadable database.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                self.publish(&dir, None, &VecDeque::new(), true)?
            }
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        self.write_locked(&dir, |db| {
            if self.parent.join(LEGACY).try_exists()? {
                self.private_file(LEGACY)?;
                fs::remove_file(self.parent.join(LEGACY))?;
                dir.sync_all()?;
            }
            db.run(c"UPDATE state SET clear_id=?", &[&new_id()])?;
            db.run(c"DELETE FROM bodies", &[])?;
            db.run(c"DELETE FROM entries", &[])
        })
    }

    pub(super) fn repaste(&self, id: &str, reserve: bool) -> io::Result<bool> {
        self.write(|db| {
            let mut allowed = None;
            db.query(
                c"SELECT info, repasted FROM entries WHERE id=?",
                &[id],
                |info, repasted| {
                    let entry: Entry =
                        serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
                    allowed = Some(!reserve || (repasted == "0" && !entry.possible_duplicate));
                    Ok(())
                },
            )?;
            if !allowed.ok_or(io::ErrorKind::NotFound)? {
                return Ok(false);
            }
            db.run(
                c"UPDATE entries SET repasted=? WHERE id=?",
                &[if reserve { "1" } else { "0" }, id],
            )?;
            Ok(true)
        })
    }
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn epoch(db: &Database) -> io::Result<ClearId> {
    let mut result = None;
    db.query(c"SELECT clear_id, 1 FROM state", &[], |id, _| {
        if result.is_some() || Uuid::parse_str(id).is_err() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        result = Some(id.to_owned());
        Ok(())
    })?;
    result.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn save(db: &Database, entry: &Entry, update: SaveEntry) -> io::Result<()> {
    let id = &entry.metadata.id;
    let info = serde_json::to_string(entry)?;
    // Receipt changes must not rewrite text, resurrect a deleted record, or
    // reset a reservation made in another process.
    if update == SaveEntry::Insert {
        db.run(c"INSERT INTO entries VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET info=excluded.info", &[id, &info, if entry.repasted {"1"} else {"0"}])?;
        if let Some(text) = &entry.text {
            db.run(
                c"INSERT INTO bodies VALUES (?, ?) ON CONFLICT(id) DO NOTHING",
                &[id, text],
            )?;
        }
    } else {
        db.run(c"UPDATE entries SET info=? WHERE id=?", &[&info, id])?;
    }
    Ok(())
}
