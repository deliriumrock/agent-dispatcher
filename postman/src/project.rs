//! The projects whose letters are carried, and which sessions of disp work in them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use disp::board::Row;
use disp::detect::{self, base_name};
use disp::model::Session;

use crate::config::Config;
use crate::container::Containers;
use crate::letter::{Found, MAILBOX};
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

/// The roots of the working copies that have task folders, each with that of the main working copy
/// of its repository.
pub type Mailboxes = BTreeMap<PathBuf, PathBuf>;

/// What is known of the repository of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// It has this address, and no other.
    At(String),
    /// It has no address away from this machine. This is the directory it is in, or the one it
    /// was cloned from.
    Nowhere(String),
    /// It has several addresses, and nobody knows which of them its pull requests are at.
    Several(Vec<String>),
    /// Git does not tell now.
    Untold,
}

impl Standing {
    /// What git tells of `repository`.
    fn of(repository: Option<&Repository>) -> Standing {
        match repository.map(|it| (it.id(), it.addresses())) {
            None => Standing::Untold,
            Some((Some(id), addresses)) if addresses.is_empty() => Standing::Nowhere(id),
            Some((Some(id), _)) => Standing::At(id),
            Some((None, addresses)) => Standing::Several(addresses),
        }
    }

    /// What tells the repository from others, if anything does.
    pub fn id(&self) -> Option<&str> {
        match self {
            Standing::At(id) | Standing::Nowhere(id) => Some(id),
            Standing::Several(_) | Standing::Untold => None,
        }
    }
}

/// A repository with a mailbox: all its clones on this machine together.
#[derive(Clone)]
pub struct Project {
    /// What is known of the repository. Only clones that have one address in common, or one
    /// directory they were cloned from, are known to be of one repository.
    pub standing: Standing,
    /// Where `gh` is run: in a working copy that has the address.
    pub top: PathBuf,
    /// The name of the directory it is in.
    pub name: String,
    /// The roots of the working copies that have task folders.
    pub boxes: BTreeSet<PathBuf>,
    /// The root of one of them, for git.
    copy: PathBuf,
    places: Rc<Places>,
}

/// The mailboxes of the projects the sessions of disp run in, closed ones too, of those named in the
/// settings, and of the files `letters`: the postman has seen them there, whatever is known of the
/// sessions now.
pub fn mailboxes(
    rows: &[Row],
    config: &Config,
    letters: impl IntoIterator<Item = PathBuf>,
) -> Mailboxes {
    let dirs = rows
        .iter()
        .map(|row| &row.session)
        .filter(|session| session.container.is_none())
        .flat_map(recorded)
        .chain(config.projects.iter().cloned());
    let tops = letters.into_iter().filter_map(|letter| {
        let mailbox = letter.ancestors().find(|dir| dir.ends_with(MAILBOX))?;
        Some(mailbox.ancestors().nth(2)?.to_path_buf())
    });
    let copies = dirs.filter_map(|dir| detect::git_toplevel(&dir));
    let mut boxes = Mailboxes::new();
    for copy in copies.chain(tops) {
        let main = main_copy(&copy);
        for place in [&main, &copy] {
            // One that cannot be looked into is there.
            let is_there = match fs::metadata(place.join(MAILBOX)) {
                Ok(meta) => meta.is_dir(),
                Err(err) => !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
            };
            if is_there {
                boxes.insert(place.clone(), main.clone());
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
/// requests, and so one mailbox. Those that have an address come first: a letter that was copied
/// elsewhere goes out from there. None the settings skip, by the name of any of its directories or
/// of the repository.
pub fn known(boxes: Mailboxes, config: &Config, places: &Rc<Places>) -> Vec<Project> {
    let mut found: BTreeMap<(u8, String), (u8, Project)> = BTreeMap::new();
    let mut skipped = BTreeSet::new();
    for (place, main) in boxes {
        let repository = places.repositories.of(&place);
        let standing = Standing::of(repository.as_ref());
        // Those of which nobody knows the repository stay apart.
        let alone = || place.to_string_lossy().into_owned();
        let key = match &standing {
            Standing::At(id) => (0, id.clone()),
            Standing::Nowhere(id) => (1, id.clone()),
            Standing::Several(_) => (2, alone()),
            Standing::Untold => (3, alone()),
        };
        let called = match &standing {
            Standing::Several(addresses) => addresses.clone(),
            _ => vec![key.1.clone()],
        };
        let is_skipped_by = |id: &String| config.skip.iter().any(|skip| skip == name_of(id));
        if is_skipped(&main, config) || called.iter().any(is_skipped_by) {
            skipped.insert(key.clone());
        }
        // It is called by the directory that has the name of the repository, or else by one that
        // has its address, not by a clone of that one.
        let name = base_name(&main.to_string_lossy());
        let pulls_at = repository.as_ref().and_then(Repository::pulls_at);
        let fits = if name.to_lowercase() == name_of(&key.1) {
            2
        } else {
            u8::from(pulls_at == Some(place.as_path()))
        };
        let project = Project {
            standing,
            top: pulls_at.unwrap_or(&place).to_path_buf(),
            name,
            boxes: BTreeSet::from([place.clone()]),
            copy: place,
            places: Rc::clone(places),
        };
        let (best, known) = found.entry(key).or_insert((fits, project.clone()));
        known.boxes.extend(project.boxes);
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

    /// Whether both may be of one repository.
    pub fn may_be(&self, other: &Project) -> bool {
        let all = &self.places.repositories;
        match (all.of(&self.copy), all.of(&other.copy)) {
            (Some(ours), Some(theirs)) => all.place(&ours, &theirs) != Place::Elsewhere,
            _ => true,
        }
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
