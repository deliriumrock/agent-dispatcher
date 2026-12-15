//! The store: session files, the lock and the journal of status changes.
//!
//! Writes are atomic (a temporary file and a rename), so the files can be read at any
//! moment. The lock is shared with the bash version: the same file and the same `flock`.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::error::Result;
use crate::model::Session;

/// How long to wait for the lock before working without it.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// How long [`Store::quiet_lock`] leaves the lock to the writers that wait for it.
const QUIET_STEP: Duration = Duration::from_millis(5);

/// What the name of the file of a waiting writer begins with ([`Waiting`]).
const WAITING: &str = "waiting.";

/// The lock of the state, or the right to write without it ([`Store::lock`]). Released
/// when dropped.
#[derive(Debug)]
pub struct Held {
    _lock: File,
    _waiting: Option<Waiting>,
}

/// The sign that a writer waits for the lock of the state or writes without it: a file of
/// its own in the state directory, locked as long as the writer lives. One that is not
/// locked was left by a writer that was killed.
#[derive(Debug)]
struct Waiting {
    path: PathBuf,
    _file: File,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The lock of the state, taken when no writer waited for it ([`Store::quiet_lock`]).
/// Released when dropped.
#[derive(Debug)]
pub struct Quiet {
    since: Instant,
    _lock: File,
}

impl Quiet {
    /// When no writer waited: for less than three seconds from this moment none writes
    /// without the lock.
    pub fn since(&self) -> Instant {
        self.since
    }
}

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

    /// Takes the shared lock of the state. If that fails within three seconds, goes on
    /// without the lock: an event is better handled without it than lost.
    ///
    /// While it waits, and as long as the result lives when it goes on without the lock,
    /// [`Store::quiet_lock`] sees it ([`Waiting`]).
    pub fn lock(&self) -> Option<Held> {
        let lock = open_lock(&self.paths.lock())?;
        if lock.try_lock().is_ok() {
            return Some(Held {
                _lock: lock,
                _waiting: None,
            });
        }
        // The wait is counted only from here on, when the writer can be seen.
        let waiting = self.announce();
        let taken = acquire(&lock, LOCK_WAIT);
        Some(Held {
            _lock: lock,
            _waiting: waiting.filter(|_| !taken),
        })
    }

    /// Shows that this writer waits for the lock. Nothing another process does can stand
    /// in the way. `None` when the state directory takes no new file; then a session file,
    /// which is written through a new file too, can hardly be written either.
    fn announce(&self) -> Option<Waiting> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let since_epoch = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let name = format!(
            "{WAITING}{}.{}.{}",
            std::process::id(),
            since_epoch.as_nanos(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        // Locked before it gets the name `writer_waits` looks for: whoever sees the file
        // unlocked may take it for a leftover.
        let hidden = self.paths.state_dir.join(format!(".{name}"));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&hidden)
            .ok()?;
        let waiting = Waiting {
            path: self.paths.state_dir.join(name),
            _file: file,
        };
        if waiting._file.try_lock().is_err() || fs::rename(&hidden, &waiting.path).is_err() {
            let _ = fs::remove_file(&hidden);
            return None;
        }
        Some(waiting)
    }

    /// Whether a writer waits for the lock of the state or writes without it. Also when
    /// that cannot be told. Removes what killed writers left.
    fn writer_waits(&self) -> bool {
        let Ok(mut entries) = fs::read_dir(&self.paths.state_dir) else {
            return true;
        };
        entries.any(|entry| {
            let Ok(entry) = entry else {
                return true;
            };
            if !entry.file_name().to_string_lossy().starts_with(WAITING) {
                return false;
            }
            let file = match File::open(entry.path()) {
                Ok(file) => file,
                Err(err) => return err.kind() != io::ErrorKind::NotFound,
            };
            if file.try_lock().is_err() {
                return true;
            }
            let _ = fs::remove_file(entry.path());
            false
        })
    }

