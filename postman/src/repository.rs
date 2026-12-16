//! Which repository a working copy belongs to, as `git` tells it.
//!
//! Two working copies may be of one repository although they share nothing on this machine:
//! reviews are done in fresh clones. What the settings of git say is read by git itself, which
//! knows their syntax, the files they include and the addresses they rewrite.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use disp::detect::{self, base_name};

/// How long git may take to answer.
const GIT_WAIT: Duration = Duration::from_secs(3);

/// How long an answer of git is good for, unless its settings file has changed.
const FRESH: Duration = Duration::from_secs(60);

/// How many clones of clones are followed.
const CLONES: usize = 8;

/// The question for the remotes of a repository.
const REMOTES: &[&str] = &["remote", "-v"];

/// The question for the commits without a parent: all clones and forks have them in common.
const FIRST_COMMITS: &[&str] = &["rev-list", "--max-parents=0", "--all"];

/// The address of a repository, the same for `ssh` and `https`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// The machine, with the port and the user where they are not the usual ones.
    host: String,
    /// The path there, without `.git` at the end.
    path: String,
}

impl Address {
    /// Reads `https://[user@]host[:port]/path`, `ssh://…` and `[user@]host:path`. Whatever is
    /// not known to make no difference is kept.
    fn parse(url: &str) -> Option<Address> {
        let (scheme, (authority, path)) = match url.split_once("://") {
            Some((scheme, rest)) => (scheme, rest.split_once('/')?),
            None => (
                "ssh",
                url.split_once(':')
                    .filter(|(host, _)| !host.contains('/'))?,
            ),
        };
        let (user, server) = authority.rsplit_once('@').unwrap_or(("", authority));
        let usual = match scheme {
            "https" => ":443",
            "http" => ":80",
            "git" => ":9418",
            _ => ":22",
        };
        let server = server.strip_suffix(usual).unwrap_or(server);
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        if server.is_empty() || path.is_empty() {
            return None;
        }
        // With `https` the user is who asks, with `ssh` it may be whose repository it is.
        let host = match user {
            "" | "git" => server.to_string(),
            _ if scheme.starts_with("http") => server.to_string(),
            _ => format!("{user}@{server}"),
        };
        Some(Address {
            host: host.to_lowercase(),
            path: path.to_lowercase(),
        })
    }

    /// The name of the repository.
    fn name(&self) -> &str {
        name_of(&self.path)
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.path)
    }
}

/// The name of the repository with this [`Repository::id`].
pub fn name_of(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// What is known of the repository of a working copy.
#[derive(Clone, Debug)]
pub struct Repository {
    /// Its main working copy, and the repositories on this machine it was cloned from.
    copies: Vec<PathBuf>,
    /// The origin of the last of them.
    origin: Option<Address>,
    /// The other remotes of all of them.
    others: Vec<Address>,
}

impl Repository {
    /// What tells this repository from others, the same for all its clones: the address of
    /// its origin, or without one the directory all were cloned from.
    pub fn id(&self) -> String {
        match (&self.origin, self.copies.last()) {
            (Some(origin), _) => origin.to_string(),
            (None, Some(copy)) => copy.to_string_lossy().into_owned(),
            (None, None) => String::new(),
        }
    }

    /// The names its addresses end with.
    fn names(&self) -> impl Iterator<Item = &str> {
        self.origin.iter().chain(&self.others).map(Address::name)
    }
}

/// Where a working copy is, seen from a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// In the same repository: in its main working copy, a linked one or a clone.
    Here,
    /// In another repository.
    Elsewhere,
    /// Nobody can tell.
    Unknown,
}

/// What git answered, when, and with which settings file.
struct Answer {
    at: Instant,
    settings: Option<(u64, i64, i64)>,
    text: Option<String>,
}

