//! The delivery log: a line for everything done with a letter. A letter is known by the digest
//! of its file and by its pull request: two pull requests may get letters that are the same to
//! the last byte.
//!
//! The postman keeps one log for all letters with its state, and adds every line to
//! `deliveries.jsonl` in the task folder of the letter too, for those who work there. Both
//! are read: a letter that has been delivered is known again when its file is copied to
//! another folder or working copy, and when one of the logs is lost. The lines are numbered, so the
//! history of a letter reads in one order, also when one log is behind the other, and it is known
//! which of two letters the owner has sent last.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};

use crate::letter::{Found, MAILBOX, Name};

/// The name of the log in a task folder.
pub const FILE: &str = "deliveries.jsonl";

/// How a letter ends that the owner does not want carried.
pub const DROPPED: &str = "dropped";

/// How a version of a letter ends when the owner has sent another one.
pub const NOT_CHOSEN: &str = "not chosen";

/// How a letter ends that a later one has overtaken.
pub const OVERTAKEN: &str = "overtaken";

/// What was done with a letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    /// The letter lies in this file as well, whatever becomes of the repository there. Detail: the
    /// file the log knows it by; empty when nobody knows whether it belongs to the same pull
    /// request.
    Seen,
    /// The letter is about to be posted. Without `Posted` after it nobody knows whether it went
    /// out, and it is looked for on the pull request.
    Posting,
    /// The letter is on the pull request. Detail: `sent`, or `found` when somebody else had
    /// posted it.
    Posted,
    /// The review was copied to `_docs/___result_review.md`.
    Copied,
    /// The postman ended while it typed the letter: it may be in the author's prompt, sent or not.
    /// Detail: the session.
    Typing,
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
#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
pub struct Entry {
    /// The number of the line, higher than those of all lines before it, about whatever letter.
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
    /// When the letter was written, in nanoseconds of unix time: a copy made later does not tell.
    /// Two letters may be written in one second, and one of them overtakes the other.
    #[serde(default, deserialize_with = "nanoseconds")]
    pub written: i64,
    /// Who has signed it: what the letter says is not known any more once its file is gone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// What it says, of one that was about to be posted, as far as a comment can be compared with it
    /// (`Letter::gist`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gist: String,
    /// What was done.
    pub step: Step,
    /// More about it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// What lay in the mailboxes when the owner asked to deliver the letter: the letters with its
    /// number, each by the name of its file and its digest, and the directories that could not be
    /// looked into. The owner has decided past these, and knew of nothing else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub past: Vec<String>,
}

impl Entry {
    /// Whether the line is about a letter of the same pull request as the line `other`: as GitHub
    /// knows the two, or, while it has not told of one of them, by the address.
    fn shares_pull(&self, other: &Entry) -> bool {
        if self.pull.is_empty() || other.pull.is_empty() {
            !self.project.is_empty() && self.project == other.project
        } else {
            self.pull == other.pull
        }
    }

    /// Whether the line tells what the owner has decided about the letter.
    fn is_theirs(&self) -> bool {
        self.step == Step::Asked || self.step == Step::Closed && self.detail == DROPPED
    }

    /// Whether the owner has decided that while GitHub was silent. The address may have led to another
    /// pull request then than it does now.
    fn is_said_in_silence(&self) -> bool {
        self.is_theirs() && self.pull.is_empty()
    }

    /// Whether the line is about the same file, with the same in it.
    fn is_of_file(&self, other: &Entry) -> bool {
        (&self.sha256, &self.letter) == (&other.sha256, &other.letter)
    }
}

/// When a letter was written. The first logs had that in seconds.
fn nanoseconds<'de, D: Deserializer<'de>>(line: D) -> Result<i64, D::Error> {
    const SECOND: i64 = 1_000_000_000;
    let written = i64::deserialize(line)?;
    // In nanoseconds this would be the first quarter of an hour of 1970.
    let is_seconds = written < 1000 * SECOND;
    Ok(if is_seconds {
        written.saturating_mul(SECOND)
    } else {
        written
    })
}

/// Whether a line is about the pull request of a letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stand {
    /// It is.
    Same,
    /// It is about another one.
    Other,
    /// GitHub had not told when the line was written. Where its address leads now, or has led before,
    /// tells nothing of that moment.
    Unknown,
}

/// What the owner has sent after a letter, or at all when they have not sent that one.
#[derive(Debug, Default)]
pub struct Later<'a> {
    /// How the letter ends for that. `None`: it goes on.
    pub ends: Option<&'static str>,
    /// The line about one that would end it, if nobody knows for which pull request the owner has
    /// sent that one, or dropped it since.
    pub unsure: Option<&'a Entry>,
}

/// Whether the owner has dropped a letter after something was done with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropped {
    /// They have not, or only at another pull request.
    No,
    /// For the pull request that is asked about.
    Here,
    /// They have, and nobody knows for which pull request.
    Unsure,
}

/// A letter as the log alone knows it.
#[derive(Clone, Copy, Debug)]
pub struct Known<'a> {
    /// What the name of its file tells.
    pub name: Name,
    /// One of the lines about it.
    pub entry: &'a Entry,
    /// Whether there is one after the owner has sent the letter it is compared with, if they have.
    pub is_since: bool,
    /// Whether it is of the pull request for certain. Else the owner has sent it, or dropped it since,
    /// and nobody knows for which one.
    pub is_sure: bool,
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

    /// Whether the line is about this very letter: it has the same pull request, lies in the same
    /// working copy, wherever that leads now, or is in one of `files`, where the letter is known to
    /// have been ([`Ledger::files`]).
    fn is_letter_of(&self, entry: &Entry, files: &BTreeMap<&Path, Option<&str>>) -> bool {
        let file = Path::new(&entry.letter);
        let is_beside = || file.starts_with(self.found.top.join(MAILBOX));
        let is_there = || {
            let pull = files.get(file);
            pull.is_some_and(|pull| pull.is_none_or(|it| entry.pull.is_empty() || entry.pull == it))
        };
        let is_same = || self.is_pull_of(entry) && !entry.is_said_in_silence();
        entry.sha256 == self.found.sha256 && (is_same() || is_there() || is_beside())
    }

    /// Whether the line is about a letter that is the same and whose file is gone, or of which the
    /// owner has decided while GitHub was silent. It may have been moved here, or be one of another
    /// pull request.
    fn may_have_been(&self, entry: &Entry) -> bool {
        let is_gone = || !Path::new(&entry.letter).exists();
        entry.sha256 == self.found.sha256 && (entry.is_said_in_silence() || is_gone())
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
    /// It may have been typed, and nobody knows what came of it.
    pub typing: bool,
    /// Its author was told.
    pub woken: bool,
    /// What the owner was to be notified about.
    pub telling: BTreeSet<String>,
    /// What the owner was notified about.
    pub told: BTreeSet<String>,
    /// The owner asked to deliver it, to this session if it is not empty.
    pub asked: Option<String>,
    /// What there was when the owner did ([`Entry::past`]), but for what they have sent since: the
    /// last word counts.
    pub past: BTreeSet<String>,
    /// How it ended.
    pub closed: Option<String>,
    /// That was at another pull request, where its address led then.
    pub closed_elsewhere: bool,
    /// Nobody knows at which one that was: GitHub had not told then.
    pub closed_untold: bool,
    /// It went to another pull request, or may have done so.
    pub elsewhere: bool,
    /// All this is told of a letter that is the same and whose file is gone.
    pub moved: bool,
}

