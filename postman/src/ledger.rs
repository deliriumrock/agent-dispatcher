//! The delivery log: a line for everything done with a letter. A letter is known by the digest
//! of its file and by its pull request: two pull requests may get letters that are the same to
//! the last byte.
//!
//! The postman keeps one log for all letters with its state, and adds every line to
//! `deliveries.jsonl` in the task folder of the letter too, for those who work there. Both
//! are read: a letter that has been delivered is known again when its file is copied to
//! another folder or working copy, and when one of the logs is lost. The lines of a letter
//! are numbered, so its history reads in one order, also when one log is behind the other.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::letter::{Found, MAILBOX, Name};

/// The name of the log in a task folder.
pub const FILE: &str = "deliveries.jsonl";

/// How a letter ends that the owner does not want carried.
pub const DROPPED: &str = "dropped";

/// How a version of a letter ends when the owner has sent another one.
pub const NOT_CHOSEN: &str = "not chosen";

/// What was done with a letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    /// The letter is about to be posted. Without `Posted` after it nobody knows whether it went
    /// out, and it is looked for on the pull request.
    Posting,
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
    /// What GitHub knows its pull request by, once it has told.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pull: String,
    /// When the letter was written, in unix seconds: a copy made later does not tell. 0 in a
    /// log of an earlier build.
    #[serde(default)]
    pub written: i64,
    /// What was done.
    pub step: Step,
    /// More about it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// A letter as it is looked up in the log.
#[derive(Clone, Copy, Debug)]
pub struct Key<'a> {
    /// The letter.
    pub found: &'a Found,
    /// What tells the repository of its project from others; empty when nobody knows.
    pub project: &'a str,
    /// What GitHub knows its pull request by; empty while GitHub has not told.
    pub pull: &'a str,
}

impl Key<'_> {
    /// Whether the line is about a letter of the same pull request, given that the name of the
    /// file or what is in it is the same. The very file is, whatever has become of its
    /// repository.
    fn is_pull_of(&self, entry: &Entry) -> bool {
        if Path::new(&entry.letter) == self.found.path {
            true
        } else if self.pull.is_empty() || entry.pull.is_empty() {
            !self.project.is_empty() && self.project == entry.project
        } else {
            self.pull == entry.pull
        }
    }

    /// Whether the line is about this very letter: it has the same pull request, or lies in the
    /// same working copy, wherever that leads now.
    fn is_letter_of(&self, entry: &Entry) -> bool {
        let is_beside = || Path::new(&entry.letter).starts_with(self.found.top.join(MAILBOX));
        entry.sha256 == self.found.sha256 && (self.is_pull_of(entry) || is_beside())
    }

    /// Whether the line is about a letter that is the same and whose file is gone. It may have been
    /// moved here, or be one of another pull request.
    fn may_have_been(&self, entry: &Entry) -> bool {
        entry.sha256 == self.found.sha256 && !Path::new(&entry.letter).exists()
    }

    /// Whether the line is known to be about another pull request. Without what GitHub knows that
    /// one by, the address tells.
    fn is_elsewhere(&self, entry: &Entry) -> bool {
        let differ = |ours: &str, theirs: &str| !theirs.is_empty() && ours != theirs;
        !self.pull.is_empty()
            && if entry.pull.is_empty() {
                differ(self.project, &entry.project)
            } else {
                differ(self.pull, &entry.pull)
            }
    }
}

