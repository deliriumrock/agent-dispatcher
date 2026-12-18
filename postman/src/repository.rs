//! Which repository a working copy belongs to, as `git` tells it.
//!
//! Two working copies may be of one repository although they share nothing on this machine:
//! reviews are done in fresh clones. What the settings of git say is read by git itself, which
//! knows their syntax, the files they include and the addresses they rewrite, and so is where the
//! repository lies and whether its history is whole. No file tells when that has changed, so an
//! answer is good for one look only ([`Repositories::forget`]).
//!
//! A repository is told by its address, and only when it has no other one: which of several
//! `gh` would take depends on settings that each working copy may have of its own, and a wrong
//! guess shows a letter to strangers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use disp::detect;

/// How long git may take to answer.
const GIT_WAIT: Duration = Duration::from_secs(3);

/// How many places are asked about for one repository: those it was cloned from, and the main working
/// copies of all.
const PLACES: usize = 16;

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
    /// The working copy, the main one of its repository, and those on this machine it was
    /// cloned from.
    copies: Vec<Copy>,
    /// The addresses all of them have away from this machine, each once, and the first of the
    /// copies that has it.
    addresses: Vec<(PathBuf, Address)>,
}

impl Repository {
    /// What tells this repository from others, the same for all its clones: its address, or
    /// without one the directory all were cloned from. `None` when it has several addresses:
    /// nobody knows which of them counts.
    pub fn id(&self) -> Option<String> {
        match self.addresses.as_slice() {
            [] => {
                // It has the name of the directory it is in, as a person calls it.
                let called = main_settings(self.copies.last()?.directory.clone());
                Some(called.to_string_lossy().into_owned())
            }
            [(_, address)] => Some(address.to_string()),
            _ => None,
        }
    }

    /// Its addresses, as a person reads them.
    pub fn addresses(&self) -> Vec<String> {
        self.addresses
            .iter()
            .map(|(_, address)| address.to_string())
            .collect()
    }

    /// Where `gh` finds the pull requests. `None` when no remote leads away from this machine.
    pub fn pulls_at(&self) -> Option<&Path> {
        self.addresses.first().map(|(at, _)| at.as_path())
    }

