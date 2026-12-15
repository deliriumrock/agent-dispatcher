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

impl Project {
    /// The directories of the session that lie in this project.
    fn directories_of(&self, session: &Session) -> Vec<PathBuf> {
        directories(session)
            .into_iter()
            .filter(|dir| {
                detect::git_toplevel(dir).is_some_and(|copy| main_copy(&copy) == self.top)
            })
            .collect()
    }

    /// Whether the session works in this project.
    pub fn has(&self, session: &Session) -> bool {
        !self.directories_of(session).is_empty()
    }

    /// Whether the session works in this project on `branch`: by its record, which keeps the
    /// branch of its last prompt, or by what its working copy has checked out now.
    pub fn has_on_branch(&self, session: &Session, branch: &str) -> bool {
        let dirs = self.directories_of(session);
        !dirs.is_empty()
            && (session.branch == branch
                || dirs
                    .iter()
                    .any(|dir| detect::project(&dir.to_string_lossy()).1 == branch))
    }
}

/// The directories a session works in. Those of a session in a container are the
/// container's, not this machine's.
fn directories(session: &Session) -> Vec<PathBuf> {
    if session.container.is_some() {
        return Vec::new();
    }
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
}