/// The repositories git was asked about.
#[derive(Default)]
pub struct Repositories {
    answers: RefCell<HashMap<(PathBuf, &'static str), Answer>>,
}

impl Repositories {
    /// The repository with the main working copy `top`. `None` when git does not tell.
    pub fn of(&self, top: &Path) -> Option<Repository> {
        let mut found = Repository {
            copies: vec![top.to_path_buf()],
            origin: None,
            others: Vec::new(),
        };
        while found.copies.len() <= CLONES {
            let mut origin = None;
            for (name, url) in remotes(&self.git(found.copies.last()?, REMOTES)?) {
                if name == "origin" {
                    origin = Some(url);
                } else {
                    found.others.extend(Address::parse(&url));
                }
            }
            let Some(url) = origin else {
                break;
            };
            let local = url.strip_prefix("file://").unwrap_or(&url);
            if !local.starts_with('/') {
                found.origin = Address::parse(&url);
                break;
            }
            // A clone of something on this machine: what that is a clone of counts.
            match source(Path::new(local)) {
                Some(next) if !found.copies.contains(&next) => found.copies.push(next),
                _ => break,
            }
        }
        Some(found)
    }

    /// Where the working copy of `theirs` is, seen from `ours`. It is in another repository
    /// when neither a name nor a first commit is the same in both. One with the same name on
    /// another host may be reached by an alias of `ssh`, one with another name may have been
    /// renamed, and one with the same history may be a fork.
    pub fn place(&self, ours: &Repository, theirs: &Repository) -> Place {
        let shared = ours.copies.iter().any(|copy| theirs.copies.contains(copy));
        if shared || (ours.origin.is_some() && ours.origin == theirs.origin) {
            return Place::Here;
        }
        if ours.names().any(|name| theirs.names().any(|it| it == name)) {
            return Place::Unknown;
        }
        match (self.first_commits(ours), self.first_commits(theirs)) {
            (Some(a), Some(b)) if !a.lines().any(|first| b.lines().any(|it| it == first)) => {
                Place::Elsewhere
            }
            _ => Place::Unknown,
        }
    }

    /// The first commits of the repository, a line each. `None` when they are not known: there
    /// are none yet, or the history was cut off when it was cloned.
    fn first_commits(&self, repository: &Repository) -> Option<String> {
        let top = repository.copies.first()?;
        if top.join(".git/shallow").exists() {
            return None;
        }
        self.git(top, FIRST_COMMITS)
            .filter(|commits| !commits.trim().is_empty())
    }

    /// What git answers to `question` in the repository `top`. `None` when it does not answer.
    fn git(&self, top: &Path, question: &'static [&'static str]) -> Option<String> {
        let key = (top.to_path_buf(), question[0]);
        let settings = fs::metadata(top.join(".git/config"))
            .ok()
            .map(|meta| (meta.ino(), meta.mtime(), meta.mtime_nsec()));
        if let Some(answer) = self.answers.borrow().get(&key)
            && answer.settings == settings
            && answer.at.elapsed() < FRESH
        {
            return answer.text.clone();
        }
        let mut git = Command::new("git");
        // Those of the postman's own surroundings say nothing about this repository.
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
            git.env_remove(name);
        }
        // A repository that is out of order is not answered for by one around it.
        if let Some(around) = top.parent() {
            git.env("GIT_CEILING_DIRECTORIES", around);
        }
        // Nothing is fetched to answer.
        git.env("GIT_NO_LAZY_FETCH", "1");
        git.arg("-C").arg(top).args(question);
        let text = detect::run_until(&mut git, Instant::now() + GIT_WAIT).ok();
        let answer = Answer {
            at: Instant::now(),
            settings,
            text: text.clone(),
        };
        self.answers.borrow_mut().insert(key, answer);
        text
    }
}

/// The names and addresses in an answer to [`REMOTES`].
fn remotes(answer: &str) -> Vec<(String, String)> {
    answer
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('\t')?;
            let (url, _) = rest.rsplit_once(" (fetch)")?;
            Some((name.to_string(), url.to_string()))
        })
        .collect()
}

/// The repository on this machine that has the address `path`: the main working copy, or the
/// directory of one without a working copy.
fn source(path: &Path) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    if path.join(".git").exists() {
        Some(main_copy(&path))
    } else if base_name(&path.to_string_lossy()) == ".git" {
        path.parent().map(Path::to_path_buf)
    } else {
        path.join("HEAD").is_file().then_some(path)
    }
}