    /// Notes one more address, that of the copy `at`.
    fn add(&mut self, at: &Path, address: Address) {
        if !self.addresses.iter().any(|(_, known)| *known == address) {
            self.addresses.push((at.to_path_buf(), address));
        }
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

    /// The repository of the working copy with the root `top`. `None` when git does not tell all of
    /// it: an address nobody has seen may be another one.
    pub fn of(&self, top: &Path) -> Option<Repository> {
        let mut found = Repository {
            copies: Vec::new(),
            addresses: Vec::new(),
        };
        let mut known = HashSet::from([top.to_path_buf()]);
        let mut next = VecDeque::from([top.to_path_buf()]);
        // The git directories that lie apart from a main working copy nobody knows the place of.
        let mut apart = HashSet::new();
        while let Some(at) = next.pop_front() {
            if found.copies.len() == PLACES {
                return None;
            }
            let copy = self.copy(&at)?;
            // A linked working copy may have settings of its own, so those of the main one count too,
            // here and wherever a clone was made from.
            let main = main_settings(copy.directory.clone());
            if main == copy.directory && main != at {
                apart.insert(main.clone());
            }
            if known.insert(main.clone()) {
                next.push_back(main);
            }
            found.copies.push(copy);
            let mut remotes = Vec::new();
            for (name, url) in addresses(&self.git(&at, REMOTES)?) {
                match on_this_machine(&url) {
                    // A clone of something on this machine: what that is a clone of counts.
                    Some(path) if name == "origin" => {
                        if path.is_relative() && apart.contains(&at) {
                            return None;
                        }
                        let source = self.source(&at.join(path))?;
                        next.extend(source.filter(|source| known.insert(source.clone())));
                    }
                    Some(_) => {}
                    None => remotes.extend(Address::parse(&url).map(|address| (name, address))),
                }
            }
            if remotes.is_empty() {
                continue;
            }
            let chosen = self.chosen(&at, &remotes)?;
            for address in remotes.into_iter().map(|(_, it)| it).chain(chosen) {
                found.add(&at, address);
            }
        }
        Some(found)
    }

    /// Where the working copy of `theirs` is, seen from `ours`. It is in the same repository
    /// when both are known to have one address, the same. It is in another one when neither a
    /// name nor a first commit is the same in both: one with the same name on another host may
    /// be reached by an alias of `ssh`, one with another name may have been renamed, and one with
    /// the same history may be a fork.
    pub fn place(&self, ours: &Repository, theirs: &Repository) -> Place {
        if ours.id().is_some() && ours.id() == theirs.id() {
            return Place::Here;
        }
        let named = |name: &str| theirs.addresses.iter().any(|(_, it)| it.name() == name);
        if ours.addresses.iter().any(|(_, it)| named(it.name())) {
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

    /// Where the repository on this machine is that has the address `path`, which git also takes
    /// without `.git` at its end. `Some(None)` when there is nothing any more, and `None` when git
    /// does not tell of what is there.
    fn source(&self, path: &Path) -> Option<Option<PathBuf>> {
        let mut longer = path.as_os_str().to_owned();
        longer.push(".git");
        let there: Vec<PathBuf> = [path.to_path_buf(), PathBuf::from(longer)]
            .iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .filter(|path| path.is_dir())
            .collect();
        if there.is_empty() {
            return Some(None);
        }
        there
            .into_iter()
            .find(|path| self.copy(path).is_some())
            .map(Some)
    }

    /// The repositories `gh` was told to take the pull requests of in the directory `at` (`gh repo
    /// set-default`), where that is another one than that of a remote. `None` when git does not
    /// tell.
    fn chosen(&self, at: &Path, remotes: &[(String, Address)]) -> Option<Vec<Address>> {
        let settings = self.git(at, SETTINGS)?;
        let chosen = settings
            .split('\0')
            .filter_map(|setting| setting.split_once('\n'))
            .filter_map(|(key, value)| {
                let name = key.strip_prefix("remote.")?.strip_suffix(".gh-resolved")?;
                let (_, remote) = remotes.iter().find(|(remote, _)| remote == name)?;
                (value != "base").then(|| match value.matches('/').count() {
                    // With the host before the owner and the name.
                    2 => Address::parse(&format!("https://{value}")),
                    _ => Some(Address {
                        host: remote.host.clone(),
                        path: value.to_lowercase(),
                    }),
                })?
            });
        Some(chosen.collect())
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

/// The names and addresses in an answer to [`REMOTES`], those that are only pushed to as well.
fn addresses(answer: &str) -> Vec<(String, String)> {
    answer
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('\t')?;
            let (url, _) = rest.rsplit_once(" (")?;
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

/// Where git goes by the settings of the main working copy, given the git directory all share. Git
/// does not tell where that working copy is when its git directory lies apart, but in the git
/// directory itself the same settings hold.
fn main_settings(directory: PathBuf) -> PathBuf {
    match directory.parent() {
        Some(parent) if directory.ends_with(".git") => parent.to_path_buf(),
        _ => directory,
    }
}

/// The root of the main working copy of the repository that `copy` is a working copy of, where
/// that can be told: a linked one (`git worktree`) has a file `.git` that points into the main one.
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
        // A fork that knows the repository it was made of has two addresses.
        let own = format!("{other}[remote \"upstream\"]\n\turl = {github}\n");
        for (name, config, history) in [
            ("fork", from("git@github.com:somebody/app.git"), "fork"),
            ("host", from("git@example.com:owner/app.git"), "host"),
            ("own", own.clone(), "own"),
            ("renamed", other.clone(), "app"),
            ("copied", String::new(), "app"),
            ("lost", from("/nowhere/app"), "app"),
            ("new", other.clone(), ""),
        ] {
            let copy = make(name, &config, history);
            assert_eq!(place(&copy), Place::Unknown, "{name}");
        }
        // Of two with the same two addresses nobody knows which either goes by.
        let twins = ["own", "own-too"].map(|name| all.of(&make(name, &own, name)));
        let [Some(a), Some(b)] = twins else {
            panic!("git tells about both");
        };
        assert_eq!(all.place(&a, &b), Place::Unknown);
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

    /// What `gh` would take of several depends on settings each working copy may have.
    #[test]
    fn a_repository_is_known_by_its_only_address() {
        let dir = scratch("addresses");
        let all = Repositories::default();
        let remote = |name: &str, url: &str| format!("[remote \"{name}\"]\n\turl = {url}\n");
        let (me, them) = ("git@github.com:me/app.git", "https://github.com/them/App");
        let (ours, theirs) = ("github.com/me/app", "github.com/them/app");
        let found = |name: &str| {
            let Some(found) = all.of(&dir.join(name)) else {
                panic!("git tells about {name}");
            };
            let addresses = found.addresses();
            let id = found.id();
            assert_eq!(id.is_some(), addresses.len() < 2, "{name}");
            assert_eq!(found.pulls_at().is_some(), !addresses.is_empty(), "{name}");
            (id, addresses, found.pulls_at().map(Path::to_path_buf))
        };
        let origin = remote("origin", me);
        let told = |what: &str| format!("{origin}\tgh-resolved = {what}\n");
        for (name, config, expected) in [
            ("one", origin.clone(), vec![ours]),
            (
                "twice",
                origin.clone() + &remote("web", "https://github.com/Me/app"),
                vec![ours],
            ),
            ("base", told("base"), vec![ours]),
            ("itself", told("Me/App"), vec![ours]),
            ("itself-there", told("github.com/me/app"), vec![ours]),
            (
                "fork",
                origin.clone() + &remote("upstream", them),
                vec![ours, theirs],
            ),
            ("told", told("them/app"), vec![ours, theirs]),
            (
                "told-there",
                told("git.example.com/me/app"),
                vec![ours, "git.example.com/me/app"],
            ),
            (
                "pushed",
                format!("{origin}\tpushurl = {them}\n"),
                vec![ours, theirs],
            ),
            (
                "backup",
                origin.clone() + &remote("backup", "/mnt/app"),
                vec![ours],
            ),
        ] {
            let top = repository(dir.join(name), &config, "");
            assert_eq!(found(name).1, expected, "{name}");
            assert_eq!(found(name).2, Some(top), "{name}");
        }
        // Without an address of its own, where the one it was cloned from has it: git takes the
        // address without `.git` too. And with one of its own both count.
        let bare = repository(dir.join("bare"), &origin, "app").join(".git");
        let app = dir.join("app.git");
        assert!(fs::rename(bare, &app).is_ok());
        let from_app = from(&dir.join("app").to_string_lossy());
        for (name, config, expected) in [
            ("local", from_app.clone(), vec![ours]),
            ("relative", from("../app.git"), vec![ours]),
            ("both", from_app + &remote("up", them), vec![theirs, ours]),
        ] {
            let top = repository(dir.join(name), &config, "");
            let at = if name == "both" { &top } else { &app };
            assert_eq!(found(name).1, expected, "{name}");
            assert_eq!(found(name).2.as_ref(), Some(at), "{name}");
        }
        let alone = repository(dir.join("alone"), "", "");
        repository(dir.join("clone"), &from(&alone.to_string_lossy()), "");
        for name in ["alone", "clone"] {
            let (id, addresses, _) = found(name);
            assert_eq!(id.map(PathBuf::from), Some(alone.clone()), "{name}");
            assert!(addresses.is_empty(), "{name}");
        }
        // A linked working copy may have an address of its own, instead of the common one or
        // besides it.
        let top = repository(dir.join("main"), &origin, "main");
        git(&top, &["config", "core.repositoryFormatVersion", "0"]);
        git(&top, &["config", "extensions.worktreeConfig", "true"]);
        git(&top, &["worktree", "add", "-q", "--detach", "../linked"]);
        assert_eq!(found("linked").1, [ours]);
        let linked = dir.join("linked");
        git(
            &linked,
            &["config", "--worktree", "remote.origin.url", them],
        );
        all.forget();
        assert_eq!(found("linked").1, [ours, theirs]);
        git(&top, &["config", "--unset", "remote.origin.url"]);
        git(&top, &["config", "--worktree", "remote.origin.url", me]);
        all.forget();
        assert_eq!(found("linked").1, [theirs, ours]);
        assert_eq!(found("main").1, [ours]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Whatever a clone was made from has a main working copy too, and all of them count. An address
    /// nobody could look for is not taken for none.
    #[test]
    fn no_address_on_the_way_to_the_first_repository_is_passed_over() {
        let dir = scratch("chain");
        let extension = "[extensions]\n\tworktreeConfig = true\n";
        let main = repository(dir.join("main"), "", "app");
        git(&main, &["worktree", "add", "-q", "--detach", "../linked"]);
        let settings = "[core]\n\trepositoryformatversion = 0\n".to_string() + extension;
        let own = |url: &str| from(&format!("git@github.com:{url}.git"));
        for (file, text) in [
            ("config", settings),
            ("config.worktree", own("me/app")),
            ("worktrees/linked/config.worktree", own("peer/app")),
        ] {
            assert!(fs::write(main.join(".git").join(file), text).is_ok());
        }
        // A clone of the linked one, and a clone of that.
        git(&dir, &["clone", "-q", "linked", "first"]);
        git(&dir, &["clone", "-q", "first", "second"]);
        let all = Repositories::default();
        for name in ["linked", "first", "second"] {
            let found = all.of(&dir.join(name));
            assert!(found.as_ref().is_some_and(|it| it.id().is_none()), "{name}");
            let mut addresses = found.map(|it| it.addresses()).unwrap_or_default();
            addresses.sort();
            assert_eq!(addresses, ["github.com/me/app", "github.com/peer/app"]);
        }
        // What it was made from is there, and git does not tell of it.
        let broken = repository(dir.join("broken"), &own("me/app"), "app");
        let clone = repository(dir.join("clone"), &from("../broken"), "app");
        let is_known = |top: &Path| Repositories::default().of(top).is_some();
        assert!(is_known(&clone));
        assert!(fs::write(broken.join(".git/config"), "[remote").is_ok());
        assert!(!is_known(&clone));
        // It is gone, and there is nothing to ask about.
        assert!(fs::remove_dir_all(&broken).is_ok());
        assert!(is_known(&clone));
        // Where a path begins that is written in settings whose working copy nobody can find.
        let apart = dir.join("apart").to_string_lossy().into_owned();
        git(&dir, &["init", "-q", "--separate-git-dir", &apart, "moved"]);
        let moved = dir.join("moved");
        git(&moved, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&moved, &["worktree", "add", "-q", "--detach", "../beside"]);
        git(&moved, &["remote", "add", "origin", "../somewhere"]);
        assert!(!is_known(&dir.join("beside")));
        let there = dir.join("somewhere").to_string_lossy().into_owned();
        git(&moved, &["remote", "set-url", "origin", &there]);
        assert!(is_known(&dir.join("beside")));
        // Clones that go in a circle come to an end, and a long row of them is not cut off.
        let circle = repository(dir.join("circle"), &from("../round"), "app");
        repository(dir.join("round"), &from("../circle"), "app");
        assert!(is_known(&circle));
        for at in 0..=PLACES {
            let next = format!("../row-{}", at + 1);
            repository(dir.join(format!("row-{at}")), &from(&next), "");
        }
        assert!(!is_known(&dir.join("row-0")) && is_known(&dir.join("row-3")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Left to itself, git goes up from a repository it cannot open to the one around it.
    #[test]
    fn the_repository_around_one_that_cannot_be_opened_is_not_taken_for_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("around");
        let outer = repository(dir.join("outer"), &from("git@github.com:me/outer.git"), "a");
        let inner = repository(outer.join("in"), &from("git@github.com:me/inner.git"), "b");
        let clone = repository(dir.join("clone"), &from("../outer/in"), "b");
        let address = |top: &Path| {
            let found = Repositories::default().of(top);
            found.map(|it| it.addresses()).unwrap_or_default()
        };
        for part in ["", "HEAD", "objects"] {
            let shut = inner.join(".git").join(part);
            let set = |mode| fs::set_permissions(&shut, fs::Permissions::from_mode(mode));
            assert_eq!(address(&inner), ["github.com/me/inner"], "{part}");
            assert_eq!(address(&clone), ["github.com/me/inner"], "{part}");
            assert!(set(0o000).is_ok());
            let found = [&inner, &clone].map(|top| Repositories::default().of(top).is_some());
            assert!(set(0o755).is_ok());
            assert_eq!(found, [false, false], "{part}");
        }
        assert_eq!(address(&outer), ["github.com/me/outer"]);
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
            all.of(&top).and_then(|found| found.id())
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
