//! The projects whose letters are carried, and which sessions of disp work in them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use disp::board::Row;
use disp::detect::{self, base_name};
use disp::model::Session;

use crate::config::Config;
use crate::container::Containers;
use crate::letter::Found;
use crate::repository::{Place, Repositories, Repository, main_copy, name_of};

/// What git and the container engine told about directories.
#[derive(Default)]
pub struct Places {
    repositories: Repositories,
    containers: Containers,
}

impl Places {
    /// Lets git be asked anew.
    pub fn forget(&self) {
        self.repositories.forget();
    }
}

/// The roots of the working copies that have task folders, by the main working copy of each.
pub type Mailboxes = BTreeMap<PathBuf, BTreeSet<PathBuf>>;

/// A repository with a mailbox: all its clones on this machine together.
#[derive(Clone)]
pub struct Project {
    /// What tells its repository from others. `None`: git does not tell now, and nobody knows
    /// which one it is.
    pub id: Option<String>,
    /// Where `gh` is run: where the address is that its pull requests are at.
    pub top: PathBuf,
    /// The name of the directory it is in.
    pub name: String,
    /// The roots of the working copies that have task folders.
    pub boxes: BTreeSet<PathBuf>,
    /// The root of one of its main working copies.
    copy: PathBuf,
    places: Rc<Places>,
}

/// The mailboxes of the projects the sessions of disp run in, closed ones too, and of those
/// named in the settings.
pub fn mailboxes(rows: &[Row], config: &Config) -> Mailboxes {
    let dirs = rows
        .iter()
        .map(|row| &row.session)
        .filter(|session| session.container.is_none())
        .flat_map(recorded)
        .chain(config.projects.iter().cloned());
    let mut boxes = Mailboxes::new();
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
    boxes
}

/// Whether the settings skip the directory with the root `top`, by its name.
pub fn is_skipped(top: &Path, config: &Config) -> bool {
    config.skip.contains(&base_name(&top.to_string_lossy()))
}

/// The projects the mailboxes belong to: the clones of one repository have one set of pull
/// requests, and so one mailbox. Those come first of which an address is known: a letter that
/// was copied elsewhere goes out from there. None the settings skip, by the name of any of its
/// directories or of the repository.
pub fn known(boxes: Mailboxes, config: &Config, places: &Rc<Places>) -> Vec<Project> {
    let mut found: BTreeMap<(u8, String), (u8, Project)> = BTreeMap::new();
    let mut skipped = BTreeSet::new();
    for (top, boxes) in boxes {
        let repository = places.repositories.of(&top);
        let pulls_at = repository.as_ref().and_then(Repository::pulls_at);
        let (id, order) = match &repository {
            Some(repository) => (repository.id(), u8::from(pulls_at.is_none())),
            None => (top.to_string_lossy().into_owned(), 2),
        };
        let key = (order, id.clone());
        if is_skipped(&top, config) || config.skip.iter().any(|skip| skip == name_of(&id)) {
            skipped.insert(key.clone());
        }
        // It is called by the directory that has the name of the repository, or else by one
        // that has its address, not by a clone of that one.
        let name = base_name(&top.to_string_lossy());
        let fits = if name.to_lowercase() == name_of(&id) {
            2
        } else {
            u8::from(pulls_at == Some(top.as_path()))
        };
        let project = Project {
            id: repository.is_some().then_some(id),
            top: pulls_at.unwrap_or(&top).to_path_buf(),
            name,
            boxes: boxes.clone(),
            copy: top,
            places: Rc::clone(places),
        };
        let (best, known) = found.entry(key).or_insert((fits, project.clone()));
        known.boxes.extend(boxes);
        if fits > *best {
            *best = fits;
            known.name = project.name;
        }
    }
    found.retain(|key, _| !skipped.contains(key));
    found.into_values().map(|(_, project)| project).collect()
}

impl Project {
    /// Takes the letters in the mailboxes of this project out of `all`, in the same order.
    pub fn take_letters(&self, all: &mut Vec<Found>) -> Vec<Found> {
        let (own, others) = std::mem::take(all)
            .into_iter()
            .partition(|found| self.boxes.contains(&found.top));
        *all = others;
        own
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
        let theirs = detect::git_toplevel(dir).and_then(|copy| all.of(&copy));
        let (Some(ours), Some(theirs)) = (all.of(&self.copy), theirs) else {
            return Place::Unknown;
        };
        match all.place(&ours, &theirs) {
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
