//! Which repository a working copy belongs to, as `git` tells it.
//!
//! Two working copies may be of one repository although they share nothing on this machine:
//! reviews are done in fresh clones. What the settings of git say is read by git itself, which
//! knows their syntax, the files they include and the addresses they rewrite, and so is where the
//! repository lies and whether its history is whole. No file tells when that has changed, so an
//! answer is good for one look only ([`Repositories::forget`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use disp::detect;

/// How long git may take to answer.
const GIT_WAIT: Duration = Duration::from_secs(3);

/// How many clones of clones are followed.
const CLONES: usize = 8;

/// The question for the git directory that all working copies of a repository share, and whether
/// its history was cut off when it was cloned.
const DIRECTORY: &[&str] = &["rev-parse", "--git-common-dir", "--is-shallow-repository"];

/// The question for the remotes of a repository.
const REMOTES: &[&str] = &["remote", "-v"];

/// The question for the commits without a parent: all clones and forks have them in common.
const FIRST_COMMITS: &[&str] = &["rev-list", "--max-parents=0", "--all"];

/// The question for the settings, where `gh` keeps which remote it was told to use.
const SETTINGS: &[&str] = &["config", "--list", "-z"];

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

/// Whether two [`Repository::id`]s may be of one repository: the host may have another name in
/// the settings of `ssh`, but who it belongs to is told by the rest.
pub fn may_be_one(a: &str, b: &str) -> bool {
    let path = |id: &'_ str| id.split_once('/').map(|(_, path)| path.to_string());
    a == b
        || (!a.starts_with('/') && !b.starts_with('/') && path(a).is_some() && path(a) == path(b))
}

/// A repository on this machine.
#[derive(Clone, Debug)]
struct Copy {
    /// Where git is asked about it: one of its working copies, or its git directory.
    at: PathBuf,
    /// The git directory all its working copies share.
    directory: PathBuf,
    /// Whether its history is whole.
    whole: bool,
}

/// What is known of the repository of a working copy.
#[derive(Clone, Debug)]
pub struct Repository {
    /// The repository itself, and those on this machine it was cloned from.
    copies: Vec<Copy>,
    /// The origin of the last of them.
    origin: Option<Address>,
    /// The other remotes of all of them.
    others: Vec<Address>,
    /// The address whose pull requests `gh` takes, and the first of the copies that has it.
    pulls: Option<(PathBuf, Address)>,
}

impl Repository {
    /// What tells this repository from others, the same for all its clones: the address its
    /// pull requests are at, or without one the directory all were cloned from.
    pub fn id(&self) -> String {
        if let Some((_, address)) = &self.pulls {
            return address.to_string();
        }
        let directory = self.copies.last().map(|copy| copy.directory.as_path());
        // It has the name of the directory it is in, as a person calls it.
        let called = directory.map(|dir| match dir.parent() {
            Some(parent) if dir.ends_with(".git") => parent,
            _ => dir,
        });
        called.map_or_else(String::new, |dir| dir.to_string_lossy().into_owned())
    }

    /// Where `gh` finds the pull requests. `None` when no remote leads away from this machine.
    pub fn pulls_at(&self) -> Option<&Path> {
        self.pulls.as_ref().map(|(at, _)| at.as_path())
    }

