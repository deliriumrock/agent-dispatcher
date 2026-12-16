//! The delivery log: a line for everything done with a letter. The key of a letter is the
//! digest of its file.
//!
//! The postman keeps one log for all letters with its state, and adds every line to
//! `deliveries.jsonl` in the task folder of the letter too, for those who work there. Both
//! are read: a letter that has been delivered is known again when its file is copied to
//! another folder or working copy, and when one of the logs is lost. The lines of a letter
//! are numbered, so its history reads in one order, also when one log is behind the other.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::letter::Found;
use crate::repository::name_of;

/// The name of the log in a task folder.
pub const FILE: &str = "deliveries.jsonl";

/// How a letter ends that the owner does not want carried.
pub const DROPPED: &str = "dropped";

/// What was done with a letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    /// The letter is on the pull request. Detail: `sent`, or `found` when somebody else had
    /// posted it.
    Posted,
    /// The review was copied to `_docs/___result_review.md`.
    Copied,
    /// The author was told of the letter. Detail: the session.
    Woken,
    /// The owner is about to be notified. Detail: what about. Without `Told` after it nobody
    /// knows whether the notification went out, and it is sent again.
    Telling,
    /// The notification went out. Detail: what about.
    Told,
    /// The owner asked to deliver the letter (`postman send`), also one that had ended. Detail:
    /// the session to wake, if the owner named one.
    Asked,
    /// Nothing more is to be done with the letter. Detail: how it ended.
    Closed,
}

/// One line of the log.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// The number of the line in the history of the letter, from 1.
    pub n: u64,
    /// When, in unix seconds.
    pub ts: i64,
    /// What tells the repository of its project from others (`Repository::id`).
    #[serde(default)]
    pub project: String,
    /// The file of the letter.
    pub letter: String,
    /// The digest of that file.
    pub sha256: String,
    /// What was done.
    pub step: Step,
    /// More about it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// What the log tells of one letter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// It is on the pull request.
    pub posted: bool,
    /// It is in `_docs/___result_review.md`, or was.
    pub copied: bool,
    /// Its author was told.
    pub woken: bool,
    /// What the owner was to be notified about.
    pub telling: BTreeSet<String>,
    /// What the owner was notified about.
    pub told: BTreeSet<String>,
    /// The owner asked to deliver it, to this session if it is not empty.
    pub asked: Option<String>,
    /// How it ended.
    pub closed: Option<String>,
}

/// The delivery log, as it was read.
#[derive(Clone, Debug)]
pub struct Ledger {
    path: PathBuf,
    entries: Vec<Entry>,
    folders: BTreeSet<PathBuf>,
}

impl Ledger {
    /// Reads the log kept with the state; empty when there is none.
    pub fn read(path: &Path) -> io::Result<Ledger> {
        Ok(Ledger {
            path: path.to_path_buf(),
            entries: entries(path)?,
            folders: BTreeSet::new(),
        })
    }

    /// Reads the log of a task folder as well, once.
    pub fn include(&mut self, folder: &Path) -> io::Result<()> {
        if !self.folders.contains(folder) {
            self.entries.extend(entries(&folder.join(FILE))?);
            self.folders.insert(folder.to_path_buf());
        }
        Ok(())
    }