/// What the log tells of one letter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// It was about to be posted to the pull request.
    pub posting: bool,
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
    /// It went to another pull request, or may have done so.
    pub elsewhere: bool,
    /// All this is told of a letter that is the same and whose file is gone.
    pub moved: bool,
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

    /// Whether anything was done with the letter itself. What the owner was told of it does not
    /// count: that may have been the very question whether it is another one.
    fn has_history(&self, key: Key) -> bool {
        let mut own = self.entries.iter().filter(|entry| key.is_letter_of(entry));
        own.any(|entry| !matches!(entry.step, Step::Telling | Step::Told))
    }

    /// The lines about the letter. One with which nothing was done may have been moved here: then
    /// those about a letter that is the same and whose file is gone, too.
    fn history<'a>(&'a self, key: Key<'a>) -> Vec<&'a Entry> {
        let moved = !self.has_history(key);
        self.entries
            .iter()
            .filter(|entry| key.is_letter_of(entry) || moved && key.may_have_been(entry))
            .collect()
    }

    /// Whether `entry`, which need not be in the log, belongs to the history of the letter.
    pub fn is_history_of(&self, key: Key, entry: &Entry) -> bool {
        key.is_letter_of(entry) || key.may_have_been(entry) && !self.has_history(key)
    }

    /// What was done with the letter.
    pub fn progress(&self, key: Key) -> Progress {
        let mut history = self.history(key);
        history.sort_by_key(|entry| (entry.n, entry.ts));
        let mut progress = Progress {
            moved: !self.has_history(key) && history.iter().any(|entry| !key.is_letter_of(entry)),
            ..Progress::default()
        };
        for entry in history {
            if key.is_elsewhere(entry) {
                match entry.step {
                    Step::Posting | Step::Posted | Step::Copied | Step::Woken => {
                        progress.elsewhere = true;
                    }
                    // Nobody knows whether it is the same letter.
                    Step::Closed if progress.moved => progress.elsewhere = true,
                    // What has ended stays so, wherever its repository leads now.
                    Step::Closed => progress.closed = Some(entry.detail.clone()),
                    Step::Asked => progress.closed = None,
                    Step::Telling | Step::Told => {}
                }
                continue;
            }
            match entry.step {
                Step::Posting => progress.posting = true,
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

    /// When the letter was written, as far as the log knows.
    pub fn written(&self, key: Key) -> Option<i64> {
        self.history(key)
            .into_iter()
            .filter(|entry| entry.written > 0)
            .map(|entry| entry.written)
            .min()
    }

    /// Whether there is a line about this very file with what is in it now.
    pub fn knows_file(&self, found: &Found) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.sha256 == found.sha256 && Path::new(&entry.letter) == found.path)
    }

    /// How many lines there are about letters with the digest `sha256`, of any pull request.
    pub fn lines(&self, sha256: &str) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.sha256 == sha256)
            .count()
    }

    /// What GitHub knows the pull requests by, as it has told before: by the address of the
    /// repository and the number in the name of the letter.
    pub fn pulls(&self) -> HashMap<(String, u64), String> {
        self.entries
            .iter()
            .filter(|entry| !entry.pull.is_empty())
            .filter_map(|entry| {
                let file = Path::new(&entry.letter).file_name()?.to_str()?;
                let number = (entry.project.clone(), Name::parse(file)?.pr);
                Some((number, entry.pull.clone()))
            })
            .collect()
    }

    /// The lines about a letter of the same file name and pull request that held something else.
    fn others<'a>(&'a self, key: Key<'a>) -> impl Iterator<Item = &'a Entry> {
        self.entries.iter().filter(move |entry| {
            Path::new(&entry.letter).file_name() == key.found.path.file_name()
                && entry.sha256 != key.found.sha256
                && key.is_pull_of(entry)
        })
    }

    /// Whether the letter went out, or was dropped, while it held something else. One that was
    /// only refused may be put right.
    pub fn went_out_changed(&self, key: Key) -> bool {
        self.others(key).any(|entry| match entry.step {
            Step::Posted | Step::Copied | Step::Woken => true,
            Step::Posting | Step::Telling | Step::Told | Step::Asked => false,
            Step::Closed => entry.detail == DROPPED,
        })
    }

    /// The digests of what the letter held before and was about to be posted as.
    pub fn unconfirmed(&self, key: Key) -> Vec<String> {
        self.others(key)
            .filter(|entry| entry.step == Step::Posting)
            .map(|entry| entry.sha256.clone())
            .collect()
    }

    /// Whether the owner has sent the letter while it held something else.
    pub fn was_another_asked(&self, key: Key) -> bool {
        self.others(key).any(|entry| entry.step == Step::Asked)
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
    use crate::letter::Kind;

    fn entry(letter: &str, sha256: &str, step: Step, detail: &str) -> Entry {
        Entry {
            n: 0,
            ts: 1,
            project: "github.com/me/p".to_string(),
            letter: letter.to_string(),
            sha256: sha256.to_string(),
            pull: String::new(),
            written: 0,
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
        assert_eq!(progress(&log, "a"), Progress::default());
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
        let Ok(mut beside) = Ledger::read(&state) else {
            panic!("no log is an empty one");
        };
        assert!(beside.include(&folder).is_ok());
        for log in [&log, &kept, &beside] {
            let a = progress(log, "a");
            assert!(a.posted && a.woken && !a.copied && a.closed.is_none());
            assert!(a.told.contains("waits"));
            assert_eq!(progress(log, "b").closed.as_deref(), Some("malformed"));
            let mut log = log.clone();
            let asked = Entry {
                n: 9,
                ..entry("/b", "b", Step::Asked, "s")
            };
            log.entries.push(asked);
            let b = progress(&log, "b");
            assert!(b.closed.is_none() && b.told.is_empty() && b.asked.as_deref() == Some("s"));
            let out = |letter, sha256| log.went_out_changed(key(&found(letter, sha256)));
            assert!(out("/a", "new") && out("/folder/c", "new"));
            // A letter that was refused is put right, and goes.
            assert!(!out("/b", "new") && !out("/d", "new") && !out("/a", "a"));
            let asked = |letter| log.was_another_asked(key(&found(letter, "new")));
            assert!(asked("/folder/b") && !asked("/a"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The letter in the file `letter`.
    fn found(letter: &str, sha256: &str) -> Found {
        Found {
            top: PathBuf::new(),
            path: PathBuf::from(letter),
            file: String::new(),
            name: Name {
                pr: 1,
                round: 1,
                kind: Kind::Review,
            },
            text: Vec::new(),
            sha256: sha256.to_string(),
            written: SystemTime::UNIX_EPOCH,
            letter: Err(String::new()),
        }
    }

    /// The same, as it is looked up when its pull request is not known.
    fn key(found: &Found) -> Key<'_> {
        Key {
            found,
            project: "github.com/me/p",
            pull: "",
        }
    }

    /// What was done with the letter in `/<digest>`.
    fn progress(log: &Ledger, sha256: &str) -> Progress {
        log.progress(key(&found(&format!("/{sha256}"), sha256)))
    }

    #[test]
    fn a_line_without_a_project_still_counts() {
        let line = r#"{"n":1,"ts":1,"letter":"/a","sha256":"a","step":"posted","detail":"sent"}"#;
        let entry = serde_json::from_str::<Entry>(line);
        assert!(entry.is_ok_and(|entry| entry.step == Step::Posted && entry.written == 0));
    }

    /// The same bytes may be a letter of two pull requests, or the same letter in two places.
    #[test]
    fn github_tells_pull_requests_apart_and_else_the_address_does() {
        let there = std::env::temp_dir().join(format!("postman-there-{}", std::process::id()));
        assert!(fs::write(&there, "").is_ok());
        let there = there.to_string_lossy();
        let lines = |letter: &str, pull: &str| Ledger {
            path: PathBuf::new(),
            entries: vec![Entry {
                pull: pull.to_string(),
                written: 5,
                ..entry(letter, "a", Step::Posted, "sent")
            }],
            folders: BTreeSet::new(),
        };
        let (me, other) = ("github.com/me/p", "github.com/other/p");
        // Whether the line is about the letter, and whether it is known to have gone elsewhere.
        let (same, another, elsewhere) = ((true, false), (false, false), (false, true));
        for (letter, known, project, pull, expected) in [
            // GitHub has told of both.
            (&*there, "P1", me, "P1", same),
            (&there, "P1", other, "P1", same),
            (&there, "P1", me, "P2", another),
            // It has not.
            (&there, "", me, "P1", same),
            (&there, "P1", me, "", same),
            (&there, "", other, "P1", another),
            (&there, "P1", "", "", another),
            // The file the log names is gone: it may have been moved here.
            ("/gone/a", "P1", me, "P1", same),
            ("/gone/a", "P1", other, "P2", elsewhere),
            ("/gone/a", "", other, "P2", elsewhere),
            ("/gone/a", "", me, "P2", same),
            ("/gone/a", "P1", other, "", same),
            ("/gone/a", "", other, "", same),
            // The very file, whatever its repository is now.
            ("/here/a", "P1", me, "P1", same),
            ("/here/a", "P1", other, "P2", elsewhere),
            ("/here/a", "", "", "", same),
        ] {
            let (is_same, is_elsewhere) = expected;
            let log = lines(letter, known);
            let case = format!("{letter} {known} {project} {pull}");
            let same = found("/here/a", "a");
            let key = Key {
                found: &same,
                project,
                pull,
            };
            let progress = log.progress(key);
            let told = (progress.posted, progress.elsewhere);
            assert_eq!(told, expected, "{case}");
            let is_told = is_same || is_elsewhere;
            assert_eq!(log.written(key), is_told.then_some(5), "{case}");
            // Of another text only the pull request and the file tell.
            let name = Path::new(letter).file_name().unwrap_or_default();
            let changed = Found {
                path: match letter {
                    "/here/a" => PathBuf::from(letter),
                    _ => Path::new("/here").join(name),
                },
                ..found("", "b")
            };
            let key = Key {
                found: &changed,
                ..key
            };
            let is_known = match letter {
                "/gone/a" => pull == "P1" || known.is_empty() && project == me,
                "/here/a" => true,
                _ => is_same,
            };
            assert_eq!(log.went_out_changed(key), is_known, "{case}");
        }
        let _ = fs::remove_file(&*there);
    }

    /// One with a line of its own does not take over what became of another one.
    #[test]
    fn a_letter_with_a_history_of_its_own_is_not_the_one_that_is_gone() {
        let line = |letter: &str, pull: &str, step, detail| Entry {
            pull: pull.to_string(),
            ..entry(letter, "a", step, detail)
        };
        let mut log = Ledger {
            path: PathBuf::new(),
            entries: vec![
                line("/gone/a", "P1", Step::Posted, "sent"),
                line("/gone/a", "P1", Step::Closed, "woken"),
            ],
            folders: BTreeSet::new(),
        };
        let same = found("/here/a", "a");
        let key = |pull| Key {
            found: &same,
            project: "",
            pull,
        };
        // Whether it is the same is not known, and neither is it before GitHub has told.
        let (known, unknown) = (log.progress(key("P2")), log.progress(key("")));
        assert!(known.closed.is_none() && known.elsewhere && known.moved);
        assert!(unknown.closed.is_some() && !unknown.elsewhere && unknown.moved);
        assert!(log.is_history_of(key("P2"), &log.entries[0]) && !log.knows_file(&same));
        // The question to the owner does not settle it.
        log.entries
            .push(line("/here/a", "P2", Step::Told, "elsewhere"));
        let told = log.progress(key("P2"));
        assert!(told.elsewhere && told.moved && told.told.contains("elsewhere"));
        log.entries.push(line("/here/a", "P2", Step::Posting, ""));
        let own = log.progress(key("P2"));
        assert!(own.closed.is_none() && !own.posted && !own.elsewhere && !own.moved);
        assert!(!log.is_history_of(key("P2"), &log.entries[0]) && log.knows_file(&same));
        // What has ended stays so when its repository leads elsewhere, until the owner sends it.
        log.entries
            .push(line("/here/a", "P2", Step::Closed, DROPPED));
        assert_eq!(log.progress(key("P3")).closed.as_deref(), Some(DROPPED));
        log.entries.push(line("/here/a", "P2", Step::Asked, "s"));
        let asked = log.progress(key("P3"));
        assert!(asked.closed.is_none() && asked.asked.is_none());
    }

    /// A task folder that gets another name stays in its working copy.
    #[test]
    fn a_letter_is_known_in_every_folder_of_its_working_copy() {
        let log = |letter: &str| Ledger {
            path: PathBuf::new(),
            entries: vec![Entry {
                project: String::new(),
                ..entry(letter, "a", Step::Closed, DROPPED)
            }],
            folders: BTreeSet::new(),
        };
        let here = Found {
            top: PathBuf::from("/app"),
            ..found("/app/_docs/tasks/new/a", "a")
        };
        let key = Key {
            found: &here,
            project: "",
            pull: "",
        };
        let closed = |letter: &str| {
            let progress = log(letter).progress(key);
            progress.closed.is_some() && !progress.moved
        };
        assert!(closed("/app/_docs/tasks/old/a"));
        assert!(!closed("/app/inner/_docs/tasks/old/a") && !closed("/app-too/_docs/tasks/old/a"));
    }

    #[test]
    fn a_letter_is_as_old_as_the_log_tells() {
        let written = |written, sha256| Entry {
            written,
            ..entry("/a", sha256, Step::Told, "")
        };
        let log = Ledger {
            path: PathBuf::new(),
            entries: vec![
                written(9, "a"),
                written(0, "a"),
                written(7, "a"),
                written(5, "b"),
            ],
            folders: BTreeSet::new(),
        };
        let at = |sha256| log.written(key(&found("/a", sha256)));
        assert_eq!((at("a"), at("b"), at("c")), (Some(7), Some(5), None));
        assert_eq!((log.lines("a"), log.lines("c")), (3, 0));
    }

    #[test]
    fn the_log_keeps_what_github_knows_a_pull_request_by() {
        let line = |letter: &str, pull: &str| Entry {
            pull: pull.to_string(),
            ..entry(letter, "a", Step::Posted, "sent")
        };
        let log = Ledger {
            path: PathBuf::new(),
            entries: vec![
                line("/a/pr-7-2026-12-15-r1-request.md", "P1"),
                line("/b/pr-7-2026-12-16-r1-review.md", "P2"),
                line("/b/pr-7-2026-12-16-r1-response.md", ""),
                line("/a/pr-8-2026-12-15-r1-request.md", ""),
                line("/a/notes.md", "P3"),
            ],
            folders: BTreeSet::new(),
        };
        let seven = ("github.com/me/p".to_string(), 7);
        assert_eq!(log.pulls(), HashMap::from([(seven, "P2".to_string())]));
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
            assert_eq!(progress(&log, "a").closed.as_deref(), Some(DROPPED));
            // What comes next comes after both.
            assert!(
                log.append(entry("/a", "a", Step::Asked, "s"), Some(&folder))
                    .is_ok()
            );
            assert!(read().is_some_and(|log| progress(&log, "a").closed.is_none()));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