/// The delivery log, as it was read.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    path: PathBuf,
    /// What is in the log of the state, as it was read and added to.
    text: Vec<u8>,
    /// The lines of that log in the order they were added, then those of the task folders.
    entries: Vec<Entry>,
    /// How many of them are from the log of the state.
    own: usize,
    /// The task folders whose logs have been read. Such a log goes with its folder.
    folders: BTreeMap<PathBuf, FolderLog>,
    /// How many times one of these has told something, or something else than before.
    read: usize,
}

/// The log in a task folder.
#[derive(Clone, Debug, Default)]
struct FolderLog {
    /// What is in it, as it was read and added to. Neither its length nor its time tells whether
    /// somebody has put another one in its place.
    text: Vec<u8>,
    /// Its lines, as they were read. What was added since is among those of the state.
    entries: Vec<Entry>,
}

impl Ledger {
    /// Reads the log kept with the state; empty when there is none.
    pub fn read(path: &Path) -> io::Result<Ledger> {
        let text = text(path)?;
        let entries = entries(path, &text)?;
        Ok(Ledger {
            path: path.to_path_buf(),
            text,
            own: entries.len(),
            entries,
            ..Ledger::default()
        })
    }

    /// Reads the log of a task folder as well. What it has told before counts no more when there is
    /// something else now.
    pub fn include(&mut self, folder: &Path) -> io::Result<()> {
        let path = folder.join(FILE);
        let text = text(&path)?;
        let is_known = match self.folders.get(folder) {
            Some(known) if known.text == text => return Ok(()),
            known => known.is_some(),
        };
        let entries = entries(&path, &text)?;
        self.read += usize::from(is_known || !entries.is_empty());
        let log = FolderLog { text, entries };
        self.folders.insert(folder.to_path_buf(), log);
        self.entries.truncate(self.own);
        let beside = self.folders.values().flat_map(|log| &log.entries);
        self.entries.extend(beside.cloned());
        Ok(())
    }

    /// The task folders whose logs have been read.
    pub fn folders(&self) -> Vec<PathBuf> {
        self.folders.keys().cloned().collect()
    }

    /// How many times the log of a task folder has told something: it may come while a letter is
    /// looked at, or another one in its place.
    pub fn read_beside(&self) -> usize {
        self.read
    }

    /// Whether the log of the state is as it was read and added to.
    pub fn is_as_left(&self) -> bool {
        text(&self.path).is_ok_and(|text| text == self.text)
    }

    /// The files of the letters that have not ended, as the log of the state tells: it knows them also
    /// when nothing else leads to them any more.
    pub fn open(&self) -> Vec<PathBuf> {
        let mut open: Vec<&Entry> = Vec::new();
        for entry in &self.entries[..self.own] {
            let is_of = |it: &Entry| {
                it.is_of_file(entry) || it.sha256 == entry.sha256 && it.shares_pull(entry)
            };
            match entry.step {
                Step::Closed => open.retain(|it| !is_of(it)),
                // A copy of a letter that has ended has nothing left to be done either.
                Step::Seen if !entry.detail.is_empty() => {
                    if open.iter().any(|it| is_of(it)) {
                        open.push(entry);
                    }
                }
                Step::Telling | Step::Told => {}
                _ => open.push(entry),
            }
        }
        let files: BTreeSet<&str> = open.iter().map(|it| it.letter.as_str()).collect();
        files.into_iter().map(PathBuf::from).collect()
    }