    /// What was done with the letter whose digest is `sha256`.
    pub fn progress(&self, sha256: &str) -> Progress {
        let mut history: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| entry.sha256 == sha256)
            .collect();
        history.sort_by_key(|entry| (entry.n, entry.ts));
        let mut progress = Progress::default();
        for entry in history {
            match entry.step {
                Step::Posted => progress.posted = true,
                Step::Copied => progress.copied = true,
                Step::Woken => progress.woken = true,
                Step::Telling => {
                    progress.telling.insert(entry.detail.clone());
                }
                Step::Told => {
                    progress.told.insert(entry.detail.clone());
                }
                // What came before does not count: the owner has decided.
                Step::Asked => {
                    progress.asked = Some(entry.detail.clone());
                    progress.telling.clear();
                    progress.told.clear();
                    progress.closed = None;
                }
                Step::Closed => progress.closed = Some(entry.detail.clone()),
            }
        }
        progress
    }

    /// Whether the letter went out, or was dropped, while it held something else than now. It
    /// is the same letter by the name of its file in the repository `project`, in whatever
    /// folder or clone: what went out may have been a copy. A repository may have several
    /// addresses, so one of the same name counts too: nothing then goes out a second time
    /// unseen. One that was only refused may be put right.
    pub fn knew_another(&self, project: &str, letter: &Found) -> bool {
        self.entries.iter().any(|entry| {
            let path = Path::new(&entry.letter);
            (path == letter.path
                || (path.file_name() == letter.path.file_name()
                    && name_of(&entry.project) == name_of(project)))
                && entry.sha256 != letter.sha256
                && match entry.step {
                    Step::Posted | Step::Copied | Step::Woken => true,
                    Step::Telling | Step::Told | Step::Asked => false,
                    Step::Closed => entry.detail == DROPPED,
                }
        })
    }

    /// Adds a line to the log of the state, then to that of the task folder, if there is one
    /// to add to, and gives it the next number in the history of its letter. Returns once the
    /// first is on the disk, or with the error of either.
    pub fn append(&mut self, mut entry: Entry, folder: Option<&Path>) -> io::Result<()> {
        entry.n = self
            .entries
            .iter()
            .filter(|other| other.sha256 == entry.sha256)
            .map(|other| other.n)
            .max()
            .unwrap_or_default()
            + 1;
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        self.entries.push(entry);
        add(&self.path, &line)?;
        folder.map_or(Ok(()), |folder| add(&folder.join(FILE), &line))
    }
}

