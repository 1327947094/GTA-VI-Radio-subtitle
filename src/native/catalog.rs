//! Read-only system SQLite access for the offline probe.
use super::Result;
use std::{
    cell::{RefCell, RefMut},
    collections::{HashMap, VecDeque},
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
    fn sqlite3_reset(stmt: Handle) -> c_int;
    fn sqlite3_clear_bindings(stmt: Handle) -> c_int;
    fn sqlite3_finalize(stmt: Handle) -> c_int;
}
type Track = (String, f64);
const TRACK_LIMIT: usize = 64;
#[derive(Default)]
struct Tracks(VecDeque<((i64, bool), Track)>);

impl Tracks {
    fn get(&mut self, key: (i64, bool)) -> Option<Track> {
        let pos = self.0.iter().position(|t| t.0 == key)?;
        let entry = self.0.remove(pos)?;
        self.0.push_front(entry);
        Some(self.0.front()?.1.clone())
    }
    fn insert(&mut self, key: (i64, bool), value: &Track) {
        if value.0.len() <= 4096 {
            if self.0.len() == TRACK_LIMIT {
                self.0.pop_back();
            }
            self.0.push_front((key, value.clone()));
        }
    }
}

pub(super) struct Catalog {
    db: Handle,
    statements: RefCell<HashMap<&'static CStr, Statement>>,
    tracks: RefCell<Tracks>,
}

// SAFETY: the serialized connection and all its statements move together.
// The cache borrows prevent concurrent use and Catalog is not Sync.
unsafe impl Send for Catalog {}
struct Statement(Handle);
impl Drop for Catalog {
    fn drop(&mut self) {
        unsafe {
            self.statements.get_mut().clear();
            sqlite3_close(self.db);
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
// Reset even after a failed step or UTF-8 conversion. In particular, release
// read locks and clear SQLITE_STATIC bindings before their CString is dropped.
struct Query<'a>(RefMut<'a, Statement>);
impl Drop for Query<'_> {
    fn drop(&mut self) {
        unsafe {
            sqlite3_reset(self.0.0);
            sqlite3_clear_bindings(self.0.0);
        }
    }
}

impl Catalog {
    fn statement(&self, sql: &'static CStr) -> Result<Query<'_>> {
        let mut cache = self.statements.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(entry) = cache.entry(sql) {
            let mut raw = ptr::null_mut();
            if unsafe { sqlite3_prepare_v2(self.db, sql.as_ptr(), -1, &mut raw, ptr::null_mut()) }
                != 0
                || raw.is_null()
            {
                return Err("invalid resource database schema".into());
            }
            entry.insert(Statement(raw));
        }
        RefMut::filter_map(cache, |map| map.get_mut(sql))
            .map(Query)
            .map_err(|_| "statement unavailable".into())
    }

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
        let catalog = Self {
            db,
            statements: RefCell::default(),
            tracks: RefCell::default(),
        };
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
        let sql=c"SELECT a,b,coalesce(src,''),coalesce(zh,''),coalesce(speaker,'') FROM subtitle_cue WHERE audio_id=? ORDER BY a,b";
        let mut cues = Vec::new();
        let query = self.statement(sql)?;
        let stmt = query.0.0;
        unsafe {
            if sqlite3_bind_text(stmt, 1, name.as_ptr(), -1, None) != 0 {
                return Err("subtitle binding failed".into());
            }
            loop {
                match sqlite3_step(stmt) {
                    101 => break,
                    100 => {}
                    _ => return Err("subtitle read failed".into()),
                }
                let text = |i| -> Result<String> {
                    let p = sqlite3_column_text(stmt, i);
                    if p.is_null() {
                        return Err("invalid subtitle text".into());
                    }
                    Ok(CStr::from_ptr(p).to_str()?.to_owned())
                };
                let cue = super::Cue {
                    start: sqlite3_column_double(stmt, 0),
                    end: sqlite3_column_double(stmt, 1),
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
    pub(super) fn query(&self, sql: &'static CStr, id: Option<i64>) -> Result<(String, f64)> {
        let query = self.statement(sql)?;
        let stmt = query.0.0;
        unsafe {
            if let Some(id) = id
                && sqlite3_bind_int64(stmt, 1, id) != 0
            {
                return Err("track binding failed".into());
            }
            if sqlite3_step(stmt) != 100 {
                return Err(format!("missing catalog record {id:?}").into());
            }
            let text = sqlite3_column_text(stmt, 0);
            if text.is_null() {
                return Err("null catalog ID".into());
            }
            let id = CStr::from_ptr(text).to_str()?.to_owned();
            Ok((id, sqlite3_column_double(stmt, 1)))
        }
    }
    pub fn track(&self, n: i64, police: bool) -> Result<(String, f64)> {
        let key = (n, police);
        if let Some(track) = self.tracks.borrow_mut().get(key) {
            return Ok(track);
        }
        let sql = if police {
            c"SELECT r.canonical_source_id,t.duration FROM tracks t JOIN reference_sources r ON r.n=t.n WHERE t.n=?"
        } else {
            c"SELECT id,duration FROM tracks WHERE n=?"
        };
        let track = self.query(sql, Some(n))?;
        self.tracks.borrow_mut().insert(key, &track);
        Ok(track)
    }
}

#[test]
fn catalog_statement_recovers_and_rebinds_after_no_row() {
    let c = Catalog::read(Path::new(":memory:")).unwrap();
    let sql = c"SELECT CAST(?1 AS TEXT), 2.5 WHERE ?1>0";
    assert_eq!(c.query(sql, Some(9)).unwrap(), ("9".into(), 2.5));
    assert!(c.query(sql, Some(-1)).is_err());
    assert_eq!(c.query(sql, Some(8)).unwrap().0, "8");
    assert_eq!(c.statements.borrow().len(), 1);
    assert!(c.query(sql, None).is_err());
}

#[test]
fn catalog_tracks_bound_and_police_isolation() {
    let mut cache = Tracks::default();
    for i in 0..TRACK_LIMIT as i64 {
        cache.insert((i, false), &(i.to_string(), 1.0));
    }
    assert!(cache.get((0, true)).is_none());
    assert_eq!(cache.get((0, false)).unwrap().0, "0");
    cache.insert((0, true), &("police".into(), 3.0));
    assert_eq!(cache.get((0, true)).unwrap().0, "police");
    assert!(cache.get((1, false)).is_none());
    assert_eq!(cache.0.len(), TRACK_LIMIT);
}
