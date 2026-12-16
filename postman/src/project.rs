//! The projects whose letters are carried, and which sessions of disp work in them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use disp::board::Row;
use disp::detect::{self, base_name};
use disp::model::Session;

use crate::config::Config;
use crate::container::Containers;
use crate::repository::{Place, Repositories, Repository, main_copy, name_of};

/// What git and the container engine told about directories.
#[derive(Default)]
pub struct Places {
    repositories: Repositories,
    containers: Containers,
}

/// A repository with a mailbox: all its clones on this machine together.
#[derive(Clone)]
pub struct Project {
    /// The root of a main working copy: `gh` runs there.
    pub top: PathBuf,
    /// The name of that directory.
    pub name: String,
    /// The roots of the working copies that have task folders.
    pub boxes: BTreeSet<PathBuf>,
    /// What git tells of it. `None`: nothing now, and nobody knows which one it is.
    repository: Option<Repository>,
    places: Rc<Places>,
}

/// The projects the sessions of disp run in, closed ones too, and those named in the
/// settings. Only repositories with task folders count, and none the settings skip.
pub fn known(rows: &[Row], config: &Config, places: &Rc<Places>) -> Vec<Project> {
    let dirs = rows
        .iter()
        .map(|row| &row.session)
        .filter(|session| session.container.is_none())
        .flat_map(recorded)
        .chain(config.projects.iter().cloned());
    let mut boxes: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for dir in dirs {
        let Some(copy) = detect::git_toplevel(&dir) else {
            continue;
        };
        let top = main_copy(&copy);
        for place in [&top, &copy] {
            if place.join("_docs/tasks").is_dir() {
                boxes.entry(top.clone()).or_default().insert(place.clone());
            }
        }
    }
    // Clones of one repository have one set of pull requests, and so one mailbox.
    let mut found: BTreeMap<String, Project> = BTreeMap::new();
    let mut skipped = BTreeSet::new();
    for (top, boxes) in boxes {
        let repository = places.repositories.of(&top);
        let id = match &repository {
            Some(repository) => repository.id(),
            None => top.to_string_lossy().into_owned(),
        };
        let name = base_name(&top.to_string_lossy());
        if [name.as_str(), name_of(&id)]
            .iter()
            .any(|name| config.skip.iter().any(|skip| skip == name))
        {
            skipped.insert(id.clone());
        }
        let named_as_it = |name: &str| name.to_lowercase() == name_of(&id);
        match found.get_mut(&id) {
            Some(project) => {
                project.boxes.extend(boxes);
                if named_as_it(&name) && !named_as_it(&project.name) {
                    (project.top, project.name) = (top, name);
                }
            }
            None => {
                let project = Project {
                    top,
                    name,
                    boxes,
                    repository,
                    places: Rc::clone(places),
                };
                found.insert(id, project);
            }
        }
    }
    found.retain(|id, _| !skipped.contains(id));
    found.into_values().collect()
}

impl Project {
    /// What tells its repository from others. `None` when git does not tell.
    pub fn id(&self) -> Option<String> {
        self.repository.as_ref().map(Repository::id)
    }

    /// Whether the session works in this project. Reviews are done in fresh clones, so the
    /// repository counts and not the directory. A session is elsewhere only when everything
    /// in its record is.
    pub fn place(&self, session: &Session) -> Place {
        let places: Vec<Place> = self
            .directories(session)
            .iter()
            .map(|dir| {
                dir.as_ref()
                    .map_or(Place::Unknown, |dir| self.place_of(dir))
            })
            .collect();
        if places.contains(&Place::Here) {
            Place::Here
        } else if places.is_empty() || places.contains(&Place::Unknown) {
            Place::Unknown
        } else {
            Place::Elsewhere
        }
    }

    /// The same for a directory of this machine.
    fn place_of(&self, dir: &Path) -> Place {
        let all = &self.places.repositories;
        let theirs = detect::git_toplevel(dir).and_then(|copy| all.of(&main_copy(&copy)));
        let (Some(ours), Some(theirs)) = (&self.repository, theirs) else {
            return Place::Unknown;
        };
        match all.place(ours, &theirs) {
            // What was there had perhaps a repository of its own.
            Place::Elsewhere if !dir.is_dir() => Place::Unknown,
            place => place,
        }
    }

    /// Whether the session works in this project on `branch`: by its record, which keeps the
    /// branch of its last prompt, or by what its working copy has checked out now.
    pub fn has_on_branch(&self, session: &Session, branch: &str) -> bool {
        self.place(session) == Place::Here
            && (session.branch == branch
                || self.directories(session).iter().flatten().any(|dir| {
                    self.place_of(dir) == Place::Here
                        && detect::project(&dir.to_string_lossy()).1 == branch
                }))
    }

    /// The directories of this machine a session works in; `None` for one of a container of
    /// which nobody knows where it lies.
    fn directories(&self, session: &Session) -> Vec<Option<PathBuf>> {
        recorded(session)
            .into_iter()
            .map(|dir| match &session.container {
                Some(container) => self.places.containers.outside(container, &dir),
                None => Some(dir),
            })
            .collect()
    }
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
