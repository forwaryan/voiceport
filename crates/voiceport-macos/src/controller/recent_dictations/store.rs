//! Private profile history. The in-memory index and the `entries` table contain
//! metadata only. Bodies are immutable and looked up by stable ID on demand.
use super::{Entry, SaveEntry, order, preview_from_text, sanitize, sensitive, sqlite::Database};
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
use unicode_segmentation::UnicodeSegmentation;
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

#[derive(Default)]
pub(super) struct Index {
    pub(super) entries: VecDeque<Entry>,
    pub(super) clear_id: Option<ClearId>,
    pub(super) legacy_pending: bool,
}

struct DirectoryLock<'a>(&'a File);

impl<'a> DirectoryLock<'a> {
    fn acquire(dir: &'a File) -> io::Result<Self> {
        dir.try_lock()?;
        Ok(Self(dir))
    }
}

impl Drop for DirectoryLock<'_> {
    fn drop(&mut self) {
        // A concurrent fork can keep the open file description alive until
        // exec, even with close-on-exec. Release the flock before closing it.
        let _ = self.0.unlock();
    }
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

    pub(super) fn has_legacy(&self) -> bool {
        !matches!(fs::symlink_metadata(self.parent.join(LEGACY)), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }

    fn legacy_bytes(&self) -> io::Result<((u64, u64), Vec<u8>)> {
        let file = self.private_file(LEGACY)?;
        let stat = file.metadata()?;
        let mut bytes = Vec::new();
        file.take(LEGACY_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LEGACY_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(((stat.dev(), stat.ino()), bytes))
    }

    fn import(&self) -> io::Result<()> {
        let dir = self.open_directory()?;
        let _lock = DirectoryLock::acquire(&dir)?;
        if !self.has_legacy() {
            return Ok(());
        }
        let source = self.legacy_bytes()?;
        let (marker, mut entries) =
            match serde_json::from_slice(&source.1).map_err(|_| io::ErrorKind::InvalidData)? {
                Legacy::Snapshot { clear_id, entries } => (clear_id, entries),
                Legacy::Array(entries) => (None, entries),
            };
        if marker
            .as_ref()
            .is_some_and(|id| Uuid::parse_str(id).is_err())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sanitize(&mut entries)?;
        let digest: String = ring::digest::digest(&ring::digest::SHA256, &source.1)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if !self.parent.join(DATABASE).try_exists()? {
            self.publish(&dir, false)?;
        }
        let marker = marker.as_deref().unwrap_or("unmarked");
        self.write_locked(&dir, |db| {
            epoch(db)?;
            // Older v2 databases without a receipt have an unknown clear history.
            // A clear removes the row permanently, including the old fingerprint.
            let mut receipt = None;
            db.query(
                c"SELECT origin, digest FROM legacy_import",
                &[],
                |origin, hash| {
                    if receipt.is_some() {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    receipt = Some((origin.to_owned(), hash.to_owned()));
                    Ok(())
                },
            )?;
            let (origin, hash) = receipt.ok_or(io::ErrorKind::InvalidData)?;
            let replay = hash == digest;
            if origin != "fresh" && (origin != marker || (marker == "unmarked" && !replay)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            for entry in entries.iter().rev() {
                merge_legacy(db, entry, replay)?;
            }
            if !replay
                && db.run(
                    c"UPDATE legacy_import SET origin=?, digest=?",
                    &[marker, &digest],
                )? != 1
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        })?;
        // v1 publishes by rename under the same lock. Never unlink a replacement
        // or a snapshot modified after we read it, even after a successful COMMIT.
        self.open_directory()?;
        if self.legacy_bytes()? != source {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_file(self.parent.join(LEGACY))?;
        dir.sync_all()
    }

    fn publish(&self, dir: &File, replace_damaged: bool) -> io::Result<()> {
        let temp = tempfile::Builder::new()
            .prefix(".history-")
            .tempfile_in(self.parent.canonicalize()?)?;
        if !has_no_extended_acl(temp.as_raw_fd())? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let db = Database::open(temp.path(), true)?;
        db.run(c"BEGIN IMMEDIATE", &[])?;
        db.run(c"CREATE TABLE state (clear_id TEXT NOT NULL)", &[])?;
        db.run(c"INSERT INTO state VALUES (?)", &[&new_id()])?;
        db.run(LEGACY_SCHEMA, &[])?;
        if !replace_damaged {
            db.run(c"INSERT INTO legacy_import VALUES ('fresh', '')", &[])?;
        }
        db.run(c"CREATE TABLE entries (id TEXT UNIQUE NOT NULL, info TEXT NOT NULL, repasted INTEGER NOT NULL)", &[])?;
        db.run(
            c"CREATE TABLE bodies (id TEXT PRIMARY KEY, body TEXT NOT NULL) WITHOUT ROWID",
            &[],
        )?;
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

    // Start a consistent read. Only SQLite's explicit hot-journal signal
    // warrants taking the profile lock and letting a writer roll it back.
    fn snapshot(&self, dir: &File) -> io::Result<(Database, ClearId)> {
        let read = |write| -> io::Result<(Database, ClearId)> {
            let db = self.database(write)?;
            db.run(c"BEGIN", &[])?;
            let id = epoch(&db)?;
            Ok((db, id))
        };
        match read(false) {
            Err(e) if e.kind() == io::ErrorKind::ReadOnlyFilesystem => {
                dir.try_lock()?;
                read(true)
            }
            result => result,
        }
    }

    /// Keep the read lock only for the index and individual body reads. A
    /// concurrent commit invalidates the entire pass, never just one row.
    pub(super) fn visit_saved(
        &self,
        mut visit: impl FnMut(&Entry, Option<&str>) -> io::Result<()>,
    ) -> io::Result<()> {
        let dir = match self.open_directory() {
            Err(e) if self.directory_id.get().is_none() && e.kind() == io::ErrorKind::NotFound => {
                return Ok(());
            }
            result => result?,
        };
        let (db, clear_id) = match self.snapshot(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !self.has_legacy() => return Ok(()),
            result => result?,
        };
        let version = data_version(&db)?;
        let mut entries = Vec::new();
        db.query(c"SELECT id, info FROM entries", &[], |id, info| {
            let entry: Entry =
                serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
            if entry.metadata.id != id || uuid::Uuid::parse_str(id).is_err() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if !sensitive(entry.metadata.failure_stage.as_deref()) {
                entries.push(entry);
            }
            Ok(())
        })?;
        db.run(c"COMMIT", &[])?;
        for entry in entries {
            let mut text = None;
            db.query(
                c"SELECT body, id FROM bodies WHERE id=?",
                &[&entry.metadata.id],
                |body, _| {
                    text = Some(body.to_owned());
                    Ok(())
                },
            )?;
            visit(&entry, text.as_deref())?;
        }
        // data_version is comparable only on the same connection. Check the
        // current path as well, since a repair can replace the database inode.
        if data_version(&db)? != version || epoch(&self.database(false)?)? != clear_id {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    pub(super) fn load(&self) -> io::Result<Index> {
        let Some(directory) = self.index_directory()? else {
            return Ok(Index::default());
        };
        let migration = if self.has_legacy() {
            self.import()
        } else {
            Ok(())
        };
        let mut index = self.read_index(&directory)?;
        if index.clear_id.is_none() {
            migration?;
        } else {
            index.legacy_pending = migration.is_err();
        }
        Ok(index)
    }

    fn index_directory(&self) -> io::Result<Option<File>> {
        match self.open_directory() {
            Err(e) if self.directory_id.get().is_none() && e.kind() == io::ErrorKind::NotFound => {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    // Opening a picker must not trigger legacy migration or write the profile.
    pub(super) fn picker_index(&self) -> io::Result<Index> {
        match self.index_directory()? {
            Some(directory) => self.read_index(&directory),
            None => Ok(Index::default()),
        }
    }

    fn read_index(&self, directory: &File) -> io::Result<Index> {
        let (db, id) = match self.snapshot(directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Index::default());
            }
            other => other?,
        };
        let mut entries = VecDeque::new();
        db.query(
            c"SELECT info, repasted FROM entries ORDER BY rowid DESC",
            &[],
            |info, repasted| {
                let mut entry: Entry =
                    serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
                // Ordinary restore can recover a readable body despite an old
                // negative declaration. Never rewrite the stored declaration.
                entry.text = None;
                if !entry.metadata.text_available {
                    db.query(
                        c"SELECT id, 1 FROM bodies WHERE id=?",
                        &[&entry.metadata.id],
                        |_, _| {
                            entry.metadata.text_available = true;
                            Ok(())
                        },
                    )?;
                }
                entry.repasted = repasted == "1";
                entry.clear_id = Some(id.clone());
                entries.push_back(entry);
                Ok(())
            },
        )?;
        order(&mut entries);
        Ok(Index {
            entries,
            clear_id: Some(id),
            legacy_pending: false,
        })
    }

    // The controller reloads the index first when a v1 file has appeared.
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
        match self.snapshot(&directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !self.has_legacy() => {
                self.publish(&directory, false)?;
                self.snapshot(&directory).map(|(_, id)| id)
            }
            result => result.map(|(_, id)| id),
        }
    }

    // Automatic exit needs the original declaration and the actual body from
    // one committed snapshot. Do not import, repair or consult the UI index.
    pub(super) fn matches_for_update(&self, entry: &Entry, text: &str) -> io::Result<bool> {
        let db = self.database(false)?;
        db.run(c"BEGIN", &[])?;
        if entry.clear_id.as_ref() != Some(&epoch(&db)?) {
            return Ok(false);
        }
        let mut matches = None;
        db.query(
            c"SELECT info, body FROM entries JOIN bodies USING(id) WHERE entries.id=?",
            &[&entry.metadata.id],
            |info, body| {
                if matches.is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let saved: Entry =
                    serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
                matches = Some(
                    saved.metadata.text_available
                        && saved.metadata == entry.metadata
                        && body == text,
                );
                Ok(())
            },
        )?;
        self.open_directory()?;
        db.run(c"COMMIT", &[])?;
        Ok(matches == Some(true))
    }

    pub(super) fn has_saved_body(&self, id: &str, clear_id: &ClearId) -> io::Result<bool> {
        let mut present = false;
        // Check the epoch and indexed row in one snapshot without selecting the body.
        self.database(false)?.query(
            c"SELECT entries.id, 1 FROM entries JOIN bodies USING(id)
              WHERE entries.id=? AND (SELECT clear_id FROM state)=?",
            &[id, clear_id],
            |_, _| {
                present = true;
                Ok(())
            },
        )?;
        Ok(present)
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

    pub(super) fn contains(&self, id: &str) -> io::Result<bool> {
        let mut present = false;
        self.database(false)?
            .query(c"SELECT id, 1 FROM entries WHERE id=?", &[id], |_, _| {
                present = true;
                Ok(())
            })?;
        Ok(present)
    }

    pub(super) fn text_chunk(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> io::Result<Option<(String, usize)>> {
        self.database(false)?.text_chunk(id, offset, limit)
    }

    pub(super) fn preview_reader(
        &self,
    ) -> io::Result<impl Fn(&Entry, usize) -> io::Result<Option<String>>> {
        let dir = self.open_directory()?;
        let (db, epoch) = self.snapshot(&dir)?;
        Ok(move |entry: &Entry, limit| {
            if entry.clear_id.as_ref() != Some(&epoch) {
                return Ok(None);
            }
            checked_preview(&db, &entry.metadata.id, limit)
        })
    }

    pub(super) fn previews(&self, ids: &[&str], limit: usize) -> Vec<Option<String>> {
        let Ok(db) = self.database(false) else {
            return vec![None; ids.len()];
        };
        ids.iter()
            .map(|id| preview_from_store(&db, id, limit))
            .collect()
    }

    pub(super) fn scan(&self, row: impl FnMut(&str, &str) -> io::Result<()>) -> io::Result<()> {
        self.database(false)?
            .query(c"SELECT id, body FROM bodies", &[], row)
    }

    pub(super) fn write<T>(
        &self,
        action: impl FnOnce(&Database) -> io::Result<T>,
    ) -> io::Result<T> {
        let dir = self.open_directory()?;
        let _lock = DirectoryLock::acquire(&dir)?;
        self.write_locked(&dir, action)
    }

    fn write_locked<T>(
        &self,
        _directory: &File,
        action: impl FnOnce(&Database) -> io::Result<T>,
    ) -> io::Result<T> {
        let db = self.database(true)?;
        db.run(c"BEGIN IMMEDIATE", &[])?;
        self.finish_write(db, action)
    }

    fn finish_write<T>(
        &self,
        db: Database,
        action: impl FnOnce(&Database) -> io::Result<T>,
    ) -> io::Result<T> {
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

    #[cfg(test)]
    pub(super) fn clear(&self) -> io::Result<usize> {
        self.clear_with_visible(None).map(|(removed, _)| removed)
    }

    pub(super) fn clear_with_visible(&self, visible: Option<&str>) -> io::Result<(usize, bool)> {
        let dir = self.open_directory()?;
        let _lock = DirectoryLock::acquire(&dir)?;
        let legacy = if self.has_legacy() {
            Some(self.private_file(LEGACY)?)
        } else {
            None
        };
        match self.database(true).and_then(|db| epoch(&db)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.publish(&dir, false)?,
            // Only explicit clear may replace an unreadable database.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                // A stale journal must never be replayed over the replacement.
                for suffix in ["-journal", "-wal", "-shm"] {
                    match fs::remove_file(self.parent.join(format!("{DATABASE}{suffix}"))) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        other => other?,
                    }
                }
                self.publish(&dir, true)?
            }
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let db = self.database(true)?;
        db.begin_clear()?;
        let result = self.finish_write(db, |db| {
            db.run(LEGACY_SCHEMA, &[])?;
            db.run(c"DELETE FROM legacy_import", &[])?;
            db.run(c"UPDATE state SET clear_id=?", &[&new_id()])?;
            // Observe the last reservation under the same lock as deletion.
            // Missing or unreadable evidence cannot prove a safe second write.
            let protected = visible.is_some_and(|id| {
                stored_entry(db, id).map_or(true, |entry| entry.write_risk().is_some())
            });
            db.run(c"DELETE FROM bodies", &[])?;
            Ok((db.run(c"DELETE FROM entries", &[])?, protected))
        })?;
        // The committed clear fence also covers interruption before v1 removal.
        if let Some(file) = legacy {
            let old = file.metadata()?;
            let current = self.private_file(LEGACY)?.metadata()?;
            if (old.dev(), old.ino()) != (current.dev(), current.ino()) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            fs::remove_file(self.parent.join(LEGACY))?;
            dir.sync_all()?;
        }
        Ok(result)
    }

    pub(super) fn write_risk(&self, id: &str) -> io::Result<Option<super::WriteRisk>> {
        Ok(stored_entry(&self.database(false)?, id)?.write_risk())
    }

    pub(super) fn repaste(&self, id: &str, reserve: bool) -> io::Result<bool> {
        self.write(|db| {
            let entry = stored_entry(db, id)?;
            if reserve && entry.write_risk().is_some() {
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

fn stored_entry(db: &Database, id: &str) -> io::Result<Entry> {
    let mut result = None;
    db.query(
        c"SELECT info, repasted FROM entries WHERE id=?",
        &[id],
        |info, repasted| {
            let mut entry: Entry =
                serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
            entry.repasted = repasted != "0";
            result = Some(entry);
            Ok(())
        },
    )?;
    result.ok_or_else(|| io::ErrorKind::NotFound.into())
}

const LEGACY_SCHEMA: &std::ffi::CStr =
    c"CREATE TABLE IF NOT EXISTS legacy_import (origin TEXT NOT NULL, digest TEXT NOT NULL)";

fn merge_legacy(db: &Database, entry: &Entry, replay: bool) -> io::Result<()> {
    let id = &entry.metadata.id;
    let mut present = false;
    db.query(
        c"SELECT info, repasted FROM entries WHERE id=?",
        &[id],
        |info, _| {
            let stored: Entry =
                serde_json::from_str(info).map_err(|_| io::ErrorKind::InvalidData)?;
            if stored.metadata != entry.metadata
                || stored.completion_order != entry.completion_order
                || stored.possible_duplicate != entry.possible_duplicate
                || stored.prior_write != entry.prior_write
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            present = true;
            Ok(())
        },
    )?;
    let mut has_body = false;
    db.query(
        c"SELECT body, id FROM bodies WHERE id=?",
        &[id],
        |text, _| {
            if !present || entry.text.as_deref() != Some(text) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            has_body = true;
            Ok(())
        },
    )?;
    if !present {
        // An already imported row might since have been withdrawn as sensitive.
        if replay {
            return Err(io::ErrorKind::InvalidData.into());
        }
        return save(db, entry, SaveEntry::Insert);
    }
    if has_body != entry.text.is_some() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if entry.repasted {
        db.run(
            c"UPDATE entries SET repasted=1 WHERE id=? AND repasted=0",
            &[id],
        )?;
    }
    Ok(())
}

const PREVIEW_READ_BYTES: usize = 4 * 1024;

fn preview_from_store(db: &Database, id: &str, limit: usize) -> Option<String> {
    checked_preview(db, id, limit).ok().flatten()
}

fn checked_preview(db: &Database, id: &str, limit: usize) -> io::Result<Option<String>> {
    let Some((part, total)) = db.text_chunk(id, 0, PREVIEW_READ_BYTES)? else {
        return Ok(None);
    };
    let complete = part.len() >= total;
    let text = if complete {
        part.as_str()
    } else {
        // A bounded read can end inside a grapheme cluster; drop its last
        // cluster so a partial cluster is never shown.
        let end = part
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index);
        &part[..end]
    };
    Ok(preview_from_text(text, limit, complete))
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn data_version(db: &Database) -> io::Result<String> {
    let mut version = None;
    db.query(
        c"SELECT data_version, 1 FROM pragma_data_version",
        &[],
        |value, _| {
            version = Some(value.to_owned());
            Ok(())
        },
    )?;
    version.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn epoch(db: &Database) -> io::Result<ClearId> {
    // SQLite recognizes a zero-byte file as a database. Classify a missing
    // history schema explicitly, without treating arbitrary SQL/I/O failures
    // as permission to replace a database on clear.
    let tables = c"SELECT count(*), 1 FROM sqlite_master
                   WHERE type='table' AND name IN ('state','entries','bodies')";
    db.query(tables, &[], |count, _| {
        if count != "3" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })?;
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
