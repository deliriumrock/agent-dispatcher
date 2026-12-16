//! What the postman keeps for itself, in the directory `postman` next to the session records
//! of disp: since when it carries letters, what it did, what waits and why, the pause, and the
//! letter it is typing.
//!
//! A dry run keeps its own in `postman/dry-run`: nothing it would have done counts as done.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use disp::store;
use serde::{Deserialize, Serialize};

use crate::ledger::{self, Ledger};

/// How long a command waits for the postman to finish what it is doing.
const TURN_WAIT: Duration = Duration::from_secs(120);

/// A letter that waits, for `postman status` and for the tray.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Waiting {
    /// The file of the letter.
    pub letter: PathBuf,
    /// Its digest.
    pub sha256: String,
    /// The name of the project.
    pub project: String,
    /// The pull request.
    pub pr: u64,
    /// The review round.
    pub round: u32,
    /// What the letter is: `request`, `review` or `response`.
    pub kind: String,
    /// What it waits for, a word that does not change with the language.
    pub reason: String,
    /// The same for a person.
    pub why: String,
    /// Since when, in unix seconds.
    pub since: i64,
}

/// The directory of the postman.
#[derive(Clone, Debug)]
pub struct State {
    /// The directory the pause is in, shared with the dry run.
    home: PathBuf,
    /// The directory of everything else.
    dir: PathBuf,
    /// Whether nothing is to be done but to tell what would be.
    pub dry: bool,
}

impl State {
    /// The state next to that of disp in `disp_state`, made if it is missing.
    pub fn open(disp_state: &Path, dry: bool) -> io::Result<State> {
        let home = disp_state.join("postman");
        let dir = if dry {
            home.join("dry-run")
        } else {
            home.clone()
        };
        fs::create_dir_all(&dir)?;
        Ok(State { home, dir, dry })
    }

    /// Since when letters are carried: the first start. What was written before has been
    /// carried by hand.
    pub fn since(&self, now: i64) -> io::Result<SystemTime> {
        let path = self.dir.join("since");
        let since = match fs::read_to_string(&path) {
            Ok(text) => text
                .trim()
                .parse::<u64>()
                .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let now = u64::try_from(now).unwrap_or_default();
                write(&path, &now.to_string())?;
                now
            }
            Err(err) => return Err(err),
        };
        Ok(UNIX_EPOCH + Duration::from_secs(since))
    }

    /// The delivery log of all letters.
    pub fn ledger(&self) -> io::Result<Ledger> {
        Ledger::read(&self.dir.join(ledger::FILE))
    }

    /// Whether the owner has stopped the postman.
    pub fn paused(&self) -> bool {
        self.home.join("paused").exists()
    }

    /// Stops the postman, or lets it go on.
    pub fn pause(&self, on: bool) -> io::Result<()> {
        let path = self.home.join("paused");
        if on {
            return write(&path, "");
        }
        match fs::remove_file(&path) {
            Err(err) if err.kind() != ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// The letters that waited at the last look.
    pub fn queue(&self) -> Vec<Waiting> {
        fs::read(self.dir.join("queue.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Keeps the letters that wait, if they have changed.
    pub fn set_queue(&self, queue: &[Waiting]) -> io::Result<()> {
        if self.queue() == queue && self.dir.join("queue.json").exists() {
            return Ok(());
        }
        let mut text = serde_json::to_string_pretty(queue)?;
        text.push('\n');
        write(&self.dir.join("queue.json"), &text)
    }

    /// Whether the letter known as `letter` was being typed when the postman was last heard of.
    /// The note stays only when the postman ended in the middle: nobody knows then what was typed.
    pub fn typing(&self, letter: &str) -> bool {
        self.note(letter).exists()
    }

    /// Notes that the letter is about to be typed.
    pub fn begin_typing(&self, letter: &str) -> io::Result<()> {
        let path = self.note(letter);
        write(&path, "")?;
        File::open(&path)?.sync_all()
    }

    /// Notes that it is known and logged what came of the typing. A note that cannot be
    /// taken back leaves the letter to the owner, who then looks at the pane.
    pub fn end_typing(&self, letter: &str) {
        let _ = fs::remove_file(self.note(letter));
    }

    fn note(&self, letter: &str) -> PathBuf {
        self.dir.join(format!("typing-{letter}"))
    }

    /// What the owner was last told about old programs of disp.
    pub fn told_old(&self) -> String {
        fs::read_to_string(self.dir.join("told-old")).unwrap_or_default()
    }

    /// Keeps what the owner was told about old programs of disp.
    pub fn set_told_old(&self, programs: &str) -> io::Result<()> {
        if self.told_old() == programs {
            return Ok(());
        }
        write(&self.dir.join("told-old"), programs)
    }

    /// A file for what is handed to another program or comes from it.
    pub fn scratch(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The right to be the running postman, for which to wait up to `wait`. `None`: there is
    /// one.
    pub fn run_lock(&self, wait: Duration) -> Result<Option<File>, String> {
        take(&self.dir.join("run.lock"), wait)
    }

    /// The right to carry letters now, shared by the running postman and by `postman send`
    /// and `postman drop`.
    pub fn turn(&self) -> Result<File, String> {
        take(&self.dir.join("turn.lock"), TURN_WAIT)?
            .ok_or_else(|| "another postman is at work".to_string())
    }
}

/// Takes the lock file `path`, waiting for it up to `wait`. `None`: another process holds
/// it still.
fn take(path: &Path, wait: Duration) -> Result<Option<File>, String> {
    let until = Instant::now() + wait;
    loop {
        match store::try_lock_file(path) {
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(50)),
            taken => return taken.map_err(|err| err.to_string()),
        }
    }
}

/// Writes a file of the state as a whole.
fn write(path: &Path, text: &str) -> io::Result<()> {
    store::write_atomic(path, text.as_bytes(), 0o600)
        .map_err(|err| io::Error::other(err.to_string()))
}