    /// The files the letter is known to have been in: its own, those the log beside it tells of, and
    /// all that are copies of any of them. A copy has the pull request with it that it was found to
    /// be a copy for: what is done with it at another one is a matter of its own.
    fn files<'a>(&'a self, found: &'a Found) -> BTreeMap<&'a Path, Option<&'a str>> {
        let beside = found.path.parent().and_then(|it| self.folders.get(it));
        let mut files: BTreeMap<&Path, Option<&str>> = { beside.into_iter() }
            .flat_map(|it| &it.entries)
            .filter(|entry| entry.sha256 == found.sha256)
            .map(|entry| (Path::new(&entry.letter), None))
            .collect();
        files.insert(&found.path, None);
        let same = || { self.entries.iter() }.filter(|entry| entry.sha256 == found.sha256);
        // One the owner has sent to another pull request since is a letter of its own.
        let is_apart = |seen: &Entry| {
            let sent =
                |entry: &Entry| entry.step == Step::Asked && Path::new(&entry.letter) == found.path;
            same().any(|entry| sent(entry) && !entry.pull.is_empty() && entry.pull != seen.pull)
        };
        let copies: Vec<(&Path, &Path, &str)> = same()
            .filter(|entry| entry.step == Step::Seen && !entry.detail.is_empty())
            .filter(|seen| !is_apart(seen))
            .map(|seen| {
                let (copy, of) = (Path::new(&seen.letter), Path::new(&seen.detail));
                (copy, of, seen.pull.as_str())
            })
            .collect();
        loop {
            let known = files.len();
            for (copy, of, pull) in &copies {
                if files.contains_key(copy) || files.contains_key(of) {
                    files.entry(copy).or_insert(Some(pull));
                    files.entry(of).or_insert(Some(pull));
                }
            }
            if files.len() == known {
                return files;
            }
        }
    }

    /// The lines about the letter, and whether they are only those about one that is the same and
    /// whose file is gone: a letter with which nothing was done may have been moved here. What the
    /// owner was told of it does not count: that may have been the very question.
    fn history<'a>(&'a self, key: Key<'a>) -> (Vec<&'a Entry>, bool) {
        let files = self.files(key.found);
        let (own, others): (Vec<&Entry>, Vec<&Entry>) = { self.entries.iter() }
            .filter(|entry| entry.sha256 == key.found.sha256)
            .partition(|entry| key.is_letter_of(entry, &files));
        let is_done = |entry: &&Entry| !matches!(entry.step, Step::Telling | Step::Told);
        if own.iter().any(is_done) {
            return (own, false);
        }
        let gone = others.into_iter().filter(|entry| key.may_have_been(entry));
        let gone: Vec<&Entry> = gone.collect();
        let is_moved = !gone.is_empty();
        ([own, gone].concat(), is_moved)
    }

    /// Whether anything was done with the letter itself.
    pub fn has_history(&self, key: Key) -> bool {
        let (history, is_moved) = self.history(key);
        let is_done = |entry: &&Entry| !matches!(entry.step, Step::Telling | Step::Told);
        !is_moved && history.iter().any(is_done)
    }

    /// The file the log knows the letter by: the one something was done with first.
    pub fn first_file(&self, key: Key) -> Option<PathBuf> {
        let (history, is_moved) = self.history(key);
        let is_done =
            |entry: &&&Entry| !matches!(entry.step, Step::Seen | Step::Telling | Step::Told);
        let first = { history.iter() }
            .filter(is_done)
            .min_by_key(|entry| entry.n)?;
        (!is_moved).then(|| PathBuf::from(&first.letter))
    }

    /// What was done with the letter.
    pub fn progress(&self, key: Key) -> Progress {
        let (mut history, moved) = self.history(key);
        history.sort_by_key(|entry| (entry.n, entry.ts));
        let mut progress = Progress {
            moved,
            ..Progress::default()
        };
        for entry in history {
            if key.is_elsewhere(entry) || moved && entry.is_said_in_silence() {
                match entry.step {
                    Step::Seen | Step::Posting | Step::Posted | Step::Copied | Step::Woken => {
                        progress.elsewhere = true;
                    }
                    // Nobody knows whether it is the same letter.
                    Step::Typing | Step::Closed if moved => progress.elsewhere = true,
                    // What may be in a prompt, and what has ended, is so wherever its repository
                    // leads now.
                    Step::Typing => progress.typing = true,
                    Step::Closed => {
                        progress.typing = false;
                        progress.closed = Some(entry.detail.clone());
                        progress.closed_elsewhere = true;
                    }
                    // This file was sent, and not only one it is a copy of.
                    Step::Asked if Path::new(&entry.letter) == key.found.path => {
                        progress.typing = false;
                        progress.closed = None;
                    }
                    Step::Asked | Step::Telling | Step::Told => {}
                }
                continue;
            }
            match entry.step {
                Step::Seen => {}
                // The other one may be back, and it is that one that was typed.
                Step::Typing => progress.typing = !moved,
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
                    progress.past = entry.past.iter().cloned().collect();
                    progress.telling.clear();
                    progress.told.clear();
                    progress.typing = false;
                    progress.closed = None;
                }
                Step::Closed => {
                    progress.typing = false;
                    progress.closed = Some(entry.detail.clone());
                    progress.closed_elsewhere = false;
                    progress.closed_untold = entry.pull.is_empty();
                }
            }
        }
        progress
    }

    /// Whether the line is about the pull request of the letter, which is known. When GitHub had not
    /// told of that yet, what the postman did with the file for that line tells, and nothing else does.
    fn stand(&self, key: Key, entry: &Entry) -> Stand {
        let told = |line: &&Entry| !line.pull.is_empty();
        let told = Some(entry).filter(told).or_else(|| {
            { self.entries.iter() }
                .filter(|line| line.is_of_file(entry) && self.is_after(line, entry))
                .filter(|line| told(line) || line.is_theirs())
                .min_by_key(|line| line.n)
                // What the owner did with the file after that is a matter of its own.
                .filter(|line| !line.is_theirs())
        });
        match told {
            Some(line) if line.pull == key.pull => Stand::Same,
            Some(_) => Stand::Other,
            None => Stand::Unknown,
        }
    }

    /// Whether the line `one` was added after the line `other`.
    fn is_after(&self, one: &Entry, other: &Entry) -> bool {
        let place = |line: &Entry| {
            let is_it = |it: &Entry| {
                (it.n, it.ts, it.step) == (line.n, line.ts, line.step)
                    && (&it.sha256, &it.letter) == (&line.sha256, &line.letter)
            };
            self.entries[..self.own].iter().position(is_it)
        };
        match (place(one), place(other)) {
            (Some(one), Some(other)) => one > other,
            // Only the log of a task folder has one of them, or it was added just now.
            _ => one.n > other.n,
        }
    }

    /// The lines that tell that the owner has sent a letter with the number of the one with the name
    /// `name`, and of no earlier round or kind: those after the line `after`, if there is one. With
    /// each how the two stand.
    fn sent<'a>(
        &'a self,
        name: Name,
        after: &'a Entry,
    ) -> impl Iterator<Item = (&'a Entry, Ordering)> {
        { self.entries.iter() }
            .filter(|entry| entry.step == Step::Asked)
            .filter(move |entry| self.is_after(entry, after))
            .filter_map(move |entry| {
                let file = Path::new(&entry.letter).file_name()?.to_str()?;
                let other = Name::parse(file).filter(|other| other.pr == name.pr)?;
                Some((entry, other.order(&name)))
            })
            .filter(|(_, order)| order.is_ge())
    }

    /// The line that tells that the owner has sent the letter, the last one.
    fn asked<'a>(&'a self, key: Key<'a>) -> Option<&'a Entry> {
        let (history, is_moved) = self.history(key);
        { history.into_iter() }
            .filter(|entry| entry.step == Step::Asked)
            .filter(|entry| !key.is_elsewhere(entry) && !(is_moved && entry.is_said_in_silence()))
            .max_by_key(|entry| (entry.n, entry.ts))
    }

    /// Whether the owner has dropped the letter of the line `entry` after that, for the pull request
    /// of the letter `key`. While GitHub was silent the line has only the address or the file, and
    /// that may have led to another one by then.
    fn dropped_after(&self, key: Key, entry: &Entry) -> Dropped {
        let drops = || {
            self.entries.iter().filter(|line| {
                (line.step, line.detail.as_str()) == (Step::Closed, DROPPED)
                    && line.sha256 == entry.sha256
                    && self.is_after(line, entry)
            })
        };
        let is_untold = |line: &Entry| {
            let at = [entry.project.as_str(), key.project];
            let is_there = !line.project.is_empty() && at.contains(&line.project.as_str());
            line.pull.is_empty() && (is_there || line.is_of_file(entry))
        };
        if drops().any(|line| !line.pull.is_empty() && line.pull == key.pull) {
            Dropped::Here
        } else if drops().any(is_untold) {
            Dropped::Unsure
        } else {
            Dropped::No
        }
    }

    /// How a letter ends that the owner has sent, when they have sent another one of its pull
    /// request after it that comes later, or another version of it. Where that one lies, and
    /// whether it is still there, does not matter. One they have dropped since does not count. What
    /// was sent in a place that `is_apart` from that of the letter is another one. Without their word
    /// on this one it is judged as any other, by what became of the later one ([`Ledger::out`]).
    pub fn overruled<'a>(&'a self, key: Key<'a>, is_apart: impl Fn(&Entry) -> bool) -> Later<'a> {
        let Some(asked) = self.asked(key) else {
            return Later::default();
        };
        let (mut order, mut unsure) = (None, None);
        for (sent, how) in self.sent(key.found.name, asked) {
            match (self.stand(key, sent), self.dropped_after(key, sent)) {
                (Stand::Other, _) | (_, Dropped::Here) => {}
                (Stand::Same, Dropped::No) => order = order.max(Some(how)),
                _ if sent.sha256 == key.found.sha256 => {}
                (Stand::Unknown, _) if is_apart(sent) => {}
                _ => unsure = unsure.or(Some(sent)),
            }
        }
        let ends = order.map(|order| match order {
            Ordering::Greater => OVERTAKEN,
            _ => NOT_CHOSEN,
        });
        Later { ends, unsure }
    }

    /// What the letter with the digest `sha256` says ([`Entry::gist`]); empty when no line tells.
    pub fn gist(&self, sha256: &str) -> &str {
        { self.entries.iter() }
            .filter(|entry| entry.sha256 == sha256)
            .map(|entry| entry.gist.as_str())
            .find(|gist| !gist.is_empty())
            .unwrap_or_default()
    }

    /// The digests of the letters that were about to be posted to the pull request, and of which
    /// nobody knows whether they were.
    pub fn attempts(&self, key: Key) -> BTreeSet<&str> {
        let digests = |step: Step| -> BTreeSet<&str> {
            { self.entries.iter() }
                .filter(|entry| entry.step == step && entry.pull == key.pull)
                .map(|entry| entry.sha256.as_str())
                .collect()
        };
        &digests(Step::Posting) - &digests(Step::Posted)
    }

    /// The letters of the pull request that went out, or that the owner has sent, but for those they
    /// have dropped since: each is on the pull request, or may be, whatever has become of its file. One
    /// that was about to be posted is when a comment with it `is_there`, by its name, its digest and its
    /// gist, and may be when that one does not know (`None`). What was sent in a place that `is_apart`
    /// from that of the letter is another one.
    pub fn out<'a>(
        &'a self,
        key: Key<'a>,
        is_there: impl Fn(Name, &str, &str) -> Option<bool>,
        is_apart: impl Fn(&Entry) -> bool,
    ) -> Vec<Known<'a>> {
        use Step::{Asked, Copied, Posted, Posting, Typing, Woken};
        let asked = self.asked(key);
        let mut known: BTreeMap<(&str, &str), Known> = BTreeMap::new();
        for entry in &self.entries {
            let file = Path::new(&entry.letter).file_name();
            let name = file.and_then(|it| it.to_str()).and_then(Name::parse);
            let Some(name) = name.filter(|name| name.pr == key.found.name.pr) else {
                continue;
            };
            let is_out = match entry.step {
                Asked | Copied | Posted | Typing | Woken => Some(true),
                Posting => is_there(name, &entry.sha256, self.gist(&entry.sha256)),
                _ => Some(false),
            };
            if is_out == Some(false) {
                continue;
            }
            let is_sure = match (self.stand(key, entry), self.dropped_after(key, entry)) {
                (Stand::Other, _) | (_, Dropped::Here) => continue,
                (Stand::Unknown, _) if is_apart(entry) => continue,
                (stand, dropped) => {
                    is_out.is_some() && (stand, dropped) == (Stand::Same, Dropped::No)
                }
            };
            let letter = { known.entry((&entry.letter, &entry.sha256)) }.or_insert(Known {
                name,
                entry,
                is_since: false,
                is_sure,
            });
            letter.is_since |= asked.is_none_or(|asked| self.is_after(entry, asked));
            // It may have been sent again after they had dropped it.
            letter.is_sure |= is_sure;
            if !self.is_after(letter.entry, entry) {
                letter.entry = entry;
            }
        }
        known.into_values().collect()
    }

    /// When the letter was written, as far as the log knows. One of another pull request that is the
    /// same and whose file is gone does not tell.
    pub fn written(&self, key: Key) -> Option<i64> {
        let (history, is_moved) = self.history(key);
        { history.into_iter() }
            .filter(|entry| entry.written > 0 && !(is_moved && key.is_elsewhere(entry)))
            .map(|entry| entry.written)
            .min()
    }

    /// Whether the log knows that the letter lies in this very file. What the owner was told of it
    /// does not count.
    pub fn knows_file(&self, found: &Found) -> bool {
        self.entries.iter().any(|entry| {
            entry.sha256 == found.sha256
                && Path::new(&entry.letter) == found.path
                && !matches!(entry.step, Step::Telling | Step::Told)
        })
    }

    /// Whether the log has what came of the typing that `note` tells of, or the note itself. The
    /// number in the note is the one the next line would have had ([`Ledger::next`]): what is known
    /// of an earlier attempt tells nothing of this one, be it in the same second. The first notes
    /// had no number: what came before the owner has sent the letter once more is of an earlier
    /// attempt.
    pub fn knows_typing(&self, note: &Entry) -> bool {
        use Step::{Asked, Closed, Typing, Woken};
        { self.entries.iter() }
            .filter(|entry| (&entry.sha256, &entry.letter) == (&note.sha256, &note.letter))
            .filter(|entry| matches!(entry.step, Asked | Closed | Typing | Woken))
            .filter(|entry| entry.n >= note.n)
            .max_by_key(|entry| entry.n)
            .is_some_and(|entry| entry.step != Asked)
    }

    /// The number the next line gets.
    pub fn next(&self) -> u64 {
        let known = self.entries.iter().map(|entry| entry.n);
        known.max().unwrap_or_default() + 1
    }

    /// Whether there is a line about a letter with the digest `sha256`, of any pull request.
    pub fn knows(&self, sha256: &str) -> bool {
        self.entries.iter().any(|entry| entry.sha256 == sha256)
    }

    /// What all lines about letters with the digest `sha256` tell, as a number: while it is the same,
    /// they are.
    pub fn told(&self, sha256: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        for entry in self.entries.iter().filter(|entry| entry.sha256 == sha256) {
            entry.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Whether the pull request `number` of the repository with the address `project` was once the one
    /// that GitHub knows by `pull`.
    pub fn was_pull(&self, project: &str, number: u64, pull: &str) -> bool {
        self.entries.iter().any(|entry| {
            let file = || Path::new(&entry.letter).file_name()?.to_str();
            (entry.project.as_str(), entry.pull.as_str()) == (project, pull)
                && file()
                    .and_then(Name::parse)
                    .is_some_and(|it| it.pr == number)
        })
    }

    /// The lines about a letter of the same file name and pull request that held something else. What
    /// lay in the same file while that was about another pull request is another letter.
    fn others<'a>(&'a self, key: Key<'a>) -> impl Iterator<Item = &'a Entry> {
        self.entries.iter().filter(move |entry| {
            Path::new(&entry.letter).file_name() == key.found.path.file_name()
                && entry.sha256 != key.found.sha256
                && key.is_pull_of(entry)
                && !key.is_elsewhere(entry)
        })
    }

    /// Whether the letter went out, or was dropped, while it held something else. One that was
    /// only refused may be put right.
    pub fn went_out_changed(&self, key: Key) -> bool {
        self.others(key).any(|entry| match entry.step {
            Step::Posted | Step::Copied | Step::Woken => true,
            Step::Seen | Step::Posting | Step::Typing => false,
            Step::Telling | Step::Told | Step::Asked => false,
            Step::Closed => entry.detail == DROPPED,
        })
    }

    /// The digests of what the letter held before and was about to be posted as, where nobody knows
    /// whether it was.
    pub fn unconfirmed(&self, key: Key) -> BTreeSet<String> {
        let digests = |step: Step| -> BTreeSet<String> {
            { self.others(key) }
                .filter(|entry| entry.step == step)
                .map(|entry| entry.sha256.clone())
                .collect()
        };
        &digests(Step::Posting) - &digests(Step::Posted)
    }

    /// Whether the owner has sent the letter while it held something else.
    pub fn was_another_asked(&self, key: Key) -> bool {
        self.others(key).any(|entry| entry.step == Step::Asked)
    }

    /// Adds a line to the log of the state, then to that of the task folder, if there is one
    /// to add to, and gives it the next number. Returns once the first is on the disk, or with the
    /// error of either.
    pub fn append(&mut self, mut entry: Entry, folder: Option<&Path>) -> io::Result<()> {
        entry.n = self.next();
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        self.entries.insert(self.own, entry);
        self.own += 1;
        // What somebody else has put there since is still to be read.
        let (before, after) = add(&self.path, &line)?;
        if before == self.text {
            self.text = after;
        }
        let Some(folder) = folder else {
            return Ok(());
        };
        let (before, after) = add(&folder.join(FILE), &line)?;
        if let Some(log) = { self.folders.get_mut(folder) }.filter(|log| log.text == before) {
            log.text = after;
        }
        Ok(())
    }
}

/// What is in the log, nothing when there is no such file.
fn text(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => {
            let wrong = format!("{}: {err}", path.display());
            Err(io::Error::new(err.kind(), wrong))
        }
        Ok(text) => Ok(text),
    }
}

