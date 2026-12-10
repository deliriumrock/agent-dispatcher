//! The store: session files, the lock and the journal of status changes.
//!
//! Writes are atomic (a temporary file and a rename), so the files can be read at any
//! moment. The lock is shared with the bash version: the same file and the same `flock`.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::error::Result;
use crate::model::Session;

/// How long to wait for the lock before working without it.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// A journal entry: a status change of a session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JournalEvent {
    /// The time of the event.
    #[serde(default)]
    pub ts: i64,
    /// The agent.
    #[serde(default)]
    pub agent: String,
    /// The full session id.
    #[serde(default)]
    pub sid: String,
    /// The task label.
    #[serde(default)]
    pub task: String,
    /// Where the session ran.
    #[serde(default, rename = "where")]
    pub place: String,
    /// The previous status; `new` for a session that has just appeared.
    #[serde(default)]
    pub from: String,
    /// The new status; `ended` when the session closes.
    #[serde(default)]
    pub to: String,
}

/// Access to the state files.
#[derive(Clone, Debug)]
pub struct Store {
    /// The paths to the dispatcher's files.
    pub paths: Paths,
}

impl Store {
    /// A store at the given paths.
    pub fn new(paths: Paths) -> Self {
        Store { paths }
    }

    /// Creates the state directories, closed to other users.
    pub fn ensure_dirs(&self) -> Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.paths.sessions)?;
        Ok(())
    }

    /// The session file of an agent.
    pub fn session_file(&self, agent: &str, sid: &str) -> PathBuf {
        self.paths.sessions.join(format!("{agent}-{sid}.json"))
    }

    /// All session files in alphabetical order.
    pub fn files(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.paths.sessions) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        files.sort();
        files
    }

    /// All readable sessions with the paths to their files. Broken files are skipped.
    pub fn all(&self) -> Vec<(PathBuf, Session)> {
        self.files()
            .into_iter()
            .filter_map(|path| read_session(&path).map(|session| (path, session)))
            .collect()
    }

    /// Takes the shared lock of the state. If that fails within three seconds, returns the
    /// file without the lock: an event is better handled without it than lost.
    /// The lock is released when the returned file is closed.
    pub fn lock(&self) -> Option<File> {
        let file = open_lock(&self.paths.lock())?;
        let _ = acquire(&file, LOCK_WAIT);
        Some(file)
    }

    /// The lock of the state, or `None` when it cannot be had within three seconds. For
    /// work that can wait for its next round rather than go on without the lock.
    pub fn try_lock(&self) -> Option<File> {
        self.try_lock_for(LOCK_WAIT)
    }

    /// The lock of the state, or `None` when it cannot be had within `wait`.
    pub fn try_lock_for(&self, wait: Duration) -> Option<File> {
        let file = open_lock(&self.paths.lock())?;
        acquire(&file, wait).then_some(file)
    }

    /// The lock of the tray icon: a running `disp-tray` holds it so that a second one does
    /// not appear. `Ok(None)`: another process already holds the lock. The lock is released
    /// when the returned file is closed, including when the process crashes.
    pub fn tray_lock(&self) -> Result<Option<File>> {
        self.ensure_dirs()?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(self.paths.tray_lock())?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }

    /// Appends an entry to the journal of status changes.
    pub fn append_event(&self, event: &JournalEvent) -> Result<()> {
        let mut line = serde_json::to_string(event)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.paths.events())?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// A fingerprint of the sessions directory: file names, modification times and sizes.
pub type Signature = Vec<(OsString, Option<SystemTime>, u64)>;

/// The fingerprint of the sessions directory. Session files are replaced as a whole, so any
/// event of an agent changes the modification time of a file: the fingerprint shows whether
/// it is time to read them again.
pub fn dir_signature(dir: &Path) -> Signature {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Signature = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((entry.file_name(), meta.modified().ok(), meta.len()))
        })
        .collect();
    files.sort();
    files
}

/// The modification time and size of a file; `None` if there is no file.
pub fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Reads a session file. `None` if there is no file or it is not a session record.
pub fn read_session(path: &Path) -> Option<Session> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes a session file atomically with mode 600.
pub fn write_session(path: &Path, session: &Session) -> Result<()> {
    let mut line = serde_json::to_string(session)?;
    line.push('\n');
    write_atomic(path, line.as_bytes(), 0o600)
}

/// Writes `bytes` to a temporary file next to `path` and returns its name. Renaming
/// that file over `path` completes an atomic write; a caller that gives up removes it.
pub fn stage(path: &Path, bytes: &[u8], mode: u32) -> io::Result<PathBuf> {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(name);
    let written = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)
        .and_then(|mut file| file.write_all(bytes));
    match written {
        Ok(()) => Ok(tmp),
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Writes a file through a temporary one and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let tmp = stage(path, bytes, mode)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Opens a lock file, creating it.
fn open_lock(path: &Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .ok()
}

/// Waits up to `wait` for the lock of `file`. Returns whether it is held.
fn acquire(file: &File, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
}