/// The root of the main working copy of the repository that `copy` is a working copy of: a
/// linked one (`git worktree`) has a file `.git` that points into the main one.
pub fn main_copy(copy: &Path) -> PathBuf {
    let pointer = fs::read_to_string(copy.join(".git")).unwrap_or_default();
    pointer
        .trim()
        .strip_prefix("gitdir:")
        .and_then(|dir| {
            let dir = copy.join(dir.trim());
            let trees = dir.parent()?;
            let git = trees.parent()?;
            if !(trees.ends_with("worktrees") && git.ends_with(".git")) {
                return None;
            }
            let top = git.parent()?;
            Some(fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf()))
        })
        .unwrap_or_else(|| copy.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty directory for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("postman-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(&dir).is_ok());
        fs::canonicalize(&dir).unwrap_or(dir)
    }

    /// A repository with these settings, and one commit: the same `history` gives the same.
    fn repository(top: PathBuf, config: &str, history: &str) -> PathBuf {
        for part in ["objects", "refs"] {
            assert!(fs::create_dir_all(top.join(".git").join(part)).is_ok());
        }
        assert!(fs::write(top.join(".git/HEAD"), "ref: refs/heads/dev\n").is_ok());
        if !history.is_empty() {
            let mut git = Command::new("git");
            git.arg("-C").arg(&top);
            git.args(["-c", "user.name=u", "-c", "user.email=u@localhost"]);
            git.args(["commit", "-q", "--allow-empty", "-m", history]);
            git.env("GIT_CONFIG_GLOBAL", "/dev/null");
            git.env("GIT_AUTHOR_DATE", "2026-12-16T00:00:00Z");
            git.env("GIT_COMMITTER_DATE", "2026-12-16T00:00:00Z");
            assert!(git.status().is_ok_and(|status| status.success()));
        }
        assert!(fs::write(top.join(".git/config"), config).is_ok());
        top
    }

    fn from(origin: &str) -> String {
        format!("[remote \"origin\"]\n\turl = {origin}\n")
    }

    #[test]
    fn a_linked_working_copy_belongs_to_its_repository() {
        let dir = scratch("copies");
        let copy = |name: &str, pointer: &str| {
            let copy = dir.join(name);
            assert!(fs::create_dir_all(&copy).is_ok());
            assert!(fs::write(copy.join(".git"), pointer).is_ok());
            copy
        };
        let main = dir.join("main");
        assert!(fs::create_dir_all(main.join(".git/worktrees")).is_ok());
        assert_eq!(main_copy(&main), main);
        let absolute = format!("gitdir: {}/.git/worktrees/a\n", main.display());
        assert_eq!(main_copy(&copy("a", &absolute)), main);
        assert_eq!(
            main_copy(&copy("b", "gitdir: ../main/.git/worktrees/b\n")),
            main
        );
        // A submodule is a repository of its own.
        let inner = copy("inner", "gitdir: ../main/.git/modules/inner\n");
        assert_eq!(main_copy(&inner), inner);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_address_is_the_same_however_it_is_written() {
        let address = Address::parse("git@github.com:Owner/App.git");
        assert!(address.as_ref().is_some_and(|it| it.name() == "app"));
        assert_eq!(
            address.as_ref().map(Address::to_string).as_deref(),
            Some("github.com/owner/app")
        );
        for same in [
            "https://github.com/owner/app",
            "https://token@github.com/owner/app.git/",
            "https://github.com:443/owner/app",
            "ssh://git@github.com:22/owner/app.git",
            "github.com:owner/app",
        ] {
            assert_eq!(Address::parse(same), address, "{same}");
        }
        for other in [
            "git@example.com:owner/app.git",
            "git@github.com:somebody/app.git",
            "https://github.com/group/owner/app",
            "https://github.com:8443/owner/app",
            "somebody@github.com:owner/app",
        ] {
            assert!(
                Address::parse(other).is_some_and(|it| Some(it) != address),
                "{other}"
            );
        }
        for none in ["", "../app", "https://github.com", "git@github.com:"] {
            assert_eq!(Address::parse(none), None, "{none}");
        }
    }

    #[test]
    fn a_repository_is_another_one_only_without_a_name_or_a_commit_in_common() {
        let dir = scratch("repositories");
        let make =
            |name: &str, config: &str, history: &str| repository(dir.join(name), config, history);
        let github = "git@github.com:owner/app.git";
        let top = make("app", &from(github), "app");
        let clone = make("clone", &from(&top.to_string_lossy()), "app");
        let bare = dir.join("mirror.git");
        assert!(fs::rename(make("bare", &from(github), "app").join(".git"), &bare).is_ok());
        assert!(fs::write(dir.join("included"), from(github)).is_ok());
        let all = Repositories::default();
        let place = |copy: &Path| {
            let (Some(ours), Some(theirs)) = (all.of(&top), all.of(copy)) else {
                panic!("git tells about {}", copy.display());
            };
            let place = all.place(&ours, &theirs);
            assert_eq!(all.place(&theirs, &ours), place);
            assert_eq!(
                ours.id() == theirs.id(),
                place == Place::Here,
                "{}",
                copy.display()
            );
            place
        };
        let rewritten = format!(
            "[url \"git@github.com:\"]\n\tinsteadOf = gh:\n{}",
            from("gh:owner/app")
        );
        let quoted = from(&format!("\"{github}\" ; a comment"));
        let shouting = format!("[REMOTE \"origin\"] URL = {github}\n");
        // Addresses that lead to the same one, whatever git can read.
        for (name, config) in [
            ("https", from("https://github.com/owner/app")),
            ("quoted", quoted),
            ("shouting", shouting),
            (
                "including",
                "[include]\n\tpath = ../../included\n".to_string(),
            ),
            ("rewritten", rewritten),
            ("again", from(&format!("file://{}/.git", clone.display()))),
            ("mirrored", from(&bare.to_string_lossy())),
        ] {
            assert_eq!(place(&make(name, &config, "")), Place::Here, "{name}");
        }
        assert_eq!((place(&top), place(&clone)), (Place::Here, Place::Here));
        // Another name and another history.
        let other = from("git@github.com:owner/other.git");
        assert_eq!(place(&make("other", &other, "other")), Place::Elsewhere);
        assert_eq!(place(&make("alone", "", "alone")), Place::Elsewhere);
        let upstream = format!("{other}[remote \"upstream\"]\n\turl = {github}\n");
        for (name, config, history) in [
            ("fork", from("git@github.com:somebody/app.git"), "fork"),
            ("host", from("git@example.com:owner/app.git"), "host"),
            ("upstream", upstream, "upstream"),
            ("renamed", other.clone(), "app"),
            ("copied", String::new(), "app"),
            ("lost", from("/nowhere/app"), "app"),
            ("new", other.clone(), ""),
        ] {
            let copy = make(name, &config, history);
            assert_eq!(place(&copy), Place::Unknown, "{name}");
        }
        let cut = make("cut", &other, "cut");
        assert!(fs::write(cut.join(".git/shallow"), "").is_ok());
        assert_eq!(place(&cut), Place::Unknown);
        // Settings git cannot read, and a repository it does not take for one.
        assert!(all.of(&make("broken", "[remote", "")).is_none());
        let inner = make("app/inner", &other, "");
        assert!(fs::remove_dir_all(inner.join(".git/objects")).is_ok());
        assert!(all.of(&inner).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_of_the_settings_is_seen_at_once() {
        let dir = scratch("settings");
        let all = Repositories::default();
        let id = |origin: &str| {
            let top = repository(dir.join("app"), &from(origin), "");
            all.of(&top).map(|found| found.id())
        };
        assert_eq!(id("a.b:c/d").as_deref(), Some("a.b/c/d"));
        assert_eq!(id("a.b:c/longer").as_deref(), Some("a.b/c/longer"));
        let _ = fs::remove_dir_all(&dir);
    }
}
