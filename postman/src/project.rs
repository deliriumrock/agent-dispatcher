//! The projects whose letters are carried, and which sessions of disp work in them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use disp::board::Row;
use disp::detect;
use disp::model::Session;

use crate::config::Config;

/// A repository with a mailbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The root of the main working copy: `gh` runs there.
    pub top: PathBuf,
    /// The name of that directory.
    pub name: String,
    /// The roots of the working copies that have task folders.
    pub boxes: BTreeSet<PathBuf>,
}

/// The projects the sessions of disp run in, closed ones too, and those named in the
/// settings. Only repositories with task folders count, and none the settings skip.
pub fn known(rows: &[Row], config: &Config) -> Vec<Project> {
    let dirs = rows
        .iter()
        .flat_map(|row| directories(&row.session))
        .chain(config.projects.iter().cloned());
    let mut found: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for dir in dirs {
        let Some(copy) = detect::git_toplevel(&dir) else {
            continue;
        };
        let top = main_copy(&copy);
        for place in [&top, &copy] {
            if place.join("_docs/tasks").is_dir() {
                found.entry(top.clone()).or_default().insert(place.clone());
            }
        }
    }
    found
        .into_iter()
        .map(|(top, boxes)| Project {
            name: detect::base_name(&top.to_string_lossy()),
            top,
            boxes,
        })
        .filter(|project| !config.skip.contains(&project.name))
        .collect()
}

/// Where a session works, seen from a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// In the repository of the project: in its main working copy, a linked one or a clone.
    Here,
    /// In another repository.
    Elsewhere,
    /// Its record does not tell: it works outside of any repository, or in one that names no
    /// origin, or its directory is gone.
    Unknown,
}

impl Project {
    /// Whether the session works in this project. Reviews are done in fresh clones, so the
    /// repository counts and not the directory.
    pub fn place(&self, session: &Session) -> Place {
        if session.container.is_some() {
            return self.place_in_container(session);
        }
        let places: Vec<Place> = directories(session)
            .iter()
            .map(|dir| self.place_of(dir))
            .collect();
        if places.contains(&Place::Here) {
            Place::Here
        } else if places.is_empty() || places.contains(&Place::Unknown) {
            Place::Unknown
        } else {
            Place::Elsewhere
        }
    }

    /// A container has directories of its own, and shows a working copy in one with the name
    /// it has on this machine.
    fn place_in_container(&self, session: &Session) -> Place {
        let dirs = recorded(session);
        let ours = |dir: &PathBuf| {
            dir.components().any(|part| {
                let mut copies = self.boxes.iter().chain([&self.top]);
                copies.any(|copy| copy.file_name() == Some(part.as_os_str()))
            })
        };
        if dirs.is_empty() {
            Place::Unknown
        } else if dirs.iter().any(ours) {
            Place::Here
        } else {
            Place::Elsewhere
        }
    }

    /// The same for a directory of this machine.
    fn place_of(&self, dir: &Path) -> Place {
        let Some(copy) = detect::git_toplevel(dir) else {
            return Place::Unknown;
        };
        let (copies, origin) = lineage(main_copy(&copy));
        let (own_copies, own_origin) = lineage(self.top.clone());
        if copies.iter().any(|copy| own_copies.contains(copy)) {
            return Place::Here;
        }
        match (origin, own_origin) {
            (Some(theirs), Some(ours)) if theirs == ours => Place::Here,
            // It may be a fork.
            (Some((_, theirs)), Some((_, ours))) if theirs != ours => Place::Elsewhere,
            _ => Place::Unknown,
        }
    }

    /// Whether the session works in this project on `branch`: by its record, which keeps the
    /// branch of its last prompt, or by what its working copy has checked out now.
    pub fn has_on_branch(&self, session: &Session, branch: &str) -> bool {
        self.place(session) == Place::Here
            && (session.branch == branch
                || directories(session).iter().any(|dir| {
                    self.place_of(dir) == Place::Here
                        && detect::project(&dir.to_string_lossy()).1 == branch
                }))
    }
}

/// The directories of this machine a session works in. Those of a session in a container are
/// the container's.
fn directories(session: &Session) -> Vec<PathBuf> {
    if session.container.is_some() {
        return Vec::new();
    }
    recorded(session)
}

