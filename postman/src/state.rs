//! What the postman keeps for itself, in the directory `postman` next to the session records
//! of disp: since when it carries letters, what it did, what waits and why, the pause, and the
//! letter it is typing.
//!
//! A dry run keeps its own in `postman/dry-run`: nothing it would have done counts as done.

use std::fmt::Display;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use disp::store;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ledger::{self, Entry, Ledger};
use crate::letter;

/// How long a command waits for the postman to finish what it is doing.
const TURN_WAIT: Duration = Duration::from_secs(120);

/// The file with the time of the first start.
const SINCE: &str = "since";

/// How the name of the note about a letter that is being typed begins and ends.
const TYPING: &str = "typing-";
const NOTE: &str = ".json";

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

/// Something wrong that is no matter of one letter, as the owner is told of it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Trouble {
    /// What is wrong.
    pub what: String,
    /// Since when, in unix seconds.
    pub since: i64,
    /// Whether the owner was told.
    pub told: bool,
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
        if let Some(since) = self.started()? {
            return Ok(since);
        }
        let now = u64::try_from(now).unwrap_or_default();
        write(&self.dir.join(SINCE), &now.to_string())?;
        Ok(UNIX_EPOCH + Duration::from_secs(now))
    }

    /// The same; `None` before the first start.
    pub fn started(&self) -> io::Result<Option<SystemTime>> {
        match fs::read_to_string(self.dir.join(SINCE)) {
            Ok(text) => text
                .trim()
                .parse()
                .map(|since| Some(UNIX_EPOCH + Duration::from_secs(since)))
                .map_err(|err| io::Error::new(ErrorKind::InvalidData, err)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The delivery log of all letters.
    pub fn ledger(&self) -> io::Result<Ledger> {
        Ledger::read(&self.dir.join(ledger::FILE))
    }

    /// Whether the owner has stopped the postman.
    pub fn paused(&self) -> bool {
        // What cannot be told holds everything.
        self.home.join("paused").try_exists().unwrap_or(true)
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

    /// The letters that waited at the last look. It may be the list alone that tells where one of
    /// them lies, so one that does not read is not taken for an empty one.
    pub fn queue(&self) -> io::Result<Vec<Waiting>> {
        self.list("queue.json")
    }

    /// What was wrong at the last look. From a list that does not read nothing is lost: the owner
    /// is told again.
    pub fn troubles(&self) -> Vec<Trouble> {
        self.list("troubles.json").unwrap_or_default()
    }

    /// Keeps what is wrong, if that has changed.
    pub fn set_troubles(&self, troubles: &[Trouble]) -> io::Result<()> {
        if self.troubles() == troubles {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(troubles)?;
        write(&self.dir.join("troubles.json"), &text)
    }

    /// What the file `name` lists, nothing when there is no such file.
    fn list<T: DeserializeOwned>(&self, name: &str) -> io::Result<Vec<T>> {
        let path = self.dir.join(name);
        let wrong =
            |kind, err: &dyn Display| io::Error::new(kind, format!("{}: {err}", path.display()));
        match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|err| wrong(ErrorKind::InvalidData, &err))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(wrong(err.kind(), &err)),
        }
    }

    /// Keeps the letters that wait, if they have changed.
    pub fn set_queue(&self, queue: &[Waiting]) -> io::Result<()> {
        if self.dir.join("queue.json").exists() && self.queue()? == queue {
            return Ok(());
        }
        let mut text = serde_json::to_string_pretty(queue)?;
        text.push('\n');
        write(&self.dir.join("queue.json"), &text)
    }

    /// The letters that were being typed when the postman was last heard of, as they were known
    /// then, each with the file of the note. A note stays only when the postman ended in the
    /// middle: nobody knows then what was typed.
    pub fn typing(&self) -> io::Result<Vec<(PathBuf, Entry)>> {
        let mut notes = Vec::new();
        for file in fs::read_dir(&self.dir)? {
            let path = file?.path();
            let name = path.file_name().and_then(|name| name.to_str());
            if name.is_some_and(|name| name.starts_with(TYPING) && name.ends_with(NOTE)) {
                let letter = serde_json::from_slice(&fs::read(&path)?).map_err(|err| {
                    io::Error::new(ErrorKind::InvalidData, format!("{}: {err}", path.display()))
                })?;
                notes.push((path, letter));
            }
        }
        Ok(notes)
    }

    /// Notes that the letter is about to be typed. Returns the file of the note.
    pub fn begin_typing(&self, letter: &Entry) -> io::Result<PathBuf> {
        let known_by = letter::digest(format!("{} {}", letter.sha256, letter.letter).as_bytes());
        let path = self.dir.join(format!("{TYPING}{known_by}{NOTE}"));
        write(&path, &serde_json::to_string(letter)?)?;
        File::open(&path)?.sync_all()?;
        Ok(path)
    }

    /// Notes that it is known and logged what came of the typing. A note that cannot be
    /// taken back leaves the letter to the owner, who then looks at the pane.
    pub fn end_typing(&self, note: &Path) {
        let _ = fs::remove_file(note);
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
