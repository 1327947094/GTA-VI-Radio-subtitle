//! Bounded logs used by both the native core and the desktop launcher.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 5 * 1024 * 1024;

pub fn timestamp() -> String {
    #[cfg(windows)]
    let (y, m, d, h, min, s) = {
        // SAFETY: GetSystemTime returns the current UTC fields by value.
        let t = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
        (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    };
    #[cfg(target_os = "macos")]
    let (y, m, d, h, min, s) = {
        // SAFETY: gmtime_r writes into a private tm, read only on success.
        unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut t = std::mem::MaybeUninit::<libc::tm>::uninit();
            if libc::gmtime_r(&now, t.as_mut_ptr()).is_null() {
                return "UTC unavailable".into();
            }
            let t = t.assume_init();
            (
                t.tm_year + 1900,
                t.tm_mon + 1,
                t.tm_mday,
                t.tm_hour,
                t.tm_min,
                t.tm_sec,
            )
        }
    };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

pub struct RollingLog {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    limit: u64,
}

fn backup(path: &Path, n: u8) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn rotate(path: &Path) -> io::Result<()> {
    for n in (1..=3).rev() {
        let from = if n == 1 {
            path.to_owned()
        } else {
            backup(path, n - 1)
        };
        if from.try_exists()? {
            fs::rename(from, backup(path, n))?;
        }
    }
    Ok(())
}

impl RollingLog {
    pub fn open(path: PathBuf, new_session: bool) -> io::Result<Self> {
        let len = match path.metadata() {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        if len > 0 && (new_session || len + 128 >= LIMIT) {
            rotate(&path)?;
        }
        let mut log = Self {
            path,
            file: None,
            size: 0,
            limit: LIMIT,
        };
        log.reopen()?;
        Ok(log)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(
            file,
            "[{}] VeyraSub {} pid={}",
            timestamp(),
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        )?;
        self.size = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(8192) {
            if self.size + chunk.len() as u64 > self.limit {
                self.file.take();
                rotate(&self.path)?;
                self.reopen()?;
            }
            let file = self
                .file
                .as_mut()
                .ok_or_else(|| io::Error::other("log closed"))?;
            file.write_all(chunk)?;
            self.size += chunk.len() as u64;
        }
        Ok(())
    }
}

#[test]
fn log_rotation_keeps_three_generations_and_previous_session() {
    let root = std::env::temp_dir().join(format!("veyra-log-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("core.log");
    let mut log = RollingLog::open(path.clone(), false).unwrap();
    log.limit = 200;
    for i in 0..5 {
        log.append(&[b'0' + i; 100]).unwrap();
    }
    drop(log);
    drop(RollingLog::open(path.clone(), true).unwrap());
    for n in 1..=3 {
        let p = backup(&path, n);
        let content = fs::read_to_string(&p).unwrap();
        assert!(content.contains(env!("CARGO_PKG_VERSION")));
        assert!(content.ends_with(char::from(b'5' - n)));
        fs::remove_file(p).unwrap();
    }
    assert!(!backup(&path, 4).exists());
    fs::remove_file(path).unwrap();
    fs::remove_dir(root).unwrap();
}