/// The directories in the record of a session.
fn recorded(session: &Session) -> Vec<PathBuf> {
    [
        session.root.as_deref(),
        session.project.as_deref(),
        Some(session.cwd.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|dir| dir.starts_with('/'))
    .map(PathBuf::from)
    .collect()
}

/// The root of the main working copy of the repository that `copy` is a working copy of: a
/// linked one (`git worktree`) has a file `.git` that points into the main one.
fn main_copy(copy: &Path) -> PathBuf {
    let pointer = fs::read_to_string(copy.join(".git")).unwrap_or_default();
    pointer
        .trim()
        .strip_prefix("gitdir:")
        .map(|dir| Path::new(dir.trim()))
        .filter(|dir| dir.is_absolute())
        .and_then(|dir| {
            let trees = dir.parent()?;
            let git = trees.parent()?;
            (trees.ends_with("worktrees") && git.ends_with(".git")).then(|| git.parent())?
        })
        .map_or_else(|| copy.to_path_buf(), Path::to_path_buf)
}

/// How many clones of clones are followed.
const CLONES: usize = 8;

/// The repositories the one in `top` was cloned from on this machine, itself included, and the
/// owner and the name of the repository the last of them has as its origin elsewhere.
fn lineage(top: PathBuf) -> (Vec<PathBuf>, Option<(String, String)>) {
    let mut copies = vec![top];
    while copies.len() <= CLONES {
        let Some(url) = copies.last().and_then(|top| origin(top)) else {
            break;
        };
        let local = url.strip_prefix("file://").unwrap_or(&url);
        if !local.starts_with('/') {
            return (copies, owner_and_name(&url));
        }
        match detect::git_toplevel(Path::new(local)).map(|copy| main_copy(&copy)) {
            Some(next) if !copies.contains(&next) => copies.push(next),
            _ => break,
        }
    }
    (copies, None)
}

/// The address of the remote `origin` in the settings of the repository in `top`.
fn origin(top: &Path) -> Option<String> {
    let dot_git = top.join(".git");
    let git = match fs::read_to_string(&dot_git) {
        // A submodule has its repository inside that of the main one.
        Ok(pointer) => top.join(pointer.trim().strip_prefix("gitdir:")?.trim()),
        Err(_) => dot_git,
    };
    let config = fs::read_to_string(git.join("config")).ok()?;
    config
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[remote \"origin\"]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| (key.trim() == "url").then(|| value.trim().to_string()))
}

/// The last two parts of the address of a repository, `<owner>/<name>`: what comes before
/// them is written in many ways.
fn owner_and_name(url: &str) -> Option<(String, String)> {
    let url = url.trim_end_matches('/').to_lowercase();
    let mut parts = url.strip_suffix(".git").unwrap_or(&url).rsplit(['/', ':']);
    let name = parts.next().filter(|part| !part.is_empty())?;
    let owner = parts.next().filter(|part| !part.is_empty())?;
    Some((owner.to_string(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_working_copy_belongs_to_its_repository() {
        let dir = std::env::temp_dir().join(format!("postman-copies-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (main, linked, inner) = (dir.join("main"), dir.join("linked"), dir.join("inner"));
        assert!(fs::create_dir_all(main.join(".git")).is_ok());
        assert!(fs::create_dir_all(&linked).is_ok() && fs::create_dir_all(&inner).is_ok());
        let pointer = format!("gitdir: {}/.git/worktrees/linked\n", main.display());
        assert!(fs::write(linked.join(".git"), pointer).is_ok());
        assert!(fs::write(inner.join(".git"), "gitdir: ../main/.git/modules/inner\n").is_ok());
        assert_eq!(main_copy(&main), main);
        assert_eq!(main_copy(&linked), main);
        // A submodule is a repository of its own.
        assert_eq!(main_copy(&inner), inner);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_is_elsewhere_only_in_another_repository() {
        let dir = std::env::temp_dir().join(format!("postman-places-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let repository = |name: &str, origin: &str| {
            let top = dir.join(name);
            assert!(fs::create_dir_all(top.join(".git")).is_ok());
            assert!(fs::write(top.join(".git/HEAD"), "ref: refs/heads/dev\n").is_ok());
            let config = format!(
                "[remote \"mine\"]\n\turl = git@x:me/mine.git\n[remote \"origin\"]\n\tfetch = +a:b\n\
                 \turl = {origin}\n[branch \"dev\"]\n\tremote = origin\n"
            );
            assert!(origin.is_empty() || fs::write(top.join(".git/config"), config).is_ok());
            top
        };
        let top = repository("app", "git@github.com:Owner/App.git");
        let project = Project {
            name: "app".to_string(),
            boxes: BTreeSet::from([top.clone()]),
            top: top.clone(),
        };
        let clone = repository("clone", &top.to_string_lossy());
        for (here, name) in [
            (top, "app"),
            (
                repository("a", "https://token@github.com/owner/app"),
                "another address",
            ),
            (
                repository("b", &format!("file://{}/.git", clone.display())),
                "a clone of a clone",
            ),
            (clone, "a clone"),
        ] {
            assert_eq!(project.place_of(&here), Place::Here, "{name}");
        }
        let other = repository("c", "git@github.com:owner/other.git");
        assert_eq!(project.place_of(&other), Place::Elsewhere);
        for unknown in [
            repository("d", "git@github.com:somebody/app.git"),
            repository("e", ""),
            repository("f", "/nowhere/app"),
            dir.join("gone"),
        ] {
            assert_eq!(
                project.place_of(&unknown),
                Place::Unknown,
                "{}",
                unknown.display()
            );
        }
        let place = |cwd: &Path, root: Option<&Path>, container: Option<&str>| {
            project.place(&Session {
                cwd: cwd.to_string_lossy().into_owned(),
                root: root.map(|root| root.to_string_lossy().into_owned()),
                container: container.map(str::to_string),
                ..Session::default()
            })
        };
        assert_eq!(place(&other, None, None), Place::Elsewhere);
        // Started in another project, and now somewhere.
        let gone = dir.join("gone");
        assert_eq!(place(&gone, Some(&other), None), Place::Unknown);
        assert_eq!(place(Path::new(""), None, None), Place::Unknown);
        let inside = |cwd: &str| place(Path::new(cwd), None, Some("0a1b2c3d"));
        assert_eq!(inside("/workspaces/app/src"), Place::Here);
        assert_eq!(inside("/workspaces/other"), Place::Elsewhere);
        assert_eq!(inside(""), Place::Unknown);
        let _ = fs::remove_dir_all(&dir);
    }
}