/// The lines of a log, none when there is no such file. A line that does not read, such as
/// one cut off by a full disk, is passed over.
fn entries(path: &Path) -> io::Result<Vec<Entry>> {
    let text = match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// Adds a line to the file. One cut off before must not swallow it.
fn add(path: &Path, line: &str) -> io::Result<()> {
    let cut = match fs::read(path) {
        Ok(bytes) => bytes.last().is_some_and(|last| *last != b'\n'),
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{}{line}", if cut { "\n" } else { "" }).as_bytes())?;
    file.sync_data()
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::letter::{Kind, Name};

    fn entry(letter: &str, sha256: &str, step: Step, detail: &str) -> Entry {
        Entry {
            n: 0,
            ts: 1,
            project: "github.com/me/p".to_string(),
            letter: letter.to_string(),
            sha256: sha256.to_string(),
            step,
            detail: detail.to_string(),
        }
    }

    #[test]
    fn the_log_tells_what_is_done_with_each_letter() {
        let dir = std::env::temp_dir().join(format!("postman-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let folder = dir.join("task");
        assert!(fs::create_dir_all(&folder).is_ok());
        let (state, own) = (dir.join("all.jsonl"), folder.join(FILE));
        let Ok(mut log) = Ledger::read(&state) else {
            panic!("no log is an empty one");
        };
        assert!(log.include(&folder).is_ok());
        assert_eq!(log.progress("a"), Progress::default());
        let add = |log: &mut Ledger, entry: Entry| {
            assert!(log.append(entry, Some(&folder)).is_ok());
        };
        add(&mut log, entry("/a", "a", Step::Posted, "sent"));
        add(&mut log, entry("/a", "a", Step::Told, "waits"));
        add(&mut log, entry("/b", "b", Step::Told, "malformed"));
        add(&mut log, entry("/b", "b", Step::Closed, "malformed"));
        add(&mut log, entry("/c", "c", Step::Closed, DROPPED));
        // The disk was full in the middle of a line.
        for path in [&state, &own] {
            let cut = fs::read_to_string(path).unwrap_or_default() + "{\"ts\":1,\"let";
            assert!(fs::write(path, cut).is_ok());
        }
        add(&mut log, entry("/a", "a", Step::Woken, "s"));
        // Each of the two is enough to know what was done.
        let Ok(kept) = Ledger::read(&state) else {
            panic!("the log reads");
        };
        assert!(fs::remove_file(&state).is_ok());
        let Ok(mut found) = Ledger::read(&state) else {
            panic!("no log is an empty one");
        };
        assert!(found.include(&folder).is_ok());
        for log in [&log, &kept, &found] {
            let a = log.progress("a");
            assert!(a.posted && a.woken && !a.copied && a.closed.is_none());
            assert!(a.told.contains("waits"));
            assert_eq!(log.progress("b").closed.as_deref(), Some("malformed"));
            let mut log = log.clone();
            let asked = Entry {
                n: 9,
                ..entry("/b", "b", Step::Asked, "s")
            };
            log.entries.push(asked);
            let b = log.progress("b");
            assert!(b.closed.is_none() && b.told.is_empty() && b.asked.as_deref() == Some("s"));
            let found = |letter: &str, sha256: &str| Found {
                top: PathBuf::new(),
                path: PathBuf::from(letter),
                file: String::new(),
                name: Name {
                    pr: 1,
                    round: 1,
                    kind: Kind::Review,
                },
                sha256: sha256.to_string(),
                written: SystemTime::UNIX_EPOCH,
                letter: Err(String::new()),
            };
            let changed = |letter| log.knew_another("github.com/me/p", &found(letter, "new"));
            assert!(changed("/a") && changed("/c"));
            // A letter that was refused is put right, and goes.
            assert!(!changed("/b") && !changed("/d"));
            assert!(!log.knew_another("github.com/me/p", &found("/a", "a")));
            // The same letter in another folder, also by another address of the repository, and
            // another one of another project.
            assert!(changed("/folder/a"));
            let there = found("/folder/a", "new");
            assert!(log.knew_another("alias/me/p", &there));
            assert!(!log.knew_another("github.com/me/q", &there));
            assert!(log.knew_another("github.com/me/q", &found("/a", "new")));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_line_without_a_project_still_counts() {
        let line = r#"{"n":1,"ts":1,"letter":"/a","sha256":"a","step":"posted","detail":"sent"}"#;
        let entry = serde_json::from_str::<Entry>(line);
        assert!(entry.is_ok_and(|entry| entry.step == Step::Posted));
    }

    #[test]
    fn a_log_that_is_behind_undoes_nothing() {
        let dir = std::env::temp_dir().join(format!("postman-behind-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let folder = dir.join("task");
        assert!(fs::create_dir_all(&folder).is_ok());
        let (state, own) = (dir.join("all.jsonl"), folder.join(FILE));
        let read = || {
            let mut log = Ledger::read(&state).ok()?;
            log.include(&folder).ok()?;
            Some(log)
        };
        let Some(mut log) = read() else {
            panic!("no log is an empty one");
        };
        assert!(
            log.append(entry("/a", "a", Step::Asked, ""), Some(&folder))
                .is_ok()
        );
        let behind = fs::read(&own).unwrap_or_default();
        assert!(
            log.append(entry("/a", "a", Step::Closed, DROPPED), Some(&folder))
                .is_ok()
        );
        let whole = fs::read(&own).unwrap_or_default();
        // Either log may have missed the last line.
        for (first, second) in [(&whole, &behind), (&behind, &whole)] {
            assert!(fs::write(&state, first).is_ok() && fs::write(&own, second).is_ok());
            let Some(mut log) = read() else {
                panic!("the logs read");
            };
            assert_eq!(log.progress("a").closed.as_deref(), Some(DROPPED));
            // What comes next comes after both.
            assert!(
                log.append(entry("/a", "a", Step::Asked, "s"), Some(&folder))
                    .is_ok()
            );
            assert!(read().is_some_and(|log| log.progress("a").closed.is_none()));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
