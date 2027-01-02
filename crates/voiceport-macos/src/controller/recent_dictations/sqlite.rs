//! Narrow interface to macOS libsqlite3. SQL is always static. Values are bound
//! with explicit lengths, including embedded NULs. Never log SQLite diagnostics.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
};

type Handle = *mut c_void;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        path: *const c_char,
        db: *mut Handle,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: Handle) -> c_int;
    fn sqlite3_prepare_v2(
        db: Handle,
        sql: *const c_char,
        len: c_int,
        stmt: *mut Handle,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_text(
        stmt: Handle,
        index: c_int,
        value: *const c_char,
        len: c_int,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_step(stmt: Handle) -> c_int;
    fn sqlite3_column_text(stmt: Handle, column: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: Handle, column: c_int) -> c_int;
    fn sqlite3_finalize(stmt: Handle) -> c_int;
    fn sqlite3_changes(db: Handle) -> c_int;
    fn sqlite3_extended_errcode(db: Handle) -> c_int;
    fn sqlite3_system_errno(db: Handle) -> c_int;
    fn sqlite3_busy_timeout(db: Handle, ms: c_int) -> c_int;
    #[cfg(test)]
    fn sqlite3_db_cacheflush(db: Handle) -> c_int;
}

fn check(code: c_int) -> io::Result<()> {
    match code {
        0 => Ok(()),
        5 | 6 => Err(io::ErrorKind::WouldBlock.into()), // BUSY, LOCKED
        11 | 26 => Err(io::ErrorKind::InvalidData.into()), // CORRUPT, NOTADB
        _ => Err(io::Error::other("local history storage unavailable")),
    }
}

pub(super) struct Database(Handle);
struct Statement(Handle);

impl Drop for Database {
    fn drop(&mut self) {
        // Closing rolls back any transaction that did not reach COMMIT.
        unsafe { sqlite3_close(self.0) };
    }
}
impl Drop for Statement {
    fn drop(&mut self) {
        unsafe { sqlite3_finalize(self.0) };
    }
}

impl Database {
    pub(super) fn open(path: &Path, write: bool) -> io::Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // READONLY / READWRITE, NOFOLLOW. Creation and permissions are handled
        // by Store. An absent database must never be recreated by a receipt.
        let flags = (if write { 2 } else { 1 }) | 0x0100_0000;
        let mut db = Self(ptr::null_mut());
        check(unsafe { sqlite3_open_v2(path.as_ptr(), &mut db.0, flags, ptr::null()) })?;
        db.run(c"PRAGMA trusted_schema=OFF", &[])?;
        db.run(c"PRAGMA temp_store=MEMORY", &[])?;
        if write {
            db.run(c"PRAGMA secure_delete=ON", &[])?;
        }
        Ok(db)
    }

    #[cfg(test)]
    pub(super) fn flush_dirty_pages(&self) -> io::Result<()> {
        // Write unused dirty pages without committing the open transaction.
        check(unsafe { sqlite3_db_cacheflush(self.0) })
    }

    fn check(&self, code: c_int) -> io::Result<()> {
        // SQLITE_READONLY_ROLLBACK (8 | 3 << 8). Read the extended code
        // before finalizing the statement can replace it.
        if code == 8 && unsafe { sqlite3_extended_errcode(self.0) } == 776 {
            return Err(io::ErrorKind::ReadOnlyFilesystem.into());
        }
        check(code)
    }

    pub(super) fn begin_clear(&self) -> io::Result<()> {
        use std::time::{Duration, Instant};

        let deadline = Instant::now() + Duration::from_millis(25);
        loop {
            let stmt = self.prepare(c"BEGIN IMMEDIATE")?;
            let code = unsafe { sqlite3_step(stmt.0) };
            if code == 101 {
                break;
            }
            // macOS SQLite can use the first reader's read-only descriptor for
            // the write lock. Retry only this failure, before any deletion.
            let reader_lock = code == 10
                && unsafe { sqlite3_extended_errcode(self.0) } == 3850 // SQLITE_IOERR_LOCK
                && unsafe { sqlite3_system_errno(self.0) } == libc::EBADF;
            if !reader_lock || Instant::now() >= deadline {
                return self.check(code);
            }
            drop(stmt);
            std::thread::sleep(Duration::from_millis(1));
        }
        // Keep the original wait budget for a reader still active at COMMIT.
        let remaining = deadline.saturating_duration_since(Instant::now());
        check(unsafe { sqlite3_busy_timeout(self.0, remaining.as_millis() as c_int) })
    }

    pub(super) fn run(&self, sql: &CStr, values: &[&str]) -> io::Result<usize> {
        self.execute(sql, values, |_| Ok(()))?;
        Ok(unsafe { sqlite3_changes(self.0) } as usize)
    }

    /// Queries return at most two non-null UTF-8 columns. The callback can
    /// only borrow a row until the next step. No raw handles escape.
    pub(super) fn query(
        &self,
        sql: &CStr,
        values: &[&str],
        mut row: impl FnMut(&str, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        self.execute(sql, values, |stmt| row(stmt.column(0)?, stmt.column(1)?))
    }

    pub(super) fn text_chunk(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> io::Result<Option<(String, usize)>> {
        // SQLite substr on BLOB counts bytes. Trim only an incomplete final
        // scalar. Interior invalid UTF-8 or a non-boundary offset is an error.
        let mut result = None;
        self.execute(c"SELECT substr(CAST(body AS BLOB),?+1,?),length(CAST(body AS BLOB)) FROM entries LEFT JOIN bodies USING(id) WHERE entries.id=?",
            &[&offset.to_string(), &limit.to_string(), id], |stmt| {
                let bytes = stmt.bytes(0)?;
                let total = stmt.column(1)?.parse::<usize>().map_err(|_| io::ErrorKind::InvalidData)?;
                let part = match std::str::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(e) if e.error_len().is_none() && offset.saturating_add(bytes.len()) < total => {
                        std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| io::ErrorKind::InvalidData)?
                    }
                    Err(_) => return Err(io::ErrorKind::InvalidInput.into()),
                };
                result = Some((part.to_owned(), total));
                Ok(())
            })?;
        Ok(result)
    }

    fn prepare(&self, sql: &CStr) -> io::Result<Statement> {
        let mut stmt = Statement(ptr::null_mut());
        self.check(unsafe {
            sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt.0, ptr::null_mut())
        })?;
        Ok(stmt)
    }

    fn execute(
        &self,
        sql: &CStr,
        values: &[&str],
        mut row: impl FnMut(&Statement) -> io::Result<()>,
    ) -> io::Result<()> {
        let stmt = self.prepare(sql)?;
        for (index, value) in values.iter().enumerate() {
            let len = value
                .len()
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidInput)?;
            // SQLITE_STATIC is safe here: values outlive the local statement,
            // including early returns and unwinding.
            check(unsafe {
                sqlite3_bind_text(
                    stmt.0,
                    (index + 1) as c_int,
                    value.as_ptr().cast(),
                    len,
                    None,
                )
            })?;
        }
        loop {
            match unsafe { sqlite3_step(stmt.0) } {
                100 => row(&stmt)?,   // ROW
                101 => return Ok(()), // DONE
                code => return self.check(code),
            }
        }
    }
}

impl Statement {
    fn column(&self, index: c_int) -> io::Result<&str> {
        std::str::from_utf8(self.bytes(index)?).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn bytes(&self, index: c_int) -> io::Result<&[u8]> {
        let text = unsafe { sqlite3_column_text(self.0, index) };
        if text.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let len = unsafe { sqlite3_column_bytes(self.0, index) };
        let bytes = unsafe { std::slice::from_raw_parts(text, len as usize) };
        Ok(bytes)
    }
}