    /// The lock of the state at a moment when no writer waits for it, or `None` when
    /// there was no such moment within `wait`. Writers that wait are let through first.
    ///
    /// For work that a record must not change under: a writer waits for the lock three
    /// seconds and then writes without it ([`Store::lock`]), and it may have spent most
    /// of them behind another holder. With this lock no such writer is there, and one that
    /// comes later has its three seconds before it. So for less than three seconds after
    /// [`Quiet::since`] nothing is written.
    pub fn quiet_lock(&self, wait: Duration) -> Option<Quiet> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let lock = self.try_lock_for(left)?;
            let since = Instant::now();
            if !self.writer_waits() {
                return Some(Quiet { since, _lock: lock });
            }
            drop(lock);
            if since >= deadline {
                return None;
            }
            thread::sleep(QUIET_STEP);
        }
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

    /// The right to type a message into the zellij pane at `place`, or `None` while
    /// another process has it. Hooks and other panes are not held up by it. Released when
    /// the returned file is closed, including when the process crashes.
    pub fn typing_lock(&self, place: &str) -> Option<File> {
        let file = open_lock(&self.paths.typing_lock(place))?;
        file.try_lock().is_ok().then_some(file)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A state directory of its own, removed at the end of the test.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir =
                std::env::temp_dir().join(format!("disp-store-{name}-{}", std::process::id()));
            assert!(fs::create_dir_all(&dir).is_ok());
            Scratch(dir)
        }

        fn store(&self) -> Store {
            Store::new(Paths {
                state_dir: self.0.clone(),
                sessions: self.0.join("sessions"),
                conf_file: self.0.join("env"),
            })
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Waits up to two seconds for `condition`. Another test that starts a process holds
    /// a copy of every open lock until that process runs, so a lock just released may
    /// still look taken.
    fn soon(condition: impl Fn() -> bool) -> bool {
        (0..2000).any(|_| {
            let met = condition();
            if !met {
                thread::sleep(Duration::from_millis(1));
            }
            met
        })
    }

    /// The files of waiting writers, also those not shown yet.
    fn announced(store: &Store) -> usize {
        fs::read_dir(&store.paths.state_dir).map_or(0, |entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains(WAITING))
                .count()
        })
    }

    const SHORT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(2);

    #[test]
    fn the_quiet_lock_lets_waiting_writers_through_first() {
        let scratch = Scratch::new("quiet");
        let store = scratch.store();
        // Nobody waits: the lock is had, and nobody else gets it meanwhile.
        let quiet = store.quiet_lock(LONG);
        assert!(quiet.is_some());
        assert!(store.try_lock_for(SHORT).is_none());
        drop(quiet);
        // A writer waits: the lock itself is free, but not quiet.
        let waiting = store.announce();
        assert!(waiting.is_some() && announced(&store) == 1);
        assert!(store.quiet_lock(SHORT).is_none());
        // The lock was given back, so that the writer could have it.
        assert!(store.try_lock_for(LONG).is_some());
        drop(waiting);
        assert_eq!(announced(&store), 0);
        assert!(store.quiet_lock(LONG).is_some());
        // What a killed writer left is no writer, and is removed.
        let left = store.paths.state_dir.join(format!("{WAITING}1.2.3"));
        assert!(File::create(&left).is_ok());
        assert!(store.quiet_lock(LONG).is_some() && !left.exists());
    }

    #[test]
    fn writers_are_announced_whatever_others_do() {
        let scratch = Scratch::new("announce");
        let store = scratch.store();
        // Looks at the queue, one after another, do not keep a writer from it, and no look
        // takes a writer that waits for a leftover.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let missed = thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        store.writer_waits();
                    }
                });
            }
            // Nothing is asserted before the looks are stopped: a panic here would leave
            // them running, and the test would hang instead of failing.
            let missed = (0..2000).find(|_| {
                let waiting = store.announce();
                waiting.is_none() || !store.writer_waits() || announced(&store) != 1
            });
            stop.store(true, Ordering::Relaxed);
            missed
        });
        assert_eq!(missed, None);
    }

    #[test]
    fn one_message_at_a_time_is_typed_into_a_pane() {
        let scratch = Scratch::new("typing");
        let store = scratch.store();
        let first = store.typing_lock("zellij:dev#4");
        assert!(first.is_some());
        assert!(store.typing_lock("zellij:dev#4").is_none());
        // Another pane, another zellij session and the hooks go on.
        assert!(store.typing_lock("zellij:dev#5").is_some());
        assert!(store.typing_lock("zellij:a/b c#4").is_some());
        assert!(store.try_lock_for(LONG).is_some());
        drop(first);
        assert!(soon(|| store.typing_lock("zellij:dev#4").is_some()));
    }

    #[test]
    fn a_writer_is_seen_while_it_waits_and_while_it_writes_without_the_lock() {
        let scratch = Scratch::new("writer");
        let store = scratch.store();
        // One that got the lock does not wait.
        let lock = store.lock();
        assert!(lock.is_some() && !store.writer_waits());
        thread::scope(|scope| {
            let late = scope.spawn(|| {
                let started = Instant::now();
                let held = store.lock();
                (held, started.elapsed())
            });
            assert!(soon(|| store.writer_waits()));
            // It gives up after its three seconds, goes on without the lock, and is still
            // seen, also once the lock is free again.
            let Ok((held, waited)) = late.join() else {
                panic!("the writer failed");
            };
            assert!(held.is_some() && waited >= LOCK_WAIT);
            drop(lock);
            assert!(store.quiet_lock(SHORT).is_none());
            drop(held);
            assert!(store.quiet_lock(LONG).is_some());
        });
    }

    #[test]
    fn a_writer_that_comes_under_the_quiet_lock_is_before_the_next_one() {
        let scratch = Scratch::new("next");
        let store = scratch.store();
        let Some(quiet) = store.quiet_lock(LONG) else {
            panic!("the lock is free");
        };
        let since = quiet.since();
        thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let held = store.lock();
                (held.is_some(), since.elapsed())
            });
            // It is seen though the quiet lock is held, so another one cannot come
            // between and use up the rest of its wait.
            assert!(soon(|| store.writer_waits()));
            assert!(!writer.is_finished());
            drop(quiet);
            // It gets the lock itself as soon as it is free.
            assert!(writer.join().is_ok_and(|(held, at)| held && at < LOCK_WAIT));
        });
    }
}