/// The lines of the log in the file `path` that holds `text`. What was cut off at its end, by a full
/// disk or with the power, is passed over: a step is taken only once the line before it is there. Any
/// other line that does not read may tell that a letter went out, or that the owner does not want it
/// to, so a log with one is not read in part.
fn entries(path: &Path, text: &[u8]) -> io::Result<Vec<Entry>> {
    text[..end_of_lines(text)]
        .split(|byte| *byte == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.trim_ascii().is_empty())
        .map(|(at, line)| {
            serde_json::from_slice(line).map_err(|_| {
                let wrong = format!("{}: line {} is not an entry", path.display(), at + 1);
                io::Error::new(ErrorKind::InvalidData, wrong)
            })
        })
        .collect()
}

/// Where the lines of a log end, and what was cut off begins.
fn end_of_lines(bytes: &[u8]) -> usize {
    let last = { bytes.iter() }
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    // Only what ends in the middle was cut off. Whatever else is there is a line, in order or not:
    // a person who edits the log may leave out the end of the last one.
    let is_cut =
        serde_json::from_slice::<IgnoredAny>(&bytes[last..]).is_err_and(|err| err.is_eof());
    if is_cut { last } else { bytes.len() }
}

/// Adds a line to the file, in the place of one that was cut off. Returns what was in it before, and
/// what is now.
fn add(path: &Path, line: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let before = text(path)?;
    let end = end_of_lines(&before);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    if end < before.len() {
        file.set_len(u64::try_from(end).map_err(io::Error::other)?)?;
    }
    let is_open = before[..end].last().is_some_and(|last| *last != b'\n');
    let line = format!("{}{line}", if is_open { "\n" } else { "" });
    file.write_all(line.as_bytes())?;
    file.sync_data()?;
    let after = [&before[..end], line.as_bytes()].concat();
    Ok((before, after))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::letter::{Kind, Wrong};

    fn entry(letter: &str, sha256: &str, step: Step, detail: &str) -> Entry {
        Entry {
            n: 0,
            ts: 1,
            project: "github.com/me/p".to_string(),
            letter: letter.to_string(),
            sha256: sha256.to_string(),
            pull: String::new(),
            written: 0,
            from: String::new(),
            gist: String::new(),
            step,
            detail: detail.to_string(),
            past: Vec::new(),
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
            // The owner decides past what there is when they ask, not past what there was.
            for (n, past) in [(10, "before"), (11, "now")] {
                log.entries.push(Entry {
                    n,
                    past: vec![past.to_string()],
                    ..entry("/b", "b", Step::Asked, "s")
                });
            }
            let past = progress(&log, "b").past;
            assert!(past.contains("now") && !past.contains("before"));
            // Whatever came of a typing is known, and nothing of the next one.
            for (letter, n) in [("a", 6), ("c", 5)] {
                let knows = |n| {
                    let file = format!("/{letter}");
                    log.knows_typing(&Entry {
                        n,
                        ..entry(&file, letter, Step::Woken, "s")
                    })
                };
                assert!(knows(n) && !knows(n + 1), "{letter}");
            }
            // One that is the same in another file is another letter.
            let twin = entry("/twin", "a", Step::Woken, "s");
            assert!(!log.knows_typing(&Entry { n: 0, ..twin }));
            let out = |letter, sha256| log.went_out_changed(key(&found(letter, sha256)));
            assert!(out("/a", "new") && out("/folder/c", "new"));
            // A letter that was refused is put right, and goes.
            assert!(!out("/b", "new") && !out("/d", "new") && !out("/a", "a"));
            let asked = |letter| log.was_another_asked(key(&found(letter, "new")));
            assert!(asked("/folder/b") && !asked("/a"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// What the owner has sent for another number, while nobody knew the pull request, is no later
    /// letter of this one.
    #[test]
    fn who_signed_a_letter_that_is_gone_the_last_line_tells() {
        let line = |n, step, from: &str| Entry {
            n,
            pull: "P7".to_string(),
            from: from.to_string(),
            ..entry("/a/pr-7-2026-12-15-r1-response.md", "later", step, "")
        };
        // An earlier postman did not tell that.
        let earlier = line(1, Step::Posted, "");
        for entries in [
            vec![earlier.clone(), line(2, Step::Asked, "hugo")],
            vec![line(2, Step::Asked, "hugo"), earlier],
        ] {
            let log = Ledger {
                entries,
                ..Ledger::default()
            };
            let found = Found {
                name: Name::parse("pr-7-2026-12-15-r2-review.md").expect("a name"),
                ..found("/a/pr-7-2026-12-15-r2-review.md", "review")
            };
            let key = Key {
                pull: "P7",
                ..key(&found)
            };
            let out = log.out(key, |_, _, _| Some(false), |_| false);
            let from: Vec<&str> = out.iter().map(|it| it.entry.from.as_str()).collect();
            assert_eq!(from, ["hugo"]);
        }
    }

    #[test]
    fn a_word_in_silence_is_not_about_a_letter_that_is_the_same() {
        let asked = |n, letter: &str, sha256: &str, pull: &str| Entry {
            n,
            pull: pull.to_string(),
            project: "github.com/me/repo".to_string(),
            ..entry(letter, sha256, Step::Asked, "")
        };
        let later = "/a/pr-7-2026-12-15-r2-review.md";
        for (pull, ends) in [("P7", Some(OVERTAKEN)), ("", None)] {
            let sent = asked(1, "/gone/pr-7-2026-12-15-r1-review.md", "same", pull);
            let log = Ledger {
                entries: vec![sent, asked(2, later, "later", "P7")],
                ..Ledger::default()
            };
            let found = Found {
                name: Name::parse("pr-7-2026-12-15-r1-review.md").expect("a name"),
                ..found("/b/pr-7-2026-12-15-r1-review.md", "same")
            };
            let key = Key {
                project: "github.com/me/repo",
                pull: "P7",
                ..key(&found)
            };
            assert_eq!(log.overruled(key, |_| false).ends, ends, "{pull}");
        }
    }

    #[test]
    fn the_last_word_of_the_owner_is_about_one_number() {
        let asked = |n, letter: &str, pull: &str| Entry {
            n,
            pull: pull.to_string(),
            ..entry(letter, letter, Step::Asked, "")
        };
        let first = "/a/pr-7-2026-12-15-r1-review.md";
        for (later, how) in [
            ("/a/pr-7-2026-12-15-r2-review.md", Some(OVERTAKEN)),
            ("/a/pr-7-2026-12-16-r1-review.md", Some(NOT_CHOSEN)),
            ("/a/pr-7-2026-12-15-r1-request.md", None),
            ("/a/pr-8-2026-12-15-r2-review.md", None),
            ("/a/notes.md", None),
        ] {
            let log = Ledger {
                entries: vec![asked(1, first, "P7"), asked(2, later, "P7")],
                ..Ledger::default()
            };
            let found = Found {
                name: Name::parse("pr-7-2026-12-15-r1-review.md").expect("a name"),
                ..found(first, first)
            };
            let key = Key {
                pull: "P7",
                ..key(&found)
            };
            assert_eq!(log.overruled(key, |_| false).ends, how, "{later}");
            assert!(log.overruled(key, |_| false).unsure.is_none(), "{later}");
            // Sent while GitHub was silent, it may be about another one, whatever its address is.
            let mut log = log;
            log.entries[1].pull.clear();
            let unsure = log.overruled(key, |_| false);
            assert_eq!(unsure.ends, None, "{later}");
            assert_eq!(unsure.unsure.is_some(), how.is_some(), "{later}");
            // One in another repository is no matter of this pull request.
            assert!(log.overruled(key, |_| true).unsure.is_none(), "{later}");
        }
    }

    /// What the owner has sent counts for the pull request it was sent for, and so does what they have
    /// dropped. What nobody can tell is told as such.
    #[test]
    fn the_log_tells_for_which_pull_request_a_letter_was_sent() {
        use Step::{Asked, Closed, Posted};
        let (me, other) = ("github.com/me/p", "github.com/other/p");
        let later = "/b/pr-7-2026-12-15-r2-review.md";
        let copy = "/c/pr-7-2026-12-15-r2-review.md";
        let line = |letter: &str, step, detail: &str, project: &str, pull: &str| Entry {
            project: project.to_string(),
            pull: pull.to_string(),
            ..entry(letter, "later", step, detail)
        };
        let sent = |project, pull| line(later, Asked, "", project, pull);
        let dropped = |letter, project, pull| line(letter, Closed, DROPPED, project, pull);
        let posted = |project, pull| line(later, Posted, "sent", project, pull);
        for (lines, ends, unsure) in [
            (vec![sent(other, "P7")], true, false),
            (vec![sent(me, "P8")], false, false),
            (vec![sent(me, "")], false, true),
            (vec![sent(other, "")], false, true),
            (vec![sent("", "")], false, true),
            // It was dropped for the same one, whatever file that was, or for another one.
            (
                vec![sent(other, "P7"), dropped(copy, me, "P7")],
                false,
                false,
            ),
            (
                vec![sent(other, "P7"), dropped(later, other, "P8")],
                true,
                false,
            ),
            (
                vec![sent(other, "P7"), dropped(later, other, "")],
                false,
                true,
            ),
            (
                vec![sent(other, "P7"), dropped(copy, other, "")],
                false,
                true,
            ),
            (vec![sent(other, "P7"), dropped(copy, me, "")], false, true),
            (vec![sent("", "P7"), dropped(copy, "", "")], true, false),
            (
                vec![
                    sent(other, "P7"),
                    dropped(later, other, ""),
                    dropped(later, me, "P7"),
                ],
                false,
                false,
            ),
            (vec![sent(me, ""), dropped(later, me, "P8")], false, true),
            (vec![sent(other, ""), dropped(copy, me, "P7")], false, false),
            // Nobody knows for which.
            (vec![sent(other, "P7"), dropped(later, "", "")], false, true),
            (vec![sent(other, "P7"), dropped(copy, "", "")], true, false),
            (vec![sent("", ""), dropped(copy, "", "")], false, true),
            (vec![sent(me, "P8"), dropped(later, "", "")], false, false),
            // What the postman did for it tells which one it was, and not what the owner did then.
            (vec![sent(other, ""), posted(other, "P7")], true, false),
            (vec![sent(other, ""), posted(other, "P8")], false, false),
            (
                vec![sent(other, ""), dropped(later, "", ""), posted(other, "P8")],
                false,
                true,
            ),
            // What became of another file does not tell that.
            (
                vec![sent(other, ""), line(copy, Posted, "sent", me, "P7")],
                false,
                true,
            ),
            // The same letter in another place is no later one.
            (
                vec![Entry {
                    sha256: "first".to_string(),
                    ..sent(other, "")
                }],
                false,
                false,
            ),
            // Nor does dropping another letter take it back.
            (
                vec![
                    sent(other, "P7"),
                    Entry {
                        sha256: "more".to_string(),
                        ..dropped(later, me, "P7")
                    },
                ],
                true,
                false,
            ),
            (
                vec![
                    sent(other, ""),
                    dropped(later, "", "P8"),
                    posted(other, "P8"),
                ],
                false,
                true,
            ),
            (vec![dropped(later, me, "P7"), sent(me, "P7")], true, false),
        ] {
            let first = "/a/pr-7-2026-12-15-r1-review.md";
            let asked = Entry {
                pull: "P7".to_string(),
                ..entry(first, "first", Asked, "")
            };
            let mut entries: Vec<Entry> = [asked].into_iter().chain(lines).collect();
            for (n, entry) in (1..).zip(&mut entries) {
                entry.n = n;
            }
            let log = Ledger {
                entries,
                ..Ledger::default()
            };
            let found = Found {
                name: Name::parse("pr-7-2026-12-15-r1-review.md").expect("a name"),
                ..found(first, "first")
            };
            let it = Key {
                pull: "P7",
                ..key(&found)
            };
            let told = log.overruled(it, |_| false);
            let told = (told.ends, told.unsure.is_some());
            let expected = (ends.then_some(OVERTAKEN), unsure);
            assert_eq!(told, expected, "{:?}", &log.entries[1..]);
            // Two projects without an address need not be the same.
            let nowhere = Key {
                pull: "P7",
                project: "",
                ..key(&found)
            };
            let nowhere = log.overruled(nowhere, |_| false);
            let is_known = log.entries[1..].iter().any(|line| !line.pull.is_empty());
            assert!(is_known || nowhere.ends.is_none(), "{:?}", log.entries);
        }
    }

    /// Somebody else writes into the log of a folder right before the postman does.
    #[test]
    fn what_comes_into_the_log_of_a_folder_meanwhile_is_read() {
        let folder = std::env::temp_dir().join(format!("postman-folder-{}", std::process::id()));
        assert!(fs::create_dir_all(&folder).is_ok());
        let mut log = Ledger {
            path: folder.join("own"),
            own: 0,
            entries: Vec::new(),
            ..Ledger::default()
        };
        let mut steps = Vec::new();
        for (theirs, ours, read) in [
            (None, "a", 0),
            (Some("b"), "c", 1),
            (None, "d", 1),
            (Some("e"), "f", 2),
        ] {
            assert!(log.include(&folder).is_ok());
            if let Some(theirs) = theirs {
                let line = serde_json::to_string(&entry("/x", theirs, Step::Posted, "sent"));
                assert!(line.is_ok_and(|line| add(&folder.join(FILE), &line).is_ok()));
            }
            let own = entry("/x", ours, Step::Posted, "sent");
            assert!(log.append(own, Some(&folder)).is_ok());
            assert!(log.include(&folder).is_ok());
            steps.push(log.read_beside() == read);
            assert!(theirs.is_none_or(|theirs| log.knows(theirs)));
        }
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(steps, [true; 4]);
    }

    /// The log tells which letters of a pull request went out, or were sent by the owner, whatever has
    /// become of their files.
    #[test]
    fn the_log_tells_which_letters_went_out() {
        use Step::{Asked, Closed, Copied, Posted, Posting, Seen, Told, Typing, Woken};
        let later = "/a/pr-7-2026-12-15-r2-review.md";
        let line = |letter: &str, step, detail: &str, pull: &str| Entry {
            pull: pull.to_string(),
            ..entry(letter, "later", step, detail)
        };
        let drop = |pull| line(later, Closed, DROPPED, pull);
        let first = |step| Entry {
            sha256: "first".to_string(),
            ..line("/a/pr-7-2026-12-15-r1-review.md", step, "", "P7")
        };
        // Whether it is there, since the first one was sent, and for certain.
        for (lines, expected) in [
            (vec![line(later, Asked, "", "P7")], Some((true, true))),
            (vec![line(later, Posting, "", "P7")], None),
            (vec![line(later, Posting, "", "P8")], None),
            (
                vec![
                    line(later, Posting, "", "P7"),
                    line(later, Posted, "", "P7"),
                ],
                Some((true, true)),
            ),
            (vec![line(later, Asked, "", "")], Some((true, false))),
            (
                vec![line(later, Asked, "", ""), line(later, Posted, "", "P7")],
                Some((true, true)),
            ),
            (
                vec![line(later, Posted, "", "P7"), line(later, Asked, "", "")],
                Some((true, true)),
            ),
            (
                vec![line(later, Asked, "", ""), drop("")],
                Some((true, false)),
            ),
            (vec![line(later, Asked, "", ""), drop("P7")], None),
            (vec![line(later, Posted, "", "P7")], Some((true, true))),
            (vec![line(later, Copied, "", "P7")], Some((true, true))),
            (vec![line(later, Typing, "", "P7")], Some((true, true))),
            (vec![line(later, Woken, "", "P7")], Some((true, true))),
            (vec![line(later, Seen, "", "P7")], None),
            (vec![line(later, Told, "", "P7")], None),
            (vec![line(later, Posted, "", "P8")], None),
            (vec![line("/a/notes.md", Posted, "", "P7")], None),
            (
                vec![line("/a/pr-8-2026-12-15-r2-review.md", Posted, "", "P7")],
                None,
            ),
            (
                vec![line(later, Posted, "", "P7"), first(Asked)],
                Some((false, true)),
            ),
            (
                vec![first(Asked), line(later, Posted, "", "P7")],
                Some((true, true)),
            ),
            (
                vec![
                    line(later, Posted, "", "P7"),
                    first(Asked),
                    line(later, Copied, "", "P7"),
                ],
                Some((true, true)),
            ),
            (vec![line(later, Posted, "", "P7"), drop("P7")], None),
            (
                vec![line(later, Posted, "", "P7"), drop("P8")],
                Some((true, true)),
            ),
            (
                vec![line(later, Posted, "", "P7"), drop("")],
                Some((true, false)),
            ),
            (
                vec![
                    line(later, Posted, "", "P7"),
                    drop(""),
                    line(later, Asked, "", "P7"),
                ],
                Some((true, true)),
            ),
        ] {
            let mut entries = lines;
            for (n, entry) in (1..).zip(&mut entries) {
                entry.n = n;
            }
            let log = Ledger {
                entries,
                ..Ledger::default()
            };
            let found = Found {
                name: Name::parse("pr-7-2026-12-15-r1-review.md").expect("a name"),
                ..found("/a/pr-7-2026-12-15-r1-review.md", "first")
            };
            let key = Key {
                pull: "P7",
                ..key(&found)
            };
            let out = |is_there: Option<bool>, is_apart: bool| -> Vec<(bool, bool)> {
                { log.out(key, |_, _, _| is_there, |_| is_apart).into_iter() }
                    .filter(|known| known.entry.sha256 == "later")
                    .map(|known| (known.is_since, known.is_sure))
                    .collect()
            };
            let expected: Vec<(bool, bool)> = expected.into_iter().collect();
            assert_eq!(out(Some(false), false), expected, "{:?}", log.entries);
            // What was about to be posted is out when the comment is there, and only then.
            let is_try = |entry: &Entry| (entry.step, entry.pull.as_str()) == (Posting, "P7");
            let is_tried = log.entries.iter().all(is_try);
            assert_eq!(log.attempts(key).contains("later"), is_tried);
            for is_there in [Some(true), None] {
                let there = if is_tried {
                    vec![(true, is_there.is_some())]
                } else {
                    expected.clone()
                };
                assert_eq!(out(is_there, false), there, "{:?}", log.entries);
            }
            // In another repository only what GitHub has told of counts.
            let is_told = { log.entries.iter() }.any(|entry| !entry.pull.is_empty());
            let apart = if is_told { expected } else { Vec::new() };
            assert_eq!(out(Some(false), true), apart, "{:?}", log.entries);
        }
    }

    /// The files of letters that have not ended lead to their projects.
    #[test]
    fn the_log_tells_which_letters_have_not_ended() {
        use Step::{Asked, Closed, Posted, Seen, Told};
        let line = |letter: &str, step, detail: &str, pull: &str| Entry {
            pull: pull.to_string(),
            ..entry(letter, "a", step, detail)
        };
        for (lines, open) in [
            (vec![line("/a", Posted, "sent", "P1")], vec!["/a"]),
            (vec![line("/a", Told, "waits", "P1")], vec![]),
            (
                vec![
                    line("/a", Posted, "sent", "P1"),
                    line("/b", Seen, "/a", "P1"),
                ],
                vec!["/a", "/b"],
            ),
            // The end of the one is that of its copies, and of those that come later.
            (
                vec![
                    line("/a", Posted, "sent", "P1"),
                    line("/b", Seen, "/a", "P1"),
                    line("/b", Closed, "woken", "P1"),
                    line("/c", Seen, "/a", "P1"),
                ],
                vec![],
            ),
            // By the address as long as GitHub has not told.
            (
                vec![line("/a", Asked, "", ""), line("/b", Closed, "woken", "")],
                vec![],
            ),
            // Not that of one at another pull request, nor of one nobody knows.
            (
                vec![
                    line("/a", Posted, "sent", "P1"),
                    line("/b", Posted, "sent", "P2"),
                    line("/a", Closed, "woken", "P1"),
                ],
                vec!["/b"],
            ),
            (
                vec![
                    line("/a", Posted, "sent", "P1"),
                    Entry {
                        project: "github.com/other/p".to_string(),
                        ..line("/b", Seen, "", "")
                    },
                    line("/a", Closed, "woken", "P1"),
                ],
                vec!["/b"],
            ),
            // The very file has ended wherever its repository leads now.
            (
                vec![
                    line("/a", Posted, "sent", "P1"),
                    line("/a", Closed, "woken", "P2"),
                ],
                vec![],
            ),
            (
                vec![
                    line("/a", Closed, DROPPED, "P1"),
                    line("/a", Asked, "", "P1"),
                ],
                vec!["/a"],
            ),
        ] {
            let mut log = Ledger {
                path: PathBuf::new(),
                own: lines.len(),
                entries: lines,
                ..Ledger::default()
            };
            let open: Vec<PathBuf> = open.into_iter().map(PathBuf::from).collect();
            assert_eq!(log.open(), open, "{:?}", log.entries);
            // What the log of a folder tells was there without the postman, too.
            log.own = 0;
            assert!(log.open().is_empty());
        }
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
            letter: Err(Wrong::Malformed(String::new())),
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
            entries: vec![Entry {
                pull: pull.to_string(),
                written: 5,
                ..entry(letter, "a", Step::Posted, "sent")
            }],
            ..Ledger::default()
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
            // When one of another pull request was written tells nothing, but for the very file.
            let is_told = is_same || is_elsewhere && letter == "/here/a";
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
            entries: vec![
                line("/gone/a", "P1", Step::Posted, "sent"),
                line("/gone/a", "P1", Step::Closed, "woken"),
            ],
            ..Ledger::default()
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
        assert!(!log.has_history(key("P2")) && !log.knows_file(&same));
        assert_eq!(log.first_file(key("P2")), None);
        // The question to the owner does not settle it.
        log.entries
            .push(line("/here/a", "P2", Step::Told, "elsewhere"));
        let told = log.progress(key("P2"));
        assert!(told.elsewhere && told.moved && told.told.contains("elsewhere"));
        assert!(!log.knows_file(&same));
        log.entries.push(line("/here/a", "P2", Step::Posting, ""));
        let own = log.progress(key("P2"));
        assert!(own.closed.is_none() && !own.posted && !own.elsewhere && !own.moved);
        assert!(log.has_history(key("P2")) && log.knows_file(&same));
        assert_eq!(log.first_file(key("P2")), Some(PathBuf::from("/here/a")));
        // What has ended stays so when its repository leads elsewhere, until the owner sends it.
        log.entries
            .push(line("/here/a", "P2", Step::Closed, DROPPED));
        assert_eq!(log.progress(key("P3")).closed.as_deref(), Some(DROPPED));
        log.entries.push(line("/here/a", "P2", Step::Asked, "s"));
        let asked = log.progress(key("P3"));
        assert!(asked.closed.is_none() && asked.asked.is_none());
    }

    /// The copies of a letter share what became of it, whichever of them the log knows first. What
    /// is done with one at another pull request is its own.
    #[test]
    fn copies_have_one_history_until_the_owner_sends_one_elsewhere() {
        let line = |letter: &str, pull: &str, step, detail: &str| Entry {
            pull: pull.to_string(),
            ..entry(letter, "a", step, detail)
        };
        let mut log = Ledger {
            entries: vec![
                line("/one/a", "P1", Step::Seen, "/two/a"),
                line("/three/a", "P1", Step::Seen, "/one/a"),
                line("/four/a", "P1", Step::Seen, ""),
                line("/two/a", "P1", Step::Posted, "sent"),
            ],
            ..Ledger::default()
        };
        let progress = |log: &Ledger, letter: &str, pull| {
            let same = found(letter, "a");
            log.progress(Key {
                found: &same,
                project: "",
                pull,
            })
        };
        for letter in ["/one/a", "/two/a", "/three/a", "/four/a"] {
            let there = progress(&log, letter, "P2");
            assert!(there.elsewhere && !there.posted && !there.moved, "{letter}");
        }
        assert!(progress(&log, "/one/a", "P1").posted);
        // Once it has ended, so has a copy of a copy, wherever that leads now.
        log.entries
            .push(line("/two/a", "P1", Step::Closed, "woken"));
        for letter in ["/one/a", "/two/a", "/three/a"] {
            assert!(progress(&log, letter, "P2").closed.is_some(), "{letter}");
        }
        log.entries.pop();
        // Dropped at another pull request, where its clone leads now.
        log.entries
            .push(line("/three/a", "P2", Step::Closed, DROPPED));
        assert!(progress(&log, "/three/a", "P2").closed.is_some());
        for letter in ["/one/a", "/two/a"] {
            assert!(progress(&log, letter, "P1").closed.is_none(), "{letter}");
        }
        // Sent there, it goes its own way, and the others go theirs.
        log.entries.push(line("/three/a", "P2", Step::Asked, ""));
        log.entries
            .push(line("/two/a", "P1", Step::Closed, "woken"));
        let sent = progress(&log, "/three/a", "P2");
        assert!(sent.closed.is_none() && sent.asked.is_some());
        assert!(progress(&log, "/one/a", "P2").closed.is_some());
        // Sent again where it belongs, it does not come up where its copies lead.
        log.entries.push(line("/two/a", "P1", Step::Asked, ""));
        assert!(progress(&log, "/one/a", "P2").closed.is_some());
        assert!(progress(&log, "/one/a", "P1").closed.is_none());
        // Of one that only may be a copy the owner tells.
        let perhaps = progress(&log, "/four/a", "P2");
        assert!(perhaps.closed.is_none() && perhaps.elsewhere);
        // The log beside a letter tells where that letter was, and nothing of where another one was
        // whose file holds the same by now.
        for (sha256, is_own) in [("a", true), ("b", false)] {
            let before = entry("/two/a", sha256, Step::Posted, "sent");
            let beside = FolderLog {
                entries: vec![before],
                ..FolderLog::default()
            };
            log.folders = BTreeMap::from([(PathBuf::from("/five"), beside)]);
            let there = progress(&log, "/five/a", "P3");
            assert_eq!(there.moved, !is_own, "{sha256}");
        }
    }

    /// A task folder that gets another name stays in its working copy.
    #[test]
    fn a_letter_is_known_in_every_folder_of_its_working_copy() {
        let log = |letter: &str| Ledger {
            entries: vec![Entry {
                project: String::new(),
                ..entry(letter, "a", Step::Closed, DROPPED)
            }],
            ..Ledger::default()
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
            entries: vec![
                written(9, "a"),
                written(0, "a"),
                written(7, "a"),
                written(5, "b"),
            ],
            ..Ledger::default()
        };
        let at = |sha256| log.written(key(&found("/a", sha256)));
        assert_eq!((at("a"), at("b"), at("c")), (Some(7), Some(5), None));
        assert!(log.knows("a") && !log.knows("c"));
        // The same number of lines may tell something else.
        let mut other = log.clone();
        other.entries[1].step = Step::Closed;
        assert!(other.told("a") != log.told("a") && other.told("b") == log.told("b"));
    }

    #[test]
    fn the_log_keeps_what_github_knows_a_pull_request_by() {
        let line = |letter: &str, pull: &str| Entry {
            pull: pull.to_string(),
            ..entry(letter, "a", Step::Posted, "sent")
        };
        let log = Ledger {
            entries: vec![
                line("/a/pr-7-2026-12-15-r1-request.md", "P1"),
                line("/b/pr-7-2026-12-16-r1-review.md", "P2"),
                line("/b/pr-7-2026-12-16-r1-response.md", ""),
                line("/a/pr-8-2026-12-15-r1-request.md", ""),
                line("/a/notes.md", "P3"),
            ],
            ..Ledger::default()
        };
        let was = |project: &str, number, pull: &str| log.was_pull(project, number, pull);
        let here = "github.com/me/p";
        // Whatever it led to once, not only the last.
        assert!(was(here, 7, "P1") && was(here, 7, "P2"));
        assert!(!was(here, 7, "P3") && !was(here, 8, "P1") && !was("github.com/me/q", 7, "P1"));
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