    /// The names its addresses end with.
    fn names(&self) -> impl Iterator<Item = &str> {
        let pulls = self.pulls.iter().map(|(_, address)| address);
        let all = self.origin.iter().chain(&self.others).chain(pulls);
        all.map(Address::name)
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

/// The repositories git was asked about, and what it answered since the last [`forget`].
///
/// [`forget`]: Repositories::forget
#[derive(Default)]
pub struct Repositories {
    answers: RefCell<HashMap<(PathBuf, &'static str), Option<String>>>,
}

impl Repositories {
    /// Lets git be asked anew: what it told may not be so any more.
    pub fn forget(&self) {
        self.answers.borrow_mut().clear();
    }

    /// The repository of the working copy with the root `top`. `None` when git does not tell.
    pub fn of(&self, top: &Path) -> Option<Repository> {
        let mut found = Repository {
            copies: vec![self.copy(top)?],
            origin: None,
            others: Vec::new(),
            pulls: None,
        };
        loop {
            let at = found.copies.last()?.at.clone();
            let mut near = None;
            let mut far = Vec::new();
            for (name, url) in remotes(&self.git(&at, REMOTES)?) {
                match on_this_machine(&url) {
                    Some(path) if name == "origin" => near = Some(at.join(path)),
                    Some(_) => {}
                    None => far.extend(Address::parse(&url).map(|address| (name, address))),
                }
            }
            if found.pulls.is_none() && !far.is_empty() {
                found.pulls = Some((at.clone(), self.pulls(&at, &far)?));
            }
            for (name, address) in far {
                if name == "origin" {
                    found.origin = Some(address);
                } else {
                    found.others.push(address);
                }
            }
            // A clone of something on this machine: what that is a clone of counts.
            match near.and_then(|path| self.source(&path)) {
                Some(next)
                    if found.copies.len() < CLONES
                        && !found.copies.iter().any(|it| it.directory == next.directory) =>
                {
                    found.copies.push(next);
                }
                _ => return Some(found),
            }
        }
    }

    /// Where the working copy of `theirs` is, seen from `ours`. It is in another repository
    /// when neither a name nor a first commit is the same in both. One with the same name on
    /// another host may be reached by an alias of `ssh`, one with another name may have been
    /// renamed, and one with the same history may be a fork.
    pub fn place(&self, ours: &Repository, theirs: &Repository) -> Place {
        let of_ours = |copy: &Copy| ours.copies.iter().any(|it| it.directory == copy.directory);
        let address = |it: &Repository| it.pulls.as_ref().map(|(_, address)| address.clone());
        if theirs.copies.iter().any(of_ours)
            || (ours.origin.is_some() && ours.origin == theirs.origin)
            || (ours.pulls.is_some() && address(ours) == address(theirs))
        {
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
        let copy = repository.copies.first().filter(|copy| copy.whole)?;
        self.git(&copy.at, FIRST_COMMITS)
            .filter(|commits| !commits.trim().is_empty())
    }

    /// The repository git finds in the directory `at`.
    fn copy(&self, at: &Path) -> Option<Copy> {
        let answer = self.git(at, DIRECTORY)?;
        let (directory, shallow) = answer.trim_end_matches('\n').rsplit_once('\n')?;
        Some(Copy {
            at: at.to_path_buf(),
            directory: fs::canonicalize(at.join(directory)).ok()?,
            whole: shallow == "false",
        })
    }

    /// The repository on this machine that has the address `path`, which git also takes
    /// without `.git` at its end.
    fn source(&self, path: &Path) -> Option<Copy> {
        let mut longer = path.as_os_str().to_owned();
        longer.push(".git");
        [path.to_path_buf(), PathBuf::from(longer)]
            .iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .filter(|path| path.is_dir())
            .find_map(|path| self.copy(&path))
    }

    /// The address whose pull requests `gh` takes in the directory `at` with these remotes: the
    /// one it was told to (`gh repo set-default`), or the first in its own order.
    fn pulls(&self, at: &Path, remotes: &[(String, Address)]) -> Option<Address> {
        let mut remotes: Vec<_> = remotes.iter().collect();
        remotes.sort_by_key(|(name, _)| match name.to_lowercase().as_str() {
            "upstream" => 0,
            "github" => 1,
            "origin" => 2,
            _ => 3,
        });
        let settings = self.git(at, SETTINGS)?;
        let told = |name: &str| {
            let key = format!("remote.{name}.gh-resolved");
            let mut values = settings
                .split('\0')
                .filter_map(|setting| setting.split_once('\n'))
                .filter_map(|(it, value)| (it == key).then_some(value));
            values.next_back()
        };
        remotes
            .iter()
            .find_map(|(name, address)| match told(name)? {
                "base" => Some(address.clone()),
                path => Some(Address {
                    host: address.host.clone(),
                    path: path.to_lowercase(),
                }),
            })
            .or_else(|| remotes.first().map(|(_, address)| address.clone()))
    }

    /// What git answers to `question` in the directory `at`. `None` when it does not answer.
    fn git(&self, at: &Path, question: &'static [&'static str]) -> Option<String> {
        let key = (at.to_path_buf(), question[0]);
        if let Some(answer) = self.answers.borrow().get(&key) {
            return answer.clone();
        }
        let mut git = Command::new("git");
        // Those of the postman's own surroundings say nothing about this repository.
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
            git.env_remove(name);
        }
        // A repository that is out of order is not answered for by one around it.
        if let Some(around) = at.parent() {
            git.env("GIT_CEILING_DIRECTORIES", around);
        }
        // Nothing is fetched to answer.
        git.env("GIT_NO_LAZY_FETCH", "1");
        // Each clone may put other parents in the place of the real ones.
        git.env("GIT_NO_REPLACE_OBJECTS", "1");
        git.env("GIT_GRAFT_FILE", "/dev/null");
        git.arg("-C").arg(at).args(question);
        let answer = detect::run_until(&mut git, Instant::now() + GIT_WAIT).ok();
        self.answers.borrow_mut().insert(key, answer.clone());
        answer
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

/// The path in the address of a repository on this machine. `None` for any other: as git has
/// it, a path has no `:` before its first `/`.
fn on_this_machine(url: &str) -> Option<PathBuf> {
    if let Some(path) = url.strip_prefix("file://") {
        return Some(Path::new("/").join(path));
    }
    let start = url.split('/').next().unwrap_or_default();
    (!start.contains(':')).then(|| PathBuf::from(url))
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

    /// Runs git in `top` as a person would.
    fn git(top: &Path, args: &[&str]) {
        let mut git = Command::new("git");
        git.arg("-C").arg(top).args(args);
        for role in ["AUTHOR", "COMMITTER"] {
            git.env(format!("GIT_{role}_NAME"), "u");
            git.env(format!("GIT_{role}_EMAIL"), "u@localhost");
        }
        git.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stderr(std::process::Stdio::null());
        assert!(
            git.status().is_ok_and(|status| status.success()),
            "{args:?}"
        );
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
        // A fork whose pull requests are those of the repository it was made of, for `gh` too.
        let upstream = format!("{other}[remote \"upstream\"]\n\turl = {github}\n");
        assert_eq!(place(&make("up", &upstream, "up")), Place::Here);
        let own = format!("{upstream}[remote \"origin\"]\n\tgh-resolved = base\n");
        for (name, config, history) in [
            ("fork", from("git@github.com:somebody/app.git"), "fork"),
            ("host", from("git@example.com:owner/app.git"), "host"),
            ("own", own, "own"),
            ("renamed", other.clone(), "app"),
            ("copied", String::new(), "app"),
            ("lost", from("/nowhere/app"), "app"),
            ("new", other.clone(), ""),
        ] {
            let copy = make(name, &config, history);
            assert_eq!(place(&copy), Place::Unknown, "{name}");
        }
        // Settings git cannot read, and a repository it does not take for one.
        assert!(all.of(&make("broken", "[remote", "")).is_none());
        let inner = make("app/inner", &other, "");
        assert!(fs::remove_dir_all(inner.join(".git/objects")).is_ok());
        assert!(all.of(&inner).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A clone may have only the end of the history, or other parents in the place of the real
    /// ones, and its git directory may lie anywhere.
    #[test]
    fn a_history_that_was_cut_off_does_not_make_another_repository() {
        let dir = scratch("cut");
        let top = repository(
            dir.join("app"),
            &from("git@github.com:owner/app.git"),
            "one",
        );
        git(&top, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let url = format!("file://{}", top.display());
        let clone = |name: &str, more: &[&str]| {
            let args = [&["clone", "-q"], more, &[&url, name]].concat();
            git(&dir, &args);
            let copy = dir.join(name);
            let renamed = "git@github.com:owner/former.git";
            git(&copy, &["remote", "set-url", "origin", renamed]);
            copy
        };
        let apart = dir.join("apart").to_string_lossy().into_owned();
        let cut = clone("cut", &["--depth=1", "--separate-git-dir", &apart]);
        git(&cut, &["worktree", "add", "-q", "--detach", "../linked"]);
        let replaced = clone("replaced", &[]);
        git(&replaced, &["replace", "--graft", "HEAD"]);
        git(&replaced, &["checkout", "-q", "--detach"]);
        git(&replaced, &["branch", "-q", "-D", "dev"]);
        let all = Repositories::default();
        let (Some(ours), Some(linked)) = (all.of(&top), all.of(&dir.join("linked"))) else {
            panic!("git tells about both");
        };
        for copy in [&cut, &replaced] {
            let Some(theirs) = all.of(copy) else {
                panic!("git tells about {}", copy.display());
            };
            assert_eq!(
                all.place(&ours, &theirs),
                Place::Unknown,
                "{}",
                copy.display()
            );
        }
        assert!(all.of(&cut).is_some_and(|it| it.id() == linked.id()));
        assert!(
            linked
                .copies
                .iter()
                .all(|copy| copy.directory == Path::new(&apart))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pull_requests_are_where_gh_takes_them() {
        let dir = scratch("pulls");
        let all = Repositories::default();
        let remote = |name: &str, url: &str| format!("[remote \"{name}\"]\n\turl = {url}\n");
        let (me, them) = ("git@github.com:me/app.git", "https://github.com/them/App");
        let pulls = |name: &str, config: &str| {
            let top = repository(dir.join(name), config, "");
            let found = all.of(&top)?;
            let at = found.pulls_at().map(Path::to_path_buf);
            assert!(
                at.is_none_or(|at| at == top || at == dir.join("app.git")),
                "{name}"
            );
            Some(found.id())
        };
        let (ours, theirs) = ("github.com/me/app", "github.com/them/app");
        let fork = remote("origin", me) + &remote("upstream", them);
        let told = |remote: &str, what: &str| {
            format!("{fork}[remote \"{remote}\"]\n\tgh-resolved = {what}\n")
        };
        for (name, config, expected) in [
            ("origin", remote("a", them) + &remote("origin", me), ours),
            (
                "github",
                remote("origin", me) + &remote("GitHub", them),
                theirs,
            ),
            ("upstream", fork.clone(), theirs),
            ("told", told("origin", "base"), ours),
            ("told-name", told("origin", "Them/App"), theirs),
        ] {
            assert_eq!(pulls(name, &config).as_deref(), Some(expected), "{name}");
        }
        // Without an address of its own, where the one it was cloned from has it: git takes the
        // address without `.git` too.
        let bare = repository(dir.join("bare"), &fork, "app").join(".git");
        assert!(fs::rename(bare, dir.join("app.git")).is_ok());
        for (name, origin) in [
            ("local", dir.join("app").to_string_lossy().into_owned()),
            ("relative", "../app.git".to_string()),
        ] {
            assert_eq!(
                pulls(name, &from(&origin)).as_deref(),
                Some(theirs),
                "{name}"
            );
        }
        let alone = dir.join("alone");
        assert_eq!(pulls("alone", "").map(PathBuf::from), Some(alone.clone()));
        let clone = pulls("its-clone", &from(&alone.to_string_lossy()));
        assert_eq!(clone.map(PathBuf::from), Some(alone));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_is_asked_anew_once_its_answers_are_forgotten() {
        let dir = scratch("settings");
        let included = "[include]\n\tpath = ../../included\n";
        let all = Repositories::default();
        let top = repository(dir.join("app"), included, "");
        let id = |origin: &str| {
            assert!(fs::write(dir.join("included"), from(origin)).is_ok());
            all.of(&top).map(|found| found.id())
        };
        assert_eq!(id("a.b:c/d").as_deref(), Some("a.b/c/d"));
        assert_eq!(id("e.f:c/d").as_deref(), Some("a.b/c/d"));
        all.forget();
        assert_eq!(id("e.f:c/d").as_deref(), Some("e.f/c/d"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_is_an_address_on_this_machine() {
        for (url, path) in [
            ("/a/b", "/a/b"),
            ("../a:b/c", "../a:b/c"),
            ("file:///a/b", "/a/b"),
            ("file://localhost/a", "/localhost/a"),
        ] {
            assert_eq!(on_this_machine(url), Some(PathBuf::from(path)), "{url}");
        }
        for url in ["git@a.b:c/d", "a.b:/c", "https://a.b/c", "ssh://a.b/c"] {
            assert_eq!(on_this_machine(url), None, "{url}");
        }
    }
}
