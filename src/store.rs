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
use crate::error::{Error, Result};
use crate::model::Session;
use crate::t;

/// How long a writer that can be seen waits for the lock before it works without it.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// How long [`Store::quiet_lock`] leaves the lock to the writers that wait for it.
const QUIET_STEP: Duration = Duration::from_millis(5);

/// The right to change the records ([`Store::lock`]): the lock of the state, or the sign
/// that a writer works without it ([`Store::announce`]). Released when dropped.
#[derive(Debug)]
pub struct Held {
    _file: File,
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
        self.records().0
    }

    /// The same, and what is there and cannot be read: files of sessions, or their directory.
    /// Nobody knows which sessions those are.
    pub fn records(&self) -> (Vec<(PathBuf, Session)>, Vec<PathBuf>) {
        let is_there = |path: &Path| match File::open(path) {
            Ok(_) => true,
            Err(err) => err.kind() != io::ErrorKind::NotFound,
        };
        let mut sessions = Vec::new();
        let mut unread = Vec::new();
        if fs::read_dir(&self.paths.sessions).is_err() && is_there(&self.paths.sessions) {
            unread.push(self.paths.sessions.clone());
        }
        for path in self.files() {
            match read_session(&path) {
                Some(session) => sessions.push((path, session)),
                // It may have been taken away since the directory was read.
                None if is_there(&path) => unread.push(path),
                None => {}
            }
        }
        (sessions, unread)
    }

    /// The right to change the records. Takes the lock of the state; if that fails within
    /// three seconds, goes on without it: an event is better handled without the lock than
    /// lost.
    ///
    /// From the start of its wait, and as long as the result lives when it goes on without
    /// the lock, [`Store::quiet_lock`] sees the writer ([`Store::announce`]). The three
    /// seconds count only from the moment it can be seen. A writer that has neither the
    /// lock nor the sign gets an error and must not write.
    pub fn lock(&self) -> Result<Held> {
        // Both are in the state directory, which a command run before any hook finds
        // missing.
        self.ensure_dirs()?;
        let started = Instant::now();
        let mut lock = None;
        let mut sign: Option<(File, Instant)> = None;
        loop {
            lock = lock.or_else(|| open_lock(&self.paths.lock()));
            if let Some(file) = lock.take_if(|file| file.try_lock().is_ok()) {
                return Ok(Held { _file: file });
            }
            if sign.is_none() {
                sign = self.announce().map(|file| (file, Instant::now()));
            }
            let seen_since = sign.as_ref().map_or(started, |(_, since)| *since);
            if seen_since.elapsed() >= LOCK_WAIT {
                return match sign {
                    Some((file, _)) => Ok(Held { _file: file }),
                    None => Err(Error::Msg(
                        t!(
                            "the state is locked",
                            "состояние заблокировано",
                            "стан заблоковано"
                        )
                        .to_string(),
                    )),
                };
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Shows that this writer waits for the lock or works without it, as long as the
    /// returned file is open: a shared lock on the directory of the records. It needs no
    /// file of its own, so nothing has to be created and nothing is left behind by a
    /// writer that was killed. `None` while [`Store::writer_waits`] looks, which takes
    /// microseconds, or when the directory cannot be opened.
    fn announce(&self) -> Option<File> {
        let records = File::open(&self.paths.sessions).ok()?;
        records.try_lock_shared().is_ok().then_some(records)
    }

    /// Whether a writer waits for the lock of the state or works without it. Also when
    /// that cannot be told.
    fn writer_waits(&self) -> bool {
        !File::open(&self.paths.sessions).is_ok_and(|records| records.try_lock().is_ok())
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

    /// The right to type a message into the zellij pane at `place`. `Ok(None)`: another
    /// process has it. Hooks and other panes are not held up by it. Released when the
    /// returned file is closed, including when the process crashes.
    pub fn typing_lock(&self, place: &str) -> Result<Option<File>> {
        try_lock_file(&self.paths.typing_lock(place))
    }

    /// The lock of the tray icon: a running `disp-tray` holds it so that a second one does
    /// not appear. `Ok(None)`: another process already holds the lock. The lock is released
    /// when the returned file is closed, including when the process crashes.
    pub fn tray_lock(&self) -> Result<Option<File>> {
        self.ensure_dirs()?;
        try_lock_file(&self.paths.tray_lock())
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
fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

/// [`open_lock_file`], or `None` when that fails.
fn open_lock(path: &Path) -> Option<File> {
    open_lock_file(path).ok()
}

/// Takes the lock file `path` at once. `Ok(None)`: another process holds it.
pub fn try_lock_file(path: &Path) -> Result<Option<File>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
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
            assert!(fs::create_dir_all(dir.join("sessions")).is_ok());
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

    #[test]
    fn a_record_that_cannot_be_read_is_not_one_that_is_gone() {
        let scratch = Scratch::new("unread");
        let store = scratch.store();
        let file = |name: &str| scratch.0.join("sessions").join(name);
        assert!(fs::write(file("a.json"), r#"{"session_id":"a"}"#).is_ok());
        assert!(fs::write(file("b.json"), "{").is_ok());
        assert!(std::os::unix::fs::symlink("/nowhere", file("c.json")).is_ok());
        assert!(fs::write(file("d.txt"), "{").is_ok());
        let (sessions, unread) = store.records();
        assert_eq!(sessions.len(), 1);
        assert_eq!(unread, [file("b.json")]);
        assert_eq!(store.all().len(), 1);
        assert!(fs::remove_dir_all(file("")).is_ok());
        assert_eq!(store.records().1, Vec::<PathBuf>::new());
        assert!(fs::write(scratch.0.join("sessions"), "").is_ok());
        assert_eq!(store.records().1, [scratch.0.join("sessions")]);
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
        // Writers wait, two of them, then one: the lock itself is free, but not quiet.
        let waiting = store.announce();
        let second = store.announce();
        assert!(waiting.is_some() && second.is_some());
        assert!(store.quiet_lock(SHORT).is_none());
        drop(second);
        assert!(store.quiet_lock(SHORT).is_none());
        // The lock was given back, so that the writer could have it.
        assert!(store.try_lock_for(LONG).is_some());
        drop(waiting);
        assert!(store.quiet_lock(LONG).is_some());
        // Whether writers wait cannot be told: not quiet either.
        assert!(fs::remove_dir(&store.paths.sessions).is_ok());
        assert!(store.quiet_lock(SHORT).is_none());
    }

    #[test]
    fn the_quiet_lock_leaves_every_file_alone() {
        let scratch = Scratch::new("files");
        let store = scratch.store();
        let dir = &store.paths.state_dir;
        let files = ["waiting.1.2.3", "waiting.notes", "sessions/claude-a.json"];
        for name in files {
            assert!(fs::write(dir.join(name), name).is_ok());
        }
        assert!(store.quiet_lock(LONG).is_some());
        assert!(store.lock().is_ok());
        for name in files {
            assert_eq!(
                fs::read_to_string(dir.join(name)).ok().as_deref(),
                Some(name)
            );
        }
    }

    /// Waits for the right to write in a thread of its own while `meanwhile` runs. Returns
    /// what the writer got and how long it took.
    fn write_while(store: &Store, meanwhile: impl FnOnce()) -> (Result<Held>, Duration) {
        thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let started = Instant::now();
                let held = store.lock();
                (held, started.elapsed())
            });
            meanwhile();
            writer
                .join()
                .unwrap_or_else(|_| panic!("the writer failed"))
        })
    }

    #[test]
    fn a_writer_kept_from_showing_itself_waits_from_the_moment_it_can() {
        let scratch = Scratch::new("late");
        let store = scratch.store();
        // A look at the queue that takes unusually long.
        let Ok(look) = File::open(&store.paths.sessions) else {
            panic!("the directory is there");
        };
        assert!(look.try_lock().is_ok());
        let lock = store.try_lock_for(LONG);
        assert!(lock.is_some());
        let mut seen_from = Instant::now();
        let (held, _) = write_while(&store, || {
            thread::sleep(Duration::from_millis(500));
            seen_from = Instant::now();
            drop(look);
        });
        let waited = seen_from.elapsed();
        assert!(held.is_ok() && waited >= LOCK_WAIT, "{waited:?}");
        // It writes without the lock now, and is seen.
        drop(lock);
        assert!(store.quiet_lock(SHORT).is_none());
        drop(held);
        assert!(store.quiet_lock(LONG).is_some());
    }

    #[test]
    fn the_lock_is_had_at_once_before_anything_was_recorded() {
        let scratch = Scratch::new("first");
        let mut store = scratch.store();
        store.paths.state_dir.push("new");
        store.paths.sessions = store.paths.state_dir.join("sessions");
        let started = Instant::now();
        assert!(store.lock().is_ok() && started.elapsed() < LOCK_WAIT);
    }

    #[test]
    fn a_writer_with_neither_the_lock_nor_the_sign_must_not_write() {
        let scratch = Scratch::new("neither");
        let store = scratch.store();
        let Ok(look) = File::open(&store.paths.sessions) else {
            panic!("the directory is there");
        };
        assert!(look.try_lock().is_ok());
        let lock = store.try_lock_for(LONG);
        assert!(lock.is_some());
        assert!(write_while(&store, || {}).0.is_err());
        // The lock alone is enough.
        drop(lock);
        assert!(store.lock().is_ok());
    }

    #[test]
    fn a_writer_shows_itself_when_nothing_can_be_created_in_the_state_directory() {
        let scratch = Scratch::new("closed");
        let store = scratch.store();
        let mode = |mode| {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&store.paths.state_dir, fs::Permissions::from_mode(mode))
        };
        let lock = store.try_lock_for(LONG);
        assert!(lock.is_some());
        assert!(mode(0o555).is_ok());
        let (held, _) = write_while(&store, || {});
        drop(lock);
        let quiet = store.quiet_lock(SHORT);
        // Before anything is asserted, so that the directory can be removed.
        assert!(mode(0o700).is_ok());
        assert!(held.is_ok() && quiet.is_none());
    }

    #[test]
    fn one_message_at_a_time_is_typed_into_a_pane() {
        let scratch = Scratch::new("typing");
        let store = scratch.store();
        let free = |place: &str| store.typing_lock(place).is_ok_and(|lock| lock.is_some());
        let first = store.typing_lock("zellij:r4+build#4");
        assert!(first.as_ref().is_ok_and(Option::is_some));
        assert!(
            store
                .typing_lock("zellij:r4+build#4")
                .is_ok_and(|lock| lock.is_none())
        );
        // Another pane, another zellij session, however alike its name, and the hooks go on.
        for other in [
            "zellij:r4+build#5",
            "zellij:r4_build#4",
            "zellij:r4 build#4",
        ] {
            assert!(free(other), "{other}");
        }
        assert!(store.try_lock_for(LONG).is_some());
        drop(first);
        assert!(soon(|| free("zellij:r4+build#4")));
        // A slash cannot be in a file name, and what stands for it is not taken for it.
        let slash = store.typing_lock("zellij:a/b#4");
        assert!(slash.is_ok_and(|lock| lock.is_some() && free("zellij:a%2Fb#4")));
    }

    #[test]
    fn a_writer_is_seen_while_it_waits_and_while_it_writes_without_the_lock() {
        let scratch = Scratch::new("writer");
        let store = scratch.store();
        // One that got the lock does not wait.
        let lock = store.lock();
        assert!(lock.is_ok() && soon(|| !store.writer_waits()));
        // Another gives up after its three seconds, goes on without the lock, and is still
        // seen, also once the lock is free again.
        let (held, waited) = write_while(&store, || assert!(soon(|| store.writer_waits())));
        assert!(held.is_ok() && waited >= LOCK_WAIT);
        drop(lock);
        assert!(store.quiet_lock(SHORT).is_none());
        drop(held);
        assert!(store.quiet_lock(LONG).is_some());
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
                (held.is_ok(), since.elapsed())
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
