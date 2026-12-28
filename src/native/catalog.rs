//! Read-only system SQLite access for the offline probe.
use super::Result;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
    ptr,
};

type Handle = *mut c_void;
#[cfg_attr(windows, link(name = "winsqlite3", kind = "raw-dylib"))]
#[cfg_attr(not(windows), link(name = "sqlite3"))]
unsafe extern "C" {
    fn sqlite3_threadsafe() -> c_int;
    fn sqlite3_open_v2(
        path: *const c_char,
        out: *mut Handle,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: Handle) -> c_int;
    fn sqlite3_prepare_v2(
        db: Handle,
        sql: *const c_char,
        len: c_int,
        out: *mut Handle,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_int64(stmt: Handle, n: c_int, value: i64) -> c_int;
    fn sqlite3_bind_text(
        stmt: Handle,
        n: c_int,
        value: *const c_char,
        len: c_int,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_step(stmt: Handle) -> c_int;
    fn sqlite3_column_text(stmt: Handle, n: c_int) -> *const c_char;
    fn sqlite3_column_double(stmt: Handle, n: c_int) -> f64;
    fn sqlite3_finalize(stmt: Handle) -> c_int;
}
pub(super) struct Catalog(Handle);
// SAFETY: read() opens only serialized, thread-capable SQLite connections.
// Statements never escape a query. Ownership may move, but the handle is not Sync.
unsafe impl Send for Catalog {}
struct Statement(Handle);
impl Drop for Catalog {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.0);
        }
    }
}
impl Drop for Statement {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}
impl Catalog {
    pub fn open(path: &Path, signature: &str) -> Result<Self> {
        let catalog = Self::read(path)?;
        let (value, _) =
            catalog.query(c"SELECT value,0 FROM meta WHERE key='fingerprint'", None)?;
        if value != signature {
            return Err("database fingerprint mismatch".into());
        }
        Ok(catalog)
    }
    pub fn read(path: &Path) -> Result<Self> {
        let name = CString::new(path.to_str().ok_or("invalid SQLite path")?)?;
        let mut db = ptr::null_mut();
        if unsafe { sqlite3_threadsafe() } == 0 {
            return Err("SQLite lacks thread support".into());
        }
        // SQLITE_OPEN_READONLY | SQLITE_OPEN_FULLMUTEX.
        let status = unsafe { sqlite3_open_v2(name.as_ptr(), &mut db, 1 | 0x10000, ptr::null()) };
        let catalog = Self(db);
        if status != 0 {
            return Err(format!("cannot open {}", path.display()).into());
        }
        Ok(catalog)
    }
    pub fn revision(&self, id: &str) -> Result<String> {
        let (key, _) = self.query(c"SELECT value,0 FROM meta WHERE key='resource_id'", None)?;
        let (revision, _) =
            self.query(c"SELECT value,0 FROM meta WHERE key='audio_revision'", None)?;
        if key != id || revision.is_empty() {
            return Err("resource identity mismatch".into());
        }
        Ok(revision)
    }
    pub fn cues(&self, id: &str) -> Result<Vec<super::Cue>> {
        let name = CString::new(id)?;
        let mut raw = ptr::null_mut();
        let sql=c"SELECT a,b,coalesce(src,''),coalesce(zh,''),coalesce(speaker,'') FROM subtitle_cue WHERE audio_id=? ORDER BY a,b";
        let mut cues = Vec::new();
        // The bound name outlives the statement. Copy each SQLite string before stepping.
        unsafe {
            if sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut raw, ptr::null_mut()) != 0 {
                return Err("invalid subtitle schema".into());
            }
            let stmt = Statement(raw);
            if sqlite3_bind_text(stmt.0, 1, name.as_ptr(), -1, None) != 0 {
                return Err("subtitle binding failed".into());
            }
            loop {
                match sqlite3_step(stmt.0) {
                    101 => break,
                    100 => {}
                    _ => return Err("subtitle read failed".into()),
                }
                let text = |i| -> Result<String> {
                    let p = sqlite3_column_text(stmt.0, i);
                    if p.is_null() {
                        return Err("invalid subtitle text".into());
                    }
                    Ok(CStr::from_ptr(p).to_str()?.to_owned())
                };
                let cue = super::Cue {
                    start: sqlite3_column_double(stmt.0, 0),
                    end: sqlite3_column_double(stmt.0, 1),
                    source: text(2)?,
                    translation: text(3)?,
                    speaker: text(4)?,
                };
                if cue.start < cue.end && cue.start.is_finite() && cue.end.is_finite() {
                    cues.push(cue)
                }
            }
        }
        Ok(cues)
    }
    pub(super) fn query(&self, sql: &CStr, id: Option<i64>) -> Result<(String, f64)> {
        let mut raw = ptr::null_mut();
        // Fixed statements, bound numeric IDs. Copy the SQLite string before
        // advancing or finalizing its owning statement.
        unsafe {
            if sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut raw, ptr::null_mut()) != 0 {
                return Err("invalid resource database schema".into());
            }
            let stmt = Statement(raw);
            if let Some(id) = id {
                if sqlite3_bind_int64(stmt.0, 1, id) != 0 {
                    return Err("track binding failed".into());
                }
            }
            if sqlite3_step(stmt.0) != 100 {
                return Err(format!("missing catalog record {id:?}").into());
            }
            let text = sqlite3_column_text(stmt.0, 0);
            if text.is_null() {
                return Err("null catalog ID".into());
            }
            let id = CStr::from_ptr(text).to_str()?.to_owned();
            Ok((id, sqlite3_column_double(stmt.0, 1)))
        }
    }
    pub fn track(&self, n: i64, police: bool) -> Result<(String, f64)> {
        let sql = if police {
            c"SELECT r.canonical_source_id,t.duration FROM tracks t JOIN reference_sources r ON r.n=t.n WHERE t.n=?"
        } else {
            c"SELECT id,duration FROM tracks WHERE n=?"
        };
        self.query(sql, Some(n))
    }
}
